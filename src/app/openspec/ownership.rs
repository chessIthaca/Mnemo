// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Capability ownership over the source tree (plan 95b64c9b, decision D4).
//!
//! `governed_files` is the spec-impact gate — but it only protects the files
//! someone remembered to list. In FactoryGame the `monsters` capability had no
//! entry at all, so three plans that changed creature behaviour were never
//! asked for a monsters delta and its spec went stale. This module answers the
//! question the gate could not: *which source files does no capability own?*
//!
//! - [`glob_matches`] is the one glob matcher: `*` within one path segment,
//!   `**` zero or more segments, `?` one character, and an entry without a glob
//!   character is an exact path. `\` is normalised to `/` and a leading `./`
//!   is stripped, so steps and entries written either way agree.
//! - [`owners`] names the capabilities whose `governed_files` cover a path and
//!   [`is_ungoverned`] honours the `ungoverned` escape list.
//! - [`lint`] walks the configured `source_roots` and reports unowned files,
//!   files with more than one owner, capabilities whose spec owns no file and
//!   `governed_files` entries that name nothing.
//! - [`unowned_among`] is the planning-time check for the paths a plan step
//!   names, with no filesystem access.

use std::path::Path;

use super::schema::OpenSpecConfig;

/// Folders the ownership lint never walks: VCS metadata, build output,
/// installed dependencies, worker checkouts and the OpenSpec side-car.
const WALK_SKIPS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".worktrees",
    ".coding",
    "dist",
];

/// Folders never walked when checking that a governed entry names a real file:
/// the same list without `.coding`, whose files a capability may legitimately
/// govern.
const ENTRY_WALK_SKIPS: &[&str] = &[".git", "target", "node_modules", ".worktrees", "dist"];

/// File extensions the ownership lint treats as source files.
const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "svelte", "py", "go", "java", "kt", "cs", "c", "cc", "cpp", "h",
    "hpp", "swift",
];

/// How many entries of one report list are rendered before it is summarised.
const RENDER_CAP: usize = 50;

/// True when a `governed_files`, `source_roots` or `ungoverned` entry is a glob
/// rather than an exact path.
///
/// Only `*` and `?` are glob characters: `[` is not a character class in this
/// matcher (the `/`-separated, segment-based syntax in the config docs).
pub fn is_glob(pattern: &str) -> bool {
    pattern.contains('*') || pattern.contains('?')
}

/// True when the repo-relative `path` matches the `pattern`.
///
/// `*` matches any run of characters inside one path segment, `**` matches
/// zero or more whole segments, `?` matches one character, and any other
/// character is literal — so a pattern without a glob character is an exact
/// path comparison. `\` is normalised to `/` on both sides and a leading `./`
/// is stripped.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    let pattern = normalise(pattern);
    let path = normalise(path);
    let pattern: Vec<&str> = pattern.split('/').filter(|part| !part.is_empty()).collect();
    let path: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    match_segments(&pattern, &path)
}

/// The capabilities whose `governed_files` cover `path`, sorted.
///
/// A path may be covered by more than one capability — that is reported as
/// `multi_owned` by [`lint`], never refused: some contracts really are shared.
pub fn owners(config: &OpenSpecConfig, path: &str) -> Vec<String> {
    let path = normalise(path);
    config
        .governed_files
        .iter()
        .filter(|(_, entries)| entries.iter().any(|entry| glob_matches(entry, &path)))
        .map(|(capability, _)| capability.clone())
        .collect()
}

/// True when `config.ungoverned` exempts `path` from the ownership lint.
pub fn is_ungoverned(config: &OpenSpecConfig, path: &str) -> bool {
    let path = normalise(path);
    config
        .ungoverned
        .iter()
        .any(|entry| glob_matches(entry, &path))
}

/// What [`lint`] found wrong with the ownership map.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct OwnershipReport {
    /// Source files under a `source_roots` directory that no capability owns
    /// and no `ungoverned` entry exempts, sorted.
    pub unowned: Vec<String>,
    /// (repo path, owning capabilities) for every path two or more
    /// capabilities own, sorted by path.
    pub multi_owned: Vec<(String, Vec<String>)>,
    /// Capabilities that have a spec but own no file: no `governed_files`
    /// entry, an empty list, or entries that match no existing file.
    pub capabilities_without_files: Vec<String>,
    /// (capability, entry) pairs whose `governed_files` entry names no
    /// existing file, in config order.
    pub dead_entries: Vec<(String, String)>,
}

