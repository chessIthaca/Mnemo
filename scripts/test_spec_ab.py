#!/usr/bin/env python3
"""Tests for scripts/spec_ab.py.

Every test works in its own temporary directory and passes explicit
``--ledger`` / ``--log`` / ``--plans-dir`` paths, so the real ledger and the
machine routing log are never read or written.
"""

from __future__ import annotations

import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import spec_ab

EXPECTED_ROW_KEYS = [
    "pair",
    "ts",
    "project",
    "plan_id",
    "step_a",
    "step_b",
    "worker_a",
    "worker_b",
    "spec_chars_a",
    "spec_chars_b",
    "minutes_a",
    "minutes_b",
    "checks_failed_a",
    "checks_failed_b",
    "regression_red_a",
    "regression_red_b",
    "winner",
    "reason",
]

PLAN_FIXTURE = """# Plan: fixture plan

## Goal
A fixture with three steps.

## Steps
- [x] 1. **First step** — one line only.
- [ ] 2. **Second step** — a first line
  and a continued line.
  - a nested bullet
- [ ] 3. **Third step** — the last one.

## Decisions
- 2026-12-08: nothing to decide.
"""


def outcome_row(worker_id, review_rounds=1, fix_rounds=0, findings=1, findings_high=0,
                cost_micros=1_000_000):
    """Build one realistic ``outcome`` row of the dispatch routing log."""
    return {
        "event": "outcome",
        "worker_id": worker_id,
        "plan_id": "79652711",
        "step": 1,
        "status": "merged",
        "review_rounds": review_rounds,
        "fix_rounds": fix_rounds,
        "findings": findings,
        "findings_high": findings_high,
        "audits": 0,
        "cost_micros": cost_micros,
        "models_used": ["opus"],
    }


class LedgerTestCase(unittest.TestCase):
    """Shared temp-directory setup and command helpers."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        root = Path(self._tmp.name)
        self.ledger = root / "experiments" / "spec_ab.jsonl"
        self.log = root / "dispatch_routing.jsonl"
        self.plans = root / "plans"
        self.plans.mkdir()

    def run_main(self, argv):
        """Run spec_ab.main(argv) and return (exit code, stdout, stderr)."""
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = spec_ab.main(argv)
        return code, out.getvalue(), err.getvalue()

    def add_argv(self, **overrides):
        """Build an ``add`` command line, overriding single flags as needed."""
        values = {
            "pair": "p01",
            "plan-id": "79652711",
            "step-a": "2",
            "step-b": "3",
            "worker-a": "xa01keychain",
            "worker-b": "xb01keychain",
            "spec-chars-a": "3700",
            "spec-chars-b": "900",
            "winner": "b",
            "reason": "b had fewer findings",
        }
        values.update(overrides)
        argv = ["add", "--ledger", str(self.ledger), "--log", str(self.log)]
        for key, value in values.items():
            argv.extend(["--" + key, str(value)])
        return argv

    def report_argv(self, as_json=True):
        """Build a ``report`` command line against the temp ledger and log."""
        argv = ["report", "--ledger", str(self.ledger), "--log", str(self.log)]
        if as_json:
            argv.append("--json")
        return argv

    def write_outcomes(self, rows):
        """Write outcome rows to the temp dispatch routing log."""
        self.log.write_text(
            "\n".join(json.dumps(row) for row in rows) + "\n", encoding="utf-8"
        )

    def ledger_rows(self):
        """The parsed ledger rows (empty when the file does not exist)."""
        return [json.loads(line) for line in self.ledger.read_text(encoding="utf-8").splitlines()]

    def add_pair(self, pair, worker_a, worker_b):
        """Record one valid pair and return the exit code."""
        code, _out, err = self.run_main(
            self.add_argv(**{"pair": pair, "worker-a": worker_a, "worker-b": worker_b})
        )
        self.assertEqual(code, 0, err)
        return code


class AddTest(LedgerTestCase):
    """The ``add`` subcommand's row shape and refusals."""

    def test_add_appends_one_row_in_key_order(self):
        code, out, err = self.run_main(self.add_argv())

        self.assertEqual(code, 0, err)
        self.assertIn("recorded pair p01", out)
        lines = self.ledger.read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(lines), 1)
        row = json.loads(lines[0])
        self.assertEqual(list(row.keys()), EXPECTED_ROW_KEYS)
        self.assertEqual(list(row.keys()), spec_ab.ROW_KEYS)
        self.assertEqual(row["project"], "Mnemo")
        self.assertEqual(row["worker_a"], "xa01keychain")
        self.assertIsNone(row["minutes_a"])
        self.assertIsNone(row["minutes_b"])
        self.assertEqual(row["checks_failed_a"], 0)
        self.assertIsNone(row["regression_red_a"])
        self.assertIsInstance(row["ts"], int)

    def test_add_refuses_duplicates_and_branch_clash(self):
        self.add_pair("p01", "xa01keychain", "xb01keychain")
        before = self.ledger.read_text(encoding="utf-8")

        cases = [
            (self.add_argv(**{"pair": "p01", "worker-a": "xa02other", "worker-b": "xb02other"}),
             "already in the ledger"),
            (self.add_argv(**{"pair": "p02"}), "already in the ledger"),
            (self.add_argv(**{"pair": "p03", "worker-a": "xa03keychain",
                              "worker-b": "xa03keychange"}),
             "first 8 characters"),
            (self.add_argv(**{"pair": "p04", "worker-a": "xa04same", "worker-b": "xa04same"}),
             "must differ"),
        ]
        for argv, needle in cases:
            code, _out, err = self.run_main(argv)
            self.assertEqual(code, 2, err)
            self.assertIn(needle, err)
            self.assertEqual(len(err.strip().splitlines()), 1)
            self.assertEqual(self.ledger.read_text(encoding="utf-8"), before)

    def test_add_refuses_bad_input(self):
        cases = [
            self.add_argv(**{"spec-chars-a": "-1"}),
            self.add_argv(**{"minutes-b": "-3.5"}),
            self.add_argv(**{"checks-failed-a": "-1"}),
            self.add_argv(**{"step-a": "3", "step-b": "3"}),
            self.add_argv(**{"reason": ""}),
        ]
        for argv in cases:
            code, _out, err = self.run_main(argv)
            self.assertEqual(code, 2, argv)
            self.assertTrue(err.strip())
        self.assertFalse(self.ledger.exists())

    def test_add_keeps_supplied_numbers_and_flags(self):
        code, _out, err = self.run_main(
            self.add_argv(
                **{
                    "minutes-a": "42.0",
                    "minutes-b": "35.5",
                    "checks-failed-b": "1",
                    "regression-red-b": "yes",
                    "regression-red-a": "no",
                }
            )
        )

        self.assertEqual(code, 0, err)
        row = self.ledger_rows()[0]
        self.assertEqual(row["minutes_a"], 42.0)
        self.assertEqual(row["minutes_b"], 35.5)
        self.assertEqual(row["checks_failed_b"], 1)
        self.assertIs(row["regression_red_a"], False)
        self.assertIs(row["regression_red_b"], True)


