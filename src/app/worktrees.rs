// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Git worktree provisioning for Mnemo2 team workers.
//!
//! Two concurrent agents cannot share one working tree — each dispatched
//! worker gets its own linked worktree at `<main_root>/.worktrees/agent-<id8>`
//! on its own `wt/agent-<id8>` branch, forked from the lead's current
//! working-branch tip (not from `main`) so the worker starts from the work
//! the lead is building on.
//!
//! The branch is the worker's audit trail and the head the lead reviews and
//! merges: [`remove_agent_worktree`] drops only the checkout and KEEPS the
//! branch, while [`rollback_agent_worktree`] undoes a worker that never got
//! going (untouched checkout, branch still at its dispatch tip).
//!
//! New workers land in POOL CHECKOUTS instead of throw-away folders: fixed
//! `<main_root>/.worktrees/pool-<n>` folders that are REUSED across workers
//! so `target/`, `node_modules/` and the per-checkout code graph stay warm
//! (a fresh folder recompiles the workspace from scratch on every dispatch;
//! Cargo keys its local crates by source path). [`provision_pool_checkout`]
//! hands out the lowest free pool — registered, on a detached HEAD, clean
//! and held by no live record — and [`release_pool_checkout`] detaches a
//! finished worker's checkout instead of deleting it: the folder and its
//! caches survive, and the branch becomes deletable. A pool whose record was
//! LOST (a zeroed ledger, a crash between a merge and its release) used to sit
//! on its old `wt/agent-` branch forever: [`provision_pool_checkout`] skipped it
//! and [`trim_pool_checkouts`] never trimmed it. Such a pool is now RECLAIMED —
//! [`reclaim_orphan_pool`] detaches it, keeping the branch and every commit on
//! it — once it has had no Git activity for [`ORPHAN_POOL_MIN_IDLE`] and carries
//! no uncommitted work, so the next dispatch reuses it warm. One that is dirty
//! is left exactly as it is and [`orphan_pools_with_work`] names it to the lead
//! once. A free pool whose
//! `target/` outgrows [`POOL_TARGET_TRIM_CAP_BYTES`] loses only the caches
//! cargo cannot reuse for the next worker — incremental state, stale coverage
//! output and killed tests' temp dirs ([`spawn_pool_target_cache_trim`]) — so
//! the warm caches survive while the disk does not grow without bound. The
//! `agent-<id8>` functions stay for worker records dispatched before pool
//! checkouts existed; their recorded `worktree` paths keep today's semantics.
//!
//! Every checkout Mnemo prepares also writes the offscreen browser's
//! screenshot folder into the repository's SHARED exclude file
//! ([`ensure_screenshot_exclude`]): a worker's PNGs are untracked, and git
//! must not report them as dirty checkout state. A project's `.gitignore` is
//! never touched, and an exclude only covers untracked paths — a tracked
//! screenshot stays tracked.
//!
//! Every git call goes through the [`Git`] seam the caller passes (plan
//! 347f4f78): production passes [`crate::project::git_seam::CliGit`], logic
//! tests an in-memory fake. Unlike the rest of `git_ops`, the tests here use
//! REAL git in tempdir repos — worktrees are filesystem-level (a linked
//! worktree is a real directory with a real checkout + `.git` file), and
//! these tests are the pool semantics the fake is checked against.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::project::git_seam::{Clean, Git, MergeOutcome, Untracked};

/// `git rev-parse --verify <rev>^{commit}`: the commit `rev` names, or an
/// error naming the unknown revision.
async fn verify_commit(git: &dyn Git, root: &Path, rev: &str) -> Result<String, String> {
    git.resolve(root, rev)
        .await?
        .ok_or_else(|| format!("git rev-parse --verify {rev} failed: unknown revision"))
}

/// Whether `checkout` has uncommitted or untracked work (`git status
/// --porcelain`, with `-uall` for [`Untracked::All`]).
async fn is_dirty(git: &dyn Git, checkout: &Path, untracked: Untracked) -> Result<bool, String> {
    Ok(!git.status(checkout, untracked).await?.is_empty())
}

/// The worktree root: `<main_root>/.worktrees` (gitignored — see the
/// `.gitignore` entry).
fn worktrees_dir(main_root: &Path) -> PathBuf {
    main_root.join(".worktrees")
}

/// The 8-char agent-id prefix for a Mnemo2 team worker. Unique per worker
/// in practice (UUID prefixes), and a collision fails loudly at provision.
pub fn agent_short_id(agent_id: &str) -> String {
    agent_id.chars().take(8).collect()
}

/// The branch for one Mnemo2 team worker: `wt/agent-<id8>`, forked from the
/// lead's current branch tip (not from `main`) so the worker starts from the
/// work the lead is building on.
pub fn agent_branch(agent_id: &str) -> String {
    format!("wt/agent-{}", agent_short_id(agent_id))
}

/// The current branch of `main_root` — the lead's working-branch tip that a
/// new worker forks from. A detached HEAD is refused: a worker must have a
/// branch to fork and to land back onto.
pub async fn current_branch(git: &dyn Git, main_root: &Path) -> Result<String, String> {
    match git.current_branch(main_root).await? {
        Some(branch) if !branch.is_empty() => Ok(branch),
        _ => Err("the project is on a detached HEAD; check out a branch first".to_string()),
    }
}

/// Provision a linked worktree for one Mnemo2 team worker, on its own branch
/// forked from `base_ref` (the lead branch tip). Returns
/// `(worktree_root, branch)` at `<main_root>/.worktrees/agent-<id8>`.
///
pub async fn provision_agent_worktree(
    git: &dyn Git,
    main_root: PathBuf,
    agent_id: String,
    base_ref: String,
) -> Result<(PathBuf, String), String> {
    let short = agent_short_id(&agent_id);
    let branch = agent_branch(&agent_id);
    let worktree =
        provision_worktree_impl(git, &main_root, &format!("agent-{short}"), &branch, &base_ref)
            .await?;
    Ok((worktree, branch))
}

/// Shared worktree provisioning: create `<main_root>/.worktrees/<dir_name>`
/// on a new `branch` forked from `base_ref`. `-b` refuses an existing branch
/// name, so two agents can never share a branch.
async fn provision_worktree_impl(
    git: &dyn Git,
    main_root: &Path,
    dir_name: &str,
    branch: &str,
    base_ref: &str,
) -> Result<PathBuf, String> {
    if base_ref.trim().is_empty() {
        return Err("worktree base ref is empty".to_string());
    }
    // Fail before creating the worktree when the base ref is unknown — the
    // caller gets a clear base-ref error instead of a half-provisioned tree.
    verify_commit(git, main_root, base_ref).await?;
    let worktree = worktrees_dir(main_root).join(dir_name);
    worktree.to_str().ok_or("non-UTF-8 worktree path")?;
    git.worktree_add(main_root, &worktree, Some(branch), base_ref)
        .await?;
    ignore_screenshots(git, &worktree).await;
    Ok(worktree)
}

// ===========================================================================
// Shared Git exclude — screenshots never dirty a checkout (see the module doc)
// ===========================================================================

/// The line Mnemo appends to the repository's shared exclude file: the
/// offscreen browser writes its PNGs into `.coding/browser/screenshots/` (the
/// app crate's `SCREENSHOT_DIR`). Untracked screenshots would otherwise make a
/// worker's checkout dirty and refuse its check run, merge and release gates.
const SCREENSHOT_EXCLUDE_LINE: &str = "/.coding/browser/screenshots/";

/// Make the repository's SHARED exclude file ignore the offscreen browser's
/// screenshot folder, for `checkout_or_root` (a main checkout or any of its
/// linked worktrees).
///
/// The exclude lives at `<git common dir>/info/exclude`, one file for the
/// whole repository, so every pool checkout and legacy worktree picks it up
/// and no user project has to commit a `.gitignore` line. Idempotent: the
/// line is only appended when no existing line already equals it after
/// trimming, and it never glues itself onto a file without a trailing
/// newline. A tracked screenshot stays tracked — an exclude only covers
/// untracked paths.
pub(crate) async fn ensure_screenshot_exclude(
    git: &dyn Git,
    checkout_or_root: &Path,
) -> Result<(), String> {
    // `common_dir` answers an absolute path.
    let common = git.common_dir(checkout_or_root).await?;
    if common.as_os_str().is_empty() {
        return Err(format!(
            "git reported no common directory for {}",
            checkout_or_root.display()
        ));
    }
    let info = common.join("info");
    std::fs::create_dir_all(&info)
        .map_err(|error| format!("cannot create {}: {error}", info.display()))?;
    let exclude = info.join("exclude");
    let existing = match std::fs::read(&exclude) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("cannot read {}: {error}", exclude.display())),
    };
    if existing.as_deref().is_some_and(|text| {
        text.lines()
            .any(|line| line.trim() == SCREENSHOT_EXCLUDE_LINE)
    }) {
        return Ok(());
    }
    let mut append = String::new();
    // Keep the file's last line intact when it has no trailing newline.
    if existing
        .as_deref()
        .is_some_and(|text| !text.is_empty() && !text.ends_with('\n'))
    {
        append.push('\n');
    }
    append.push_str(SCREENSHOT_EXCLUDE_LINE);
    append.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&exclude)
        .map_err(|error| format!("cannot open {}: {error}", exclude.display()))?;
    file.write_all(append.as_bytes())
        .map_err(|error| format!("cannot write {}: {error}", exclude.display()))?;
    Ok(())
}

/// Best-effort wrapper for checkout provisioning: the exclude is a
/// convenience for the worker's clean-checkout gates, never a reason to refuse
/// a dispatch — a failure is logged and swallowed.
async fn ignore_screenshots(git: &dyn Git, checkout_or_root: &Path) {
    if let Err(error) = ensure_screenshot_exclude(git, checkout_or_root).await {
        eprintln!(
            "mnemo: could not make Git ignore the browser screenshots in {}: {error}",
            checkout_or_root.display()
        );
    }
}

/// Remove a worker's worktree WITHOUT deleting its branch — the branch
/// is the audit trail of what the worker did and the head the lead
/// reviewed or merged. Used by [`remove_agent_worktree`].
pub async fn remove_worktree_only(
    git: &dyn Git,
    main_root: PathBuf,
    worktree: PathBuf,
) -> Result<(), String> {
    remove_worktree_only_impl(git, &main_root, &worktree).await
}

/// Remove a Mnemo2 worker's worktree but KEEP its `wt/agent-*` branch: the
/// branch is the audit trail of what the worker did and the head the lead
/// reviewed or merged. Reuses [`remove_worktree_only`] so the branch survives
/// cleanup after integration.
pub async fn remove_agent_worktree(
    git: &dyn Git,
    main_root: PathBuf,
    agent_id: String,
) -> Result<(), String> {
    let worktree = worktrees_dir(&main_root).join(format!("agent-{}", agent_short_id(&agent_id)));
    remove_worktree_only(git, main_root, worktree).await
}

/// Roll back only a newly provisioned, untouched Mnemo2 worker checkout.
/// The caller must have created this exact worker ID during this dispatch.
pub async fn rollback_agent_worktree(
    git: &dyn Git,
    main_root: PathBuf,
    agent_id: String,
    base_tip: String,
) -> Result<(), String> {
    if agent_id.is_empty() || !agent_id.chars().all(|character| character.is_ascii_alphanumeric())
    {
        return Err("invalid worker identity; branch retained".to_string());
    }
    let branch = agent_branch(&agent_id);
    let worktree = worktrees_dir(&main_root).join(format!("agent-{}", agent_short_id(&agent_id)));
    if current_branch(git, &worktree).await? != branch {
        return Err("worker checkout is on an unexpected branch; branch retained".to_string());
    }
    if is_dirty(git, &worktree, Untracked::All).await? {
        return Err("worker checkout has uncommitted work; branch retained".to_string());
    }
    let reference = format!("refs/heads/{branch}");
    if verify_commit(git, &main_root, &reference).await? != base_tip {
        return Err("worker branch advanced after dispatch; branch retained".to_string());
    }
    remove_worktree_only_impl(git, &main_root, &worktree).await?;
    if verify_commit(git, &main_root, &reference).await? != base_tip {
        return Err("worker branch advanced during rollback; branch retained".to_string());
    }
    git.delete_ref(&main_root, &reference, Some(&base_tip))
        .await?;
    Ok(())
}

/// The synchronous core of [`remove_worktree_only`]. Prunes stale
/// worktree metadata first (review R3-L2): a worktree whose directory
/// is already gone (deleted manually) leaves stale metadata that makes
/// the remove (and any branch delete) fail ("cannot delete branch used
/// by worktree").
async fn remove_worktree_only_impl(
    git: &dyn Git,
    main_root: &Path,
    worktree: &Path,
) -> Result<(), String> {
    worktree.to_str().ok_or("non-UTF-8 worktree path")?;
    let _ = git.worktree_prune(main_root).await;
    Ok(git.worktree_remove(main_root, worktree).await?)
}

// ===========================================================================
// Pool checkouts — fixed, reused folders (see the module doc)
// ===========================================================================

/// The pool checkout directory name for pool index `n`: `pool-<n>` —
/// decimal, no leading zeros, starting at 1. A pool keeps the SAME absolute
/// path across workers, which is what makes its build caches and code graph
/// reusable.
pub fn pool_checkout_name(n: u32) -> String {
    format!("pool-{n}")
}

/// The pool index encoded in a checkout path: `Some(n)` only for a direct
/// child of a `.worktrees` directory named exactly `pool-<n>` (decimal, no
/// leading zero, `n` ≥ 1). Everything else — `pool-0`, `pool-01`, `pool-x`,
/// `poolx-1`, a `pool-1` under any other parent — is `None` and never
/// treated as a pool.
pub fn pool_index(path: &Path) -> Option<u32> {
    let name = path.file_name()?.to_str()?;
    let digits = name.strip_prefix("pool-")?;
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let parent = path.parent()?.file_name()?.to_str()?;
    if parent != ".worktrees" {
        return None;
    }
    digits.parse().ok()
}

/// Whether `path` names a pool checkout — `pool-<n>` directly under
/// `.worktrees`. A record's `worktree` value decides its checkout kind: a
/// pool path takes the reuse-and-release path here, a legacy
/// `.worktrees/agent-<id8>` path keeps today's remove-and-keep-branch
/// semantics.
pub fn is_pool_checkout(path: &Path) -> bool {
    pool_index(path).is_some()
}

/// Normalize a checkout path for comparison: canonicalize its PARENT and
/// re-join the file name, so a symlink or junction at the final component is
/// never followed (mirrors the team module's legacy-checkout
/// `normalized_checkout_path`). The lib crate does not depend on `dunce`,
/// so this uses [`std::fs::canonicalize`] on BOTH sides of every
/// comparison: Windows' verbatim `\\?\` prefix cancels out, and a path whose
/// parent cannot be resolved keeps its literal spelling and compares
/// unequal to every resolved path (a missing path counts as different).
fn normalized_checkout_path(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .unwrap_or_else(|_| parent.to_path_buf())
            .join(name),
        _ => path.to_path_buf(),
    }
}

