#!/usr/bin/env python3
"""Fail-closed unit tests for `tools/ci/run_lsp_product_gate.py`."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import run_lsp_product_gate as gate


class LspProductGateValidationTests(unittest.TestCase):
    def test_tap_accepts_full_pass_and_rejects_zero_or_failed_tests(self):
        spec = gate.SuiteSpec(
            name="completion",
            script="crates/zil-ide/tests/completion.mjs",
            kind="tap",
            min_executed=6,
            min_passed_linux_nonroot=6,
            min_passed_other=6,
        )
        good_tap = (
            "TAP version 13\n"
            "# tests 6\n# suites 0\n# pass 6\n# fail 0\n"
            "# cancelled 0\n# skipped 0\n# todo 0\n"
        )
        ok, details, errors = gate.validate_suite_output(spec, 0, good_tap, "", True)
        self.assertTrue(ok, errors)
        self.assertEqual(details["tap"]["pass"], 6)

        zero_tap = (
            "TAP version 13\n"
            "# tests 0\n# suites 0\n# pass 0\n# fail 0\n"
            "# cancelled 0\n# skipped 0\n# todo 0\n"
        )
        ok, _, errors = gate.validate_suite_output(spec, 0, zero_tap, "", True)
        self.assertFalse(ok)
        self.assertTrue(any("at least 6" in e for e in errors))

        failed_tap = (
            "TAP version 13\n"
            "# tests 6\n# suites 0\n# pass 5\n# fail 1\n"
            "# cancelled 0\n# skipped 0\n# todo 0\n"
        )
        ok, _, errors = gate.validate_suite_output(spec, 0, failed_tap, "", True)
        self.assertFalse(ok)
        self.assertTrue(any("failed" in e for e in errors))

        cancelled_tap = (
            "TAP version 13\n"
            "# tests 6\n# suites 0\n# pass 5\n# fail 0\n"
            "# cancelled 1\n# skipped 0\n# todo 0\n"
        )
        ok, _, errors = gate.validate_suite_output(spec, 0, cancelled_tap, "", True)
        self.assertFalse(ok)
        self.assertTrue(any("cancelled" in e for e in errors))

    def test_tap_enforces_zero_skips_on_linux_nonroot_but_allows_windows_posix_skips(self):
        spec = gate.SuiteSpec(
            name="navigation-project",
            script="crates/zil-ide/tests/navigation-project.mjs",
            kind="tap",
            min_executed=6,
            min_passed_linux_nonroot=6,
            min_passed_other=4,
            allow_skip_on_non_linux=True,
        )
        win_tap = (
            "TAP version 13\n"
            "# tests 6\n# suites 0\n# pass 4\n# fail 0\n"
            "# cancelled 0\n# skipped 2\n# todo 0\n"
        )
        ok_win, _, err_win = gate.validate_suite_output(spec, 0, win_tap, "", False)
        self.assertTrue(ok_win, err_win)

        ok_linux, _, err_linux = gate.validate_suite_output(spec, 0, win_tap, "", True)
        self.assertFalse(ok_linux)
        self.assertTrue(any("skipped" in e for e in err_linux))

    def test_multifile_and_navigation_json_reject_bad_scope_or_empty_cases(self):
        mf = gate.PRODUCT_SUITES[0]
        good = json.dumps({"scope": "joint semantics", "ok": True, "cases": list(range(22))})
        ok, _, errors = gate.validate_suite_output(mf, 0, good, "", True)
        self.assertTrue(ok, errors)

        bad_scope = json.dumps({"scope": "fallback", "ok": True, "cases": list(range(22))})
        ok, _, errors = gate.validate_suite_output(mf, 0, bad_scope, "", True)
        self.assertFalse(ok)
        self.assertTrue(any("scope" in e for e in errors))

        nav = gate.PRODUCT_SUITES[2]
        empty_nav = json.dumps({"scope": "compiler queries", "observations": []})
        ok, _, errors = gate.validate_suite_output(nav, 0, empty_nav, "", True)
        self.assertFalse(ok)
        self.assertTrue(any("observations" in e for e in errors))

    def test_interrupt_json_enforces_zero_verify_on_cancelled_requests(self):
        intr = next(s for s in gate.PRODUCT_SUITES if s.name == "interrupt")
        good = json.dumps(
            {
                "summary": {
                    "n": 20,
                    "cancelled": 20,
                    "cancelledAttempts": 0,
                    "cancelledRuns": 0,
                }
            }
        )
        ok, _, errors = gate.validate_suite_output(intr, 0, good, "", True)
        self.assertTrue(ok, errors)

        leaked_verify = json.dumps(
            {
                "summary": {
                    "n": 20,
                    "cancelled": 20,
                    "cancelledAttempts": 1,
                    "cancelledRuns": 1,
                }
            }
        )
        ok, _, errors = gate.validate_suite_output(intr, 0, leaked_verify, "", True)
        self.assertFalse(ok)
        self.assertTrue(any("cancelledAttempts" in e for e in errors))
        self.assertTrue(any("cancelledRuns" in e for e in errors))

        none_cancelled = json.dumps(
            {
                "summary": {
                    "n": 20,
                    "cancelled": 0,
                    "cancelledAttempts": 0,
                    "cancelledRuns": 0,
                }
            }
        )
        ok, _, errors = gate.validate_suite_output(intr, 0, none_cancelled, "", True)
        self.assertFalse(ok)
        self.assertTrue(any("cancelled verify" in e for e in errors))

    def test_run_gate_emits_receipt_and_fails_closed_on_missing_or_failing_suite(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_bin = root / "zil-lsp"
            fake_bin.write_bytes(b"fake-binary-bytes")
            ok_script = root / "ok.mjs"
            ok_script.write_text(
                "import {test} from 'node:test'\n"
                "import assert from 'node:assert/strict'\n"
                "test('reporter', () => assert(process.execArgv.includes('--test-reporter=tap')))\n"
                "test('binary', () => assert(process.argv[2].endsWith('zil-lsp')))\n",
                encoding="utf-8",
            )
            bad_script = root / "bad.mjs"
            bad_script.write_text("process.exit(2)\n", encoding="utf-8")
            json_script = root / "json.mjs"
            json_script.write_text(
                "if (process.execArgv.includes('--test-reporter=tap')) process.exit(3)\n"
                "console.log(JSON.stringify({scope:'compiler queries', observations:[1]}))\n",
                encoding="utf-8",
            )
            ok_spec = gate.SuiteSpec("ok", "ok.mjs", "tap", 2, 2, 2)
            bad_spec = gate.SuiteSpec("bad", "bad.mjs", "tap", 2, 2, 2)
            json_spec = gate.SuiteSpec("json", "json.mjs", "navigation_json", 1, 1, 1)

            receipt = gate.run_gate(
                repo=root,
                lsp_bin=fake_bin,
                node_bin="node",
                suites=(ok_spec, bad_spec, json_spec),
                timeout_sec=30,
                linux_nonroot=True,
            )
            self.assertFalse(receipt["ok"])
            self.assertEqual(receipt["suites_total"], 3)
            self.assertEqual(receipt["suites_passed"], 2)
            self.assertEqual(len(receipt["lsp_bin_sha256"]), 64)
            self.assertTrue(receipt["suites"][0]["ok"])
            self.assertFalse(receipt["suites"][1]["ok"])
            self.assertEqual(receipt["suites"][1]["details"]["returncode"], 2)
            self.assertTrue(receipt["suites"][2]["ok"])

    def test_refactor_and_rich_features_suites_registered_without_prover_coupling(self):
        names = {s.name: s for s in gate.PRODUCT_SUITES}
        self.assertEqual(len(gate.PRODUCT_SUITES), 10)
        self.assertIn("refactor", names)
        self.assertIn("rich-features", names)
        self.assertNotIn("formal-prove", names)
        self.assertFalse(names["refactor"].allow_skip_on_non_linux)
        self.assertFalse(names["rich-features"].allow_skip_on_non_linux)
        tap_5 = (
            "TAP version 13\n"
            "# tests 5\n# suites 0\n# pass 5\n# fail 0\n"
            "# cancelled 0\n# skipped 0\n# todo 0\n"
        )
        ok_win, _, err_win = gate.validate_suite_output(
            names["refactor"], 0, tap_5, "", False
        )
        self.assertTrue(ok_win, err_win)
        ok_linux, _, err_linux = gate.validate_suite_output(
            names["refactor"], 0, tap_5, "", True
        )
        self.assertTrue(ok_linux, err_linux)

        tap_6 = (
            "TAP version 13\n"
            "# tests 6\n# suites 0\n# pass 6\n# fail 0\n"
            "# cancelled 0\n# skipped 0\n# todo 0\n"
        )
        ok_rf_win, _, err_rf_win = gate.validate_suite_output(
            names["rich-features"], 0, tap_6, "", False
        )
        self.assertTrue(ok_rf_win, err_rf_win)
        ok_rf_linux, _, err_rf_linux = gate.validate_suite_output(
            names["rich-features"], 0, tap_6, "", True
        )
        self.assertTrue(ok_rf_linux, err_rf_linux)
        ok_rf_short, _, err_rf_short = gate.validate_suite_output(
            names["rich-features"], 0, tap_5, "", True
        )
        self.assertFalse(ok_rf_short)
        self.assertTrue(any("at least 6" in e for e in err_rf_short))


if __name__ == "__main__":
    unittest.main()
