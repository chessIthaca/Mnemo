// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The two proofs a change carries.
//!
//! The **regression red check** reverses only a change's source hunks in the
//! worker's own checkout and requires the plan's regression test to fail
//! without them: a test that still passes proves nothing about the fix. The
//! checkout is the warm one the worker built in, so the ignored `target/`
//! cache is what keeps the second build fast — and every path after the
//! reverse-apply restores the checkout (`git reset --hard <tip>` then
//! `git clean -ffd`, never `-x`) and verifies the restore before an outcome is
//! reported.
//!
//! The **mutation run** runs the project's mutation tool over the change's diff
//! in a copy the tool owns and returns the mutants no test caught; each
//! survivor becomes a review finding.
//!
//! The **mutation sweep** is the same tool run in the background over a merged
//! change (`[mutation] sweep`, see [`run_mutation_sweep`]): it runs below normal
//! CPU priority, takes no slot of its own and tests only the modules the change
//! touched.
//!
//! Both proofs are configured from the project's `.coding/checks.toml`
//! (`[regression]`, `[regression_js]`, `[mutation]`). `[regression]` falls back
//! to the cargo command for a cargo workspace. A plan's regression test that is
//! not a Rust test but the exact title of an `it(...)`/`test(...)` call in a
//! `*.test.ts`, `*.test.tsx` or `*.test.js` file runs with vitest from its
//! package folder, and `[regression_js]` overrides that command. The same title
//! in a `*.test.mjs`, `*.test.cjs` or `*.test.js` file importing `node:test`
//! runs with `node --test` from the checkout root. `[mutation]` has no default
//! and must be configured.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use mnemo::machine_slots::{HeavySlots, SlotGuard};
use mnemo::remote::node::{checkout_path, NodeCallCtx, NodeExtension};
use mnemo::remote::RemoteError;
use mnemo::tool::agent::cache_heal::{
    load_heal_setting, run_with_heal, HealHost, HealTarget, SystemHealHost,
};

#[cfg(windows)]
use mnemo::process_tree::KillOnCloseJob;

use mnemo::project::git_seam::{Clean, CliGit, Git, Untracked};

use crate::mnemo2::phase3::{self, git_error};

/// How long one run of the regression command may take. A workspace test build
/// at the tip is incremental in the worker's checkout, but a cold dependency
/// graph still needs minutes on a slow machine.
const REGRESSION_LIMIT: Duration = Duration::from_secs(20 * 60);

/// How long the mutation tool may take. It builds and tests every mutant, so
/// the run is measured in hours, not minutes.
const MUTATION_LIMIT: Duration = Duration::from_secs(3 * 60 * 60);

/// How much of a command's output a proof reports.
const OUTPUT_TAIL: usize = 1500;

/// What the mutation tool prints when the diff holds no mutable code (only
/// test modules or docs): it writes no missed-mutant file, and that run is
/// clean rather than broken.
const NO_MUTANTS_MARKERS: [&str; 2] = ["No mutants to filter", "No mutants found"];

/// The `[regression]` command a cargo project gets without a config table: the
/// workspace suite filtered to one test by name.
const CARGO_REGRESSION_COMMAND: &str = "cargo test --workspace -- {name}";

/// The `[regression]` `ran` text a cargo project gets without a config table:
/// cargo prints `test <name> ... ok` for a test that ran.
const CARGO_REGRESSION_RAN: &str = "{name} ... ";

/// The `[regression_js]` command a vitest project gets without the table: run
/// the one test file holding the plan's title, filtered to that title. vitest's
/// `-t` is a regular expression matched against the full test name, so the
/// title is regex-escaped and anchored at the end, then shell-quoted, before
/// it is filled in. A configured `[regression_js]` command gets the raw title
/// instead (see [`regression_run`]).
const JS_REGRESSION_COMMAND: &str = "npx vitest run {file} -t {name}";

/// The `node --test` command a `node:test` title gets: run the one test file
/// holding the plan's title, filtered to that title. node's
/// `--test-name-pattern` is a regular expression matched against the full test
/// name, so the title is regex-escaped and anchored at the end, then
/// shell-quoted, before it is filled in.
const NODE_TEST_COMMAND: &str = "node --test --test-name-pattern={name} {file}";

/// The file suffixes a vitest test file can carry when the proof looks for the
/// plan's test title.
const JS_TEST_SUFFIXES: [&str; 3] = [".test.ts", ".test.tsx", ".test.js"];

/// The file suffixes a `node:test` test file can carry when the proof looks for
/// the plan's test title.
const NODE_TEST_SUFFIXES: [&str; 3] = [".test.mjs", ".test.js", ".test.cjs"];

/// Folders a test-file scan never enters: build output, dependencies and Git's
/// own store hold no test the proof may run.
const SCAN_SKIP: [&str; 3] = ["node_modules", "target", ".git"];

/// The hub→node method that runs the regression red check.
pub const PROOF_PROVE: &str = "proof.prove";

/// The hub→node method that runs the mutation check.
pub const PROOF_MUTATE: &str = "proof.mutate";

/// How long the hub waits for a node's regression check. The run itself is
/// limited to [`REGRESSION_LIMIT`] and may wait for one of the node's heavy
/// slots first, so the hub allows it a full afternoon.
pub const PROOF_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);

/// How long the hub waits for a node's mutation run, which builds and tests
/// every mutant.
pub const MUTATE_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// The proof configuration read from a project's `.coding/checks.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProofConfig {
    /// The `[regression]` table, or the cargo default for a cargo workspace.
    pub regression: Option<RegressionCfg>,
    /// The `[regression_js]` table: how a vitest test title runs. Without it a
    /// vitest title still runs with [`JS_REGRESSION_COMMAND`].
    pub regression_js: Option<RegressionCfg>,
    /// The `[mutation]` table. There is no default: a project opts in.
    pub mutation: Option<MutationCfg>,
}

/// The `[regression]` table: how to run one regression test by name.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RegressionCfg {
    /// The command that runs one test; `{name}` is the plan's regression test.
    pub command: String,
    /// Text that proves the test ran; `{name}` is replaced in it too.
    pub ran: String,
}

/// The `[mutation]` table: how to run the project's mutation tool.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MutationCfg {
    /// The command; `{diff}` is a unified diff file, `{out}` an output folder.
    pub command: String,
    /// A file under `{out}` listing the missed mutants, one per line.
    pub missed: String,
    /// Whether Mnemo runs this check by itself after every high-risk worker's
    /// turn. `auto = false` makes it a request-only check: the lead asks for it
    /// with `team_mutation_check`, for critical changes (decision 2026-12-02).
    /// Absent means `true`, so a project that never wrote the key keeps the
    /// automatic run.
    #[serde(default = "default_true")]
    pub auto: bool,
    /// The background sweep command (see [`run_mutation_sweep`]): `{diff}` and
    /// `{out}` as in `command`, plus `{tests}`, the test selection derived
    /// from the changed files. Absent means the project runs no sweep. It
    /// writes the same `missed` file as `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep: Option<String>,
}

/// The serde default of [`MutationCfg::auto`]: a table that names no `auto` key
/// runs after every high-risk turn, which is how every project behaved before
/// the key existed.
fn default_true() -> bool {
    true
}

/// The optional tables of `.coding/checks.toml`; every other key (`commands`
/// included) is ignored, so the check allow-list keeps its own shape.
#[derive(Debug, Default, Deserialize)]
struct ProofTables {
    #[serde(default)]
    regression: Option<RegressionCfg>,
    #[serde(default)]
    regression_js: Option<RegressionCfg>,
    #[serde(default)]
    mutation: Option<MutationCfg>,
}

/// Read the proof configuration from `<workspace_root>/.coding/checks.toml`.
///
/// A malformed file loses both tables and logs one line, so a broken side-car
/// never looks configured. A project without the file still gets the cargo
/// regression default when it has a `Cargo.toml` at its root.
pub fn load_proof_config(workspace_root: &Path) -> ProofConfig {
    let path = workspace_root.join(".coding").join("checks.toml");
    let mut config = ProofConfig::default();
    if let Ok(text) = std::fs::read_to_string(&path) {
        match toml::from_str::<ProofTables>(&text) {
            Ok(tables) => {
                config.regression = tables.regression;
                config.regression_js = tables.regression_js;
                config.mutation = tables.mutation;
            }
            Err(error) => {
                eprintln!(
                    "Mnemo2: {} is not valid TOML, so no proof is configured: {error}",
                    path.display()
                );
                return ProofConfig::default();
            }
        }
    }
    if config.regression.is_none() && workspace_root.join("Cargo.toml").is_file() {
        config.regression = Some(RegressionCfg {
            command: CARGO_REGRESSION_COMMAND.to_string(),
            ran: CARGO_REGRESSION_RAN.to_string(),
        });
    }
    config
}

/// Whether a changed path is a test file — a file whose hunks the red check
/// keeps, so reversing the fix never removes the test it has to run.
///
/// A path is a test file when a component is `tests` or `test`, when its file
/// name contains `.test.`, `.spec.`, `_test.` or `_tests.`, or when its file
/// name is `tests.rs`. Both `/` and `\` separate components.
pub fn is_test_path(rel: &str) -> bool {
    let name = rel.rsplit(['/', '\\']).next().unwrap_or(rel);
    if name == "tests.rs"
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.contains("_test.")
        || name.contains("_tests.")
    {
        return true;
    }
    rel.split(['/', '\\'])
        .any(|component| component == "tests" || component == "test")
}

/// One `diff --git` section of a unified diff: its header lines, its hunks and
/// whether it is a binary section Git reports without hunks.
struct DiffSection {
    /// The `diff --git` line and the header lines it carries (modes, index,
    /// `---`/`+++`, rename lines, a `Binary files ... differ` line), each with
    /// its original line ending.
    header: Vec<String>,
    /// Each hunk: its `@@ ... @@` line and the body lines under it.
    hunks: Vec<Vec<String>>,
    /// Whether the section is a binary change (`Binary files ... differ` or
    /// `GIT binary patch`), which carries no hunks to split.
    binary: bool,
}

/// Split a unified diff into its `diff --git` sections.
///
/// Every line keeps its original ending byte for byte: `str::lines()` would
/// strip a CRLF project's `\r`, and `git apply -R` then rejects a patch whose
/// added lines lost it, so the proof would never be more than inconclusive.
fn diff_sections(diff: &str) -> Vec<DiffSection> {
    let mut sections: Vec<DiffSection> = Vec::new();
    for line in diff.split_inclusive('\n') {
        let text = line.trim_end_matches(['\r', '\n']);
        if text.starts_with("diff --git ") {
            sections.push(DiffSection {
                header: vec![line.to_string()],
                hunks: Vec::new(),
                binary: false,
            });
            continue;
        }
        let Some(section) = sections.last_mut() else {
            // Anything before the first section is not a patch we can apply.
            continue;
        };
        if text.starts_with("@@") {
            section.hunks.push(vec![line.to_string()]);
        } else if let Some(hunk) = section.hunks.last_mut() {
            hunk.push(line.to_string());
        } else {
            if text.starts_with("Binary files ") || text.starts_with("GIT binary patch") {
                section.binary = true;
            }
            section.header.push(line.to_string());
        }
    }
    sections
}

/// The repository-relative path a diff section is about, preferring the path
/// the file has at the tip.
fn section_path(header: &[String]) -> Option<String> {
    let mut deleted = None;
    for line in header {
        if let Some(rest) = line.strip_prefix("+++ ") {
            if rest.trim() != "/dev/null" {
                return Some(plain_path(rest));
            }
        } else if let Some(rest) = line.strip_prefix("--- ") {
            if rest.trim() != "/dev/null" {
                deleted = Some(plain_path(rest));
            }
        } else if let Some(rest) = line.strip_prefix("rename to ") {
            return Some(plain_path(rest));
        }
    }
    if deleted.is_some() {
        return deleted;
    }
    // A rename or a mode-only change carries no `---`/`+++` line: read the
    // path out of `diff --git a/<old> b/<new>` instead.
    let rest = header.first()?.strip_prefix("diff --git ")?;
    match rest.rfind(" b/") {
        Some(index) => Some(plain_path(&rest[index + 1..])),
        None => rest.split_whitespace().last().map(plain_path),
    }
}

/// Strip Git's `a/` or `b/` side prefix and the quotes Git adds to odd paths.
fn plain_path(raw: &str) -> String {
    let raw = raw.trim();
    let raw = if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    raw.strip_prefix("a/")
        .or_else(|| raw.strip_prefix("b/"))
        .unwrap_or(raw)
        .to_string()
}

/// The one-based line of the `#[cfg(test)]` that opens a file's inline test
/// module: the first `#[cfg(test)]` whose item — the text after it on the
/// same line, or the next non-blank, non-attribute line past blank lines and
/// other attributes — starts with `mod ` and is not a declaration ending in
/// `;` (before any trailing `//` comment). A `#[cfg(test)]` on any other item
/// (a test-only method or constant, or a `mod tests;` declaration) does not
/// open the module.
fn cfg_test_line(text: &str) -> Option<u32> {
    let lines: Vec<&str> = text.lines().collect();
    let is_cfg = |line: &&str| line.trim_start().starts_with("#[cfg(test)]");
    lines
        .iter()
        .enumerate()
        .position(|(index, line)| {
            if !is_cfg(line) {
                return false;
            }
            let rest = line.trim_start()["#[cfg(test)]".len()..].trim();
            let item = if !rest.is_empty() && !rest.starts_with("//") {
                rest
            } else {
                match lines[index + 1..]
                    .iter()
                    .find(|next| !next.trim().is_empty() && !next.trim().starts_with("#["))
                {
                    Some(next) => next.trim(),
                    None => return false,
                }
            };
            let item = item.split("//").next().unwrap_or(item).trim_end();
            item.starts_with("mod ") && !item.ends_with(';')
        })
        .map(|index| index as u32 + 1)
}

/// The one-based, inclusive last line of a tree-sitter node. A node that ends
/// at column 0 ends on the line before its end row (a doc comment can carry
/// the newline of the next line).
fn node_last_line(node: tree_sitter::Node) -> u32 {
    let end = node.end_position();
    let start = node.start_position();
    let line = if end.column == 0 && end.row > start.row {
        end.row as u32
    } else {
        end.row as u32 + 1
    };
    line.max(start.row as u32 + 1)
}

/// The first of the `///` and `#[` lines directly above `attribute_line`
/// (one-based), stopping at a blank line, a plain `//` comment or any other
/// line.
fn attribute_range_start(lines: &[&str], attribute_line: u32) -> u32 {
    let mut start = attribute_line;
    let mut index = attribute_line as usize - 1;
    while index > 0 {
        let above = lines[index - 1].trim_start();
        if above.starts_with("///") || above.starts_with("#[") {
            start -= 1;
            index -= 1;
        } else {
            break;
        }
    }
    start
}

/// The test ranges tree-sitter finds for the `#[cfg(test)]` items above
/// `module` (the inline module's line, or `None` for a file without one):
/// an item's range starts at the doc comments and attributes directly above
/// its `#[cfg(test)]` and ends on the item's last line — the item being the
/// next sibling that is not an attribute or comment, or the parent node for
/// an attribute inside a `match_arm`, `field_initializer` or
/// `shorthand_field_initializer`. An attribute with no item after it runs to
/// the end of the file, and one whose next sibling is an error node covers
/// only its own lines. `None` when the Rust parser cannot be set up, so only
/// the inline module counts then.
fn parsed_test_ranges(text: &str, module: Option<u32>) -> Option<Vec<(u32, u32)>> {
    let mut parser = tree_sitter::Parser::new();
    let language: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
    parser.set_language(&language).ok()?;
    let tree = parser.parse(text, None)?;
    let lines: Vec<&str> = text.lines().collect();
    let mut ranges = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
        if node.kind() != "attribute_item" {
            continue;
        }
        if node.utf8_text(text.as_bytes()).ok() != Some("#[cfg(test)]") {
            continue;
        }
        let attribute_line = node.start_position().row as u32 + 1;
        if module.is_some_and(|module| attribute_line >= module) {
            continue;
        }
        let start = attribute_range_start(&lines, attribute_line);
        if let Some(parent) = node.parent() {
            if matches!(
                parent.kind(),
                "match_arm" | "field_initializer" | "shorthand_field_initializer"
            ) {
                ranges.push((start, node_last_line(parent)));
                continue;
            }
        }
        let mut sibling = node.next_sibling();
        loop {
            match sibling {
                None => {
                    ranges.push((start, u32::MAX));
                    break;
                }
                Some(next)
                    if matches!(
                        next.kind(),
                        "attribute_item" | "line_comment" | "block_comment"
                    ) =>
                {
                    sibling = next.next_sibling();
                }
                Some(next) if next.kind() == "ERROR" => {
                    ranges.push((start, node_last_line(node)));
                    break;
                }
                Some(item) => {
                    ranges.push((start, node_last_line(item)));
                    break;
                }
            }
        }
    }
    Some(ranges)
}

/// The one-based, inclusive line ranges of a Rust file's test code: the
/// inline test module from the doc comments and attributes directly above its
/// `#[cfg(test)]` to `u32::MAX`, plus every other `#[cfg(test)]` item above it
/// from the doc comments and attributes directly above the attribute to the
/// item's last line.
fn test_ranges(text: &str) -> Vec<(u32, u32)> {
    let lines: Vec<&str> = text.lines().collect();
    let module = cfg_test_line(text);
    let mut ranges = Vec::new();
    if let Some(line) = module {
        ranges.push((attribute_range_start(&lines, line), u32::MAX));
    }
    if let Some(items) = parsed_test_ranges(text, module) {
        ranges.extend(items);
    }
    ranges.sort_unstable();
    ranges
}

/// Whether `line` (one-based) lies in one of the test `ranges`.
fn in_test_ranges(ranges: &[(u32, u32)], line: u32) -> bool {
    ranges
        .iter()
        .any(|(start, end)| (*start..=*end).contains(&line))
}

/// The new-side start line and count of a hunk header (`@@ -a,b +c,d @@`); an
/// omitted count means one line.
fn hunk_new_range(hunk: &[String]) -> Option<(u32, u32)> {
    let header = hunk.first()?;
    let new_side = header.split_whitespace().find(|piece| piece.starts_with('+'))?;
    let mut parts = new_side.trim_start_matches('+').split(',');
    let start = parts.next()?.parse().ok()?;
    let count = match parts.next() {
        Some(text) => text.parse().ok()?,
        None => 1,
    };
    Some((start, count))
}

/// Keep a hunk of a section: `true` when it is a source hunk, `false` when
/// it is test code. `ranges` are the tip file's test line ranges.
///
/// Blank lines and comment lines (`//`, `///` and `//!`) are neutral and
/// never decide a hunk. A hunk that adds at least one other line is test code
/// only when every one of those lines lies in a range; a hunk that adds only
/// blank or comment lines is test code when its new start line lies in a
/// range; a pure deletion (`d` is 0) is test code when a range holds both the
/// line before it and the line after it. A hunk that mixes source and test
/// lines stays a source hunk.
fn keep_hunk(ranges: &[(u32, u32)], hunk: &[String]) -> bool {
    let Some((start, count)) = hunk_new_range(hunk) else {
        // A header we cannot read keeps the hunk: a source hunk left behind
        // only weakens the proof, while a test hunk kept would delete the
        // test itself.
        return true;
    };
    if ranges.is_empty() {
        return true;
    }
    if count == 0 {
        return !(in_test_ranges(ranges, start) && in_test_ranges(ranges, start + 1));
    }
    let mut added = Vec::new();
    let mut line = start;
    for body in hunk.iter().skip(1) {
        if let Some(text) = body.strip_prefix('+') {
            let trimmed = text.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("//") {
                added.push(line);
            }
            line += 1;
        } else if body.starts_with(' ') {
            // Diff context (the proof's diff is -U0, but a context line still
            // advances the new-side line number).
            line += 1;
        }
        // A removed line (or a `\ No newline` note) does not advance the
        // new-side line number.
    }
    if added.is_empty() {
        return !in_test_ranges(ranges, start);
    }
    !added.iter().all(|line| in_test_ranges(ranges, *line))
}

/// Reduce a `git diff --no-color --no-ext-diff -U0 <base> <tip>` to the source
/// hunks only: test files are dropped whole, hunks of a file's test code are
/// dropped, and binary sections are dropped too — a binary change has no hunks
/// to split and cannot be reverted hunk-wise, so keeping it would fail the
/// whole reverse-apply.
///
/// A Rust file's test code is its inline test module from the doc comments
/// and attributes directly above its `#[cfg(test)]` to the end of the file,
/// plus every other `#[cfg(test)]` item from the doc comments and attributes
/// directly above it to the item's last line. Every other line is source;
/// blank and comment lines are neutral when a hunk is sorted. `tip_file`
/// reads the tip's text for a repository-relative path so the test ranges are
/// measured on the file as it will be after the reverse-apply, not on the
/// base.
pub fn source_hunks_patch(diff: &str, tip_file: &dyn Fn(&str) -> Option<String>) -> String {
    let mut patch = String::new();
    for section in diff_sections(diff) {
        if section.binary {
            continue;
        }
        let path = section_path(&section.header);
        if let Some(path) = path.as_deref() {
            if is_test_path(path) {
                continue;
            }
        }
        if section.hunks.is_empty() {
            // A mode-only change has nothing to split: keep it whole.
            for line in &section.header {
                patch.push_str(line);
            }
            continue;
        }
        let ranges = path
            .as_deref()
            .filter(|path| path.ends_with(".rs"))
            .and_then(tip_file)
            .map(|text| test_ranges(&text))
            .unwrap_or_default();
        let kept: Vec<&Vec<String>> = section
            .hunks
            .iter()
            .filter(|hunk| keep_hunk(&ranges, hunk))
            .collect();
        if kept.is_empty() {
            continue;
        }
        for line in &section.header {
            patch.push_str(line);
        }
        for hunk in kept {
            for line in hunk {
                patch.push_str(line);
            }
        }
    }
    patch
}

/// What a red check proved.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RedOutcome {
    /// The regression test failed once the change's source hunks were gone.
    Red {
        /// The failing run's output tail.
        output: String,
    },
    /// The regression test still passed without the fix: it does not test it.
    NotRed {
        /// The passing run's output tail.
        output: String,
    },
    /// Nothing could be proved, and the checkout was left exactly as it was.
    Inconclusive {
        /// Why the proof stopped.
        reason: String,
    },
}

/// What one run of a proof command produced.
enum ShellRun {
    /// The command exited; `output` is stdout followed by stderr.
    Finished {
        /// Whether the command exited zero.
        success: bool,
        /// Merged stdout and stderr.
        output: String,
    },
    /// The command outlived its limit and was killed.
    TimedOut,
}

