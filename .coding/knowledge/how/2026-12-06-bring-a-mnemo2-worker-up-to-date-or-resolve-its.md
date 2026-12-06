+++
title = "bring a Mnemo2 worker up to date or resolve its merge conflict (team_integrate)"
supersedes = "2027-01-11-resolve-a-mnemo2-worker-merge-conflict-when-the"
created = "2026-12-06"
evidence = "team_integrate host tool in src-tauri/src/mnemo2/team/lead_tools.rs; external-lead spec requirement 'TeamManager integrates branches into workers'"
+++

Workers can't merge: the worker git gate refuses merge, rebase, switch, push and branch deletion ("TeamManager owns branches and integration"). When a worker needs the lead branch's newer commits (it asks for a merge, or team_status/team_merge reports stale_base and the commits matter), the lead calls team_integrate {worker_id, branch: <lead branch>}. TeamManager merges that branch into the worker's branch in its checkout, and the worker hears about it with its next message. For an agent worker, pass on the note in the result. A conflict aborts cleanly and lists the files. Then tell the worker which files conflict and what landed, and integrate again after it adapts. The merge commit is a new tip, so checks and review start over. Last resort, only if integration keeps conflicting: dispatch a fresh worker on the step (it forks from the current lead tip) and replay the reviewed commit with git cherry-pick --no-commit. Avoid conflicts upfront by merging one of two steps that edit nearby lines before dispatching the other.