class ReportTest(LedgerTestCase):
    """The ``report`` subcommand's join, exclusions and summary maths."""

    def test_report_uses_last_outcome_per_worker(self):
        self.add_pair("p01", "xa01keychain", "xb01keychain")
        self.write_outcomes([
            outcome_row("xa01keychain", review_rounds=4, findings=9, findings_high=3),
            outcome_row("xb01keychain", review_rounds=1, findings=2, findings_high=0),
            outcome_row("xa01keychain", review_rounds=2, findings=3, findings_high=1),
        ])

        code, out, err = self.run_main(self.report_argv())

        self.assertEqual(code, 0, err)
        report = json.loads(out)
        self.assertEqual(len(report["pairs"]), 1)
        pair = report["pairs"][0]
        self.assertEqual(pair["review_rounds_a"], 2)
        self.assertEqual(pair["findings_a"], 3)
        self.assertEqual(pair["findings_high_a"], 1)
        self.assertEqual(pair["findings_b"], 2)

    def test_report_excludes_pair_without_outcome(self):
        self.add_pair("p01", "xa01keychain", "xb01keychain")
        self.add_pair("p02", "xa02other", "xb02other")
        self.write_outcomes([
            outcome_row("xa01keychain"),
            outcome_row("xb01keychain"),
            outcome_row("xa02other"),
        ])

        code, out, err = self.run_main(self.report_argv())

        self.assertEqual(code, 0, err)
        report = json.loads(out)
        self.assertEqual([pair["pair"] for pair in report["pairs"]], ["p01"])
        self.assertEqual(len(report["excluded"]), 1)
        self.assertEqual(report["excluded"][0]["pair"], "p02")
        self.assertEqual(report["excluded"][0]["reason"], "no outcome for xb02other")
        self.assertEqual(report["summary"]["included"], 1)
        self.assertEqual(report["summary"]["excluded"], 1)

        text_code, text_out, _text_err = self.run_main(self.report_argv(as_json=False))
        self.assertEqual(text_code, 0)
        self.assertIn("excluded: no outcome for xb02other (pair p02)", text_out)
        self.assertIn("pairs included: 1, excluded: 1", text_out)

    def test_report_summary_math(self):
        self.run_main(self.add_argv(**{
            "pair": "p01",
            "minutes-a": "40.0",
            "minutes-b": "30.0",
            "checks-failed-b": "1",
            "reason": "b cheaper",
        }))
        self.run_main(self.add_argv(**{
            "pair": "p02",
            "worker-a": "xa02other",
            "worker-b": "xb02other",
            "spec-chars-a": "3000",
            "spec-chars-b": "800",
            "minutes-b": "50.0",
            "winner": "a",
            "reason": "a had fewer findings",
        }))
        self.write_outcomes([
            outcome_row("xa01keychain", review_rounds=1, fix_rounds=0, findings=3,
                        findings_high=0, cost_micros=1_000_000),
            outcome_row("xb01keychain", review_rounds=2, fix_rounds=1, findings=5,
                        findings_high=1, cost_micros=500_000),
            outcome_row("xa02other", review_rounds=0, fix_rounds=0, findings=1,
                        findings_high=0, cost_micros=2_000_000),
            outcome_row("xb02other", review_rounds=0, fix_rounds=0, findings=1,
                        findings_high=0, cost_micros=1_500_000),
        ])

        code, out, err = self.run_main(self.report_argv())
        self.assertEqual(code, 0, err)
        summary = json.loads(out)["summary"]

        self.assertEqual(summary["included"], 2)
        self.assertEqual(summary["excluded"], 0)
        expected = {
            "review_rounds": (1, 2, 0.5),
            "fix_rounds": (0, 1, 0.5),
            "findings": (4, 6, 1.0),
            "findings_high": (0, 1, 0.5),
            "cost_usd": (3.0, 2.0, -0.5),
            "minutes": (40.0, 80.0, -10.0),
            "checks_failed": (0, 1, 0.5),
            "spec_chars": (6700, 1700, -2500.0),
        }
        self.assertEqual(list(summary["metrics"].keys()), list(expected.keys()))
        for metric, (a_total, b_total, median) in expected.items():
            entry = summary["metrics"][metric]
            self.assertAlmostEqual(entry["a_total"], a_total, msg=metric)
            self.assertAlmostEqual(entry["b_total"], b_total, msg=metric)
            self.assertAlmostEqual(entry["median_b_minus_a"], median, msg=metric)
        self.assertEqual(summary["b_wins"], 1)
        self.assertEqual(summary["b_no_worse"], 1)

        text_code, text_out, _text_err = self.run_main(self.report_argv(as_json=False))
        self.assertEqual(text_code, 0)
        self.assertIn("B wins: 1 of 2", text_out)
        self.assertIn("B no worse on quality: 1 of 2", text_out)
        self.assertIn("| p01 | b | 1/2 | 0/1 | 3/5 | 0/1 | 1.00/0.50 |", text_out)

    def test_report_empty_ledger(self):
        code, out, err = self.run_main(self.report_argv(as_json=False))

        self.assertEqual(code, 0, err)
        self.assertEqual(out.strip(), "no pairs yet")

        self.ledger.parent.mkdir(parents=True, exist_ok=True)
        self.ledger.write_text("", encoding="utf-8")
        empty_code, empty_out, _empty_err = self.run_main(self.report_argv())
        self.assertEqual(empty_code, 0)
        self.assertEqual(empty_out.strip(), "no pairs yet")