/// The platform shell that runs one proof script.
///
/// Unix: the shell leads its own process group, so [`TreeKillGuard`] can end
/// the whole group at once.
///
/// `low_priority` runs the script (and everything it starts, which inherits
/// the priority) below normal CPU priority, so a background sweep never
/// competes with the work the user waits for. Windows adds
/// `BELOW_NORMAL_PRIORITY_CLASS` to the creation flags; Unix runs the shell
/// under `nice -n 10`, which `exec`s it, so the process group stays the shell's.
fn shell_command(script: &str, low_priority: bool) -> tokio::process::Command {
    #[cfg(windows)]
    let mut command = {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        let mut command = tokio::process::Command::new("powershell");
        command.args(["-NoProfile", "-Command", script]);
        command.creation_flags(if low_priority {
            CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
        } else {
            CREATE_NO_WINDOW
        });
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = if low_priority {
            let mut command = tokio::process::Command::new("nice");
            command.args(["-n", "10", "sh"]);
            command
        } else {
            tokio::process::Command::new("sh")
        };
        command.args(["-c", script]);
        command.process_group(0);
        command
    };
    // Plan d3336a8a step 7: a proof builds and tests, so it shares the
    // machine's Rust build cache (inert when the machine has none, and it
    // never overrides a user's own RUSTC_WRAPPER).
    mnemo::sccache::apply_env(&mut command);
    command
}

/// Owns the process TREE a proof command starts, so nothing it started
/// outlives the run: a leaked `cargo`, `rustc` or test binary keeps writing
/// into the checkout after the proof restored it, or holds the checkout open
/// and blocks the merge that deletes it.
///
/// Windows: the shell is assigned to a Job Object created with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (the `mnemo` crate's
/// [`KillOnCloseJob`]) — descendants inherit the job, so closing the handle
/// this guard owns terminates every process the command started. Unix: the
/// shell leads its own process group (see [`shell_command`]) and the group is
/// killed at drop.
///
/// The kill lives in [`Drop`] so it covers every exit: the finished run, the
/// timeout, and a proof future cancelled before either. A guard that cannot
/// own the tree (job setup failed, or the child was already reaped) falls back
/// to `kill_on_drop` of the shell alone rather than failing the run.
struct TreeKillGuard {
    #[cfg(windows)]
    job: Option<KillOnCloseJob>,
    #[cfg(unix)]
    pid: u32,
}

impl TreeKillGuard {
    /// Attach to the freshly spawned shell; never fails the run.
    fn attach(child: &tokio::process::Child) -> Self {
        #[cfg(windows)]
        {
            // The raw handle exists only while the child is not reaped; right
            // after spawn it is always present. If it is not, the process is
            // already gone and there is nothing to own.
            Self {
                job: KillOnCloseJob::assign_tokio_child(child),
            }
        }
        #[cfg(unix)]
        {
            // `process_group(0)` made the shell the leader of its own group,
            // so the group id IS its pid (0 only if it is already gone).
            Self {
                pid: child.id().unwrap_or(0),
            }
        }
    }
}

impl Drop for TreeKillGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            // Closing the last job handle terminates the job.
            drop(self.job.take());
        }
        #[cfg(unix)]
        {
            if self.pid != 0 {
                // The negative pid reaches the whole group. std has no signal
                // API, so the POSIX `kill` utility does the group kill; a
                // non-zero status (no such group) is the ordinary no-op case.
                let group = format!("-{}", self.pid);
                let _ = std::process::Command::new("kill")
                    .arg("-9")
                    .arg(group)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

/// Run one proof script in `cwd` through the platform shell, bounded by
/// `limit`.
///
/// The command's whole process TREE is owned by a [`TreeKillGuard`], so a run
/// that outlives `limit` — or a proof future dropped mid-run — leaves nothing
/// behind in the checkout. `low_priority` runs the tree below normal CPU
/// priority (see [`shell_command`]); every proof but the background sweep
/// passes `false`.
async fn run_shell(
    script: &str,
    cwd: &Path,
    limit: Duration,
    slots: Option<&HeavySlots>,
    low_priority: bool,
) -> Result<ShellRun, String> {
    // A test can replace the shell entirely, so no real cargo or npm run is
    // needed to exercise the proof flow.
    #[cfg(test)]
    if let Some(seam) = SHELL_SEAM.with(|seam| seam.borrow().clone()) {
        return Ok(seam(script, cwd));
    }
    // Plan d3336a8a step 3: a proof builds and tests, so it is HEAVY. Wait for
    // one of the machine's slots BEFORE the timeout clock starts, so a proof
    // queued behind another instance's build is never reported as a timed-out
    // proof. The guard lives until this function returns.
    let _slot = match slots {
        Some(slots) => slots.acquire(|_| {}).await,
        None => SlotGuard::none(),
    };
    let mut command = shell_command(script, low_priority);
    command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .map_err(|error| format!("could not run the proof command: {error}"))?;
    let tree = TreeKillGuard::attach(&child);
    let waited = tokio::time::timeout(limit, child.wait_with_output()).await;
    // End the tree before reporting, on every path: a finished run must not
    // leave a background child behind either.
    drop(tree);
    match waited {
        Ok(Ok(output)) => {
            let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
            combined.push_str(&String::from_utf8_lossy(&output.stderr));
            Ok(ShellRun::Finished {
                success: output.status.success(),
                output: combined,
            })
        }
        Ok(Err(error)) => Err(format!("the proof command could not finish: {error}")),
        Err(_) => Ok(ShellRun::TimedOut),
    }
}

/// The machine a proof's heal talks to: the real one, or a test's fake.
fn heal_host() -> Arc<dyn HealHost> {
    #[cfg(test)]
    if let Some(host) = HEAL_SEAM.with(|seam| seam.borrow().clone()) {
        return host;
    }
    Arc::new(SystemHealHost)
}

/// Run one regression command through [`run_shell`], and when it failed with a
/// broken incremental build cache (plan ebcbdbef) clean the checkout's own
/// crates and run it exactly once more.
///
/// The retry's run is the run: the proof judges it by its own rules, as it
/// would a first run. The note says what the heal did, when it ran. The proof's
/// commands build in the checkout's main target folder, so the heal adds no
/// environment of its own.
async fn run_proof_command(
    run: &RegressionRun,
    slots: Option<&HeavySlots>,
    heal: bool,
) -> Result<(ShellRun, Option<String>), String> {
    let first = run_shell(&run.command, &run.cwd, REGRESSION_LIMIT, slots, false).await;
    let host = heal_host();
    let attempt = run_with_heal(
        HealTarget {
            host: host.as_ref(),
            enabled: heal,
            command: &run.command,
            cwd: &run.cwd,
            env: &[],
        },
        first,
        |attempt: &Result<ShellRun, String>| match attempt {
            Ok(ShellRun::Finished {
                success: true,
                output,
            }) => (Some(0), output.clone()),
            Ok(ShellRun::Finished {
                success: false,
                output,
            }) => (Some(1), output.clone()),
            _ => (None, String::new()),
        },
        || run_shell(&run.command, &run.cwd, REGRESSION_LIMIT, slots, false),
    )
    .await;
    Ok((attempt.result?, attempt.note))
}

/// `outcome` with what the heal did on its first lines: one line per heal that
/// ran, ahead of the output or reason the outcome carries. No heal, no change.
fn with_heal_notes(outcome: RedOutcome, notes: &[String]) -> RedOutcome {
    if notes.is_empty() {
        return outcome;
    }
    let head = notes.join("\n");
    match outcome {
        RedOutcome::Red { output } => RedOutcome::Red {
            output: format!("{head}\n{output}"),
        },
        RedOutcome::NotRed { output } => RedOutcome::NotRed {
            output: format!("{head}\n{output}"),
        },
        RedOutcome::Inconclusive { reason } => RedOutcome::Inconclusive {
            reason: format!("{head}\n{reason}"),
        },
    }
}

/// The last `limit` characters of `text`, cut on a character boundary.
fn tail(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    text.chars().skip(count - limit).collect()
}

/// Restore a checkout to `tip` and verify it: a hard reset plus `clean -ffd`
/// (never `-x`, so the ignored build cache the proof relied on survives).
/// The repair hook in [`super::proving`] runs this too, for a proof a hard
/// kill interrupted.
pub(super) async fn restore_checkout(git: &dyn Git, checkout: &Path, tip: &str) -> Result<(), String> {
    git.reset_hard(checkout, Some(tip)).await?;
    git.clean(
        checkout,
        Clean {
            ignored: false,
            excludes: &[],
        },
    )
    .await?;
    let head = git.head(checkout).await?;
    if head != tip {
        return Err(format!(
            "the checkout is at {head} after the restore, not at {tip}"
        ));
    }
    let status = phase3::status_text(&git.status(checkout, Untracked::All).await?);
    if !status.is_empty() {
        return Err(format!(
            "the checkout is still dirty after the restore: {}",
            tail(&status, 400)
        ));
    }
    Ok(())
}

/// The restore the drop path needs, synchronously: `git reset --hard <tip>`
/// then `git clean -ffd` (never `-x`, so the ignored build cache survives).
fn restore_now(checkout: &Path, tip: &str) -> Result<(), String> {
    for args in [vec!["reset", "--hard", tip], vec!["clean", "-ffd"]] {
        let mut command = std::process::Command::new("git");
        command
            .args(&args)
            .current_dir(checkout)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let output = command
            .output()
            .map_err(|error| format!("git {} could not run: {error}", args.join(" ")))?;
        if !output.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    Ok(())
}

/// Test seam: the git subcommand it targets, then the program and leading
/// arguments that run it as `<program> <args...> git <subcommand> ...`.
#[cfg(test)]
type Seam = (String, String, Vec<String>);

#[cfg(test)]
thread_local! {
    /// Makes one git subcommand of the proof slow (see [`Seam`]).
    static APPLY_SEAM: std::cell::RefCell<Option<Seam>> =
        const { std::cell::RefCell::new(None) };
}

/// Test seam: the replacement for one proof run — the script and the folder it
/// would run in — so a unit test can exercise the regression flow without
/// spawning cargo, npm or vitest.
#[cfg(test)]
type ShellSeam = std::sync::Arc<dyn Fn(&str, &Path) -> ShellRun + Send + Sync>;

#[cfg(test)]
thread_local! {
    /// Replaces every proof command while a test has it installed.
    static SHELL_SEAM: std::cell::RefCell<Option<ShellSeam>> =
        const { std::cell::RefCell::new(None) };
}

// Test seam: the fake machine a proof's heal talks to, so a unit test heals
// without running cargo, scanning processes or sleeping.
#[cfg(test)]
thread_local! {
    /// Replaces the real heal host while a test has it installed.
    static HEAL_SEAM: std::cell::RefCell<Option<Arc<dyn HealHost>>> =
        const { std::cell::RefCell::new(None) };
}

/// Kill the child in `slot` and wait for it to exit; `true` when there is no
/// child or it was reaped.
///
/// Best effort by necessity: [`Drop`] cannot wait forever, so after about
/// 5 s a child that will not die is reported on stderr and given up on
/// (`false`), and the caller restores anyway. A failed kill or a failed
/// poll is reported and never counted as an exit. It blocks: async callers
/// run it through `spawn_blocking`.
fn reap_slot(slot: &std::sync::Mutex<Option<tokio::process::Child>>) -> bool {
    let child = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(mut child) = child else {
        return true;
    };
    if let Err(error) = child.start_kill() {
        eprintln!("Mnemo2: could not kill the proof's git child: {error}");
    }
    for _ in 0..500 {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(error) => {
                eprintln!("Mnemo2: could not poll the proof's git child: {error}");
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("Mnemo2: the proof's git child could not be reaped; restoring anyway");
    false
}

/// Puts the checkout back when the proof future is dropped before its own
/// restore ran.
///
/// The reverse-apply is followed by an await of up to [`REGRESSION_LIMIT`];
/// if the task is aborted there (Mnemo2 closing, a cancelled turn), an armed
/// guard's [`Drop`] restores the checkout synchronously, so a dropped proof
/// never leaves a worker checkout reverse-applied. Disarmed once the caller
/// restored and verified the checkout itself.
///
/// The guard runs git itself ([`Self::run_git`], [`restore_now`]) instead of
/// through the git seam (plan 347f4f78, design 1.4): it must own each git
/// child to kill and reap it on drop, and its drop-path restore must run
/// synchronously, neither of which an async `Git` call can give.
struct RestoreGuard<'a> {
    /// The checkout the proof owns.
    checkout: &'a Path,
    /// The commit the checkout must end up on.
    tip: &'a str,
    /// Whether a restore is still owed.
    armed: bool,
    /// The git child the proof is awaiting right now, if any. [`Drop`] kills
    /// and reaps it BEFORE restoring, so an orphaned child cannot change the
    /// checkout after the restore.
    inflight: std::sync::Arc<std::sync::Mutex<Option<tokio::process::Child>>>,
}

type Pipe = Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>>;

/// Drain one child pipe on its own task, so a full pipe cannot stall the child.
fn drain(pipe: Pipe) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut pipe, &mut bytes).await;
        }
        bytes
    })
}

impl<'a> RestoreGuard<'a> {
    /// A disarmed guard over `checkout` at `tip`.
    fn new(checkout: &'a Path, tip: &'a str) -> Self {
        Self {
            checkout,
            tip,
            armed: false,
            inflight: Default::default(),
        }
    }

