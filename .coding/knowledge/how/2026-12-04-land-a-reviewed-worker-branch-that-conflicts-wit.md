+++
title = "land a reviewed worker branch that conflicts with the lead branch"
created = "2026-12-04"
evidence = "OpenSpec hygiene plan, steps 5 and 8 landed by replay; the close said \"step 5 is not done\" until it was ticked by hand."
+++

Mnemo workers cannot merge or rebase, and team_merge halts on conflict. When a reviewed worker's branch conflicts with the lead tip (typically parallel steps sharing plan_board.rs or archive.rs), stop it and dispatch a replay worker (trivial/routine tier) on the same plan step. Its brief says: from the lead tip, run `git cherry-pick --no-commit <old worker's commits>`, resolve the conflicts keeping both sides' intent, then commit as "<subject> (replay of step N on the lead tip)". Review the replay against the original reviewed diff, not from scratch, then merge normally. Trap: a replay can land a step's code while that step's box stays unticked. Tick it with plan_step_done, naming the replay commit, or the plan won't close. team_integrate is the alternative only when the worker itself can resolve the merge.
