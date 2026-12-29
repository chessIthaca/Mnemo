// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The git seam (plan 347f4f78): every git call Mnemo2's team and pool code
//! makes goes through the [`Git`] trait. Production uses [`CliGit`], which
//! runs today's argument vectors through `tokio::process`; logic tests use an
//! in-memory fake (`mnemo2::git_fake`), and contract tests keep the two in
//! agreement. Design: `.coding/openspec/changes/git-seam/design.md` §2.
//!
//! The process setup (`CREATE_NO_WINDOW`) lives in
//! [`crate::project::git_ops::tokio_git_command`], so this file has no
//! platform-specific code.

use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;

use crate::project::git_ops::tokio_git_command;

pub type GitResult<T> = Result<T, GitError>;

/// Why a git operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    /// git could not be started (no binary, bad working directory).
    Spawn { root: PathBuf, message: String },
    /// git ran and exited unsuccessfully.
    Failed {
        args: Vec<String>,
        code: Option<i32>,
        stderr: String,
        stdout: String,
    },
    /// The fake does not model this operation or input (tests only; the real
    /// implementation never returns it).
    Unsupported { op: &'static str, detail: String },
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitError::Spawn { root, message } => {
                write!(f, "could not run git in {}: {message}", root.display())
            }
            GitError::Failed {
                args,
                stderr,
                stdout,
                ..
            } => {
                write!(f, "git {} failed: {}", args.join(" "), stderr.trim())?;
                let stdout = stdout.trim();
                if !stdout.is_empty() {
                    write!(f, "\n{stdout}")?;
                }
                Ok(())
            }
            GitError::Unsupported { op, detail } => {
                write!(f, "fake git does not support {op}: {detail}")
            }
        }
    }
}

impl std::error::Error for GitError {}

impl From<GitError> for String {
    fn from(error: GitError) -> String {
        error.to_string()
    }
}

/// Which untracked files `status` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Untracked {
    /// `--untracked-files=normal` (git's default): an untracked directory is one entry `dir/`.
    Normal,
    /// `-uall`: every untracked file.
    All,
}

/// One `git status --porcelain -z` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    /// The two status letters, e.g. `" M"`, `"A "`, `"??"`, `"UU"`.
    pub code: String,
    /// The path (the new path of a rename or copy).
    pub path: String,
    /// The source path of a rename or copy.
    pub orig_path: Option<String>,
}

impl StatusEntry {
    /// The porcelain v1 line `"XY path"` (`"XY orig -> path"` for a rename),
    /// for messages that quote status output.
    pub fn line(&self) -> String {
        match &self.orig_path {
            Some(orig) => format!("{} {orig} -> {}", self.code, self.path),
            None => format!("{} {}", self.code, self.path),
        }
    }
}

/// What `clean` removes.
#[derive(Debug, Clone, Copy)]
pub struct Clean<'a> {
    /// `-x`: ignored files too.
    pub ignored: bool,
    /// `-e <pattern>` exclusions (gitignore syntax).
    pub excludes: &'a [&'a str],
}

/// Result of a `--no-ff` merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// The merge succeeded; `head` is HEAD afterwards (unchanged when the
    /// revision was already merged).
    Merged { head: String },
    /// The merge stopped on conflicts in `paths` (sorted); the merge is left
    /// in progress for the caller to abort.
    Conflict { paths: Vec<String> },
}

/// One `git worktree list --porcelain -z` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    /// HEAD commit; `None` for a bare entry.
    pub head: Option<String>,
    /// Short branch name (`wt/agent-x`, without `refs/heads/`); `None` when detached.
    pub branch: Option<String>,
    pub prunable: bool,
}