    /// Run `git <args>` in the checkout like [`phase3::git`], but with the child
    /// registered where [`Drop`] can reach it (and `kill_on_drop` as a second
    /// net). Never blocks the runtime: the child is polled with short sleeps.
    async fn run_git(&self, args: &[&str]) -> Result<std::process::Output, String> {
        #[cfg(test)]
        let seam = APPLY_SEAM
            .with(|seam| seam.borrow().clone())
            .filter(|(target, _, _)| args.first() == Some(&target.as_str()));
        #[cfg(not(test))]
        let seam: Option<((), String, Vec<String>)> = None;
        let mut command = match seam {
            Some((_, program, prefix)) => {
                let mut command = tokio::process::Command::new(program);
                command.args(prefix).arg("git");
                command
            }
            None => tokio::process::Command::new("git"),
        };
        command
            .args(args)
            .current_dir(self.checkout)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let fail = |error: std::io::Error| {
            format!("could not run git in {}: {error}", self.checkout.display())
        };
        let mut child = command.spawn().map_err(fail)?;
        let stdout = drain(child.stdout.take().map(|p| Box::new(p) as _));
        let stderr = drain(child.stderr.take().map(|p| Box::new(p) as _));
        *self.inflight.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        let status = loop {
            let polled = {
                let mut slot = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
                match slot.as_mut().map(|child| child.try_wait()) {
                    Some(Ok(Some(status))) => {
                        slot.take();
                        Ok(status)
                    }
                    Some(Ok(None)) => Err(None),
                    Some(Err(error)) => Err(Some(error)),
                    None => Err(Some(std::io::Error::other("git child vanished"))),
                }
            };
            match polled {
                Ok(status) => break status,
                Err(Some(error)) => {
                    // A child we cannot poll is killed and reaped, not left
                    // running behind the error. The wait blocks, so it runs
                    // off the async runtime.
                    let slot = self.inflight.clone();
                    let _ = tokio::task::spawn_blocking(move || reap_slot(&slot)).await;
                    return Err(fail(error));
                }
                Err(None) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        };
        Ok(std::process::Output {
            status,
            stdout: stdout.await.unwrap_or_default(),
            stderr: stderr.await.unwrap_or_default(),
        })
    }

    /// Kill the in-flight child and wait for it to exit (see [`reap_slot`]).
    fn reap_inflight(&self) -> bool {
        reap_slot(&self.inflight)
    }

    /// [`restore_checkout`] through [`Self::run_git`]: every child is
    /// registered, so a proof dropped mid-restore kills and reaps it before
    /// the guard's own restore.
    async fn restore(&self) -> Result<(), String> {
        let reset_args = ["reset", "--hard", self.tip];
        let clean_args = ["clean", "-ffd"];
        for args in [&reset_args[..], &clean_args[..]] {
            let output = self.run_git(args).await?;
            if !output.status.success() {
                return Err(git_error(args, &output));
            }
        }
        let head_args = ["rev-parse", "HEAD"];
        let head = self.run_git(&head_args).await?;
        if !head.status.success() {
            return Err(git_error(&head_args, &head));
        }
        let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
        if head != self.tip {
            return Err(format!(
                "the checkout is at {head} after the restore, not at {}",
                self.tip
            ));
        }
        let status_args = ["status", "--porcelain", "-uall"];
        let status = self.run_git(&status_args).await?;
        if !status.status.success() {
            return Err(git_error(&status_args, &status));
        }
        let status = String::from_utf8_lossy(&status.stdout).trim().to_string();
        if !status.is_empty() {
            return Err(format!(
                "the checkout is still dirty after the restore: {}",
                tail(&status, 400)
            ));
        }
        Ok(())
    }

    /// Take ownership: from here a restore is owed until [`Self::disarm`].
    fn arm(&mut self) {
        self.armed = true;
    }

    /// The caller restored and verified the checkout itself.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RestoreGuard<'_> {
    fn drop(&mut self) {
        // A child still running would apply after the restore below.
        let _ = self.reap_inflight();
        if !self.armed {
            return;
        }
        // Drop cannot await: restore synchronously, best effort, and leave a
        // trace rather than failing silently.
        if let Err(error) = restore_now(self.checkout, self.tip) {
            eprintln!(
                "Mnemo2: the cancelled proof could not restore {}: {error}",
                self.checkout.display()
            );
        }
    }
}

/// How one run of the regression command proves that the test itself ran.
enum RanProof {
    /// The output contains this text (cargo prints `test <name> ... ok`).
    Text(String),
    /// A vitest run: its summary must count at least one executed test.
    VitestSummary,
    /// A `node --test` run of `title`: its summary must count at least one
    /// executed test, and it must name the title as a test it ran. When no test
    /// matches the pattern node reports the whole file as one passing test
    /// instead, which proves nothing about the title.
    NodeSummary {
        /// The raw title the run filtered for.
        title: String,
    },
}

impl RanProof {
    /// Whether `output` proves the regression test executed.
    fn proved(&self, output: &str) -> bool {
        match self {
            RanProof::Text(text) => output.contains(text),
            RanProof::VitestSummary => vitest_executed_tests(output).is_some_and(|count| count > 0),
            RanProof::NodeSummary { title } => {
                node_test_executed_tests(output).is_some_and(|count| count > 0)
                    && node_printed_test(output, title)
            }
        }
    }
}

/// One resolved regression run: the command, the folder it runs in, and how its
/// output proves the test executed.
struct RegressionRun {
    /// The command with `{file}` and `{name}` filled in.
    command: String,
    /// The folder the command runs in: the checkout root for cargo and
    /// `node --test`, the test file's package folder for vitest.
    cwd: PathBuf,
    /// What proves the test itself ran.
    ran: RanProof,
}

/// The runner [`regression_run`] chose for the plan's regression test.
enum RegressionChoice {
    /// A run that can be executed.
    Run(RegressionRun),
    /// The proof cannot be run here; the reason names what is missing.
    Inconclusive(String),
}

/// Choose how the plan's regression test runs in `checkout`.
///
/// A Rust test of the name wins when both exist: a name that is a Rust
/// identifier is looked up as a test in the checkout's `.rs` files before a
/// JavaScript title of the same name is used. Otherwise a title of an
/// `it(...)`/`test(...)` call in a `*.test.ts`/`*.test.tsx`/`*.test.js` file
/// runs with vitest from the nearest folder holding a `package.json` (the file
/// is passed relative to that folder), and a title in a
/// `*.test.mjs`/`*.test.cjs`/`*.test.js` file that imports `node:test` runs
/// with `node --test` from the checkout root — unless the file's package
/// declares vitest, which keeps the file on the vitest rule. A title in two
/// test files cannot be proven: the reason names both. Without a title the
/// configured cargo command runs in the checkout root; with neither, the proof
/// is inconclusive.
///
/// The built-in vitest and `node --test` commands get the title as a
/// regex-escaped, end-anchored filter; a configured `[regression_js]` command
/// gets `{name}` as the raw title (shell-quoted, but neither escaped nor
/// anchored), so the project writes its own filter.
fn regression_run(
    cargo: Option<&RegressionCfg>,
    js: Option<&RegressionCfg>,
    test: &str,
    checkout: &Path,
) -> RegressionChoice {
    let files = js_test_files(checkout, test);
    if files.is_empty() {
        return match cargo {
            Some(cfg) => RegressionChoice::Run(cargo_run(cfg, checkout, test)),
            None => RegressionChoice::Inconclusive(format!(
                "{test} is not a JavaScript test title and no [regression] command is \
                 configured: add a [regression] table to .coding/checks.toml"
            )),
        };
    }
    // A Rust test of that name wins if both exist.
    if has_rust_test(checkout, test) {
        return match cargo {
            Some(cfg) => RegressionChoice::Run(cargo_run(cfg, checkout, test)),
            None => RegressionChoice::Inconclusive(format!(
                "{test} is a Rust test, but no [regression] command is configured: \
                 add a [regression] table to .coding/checks.toml"
            )),
        };
    }
    let [file] = files.as_slice() else {
        return RegressionChoice::Inconclusive(format!(
            "the test title {test:?} lives in {} test files ({}); make it unique so the proof \
             knows which one to run",
            files.len(),
            files
                .iter()
                .map(|file| file.file.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    if file.runner == JsRunner::NodeTest {
        return RegressionChoice::Run(node_run(test, checkout, &file.file));
    }
    let Some((cwd, relative)) = package_folder(checkout, &file.file) else {
        return RegressionChoice::Inconclusive(format!(
            "no package.json above {}, so its vitest package cannot be found",
            file.file
        ));
    };
    RegressionChoice::Run(match js {
        Some(cfg) => RegressionRun {
            command: cfg
                .command
                .replace("{file}", &relative)
                .replace("{name}", &shell_quote(test)),
            cwd,
            ran: RanProof::Text(cfg.ran.replace("{name}", test)),
        },
        None => RegressionRun {
            command: JS_REGRESSION_COMMAND
                .replace("{file}", &relative)
                .replace("{name}", &shell_quote(&test_title_pattern(test))),
            cwd,
            ran: RanProof::VitestSummary,
        },
    })
}

/// The built-in `node --test` run of one title: from the checkout root, the
/// file relative to it, filtered by the title as an escaped, end-anchored
/// `--test-name-pattern`.
fn node_run(test: &str, checkout: &Path, file: &str) -> RegressionRun {
    RegressionRun {
        command: NODE_TEST_COMMAND
            .replace("{file}", file)
            .replace("{name}", &shell_quote(&test_title_pattern(test))),
        cwd: checkout.to_path_buf(),
        ran: RanProof::NodeSummary {
            title: test.to_string(),
        },
    }
}

/// The configured cargo run: the command in the checkout root, proven by the
/// `[regression]` `ran` text.
fn cargo_run(cfg: &RegressionCfg, checkout: &Path, test: &str) -> RegressionRun {
    RegressionRun {
        command: cfg.command.replace("{name}", test),
        cwd: checkout.to_path_buf(),
        ran: RanProof::Text(cfg.ran.replace("{name}", test)),
    }
}

/// Quote one word for the platform shell [`shell_command`] runs: a PowerShell
/// single-quoted string (an embedded quote is doubled) on Windows, an `sh`
/// single-quoted string (an embedded quote is `'\''`) elsewhere.
fn shell_quote(word: &str) -> String {
    if cfg!(windows) {
        format!("'{}'", word.replace('\'', "''"))
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// The regex filter of a test title for vitest's `-t` and node's
/// `--test-name-pattern`: every regular-expression metacharacter escaped, and
/// the pattern anchored at the end. Both runners match the filter as a regular
/// expression against the full test name (`describe` text included), so a
/// title holding `(`, `[`, `.` or `$` must not be read as a pattern, and the
/// trailing `$` pins the match to the title's end.
fn test_title_pattern(title: &str) -> String {
    let mut pattern = String::with_capacity(title.len() + 1);
    for character in title.chars() {
        if matches!(
            character,
            '\\' | '(' | ')' | '[' | ']' | '{' | '}' | '.' | '+' | '?' | '*' | '|' | '^' | '$'
        ) {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern.push('$');
    pattern
}

/// How many tests a vitest run executed: the `passed` and `failed` counts of
/// its final `Tests  1 failed | 2 passed | 3 skipped (6)` summary line. `None`
/// when the output holds no summary line.
fn vitest_executed_tests(output: &str) -> Option<usize> {
    output.lines().rev().find_map(|line| {
        let rest = line.trim().strip_prefix("Tests")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let rest = rest.trim();
        let before_total = rest.strip_suffix(')')?.rsplit_once('(')?.0;
        let mut executed = 0;
        for part in before_total.split('|') {
            let (count, label) = part.trim().split_once(char::is_whitespace)?;
            let count = count.parse::<usize>().ok()?;
            match label.trim() {
                "passed" | "failed" => executed += count,
                "skipped" | "todo" => {}
                _ => return None,
            }
        }
        Some(executed)
    })
}

/// How many tests a `node --test` run executed: the `pass` and `fail` counts of
/// its final summary (`tests 1`, `pass 1`, `fail 0`, or the older TAP
/// `# tests 1` shape). `None` when the output holds no complete summary. A
/// title that only matched a skipped test counts as zero executed tests.
fn node_test_executed_tests(output: &str) -> Option<usize> {
    let mut summarized = false;
    let mut passed = None;
    let mut failed = None;
    for line in output.lines() {
        let Some((label, count)) = node_summary_line(line) else {
            continue;
        };
        match label {
            "tests" => summarized = true,
            "pass" => passed = Some(count),
            "fail" => failed = Some(count),
            _ => {}
        }
    }
    if !summarized {
        return None;
    }
    Some(passed? + failed?)
}

/// The label and count of one `node --test` summary line, whatever marker
/// character the reporter put in front (the spec reporter's information-source
/// marker U+2139, or TAP's `#`). `None` for a line that is not one of the
/// summary's counted labels.
fn node_summary_line(line: &str) -> Option<(&str, usize)> {
    let rest = line.trim_start_matches(|character: char| !character.is_ascii_alphabetic());
    let (label, count) = rest.split_once(char::is_whitespace)?;
    if !matches!(
        label,
        "tests" | "suites" | "pass" | "fail" | "cancelled" | "skipped" | "todo"
    ) {
        return None;
    }
    Some((label, count.trim().parse().ok()?))
}

/// Whether node's reporter printed `title` as a test it ran: a passed test is
/// printed with the U+2714 check mark before the title, a failed one with the
/// U+2716 cross, each followed by ` (<duration>)`. The file-level fallback for
/// a pattern that matched no test is printed under the file path instead, so
/// it never names the title.
fn node_printed_test(output: &str, title: &str) -> bool {
    output.contains(&format!("\u{2714} {title} ("))
        || output.contains(&format!("\u{2716} {title} ("))
}

/// One JavaScript test file holding the plan's title, and the runner that
/// title runs with.
struct JsTestFile {
    /// The path relative to the checkout, `/`-separated.
    file: String,
    /// The runner the title runs with.
    runner: JsRunner,
}

/// The runner a JavaScript test title runs with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JsRunner {
    /// A vitest title: `npx vitest run <file> -t <title>` (or the
    /// `[regression_js]` command) from the file's package folder.
    Vitest,
    /// A `node:test` title: `node --test --test-name-pattern=<title> <file>`
    /// from the checkout root.
    NodeTest,
}

/// Every JavaScript test file under `root` (repo-relative, `/`-separated,
/// sorted) whose `it(...)`/`test(...)` title is exactly `title`, with the
/// runner [`js_test_runner`] chose. `node_modules`, `target` and `.git` are
/// never entered.
fn js_test_files(root: &Path, title: &str) -> Vec<JsTestFile> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                let name = entry.file_name();
                if SCAN_SKIP.iter().any(|skip| name == *skip) {
                    continue;
                }
                stack.push(path);
            } else if kind.is_file() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let candidate = JS_TEST_SUFFIXES
                    .iter()
                    .chain(NODE_TEST_SUFFIXES.iter())
                    .any(|suffix| name.ends_with(suffix));
                if !candidate {
                    continue;
                }
                let Ok(source) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let rel = path.strip_prefix(root).unwrap_or(&path);
                let rel = rel.to_string_lossy().replace('\\', "/");
                let Some(runner) = js_test_runner(root, &rel, &source) else {
                    continue;
                };
                if has_js_title(&source, title) {
                    found.push(JsTestFile { file: rel, runner });
                }
            }
        }
    }
    found.sort_by(|a, b| a.file.cmp(&b.file));
    found
}

/// The runner a JavaScript test file's title runs with, when the proof knows
/// one.
///
/// A file importing `vitest` is a vitest file. Otherwise a `*.test.mjs` or
/// `*.test.cjs` file, or a `*.test.js` file whose package does not declare
/// vitest, is a `node:test` file when it imports `node:test`; a `*.test.js`
/// file inside a vitest package stays with the step-4 vitest rule, and so does
/// every `*.test.ts`/`*.test.tsx` file. A file neither rule claims — say a
/// `*.test.mjs` file with no `node:test` import — is no test title at all.
fn js_test_runner(checkout: &Path, rel: &str, source: &str) -> Option<JsRunner> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let node_file = NODE_TEST_SUFFIXES
        .iter()
        .any(|suffix| name.ends_with(suffix));
    let vitest_file = JS_TEST_SUFFIXES
        .iter()
        .any(|suffix| name.ends_with(suffix));
    if imports_module(source, "vitest") {
        return Some(JsRunner::Vitest);
    }
    if node_file && imports_module(source, "node:test") && !vitest_package(checkout, rel) {
        return Some(JsRunner::NodeTest);
    }
    vitest_file.then_some(JsRunner::Vitest)
}

/// Whether `source` imports or requires `module`: `import ... from "module"`,
/// a bare `import "module"`, `require("module")` or `import("module")`, with
/// either quote.
fn imports_module(source: &str, module: &str) -> bool {
    for quote in ['"', '\''] {
        let quoted = format!("{quote}{module}{quote}");
        let mut from = 0;
        while let Some(offset) = source[from..].find(&quoted) {
            let start = from + offset;
            from = start + quoted.len();
            let before = source[..start].trim_end();
            if before.ends_with("from")
                || before.ends_with("import")
                || before.ends_with("require(")
                || before.ends_with("import(")
            {
                return true;
            }
        }
    }
    false
}

/// Whether `source` holds an `it(...)`/`test(...)` call whose first string
/// argument is exactly `title`. The literal may use single quotes, double
/// quotes or backticks, with backslash escapes; `it.skip(...)` and
/// `test.each(...)` are not such calls.
fn has_js_title(source: &str, title: &str) -> bool {
    for call in ["it", "test"] {
        let mut from = 0;
        while let Some(offset) = source[from..].find(call) {
            let start = from + offset;
            from = start + call.len();
            let bare = source[..start]
                .chars()
                .next_back()
                .is_none_or(|previous| !is_js_ident_char(previous));
            if !bare {
                continue;
            }
            let after = source[from..].trim_start();
            let Some(after) = after.strip_prefix('(') else {
                continue;
            };
            let argument = after.trim_start();
            let Some(quote) = argument
                .chars()
                .next()
                .filter(|quote| matches!(quote, '\'' | '"' | '`'))
            else {
                continue;
            };
            let Some(literal) = js_string_literal(&argument[1..], quote) else {
                continue;
            };
            if literal == title {
                return true;
            }
        }
    }
    false
}

/// Whether a character can continue a JavaScript identifier.
fn is_js_ident_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_' || character == '$'
}

/// The text of the JavaScript string literal that starts at `rest` and closes
/// with `quote`, with backslash escapes resolved.
fn js_string_literal(rest: &str, quote: char) -> Option<String> {
    let mut value = String::new();
    let mut escaped = false;
    for character in rest.chars() {
        if escaped {
            value.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == quote {
            return Some(value);
        } else {
            value.push(character);
        }
    }
    None
}

/// Whether `name` is a Rust function name, so looking it up as a Rust test is
/// worth a scan: a name with a space or punctuation is never one.
fn is_rust_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    matches!(characters.next(), Some(character) if character.is_ascii_alphabetic() || character == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// Whether a Rust test named exactly `name` lives under `root`: a `fn`
/// definition whose preceding attribute line is a test attribute (`#[test]`,
/// `#[tokio::test]`, ...). The scan enters no `node_modules`, `target` or
/// `.git`, and a name that is not a Rust identifier skips it.
fn has_rust_test(root: &Path, name: &str) -> bool {
    if !is_rust_identifier(name) {
        return false;
    }
    let definition = format!("fn {name}(");
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                let name = entry.file_name();
                if SCAN_SKIP.iter().any(|skip| name == *skip) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            let lines: Vec<&str> = source.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                let trimmed = line.trim_start();
                let is_definition = trimmed.starts_with(&definition)
                    || trimmed.contains(&format!(" {definition}"));
                if !is_definition {
                    continue;
                }
                let mut above = index;
                while above > 0 {
                    above -= 1;
                    let previous = lines[above].trim();
                    if previous.is_empty() || previous.starts_with("//") {
                        continue;
                    }
                    if previous.starts_with('#') && previous.ends_with("test]") {
                        return true;
                    }
                    break;
                }
            }
        }
    }
    false
}

/// The nearest folder at or above a test file's own folder that holds a
/// `package.json`, with the file path relative to it (for the vitest command).
fn package_folder(checkout: &Path, file: &str) -> Option<(PathBuf, String)> {
    let mut folder = Path::new(file).parent()?.to_path_buf();
    loop {
        if checkout.join(&folder).join("package.json").is_file() {
            let relative = Path::new(file)
                .strip_prefix(&folder)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            return Some((checkout.join(&folder), relative));
        }
        if folder.as_os_str().is_empty() {
            return None;
        }
        folder = folder.parent()?.to_path_buf();
    }
}

/// Whether the nearest `package.json` above a test file declares vitest in its
/// dependencies, so the step-4 vitest rule claims the file's title.
fn vitest_package(checkout: &Path, file: &str) -> bool {
    let Some((folder, _)) = package_folder(checkout, file) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(folder.join("package.json")) else {
        return false;
    };
    let Ok(json) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .any(|table| {
            json.get(table)
                .and_then(Value::as_object)
                .is_some_and(|dependencies| dependencies.contains_key("vitest"))
        })
}

/// Prove the plan's regression test fails without the change's source hunks.
///
/// The runner comes from [`regression_run`]: a Rust test name runs the
/// configured `[regression]` command in the checkout root, a vitest test title
/// runs with vitest from its package folder (or the `[regression_js]`
/// command), a `node:test` title runs with `node --test` from the checkout
/// root, and a test no runner can run is inconclusive before anything
/// executes.
///
/// The test must pass at `tip` and then fail with the change's source hunks
/// reversed — but a failing run is red only when its output shows the test
/// itself ran. A run that fails without running it, because the build broke on
/// code the removed hunks added or the test was no longer found, is
/// [`RedOutcome::Inconclusive`]: a failure that skipped the test proves nothing
/// about the fix.
///
/// The checkout must sit at `tip` with a clean status when the proof starts;
/// anything else is [`RedOutcome::Inconclusive`] and the checkout is untouched.
/// From the reverse-apply on, every path restores the checkout and verifies it
/// — the normal paths through [`RestoreGuard::restore`], a dropped future through
/// the armed [`RestoreGuard`] — and a restore that cannot be verified is an
/// `Err` the caller must surface.
#[expect(clippy::too_many_arguments, reason = "the git seam joins the proof inputs; a request struct would only rename them")]
pub async fn prove_regression(
    git: &dyn Git,
    checkout: PathBuf,
    base: String,
    tip: String,
    cargo: Option<RegressionCfg>,
    js: Option<RegressionCfg>,
    test: String,
    slots: Option<&HeavySlots>,
) -> Result<RedOutcome, String> {
    // 1. Preconditions: the proof owns the checkout only while it is exactly at
    //    the tip; anything else is left untouched.
    let head = git.head(&checkout).await?;
    if head != tip {
        return Ok(RedOutcome::Inconclusive {
            reason: format!("the checkout is at {head}, not at the tip {tip}"),
        });
    }
    let status = phase3::status_text(&git.status(&checkout, Untracked::All).await?);
    if !status.is_empty() {
        return Ok(RedOutcome::Inconclusive {
            reason: format!(
                "the checkout has uncommitted changes: {}",
                tail(&status, OUTPUT_TAIL)
            ),
        });
    }
    let run = {
        let checkout = checkout.clone();
        let test = test.clone();
        tokio::task::spawn_blocking(move || {
            regression_run(cargo.as_ref(), js.as_ref(), &test, &checkout)
        })
        .await
        .map_err(|error| format!("the regression runner selection failed: {error}"))?
    };
    let run = match run {
        RegressionChoice::Run(run) => run,
        RegressionChoice::Inconclusive(reason) => return Ok(RedOutcome::Inconclusive { reason }),
    };
    // What each run's heal did (plan ebcbdbef), said on the outcome's first
    // lines. The setting is the checkout's own `[heal] incremental_cache`.
    let heal = load_heal_setting(&checkout);
    let mut notes: Vec<String> = Vec::new();

    // 2. The test must pass at the tip, or there is nothing to prove.
    let (tip_run, note) = run_proof_command(&run, slots, heal).await?;
    notes.extend(note);
    match tip_run {
        ShellRun::TimedOut => {
            return Ok(with_heal_notes(
                RedOutcome::Inconclusive {
                    reason: "the regression test did not finish within 20 minutes at the tip"
                        .to_string(),
                },
                &notes,
            ));
        }
        ShellRun::Finished { success, output } => {
            if !success || !run.ran.proved(&output) {
                return Ok(with_heal_notes(
                    RedOutcome::Inconclusive {
                        reason: format!(
                            "the regression test does not pass at the tip, or was not found: {}",
                            tail(&output, OUTPUT_TAIL)
                        ),
                    },
                    &notes,
                ));
            }
        }
    }

    // 3. Reverse only the change's source hunks. Nothing is written into the
    //    checkout before the apply, so an early return here stays clean.
    let merge_base = phase3::merge_base_value(git, &checkout, &base, &tip).await?;
    let diff_args = ["diff", "--no-color", "--no-ext-diff", "-U0", &merge_base, &tip];
    let diff_output = git.run(&checkout, &diff_args).await?;
    if !diff_output.status.success() {
        return Err(git_error(&diff_args, &diff_output));
    }
    let diff = String::from_utf8_lossy(&diff_output.stdout).into_owned();
    let tip_root = checkout.clone();
    let patch = tokio::task::spawn_blocking(move || {
        source_hunks_patch(&diff, &move |rel: &str| {
            std::fs::read_to_string(tip_root.join(rel)).ok()
        })
    })
    .await
    .map_err(|error| format!("the source-hunk split failed: {error}"))?;
    if patch.trim().is_empty() {
        return Ok(with_heal_notes(
            RedOutcome::Inconclusive {
                reason: "the change has no source hunks".to_string(),
            },
            &notes,
        ));
    }
    let patch_dir = tempfile::tempdir()
        .map_err(|error| format!("could not create the source patch file: {error}"))?;
    let patch_file = patch_dir.path().join("source.patch");
    let write_file = patch_file.clone();
    tokio::task::spawn_blocking(move || std::fs::write(&write_file, patch.as_bytes()))
        .await
        .map_err(|error| format!("could not write {}: {error}", patch_file.display()))?
        .map_err(|error| format!("could not write {}: {error}", patch_file.display()))?;
    let patch_arg = patch_file.to_string_lossy().into_owned();
    let apply_args = [
        "apply",
        "-R",
        "--unidiff-zero",
        "--whitespace=nowarn",
        &patch_arg,
    ];
    // From here the checkout may be modified. The guard owes a restore until
    // the verified one below disarms it, so a proof cancelled mid-run (its
    // future dropped) still puts the checkout back.
    let mut guard = RestoreGuard::new(&checkout, &tip);
    guard.arm();
    let applied = match guard.run_git(&apply_args).await {
        Ok(applied) => applied,
        Err(error) => {
            // An apply that could not even run is not an error of the proof:
            // the caller gets an outcome, restored like every other path.
            let reason = format!("the source patch could not be reverse-applied: {error}");
            return match guard.restore().await {
                Ok(()) => {
                    guard.disarm();
                    Ok(with_heal_notes(RedOutcome::Inconclusive { reason }, &notes))
                }
                Err(error) => Err(format!("checkout could not be restored: {error}")),
            };
        }
    };
    let outcome: Result<RedOutcome, String> = if applied.status.success() {
        // 4. The test must now fail, and the output must show it ran: a bare
        //    non-zero exit can be a build that breaks on the removed hunks —
        //    the test never ran, so it proves nothing. A passing run is the
        //    finding; a run that does not report the test proves nothing
        //    either way.
        match run_proof_command(&run, slots, heal).await {
            Err(error) => Err(error),
            Ok((ShellRun::TimedOut, note)) => {
                notes.extend(note);
                Ok(RedOutcome::Inconclusive {
                    reason: "the regression test did not finish within 20 minutes without the fix"
                        .to_string(),
                })
            }
            Ok((ShellRun::Finished { success, output }, note)) => {
                notes.extend(note);
                Ok(match (success, run.ran.proved(&output)) {
                    (false, true) => RedOutcome::Red {
                        output: tail(&output, OUTPUT_TAIL),
                    },
                    (false, false) => RedOutcome::Inconclusive {
                        reason: format!(
                            "the regression test did not run without the change's source hunks, so its \
                             failure proves nothing: the run probably did not build — often because the \
                             test calls code the change adds — or the test was not found: {}",
                            tail(&output, OUTPUT_TAIL)
                        ),
                    },
                    (true, true) => RedOutcome::NotRed {
                        output: tail(&output, OUTPUT_TAIL),
                    },
                    (true, false) => RedOutcome::Inconclusive {
                        reason: "the test did not run without the change (it may live in a file the change adds)"
                            .to_string(),
                    },
                })
            }
        }
    } else {
        Ok(RedOutcome::Inconclusive {
            reason: format!(
                "the source patch could not be reverse-applied: {}",
                tail(&String::from_utf8_lossy(&applied.stderr), OUTPUT_TAIL)
            ),
        })
    };

    // 5. RESTORE ALWAYS, and only then report: a checkout that cannot be
    //    verified is an error the caller has to surface, not an outcome.
    match guard.restore().await {
        Ok(()) => {
            guard.disarm();
            outcome.map(|outcome| with_heal_notes(outcome, &notes))
        }
        Err(error) => Err(format!("checkout could not be restored: {error}")),
    }
}

/// One mutant no test caught.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Mutant {
    /// Repository-relative path, or empty when the line did not parse.
    pub file: String,
    /// One-based line, or zero when the line did not parse.
    pub line: u32,
    /// The mutation description (or the whole line when it did not parse).
    pub text: String,
}

/// Parse a cargo-mutants `missed.txt`: `path:line:col: description`, one per
/// line. A line that does not parse is kept whole so the finding still names
/// the code it is about.
fn parse_missed(text: &str) -> Vec<Mutant> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(parse_mutant_line)
        .collect()
}

/// Parse one missed-mutant line.
fn parse_mutant_line(line: &str) -> Mutant {
    let malformed = || Mutant {
        file: String::new(),
        line: 0,
        text: line.to_string(),
    };
    let Some((file, rest)) = line.split_once(':') else {
        return malformed();
    };
    let Some((number, rest)) = rest.split_once(':') else {
        return malformed();
    };
    let Some((_column, text)) = rest.split_once(':') else {
        return malformed();
    };
    let Ok(number) = number.trim().parse::<u32>() else {
        return malformed();
    };
    if file.trim().is_empty() {
        return malformed();
    }
    Mutant {
        file: file.trim().to_string(),
        line: number,
        text: text.trim().to_string(),
    }
}

/// Empty `dir`, creating it, so a run never reads a previous run's output.
fn clear_dir(dir: &Path) -> Result<(), String> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)
            .map_err(|error| format!("could not clear the old run in {}: {error}", dir.display()))?;
    }
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))
}

