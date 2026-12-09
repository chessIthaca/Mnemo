+++
title = "DECISION: high-tier (Opus) workers keep full step specs; lean specs were tried and rejected"
supersedes = "2026-12-08-run-a-paired-full-vs-lean-spec-test-on-a-high-ti"
created = "2026-12-08"
evidence = "The user said so on 2026-12-08 after pair p01: \"we take that as evidence against leaner specs\". `python scripts/spec_ab.py report`: B wins 0 of 1, B no worse on quality 0 of 1."
sources = ["file:.coding/experiments/spec_ab.jsonl", "file:scripts/spec_ab.py", "file:.coding/analysis/spec-ab-report.md"]
commit = "b85970190e95a0e5519d7255c0628084a002524c"
+++

High-tier steps, including Opus agent workers, are written as full specs per the mnemo-plan skill: intent, files and contracts, rules and edge cases, traps, named tests, done checklist. The lean variant was tried in a paired run on 2026-12-08: the same change written twice, by two Opus workers. The lean variant had intent, files, contracts, acceptance and checks only, and no rules, traps, test names or checklist. The user ended the experiment after that one pair and took it as evidence against lean specs.

What decided it: the OS-keychain change for endpoint API keys. The lean arm had one fewer finding at first review (6 vs 7) and was 3 min faster. But after both allowed fix rounds it still had an open high-severity key-loss bug: a cached-value write-skip let a keychain reference be committed with no item behind it. The full spec's rules had excluded that. The full arm was clean after one fix round. Worker cost was equal ($16.99 full vs $17.37 lean). So the shorter spec (1.4K vs 10.3K chars) saved only the lead's writing time, and it cost correctness on a persistence change.

Limits: one pair, and an unblinded reviewer. If the question comes back, the tooling still exists: `python scripts/spec_ab.py add|report` over `.coding/experiments/spec_ab.jsonl` plus the machine routing log's outcome rows. The rule that an arm not clean after 2 fix rounds loses the pair still applies.