#[async_trait::async_trait]
pub trait Git: Send + Sync + 'static {
    // ---- repository ----
    /// `git init --initial-branch=<branch> <root>`
    async fn init(&self, root: &Path, initial_branch: &str) -> GitResult<()>;
    /// `git rev-parse --path-format=absolute --git-common-dir` (absolute).
    async fn common_dir(&self, root: &Path) -> GitResult<PathBuf>;
    /// `git rev-parse --show-toplevel`
    async fn top_level(&self, root: &Path) -> GitResult<PathBuf>;

    // ---- read ----
    /// `git rev-parse HEAD`
    async fn head(&self, root: &Path) -> GitResult<String>;
    /// `git rev-parse --verify --quiet <rev>^{commit}`. `Ok(None)` when `rev`
    /// names nothing (exit 1, no output).
    async fn resolve(&self, root: &Path, rev: &str) -> GitResult<Option<String>>;
    /// `git rev-parse --abbrev-ref HEAD`; `Ok(None)` on a detached HEAD.
    async fn current_branch(&self, root: &Path) -> GitResult<Option<String>>;
    /// `git rev-parse -q --verify MERGE_HEAD` succeeded.
    async fn merge_in_progress(&self, root: &Path) -> GitResult<bool>;
    /// `git status --porcelain -z` plus `-uall` (All) or
    /// `--untracked-files=normal` (Normal). Entries in git's order.
    async fn status(&self, root: &Path, untracked: Untracked) -> GitResult<Vec<StatusEntry>>;
    /// `git diff --numstat <base> <tip>`: raw stdout, untrimmed (phase3 parses it).
    async fn diff_numstat(&self, root: &Path, base: &str, tip: &str) -> GitResult<String>;
    /// `git diff --name-only <base> <tip>`: the paths, in git's order.
    async fn diff_names(&self, root: &Path, base: &str, tip: &str) -> GitResult<Vec<String>>;
    /// `git merge-base <a> <b>`; `Ok(None)` when they share no commit (exit 1).
    async fn merge_base(&self, root: &Path, a: &str, b: &str) -> GitResult<Option<String>>;
    /// `git merge-base --is-ancestor <ancestor> <descendant>` (exit 0 / 1).
    async fn is_ancestor(&self, root: &Path, ancestor: &str, descendant: &str) -> GitResult<bool>;
    /// `git rev-list --count <from>..<to>`
    async fn count_commits(&self, root: &Path, from: &str, to: &str) -> GitResult<u64>;
    /// `git log -1 --format=%s <rev>`
    async fn subject(&self, root: &Path, rev: &str) -> GitResult<String>;
    /// `git for-each-ref --format=%(refname)%00%(objectname) <prefix>`:
    /// `(full ref name, sha)` sorted by ref name.
    async fn refs(&self, root: &Path, prefix: &str) -> GitResult<Vec<(String, String)>>;
    /// `git worktree list --porcelain -z`: the main worktree first.
    async fn worktrees(&self, root: &Path) -> GitResult<Vec<WorktreeEntry>>;

    // ---- write ----
    /// `git add -- <paths>`; an empty slice is `git add -A`.
    async fn stage(&self, root: &Path, paths: &[&str]) -> GitResult<()>;
    /// `git reset -- <paths>`
    async fn unstage(&self, root: &Path, paths: &[&str]) -> GitResult<()>;
    /// `git commit -m <message>`, then `rev-parse HEAD`; returns the new HEAD.
    async fn commit(&self, root: &Path, message: &str) -> GitResult<String>;
    /// `git commit -m <message> -- <paths>`, then `rev-parse HEAD`; returns the
    /// new HEAD. Commits the working-tree state of exactly `paths` (a path gone
    /// from disk is committed as deleted, also when the deletion is already
    /// staged) and leaves every other staged change staged. An empty slice is
    /// an error, because git would read it as a plain commit of the whole
    /// index.
    async fn commit_paths(
        &self,
        root: &Path,
        message: &str,
        paths: &[&str],
    ) -> GitResult<String>;
    /// `git merge --no-ff --no-edit <rev> -m <message>`. On failure:
    /// `git diff --name-only --diff-filter=U`; non-empty → `Conflict` (merge
    /// left in progress), empty → `Err(Failed)` of the merge itself.
    /// On success: `rev-parse HEAD` → `Merged { head }`.
    async fn merge_no_ff(&self, root: &Path, rev: &str, message: &str) -> GitResult<MergeOutcome>;
    /// `git merge --ff-only <rev>`
    async fn merge_ff_only(&self, root: &Path, rev: &str) -> GitResult<()>;
    /// `git merge --abort`
    async fn merge_abort(&self, root: &Path) -> GitResult<()>;
    /// `git reset --merge`
    async fn reset_merge(&self, root: &Path) -> GitResult<()>;
    /// `git reset --hard [<rev>]`
    async fn reset_hard(&self, root: &Path, rev: Option<&str>) -> GitResult<()>;
    /// `git clean -ffd[x] [-e <pattern>]…`
    async fn clean(&self, root: &Path, mode: Clean<'_>) -> GitResult<()>;
    /// `git switch --detach [<rev>]`
    async fn switch_detach(&self, root: &Path, rev: Option<&str>) -> GitResult<()>;
    /// `git switch -c <branch>`
    async fn switch_create(&self, root: &Path, branch: &str) -> GitResult<()>;
    /// `git checkout -B <branch> [<rev>]`
    async fn checkout_reset_branch(
        &self,
        root: &Path,
        branch: &str,
        rev: Option<&str>,
    ) -> GitResult<()>;
    /// `git switch --quiet <branch>` onto an existing branch.
    async fn switch_branch(&self, root: &Path, branch: &str) -> GitResult<()>;
    /// `git reset --quiet --keep <rev>`: HEAD moves to `rev`, refusing to
    /// overwrite local changes in the files it has to touch.
    async fn reset_keep(&self, root: &Path, rev: &str) -> GitResult<()>;
    /// `git branch -d <branch>` (`force`: `-D`)
    async fn branch_delete(&self, root: &Path, branch: &str, force: bool) -> GitResult<()>;
    /// `git update-ref <name> <sha> [<old>]`
    async fn update_ref(
        &self,
        root: &Path,
        name: &str,
        sha: &str,
        old: Option<&str>,
    ) -> GitResult<()>;
    /// `git update-ref -d <name> [<old>]`
    async fn delete_ref(&self, root: &Path, name: &str, old: Option<&str>) -> GitResult<()>;
    /// `git worktree add -b <branch> <path> <base>` or, without a branch,
    /// `git worktree add --detach <path> <base>`; `root` is the main checkout.
    async fn worktree_add(
        &self,
        root: &Path,
        path: &Path,
        new_branch: Option<&str>,
        base: &str,
    ) -> GitResult<()>;
    /// `git worktree remove --force <path>`
    async fn worktree_remove(&self, root: &Path, path: &Path) -> GitResult<()>;
    /// `git worktree prune`
    async fn worktree_prune(&self, root: &Path) -> GitResult<()>;

    // ---- passthrough ----
    /// `git <args>` in `root`, exactly like `phase3::git`: the raw `Output`
    /// whatever the exit code. For everything the fake does not model:
    /// bundles, fetch, `apply -R`, `revert`, unified diffs, `diff --stat`,
    /// `log --oneline`, `diff-tree`, `for-each-ref` with `ahead-behind`,
    /// bare-repo commands. `FakeGit` answers stubbed prefixes, `show
    /// <rev>:<path>` and `worktree list --porcelain -z`.
    async fn run(&self, root: &Path, args: &[&str]) -> GitResult<Output>;
}

