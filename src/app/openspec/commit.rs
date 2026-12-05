// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Commit the OpenSpec files a closing plan wrote.
//!
//! The close is only finished when its spec merge is in git: leaving the
//! commit to the lead's memory left a whole spec merge uncommitted for a day
//! in practice. The board talks to git through [`SpecCommitter`] so core tests
//! can record the commit instead of making one.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;

use crate::project::git_seam::Git;

/// Commit exactly the files one close wrote, and see what a retry has left.
///
/// Paths are repo-root relative with `/` separators, so a close in a project
/// with any layout commits the same names on Windows and macOS.
#[async_trait]
pub trait SpecCommitter: Send + Sync {
    /// Stage `paths` and commit them with `message`; returns the new HEAD's
    /// short sha. An error carries git's own message so the close can quote it.
    async fn commit(
        &self,
        repo_root: &Path,
        paths: &[String],
        message: &str,
    ) -> Result<String, String>;

    /// The uncommitted paths under `prefix` (repo-root relative, `/`
    /// separators), untracked files included.
    async fn uncommitted(&self, repo_root: &Path, prefix: &str) -> Result<Vec<String>, String>;

    /// When git first recorded `path` (repo-root relative, `/` separators) as
    /// added, in Unix milliseconds; `None` when git has no such record.
    ///
    /// The backfill report uses it as a capability's cutoff (decision D11): a
    /// plan that closed before its capability's `spec.md` existed owed no spec
    /// entry at the time, so it is not debt now. The default body answers
    /// `None` — a committer that cannot read history counts every plan instead
    /// of hiding one.
    async fn first_commit_ms(&self, _repo_root: &Path, _path: &str) -> Result<Option<u64>, String> {
        Ok(None)
    }
}

/// The [`SpecCommitter`] over the project's git seam.
pub struct GitSpecCommitter(pub Arc<dyn Git>);

#[async_trait]
impl SpecCommitter for GitSpecCommitter {
    async fn commit(
        &self,
        repo_root: &Path,
        paths: &[String],
        message: &str,
    ) -> Result<String, String> {
        if paths.is_empty() {
            return Err("no OpenSpec files were written to commit".to_string());
        }
        let borrowed: Vec<&str> = paths.iter().map(String::as_str).collect();
        self.0
            .stage(repo_root, &borrowed)
            .await
            .map_err(|error| error.to_string())?;
        let mut args: Vec<&str> = vec!["commit", "-m", message, "--"];
        args.extend(borrowed.iter().copied());
        let output = self
            .0
            .run(repo_root, &args)
            .await
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            return Err(if stderr.is_empty() {
                format!("git commit exited with {}", output.status)
            } else {
                stderr.to_string()
            });
        }
        let head = self
            .0
            .head(repo_root)
            .await
            .map_err(|error| error.to_string())?;
        Ok(head.chars().take(7).collect())
    }

    async fn uncommitted(&self, repo_root: &Path, prefix: &str) -> Result<Vec<String>, String> {
        let output = self
            .0
            .run(
                repo_root,
                &["status", "--porcelain", "-uall", "--", prefix],
            )
            .await
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "git status exited with {}: {}",
                output.status,
                stderr.trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(porcelain_path)
            .collect())
    }

    async fn first_commit_ms(&self, repo_root: &Path, path: &str) -> Result<Option<u64>, String> {
        let output = self
            .0
            .run(
                repo_root,
                &["log", "--diff-filter=A", "--format=%ct", "--", path],
            )
            .await
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "git log exited with {}: {}",
                output.status,
                stderr.trim()
            ));
        }
        // `git log` lists newest first, so the last add is the earliest one.
        let stdout = String::from_utf8_lossy(&output.stdout);
        let Some(line) = stdout.lines().rev().find(|line| !line.trim().is_empty()) else {
            return Ok(None);
        };
        let line = line.trim();
        let seconds: u64 = line.parse().map_err(|error| {
            format!("git log reported the commit time '{line}', which is not a number: {error}")
        })?;
        Ok(Some(seconds * 1000))
    }
}

/// The path of one `git status --porcelain` line, `None` for a blank line.
///
/// The first two columns are the status letters; a rename is rendered
/// `old -> new`, of which the new path is the one that exists now.
fn porcelain_path(line: &str) -> Option<String> {
    let line = line.trim_end();
    if line.len() < 4 {
        return None;
    }
    let path = line.get(3..)?;
    let path = path.rsplit(" -> ").next().unwrap_or(path).trim();
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_lines_yield_their_path_including_a_rename_target() {
        assert_eq!(
            porcelain_path("?? .coding/openspec/specs/a/spec.md").as_deref(),
            Some(".coding/openspec/specs/a/spec.md")
        );
        assert_eq!(
            porcelain_path(" M .coding/openspec/specs/a/spec.md").as_deref(),
            Some(".coding/openspec/specs/a/spec.md")
        );
        assert_eq!(
            porcelain_path("R  specs/old.md -> specs/new.md").as_deref(),
            Some("specs/new.md")
        );
        assert_eq!(porcelain_path(""), None);
    }

    /// Run a real `git` command in `dir`, asserting it succeeded.
    ///
    /// The cutoff test is the one place here that needs git's own history, so
    /// it builds a throwaway repository the way `src/project/git_ops.rs` does.
    fn real_git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    #[tokio::test]
    async fn first_commit_ms_is_none_for_an_untracked_file_and_set_after_commit() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        real_git(repo, &["init", "-q"]);
        real_git(repo, &["config", "user.name", "Mnemo Test"]);
        real_git(repo, &["config", "user.email", "mnemo@example.test"]);
        real_git(repo, &["config", "commit.gpgsign", "false"]);
        let committer = GitSpecCommitter(crate::project::git_seam::cli_git());

        // A repository with no commits has no history to read: git fails, and
        // the caller treats the failure as an unknown cutoff.
        assert!(
            committer
                .first_commit_ms(repo, "specs/a/spec.md")
                .await
                .is_err(),
            "git log fails on a repository without commits"
        );

        // A commit exists but names no such file: no cutoff, and the backfill
        // report then counts the plan rather than hiding it.
        std::fs::write(repo.join("README.md"), "readme\n").unwrap();
        real_git(repo, &["add", "README.md"]);
        real_git(repo, &["commit", "-q", "-m", "initial"]);
        assert_eq!(
            committer.first_commit_ms(repo, "specs/a/spec.md").await,
            Ok(None)
        );


        std::fs::write(repo.join("spec.md"), "# a\n").unwrap();
        real_git(repo, &["add", "spec.md"]);
        real_git(repo, &["commit", "-q", "-m", "add the spec"]);
        let first = committer
            .first_commit_ms(repo, "spec.md")
            .await
            .expect("git log answers")
            .expect("the file is committed");
        assert!(
            first > 1_600_000_000_000,
            "the cutoff is Unix milliseconds, got {first}"
        );

        // A later content change is not the file's first commit.
        std::fs::write(repo.join("spec.md"), "# a\n\nmore\n").unwrap();
        real_git(repo, &["commit", "-q", "-a", "-m", "revise the spec"]);
        assert_eq!(
            committer.first_commit_ms(repo, "spec.md").await,
            Ok(Some(first))
        );
    }
}
