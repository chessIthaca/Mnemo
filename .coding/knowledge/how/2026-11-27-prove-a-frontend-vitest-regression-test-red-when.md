+++
title = "prove a frontend (vitest) regression test red when team_prove_regression is inconclusive"
created = "2026-11-27"
evidence = "plan d54b5430's 'opens with the saved project context and rules' was proven this way on 2026-11-27 after the automatic proof returned inconclusive"
+++

team_prove_regression runs the Rust test runner only, so a bug_fixing plan whose regression test is a vitest title in mnemo2/src always comes back "inconclusive: the regression test ... was not found". Prove it by hand in the worker's checkout while it is idle: copy the fixed source file aside, write the pre-fix version over it with `git show <base>:<path> > <path>`, run `npx vitest run <test file> -t "<exact title>"` from mnemo2/ and confirm it fails, then restore with `git checkout -- <path>` and confirm `git status` is clean. Record the result with team_check name "regression test fails without the fix" (detail: base commit, command, outcome) and close the 'regression-proof-inconclusive' finding with team_resolve_finding status fixed and the same evidence; team_merge then accepts it. Use absolute paths: a `cd` into the worker checkout inside a Bash call can move the shell's working directory.