/// The production implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct CliGit;

/// A shared handle to [`CliGit`] for options structs.
pub fn cli_git() -> Arc<dyn Git> {
    Arc::new(CliGit)
}

/// Run `git <args>` in `root`; any exit code is `Ok`.
async fn output(root: &Path, args: &[&str]) -> GitResult<Output> {
    tokio_git_command(root, args)
        .output()
        .await
        .map_err(|error| GitError::Spawn {
            root: root.to_path_buf(),
            message: error.to_string(),
        })
}

/// The `Failed` error for an unsuccessful `output`.
fn failed(args: &[&str], output: &Output) -> GitError {
    GitError::Failed {
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    }
}

/// Run `git <args>` and require success; the output on success.
async fn checked(root: &Path, args: &[&str]) -> GitResult<Output> {
    let output = output(root, args).await?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(failed(args, &output))
    }
}

/// Run `git <args>`: success → trimmed stdout; failure → `Failed`.
async fn value(root: &Path, args: &[&str]) -> GitResult<String> {
    let output = checked(root, args).await?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Run `git <args>` and discard stdout.
async fn run_ok(root: &Path, args: &[&str]) -> GitResult<()> {
    checked(root, args).await.map(|_| ())
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Parse `git status --porcelain -z` records: `XY path\0`, plus
/// `orig\0` after a rename or copy.
fn parse_status_z(stdout: &[u8]) -> Vec<StatusEntry> {
    let text = String::from_utf8_lossy(stdout);
    let mut records = text.split('\0');
    let mut entries = Vec::new();
    while let Some(record) = records.next() {
        if record.len() < 3 {
            continue;
        }
        let code = record[..2].to_string();
        let path = record[3..].to_string();
        let orig_path = if code.contains('R') || code.contains('C') {
            records.next().map(str::to_string)
        } else {
            None
        };
        entries.push(StatusEntry {
            code,
            path,
            orig_path,
        });
    }
    entries
}

/// Parse `git worktree list --porcelain -z`: attribute lines end with NUL,
/// an empty line ends a record.
fn parse_worktrees_z(stdout: &[u8]) -> Vec<WorktreeEntry> {
    let text = String::from_utf8_lossy(stdout);
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;
    for line in text.split('\0') {
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(WorktreeEntry {
                path: PathBuf::from(path),
                head: None,
                branch: None,
                prunable: false,
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if line.is_empty() {
            entries.push(current.take().expect("current entry"));
        } else if let Some(head) = line.strip_prefix("HEAD ") {
            entry.head = Some(head.to_string());
        } else if let Some(branch) = line.strip_prefix("branch ") {
            entry.branch = Some(
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_string(),
            );
        } else if line == "prunable" || line.starts_with("prunable ") {
            entry.prunable = true;
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }
    entries
}

#[async_trait::async_trait]
impl Git for CliGit {
    async fn init(&self, root: &Path, initial_branch: &str) -> GitResult<()> {
        std::fs::create_dir_all(root).map_err(|error| GitError::Spawn {
            root: root.to_path_buf(),
            message: error.to_string(),
        })?;
        let branch = format!("--initial-branch={initial_branch}");
        let root_arg = path_arg(root);
        run_ok(root, &["init", &branch, &root_arg]).await
    }

    async fn common_dir(&self, root: &Path) -> GitResult<PathBuf> {
        value(
            root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await
        .map(PathBuf::from)
    }

    async fn top_level(&self, root: &Path) -> GitResult<PathBuf> {
        value(root, &["rev-parse", "--show-toplevel"])
            .await
            .map(PathBuf::from)
    }

    async fn head(&self, root: &Path) -> GitResult<String> {
        value(root, &["rev-parse", "HEAD"]).await
    }

    async fn resolve(&self, root: &Path, rev: &str) -> GitResult<Option<String>> {
        let spec = format!("{rev}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", spec.as_str()];
        let output = output(root, &args).await?;
        if output.status.success() {
            return Ok(Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string(),
            ));
        }
        if output.status.code() == Some(1) && output.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        Err(failed(&args, &output))
    }

    async fn current_branch(&self, root: &Path) -> GitResult<Option<String>> {
        let branch = value(root, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
        Ok((branch != "HEAD").then_some(branch))
    }

    async fn merge_in_progress(&self, root: &Path) -> GitResult<bool> {
        let args = ["rev-parse", "-q", "--verify", "MERGE_HEAD"];
        let output = output(root, &args).await?;
        if output.status.success() {
            Ok(true)
        } else if output.status.code() == Some(1) {
            Ok(false)
        } else {
            Err(failed(&args, &output))
        }
    }

    async fn status(&self, root: &Path, untracked: Untracked) -> GitResult<Vec<StatusEntry>> {
        let mode = match untracked {
            Untracked::All => "-uall",
            Untracked::Normal => "--untracked-files=normal",
        };
        let output = checked(root, &["status", "--porcelain", "-z", mode]).await?;
        Ok(parse_status_z(&output.stdout))
    }

    async fn diff_numstat(&self, root: &Path, base: &str, tip: &str) -> GitResult<String> {
        let output = checked(root, &["diff", "--numstat", base, tip]).await?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn diff_names(&self, root: &Path, base: &str, tip: &str) -> GitResult<Vec<String>> {
        let output = checked(root, &["diff", "--name-only", base, tip]).await?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect())
    }

    async fn merge_base(&self, root: &Path, a: &str, b: &str) -> GitResult<Option<String>> {
        let args = ["merge-base", a, b];
        let output = output(root, &args).await?;
        if output.status.success() {
            Ok(Some(
                String::from_utf8_lossy(&output.stdout).trim().to_string(),
            ))
        } else if output.status.code() == Some(1) {
            Ok(None)
        } else {
            Err(failed(&args, &output))
        }
    }

    async fn is_ancestor(&self, root: &Path, ancestor: &str, descendant: &str) -> GitResult<bool> {
        let args = ["merge-base", "--is-ancestor", ancestor, descendant];
        let output = output(root, &args).await?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failed(&args, &output)),
        }
    }

    async fn count_commits(&self, root: &Path, from: &str, to: &str) -> GitResult<u64> {
        let range = format!("{from}..{to}");
        let args = ["rev-list", "--count", range.as_str()];
        let output = checked(root, &args).await?;
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<u64>()
            .map_err(|_| failed(&args, &output))
    }

    async fn subject(&self, root: &Path, rev: &str) -> GitResult<String> {
        value(root, &["log", "-1", "--format=%s", rev]).await
    }

    async fn refs(&self, root: &Path, prefix: &str) -> GitResult<Vec<(String, String)>> {
        let output = checked(
            root,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                prefix,
            ],
        )
        .await?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (name, sha) = line.split_once('\0')?;
                Some((name.to_string(), sha.trim().to_string()))
            })
            .collect())
    }

    async fn worktrees(&self, root: &Path) -> GitResult<Vec<WorktreeEntry>> {
        let output = checked(root, &["worktree", "list", "--porcelain", "-z"]).await?;
        Ok(parse_worktrees_z(&output.stdout))
    }

    async fn stage(&self, root: &Path, paths: &[&str]) -> GitResult<()> {
        if paths.is_empty() {
            return run_ok(root, &["add", "-A"]).await;
        }
        let mut args = vec!["add", "--"];
        args.extend_from_slice(paths);
        run_ok(root, &args).await
    }

    async fn unstage(&self, root: &Path, paths: &[&str]) -> GitResult<()> {
        let mut args = vec!["reset", "--"];
        args.extend_from_slice(paths);
        run_ok(root, &args).await
    }

    async fn commit(&self, root: &Path, message: &str) -> GitResult<String> {
        run_ok(root, &["commit", "-m", message]).await?;
        value(root, &["rev-parse", "HEAD"]).await
    }

    async fn commit_paths(&self, root: &Path, message: &str, paths: &[&str]) -> GitResult<String> {
        if paths.is_empty() {
            return Err(GitError::Failed {
                args: vec![
                    "commit".to_string(),
                    "-m".to_string(),
                    message.to_string(),
                    "--".to_string(),
                ],
                code: None,
                stderr: "no paths to commit".to_string(),
                stdout: String::new(),
            });
        }
        let mut args = vec!["commit", "-m", message, "--"];
        args.extend_from_slice(paths);
        run_ok(root, &args).await?;
        value(root, &["rev-parse", "HEAD"]).await
    }

    async fn merge_no_ff(&self, root: &Path, rev: &str, message: &str) -> GitResult<MergeOutcome> {
        let args = ["merge", "--no-ff", "--no-edit", rev, "-m", message];
        let merge = output(root, &args).await?;
        if !merge.status.success() {
            let conflicts = checked(root, &["diff", "--name-only", "--diff-filter=U"]).await?;
            let mut paths: Vec<String> = String::from_utf8_lossy(&conflicts.stdout)
                .lines()
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            if paths.is_empty() {
                return Err(failed(&args, &merge));
            }
            paths.sort();
            return Ok(MergeOutcome::Conflict { paths });
        }
        let head = value(root, &["rev-parse", "HEAD"]).await?;
        Ok(MergeOutcome::Merged { head })
    }

    async fn merge_ff_only(&self, root: &Path, rev: &str) -> GitResult<()> {
        run_ok(root, &["merge", "--ff-only", rev]).await
    }

    async fn merge_abort(&self, root: &Path) -> GitResult<()> {
        run_ok(root, &["merge", "--abort"]).await
    }

    async fn reset_merge(&self, root: &Path) -> GitResult<()> {
        run_ok(root, &["reset", "--merge"]).await
    }

    async fn reset_hard(&self, root: &Path, rev: Option<&str>) -> GitResult<()> {
        let mut args = vec!["reset", "--hard"];
        args.extend(rev);
        run_ok(root, &args).await
    }

    async fn clean(&self, root: &Path, mode: Clean<'_>) -> GitResult<()> {
        let mut args = vec!["clean", if mode.ignored { "-ffdx" } else { "-ffd" }];
        for pattern in mode.excludes {
            args.push("-e");
            args.push(pattern);
        }
        run_ok(root, &args).await
    }

    async fn switch_detach(&self, root: &Path, rev: Option<&str>) -> GitResult<()> {
        let mut args = vec!["switch", "--detach"];
        args.extend(rev);
        run_ok(root, &args).await
    }

    async fn switch_create(&self, root: &Path, branch: &str) -> GitResult<()> {
        run_ok(root, &["switch", "-c", branch]).await
    }

    async fn checkout_reset_branch(
        &self,
        root: &Path,
        branch: &str,
        rev: Option<&str>,
    ) -> GitResult<()> {
        let mut args = vec!["checkout", "-B", branch];
        args.extend(rev);
        run_ok(root, &args).await
    }

    async fn switch_branch(&self, root: &Path, branch: &str) -> GitResult<()> {
        run_ok(root, &["switch", "--quiet", branch]).await
    }

    async fn reset_keep(&self, root: &Path, rev: &str) -> GitResult<()> {
        run_ok(root, &["reset", "--quiet", "--keep", rev]).await
    }

    async fn branch_delete(&self, root: &Path, branch: &str, force: bool) -> GitResult<()> {
        run_ok(root, &["branch", if force { "-D" } else { "-d" }, branch]).await
    }

    async fn update_ref(
        &self,
        root: &Path,
        name: &str,
        sha: &str,
        old: Option<&str>,
    ) -> GitResult<()> {
        let mut args = vec!["update-ref", name, sha];
        args.extend(old);
        run_ok(root, &args).await
    }

    async fn delete_ref(&self, root: &Path, name: &str, old: Option<&str>) -> GitResult<()> {
        let mut args = vec!["update-ref", "-d", name];
        args.extend(old);
        run_ok(root, &args).await
    }

    async fn worktree_add(
        &self,
        root: &Path,
        path: &Path,
        new_branch: Option<&str>,
        base: &str,
    ) -> GitResult<()> {
        let path = path_arg(path);
        match new_branch {
            Some(branch) => run_ok(root, &["worktree", "add", "-b", branch, &path, base]).await,
            None => run_ok(root, &["worktree", "add", "--detach", &path, base]).await,
        }
    }

    async fn worktree_remove(&self, root: &Path, path: &Path) -> GitResult<()> {
        let path = path_arg(path);
        run_ok(root, &["worktree", "remove", "--force", &path]).await
    }

    async fn worktree_prune(&self, root: &Path) -> GitResult<()> {
        run_ok(root, &["worktree", "prune"]).await
    }

    async fn run(&self, root: &Path, args: &[&str]) -> GitResult<Output> {
        output(root, args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh repository with one commit of `README.md`, under `target/`
    /// (the default temp folder, via `.cargo/config.toml`).
    async fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("repo");
        CliGit.init(&root, "main").await.expect("init");
        for (key, value) in [
            ("user.name", "Seam Test"),
            ("user.email", "seam@example.invalid"),
            ("core.autocrlf", "false"),
            ("commit.gpgsign", "false"),
        ] {
            run_ok(&root, &["config", key, value])
                .await
                .expect("config");
        }
        std::fs::write(root.join("README.md"), "seed\n").expect("write");
        CliGit.stage(&root, &[]).await.expect("stage");
        CliGit.commit(&root, "seed").await.expect("commit");
        (dir, root)
    }

    #[tokio::test]
    async fn status_parses_a_rename_and_a_path_with_a_space() {
        let (_dir, root) = repo().await;
        run_ok(&root, &["mv", "README.md", "READ ME.md"])
            .await
            .expect("mv");
        std::fs::write(root.join("new file.txt"), "x\n").expect("write");
        let entries = CliGit.status(&root, Untracked::All).await.expect("status");
        assert_eq!(
            entries,
            vec![
                StatusEntry {
                    code: "R ".to_string(),
                    path: "READ ME.md".to_string(),
                    orig_path: Some("README.md".to_string()),
                },
                StatusEntry {
                    code: "??".to_string(),
                    path: "new file.txt".to_string(),
                    orig_path: None,
                },
            ]
        );
        assert_eq!(entries[0].line(), "R  README.md -> READ ME.md");
        assert_eq!(entries[1].line(), "?? new file.txt");
    }

    #[tokio::test]
    async fn worktrees_lists_the_main_checkout_and_one_linked_worktree() {
        let (dir, root) = repo().await;
        let linked = dir.path().join("linked");
        CliGit
            .worktree_add(&root, &linked, Some("wt/agent-x"), "HEAD")
            .await
            .expect("worktree add");
        let head = CliGit.head(&root).await.expect("head");
        let entries = CliGit.worktrees(&root).await.expect("worktrees");
        assert_eq!(entries.len(), 2, "{entries:?}");
        let canonical = |path: &Path| std::fs::canonicalize(path).expect("canonical");
        assert_eq!(canonical(&entries[0].path), canonical(&root));
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(entries[0].head.as_deref(), Some(head.as_str()));
        assert_eq!(canonical(&entries[1].path), canonical(&linked));
        assert_eq!(entries[1].branch.as_deref(), Some("wt/agent-x"));
        assert_eq!(entries[1].head.as_deref(), Some(head.as_str()));
        assert!(!entries[0].prunable && !entries[1].prunable);
    }

    #[tokio::test]
    async fn merge_no_ff_conflict_names_the_path_and_leaves_the_merge_in_progress() {
        let (_dir, root) = repo().await;
        CliGit
            .switch_create(&root, "side")
            .await
            .expect("switch -c");
        std::fs::write(root.join("README.md"), "side\n").expect("write");
        CliGit.stage(&root, &["README.md"]).await.expect("stage");
        CliGit.commit(&root, "side").await.expect("commit");
        run_ok(&root, &["switch", "main"]).await.expect("switch");
        std::fs::write(root.join("README.md"), "main\n").expect("write");
        CliGit.stage(&root, &["README.md"]).await.expect("stage");
        CliGit.commit(&root, "main").await.expect("commit");
        let outcome = CliGit
            .merge_no_ff(&root, "side", "merge side")
            .await
            .expect("merge");
        assert_eq!(
            outcome,
            MergeOutcome::Conflict {
                paths: vec!["README.md".to_string()]
            }
        );
        assert!(CliGit.merge_in_progress(&root).await.expect("probe"));
        CliGit.merge_abort(&root).await.expect("abort");
        assert!(!CliGit.merge_in_progress(&root).await.expect("probe"));
    }

    #[tokio::test]
    async fn resolve_of_an_unknown_name_is_none() {
        let (_dir, root) = repo().await;
        assert_eq!(
            CliGit
                .resolve(&root, "no-such-branch")
                .await
                .expect("resolve"),
            None
        );
        let head = CliGit.head(&root).await.expect("head");
        assert_eq!(
            CliGit.resolve(&root, "main").await.expect("resolve"),
            Some(head)
        );
    }

    #[tokio::test]
    async fn failed_display_matches_phase3_git_error() {
        let (_dir, root) = repo().await;
        let args = ["rev-parse", "--verify", "no-such-revision"];
        let output = output(&root, &args).await.expect("run");
        assert!(!output.status.success());
        // `phase3::git_error`'s format, written out: the trimmed stderr, and
        // the trimmed stdout on its own line when there is any.
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let expected = format!(
            "git {} failed: {}{}",
            args.join(" "),
            stderr,
            if stdout.is_empty() {
                String::new()
            } else {
                format!("\n{stdout}")
            }
        );
        assert_eq!(failed(&args, &output).to_string(), expected);
        // And with stdout present.
        let error = GitError::Failed {
            args: vec!["merge".to_string(), "x".to_string()],
            code: Some(1),
            stderr: "  conflict \n".to_string(),
            stdout: "\nAuto-merging a\n".to_string(),
        };
        assert_eq!(
            error.to_string(),
            "git merge x failed: conflict\nAuto-merging a"
        );
        assert_eq!(String::from(error.clone()), error.to_string());
    }
}
