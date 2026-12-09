A pool checkout that no worker record holds but is still on a Mnemo agent branch is given back to the pool before the next dispatch and when idle pools are trimmed. Its build caches and its branch are kept. This happens once the pool has had no Git activity for an hour and has no uncommitted work. Such a pool with uncommitted work is left alone and named to the lead once.

ROOT CAUSE. `pool_is_free` (src/app/worktrees.rs ~548) refuses any pool whose HEAD is on a branch ("pool is on branch {branch}"). Only the release paths ever detach a pool, and all of them start from a worker record whose `worktree` is that pool:
- `release_pool_checkout` (~1457)
- `discard_and_release_pool_checkout` (~1503)
- `TeamRuntime::release_idle_checkouts` (src-tauri/src/mnemo2/team.rs ~590)

When the record is gone, nothing ever detaches the pool. That happens after a lost or zeroed ledger, a crash between the merge and the release, or a deleted worker whose release failed. Then:
- `provision_pool_checkout_impl` (~586-699) skips the pool and creates pool-<max+1>;
- `trim_pool_checkouts_impl` (~741) skips it too, so the soft cap never removes it.

The held list is authoritative. There is one Mnemo2 instance per project, and `held_checkouts()` (team.rs ~572) lists every record with a non-empty `worktree`.

THE FIX (decided). Reclaim, never discard.

A pool counts as an ORPHAN when all of these hold:
- no held path is it;
- git registers it (`ensure_registered_pool_checkout`);
- its HEAD is on a branch starting with `wt/agent-` (the `agent_branch` naming, ~82).

An orphan is reclaimed with `git.switch_detach(pool, None)` only when BOTH of these hold:
- (a) No Git activity for `ORPHAN_POOL_MIN_IDLE` (1 hour). Activity is the newest modified time of `HEAD` and `logs/HEAD` in the worktree's admin dir, which is the path on the `gitdir: ` line of the pool's `.git` file. A commit or checkout in the pool appends to that `logs/HEAD`. The `index` is deliberately NOT used, because Mnemo's own `git status` can rewrite it and would keep resetting the clock. Missing files are skipped, and no readable file at all counts as recent. This guards an agent worker that is still running after its record was lost.
- (b) No uncommitted or untracked work (`is_dirty(.., Untracked::All)`, which already ignores build caches). Check it AFTER (a).

What a reclaim leaves alone, and what follows it:
- The branch ref is NEVER deleted, moved, reset or cleaned. Its commits stay reachable, so a reclaim loses nothing.
- After a reclaim the existing flows continue unchanged. Provisioning claims the pool, re-checks it and reuses it with its warm `target/`. Trimming removes it when it is above the slot count.
- An orphan with uncommitted work is left exactly as it is. The lead is told once per (pool, branch) per runtime with a notice; stderr alone never reached anyone.
- Pools on other branch names, detached pools, held pools and claimed pools are untouched.

CONSTRAINTS.
- Find code with Mnemo's search, search_read, graph_search and graph_context, not grep.
- Both crates deny warnings, and clippy must stay clean.
- The lock order stays `merge_lock -> checkout_pool_lock`.
- Nothing new runs a size scan or a recursive delete under a lock.
- Every existing pool test keeps passing unchanged.

REGRESSION TEST: `an_orphaned_pool_left_on_its_branch_is_reclaimed_and_reused`, in src/app/worktrees.rs's `mod tests`. These tests use real git in temp repos. The test uses only `provision_agent_checkout` and std, so it compiles on today's code:
1. Provision worker aaaaaaaa1111 (pool-1, branch wt/agent-aaaaaaaa), and commit one file on that branch in pool-1.
2. Do NOT release it: the record is lost.
3. Backdate pool-1's admin `HEAD` and `logs/HEAD` by 2 hours (`std::fs::File::options().write(true).open(..)?.set_modified(..)`).
4. Provision worker bbbbbbbb2222 with `held` empty.

It must get pool-1 back, on wt/agent-bbbbbbbb, and wt/agent-aaaaaaaa must still resolve to its commit. Today the second provision creates pool-2, so the `pool_index == Some(1)` assertion fails.

COMMANDS.
- `cargo test -p mnemo --lib app::worktrees`
- `cargo test -p mnemo-app --lib -- mnemo2::team::tests::agent_dispatch_tests --include-ignored`
- `cargo clippy --workspace --all-targets`
- run_checks