impl OwnershipReport {
    /// True when the lint found nothing to report.
    pub fn is_clean(&self) -> bool {
        self.unowned.is_empty()
            && self.multi_owned.is_empty()
            && self.capabilities_without_files.is_empty()
            && self.dead_entries.is_empty()
    }

    /// One plain line per issue, each list capped at [`RENDER_CAP`] entries
    /// with a `… and N more` line, or one "no issues" line when clean.
    pub fn render(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for path in self.unowned.iter().take(RENDER_CAP) {
            lines.push(format!(
                "Unowned: {path} — no capability's governed_files lists it; add it to a \
                 capability or to 'ungoverned' in .coding/openspec/config.yaml"
            ));
        }
        cap_note(&mut lines, self.unowned.len());
        for (path, owners) in self.multi_owned.iter().take(RENDER_CAP) {
            lines.push(format!(
                "Multi-owned: {path} — owned by {}; give it exactly one owner",
                owners.join(", ")
            ));
        }
        cap_note(&mut lines, self.multi_owned.len());
        for capability in self.capabilities_without_files.iter().take(RENDER_CAP) {
            lines.push(format!(
                "No governed files: capability '{capability}' has a spec but owns no file — \
                 list its files in governed_files or drop the spec"
            ));
        }
        cap_note(&mut lines, self.capabilities_without_files.len());
        for (capability, entry) in self.dead_entries.iter().take(RENDER_CAP) {
            lines.push(format!(
                "Dead governed file: capability '{capability}': '{entry}' names no existing file"
            ));
        }
        cap_note(&mut lines, self.dead_entries.len());
        if lines.is_empty() {
            lines.push("No spec ownership issues.".to_string());
        }
        lines.join("\n")
    }
}

/// Lint the ownership map against the repository's source tree.
///
/// Walks every directory matched by `config.source_roots` (globs of
/// directories, e.g. `crates/*/src`) and reports, in [`OwnershipReport`]:
///
/// - `unowned`: a source file (`.rs`, `.ts`, `.tsx`, `.js`, `.jsx`, `.svelte`,
///   `.py`, `.go`, `.java`, `.kt`, `.cs`, `.c`, `.cc`, `.cpp`, `.h`, `.hpp`,
///   `.swift`) that no capability owns and no `ungoverned` entry exempts — only
///   when `source_roots` is non-empty, so a project that has not mapped its
///   tree is not flooded with warnings;
/// - `multi_owned`: a path (a walked source file or an exact `governed_files`
///   entry) that two or more capabilities own;
/// - `capabilities_without_files`: a capability in `spec_capabilities` whose
///   `governed_files` entry is absent, empty, or matches no existing file;
/// - `dead_entries`: a `governed_files` entry that names no existing file.
///
/// `spec_capabilities` is the capability names that have a spec — callers read
/// it from the specs directory. Unreadable directories are skipped; a repo
/// root that is not a directory is an error, as is a malformed source root.
pub fn lint(
    repo_root: &Path,
    config: &OpenSpecConfig,
    spec_capabilities: &[String],
) -> Result<OwnershipReport, String> {
    if !repo_root.is_dir() {
        return Err(format!(
            "repo root '{}' is not a directory",
            repo_root.display()
        ));
    }

    let mut source_files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for root in &config.source_roots {
        for dir in source_root_dirs(repo_root, root) {
            source_files.extend(walk_files(repo_root, &dir, WALK_SKIPS, &is_source_file));
        }
    }

    let mut report = OwnershipReport::default();
    let mut candidates: std::collections::BTreeSet<String> = source_files.iter().cloned().collect();
    for entries in config.governed_files.values() {
        for entry in entries {
            if !is_glob(entry) {
                candidates.insert(normalise(entry));
            }
        }
    }
    for path in &candidates {
        let owned_by = owners(config, path);
        if owned_by.len() > 1 {
            report.multi_owned.push((path.clone(), owned_by));
        }
    }
    report.unowned = source_files
        .iter()
        .filter(|path| owners(config, path).is_empty() && !is_ungoverned(config, path))
        .cloned()
        .collect();
    for capability in spec_capabilities {
        let owns_nothing = match config.governed_files.get(capability) {
            Some(entries) => {
                entries.is_empty()
                    || !entries
                        .iter()
                        .any(|entry| entry_names_existing(repo_root, entry))
            }
            None => true,
        };
        if owns_nothing {
            report.capabilities_without_files.push(capability.clone());
        }
    }
    for (capability, entries) in &config.governed_files {
        for entry in entries {
            if !entry_names_existing(repo_root, entry) {
                report
                    .dead_entries
                    .push((capability.clone(), entry.clone()));
            }
        }
    }
    Ok(report)
}

