#!/usr/bin/env python3
"""Record paired spec A/B runs and report the comparison (research only).

The plan "TEST: lean vs full step specs for high-tier (Opus) workers" runs one
real change twice: once from a full step spec (arm A) and once from a lean one
(arm B), each by its own worker. This script is that experiment's ledger and
reporter:

  * ``add`` appends one JSON line per pair to ``.coding/experiments/spec_ab.jsonl``
    (the folder is created on the first add) and refuses a duplicate pair, a
    reused worker id, two workers whose ids share their first 8 characters
    (those name the branch), a negative number, equal step numbers and an empty
    reason.
  * ``spec-chars`` counts the characters of one step's spec in a plan file, for
    the ledger's ``--spec-chars-a`` / ``--spec-chars-b``.
  * ``report`` joins the ledger with Mnemo's own ``outcome`` rows in the machine
    routing log and prints the A/B numbers, the median of B - A per metric, the
    B wins and how often B was no worse on quality.

Defaults: the ledger is ``<repo>/.coding/experiments/spec_ab.jsonl``, the log is
``~/.mnemo/laya/training/dispatch_routing.jsonl``; both can be overridden with
``--ledger`` / ``--log`` on every subcommand. Standard library only, Python
3.10+. The script writes nothing except the ledger, and only on ``add``.
``python scripts/spec_ab.py --help``.
"""

from __future__ import annotations

import argparse
import json
import re
import statistics
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEFAULT_LEDGER = REPO / ".coding" / "experiments" / "spec_ab.jsonl"
DEFAULT_LOG = Path.home() / ".mnemo" / "laya" / "training" / "dispatch_routing.jsonl"
DEFAULT_PLANS = REPO / ".coding" / "plans"

