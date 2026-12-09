# Lean vs full step specs for high-tier (Opus) workers — report

**Recommendation: keep full specs.** The user ended the experiment on 2026-12-08, after one pair, and took it as evidence against lean specs. Mnemo's behaviour and the mnemo-plan skill's step-spec rules stay unchanged.

## Design

Each pair is one real high-tier change, implemented twice by two Opus agent workers in their own worktrees.

- **Arm A (full spec):** the step spec the mnemo-plan skill asks for: intent, files and contracts, rules and edge cases, traps, named tests, done checklist.
- **Arm B (lean spec):** intent, files, contracts, acceptance and checks only.

Both arms shared the plan context. The winner was decided by first-review findings, then fix rounds, then cost, and a tie went to B. During pair p01 one more rule was settled: an arm that is not clean after its 2 allowed fix rounds loses the pair.

## Pair p01: optional OS keychain for endpoint API keys

From `python scripts/spec_ab.py report` (each cell is A / B):

| Metric | Result (A / B) |
| --- | --- |
| Winner | A |
| Review rounds | 2 / 3 |
| Fix rounds | 1 / 2 |
| Findings, all reviews | 7 / 7 |
| High findings | 3 / 4 |
| Worker cost ($) | 16.99 / 17.37 |
| Minutes | 44.4 / 41.1 |
| Failed check runs | 1 / 1 |
| Spec chars | 10276 / 1365 |

- **First review:** A had 7 findings and B had 6.
- **A:** clean after one fix round, then merged.
- **B:** its round-1 fix added a cache that skipped the keychain write whenever the cached value matched. If a second instance had already deleted the item, a later switch to the keychain committed a reference with no item behind it. The plain-text key was then gone.
  - A's spec carried the rule that a skip also requires the on-disk reference, and A followed it.
  - B's finding was still open after its two fix rounds, so B lost the pair.

## What the full spec bought

- **Persistence and concurrency rules:** write-before-clear, undo on failure, no lock held across OS calls, case handling. These are where the lean arm went wrong. On this change the rules prevented a data-loss bug.
- **Cost:** the same worker cost, so a lean spec saves only the lead's spec-writing time. Here that is about 8.9K chars of spec per step.

## Limits

- One pair only (the planned range was 6–8).
- The reviewer was not blinded to the arms.
- The change was security- and persistence-heavy, which favours an explicit-rules spec more than a UI or refactoring step would.

## Reopening

The tooling stays in place: `scripts/spec_ab.py` (`add`, `report`) and the ledger `.coding/experiments/spec_ab.jsonl`, joined with the machine routing log's outcome rows.
