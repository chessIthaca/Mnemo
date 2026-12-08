+++
title = "run a paired full-vs-lean spec test on a high-tier step"
created = "2026-12-08"
evidence = "The user chose paired runs on 2026-12-08. scripts/spec_ab.py was merged with 10 passing tests. The first pair was dispatched on the keychain plan."
sources = ["file:scripts/spec_ab.py", "plan:79652711", "plan:0e0f44ec"]
commit = "b6f5bd91663b728ce9ae6600c32891a82cf74627"
status = "superseded"
+++

While the lean-vs-full spec experiment is open, a fresh high-tier (Opus agent) step can be run twice:
- Put two adjacent plan steps on the same files: A is the full mnemo-plan spec (intent, contracts, rules, traps, named tests, done checklist). B is lean: intent, files, contracts other code depends on, acceptance, verify command.
- User-settled decisions go in the plan context, which both arms see. Contracts go in Interfaces. The lead's how-to guidance goes only in A.
- Record a plan interface naming every shared path, saying it is a paired run and only one branch merges. Without it the board refuses the second dispatch.
- Dispatch both on tier high with the same review_risk and the one-line brief "Implement your step." Worker ids are xa<NN><name> / xb<NN><name>, so the first 8 characters (the branch name) differ. Launch A's agent before dispatching B: Mnemo refuses a second agent dispatch while one waits for its launch.
- Review both unanchored, alternating which goes first; run team_run_checks on both; allow at most 2 fix rounds each.
- The winner has fewer first-review findings, then fewer fix rounds, then lower cost; a tie goes to B. Merge the winner, team_stop the other, and plan_step_done its step as "paired run: discarded variant".
- Record the pair with `python scripts/spec_ab.py add` (spec lengths via `spec_ab.py spec-chars`). `spec_ab.py report` joins the ledger (.coding/experiments/spec_ab.jsonl) with the outcome rows in ~/.mnemo/laya/training/dispatch_routing.jsonl.
- Stop at 8 pairs, or at 4 if B has a high finding A did not in 3 of 4.

Amended 2026-12-08: Rule added after the first pair: an arm that is not clean after its 2 allowed fix rounds loses, whatever its first-review finding count. The first-review tiebreak applies only between arms that both reached a clean review. Practical costs:
- Every fix round of a high-risk arm needs a fresh audit at the new tip before team_review accepts it. team_audit_dispatch continues the earlier audit agent with a new reviewer_id, and an id whose first 8 characters match an existing branch is refused, so use short distinct ids such as reXa01k2.
- Adjudicate both arms by one standard: a residual accepted for one arm is accepted for the other, and a gap flagged in one arm's code is flagged in the other's.
- Record each pair with `python scripts/spec_ab.py add`. The minutes are agent active time summed over the first run and every fix round.