# The ledger row's keys, in exactly this order (one JSON object per line).
ROW_KEYS = [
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

# The reported metrics, in exactly the order the report prints them.
OUTCOME_METRICS = ["review_rounds", "fix_rounds", "findings", "findings_high", "cost_usd"]
LEDGER_METRICS = ["minutes", "checks_failed", "spec_chars"]
METRICS = OUTCOME_METRICS + LEDGER_METRICS

STEP_LINE = re.compile(r"^- \[[ x]\] (\d+)\. ")
STEP_PREFIX = re.compile(r"^- \[[ x]\] \d+\. ")

TABLE_HEADER = (
    "| pair | winner | review rounds | fix rounds | findings | high findings "
    "| cost $ | minutes | failed checks | spec chars |"
)
TABLE_RULE = "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"


def read_rows(path):
    """Load a JSONL file as dicts, skipping blank and unparsable lines."""
    rows = []
    path = Path(path)
    if not path.is_file():
        return rows
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(row, dict):
            rows.append(row)
    return rows


def load_outcomes(path):
    """Map worker id to its LAST ``outcome`` row in the dispatch routing log."""
    outcomes = {}
    for row in read_rows(path):
        if row.get("event") != "outcome":
            continue
        worker = row.get("worker_id")
        if worker:
            outcomes[worker] = row
    return outcomes


def regression_flag(value):
    """Turn the CLI's ``yes`` / ``no`` / omitted into True / False / None."""
    if value is None:
        return None
    return value == "yes"


def build_row(args):
    """Build one ledger row, its keys in the order ``ROW_KEYS`` pins."""
    values = {
        "pair": args.pair,
        "ts": int(time.time()),
        "project": args.project,
        "plan_id": args.plan_id,
        "step_a": args.step_a,
        "step_b": args.step_b,
        "worker_a": args.worker_a,
        "worker_b": args.worker_b,
        "spec_chars_a": args.spec_chars_a,
        "spec_chars_b": args.spec_chars_b,
        "minutes_a": args.minutes_a,
        "minutes_b": args.minutes_b,
        "checks_failed_a": args.checks_failed_a,
        "checks_failed_b": args.checks_failed_b,
        "regression_red_a": regression_flag(args.regression_red_a),
        "regression_red_b": regression_flag(args.regression_red_b),
        "winner": args.winner,
        "reason": args.reason,
    }
    return {key: values[key] for key in ROW_KEYS}


def validation_error(args, rows):
    """Return the one-line refusal for ``add``, or None when the row is valid."""
    pairs = {row.get("pair") for row in rows}
    workers = {row.get("worker_a") for row in rows} | {row.get("worker_b") for row in rows}
    if args.pair in pairs:
        return "pair %s is already in the ledger" % args.pair
    for worker in (args.worker_a, args.worker_b):
        if worker in workers:
            return "worker %s is already in the ledger" % worker
    if args.worker_a == args.worker_b:
        return "--worker-a and --worker-b must differ"
    if args.worker_a[:8] == args.worker_b[:8]:
        return (
            "--worker-a and --worker-b share their first 8 characters, "
            "which name the branch"
        )
    numbers = [
        "spec_chars_a",
        "spec_chars_b",
        "minutes_a",
        "minutes_b",
        "checks_failed_a",
        "checks_failed_b",
    ]
    for name in numbers:
        value = getattr(args, name)
        if value is not None and value < 0:
            return "--%s must not be negative" % name.replace("_", "-")
    if args.step_a == args.step_b:
        return "--step-a and --step-b must differ"
    if not args.reason.strip():
        return "--reason must not be empty"
    return None


def command_add(args):
    """Validate the pair and append one ledger line; return the exit code."""
    attempts = read_rows(args.ledger)
    problem = validation_error(args, attempts)
    if problem is not None:
        print(problem, file=sys.stderr)
        return 2
    path = Path(args.ledger)
    path.parent.mkdir(parents=True, exist_ok=True)
    line = json.dumps(build_row(args), ensure_ascii=False, separators=(",", ":"))
    with path.open("a", encoding="utf-8", newline="\n") as handle:
        handle.write(line + "\n")
    print("recorded pair %s" % args.pair)
    return 0


def step_text(plan_text, step):
    """Return one step's spec from a plan, prefix and outer whitespace removed."""
    lines = plan_text.splitlines()
    start = None
    for index, line in enumerate(lines):
        if line.strip() == "## Steps":
            start = index + 1
            break
    if start is None:
        return None
    end = len(lines)
    for index in range(start, len(lines)):
        if lines[index].startswith("## "):
            end = index
            break
    for index in range(start, end):
        match = STEP_LINE.match(lines[index])
        if match is None or int(match.group(1)) != step:
            continue
        collected = [lines[index]]
        for follow in range(index + 1, end):
            if STEP_LINE.match(lines[follow]) or lines[follow].startswith("## "):
                break
            collected.append(lines[follow])
        text = "\n".join(collected)
        return STEP_PREFIX.sub("", text, count=1).strip()
    return None


def command_spec_chars(args):
    """Print one step's spec length in characters; return the exit code."""
    path = Path(args.plans_dir) / ("%s.md" % args.plan_id)
    if not path.is_file():
        print("no plan file: %s" % path, file=sys.stderr)
        return 2
    text = step_text(path.read_text(encoding="utf-8"), args.step)
    if text is None:
        print("step %d not found under ## Steps in %s" % (args.step, path), file=sys.stderr)
        return 2
    print(len(text))
    return 0


def outcome_values(outcome):
    """The five outcome metrics of one worker (all None when the row is missing)."""
    if outcome is None:
        return {metric: None for metric in OUTCOME_METRICS}
    cost = outcome.get("cost_micros")
    return {
        "review_rounds": outcome.get("review_rounds"),
        "fix_rounds": outcome.get("fix_rounds"),
        "findings": outcome.get("findings"),
        "findings_high": outcome.get("findings_high"),
        "cost_usd": None if cost is None else round(cost / 1_000_000, 6),
    }


def pair_record(row, outcomes):
    """One pair's ledger fields plus every metric for both arms."""
    record = {
        "pair": row.get("pair"),
        "winner": row.get("winner"),
        "reason": row.get("reason"),
        "plan_id": row.get("plan_id"),
        "step_a": row.get("step_a"),
        "step_b": row.get("step_b"),
        "worker_a": row.get("worker_a"),
        "worker_b": row.get("worker_b"),
        "regression_red_a": row.get("regression_red_a"),
        "regression_red_b": row.get("regression_red_b"),
    }
    for arm in ("a", "b"):
        values = outcome_values(outcomes.get(row.get("worker_%s" % arm)))
        values["minutes"] = row.get("minutes_%s" % arm)
        values["checks_failed"] = row.get("checks_failed_%s" % arm)
        values["spec_chars"] = row.get("spec_chars_%s" % arm)
        for metric, value in values.items():
            record["%s_%s" % (metric, arm)] = value
    return record


def quality_no_worse(pair):
    """True when B's high findings and fix rounds are both no worse than A's."""
    high_a, high_b = pair["findings_high_a"], pair["findings_high_b"]
    fix_a, fix_b = pair["fix_rounds_a"], pair["fix_rounds_b"]
    if None in (high_a, high_b, fix_a, fix_b):
        return False
    return high_b <= high_a and fix_b <= fix_a


def summarize(pairs, excluded_count):
    """Totals, median B - A per metric, and the win counters over the pairs."""
    metrics = {}
    for metric in METRICS:
        key_a, key_b = "%s_a" % metric, "%s_b" % metric
        a_values = [pair[key_a] for pair in pairs if pair[key_a] is not None]
        b_values = [pair[key_b] for pair in pairs if pair[key_b] is not None]
        diffs = [
            pair[key_b] - pair[key_a]
            for pair in pairs
            if pair[key_a] is not None and pair[key_b] is not None
        ]
        metrics[metric] = {
            "a_total": sum(a_values) if a_values else 0,
            "b_total": sum(b_values) if b_values else 0,
            "median_b_minus_a": statistics.median(diffs) if diffs else None,
        }
    return {
        "included": len(pairs),
        "excluded": excluded_count,
        "b_wins": sum(1 for pair in pairs if pair.get("winner") == "b"),
        "b_no_worse": sum(1 for pair in pairs if quality_no_worse(pair)),
        "metrics": metrics,
    }


def build_report(rows, outcomes):
    """Join ledger rows with outcome rows into pairs, exclusions and the summary."""
    pairs = []
    excluded = []
    for row in rows:
        record = pair_record(row, outcomes)
        missing = [
            row.get("worker_%s" % arm)
            for arm in ("a", "b")
            if outcomes.get(row.get("worker_%s" % arm)) is None
        ]
        if missing:
            excluded.append({"pair": record["pair"], "reason": "no outcome for %s" % missing[0]})
            continue
        pairs.append(record)
    return {
        "pairs": pairs,
        "excluded": excluded,
        "summary": summarize(pairs, len(excluded)),
    }


def format_cell(metric, value):
    """Render one metric value for the text report (``-`` when unknown)."""
    if value is None:
        return "-"
    if metric == "cost_usd":
        return "%.2f" % value
    if metric == "minutes":
        return "%.1f" % value
    return "%d" % value if float(value).is_integer() else "%.2f" % value


def print_report(report):
    """Print the Markdown table, the excluded pairs and the summary block."""
    print(TABLE_HEADER)
    print(TABLE_RULE)
    for pair in report["pairs"]:
        cells = [str(pair["pair"]), str(pair["winner"])]
        for metric in METRICS:
            cells.append(
                "%s/%s"
                % (
                    format_cell(metric, pair["%s_a" % metric]),
                    format_cell(metric, pair["%s_b" % metric]),
                )
            )
        print("| %s |" % " | ".join(cells))
    for entry in report["excluded"]:
        print("excluded: %s (pair %s)" % (entry["reason"], entry["pair"]))
    summary = report["summary"]
    total = summary["included"]
    print()
    print("pairs included: %d, excluded: %d" % (summary["included"], summary["excluded"]))
    print("B wins: %d of %d" % (summary["b_wins"], total))
    for metric in METRICS:
        entry = summary["metrics"][metric]
        print(
            "%s: A %s, B %s, median B-A %s"
            % (
                metric,
                format_cell(metric, entry["a_total"]),
                format_cell(metric, entry["b_total"]),
                format_cell(metric, entry["median_b_minus_a"]),
            )
        )
    print("B no worse on quality: %d of %d" % (summary["b_no_worse"], total))


def command_report(args):
    """Print the A/B report; return the exit code."""
    rows = read_rows(args.ledger)
    if not rows:
        print("no pairs yet")
        return 0
    report = build_report(rows, load_outcomes(args.log))
    if args.json_output:
        print(json.dumps(report, ensure_ascii=False, indent=2))
    else:
        print_report(report)
    return 0


def parse_args(argv=None):
    """Parse the command line (the paths default to this checkout and the log)."""
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument(
        "--ledger", default=str(DEFAULT_LEDGER), help="the A/B ledger (JSONL)"
    )
    common.add_argument(
        "--log", default=str(DEFAULT_LOG), help="Mnemo's dispatch routing log (JSONL)"
    )

    parser = argparse.ArgumentParser(
        description="Record paired full-vs-lean spec runs and report the comparison."
    )
    commands = parser.add_subparsers(dest="command", required=True)

    add_parser = commands.add_parser("add", parents=[common], help="append one pair")
    add_parser.add_argument("--pair", required=True, help="pair id, e.g. p01")
    add_parser.add_argument("--plan-id", required=True, help="the plan both steps live in")
    add_parser.add_argument("--step-a", type=int, required=True, help="the full-spec step")
    add_parser.add_argument("--step-b", type=int, required=True, help="the lean-spec step")
    add_parser.add_argument("--worker-a", required=True, help="the full-spec worker id")
    add_parser.add_argument("--worker-b", required=True, help="the lean-spec worker id")
    add_parser.add_argument("--spec-chars-a", type=int, required=True, help="spec A's length")
    add_parser.add_argument("--spec-chars-b", type=int, required=True, help="spec B's length")
    add_parser.add_argument("--winner", choices=["a", "b"], required=True, help="the kept arm")
    add_parser.add_argument("--reason", required=True, help="why that arm won")
    add_parser.add_argument("--project", default="Mnemo", help="project name (default Mnemo)")
    add_parser.add_argument("--minutes-a", type=float, default=None, help="wall minutes of A")
    add_parser.add_argument("--minutes-b", type=float, default=None, help="wall minutes of B")
    add_parser.add_argument(
        "--checks-failed-a", type=int, default=0, help="failed check runs on A (default 0)"
    )
    add_parser.add_argument(
        "--checks-failed-b", type=int, default=0, help="failed check runs on B (default 0)"
    )
    add_parser.add_argument(
        "--regression-red-a",
        choices=["yes", "no"],
        default=None,
        help="A's regression test went red without the fix (omitted: no test)",
    )
    add_parser.add_argument(
        "--regression-red-b",
        choices=["yes", "no"],
        default=None,
        help="B's regression test went red without the fix (omitted: no test)",
    )
    add_parser.set_defaults(handler=command_add)

    chars_parser = commands.add_parser(
        "spec-chars", parents=[common], help="count one step's spec characters"
    )
    chars_parser.add_argument("--plan-id", required=True, help="the plan id (its file name)")
    chars_parser.add_argument("--step", type=int, required=True, help="the step number")
    chars_parser.add_argument(
        "--plans-dir", default=str(DEFAULT_PLANS), help="folder holding the plan files"
    )
    chars_parser.set_defaults(handler=command_spec_chars)

    report_parser = commands.add_parser("report", parents=[common], help="print the comparison")
    report_parser.add_argument("--json", dest="json_output", action="store_true",
                               help="print one JSON object instead of the table")
    report_parser.set_defaults(handler=command_report)

    return parser.parse_args(argv)


def main(argv=None):
    """Run the chosen subcommand and return its exit code."""
    args = parse_args(argv)
    return args.handler(args)


if __name__ == "__main__":
    sys.exit(main())
