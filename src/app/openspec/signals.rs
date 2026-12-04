// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Behaviour signals in a worker's diff (plan 95b64c9b, decision D7).
//!
//! A plan that declared `spec_impact: none` can still change behaviour a spec
//! should describe: a new public type or field is a new contract, a save-format
//! version bump breaks old data, and a new key in a configured data file is a
//! new tunable. In FactoryGame plans declared no spec impact while adding
//! exactly those, so the merge gate asks the lead for a reason before it merges
//! ([`detect`] is the pure scanner it runs over the worker's diff).
//!
//! The scan is deliberately literal: an added `pub struct`, `pub` field or
//! `export interface` is a signal whether or not the plan meant it, and a key
//! that replaced (or moved) an existing key in the same file is not new.
//!
//! - [`SignalKind`] names the four kinds; [`BehaviourSignal`] carries the file
//!   and the added line that triggered it.
//! - [`detect`] parses a unified diff and returns one signal per added line and
//!   kind, deduplicated. Test files are skipped.
//! - [`render`] prints them as plain-words lines for the merge result.

use std::collections::BTreeSet;

use regex::Regex;
use serde::Serialize;

use super::ownership::glob_matches;
use super::schema::BehaviourSignalConfig;

/// The longest added line kept on a signal, in characters.
const LINE_CAP: usize = 120;

/// How many signals [`render`] prints before summarising the rest.
const RENDER_CAP: usize = 20;

/// The version-line pattern used when the config lists none: any
/// `save_version` / `format_version` / `schema_version` assignment.
const DEFAULT_VERSION_PATTERN: &str = r"(?i)\b(save|format|schema)_version\b\s*[:=]";

/// A Rust public type declaration — bare `pub` only.
const RUST_PUBLIC_TYPE: &str = r"^pub\s+(struct|enum|trait|type)\s";

/// A Rust public struct field — bare `pub` only, so `pub(crate)` is not one.
const RUST_PUBLIC_FIELD: &str = r"^pub\s+[a-z_][a-z0-9_]*\s*:";

/// A TypeScript/JavaScript/Svelte exported declaration.
const SCRIPT_PUBLIC_TYPE: &str = r"^export\s+(interface|type|class|enum|const enum)\s";

/// The leading key of a line in a data file (RON, YAML-ish mappings, TOML
/// inline tables).
const DATA_KEY: &str = r"^\(?\s*([A-Za-z_][A-Za-z0-9_]*)\s*:";

/// What kind of behaviour change an added line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SignalKind {
    /// A new public type, trait or type alias.
    PublicType,
    /// A new public field on a struct.
    PublicField,
    /// A save/format/schema version line, which old data will not match.
    SaveFormat,
    /// A key added to a configured data file.
    DataKey,
}

/// One behaviour change found in an added diff line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BehaviourSignal {
    /// Which behaviour signal the line is.
    pub kind: SignalKind,
    /// Repo-relative path of the changed file, `/`-separated.
    pub file: String,
    /// The added line, trimmed and cut at 120 characters.
    pub line: String,
}

/// Find the behaviour signals among the added lines of a unified diff.
///
/// Only `+++ b/<path>` headers and `+` lines are considered; a deleted file
/// (`+++ /dev/null`) is skipped, as are test files. An invalid
/// `behaviour_signals.version_patterns` regex is an error naming the pattern.
pub fn detect(
    unified_diff: &str,
    config: &BehaviourSignalConfig,
) -> Result<Vec<BehaviourSignal>, String> {
    let versions = compile_version_patterns(config)?;
    let public_type = Regex::new(RUST_PUBLIC_TYPE).expect("the public-type pattern compiles");
    let public_field = Regex::new(RUST_PUBLIC_FIELD).expect("the public-field pattern compiles");
    let script_type = Regex::new(SCRIPT_PUBLIC_TYPE).expect("the script-type pattern compiles");
    let data_key = Regex::new(DATA_KEY).expect("the data-key pattern compiles");

    let mut signals: Vec<BehaviourSignal> = Vec::new();
    for file in changed_files(unified_diff, &data_key) {
        if is_test_file(&file.path) {
            continue;
        }
        let extension = extension(&file.path);
        let is_rust = extension == Some("rs");
        let is_script = matches!(
            extension,
            Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "svelte")
        );
        let is_data = config
            .data_files
            .iter()
            .any(|glob| glob_matches(glob, &file.path));
        for added in &file.added {
            let line = cap(added.trim());
            if line.is_empty() {
                continue;
            }
            if is_rust && public_type.is_match(&line) {
                push(&mut signals, SignalKind::PublicType, &file.path, &line);
            }
            if is_rust && public_field.is_match(&line) {
                push(&mut signals, SignalKind::PublicField, &file.path, &line);
            }
            if is_script && script_type.is_match(&line) {
                push(&mut signals, SignalKind::PublicType, &file.path, &line);
            }
            if versions.iter().any(|pattern| pattern.is_match(&line)) {
                push(&mut signals, SignalKind::SaveFormat, &file.path, &line);
            }
            if is_data {
                if let Some(key) = leading_key(&data_key, &line) {
                    if !file.removed_keys.contains(&key) {
                        push(&mut signals, SignalKind::DataKey, &file.path, &line);
                    }
                }
            }
        }
    }
    Ok(signals)
}