/// A worker id as a single safe path component.
fn safe_component(worker_id: &str) -> String {
    worker_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// Refuse a checkout that is not exactly `tip` and clean; `what` names the run
/// in the error.
async fn require_clean_tip(
    git: &dyn Git,
    checkout: &Path,
    tip: &str,
    what: &str,
) -> Result<(), String> {
    let head = git.head(checkout).await?;
    if head != tip {
        return Err(format!(
            "{what} needs the checkout at the tip {tip}, but it is at {head}"
        ));
    }
    let status = phase3::status_text(&git.status(checkout, Untracked::All).await?);
    if !status.is_empty() {
        return Err(format!(
            "{what} needs a clean checkout: {}",
            tail(&status, OUTPUT_TAIL)
        ));
    }
    Ok(())
}

/// Empty and create `out`, the folder one mutation run owns.
async fn prepare_run_folder(out: &Path) -> Result<(), String> {
    let prepare = out.to_path_buf();
    tokio::task::spawn_blocking(move || clear_dir(&prepare))
        .await
        .map_err(|error| format!("the run folder could not be prepared: {error}"))?
}

/// Write `git diff --no-color <base> <tip>` to `<out>/change.diff` and return
/// that path.
async fn write_change_diff(
    git: &dyn Git,
    checkout: &Path,
    base: &str,
    tip: &str,
    out: &Path,
) -> Result<PathBuf, String> {
    let diff_args = ["diff", "--no-color", base, tip];
    let diff_output = git.run(checkout, &diff_args).await?;
    if !diff_output.status.success() {
        return Err(git_error(&diff_args, &diff_output));
    }
    let diff_file = out.join("change.diff");
    let write_file = diff_file.clone();
    let diff_bytes = diff_output.stdout;
    tokio::task::spawn_blocking(move || std::fs::write(&write_file, &diff_bytes))
        .await
        .map_err(|error| format!("could not write {}: {error}", diff_file.display()))?
        .map_err(|error| format!("could not write {}: {error}", diff_file.display()))?;
    Ok(diff_file)
}

/// Whether the tool's `output` says its diff held nothing it could mutate, so
/// no missed-mutant file was written and the run is clean.
fn reports_no_mutants(output: &str) -> bool {
    NO_MUTANTS_MARKERS
        .iter()
        .any(|marker| output.contains(marker))
}

/// Run the project's mutation tool over the change's diff and return the
/// mutants no test caught.
///
/// The tool works in the checkout, but on its own copy of the tree: the
/// checkout must be exactly clean at `tip` when the run is over, or the run is
/// an error. A finished run that wrote no missed-mutant file because its diff
/// had nothing to mutate (see [`NO_MUTANTS_MARKERS`]) caught nothing, so it is
/// clean with no mutants.
#[expect(clippy::too_many_arguments, reason = "the git seam joins the mutation inputs; a request struct would only rename them")]
pub async fn run_mutation(
    git: &dyn Git,
    main_root: PathBuf,
    checkout: PathBuf,
    base: String,
    tip: String,
    cfg: MutationCfg,
    worker_id: String,
    slots: Option<&HeavySlots>,
) -> Result<Vec<Mutant>, String> {
    // 1. The run lasts hours: refuse a checkout that is not exactly the tip, so
    //    a stale or dirty tree is never mutated.
    require_clean_tip(git, &checkout, &tip, "the mutation run").await?;

    // 2. The diff the tool is limited to, in a folder this run owns.
    let out = main_root
        .join(".coding")
        .join("tmp")
        .join("mutation")
        .join(safe_component(&worker_id));
    prepare_run_folder(&out).await?;
    let merge_base = phase3::merge_base_value(git, &checkout, &base, &tip).await?;
    let diff_file = write_change_diff(git, &checkout, &merge_base, &tip, &out).await?;

    // 3. Run the tool in the checkout: it copies the tree by default, so the
    //    checkout itself is never mutated.
    let out_text = out.to_string_lossy().into_owned();
    let script = cfg
        .command
        .replace("{diff}", &diff_file.to_string_lossy())
        .replace("{out}", &out_text);
    let missed_file = cfg.missed.replace("{out}", &out_text);
    let run = run_shell(&script, &checkout, MUTATION_LIMIT, slots, false).await?;
    let output_tail = match &run {
        ShellRun::Finished { output, .. } => tail(output, OUTPUT_TAIL),
        ShellRun::TimedOut => "the run was killed after 3 hours".to_string(),
    };

    // 4. Read the missed mutants.
    let missed = match &run {
        ShellRun::Finished { output, .. } => {
            let read_file = missed_file.clone();
            let read = tokio::task::spawn_blocking(move || std::fs::read_to_string(&read_file))
                .await
                .map_err(|error| format!("the missed-mutant file could not be read: {error}"))?;
            match read {
                Ok(text) => text,
                // Nothing to mutate, so nothing was written down: a clean run.
                Err(_) if reports_no_mutants(output) => String::new(),
                Err(error) => {
                    return Err(format!(
                        "the mutation run wrote no missed-mutant file at {missed_file}: {error}\n{output_tail}"
                    ))
                }
            }
        }
        ShellRun::TimedOut => {
            return Err(format!(
                "the mutation run did not finish within 3 hours\n{output_tail}"
            ));
        }
    };

    // 5. The checkout must be exactly where it was: the tool copies the tree,
    //    so anything else means the run reached outside its copy.
    let head = git.head(&checkout).await?;
    let status = phase3::status_text(&git.status(&checkout, Untracked::All).await?);
    if head != tip || !status.is_empty() {
        return Err(format!(
            "the mutation run changed the checkout: HEAD {head} instead of {tip}{}\n{output_tail}",
            if status.is_empty() {
                String::new()
            } else {
                format!(", status: {}", tail(&status, OUTPUT_TAIL))
            }
        ));
    }
    Ok(parse_missed(&missed))
}

/// The source roots whose files map to a Rust module path: the app crate
/// (`mnemo-app`) and the `mnemo` crate. A file under any other root (another
/// crate's `src/`, `tests/`) has no module path in either, so it selects no
/// test.
const MODULE_ROOTS: [&str; 2] = ["src-tauri/src/", "src/"];

/// The test selection a change gets: the module paths of its changed non-test
/// Rust files, so a mutation sweep runs only the tests nearest the change.
///
/// `changed` are repository-relative paths with `/` separators. A non-`.rs`
/// file and a path [`is_test_path`] accepts select nothing. Every other file
/// under a module root (`src/`, `src-tauri/src/`) becomes its module path: the
/// root and `.rs` are dropped, a trailing `/mod` becomes its parent, `/` becomes
/// `::`. A file under any other root selects nothing.
///
/// The result is the distinct module paths, sorted and joined with one space,
/// so a cargo test filter list can take it as is. It is empty (which a sweep
/// command reads as the crate's full tests) when the change touches a crate
/// root (`lib.rs`, `main.rs`) or a path with no module path, and when it
/// selects nothing at all. A path with a component that is not a plain Rust
/// identifier (a `#[path]` module, a stray character) also falls back to the
/// full tests, so nothing a file name carries ever reaches the sweep's shell.
pub fn mutation_test_selection(changed: &[String]) -> String {
    let mut modules = std::collections::BTreeSet::new();
    for path in changed {
        if !path.ends_with(".rs") || is_test_path(path) {
            continue;
        }
        let Some(inside) = MODULE_ROOTS.iter().find_map(|root| path.strip_prefix(root)) else {
            continue;
        };
        let stem = inside.strip_suffix(".rs").unwrap_or(inside);
        if stem == "lib" || stem == "main" {
            return String::new();
        }
        // `foo/mod.rs` is module `foo`; a bare `mod.rs` is the root itself.
        let module = stem.strip_suffix("/mod").unwrap_or(stem);
        let module = if module == "mod" { "" } else { module };
        let segments: Vec<&str> = module.split('/').collect();
        let plain = |segment: &&str| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
        };
        if !segments.iter().all(plain) {
            return String::new();
        }
        modules.insert(segments.join("::"));
    }
    modules.into_iter().collect::<Vec<_>>().join(" ")
}

/// How many surviving mutants a cut-short sweep's message lists.
const PARTIAL_LINES: usize = 20;

