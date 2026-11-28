+++
title = "an agent worker that lands outside its pool: Claude Code's 2 s git check, a refused launch, or a stale helper"
created = "2026-11-23"
evidence = "Observed 2026-11-23 with a Nov 16 helper in the cache copy; scripts/install-mnemo2-mcp.test.mjs. 2026-11-28 (plan 471525a2): Claude Code 2.1.330 binary (rev-parse with timeout V=2000), git timings under load, hooks_tests worktree_create_answers_only_once_git_can_verify_the_pool, team tests a_relaunch_after_a_refused_launch_gets_the_pool and a_fallback_agent_worktree_is_folded_into_the_worker_branch"
+++

Main cause since 2026-11-27: after the WorktreeCreate hook answers, Claude Code checks the folder's git identity before adopting it. It runs `git rev-parse --absolute-git-dir --show-toplevel --git-common-dir` in the folder and in the protected main checkout, with a hard 2000 ms timeout. When other work loads git (for example another pool's test suite running dozens of git processes), one git start takes 1.3-2 s. The check then times out and Claude Code refuses the launch with "git could not be run to resolve it" or "the protected checkout ... has git metadata that could not be resolved".

What Mnemo does about it:
- The hook runs that same check in the answered folder and the main checkout. It answers once both pass in under 1 s, waiting at most 20 s; after that it answers anyway with the reason on stderr.
- A refused launch has already been registered by `/lead/worktree-claim`. The retry used to get `{"fallback": true}` and land in `.claude/worktrees/agent-<id>` on `worktree-agent-<id>`. Now a claim hands the pool to the relaunch while the registered agent's transcript does not exist or holds no line. An agent with a written transcript keeps its pool, so two agents never share one.
- If an agent still ends up outside its pool, `team_agent_started` says so (it reads the transcript's `cwd`). When that agent finishes, Mnemo fast-forwards its commits onto the worker's branch, but only on a clean fast-forward, and removes the stray worktree and its branch. Otherwise it sends the lead a notice and forces nothing.

Older cause: Claude Code runs the mnemo plugin's hooks from its installed copy under ~/.claude/plugins/cache/mnemo/mnemo/<version>. A helper too old to know `worktree-create` prints its usage text, and Claude Code falls back silently. `scripts/install-mnemo2-mcp.mjs`, run by the rebuild script, refreshes that copy's bin. Quick check: pipe `{}` into `<copy>/bin/mnemo2-mcp worktree-create`; it must answer "unusable worktree name ''".

Manual recovery, when Mnemo reports a fold it could not do: bring the agent's commits onto the worker's branch in its pool (merge --ff-only or cherry-pick), then call team_agent_done if the run is not finished yet, review and merge as usual, and remove the stray Claude worktree and its branch.
