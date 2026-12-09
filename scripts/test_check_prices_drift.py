"""Offline unit tests for scripts/check_prices_drift.py."""

from __future__ import annotations

import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

import check_prices_drift as cpd


def _run_json(root: Path, bundled: Path, reference: Path) -> tuple[int, dict]:
    buf = io.StringIO()
    with redirect_stdout(buf):
        code = cpd.main(
            [
                "--root",
                str(root),
                "--bundled",
                str(bundled),
                "--reference",
                str(reference),
                "--json",
            ]
        )
    return code, json.loads(buf.getvalue())


class CheckPricesDriftTests(unittest.TestCase):
    def test_detects_newly_priced_existing_model(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            b = root / "b.json"
            r = root / "r.json"
            b.write_text('{"m1": {"note": "unpriced"}}', encoding="utf-8")
            r.write_text('{"m1": {"input_cost_per_token": 1e-6}}', encoding="utf-8")
            code, doc = _run_json(root, b, r)
            self.assertEqual(code, 2)
            self.assertEqual(doc["status"], "drift")
            self.assertEqual(doc["added"], ["m1"])

    def test_rejects_int_overflow_and_float_infinity_with_structured_error(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            b = root / "b.json"
            b.write_text('{"m1": {"input_cost_per_token": 1e-6}}', encoding="utf-8")

            huge_int = root / "huge_int.json"
            huge_int.write_text(
                f'{{"m1": {{"input_cost_per_token": {10**309}}}}}', encoding="utf-8"
            )
            code1, doc1 = _run_json(root, b, huge_int)
            self.assertEqual(code1, 1)
            self.assertEqual(doc1["status"], "retrieval_or_parse_error")

            huge_float = root / "huge_float.json"
            huge_float.write_text(
                '{"m1": {"input_cost_per_token": 1e-6, "input_cost_per_token_above_200k_tokens": 1e309}}',
                encoding="utf-8",
            )
            code2, doc2 = _run_json(root, b, huge_float)
            self.assertEqual(code2, 1)
            self.assertEqual(doc2["status"], "retrieval_or_parse_error")

    def test_rejects_invalid_utf8_and_non_object_json(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            b = root / "b.json"
            b.write_text('{"m1": {"input_cost_per_token": 1e-6}}', encoding="utf-8")

            bad_utf8 = root / "bad.json"
            bad_utf8.write_bytes(b"\xff\xfe\xfd")
            code1, doc1 = _run_json(root, b, bad_utf8)
            self.assertEqual(code1, 1)
            self.assertEqual(doc1["status"], "retrieval_or_parse_error")

            arr = root / "arr.json"
            arr.write_text("[1, 2, 3]", encoding="utf-8")
            code2, doc2 = _run_json(root, b, arr)
            self.assertEqual(code2, 1)
            self.assertEqual(doc2["status"], "retrieval_or_parse_error")


if __name__ == "__main__":
    unittest.main()
