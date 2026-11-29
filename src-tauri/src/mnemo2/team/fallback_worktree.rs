// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! An agent worker's agent that ran outside its pool (bug 471525a2).
//!
//! When Claude Code cannot use the folder Mnemo's WorktreeCreate hook
//! answers, or the claim no longer hands out the pool, a relaunched agent can
//! land in Claude Code's own `<repo>/.claude/worktrees/agent-<id>` on a
//! `worktree-agent-<id>` branch. Its transcript's `cwd` says where it ran.
//! `team_agent_started` names such a folder in its answer, and when the
//! agent finishes Mnemo folds its commits onto the worker's branch, but only
//! as a clean fast-forward; anything else is reported to the lead, never
//! forced. A folded folder and its branch are removed.
//!
//! Any other first `cwd` (bug 428191c9) is typically the lead's own checkout:
//! the lead launched the agent without isolation and told it to work in the
//! pool, so it is no stray folder. It gets no registration note, and at the
//! finish only the case where the worker's branch got no commits while the
//! lead checkout has uncommitted changes is reported.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

use mnemo::project::git_seam::{Git, Untracked};

use super::record::WorkerRecord;
use crate::mnemo2::phase3;

/// How much of a transcript's start is read for its `cwd`.
const HEAD_BYTES: u64 = 256 * 1024;

/// The working folder a Claude Code transcript records: the `cwd` of its
/// first record that has one.
pub(super) fn transcript_cwd(path: &Path) -> Option<PathBuf> {
    let file = std::fs::File::open(path).ok()?;
    let mut head = String::new();
    file.take(HEAD_BYTES).read_to_string(&mut head).ok()?;
    head.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|record| {
            let cwd = record.get("cwd")?.as_str()?.trim();
            (!cwd.is_empty()).then(|| PathBuf::from(cwd))
        })
}

/// One spelling of a folder to compare by: canonical when it exists (which
/// also settles letter case where the file system ignores it), with uniform
/// separators. A folder that does not exist never equals one that does.
fn comparable(path: &Path) -> String {
    let path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = path.to_string_lossy().replace('\\', "/");
    text.trim_end_matches('/').to_string()
}

/// The folder the worker's agent runs in when it is not the worker's pool,
/// read from the agent's transcript. `None` while the transcript is unknown
/// or names the pool.
pub(super) fn stray_worktree(worker: &WorkerRecord) -> Option<PathBuf> {
    if worker.remote.is_some() || worker.worktree.as_os_str().is_empty() {
        return None;
    }
    let transcript = worker.claude_agent_transcript.as_deref()?;
    let cwd = transcript_cwd(Path::new(transcript))?;
    (comparable(&cwd) != comparable(&worker.worktree)).then_some(cwd)
}

/// True when `dir` is a folder Claude Code makes itself for an isolated
/// agent: `<something>/.claude/worktrees/<name>`.
fn claude_worktree_shape(dir: &Path) -> bool {
    let parts: Vec<String> = dir
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    parts.len() >= 3 && parts[parts.len() - 3] == ".claude" && parts[parts.len() - 2] == "worktrees"
}

/// The sentence `team_agent_started` adds when the agent runs in a worktree
/// of Claude Code's own instead of the worker's pool. Empty when it runs in
/// the pool, that is not known yet, or its first folder is any other one
/// (typically the lead checkout it was launched from, bug 428191c9).
pub(super) fn started_outside_pool_note(worker: &WorkerRecord) -> String {
    let Some(stray) = stray_worktree(worker).filter(|stray| claude_worktree_shape(stray)) else {
        return String::new();
    };
    format!(
        " Agent {agent} runs in {stray}, not in {worker_id}'s pool {pool}: Claude Code fell back to a worktree of its own. When the agent finishes, Mnemo fast-forwards its commits onto {branch} if that is a clean fast-forward and removes that worktree and its branch; otherwise it tells you, and you bring the commits over by hand.",
        agent = worker.claude_agent_id.as_deref().unwrap_or("?"),
        stray = stray.display(),
        worker_id = worker.id,
        pool = worker.worktree.display(),
        branch = worker.branch,
    )
}