/// Of the given repo-relative `paths`, the ones under a configured source root
/// that no capability owns and no `ungoverned` entry exempts, sorted.
///
/// This is the planning-time check for the files a plan step names, so it never
/// touches the filesystem: a path is "under a source root" when it shares the
/// root's literal directory prefix. No `source_roots` configured means the check
/// is off and nothing is unowned.
pub fn unowned_among(config: &OpenSpecConfig, paths: &[String]) -> Vec<String> {
    if config.source_roots.is_empty() {
        return Vec::new();
    }
    let mut unowned: Vec<String> = paths
        .iter()
        .map(|path| normalise(path))
        .filter(|path| {
            config
                .source_roots
                .iter()
                .any(|root| under_source_root(root, path))
                && owners(config, path).is_empty()
                && !is_ungoverned(config, path)
        })
        .collect();
    unowned.sort();
    unowned.dedup();
    unowned
}

/// Normalise a repo-relative path for matching: `\` becomes `/` and a leading
/// `./` is stripped.
fn normalise(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut rest = path.as_str();
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    rest.to_string()
}

/// Match segment lists, with `**` spanning zero or more whole segments.
fn match_segments(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((segment, rest)) if *segment == "**" => {
            (0..=path.len()).any(|skip| match_segments(rest, &path[skip..]))
        }
        Some((segment, rest)) => match path.split_first() {
            Some((first, tail)) => segment_matches(segment, first) && match_segments(rest, tail),
            None => false,
        },
    }
}

/// Match one path segment, with `*` matching any run and `?` one character.
fn segment_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut fallback: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            fallback = Some((p, t));
            p += 1;
        } else if let Some((star, start)) = fallback {
            p = star + 1;
            t = start + 1;
            fallback = Some((star, start + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// The literal leading directory segments of a pattern — everything before the
/// first segment that contains a glob character. `crates/*/src` gives `crates`,
/// `**/src` gives the empty string (the repo root).
fn literal_prefix(pattern: &str) -> String {
    let mut literal: Vec<&str> = Vec::new();
    for segment in pattern.split('/').filter(|part| !part.is_empty()) {
        if is_glob(segment) {
            break;
        }
        literal.push(segment);
    }
    literal.join("/")
}

/// True when `path` sits under the directory glob `root`, judged by the root's
/// literal directory prefix only (no filesystem access).
fn under_source_root(root: &str, path: &str) -> bool {
    let root = normalise(root);
    let prefix = literal_prefix(&root);
    prefix.is_empty() || path == prefix || path.starts_with(&format!("{prefix}/"))
}

/// True when the last path segment carries one of [`SOURCE_EXTENSIONS`].
fn is_source_file(path: &str) -> bool {
    let Some((_, extension)) = path.rsplit_once('.') else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    SOURCE_EXTENSIONS.contains(&extension.as_str())
}

/// The directories under `repo_root` that a `source_roots` glob names, as
/// repo-relative `/` paths.
fn source_root_dirs(repo_root: &Path, root: &str) -> Vec<String> {
    let root = normalise(root);
    let prefix = literal_prefix(&root);
    walk_dirs(repo_root, &prefix, WALK_SKIPS)
        .into_iter()
        .filter(|dir| glob_matches(&root, dir))
        .collect()
}

/// Every directory below `start` (repo-relative, empty = repo root) including
/// itself, skipping `skips` folders, sorted.
fn walk_dirs(repo_root: &Path, start: &str, skips: &[&str]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut stack: Vec<String> = vec![start.to_string()];
    while let Some(dir) = stack.pop() {
        found.push(dir.clone());
        let path = if dir.is_empty() {
            repo_root.to_path_buf()
        } else {
            repo_root.join(&dir)
        };
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if skips.contains(&name.as_str()) {
                continue;
            }
            stack.push(if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            });
        }
    }
    found.sort();
    found
}

/// Every file below `start` (repo-relative, empty = repo root) that `keep`
/// accepts, skipping `skips` folders, sorted.
fn walk_files(
    repo_root: &Path,
    start: &str,
    skips: &[&str],
    keep: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut stack: Vec<String> = vec![start.to_string()];
    while let Some(dir) = stack.pop() {
        let path = if dir.is_empty() {
            repo_root.to_path_buf()
        } else {
            repo_root.join(&dir)
        };
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = if dir.is_empty() {
                name.clone()
            } else {
                format!("{dir}/{name}")
            };
            if kind.is_dir() {
                if !skips.contains(&name.as_str()) {
                    stack.push(child);
                }
            } else if kind.is_file() && keep(&child) {
                found.push(child);
            }
        }
    }
    found.sort();
    found
}

