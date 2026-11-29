+++
title = "read-only git status in a shared worktree uses --no-optional-locks"
created = "2026-11-28"
evidence = "remote::repo::tests::listing_never_writes_a_pools_index; agent_retry_after_busy_slots_stays_an_agent flake on 2026-11-27"
+++

A plain `git status` takes the worktree's index.lock so it can write back a refreshed index. If code runs a read-only status in a worktree that another task may be changing, without holding that worktree's lock, the other task's `reset --hard` or `checkout -B` fails under load with "index.lock': File exists". Example: the remote node's checkout.list and repo.tip in src/remote/repo.rs racing a prepare. For such reads use `git --no-optional-locks status --porcelain`. To diagnose: `git worktree add` gives a new admin dir a fresh name, adding a counter when the name is taken, so a lock inside a freshly named admin dir comes from a concurrent process, not a leftover. Deterministic test: give a tracked file a newer mtime without changing its content, run the read, and assert the index file is byte-identical.
