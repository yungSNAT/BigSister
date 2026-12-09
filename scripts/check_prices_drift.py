#!/usr/bin/env python3
"""Offline pricing-catalogue drift checker for BigSister.

Compares the version-controlled `src/prices.json` against a reference JSON
snapshot without modifying either file and without performing network I/O.

Exit codes:
  0  No pricing drift detected.
  1  Input read or JSON parse failure (distinguished from pricing drift).
  2  Pricing drift detected (added, removed or changed model pricing).
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

PRICE_KEYS = ("input_cost_per_token",)


def _extract_price_fields(entry: Any) -> dict[str, float] | None:
    if not isinstance(entry, dict):
        return None
    out: dict[str, float] = {}
    for key, val in entry.items():
        if key in PRICE_KEYS or (
            key.startswith("input_cost_per_token_above_") and key.endswith("_tokens")
        ):
            if isinstance(val, (int, float)) and not isinstance(val, bool):
                out[key] = float(val)
    return out if "input_cost_per_token" in out else None


def _load_json(path: Path, label: str) -> dict[str, Any]:
    try:
        raw = path.read_text(encoding="utf-8-sig")
    except OSError as exc:
        raise RuntimeError(f"failed to read {label} ({path}): {exc}") from exc
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise RuntimeError(f"failed to parse {label} ({path}): {exc}") from exc
    if not isinstance(data, dict):
        raise RuntimeError(f"{label} ({path}) must be a JSON object")
    return data


def compare_catalogues(
    bundled: dict[str, Any], reference: dict[str, Any]
) -> dict[str, Any]:
    added: list[str] = []
    removed: list[str] = []
    changed: dict[str, dict[str, Any]] = {}
    unchanged = 0

    for model, b_entry in sorted(bundled.items()):
        b_fields = _extract_price_fields(b_entry)
        if b_fields is None:
            continue
        if model not in reference:
            removed.append(model)
            continue
        r_fields = _extract_price_fields(reference[model])
        if r_fields is None:
            removed.append(model)
            continue
        if b_fields != r_fields:
            changed[model] = {"bundled": b_fields, "reference": r_fields}
        else:
            unchanged += 1

    for model, r_entry in sorted(reference.items()):
        if model not in bundled and _extract_price_fields(r_entry) is not None:
            added.append(model)

    has_drift = bool(added or removed or changed)
    return {
        "status": "drift" if has_drift else "ok",
        "unchanged": unchanged,
        "added": added,
        "removed": removed,
        "changed": changed,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Compare BigSister src/prices.json against an offline reference snapshot."
    )
    parser.add_argument("--bundled", type=Path, required=True)
    parser.add_argument("--reference", type=Path, required=True)
    parser.add_argument("--json", action="store_true", dest="as_json")
    args = parser.parse_args(argv)

    try:
        bundled = _load_json(args.bundled, "bundled catalogue")
        reference = _load_json(args.reference, "reference snapshot")
    except RuntimeError as exc:
        payload = {"status": "retrieval_or_parse_error", "error": str(exc)}
        if args.as_json:
            print(json.dumps(payload, indent=2))
        else:
            print(f"error: {exc}", file=sys.stderr)
        return 1

    report = compare_catalogues(bundled, reference)
    if args.as_json:
        print(json.dumps(report, indent=2))
    else:
        print(
            f"status={report['status']} unchanged={report['unchanged']} "
            f"added={len(report['added'])} removed={len(report['removed'])} "
            f"changed={len(report['changed'])}"
        )
    return 2 if report["status"] == "drift" else 0


if __name__ == "__main__":
    raise SystemExit(main())