/// True when a `governed_files` entry names an existing file: an exact path must
/// be a file (not a directory), and a glob must match at least one file.
fn entry_names_existing(repo_root: &Path, entry: &str) -> bool {
    let entry = normalise(entry);
    if !is_glob(&entry) {
        return repo_root.join(&entry).is_file();
    }
    let prefix = literal_prefix(&entry);
    walk_files(repo_root, &prefix, ENTRY_WALK_SKIPS, &|_| true)
        .iter()
        .any(|path| glob_matches(&entry, path))
}

/// Add a `… and N more` line when a rendered list was capped.
fn cap_note(lines: &mut Vec<String>, total: usize) {
    if total > RENDER_CAP {
        lines.push(format!("… and {} more", total - RENDER_CAP));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(yaml: &str) -> OpenSpecConfig {
        OpenSpecConfig::parse(yaml).expect("the test config parses")
    }

    fn write_file(root: &Path, relative: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("the file has a parent")).unwrap();
        std::fs::write(path, "// source\n").unwrap();
    }

    #[test]
    fn glob_star_stays_in_one_segment() {
        assert!(is_glob("src/*.rs"));
        assert!(!is_glob("src/a.rs"));
        assert!(glob_matches("src/*.rs", "src/a.rs"));
        assert!(!glob_matches("src/*.rs", "src/a/b.rs"));
        assert!(glob_matches("src/*/*.rs", "src/a/b.rs"));
        assert!(glob_matches("src/a?.rs", "src/ab.rs"));
        assert!(!glob_matches("src/a?.rs", "src/a.rs"));
        assert!(glob_matches("src\\*.rs", "./src/a.rs"));
    }

    #[test]
    fn glob_double_star_spans_segments() {
        assert!(glob_matches(
            "crates/*/src/**",
            "crates/fg_sim/src/world/creatures/dens.rs"
        ));
        assert!(glob_matches("crates/**", "crates/fg_sim/src/lib.rs"));
        assert!(glob_matches(
            "crates/**/creatures/*.rs",
            "crates/fg_sim/src/world/creatures/dens.rs"
        ));
        assert!(!glob_matches(
            "crates/**/creatures/*.rs",
            "crates/fg_sim/src/world/creatures/deep/dens.rs"
        ));
        assert!(glob_matches("**/dens.rs", "crates/fg_sim/src/dens.rs"));
    }

    #[test]
    fn glob_plain_is_exact() {
        assert!(glob_matches("src/lib.rs", "src/lib.rs"));
        assert!(glob_matches("./src/lib.rs", "src\\lib.rs"));
        assert!(!glob_matches("src/lib.rs", "src/lib.rs.bak"));
        assert!(!glob_matches("src/lib.rs", "src"));
        assert!(!glob_matches("src/lib.rs", "src/lib.rs/x"));
        assert!(!glob_matches("src", "src/lib.rs"));
    }

    #[test]
    fn lint_lists_unowned_file_under_source_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(root, "crates/fg_sim/src/lib.rs");
        write_file(root, "crates/fg_sim/src/world/creatures/dens.rs");
        let config = config(
            "source_roots:\n  - crates/*/src\n\
             governed_files:\n  sim:\n    - crates/fg_sim/src/lib.rs\n",
        );
        let report = lint(root, &config, &[]).expect("lint runs");
        assert_eq!(
            report.unowned,
            vec!["crates/fg_sim/src/world/creatures/dens.rs"]
        );
        assert!(report.dead_entries.is_empty(), "{:?}", report.dead_entries);
        assert!(!report.is_clean());
        assert!(report.render().contains("dens.rs"), "{}", report.render());
    }

    #[test]
    fn lint_accepts_directory_glob_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(root, "crates/fg_sim/src/world/creatures/dens.rs");
        let config = config(
            "source_roots:\n  - crates/*/src\n\
             governed_files:\n  monsters:\n    - 'crates/fg_sim/src/world/creatures/**'\n",
        );
        assert_eq!(
            owners(&config, "crates/fg_sim/src/world/creatures/dens.rs"),
            vec!["monsters"]
        );
        let report = lint(root, &config, &[]).expect("lint runs");
        assert!(report.unowned.is_empty(), "{:?}", report.unowned);
        assert!(report.is_clean(), "{}", report.render());
    }

    #[test]
    fn lint_skips_ungoverned() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(root, "crates/fg_sim/src/world/creatures/dens.rs");
        let config = config(
            "source_roots:\n  - crates/*/src\n\
             ungoverned:\n  - 'crates/fg_sim/src/world/**'\n",
        );
        assert!(is_ungoverned(
            &config,
            "crates/fg_sim/src/world/creatures/dens.rs"
        ));
        let report = lint(root, &config, &[]).expect("lint runs");
        assert!(report.unowned.is_empty(), "{:?}", report.unowned);
    }

    #[test]
    fn lint_flags_capability_without_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(root, "crates/fg_sim/src/lib.rs");
        let config = config(
            "governed_files:\n  sim:\n    - crates/fg_sim/src/lib.rs\n  empty: []\n  \
             ghost:\n    - crates/fg_sim/src/gone.rs\n",
        );
        let capabilities: Vec<String> = ["monsters", "sim", "empty"]
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        let report = lint(root, &config, &capabilities).expect("lint runs");
        assert_eq!(
            report.capabilities_without_files,
            vec!["monsters".to_string(), "empty".to_string()]
        );
        assert_eq!(
            report.dead_entries,
            vec![(
                "ghost".to_string(),
                "crates/fg_sim/src/gone.rs".to_string()
            )]
        );
        assert!(report.render().contains("'monsters'"), "{}", report.render());
    }

    #[test]
    fn lint_reports_multi_owned() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(root, "crates/fg_sim/src/lib.rs");
        let config = config(
            "governed_files:\n  alpha:\n    - crates/fg_sim/src/lib.rs\n  \
             beta:\n    - crates/fg_sim/src/lib.rs\n",
        );
        let report = lint(root, &config, &[]).expect("lint runs");
        assert_eq!(
            report.multi_owned,
            vec![(
                "crates/fg_sim/src/lib.rs".to_string(),
                vec!["alpha".to_string(), "beta".to_string()]
            )]
        );
        assert!(report.render().contains("alpha, beta"), "{}", report.render());
    }

    #[test]
    fn unowned_among_needs_a_source_root() {
        let paths: Vec<String> = [
            "crates/fg_sim/src/world/creatures/dens.rs",
            "crates/fg_sim/src/lib.rs",
            "docs/README.md",
        ]
        .iter()
        .map(|path| (*path).to_string())
        .collect();

        let off = config("governed_files:\n  sim:\n    - crates/fg_sim/src/lib.rs\n");
        assert!(unowned_among(&off, &paths).is_empty());

        let on = config(
            "source_roots:\n  - crates/*/src\n\
             governed_files:\n  sim:\n    - crates/fg_sim/src/lib.rs\n",
        );
        assert_eq!(
            unowned_among(&on, &paths),
            vec!["crates/fg_sim/src/world/creatures/dens.rs"]
        );
    }
}