class SpecCharsTest(LedgerTestCase):
    """The ``spec-chars`` subcommand's step extraction."""

    def write_plan(self):
        """Write the fixture plan and return its path."""
        path = self.plans / "abc12345.md"
        path.write_text(PLAN_FIXTURE, encoding="utf-8")
        return path

    def test_spec_chars_counts_one_step(self):
        self.write_plan()
        expected = "**Second step** — a first line\n  and a continued line.\n  - a nested bullet"

        code, out, err = self.run_main([
            "spec-chars",
            "--ledger", str(self.ledger),
            "--log", str(self.log),
            "--plans-dir", str(self.plans),
            "--plan-id", "abc12345",
            "--step", "2",
        ])

        self.assertEqual(code, 0, err)
        self.assertEqual(out.strip(), str(len(expected)))

        first_code, first_out, first_err = self.run_main([
            "spec-chars",
            "--ledger", str(self.ledger),
            "--log", str(self.log),
            "--plans-dir", str(self.plans),
            "--plan-id", "abc12345",
            "--step", "1",
        ])
        self.assertEqual(first_code, 0, first_err)
        self.assertEqual(first_out.strip(), str(len("**First step** — one line only.")))

    def test_spec_chars_refuses_missing_plan_or_step(self):
        self.write_plan()
        missing_step, _out, missing_err = self.run_main([
            "spec-chars",
            "--ledger", str(self.ledger),
            "--log", str(self.log),
            "--plans-dir", str(self.plans),
            "--plan-id", "abc12345",
            "--step", "9",
        ])
        self.assertEqual(missing_step, 2)
        self.assertIn("step 9 not found", missing_err)

        missing_plan, _plan_out, plan_err = self.run_main([
            "spec-chars",
            "--ledger", str(self.ledger),
            "--log", str(self.log),
            "--plans-dir", str(self.plans),
            "--plan-id", "nosuchid",
            "--step", "1",
        ])
        self.assertEqual(missing_plan, 2)
        self.assertIn("no plan file", plan_err)


if __name__ == "__main__":
    unittest.main()
