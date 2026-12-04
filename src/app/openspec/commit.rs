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
}