/// Render signals as one plain-words line each (`public type: <file>: <line>`),
/// capped at 20 lines plus an `… and N more` note. No signals render as `""`.
pub fn render(signals: &[BehaviourSignal]) -> String {
    let mut lines: Vec<String> = signals
        .iter()
        .take(RENDER_CAP)
        .map(|signal| {
            format!(
                "{}: {}: {}",
                kind_words(signal.kind),
                signal.file,
                signal.line
            )
        })
        .collect();
    if signals.len() > RENDER_CAP {
        lines.push(format!("… and {} more", signals.len() - RENDER_CAP));
    }
    lines.join("\n")
}

/// A file section of a unified diff: its path, added lines and the keys of its
/// removed lines.
struct ChangedFile {
    path: String,
    added: Vec<String>,
    removed_keys: BTreeSet<String>,
}

/// Split a unified diff into its file sections.
fn changed_files(unified_diff: &str, data_key: &Regex) -> Vec<ChangedFile> {
    let mut files: Vec<ChangedFile> = Vec::new();
    let mut current: Option<usize> = None;
    for line in unified_diff.lines() {
        if let Some(header) = line.strip_prefix("+++ ") {
            current = diff_path(header).map(|path| {
                files.push(ChangedFile {
                    path,
                    added: Vec::new(),
                    removed_keys: BTreeSet::new(),
                });
                files.len() - 1
            });
            continue;
        }
        let Some(index) = current else { continue };
        if let Some(added) = line.strip_prefix('+') {
            files[index].added.push(added.to_string());
        } else if let Some(removed) = line.strip_prefix('-') {
            if let Some(key) = leading_key(data_key, removed) {
                files[index].removed_keys.insert(key);
            }
        }
    }
    files
}

/// The repo-relative path of a `+++` header, or `None` for `/dev/null`.
fn diff_path(header: &str) -> Option<String> {
    let path = header.split('\t').next().unwrap_or("").trim();
    if path.is_empty() || path == "/dev/null" {
        return None;
    }
    let path = path
        .strip_prefix("b/")
        .or_else(|| path.strip_prefix("a/"))
        .unwrap_or(path);
    Some(path.replace('\\', "/"))
}

/// The file extension of a repo-relative path, if it has one.
fn extension(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| !extension.is_empty())
}

/// True when a path is a test file: a `tests/` folder, a `tests.rs` file or a
/// `.test.` / `.spec.` / `_test.` / `_tests.` name marker.
fn is_test_file(path: &str) -> bool {
    if path.starts_with("tests/") || path.contains("/tests/") {
        return true;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    name == "tests.rs"
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.contains("_test.")
        || name.contains("_tests.")
}

/// The key a data-file line assigns, if it leads with one.
fn leading_key(pattern: &Regex, line: &str) -> Option<String> {
    pattern
        .captures(line)
        .and_then(|captures| captures.get(1))
        .map(|key| key.as_str().to_string())
}

/// The trimmed line, cut at 120 characters.
fn cap(line: &str) -> String {
    if line.chars().count() <= LINE_CAP {
        return line.to_string();
    }
    line.chars().take(LINE_CAP).collect()
}

/// Append a signal unless the identical `(kind, file, line)` is already there.
fn push(signals: &mut Vec<BehaviourSignal>, kind: SignalKind, file: &str, line: &str) {
    let signal = BehaviourSignal {
        kind,
        file: file.to_string(),
        line: line.to_string(),
    };
    if !signals.contains(&signal) {
        signals.push(signal);
    }
}

/// The plain-words name of a signal kind.
fn kind_words(kind: SignalKind) -> &'static str {
    match kind {
        SignalKind::PublicType => "public type",
        SignalKind::PublicField => "public field",
        SignalKind::SaveFormat => "save-format change",
        SignalKind::DataKey => "new data key",
    }
}