/// Compare two checkout paths as the team module does for legacy checkouts:
/// normalized, and case-insensitive on Windows (git may print a path with
/// different case or separators than the filesystem reports). Never follows
/// a link at the final component.
fn same_checkout_path(left: &Path, right: &Path) -> bool {
    let left = normalized_checkout_path(left);
    let right = normalized_checkout_path(right);
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
            == right
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase()
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

/// Whether `metadata` describes a symlink or junction — a pool path that is
/// a link is refused rather than followed (mirrors the team module's legacy
/// checkout guard). Windows junctions do not always report `is_symlink()`,
/// so the reparse-point attribute is checked as well.
#[cfg(windows)]
pub fn is_link_or_junction(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
}

/// Whether `metadata` describes a symlink — a pool path that is a link is
/// refused rather than followed.
#[cfg(not(windows))]
pub fn is_link_or_junction(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// Every checkout git has registered for the main repo — one
/// `git worktree list --porcelain -z` run, NUL-delimited (paths may contain
/// newlines, so the line-oriented form is not safe).
async fn registered_worktrees(git: &dyn Git, main_root: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(git
        .worktrees(main_root)
        .await?
        .into_iter()
        .map(|entry| entry.path)
        .collect())
}

/// A held pool claim; dropping it releases the cross-instance reservation.
struct PoolClaim {
    path: PathBuf,
}

impl Drop for PoolClaim {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whether a claim's recorded process is still alive. An unreadable claim is
/// an error (and therefore skipped); an absent or malformed pid has no live
/// owner to protect and can become stale by age.
fn claim_owner_alive(claim: &Path) -> Result<bool, String> {
    let contents = std::fs::read_to_string(claim)
        .map_err(|error| format!("cannot read {}: {error}", claim.display()))?;
    let Some(pid) = contents
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid != 0)
    else {
        return Ok(false);
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: fixed query flags, no handle inheritance; close every handle.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            // Only "no such process" proves the owner is gone; any other
            // refusal (access denied, ...) fails closed and counts as live.
            // SAFETY: reads this thread's last-error value, set by OpenProcess.
            let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            return Ok(error != windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER);
        }
        let mut exit_code = 0;
        // SAFETY: the handle is valid and outlives this query.
        let probed = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        // SAFETY: the handle is no longer used.
        unsafe { CloseHandle(handle) };
        // A failed query also fails closed; only a real exit code means gone.
        Ok(probed == 0 || exit_code == STILL_ACTIVE as u32)
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("ps")
            .arg("-p")
            .arg(pid.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .map_err(|error| format!("cannot probe claim owner {pid}: {error}"))
    }
}

/// Claim a free pool across Mnemo instances. Only a claim older than ten
/// minutes whose recorded owner is no longer alive is stale; a fresh claim,
/// a live owner, or an unreadable/future-dated claim skips the pool. A stale
/// claim is removed and creation retried exactly once.
fn acquire_pool_claim(pool: &Path) -> Result<Option<PoolClaim>, String> {
    let claim = pool.with_file_name(format!(
        "{}.claim",
        pool.file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("{} has no pool file name", pool.display()))?
    ));
    for attempt in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&claim)
        {
            Ok(mut file) => {
                if let Err(error) = writeln!(file, "{}", std::process::id()) {
                    drop(file);
                    let _ = std::fs::remove_file(&claim);
                    return Err(format!("cannot write {}: {error}", claim.display()));
                }
                return Ok(Some(PoolClaim { path: claim }));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale = if attempt == 0 {
                    let modified = std::fs::metadata(&claim)
                        .and_then(|metadata| metadata.modified())
                        .map_err(|error| format!("cannot inspect {}: {error}", claim.display()))?;
                    let aged = modified
                        .elapsed()
                        .map(|age| age > std::time::Duration::from_secs(600))
                        .unwrap_or(false);
                    aged && !claim_owner_alive(&claim)?
                } else {
                    false
                };
                if !stale {
                    return Ok(None);
                }
                std::fs::remove_file(&claim)
                    .map_err(|error| format!("cannot remove stale {}: {error}", claim.display()))?;
            }
            Err(error) => {
                return Err(format!("cannot create {}: {error}", claim.display()));
            }
        }
    }
    Ok(None)
}

/// Every `.worktrees` entry named `pool-<n>`, ascending by index, with
/// whether it is a directory. An entry that merely exists but is not a
/// usable worktree still RESERVES its index — the next pool is `max+1`, so
/// no existing name is ever handed out again (see
/// [`provision_pool_checkout`]).
fn existing_pool_entries(main_root: &Path) -> Result<Vec<(u32, PathBuf, bool)>, String> {
    let worktrees = worktrees_dir(main_root);
    let entries = match std::fs::read_dir(&worktrees) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot list {}: {error}", worktrees.display())),
    };
    let mut pools = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("cannot list {}: {error}", worktrees.display()))?;
        let path = entry.path();
        if let Some(index) = pool_index(&path) {
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            pools.push((index, path, is_dir));
        }
    }
    pools.sort_by_key(|(index, _, _)| *index);
    Ok(pools)
}

/// The free-pool test [`provision_pool_checkout`] and
/// [`trim_pool_checkouts`] share: the checkout is a registered pool worktree,
/// its HEAD is detached, and it carries no uncommitted or untracked work.
/// Ignored build caches — the point of a pool — do not count as work. `Err`
/// names the first precondition that failed.
///
/// A pool still on an agent branch because no worker record held it is NOT
/// free, but it is not lost either: [`reclaim_orphan_pool`] detaches exactly
/// that case before the free test runs.
async fn pool_is_free(git: &dyn Git, main_root: &Path, pool: &Path) -> Result<(), String> {
    ensure_registered_pool_checkout(git, main_root, pool).await?;
    if let Some(branch) = git.current_branch(pool).await? {
        return Err(format!("pool is on branch {branch}"));
    }
    if is_dirty(git, pool, Untracked::All).await? {
        return Err("pool has uncommitted work".to_string());
    }
    Ok(())
}

/// How long a pool checkout that no worker record holds must have had no Git
/// activity before Mnemo gives it back from the agent branch it sits on.
///
/// A pool loses its record through a zeroed ledger, a crash between a merge and
/// its release, or a release that failed — and an agent worker left on that
/// branch can outlive the record. An hour of Git silence is what proves it is
/// gone before HEAD is moved.
pub const ORPHAN_POOL_MIN_IDLE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// When a pool checkout last saw Git activity: the newer modified time of
/// `HEAD` and `logs/HEAD` in the worktree's ADMIN directory, the path on the
/// `gitdir:` line of the pool's `.git` file. A commit or a checkout in the pool
/// appends to that reflog and rewrites HEAD.
///
/// `index` is deliberately NOT read: Mnemo's own `git status` calls rewrite it,
/// which would keep resetting the clock. A missing file is skipped; `None` when
/// `.git` is unreadable or neither file can be read — callers treat that as
/// recent.
fn pool_last_git_activity(pool: &Path) -> Option<std::time::SystemTime> {
    let text = std::fs::read_to_string(pool.join(".git")).ok()?;
    // Windows may write the gitdir with forward slashes; `PathBuf` normalizes
    // the separators and joins a relative path under the pool.
    let admin = PathBuf::from(
        text.lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))?
            .trim(),
    );
    let admin = if admin.is_absolute() {
        admin
    } else {
        pool.join(admin)
    };
    let mut newest: Option<std::time::SystemTime> = None;
    for path in [admin.join("HEAD"), admin.join("logs").join("HEAD")] {
        if let Ok(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()) {
            newest = Some(newest.map_or(modified, |newest| newest.max(modified)));
        }
    }
    newest
}

/// Take a pool checkout back from the agent branch it was left on, so the next
/// dispatch reuses it warm (or the trim removes it). The caller has already
/// established that no worker record holds the pool.
///
/// It reclaims ONLY a pool whose HEAD is on a `wt/agent-` branch, that has had
/// no Git activity for [`ORPHAN_POOL_MIN_IDLE`], and that carries no uncommitted
/// or untracked work. Nothing is deleted, moved, reset or cleaned: the branch
/// keeps its commits, so a reclaim loses nothing. Returns the branch it was
/// taken from; `Err` names why the pool was left alone.
async fn reclaim_orphan_pool(
    git: &dyn Git,
    main_root: &Path,
    pool: &Path,
) -> Result<String, String> {
    ensure_registered_pool_checkout(git, main_root, pool).await?;
    let branch = match git.current_branch(pool).await? {
        Some(branch) => branch,
        None => return Err("pool is detached".to_string()),
    };
    if !branch.starts_with("wt/agent-") {
        return Err(format!("pool is on {branch}, not an agent branch"));
    }
    match pool_last_git_activity(pool) {
        Some(last) => match last.elapsed() {
            Ok(idle) if idle >= ORPHAN_POOL_MIN_IDLE => {}
            _ => {
                return Err(format!(
                    "pool on {branch} had Git activity within the last hour"
                ))
            }
        },
        None => {
            return Err(format!(
                "pool on {branch} has no readable Git activity time"
            ))
        }
    }
    // Checked AFTER the clock: a live worker of a lost record is more likely
    // to be writing files than to show up in the reflog.
    if is_dirty(git, pool, Untracked::All).await? {
        return Err(format!("pool is on {branch} with uncommitted work"));
    }
    git.switch_detach(pool, None)
        .await
        .map_err(|error| format!("could not detach the pool: {error}"))?;
    Ok(branch)
}

/// Every pool checkout stuck on an agent branch WITH uncommitted or untracked
/// work, as `(path, branch)` pairs ascending by pool index. Read-only.
///
/// Such a pool is never reclaimed — work is never discarded — so the team names
/// it to the lead once instead. A pool counts when it is a directory under
/// `<main_root>/.worktrees`, no path in `held` is it, it is a registered pool,
/// its HEAD is on a `wt/agent-` branch and [`is_dirty`] with
/// [`Untracked::All`] says so. A per-pool Git error skips that pool; only a
/// failure to LIST the pools is an error.
pub async fn orphan_pools_with_work(
    git: &dyn Git,
    main_root: PathBuf,
    held: Vec<PathBuf>,
) -> Result<Vec<(PathBuf, String)>, String> {
    let mut orphans = Vec::new();
    for (_, pool, is_dir) in existing_pool_entries(&main_root)? {
        if !is_dir
            || held
                .iter()
                .any(|held_path| same_checkout_path(held_path, &pool))
        {
            continue;
        }
        if ensure_registered_pool_checkout(git, &main_root, &pool)
            .await
            .is_err()
        {
            continue;
        }
        let branch = match git.current_branch(&pool).await {
            Ok(Some(branch)) if branch.starts_with("wt/agent-") => branch,
            _ => continue,
        };
        if let Ok(true) = is_dirty(git, &pool, Untracked::All).await {
            orphans.push((pool, branch));
        }
    }
    Ok(orphans)
}

/// Provision a POOL checkout for a new worker on `branch`, forked from
/// `base_ref` (the lead branch tip): the lowest-indexed
/// `<main_root>/.worktrees/pool-<n>` that is FREE — not `held` by any live
/// record, registered with git, on a detached HEAD and without uncommitted
/// work — is reused; when none is free, a new `.worktrees/pool-<max+1>` is
/// created. Returns the checkout path on success.
///
/// Reuse re-points the pool's HEAD at `base_ref`, sweeps the previous
/// worker's ignored leftovers and creates `branch` there. The sweep is
/// `git clean -ffdx -e /target/ -e node_modules/ -e /.coding/codegraph.db*`:
/// the workspace's own `target/` (anchored at the checkout root),
/// `node_modules/` at ANY depth and the code-graph database plus its
/// sidecars survive; every other ignored or untracked leftover
/// (`.coding/tmp/`, logs, nested `target/` folders) is removed. A pool that
/// fails any of the reuse commands is left detached, reported on stderr and
/// skipped — the next free pool, or a new one, is used instead.
///
/// A pool that no worker record holds is not simply skipped: when it still sits
/// on an agent branch (`wt/agent-…`) [`reclaim_orphan_pool`] gives it back —
/// detaching it, never touching the branch or its work — once it has been quiet
/// in Git for [`ORPHAN_POOL_MIN_IDLE`] and carries no uncommitted work.
pub async fn provision_pool_checkout(
    git: &dyn Git,
    main_root: PathBuf,
    branch: String,
    base_ref: String,
    held: Vec<PathBuf>,
) -> Result<PathBuf, String> {
    provision_pool_checkout_impl(git, &main_root, &branch, &base_ref, &held).await
}

/// The core of [`provision_pool_checkout`].
async fn provision_pool_checkout_impl(
    git: &dyn Git,
    main_root: &Path,
    branch: &str,
    base_ref: &str,
    held: &[PathBuf],
) -> Result<PathBuf, String> {
    if base_ref.trim().is_empty() {
        return Err("worktree base ref is empty".to_string());
    }
    // Fail before touching any pool when the base ref is unknown — the
    // caller gets a clear base-ref error, not a half-provisioned pool
    // (mirrors `provision_worktree_impl`).
    verify_commit(git, main_root, base_ref).await?;
    // Drop registrations for worktree directories that are already gone —
    // stale metadata would make `git worktree add` refuse to create the
    // next pool folder (same hygiene as `remove_worktree_only_impl`).
    let _ = git.worktree_prune(main_root).await;
    let pools = existing_pool_entries(main_root)?;
    for (_, pool, is_dir) in &pools {
        if let Err(error) = ensure_pool_checkout(main_root, pool) {
            eprintln!(
                "mnemo: pool checkout {} failed its safety guard: {error}; skipped",
                pool.display()
            );
            continue;
        }
        if !is_dir {
            eprintln!("mnemo: pool checkout {} is not a directory; skipped", pool.display());
            continue;
        }
        if held.iter().any(|held_path| same_checkout_path(held_path, pool)) {
            continue; // held by a live worker record — the expected case
        }
        if let Err(error) = pool_is_free(git, main_root, pool).await {
            // No record holds this pool: one a lost record left on an agent
            // branch is reclaimed (never cleaned), then claimed and reused
            // below with its warm caches.
            match reclaim_orphan_pool(git, main_root, pool).await {
                Ok(branch) => eprintln!(
                    "mnemo: reclaimed pool checkout {} from {branch}: no worker record held it",
                    pool.display()
                ),
                Err(why) => {
                    eprintln!(
                        "mnemo: pool checkout {} is not free: {error}; not reclaimed: {why}; skipped",
                        pool.display()
                    );
                    continue;
                }
            }
        }
        let _claim = match acquire_pool_claim(pool) {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                eprintln!(
                    "mnemo: pool checkout {} has a live claim; skipped",
                    pool.display()
                );
                continue;
            }
            Err(error) => {
                eprintln!(
                    "mnemo: could not claim pool checkout {}: {error}; skipped",
                    pool.display()
                );
                continue;
            }
        };
        // Another instance may have changed the checkout before our claim.
        if let Err(error) = pool_is_free(git, main_root, pool).await {
            eprintln!(
                "mnemo: pool checkout {} changed after claiming: {error}; skipped",
                pool.display()
            );
            continue;
        }
        if let Err(error) = reuse_pool_checkout(git, main_root, pool, branch, base_ref).await {
            eprintln!(
                "mnemo: reusing pool checkout {} failed: {error}; skipped",
                pool.display()
            );
            continue;
        }
        return Ok(pool.to_path_buf());
    }
    // Existing folders and held paths both reserve their indices, even when
    // a held folder is temporarily missing, so max+1 can never equal a hold.
    let highest = pools
        .iter()
        .map(|(index, _, _)| *index)
        .chain(held.iter().filter_map(|path| pool_index(path)))
        .max();
    let mut next = match highest {
        Some(index) => index
            .checked_add(1)
            .ok_or_else(|| "no pool checkout indices remain".to_string())?,
        None => 1,
    };
    let mut last_error = None;
    for _ in 0..5 {
        let name = pool_checkout_name(next);
        let path = worktrees_dir(main_root).join(&name);
        match provision_worktree_impl(git, main_root, &name, branch, base_ref).await {
            Ok(checkout) => return Ok(checkout),
            Err(error) => {
                if std::fs::symlink_metadata(&path).is_err() {
                    return Err(error);
                }
                eprintln!(
                    "mnemo: pool checkout {} appeared during provisioning; trying the next index",
                    path.display()
                );
                last_error = Some(error);
                next = next
                    .checked_add(1)
                    .ok_or_else(|| "no pool checkout indices remain".to_string())?;
            }
        }
    }
    Err(format!(
        "could not allocate a new pool checkout after 5 attempts: {}",
        last_error.unwrap_or_else(|| "pool paths kept appearing".to_string())
    ))
}

