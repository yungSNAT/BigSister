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
import math
import sys
from pathlib import Path
from typing import Any

PRICE_KEYS = ("input_cost_per_token",)


def _reject_non_finite(token: str) -> Any:
    raise ValueError(f"non-finite JSON constant not allowed: {token}")


def _parse_finite_float(raw: str) -> float:
    val = float(raw)
    if not math.isfinite(val):
        raise ValueError(f"non-finite float not allowed: {raw}")
    return val


def _parse_finite_int(raw: str) -> int:
    val = int(raw)
    try:
        fval = float(val)
    except OverflowError as exc:
        raise ValueError(f"integer overflows IEEE-754 float: {raw}") from exc
    if not math.isfinite(fval):
        raise ValueError(f"non-finite integer not allowed: {raw}")
    return val


def _is_price_key(key: str) -> bool:
    return key in PRICE_KEYS or (
        key.startswith("input_cost_per_token_above_") and key.endswith("_tokens")
    )


def _extract_price_fields(entry: Any) -> dict[str, float] | None:
    if not isinstance(entry, dict):
        return None
    out: dict[str, float] = {}
    for key, val in entry.items():
        if (
            _is_price_key(key)
            and isinstance(val, (int, float))
            and not isinstance(val, bool)
            and math.isfinite(float(val))
            and float(val) >= 0.0
        ):
            out[key] = float(val)
    return out if "input_cost_per_token" in out else None


def _resolve_contained(path: Path, root: Path, label: str) -> Path:
    try:
        resolved_root = root.resolve(strict=True)
        resolved = path.resolve(strict=True)
        resolved.relative_to(resolved_root)
    except (OSError, ValueError) as exc:
        raise RuntimeError(
            f"{label} ({path}) must exist inside root ({root}): {exc}"
        ) from exc
    if not resolved.is_file():
        raise RuntimeError(f"{label} ({path}) is not a regular file")
    return resolved


def _load_json(path: Path, root: Path, label: str) -> dict[str, Any]:
    resolved = _resolve_contained(path, root, label)
    try:
        raw = resolved.read_text(encoding="utf-8-sig")
    except (OSError, UnicodeDecodeError) as exc:
        raise RuntimeError(f"failed to read {label} ({path}): {exc}") from exc
    try:
        data = json.loads(
            raw,
            parse_constant=_reject_non_finite,
            parse_float=_parse_finite_float,
            parse_int=_parse_finite_int,
        )
    except (json.JSONDecodeError, ValueError, OverflowError) as exc:
        raise RuntimeError(f"failed to parse {label} ({path}): {exc}") from exc
    if not isinstance(data, dict):
        raise TypeError(f"{label} ({path}) must be a JSON object")
    return data


def _extract_priced_map(catalogue: dict[str, Any]) -> dict[str, dict[str, float]]:
    priced: dict[str, dict[str, float]] = {}
    for model, entry in catalogue.items():
        fields = _extract_price_fields(entry)
        if fields is not None:
            priced[model] = fields
    return priced


def compare_catalogues(
    bundled: dict[str, Any], reference: dict[str, Any]
) -> dict[str, Any]:
    bundled_priced = _extract_priced_map(bundled)
    ref_priced = _extract_priced_map(reference)

    added: list[str] = []
    removed: list[str] = []
    changed: dict[str, dict[str, Any]] = {}
    unchanged = 0

    for model in sorted(bundled_priced):
        if model not in ref_priced:
            removed.append(model)
        elif bundled_priced[model] != ref_priced[model]:
            changed[model] = {
                "bundled": bundled_priced[model],
                "reference": ref_priced[model],
            }
        else:
            unchanged += 1

    for model in sorted(ref_priced):
        if model not in bundled_priced:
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
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument("--json", action="store_true", dest="as_json")
    args = parser.parse_args(argv)

    try:
        bundled = _load_json(args.bundled, args.root, "bundled catalogue")
        reference = _load_json(args.reference, args.root, "reference snapshot")
    except (RuntimeError, TypeError) as exc:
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
