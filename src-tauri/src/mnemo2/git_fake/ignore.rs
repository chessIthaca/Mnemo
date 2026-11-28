// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The gitignore subset [`super::FakeGit`] honours (design §3.4): blank lines
//! and `#` comments; a trailing `/` (directories only, and everything below);
//! a leading or middle `/` (anchored to the root); no `/` (the basename at any
//! depth); `*`, `?`, `[…]`; a `**/` prefix and a `/**` suffix. `!` negation is
//! `Unsupported`, so a fixture that needs it fails loudly instead of being
//! matched wrongly.

use glob::{MatchOptions, Pattern};
use mnemo::project::git_seam::{GitError, GitResult};

const OPTIONS: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

struct Rule {
    pattern: Pattern,
    /// A trailing `/`: matches directories only.
    dir_only: bool,
    /// Contains a `/` (other than a trailing one): matched against the whole
    /// repo-relative path, not the basename.
    anchored: bool,
}

/// A set of ignore rules; a path is ignored when any rule matches it or one of
/// its parent directories.
#[derive(Default)]
pub(super) struct Ignore {
    rules: Vec<Rule>,
}

impl Ignore {
    /// Add the rules of one gitignore-syntax text; `source` names it in errors.
    pub(super) fn add(&mut self, text: &str, source: &str) -> GitResult<()> {
        for line in text.lines() {
            self.add_pattern(line, source)?;
        }
        Ok(())
    }

    /// Add one gitignore-syntax pattern line.
    pub(super) fn add_pattern(&mut self, line: &str, source: &str) -> GitResult<()> {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            return Ok(());
        }
        if line.starts_with('!') {
            return Err(GitError::Unsupported {
                op: "ignore",
                detail: format!("negated pattern `{line}` in {source}"),
            });
        }
        let dir_only = line.ends_with('/');
        let body = line.trim_end_matches('/');
        let (body, anchored) = match body.strip_prefix('/') {
            Some(rest) => (rest, true),
            None => (body, body.contains('/')),
        };
        if body.is_empty() {
            return Ok(());
        }
        let pattern = Pattern::new(body).map_err(|error| GitError::Unsupported {
            op: "ignore",
            detail: format!("pattern `{line}` in {source}: {error}"),
        })?;
        self.rules.push(Rule {
            pattern,
            dir_only,
            anchored,
        });
        Ok(())
    }

    /// Whether the repo-relative `/` path is ignored, itself or through a
    /// parent directory.
    pub(super) fn is_ignored(&self, path: &str, is_dir: bool) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let parent_ignored = path
            .bytes()
            .enumerate()
            .filter(|(_, byte)| *byte == b'/')
            .any(|(index, _)| self.matches(&path[..index], true));
        parent_ignored || self.matches(path, is_dir)
    }

    fn matches(&self, path: &str, is_dir: bool) -> bool {
        let basename = path.rsplit('/').next().unwrap_or(path);
        self.rules.iter().any(|rule| {
            if rule.dir_only && !is_dir {
                return false;
            }
            let target = if rule.anchored { path } else { basename };
            rule.pattern.matches_with(target, OPTIONS)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> Ignore {
        let mut ignore = Ignore::default();
        ignore.add(text, "test").expect("supported patterns");
        ignore
    }

    #[test]
    fn directory_patterns_match_the_directory_and_everything_below() {
        let ignore = rules(".worktrees/\n.coding/logs/\n");
        assert!(ignore.is_ignored(".worktrees", true));
        assert!(ignore.is_ignored(".worktrees/a/b.txt", false));
        assert!(
            ignore.is_ignored("sub/.worktrees/x", false),
            "no slash before the trailing one: any depth"
        );
        assert!(
            !ignore.is_ignored(".worktrees", false),
            "a file named like the directory"
        );
        assert!(ignore.is_ignored(".coding/logs/x.log", false));
        assert!(
            !ignore.is_ignored("sub/.coding/logs/x.log", false),
            "a middle slash anchors"
        );
        assert!(!ignore.is_ignored(".coding/other", false));
    }

    #[test]
    fn anchored_and_basename_patterns() {
        let ignore = rules("/target/\nnode_modules/\n*.log\na/b.txt\nprefix*\n");
        assert!(ignore.is_ignored("target/debug/x", false));
        assert!(
            !ignore.is_ignored("sub/target/x", false),
            "leading slash anchors"
        );
        assert!(ignore.is_ignored("web/node_modules/pkg/index.js", false));
        assert!(ignore.is_ignored("deep/dir/run.log", false));
        assert!(ignore.is_ignored("a/b.txt", false));
        assert!(!ignore.is_ignored("x/a/b.txt", false));
        assert!(ignore.is_ignored("prefix-one", false));
        assert!(ignore.is_ignored("d/prefixed.txt", false));
        assert!(!ignore.is_ignored("notprefix", false));
    }

    #[test]
    fn mnemo_fixture_patterns() {
        let ignore = rules(
            "# comment\n\n.coding/memory.db*\n.coding/plans/stack.json\n/.coding/codegraph.db*\n.coding/browser/screenshots/\n",
        );
        assert!(ignore.is_ignored(".coding/memory.db", false));
        assert!(ignore.is_ignored(".coding/memory.db-wal", false));
        assert!(ignore.is_ignored(".coding/plans/stack.json", false));
        assert!(!ignore.is_ignored(".coding/plans/other.json", false));
        assert!(ignore.is_ignored(".coding/codegraph.db-shm", false));
        assert!(ignore.is_ignored(".coding/browser/screenshots/a.png", false));
        assert!(!ignore.is_ignored("# comment", false));
    }

    #[test]
    fn double_star_prefix_and_suffix() {
        let ignore = rules("**/x\nlogs/**\n");
        assert!(ignore.is_ignored("x", false));
        assert!(ignore.is_ignored("a/b/x", false));
        assert!(ignore.is_ignored("logs/a/b.txt", false));
        assert!(!ignore.is_ignored("other/logs.txt", false));
    }

    #[test]
    fn star_does_not_cross_a_slash() {
        let ignore = rules("a/*.txt\n");
        assert!(ignore.is_ignored("a/b.txt", false));
        assert!(!ignore.is_ignored("a/b/c.txt", false));
    }

    #[test]
    fn negation_is_unsupported() {
        let mut ignore = Ignore::default();
        let error = ignore
            .add("*.log\n!keep.log\n", ".gitignore")
            .expect_err("negation");
        assert!(
            matches!(error, GitError::Unsupported { op: "ignore", .. }),
            "{error:?}"
        );
    }
}