/// Remove every FREE pool checkout whose index is above `keep` — the current
/// worker slot count — highest index first, and return the removed paths. The
/// cap is SOFT: dispatch never depends on it, so a new pool above `keep` may
/// still be created while the lower pools are held.
///
/// A pool is removed only when ALL of these hold: its index is above `keep`;
/// no path in `held` is it (the checkouts of unmerged worker records);
/// [`pool_is_free`] passes (registered with git, detached HEAD, no uncommitted
/// or untracked work); and the cross-instance claim [`acquire_pool_claim`] is
/// obtained and the free test still passes with the claim held. A pool that no
/// record holds and that still sits on an agent branch is reclaimed first
/// ([`reclaim_orphan_pool`]) when it has been quiet in Git for
/// [`ORPHAN_POOL_MIN_IDLE`] and is clean — its branch is kept — so it is trimmed
/// like any other free pool. Anything else
/// is reported on stderr and left untouched: uncommitted work is never
/// discarded, another instance's pool is never raced, and a pool at or below
/// `keep` stays as a warm cache.
///
/// Removal never deletes the caches inline: the folder is RENAMED to
/// `.worktrees/trash-pool-<n>-<ms>` — a metadata operation, so a trim never
/// stalls under the team locks for the minutes a 10-15 GB delete takes — the
/// registration the moved folder left dangling is pruned, and a DETACHED thread
/// deletes the trash with `std::fs::remove_dir_all`, which never follows a
/// symlink or junction (it removes the link itself), so a link's target outside
/// the pool survives. A failed rename leaves the pool untouched, and every trim
/// sweeps the `trash-pool-*` folders an earlier delete did not finish. One
/// failed removal is reported and skipped; only a failure to LIST the pools is
/// an error.
///
/// A pool that STAYS is another worker's warm cache and is left alone here. Its
/// `target/` is trimmed by [`spawn_pool_target_cache_trim`], which each caller
/// starts AFTER this function returns (and after it drops the checkout pool
/// lock / merge lock): a free pool's `target/` is 15-45 GB, and its size scan
/// must never make a dispatch or a merge wait.
pub async fn trim_pool_checkouts(
    git: &dyn Git,
    main_root: PathBuf,
    keep: u32,
    held: Vec<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    trim_pool_checkouts_impl(git, &main_root, keep, &held).await
}

/// The core of [`trim_pool_checkouts`].
async fn trim_pool_checkouts_impl(
    git: &dyn Git,
    main_root: &Path,
    keep: u32,
    held: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    // Leftover trash goes first, so a delete that did not finish is retried
    // even when no pool is above `keep`.
    sweep_pool_trash(main_root);
    let mut pools = existing_pool_entries(main_root)?;
    // Highest index first, so the cap lands as close to `keep` as the pools
    // allow even when one of them cannot go.
    pools.retain(|(index, _, _)| *index > keep);
    pools.sort_by_key(|(index, _, _)| std::cmp::Reverse(*index));
    let mut removed = Vec::new();
    for (index, pool, is_dir) in &pools {
        if held
            .iter()
            .any(|held_path| same_checkout_path(held_path, pool))
        {
            eprintln!(
                "mnemo: idle pool checkout {} stays: a worker record holds it",
                pool.display()
            );
            continue;
        }
        if !is_dir {
            eprintln!(
                "mnemo: idle pool checkout {} stays: it is not a directory",
                pool.display()
            );
            continue;
        }
        if let Err(error) = pool_is_free(git, main_root, pool).await {
            // An idle, clean pool a lost record left on an agent branch goes
            // like a free one: reclaim it (its branch stays), then claim and
            // remove it through the path below.
            match reclaim_orphan_pool(git, main_root, pool).await {
                Ok(branch) => eprintln!(
                    "mnemo: idle pool checkout {} was reclaimed from {branch}: no worker record held it",
                    pool.display()
                ),
                Err(why) => {
                    eprintln!(
                        "mnemo: idle pool checkout {} stays: it is not free: {error}; not reclaimed: {why}",
                        pool.display()
                    );
                    continue;
                }
            }
        }
        let _claim = match acquire_pool_claim(pool) {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                eprintln!(
                    "mnemo: idle pool checkout {} stays: it has a live claim",
                    pool.display()
                );
                continue;
            }
            Err(error) => {
                eprintln!(
                    "mnemo: idle pool checkout {} stays: it cannot be claimed: {error}",
                    pool.display()
                );
                continue;
            }
        };
        // Another instance may have changed the checkout before our claim.
        if let Err(error) = pool_is_free(git, main_root, pool).await {
            eprintln!(
                "mnemo: idle pool checkout {} stays: it changed after claiming: {error}",
                pool.display()
            );
            continue;
        }
        match remove_pool_checkout(git, main_root, *index, pool).await {
            Ok(()) => removed.push(pool.clone()),
            Err(error) => eprintln!(
                "mnemo: could not remove idle pool checkout {}: {error}; skipped",
                pool.display()
            ),
        }
    }
    Ok(removed)
}

/// The `.worktrees` entry name prefix of a pool folder being deleted.
const POOL_TRASH_PREFIX: &str = "trash-pool-";

/// Where a pool being deleted is moved to: `.worktrees/trash-pool-<n>-<ms>`.
/// The name never parses as a pool (`pool-<n>`), so a trash folder reserves no
/// pool index while it is still being deleted.
fn pool_trash_path(main_root: &Path, index: u32) -> PathBuf {
    worktrees_dir(main_root).join(format!("{POOL_TRASH_PREFIX}{index}-{}", unix_millis()))
}

/// Milliseconds since the Unix epoch, for unique trash names.
fn unix_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default()
}

/// Remove one claimed, free pool checkout without deleting its caches on the
/// caller's thread: rename the folder to [`pool_trash_path`] (fast, and a failed
/// rename leaves the pool untouched), prune the registration the moved folder
/// left dangling, then hand the trash to [`delete_trash_in_background`].
async fn remove_pool_checkout(
    git: &dyn Git,
    main_root: &Path,
    index: u32,
    pool: &Path,
) -> Result<(), String> {
    let trash = pool_trash_path(main_root, index);
    std::fs::rename(pool, &trash)
        .map_err(|error| format!("could not move it to {}: {error}", trash.display()))?;
    if let Err(error) = git.worktree_prune(main_root).await {
        eprintln!(
            "mnemo: could not prune the moved pool checkout {}: {error}",
            trash.display()
        );
    }
    delete_trash_in_background(trash);
    Ok(())
}

/// Delete a renamed-away folder on a detached thread: its caches are 10-20 GB,
/// so the deletion must never block the caller or the team locks it holds. Used
/// for a removed pool checkout and for a trimmed pool target cache; a deletion
/// this process never finishes is completed by the next trim's sweep.
/// `remove_dir_all` never follows a symlink or junction (it removes the link
/// itself), so a link's target outside the trash survives.
fn delete_trash_in_background(trash: PathBuf) {
    std::thread::spawn(move || {
        if let Err(error) = std::fs::remove_dir_all(&trash) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "mnemo: could not delete the trashed folder {}: {error}",
                    trash.display()
                );
            }
        }
    });
}

/// Hand every leftover `trash-pool-*` folder to
/// [`delete_trash_in_background`] — the trash of a trim (or an app run)
/// whose deletion did not finish. Best effort: a listing problem is reported and
/// the trim goes on.
fn sweep_pool_trash(main_root: &Path) {
    let directory = worktrees_dir(main_root);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            eprintln!(
                "mnemo: could not list {} to sweep the trashed pool checkouts: {error}",
                directory.display()
            );
            return;
        }
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(POOL_TRASH_PREFIX)
        {
            continue;
        }
        let is_directory = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if !is_directory {
            continue;
        }
        delete_trash_in_background(entry.path());
    }
}

/// Above this much in a pool checkout's `target/`, a FREE pool loses the
/// caches cargo can neither reuse for the next worker nor needs: incremental
/// compilation state, leftover coverage output and killed tests' temp dirs.
/// Research for plan f8088ffd (step 6, `.coding/openspec/changes/
/// pool-build-cache/research.md`, option d): they are 54% of the pool bytes,
/// deleting them invalidates nothing (the warm rebuild stayed at 2.75 s with
/// zero compilation) and a 32-46 GB pool drops to ~14-15 GB. A pool below the
/// cap is left completely alone; there is no settings knob.
const POOL_TARGET_TRIM_CAP_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// The `target/` entry prefix a trimmed cache directory is renamed to before
/// its delete: `target/.trash-<ms>-<original name>`. It never starts with
/// `.tmp`, so the trim of killed-test leftovers can never pick its own trash.
const POOL_TARGET_TRASH_PREFIX: &str = ".trash-";

/// Start the DETACHED target-cache trim of every FREE pool: the size scan of
/// each pool's 15-45 GB `target/`, and the renames a trim above
/// [`POOL_TARGET_TRIM_CAP_BYTES`] does. Pools in `held` (the checkouts of live
/// worker records) are skipped.
///
/// Call this only AFTER dropping the checkout pool lock (and after a merge
/// drops the merge lock): the scan must never make a dispatch or a merge wait.
/// The task does filesystem work only — it never runs git — and claims each
/// pool and re-checks that its HEAD is detached right before the trim, so a
/// pool a dispatch grabs first is skipped. A failure is logged, never raised.
pub fn spawn_pool_target_cache_trim(main_root: PathBuf, held: Vec<PathBuf>) {
    spawn_detached_blocking(move || {
        trim_free_pool_targets(&main_root, &held, POOL_TARGET_TRIM_CAP_BYTES)
    });
}

/// Run `work` detached on tokio's blocking pool, or on a plain thread when no
/// tokio runtime is current, so a caller never waits for it and never panics
/// for want of a runtime.
fn spawn_detached_blocking(work: impl FnOnce() + Send + 'static) {
    match tokio::runtime::Handle::try_current() {
        // Dropping the handle detaches the task.
        Ok(runtime) => drop(runtime.spawn_blocking(work)),
        Err(_) => drop(std::thread::spawn(work)),
    }
}

/// [`spawn_pool_target_cache_trim`] with an explicit cap, and the task's
/// handle: tests pass a tiny cap (a 20 GiB fixture cannot be written) and await
/// the handle instead of polling.
#[cfg(test)]
fn spawn_pool_target_cache_trim_with_cap(
    main_root: PathBuf,
    held: Vec<PathBuf>,
    cap_bytes: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || trim_free_pool_targets(&main_root, &held, cap_bytes))
}

/// Run [`trim_free_pool_target`] for one just-released pool on a DETACHED
/// blocking task: the caller never waits for the 15-45 GB scan.
fn spawn_released_pool_target_trim(main_root: PathBuf, checkout: PathBuf) {
    spawn_detached_blocking(move || {
        trim_free_pool_target(&main_root, &checkout, POOL_TARGET_TRIM_CAP_BYTES)
    });
}

/// The detached task body: trim every free pool's target cache above
/// `cap_bytes`. Re-lists the pools, so one removed in the meantime is gone, and
/// skips every pool the caller saw as held.
fn trim_free_pool_targets(main_root: &Path, held: &[PathBuf], cap_bytes: u64) {
    let pools = match existing_pool_entries(main_root) {
        Ok(pools) => pools,
        Err(error) => {
            eprintln!(
                "mnemo: could not list the pool checkouts to trim their target caches: {error}"
            );
            return;
        }
    };
    for (_, pool, is_dir) in &pools {
        if !is_dir
            || held
                .iter()
                .any(|held_path| same_checkout_path(held_path, pool))
        {
            continue;
        }
        trim_free_pool_target(main_root, pool, cap_bytes);
    }
}

/// Trim one FREE pool's non-reusable target caches above `cap_bytes`: the
/// sweep of a killed delete's trash, and above the cap `debug/incremental`,
/// `llvm-cov-target` and `.tmp*` (see [`remove_pool_target_caches`]).
///
/// Filesystem only, no git: the pool must pass [`ensure_pool_checkout`] and
/// sit on a detached HEAD ([`pool_head_is_detached`]) — a worker's pool is
/// always on its branch, and a dispatch re-points a pool only while it holds
/// the pool's claim. Above the cap the pool is claimed and re-checked detached
/// under the claim, so a worker's pool is never touched. The size scan runs
/// BEFORE the claim, so a dispatch never skips a free pool (and creates a new
/// one) just because a trim is measuring it, and a below-cap pool — the normal
/// state — is never claimed.
fn trim_free_pool_target(main_root: &Path, pool: &Path, cap_bytes: u64) {
    if ensure_pool_checkout(main_root, pool).is_err() || !pool_head_is_detached(pool) {
        return;
    }
    let target = pool.join("target");
    // Sweep even when the target is below the cap: a killed delete's trash must
    // not wait for the next above-cap trim.
    sweep_pool_target_trash(&target);
    if !target_above_cap(&target, cap_bytes) {
        return;
    }
    let _claim = match acquire_pool_claim(pool) {
        Ok(Some(claim)) => claim,
        Ok(None) | Err(_) => return,
    };
    // A dispatch may have taken the pool before our claim.
    if !pool_head_is_detached(pool) {
        return;
    }
    for entry in remove_pool_target_caches(&target) {
        eprintln!(
            "mnemo: trimmed {} from the free pool checkout {}",
            entry.display(),
            pool.display()
        );
    }
}

/// Whether the linked worktree `pool` has a DETACHED HEAD, read from its git
/// metadata files without running git: `pool/.git` must be a `gitdir:` file
/// and the HEAD file it points at must hold a commit id, not a `ref:`. Anything
/// unreadable or unexpected is `false`, so the trim leaves that pool alone.
fn pool_head_is_detached(pool: &Path) -> bool {
    let dot_git = pool.join(".git");
    match std::fs::symlink_metadata(&dot_git) {
        Ok(metadata) if metadata.is_file() => {}
        _ => return false,
    }
    let Ok(pointer) = std::fs::read_to_string(&dot_git) else {
        return false;
    };
    let Some(gitdir) = pointer.trim().strip_prefix("gitdir:") else {
        return false;
    };
    let gitdir = Path::new(gitdir.trim());
    let gitdir = if gitdir.is_absolute() {
        gitdir.to_path_buf()
    } else {
        pool.join(gitdir)
    };
    let Ok(head) = std::fs::read_to_string(gitdir.join("HEAD")) else {
        return false;
    };
    let head = head.trim();
    !head.is_empty() && head.chars().all(|character| character.is_ascii_hexdigit())
}

/// Whether the regular files under `target` total more than `cap_bytes` — the
/// one cap check every trim path goes through.
fn target_above_cap(target: &Path, cap_bytes: u64) -> bool {
    total_bytes_under(target) > cap_bytes
}

/// Sweep, measure and, above `cap_bytes`, trim one checkout's `target/` —
/// [`trim_free_pool_target`] without the free-pool guards and the claim.
#[cfg(test)]
fn trim_pool_target_cache_above(checkout: &Path, cap_bytes: u64) -> Vec<PathBuf> {
    let target = checkout.join("target");
    sweep_pool_target_trash(&target);
    if !target_above_cap(&target, cap_bytes) {
        return Vec::new();
    }
    remove_pool_target_caches(&target)
}