async fn git_ok(git: &dyn Git, dir: &Path, args: &[&str]) -> Result<bool, String> {
    Ok(run(git, dir, args).await?.status.success())
}

/// `git <args>` in `dir` through the seam's passthrough.
async fn run(git: &dyn Git, dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    git.run(dir, args).await.map_err(|error| error.to_string())
}

/// The trimmed stdout of a successful `git <args>` in `dir`.
async fn value(git: &dyn Git, dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = run(git, dir, args).await?;
    if !output.status.success() {
        return Err(phase3::git_error(args, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// What folding an agent's stray worktree did, for the lead.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Folded {
    /// Its commits are on the worker's branch and the folder is gone.
    Folded(String),
    /// Nothing was changed; the lead has to act.
    Left(String),
}

impl Folded {
    pub(super) fn text(&self) -> &str {
        match self {
            Folded::Folded(text) | Folded::Left(text) => text,
        }
    }
}

/// The finish notice for an agent whose first folder was not its pool and
/// not a Claude Code worktree, typically the lead checkout it was launched
/// from (bug 428191c9). Only when the worker's branch has no commits past
/// its dispatch base and that folder has uncommitted changes is the agent
/// suspected of editing the wrong folder. `None` in every other case,
/// including any git read that fails.
async fn lead_checkout_notice(git: &dyn Git, worker: &WorkerRecord, root: &Path) -> Option<Folded> {
    let base = worker.base_commit.as_deref()?;
    let commits = git
        .count_commits(&worker.worktree, base, &worker.branch)
        .await
        .ok()?;
    if commits > 0 {
        return None;
    }
    let changes = git.status(root, Untracked::Normal).await.ok()?;
    if changes.is_empty() {
        return None;
    }
    Some(Folded::Left(format!(
        "{}'s agent {} made no commits on {}; the lead checkout {} has uncommitted changes it may have made.",
        worker.id,
        worker.claude_agent_id.as_deref().unwrap_or("?"),
        worker.branch,
        root.display()
    )))
}

/// Fold the commits of the worker's agent from the stray worktree it ran in
/// onto the worker's branch in its pool, when the agent ran in a worktree of
/// Claude Code's own (see the module docs). Any other first folder only gets
/// [`lead_checkout_notice`]. `None` when it ran in the pool, or its folder is
/// gone. Called under the merge lock, before the run is closed.
pub(super) async fn fold_stray_worktree(git: &dyn Git, worker: &WorkerRecord) -> Option<Folded> {
    let stray = stray_worktree(worker)?;
    if !stray.exists() {
        return None;
    }
    if !claude_worktree_shape(&stray) {
        return lead_checkout_notice(git, worker, &stray).await;
    }
    let agent = worker.claude_agent_id.as_deref().unwrap_or("?");
    let pool = worker.worktree.as_path();
    let head = format!(
        "{}'s agent {agent} ran in {}, not in its pool {}",
        worker.id,
        stray.display(),
        pool.display()
    );
    let left = |why: String| {
        Some(Folded::Left(format!(
            "{head}. {why} Bring its commits onto {} in {} by hand (git merge --ff-only, or cherry-pick), then remove that worktree and its branch.",
            worker.branch,
            pool.display()
        )))
    };
    let common = |dir: PathBuf| async move {
        value(
            git,
            &dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await
        .map(|text| comparable(Path::new(&text)))
    };
    match (
        common(stray.clone()).await,
        common(pool.to_path_buf()).await,
    ) {
        (Ok(a), Ok(b)) if a == b => {}
        (Ok(_), Ok(_)) => {
            return left(
                "That folder belongs to another repository, so Mnemo left it alone.".to_string(),
            );
        }
        (Err(error), _) | (_, Err(error)) => {
            return left(format!("Mnemo could not read its repository: {error}."));
        }
    }
    match value(git, &stray, &["status", "--porcelain"]).await {
        Ok(status) if status.is_empty() => {}
        Ok(_) => {
            return left(
                "That folder has uncommitted changes, so Mnemo did not fold it.".to_string(),
            );
        }
        Err(error) => return left(format!("Mnemo could not read its status: {error}.")),
    }
    let (stray_tip, pool_tip) = match (phase3::tip(git, &stray).await, phase3::tip(git, pool).await) {
        (Ok(stray_tip), Ok(pool_tip)) => (stray_tip, pool_tip),
        (Err(error), _) | (_, Err(error)) => {
            return left(format!("Mnemo could not read the commits: {error}."));
        }
    };
    let short = |sha: &str| sha.chars().take(12).collect::<String>();
    let moved = if git_ok(
        git,
        pool,
        &["merge-base", "--is-ancestor", &stray_tip, &pool_tip],
    )
    .await
    .unwrap_or(false)
    {
        // Already on the worker's branch (or no commits of its own).
        false
    } else if git_ok(
        git,
        pool,
        &["merge-base", "--is-ancestor", &pool_tip, &stray_tip],
    )
    .await
    .unwrap_or(false)
    {
        let args = ["merge", "--ff-only", "-q", stray_tip.as_str()];
        match run(git, pool, &args).await {
            Ok(output) if output.status.success() => true,
            Ok(output) => {
                return left(format!(
                    "The fast-forward of {} to {} failed: {}.",
                    worker.branch,
                    short(&stray_tip),
                    phase3::git_error(&args, &output)
                ));
            }
            Err(error) => return left(format!("The fast-forward failed: {error}.")),
        }
    } else {
        return left(format!(
            "Its tip {} is not a fast-forward of {} at {}, so Mnemo changed nothing.",
            short(&stray_tip),
            worker.branch,
            short(&pool_tip)
        ));
    };
    let branch = value(git, &stray, &["branch", "--show-current"])
        .await
        .unwrap_or_default();
    let stray_text = stray.to_string_lossy().into_owned();
    let what = if moved {
        format!(
            "{head}: Mnemo fast-forwarded {} from {} to its tip {}",
            worker.branch,
            short(&pool_tip),
            short(&stray_tip)
        )
    } else {
        format!("{head}: its commits were already on {}", worker.branch)
    };
    let removed = run(git, pool, &["worktree", "remove", &stray_text]).await;
    if !matches!(&removed, Ok(output) if output.status.success()) {
        let why = match removed {
            Ok(output) => phase3::git_error(&["worktree", "remove", &stray_text], &output),
            Err(error) => error,
        };
        return Some(Folded::Left(format!(
            "{what}, but could not remove that worktree ({why}); remove it and its branch by hand."
        )));
    }
    if branch.starts_with("worktree-") {
        let _ = run(git, pool, &["branch", "-D", &branch]).await;
        Some(Folded::Folded(format!(
            "{what}, and removed that worktree and its branch {branch}."
        )))
    } else {
        Some(Folded::Folded(format!(
            "{what}, and removed that worktree."
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_cwd_reads_the_first_recorded_folder() {
        crate::mnemo2::test_budget::within_budget_sync("transcript_cwd_reads_the_first_recorded_folder", move || {
            let dir = tempfile::tempdir().expect("dir");
            let path = dir.path().join("agent-a.jsonl");
            std::fs::write(
                &path,
                "not json\n{\"type\":\"user\"}\n{\"type\":\"user\",\"cwd\":\"D:\\\\proj\\\\.claude\\\\worktrees\\\\agent-a\"}\n{\"cwd\":\"D:\\\\other\"}\n",
            )
            .expect("write");
            assert_eq!(
                transcript_cwd(&path),
                Some(PathBuf::from(r"D:\proj\.claude\worktrees\agent-a"))
            );
        });
    }

    #[test]
    fn only_claude_code_worktree_folders_are_folded() {
        crate::mnemo2::test_budget::within_budget_sync("only_claude_code_worktree_folders_are_folded", move || {
            assert!(claude_worktree_shape(Path::new(
                "D:/proj/.claude/worktrees/agent-a"
            )));
            assert!(!claude_worktree_shape(Path::new(
                "D:/proj/.worktrees/pool-1"
            )));
            assert!(!claude_worktree_shape(Path::new("D:/proj")));
        });
    }
}