/// A budget as short text for a message: minutes from two minutes up.
fn describe_limit(limit: Duration) -> String {
    let seconds = limit.as_secs();
    if seconds >= 120 {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

/// Run the project's background mutation sweep over `base..tip` and return the
/// mutants no nearby test caught.
///
/// The sweep belongs to a merge: `base` is the merge's first parent and `tip`
/// the merge commit, used as given (no merge-base). `checkout` is the sweep's
/// own checkout, exactly clean at `tip` when the run starts; `cfg.sweep` runs
/// there, typically `cargo mutants --in-place`, so a run killed half way (the
/// time budget, or the caller dropping this future to yield to a check run)
/// can leave mutated files behind, and the caller prepares the checkout again
/// before its next sweep. `{tests}` is [`mutation_test_selection`] of the
/// changed files.
///
/// The caller holds the machine's heavy slot, so the command takes none. It
/// runs below normal CPU priority, and its whole process tree dies with this
/// future or with `limit`. A run that outlives `limit` returns an error that
/// starts with "mutation sweep stopped after" and lists the mutants found so
/// far; a finished run without its missed-mutant file is an error naming it,
/// unless the tool reported there was nothing to mutate (see
/// [`NO_MUTANTS_MARKERS`]), which is a clean sweep with no mutants.
#[expect(clippy::too_many_arguments, reason = "the git seam joins the sweep inputs; a request struct would only rename them")]
pub async fn run_mutation_sweep(
    git: &dyn Git,
    main_root: PathBuf,
    checkout: PathBuf,
    base: String,
    tip: String,
    cfg: MutationCfg,
    key: String,
    limit: Duration,
) -> Result<Vec<Mutant>, String> {
    let Some(sweep) = cfg.sweep.as_deref() else {
        return Err(
            "the mutation sweep is off: [mutation] in .coding/checks.toml has no `sweep` command"
                .to_string(),
        );
    };
    // 1. The sweep mutates the checkout in place: refuse one that is not
    //    exactly the tip, so a stale or dirty tree is never mutated.
    require_clean_tip(git, &checkout, &tip, "the mutation sweep").await?;

    // 2. The diff the tool is limited to and the tests nearest it, in a folder
    //    this sweep owns.
    let out = main_root
        .join(".coding")
        .join("tmp")
        .join("mutation-sweep")
        .join(safe_component(&key));
    prepare_run_folder(&out).await?;
    let diff_file = write_change_diff(git, &checkout, &base, &tip, &out).await?;
    let changed = git.diff_names(&checkout, &base, &tip).await?;
    let tests = mutation_test_selection(&changed);

    // 3. Run the command below normal priority, holding no slot of its own.
    let out_text = out.to_string_lossy().into_owned();
    let script = sweep
        .replace("{diff}", &diff_file.to_string_lossy())
        .replace("{out}", &out_text)
        .replace("{tests}", &tests);
    let missed_file = cfg.missed.replace("{out}", &out_text);
    let run = run_shell(&script, &checkout, limit, None, true).await?;

    // 4. Read the missed mutants. A sweep cut short still reports the ones the
    //    tool had written down.
    let read_missed = |file: String| async move {
        tokio::task::spawn_blocking(move || std::fs::read_to_string(&file))
            .await
            .map_err(|error| format!("the missed-mutant file could not be read: {error}"))
    };
    match run {
        ShellRun::Finished { output, .. } => {
            let read = read_missed(missed_file.clone()).await?;
            let missed = match read {
                Ok(text) => text,
                // Nothing to mutate, so nothing was written down: a clean run.
                Err(_) if reports_no_mutants(&output) => String::new(),
                Err(error) => {
                    return Err(format!(
                        "the mutation sweep wrote no missed-mutant file at {missed_file}: {error}\n{}",
                        tail(&output, OUTPUT_TAIL)
                    ))
                }
            };
            Ok(parse_missed(&missed))
        }
        ShellRun::TimedOut => {
            let mut message = format!(
                "mutation sweep stopped after {}: it was cut short",
                describe_limit(limit)
            );
            let so_far = read_missed(missed_file).await?.unwrap_or_default();
            let lines: Vec<&str> = so_far
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect();
            if !lines.is_empty() {
                message.push_str(&format!(
                    "; {} mutant(s) had survived by then:\n{}",
                    lines.len(),
                    lines
                        .iter()
                        .take(PARTIAL_LINES)
                        .copied()
                        .collect::<Vec<_>>()
                        .join("\n")
                ));
            }
            Err(message)
        }
    }
}

/// `proof.prove`: the hub asks a node to run the regression red check in one
/// of its checkouts.
#[derive(Debug, Deserialize, Serialize)]
pub struct ProveNodeRequest {
    /// The checkout name under the node's `checkouts/`.
    pub checkout: String,
    /// The base commit the change sits on.
    pub base: String,
    /// The commit being proved.
    pub tip: String,
    /// The `[regression]` command (the cargo runner), when one is configured.
    pub cfg: Option<RegressionCfg>,
    /// The `[regression_js]` command (the vitest runner), when one is configured.
    #[serde(default)]
    pub js: Option<RegressionCfg>,
    /// The plan's regression test.
    pub test: String,
}

/// `proof.mutate`: the hub asks a node to run the mutation check over a
/// change.
#[derive(Debug, Deserialize, Serialize)]
pub struct MutateNodeRequest {
    /// The checkout name under the node's `checkouts/`.
    pub checkout: String,
    /// The 12-hex project key: names the node's work folder for the run.
    pub project: String,
    /// The base commit the change sits on.
    pub base: String,
    /// The commit being proved.
    pub tip: String,
    /// How to run the project's mutation tool.
    pub cfg: MutationCfg,
    /// The worker the run belongs to.
    pub worker_id: String,
}

/// The node's proof surface: the two proof runs the hub asks for, executed in
/// the node's own checkout with the node's own heavy slots.
///
/// A node binary installs it through [`mnemo::remote::node::NodeConfig`]'s
/// `extension` field. A method this extension does not know is left to the
/// node runtime (`None`).
///
/// A proof interrupted on a node (Mnemo2 closing, the node process dying)
/// leaves that node checkout reverse-applied, with no hub-side marker to
/// repair it: the node's next `checkout.prepare` resets the checkout onto its
/// branch tip, which is the only state a later run accepts.
pub struct ProofNodeExtension;

#[async_trait]
impl NodeExtension for ProofNodeExtension {
    async fn request(
        &self,
        method: &str,
        params: Value,
        ctx: &NodeCallCtx,
    ) -> Option<Result<Value, RemoteError>> {
        match method {
            PROOF_PROVE => Some(prove_on_node(params, ctx).await),
            PROOF_MUTATE => Some(mutate_on_node(params, ctx).await),
            _ => None,
        }
    }
}

/// The node's heavy slots as its own config sees them; `None` when the config
/// cannot be read, so the proof runs unslotted rather than failing.
fn node_slots(ctx: &NodeCallCtx) -> Option<HeavySlots> {
    let config = mnemo::config::Config::load(&ctx.config_dir).ok()?;
    Some(HeavySlots::new(
        mnemo::machine_slots::default_dir(&ctx.config_dir),
        config.general.general.machine.heavy_commands,
    ))
}

/// The node's work root for one project's mutation runs. The project key is a
/// path component, never a path.
fn node_work_root(ctx: &NodeCallCtx, project: &str) -> Result<PathBuf, RemoteError> {
    let mut components = Path::new(project).components();
    let single = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none();
    if !single {
        return Err(RemoteError::bad_params(format!(
            "project {project:?} is not a single path component"
        )));
    }
    Ok(ctx.home.join("work").join(project))
}

/// Run the hub's `proof.prove` request and return its outcome.
async fn prove_on_node(params: Value, ctx: &NodeCallCtx) -> Result<Value, RemoteError> {
    let request: ProveNodeRequest = serde_json::from_value(params)
        .map_err(|error| RemoteError::bad_params(format!("proof.prove: {error}")))?;
    let checkout = checkout_path(&ctx.home, &request.checkout)?;
    // The node has no team runtime and no git handle of its own: it runs the
    // real git in its own checkout.
    let outcome = prove_regression(
        &CliGit,
        checkout,
        request.base,
        request.tip,
        request.cfg,
        request.js,
        request.test,
        node_slots(ctx).as_ref(),
    )
    .await
    .map_err(|error| RemoteError::new(mnemo::remote::CODE_INTERNAL, error))?;
    serde_json::to_value(outcome).map_err(|error| {
        RemoteError::new(
            mnemo::remote::CODE_INTERNAL,
            format!("proof.prove: {error}"),
        )
    })
}

/// Run the hub's `proof.mutate` request and return the mutants no test caught.
async fn mutate_on_node(params: Value, ctx: &NodeCallCtx) -> Result<Value, RemoteError> {
    let request: MutateNodeRequest = serde_json::from_value(params)
        .map_err(|error| RemoteError::bad_params(format!("proof.mutate: {error}")))?;
    let checkout = checkout_path(&ctx.home, &request.checkout)?;
    let main_root = node_work_root(ctx, &request.project)?;
    let create = main_root.clone();
    tokio::task::spawn_blocking(move || std::fs::create_dir_all(&create))
        .await
        .map_err(|error| {
            RemoteError::new(
                mnemo::remote::CODE_INTERNAL,
                format!("proof.mutate: could not create the work folder: {error}"),
            )
        })?
        .map_err(|error| {
            RemoteError::new(
                mnemo::remote::CODE_INTERNAL,
                format!(
                    "proof.mutate: could not create {}: {error}",
                    main_root.display()
                ),
            )
        })?;
    // The node runs the real git in its own checkout (see `prove_on_node`).
    let mutants = run_mutation(
        &CliGit,
        main_root,
        checkout,
        request.base,
        request.tip,
        request.cfg,
        request.worker_id,
        node_slots(ctx).as_ref(),
    )
    .await
    .map_err(|error| RemoteError::new(mnemo::remote::CODE_INTERNAL, error))?;
    serde_json::to_value(mutants).map_err(|error| {
        RemoteError::new(
            mnemo::remote::CODE_INTERNAL,
            format!("proof.mutate: {error}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run Git in `root`, returning its trimmed stdout.
    fn git_in(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .expect("git process");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A fresh scratch folder inside the build tree's `target/` — never
    /// `%TEMP%`: this module's new fixtures stay inside the dev tree.
    fn scratch_dir(name: &str) -> PathBuf {
        let target = std::env::current_exe()
            .expect("the test binary's path")
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .expect("the test binary runs from <target>/debug/deps")
            .to_path_buf();
        let dir = target
            .join("mnemo2-proof-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// A git repository whose base commit holds `broken` and whose tip fixes it
    /// and adds a regression test. Returns the base and tip commit ids.
    fn demo_repo(root: &Path) -> (String, String) {
        demo_repo_with_eol(root, "\n")
    }

    /// [`demo_repo`] with an explicit line ending, so a CRLF project can be
    /// reproduced byte for byte.
    fn demo_repo_with_eol(root: &Path, eol: &str) -> (String, String) {
        git_in(root, &["init", "-b", "wt/demo"]);
        git_in(root, &["config", "user.name", "Proof Test"]);
        git_in(root, &["config", "user.email", "proof@example.invalid"]);
        // Deterministic bytes: the proof reverts worktree content verbatim.
        git_in(root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join(".gitignore"), format!("target/{eol}")).expect("gitignore");
        std::fs::write(root.join("src.txt"), format!("broken{eol}")).expect("base source");
        git_in(root, &["add", ".gitignore", "src.txt"]);
        git_in(root, &["commit", "-m", "base"]);
        let base = git_in(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("src.txt"), format!("fixed{eol}")).expect("fixed source");
        std::fs::create_dir_all(root.join("tests")).expect("tests dir");
        std::fs::write(root.join("tests/demo.txt"), format!("demo{eol}")).expect("regression test");
        git_in(root, &["add", "src.txt", "tests/demo.txt"]);
        git_in(root, &["commit", "-m", "tip"]);
        let tip = git_in(root, &["rev-parse", "HEAD"]);
        (base, tip)
    }

    /// A git repository whose tip changes `lib.rs` both above `#[cfg(test)]`
    /// and inside the test module. Returns the base and tip commit ids plus the
    /// tip text.
    fn mixed_repo(root: &Path) -> (String, String, String) {
        git_in(root, &["init", "-b", "wt/demo"]);
        git_in(root, &["config", "user.name", "Proof Test"]);
        git_in(root, &["config", "user.email", "proof@example.invalid"]);
        git_in(root, &["config", "core.autocrlf", "false"]);
        let base_text = "pub fn value() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    // marker-base\n}\n";
        let tip_text = "pub fn value() -> u32 {\n    2\n}\n\n#[cfg(test)]\nmod tests {\n    // marker-tip\n}\n";
        std::fs::write(root.join("lib.rs"), base_text).expect("base lib");
        git_in(root, &["add", "lib.rs"]);
        git_in(root, &["commit", "-m", "base"]);
        let base = git_in(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("lib.rs"), tip_text).expect("tip lib");
        git_in(root, &["add", "lib.rs"]);
        git_in(root, &["commit", "-m", "tip"]);
        let tip = git_in(root, &["rev-parse", "HEAD"]);
        (base, tip, tip_text.to_string())
    }

    /// The regression script of [`mixed_repo`]: it passes when the source line
    /// still holds the fix, or when the test module was clobbered (which is the
    /// wrong split), and only fails when the source reverted and the added test
    /// line survived — exactly what a correct source-only revert produces.
    fn mixed_script() -> String {
        if cfg!(windows) {
            "$text = Get-Content lib.rs -Raw; if ($text -like '*marker-base*' -or $text -match '(?m)^\\s*2\\s*$') { 'demo ... ok' } else { 'demo ... FAILED'; exit 1 }"
                .to_string()
        } else {
            "if grep -q 'marker-base' lib.rs || grep -qE '^[[:space:]]*2[[:space:]]*$' lib.rs; then echo 'demo ... ok'; else echo 'demo ... FAILED'; exit 1; fi"
                .to_string()
        }
    }

    /// The regression script: it passes only while `src.txt` holds the fix.
    fn red_script() -> String {
        if cfg!(windows) {
            "if ((Get-Content src.txt) -eq 'fixed') { 'demo ... ok' } else { 'demo ... FAILED'; exit 1 }"
                .to_string()
        } else {
            "if [ \"$(cat src.txt)\" = fixed ]; then echo 'demo ... ok'; else echo 'demo ... FAILED'; exit 1; fi"
                .to_string()
        }
    }

    /// A regression script that passes whatever `src.txt` holds.
    fn blind_script() -> String {
        if cfg!(windows) {
            "'demo ... ok'".to_string()
        } else {
            "echo 'demo ... ok'".to_string()
        }
    }

    /// A regression script that keeps exiting zero but stops reporting the test
    /// once the source is reverted.
    fn silent_script() -> String {
        if cfg!(windows) {
            "if ((Get-Content src.txt) -eq 'fixed') { 'demo ... ok' } else { 'demo skipped' }"
                .to_string()
        } else {
            "if [ \"$(cat src.txt)\" = fixed ]; then echo 'demo ... ok'; else echo 'demo skipped'; fi"
                .to_string()
        }
    }

    /// A regression script that passes and then dirties the source file, so the
    /// reverse apply cannot find what it has to revert.
    fn scribbling_script() -> String {
        if cfg!(windows) {
            "if ((Get-Content src.txt) -eq 'fixed') { 'demo ... ok'; Set-Content src.txt 'scribbled' } else { 'demo ... FAILED'; exit 1 }"
                .to_string()
        } else {
            "if [ \"$(cat src.txt)\" = fixed ]; then echo 'demo ... ok'; echo scribbled > src.txt; else echo 'demo ... FAILED'; exit 1; fi"
                .to_string()
        }
    }

    /// A regression script that hangs on its second run, so the proof is still
    /// in flight when the caller drops its future.
    fn slow_second_run_script() -> String {
        if cfg!(windows) {
            "if ((Get-Content src.txt) -eq 'fixed') { 'demo ... ok' } else { Start-Sleep -Seconds 60; 'demo ... FAILED'; exit 1 }"
                .to_string()
        } else {
            "if [ \"$(cat src.txt)\" = fixed ]; then echo 'demo ... ok'; else sleep 60; echo 'demo ... FAILED'; exit 1; fi"
                .to_string()
        }
    }

    /// The regression script for a CRLF project: the Unix leg strips the `\r`
    /// `cat` leaves behind, exactly as a real test would have to.
    fn crlf_red_script() -> String {
        if cfg!(windows) {
            "if ((Get-Content src.txt) -eq 'fixed') { 'demo ... ok' } else { 'demo ... FAILED'; exit 1 }"
                .to_string()
        } else {
            "if [ \"$(tr -d '\\r' < src.txt)\" = fixed ]; then echo 'demo ... ok'; else echo 'demo ... FAILED'; exit 1; fi"
                .to_string()
        }
    }

    /// The proof configuration around one script.
    fn cfg_for(script: String) -> RegressionCfg {
        RegressionCfg {
            command: script,
            ran: "{name} ... ".to_string(),
        }
    }

    /// A git repository whose base holds `mnemo2/package.json` and a source
    /// file at `broken`, and whose tip fixes the source and adds the vitest
    /// test files. Returns the base and tip commit ids.
    fn vitest_repo(root: &Path, test_files: &[(&str, &str)]) -> (String, String) {
        git_in(root, &["init", "-b", "wt/demo"]);
        git_in(root, &["config", "user.name", "Proof Test"]);
        git_in(root, &["config", "user.email", "proof@example.invalid"]);
        git_in(root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join(".gitignore"), "target/\nnode_modules/\n").expect("gitignore");
        std::fs::create_dir_all(root.join("mnemo2/src")).expect("source dir");
        // A package that declares vitest, like the real mnemo2: it keeps a
        // `.test.js` file inside it on the vitest rule even when that file
        // imports `node:test`.
        std::fs::write(
            root.join("mnemo2/package.json"),
            "{\"name\": \"demo\", \"devDependencies\": {\"vitest\": \"^5.1.1\"}}\n",
        )
        .expect("package.json");
        std::fs::write(root.join("mnemo2/src/source.ts"), "broken\n").expect("base source");
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-m", "base"]);
        let base = git_in(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("mnemo2/src/source.ts"), "fixed\n").expect("tip source");
        for (path, text) in test_files {
            let path = root.join(path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("test folder");
            }
            std::fs::write(path, text).expect("test file");
        }
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-m", "tip"]);
        let tip = git_in(root, &["rev-parse", "HEAD"]);
        (base, tip)
    }

    /// A vitest file with one test title, the shape the proof looks for.
    fn vitest_file(title: &str) -> String {
        format!(
            "import {{ expect, test }} from \"vitest\";\n\ntest(\"{title}\", () => {{\n  expect(1 + 1).toBe(2);\n}});\n"
        )
    }

    /// A `node:test` file with one test title, the shape the proof looks for.
    fn node_test_file(title: &str) -> String {
        format!(
            "import test from \"node:test\";\nimport assert from \"node:assert/strict\";\n\ntest(\"{title}\", () => {{\n  assert.equal(1 + 1, 2);\n}});\n"
        )
    }

    /// Install a shell seam that records every proof run and answers like the
    /// vitest suite on `mnemo2/src/source.ts` when the command's `cwd` is the
    /// `mnemo2` package: passing while the source holds the fix, failing once
    /// the fix is reverted. Returns the recorded `(script, cwd)` calls.
    fn install_vitest_seam() -> std::sync::Arc<std::sync::Mutex<Vec<(String, PathBuf)>>> {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = calls.clone();
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(move |script: &str, cwd: &Path| {
                recorder
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push((script.to_string(), cwd.to_path_buf()));
                let fixed = std::fs::read_to_string(cwd.join("src/source.ts"))
                    .is_ok_and(|text| text == "fixed\n");
                ShellRun::Finished {
                    success: fixed,
                    output: if fixed {
                        "Tests  1 passed | 2 skipped (3)\n".to_string()
                    } else {
                        "Tests  1 failed | 2 skipped (3)\n".to_string()
                    },
                }
            }));
        });
        calls
    }

    /// The plan's example `node:test` title.
    const NODE_TITLE: &str = "refreshes_the_installed_plugins_agents_folder";

    /// A real node 24 spec-reporter summary of one matched, passing title (the
    /// `node --test --test-name-pattern=...` run of
    /// `scripts/install-mnemo2-mcp.test.mjs`).
    fn node_pass_output(title: &str) -> String {
        format!(
            "\u{2714} {title} (63.4847ms)\n\
             \u{2139} tests 1\n\
             \u{2139} suites 0\n\
             \u{2139} pass 1\n\
             \u{2139} fail 0\n\
             \u{2139} cancelled 0\n\
             \u{2139} skipped 0\n\
             \u{2139} todo 0\n\
             \u{2139} duration_ms 344.2231\n"
        )
    }

    /// The same summary for the reverted run: the title fails.
    fn node_fail_output(title: &str) -> String {
        format!(
            "\u{2716} {title} (61.2ms)\n\
             \u{2139} tests 1\n\
             \u{2139} suites 0\n\
             \u{2139} pass 0\n\
             \u{2139} fail 1\n\
             \u{2139} cancelled 0\n\
             \u{2139} skipped 0\n\
             \u{2139} todo 0\n\
             \u{2139} duration_ms 330.5\n"
        )
    }

    /// Install a shell seam that records every proof run and answers like the
    /// `node --test` run of one title on `mnemo2/src/source.ts`: passing while
    /// the source holds the fix, failing once the fix is reverted. The command
    /// runs from the checkout root, so the source path is the repo one.
    /// Returns the recorded `(script, cwd)` calls.
    fn install_node_seam() -> std::sync::Arc<std::sync::Mutex<Vec<(String, PathBuf)>>> {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = calls.clone();
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(move |script: &str, cwd: &Path| {
                recorder
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push((script.to_string(), cwd.to_path_buf()));
                let fixed = std::fs::read_to_string(cwd.join("mnemo2/src/source.ts"))
                    .is_ok_and(|text| text == "fixed\n");
                ShellRun::Finished {
                    success: fixed,
                    output: if fixed {
                        node_pass_output(NODE_TITLE)
                    } else {
                        node_fail_output(NODE_TITLE)
                    },
                }
            }));
        });
        calls
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_vitest_title_runs_with_vitest_from_its_package() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = vitest_repo(
            &root,
            &[(
                "mnemo2/src/thing.test.ts",
                &vitest_file("renders the list"),
            )],
        );
        let calls = install_vitest_seam();
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            None,
            None,
            "renders the list".to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        let recorded = calls.lock().unwrap_or_else(|error| error.into_inner()).clone();
        assert_eq!(recorded.len(), 2, "the tip run and the run without the fix");
        assert_eq!(
            recorded[0],
            (
                "npx vitest run src/thing.test.ts -t 'renders the list$'".to_string(),
                root.join("mnemo2")
            ),
            "the title runs with vitest from the file's package, quoted"
        );
        match outcome.expect("proof") {
            RedOutcome::Red { output } => assert!(output.contains("1 failed"), "{output}"),
            other => panic!("expected Red, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("mnemo2/src/source.ts")).expect("source"),
            "fixed\n"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_vitest_title_with_regex_characters_is_escaped_and_anchored() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let title = "calls foo() [x].";
        let (base, tip) = vitest_repo(
            &root,
            &[("mnemo2/src/thing.test.ts", &vitest_file(title))],
        );
        let calls = install_vitest_seam();
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            None,
            None,
            title.to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        let recorded = calls.lock().unwrap_or_else(|error| error.into_inner()).clone();
        assert_eq!(recorded.len(), 2, "the tip run and the run without the fix");
        assert_eq!(
            recorded[0],
            (
                "npx vitest run src/thing.test.ts -t 'calls foo\\(\\) \\[x\\]\\.$'".to_string(),
                root.join("mnemo2")
            ),
            "the title is an escaped, end-anchored regex before shell quoting"
        );
        match outcome.expect("proof") {
            RedOutcome::Red { .. } => {}
            other => panic!("expected Red, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_rust_test_name_still_runs_cargo() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let rust_test = "#[test]\nfn renders() {\n    assert_eq!(1 + 1, 2);\n}\n";
        let (base, tip) = vitest_repo(
            &root,
            &[
                ("tests/render.rs", rust_test),
                ("mnemo2/src/render.test.ts", &vitest_file("renders")),
            ],
        );
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = calls.clone();
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(move |script: &str, cwd: &Path| {
                recorder
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push((script.to_string(), cwd.to_path_buf()));
                let fixed = std::fs::read_to_string(cwd.join("mnemo2/src/source.ts"))
                    .is_ok_and(|text| text == "fixed\n");
                ShellRun::Finished {
                    success: fixed,
                    output: if fixed {
                        "renders ... ok\n".to_string()
                    } else {
                        "renders ... FAILED\n".to_string()
                    },
                }
            }));
        });
        let cfg = cfg_for("cargo test --workspace -- {name}".to_string());
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg),
            None,
            "renders".to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        let recorded = calls.lock().unwrap_or_else(|error| error.into_inner()).clone();
        assert_eq!(recorded.len(), 2, "the tip run and the run without the fix");
        assert_eq!(
            recorded[0],
            (
                "cargo test --workspace -- renders".to_string(),
                root.clone()
            ),
            "a Rust test of the name still runs cargo in the checkout root"
        );
        match outcome.expect("proof") {
            RedOutcome::Red { .. } => {}
            other => panic!("expected Red, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_failing_run_that_never_ran_the_test_is_inconclusive() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let rust_test = "#[test]\nfn renders() {\n    assert_eq!(1 + 1, 2);\n}\n";
        let (base, tip) = vitest_repo(&root, &[("tests/render.rs", rust_test)]);
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(|_script: &str, cwd: &Path| {
                let fixed = std::fs::read_to_string(cwd.join("mnemo2/src/source.ts"))
                    .is_ok_and(|text| text == "fixed\n");
                ShellRun::Finished {
                    success: fixed,
                    output: if fixed {
                        "test renders ... ok\n".to_string()
                    } else {
                        // Without the fix's source hunk the build fails on a
                        // helper the fix adds: the test never runs, so its
                        // non-zero exit proves nothing.
                        "error[E0425]: cannot find function `helper` in this scope\n\
                         error: could not compile `demo` (lib test) due to 1 previous error\n"
                            .to_string()
                    },
                }
            }));
        });
        let cfg = cfg_for("cargo test --workspace -- {name}".to_string());
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip,
            Some(cfg),
            None,
            "renders".to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        match outcome.expect("proof") {
            RedOutcome::Inconclusive { reason } => assert!(
                reason.contains("did not run without the change's source hunks"),
                "{reason}"
            ),
            other => panic!("expected Inconclusive, got {other:?}"),
        }
    }

    /// A fake machine for the heal (plan ebcbdbef): `cargo metadata` lists one
    /// package, every other helper succeeds, and no sccache runs. Nothing here
    /// runs cargo, scans processes or sleeps.
    #[derive(Default)]
    struct FakeHealHost {
        /// The arguments of every cargo helper call, in order.
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl FakeHealHost {
        fn calls(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        }
    }

    #[async_trait]
    impl HealHost for FakeHealHost {
        async fn run_cargo(
            &self,
            args: &[String],
            _cwd: &Path,
            _env: &[(&'static str, PathBuf)],
        ) -> Result<mnemo::tool::agent::cache_heal::HelperOutput, String> {
            self.calls
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(args.join(" "));
            let stdout = if args.first().map(String::as_str) == Some("metadata") {
                serde_json::json!({ "packages": [{ "name": "healme" }] }).to_string()
            } else {
                String::new()
            };
            Ok(mnemo::tool::agent::cache_heal::HelperOutput {
                success: true,
                stdout,
                stderr: String::new(),
            })
        }

        fn processes(&self) -> Vec<mnemo::process_tree::ProcessInfo> {
            Vec::new()
        }

        fn now(&self) -> std::time::SystemTime {
            std::time::SystemTime::UNIX_EPOCH
        }

        fn rustc_wrapper(&self, _cwd: &Path) -> Option<String> {
            None
        }

        async fn restart_sccache(&self) -> Result<(), String> {
            Err("a healthy machine never restarts sccache".to_string())
        }
    }

    /// Install a [`FakeHealHost`] as this thread's heal host.
    fn install_heal_seam() -> Arc<FakeHealHost> {
        let host = Arc::new(FakeHealHost::default());
        let seam: Arc<dyn HealHost> = host.clone();
        HEAL_SEAM.with(|cell| *cell.borrow_mut() = Some(seam));
        host
    }

    /// The run's output with both halves of the broken-cache signature.
    fn broken_cache_output() -> String {
        format!(
            "note: {} `x-working`: Access is denied. (os error 5)\n\
             rust-lld: error: undefined symbol: anon.1\n\
             error: could not compile `demo` (lib test) due to 1 previous error\n",
            mnemo::tool::agent::cache_heal::INCREMENTAL_MARKER
        )
    }

    /// Install a shell seam that answers the proof's runs in order, from
    /// `script` (`(success, output)`), repeating the last answer once it runs
    /// out, and records every script it ran.
    fn install_shell_script(
        script: Vec<(bool, String)>,
    ) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = calls.clone();
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(move |script_text: &str, _cwd: &Path| {
                let mut ran = recorder.lock().unwrap_or_else(|error| error.into_inner());
                let index = ran.len().min(script.len() - 1);
                ran.push(script_text.to_string());
                let (success, output) = script[index].clone();
                ShellRun::Finished { success, output }
            }));
        });
        calls
    }

    /// A regression run of `command` in `cwd` that a `test renders ... ok` line
    /// proves ran.
    fn renders_run(command: &str, cwd: &Path) -> RegressionRun {
        RegressionRun {
            command: command.to_string(),
            cwd: cwd.to_path_buf(),
            ran: RanProof::Text("renders ... ".to_string()),
        }
    }

    /// A tip run that fails with both markers is cleaned and run once more; the
    /// retry's run is the proof's run, and the note says so.
    #[tokio::test]
    async fn a_proof_run_with_a_broken_cache_is_healed_and_retried() {
        crate::mnemo2::test_budget::within_budget("a_proof_run_with_a_broken_cache_is_healed_and_retried", async move {
            let dir = tempfile::tempdir().expect("cwd");
            let host = install_heal_seam();
            let ran = install_shell_script(vec![
                (false, broken_cache_output()),
                (true, "test renders ... ok\n".to_string()),
            ]);
            let run = renders_run("cargo test --workspace -- renders", dir.path());
            let result = run_proof_command(&run, None, true).await;
            SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
            HEAL_SEAM.with(|cell| *cell.borrow_mut() = None);

            let (shell, note) = result.expect("the run");
            match shell {
                ShellRun::Finished { success, output } => {
                    assert!(success, "the retry's run is the run: {output}");
                    assert!(output.contains("renders ... ok"), "{output}");
                }
                ShellRun::TimedOut => panic!("the run timed out"),
            }
            assert_eq!(
                note.as_deref(),
                Some("healed a broken incremental cache (cleaned 1 crate) and retried")
            );
            assert_eq!(
                host.calls(),
                vec![
                    "metadata --no-deps --format-version 1".to_string(),
                    "clean -p healme".to_string()
                ],
                "one heal: the crate list, then one clean"
            );
            assert_eq!(
                ran.lock().unwrap_or_else(|error| error.into_inner()).len(),
                2,
                "the run, then exactly one more"
            );
        })
        .await
    }

    /// A switched-off heal, a link error alone and a failure that is not cargo's
    /// leave the failing run as it is: no clean, no second run.
    #[tokio::test]
    async fn a_proof_run_that_is_not_a_broken_cache_is_not_retried() {
        crate::mnemo2::test_budget::within_budget("a_proof_run_that_is_not_a_broken_cache_is_not_retried", async move {
            let dir = tempfile::tempdir().expect("cwd");
            let host = install_heal_seam();
            let link_only = "rust-lld: error: undefined symbol: anon.1\n".to_string();
            let cases: [(&str, bool, String); 3] = [
                ("cargo test -- renders", false, broken_cache_output()),
                ("cargo test -- renders", true, link_only),
                ("npm test -- renders", true, broken_cache_output()),
            ];
            for (command, heal, output) in cases {
                let ran = install_shell_script(vec![(false, output)]);
                let run = renders_run(command, dir.path());
                let result = run_proof_command(&run, None, heal).await;
                let (shell, note) = result.expect("the run");
                assert!(
                    matches!(shell, ShellRun::Finished { success: false, .. }),
                    "{command} heal={heal}"
                );
                assert_eq!(note, None, "{command} heal={heal}");
                assert_eq!(
                    ran.lock().unwrap_or_else(|error| error.into_inner()).len(),
                    1,
                    "{command} heal={heal} ran once"
                );
            }
            SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
            HEAL_SEAM.with(|cell| *cell.borrow_mut() = None);
            assert!(host.calls().is_empty(), "{:?}", host.calls());
        })
        .await
    }

    /// What a heal did leads the outcome's text, whichever outcome it is, and no
    /// heal leaves it alone.
    #[test]
    fn heal_notes_lead_the_outcome_text() {
        crate::mnemo2::test_budget::within_budget_sync("heal_notes_lead_the_outcome_text", move || {
            let note = vec!["healed a broken incremental cache (cleaned 1 crate) and retried".to_string()];
            assert_eq!(
                with_heal_notes(RedOutcome::Red { output: "1 failed".to_string() }, &note),
                RedOutcome::Red {
                    output: "healed a broken incremental cache (cleaned 1 crate) and retried\n1 failed".to_string()
                }
            );
            assert_eq!(
                with_heal_notes(RedOutcome::NotRed { output: "ok".to_string() }, &note),
                RedOutcome::NotRed {
                    output: "healed a broken incremental cache (cleaned 1 crate) and retried\nok".to_string()
                }
            );
            assert_eq!(
                with_heal_notes(RedOutcome::Inconclusive { reason: "why".to_string() }, &note),
                RedOutcome::Inconclusive {
                    reason: "healed a broken incremental cache (cleaned 1 crate) and retried\nwhy".to_string()
                }
            );
            assert_eq!(
                with_heal_notes(RedOutcome::Red { output: "1 failed".to_string() }, &[]),
                RedOutcome::Red { output: "1 failed".to_string() }
            );
        })
    }

    /// The whole proof: a tip run that hits a broken cache is healed and
    /// retried, the proof goes on to the run without the fix, and the outcome's
    /// first line says what was healed.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_healed_tip_run_names_the_heal_in_the_outcome() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let rust_test = "#[test]\nfn renders() {\n    assert_eq!(1 + 1, 2);\n}\n";
        let (base, tip) = vitest_repo(&root, &[("tests/render.rs", rust_test)]);
        let host = install_heal_seam();
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runs = counter.clone();
        let broken = broken_cache_output();
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(move |_script: &str, cwd: &Path| {
                // The first run at the tip hits the broken cache; every later
                // run answers by whether the fix is in the source.
                if runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    return ShellRun::Finished {
                        success: false,
                        output: broken.clone(),
                    };
                }
                let fixed = std::fs::read_to_string(cwd.join("mnemo2/src/source.ts"))
                    .is_ok_and(|text| text == "fixed\n");
                ShellRun::Finished {
                    success: fixed,
                    output: if fixed {
                        "test renders ... ok\n".to_string()
                    } else {
                        "test renders ... FAILED\n".to_string()
                    },
                }
            }));
        });
        let cfg = cfg_for("cargo test --workspace -- {name}".to_string());
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip,
            Some(cfg),
            None,
            "renders".to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        HEAL_SEAM.with(|cell| *cell.borrow_mut() = None);
        assert_eq!(
            counter.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "the tip run, its retry and the run without the fix"
        );
        assert_eq!(host.calls().len(), 2, "one heal: {:?}", host.calls());
        match outcome.expect("proof") {
            RedOutcome::Red { output } => {
                assert!(
                    output.starts_with(
                        "healed a broken incremental cache (cleaned 1 crate) and retried\n"
                    ),
                    "{output}"
                );
                assert!(output.contains("renders ... FAILED"), "{output}");
            }
            other => panic!("expected Red, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_failing_run_that_ran_the_test_is_red() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let rust_test = "#[test]\nfn renders() {\n    assert_eq!(1 + 1, 2);\n}\n";
        let (base, tip) = vitest_repo(&root, &[("tests/render.rs", rust_test)]);
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(|_script: &str, cwd: &Path| {
                let fixed = std::fs::read_to_string(cwd.join("mnemo2/src/source.ts"))
                    .is_ok_and(|text| text == "fixed\n");
                ShellRun::Finished {
                    success: fixed,
                    output: if fixed {
                        "test renders ... ok\n".to_string()
                    } else {
                        // The test itself runs and fails: its failure is the proof.
                        "test renders ... FAILED\n\
                         failures:\n\n---- renders ----\nassertion failed: left == right\n"
                            .to_string()
                    },
                }
            }));
        });
        let cfg = cfg_for("cargo test --workspace -- {name}".to_string());
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip,
            Some(cfg),
            None,
            "renders".to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        match outcome.expect("proof") {
            RedOutcome::Red { output } => {
                assert!(output.contains("renders ... FAILED"), "{output}")
            }
            other => panic!("expected Red, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_title_in_two_files_is_inconclusive() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = vitest_repo(
            &root,
            &[
                ("mnemo2/src/a.test.ts", &vitest_file("the same title")),
                ("mnemo2/src/b.test.ts", &vitest_file("the same title")),
            ],
        );
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = calls.clone();
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(move |script: &str, cwd: &Path| {
                recorder
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push((script.to_string(), cwd.to_path_buf()));
                ShellRun::Finished {
                    success: true,
                    output: "Tests  1 passed (1)\n".to_string(),
                }
            }));
        });
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            None,
            None,
            "the same title".to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        match outcome.expect("proof") {
            RedOutcome::Inconclusive { reason } => {
                assert!(reason.contains("mnemo2/src/a.test.ts"), "{reason}");
                assert!(reason.contains("mnemo2/src/b.test.ts"), "{reason}");
            }
            other => panic!("expected Inconclusive, got {other:?}"),
        }
        assert!(
            calls.lock().unwrap_or_else(|error| error.into_inner()).is_empty(),
            "an ambiguous title runs nothing"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_node_test_title_runs_with_node_test() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = vitest_repo(
            &root,
            &[("scripts/thing.test.mjs", &node_test_file(NODE_TITLE))],
        );
        let calls = install_node_seam();
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            None,
            None,
            NODE_TITLE.to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        let recorded = calls.lock().unwrap_or_else(|error| error.into_inner()).clone();
        assert_eq!(recorded.len(), 2, "the tip run and the run without the fix");
        assert_eq!(
            recorded[0],
            (
                format!("node --test --test-name-pattern='{NODE_TITLE}$' scripts/thing.test.mjs"),
                root.clone()
            ),
            "the node:test title runs with node --test from the checkout root"
        );
        match outcome.expect("proof") {
            RedOutcome::Red { output } => assert!(output.contains("fail 1"), "{output}"),
            other => panic!("expected Red, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("mnemo2/src/source.ts")).expect("source"),
            "fixed\n"
        );
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn a_node_test_summary_proves_the_test_ran() {
        // The real `node --test --test-name-pattern=...$` output of
        // `scripts/install-mnemo2-mcp.test.mjs` (node 24.15, spec reporter).
        let matched = "\u{2714} refreshes_the_installed_plugins_agents_folder (63.4847ms)\n\
                       \u{2139} tests 1\n\
                       \u{2139} suites 0\n\
                       \u{2139} pass 1\n\
                       \u{2139} fail 0\n\
                       \u{2139} cancelled 0\n\
                       \u{2139} skipped 0\n\
                       \u{2139} todo 0\n\
                       \u{2139} duration_ms 344.2231\n";
        let ran = RanProof::NodeSummary {
            title: "refreshes_the_installed_plugins_agents_folder".to_string(),
        };
        assert!(ran.proved(matched), "a matched, passing title proves it ran");
        assert_eq!(node_test_executed_tests(matched), Some(1));

        // The real output when no title matches the pattern: node reports the
        // whole file as one passing test, so the summary alone would pretend
        // the title ran.
        let unmatched = "\u{2714} scripts\\install-mnemo2-mcp.test.mjs (68.3867ms)\n\
                         \u{2139} tests 1\n\
                         \u{2139} suites 0\n\
                         \u{2139} pass 1\n\
                         \u{2139} fail 0\n\
                         \u{2139} cancelled 0\n\
                         \u{2139} skipped 0\n\
                         \u{2139} todo 0\n\
                         \u{2139} duration_ms 73.4308\n";
        assert!(
            !ran.proved(unmatched),
            "a file-level pass is not the title"
        );

        // A skipped title is counted as a test, but nothing executed.
        let skipped = "\u{fe63} refreshes_the_installed_plugins_agents_folder (0.4926ms) # SKIP\n\
                       \u{2139} tests 1\n\
                       \u{2139} suites 0\n\
                       \u{2139} pass 0\n\
                       \u{2139} fail 0\n\
                       \u{2139} cancelled 0\n\
                       \u{2139} skipped 1\n\
                       \u{2139} todo 0\n\
                       \u{2139} duration_ms 78.0364\n";
        assert!(!ran.proved(skipped), "a skipped title never ran");

        // Without a summary the run proves nothing, however it printed the
        // title.
        assert!(!ran.proved(
            "\u{2714} refreshes_the_installed_plugins_agents_folder (63.4ms)\n"
        ));
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_vitest_file_keeps_the_vitest_runner() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = vitest_repo(
            &root,
            &[
                (
                    "mnemo2/src/thing.test.ts",
                    &vitest_file("renders the list"),
                ),
                (
                    "mnemo2/src/legacy.test.js",
                    &node_test_file("runs the legacy check"),
                ),
            ],
        );
        let calls = install_vitest_seam();
        let vitest_title = prove_regression(
            &CliGit,
            root.clone(),
            base.clone(),
            tip.clone(),
            None,
            None,
            "renders the list".to_string(),
            None,
        )
        .await;
        let node_import_title = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip,
            None,
            None,
            "runs the legacy check".to_string(),
            None,
        )
        .await;
        SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
        let recorded = calls.lock().unwrap_or_else(|error| error.into_inner()).clone();
        assert_eq!(recorded.len(), 4, "two runs per proof");
        assert_eq!(
            recorded[0],
            (
                "npx vitest run src/thing.test.ts -t 'renders the list$'".to_string(),
                root.join("mnemo2")
            ),
            "a vitest title runs with vitest even beside a node:test file"
        );
        assert_eq!(
            recorded[2],
            (
                "npx vitest run src/legacy.test.js -t 'runs the legacy check$'".to_string(),
                root.join("mnemo2")
            ),
            "a node:test import inside a package that declares vitest keeps the vitest rule"
        );
        for outcome in [vitest_title, node_import_title] {
            match outcome.expect("proof") {
                RedOutcome::Red { .. } => {}
                other => panic!("expected Red, got {other:?}"),
            }
        }
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn the_vitest_ran_check_reads_the_summary() {
        // Real vitest 5.1.1 summary lines.
        assert_eq!(vitest_executed_tests("Tests  1 passed | 2 skipped (3)"), Some(1));
        assert_eq!(vitest_executed_tests("Tests  1 failed | 2 passed (3)"), Some(3));
        assert_eq!(vitest_executed_tests("Tests  1 failed | 8 skipped (9)"), Some(1));
        assert_eq!(vitest_executed_tests("Tests  3 skipped (3)"), Some(0));
        assert_eq!(vitest_executed_tests("Tests  2 todo | 1 passed (3)"), Some(1));
        assert_eq!(
            vitest_executed_tests("Test Files  1 passed (1)\n Tests  1 passed (1)\n"),
            Some(1),
            "the file count is not the test count"
        );
        assert_eq!(vitest_executed_tests("npx: command not found"), None);
        assert!(RanProof::VitestSummary.proved("Tests  1 passed | 2 skipped (3)"));
        assert!(RanProof::VitestSummary.proved("Tests  1 failed | 2 passed (3)"));
        assert!(!RanProof::VitestSummary.proved("Tests  3 skipped (3)"));
        assert!(!RanProof::VitestSummary.proved("Tests  0 passed (0)"));
        assert!(!RanProof::VitestSummary.proved("npx: command not found"));
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn shell_quote_keeps_a_title_one_word() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("with space"), "'with space'");
        if cfg!(windows) {
            assert_eq!(shell_quote("it's"), "'it''s'");
        } else {
            assert_eq!(shell_quote("it's"), "'it'\\''s'");
        }
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn is_test_path_table() {
        assert!(is_test_path("src/memory/indexer/tests/openspec.rs"));
        assert!(is_test_path("mnemo2/src/lib/x.test.ts"));
        assert!(is_test_path("src-tauri/src/mnemo2/team/tests.rs"));
        assert!(is_test_path("a\\tests\\b.rs"));
        assert!(!is_test_path("src/host/brain.rs"));
        assert!(!is_test_path("src/latest.rs"));
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn source_patch_drops_inline_test_module_hunks() {
        let diff = concat!(
            "diff --git a/src/host/brain.rs b/src/host/brain.rs\n",
            "index 1111111..2222222 100644\n",
            "--- a/src/host/brain.rs\n",
            "+++ b/src/host/brain.rs\n",
            "@@ -2,0 +3,1 @@\n",
            "+let added = 1;\n",
            "@@ -20,0 +22,1 @@\n",
            "+let test_only = 2;\n",
        );
        let tip = (1..=25)
            .map(|line| {
                if line == 10 {
                    "#[cfg(test)]".to_string()
                } else {
                    format!("// line {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let patch = source_hunks_patch(diff, &|rel| {
            if rel == "src/host/brain.rs" {
                Some(tip.clone())
            } else {
                None
            }
        });
        assert!(patch.contains("--- a/src/host/brain.rs"), "{patch}");
        assert!(patch.contains("+++ b/src/host/brain.rs"), "{patch}");
        assert!(patch.contains("+let added = 1;"), "{patch}");
        assert!(!patch.contains("test_only"), "{patch}");
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn cfg_test_items_above_the_test_module_stay_source() {
        let diff = concat!(
            "diff --git a/src/host/brain.rs b/src/host/brain.rs
",
            "index 1111111..2222222 100644
",
            "--- a/src/host/brain.rs
",
            "+++ b/src/host/brain.rs
",
            "@@ -14,0 +15,1 @@
",
            "+let fixed = 1;
",
            "@@ -28,0 +30,1 @@
",
            "+let test_only = 2;
",
        );
        // Line 5 is a cfg(test) item in production code; the production fix is
        // at line 15 and the test module opens at line 20.
        let tip = (1..=35)
            .map(|line| match line {
                5 => "#[cfg(test)]".to_string(),
                6 => "const SEAM: u32 = 1;".to_string(),
                20 => "#[cfg(test)]".to_string(),
                21 => "#[rustfmt::skip]".to_string(),
                22 => "mod tests {".to_string(),
                _ => format!("// line {line}"),
            })
            .collect::<Vec<_>>()
            .join("
");
        let patch = source_hunks_patch(diff, &|rel| {
            (rel == "src/host/brain.rs").then(|| tip.clone())
        });
        assert!(patch.contains("+let fixed = 1;"), "{patch}");
        assert!(!patch.contains("test_only"), "{patch}");
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn source_patch_drops_test_files_and_binaries() {
        let diff = concat!(
            "diff --git a/src/memory/indexer/tests/openspec.rs ",
            "b/src/memory/indexer/tests/openspec.rs\n",
            "index 1111111..2222222 100644\n",
            "--- a/src/memory/indexer/tests/openspec.rs\n",
            "+++ b/src/memory/indexer/tests/openspec.rs\n",
            "@@ -1,0 +2,1 @@\n",
            "+fn added_test() {}\n",
            "diff --git a/assets/logo.png b/assets/logo.png\n",
            "index 3333333..4444444 100644\n",
            "Binary files a/assets/logo.png and b/assets/logo.png differ\n",
            "diff --git a/src/host/brain.rs b/src/host/brain.rs\n",
            "index 5555555..6666666 100644\n",
            "--- a/src/host/brain.rs\n",
            "+++ b/src/host/brain.rs\n",
            "@@ -4,0 +5,1 @@\n",
            "+let source = 3;\n",
        );
        let patch = source_hunks_patch(diff, &|_| None);
        assert!(!patch.contains("openspec.rs"), "{patch}");
        assert!(!patch.contains("added_test"), "{patch}");
        // A binary change has no hunks to split and cannot be reverted
        // hunk-wise: keeping it would fail the whole reverse-apply.
        assert!(!patch.contains("assets/logo.png"), "{patch}");
        assert!(!patch.contains("Binary files"), "{patch}");
        assert!(patch.contains("+let source = 3;"), "{patch}");
    }

    /// Plan 35da667e step 4 (review A row 13): a mode-only change has no hunks
    /// to split, so the source patch keeps it whole — and a mode-only change
    /// to a test file still drops its whole section. (Binary sections are
    /// dropped, not kept: see `source_patch_drops_test_files_and_binaries` —
    /// a binary change cannot be reverse-applied hunk-wise.)
    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn a_mode_only_hunk_is_not_dropped() {
        let diff = concat!(
            "diff --git a/scripts/run.sh b/scripts/run.sh\n",
            "old mode 100644\n",
            "new mode 100755\n",
            "diff --git a/tests/run.sh b/tests/run.sh\n",
            "old mode 100644\n",
            "new mode 100755\n",
        );
        let patch = source_hunks_patch(diff, &|_| None);
        assert!(patch.contains("a/scripts/run.sh"), "{patch}");
        assert!(patch.contains("new mode 100755"), "{patch}");
        assert!(!patch.contains("b/tests/run.sh"), "{patch}");
    }

    /// A production fix below a documented test-only method, in a file with no
    /// inline test module, stays in the source patch: only the method and its
    /// doc comment are test code.
    #[test]
    fn a_fix_below_a_test_only_method_stays_in_the_source_patch() {
        crate::mnemo2::test_budget::within_budget_sync("a_fix_below_a_test_only_method_stays_in_the_source_patch", move || {
            let diff = concat!(
                "diff --git a/src/thing.rs b/src/thing.rs\n",
                "index 1111111..2222222 100644\n",
                "--- a/src/thing.rs\n",
                "+++ b/src/thing.rs\n",
                "@@ -9 +9 @@\n",
                "-        2\n",
                "+        3\n",
                "@@ -13 +13 @@\n",
                "-        0\n",
                "+        1\n",
            );
            let tip = [
                "impl Thing {",
                "    pub fn live(&self) -> u32 {",
                "        1",
                "    }",
                "",
                "    /// A test-only seam.",
                "    #[cfg(test)]",
                "    pub fn seam(&self) -> u32 {",
                "        3",
                "    }",
                "",
                "    pub fn fixed(&self) -> u32 {",
                "        1",
                "    }",
                "}",
            ]
            .join("\n");
            let patch = source_hunks_patch(diff, &|rel| {
                (rel == "src/thing.rs").then(|| tip.clone())
            });
            assert!(patch.contains("+        1"), "{patch}");
            assert!(!patch.contains("+        3"), "{patch}");
        })
    }

    /// A `#[cfg(test)]` item ends on its own last line: a change inside the
    /// item is test code, a change below the item is source. The forms cover
    /// an unbalanced brace in a string, a multi-line static, a declared test
    /// module, an outer module block, a `thread_local!`, a struct field and a
    /// statement inside a function body.
    #[test]
    fn a_test_only_item_ends_where_the_item_ends() {
        crate::mnemo2::test_budget::within_budget_sync("a_test_only_item_ends_where_the_item_ends", move || {
            let cases: Vec<(&str, Vec<&str>, u32, u32)> = vec![
                (
                    "string with an unbalanced brace",
                    vec![
                        "#[cfg(test)]",
                        "fn helper() {",
                        "    let s = \"}\";",
                        "    let t = 1;",
                        "}",
                        "fn after() {",
                        "    let x = 0;",
                        "}",
                    ],
                    4,
                    7,
                ),
                (
                    "two-line static",
                    vec![
                        "#[cfg(test)]",
                        "static SEAM: &[u32] = &[",
                        "    1,",
                        "];",
                        "fn after() {",
                        "    let x = 0;",
                        "}",
                    ],
                    3,
                    6,
                ),
                (
                    "declared test module",
                    vec![
                        "#[cfg(test)]",
                        "mod tests;",
                        "fn after() {",
                        "    let x = 0;",
                        "}",
                    ],
                    2,
                    4,
                ),
                (
                    "outer module block",
                    vec![
                        "#[cfg(test)]",
                        "pub(crate) mod fake {",
                        "    pub fn inner() {",
                        "        let y = 0;",
                        "    }",
                        "}",
                        "fn after() {",
                        "    let x = 0;",
                        "}",
                    ],
                    4,
                    8,
                ),
                (
                    "thread_local!",
                    vec![
                        "#[cfg(test)]",
                        "thread_local! {",
                        "    static SEAM: u32 = 1;",
                        "}",
                        "fn after() {",
                        "    let x = 0;",
                        "}",
                    ],
                    3,
                    6,
                ),
                (
                    "struct field",
                    vec![
                        "struct Seams {",
                        "    #[cfg(test)]",
                        "    seam: u32,",
                        "    live: u32,",
                        "}",
                    ],
                    3,
                    4,
                ),
                (
                    "statement inside a function",
                    vec![
                        "fn run() {",
                        "    let a = 1;",
                        "    #[cfg(test)]",
                        "    let b = 2;",
                        "    let c = 3;",
                        "}",
                    ],
                    4,
                    5,
                ),
                (
                    "match arm",
                    vec![
                        "fn pick(v: u32) -> u32 {",
                        "    match v {",
                        "        0 => 1,",
                        "        #[cfg(test)]",
                        "        1 => 2,",
                        "        2 => 3,",
                        "        _ => 0,",
                        "    }",
                        "}",
                    ],
                    5,
                    6,
                ),
                (
                    "struct literal field",
                    vec![
                        "struct Seams {",
                        "    seam: u32,",
                        "    live: u32,",
                        "}",
                        "fn build() -> Seams {",
                        "    Seams {",
                        "        #[cfg(test)]",
                        "        seam: 1,",
                        "        live: 2,",
                        "    }",
                        "}",
                    ],
                    8,
                    9,
                ),
                (
                    "enum variant",
                    vec![
                        "enum Kind {",
                        "    Live,",
                        "    #[cfg(test)]",
                        "    Seam(u32),",
                        "}",
                        "fn after() -> u32 {",
                        "    0",
                        "}",
                    ],
                    4,
                    7,
                ),
                (
                    "mod tests; with a trailing comment",
                    vec![
                        "#[cfg(test)]",
                        "mod tests; // in tests.rs",
                        "fn after() {",
                        "    let x = 0;",
                        "}",
                    ],
                    2,
                    4,
                ),
                (
                    "attribute and declared module on one line",
                    vec![
                        "#[cfg(test)] mod tests;",
                        "mod other {",
                        "    pub fn live() -> u32 {",
                        "        1",
                        "    }",
                        "}",
                    ],
                    1,
                    4,
                ),
            ];
            for (name, lines, item_change, below_change) in cases {
                let tip = lines.join("\n");
                let diff = format!(
                    "diff --git a/src/sample.rs b/src/sample.rs\nindex 1111111..2222222 100644\n--- a/src/sample.rs\n+++ b/src/sample.rs\n@@ -{item_change} +{item_change} @@\n-let old_item = 0;\n+let test_only_change = 1;\n@@ -{below_change} +{below_change} @@\n-let old_source = 0;\n+let source_change = 1;\n"
                );
                let patch = source_hunks_patch(&diff, &|rel| {
                    (rel == "src/sample.rs").then(|| tip.clone())
                });
                assert!(!patch.contains("test_only_change"), "{name}: {patch}");
                assert!(patch.contains("source_change"), "{name}: {patch}");
            }
        })
    }

    /// New test code stays out of the source patch whatever line its hunk
    /// starts on: an added blank line, doc comment, attribute and method; an
    /// added blank line and whole first test module; a plain `//` comment with
    /// `#[cfg(test)]` and a `thread_local!`; a blank line, doc comment,
    /// `#[rustfmt::skip]`, `#[cfg(test)]` and first test module; but a hunk
    /// that mixes a production line with a test-only item stays source.
    #[test]
    fn new_test_code_is_kept_whatever_line_its_hunk_starts_on() {
        crate::mnemo2::test_budget::within_budget_sync("new_test_code_is_kept_whatever_line_its_hunk_starts_on", move || {
            let method_tip = [
                "impl Thing {",
                "    pub fn live(&self) -> u32 {",
                "        1",
                "    }",
                "",
                "    /// Test seam.",
                "    #[cfg(test)]",
                "    pub fn seam(&self) -> u32 {",
                "        2",
                "    }",
                "}",
            ]
            .join("\n");
            let diff = concat!(
                "diff --git a/src/thing.rs b/src/thing.rs\n",
                "index 1111111..2222222 100644\n",
                "--- a/src/thing.rs\n",
                "+++ b/src/thing.rs\n",
                "@@ -4,0 +5,6 @@\n",
                "+\n",
                "+    /// Test seam.\n",
                "+    #[cfg(test)]\n",
                "+    pub fn seam(&self) -> u32 {\n",
                "+        2\n",
                "+    }\n",
            );
            let patch = source_hunks_patch(diff, &|rel| {
                (rel == "src/thing.rs").then(|| method_tip.clone())
            });
            assert!(!patch.contains("seam"), "{patch}");

            let module_tip = [
                "pub fn live() -> u32 {",
                "    1",
                "}",
                "",
                "#[cfg(test)]",
                "mod tests {",
                "    #[test]",
                "    fn fails_without_fix() {",
                "        assert!(false);",
                "    }",
                "}",
            ]
            .join("\n");
            let diff = concat!(
                "diff --git a/src/thing.rs b/src/thing.rs\n",
                "index 1111111..2222222 100644\n",
                "--- a/src/thing.rs\n",
                "+++ b/src/thing.rs\n",
                "@@ -3,0 +4,8 @@\n",
                "+\n",
                "+#[cfg(test)]\n",
                "+mod tests {\n",
                "+    #[test]\n",
                "+    fn fails_without_fix() {\n",
                "+        assert!(false);\n",
                "+    }\n",
                "+}\n",
            );
            let patch = source_hunks_patch(diff, &|rel| {
                (rel == "src/thing.rs").then(|| module_tip.clone())
            });
            assert!(!patch.contains("fails_without_fix"), "{patch}");

            let mixed_tip = [
                "impl Thing {",
                "    pub fn live(&self) -> u32 {",
                "        1",
                "    }",
                "    pub fn fixed(&self) -> u32 {",
                "        0",
                "    }",
                "    #[cfg(test)]",
                "    pub fn seam(&self) -> u32 {",
                "        2",
                "    }",
                "}",
            ]
            .join("\n");
            let diff = concat!(
                "diff --git a/src/thing.rs b/src/thing.rs\n",
                "index 1111111..2222222 100644\n",
                "--- a/src/thing.rs\n",
                "+++ b/src/thing.rs\n",
                "@@ -4,0 +5,7 @@\n",
                "+    pub fn fixed(&self) -> u32 {\n",
                "+        0\n",
                "+    }\n",
                "+    #[cfg(test)]\n",
                "+    pub fn seam(&self) -> u32 {\n",
                "+        2\n",
                "+    }\n",
            );
            let patch = source_hunks_patch(diff, &|rel| {
                (rel == "src/thing.rs").then(|| mixed_tip.clone())
            });
            assert!(patch.contains("pub fn fixed"), "{patch}");
            assert!(patch.contains("pub fn seam"), "{patch}");
            let comment_tip = [
                "fn live() -> u32 {",
                "    1",
                "}",
                "// Test seam.",
                "#[cfg(test)]",
                "thread_local! {",
                "    static SEAM: u32 = 1;",
                "}",
            ]
            .join("\n");
            let diff = concat!(
                "diff --git a/src/thing.rs b/src/thing.rs\n",
                "index 1111111..2222222 100644\n",
                "--- a/src/thing.rs\n",
                "+++ b/src/thing.rs\n",
                "@@ -3,0 +4,5 @@\n",
                "+// Test seam.\n",
                "+#[cfg(test)]\n",
                "+thread_local! {\n",
                "+    static SEAM: u32 = 1;\n",
                "+}\n",
            );
            let patch = source_hunks_patch(diff, &|rel| {
                (rel == "src/thing.rs").then(|| comment_tip.clone())
            });
            assert!(!patch.contains("SEAM"), "{patch}");

            let skipped_module_tip = [
                "pub fn live() -> u32 {",
                "    1",
                "}",
                "",
                "/// Tests.",
                "#[rustfmt::skip]",
                "#[cfg(test)]",
                "mod tests {",
                "    #[test]",
                "    fn fails_without_fix() {",
                "        assert!(false);",
                "    }",
                "}",
            ]
            .join("\n");
            let diff = concat!(
                "diff --git a/src/thing.rs b/src/thing.rs\n",
                "index 1111111..2222222 100644\n",
                "--- a/src/thing.rs\n",
                "+++ b/src/thing.rs\n",
                "@@ -3,0 +4,10 @@\n",
                "+\n",
                "+/// Tests.\n",
                "+#[rustfmt::skip]\n",
                "+#[cfg(test)]\n",
                "+mod tests {\n",
                "+    #[test]\n",
                "+    fn fails_without_fix() {\n",
                "+        assert!(false);\n",
                "+    }\n",
                "+}\n",
            );
            let patch = source_hunks_patch(diff, &|rel| {
                (rel == "src/thing.rs").then(|| skipped_module_tip.clone())
            });
            assert!(!patch.contains("fails_without_fix"), "{patch}");
        })
    }

    /// A pure deletion counts by the lines around it: inside a test-only item
    /// it is test code, directly above or below the item it is source.
    #[test]
    fn a_deletion_counts_by_the_lines_around_it() {
        crate::mnemo2::test_budget::within_budget_sync("a_deletion_counts_by_the_lines_around_it", move || {
            let tip = [
                "fn before() {",
                "    let a = 1;",
                "}",
                "#[cfg(test)]",
                "fn helper() {",
                "    let b = 2;",
                "    let c = 3;",
                "}",
                "fn after() {",
                "    let d = 4;",
                "}",
            ]
            .join("\n");
            let diff = concat!(
                "diff --git a/src/thing.rs b/src/thing.rs\n",
                "index 1111111..2222222 100644\n",
                "--- a/src/thing.rs\n",
                "+++ b/src/thing.rs\n",
                "@@ -4 +3,0 @@\n",
                "-let deleted_above = 1;\n",
                "@@ -7 +6,0 @@\n",
                "-let deleted_inside = 2;\n",
                "@@ -9 +8,0 @@\n",
                "-let deleted_below = 3;\n",
            );
            let patch = source_hunks_patch(diff, &|rel| {
                (rel == "src/thing.rs").then(|| tip.clone())
            });
            assert!(patch.contains("deleted_above"), "{patch}");
            assert!(!patch.contains("deleted_inside"), "{patch}");
            assert!(patch.contains("deleted_below"), "{patch}");
        })
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn parse_missed_mutants() {
        let missed = concat!(
            "src/memory/indexer.rs:12:5: replace + with - in add\n",
            "mnemo2/src/lib/x.ts:3:1: delete function foo\n",
            "not a mutant line\n",
        );
        let mutants = parse_missed(missed);
        assert_eq!(
            mutants,
            vec![
                Mutant {
                    file: "src/memory/indexer.rs".to_string(),
                    line: 12,
                    text: "replace + with - in add".to_string(),
                },
                Mutant {
                    file: "mnemo2/src/lib/x.ts".to_string(),
                    line: 3,
                    text: "delete function foo".to_string(),
                },
                Mutant {
                    file: String::new(),
                    line: 0,
                    text: "not a mutant line".to_string(),
                },
            ]
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn prove_regression_red_on_real_repo() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        std::fs::create_dir_all(root.join("target")).expect("target dir");
        std::fs::write(root.join("target/warm.txt"), "warm\n").expect("warm cache");
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(red_script())),
            None,
            "demo".to_string(),
            None,
        )
            .await
            .expect("proof");
        match outcome {
            RedOutcome::Red { output } => assert!(output.contains("FAILED"), "{output}"),
            other => panic!("expected Red, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\n"
        );
        assert!(
            root.join("tests/demo.txt").exists(),
            "the regression test survives the reverse apply"
        );
        assert!(
            root.join("target/warm.txt").exists(),
            "the ignored build cache survives the restore"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn prove_regression_not_red_when_test_ignores_the_fix() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(blind_script())),
            None,
            "demo".to_string(),
            None,
        )
        .await
        .expect("proof");
        match outcome {
            RedOutcome::NotRed { output } => assert!(output.contains("demo ... ok"), "{output}"),
            other => panic!("expected NotRed, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\n"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn prove_regression_restores_after_an_inconclusive_second_run() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(silent_script())),
            None,
            "demo".to_string(),
            None,
        )
        .await
        .expect("proof");
        match outcome {
            RedOutcome::Inconclusive { reason } => {
                assert!(reason.contains("did not run"), "{reason}");
            }
            other => panic!("expected Inconclusive, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn prove_regression_restores_after_a_failed_reverse_apply() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        // The test's own side effect is what breaks the reverse apply: the
        // proof must still put the checkout back at the tip afterwards.
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(scribbling_script())),
            None,
            "demo".to_string(),
            None,
        )
        .await
        .expect("proof");
        match outcome {
            RedOutcome::Inconclusive { reason } => {
                assert!(reason.contains("reverse-applied"), "{reason}");
            }
            other => panic!("expected Inconclusive, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\n"
        );
    }

    /// Plan 35da667e step 4 (review A row 12): when the source patch cannot be
    /// reversed at all — here `git apply` cannot even start — the proof reports
    /// the failure and still puts the checkout back at its tip, so nothing of
    /// the run is left behind. (The "patch does not fit" branch is the
    /// scribbling test above; this is the spawn-error branch.)
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn reversing_a_patch_that_does_not_apply_leaves_the_checkout_untouched() {
        let scratch = scratch_dir("reverse-apply-failure");
        let root = scratch.join("repo");
        std::fs::create_dir_all(&root).expect("repo dir");
        let (base, tip) = demo_repo(&root);
        APPLY_SEAM.with(|cell| {
            *cell.borrow_mut() = Some((
                "apply".to_string(),
                "mnemo-no-such-git-program".to_string(),
                Vec::new(),
            ))
        });
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(red_script())),
            None,
            "demo".to_string(),
            None,
        )
        .await;
        APPLY_SEAM.with(|cell| *cell.borrow_mut() = None);
        match outcome.expect("the failure is reported as an outcome, not an Err") {
            RedOutcome::Inconclusive { reason } => {
                assert!(reason.contains("could not be reverse-applied"), "{reason}");
                assert!(reason.contains("could not run git"), "{reason}");
            }
            other => panic!("expected Inconclusive, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip, "back at the tip");
        assert_eq!(
            git_in(&root, &["status", "--porcelain", "-uall"]),
            "",
            "the failed run left nothing in the checkout"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\n",
            "the working tree still holds the tip's fix"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn prove_regression_refuses_a_dirty_checkout() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        std::fs::write(root.join("scratch.txt"), "work in progress\n").expect("untracked file");
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(red_script())),
            None,
            "demo".to_string(),
            None,
        )
        .await
        .expect("proof");
        assert!(
            matches!(outcome, RedOutcome::Inconclusive { .. }),
            "{outcome:?}"
        );
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(
            std::fs::read_to_string(root.join("scratch.txt")).expect("untracked file"),
            "work in progress\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\n"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn prove_regression_mixed_file_reverts_only_source() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip, tip_text) = mixed_repo(&root);
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(mixed_script())),
            None,
            "demo".to_string(),
            None,
        )
        .await
        .expect("proof");
        // Red only when the split was right: the source hunk was reverted AND
        // the added test line survived. A proof that reverted the test hunk too
        // (or dropped the source hunk) lands on NotRed and fails here.
        match outcome {
            RedOutcome::Red { output } => assert!(output.contains("FAILED"), "{output}"),
            other => panic!("expected Red, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("lib.rs")).expect("lib"),
            tip_text
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn crlf_repo_proves_red() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo_with_eol(&root, "\r\n");
        let outcome = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(crlf_red_script())),
            None,
            "demo".to_string(),
            None,
        )
        .await
        .expect("proof");
        // A patch that lost its `\r` cannot be reverse-applied, so the proof
        // would stop at Inconclusive instead of proving red.
        match outcome {
            RedOutcome::Red { output } => assert!(output.contains("FAILED"), "{output}"),
            other => panic!("expected Red, got {other:?}"),
        }
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\r\n"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn restore_checkout_restores_the_tip_and_keeps_ignored_files() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (_base, tip) = demo_repo(&root);
        std::fs::create_dir_all(root.join("target")).expect("target dir");
        std::fs::write(root.join("target/warm.txt"), "warm\n").expect("warm cache");
        std::fs::write(root.join("src.txt"), "reverted\n").expect("dirty source");
        std::fs::write(root.join("scratch.txt"), "leftover\n").expect("untracked file");
        restore_checkout(&CliGit, &root, &tip).await.expect("restore");
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\n"
        );
        assert!(
            root.join("target/warm.txt").exists(),
            "`clean` must not use -x"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn dropped_proof_restores_the_checkout() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        let proof = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(slow_second_run_script())),
            None,
            "demo".to_string(),
            None,
        );
        // The second run hangs, so the future is dropped while the checkout is
        // reverse-applied: the guard's drop must put it back.
        let waited = tokio::time::timeout(Duration::from_secs(5), proof).await;
        assert!(
            waited.is_err(),
            "the proof must still be in flight when it is dropped"
        );
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\n"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn dropped_proof_mid_apply_restores_the_checkout() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        let tools = tempfile::tempdir().expect("tools");
        // A wrapper that copies the patch away (the proof's own patch
        // directory goes with the dropped future), sleeps 3 s, then runs the
        // same `git apply -R` on the copy: the apply is slow by construction,
        // not by machine load.
        let copy = tools.path().join("patch.copy");
        let seam = if cfg!(windows) {
            let script = tools.path().join("slow.ps1");
            std::fs::write(
                &script,
                format!(
                    "Copy-Item -LiteralPath $args[5] -Destination '{copy}'
Start-Sleep -Seconds 3
& $args[0] $args[1] $args[2] $args[3] $args[4] '{copy}'
",
                    copy = copy.display()
                ),
            )
            .expect("script");
            (
                "apply".to_string(),
                "powershell".to_string(),
                vec![
                    "-NoProfile".to_string(),
                    "-File".to_string(),
                    script.to_string_lossy().into_owned(),
                ],
            )
        } else {
            (
                "apply".to_string(),
                "sh".to_string(),
                vec![
                    "-c".to_string(),
                    format!(
                        "cp \"$6\" '{copy}'; sleep 3; exec \"$1\" \"$2\" \"$3\" \"$4\" \"$5\" '{copy}'",
                        copy = copy.display()
                    ),
                    "sh".to_string(),
                ],
            )
        };
        APPLY_SEAM.with(|cell| *cell.borrow_mut() = Some(seam));
        let proof = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(slow_second_run_script())),
            None,
            "demo".to_string(),
            None,
        );
        // Drive the proof until the wrapper's first action (the patch copy)
        // is visible, i.e. the apply is really running, then drop the proof.
        {
            tokio::pin!(proof);
            let marker = async {
                for _ in 0..3000 {
                    if copy.exists() {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                false
            };
            tokio::select! {
                finished = &mut proof => {
                    APPLY_SEAM.with(|cell| *cell.borrow_mut() = None);
                    panic!("the proof finished before the apply started: {finished:?}");
                }
                seen = marker => {
                    APPLY_SEAM.with(|cell| *cell.borrow_mut() = None);
                    assert!(seen, "the apply wrapper never started within 60 s");
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
        assert_eq!(
            std::fs::read_to_string(root.join("src.txt")).expect("source"),
            "fixed\n"
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn dropped_proof_mid_restore_leaves_the_checkout_clean() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        let tools = tempfile::tempdir().expect("tools");
        let started = tools.path().join("reset.started");
        // A wrapper for the restore's `git reset`: it marks its start, sleeps
        // 3 s, leaves a late untracked file (what an orphaned restore child
        // does after the guard restored), then runs the real reset.
        let seam = if cfg!(windows) {
            let script = tools.path().join("slow-reset.ps1");
            std::fs::write(
                &script,
                format!(
                    "Set-Content -Path '{started}' -Value x
Start-Sleep -Seconds 3
Set-Content -Path leftover.txt -Value late
$rest = $args[1..($args.Length-1)]
& $args[0] @rest
",
                    started = started.display()
                ),
            )
            .expect("script");
            (
                "reset".to_string(),
                "powershell".to_string(),
                vec![
                    "-NoProfile".to_string(),
                    "-File".to_string(),
                    script.to_string_lossy().into_owned(),
                ],
            )
        } else {
            (
                "reset".to_string(),
                "sh".to_string(),
                vec![
                    "-c".to_string(),
                    format!(
                        ": > '{started}'; sleep 3; echo late > leftover.txt; exec \"$@\"",
                        started = started.display()
                    ),
                    "sh".to_string(),
                ],
            )
        };
        APPLY_SEAM.with(|cell| *cell.borrow_mut() = Some(seam));
        // Red once the source is reverted, and it leaves an untracked file.
        let script = if cfg!(windows) {
            "if ((Get-Content src.txt) -eq 'fixed') { 'demo ... ok' } else { Set-Content leftover.txt scratch; 'demo ... FAILED'; exit 1 }"
        } else {
            "if [ \"$(cat src.txt)\" = fixed ]; then echo 'demo ... ok'; else echo scratch > leftover.txt; echo 'demo ... FAILED'; exit 1; fi"
        };
        let proof = prove_regression(
            &CliGit,
            root.clone(),
            base,
            tip.clone(),
            Some(cfg_for(script.to_string())),
            None,
            "demo".to_string(),
            None,
        );
        {
            tokio::pin!(proof);
            let marker = async {
                for _ in 0..3000 {
                    if started.exists() {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                false
            };
            tokio::select! {
                finished = &mut proof => {
                    APPLY_SEAM.with(|cell| *cell.borrow_mut() = None);
                    panic!("the proof finished before the restore started: {finished:?}");
                }
                seen = marker => {
                    APPLY_SEAM.with(|cell| *cell.borrow_mut() = None);
                    assert!(seen, "the restore wrapper never started within 60 s");
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git_in(&root, &["status", "--porcelain", "-uall"]), "");
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn reap_inflight_kills_and_reaps_a_running_child() {
        let dir = tempfile::tempdir().expect("dir");
        let guard = RestoreGuard::new(dir.path(), "tip");
        let mut command = if cfg!(windows) {
            let mut command = tokio::process::Command::new("powershell");
            command.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 60"]);
            command
        } else {
            let mut command = tokio::process::Command::new("sleep");
            command.arg("60");
            command
        };
        let child = command.kill_on_drop(true).spawn().expect("spawn");
        *guard.inflight.lock().expect("slot") = Some(child);
        let begun = std::time::Instant::now();
        assert!(guard.reap_inflight(), "the child must be reaped");
        assert!(
            begun.elapsed() < Duration::from_secs(4),
            "reaping took {:?}",
            begun.elapsed()
        );
        assert!(guard.inflight.lock().expect("slot").is_none());
        assert!(guard.reap_inflight(), "no child counts as reaped");
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn timed_out_proof_kills_child_tree() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().to_path_buf();
        let marker = root.join("marker.txt");
        // The command starts a CHILD process of its own that writes a marker
        // after 3 s, then the command itself hangs: killing only the shell
        // would let the child write the marker and leak past the run.
        let script = if cfg!(windows) {
            let child = root.join("child.ps1");
            std::fs::write(
                &child,
                format!(
                    "Start-Sleep -Seconds 3; Set-Content -Path '{}' -Value leaked",
                    marker.display()
                ),
            )
            .expect("child script");
            format!(
                "Start-Process -WindowStyle Hidden -FilePath powershell -ArgumentList '-NoProfile','-File','{}' | Out-Null; Start-Sleep -Seconds 60",
                child.display()
            )
        } else {
            let child = root.join("child.sh");
            std::fs::write(
                &child,
                format!("sleep 3; echo leaked > '{}'", marker.display()),
            )
            .expect("child script");
            format!("sh '{}' & sleep 60", child.display())
        };
        let run = run_shell(&script, &root, Duration::from_secs(1), None, false)
            .await
            .expect("run");
        assert!(matches!(run, ShellRun::TimedOut), "the run must time out");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            !marker.exists(),
            "a timed-out proof left a child running that wrote {}",
            marker.display()
        );
    }

    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn run_mutation_refuses_a_dirty_checkout() {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().to_path_buf();
        let (base, tip) = demo_repo(&root);
        // A command that would leave a trace if the run ever started.
        let command = if cfg!(windows) {
            "Set-Content ran.txt 'ran'"
        } else {
            "echo ran > ran.txt"
        };
        let cfg = MutationCfg {
            command: command.to_string(),
            missed: "{out}/mutants.out/missed.txt".to_string(),
            auto: true,
            sweep: None,
        };
        std::fs::write(root.join("scratch.txt"), "work in progress\n").expect("untracked file");
        let error = run_mutation(
            &CliGit,
            root.clone(),
            root.clone(),
            base,
            tip.clone(),
            cfg,
            "worker-1".to_string(),
            None,
        )
        .await
        .expect_err("a dirty checkout must be refused");
        assert!(error.contains("clean"), "{error}");
        assert!(
            !root.join(".coding/tmp/mutation/worker-1").exists(),
            "nothing may be prepared for a refused run"
        );
        assert!(!root.join("ran.txt").exists(), "the tool must not have run");
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), tip);
    }

    /// Plan d3336a8a (finding proofConfigDir): a proof takes its machine slot in
    /// the RUNTIME's config dir — the same pool as the instance's own heavy
    /// commands — never in a re-resolved `~/.mnemo`. A held slot in the temp
    /// config dir makes the proof wait, and the real home directory is never
    /// touched.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_proof_takes_its_slot_in_the_runtime_config_dir() {
        let dir = tempfile::tempdir().expect("dir");
        let config_dir = dir.path().to_path_buf();
        let slots_dir = mnemo::machine_slots::default_dir(&config_dir);
        let slots = HeavySlots::new(slots_dir.clone(), 1);
        let held = slots
            .try_take()
            .guard()
            .expect("the temp dir's only slot is free");
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            drop(held);
        });
        let probe = HeavySlots::new(slots_dir, 1);
        let started = std::time::Instant::now();
        let run = run_shell(
            "echo proof",
            &config_dir,
            Duration::from_secs(120),
            Some(&probe),
            false,
        )
        .await
        .expect("the proof command runs");
        let elapsed = started.elapsed();
        release.join().expect("release thread");
        assert!(
            matches!(run, ShellRun::Finished { success: true, .. }),
            "the proof ran to completion"
        );
        assert!(
            elapsed >= Duration::from_millis(900),
            "the proof queued for the slot held in its own config dir, took {elapsed:?}"
        );
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn load_proof_config_defaults_for_a_cargo_project() {
        let dir = tempfile::tempdir().expect("root");
        let root = dir.path();
        assert_eq!(load_proof_config(root), ProofConfig::default());
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("cargo");
        let config = load_proof_config(root);
        assert_eq!(
            config.regression,
            Some(RegressionCfg {
                command: "cargo test --workspace -- {name}".to_string(),
                ran: "{name} ... ".to_string(),
            })
        );
        assert_eq!(config.mutation, None);
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn load_proof_config_reads_the_tables() {
        let dir = tempfile::tempdir().expect("root");
        let root = dir.path();
        std::fs::create_dir_all(root.join(".coding")).expect("coding dir");
        std::fs::write(
            root.join(".coding/checks.toml"),
            concat!(
                "commands = [\"cargo test --workspace\"]\n",
                "[regression]\n",
                "command = \"cargo test --workspace -- {name}\"\n",
                "ran = \"{name} ... \"\n",
                "[mutation]\n",
                "command = \"cargo mutants --in-diff {diff} --output {out}\"\n",
                "missed = \"{out}/mutants.out/missed.txt\"\n",
            ),
        )
        .expect("checks");
        let config = load_proof_config(root);
        assert_eq!(
            config.regression,
            Some(RegressionCfg {
                command: "cargo test --workspace -- {name}".to_string(),
                ran: "{name} ... ".to_string(),
            })
        );
        assert_eq!(
            config.mutation,
            Some(MutationCfg {
                command: "cargo mutants --in-diff {diff} --output {out}".to_string(),
                missed: "{out}/mutants.out/missed.txt".to_string(),
                auto: true,
                sweep: None,
            })
        );
    }

    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn load_proof_config_forgets_a_malformed_file() {
        let dir = tempfile::tempdir().expect("root");
        let root = dir.path();
        std::fs::create_dir_all(root.join(".coding")).expect("coding dir");
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("cargo");
        std::fs::write(root.join(".coding/checks.toml"), "commands = [oops\n").expect("checks");
        assert_eq!(load_proof_config(root), ProofConfig::default());
    }

    #[test]
    fn load_proof_config_reads_an_optional_sweep() {
        crate::mnemo2::test_budget::within_budget_sync("load_proof_config_reads_an_optional_sweep", move || {
            let dir = tempfile::tempdir().expect("root");
            let root = dir.path();
            std::fs::create_dir_all(root.join(".coding")).expect("coding dir");
            let checks = |sweep: &str| {
                format!(
                    "[mutation]\ncommand = \"cargo mutants --in-diff {{diff}} --output {{out}}\"\nmissed = \"{{out}}/mutants.out/missed.txt\"\n{sweep}"
                )
            };

            std::fs::write(
                root.join(".coding/checks.toml"),
                checks("sweep = \"cargo mutants --in-place --in-diff {diff} --output {out} -- {tests}\"\n"),
            )
            .expect("checks with a sweep");
            let with = load_proof_config(root).mutation.expect("the mutation table");
            assert_eq!(
                with.sweep.as_deref(),
                Some("cargo mutants --in-place --in-diff {diff} --output {out} -- {tests}")
            );
            assert_eq!(with.command, "cargo mutants --in-diff {diff} --output {out}");
            assert_eq!(with.missed, "{out}/mutants.out/missed.txt");

            std::fs::write(root.join(".coding/checks.toml"), checks("")).expect("checks without");
            let without = load_proof_config(root).mutation.expect("the mutation table");
            assert_eq!(without.sweep, None, "no sweep key means no sweep");
            assert_eq!(without.command, "cargo mutants --in-diff {diff} --output {out}");
            // The blocking run's wire shape does not change for a project
            // without a sweep.
            let wire = serde_json::to_value(&without).expect("encode");
            assert!(wire.get("sweep").is_none(), "{wire}");
            let back: MutationCfg = serde_json::from_value(wire).expect("decode");
            assert_eq!(back, without);
        })
    }

    /// `[mutation] auto` decides whether Mnemo runs the check by itself: a table
    /// that writes `auto = false` loads false, and one without the key loads
    /// true so every project that never wrote it keeps the automatic run
    /// (decision 2026-12-02).
    #[test]
    fn load_proof_config_reads_mutation_auto() {
        crate::mnemo2::test_budget::within_budget_sync("load_proof_config_reads_mutation_auto", move || {
            let dir = tempfile::tempdir().expect("root");
            let root = dir.path();
            std::fs::create_dir_all(root.join(".coding")).expect("coding dir");
            let checks = |auto: &str| {
                format!(
                    "[mutation]\ncommand = \"cargo mutants --in-diff {{diff}} --output {{out}}\"\nmissed = \"{{out}}/mutants.out/missed.txt\"\n{auto}"
                )
            };

            std::fs::write(root.join(".coding/checks.toml"), checks("auto = false\n"))
                .expect("checks with auto off");
            let off = load_proof_config(root).mutation.expect("the mutation table");
            assert!(!off.auto, "auto = false loads false");
            // The key travels in the wire shape a remote node reads.
            let wire = serde_json::to_value(&off).expect("encode");
            assert_eq!(wire.get("auto"), Some(&serde_json::Value::Bool(false)), "{wire}");

            std::fs::write(root.join(".coding/checks.toml"), checks("")).expect("checks without");
            let on = load_proof_config(root).mutation.expect("the mutation table");
            assert!(on.auto, "a table that names no auto key keeps the automatic run");
            assert_eq!(on.command, "cargo mutants --in-diff {diff} --output {out}");
        })
    }

    #[test]
    fn mutation_test_selection_maps_modules() {
        crate::mnemo2::test_budget::within_budget_sync("mutation_test_selection_maps_modules", move || {
            let select = |paths: &[&str]| {
                let changed: Vec<String> = paths.iter().map(|path| (*path).to_string()).collect();
                mutation_test_selection(&changed)
            };
            // `src/` is the mnemo crate, `src-tauri/src/` the app; `mod.rs` is
            // its folder's module.
            assert_eq!(
                select(&["src/agent/dispatch.rs", "src/tool/agent/mod.rs"]),
                "agent::dispatch tool::agent"
            );
            assert_eq!(
                select(&["src-tauri/src/mnemo2/team/proving.rs"]),
                "mnemo2::team::proving"
            );
            // A crate root runs everything, wherever it sits in the list.
            assert_eq!(select(&["src/lib.rs"]), "");
            assert_eq!(select(&["src/agent/dispatch.rs", "src-tauri/src/main.rs"]), "");
            assert_eq!(select(&["src/mod.rs"]), "");
            // Nothing Rust and non-test selects nothing, which is also "all".
            assert_eq!(select(&["docs/FEATURES.md"]), "");
            assert_eq!(select(&[]), "");
            // A test file selects nothing of its own; its module's other
            // files still do.
            assert_eq!(
                select(&[
                    "src-tauri/src/mnemo2/team/tests.rs",
                    "src-tauri/src/mnemo2/team/proof.rs",
                    "src/memory/indexer/tests/openspec.rs",
                    "tests/cli.rs",
                ]),
                "mnemo2::team::proof"
            );
            assert_eq!(select(&["src-tauri/src/mnemo2/team/tests.rs"]), "");
            // Another root maps to nothing: its own `lib.rs` is no crate root
            // of ours.
            assert_eq!(
                select(&["src-tauri/mnemo2-app/src/lib.rs", "src/agent/dispatch.rs"]),
                "agent::dispatch"
            );
            // Distinct and sorted, whatever the order of the change.
            assert_eq!(
                select(&["src/b.rs", "src/a.rs", "src/b.rs", "src/a/mod.rs"]),
                "a b"
            );
            // A name that is no plain identifier never reaches the shell: the
            // full tests run instead.
            assert_eq!(select(&["src/a-b.rs", "src/c.rs"]), "");
            assert_eq!(select(&["src/a;b.rs"]), "");
        })
    }

    /// What [`sweep_repo`] builds.
    struct SweepRepo {
        /// Owns every folder below; keep it alive for the test.
        _dir: tempfile::TempDir,
        main_root: PathBuf,
        checkout: PathBuf,
        base: String,
        tip: String,
        fake: std::sync::Arc<crate::mnemo2::git_fake::FakeGit>,
    }

    /// A fake repository for a sweep: a `base` commit and a `tip` commit that
    /// changes two source files, a test file and a doc, with the diff the fake
    /// answers `git diff --no-color` with.
    fn sweep_repo() -> SweepRepo {
        let dir = tempfile::tempdir().expect("repos");
        let main_root = dir.path().join("main");
        let checkout = dir.path().join("sweep");
        let fake = crate::mnemo2::git_fake::FakeGit::new();
        let base = fake.seed(&checkout, "main", "base", &[("README.md", "seed\n")]);
        let tip = fake.commit_files(
            &checkout,
            "change",
            &[
                ("src/agent/dispatch.rs", "pub fn a() {}\n"),
                ("src/tool/agent/mod.rs", "pub fn b() {}\n"),
                ("src/agent/tests.rs", "// tests\n"),
                ("docs/NOTES.md", "notes\n"),
            ],
        );
        fake.stub_run(&["diff", "--no-color"], "diff --git a/src/agent/dispatch.rs b/src/agent/dispatch.rs\n");
        SweepRepo {
            _dir: dir,
            main_root,
            checkout,
            base,
            tip,
            fake,
        }
    }

    /// A sweep configuration whose command only shows what it was given.
    fn sweep_cfg() -> MutationCfg {
        MutationCfg {
            command: "blocking {diff}".to_string(),
            missed: "{out}/mutants.out/missed.txt".to_string(),
            auto: true,
            sweep: Some("sweep --diff {diff} --out {out} --tests {tests}".to_string()),
        }
    }

    /// The folder a sweep with `key` owns under `main_root`.
    fn sweep_out(main_root: &Path, key: &str) -> PathBuf {
        main_root
            .join(".coding")
            .join("tmp")
            .join("mutation-sweep")
            .join(key)
    }

    /// Install a shell seam for a sweep: it records the `(script, cwd)` of
    /// each run, writes `missed` (when given) as the tool's missed-mutant
    /// file under `out`, and answers `finished` (`false`: the run timed out).
    fn install_sweep_seam(
        out: PathBuf,
        missed: Option<&'static str>,
        finished: bool,
    ) -> std::sync::Arc<std::sync::Mutex<Vec<(String, PathBuf)>>> {
        install_sweep_seam_output(out, missed, finished, "cargo mutants: some mutants were missed\n")
    }

    /// [`install_sweep_seam`] with the finished run's own output: the seam
    /// style [`run_mutation_sweep_names_a_missing_missed_file`] uses, for a
    /// tool that prints one of [`NO_MUTANTS_MARKERS`].
    fn install_sweep_seam_output(
        out: PathBuf,
        missed: Option<&'static str>,
        finished: bool,
        output: &'static str,
    ) -> std::sync::Arc<std::sync::Mutex<Vec<(String, PathBuf)>>> {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = calls.clone();
        SHELL_SEAM.with(|cell| {
            *cell.borrow_mut() = Some(std::sync::Arc::new(move |script: &str, cwd: &Path| {
                recorder
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push((script.to_string(), cwd.to_path_buf()));
                if let Some(text) = missed {
                    let folder = out.join("mutants.out");
                    std::fs::create_dir_all(&folder).expect("tool output folder");
                    std::fs::write(folder.join("missed.txt"), text).expect("missed file");
                }
                if finished {
                    ShellRun::Finished {
                        success: false,
                        output: output.to_string(),
                    }
                } else {
                    ShellRun::TimedOut
                }
            }));
        });
        calls
    }

    #[tokio::test]
    async fn run_mutation_sweep_refuses_without_a_sweep_command() {
        crate::mnemo2::test_budget::within_budget("run_mutation_sweep_refuses_without_a_sweep_command", async move {
            let dir = tempfile::tempdir().expect("root");
            let cfg = MutationCfg {
                sweep: None,
                ..sweep_cfg()
            };
            // The refusal comes before any git call: no repository exists.
            let error = run_mutation_sweep(
                &CliGit,
                dir.path().to_path_buf(),
                dir.path().to_path_buf(),
                "base".to_string(),
                "tip".to_string(),
                cfg,
                "worker-1".to_string(),
                Duration::from_secs(60),
            )
            .await
            .expect_err("a project without a sweep command is refused");
            assert!(error.contains("sweep"), "{error}");
            assert!(
                !dir.path().join(".coding").exists(),
                "nothing may be prepared for a refused sweep"
            );
        })
        .await
    }

    #[tokio::test]
    async fn run_mutation_sweep_reports_missed_mutants() {
        crate::mnemo2::test_budget::within_budget("run_mutation_sweep_reports_missed_mutants", async move {
            let SweepRepo { _dir, main_root, checkout, base, tip, fake } = sweep_repo();
            let out = sweep_out(&main_root, "worker-1");
            let calls = install_sweep_seam(
                out.clone(),
                Some(concat!(
                    "src/agent/dispatch.rs:12:5: replace + with - in add\n",
                    "src/tool/agent/mod.rs:3:1: replace b with ()\n",
                )),
                true,
            );
            let outcome = run_mutation_sweep(
                fake.as_ref(),
                main_root.clone(),
                checkout.clone(),
                base,
                tip.clone(),
                sweep_cfg(),
                "worker-1".to_string(),
                Duration::from_secs(90 * 60),
            )
            .await;
            SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
            let mutants = outcome.expect("the sweep reports its missed mutants");
            assert_eq!(
                mutants,
                vec![
                    Mutant {
                        file: "src/agent/dispatch.rs".to_string(),
                        line: 12,
                        text: "replace + with - in add".to_string(),
                    },
                    Mutant {
                        file: "src/tool/agent/mod.rs".to_string(),
                        line: 3,
                        text: "replace b with ()".to_string(),
                    },
                ]
            );
            // {diff}, {out} and {tests} are filled in; the test file and the doc
            // select nothing, so only the two source modules do.
            let recorded = calls.lock().unwrap_or_else(|error| error.into_inner()).clone();
            assert_eq!(
                recorded,
                vec![(
                    format!(
                        "sweep --diff {} --out {} --tests agent::dispatch tool::agent",
                        out.join("change.diff").display(),
                        out.display()
                    ),
                    checkout.clone()
                )],
                "one run, in the sweep checkout, with the selection substituted"
            );
            assert_eq!(
                std::fs::read_to_string(out.join("change.diff")).expect("the diff the tool reads"),
                "diff --git a/src/agent/dispatch.rs b/src/agent/dispatch.rs\n"
            );
            assert_eq!(fake.status_text(&checkout), "", "the sweep left the checkout clean");
            assert_eq!(fake.tip(&checkout), tip);
        })
        .await
    }

    #[tokio::test]
    async fn run_mutation_sweep_refuses_a_checkout_that_is_not_the_tip() {
        crate::mnemo2::test_budget::within_budget("run_mutation_sweep_refuses_a_checkout_that_is_not_the_tip", async move {
            let SweepRepo { _dir, main_root, checkout, base, tip, fake } = sweep_repo();
            let calls = install_sweep_seam(sweep_out(&main_root, "worker-1"), Some(""), true);
            // Untracked work in the checkout: the sweep would mutate it.
            std::fs::write(checkout.join("scratch.txt"), "work in progress\n").expect("scratch");
            let dirty = run_mutation_sweep(
                fake.as_ref(),
                main_root.clone(),
                checkout.clone(),
                base.clone(),
                tip.clone(),
                sweep_cfg(),
                "worker-1".to_string(),
                Duration::from_secs(60),
            )
            .await
            .expect_err("a dirty checkout is refused");
            assert!(dirty.contains("clean"), "{dirty}");
            std::fs::remove_file(checkout.join("scratch.txt")).expect("remove scratch");
            // A checkout at another commit than the tip.
            let stale = run_mutation_sweep(
                fake.as_ref(),
                main_root.clone(),
                checkout.clone(),
                tip.clone(),
                base.clone(),
                sweep_cfg(),
                "worker-1".to_string(),
                Duration::from_secs(60),
            )
            .await
            .expect_err("a checkout that is not at the tip is refused");
            SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
            assert!(stale.contains(&base), "{stale}");
            assert!(
                calls.lock().unwrap_or_else(|error| error.into_inner()).is_empty(),
                "the tool must not have run"
            );
            assert!(!main_root.exists(), "nothing may be prepared for a refused sweep");
        })
        .await
    }

    #[tokio::test]
    async fn run_mutation_sweep_names_a_missing_missed_file() {
        crate::mnemo2::test_budget::within_budget("run_mutation_sweep_names_a_missing_missed_file", async move {
            let SweepRepo { _dir, main_root, checkout, base, tip, fake } = sweep_repo();
            install_sweep_seam(sweep_out(&main_root, "worker-1"), None, true);
            let outcome = run_mutation_sweep(
                fake.as_ref(),
                main_root.clone(),
                checkout,
                base,
                tip,
                sweep_cfg(),
                "worker-1".to_string(),
                Duration::from_secs(60),
            )
            .await;
            SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
            let error = outcome.expect_err("a finished run without its file is an error");
            assert!(error.contains("missed.txt"), "{error}");
            assert!(error.contains("some mutants were missed"), "the tool's output: {error}");
        })
        .await
    }

    /// A finished sweep whose diff has nothing to mutate writes no missed
    /// file: that is a clean sweep with no mutants, not a broken run.
    #[tokio::test]
    async fn run_mutation_sweep_with_no_mutants_is_clean() {
        crate::mnemo2::test_budget::within_budget("run_mutation_sweep_with_no_mutants_is_clean", async move {
            let SweepRepo { _dir, main_root, checkout, base, tip, fake } = sweep_repo();
            install_sweep_seam_output(
                sweep_out(&main_root, "worker-1"),
                None,
                true,
                "INFO No mutants to filter\n",
            );
            let mutants = run_mutation_sweep(
                fake.as_ref(),
                main_root.clone(),
                checkout,
                base,
                tip,
                sweep_cfg(),
                "worker-1".to_string(),
                Duration::from_secs(60),
            )
            .await
            .expect("a diff with no mutable code is a clean sweep");
            SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
            assert!(mutants.is_empty(), "a clean sweep found none: {mutants:?}");
        })
        .await
    }

    /// The blocking run has the same clean outcome: a diff of tests and docs
    /// alone must not fail a worker's mutation check.
    #[tokio::test]
    async fn run_mutation_with_no_mutants_is_clean() {
        crate::mnemo2::test_budget::within_budget("run_mutation_with_no_mutants_is_clean", async move {
            let SweepRepo { _dir, main_root, checkout, base, tip, fake } = sweep_repo();
            install_sweep_seam_output(
                main_root.join(".coding/tmp/mutation/worker-1"),
                None,
                true,
                "INFO No mutants to filter\n",
            );
            let mutants = run_mutation(
                fake.as_ref(),
                main_root.clone(),
                checkout,
                base,
                tip,
                sweep_cfg(),
                "worker-1".to_string(),
                None,
            )
            .await
            .expect("a diff with no mutable code is a clean run");
            SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
            assert!(mutants.is_empty(), "a clean run found none: {mutants:?}");
        })
        .await
    }

    #[tokio::test]
    async fn run_mutation_sweep_stopped_by_its_limit_lists_what_it_found() {
        crate::mnemo2::test_budget::within_budget("run_mutation_sweep_stopped_by_its_limit_lists_what_it_found", async move {
            let SweepRepo { _dir, main_root, checkout, base, tip, fake } = sweep_repo();
            install_sweep_seam(
                sweep_out(&main_root, "worker-1"),
                Some("src/agent/dispatch.rs:12:5: replace + with - in add\n"),
                false,
            );
            let outcome = run_mutation_sweep(
                fake.as_ref(),
                main_root.clone(),
                checkout,
                base,
                tip,
                sweep_cfg(),
                "worker-1".to_string(),
                Duration::from_secs(90 * 60),
            )
            .await;
            SHELL_SEAM.with(|cell| *cell.borrow_mut() = None);
            let error = outcome.expect_err("a run past its limit is an error");
            assert!(
                error.starts_with("mutation sweep stopped after 90 min"),
                "{error}"
            );
            assert!(
                error.contains("src/agent/dispatch.rs:12:5: replace + with - in add"),
                "the mutants found so far: {error}"
            );
        })
        .await
    }

    /// The real shell runs the sweep: the command sees the selection, writes
    /// its missed file and runs below normal priority.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn run_mutation_sweep_runs_at_low_priority() {
        let SweepRepo { _dir, main_root, checkout, base, tip, fake } = sweep_repo();
        let sweep = if cfg!(windows) {
            concat!(
                "New-Item -ItemType Directory -Force '{out}/mutants.out' | Out-Null; ",
                "Set-Content -Path '{out}/tests.txt' -Value '{tests}'; ",
                "Set-Content -Path '{out}/priority.txt' -Value (Get-Process -Id $PID).PriorityClass; ",
                "Set-Content -Path '{out}/mutants.out/missed.txt' -Value @('src/a.rs:3:5: replace x with y', 'src/b.rs:9:1: delete statement')"
            )
        } else {
            concat!(
                "mkdir -p '{out}/mutants.out' && echo '{tests}' > '{out}/tests.txt' && nice > '{out}/priority.txt' && ",
                "printf '%s\\n' 'src/a.rs:3:5: replace x with y' 'src/b.rs:9:1: delete statement' > '{out}/mutants.out/missed.txt'"
            )
        };
        let cfg = MutationCfg {
            sweep: Some(sweep.to_string()),
            ..sweep_cfg()
        };
        let mutants = run_mutation_sweep(
            fake.as_ref(),
            main_root.clone(),
            checkout,
            base,
            tip,
            cfg,
            "worker-1".to_string(),
            Duration::from_secs(120),
        )
        .await
        .expect("the sweep runs");
        assert_eq!(
            mutants,
            vec![
                Mutant {
                    file: "src/a.rs".to_string(),
                    line: 3,
                    text: "replace x with y".to_string(),
                },
                Mutant {
                    file: "src/b.rs".to_string(),
                    line: 9,
                    text: "delete statement".to_string(),
                },
            ]
        );
        let out = sweep_out(&main_root, "worker-1");
        let read = |name: &str| {
            std::fs::read_to_string(out.join(name))
                .expect("the sweep's file")
                .trim()
                .to_string()
        };
        assert_eq!(read("tests.txt"), "agent::dispatch tool::agent");
        let priority = read("priority.txt");
        if cfg!(windows) {
            assert_eq!(priority, "BelowNormal");
        } else {
            let niceness: i32 = priority.parse().expect("nice prints the niceness");
            assert!(niceness >= 10, "the sweep runs niced, got {niceness}");
        }
    }

    /// The node's proof answers travel as JSON: every outcome and every mutant
    /// survives the hub→node→hub trip unchanged.
    #[test]
    #[ignore = "real-git tier: the gated git check runs it"]
    fn red_outcome_round_trips_serde() {
        for outcome in [
            RedOutcome::Red {
                output: "FAILED demo::regression".to_string(),
            },
            RedOutcome::NotRed {
                output: "test result: ok".to_string(),
            },
            RedOutcome::Inconclusive {
                reason: "the test did not run".to_string(),
            },
        ] {
            let value = serde_json::to_value(&outcome).expect("encode the outcome");
            assert!(
                value.get("outcome").and_then(Value::as_str).is_some(),
                "the outcome is tagged: {value}"
            );
            assert_eq!(
                serde_json::from_value::<RedOutcome>(value).expect("decode the outcome"),
                outcome
            );
        }
        let mutant = Mutant {
            file: "src/a.rs".to_string(),
            line: 7,
            text: "replace + with -".to_string(),
        };
        let value = serde_json::to_value(&mutant).expect("encode a mutant");
        assert_eq!(
            serde_json::from_value::<Mutant>(value).expect("decode a mutant"),
            mutant
        );
    }

    /// The node's proof surface refuses a checkout name it cannot resolve, and
    /// leaves a method it does not own to the node runtime.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn proof_extension_rejects_unknown_checkout() {
        let home = tempfile::tempdir().expect("node home");
        let ctx = NodeCallCtx {
            home: home.path().to_path_buf(),
            config_dir: home.path().to_path_buf(),
        };
        let request = serde_json::json!({
            "checkout": "0123456789ab-9",
            "base": "0".repeat(40),
            "tip": "1".repeat(40),
            "cfg": {"command": "cargo test -- {name}", "ran": "{name} ... "},
            "test": "demo::regression",
        });
        let error = ProofNodeExtension
            .request(PROOF_PROVE, request.clone(), &ctx)
            .await
            .expect("the extension owns proof.prove")
            .expect_err("an unknown checkout is refused");
        assert!(
            error.to_string().contains("does not exist on this node"),
            "{error}"
        );
        assert_eq!(error.code, mnemo::remote::CODE_BAD_PARAMS);
        // A name that tries to leave the checkouts folder is refused too.
        let error = ProofNodeExtension
            .request(
                PROOF_PROVE,
                serde_json::json!({
                    "checkout": "../escape",
                    "base": "0".repeat(40),
                    "tip": "1".repeat(40),
                    "cfg": {"command": "x", "ran": "x"},
                    "test": "x",
                }),
                &ctx,
            )
            .await
            .expect("the extension owns proof.prove")
            .expect_err("a path is not a checkout name");
        assert!(error.to_string().contains("is not a single path component"), "{error}");
        // A mutation project key that tries to leave the work folder is refused,
        // even for a checkout that exists (the checkout is read first).
        std::fs::create_dir_all(
            home.path()
                .join(mnemo::remote::node::CHECKOUTS_DIR)
                .join("0123456789ab-9"),
        )
        .expect("a node checkout folder");
        let error = ProofNodeExtension
            .request(
                PROOF_MUTATE,
                serde_json::json!({
                    "checkout": "0123456789ab-9",
                    "project": "../escape",
                    "base": "0".repeat(40),
                    "tip": "1".repeat(40),
                    "cfg": {"command": "x", "missed": "x"},
                    "worker_id": "abcd1234",
                }),
                &ctx,
            )
            .await
            .expect("the extension owns proof.mutate")
            .expect_err("a path is not a project key");
        assert_eq!(error.code, mnemo::remote::CODE_BAD_PARAMS);
        assert!(error.to_string().contains("is not a single path component"), "{error}");
        assert!(!home.path().join("work").join("escape").exists());
        assert!(!home.path().join("escape").exists());
        assert!(
            ProofNodeExtension
                .request("repo.list", request, &ctx)
                .await
                .is_none(),
            "a repo method is not the proof surface"
        );
    }
}