/// Remove the NON-REUSABLE part of a free pool's `target/`:
/// `debug/incremental`, a stale `llvm-cov-target` and leftover `.tmp*`
/// directories (a killed test's `TMP`/`TEMP`, which `.cargo/config.toml`
/// points at `target/`). Everything cargo needs to stay warm — `debug/deps`,
/// `debug/build`, `debug/examples`, `release`, `target/tmp` — is kept, and
/// `target/` is the only tree touched.
///
/// Each entry is RENAMED to [`POOL_TARGET_TRASH_PREFIX`] inside the same
/// `target/` (a metadata operation) and deleted on a detached thread, so no
/// caller waits on a 20 GB delete; a failed rename is logged and skips that
/// entry, and no failure is ever raised. Returns the trimmed entries.
fn remove_pool_target_caches(target: &Path) -> Vec<PathBuf> {
    let mut trimmed = Vec::new();
    for entry in pool_target_trim_candidates(target) {
        match move_target_entry_to_trash(target, &entry) {
            Ok(Some(trash)) => {
                delete_trash_in_background(trash);
                trimmed.push(entry);
            }
            Ok(None) => {}
            Err(error) => eprintln!("mnemo: could not trim {}: {error}; kept", entry.display()),
        }
    }
    trimmed
}

/// The `target/` entries [`remove_pool_target_caches`] removes, in deletion
/// order: the incremental state, the coverage build output, then every leftover
/// `.tmp*` directory.
fn pool_target_trim_candidates(target: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![
        target.join("debug").join("incremental"),
        target.join("llvm-cov-target"),
    ];
    let entries = match std::fs::read_dir(target) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return candidates,
        Err(error) => {
            eprintln!(
                "mnemo: could not list {} to trim its temp dirs: {error}",
                target.display()
            );
            return candidates;
        }
    };
    let mut temp_dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            // `.tmp*` files are not killed-test temp dirs, and `is_dir` does
            // not follow a link, so a link is never a candidate.
            entry.file_name().to_string_lossy().starts_with(".tmp")
                && entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
        })
        .map(|entry| entry.path())
        .collect();
    temp_dirs.sort();
    candidates.extend(temp_dirs);
    candidates
}

/// Rename one `target/` entry to a trash name inside the same `target/`, so the
/// slow delete never runs inline. Returns the trash path, or `None` when the
/// entry is absent or not a real directory. A link or junction is refused:
/// `target/` is the only tree a trim may touch, and a link's target is not in
/// it.
fn move_target_entry_to_trash(target: &Path, entry: &Path) -> Result<Option<PathBuf>, String> {
    let metadata = match std::fs::symlink_metadata(entry) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot inspect it: {error}")),
    };
    if is_link_or_junction(&metadata) {
        return Err("it is a symlink or junction".to_string());
    }
    if !metadata.is_dir() {
        return Ok(None);
    }
    let name = entry
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "it has no readable name".to_string())?;
    let trash = target.join(format!("{POOL_TARGET_TRASH_PREFIX}{}-{name}", unix_millis()));
    std::fs::rename(entry, &trash)
        .map_err(|error| format!("could not move it to {}: {error}", trash.display()))?;
    Ok(Some(trash))
}

/// Hand every leftover `target/.trash-*` directory to
/// [`delete_trash_in_background`] — the trash of a trim whose delete did not
/// finish. Best effort: a listing problem is logged and the trim goes on.
fn sweep_pool_target_trash(target: &Path) {
    let entries = match std::fs::read_dir(target) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            eprintln!(
                "mnemo: could not list {} to sweep the trimmed pool caches: {error}",
                target.display()
            );
            return;
        }
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(POOL_TARGET_TRASH_PREFIX)
        {
            continue;
        }
        let is_directory = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if !is_directory {
            continue;
        }
        delete_trash_in_background(entry.path());
    }
}

/// Total size in bytes of the regular files under `directory`, without
/// following symlinks or junctions (a link's target is outside the tree the
/// caller measures and trims). Unreadable entries are skipped: the trim is best
/// effort, so an I/O problem must never fail a release.
fn total_bytes_under(directory: &Path) -> u64 {
    #[cfg(test)]
    trim_scan_gate::enter(directory);
    let mut total = 0u64;
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                // A junction reads as a directory on Windows: skip it too.
                if entry
                    .metadata()
                    .map(|metadata| is_link_or_junction(&metadata))
                    .unwrap_or(true)
                {
                    continue;
                }
                pending.push(entry.path());
            } else if let Ok(metadata) = entry.metadata() {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    total
}

/// Reuse one free pool for a new worker: re-point its detached HEAD at
/// `base_ref`, sweep the previous worker's ignored leftovers (keeping the
/// warm caches) and create `branch` there. The caller has already checked
/// the pool is free.
async fn reuse_pool_checkout(
    git: &dyn Git,
    main_root: &Path,
    pool: &Path,
    branch: &str,
    base_ref: &str,
) -> Result<(), String> {
    ensure_registered_pool_checkout(git, main_root, pool).await?;
    ignore_screenshots(git, pool).await;
    git.switch_detach(pool, Some(base_ref)).await?;
    git.clean(
        pool,
        Clean {
            ignored: true,
            excludes: &["/target/", "node_modules/", "/.coding/codegraph.db*"],
        },
    )
    .await?;
    git.switch_create(pool, branch).await?;
    Ok(())
}

/// Provision a Mnemo2 team worker's POOL checkout: a reused (or new)
/// `<main_root>/.worktrees/pool-<n>` folder on a fresh `wt/agent-<id8>`
/// branch forked from `base_ref` (the lead branch tip). Returns
/// `(checkout, branch)`.
///
/// `held` lists the pool paths that live worker records still hold — those
/// pools are never handed out again until released.
pub async fn provision_agent_checkout(
    git: &dyn Git,
    main_root: PathBuf,
    agent_id: String,
    base_ref: String,
    held: Vec<PathBuf>,
) -> Result<(PathBuf, String), String> {
    let branch = agent_branch(&agent_id);
    let checkout = provision_pool_checkout(git, main_root, branch.clone(), base_ref, held).await?;
    Ok((checkout, branch))
}