/// Compile the configured version patterns, or the built-in default when the
/// list is empty. The first invalid regex is an error naming it.
fn compile_version_patterns(config: &BehaviourSignalConfig) -> Result<Vec<Regex>, String> {
    if config.version_patterns.is_empty() {
        return Regex::new(DEFAULT_VERSION_PATTERN)
            .map(|pattern| vec![pattern])
            .map_err(|error| {
                format!("invalid built-in version pattern '{DEFAULT_VERSION_PATTERN}': {error}")
            });
    }
    config
        .version_patterns
        .iter()
        .map(|pattern| {
            Regex::new(pattern).map_err(|error| {
                format!("invalid behaviour_signals.version_patterns entry '{pattern}': {error}")
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(data_files: &[&str], version_patterns: &[&str]) -> BehaviourSignalConfig {
        BehaviourSignalConfig {
            data_files: data_files.iter().map(|glob| glob.to_string()).collect(),
            version_patterns: version_patterns
                .iter()
                .map(|pattern| pattern.to_string())
                .collect(),
        }
    }

    /// A one-file unified diff whose hunks add exactly `lines`.
    fn added_diff(path: &str, lines: &[&str]) -> String {
        let mut text = format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n");
        text.push_str("@@ -0,0 +1,99 @@\n");
        for line in lines {
            text.push('+');
            text.push_str(line);
            text.push('\n');
        }
        text
    }

    fn signal(kind: SignalKind, file: &str, line: &str) -> BehaviourSignal {
        BehaviourSignal {
            kind,
            file: file.to_string(),
            line: line.to_string(),
        }
    }

    #[test]
    fn detects_new_pub_struct_and_field() {
        let diff = added_diff(
            "src/world/dens.rs",
            &[
                "pub struct Den {",
                "    pub health: f32,",
                "    fn private(&self) {}",
            ],
        );
        let signals = detect(&diff, &config(&[], &[])).expect("the diff scans");
        assert_eq!(
            signals,
            vec![
                signal(SignalKind::PublicType, "src/world/dens.rs", "pub struct Den {"),
                signal(
                    SignalKind::PublicField,
                    "src/world/dens.rs",
                    "pub health: f32,"
                ),
            ]
        );
    }

    #[test]
    fn ignores_pub_crate_items() {
        let diff = added_diff(
            "src/lib.rs",
            &[
                "pub(crate) struct Helper {",
                "    pub(crate) count: usize,",
                "    pub(super) total: usize,",
            ],
        );
        assert!(detect(&diff, &config(&[], &[]))
            .expect("the diff scans")
            .is_empty());
    }

    #[test]
    fn ignores_test_files() {
        let diff = [
            added_diff("tests/helpers.rs", &["pub struct Fixture {"]),
            added_diff("crates/fg_sim/tests/scenarios.rs", &["pub struct Probe;"]),
            added_diff("src/board_test.rs", &["pub struct BoardProbe;"]),
            added_diff("src/widget.spec.ts", &["export interface Widget {"]),
        ]
        .concat();
        assert!(detect(&diff, &config(&[], &[]))
            .expect("the diff scans")
            .is_empty());
    }

    #[test]
    fn detects_save_version_bump_with_default_pattern() {
        let diff = added_diff(
            "src/save.rs",
            &[
                "pub const SAVE_VERSION: u32 = 3;",
                "    schema_version = 4,",
            ],
        );
        let signals = detect(&diff, &config(&[], &[])).expect("the diff scans");
        assert_eq!(
            signals,
            vec![
                signal(
                    SignalKind::SaveFormat,
                    "src/save.rs",
                    "pub const SAVE_VERSION: u32 = 3;"
                ),
                signal(SignalKind::SaveFormat, "src/save.rs", "schema_version = 4,"),
            ]
        );
    }

    #[test]
    fn detects_custom_version_pattern() {
        let diff = added_diff(
            "src/db.rs",
            &["    db_version = 7,", "    save_version: 9,"],
        );
        let signals = detect(&diff, &config(&[], &[r"db_version\s*="])).expect("the diff scans");
        assert_eq!(
            signals,
            vec![signal(
                SignalKind::SaveFormat,
                "src/db.rs",
                "db_version = 7,"
            )]
        );
    }

    #[test]
    fn invalid_version_pattern_is_an_error() {
        let error = detect("", &config(&[], &["("])).expect_err("the pattern does not compile");
        assert!(error.contains("'('"), "the error names the pattern: {error}");
    }

    #[test]
    fn detects_new_ron_key_in_configured_data_file() {
        let diff = added_diff(
            "data/monsters.ron",
            &["    health: 100,", "    speed: 2.5,"],
        );
        let signals =
            detect(&diff, &config(&["data/*.ron"], &[])).expect("the diff scans");
        assert_eq!(
            signals,
            vec![
                signal(SignalKind::DataKey, "data/monsters.ron", "health: 100,"),
                signal(SignalKind::DataKey, "data/monsters.ron", "speed: 2.5,"),
            ]
        );
    }

    #[test]
    fn edited_ron_key_is_not_new() {
        let diff = concat!(
            "--- a/data/monsters.ron\n",
            "+++ b/data/monsters.ron\n",
            "@@ -1,3 +1,3 @@\n",
            " monster: (\n",
            "-    health: 100,\n",
            "+    health: 120,\n",
            " ),\n",
        );
        assert!(detect(diff, &config(&["data/*.ron"], &[]))
            .expect("the diff scans")
            .is_empty());
    }

    #[test]
    fn render_caps_long_lists() {
        let signals: Vec<BehaviourSignal> = (0..25)
            .map(|index| {
                signal(
                    SignalKind::PublicType,
                    &format!("src/f{index}.rs"),
                    "pub struct X;",
                )
            })
            .collect();
        let text = render(&signals);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), RENDER_CAP + 1);
        assert_eq!(lines[0], "public type: src/f0.rs: pub struct X;");
        assert_eq!(lines[RENDER_CAP], "… and 5 more");
        assert_eq!(render(&[]), "");
    }
}