/// Guard shared by the pool release paths: `checkout` must be one of THIS
/// main root's pool folders — a `pool-<n>` directory directly under the
/// canonical `<main_root>/.worktrees`, never a symlink or junction, never
/// anything else. Everything is refused BEFORE any git command runs.
fn ensure_pool_checkout(main_root: &Path, checkout: &Path) -> Result<(), String> {
    if !is_pool_checkout(checkout) {
        return Err(format!(
            "refusing to operate on {}: not a pool checkout",
            checkout.display()
        ));
    }
    let metadata = std::fs::symlink_metadata(checkout)
        .map_err(|error| format!("cannot inspect {}: {error}", checkout.display()))?;
    if is_link_or_junction(&metadata) {
        return Err(format!(
            "refusing to operate on {}: it is a symlink or junction",
            checkout.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(format!(
            "refusing to operate on {}: it is not a directory",
            checkout.display()
        ));
    }
    let worktrees = worktrees_dir(main_root);
    let parent = checkout
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", checkout.display()))?;
    if !same_checkout_path(parent, &worktrees) {
        return Err(format!(
            "refusing to operate on {}: it is not a direct child of {}",
            checkout.display(),
            worktrees.display()
        ));
    }
    Ok(())
}

/// Filesystem, registration, and self-resolution guards for a pool. Git must
/// register this exact path, and `rev-parse --show-toplevel` inside it must
/// canonicalize back to itself rather than to the main checkout or another
/// worktree. The registry check always precedes the pool-local Git command.
async fn ensure_registered_pool_checkout(
    git: &dyn Git,
    main_root: &Path,
    checkout: &Path,
) -> Result<(), String> {
    ensure_pool_checkout(main_root, checkout)?;
    let registered = registered_worktrees(git, main_root).await?;
    if !registered
        .iter()
        .any(|known| same_checkout_path(known, checkout))
    {
        return Err(format!(
            "refusing to operate on {}: it is not a registered worktree",
            checkout.display()
        ));
    }
    let top = git.top_level(checkout).await?;
    let canonical_top = std::fs::canonicalize(&top)
        .map_err(|error| format!("cannot resolve the checkout top level: {error}"))?;
    let canonical_checkout = std::fs::canonicalize(checkout)
        .map_err(|error| format!("cannot resolve {}: {error}", checkout.display()))?;
    if !same_checkout_path(&canonical_top, &canonical_checkout) {
        return Err(format!(
            "refusing to operate on {}: its Git top level is not the pool itself",
            checkout.display()
        ));
    }
    Ok(())
}

/// Run the complete pool registration/self-resolution guard before an
/// asynchronous caller issues any other pool Git command.
pub async fn ensure_pool_checkout_registered(
    git: &dyn Git,
    main_root: PathBuf,
    checkout: PathBuf,
) -> Result<(), String> {
    ensure_registered_pool_checkout(git, &main_root, &checkout).await
}

/// Fast-forward a worker's pool `checkout` to `lead_ref` (the lead branch).
///
/// Returns `Ok(true)` after `git merge --ff-only <lead_ref>` ran in the
/// checkout. Returns `Ok(false)` without touching anything when the checkout
/// has uncommitted or untracked changes, when `lead_ref` is HEAD itself, or
/// when `lead_ref` does not descend from HEAD. It never rebases, resets or
/// merges non-fast-forward. The pool registration guard runs first; a git
/// failure is an `Err` and leaves the checkout as git left it.
pub async fn fast_forward_checkout(
    git: &dyn Git,
    main_root: PathBuf,
    checkout: PathBuf,
    lead_ref: String,
) -> Result<bool, String> {
    ensure_registered_pool_checkout(git, &main_root, &checkout).await?;
    if is_dirty(git, &checkout, Untracked::Normal).await? {
        return Ok(false);
    }
    let behind = git.count_commits(&checkout, "HEAD", &lead_ref).await?;
    let ahead = git.count_commits(&checkout, &lead_ref, "HEAD").await?;
    if behind == 0 || ahead != 0 {
        return Ok(false);
    }
    git.merge_ff_only(&checkout, &lead_ref).await?;
    Ok(true)
}

/// Merge `branch` into a worker's pool `checkout` with a merge commit
/// (`git merge --no-ff --no-edit -m <message> <branch>`), for
/// `team_integrate`.
///
/// `Ok(Ok(tip))` gives the new HEAD. `Ok(Err(paths))` lists the conflicting
/// files after `git merge --abort` restored the checkout. `Err` covers a
/// dirty checkout, a branch the checkout already contains, a failed pool
/// guard, and any other git failure (a merge that stopped without conflicts
/// is aborted first). The pool registration guard runs first.
pub async fn merge_branch_into_checkout(
    git: &dyn Git,
    main_root: PathBuf,
    checkout: PathBuf,
    branch: String,
    message: String,
) -> Result<Result<String, Vec<String>>, String> {
    ensure_registered_pool_checkout(git, &main_root, &checkout).await?;
    if is_dirty(git, &checkout, Untracked::Normal).await? {
        return Err("the worker's checkout has uncommitted changes".to_string());
    }
    if git.count_commits(&checkout, "HEAD", &branch).await? == 0 {
        return Err(format!("the worker's branch already contains {branch}"));
    }
    match git.merge_no_ff(&checkout, &branch, &message).await {
        Ok(MergeOutcome::Merged { head }) => Ok(Ok(head)),
        Ok(MergeOutcome::Conflict { paths }) => {
            git.merge_abort(&checkout).await?;
            Ok(Err(paths))
        }
        Err(error) => {
            // A merge that stopped without conflicts is aborted first.
            let _ = git.merge_abort(&checkout).await;
            Err(error.into())
        }
    }
}

/// How many commits of `lead_ref` the worker `branch` does not contain
/// (`git rev-list --count <branch>..<lead_ref>`, run in `main_root`).
pub async fn commits_missing(
    git: &dyn Git,
    main_root: PathBuf,
    branch: String,
    lead_ref: String,
) -> Result<u64, String> {
    Ok(git.count_commits(&main_root, &branch, &lead_ref).await?)
}

/// Release a finished worker's pool checkout back to the pool WITHOUT
/// deleting it: the folder's `target/`, `node_modules/` and code graph are
/// the warm cache the next worker builds on. The checkout must be on the
/// worker's `branch` and have no uncommitted work; it is then switched to a
/// detached HEAD, which frees the branch for `git branch -d`. A clean checkout
/// whose HEAD is already detached is already released and returns `Ok(())`
/// unchanged, so retrying after a lost ledger save is safe. Detached but dirty
/// still refuses. Every refusal leaves the checkout and branch as they were.
///
/// After a release the pool's target-cache scan and trim
/// ([`POOL_TARGET_TRIM_CAP_BYTES`]) run on a DETACHED blocking task with no
/// git inside, so the caller never waits for it and may hold the checkout pool
/// lock (an audit release) or the merge lock (a merge); a trim failure is
/// logged and never fails the release.
pub async fn release_pool_checkout(
    git: &dyn Git,
    main_root: PathBuf,
    checkout: PathBuf,
    branch: String,
) -> Result<(), String> {
    release_pool_checkout_impl(git, &main_root, &checkout, &branch).await?;
    // The pool is free now. The trim claims the pool and re-checks its HEAD is
    // detached, so a dispatch that grabs the pool first wins and it is skipped.
    spawn_released_pool_target_trim(main_root, checkout);
    Ok(())
}

/// The core of [`release_pool_checkout`].
async fn release_pool_checkout_impl(
    git: &dyn Git,
    main_root: &Path,
    checkout: &Path,
    branch: &str,
) -> Result<(), String> {
    ensure_registered_pool_checkout(git, main_root, checkout).await?;
    let current = git.current_branch(checkout).await?;
    let already_detached = current.is_none();
    if let Some(current) = current.as_deref().filter(|current| *current != branch) {
        return Err(format!(
            "checkout is on an unexpected branch; retained (expected {branch}, found {current})"
        ));
    }
    if is_dirty(git, checkout, Untracked::All).await? {
        return Err(format!(
            "uncommitted work is retained in the pool checkout {}",
            checkout.display()
        ));
    }
    if already_detached {
        return Ok(());
    }
    Ok(git.switch_detach(checkout, None).await?)
}

/// Discard a confirmed-dead worker's uncommitted work, then release its pool
/// checkout. Unlike [`release_pool_checkout`] this resets the checkout
/// (`git reset --hard` + `git clean -ffd`, untracked non-ignored files only
/// — no `-x`, the ignored build caches are the point of the pool), because
/// the user has already confirmed the deletion. The folder itself is never
/// removed.
pub async fn discard_and_release_pool_checkout(
    git: &dyn Git,
    main_root: PathBuf,
    checkout: PathBuf,
    branch: String,
) -> Result<(), String> {
    ensure_registered_pool_checkout(git, &main_root, &checkout).await?;
    if let Some(current) = git
        .current_branch(&checkout)
        .await?
        .filter(|current| *current != branch)
    {
        return Err(format!(
            "checkout is on an unexpected branch; retained (expected {branch}, found {current})"
        ));
    }
    // A detached pool was already released before a lost ledger save. The
    // confirmed discard still resets tracked and untracked work; the final
    // release is idempotent and leaves HEAD detached.
    git.reset_hard(&checkout, None).await?;
    git.clean(
        &checkout,
        Clean {
            ignored: false,
            excludes: &[],
        },
    )
    .await?;
    release_pool_checkout_impl(git, &main_root, &checkout, &branch).await?;
    // As in `release_pool_checkout`: a detached trim that never fails this.
    spawn_released_pool_target_trim(main_root, checkout);
    Ok(())
}

/// Roll back only a newly provisioned, untouched Mnemo2 worker's POOL
/// checkout — the pool twin of [`rollback_agent_worktree`]: the same
/// identity, branch, clean and tip checks, but the checkout is DETACHED
/// (the folder and its warm caches survive) instead of removed, and the
/// branch is then deleted. The caller must have created this exact worker
/// ID during this dispatch, and `checkout` must be the pool that dispatch
/// provisioned.
pub async fn rollback_agent_checkout(
    git: &dyn Git,
    main_root: PathBuf,
    agent_id: String,
    checkout: PathBuf,
    base_tip: String,
) -> Result<(), String> {
    if agent_id.is_empty() || !agent_id.chars().all(|character| character.is_ascii_alphanumeric())
    {
        return Err("invalid worker identity; branch retained".to_string());
    }
    let branch = agent_branch(&agent_id);
    ensure_registered_pool_checkout(git, &main_root, &checkout).await?;
    if current_branch(git, &checkout).await? != branch {
        return Err("worker checkout is on an unexpected branch; branch retained".to_string());
    }
    if is_dirty(git, &checkout, Untracked::All).await? {
        return Err("worker checkout has uncommitted work; branch retained".to_string());
    }
    let reference = format!("refs/heads/{branch}");
    if verify_commit(git, &main_root, &reference).await? != base_tip {
        return Err("worker branch advanced after dispatch; branch retained".to_string());
    }
    // Detach instead of removing: the pool folder and its warm caches
    // survive for the next dispatch.
    git.switch_detach(&checkout, None).await?;
    if verify_commit(git, &main_root, &reference).await? != base_tip {
        return Err("worker branch advanced during rollback; branch retained".to_string());
    }
    git.delete_ref(&main_root, &reference, Some(&base_tip))
        .await?;
    Ok(())
}

/// A test seam for the rule that a pool's target-cache scan never runs on the
/// caller's thread: holding a gate for one `target/` path makes the next size
/// scan of EXACTLY that path report that it started and wait until the test
/// releases it (or a 30 s safety timeout passes, so a broken caller cannot hang
/// the suite). Only test builds contain this module.
#[cfg(test)]
mod trim_scan_gate {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    struct Gate {
        target: PathBuf,
        started: Sender<()>,
        release: Receiver<()>,
    }

    fn slot() -> &'static Mutex<Option<Gate>> {
        static SLOT: OnceLock<Mutex<Option<Gate>>> = OnceLock::new();
        SLOT.get_or_init(|| Mutex::new(None))
    }

    /// Hold the next size scan of `target` until the returned handle is
    /// dropped.
    pub(super) fn hold(target: &Path) -> HoldHandle {
        let (started, started_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        *slot().lock().unwrap_or_else(|error| error.into_inner()) = Some(Gate {
            target: target.to_path_buf(),
            started,
            release: release_rx,
        });
        HoldHandle {
            started: started_rx,
            release: Some(release),
        }
    }

    /// Called by the size scan before it measures `directory`.
    pub(super) fn enter(directory: &Path) {
        let mut slot = slot().lock().unwrap_or_else(|error| error.into_inner());
        if !slot.as_ref().is_some_and(|gate| gate.target == directory) {
            return;
        }
        let gate = slot.take().expect("the gate was just checked");
        drop(slot);
        let _ = gate.started.send(());
        // Bounded so a regression can never hang the suite: a caller that runs
        // the scan itself blocks here until its test has already failed.
        let _ = gate.release.recv_timeout(Duration::from_secs(30));
    }

    /// The test side of a held scan.
    pub(super) struct HoldHandle {
        started: Receiver<()>,
        release: Option<Sender<()>>,
    }

    impl HoldHandle {
        /// Whether the held scan has started, WITHOUT waiting for it: proves a
        /// call returned without ever entering the scan, with no wall-clock
        /// bound a loaded machine could break.
        pub(super) fn was_entered(&self) -> bool {
            self.started.try_recv().is_ok()
        }

        /// Wait, bounded, until the held scan has started.
        pub(super) fn wait_until_scanning(&self) -> bool {
            self.started.recv_timeout(Duration::from_secs(10)).is_ok()
        }
    }

    impl Drop for HoldHandle {
        fn drop(&mut self) {
            if let Some(release) = self.release.take() {
                let _ = release.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::git_ops::git_raw;
    use crate::project::git_seam::CliGit;

    /// Init a tiny REAL git repo with a `main` branch and one commit.
    /// Worktrees are filesystem-level (a linked worktree is a real
    /// directory with a real checkout) — the in-memory `MockGit` cannot
    /// represent them, so this module's tests spawn real git in tempdirs
    /// (a handful of tests, bounded cost; see the module doc).
    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git_raw(dir.path(), &["init", "-b", "main"]).unwrap();
        // Byte-faithful checkouts: the pool tests assert exact file
        // contents (a discard's reset must restore the committed bytes,
        // and a hand-written restore must leave the checkout clean), and a
        // machine's global core.autocrlf would otherwise rewrite every
        // checkout's line endings and make git see those files as modified.
        git_raw(dir.path(), &["config", "core.autocrlf", "false"]).unwrap();
        git_raw(dir.path(), &["config", "user.email", "t@t"]).unwrap();
        git_raw(dir.path(), &["config", "user.name", "t"]).unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        git_raw(dir.path(), &["add", "-A"]).unwrap();
        git_raw(dir.path(), &["commit", "-m", "init"]).unwrap();
        dir
    }

    /// A claim owner id that [`claim_owner_alive`] must classify as dead **by
    /// construction**, never by racing a fresh process. The previous helper
    /// returned the pid of a just-reaped `cmd /c exit 0`; under load Windows
    /// recycled that id for a new process before the probe ran, so the
    /// "stale" claim looked live and provisioning took pool 2 instead
    /// (`a_stale_claim_is_taken_over_and_removed` failed in a loaded check on
    /// 2026-11-27). `i32::MAX` cannot belong to a running process on any
    /// supported platform: Windows pids are always multiples of four, and the
    /// Linux/macOS pid space is far below `i32::MAX`, so `ps -p` matches
    /// nothing. The tests below assert the probe's own verdict, so a platform
    /// that disagreed would fail loudly instead of flaking.
    const NEVER_LIVE_OWNER_PID: u32 = i32::MAX as u32;

    fn create_directory_link(link: &Path, target: &Path) -> Result<(), String> {
        #[cfg(windows)]
        {
            let link = link.to_string_lossy().replace('/', "\\");
            let target = target.to_string_lossy().replace('/', "\\");
            let output = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .map_err(|error| error.to_string())?;
            if output.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).into_owned())
            }
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).map_err(|error| error.to_string())
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (link, target);
            Err("directory links are unsupported on this platform".to_string())
        }
    }

    /// `init_repo` plus a committed `.gitignore` that ignores the pool build
    /// caches — a released pool is only "clean" when the previous worker's
    /// warm leftovers do not dirty `git status`. The bare `target/` line
    /// also ignores NESTED targets: the reuse sweep's exclusion `/target/`
    /// is anchored at the checkout root, so a nested `target/` is an
    /// ordinary leftover and gets swept (the reuse test proves it).
    fn init_repo_ignoring_pool_caches() -> tempfile::TempDir {
        let dir = init_repo();
        std::fs::write(
            dir.path().join(".gitignore"),
            "/target/\ntarget/\nnode_modules/\n.coding/tmp/\n.coding/codegraph.db*\n*.log\n",
        )
        .unwrap();
        git_raw(dir.path(), &["add", "-A"]).unwrap();
        git_raw(dir.path(), &["commit", "-m", "ignore build caches"]).unwrap();
        dir
    }

    /// Write several files at once, creating parent directories as needed.
    fn write_all(files: &[(PathBuf, &str)]) {
        for (path, contents) in files {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, contents).unwrap();
        }
    }

    /// Write an untracked file the way the offscreen browser does: a PNG under
    /// `.coding/browser/screenshots/`.
    fn write_screenshot(checkout: &Path, name: &str) -> PathBuf {
        let path = checkout
            .join(".coding")
            .join("browser")
            .join("screenshots")
            .join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"png").unwrap();
        path
    }

    #[tokio::test]
    async fn screenshot_exclude_is_added_once() {
        let repo = init_repo();
        ensure_screenshot_exclude(&CliGit, repo.path()).await.expect("first ensure");
        ensure_screenshot_exclude(&CliGit, repo.path()).await.expect("second ensure");
        let exclude = repo.path().join(".git").join("info").join("exclude");
        let text = std::fs::read_to_string(&exclude).expect("the exclude file exists");
        assert_eq!(
            text.lines()
                .filter(|line| line.trim() == SCREENSHOT_EXCLUDE_LINE)
                .count(),
            1,
            "a second call must not duplicate the line: {text:?}"
        );
        write_screenshot(repo.path(), "a.png");
        assert!(
            git_raw(
                repo.path(),
                &["check-ignore", "-q", ".coding/browser/screenshots/a.png"]
            )
            .is_ok(),
            "git ignores a screenshot once the exclude is in place"
        );
    }

    #[tokio::test]
    async fn screenshot_exclude_keeps_existing_lines() {
        let repo = init_repo();
        let info = repo.path().join(".git").join("info");
        std::fs::create_dir_all(&info).unwrap();
        let exclude = info.join("exclude");
        // No trailing newline — the appended line must start its own line.
        std::fs::write(&exclude, "foo").unwrap();
        ensure_screenshot_exclude(&CliGit, repo.path()).await.expect("ensure");
        let text = std::fs::read_to_string(&exclude).unwrap();
        assert!(
            text.starts_with("foo\n"),
            "foo keeps its own line: {text:?}"
        );
        assert_eq!(
            text.lines()
                .filter(|line| line.trim() == SCREENSHOT_EXCLUDE_LINE)
                .count(),
            1,
            "{text:?}"
        );
        ensure_screenshot_exclude(&CliGit, repo.path()).await.expect("second ensure");
        let text = std::fs::read_to_string(&exclude).unwrap();
        assert!(
            text.starts_with("foo\n"),
            "foo is still intact: {text:?}"
        );
        assert_eq!(
            text.lines()
                .filter(|line| line.trim() == SCREENSHOT_EXCLUDE_LINE)
                .count(),
            1,
            "an existing line is never duplicated: {text:?}"
        );
    }

    #[tokio::test]
    async fn screenshot_exclude_works_from_a_linked_worktree() {
        let repo = init_repo();
        let holder = tempfile::tempdir().unwrap();
        let linked = holder.path().join("linked");
        git_raw(
            repo.path(),
            &[
                "worktree",
                "add",
                "-b",
                "wt/linked",
                linked.to_str().expect("UTF-8 worktree path"),
                "main",
            ],
        )
        .expect("linked worktree");
        ensure_screenshot_exclude(&CliGit, &linked).await.expect("ensure from a linked worktree");
        let exclude = repo.path().join(".git").join("info").join("exclude");
        let text = std::fs::read_to_string(&exclude).expect("the main repo's exclude file");
        assert_eq!(
            text.lines()
                .filter(|line| line.trim() == SCREENSHOT_EXCLUDE_LINE)
                .count(),
            1,
            "the line lands in the main repository's .git/info/exclude: {text:?}"
        );
        write_screenshot(&linked, "b.png");
        assert!(
            git_raw(
                &linked,
                &["check-ignore", "-q", ".coding/browser/screenshots/b.png"]
            )
            .is_ok(),
            "the shared exclude covers a linked worktree"
        );
    }

    #[tokio::test]
    async fn worker_screenshots_leave_a_pool_checkout_clean() {
        // The defect: the offscreen browser's PNGs were untracked, so a
        // worker's checkout showed up dirty and every clean-checkout gate
        // (check run, merge, release) refused it until someone deleted them.
        let repo = init_repo();
        let (checkout, _branch) = provision_agent_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        write_screenshot(&checkout, "shot.png");
        assert_eq!(
            git_raw(&checkout, &["status", "--porcelain", "-uall"])
                .expect("status")
                .trim(),
            "",
            "a screenshot must not dirty the worker checkout"
        );
    }

    #[tokio::test]
    async fn a_reused_pool_regains_the_screenshot_exclude() {
        // A pool first provisioned by an older Mnemo (before the exclude
        // existed) must not hand out a checkout that a screenshot dirties.
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        // Simulate the old Mnemo: the exclude line is gone.
        let exclude = repo.path().join(".git").join("info").join("exclude");
        let stripped: String = std::fs::read_to_string(&exclude)
            .expect("the exclude file")
            .lines()
            .filter(|line| line.trim() != SCREENSHOT_EXCLUDE_LINE)
            .map(|line| format!("{line}\n"))
            .collect();
        std::fs::write(&exclude, stripped).expect("strip the exclude line");
        release_pool_checkout(&CliGit, main.clone(), pool.clone(), branch)
            .await
            .expect("release");
        // No record holds it: the next worker gets the SAME pool.
        let (reused, _branch) = provision_agent_checkout(
            &CliGit,
            main,
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("reuse");
        assert_eq!(reused, pool, "the released pool is reused");
        let text = std::fs::read_to_string(&exclude).expect("the exclude file");
        assert_eq!(
            text.lines()
                .filter(|line| line.trim() == SCREENSHOT_EXCLUDE_LINE)
                .count(),
            1,
            "the reused checkout re-adds the exclude line: {text:?}"
        );
        write_screenshot(&reused, "reused.png");
        assert_eq!(
            git_raw(&reused, &["status", "--porcelain", "-uall"])
                .expect("status")
                .trim(),
            "",
            "a screenshot must not dirty a reused checkout"
        );
    }

    #[tokio::test]
    async fn remove_worktree_only_keeps_the_branch() {
        // A worker's branch is its audit trail and the head the lead
        // reviewed/merged — removing the checkout must leave it in place.
        let repo = init_repo();
        let (worktree, branch) = provision_agent_worktree(
            &CliGit,
            repo.path().to_path_buf(),
            "abcdef123456".to_string(),
            "main".to_string(),
        )
        .await
        .unwrap();
        remove_worktree_only(&CliGit, repo.path().to_path_buf(), worktree.clone())
            .await
            .unwrap();
        assert!(!worktree.exists(), "the worktree directory is gone");
        assert!(
            !git_raw(repo.path(), &["branch", "--list", &branch])
                .unwrap()
                .is_empty(),
            "the branch is KEPT (the audit trail)"
        );
    }

    #[tokio::test]
    async fn provision_agent_worktree_forks_from_the_supplied_base() {
        let repo = init_repo();
        git_raw(repo.path(), &["checkout", "-b", "wt/lead"]).unwrap();
        std::fs::write(repo.path().join("lead.txt"), "lead\n").unwrap();
        git_raw(repo.path(), &["add", "-A"]).unwrap();
        git_raw(repo.path(), &["commit", "-m", "lead work"]).unwrap();

        let (worktree, branch) = provision_agent_worktree(
            &CliGit,
            repo.path().to_path_buf(),
            "abcdef123456".to_string(),
            "wt/lead".to_string(),
        )
        .await
        .expect("provision");
        assert_eq!(branch, "wt/agent-abcdef12");
        let lead = std::fs::read_to_string(worktree.join("lead.txt")).unwrap();
        assert_eq!(
            lead.trim_end(),
            "lead",
            "the worker forks from the lead tip, not main"
        );
        assert!(
            git_raw(repo.path(), &["show", "main:lead.txt"]).is_err(),
            "the lead commit is not on main"
        );
    }

    #[tokio::test]
    async fn provision_agent_worktree_refuses_a_duplicate_branch() {
        let repo = init_repo();
        provision_agent_worktree(
            &CliGit,
            repo.path().to_path_buf(),
            "abcdef123456".to_string(),
            "main".to_string(),
        )
        .await
        .expect("first provision");
        let err = provision_agent_worktree(
            &CliGit,
            repo.path().to_path_buf(),
            "abcdef123456".to_string(),
            "main".to_string(),
        )
        .await
        .expect_err("a duplicate branch must fail");
        assert!(err.contains("already exists"), "{err}");
    }

    #[tokio::test]
    async fn remove_agent_worktree_keeps_the_branch() {
        let repo = init_repo();
        let (worktree, branch) = provision_agent_worktree(
            &CliGit,
            repo.path().to_path_buf(),
            "abcdef123456".to_string(),
            "main".to_string(),
        )
        .await
        .expect("provision");
        remove_agent_worktree(&CliGit, repo.path().to_path_buf(), "abcdef123456".to_string())
            .await
            .expect("cleanup");
        assert!(!worktree.exists(), "the worker checkout is gone");
        assert!(
            !git_raw(repo.path(), &["branch", "--list", &branch])
                .unwrap()
                .trim()
                .is_empty(),
            "the worker branch is kept for audit"
        );
    }

    // ---------------------------------------------------------------------
    // Pool checkout tests
    // ---------------------------------------------------------------------

    #[test]
    fn pool_index_accepts_only_pool_children_of_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let worktrees = dir.path().join(".worktrees");
        // The one true shape: pool-<n>, decimal, no leading zero, n ≥ 1,
        // direct child of `.worktrees`.
        assert_eq!(pool_index(&worktrees.join("pool-1")), Some(1));
        assert_eq!(pool_index(&worktrees.join("pool-12")), Some(12));
        assert!(is_pool_checkout(&worktrees.join("pool-1")));
        // Rejected: zero, a leading zero, non-decimal, a wrong prefix.
        assert_eq!(pool_index(&worktrees.join("pool-0")), None);
        assert_eq!(pool_index(&worktrees.join("pool-01")), None);
        assert_eq!(pool_index(&worktrees.join("pool-x")), None);
        assert_eq!(pool_index(&worktrees.join("poolx-1")), None);
        assert!(!is_pool_checkout(&worktrees.join("pool-x")));
        // Rejected: a pool-1 whose parent is not `.worktrees`, and a bare
        // name with no parent at all.
        assert_eq!(pool_index(&dir.path().join("elsewhere").join("pool-1")), None);
        assert_eq!(pool_index(Path::new("pool-1")), None);
        assert_eq!(pool_checkout_name(1), "pool-1");
        assert_eq!(pool_checkout_name(42), "pool-42");
    }

    #[tokio::test]
    async fn first_provision_creates_pool_1_on_the_new_branch() {
        let repo = init_repo();
        let (checkout, branch) = provision_agent_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        assert_eq!(branch, "wt/agent-abcdef12");
        assert_eq!(
            checkout,
            repo.path().join(".worktrees").join("pool-1"),
            "the first provision creates pool-1"
        );
        assert_eq!(current_branch(&CliGit, &checkout).await.expect("branch"), branch);
        let head = git_raw(&checkout, &["rev-parse", "HEAD"]).expect("head");
        let base = git_raw(repo.path(), &["rev-parse", "main^{commit}"]).expect("base");
        assert_eq!(head.trim(), base.trim(), "the branch starts at base_ref");
    }

    #[tokio::test]
    async fn a_held_pool_is_skipped_and_pool_2_is_created() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool_a, branch_a) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("first provision");
        assert_eq!(pool_index(&pool_a), Some(1));
        release_pool_checkout(&CliGit, main.clone(), pool_a.clone(), branch_a)
            .await
            .expect("release");
        // pool-1 now satisfies EVERY free-pool precondition — only the
        // held entry (a live record's worktree) keeps it from being reused.
        let (pool_b, branch_b) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![pool_a.clone()],
        )
        .await
        .expect("second provision");
        assert_eq!(pool_index(&pool_b), Some(2), "the held pool is skipped");
        assert_eq!(
            git_raw(&pool_a, &["rev-parse", "--abbrev-ref", "HEAD"])
                .expect("head a")
                .trim(),
            "HEAD",
            "the held pool stays detached and untouched"
        );
        assert_eq!(current_branch(&CliGit, &pool_b).await.expect("branch b"), branch_b);
    }

    #[tokio::test]
    async fn a_released_pool_is_reused_and_keeps_build_caches() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        assert_eq!(pool_index(&pool), Some(1));
        // The previous worker's warm caches and build leftovers — all
        // ignored, so the checkout is still clean.
        write_all(&[
            (pool.join("target/x"), "x"),
            (pool.join("node_modules/y"), "y"),
            (pool.join("sub/node_modules/z"), "z"),
            (pool.join(".coding/codegraph.db"), "db"),
            (pool.join(".coding/codegraph.db-wal"), "wal"),
            (pool.join("sub/target/w"), "w"),
            (pool.join(".coding/tmp/t"), "t"),
            (pool.join("a.log"), "log"),
        ]);
        release_pool_checkout(&CliGit, main.clone(), pool.clone(), branch)
            .await
            .expect("release");
        assert_eq!(
            git_raw(&pool, &["rev-parse", "--abbrev-ref", "HEAD"])
                .expect("head")
                .trim(),
            "HEAD",
            "release detaches the checkout"
        );
        // No record holds it: the next worker gets the SAME pool.
        let (reused, reused_branch) = provision_agent_checkout(
            &CliGit,
            main,
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("reuse");
        assert_eq!(reused, pool, "the released pool is reused");
        // The warm caches survive the reuse sweep...
        assert!(
            reused.join("target/x").exists(),
            "the workspace's own target/ survives"
        );
        assert!(reused.join("node_modules/y").exists(), "a root node_modules/ survives");
        assert!(
            reused.join("sub/node_modules/z").exists(),
            "node_modules/ survives at any depth"
        );
        assert!(reused.join(".coding/codegraph.db").exists(), "the code graph survives");
        assert!(reused.join(".coding/codegraph.db-wal").exists(), "the sidecar survives");
        // ...while other ignored leftovers are swept.
        assert!(!reused.join("sub/target/w").exists(), "a nested target/ is swept");
        assert!(!reused.join(".coding/tmp/t").exists(), ".coding/tmp/ is swept");
        assert!(!reused.join("a.log").exists(), "logs are swept");
        assert_eq!(current_branch(&CliGit, &reused).await.expect("branch"), reused_branch);
        let head = git_raw(&reused, &["rev-parse", "HEAD"]).expect("head");
        let base = git_raw(repo.path(), &["rev-parse", "main^{commit}"]).expect("base");
        assert_eq!(head.trim(), base.trim(), "HEAD is on the new branch at base_ref");
    }

    #[tokio::test]
    async fn a_dirty_or_attached_pool_is_never_reused() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool_a, branch_a) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision a"); // pool-1: on its branch, skipped for reuse
        let (pool_b, branch_b) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision b"); // pool-2: pool-1 was attached
        // pool-1: released (detached), then dirtied with an uncommitted
        // tracked edit. pool-2: still on its worker's branch, clean.
        release_pool_checkout(&CliGit, main.clone(), pool_a.clone(), branch_a.clone())
            .await
            .expect("release a");
        std::fs::write(pool_a.join("a.txt"), "dirty edit\n").unwrap();
        // Neither is reusable → a new pool is created, and both pools are
        // left exactly as they were.
        let (pool_c, branch_c) = provision_agent_checkout(
            &CliGit,
            main,
            "cccccccc3333".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision c");
        assert_eq!(pool_index(&pool_c), Some(3), "a new pool is created");
        assert_eq!(
            std::fs::read_to_string(pool_a.join("a.txt")).expect("edit"),
            "dirty edit\n",
            "the dirty edit is untouched"
        );
        assert_eq!(
            git_raw(&pool_a, &["rev-parse", "--abbrev-ref", "HEAD"])
                .expect("head a")
                .trim(),
            "HEAD",
            "the dirty pool stays detached and untouched"
        );
        assert_eq!(
            current_branch(&CliGit, &pool_b).await.expect("branch"),
            branch_b,
            "the attached pool keeps its branch"
        );
        assert_eq!(current_branch(&CliGit, &pool_c).await.expect("branch c"), branch_c);
    }

    /// The linked worktree's ADMIN directory: the path on the `gitdir:` line of
    /// the pool's `.git` file, where git keeps `HEAD` and the `logs/` reflog.
    /// Windows may write the path with forward slashes and either absolute
    /// (`<main>/.git/worktrees/pool-1`) or relative to the pool.
    fn pool_admin_dir(pool: &Path) -> PathBuf {
        let text = std::fs::read_to_string(pool.join(".git")).expect("the pool's .git file");
        let raw = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))
            .expect("a gitdir line in the pool's .git file")
            .trim()
            .to_string();
        let admin = PathBuf::from(raw);
        if admin.is_absolute() {
            admin
        } else {
            pool.join(admin)
        }
    }

    /// Backdate a pool's Git activity clock by `by`: both files a commit or a
    /// checkout touches — the admin `HEAD` and the `HEAD` reflog.
    fn age_pool_git_files(pool: &Path, by: std::time::Duration) {
        let admin = pool_admin_dir(pool);
        let when = std::time::SystemTime::now() - by;
        for path in [admin.join("HEAD"), admin.join("logs").join("HEAD")] {
            // `set_modified` needs the file opened for writing.
            let file = std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap_or_else(|error| panic!("cannot open {}: {error}", path.display()));
            file.set_modified(when)
                .unwrap_or_else(|error| panic!("cannot age {}: {error}", path.display()));
        }
    }

    #[tokio::test]
    async fn an_orphaned_pool_left_on_its_branch_is_reclaimed_and_reused() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("first provision");
        assert_eq!(pool_index(&pool), Some(1));
        assert_eq!(current_branch(&CliGit, &pool).await.expect("branch"), branch);
        // The worker commits on its branch and its record is then LOST (a
        // zeroed ledger, a crash before the release): nothing ever releases
        // the pool, so it stays checked out on wt/agent-aaaaaaaa.
        std::fs::write(pool.join("worker.txt"), "the lost worker's commit\n").expect("write");
        git_raw(&pool, &["add", "-A"]).expect("add");
        git_raw(&pool, &["commit", "-m", "worker commit"]).expect("commit in the pool");
        let worker_tip = git_raw(&pool, &["rev-parse", "HEAD"])
            .expect("worker tip")
            .trim()
            .to_string();
        // No Git activity for two hours: the worker is long gone.
        age_pool_git_files(&pool, std::time::Duration::from_secs(2 * 60 * 60));
        let (reused, reused_branch) = provision_agent_checkout(
            &CliGit,
            main,
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("second provision");
        assert_eq!(
            pool_index(&reused),
            Some(1),
            "the orphaned pool is reclaimed and reused, not skipped for pool-2"
        );
        assert_eq!(reused, pool);
        assert_eq!(reused_branch, "wt/agent-bbbbbbbb");
        assert_eq!(
            current_branch(&CliGit, &reused).await.expect("branch"),
            reused_branch
        );
        // Reclaiming never deletes or moves the old branch: its commit stays
        // reachable.
        assert_eq!(
            git_raw(repo.path(), &["rev-parse", &branch])
                .expect("old branch")
                .trim(),
            worker_tip,
            "the old agent branch still resolves to the lost worker's commit"
        );
    }

    #[tokio::test]
    async fn a_recently_used_orphan_pool_is_not_reclaimed() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("first provision");
        std::fs::write(pool.join("worker.txt"), "a live worker's work\n").expect("write");
        git_raw(&pool, &["add", "-A"]).expect("add");
        git_raw(&pool, &["commit", "-m", "recent commit"]).expect("commit in the pool");
        // No backdating: that commit is Git activity from a moment ago, and an
        // agent worker on the branch could still be running after a lost record.
        let (second, second_branch) = provision_agent_checkout(
            &CliGit,
            main,
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("second provision");
        assert_eq!(
            pool_index(&second),
            Some(2),
            "a pool with Git activity within the hour is not reclaimed"
        );
        assert_eq!(second_branch, "wt/agent-bbbbbbbb");
        assert_eq!(
            current_branch(&CliGit, &pool).await.expect("branch"),
            branch,
            "the recently used pool stays on its branch"
        );
    }

    #[tokio::test]
    async fn an_orphan_pool_with_uncommitted_work_is_left_alone() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("first provision");
        // Idle for two hours, but with an uncommitted change to a tracked file.
        std::fs::write(pool.join("a.txt"), "work nobody saved elsewhere\n").expect("write");
        age_pool_git_files(&pool, std::time::Duration::from_secs(2 * 60 * 60));
        let (second, _) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("second provision");
        assert_eq!(
            pool_index(&second),
            Some(2),
            "uncommitted work is never discarded: the pool is skipped"
        );
        assert_eq!(
            current_branch(&CliGit, &pool).await.expect("branch"),
            branch,
            "the dirty orphan stays on its branch"
        );
        assert_eq!(
            std::fs::read_to_string(pool.join("a.txt")).expect("the change"),
            "work nobody saved elsewhere\n",
            "the uncommitted change stays intact"
        );
        // The team can name exactly this pool to the lead.
        let orphans = orphan_pools_with_work(&CliGit, main, vec![])
            .await
            .expect("orphan pools with work");
        assert_eq!(orphans.len(), 1, "only the dirty orphan is reported");
        assert!(same_checkout_path(&orphans[0].0, &pool));
        assert_eq!(orphans[0].1, branch);
    }

    #[tokio::test]
    async fn a_linked_pool_is_skipped_without_touching_its_target() {
        let repo = init_repo();
        let pool = repo.path().join(".worktrees/pool-1");
        git_raw(
            repo.path(),
            &[
                "worktree",
                "add",
                "--detach",
                pool.to_str().expect("pool path"),
                "main",
            ],
        )
        .expect("register detached pool");
        let target = repo.path().join("linked-checkout");
        std::fs::rename(&pool, &target).expect("move the real checkout aside");
        if let Err(error) = create_directory_link(&pool, &target) {
            eprintln!("cannot create the pool directory link ({error}); skipping this test");
            return;
        }
        std::fs::write(target.join("marker.txt"), "untouched\n").expect("target marker");

        let checkout = provision_pool_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "wt/agent-linked".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision past the linked pool");

        assert_eq!(pool_index(&checkout), Some(2));
        assert_eq!(
            std::fs::read_to_string(target.join("marker.txt")).expect("marker survives"),
            "untouched\n"
        );
        assert_eq!(
            git_raw(&target, &["rev-parse", "--abbrev-ref", "HEAD"])
                .expect("target HEAD")
                .trim(),
            "HEAD",
            "no switch runs through the link"
        );
        let metadata = std::fs::symlink_metadata(&pool).expect("linked pool metadata");
        assert!(is_link_or_junction(&metadata), "the link itself is left in place");
    }

    #[tokio::test]
    async fn a_fresh_claim_skips_the_pool_and_creates_the_next_index() {
        let repo = init_repo();
        let pool = provision_pool_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "wt/agent-old".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision pool-1");
        release_pool_checkout(&CliGit, repo.path().to_path_buf(), pool.clone(), "wt/agent-old".to_string())
            .await
            .expect("release pool-1");
        let claim = pool.with_file_name("pool-1.claim");
        std::fs::write(&claim, "12345\n").expect("fresh claim");
        let checkout = provision_pool_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "wt/agent-new".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision past a fresh claim");
        assert_eq!(pool_index(&checkout), Some(2));
        assert!(claim.exists(), "another instance's fresh claim remains");
    }

    #[tokio::test]
    async fn a_stale_claim_is_taken_over_and_removed() {
        let repo = init_repo();
        let pool = provision_pool_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "wt/agent-old".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision pool-1");
        release_pool_checkout(&CliGit, repo.path().to_path_buf(), pool.clone(), "wt/agent-old".to_string())
            .await
            .expect("release pool-1");
        let claim = pool.with_file_name("pool-1.claim");
        std::fs::write(&claim, NEVER_LIVE_OWNER_PID.to_string()).expect("stale claim");
        assert!(
            !claim_owner_alive(&claim).expect("probe the stale claim's owner"),
            "the claim owner must be dead by construction, not by a liveness race"
        );
        let file = std::fs::File::options().write(true).open(&claim).expect("claim file");
        file.set_modified(
            std::time::SystemTime::now()
                .checked_sub(std::time::Duration::from_secs(601))
                .expect("stale timestamp"),
        )
        .expect("age the claim");
        let checkout = provision_pool_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "wt/agent-new".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("take over a stale claim");
        assert_eq!(checkout, pool);
        assert!(!claim.exists(), "the owned claim is dropped after provisioning");
    }

    #[tokio::test]
    async fn an_old_claim_with_a_live_owner_is_never_taken_over() {
        let repo = init_repo();
        let pool = provision_pool_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "wt/agent-old".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision pool-1");
        release_pool_checkout(&CliGit, repo.path().to_path_buf(), pool.clone(), "wt/agent-old".to_string())
            .await
            .expect("release pool-1");
        let claim = pool.with_file_name("pool-1.claim");
        std::fs::write(&claim, format!("{}\n", std::process::id())).expect("live claim");
        assert!(
            claim_owner_alive(&claim).expect("probe the live claim's owner"),
            "this test process owns the claim and is alive by definition"
        );
        let file = std::fs::File::options().write(true).open(&claim).expect("claim file");
        file.set_modified(
            std::time::SystemTime::now()
                .checked_sub(std::time::Duration::from_secs(601))
                .expect("old timestamp"),
        )
        .expect("age the live claim");

        let checkout = provision_pool_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "wt/agent-new".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision past a live claim");
        assert_eq!(pool_index(&checkout), Some(2));
        assert!(claim.exists(), "the live owner's old claim remains");
    }

    #[tokio::test]
    async fn a_claim_file_does_not_reserve_a_pool_index() {
        let repo = init_repo();
        let worktrees = repo.path().join(".worktrees");
        std::fs::create_dir_all(&worktrees).expect("worktrees folder");
        std::fs::write(worktrees.join("pool-9.claim"), "12345\n").expect("orphan claim");
        let checkout = provision_pool_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "wt/agent-new".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("claim files are not pools");
        assert_eq!(pool_index(&checkout), Some(1));
        assert!(worktrees.join("pool-9.claim").exists());
    }

    #[tokio::test]
    async fn an_unregistered_pool_folder_reserves_its_index() {
        let repo = init_repo();
        let worktrees = repo.path().join(".worktrees");
        std::fs::create_dir_all(worktrees.join("pool-3")).unwrap();
        // A folder that merely exists (not a registered worktree) is never
        // reused, and its index is never handed out again: the first
        // provision creates pool-4 and leaves pool-3 untouched.
        let (checkout, branch) = provision_agent_checkout(
            &CliGit,
            repo.path().to_path_buf(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        assert_eq!(pool_index(&checkout), Some(4));
        assert_eq!(current_branch(&CliGit, &checkout).await.expect("branch"), branch);
        assert!(
            worktrees.join("pool-3").is_dir(),
            "the unregistered folder is left untouched"
        );
    }

    #[tokio::test]
    async fn release_refuses_dirty_or_foreign_branch_checkouts() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        // Uncommitted work: refused, and everything is retained.
        std::fs::write(pool.join("a.txt"), "dirty\n").unwrap();
        let error = release_pool_checkout(&CliGit, main.clone(), pool.clone(), branch.clone())
            .await
            .expect_err("dirty checkouts are refused");
        assert!(error.contains("uncommitted work"), "{error}");
        assert_eq!(
            std::fs::read_to_string(pool.join("a.txt")).expect("edit"),
            "dirty\n"
        );
        assert_eq!(current_branch(&CliGit, &pool).await.expect("branch"), branch);
        // Restore the edit, then ask for someone else's branch: refused.
        std::fs::write(pool.join("a.txt"), "one\n").unwrap();
        let error = release_pool_checkout(
            &CliGit,
            main.clone(),
            pool.clone(),
            "wt/agent-somebody".to_string(),
        )
        .await
        .expect_err("foreign-branch releases are refused");
        assert!(error.contains("unexpected branch"), "{error}");
        assert_eq!(current_branch(&CliGit, &pool).await.expect("branch"), branch);
        // A path that is not a pool checkout is refused outright.
        let error = release_pool_checkout(&CliGit, main, repo.path().join("a.txt"), branch)
            .await
            .expect_err("non-pool paths are refused");
        assert!(error.contains("not a pool checkout"), "{error}");
    }

    #[tokio::test]
    async fn release_keeps_the_folder_and_frees_the_branch() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        release_pool_checkout(&CliGit, main, pool.clone(), branch.clone())
            .await
            .expect("release");
        // The folder survives, detached.
        assert!(pool.is_dir(), "the pool folder is never removed");
        assert_eq!(
            git_raw(&pool, &["rev-parse", "--abbrev-ref", "HEAD"])
                .expect("head")
                .trim(),
            "HEAD"
        );
        // The detached checkout lets the caller delete the branch.
        git_raw(repo.path(), &["branch", "-d", &branch]).expect("branch delete");
        assert!(
            git_raw(repo.path(), &["branch", "--list", &branch])
                .expect("branch list")
                .trim()
                .is_empty(),
            "the branch is gone after git branch -d"
        );
        assert!(
            git_raw(repo.path(), &["worktree", "list", "--porcelain"])
                .expect("worktree list")
                .contains("pool-1"),
            "the pool stays registered as a worktree"
        );
    }

    #[tokio::test]
    async fn release_is_idempotent_only_when_the_detached_pool_is_clean() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        release_pool_checkout(&CliGit, main.clone(), pool.clone(), branch.clone())
            .await
            .expect("first release");
        let released_head = git_raw(&pool, &["rev-parse", "HEAD"]).expect("released HEAD");

        std::fs::write(pool.join("a.txt"), "dirty\n").expect("dirty detached pool");
        let error = release_pool_checkout(&CliGit, main.clone(), pool.clone(), branch.clone())
            .await
            .expect_err("a dirty detached pool is not released");
        assert!(error.contains("uncommitted"), "{error}");
        git_raw(&pool, &["restore", "a.txt"]).expect("restore clean detached pool");

        release_pool_checkout(&CliGit, main, pool.clone(), branch)
            .await
            .expect("a clean detached pool is already released");
        assert_eq!(
            git_raw(&pool, &["rev-parse", "HEAD"]).expect("unchanged HEAD"),
            released_head
        );
    }

    #[tokio::test]
    async fn discard_and_release_drops_uncommitted_work() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        // The dead worker's uncommitted work...
        write_all(&[
            (pool.join("newdir/inner.txt"), "inner"),
            (pool.join("untracked.txt"), "untracked"),
            (pool.join("target/x"), "warm"),
        ]);
        std::fs::write(pool.join("a.txt"), "dirty\n").unwrap();
        discard_and_release_pool_checkout(&CliGit, main.clone(), pool.clone(), branch.clone())
            .await
            .expect("discard and release");
        assert_eq!(
            std::fs::read_to_string(pool.join("a.txt")).expect("tracked"),
            "one\n",
            "the tracked edit is reset"
        );
        assert!(
            !pool.join("untracked.txt").exists(),
            "untracked files are swept"
        );
        assert!(
            !pool.join("newdir").exists(),
            "untracked directories are swept"
        );
        assert!(
            pool.join("target/x").exists(),
            "ignored caches survive the discard (clean -ffd has no -x)"
        );
        assert_eq!(
            git_raw(&pool, &["rev-parse", "--abbrev-ref", "HEAD"])
                .expect("head")
                .trim(),
            "HEAD",
            "the pool is detached and free again"
        );
        // The freed pool is reused by the next dispatch.
        let (reused, _) = provision_agent_checkout(
            &CliGit,
            main,
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("reuse");
        assert_eq!(reused, pool);
    }

    #[tokio::test]
    async fn rollback_agent_checkout_frees_an_untouched_pool_and_deletes_the_branch() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let base_tip = git_raw(repo.path(), &["rev-parse", "main^{commit}"])
            .expect("base tip")
            .trim()
            .to_string();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "abcdef123456".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        // Uncommitted work blocks the rollback (the branch is retained).
        std::fs::write(pool.join("a.txt"), "dirty\n").unwrap();
        let error = rollback_agent_checkout(
            &CliGit,
            main.clone(),
            "abcdef123456".to_string(),
            pool.clone(),
            base_tip.clone(),
        )
        .await
        .expect_err("dirty checkouts are refused");
        assert!(error.contains("uncommitted work"), "{error}");
        assert_eq!(current_branch(&CliGit, &pool).await.expect("branch"), branch);
        // An untouched checkout rolls back: detached, branch deleted.
        std::fs::write(pool.join("a.txt"), "one\n").unwrap();
        rollback_agent_checkout(&CliGit, main.clone(), "abcdef123456".to_string(), pool.clone(), base_tip)
            .await
            .expect("rollback");
        assert!(pool.is_dir(), "the pool folder is never removed");
        assert_eq!(
            git_raw(&pool, &["rev-parse", "--abbrev-ref", "HEAD"])
                .expect("head")
                .trim(),
            "HEAD"
        );
        assert!(
            git_raw(repo.path(), &["branch", "--list", &branch])
                .expect("branch list")
                .trim()
                .is_empty(),
            "the branch is deleted"
        );
        // The freed pool is handed to the next dispatch.
        let (reused, _) = provision_agent_checkout(
            &CliGit,
            main,
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("reuse");
        assert_eq!(reused, pool);
    }

    /// The `.worktrees/trash-pool-<index>-*` folders present right now.
    fn trash_folders(main_root: &Path, index: u32) -> Vec<PathBuf> {
        let prefix = format!("{POOL_TRASH_PREFIX}{index}-");
        let entries = match std::fs::read_dir(worktrees_dir(main_root)) {
            Ok(entries) => entries,
            Err(_) => return Vec::new(),
        };
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().starts_with(&prefix))
                    .unwrap_or(false)
            })
            .collect()
    }

    /// Wait, bounded (~10 s), until the DETACHED delete of pool `<index>`'s
    /// trash folder has finished — a trim only renames the pool away.
    async fn wait_for_trash_removal(main_root: &Path, index: u32) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !trash_folders(main_root, index).is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the trashed pool-{index} folder is still being deleted after 10 s"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn trim_removes_free_pools_above_the_keep_count() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        // Three attached pools reserve pool-1, pool-2 and pool-3 in turn.
        let mut pools = Vec::new();
        for id in ["aaaaaaaa1111", "bbbbbbbb2222", "cccccccc3333"] {
            let (pool, branch) = provision_agent_checkout(
                &CliGit,
                main.clone(),
                id.to_string(),
                "main".to_string(),
                vec![],
            )
            .await
            .expect("provision");
            assert_eq!(pool_index(&pool), Some(pools.len() as u32 + 1));
            pools.push((pool, branch));
        }
        // pool-1 keeps the previous worker's warm, ignored build cache.
        write_all(&[(pools[0].0.join("target/x"), "x")]);
        for (pool, branch) in &pools {
            release_pool_checkout(&CliGit, main.clone(), pool.clone(), branch.clone())
                .await
                .expect("release");
        }
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 1, vec![])
            .await
            .expect("trim");
        assert_eq!(
            removed,
            vec![pools[2].0.clone(), pools[1].0.clone()],
            "highest index first"
        );
        assert!(!pools[1].0.exists(), "pool-2 is removed");
        assert!(!pools[2].0.exists(), "pool-3 is removed");
        assert!(pools[0].0.is_dir(), "a pool at the keep count stays");
        assert!(
            pools[0].0.join("target/x").exists(),
            "its warm build cache stays"
        );
        let listed = registered_worktrees(&CliGit, repo.path()).await.expect("registered worktrees");
        for (pool, _) in &pools[1..] {
            assert!(
                !listed
                    .iter()
                    .any(|path| same_checkout_path(path, pool)),
                "{} is absent from git worktree list",
                pool.display()
            );
        }
        assert!(
            listed
                .iter()
                .any(|path| same_checkout_path(path, &pools[0].0)),
            "pool-1 stays registered"
        );
        // The folders are renamed away at once; the 10-15 GB of caches go on a
        // detached thread, so wait for it here.
        wait_for_trash_removal(&main, 2).await;
        wait_for_trash_removal(&main, 3).await;
    }

    #[tokio::test]
    async fn trim_reclaims_an_idle_orphan_pool_above_the_cap() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        // pool-1 is held while pool-2 is provisioned, so pool-2 is the one above
        // the slot count by the time pool-1 is released.
        let (pool_one, branch_one) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("first provision");
        assert_eq!(pool_index(&pool_one), Some(1));
        let (pool_two, branch_two) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![pool_one.clone()],
        )
        .await
        .expect("second provision");
        assert_eq!(pool_index(&pool_two), Some(2));
        // pool-2's worker committed and its record was lost: the pool sits on
        // wt/agent-bbbbbbbb, idle for two hours and clean.
        std::fs::write(pool_two.join("worker.txt"), "the lost worker's commit\n").expect("write");
        git_raw(&pool_two, &["add", "-A"]).expect("add");
        git_raw(&pool_two, &["commit", "-m", "worker commit"]).expect("commit in the pool");
        age_pool_git_files(&pool_two, std::time::Duration::from_secs(2 * 60 * 60));
        release_pool_checkout(&CliGit, main.clone(), pool_one.clone(), branch_one)
            .await
            .expect("release pool-1");
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 1, vec![])
            .await
            .expect("trim");
        assert_eq!(removed.len(), 1, "the idle orphan pool above the cap is trimmed");
        assert!(same_checkout_path(&removed[0], &pool_two));
        assert!(
            !worktrees_dir(&main).join("pool-2").exists(),
            "pool-2 is renamed away"
        );
        assert!(pool_one.is_dir(), "the free pool at the cap stays");
        assert!(
            git_raw(&main, &["rev-parse", "--verify", &branch_two]).is_ok(),
            "the orphan's branch is kept, so its commits stay reachable"
        );
        // The folder is renamed away at once; the caches go on a detached
        // thread, so wait for it here.
        wait_for_trash_removal(&main, 2).await;
    }

    #[tokio::test]
    async fn trim_never_removes_held_dirty_or_attached_pools() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let mut pools = Vec::new();
        for id in ["aaaaaaaa1111", "bbbbbbbb2222", "cccccccc3333", "dddddddd4444"] {
            let (pool, branch) = provision_agent_checkout(
                &CliGit,
                main.clone(),
                id.to_string(),
                "main".to_string(),
                vec![],
            )
            .await
            .expect("provision");
            pools.push((pool, branch));
        }
        // pool-2 is free but held by a record; pool-3 is free but dirty;
        // pool-4 still belongs to a worker on its branch.
        release_pool_checkout(&CliGit, main.clone(), pools[1].0.clone(), pools[1].1.clone())
            .await
            .expect("release pool-2");
        release_pool_checkout(&CliGit, main.clone(), pools[2].0.clone(), pools[2].1.clone())
            .await
            .expect("release pool-3");
        std::fs::write(pools[2].0.join("untracked.txt"), "keep\n").expect("untracked work");
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 1, vec![pools[1].0.clone()])
            .await
            .expect("trim");
        assert!(removed.is_empty(), "nothing is removed: {removed:?}");
        for (pool, _) in &pools[1..] {
            assert!(pool.is_dir(), "{} stays", pool.display());
        }
        assert_eq!(
            current_branch(&CliGit, &pools[3].0).await.expect("branch"),
            pools[3].1,
            "the attached pool is untouched"
        );
    }

    #[tokio::test]
    async fn trim_skips_a_pool_with_a_live_claim() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let (pool_1, _) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("first provision");
        let (pool_2, branch_2) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("second provision");
        release_pool_checkout(&CliGit, main.clone(), pool_2.clone(), branch_2)
            .await
            .expect("release");
        // Another instance holds the claim: a fresh claim owned by this live
        // process must keep the trim away from the pool.
        let claim = pool_2.with_file_name("pool-2.claim");
        std::fs::write(&claim, format!("{}\n", std::process::id())).expect("claim file");
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 1, vec![])
            .await
            .expect("trim");
        assert!(removed.is_empty(), "nothing is removed: {removed:?}");
        assert!(pool_1.is_dir(), "pool-1 stays");
        assert!(pool_2.is_dir(), "a claimed pool stays");
        assert!(claim.exists(), "another instance's claim is left alone");
    }

    #[tokio::test]
    async fn trim_removes_a_pool_whose_link_points_outside_without_following_it() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let (pool_1, _) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("first provision");
        let (pool_2, branch_2) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("second provision");
        // A dependency linked in from OUTSIDE the pool — the npm workspace
        // junction that outlives git's own removal on Windows.
        let outside = tempfile::tempdir().expect("outside folder");
        std::fs::write(outside.path().join("keep.txt"), "keep\n").expect("outside file");
        let link = pool_2.join("node_modules").join("linked");
        std::fs::create_dir_all(link.parent().expect("link parent")).expect("node_modules");
        create_directory_link(&link, outside.path()).expect("directory link");
        release_pool_checkout(&CliGit, main.clone(), pool_2.clone(), branch_2)
            .await
            .expect("release");
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 1, vec![])
            .await
            .expect("trim");
        assert_eq!(removed, vec![pool_2.clone()]);
        assert!(!pool_2.exists(), "the pool folder is gone, link included");
        assert!(
            !registered_worktrees(&CliGit, repo.path()).await
                .expect("registered worktrees")
                .iter()
                .any(|path| same_checkout_path(path, &pool_2)),
            "the moved pool is deregistered right away"
        );
        // The trash folder is deleted on a detached thread: wait for it before
        // asserting the link's target survived.
        wait_for_trash_removal(&main, 2).await;
        assert!(
            outside.path().join("keep.txt").exists(),
            "removal never follows the link: its target survives"
        );
        assert!(pool_1.is_dir(), "a pool at the keep count stays");
    }

    #[tokio::test]
    async fn trim_with_keep_at_or_above_the_highest_index_removes_nothing() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        let mut pools = Vec::new();
        for id in ["aaaaaaaa1111", "bbbbbbbb2222"] {
            let (pool, branch) = provision_agent_checkout(
                &CliGit,
                main.clone(),
                id.to_string(),
                "main".to_string(),
                vec![],
            )
            .await
            .expect("provision");
            release_pool_checkout(&CliGit, main.clone(), pool.clone(), branch)
                .await
                .expect("release");
            pools.push(pool);
        }
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 5, vec![])
            .await
            .expect("trim");
        assert!(removed.is_empty(), "nothing is removed: {removed:?}");
        for pool in &pools {
            assert!(pool.is_dir(), "{} stays below a higher keep", pool.display());
        }
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 2, vec![])
            .await
            .expect("trim");
        assert!(removed.is_empty(), "keep == the highest index: {removed:?}");
        for pool in &pools {
            assert!(pool.is_dir(), "{} stays at the keep count", pool.display());
        }
    }

    #[tokio::test]
    async fn trim_sweeps_leftover_trash_folders() {
        let repo = init_repo();
        let main = repo.path().to_path_buf();
        // A trim (or an app run) that stopped before its background delete
        // finished leaves a trash folder behind.
        let leftover = worktrees_dir(&main).join("trash-pool-9-1");
        write_all(&[(leftover.join("leftover"), "x")]);
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 1, vec![])
            .await
            .expect("trim");
        assert!(removed.is_empty(), "no pool is removed: {removed:?}");
        wait_for_trash_removal(&main, 9).await;
        assert!(!leftover.exists(), "the leftover trash is swept");
    }

    /// Windows only: a handle opened without sharing makes the rename of the
    /// pool folder fail, and a failed rename must leave the pool untouched
    /// (never half-deleted).
    #[cfg(windows)]
    #[tokio::test]
    async fn trim_skips_a_pool_whose_rename_fails() {
        use std::os::windows::fs::OpenOptionsExt;

        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let (pool_1, _) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("first provision");
        let (pool_2, branch_2) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "bbbbbbbb2222".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("second provision");
        release_pool_checkout(&CliGit, main.clone(), pool_2.clone(), branch_2)
            .await
            .expect("release");
        // An ignored file (a target/ cache) held open without sharing blocks
        // the folder rename while keeping the checkout clean.
        let held = pool_2.join("target").join("held.txt");
        write_all(&[(held.clone(), "held\n")]);
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&held)
            .expect("hold the cache file open");
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 1, vec![])
            .await
            .expect("trim");
        assert!(removed.is_empty(), "the pool is skipped: {removed:?}");
        assert!(pool_2.is_dir(), "the pool stays intact");
        assert!(held.exists(), "its files stay");
        assert!(
            registered_worktrees(&CliGit, repo.path()).await
                .expect("registered worktrees")
                .iter()
                .any(|path| same_checkout_path(path, &pool_2)),
            "the pool stays registered"
        );
        assert!(
            trash_folders(&main, 2).is_empty(),
            "a failed rename leaves no trash behind"
        );
        assert!(pool_1.is_dir(), "pool-1 stays");
        drop(handle);
    }

    /// The `target/.trash-*` entries of a pool checkout present right now.
    fn target_trash_folders(checkout: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(checkout.join("target")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().starts_with(POOL_TARGET_TRASH_PREFIX))
                    .unwrap_or(false)
            })
            .collect()
    }

    /// Wait, bounded (~10 s), until the DETACHED delete of a pool's trimmed
    /// target caches has finished — a trim only renames them away.
    async fn wait_for_target_trash_removal(checkout: &Path) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !target_trash_folders(checkout).is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "a trimmed target cache of {} is still being deleted after 10 s",
                checkout.display()
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Provision a pool for `agent_id` and release it WITHOUT the release
    /// path's detached trim, so the only trim a test sees is the one it starts.
    async fn released_pool_without_trim(main: &Path, agent_id: &str) -> PathBuf {
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.to_path_buf(),
            agent_id.to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        release_pool_checkout_impl(&CliGit, main, &pool, &branch)
            .await
            .expect("release");
        pool
    }

    #[tokio::test]
    async fn trim_removes_incremental_above_the_cap_and_keeps_deps() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let pool = released_pool_without_trim(&main, "aaaaaaaa1111").await;
        let target = pool.join("target");
        write_all(&[
            (target.join("debug/incremental/session/state"), "state"),
            (target.join("debug/deps/libmnemo.rlib"), "rlib"),
            (target.join("debug/build/crate/output"), "build"),
            (target.join("debug/examples/demo.exe"), "exe"),
            (target.join("llvm-cov-target/profraw/run.profraw"), "cov"),
            (target.join(".tmp1234/leftover"), "temp"),
            (target.join("tmp/cargo-tmpdir"), "cargo"),
            // A trim whose detached delete did not finish leaves trash behind.
            (target.join(".trash-incremental-1/previous"), "stale"),
        ]);
        // A cap of one byte: the fixture is above it, so the trim must run.
        let trimmed = trim_pool_target_cache_above(&pool, 1);
        assert_eq!(
            trimmed,
            vec![
                target.join("debug").join("incremental"),
                target.join("llvm-cov-target"),
                target.join(".tmp1234"),
            ],
            "incremental state, coverage output and killed-test temp dirs are trimmed"
        );
        for gone in ["debug/incremental", "llvm-cov-target", ".tmp1234"] {
            assert!(!target.join(gone).exists(), "{gone} is gone");
        }
        for kept in [
            "debug/deps/libmnemo.rlib",
            "debug/build/crate/output",
            "debug/examples/demo.exe",
            "tmp/cargo-tmpdir",
        ] {
            assert!(
                target.join(kept).exists(),
                "{kept} is a reusable cache and stays"
            );
        }
        wait_for_target_trash_removal(&pool).await;
        assert!(
            target_trash_folders(&pool).is_empty(),
            "the leftover trash and the trimmed caches are deleted"
        );
    }

    #[tokio::test]
    async fn trim_leaves_a_small_target_alone() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let pool = released_pool_without_trim(&main, "aaaaaaaa1111").await;
        let target = pool.join("target");
        write_all(&[
            (target.join("debug/incremental/session/state"), "state"),
            (target.join("debug/deps/libmnemo.rlib"), "rlib"),
            (target.join("llvm-cov-target/profraw/run.profraw"), "cov"),
            (target.join(".tmp1234/leftover"), "temp"),
        ]);
        // The production cap is 20 GiB: this target is far below it, so the
        // detached trim of the free pool keeps every cache it has.
        spawn_pool_target_cache_trim_with_cap(main.clone(), vec![], POOL_TARGET_TRIM_CAP_BYTES)
            .await
            .expect("the trim task finishes");
        for kept in [
            "debug/incremental/session/state",
            "debug/deps/libmnemo.rlib",
            "llvm-cov-target/profraw/run.profraw",
            ".tmp1234/leftover",
        ] {
            assert!(target.join(kept).exists(), "a small target keeps {kept}");
        }
        assert!(
            target_trash_folders(&pool).is_empty(),
            "a small target is not trimmed at all"
        );
    }

    /// Regression (trim-scan-under-pool-lock): the awaited idle-pool trim must
    /// never run a free pool's target size scan, because the team calls it
    /// while holding the checkout pool lock (dispatch) or the merge lock
    /// (merge), and the scan of a 15-45 GB target takes seconds. The scan runs
    /// on the detached task the team starts only after dropping the lock.
    #[tokio::test]
    async fn trim_pool_checkouts_returns_before_the_target_scan_finishes() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let pool = released_pool_without_trim(&main, "aaaaaaaa1111").await;
        let target = pool.join("target");
        write_all(&[(target.join("debug/incremental/session/state"), "state")]);
        // Hold the scan of THIS pool. A scan the awaited call ran itself would
        // enter the gate and block there.
        let gate = trim_scan_gate::hold(&target);
        let removed = trim_pool_checkouts(&CliGit, main.clone(), 1, vec![])
            .await
            .expect("trim");
        assert!(removed.is_empty(), "nothing is removed: {removed:?}");
        assert!(
            !gate.was_entered(),
            "trim_pool_checkouts ran the target scan on the caller's thread"
        );
        // The detached task — started the way trim_idle_pools starts it, after
        // the call returned — is now in the held scan, and nothing is trimmed.
        let trim = spawn_pool_target_cache_trim_with_cap(main.clone(), vec![], 1);
        assert!(
            gate.wait_until_scanning(),
            "the detached trim task never started the scan"
        );
        assert!(
            target.join("debug/incremental/session/state").exists(),
            "the trim finished before its scan was released"
        );
        drop(gate);
        trim.await.expect("the detached trim task finishes");
        assert!(
            !target.join("debug/incremental").exists(),
            "the detached task trims after the caller returned"
        );
        wait_for_target_trash_removal(&pool).await;
    }

    #[tokio::test]
    async fn trim_never_touches_a_busy_pool() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let mut pools = Vec::new();
        for id in ["aaaaaaaa1111", "bbbbbbbb2222", "cccccccc3333"] {
            pools.push(
                provision_agent_checkout(
                    &CliGit,
                    main.clone(),
                    id.to_string(),
                    "main".to_string(),
                    vec![],
                )
                .await
                .expect("provision"),
            );
        }
        // pool-1 belongs to a worker that is still building in it. pool-2 was
        // released, but another instance holds its claim; pool-3 was released,
        // but a live worker record still holds it.
        for (pool, branch) in &pools[1..] {
            release_pool_checkout_impl(&CliGit, &main, pool, branch)
                .await
                .expect("release");
        }
        let [busy, claimed, held] = [0, 1, 2].map(|index| pools[index].0.clone());
        assert_eq!(pool_index(&held), Some(3));
        for pool in [&busy, &claimed, &held] {
            write_all(&[
                (pool.join("target/debug/incremental/session/state"), "state"),
                (pool.join("target/debug/deps/libmnemo.rlib"), "rlib"),
            ]);
        }
        let claim = claimed.with_file_name("pool-2.claim");
        std::fs::write(&claim, format!("{}\n", std::process::id())).expect("claim file");
        // A cap of one byte: every target is above it, so anything that stays
        // is guarded by the pool being in use.
        spawn_pool_target_cache_trim_with_cap(main.clone(), vec![held.clone()], 1)
            .await
            .expect("the trim task finishes");
        for pool in [&busy, &claimed, &held] {
            assert!(
                pool.join("target/debug/incremental/session/state").exists(),
                "a busy pool keeps its caches: {}",
                pool.display()
            );
        }
        assert!(claim.exists(), "another instance's claim is left alone");
        // The claim is gone: pool-2 is FREE now and is trimmed, while the
        // worker's pool-1 and the held pool-3 stay untouched.
        std::fs::remove_file(&claim).expect("drop the claim");
        spawn_pool_target_cache_trim_with_cap(main.clone(), vec![held.clone()], 1)
            .await
            .expect("the trim task finishes");
        assert!(
            !claimed.join("target/debug/incremental").exists(),
            "the free pool's incremental state is trimmed"
        );
        assert!(
            claimed.join("target/debug/deps/libmnemo.rlib").exists(),
            "its warm deps stay"
        );
        for pool in [&busy, &held] {
            assert!(
                pool.join("target/debug/incremental/session/state").exists(),
                "{} is still untouched",
                pool.display()
            );
        }
        assert!(!claim.exists(), "the trim releases its own claim");
        wait_for_target_trash_removal(&claimed).await;
    }

    #[tokio::test]
    async fn release_sweeps_the_pool_target_trash() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        // A trim whose detached delete did not finish leaves its trash in
        // target/; releasing the pool starts the detached trim that sweeps it.
        let leftover = pool
            .join("target")
            .join(format!("{POOL_TARGET_TRASH_PREFIX}1-incremental"));
        write_all(&[(leftover.join("state"), "state")]);
        release_pool_checkout(&CliGit, main, pool.clone(), branch)
            .await
            .expect("release");
        wait_for_target_trash_removal(&pool).await;
        assert!(
            !leftover.exists(),
            "the release sweeps the leftover target cache trash"
        );
    }

    #[tokio::test]
    async fn the_free_check_reads_head_without_git() {
        let repo = init_repo_ignoring_pool_caches();
        let main = repo.path().to_path_buf();
        let (pool, branch) = provision_agent_checkout(
            &CliGit,
            main.clone(),
            "aaaaaaaa1111".to_string(),
            "main".to_string(),
            vec![],
        )
        .await
        .expect("provision");
        assert!(
            !pool_head_is_detached(&pool),
            "a worker's pool is on its branch"
        );
        release_pool_checkout_impl(&CliGit, &main, &pool, &branch)
            .await
            .expect("release");
        assert!(pool_head_is_detached(&pool), "a released pool is detached");
        assert!(
            !pool_head_is_detached(&main),
            "the main checkout (a .git directory) is never a free pool"
        );
    }
}
