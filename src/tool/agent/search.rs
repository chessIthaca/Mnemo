// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `search` — grep + glob tools for finding files and content.
//!
//! Literal queries — and regex alternations whose every branch is an
//! escape-only literal (backlog c439dda0: per-branch lookups, merged,
//! regex-verified) — are served by the CodeGraph FTS content index when it
//! is populated (`engine: index` in the output); everything else — regex
//! patterns, multi-line or punctuation-only literals (no FTS tokens), and
//! broken-regex fallbacks (the walk engine keeps "matched literally"
//! semantics exact) — walks the project tree (skipping build artifacts +
//! deps; the path-scoped `.coding/logs`/`.coding/tmp` are pruned too,
//! backlog c439dda0) and matches line-by-line (`engine: walk`). Auto-run
//! (read-only).
//!
//! AUTO-DELEGATION (backlog b804012f): when the pattern names an indexed
//! symbol — a bare identifier, a definition-prefixed form (`fn X`), or a
//! symbol-INTENT shape (`X(`, `a::b`, "who calls X") — the graph answers
//! INLINE: a compact block (definition, top callers/callees, the
//! graph_context pointer) rides above the output, and the plain file
//! matches follow in the SAME response — the walk is never skipped, so no
//! identical re-issue is needed (backlog c439dda0). A query targeting
//! semantic memory — a glob under `.coding/knowledge`/`.coding/reviews` or
//! a typed prefix (SPEC:/DECISION:/
//! BUG:/PLAN:/HOW:/REVIEW:) — gets the memory_search recall answer inline
//! the same way. The block opens with "AUTO-DELEGATED to …" and carries the
//! escape line: re-issuing the SAME query (pattern+glob+literal) skips
//! delegation and returns the plain file search alone (sticky per exact
//! query — a bounded set of bypassed keys; interleaved delegating queries
//! never break an earlier escape). Best-effort: an unindexed symbol, an
//! empty recall, or any store hiccup falls through to the normal search.
//!
//! SYMBOL NUDGE (the advisory fallback): on the escape repeat — and for
//! alternation hunts whose branches resolve only fuzzily — the prepended
//! note still points at graph_search/graph_context; symbol lookups belong
//! to the graph tools, grep is for text. The nudge is advisory (one indexed
//! SELECT, best-effort) and never changes the result rows.
//!
//! LITERAL TIP: a regex-mode walk whose pattern has no regex metacharacters
//! could have been served exactly by the content index (`literal:true`) —
//! the note suggests that for next time. Advisory only, never auto-routed
//! (an FTS phrase and a regex are not semantically equivalent), and
//! suppressed when the symbol nudge fires (symbol steering wins — one
//! note, not two).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use crate::provider::ToolSchema;
use crate::tool::agent::pattern;
use crate::tool::agent::sandbox::Sandbox;
use crate::tool::{SafetyLevel, Tool, ToolCategory, ToolResult};

/// Directory names that are never searched — build output, dependencies, VCS
/// metadata, or app-managed worktrees. Searching these is slow and almost
/// never what the user wants. `.worktrees/` (run-all item worktrees linked
/// under the main tree) holds a duplicate copy of the project: indexing it
/// would add duplicate rows, and its own continuously-written
/// `.coding/codegraph.db` would otherwise trigger debounced passes on the
/// MAIN tree's watcher.
///
/// Multi-component (path-scoped) exclusions live in [`IGNORED_DIR_PATHS`].
const IGNORED_DIRS: &[&str] = &[
    "target",       // Rust build output
    "node_modules", // JS dependencies
    ".git",         // VCS metadata
    ".next",        // Next.js build
    ".nuxt",        // Nuxt build
    "dist",         // generic build output
    "build",        // generic build output
    ".cache",       // caches
    "__pycache__",  // Python bytecode
    ".venv",        // Python venv
    "venv",         // Python venv
    ".idea",        // JetBrains
    ".vscode",      // VS Code (keep config, skip nothing — but skip anyway)
    ".claude",      // Claude Code's own bookkeeping (plans, settings) — not project source
    ".worktrees",   // app-managed run-all worktrees (wt/runall-<item8>)
];

/// Whether a path component is an ignored directory.
pub(crate) fn is_ignored_component(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

/// Root-relative directory paths that are never searched — the
/// multi-component siblings of [`IGNORED_DIRS`] (backlog c439dda0).
/// `.coding/logs` holds the session's JSONL event streams and
/// `.coding/tmp` the gitignored red-check scratch: both churn constantly
/// and are never what a content search wants — while the OTHER `.coding/`
/// members (knowledge, plans, reviews, backlog) stay searchable. Entries
/// are `/`-separated root-relative paths;
/// [`is_under_ignored_dir_path`] matches the path itself (a directory
/// prune) or anything below it (a file filter).
///
/// Like [`is_coding_data_file`], this list is consulted by BOTH
/// [`should_search`] (index coverage + walk coverage) and the file
/// watcher's trigger set, so the trigger set and the content index's
/// coverage cannot drift apart: log writes and scratch files neither
/// appear in search results nor fire re-index passes.
const IGNORED_DIR_PATHS: &[&str] = &[".coding/logs", ".coding/tmp"];

/// Whether a ROOT-RELATIVE path is one of [`IGNORED_DIR_PATHS`] itself or
/// anything under one of them. Normalizes the platform separator to `/`
/// first. Shared by `should_search`, the search tool's `descend`, the
/// codegraph walkers' `visit`, and the watcher's `is_indexable_path` —
/// one rule, every consumer.
pub(crate) fn is_under_ignored_dir_path(rel: &Path) -> bool {
    let s = rel.to_string_lossy().replace('\\', "/");
    IGNORED_DIR_PATHS
        .iter()
        .any(|p| s == *p || s.starts_with(&format!("{p}/")))
}

/// Whether a ROOT-RELATIVE path is one of the app's own SQLite stores under
/// `.coding/` (the codegraph + memory DBs and their journal/WAL sidecars).
///
/// These are binary caches whose contents are meaningless as search results,
/// and the graph DB is written DURING every index pass — indexing it into
/// itself would re-index forever. This predicate — together with the
/// path-scoped [`IGNORED_DIR_PATHS`] (backlog c439dda0) — keeps the
/// content index's coverage and the file watcher's trigger set in agreement:
/// the index skips these files and the watcher must not fire on them, so
/// every OTHER `.coding/` file is both indexed and watched.
///
/// (A shared predicate rather than two rules: the sets drifted apart once —
/// the watcher rejected `.coding/` wholesale while the index covered it, so
/// knowledge/plan/review/backlog writes could never trigger the pass that
/// would refresh their own rows.)
pub(crate) fn is_coding_data_file(rel: &Path) -> bool {
    const DATA_FILES: &[&str] = &[
        "codegraph.db",
        "codegraph.db-wal",
        "codegraph.db-shm",
        "codegraph.db-journal",
        "memory.db",
        "memory.db-wal",
        "memory.db-shm",
        "memory.db-journal",
    ];
    if rel.components().next().and_then(|c| c.as_os_str().to_str()) != Some(".coding") {
        return false;
    }
    rel.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| DATA_FILES.contains(&name))
}

/// The per-file size cap of the graph indexer and the FTS content index:
/// files over 1 MB are likely minified bundles or data files, and parsing
/// them is costly (plan f62b8b5b split this concern from the search walk,
/// which now uses its own much larger [`SEARCH_WALK_MAX_FILE_BYTES`]
/// ceiling; the index pass records the files it skips in `cg_oversize` so
/// an index-served query can still scan them).
pub(crate) const SEARCH_MAX_FILE_BYTES: u64 = 1_000_000;

/// The search walk's per-file size ceiling (plan f62b8b5b): much larger
/// than the graph indexer's [`SEARCH_MAX_FILE_BYTES`] — a large SOURCE
/// file (the repo's 1.2 MB team/tests.rs) is legitimate search material,
/// and silently missing it broke the "use search instead of grep" rule.
/// Anything above this is almost certainly a bundle or data file and is
/// skipped, but never silently: the answer names such files.
pub(crate) const SEARCH_WALK_MAX_FILE_BYTES: u64 = 16_000_000;

/// Whether a file should enter the graph index and the FTS content index:
/// skip ignored dirs, the app's own data stores under `.coding/`, the
/// path-scoped `.coding/logs` + `.coding/tmp` (backlog c439dda0), and
/// files that are likely huge ([`SEARCH_MAX_FILE_BYTES`]) — the graph's
/// cap; the SEARCH walk uses its own larger ceiling instead (plan
/// f62b8b5b).
///
/// Fails CLOSED: if `path` does not lie under `root` (strip_prefix fails), the
/// file is NOT searched. This is defense-in-depth against a glob that escapes
/// the sandbox root — an escaped path must never be read, even if the upstream
/// glob validation is somehow bypassed.
pub(crate) fn should_search(path: &Path, root: &Path) -> bool {
    if !should_search_ignoring_size(path, root) {
        return false;
    }
    // Skip files over 1 MB — likely minified bundles or data files.
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() > SEARCH_MAX_FILE_BYTES {
            return false;
        }
    }
    true
}

/// Every rule of [`should_search`] except the size cap: the path lies under
/// `root` (fail closed), passes through no ignored directory, is not under
/// `.coding/logs` or `.coding/tmp`, and is not one of the app's own data
/// stores. Direct users: the finish gate's containment scan
/// (`CodeGraph::reindex_files_containing`, plan 8f1e3a8c) and the search
/// walk's file branch (with its own size check against the walk ceiling,
/// plan f62b8b5b).
pub(crate) fn should_search_ignoring_size(path: &Path, root: &Path) -> bool {
    // Skip any path that passes through an ignored directory. If the path is
    // not under root at all, fail closed (return false) — never search a file
    // outside the sandbox.
    let rel = match path.strip_prefix(root) {
        Ok(r) => r,
        Err(_) => return false,
    };
    for component in rel.components() {
        if let std::path::Component::Normal(name) = component {
            if is_ignored_component(&name.to_string_lossy()) {
                return false;
            }
        }
    }
    // Backlog c439dda0: the session-log and scratch dirs under `.coding/`
    // are path-scoped ignores — never searched, never indexed, never
    // watched. Consulted by the watcher too, so the trigger set stays
    // equal to this coverage.
    if is_under_ignored_dir_path(rel) {
        return false;
    }
    // Never scan the app's own SQLite stores under `.coding/` — see
    // `is_coding_data_file`, the predicate the file watcher SHARES so the
    // index's coverage and the watcher's trigger set cannot drift apart.
    !is_coding_data_file(rel)
}

/// Validate a user-supplied glob pattern so it cannot escape the sandbox root.
///
/// Rejects absolute paths (`/...`), Windows drive prefixes (`C:...`), UNC
/// paths (`\\...`), and any `..` path component (on both `/` and `\`). A glob
/// that escapes the root would let `search`/`search_read` read files outside
/// the project — this is the primary guard; [`should_search`] + the
/// `starts_with(root)` check in the glob loop are defense-in-depth.
pub(crate) fn validate_glob(glob: &str) -> Result<(), String> {
    // Absolute POSIX path or a Windows drive prefix.
    if glob.starts_with('/') || glob.starts_with('\\') {
        return Err(format!(
            "glob must be relative to the project root (got absolute path: {glob:?})"
        ));
    }
    // Windows drive prefix (e.g. `C:\...` or `C:/...`).
    let bytes = glob.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(format!(
            "glob must be relative to the project root (got drive path: {glob:?})"
        ));
    }
    // UNC path (`\\server\share\...`).
    if glob.starts_with("\\\\") {
        return Err(format!(
            "glob must be relative to the project root (got UNC path: {glob:?})"
        ));
    }
    // Any `..` component (on either separator) — reject traversal.
    for component in glob.split(['/', '\\']) {
        if component == ".." {
            return Err(format!(
                "glob must not contain a parent-directory (`..`) component: {glob:?}"
            ));
        }
    }
    Ok(())
}

/// Expand brace alternation (`**/*.{ts,tsx}` → two concrete globs). The
/// glob crate has no alternation — `{…}` would otherwise match only paths
/// containing literal braces, i.e. nothing, and the tool would silently
/// answer "searched 0 files" (F7, diagnosed 2026-09-17 by probe: the crate
/// DOES match bare `**` tails; braces are the unsupported shape). Nesting
/// expands recursively; the total expansion is capped so a pathological
/// pattern cannot explode; an unbalanced `{` stays literal.
fn expand_braces(pattern: &str) -> Vec<String> {
    const MAX_BRACE_EXPANSIONS: usize = 32;
    let mut out = vec![String::new()];
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '{' {
            for s in out.iter_mut() {
                s.push(c);
            }
            continue;
        }
        // Collect the alternation body up to the matching '}'.
        let mut depth = 1usize;
        let mut body = String::new();
        for inner in chars.by_ref() {
            match inner {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            body.push(inner);
        }
        if depth != 0 {
            // Unbalanced '{' — keep it literal; the compiled pattern
            // behaves exactly as before this helper existed.
            for s in out.iter_mut() {
                s.push('{');
                s.push_str(&body);
            }
            continue;
        }
        let mut next: Vec<String> = Vec::new();
        for alt in split_top_level(&body) {
            for expanded in expand_braces(&alt) {
                for prefix in out.iter() {
                    if next.len() >= MAX_BRACE_EXPANSIONS {
                        break;
                    }
                    next.push(format!("{prefix}{expanded}"));
                }
            }
        }
        if !next.is_empty() {
            out = next;
        }
    }
    out
}

/// Split an alternation body on top-level commas (commas inside nested
/// braces belong to the inner alternation).
fn split_top_level(body: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut depth = 0usize;
    for c in body.chars() {
        match c {
            '{' => {
                depth += 1;
                parts.last_mut().expect("parts never empty").push(c);
            }
            '}' => {
                depth = depth.saturating_sub(1);
                parts.last_mut().expect("parts never empty").push(c);
            }
            ',' if depth == 0 => parts.push(String::new()),
            _ => parts.last_mut().expect("parts never empty").push(c),
        }
    }
    parts
}

/// Compile a (possibly brace-containing) glob into concrete patterns —
/// brace alternation is expanded ([`expand_braces`]) and each alternative
/// compiled. A path matches when ANY alternative matches. An invalid
/// alternative invalidates the whole glob (the single-pattern contract).
fn compile_globs(glob: Option<&str>) -> std::io::Result<Vec<glob::Pattern>> {
    expand_braces(glob.unwrap_or("**/*"))
        .into_iter()
        .map(|p| glob::Pattern::new(&p).map_err(std::io::Error::other))
        .collect()
}

/// The pruned walk's outcome (plan f62b8b5b): the searchable files (at
/// or under the walk's size ceiling), the count of pruned ignored
/// directories, and the project-relative paths of files ABOVE the ceiling.
/// `over_ceiling` is never a silent miss — both tools name those files in
/// the answer, and a glob that matched only such files says so instead of
/// "the glob matched no files".
#[derive(Default)]
pub(crate) struct WalkOutcome {
    /// Files to search (glob-passing, under the walk's size ceiling).
    pub files: Vec<PathBuf>,
    /// Ignored directories cut wholesale.
    pub pruned_dirs: u64,
    /// Root-relative, `/`-separated paths of files over the walk's size
    /// ceiling that matched the glob.
    pub over_ceiling: Vec<String>,
}

/// Walk the project tree PRUNED: never descend into ignored directories
/// (their children are never stat'd — the old glob-everything-then-skip
/// walk enumerated ~107k files under node_modules/target/.git/dist only to
/// reject each one), sort each directory's entries for deterministic
/// glob-crate-equivalent order, and keep files that pass the (already
/// validated) `glob` filter AND [`should_search_ignoring_size`] (kept as
/// defense-in-depth for files inside non-ignored dirs — e.g. the app's
/// own data stores under `.coding/`).
///
/// `ceiling` is the walk's per-file size limit ([plan f62b8b5b]: the walk
/// no longer uses the graph indexer's 1 MB cap — a large source file must
/// be searchable). Files over `ceiling` that match the glob are collected
/// in [`WalkOutcome::over_ceiling`] so the answer can name them.
///
/// Returns the [`WalkOutcome`] — `pruned_dirs` counts ignored DIRECTORIES
/// cut wholesale — a semantic change from the old walk's per-skipped-FILE
/// count (enumerating those files to count them is exactly the waste this
/// prunes). Only an unreadable ROOT is an `Err` (callers treat that as an
/// empty walk, matching the old glob walk's silent-empty behavior);
/// unreadable subdirectories are skipped silently, as before. Symlinked
/// directories are not followed (bounded to the real tree); symlinked
/// files are still searched, as the glob walk did.
pub(crate) fn walk_searchable(
    root: &Path,
    glob: Option<&str>,
    ceiling: u64,
) -> std::io::Result<WalkOutcome> {
    let patterns = compile_globs(glob)?;
    // The root itself must be readable — otherwise the walk is genuinely
    // empty (propagated as Err for callers that care).
    std::fs::read_dir(root)?;
    let mut out = WalkOutcome::default();
    descend(root, root, &patterns, ceiling, &mut out);
    Ok(out)
}

/// Depth-first visitor behind [`walk_searchable`]: sorted entries per
/// directory, ignored directories cut (and counted), files filtered
/// through the glob (project-relative, `/`-separated — the same shape
/// `try_index` filters index hits by, so the walk and index engines
/// scope identically) and [`should_search_ignoring_size`], with the size
/// check made against the walk's own `ceiling` (plan f62b8b5b: the 1 MB
/// guard belongs to the graph indexer alone).
fn descend(
    dir: &Path,
    root: &Path,
    patterns: &[glob::Pattern],
    ceiling: u64,
    out: &mut WalkOutcome,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return; // unreadable subdir — skip silently (old walk parity)
    };
    let mut sorted: Vec<_> = entries.flatten().collect();
    sorted.sort_by_key(|e| e.file_name());
    for entry in sorted {
        let path = entry.path();
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            if is_ignored_component(&entry.file_name().to_string_lossy()) {
                out.pruned_dirs += 1;
                continue; // never stat inside ignored dirs — the whole point
            }
            // Path-scoped ignores (backlog c439dda0): `.coding/logs` /
            // `.coding/tmp` are pruned by root-relative PATH, not by bare
            // component name — a project's own `logs/` dir stays searched.
            if let Ok(rel) = path.strip_prefix(root) {
                if is_under_ignored_dir_path(rel) {
                    out.pruned_dirs += 1;
                    continue;
                }
            }
            descend(&path, root, patterns, ceiling, out);
        } else if path.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel = rel.to_string_lossy().replace('\\', "/");
            if patterns.iter().any(|p| p.matches_path(Path::new(&rel)))
                && should_search_ignoring_size(&path, root)
            {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                if size > ceiling {
                    out.over_ceiling.push(rel);
                } else {
                    out.files.push(path);
                }
            }
        }
    }
}

/// Maximum number of matches returned. If a search produces more, the results
/// are capped and a note is appended advising the caller to narrow the
/// pattern or use a glob filter. This prevents unbounded conversation bloat
/// from broad searches.
const MAX_MATCHES: usize = 100;

/// Maximum number of stale files re-indexed INLINE inside a search tool
/// call (F10): a staleness — the watcher's reindex lagging a burst of edits
/// — is repaired on the spot ([`CodeGraph::reindex_stale_files`]) and the
/// query re-served from the fresh index. This ceiling is an ADAPTIVE upper
/// bound, NOT the latency guard itself: within it the repair runs under
/// [`crate::codegraph::STALE_REINDEX_BUDGET`], whose pass stops between
/// files once the budget is spent — a slow set therefore degrades to the
/// walk instead of a slow tool call. Beyond the ceiling (a checkout-scale
/// staleness), or while an index pass is running, the tree walk stays the
/// answer: the walk is authoritative anyway.
const STALE_REINDEX_CAP: usize = 32;

/// Maximum number of bypassed delegation keys retained. Once a query has
/// delegated, its identical re-issues never re-delegate in-session; the set
/// is bounded so a long session cannot grow it unboundedly (oldest keys are
/// evicted — a re-delegation after eviction is harmless: the escape hatch
/// just re-arms).
pub(crate) const DELEGATION_SET_CAP: usize = 32;

/// Arguments for `search`.
#[derive(Debug, Deserialize)]
struct SearchArgs {
    /// A regex pattern to search for in file contents.
    pattern: String,
    /// A glob pattern to limit which files to search (e.g. "**/*.rs").
    #[serde(default)]
    glob: Option<String>,
    /// Whether to do a literal (non-regex) search.
    #[serde(default)]
    literal: bool,
}

/// The identity of a delegated query — pattern + glob + literal — recorded
/// when a search auto-delegates (backlog b804012f) so a repeat of the SAME
/// query skips delegation and runs the plain file search (the model's
/// escape hatch). Set semantics (2026-01-03): once a query has delegated,
/// identical repeats keep walking FOREVER in-session (no delegate/escape
/// ping-pong) and interleaved delegating queries never break an earlier
/// escape — the bypass set accumulates keys (bounded, oldest evicted). The
/// 2026-12-29 session saw the old single-key design re-delegate an escaped
/// query twice because another delegating search had replaced the key.
#[derive(Clone, PartialEq)]
pub(crate) struct DelegatedKey {
    pattern: String,
    glob: Option<String>,
    literal: bool,
}

impl DelegatedKey {
    /// Build the key from the tool arguments.
    pub(crate) fn new(pattern: &str, glob: Option<&str>, literal: bool) -> Self {
        Self {
            pattern: pattern.to_string(),
            glob: glob.map(str::to_string),
            literal,
        }
    }
}

/// The `search` tool — searches file contents within the project.
pub struct SearchTool {
    sandbox: Sandbox,
    /// The project's code graph, when enabled — its FTS content index serves
    /// literal queries. `None` → every query walks the tree.
    graph: Option<Arc<crate::codegraph::CodeGraph>>,
    /// The memory store, when wired — a uuid-shaped pattern earns a
    /// fired-only "known memory hit" note when a derived row knows the id
    /// (F9: that warranted memory lookup had no nudge surface before).
    memory: Option<Arc<dyn crate::memory::MemoryStoreTrait>>,
    /// The bypassed delegated-query keys (backlog b804012f, set semantics
    /// 2026-01-03): once a query has delegated, its exact key is recorded
    /// here and identical re-issues NEVER re-delegate in-session — the
    /// documented escape ("re-issue this exact search") must survive
    /// interleaved delegating queries. Bounded (most recent
    /// DELEGATION_SET_CAP keys, oldest evicted).
    delegation_state: Arc<std::sync::Mutex<Vec<DelegatedKey>>>,
    /// The persistent staleness log (backlog fc1d57fe), when wired: every
    /// stale-index repair appends one record per file, and the F10 note
    /// points at it. `None` (tests, memory-only builds) → the note still
    /// names the files, but nothing is persisted.
    staleness_log: Option<crate::index_staleness::StalenessLog>,
    /// The search walk's per-file size ceiling (plan f62b8b5b): much
    /// larger than the graph index's 1 MB cap — a large source file is
    /// legitimate search material. Files above the ceiling are NAMED in
    /// the answer, never silently skipped.
    walk_ceiling: u64,
}

impl SearchTool {
    /// Wire the persistent staleness log (backlog fc1d57fe) — the factory
    /// passes the global config dir; tests pass a tempdir so no test ever
    /// writes the real one.
    pub fn with_staleness_log(mut self, log: crate::index_staleness::StalenessLog) -> Self {
        self.staleness_log = Some(log);
        self
    }

    /// Create the tool, bound to a sandbox. `graph` (when present) enables
    /// the index-backed path for literal queries.
    pub fn new(sandbox: Sandbox, graph: Option<Arc<crate::codegraph::CodeGraph>>) -> Self {
        Self {
            sandbox,
            graph,
            staleness_log: None,
            memory: None,
            delegation_state: Arc::new(std::sync::Mutex::new(Vec::new())),
            walk_ceiling: SEARCH_WALK_MAX_FILE_BYTES,
        }
    }

    /// Test seam (plan f62b8b5b): override the walk's per-file size
    /// ceiling so a skipped-file test needs no real 16 MB fixture.
    #[cfg(test)]
    pub(crate) fn with_walk_ceiling(mut self, bytes: u64) -> Self {
        self.walk_ceiling = bytes;
        self
    }

    /// Wire the memory store: uuid-shaped patterns then earn the known-
    /// memory-hit note (F9) when a derived row knows the id.
    pub fn with_memory(mut self, memory: Arc<dyn crate::memory::MemoryStoreTrait>) -> Self {
        self.memory = Some(memory);
        self
    }
}

/// Index-backed literal-search hits plus summary metadata. Produced by
/// [`try_index`]; `search` renders line-level results, `search_read` reads
/// the top-ranked distinct files.
pub(crate) struct IndexHits {
    /// Post-glob hits, best first (bm25), capped at [`MAX_MATCHES`].
    pub hits: Vec<crate::codegraph::store::ContentHit>,
    /// Total post-glob matches (may exceed `hits.len()` when capped).
    pub total: usize,
    /// Distinct matched files (post-glob).
    pub files: usize,
    /// Files refreshed by the inline stale-index re-index (F10) — 0 when
    /// the hits were served without one. The caller discloses the side
    /// effect ("reindexed N stale file(s)") because a read tool mutated
    /// the index DB.
    pub reindexed: usize,
    /// The stale files behind `reindexed` — the repaired set, with the
    /// evidence the staleness log classifies from (backlog fc1d57fe). The
    /// caller logs them and names the first few in the note.
    pub stale: Vec<StaleFile>,
    /// Files above the search walk's size ceiling among the recorded
    /// oversize set (plan f62b8b5b) — named in the answer as skipped
    /// instead of a silent miss. Filled by [`merge_oversize_scan`].
    pub over_ceiling: Vec<String>,
}

/// One stale file the F10 freshness sweep flagged: the index-side evidence
/// (as-of-index mtime + content hash) and the cheap on-disk stats. The
/// staleness log classifies the cause from these (backlog fc1d57fe).
#[derive(Debug, Clone)]
pub(crate) struct StaleFile {
    /// Project-relative path with `/` separators (the index's key).
    pub path: String,
    /// The as-of-index mtime (unix millis); `None` when the file has no row.
    pub mtime_index: Option<i64>,
    /// The indexed content hash; `None` when the file has no row.
    pub stored_hash: Option<String>,
    /// The on-disk mtime (unix millis); `None` when the file is unreadable.
    pub mtime_disk: Option<i64>,
    /// The on-disk size in bytes; `None` when the file is unreadable.
    pub size_disk: Option<u64>,
}

/// Whether the literal can produce FTS tokens: the unicode61 tokenizer
/// emits one token per run of alphanumeric characters, so a pattern with no
/// alphanumeric character (`->`, `::`, `&&`, `(`) tokenizes to ZERO tokens
/// and the phrase query matches nothing. Such literals must walk (review
/// C2 — the index path used to answer them with a false "no matches").
fn is_tokenizable(literal: &str) -> bool {
    literal.chars().any(|c| c.is_alphanumeric())
}

/// Whether `s` is a bare ASCII identifier — `[A-Za-z_][A-Za-z0-9_]*`, no
/// metacharacters, no separators. Such a pattern is NAME-SHAPED, so it may
/// be a symbol lookup in disguise (the common drift: grepping for
/// `connectOauth` where graph_search would resolve it instantly). Patterns
/// with spaces, punctuation, or `|` alternations are text searches and
/// never nudge. Also applied to the REMAINDER of definition-prefixed
/// patterns by [`strip_definition_prefix`]. ASCII-only on purpose: the
/// nudge is advisory, and a missed nudge on a rare non-ASCII identifier
/// costs nothing.
fn is_bare_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Definition keywords recognized by [`strip_definition_prefix`] and the
/// alternation-branch reducer — one list so the two never drift.
const DEF_KEYWORDS: &[&str] = &[
    "fn",
    "struct",
    "enum",
    "trait",
    "impl",
    "mod",
    "const",
    "static",
    "type",
    "class",
    "interface",
    "function",
    "def",
];

/// Strip an optional definition prefix from a pattern: any number of
/// leading modifier keywords (`pub`, `pub(crate)`-style visibility,
/// `async`, `unsafe`, `extern`) followed by ONE definition keyword (`fn`,
/// `struct`, `enum`, `trait`, `impl`, `mod`, `const`, `static`, `type`,
/// `class`, `interface`, `function`, `def`) and a single space. Returns
/// the remainder ONLY when it is a bare identifier ([`is_bare_identifier`])
/// — anything else (a second word, trailing `()`, generics, a bare
/// keyword alone) yields `None`, so "fn search_content" resolves to
/// `search_content` while "impl Foo for Bar" and "fn foo()" never do.
fn strip_definition_prefix(s: &str) -> Option<&str> {
    let mut rest = s;
    loop {
        if let Some(r) = rest.strip_prefix("pub ") {
            rest = r;
        } else if rest.starts_with("pub(") {
            // `pub(crate) `, `pub(super) `, `pub(in path) ` — up to the
            // first `)` followed by a space.
            match rest
                .find(')')
                .and_then(|close| rest[close + 1..].strip_prefix(' '))
            {
                Some(r) => rest = r,
                None => break,
            }
        } else if let Some(r) = rest.strip_prefix("async ") {
            rest = r;
        } else if let Some(r) = rest.strip_prefix("unsafe ") {
            rest = r;
        } else if let Some(r) = rest.strip_prefix("extern ") {
            rest = r;
        } else {
            break;
        }
    }
    for kw in DEF_KEYWORDS {
        if let Some(name) = rest
            .strip_prefix(kw)
            .and_then(|after| after.strip_prefix(' '))
        {
            return is_bare_identifier(name).then_some(name);
        }
    }
    None
}

/// Reduce ONE branch of an alternation-shaped pattern to a bare identifier
/// (C1). Accepted branch shapes: a bare identifier (`watcher`), a
/// definition-prefixed name (`fn update`, `pub struct Watcher`), a
/// wildcard-decorated name (`.*watcher`, `update.*`), or a definition
/// keyword followed by an optional space and the wildcard (`fn .*update`,
/// `struct.*Watcher`). The wildcard requirement right after the keyword
/// keeps `classic` (which merely starts with "class") from ever reducing.
/// Anything else — groups, classes, spaces, escapes — yields `None`.
fn reduce_alternation_branch(part: &str) -> Option<&str> {
    if let Some(name) = strip_definition_prefix(part) {
        return Some(name);
    }
    let after_kw = DEF_KEYWORDS.iter().find_map(|kw| {
        let a = part.strip_prefix(kw)?;
        let a = a.strip_prefix(' ').unwrap_or(a);
        a.strip_prefix(".*")
    });
    let name = after_kw.or_else(|| part.strip_prefix(".*")).unwrap_or(part);
    let name = name.strip_suffix(".*").unwrap_or(name);
    is_bare_identifier(name).then_some(name)
}

/// The identifier branches of an ALTERNATION-shaped regex (C1): split on
/// top-level `|` and require EVERY branch to reduce to a bare identifier
/// ([`reduce_alternation_branch`]) — one text branch rejects the whole
/// pattern (it is a genuine content search). Two or three branches only;
/// more would bloat the note. `None` when the pattern has no top-level
/// `|` (the single-name nudge paths own those) or any branch rejects.
fn alternation_identifier_branches(pattern: &str) -> Option<Vec<&str>> {
    if !pattern.contains('|') {
        return None;
    }
    let parts: Vec<&str> = pattern.split('|').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut branches = Vec::with_capacity(parts.len());
    for part in parts {
        branches.push(reduce_alternation_branch(part)?);
    }
    Some(branches)
}

/// C1: the alternation variant of [`symbol_nudge`] — an alternation-shaped
/// regex (`fn .*watcher|struct.*Watcher`) whose every branch reduces to an
/// identifier is a symbol hunt in disguise (the 2026-09-17 tally's biggest
/// waste class, F14). Each branch is resolved LOOSELY
/// ([`crate::codegraph::CodeGraph::symbol_id_fuzzy`] — agents write partial
/// names) and the resolved symbols are ABSORBED into the note with their
/// ids, so one search call answers the symbol question instead of a grep
/// followed by N graph lookups. Branches resolving to the same symbol are
/// deduped by id; when nothing resolves there is nothing to absorb and the
/// nudge stays silent. Best-effort: `None` on any store hiccup — the nudge
/// must never fail a search.
fn alternation_nudge(
    graph: &Option<Arc<crate::codegraph::CodeGraph>>,
    pattern: &str,
) -> Option<String> {
    let branches = alternation_identifier_branches(pattern)?;
    let graph = graph.as_ref()?;
    let mut resolved: Vec<String> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for branch in branches {
        if let Ok(Some((id, name))) = graph.symbol_id_fuzzy(branch) {
            if seen_ids.insert(id.clone()) {
                let entry = if name == branch {
                    format!("{name} is an indexed symbol — graph_context(id=\"{id}\")")
                } else {
                    format!(
                        "'{branch}' resolves to '{name}', an indexed symbol — \
                         graph_context(id=\"{id}\")"
                    )
                };
                resolved.push(entry);
            }
        }
    }
    (!resolved.is_empty()).then(|| {
        format!(
            "from the alternation pattern '{pattern}': {}; use graph_search/graph_context \
             for symbol hunts — use search only for text",
            resolved.join("; ")
        )
    })
}

/// The graph-tool nudge for symbol-shaped searches: `Some(note)` when the
/// pattern names an indexed symbol through one of the recognized shapes: a
/// bare identifier, a definition-prefixed identifier (`fn foo`,
/// `pub struct Bar` — see [`strip_definition_prefix`]), or a symbol-INTENT
/// pattern (`foo(`, `a::b`, "callers of X" — see [`strip_symbol_intent`];
/// backlog 8b8f40d2: the 2026-12-04 investigation kept reaching for
/// `search` on caller questions whose patterns never nudged). Every shape
/// resolves through the EXACT case-sensitive `symbol_id` lookup (precision
/// over recall; a substring match would fire on ordinary words like
/// "mcp"), so a non-symbol target ("who calls the shots") stays silent.
/// The note embeds the symbol's id, so the model can call
/// `graph_context(id=...)` directly — one hop instead of a `graph_search`
/// resolve followed by a context call. Shared with `search_read` so both
/// grep-style tools nudge identically. `None` for non-symbol patterns,
/// absent graphs, unindexed graphs, or any store hiccup — the nudge is
/// best-effort and must never fail a search.
///
/// Wording contract: BOTH note variants contain the steering-marker
/// substring "is an indexed symbol" (`steering_stats::SEARCH_NUDGE_MARK`),
/// so the metric counts prefixed and bare nudges alike; the
/// bare-identifier sentence is byte-pinned by
/// `bare_identifier_symbol_searches_earn_the_graph_nudge` (wording moved to
/// imperatives 2027-01-14, plan 987fef4c / backlog 56168c38) and must not
/// change casually.
///
/// Since the auto-delegation (backlog b804012f), an exact single-name hit is
/// answered INLINE by `symbol_delegation_block` (codegraph.rs) — the walk is
/// skipped and this advisory note does not ride the delegated answer. The
/// note now fires when the model re-issues a delegated query (the escape
/// hatch: plain search + this nudge above the results) and, via
/// [`alternation_nudge`], for alternation hunts whose branches resolve only
/// fuzzily.
pub(crate) fn symbol_nudge(
    graph: &Option<Arc<crate::codegraph::CodeGraph>>,
    pattern: &str,
) -> Option<String> {
    // C1: an alternation-shaped hunt ("fn .*watcher|struct.*Watcher") gets
    // its own absorption note (fuzzy resolution) before the exact paths.
    if alternation_identifier_branches(pattern).is_some() {
        return alternation_nudge(graph, pattern);
    }
    let names = symbol_hunt_names(pattern)?;
    let graph = graph.as_ref()?;
    // First candidate that EXACTLY names an indexed symbol wins (a
    // `::`-path contributes its full form first, then its last segment).
    let (name, id) = names
        .iter()
        .find_map(|n| graph.symbol_id(n).map(|id| (n.as_str(), id)))?;
    let note = if name == pattern {
        format!(
            "'{pattern}' is an indexed symbol — graph_context(id=\"{id}\") gives its definition + \
             callers in one call; use graph_search/graph_context for symbol lookups — use \
             search only for text"
        )
    } else {
        format!(
            "the symbol '{name}' (from pattern '{pattern}') is an indexed symbol — \
             graph_context(id=\"{id}\") gives its definition + callers in one call; use \
             graph_search/graph_context for symbol lookups — use search only for text"
        )
    };
    Some(note)
}

/// The symbol-hunt names a pattern reduces to, if any — the shared detection
/// core of [`symbol_nudge`] and the auto-delegation path (backlog b804012f):
/// a definition-prefixed identifier (`fn foo`), a bare identifier, a
/// symbol-INTENT pattern (`foo(`, `a::b`, "callers of X"), or an alternation
/// whose every branch reduces to an identifier. `None` when the pattern is
/// none of these — a genuine content search.
pub(crate) fn symbol_hunt_names(pattern: &str) -> Option<Vec<String>> {
    if let Some(n) = strip_definition_prefix(pattern) {
        return Some(vec![n.to_string()]);
    }
    if is_bare_identifier(pattern) {
        return Some(vec![pattern.to_string()]);
    }
    if let Some(names) = strip_symbol_intent(pattern) {
        return Some(names.iter().map(|n| (*n).to_string()).collect());
    }
    alternation_identifier_branches(pattern)
        .map(|branches| branches.iter().map(|b| (*b).to_string()).collect())
}

/// Backlog 8b8f40d2: extract candidate symbol names from a symbol-INTENT
/// pattern — a search whose QUESTION is a symbol lookup ("who calls X",
/// call-site hunting) even though the pattern isn't a bare identifier.
/// Recognized shapes, each gated by [`is_bare_identifier`] so non-symbol
/// targets ("who calls the shots") yield no candidates:
/// - trailing `(` — `foo(` (call-site hunting; `(` is a regex metachar so
///   the pattern would otherwise never nudge);
/// - a `::`-path — `a::b` contributes the full path first, then the last
///   segment (graph ids are `file::name::line`, so the full path usually
///   misses and the segment hits);
/// - phrasing — `callers of X` / `who calls X` / `who uses X` /
///   `where is X defined` (an optional trailing ` defined` / ` used` /
///   ` called` is dropped).
fn strip_symbol_intent(pattern: &str) -> Option<Vec<&str>> {
    let trimmed = pattern.trim();
    // Call-site hunt: `foo(`.
    if let Some(base) = trimmed.strip_suffix('(') {
        let name = base.trim_end();
        if is_bare_identifier(name) {
            return Some(vec![name]);
        }
    }
    // `::`-path (including full graph-id forms like `src/x.rs::name` —
    // dots and slashes are part of the file segment): full path first,
    // then the last segment.
    let path_shaped = trimmed.contains("::")
        && trimmed
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == ':' || c == '.' || c == '/');
    if path_shaped {
        let tail = trimmed.rsplit("::").next().unwrap_or_default();
        if is_bare_identifier(tail) {
            return Some(vec![trimmed, tail]);
        }
    }
    // Phrasing heads with an optional trailing qualifier word.
    for head in ["callers of ", "who calls ", "who uses ", "where is "] {
        if let Some(rest) = trimmed.strip_prefix(head) {
            let mut name = rest.trim();
            for tail in [" defined", " used", " called"] {
                if let Some(base) = name.strip_suffix(tail) {
                    name = base.trim_end();
                    break;
                }
            }
            if is_bare_identifier(name) {
                return Some(vec![name]);
            }
        }
    }
    None
}

/// C2: whether the pattern carries regex metacharacters (the conservative
/// set — the same set [`is_index_eligible_regex`] rejects). A
/// `literal:true` search over such a pattern matches the text VERBATIM; a
/// zero-hit result is then the signature of a mode mistake, and the
/// empty-result branches say so ([`literal_metachar_hint`]).
pub(crate) fn has_regex_metachars(pattern: &str) -> bool {
    pattern.chars().any(|c| {
        matches!(
            c,
            '\\' | '^' | '$' | '.' | '|' | '?' | '*' | '+' | '(' | ')' | '[' | ']' | '{' | '}'
        )
    })
}

/// C2: the retry hint appended to an EMPTY literal-mode result whose
/// pattern carries regex metacharacters — the moment a mode mistake
/// actually bites. Non-empty results never carry it (an intentional
/// literal metachar search that matches is fine), and regex-mode misses
/// never do (the mode was already regex).
pub(crate) fn literal_metachar_hint() -> &'static str {
    "; the pattern has regex metacharacters but ran as literal text — if you meant \
     a regex, retry with literal:false"
}

/// Whether a REGEX-mode pattern's matcher is exactly equivalent to a
/// literal match AND the content index could serve it: single line,
/// non-empty, no regex metacharacter (so the regex and the literal agree
/// line-for-line), and at least one alphanumeric character (so the FTS
/// tokenizer emits a token — see [`is_tokenizable`]). Such a walk could
/// have been an indexed lookup; [`literal_tip`] says so.
fn is_index_eligible_regex(pattern: &str) -> bool {
    !pattern.is_empty()
        && !pattern.contains('\n')
        && !has_regex_metachars(pattern)
        && is_tokenizable(pattern)
}

/// The branch cap for [`split_alternation_literals`]: past it the merged
/// run costs more index queries than a walk of the tree — the pattern
/// stays on the regex engine.
const MAX_ALTERNATION_BRANCHES: usize = 8;

/// Split a REGEX-mode alternation into the exact literal string each
/// top-level branch matches (backlog c439dda0):
/// `memory\.db|codegraph\.db` → [`memory.db`, `codegraph.db`]. `Some` only
/// when EVERY branch is literal-safe:
///
/// - split on UNESCAPED `|` — a `\|` is a literal pipe inside a branch,
///   never a split point;
/// - 2..=[`MAX_ALTERNATION_BRANCHES`] non-empty branches;
/// - every `\` quotes a NON-alphanumeric char (`\.` is a literal dot;
///   `\d`/`\w`/`\s`/`\n` are class or control shorthands, not literals);
/// - no UNESCAPED metacharacter remains (groups, classes, anchors, and
///   unescaped dots disqualify — the index cannot serve those exactly, and
///   the walk must stay authoritative).
///
/// The un-escaped branch strings are what the FTS index looks up per
/// branch; the compiled regex stays the truth filter for the merged page
/// (see [`try_index_alternation`]). Shared with `search_read`.
pub(crate) fn split_alternation_literals(pattern: &str) -> Option<Vec<String>> {
    let mut branches: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut escaped = false;
    for (i, c) in pattern.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '|' => {
                branches.push(&pattern[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    branches.push(&pattern[start..]);
    if branches.len() < 2 || branches.len() > MAX_ALTERNATION_BRANCHES {
        return None;
    }
    let mut literals = Vec::with_capacity(branches.len());
    for branch in branches {
        if branch.is_empty() {
            return None;
        }
        let mut literal = String::with_capacity(branch.len());
        let mut chars = branch.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    // Only a punctuation escape un-escapes to a literal;
                    // \d/\w/\s/\n are class or control shorthands.
                    let Some(next) = chars.next() else {
                        return None; // trailing lone backslash
                    };
                    if next.is_alphanumeric() {
                        return None;
                    }
                    literal.push(next);
                }
                // An UNescaped metacharacter is real regex structure the
                // index cannot serve exactly.
                '^' | '$' | '.' | '|' | '?' | '*' | '+' | '(' | ')' | '[' | ']' | '{' | '}' => {
                    return None;
                }
                _ => literal.push(c),
            }
        }
        literals.push(literal);
    }
    Some(literals)
}

/// The literal-engine TIP for a regex-mode walk that the content index
/// could have served exactly: `Some(note)` when the call is in regex mode,
/// the pattern is [`is_index_eligible_regex`], a graph is present with a
/// populated content index (two cheap COUNT queries — never the search
/// itself), and the symbol nudge did NOT fire for this call. Priority is
/// deliberate: the symbol nudge is the stronger steering (a whole graph
/// lookup beats an engine switch), so when it fires the TIP is suppressed
/// rather than stacking a second note. `None` otherwise — best-effort, and
/// it must never fail a search. Shared with `search_read`.
pub(crate) fn literal_tip(
    graph: &Option<Arc<crate::codegraph::CodeGraph>>,
    pattern: &str,
    literal_mode: bool,
    symbol_nudged: bool,
) -> Option<String> {
    if literal_mode || symbol_nudged || !is_index_eligible_regex(pattern) {
        return None;
    }
    let graph = graph.as_ref()?;
    // Cheap population probe only — the tip claims an engine EXISTS to
    // switch to, not that this query would hit (glob edge cases can still
    // walk under literal:true; the advice stays true either way).
    let (_, with_content) = graph.content_coverage().ok()?;
    if with_content == 0 {
        return None;
    }
    Some(
        "TIP: pattern has no regex metacharacters — literal:true would use the \
         content-index engine (one indexed lookup instead of a tree walk)"
            .to_string(),
    )
}

/// The FTS index attempt's outcome: usable hits, or a STALE index the
/// caller must walk around (F10 — the watcher's reindex lags edits, so the
/// rows can answer from pre-edit content; the walk is the authoritative
/// engine and the staleness is surfaced).
pub(crate) enum FtsOutcome {
    Hits(IndexHits),
    /// The FTS rows lag the working tree for `files` of the returned hits
    /// and the inline refresh did not clear it — above
    /// [`STALE_REINDEX_CAP`], [`crate::codegraph::STALE_REINDEX_BUDGET`]
    /// spent before the last stale file was refreshed, an index pass was
    /// already running, the re-index failed, or the files were edited again
    /// during the retry. The caller falls through to the walk and surfaces
    /// the staleness.
    Stale {
        /// The still-stale files the caller surfaces (the walk answers).
        stale: Vec<StaleFile>,
        /// The set the refresh DID repair before the re-query still tripped
        /// (empty when nothing was refreshed) — a budget spent mid-set must
        /// not drop those files' log records: the caller logs them as
        /// `inline-reindex`, then `stale` as `surfaced-only`.
        repaired: Vec<StaleFile>,
    },
}

/// One FTS query page: the post-glob hits plus the stale-file paths the
/// F10 freshness sweep detected. Private to [`try_index`]'s retry loop.
struct FtsPage {
    hits: Vec<crate::codegraph::store::ContentHit>,
    total: usize,
    files: std::collections::HashSet<String>,
    stale: Vec<StaleFile>,
}

/// Run one FTS query page: fetch, glob post-filter, and the F10 freshness
/// sweep. Returns `None` exactly where the index path must walk (index
/// unavailable/unpopulated, non-tokenizable literal, zero post-glob hits —
/// see [`try_index`]); `Some(page)` carries the hits and the stale paths.
fn fts_page(
    graph: &crate::codegraph::CodeGraph,
    root: &Path,
    pattern: &str,
    glob: Option<&str>,
) -> Option<FtsPage> {
    let (_, with_content) = graph.content_coverage().ok()?;
    if with_content == 0 {
        return None;
    }
    // Punctuation-only literals tokenizes to zero FTS tokens — a phrase
    // query would silently match nothing (review C2). Walk instead.
    if !is_tokenizable(pattern) {
        return None;
    }
    // Fetch beyond the display cap so glob post-filtering cannot starve the
    // first page (a restrictive glob discards early hits).
    let raw = graph.search_content(pattern, MAX_MATCHES * 5).ok()?;
    let pats = compile_globs(glob).ok()?;
    let mut hits = Vec::new();
    let mut total = 0usize;
    let mut files = std::collections::HashSet::new();
    for h in raw {
        if !pats
            .iter()
            .any(|p| p.matches_path(std::path::Path::new(&h.path)))
        {
            continue;
        }
        total += 1;
        files.insert(h.path.clone());
        if hits.len() < MAX_MATCHES {
            hits.push(h);
        }
    }
    if total == 0 {
        // Never assert "no matches" from the index — walk for the
        // authoritative answer. Two cases: (1) the fetch returned hits but
        // every one failed the glob, and the fetch is capped, so glob
        // matches may exist beyond it (review C3, the starved page). (2) the
        // fetch returned NOTHING — long treated as authoritative ("the
        // index covers every searchable file"), but the watcher's reindex
        // lags NEW files: a file written minutes ago has no FTS row yet,
        // and the F10 freshness check below only examines files already IN
        // the fetched hits — so an empty fetch silently false-negatived
        // newly written .coding/ files (observed 2026-12-29: 'bf0f71c' in a
        // fresh review file). An empty fetch can never prove absence.
        return None;
    }
    // F10 freshness: the watcher's reindex lags edits, so the FTS rows can
    // answer from pre-edit content. Compare EVERY glob-passing hit file on
    // the fetched page (the `files` set — so the displayed lines AND the
    // match counts stay authoritative; review 2026-09-17 finding 3)
    // against the as-of-index mtime (unix millis — the indexer's
    // `mtime_of`). Any mismatch — an unreadable/vanished file, or a hit
    // without a cg_files row — makes the page stale; the paths are
    // collected so a small staleness can be re-indexed inline.
    let stored = graph.stored_file_meta().ok()?;
    let mut stale = Vec::new();
    for path in &files {
        let meta = std::fs::metadata(root.join(path)).ok();
        let mtime_disk = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        let size_disk = meta.map(|m| m.len());
        let entry = stored.get(path);
        let mtime_index = entry.and_then(|m| m.mtime);
        // Same rule as before: a hit without a row, or a moved mtime, is
        // stale (an unreadable file reads as `None != Some(..)`).
        if mtime_index.is_none() || mtime_disk != mtime_index {
            stale.push(StaleFile {
                path: path.clone(),
                mtime_index,
                stored_hash: entry.and_then(|m| m.content_hash.clone()),
                mtime_disk,
                size_disk,
            });
        }
    }
    Some(FtsPage {
        hits,
        total,
        files,
        stale,
    })
}

/// Try the FTS content index for a single-line literal pattern. Returns
/// `None` when the index is unavailable, unpopulated, or errors — the caller
/// then walks, transparently. Also `None` (→ walk) when the literal cannot
/// tokenize (zero FTS tokens would match nothing) or when the glob post-filter
/// discarded every fetched hit (glob matches may exist beyond the fetch cap —
/// the walk produces the authoritative answer). Hits are post-filtered
/// through the (already validated) glob so index results honor the same
/// scoping as the walk.
///
/// F10 staleness (the FTS rows lag the working tree for some hit files) is
/// REPAIRED, not just surfaced: when at most [`STALE_REINDEX_CAP`] files are
/// stale and no index pass is running, they are re-indexed inline
/// ([`crate::codegraph::CodeGraph::reindex_stale_files`], under
/// [`crate::codegraph::STALE_REINDEX_BUDGET`]) and the query is re-run ONCE
/// from the fresh index — the outcome then carries the number of files
/// actually refreshed so the caller can disclose the side effect; a repair
/// the re-query still trips over (a budget spent mid-set) carries the
/// refreshed set on [`FtsOutcome::Stale`], so those records survive. A
/// staleness above the ceiling, a budget that ran out with files still
/// stale, a busy index pass, a failed re-index, or files edited again during
/// the retry yields [`FtsOutcome::Stale`] — the caller walks and surfaces the
/// staleness. A re-index that empties the result set returns `None` (→ walk,
/// no note): the walk is the authoritative answer.
pub(crate) fn try_index(
    graph: &crate::codegraph::CodeGraph,
    root: &Path,
    pattern: &str,
    glob: Option<&str>,
) -> Option<FtsOutcome> {
    let mut reindexed = 0usize;
    let mut last_stale: Vec<StaleFile> = Vec::new();
    for attempt in 0..2 {
        let page = fts_page(graph, root, pattern, glob)?;
        if page.stale.is_empty() {
            return Some(FtsOutcome::Hits(IndexHits {
                hits: page.hits,
                total: page.total,
                files: page.files.len(),
                reindexed,
                stale: std::mem::take(&mut last_stale),
                over_ceiling: Vec::new(),
            }));
        }
        if attempt == 0 && page.stale.len() <= STALE_REINDEX_CAP {
            // The budget-bounded pass: an Err (busy/failed) and a spent
            // budget with nothing refreshed both land on 0 → walk below. A
            // budget spent MID-set leaves the rest stale, so the re-query
            // still trips and the caller walks — `reindexed` can never
            // over-report.
            let paths: Vec<String> = page.stale.iter().map(|s| s.path.clone()).collect();
            let refreshed = graph
                .reindex_stale_files(&paths, crate::codegraph::STALE_REINDEX_BUDGET)
                .unwrap_or(0);
            if refreshed > 0 {
                reindexed = refreshed;
                last_stale = page.stale;
                continue; // re-query once from the fresh index
            }
        }
        return Some(FtsOutcome::Stale {
            stale: page.stale,
            repaired: std::mem::take(&mut last_stale),
        });
    }
    None
}

/// Run the FTS index once per alternation branch and merge the pages
/// (backlog c439dda0). Returns [`FtsOutcome::Hits`] only when EVERY branch
/// served a fresh page: hits deduped by (path, line) in branch order and
/// each kept line VERIFIED against `re` — the FTS phrase drops non-token
/// characters, so a raw row can match where the regex does not (review
/// B1); a phantom row is dropped here rather than shown. `total` is the
/// SUM of the branch totals (each branch's raw post-glob count — the same
/// hedge as the single path's "... and more" line), `files` the distinct
/// verified paths, `reindexed`/`stale` the accumulated inline-repair
/// records. Any branch returning `None` (index unpopulated, a
/// non-tokenizable branch, zero post-glob hits) walks the whole query
/// transparently; a branch returning `Stale` short-circuits to the walk
/// carrying that branch's still-stale records plus every earlier branch's
/// inline repairs, so no F10 evidence is lost. Shared with `search_read`.
pub(crate) fn try_index_alternation(
    graph: &crate::codegraph::CodeGraph,
    root: &Path,
    branches: &[String],
    glob: Option<&str>,
    re: &regex::Regex,
) -> Option<FtsOutcome> {
    let mut hits: Vec<crate::codegraph::store::ContentHit> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut verified_files: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut total = 0usize;
    let mut reindexed = 0usize;
    let mut stale_records: Vec<StaleFile> = Vec::new();
    for branch in branches {
        match try_index(graph, root, branch, glob) {
            Some(FtsOutcome::Hits(ix)) => {
                reindexed += ix.reindexed;
                stale_records.extend(ix.stale);
                total += ix.total;
                for h in ix.hits {
                    // Dedup across branches first: the same (file, line)
                    // verifies identically wherever it came from.
                    if !seen.insert((h.path.clone(), h.line)) {
                        continue;
                    }
                    if !re.is_match(&h.text) {
                        continue; // FTS phantom row — the regex says no.
                    }
                    verified_files.insert(h.path.clone());
                    if hits.len() < MAX_MATCHES {
                        hits.push(h);
                    }
                }
            }
            Some(FtsOutcome::Stale { stale, repaired }) => {
                // The walk is authoritative; earlier branches' inline
                // repairs keep their log records.
                let mut all_repaired = stale_records;
                all_repaired.extend(repaired);
                return Some(FtsOutcome::Stale {
                    stale,
                    repaired: all_repaired,
                });
            }
            None => return None,
        }
    }
    if hits.is_empty() {
        // Every fetched row failed regex verification — the index cannot
        // answer this query; the walk is authoritative.
        return None;
    }
    Some(FtsOutcome::Hits(IndexHits {
        hits,
        total,
        files: verified_files.len(),
        reindexed,
        stale: stale_records,
        over_ceiling: Vec::new(),
    }))
}

/// When files over the index's 1 MB cap add hits to an index-served
/// page, they may occupy at most half of the [`MAX_MATCHES`] page — the
/// ranked FTS hits keep the other half (plan f62b8b5b).
const OVERSIZE_HIT_CAP: usize = MAX_MATCHES / 2;

/// Human label for a byte ceiling in skip notes (plan f62b8b5b): whole
/// megabytes read as "X MB", anything else keeps byte precision (test
/// ceilings are small).
pub(crate) fn size_label(bytes: u64) -> String {
    if bytes >= 1_000_000 && bytes.is_multiple_of(1_000_000) {
        format!("{} MB", bytes / 1_000_000)
    } else {
        format!("{bytes} bytes")
    }
}

/// Render a capped, comma-separated listing of paths: the first few
/// verbatim, then a "+K more" hedge so a pathological tree cannot flood
/// the answer.
pub(crate) fn capped_path_list(paths: &[String]) -> String {
    const LIST_CAP: usize = 3;
    let shown: Vec<&str> = paths.iter().take(LIST_CAP).map(|s| s.as_str()).collect();
    let hidden = paths.len().saturating_sub(LIST_CAP);
    if hidden > 0 {
        format!("{} +{hidden} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// The skip note for files above the walk's size ceiling (plan
/// f62b8b5b): "skipped N file(s) over X MB: a, b, …" — a size skip must
/// never be a silent miss. `None` when nothing was skipped.
pub(crate) fn oversize_skip_note(over_ceiling: &[String], ceiling: u64) -> Option<String> {
    (!over_ceiling.is_empty()).then(|| {
        format!(
            "skipped {} file(s) over {}: {}",
            over_ceiling.len(),
            size_label(ceiling),
            capped_path_list(over_ceiling)
        )
    })
}

/// Scan the files the FTS index skips for size — recorded by the index
/// pass in `cg_oversize` (plan f62b8b5b) — so an index-served literal
/// query cannot silently miss a source file over the 1 MB index cap. NO
/// per-query tree walk: only the recorded paths are read, filtered by
/// the glob and re-validated through `should_search_ignoring_size` (the
/// record is a cache — the file may have been deleted or turned into a
/// data file since the pass). A recorded file above the walk's own
/// ceiling is not scanned; it is collected into `IndexHits::over_ceiling`
/// so the answer names it as skipped.
///
/// Hits merge into `ix` deduped by (path, line) against the FTS page and
/// each other, capped at [`OVERSIZE_HIT_CAP`] (the ranked FTS hits are
/// truncated to the other half of the page so the result stays bounded);
/// `total`/`files` grow by the scanned counts so the "and more" hedge
/// stays truthful.
pub(crate) fn merge_oversize_scan(
    graph: &crate::codegraph::CodeGraph,
    root: &Path,
    pattern: &str,
    re: &regex::Regex,
    glob: Option<&str>,
    walk_ceiling: u64,
    ix: &mut IndexHits,
) {
    let recorded = match graph.oversize_paths() {
        Ok(p) => p,
        Err(_) => return, // best-effort — the FTS page still serves
    };
    if recorded.is_empty() {
        return;
    }
    let patterns = match compile_globs(glob) {
        Ok(p) => p,
        Err(_) => return,
    };
    let mut seen: std::collections::HashSet<(String, usize)> =
        ix.hits.iter().map(|h| (h.path.clone(), h.line)).collect();
    let mut hits: Vec<crate::codegraph::store::ContentHit> = Vec::new();
    let mut files: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut total = 0usize;
    for rel in recorded {
        if !patterns.iter().any(|p| p.matches_path(Path::new(&rel))) {
            continue;
        }
        let abs = root.join(&rel);
        if !should_search_ignoring_size(&abs, root) {
            continue;
        }
        let size = std::fs::metadata(&abs).map(|m| m.len()).unwrap_or(0);
        if size > walk_ceiling {
            ix.over_ceiling.push(rel);
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&abs) else {
            continue; // vanished or binary — the walk path is authoritative
        };
        for m in pattern::match_lines(&content, re, pattern) {
            total += 1;
            if seen.insert((rel.clone(), m.line)) {
                files.insert(rel.clone());
            }
            if hits.len() < OVERSIZE_HIT_CAP {
                hits.push(crate::codegraph::store::ContentHit {
                    path: rel.clone(),
                    line: m.line,
                    text: m.text,
                    // After every ranked FTS hit (bm25: lower = better).
                    rank: f64::INFINITY,
                });
            }
        }
    }
    if total > 0 {
        ix.total += total;
        ix.files += files.len();
    }
    if !hits.is_empty() {
        ix.hits.truncate(MAX_MATCHES - OVERSIZE_HIT_CAP);
        ix.hits.append(&mut hits);
    }
}

/// Render a fresh index page as the `search` success body (shared by the
/// single-literal and alternation-branch paths): one `path:line: text`
/// row per hit, the `N matches in M files (engine: index)` summary, and
/// the "... and more" hedge when the page is capped.
fn index_success_body(ix: &IndexHits) -> String {
    let lines: Vec<String> = ix
        .hits
        .iter()
        .map(|h| format!("{}:{}: {}", h.path, h.line, h.text.trim()))
        .collect();
    let mut body = format!(
        "{} matches in {} files (engine: index)\n\n{}",
        ix.total,
        ix.files,
        lines.join("\n")
    );
    if ix.total > ix.hits.len() {
        body.push_str("\n... and more matches (narrow your pattern or use a glob filter)");
    }
    body
}

/// Probe one stale file's disk evidence for the staleness log: mtime, size,
/// and the raw + LF-normalized content hashes the classifier compares against
/// the index. `None` when the file cannot be read (vanished/unreadable).
fn probe_disk(root: &Path, rel: &str) -> Option<crate::index_staleness::DiskProbe> {
    let abs = root.join(rel);
    let bytes = std::fs::read(&abs).ok()?;
    let meta = std::fs::metadata(&abs).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let raw_hash = crate::codegraph::content_hash(&bytes);
    let lf_hash = if bytes.contains(&b'\r') {
        crate::codegraph::content_hash(&lf_normalized(&bytes))
    } else {
        raw_hash.clone()
    };
    Some(crate::index_staleness::DiskProbe {
        mtime,
        size: meta.len(),
        raw_hash,
        lf_hash,
    })
}

/// `bytes` with CRLF pairs normalized to LF — the line-ending-flip probe (a
/// lone CR is left alone: classic-Mac endings are not a thing in this
/// project).
fn lf_normalized(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            i += 1; // drop the CR, keep the LF on the next round
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// How many stale paths a note names before "+N more" (and the log pointer)
/// takes over.
pub(crate) const NOTE_SAMPLE_PATHS: usize = 3;

/// Classify, log, and sample the stale files behind an index note (backlog
/// fc1d57fe). The disk-hash probe runs only for sets small enough to be
/// repaired inline (≤ `STALE_REINDEX_CAP`) — the log must never out-cost the
/// cap it explains. Returns the ≤ [`NOTE_SAMPLE_PATHS`] paths the note names;
/// the full list lives in the log.
pub(crate) fn log_stale(
    log: Option<&crate::index_staleness::StalenessLog>,
    tool: &str,
    root: &Path,
    stale: &[StaleFile],
    action: crate::index_staleness::Action,
) -> Vec<String> {
    use crate::index_staleness::{classify, Cause, StaleEntry};
    if stale.is_empty() {
        return Vec::new();
    }
    // The probe exists for the log's cause classification only — with no log
    // wired the entries are dropped unread, so skip the disk reads.
    let probe_hashes = log.is_some() && stale.len() <= STALE_REINDEX_CAP;
    let entries: Vec<StaleEntry> = stale
        .iter()
        .map(|s| {
            let probe = if probe_hashes {
                probe_disk(root, &s.path)
            } else {
                None
            };
            let cause = if probe_hashes {
                classify(s.stored_hash.as_deref(), probe.as_ref())
            } else if s.mtime_index.is_none() {
                Cause::Unindexed
            } else {
                Cause::MtimeDrift
            };
            StaleEntry {
                path: s.path.clone(),
                cause,
                mtime_index: s.mtime_index,
                mtime_disk: s.mtime_disk,
                size_disk: s.size_disk,
            }
        })
        .collect();
    if let Some(log) = log {
        log.record(tool, &entries, action);
    }
    entries
        .iter()
        .take(NOTE_SAMPLE_PATHS)
        .map(|e| e.path.clone())
        .collect()
}

/// The note detail naming the first stale files: ` (a.rs, b.rs, +2 more)`
/// plus, when the log is wired, where the full list went. Empty when there is
/// nothing to name (the note keeps its bare count then).
pub(crate) fn stale_detail(sample: &[String], total: usize, logged: bool) -> String {
    if sample.is_empty() {
        return String::new();
    }
    let mut names = sample.join(", ");
    if total > sample.len() {
        names.push_str(&format!(", +{} more", total - sample.len()));
    }
    if logged {
        format!(
            " ({names}); full list: {}",
            crate::index_staleness::STALENESS_LOG_FILE
        )
    } else {
        format!(" ({names})")
    }
}

/// Prepend the literal-fallback note (if any) so the model sees "these are
/// literal matches" before reading the results themselves.
pub(crate) fn with_note(body: String, note: &Option<String>) -> String {
    match note {
        Some(n) => format!("note: {n}\n\n{body}"),
        None => body,
    }
}

/// Merge one more component into a prepended-note option ("; "-joined,
/// like [`merged_note`]) — for notes that only exist on one outcome arm
/// (the stale-index note, the inline re-index disclosure). The component
/// must NOT start with "note: " — [`with_note`] adds that prefix once.
pub(crate) fn push_note(note: Option<String>, add: String) -> Option<String> {
    match note {
        Some(n) => Some(format!("{n}; {add}")),
        None => Some(add),
    }
}

/// Merge the delegated-answer block (when a symbol hunt narrowed by a glob
/// is prepended above normal results), the literal-fallback note, the
/// symbol nudge, the literal-engine TIP, and the known-memory-hit note into
/// ONE prepended note (joined with "; ") — every component must stay ABOVE
/// the results: tool output is capped for the context budget, so a note
/// appended at the end could be truncated away exactly when the results are
/// long. The delegation block rides FIRST (it is the answer, not steering).
/// At most two of the steering components can co-occur in practice (a
/// metachar-free pattern never trips the broken-regex fallback; the TIP is
/// suppressed when the nudge fires), but all pairings are joined uniformly.
pub(crate) fn merged_note(
    delegation: Option<String>,
    fallback: Option<String>,
    nudge: Option<String>,
    tip: Option<String>,
    known: Option<String>,
) -> Option<String> {
    let joined: Vec<&str> = [
        delegation.as_deref(),
        fallback.as_deref(),
        nudge.as_deref(),
        tip.as_deref(),
        known.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join("; "))
    }
}

/// F2: filename fallback — when a content search matched nothing, match
/// the pattern against the walked files' project-relative paths (a plan
/// file never contains its own id, so id hunts otherwise walk the whole
/// tree for zero hits — the 2026-09-15 tally's one true MISS). Cheap:
/// reuses the walk's already-collected list, no extra fs access.
pub(crate) fn filename_matches(paths: &[PathBuf], root: &Path, re: &regex::Regex) -> Vec<String> {
    paths
        .iter()
        .filter_map(|p| {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/");
            re.is_match(&rel).then_some(rel)
        })
        .collect()
}

/// The F2 hint line for [`filename_matches`] results: the count plus up to
/// five example paths; empty when there are none.
pub(crate) fn filename_hint(hits: &[String]) -> String {
    if hits.is_empty() {
        return String::new();
    }
    let shown: Vec<&str> = hits.iter().take(5).map(String::as_str).collect();
    format!(
        "; no content matches, but {} file path(s) match the pattern: {}{}",
        hits.len(),
        shown.join(", "),
        if hits.len() > 5 { ", …" } else { "" }
    )
}

/// F9: a pattern that IS a backlog id gets a fired-only "known memory hit"
/// note when a derived row knows it — the warranted memory lookup this
/// session class had no nudge surface for. UUID-shaped patterns only:
/// commit shas have no cheap deterministic store lookup (documented
/// residual). Best-effort: one indexed prefix SELECT; any error → None.
pub(crate) async fn known_memory_note(
    store: &Arc<dyn crate::memory::MemoryStoreTrait>,
    pattern: &str,
) -> Option<String> {
    let id = backlog_id_shape(pattern)?;
    let hits = store
        .list_filtered(
            &crate::memory::MemoryFilter::new()
                .title_prefix(format!("PLAN: backlog {id}"))
                .limit(1),
        )
        .await
        .ok()?;
    hits.first().map(|m| {
        format!(
            "known memory hit: '{}' — this id is a known backlog item; memory_search it for detail",
            m.title
        )
    })
}

/// The backlog id the pattern consists of, when it does — a canonical
/// 8-4-4-4-12 hex UUID (trimmed). Anything else (real content searches,
/// shas, prose) returns `None` and the store is never touched.
fn backlog_id_shape(pattern: &str) -> Option<&str> {
    let t = pattern.trim();
    let parts: Vec<&str> = t.split('-').collect();
    let lens = [8usize, 4, 4, 4, 12];
    let shaped = parts.len() == 5
        && parts
            .iter()
            .zip(lens)
            .all(|(p, l)| p.len() == l && p.chars().all(|c| c.is_ascii_hexdigit()));
    shaped.then_some(t)
}

/// Typed memory-record prefixes that mark a pattern as a memory hunt — the
/// same convention the memory system itself uses for record titles.
const MEMORY_TYPED_PREFIXES: [&str; 6] = [
    "SPEC:", "DECISION:", "BUG:", "PLAN:", "HOW:", "REVIEW:",
];

/// Does this query target the memory store rather than file content?
/// Conservative by design (backlog b804012f): only a glob anchored on the
/// knowledge/reviews directories or an explicit typed prefix fires — a
/// pattern that merely MENTIONS `.coding/knowledge` is a legitimate content
/// search and stays one. False positives cost real results (the walk is
/// skipped); misses cost nothing (plain search).
pub(crate) fn memory_hunt(pattern: &str, glob: Option<&str>) -> bool {
    if let Some(g) = glob {
        if g.contains(".coding/knowledge") || g.contains(".coding/reviews") {
            return true;
        }
    }
    let trimmed = pattern.trim_start();
    MEMORY_TYPED_PREFIXES.iter().any(|p| trimmed.starts_with(p))
}

/// The delegated memory answer for a memory-targeted query (backlog
/// b804012f): run the semantic recall the model would otherwise reach for
/// with `memory_search` and build the block the caller PREPENDS above the
/// normal results (backlog c439dda0 — the file search runs in the same
/// response; no identical re-issue). Best-effort — a missed detection, an
/// empty recall, or any store error returns `None` and the caller falls
/// through to the normal search.
pub(crate) async fn memory_delegation_block(
    store: &Arc<dyn crate::memory::MemoryStoreTrait>,
    pattern: &str,
    glob: Option<&str>,
) -> Option<String> {
    if !memory_hunt(pattern, glob) {
        return None;
    }
    let filter = crate::memory::MemoryFilter::new().limit(3);
    let hits = store.recall(pattern, &filter).await.ok()?;
    if hits.is_empty() {
        return None;
    }
    let mut out = String::from(
        "AUTO-DELEGATED to memory — this query targets the memory store \
         (the plain file search follows below; re-issue this exact search \
         to drop the block):",
    );
    for (i, sm) in hits.iter().enumerate() {
        let gist: String = sm.memory.content.chars().take(160).collect();
        let gist = gist.split_whitespace().collect::<Vec<&str>>().join(" ");
        out.push_str(&format!(
            "\n  {}. [{}] {} (score {:.2}) — {gist}",
            i + 1,
            sm.memory.tier,
            sm.memory.title,
            sm.score,
        ));
    }
    out.push_str(&format!("\n  full detail: memory_search(query=\"{pattern}\")"));
    Some(out)
}

#[async_trait]
impl Tool for SearchTool {
    fn name(&self) -> &str {
        "search"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Agent
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "search",
            "Searches a pattern (regex by default, or literal) in files \
             matching an optional glob; returns matching lines with paths and \
             line numbers. target/, node_modules/, .git/ and dist/ are \
             skipped. A broken regex is matched literally with a note. \
             ESCAPE-HATCH: for text with regex metacharacters or backslashes \
             prefer literal:true (it avoids escaping) — e.g. a search for the \
             literal (?< is pattern (?< with literal true; if a call is \
             rejected as malformed, do NOT resend it — reformulate. For symbol \
             questions (where is X defined, who calls X, blast radius) call \
             graph_search, then graph_context(id=...), FIRST; this tool is for \
             text occurrences (comments, string literals, config keys, log \
             text). A pattern naming an indexed symbol ('fn X', 'X(', 'a::b', \
             'who calls X'), and memory hunts (.coding/knowledge|reviews \
             globs, SPEC:/DECISION:/ prefixes), also get the graph or memory \
             answer inline above the file matches; re-issue the same search to \
             drop that block.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "The pattern to search for. Prefer literal:true for regex metacharacters or backslashes."},
                    "glob": {"type": "string", "description": "Glob pattern to filter files (e.g. \"**/*.rs\")."},
                    "literal": {"type": "boolean", "description": "Treat pattern as literal text (default: false, regex). RECOMMENDED for text with regex metacharacters or backslashes."}
                },
                "required": ["pattern"]
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args: SearchArgs = match serde_json::from_value(args.clone()) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(crate::tool::error_message::sanitize_arguments_error_with(self.name(), &e, &args)),
        };

        // Validate the glob BEFORE use so a pattern that escapes the sandbox
        // root (absolute path, drive prefix, UNC, `..` traversal) is rejected
        // outright rather than read. Auto-run tool — no approval to catch this.
        if let Some(glob) = &args.glob {
            if let Err(e) = validate_glob(glob) {
                return ToolResult::error(e);
            }
        }

        // F9: known-backlog-item note — fired only when the pattern is
        // uuid-shaped AND a derived row knows it (best-effort, one SELECT).
        let memory_note = match &self.memory {
            Some(store) => known_memory_note(store, &args.pattern).await,
            None => None,
        };

        // Auto-delegation escape hatch (backlog b804012f, set semantics
        // 2026-01-03): a repeat of ANY previously delegated query skips
        // delegation entirely and runs the plain file search. Sticky per
        // exact key — interleaved delegating queries never break an earlier
        // escape, and there is no delegate/escape ping-pong.
        let key = DelegatedKey::new(&args.pattern, args.glob.as_deref(), args.literal);
        let escape = self.delegation_state.lock().unwrap().contains(&key);

        // Memory delegation (backlog b804012f): a query targeting the memory
        // store (knowledge/reviews glob or typed prefix) gets the recall
        // answer inline. Async store read — before the blocking scan, like
        // the F9 note above.
        let memory_block = if escape {
            None
        } else {
            match &self.memory {
                Some(store) => {
                    memory_delegation_block(store, &args.pattern, args.glob.as_deref()).await
                }
                None => None,
            }
        };

        // Offload the blocking scan onto the blocking pool (Perf H1). search is
        // O(files × lines) with full content loads per matched file — the
        // highest-leverage tool to offload. The regex compile + glob + per-file
        // metadata + read_to_string + match loop all run in one closure so the
        // exact early-exit/cap/count semantics are preserved (only the *thread*
        // the work runs on changes). The sandbox contributes only its root
        // (a PathBuf), moved in by value.
        let root = self.sandbox.root().to_path_buf();
        let graph = self.graph.clone();
        let staleness_log = self.staleness_log.clone();
        let delegation_state = self.delegation_state.clone();
        let walk_ceiling = self.walk_ceiling;
        tokio::task::spawn_blocking(move || {
            // Compile via the shared helper: a broken regex degrades to
            // literal matching with a visible note (read tool — no mutation
            // risk), instead of erroring the whole call.
            let compiled = match pattern::compile_with_fallback(&args.pattern, args.literal, true) {
                Ok(c) => c,
                Err(e) => return ToolResult::error(e),
            };
            let re = compiled.regex;
            let fallback_note = compiled.fallback_note;
            // Backlog c439dda0: captured here, before merged_note moves
            // `fallback_note` — the alternation split gate below must know
            // whether the regex compiled clean (a fallback-fired pattern
            // matches verbatim, review B1 — never split).
            let fallback_fired = fallback_note.is_some();

            // Auto-delegation (backlog b804012f): a symbol hunt the graph
            // can answer gets the answer inline instead of the advisory
            // nudge; a memory-targeted query gets the recall answer (memory
            // wins when both fire — a knowledge/reviews glob is a memory
            // hunt by definition). The block PREPENDS above the normal
            // results in the SAME response (backlog c439dda0 — the file
            // search is never skipped, so no identical re-issue is
            // needed), and the key is recorded so an immediate repeat
            // drops the block and returns the plain search alone (the
            // escape hatch).
            let symbol_block = if escape {
                None
            } else {
                graph.as_deref().and_then(|g| {
                    symbol_hunt_names(&args.pattern).and_then(|names| {
                        crate::tool::agent::codegraph::symbol_delegation_block(g, &names)
                    })
                })
            };
            let delegated = memory_block.or(symbol_block);
            let mut prepended: Option<String> = None;
            if let Some(block) = delegated {
                // Record the key on the delegated arm — the block promises
                // the escape ("re-issue this exact search…"), so the repeat
                // must run the plain search (review 2026-12-28 H1). Set
                // semantics: the key joins the bypass set (dedup, bounded —
                // oldest evicted) without replacing other queries' escapes.
                {
                    let mut set = delegation_state.lock().unwrap();
                    set.retain(|k| *k != key);
                    set.push(key);
                    let overflow = set.len().saturating_sub(DELEGATION_SET_CAP);
                    set.drain(..overflow);
                }
                // Backlog c439dda0: the file search is NEVER skipped — the
                // block rides ABOVE the normal results in the SAME response
                // (merged_note renders it first), so no identical re-issue
                // is needed. The recorded key keeps the escape hatch: the
                // repeat drops the block and returns the plain search
                // alone.
                prepended = Some(block);
            }

            // Symbol-shaped pattern? One advisory line nudging toward the
            // graph tools (cheap: a single indexed SELECT, skipped for
            // non-identifier patterns and absent/unindexed graphs). The
            // literal-engine TIP rides the same line when the nudge did NOT
            // fire (symbol steering wins — one note, not two). Both yield
            // when a delegated block is prepended (it subsumes them). All
            // merged so everything rides ABOVE the results.
            let nudge = if prepended.is_some() {
                None
            } else {
                symbol_nudge(&graph, &args.pattern)
            };
            let tip = if prepended.is_some() {
                None
            } else {
                literal_tip(&graph, &args.pattern, args.literal, nudge.is_some())
            };
            let note = merged_note(prepended, fallback_note, nudge, tip, memory_note);

            // The FTS content index serves literal, single-line queries when
            // populated. A pattern containing \n spans FTS's per-line rows —
            // those stay on the walk path, where match_lines handles them.
            // A fallback-fired pattern (broken regex retried as literal) also
            // walks: the FTS phrase drops non-token characters (e.g. `foo(`
            // queries token `foo`), matching MORE lines than the literal
            // promises — only the walk engine keeps "matched literally"
            // semantics exact (review B1). A stale index (F10) is repaired
            // inline for a modest staleness — try_index re-indexes at most
            // STALE_REINDEX_CAP files under the codegraph stale-reindex
            // budget, then re-queries once — so a Stale outcome here means
            // the repair was not attempted or did not clear it (beyond the
            // ceiling, the budget spent, a pass running, or re-edited files).
            let mut stale_note: Option<String> = None;
            if args.literal && !args.pattern.contains('\n') {
                if let Some(g) = &graph {
                    match try_index(g, &root, &args.pattern, args.glob.as_deref()) {
                        Some(FtsOutcome::Hits(mut ix)) => {
                            // Plan f62b8b5b: files over the index's 1 MB
                            // cap never enter the FTS index — scan the
                            // recorded oversize set so this path cannot
                            // silently miss them (no per-query tree walk).
                            if let Some(g) = graph.as_deref() {
                                merge_oversize_scan(
                                    g,
                                    &root,
                                    &args.pattern,
                                    &re,
                                    args.glob.as_deref(),
                                    walk_ceiling,
                                    &mut ix,
                                );
                            }
                            // try_index returns Hits only with total ≥ 1
                            // (an empty fetch walks — 2026-01-03), so the
                            // hits are never empty here; the C2 metachar
                            // retry hint lives on the walk path.
                            let body = index_success_body(&ix);
                            // Disclose the inline re-index (F10): a read
                            // tool mutated the index DB — the note rides
                            // ABOVE the results (truncation-safe).
                            let note = if ix.reindexed > 0 {
                                let sample = log_stale(
                                    staleness_log.as_ref(),
                                    "search",
                                    &root,
                                    &ix.stale,
                                    crate::index_staleness::Action::InlineReindex,
                                );
                                push_note(
                                    note,
                                    format!(
                                        "reindexed {} stale file(s){} — serving fresh index results",
                                        ix.reindexed,
                                        stale_detail(&sample, ix.stale.len(), staleness_log.is_some())
                                    ),
                                )
                            } else {
                                note
                            };
                            let note = match oversize_skip_note(&ix.over_ceiling, walk_ceiling) {
                                Some(s) => push_note(note, s),
                                None => note,
                            };
                            return ToolResult::success(with_note(body, &note));
                        }
                        Some(FtsOutcome::Stale { stale, repaired }) => {
                            // A budget spent mid-set refreshed part of the set
                            // before the re-query still tripped — those files
                            // were repaired inline and keep their records
                            // (review LOW 2); the rest is surfaced below.
                            log_stale(
                                staleness_log.as_ref(),
                                "search",
                                &root,
                                &repaired,
                                crate::index_staleness::Action::InlineReindex,
                            );
                            let sample = log_stale(
                                staleness_log.as_ref(),
                                "search",
                                &root,
                                &stale,
                                crate::index_staleness::Action::SurfacedOnly,
                            );
                            stale_note = Some(format!(
                                "content index stale for {} file(s){} — serving tree-walk results",
                                stale.len(),
                                stale_detail(&sample, stale.len(), staleness_log.is_some())
                            ));
                        }
                        None => {}
                    }
                }
            }
            // Backlog c439dda0: a REGEX-mode alternation whose branches
            // are all escape-only literals (`memory\.db|codegraph\.db`)
            // is exact literal semantics per branch — the index serves
            // each branch and the merged page is deduped by (path, line)
            // and verified against the compiled regex, so the response is
            // never wider than the regex itself. A fallback-fired pattern
            // never splits (the fallback promises verbatim-literal
            // matching, review B1); literal:true keeps a `|` as one
            // verbatim literal; any branch the index cannot serve —
            // unpopulated, non-tokenizable, zero post-glob hits, or
            // staleness beyond inline repair — falls the WHOLE query back
            // to the walk, which stays authoritative.
            if !args.literal && !fallback_fired && !args.pattern.contains('\n') {
                if let Some(branches) = split_alternation_literals(&args.pattern) {
                    if let Some(g) = &graph {
                        match try_index_alternation(
                            g,
                            &root,
                            &branches,
                            args.glob.as_deref(),
                            &re,
                        ) {
                            Some(FtsOutcome::Hits(mut ix)) => {
                                // Plan f62b8b5b: same oversize coverage
                                // as the single-literal path, scanned
                                // once against the FULL alternation
                                // regex (exact per line, deduped).
                                if let Some(g) = graph.as_deref() {
                                    merge_oversize_scan(
                                        g,
                                        &root,
                                        &args.pattern,
                                        &re,
                                        args.glob.as_deref(),
                                        walk_ceiling,
                                        &mut ix,
                                    );
                                }
                                let body = index_success_body(&ix);
                                // Disclose the inline re-index (F10), same
                                // disclosure as the single-literal path.
                                let note = if ix.reindexed > 0 {
                                    let sample = log_stale(
                                        staleness_log.as_ref(),
                                        "search",
                                        &root,
                                        &ix.stale,
                                        crate::index_staleness::Action::InlineReindex,
                                    );
                                    push_note(
                                        note,
                                        format!(
                                            "reindexed {} stale file(s){} — serving fresh index results",
                                            ix.reindexed,
                                            stale_detail(&sample, ix.stale.len(), staleness_log.is_some())
                                        ),
                                    )
                                } else {
                                    note
                                };
                                let note = match oversize_skip_note(&ix.over_ceiling, walk_ceiling) {
                                    Some(s) => push_note(note, s),
                                    None => note,
                                };
                                return ToolResult::success(with_note(body, &note));
                            }
                            Some(FtsOutcome::Stale { stale, repaired }) => {
                                log_stale(
                                    staleness_log.as_ref(),
                                    "search",
                                    &root,
                                    &repaired,
                                    crate::index_staleness::Action::InlineReindex,
                                );
                                let sample = log_stale(
                                    staleness_log.as_ref(),
                                    "search",
                                    &root,
                                    &stale,
                                    crate::index_staleness::Action::SurfacedOnly,
                                );
                                stale_note = Some(format!(
                                    "content index stale for {} file(s){} — serving tree-walk results",
                                    stale.len(),
                                    stale_detail(&sample, stale.len(), staleness_log.is_some())
                                ));
                            }
                            None => {}
                        }
                    }
                }
            }
            // F10: a stale index outcome already fell through to the walk —
            // merge the staleness into the prepended note so the explanation
            // rides ABOVE the results (truncation-safe). push_note joins
            // without a "note: " prefix — with_note adds it exactly once.
            let note = match stale_note {
                Some(s) => push_note(note, s),
                None => note,
            };

            // Pruned tree walk (shared helper): ignored directories are cut
            // wholesale — their children are never enumerated — and each
            // directory's entries arrive sorted (glob-crate-equivalent
            // order). An unreadable root degrades to an empty walk, exactly
            // like the old glob enumeration failure. Every yielded path is
            // under the sandbox root by construction.
            let walked =
                walk_searchable(&root, args.glob.as_deref(), walk_ceiling).unwrap_or_default();
            let paths = walked.files;
            let pruned_dirs = walked.pruned_dirs;
            // Plan f62b8b5b: files above the walk's ceiling are named in
            // the answer — a size skip must never be a silent miss.
            let note = match oversize_skip_note(&walked.over_ceiling, walk_ceiling) {
                Some(s) => push_note(note, s),
                None => note,
            };

            let mut results = Vec::new();
            let mut files_searched = 0u32;
            let mut files_matched = 0u32;
            let mut total_matches = 0usize;
            let mut capped = false;

            for entry in &paths {
                // Early exit once we have collected MAX_MATCHES results.
                // This avoids reading and scanning further file contents (Perf quick win).
                if results.len() >= MAX_MATCHES {
                    capped = true;
                    break;
                }
                files_searched += 1;
                let content = match std::fs::read_to_string(entry) {
                    Ok(c) => c,
                    Err(_) => continue, // skip binary/unreadable
                };
                let mut file_matched = false;
                // match_lines scans per-line for single-line patterns
                // (CRLF-safe via str::lines) and whole-content
                // (CRLF-normalized) for patterns that can span lines.
                for m in pattern::match_lines(&content, &re, &args.pattern) {
                    total_matches += 1;
                    // Only collect up to MAX_MATCHES; stop collecting
                    // and break out of this file's scan early.
                    if results.len() < MAX_MATCHES {
                        let rel = entry
                            .strip_prefix(&root)
                            .unwrap_or(entry)
                            .to_string_lossy()
                            .replace('\\', "/");
                        results.push(format!("{rel}:{}: {}", m.line, m.text.trim()));
                        file_matched = true;
                    } else {
                        capped = true;
                        break;
                    }
                }
                if file_matched {
                    files_matched += 1;
                }
                // After a file, re-check for early exit on next iteration (handled above).
            }

            let body = if results.is_empty() {
                // C2: a literal-mode miss over a regex-shaped pattern is
                // the signature of a mode mistake — the retry hint.
                let mode_hint = if args.literal && has_regex_metachars(&args.pattern) {
                    literal_metachar_hint()
                } else {
                    ""
                };
                // F7: a glob that matched zero FILES is a different failure
                // from a pattern that matched zero content — say so, so an
                // unsupported/garbled shape is diagnosable in one call.
                // Plan f62b8b5b: a glob that matched only files above the
                // walk's size ceiling says THAT — they were skipped by
                // size, not matched by nothing.
                let glob_hint = if args.glob.is_some() && files_searched == 0 {
                    if !walked.over_ceiling.is_empty() {
                        format!(
                            "; the glob matched only file(s) over the {} search ceiling: {}",
                            size_label(walk_ceiling),
                            capped_path_list(&walked.over_ceiling)
                        )
                    } else {
                        "; the glob matched no files — if that's unexpected, \
                         use extension-anchored shapes like **/*.rs"
                            .to_string()
                    }
                } else {
                    String::new()
                };
                // F2: filename fallback — point at path matches when the
                // content search came up empty.
                let name_hint = filename_hint(&filename_matches(&paths, &root, &re));
                format!(
                    "no matches found{mode_hint}{glob_hint}{name_hint} (searched {files_searched} files, skipped {pruned_dirs} ignored dirs, engine: walk)"
                )
            } else {
                let mut summary = format!(
                    "{} matches in {} files (searched {}, skipped {} ignored dirs, engine: walk)\n\n{}",
                    total_matches,
                    files_matched,
                    files_searched,
                    pruned_dirs,
                    results.join("\n")
                );
                if capped {
                    // With early-exit we stop scanning once MAX_MATCHES are collected,
                    // so we do not know the exact remainder. Reflect "and more".
                    summary.push_str(
                        "\n... and more matches (narrow your pattern or use a glob filter)",
                    );
                }
                summary
            };
            ToolResult::success(with_note(body, &note))
        })
        .await
        .unwrap_or_else(|e| ToolResult::error(format!("search task failed: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_tool(dir: &std::path::Path) -> SearchTool {
        SearchTool::new(Sandbox::new(dir).unwrap(), None)
    }

    #[test]
    fn graph_indexer_still_skips_files_over_one_megabyte() {
        // Plan 8f1e3a8c (unchanged by plan f62b8b5b): the GRAPH INDEXER
        // keeps the 1 MB cap — `should_search` is its predicate — while
        // the search walk now scans under its own, much larger ceiling
        // and the size-agnostic predicate keeps every other rule.
        let dir = tempdir().unwrap();
        let big = dir.path().join("big.rs");
        std::fs::write(&big, "x".repeat(1_000_001)).unwrap();
        let small = dir.path().join("small.rs");
        std::fs::write(&small, "fn small() {}").unwrap();
        assert!(
            !should_search(&big, dir.path()),
            "the graph indexer skips files over 1 MB"
        );
        assert!(should_search(&small, dir.path()));
        assert!(should_search_ignoring_size(&big, dir.path()));
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        let ignored = dir.path().join("target/big.rs");
        std::fs::write(&ignored, "fn t() {}").unwrap();
        assert!(
            !should_search_ignoring_size(&ignored, dir.path()),
            "ignored dirs stay ignored"
        );
        let other = tempdir().unwrap();
        assert!(
            !should_search_ignoring_size(&small, other.path()),
            "fails closed outside root"
        );
    }

    /// Write a `.rs` fixture of just over 1 MB (the graph index's size
    /// cap) whose only interesting item is `fn {marker}() {}`; the rest
    /// is comment padding.
    fn write_oversize_rs(path: &std::path::Path, marker: &str) {
        let mut body = format!("fn {marker}() {{}}\n");
        let line = "// padding line to push this file over the 1 MB index cap\n";
        while body.len() <= 1_000_000 {
            body.push_str(line);
        }
        std::fs::write(path, body).unwrap();
    }

    #[tokio::test]
    async fn search_finds_token_in_file_over_size_cap() {
        // Plan f62b8b5b regression: the search walk used the graph
        // indexer's 1 MB cap, so a large source file was silently
        // dropped — a pattern it contained answered "no matches" and a
        // glob naming it answered "the glob matched no files". The walk
        // now scans files up to its own much larger ceiling.
        let dir = tempdir().unwrap();
        write_oversize_rs(&dir.path().join("big.rs"), "oversized_unique_token");
        let tool = make_tool(dir.path());
        // Literal search, no glob.
        let result = tool
            .execute(json!({"pattern": "oversized_unique_token", "literal": true}))
            .await;
        assert!(result.success);
        assert!(
            result
                .output
                .contains("big.rs:1: fn oversized_unique_token()"),
            "literal search must find the match in the >1 MB file: {}",
            result.output
        );
        // Regex search, no glob.
        let result = tool
            .execute(json!({"pattern": "oversized_unique_token"}))
            .await;
        assert!(
            result
                .output
                .contains("big.rs:1: fn oversized_unique_token()"),
            "regex search must find the match in the >1 MB file: {}",
            result.output
        );
        // A glob naming the file must not answer "the glob matched no files".
        let result = tool.execute(
            json!({"pattern": "oversized_unique_token", "glob": "big.rs", "literal": true}),
        )
        .await;
        assert!(
            result
                .output
                .contains("big.rs:1: fn oversized_unique_token()"),
            "glob-named >1 MB file must be searched: {}",
            result.output
        );
        assert!(
            !result.output.contains("the glob matched no files"),
            "the glob DID match a file: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn search_names_files_skipped_over_walk_ceiling() {
        // Plan f62b8b5b: a file above the walk's size ceiling is never a
        // silent miss — it is NAMED in the answer, and a glob that matched
        // only such files says so instead of "the glob matched no files".
        // The ceiling is test-overridable, so no real 16 MB fixture.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("small.rs"), "fn small() {}").unwrap();
        std::fs::write(dir.path().join("huge.rs"), "fn huge() {}\n".repeat(64)).unwrap();
        let tool = make_tool(dir.path()).with_walk_ceiling(200);
        // A pattern that matches nowhere: the answer still names the skipped file.
        let result = tool
            .execute(json!({"pattern": "nomatch_anywhere", "literal": true}))
            .await;
        assert!(
            result
                .output
                .contains("skipped 1 file(s) over 200 bytes: huge.rs"),
            "the over-ceiling file is named as skipped: {}",
            result.output
        );
        // A glob naming only the skipped file says that, not "matched no files".
        let result = tool
            .execute(json!({"pattern": "nomatch_anywhere", "glob": "huge.rs", "literal": true}))
            .await;
        assert!(
            result.output.contains(
                "the glob matched only file(s) over the 200 bytes search ceiling: huge.rs"
            ),
            "the glob message names the size-skipped file: {}",
            result.output
        );
        assert!(
            !result.output.contains("the glob matched no files"),
            "the glob DID match a (too large) file: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn index_served_search_scans_files_over_index_cap() {
        // Plan f62b8b5b: the FTS index keeps the graph indexer's 1 MB cap,
        // but an index-served literal query must not silently miss a
        // source file over it — the index pass records the oversize
        // paths (cg_oversize) and the query scans exactly those files,
        // never the whole tree.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("small.rs"), "fn indexed_token_hit() {}\n").unwrap();
        write_oversize_rs(&dir.path().join("big.rs"), "indexed_token_hit");
        let tool = make_indexed_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "indexed_token_hit", "literal": true}))
            .await;
        assert!(result.success);
        assert!(
            result.output.contains("engine: index"),
            "the query is served by the index: {}",
            result.output
        );
        assert!(
            result.output.contains("big.rs:1: fn indexed_token_hit()"),
            "the over-index-cap file is scanned on the index path: {}",
            result.output
        );
    }

    /// A tool backed by a freshly indexed in-memory graph (index path).
    fn make_indexed_tool(dir: &std::path::Path) -> SearchTool {
        let graph = crate::codegraph::CodeGraph::open_in_memory(dir.to_path_buf()).unwrap();
        graph.index(None).unwrap();
        SearchTool::new(Sandbox::new(dir).unwrap(), Some(std::sync::Arc::new(graph)))
    }

    #[test]
    fn schema_advertises_the_literal_escape_hatch() {
        // Backlog f4d5e053 (the 38040f12 incident's tool-description
        // complement): a pattern dense in regex metacharacters or
        // backslashes is exactly the emission class that degrades — the
        // description must advertise `literal: true` as the remedy, the
        // malformed-rejection recovery rule, and an inline example, so the
        // first try succeeds instead of looping (plan 263a9e31: five
        // consecutive failures on one escaped pattern). Mirrors the
        // read_files collapse test (plan 9e0b266a).
        let tool = make_tool(std::path::Path::new("."));
        let schema = tool.schema();
        assert!(
            schema.description.contains("ESCAPE-HATCH"),
            "{}",
            schema.description
        );
        assert!(
            schema.description.contains("prefer literal:true"),
            "{}",
            schema.description
        );
        assert!(
            schema.description.contains("do NOT resend"),
            "the recovery rule must ride the description: {}",
            schema.description
        );
        assert!(
            schema.description.contains("pattern (?< with literal true"),
            "the inline example must show the exact call shape: {}",
            schema.description
        );
        let props = &schema.parameters["properties"];
        assert!(
            props["literal"]["description"]
                .as_str()
                .unwrap()
                .contains("RECOMMENDED"),
            "the literal param must carry the RECOMMENDED wording: {}",
            props["literal"]
        );
        assert!(
            props["pattern"]["description"]
                .as_str()
                .unwrap()
                .contains("Prefer literal:true"),
            "the pattern param must carry the recommendation: {}",
            props["pattern"]
        );
    }

    #[tokio::test]
    async fn searches_file_contents() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\nfn world() {}").unwrap();
        std::fs::write(dir.path().join("b.rs"), "fn goodbye() {}").unwrap();
        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"pattern": "hello|world"})).await;
        assert!(result.success);
        assert!(result.output.contains("a.rs:1"));
        assert!(result.output.contains("a.rs:2"));
        assert!(!result.output.contains("b.rs"));
    }

    #[tokio::test]
    async fn searches_with_glob_filter() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "target").unwrap();
        std::fs::write(dir.path().join("a.txt"), "target").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "target", "glob": "**/*.rs"}))
            .await;
        assert!(result.success);
        assert!(result.output.contains("a.rs"));
        assert!(!result.output.contains("a.txt"));
    }

    #[tokio::test]
    async fn literal_search() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "price: $5.00").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "$5.00", "literal": true}))
            .await;
        assert!(result.success);
        assert!(result.output.contains("a.txt"));
    }

    #[tokio::test]
    async fn no_matches() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"pattern": "nonexistent"})).await;
        assert!(result.success);
        assert!(result.output.contains("no matches"));
    }

    #[tokio::test]
    async fn invalid_regex_falls_back_to_literal() {
        // Regression: a pattern with unbalanced metacharacters used to
        // hard-error the whole call ("invalid regex"). Read tools degrade to
        // literal matching with a visible note instead.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "call [invalid syntax here").unwrap();
        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"pattern": "[invalid"})).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("matched literally"),
            "fallback note present: {}",
            result.output
        );
        assert!(
            result.output.contains("a.rs:1"),
            "literal match found: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn multi_line_pattern_matches_crlf_file() {
        // Regression: a pattern containing \n could never match a per-line
        // scan, and CRLF files broke even whole-content matching. The shared
        // matcher normalizes and matches whole-content for spanning patterns.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn foo() {\r\n    bar();\r\n}\r\n").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "fn foo() {\n    bar();"}))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("a.rs:1"),
            "match reported at its starting line: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn literal_query_uses_index_engine() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "the memory_recall engine\n").unwrap();
        std::fs::write(dir.path().join("b.rs"), "fn other() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "memory_recall", "literal": true}))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("engine: index"),
            "index engine: {}",
            result.output
        );
        assert!(result.output.contains("a.rs:1"));
        assert!(!result.output.contains("b.rs"));
    }

    #[tokio::test]
    async fn fallback_literal_walks_even_with_index() {
        // Review B1 regression: a broken regex degrades to literal matching,
        // but must NOT ride the index — the FTS phrase drops non-token
        // characters (`[invalid` queries token `invalid`), which would match
        // MORE lines than the literal promises. Only the walk engine keeps
        // "matched literally" semantics exact.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "call [invalid syntax here\n").unwrap();
        std::fs::write(dir.path().join("b.rs"), "just the word invalid alone\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let result = tool.execute(json!({"pattern": "[invalid"})).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("matched literally"),
            "fallback note present: {}",
            result.output
        );
        assert!(
            result.output.contains("engine: walk"),
            "fallback must walk for exact literal semantics: {}",
            result.output
        );
        assert!(
            result.output.contains("a.rs:1"),
            "literal match found: {}",
            result.output
        );
        assert!(
            !result.output.contains("b.rs"),
            "a line without the literal must not match: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn index_covers_non_source_files() {
        // Review C1 regression: the content index must cover EVERY searchable
        // file (any extension), not just parseable source — a literal query
        // answered from a partial index silently missed docs/config files
        // and could report a false "no matches".
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "the needle marker\n").unwrap();
        std::fs::write(dir.path().join("b.md"), "# needle\n").unwrap();
        std::fs::write(dir.path().join("c.json"), "{\"needle\": 1}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r_index = tool
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(r_index.success, "{}", r_index.output);
        assert!(
            r_index.output.contains("engine: index"),
            "{}",
            r_index.output
        );
        assert!(
            r_index.output.contains("a.rs:1")
                && r_index.output.contains("b.md:1")
                && r_index.output.contains("c.json:1"),
            "all file types served by the index: {}",
            r_index.output
        );
        // Totals agree with the walk engine over the same tree.
        assert!(
            r_index.output.contains("3 matches in 3 files"),
            "index totals: {}",
            r_index.output
        );
        let walker = make_tool(dir.path());
        let r_walk = walker
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(
            r_walk.output.contains("3 matches in 3 files"),
            "walk totals: {}",
            r_walk.output
        );
    }

    #[tokio::test]
    async fn doc_only_term_found_via_index() {
        // Review C1 regression (the false negative): a term occurring ONLY
        // in a non-source file must still be found via the index engine.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn other() {}\n").unwrap();
        std::fs::write(
            dir.path().join("notes.md"),
            "see docs_only_term for details\n",
        )
        .unwrap();
        let tool = make_indexed_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "docs_only_term", "literal": true}))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("engine: index"),
            "index engine: {}",
            result.output
        );
        assert!(
            result.output.contains("notes.md:1"),
            "doc-only term found (was a false 'no matches'): {}",
            result.output
        );
    }

    #[tokio::test]
    async fn punctuation_only_literal_walks_even_with_index() {
        // Review C2 regression: a punctuation-only literal tokenizes to zero
        // FTS tokens — the index used to answer "no matches found (engine:
        // index)" while the walk finds plenty. Such literals must walk.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "let x = a -> b;\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "->", "literal": true}))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("engine: walk"),
            "zero-token literal must walk: {}",
            result.output
        );
        assert!(
            result.output.contains("a.rs:1"),
            "walk finds the punctuation match: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn glob_starved_index_falls_back_to_walk() {
        // Review C3 regression: when every FETCHED FTS hit fails the glob,
        // glob matches may exist beyond the fetch cap — the tool must walk
        // instead of asserting "no matches (engine: index)".
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn needle() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "needle", "literal": true, "glob": "**/*.zzz"}))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("engine: walk"),
            "a starved index page must defer to the walk: {}",
            result.output
        );
        assert!(result.output.contains("no matches"), "{}", result.output);
    }

    #[tokio::test]
    async fn empty_index_falls_back_to_walk() {
        // Graph present but never indexed → zero content rows → walk.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn helper() {}\n").unwrap();
        let graph = crate::codegraph::CodeGraph::open_in_memory(dir.path().to_path_buf()).unwrap();
        // Deliberately no index() call — cg_content_meta stays empty.
        let tool = SearchTool::new(
            Sandbox::new(dir.path()).unwrap(),
            Some(std::sync::Arc::new(graph)),
        );
        let result = tool
            .execute(json!({"pattern": "helper", "literal": true}))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("engine: walk"),
            "walk engine: {}",
            result.output
        );
        assert!(result.output.contains("a.rs:1"));
    }

    #[tokio::test]
    async fn index_empty_fetch_falls_through_to_walk_for_new_files() {
        // Backlog (2026-12-29 session, plan 72329f2c): a literal search for
        // 'bf0f71c' with glob .coding/reviews/*.md returned "no matches found
        // (engine: index; 1826 files indexed)" although the file containing
        // it had been written minutes earlier — the watcher's reindex lags
        // new files, and try_index treated the EMPTY fetch as authoritative
        // ("the index covers every searchable file"). An empty fetch can
        // never prove absence: it must fall through to the walk (the
        // authoritative engine) so a newly written .coding/ file is found.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn helper() {}\n").unwrap();
        // Index FIRST (the index is populated and looks fresh)…
        let tool = make_indexed_tool(dir.path());
        // …THEN write the new file the index has never seen.
        std::fs::create_dir_all(dir.path().join(".coding/reviews")).unwrap();
        std::fs::write(
            dir.path().join(".coding/reviews/2026-12-23-security-review.md"),
            "## Verdict: PASS\n\nbf0f71c marker\n",
        )
        .unwrap();
        let result = tool
            .execute(json!({
                "pattern": "bf0f71c",
                "literal": true,
                "glob": ".coding/reviews/*.md"
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("2026-12-23-security-review.md"),
            "the newly written file must be found (empty index fetch → walk): {}",
            result.output
        );
    }

    #[tokio::test]
    async fn index_path_respects_glob_filter() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn helper() {}\n").unwrap();
        std::fs::write(dir.path().join("a.ts"), "export const helper = 1;\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "helper", "literal": true, "glob": "**/*.rs"}))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(result.output.contains("engine: index"));
        assert!(result.output.contains("a.rs:1"));
        assert!(!result.output.contains("a.ts"));
    }

    #[tokio::test]
    async fn regex_query_walks_even_with_index() {
        // Regex patterns can't be served by FTS — the engine must stay walk.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn helper() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let result = tool.execute(json!({"pattern": "hel+per"})).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("engine: walk"),
            "regex walks: {}",
            result.output
        );
        assert!(result.output.contains("a.rs:1"));
    }

    #[test]
    fn split_alternation_literals_exactness() {
        use super::split_alternation_literals as split;
        // Escape-only branches un-escape to the exact literal per branch.
        assert_eq!(
            split("memory\\.db|codegraph\\.db"),
            Some(vec!["memory.db".to_string(), "codegraph.db".to_string()])
        );
        // An escaped pipe is a literal inside a branch — not a split point.
        assert_eq!(
            split("x\\|y|z"),
            Some(vec!["x|y".to_string(), "z".to_string()])
        );
        assert_eq!(split("a\\|b"), None, "no top-level split");
        // Disqualified shapes keep the walk authoritative.
        assert_eq!(split("a.b|c"), None, "unescaped dot");
        assert_eq!(split("a\\d|c"), None, "class shorthand");
        assert_eq!(split("(a|b)"), None, "group parens stay regex");
        assert_eq!(split("^a$|^b$"), None, "anchors");
        assert_eq!(split("a|"), None, "empty branch");
        assert_eq!(split("a||b"), None, "empty middle branch");
        assert_eq!(split("a"), None, "single pattern, nothing to split");
        assert_eq!(
            split("a|b|c|d|e|f|g|h|i"),
            None,
            "over the branch cap"
        );
    }

    #[tokio::test]
    async fn alternation_of_literal_branches_uses_index_engine() {
        // Backlog c439dda0: a regex alternation whose every branch is an
        // escape-only literal (`memory\.db`, `codegraph\.db`) carries exact
        // literal semantics — the FTS index must serve it per branch,
        // merged, instead of demoting the whole query to the walk (the
        // 2027-01-14 session pain: `memory\.db|codegraph\.db` walked the
        // entire tree).
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/store.rs"), "open memory.db\n").unwrap();
        std::fs::write(dir.path().join("src/graph.rs"), "read codegraph.db\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let result = tool
            .execute(json!({
                "pattern": "memory\\.db|codegraph\\.db",
                "glob": "src/**"
            }))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("engine: index"),
            "an alternation of literal branches must be index-served: {}",
            result.output
        );
        assert!(result.output.contains("store.rs:1"), "{}", result.output);
        assert!(result.output.contains("graph.rs:1"), "{}", result.output);
    }

    #[tokio::test]
    async fn index_matches_walk_on_large_tree() {
        // Synthetic large tree (the feature's target environment): the index
        // engine must report the same totals as the walk engine.
        let dir = tempdir().unwrap();
        for i in 0..2000 {
            let content = if i % 50 == 0 {
                "the needle_fn marker\n"
            } else {
                "fn other() {}\n"
            };
            std::fs::write(dir.path().join(format!("f{i}.rs")), content).unwrap();
        }
        let indexed = make_indexed_tool(dir.path());
        let r_index = indexed
            .execute(json!({"pattern": "needle_fn", "literal": true}))
            .await;
        assert!(r_index.success, "{}", r_index.output);
        assert!(
            r_index.output.contains("engine: index"),
            "{}",
            r_index.output
        );
        assert!(
            r_index.output.contains("40 matches in 40 files"),
            "index totals: {}",
            r_index.output
        );
        let walker = make_tool(dir.path());
        let r_walk = walker
            .execute(json!({"pattern": "needle_fn", "literal": true}))
            .await;
        assert!(r_walk.success, "{}", r_walk.output);
        assert!(r_walk.output.contains("engine: walk"), "{}", r_walk.output);
        assert!(
            r_walk.output.contains("40 matches in 40 files"),
            "walk totals: {}",
            r_walk.output
        );
    }

    #[tokio::test]
    async fn skips_ignored_dirs() {
        // Build output + deps must be skipped, even if they contain matches.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("src.rs"), "fn findme() {}").unwrap();
        // target/ — Rust build output.
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("target/built.rs"), "fn findme() {}").unwrap();
        // node_modules/ — JS deps.
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/index.js"), "findme").unwrap();
        // .git/ — VCS.
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".git/config"), "findme").unwrap();
        // .claude/ — Claude Code's own bookkeeping (plans, settings), not
        // project source. Must be skipped like the other ignored dirs.
        std::fs::create_dir_all(dir.path().join(".claude/plans")).unwrap();
        std::fs::write(dir.path().join(".claude/plans/old.md"), "findme").unwrap();
        // .worktrees/ — app-managed run-all worktrees (agent.md): linked
        // worktrees under the main tree, each a duplicate copy of the
        // project. Indexing them duplicates rows, and a worktree's own
        // .coding/ DB writes must not churn the main index pass.
        std::fs::create_dir_all(dir.path().join(".worktrees/runall-abcd12/src")).unwrap();
        std::fs::write(
            dir.path().join(".worktrees/runall-abcd12/src/dup.rs"),
            "fn findme() {}",
        )
        .unwrap();

        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"pattern": "findme"})).await;
        assert!(result.success);
        // The source file matches.
        assert!(result.output.contains("src.rs"));
        // Build output + deps + VCS + .claude do NOT appear in results.
        assert!(!result.output.contains("target/built.rs"));
        assert!(!result.output.contains("node_modules"));
        assert!(!result.output.contains(".git"));
        assert!(!result.output.contains(".claude"));
        assert!(!result.output.contains(".worktrees"));
        // The summary reports skipped files.
        assert!(result.output.contains("skipped"));
    }

    /// Guard (NOT a regression pin — green before and after the
    /// `.worktrees` fix): the ignore rules are ROOT-RELATIVE, so a project
    /// root that IS itself a worktree path (a run-all item agent runs in
    /// `.worktrees/runall-<id>`) stays fully searchable. If the predicate
    /// were ever applied to absolute paths, the fix that stops the MAIN
    /// tree indexing worktree duplicates would blind every worktree
    /// instance's own search.
    #[tokio::test]
    async fn worktree_root_stays_searchable() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".worktrees/runall-abcd12");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/own.rs"), "fn findme() {}").unwrap();

        let tool = make_tool(&root);
        let result = tool.execute(json!({"pattern": "findme"})).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("src/own.rs"),
            "a worktree instance's own root must stay searchable: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn skips_app_data_stores() {
        // Regression: the app's own SQLite stores under .coding/ (codegraph +
        // memory DBs and sidecars) must never be searched — their contents are
        // meaningless as results, and a DB whose bytes happen to be valid
        // UTF-8 would otherwise match (read_to_string only fails on invalid
        // UTF-8). Excluded deterministically so walk and index agree.
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".coding")).unwrap();
        std::fs::write(dir.path().join(".coding/codegraph.db"), "findme").unwrap();
        std::fs::write(dir.path().join(".coding/memory.db-wal"), "findme").unwrap();
        // A normal searchable file still matches — the guard is not a blanket
        // .coding/ exclusion.
        std::fs::write(dir.path().join("src.rs"), "findme").unwrap();
        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"pattern": "findme"})).await;
        assert!(result.success, "{}", result.output);
        assert!(result.output.contains("src.rs"), "{}", result.output);
        assert!(
            !result.output.contains("codegraph.db") && !result.output.contains("memory.db"),
            "app data stores must never appear in results: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn coding_logs_and_tmp_are_never_searched() {
        // Backlog c439dda0: `.coding/logs` (session JSONL event streams) and
        // `.coding/tmp` (gitignored red-check scratch) are noise, not
        // searchable artifacts — unlike the other `.coding/` members
        // (knowledge, plans, reviews), which stay searchable. The prune is
        // path-scoped, so a project's own `logs/` dir still searches.
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".coding/logs")).unwrap();
        std::fs::write(
            dir.path().join(".coding/logs/events.jsonl"),
            "uniqueneedle42",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".coding/tmp/redcheck")).unwrap();
        std::fs::write(
            dir.path().join(".coding/tmp/redcheck/copy.rs"),
            "uniqueneedle42",
        )
        .unwrap();
        // Plain `logs/` — not the ignored path; must stay searchable.
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        std::fs::write(dir.path().join("logs/app.rs"), "uniqueneedle42").unwrap();
        // `.coding/knowledge` — the prune is path-scoped, not a blanket
        // `.coding/` exclusion; must stay searchable.
        std::fs::create_dir_all(dir.path().join(".coding/knowledge")).unwrap();
        std::fs::write(
            dir.path().join(".coding/knowledge/fact.md"),
            "uniqueneedle42",
        )
        .unwrap();

        let files = walk_searchable(dir.path(), None, SEARCH_WALK_MAX_FILE_BYTES)
            .unwrap()
            .files;
        // Normalize separators: PathBuf strings are backslash-joined on
        // Windows, and the asserts below compare forward-slash fragments
        // (same normalization as the walk.rs tests).
        let names: Vec<String> = files
            .iter()
            .map(|p| {
                p.strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert!(
            names
                .iter()
                .all(|p| !p.contains(".coding/logs") && !p.contains(".coding/tmp")),
            "walk_searchable must exclude .coding/logs and .coding/tmp: {names:?}"
        );
        assert!(
            names.iter().any(|p| p.contains("logs/app.rs")),
            "a plain logs/ dir is not the ignored path: {names:?}"
        );
        assert!(
            names.iter().any(|p| p.contains(".coding/knowledge")),
            "the .coding prune must stay path-scoped: {names:?}"
        );

        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"pattern": "uniqueneedle42"})).await;
        assert!(result.success, "{}", result.output);
        assert!(result.output.contains("logs/app.rs"), "{}", result.output);
        assert!(
            !result.output.contains("events.jsonl") && !result.output.contains("redcheck"),
            ".coding/logs and .coding/tmp must never appear in results: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn caps_results_at_max_matches() {
        // A broad search producing more than MAX_MATCHES (100) matches should
        // be capped at MAX_MATCHES results, with an early-stop note appended.
        // With early-exit we stop reading/scanning further content once the
        // cap is reached, so the reported total may be close to (but not
        // necessarily exactly) the true count; the note is generic "and more".
        let dir = tempdir().unwrap();
        // 150 lines, each matching "findme".
        let content: String = (0..150)
            .map(|_| "findme".to_string())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.path().join("big.rs"), content).unwrap();
        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"pattern": "findme"})).await;
        assert!(result.success);
        // We collected at most MAX_MATCHES result lines.
        let match_lines: usize = result
            .output
            .lines()
            .filter(|l| l.contains("big.rs:"))
            .count();
        assert_eq!(match_lines, MAX_MATCHES);
        // The cap note is present (generic "and more" because of early stop).
        assert!(
            result.output.contains("more matches"),
            "expected cap note, got: {}",
            &result.output[..result.output.len().min(200)]
        );
        assert!(result.output.contains("narrow your pattern"));
        // Summary still mentions matches and files searched.
        assert!(result.output.contains("matches in "));
        assert!(result.output.contains("searched "));
    }

    #[tokio::test]
    async fn under_cap_not_truncated() {
        // Fewer than MAX_MATCHES — no cap note.
        let dir = tempdir().unwrap();
        let content: String = (0..10)
            .map(|_| "findme".to_string())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.path().join("small.rs"), content).unwrap();
        let tool = make_tool(dir.path());
        let result = tool.execute(json!({"pattern": "findme"})).await;
        assert!(result.success);
        assert!(!result.output.contains("more matches"));
    }

    // --- A1: glob sandbox-escape guards -------------------------------------

    #[tokio::test]
    async fn glob_parent_traversal_rejected() {
        // A `..` glob must be rejected outright — never read files outside root.
        let dir = tempdir().unwrap();
        // Plant a secret file in the tempdir's PARENT so a naive glob would
        // match it if the traversal weren't blocked.
        let outside = dir.path().parent().unwrap().join("escape_a1_search.txt");
        std::fs::write(&outside, "secret-a1").unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "secret-a1", "glob": "../**/*.txt"}))
            .await;
        // The glob is rejected before any read — a clear tool error.
        assert!(!result.success);
        assert!(
            result.output.contains("parent-directory")
                || result.output.contains("relative to the project root"),
            "expected glob-rejection error, got: {}",
            result.output
        );
        assert!(!result.output.contains("secret-a1"));
        // Clean up the planted file.
        let _ = std::fs::remove_file(&outside);
    }

    #[tokio::test]
    async fn glob_absolute_path_rejected() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "x", "glob": "/etc/**/*.txt"}))
            .await;
        assert!(!result.success);
        assert!(result.output.contains("relative to the project root"));
    }

    #[tokio::test]
    async fn glob_drive_prefix_rejected() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "x", "glob": "C:/Windows/**/*.ini"}))
            .await;
        assert!(!result.success);
        assert!(result.output.contains("relative to the project root"));
    }

    #[tokio::test]
    async fn glob_unc_path_rejected() {
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "x", "glob": "\\\\server\\share\\**"}))
            .await;
        assert!(!result.success);
        assert!(result.output.contains("relative to the project root"));
    }

    #[tokio::test]
    async fn glob_backslash_parent_traversal_rejected() {
        // Windows-style backslash traversal must also be caught.
        let dir = tempdir().unwrap();
        let tool = make_tool(dir.path());
        let result = tool
            .execute(json!({"pattern": "x", "glob": "..\\**\\*.txt"}))
            .await;
        assert!(!result.success);
        assert!(
            result.output.contains("parent-directory")
                || result.output.contains("relative to the project root"),
            "expected glob-rejection error, got: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn bare_identifier_symbol_searches_earn_the_graph_nudge() {
        // Backlog b804012f + c439dda0: grepping a symbol name DELEGATES —
        // the graph answer (definition + callers) rides inline ABOVE the
        // plain file matches in the same response; the immediate repeat is
        // the escape hatch: plain search results alone, with the advisory
        // nudge riding above them (byte-pinned sentence).
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\nfn world() {}").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool.execute(json!({"pattern": "hello"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("AUTO-DELEGATED to the code graph — 'hello' is an indexed symbol"),
            "the delegated block rides inline: {}",
            r.output
        );
        assert!(r.output.contains("def: a.rs::hello::1"), "{}", r.output);
        assert!(
            r.output.contains("graph_context(id=\"a.rs::hello::1\")"),
            "the symbol id is embedded: {}",
            r.output
        );
        assert!(
            r.output.contains("re-issue this exact search"),
            "the escape line is present: {}",
            r.output
        );
        assert!(
            r.output.contains("engine:"),
            "the plain file search runs in the same response: {}",
            r.output
        );
        assert!(
            r.output.contains("a.rs:1"),
            "the file matches ride below the block: {}",
            r.output
        );

        // The immediate repeat escapes: plain search results, and the
        // advisory nudge rides above them.
        let r = tool.execute(json!({"pattern": "hello"})).await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.starts_with("note:"), "prepended: {}", r.output);
        assert!(
            r.output.contains("'hello' is an indexed symbol"),
            "{}",
            r.output
        );
        // Byte-pin (2026-09-15 steering spec, review F2 of
        // 2026-12-06-symbol-intent-nudge-review): the FULL bare-identifier
        // sentence is exact, not just its substrings — a future rewording
        // of the tail must fail here rather than silently drift.
        assert!(
            r.output.contains(
                "'hello' is an indexed symbol — graph_context(id=\"a.rs::hello::1\") \
                 gives its definition + callers in one call; use graph_search/graph_context \
                 for symbol lookups — use search only for text"
            ),
            "the byte-pinned bare sentence must match exactly: {}",
            r.output
        );
        assert!(
            r.output.contains("a.rs:1"),
            "result rows are untouched: {}",
            r.output
        );

        // Literal mode delegates too (the escape key includes the literal
        // flag, so this is a fresh delegation, not an escape).
        let r = tool
            .execute(json!({"pattern": "hello", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("AUTO-DELEGATED to the code graph"),
            "{}",
            r.output
        );

        // A glob narrows the search: the block PREPENDS above the (empty)
        // results instead of replacing them — "no content matches, but the
        // graph knows this symbol" is the most valuable case.
        let r = tool
            .execute(json!({"pattern": "hello", "glob": "**/*.ts"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("no matches found"), "{}", r.output);
        assert!(
            r.output.contains("AUTO-DELEGATED to the code graph"),
            "{}",
            r.output
        );
    }

    #[tokio::test]
    async fn delegated_symbol_answer_carries_the_file_matches() {
        // Backlog c439dda0: the delegated block and the plain file matches
        // ride in ONE response — the walk is never skipped, so no identical
        // re-issue is needed. The escape hatch stays: the repeat drops the
        // block and returns the plain search alone.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn helper() {}\nlet helper = 2;\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool.execute(json!({"pattern": "helper"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("AUTO-DELEGATED to the code graph"),
            "the delegated block still rides inline: {}",
            r.output
        );
        assert!(
            r.output.contains("engine:"),
            "the plain file search must run in the same response: {}",
            r.output
        );
        assert!(
            r.output.contains("a.rs:1") && r.output.contains("a.rs:2"),
            "the file matches must be present alongside the graph answer: {}",
            r.output
        );
        // The escape hatch still works: a repeat is the plain search, with
        // the advisory nudge but WITHOUT a second delegated block.
        let r = tool.execute(json!({"pattern": "helper"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            !r.output.contains("AUTO-DELEGATED"),
            "the repeat escapes the block: {}",
            r.output
        );
        assert!(r.output.contains("a.rs:1"), "{}", r.output);
    }

    #[tokio::test]
    async fn non_identifier_patterns_never_nudge() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\nfn world() {}").unwrap();
        let tool = make_indexed_tool(dir.path());
        // Spaced, metachar'd, and unknown-identifier patterns: no note —
        // those are text searches, not symbol lookups. ("fn hello" used to
        // sit here as a negative; the definition-prefix widening
        // deliberately made it nudge — see
        // definition_prefixed_identifier_searches_earn_the_graph_nudge.)
        for pattern in ["hello\\(", "definitely_not_a_symbol", "fn hello world"] {
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            assert!(
                !r.output.contains("is an indexed symbol"),
                "pattern {pattern:?} must not nudge: {}",
                r.output
            );
        }
        // No graph (codegraph opted out / absent) → no nudge, even though
        // `hello` IS a symbol in this fixture.
        let tool = make_tool(dir.path());
        let r = tool.execute(json!({"pattern": "hello"})).await;
        assert!(r.success, "{}", r.output);
        assert!(!r.output.contains("is an indexed symbol"), "{}", r.output);
    }

    #[tokio::test]
    async fn symbol_intent_patterns_earn_the_graph_nudge() {
        // Backlog 8b8f40d2 shapes — call-site hunting (`hello(`), `::`-paths,
        // and callers/who-calls phrasing — are symbol LOOKUPS even though
        // the pattern isn't a bare identifier. Backlog b804012f: the first
        // call DELEGATES (the graph answers inline); the escape repeat earns
        // the advisory nudge with the variant sentence ("the symbol 'X'
        // (from pattern '…')").
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\nfn world() {}").unwrap();
        let tool = make_indexed_tool(dir.path());
        for pattern in [
            "hello(",                 // call-site hunt
            "who calls hello",        // phrasing
            "callers of hello",       // phrasing
            "who uses hello",         // phrasing
            "where is hello defined", // phrasing + qualifier
            "a.rs::hello",            // ::-path (last segment hits)
        ] {
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            assert!(
                r.output.contains("AUTO-DELEGATED to the code graph"),
                "pattern {pattern:?} must delegate: {}",
                r.output
            );
            assert!(
                r.output.contains("def: a.rs::hello::1"),
                "the symbol id is embedded for {pattern:?}: {}",
                r.output
            );
            // The escape repeat: plain search + the advisory nudge, via the
            // variant sentence that preserves the intent shape.
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            let expected =
                format!("the symbol 'hello' (from pattern '{pattern}') is an indexed symbol");
            assert!(
                r.output.contains(&expected),
                "pattern {pattern:?} must nudge via the variant sentence: {}",
                r.output
            );
        }
    }

    #[tokio::test]
    async fn non_symbol_intent_patterns_stay_silent() {
        // Precision guards: a phrasing whose target is not a bare
        // identifier, an unindexed identifier, or prose stays a plain text
        // search — no nudge.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}").unwrap();
        let tool = make_indexed_tool(dir.path());
        for pattern in [
            "who calls the shots",    // prose target — not an identifier
            "callers of hello world", // spaced target
            "not_a_symbol(",          // bare but unindexed
            "where is it defined",    // bare but unindexed
        ] {
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            assert!(
                !r.output.contains("is an indexed symbol"),
                "pattern {pattern:?} must not nudge: {}",
                r.output
            );
        }
    }

    // --- literal-engine TIP (regex-mode walks the index could serve) ------

    #[tokio::test]
    async fn metachar_free_regex_walk_earns_the_literal_tip() {
        // A spaced text phrase: metachar-free and tokenizable, but NOT a
        // bare identifier, so the symbol nudge cannot fire — the TIP rides
        // line 1 while the walk engine (regex mode) stays authoritative.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "some phrase here\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool.execute(json!({"pattern": "some phrase"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output
                .starts_with("note: TIP: pattern has no regex metacharacters"),
            "TIP on line 1: {}",
            r.output
        );
        assert!(
            r.output
                .contains("literal:true would use the content-index engine"),
            "TIP names the switch: {}",
            r.output
        );
        assert!(
            r.output.contains("engine: walk"),
            "regex mode still walks: {}",
            r.output
        );
        assert!(
            r.output.contains("a.txt:1"),
            "result rows untouched: {}",
            r.output
        );
    }

    #[tokio::test]
    async fn regex_metachars_literal_mode_or_dead_index_never_earn_the_tip() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.txt"),
            "foo bar\nfoo|bar\nsearched\na.b\n-> x\n",
        )
        .unwrap();
        let tool = make_indexed_tool(dir.path());

        // Metachar-bearing patterns: regex semantics ≠ literal semantics —
        // pointing them at the index would silently change matches (D1);
        // no TIP.
        for pattern in ["foo|bar", "search(ed)?", "a.b"] {
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            assert!(
                !r.output
                    .contains("TIP: pattern has no regex metacharacters"),
                "pattern {pattern:?} must not earn the TIP: {}",
                r.output
            );
        }
        // Punctuation-only pattern: zero FTS tokens — the index cannot
        // serve it, so literal:true would still walk. No TIP.
        let r = tool.execute(json!({"pattern": "->"})).await;
        assert!(r.success, "{}", r.output);
        assert!(!r.output.contains("TIP: pattern"), "{}", r.output);
        // literal:true is already index-routed — the TIP would be noise.
        let r = tool
            .execute(json!({"pattern": "foo bar", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(!r.output.contains("TIP: pattern"), "{}", r.output);
        // No graph → no index to point at.
        let walker = make_tool(dir.path());
        let r = walker.execute(json!({"pattern": "foo bar"})).await;
        assert!(r.success, "{}", r.output);
        assert!(!r.output.contains("TIP: pattern"), "{}", r.output);
        // Graph present but never indexed → nothing to switch to.
        let graph = crate::codegraph::CodeGraph::open_in_memory(dir.path().to_path_buf()).unwrap();
        let unindexed = SearchTool::new(
            Sandbox::new(dir.path()).unwrap(),
            Some(std::sync::Arc::new(graph)),
        );
        let r = unindexed.execute(json!({"pattern": "foo bar"})).await;
        assert!(r.success, "{}", r.output);
        assert!(!r.output.contains("TIP: pattern"), "{}", r.output);
    }

    #[tokio::test]
    async fn symbol_nudge_suppresses_the_literal_tip() {
        // A bare identifier naming an indexed symbol is eligible for BOTH
        // notes; symbol steering wins — the nudge fires, the TIP is absent
        // (one note, not two).
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool.execute(json!({"pattern": "hello"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("'hello' is an indexed symbol"),
            "nudge present: {}",
            r.output
        );
        assert!(
            !r.output
                .contains("TIP: pattern has no regex metacharacters"),
            "TIP suppressed under the nudge: {}",
            r.output
        );
    }

    // --- definition-prefixed symbol nudge (fn X, pub struct X, …) --------

    #[tokio::test]
    async fn definition_prefixed_identifier_searches_earn_the_graph_nudge() {
        // Backlog b804012f: definition-prefixed hunts delegate on first use
        // (the graph answers inline); the escape repeat earns the advisory
        // nudge with the variant sentence.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn search_content() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        for pattern in [
            "fn search_content",
            "pub fn search_content",
            "pub(crate) fn search_content",
            "async fn search_content",
        ] {
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            assert!(
                r.output.contains(
                    "AUTO-DELEGATED to the code graph — 'search_content' is an indexed symbol"
                ),
                "pattern {pattern:?} delegates: {}",
                r.output
            );
            assert!(
                r.output.contains("def: a.rs::search_content::1"),
                "symbol id embedded for {pattern:?}: {}",
                r.output
            );
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            assert!(
                r.output
                    .contains("the symbol 'search_content' (from pattern"),
                "pattern {pattern:?} nudges on the escape repeat: {}",
                r.output
            );
        }
        // struct/enum forms too (fresh fixture: struct Bar, enum E).
        std::fs::write(dir.path().join("b.rs"), "struct Bar;\nenum E { A }\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        for pattern in ["struct Bar", "enum E"] {
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            assert!(
                r.output.contains("AUTO-DELEGATED to the code graph"),
                "{pattern:?} delegates: {}",
                r.output
            );
        }
    }

    #[tokio::test]
    async fn non_symbol_prefixed_patterns_never_nudge() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        for pattern in [
            "fn hello world",       // two words after the keyword
            "fn hello()",           // trailing parens — a call site, not a name
            "impl Hello for World", // impl … for … spans two names
            "function",             // bare keyword, no name
            "fn zzz",               // definition-shaped but NOT an indexed symbol
        ] {
            let r = tool.execute(json!({"pattern": pattern})).await;
            assert!(r.success, "{}", r.output);
            assert!(
                !r.output.contains("is an indexed symbol"),
                "pattern {pattern:?} must not nudge: {}",
                r.output
            );
        }
    }

    #[tokio::test]
    async fn widened_nudge_still_suppresses_the_literal_tip() {
        // 'fn hello' is metachar-free (literal-eligible) AND names an
        // indexed symbol — the delegated answer subsumes the TIP on first
        // use, and the escape repeat's advisory nudge suppresses it too.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool.execute(json!({"pattern": "fn hello"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("AUTO-DELEGATED to the code graph"),
            "{}",
            r.output
        );
        assert!(
            !r.output
                .contains("TIP: pattern has no regex metacharacters"),
            "TIP suppressed under the delegated answer: {}",
            r.output
        );
        let r = tool.execute(json!({"pattern": "fn hello"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output
                .contains("the symbol 'hello' (from pattern 'fn hello') is an indexed symbol"),
            "{}",
            r.output
        );
        assert!(
            !r.output
                .contains("TIP: pattern has no regex metacharacters"),
            "TIP suppressed under the widened nudge: {}",
            r.output
        );
    }

    // --- pruned walk (ignored dirs are never enumerated) ------------------

    #[tokio::test]
    async fn pruned_walk_matches_the_index_engine_and_never_searches_ignored_dirs() {
        // Equivalence pin: over a tree WITH ignored dirs (node_modules,
        // target, dist, .worktrees), the pruned walk engine reports the
        // same totals as
        // the index engine (whose coverage walker prunes the same dirs),
        // and a needle planted inside an ignored dir never matches.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("src.rs"), "the findme marker\n").unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/x.js"), "findme").unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("target/built.rs"), "findme").unwrap();
        std::fs::create_dir_all(dir.path().join("dist")).unwrap();
        std::fs::write(dir.path().join("dist/out.js"), "findme").unwrap();
        std::fs::create_dir_all(dir.path().join(".worktrees/runall-abcd12/src")).unwrap();
        std::fs::write(
            dir.path().join(".worktrees/runall-abcd12/src/dup.js"),
            "findme",
        )
        .unwrap();

        let walker = make_tool(dir.path());
        let r_walk = walker
            .execute(json!({"pattern": "findme", "literal": true}))
            .await;
        assert!(r_walk.success, "{}", r_walk.output);
        assert!(
            r_walk.output.contains("1 matches in 1 files"),
            "ignored-dir needles must not match: {}",
            r_walk.output
        );
        assert!(
            r_walk.output.contains("skipped 4 ignored dirs"),
            "pruned dirs are counted: {}",
            r_walk.output
        );
        assert!(r_walk.output.contains("src.rs:1"), "{}", r_walk.output);
        assert!(
            !r_walk.output.contains("node_modules") && !r_walk.output.contains("built.rs"),
            "{}",
            r_walk.output
        );

        let indexed = make_indexed_tool(dir.path());
        let r_index = indexed
            .execute(json!({"pattern": "findme", "literal": true}))
            .await;
        assert!(r_index.success, "{}", r_index.output);
        assert!(
            r_index.output.contains("1 matches in 1 files"),
            "index totals agree with the pruned walk: {}",
            r_index.output
        );
    }

    /// F7: a bare `**` tail is a SUPPORTED shape (glob 0.3.4 matches it) —
    /// guards the corrected knowledge-file claim (the old "bare ** tails
    /// match 0 files" note did not reproduce; probe evidence 2026-09-17).
    #[test]
    fn walk_searchable_honors_bare_recursive_tails() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("frontend/src/sub")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        std::fs::write(dir.path().join("frontend/src/a.ts"), "x\n").unwrap();
        std::fs::write(dir.path().join("frontend/src/sub/b.tsx"), "x\n").unwrap();
        std::fs::write(dir.path().join("other/c.rs"), "x\n").unwrap();
        let files = walk_searchable(
            dir.path(),
            Some("frontend/src/**"),
            SEARCH_WALK_MAX_FILE_BYTES,
        )
        .unwrap()
        .files;
        let mut rels: Vec<String> = files
            .iter()
            .map(|p| {
                p.strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        rels.sort();
        assert_eq!(
            rels,
            vec!["frontend/src/a.ts", "frontend/src/sub/b.tsx"],
            "bare ** tail matches the subtree"
        );
    }

    /// F7: brace alternation must expand into alternatives — the glob crate
    /// has none, so `{ts,tsx}` would otherwise match only literal braces
    /// (i.e. nothing) and the tool would silently answer "searched 0 files".
    #[test]
    fn walk_searchable_expands_brace_alternation() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("frontend/src/sub")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        std::fs::write(dir.path().join("frontend/src/a.ts"), "x\n").unwrap();
        std::fs::write(dir.path().join("frontend/src/sub/b.tsx"), "x\n").unwrap();
        std::fs::write(dir.path().join("frontend/src/c.css"), "x\n").unwrap();
        std::fs::write(dir.path().join("other/d.rs"), "x\n").unwrap();
        let files = walk_searchable(
            dir.path(),
            Some("**/*.{ts,tsx}"),
            SEARCH_WALK_MAX_FILE_BYTES,
        )
        .unwrap()
        .files;
        let mut rels: Vec<String> = files
            .iter()
            .map(|p| {
                p.strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        rels.sort();
        assert_eq!(
            rels,
            vec!["frontend/src/a.ts", "frontend/src/sub/b.tsx"],
            "brace alternation spans both extensions"
        );
        // Dir-scoped braces pick exactly the listed extensions.
        let files = walk_searchable(
            dir.path(),
            Some("frontend/src/*.{ts,css}"),
            SEARCH_WALK_MAX_FILE_BYTES,
        )
        .unwrap()
        .files;
        assert_eq!(files.len(), 2, "ts + css, not the nested tsx");
    }

    /// Backlog-41f39672 verification round: the DIR-SCOPED RECURSIVE brace
    /// shape (`frontend/src/**/*.{ts,tsx}`) — the F7 tests covered
    /// root-level braces and single-star dir scopes, but this shape walked
    /// 0 files live (2026-09-17, the real tree). Must match direct
    /// children AND nested files across both extensions.
    #[test]
    fn walk_searchable_dir_scoped_recursive_braces() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("frontend/src/hooks")).unwrap();
        std::fs::create_dir_all(dir.path().join("frontend/src/deep")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        std::fs::write(dir.path().join("frontend/src/a.ts"), "x\n").unwrap();
        std::fs::write(dir.path().join("frontend/src/hooks/b.tsx"), "x\n").unwrap();
        std::fs::write(dir.path().join("frontend/src/deep/c.ts"), "x\n").unwrap();
        std::fs::write(dir.path().join("other/d.txt"), "x\n").unwrap();
        let files = walk_searchable(
            dir.path(),
            Some("frontend/src/**/*.{ts,tsx}"),
            SEARCH_WALK_MAX_FILE_BYTES,
        )
        .unwrap()
        .files;
        let mut rels: Vec<String> = files
            .iter()
            .map(|p| {
                p.strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        rels.sort();
        assert_eq!(
            rels,
            vec![
                "frontend/src/a.ts",
                "frontend/src/deep/c.ts",
                "frontend/src/hooks/b.tsx"
            ],
            "dir-scoped recursive braces match direct children and nested files"
        );
    }

    #[tokio::test]
    async fn known_backlog_id_earns_the_memory_note() {
        // F9: a uuid-shaped pattern that a row knows earns the fired-only
        // known-memory-hit note; other patterns never carry it.
        let dir = tempdir().unwrap();
        let store: std::sync::Arc<dyn crate::memory::MemoryStoreTrait> = {
            let embedder: std::sync::Arc<dyn crate::memory::Embedder> =
                std::sync::Arc::new(crate::memory::embedder::HashEmbedder::new());
            std::sync::Arc::new(crate::memory::MemoryStore::open_in_memory(embedder).unwrap())
        };
        store
            .write(crate::memory::Memory::new(
                crate::memory::MemoryTier::Semantic,
                "PLAN: backlog 70f5b248-0b3b-4e90-88c1-b840c5323a83 — findings round",
                "queued work",
                1,
            ))
            .await
            .unwrap();
        let tool = SearchTool::new(Sandbox::new(dir.path()).unwrap(), None)
            .with_memory(std::sync::Arc::clone(&store));
        let r = tool
            .execute(json!({
                "pattern": "70f5b248-0b3b-4e90-88c1-b840c5323a83",
                "literal": true
            }))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("known memory hit:"), "{}", r.output);
        assert!(
            r.output.contains("memory_search it for detail"),
            "{}",
            r.output
        );

        // Non-uuid patterns (short hex sha, prose) never carry the note —
        // the store is not even consulted.
        for pattern in ["abc1234", "hello world"] {
            let r = tool
                .execute(json!({ "pattern": pattern, "literal": true }))
                .await;
            assert!(r.success, "{}", r.output);
            assert!(!r.output.contains("known memory hit"), "{}", r.output);
        }
    }

    #[tokio::test]
    async fn memory_delegation_fires_on_knowledge_glob_or_typed_prefix() {
        // Backlog b804012f: a query targeting the memory store (knowledge/
        // reviews glob or typed prefix) gets the recall answer inline; a
        // plain pattern never delegates and never touches the store.
        let store: std::sync::Arc<dyn crate::memory::MemoryStoreTrait> = {
            let embedder: std::sync::Arc<dyn crate::memory::Embedder> =
                std::sync::Arc::new(crate::memory::embedder::HashEmbedder::new());
            std::sync::Arc::new(crate::memory::MemoryStore::open_in_memory(embedder).unwrap())
        };
        store
            .write(crate::memory::Memory::new(
                crate::memory::MemoryTier::Semantic,
                "DECISION: Tool cards are frameless by design",
                "Tool invocation cards in the agent chat are frameless; state rides text color.",
                1,
            ))
            .await
            .unwrap();
        let block = memory_delegation_block(&store, "frameless", Some(".coding/knowledge/**"))
            .await
            .expect("knowledge glob delegates");
        assert!(block.starts_with("AUTO-DELEGATED to memory"), "{block}");
        assert!(block.contains("re-issue this exact search"), "{block}");
        assert!(
            block.contains("DECISION: Tool cards are frameless by design"),
            "{block}"
        );
        let block = memory_delegation_block(&store, "DECISION: frameless", None)
            .await
            .expect("typed prefix delegates");
        assert!(block.contains("AUTO-DELEGATED to memory"), "{block}");
        // Plain patterns — no knowledge/reviews glob, no typed prefix — are
        // content searches and never delegate.
        assert!(
            memory_delegation_block(&store, "frameless", None)
                .await
                .is_none()
        );
        assert!(
            memory_delegation_block(&store, "frameless", Some("src/**/*.rs"))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn memory_targeted_query_delegates_and_skips_the_walk() {
        // Backlog b804012f, execute level: a knowledge-dir glob gets the
        // recall answer inline ABOVE the plain search results (backlog
        // c439dda0 �� same response, no re-issue), and the immediate
        // repeat escapes to the plain search alone.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\n").unwrap();
        let store: std::sync::Arc<dyn crate::memory::MemoryStoreTrait> = {
            let embedder: std::sync::Arc<dyn crate::memory::Embedder> =
                std::sync::Arc::new(crate::memory::embedder::HashEmbedder::new());
            std::sync::Arc::new(crate::memory::MemoryStore::open_in_memory(embedder).unwrap())
        };
        store
            .write(crate::memory::Memory::new(
                crate::memory::MemoryTier::Semantic,
                "DECISION: Tool cards are frameless by design",
                "Tool invocation cards in the agent chat are frameless; state rides text color.",
                1,
            ))
            .await
            .unwrap();
        let tool = SearchTool::new(Sandbox::new(dir.path()).unwrap(), None)
            .with_memory(std::sync::Arc::clone(&store));
        let r = tool
            .execute(json!({"pattern": "frameless", "glob": ".coding/knowledge/**"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("AUTO-DELEGATED to memory"),
            "the delegated block rides inline: {}",
            r.output
        );
        assert!(
            r.output.contains("DECISION: Tool cards are frameless by design"),
            "{}",
            r.output
        );
        assert!(
            r.output.contains("re-issue this exact search"),
            "the escape line is present: {}",
            r.output
        );
        assert!(
            r.output.contains("no matches found"),
            "the plain file search runs in the same response: {}",
            r.output
        );

        // The immediate repeat escapes: the plain search runs (the glob
        // matches nothing in this fixture) and no block rides it.
        let r = tool
            .execute(json!({"pattern": "frameless", "glob": ".coding/knowledge/**"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            !r.output.contains("AUTO-DELEGATED"),
            "the escape repeat is a plain search: {}",
            r.output
        );
        assert!(
            r.output.contains("no matches found"),
            "the walk ran: {}",
            r.output
        );
    }

    #[tokio::test]
    async fn memory_recall_miss_falls_through_to_the_plain_search() {
        // Backlog b804012f: an empty recall (or any store hiccup) is NOT a
        // delegation — the plain search runs untouched.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\n").unwrap();
        let store: std::sync::Arc<dyn crate::memory::MemoryStoreTrait> = {
            let embedder: std::sync::Arc<dyn crate::memory::Embedder> =
                std::sync::Arc::new(crate::memory::embedder::HashEmbedder::new());
            std::sync::Arc::new(crate::memory::MemoryStore::open_in_memory(embedder).unwrap())
        };
        let tool = SearchTool::new(Sandbox::new(dir.path()).unwrap(), None)
            .with_memory(std::sync::Arc::clone(&store));
        for args in [
            json!({"pattern": "frameless", "glob": ".coding/knowledge/**"}),
            json!({"pattern": "SPEC: nothing like this in the store"}),
        ] {
            let r = tool.execute(args).await;
            assert!(r.success, "{}", r.output);
            assert!(
                !r.output.contains("AUTO-DELEGATED"),
                "an empty recall never delegates: {}",
                r.output
            );
            assert!(
                r.output.contains("no matches found"),
                "the plain search ran: {}",
                r.output
            );
        }
    }

    #[tokio::test]
    async fn exact_alternation_hunt_delegates_per_branch() {
        // Backlog b804012f: an alternation whose branches ALL resolve
        // exactly delegates with one def line per branch; the escape repeat
        // falls back to the advisory absorption note.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\nfn world() {}").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool.execute(json!({"pattern": "hello|world"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains(
                "AUTO-DELEGATED to the code graph — each hit below is an indexed symbol"
            ),
            "the delegated block rides inline: {}",
            r.output
        );
        assert!(
            r.output.contains("'hello' → a.rs::hello::1"),
            "{}",
            r.output
        );
        assert!(
            r.output.contains("'world' → a.rs::world::2"),
            "{}",
            r.output
        );
        assert!(
            r.output.contains("pass one id to graph_context"),
            "{}",
            r.output
        );
        assert!(
            r.output.contains("engine:"),
            "the plain file search runs in the same response: {}",
            r.output
        );
        assert!(
            r.output.contains("a.rs:1"),
            "the file matches ride below the block: {}",
            r.output
        );

        // The escape repeat: plain search + the advisory absorption note.
        let r = tool.execute(json!({"pattern": "hello|world"})).await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.starts_with("note:"), "prepended: {}", r.output);
        assert!(r.output.contains("an indexed symbol"), "{}", r.output);
        assert!(r.output.contains("a.rs:1"), "results: {}", r.output);
    }

    #[tokio::test]
    async fn glob_narrowed_delegation_escapes_on_the_repeat() {
        // H1 (review 2026-12-28): a symbol hunt WITH a glob prepends the
        // block above the results — and the key is recorded on that path
        // too, so the promised escape engages: the immediate repeat runs
        // the plain glob-narrowed search with no block.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool
            .execute(json!({"pattern": "hello", "glob": "**/*.rs"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("AUTO-DELEGATED to the code graph"),
            "prepended: {}",
            r.output
        );
        assert!(r.output.contains("a.rs:1"), "results ride below: {}", r.output);
        // The escape repeat: plain glob-narrowed search, no block.
        let r = tool
            .execute(json!({"pattern": "hello", "glob": "**/*.rs"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            !r.output.contains("AUTO-DELEGATED"),
            "the escape repeat is a plain search: {}",
            r.output
        );
        assert!(r.output.contains("a.rs:1"), "results: {}", r.output);
    }


    #[tokio::test]
    async fn delegation_escape_survives_interleaved_queries() {
        // Backlog (2026-12-29 session, plan 72329f2c): the documented escape
        // — re-issue the identical search — auto-delegated AGAIN (observed
        // twice), because the single escape key was replaced by any
        // interleaved delegating query. The bypass must be sticky per exact
        // query: once a query has delegated, its identical re-issues NEVER
        // re-delegate in-session, no matter what else delegated in between.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn hello() {}\nfn world() {}").unwrap();
        let tool = make_indexed_tool(dir.path());
        // A delegates.
        let r = tool.execute(json!({"pattern": "hello"})).await;
        assert!(r.output.contains("AUTO-DELEGATED"), "{}", r.output);
        // B (a different delegating query) delegates.
        let r = tool.execute(json!({"pattern": "world"})).await;
        assert!(r.output.contains("AUTO-DELEGATED"), "{}", r.output);
        // A's re-issue must ESCAPE (currently: delegates again — the key was
        // replaced by B).
        let r = tool.execute(json!({"pattern": "hello"})).await;
        assert!(
            !r.output.contains("AUTO-DELEGATED"),
            "A's re-issue escapes even after B delegated in between: {}",
            r.output
        );
        assert!(r.output.contains("a.rs:1"), "plain results: {}", r.output);
        // B's re-issue escapes too — both keys stay bypassed.
        let r = tool.execute(json!({"pattern": "world"})).await;
        assert!(
            !r.output.contains("AUTO-DELEGATED"),
            "B's re-issue also escapes: {}",
            r.output
        );
    }

    #[tokio::test]
    async fn walk_cap_narrower_reissue_returns_tail_files() {
        // Backlog (2026-12-29 session): a '## Verdict:' listing matched 100
        // files with "and more matches" — the tail was hidden. Pin: the cap
        // never PERMANENTLY hides files; a narrower re-issue returns the
        // previously hidden tail. (120 files, no index → the walk path's
        // cap.)
        let dir = tempdir().unwrap();
        for i in 0..120 {
            std::fs::write(
                dir.path().join(format!("f{i:03}.md")),
                "## Verdict: tail-marker\n",
            )
            .unwrap();
        }
        let tool = make_tool(dir.path());
        let r = tool
            .execute(json!({"pattern": "## Verdict:", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("and more matches"),
            "the cap note fires at 100+: {}",
            r.output
        );
        assert!(
            !r.output.contains("f119"),
            "beyond the cap, the tail file is hidden: {}",
            r.output
        );
        // Narrower re-issue: only the tail files match — all returned.
        let r = tool
            .execute(json!({"pattern": "tail-marker", "literal": true, "glob": "**/f1*.md"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("f119"),
            "the narrower re-issue returns the previously hidden tail: {}",
            r.output
        );
    }

    #[tokio::test]
    async fn literal_metachar_zero_hits_get_the_retry_hint() {
        // C2: a literal-mode search over a regex-shaped pattern that finds
        // nothing is the signature of a mode mistake — say so. Non-empty
        // results and regex-mode misses never carry the hint.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x alpha (beta) y\nalpha beta\n").unwrap();
        let tool = make_tool(dir.path());
        let r = tool
            .execute(json!({"pattern": "(a|b)gamma", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("retry with literal:false"),
            "{}",
            r.output
        );

        // The same metachar pattern matching content → no hint (an
        // intentional literal metachar search is fine).
        let r = tool
            .execute(json!({"pattern": "alpha (beta)", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            !r.output.contains("retry with literal:false"),
            "{}",
            r.output
        );

        // Regex-mode zero hits → no hint (the mode was already regex).
        let r = tool.execute(json!({"pattern": "(a|b)gamma"})).await;
        assert!(r.success, "{}", r.output);
        assert!(
            !r.output.contains("retry with literal:false"),
            "{}",
            r.output
        );

        // Literal plain word zero hits → no hint.
        let r = tool
            .execute(json!({"pattern": "zzznotfound", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            !r.output.contains("retry with literal:false"),
            "{}",
            r.output
        );
    }

    #[tokio::test]
    async fn alternation_symbol_hunts_absorb_the_graph_lookup() {
        // C1 (F14): "fn .*watcher|struct.*Watcher"-shaped patterns are
        // symbol hunts in disguise — branches that resolve to indexed
        // symbols are absorbed into the note with their ids (loose resolve:
        // partial names count), one call instead of a grep + N graph
        // lookups. A text branch rejects the whole alternation; nothing
        // resolving stays silent.
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.rs"),
            "struct GraphWatcher {}\nstruct Watchtower {}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("b.rs"), "async fn update_index() {}\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool
            .execute(json!({"pattern": "fn .*update|struct.*Watcher"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.starts_with("note:"), "prepended: {}", r.output);
        assert!(
            r.output
                .contains("'Watcher' resolves to 'GraphWatcher', an indexed symbol"),
            "{}",
            r.output
        );
        assert!(
            r.output
                .contains("'update' resolves to 'update_index', an indexed symbol"),
            "the partial-name branch resolved: {}",
            r.output
        );
        assert!(r.output.contains("graph_context(id="), "{}", r.output);
        assert!(r.output.contains("alternation pattern"), "{}", r.output);

        // A text branch ("hello world") rejects the whole alternation.
        let r = tool
            .execute(json!({"pattern": "watcher|hello world"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(!r.output.contains("is an indexed symbol"), "{}", r.output);

        // No branch resolves — nothing to absorb, no nudge.
        let r = tool
            .execute(json!({"pattern": ".*zzznope|.*yyynope"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(!r.output.contains("is an indexed symbol"), "{}", r.output);
    }

    #[tokio::test]
    async fn stale_index_reindexes_and_serves_fresh_index_results() {
        // F10: the watcher's reindex lags edits — an index hit whose file
        // mtime moved past the as-of-index mtime must NOT serve pre-edit
        // content. A small staleness (≤ STALE_REINDEX_CAP files) is
        // repaired INLINE: the stale files are re-indexed, the query is
        // re-run from the fresh index, and the side effect is disclosed
        // with a single "note: " prefix (the doubled "note: note:" bug,
        // user request 2026-12-30).
        let dir = tempdir().unwrap();
        let log_dir = tempdir().unwrap();
        let path = dir.path().join("readme.md");
        std::fs::write(&path, "old bullet list\n").unwrap();
        let tool = make_indexed_tool(dir.path())
            .with_staleness_log(crate::index_staleness::StalenessLog::at(log_dir.path()));
        // Simulate the edit→watcher gap: rewrite + bump mtime, no reindex.
        std::fs::write(&path, "old bullet list\nnew bullet (fresh)\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let r = tool
            .execute(json!({"pattern": "bullet", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains(
                "reindexed 1 stale file(s) (readme.md); full list: index-staleness.jsonl"
            ),
            "the note names the stale file and points at the log: {}",
            r.output
        );
        assert!(r.output.contains("new bullet (fresh)"), "{}", r.output);
        assert!(r.output.contains("engine: index"), "{}", r.output);
        assert!(
            !r.output.contains("note: note:"),
            "single note prefix: {}",
            r.output
        );
        assert!(
            r.output.starts_with("note: "),
            "the disclosure rides above the results: {}",
            r.output
        );
    }

    #[tokio::test]
    async fn stale_file_beyond_the_display_cap_still_surfaces() {
        // Review 2026-09-17 verify-round L1: a stale file whose matches rank
        // BEYOND the displayed page (feeding only the match counts) must
        // still trip the freshness check — the scan covers every
        // glob-passing file on the fetched page, not just the top
        // MAX_MATCHES lines. This test fails on the hits-scoped pre-fix
        // scan, which served the stale counts silently. Since the inline
        // re-index (F10) the trip now REPAIRS the file: the counts are
        // served fresh from the index (the weak file itself ranks below
        // the 100 displayed hits, so its line is not shown).
        let dir = tempdir().unwrap();
        let log_dir = tempdir().unwrap();
        // 100 strong-match files (3× term frequency, tiny bodies) rank
        // above the weak file everywhere; the display cap is MAX_MATCHES
        // (100), so the weak file is fetched and counted but not shown.
        for i in 0..100 {
            std::fs::write(
                dir.path().join(format!("s{i:03}.md")),
                "needle needle needle\n",
            )
            .unwrap();
        }
        // The weak match: a single occurrence buried in a long body.
        let weak = dir.path().join("a-stale-tail.md");
        let filler = "filler ".repeat(40);
        std::fs::write(&weak, format!("{filler}needle tail-v1\n")).unwrap();
        let tool = make_indexed_tool(dir.path())
            .with_staleness_log(crate::index_staleness::StalenessLog::at(log_dir.path()));
        // Edit AFTER indexing + bump mtime past the as-of-index stamp —
        // the edit→watcher gap.
        std::fs::write(&weak, format!("{filler}needle tail-refreshed\n")).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&weak)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let r = tool
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains(
                "reindexed 1 stale file(s) (a-stale-tail.md); full list: index-staleness.jsonl"
            ),
            "the note names the repaired file and points at the log: {}",
            r.output
        );
        assert!(r.output.contains("engine: index"), "{}", r.output);
        assert!(
            r.output.contains("101 matches in 101 files"),
            "the counts include the repaired weak file: {}",
            r.output
        );
    }

    #[tokio::test]
    async fn nine_stale_files_reindex_inline() {
        // The live repro (backlog 9201704f, 2027-01-25): NINE stale hit files
        // — one past the old cap of 8 — fell back to the tree walk with
        // "content index stale for 9 file(s)". The adaptive bound repairs
        // them inline and serves the fresh index instead. This boundary is
        // hit routinely: the watcher deliberately does not watch .coding/,
        // so an artifact-heavy session (plans, memories, reviews) reaches a
        // nine-file staleness with nobody else touching the tree.
        let dir = tempdir().unwrap();
        let log_dir = tempdir().unwrap();
        let count = 9;
        for i in 0..count {
            std::fs::write(dir.path().join(format!("stale{i:02}.md")), "needle v1\n").unwrap();
        }
        let tool = make_indexed_tool(dir.path())
            .with_staleness_log(crate::index_staleness::StalenessLog::at(log_dir.path()));
        // Edit every file AFTER indexing + bump mtimes — the edit→watcher
        // gap, at the exact size the old hard cap refused.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        for i in 0..count {
            let path = dir.path().join(format!("stale{i:02}.md"));
            std::fs::write(&path, "needle v2\n").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(later)
                .unwrap();
        }
        let r = tool
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("reindexed 9 stale file(s) ("),
            "nine stale files are repaired inline: {}",
            r.output
        );
        assert!(
            r.output.contains(", +6 more); full list: index-staleness.jsonl"),
            "the note samples three paths and points at the log: {}",
            r.output
        );
        assert!(r.output.contains("engine: index"), "{}", r.output);
        assert!(
            !r.output.contains("engine: walk"),
            "no walk fallback for a nine-file staleness: {}",
            r.output
        );
        assert!(
            !r.output.contains("note: note:"),
            "single note prefix: {}",
            r.output
        );
        assert!(r.output.contains("needle v2"), "{}", r.output);
    }

    #[tokio::test]
    async fn stale_above_the_reindex_cap_walks() {
        // A staleness BEYOND the inline ceiling (more than
        // STALE_REINDEX_CAP files) must NOT be repaired inline — the
        // adaptive bound stops there and the walk stays the answer. The
        // staleness is surfaced with a single "note: " prefix (the doubled
        // "note: note:" bug, user request 2026-12-30).
        let dir = tempdir().unwrap();
        let log_dir = tempdir().unwrap();
        let cap = STALE_REINDEX_CAP;
        for i in 0..=cap {
            std::fs::write(dir.path().join(format!("stale{i:02}.md")), "needle v1\n").unwrap();
        }
        std::fs::write(dir.path().join("steady.md"), "needle steady\n").unwrap();
        let tool = make_indexed_tool(dir.path())
            .with_staleness_log(crate::index_staleness::StalenessLog::at(log_dir.path()));
        // Edit every stale file AFTER indexing + bump mtimes — the
        // edit→watcher gap at checkout scale.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        for i in 0..=cap {
            let path = dir.path().join(format!("stale{i:02}.md"));
            std::fs::write(&path, "needle v2\n").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(later)
                .unwrap();
        }
        let r = tool
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("engine: walk"), "{}", r.output);
        assert!(
            r.output.contains(&format!("index stale for {} file(s) (", cap + 1)),
            "the staleness is surfaced with named files: {}",
            r.output
        );
        assert!(
            r.output.contains(&format!(
                ", +{} more); full list: index-staleness.jsonl",
                cap + 1 - NOTE_SAMPLE_PATHS
            )),
            "the note samples the stale files and points at the log: {}",
            r.output
        );
        assert!(
            !r.output.contains("note: note:"),
            "single note prefix: {}",
            r.output
        );
        // The walk serves the fresh content.
        assert!(r.output.contains("needle v2"), "{}", r.output);
        assert!(r.output.contains("needle steady"), "{}", r.output);
    }

    /// Parse the JSONL staleness log under `dir` — empty when no record has
    /// been written (the log file is created on the first record only).
    fn read_staleness_log(dir: &std::path::Path) -> Vec<serde_json::Value> {
        let path = dir.join(crate::index_staleness::STALENESS_LOG_FILE);
        std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("each log line is JSON"))
            .collect()
    }

    #[tokio::test]
    async fn stale_edits_are_logged_per_file_with_a_cause() {
        // Backlog fc1d57fe: an inline repair leaves one record per stale file
        // naming WHICH file went stale and WHY (here: real content edits).
        let dir = tempdir().unwrap();
        let log_dir = tempdir().unwrap();
        for name in ["a.md", "b.md"] {
            std::fs::write(dir.path().join(name), "needle v1\n").unwrap();
        }
        let tool = make_indexed_tool(dir.path())
            .with_staleness_log(crate::index_staleness::StalenessLog::at(log_dir.path()));
        // Edit both files after indexing — the edit→watcher gap.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        for name in ["a.md", "b.md"] {
            let path = dir.path().join(name);
            std::fs::write(&path, "needle v2\n").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(later)
                .unwrap();
        }
        let r = tool
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        let records = read_staleness_log(log_dir.path());
        assert_eq!(records.len(), 2, "one record per stale file: {records:?}");
        let mut paths: Vec<&str> = records
            .iter()
            .map(|rec| rec["path"].as_str().expect("a path"))
            .collect();
        paths.sort_unstable();
        assert_eq!(paths, vec!["a.md", "b.md"], "records name the files");
        for rec in &records {
            assert_eq!(rec["cause"], "content-edit", "the edit is classified: {rec}");
            assert_eq!(rec["action"], "inline-reindex", "{rec}");
            assert_eq!(rec["tool"], "search", "{rec}");
            assert!(rec["ts"].as_i64().unwrap() > 0, "timestamped: {rec}");
            assert!(rec["mtime_index"].as_i64().is_some(), "{rec}");
            assert!(rec["mtime_disk"].as_i64().is_some(), "{rec}");
            assert!(rec["size_disk"].as_u64().unwrap() > 0, "{rec}");
        }
    }

    #[tokio::test]
    async fn a_clean_search_writes_no_log_records() {
        // The log records STALENESS, not searches: a no-edit search leaves no
        // log file at all (a no-edit session must add no records).
        let dir = tempdir().unwrap();
        let log_dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "needle here\n").unwrap();
        let tool = make_indexed_tool(dir.path())
            .with_staleness_log(crate::index_staleness::StalenessLog::at(log_dir.path()));
        let r = tool
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("engine: index"), "{}", r.output);
        assert!(
            !log_dir
                .path()
                .join(crate::index_staleness::STALENESS_LOG_FILE)
                .exists(),
            "a no-edit search writes no log file"
        );
    }

    #[tokio::test]
    async fn above_cap_staleness_logs_every_path() {
        // Acceptance (backlog fc1d57fe): staleness the inline repair refuses
        // is still answerable from the log alone — EVERY stale path is
        // recorded (surfaced-only), and the note points at the log.
        let dir = tempdir().unwrap();
        let log_dir = tempdir().unwrap();
        let cap = STALE_REINDEX_CAP;
        for i in 0..=cap {
            std::fs::write(dir.path().join(format!("stale{i:02}.md")), "needle v1\n").unwrap();
        }
        let tool = make_indexed_tool(dir.path())
            .with_staleness_log(crate::index_staleness::StalenessLog::at(log_dir.path()));
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        for i in 0..=cap {
            let path = dir.path().join(format!("stale{i:02}.md"));
            std::fs::write(&path, "needle v2\n").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(later)
                .unwrap();
        }
        let r = tool
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("engine: walk"), "{}", r.output);
        assert!(
            r.output.contains("full list: index-staleness.jsonl"),
            "the note points at the log: {}",
            r.output
        );
        let records = read_staleness_log(log_dir.path());
        assert_eq!(records.len(), cap + 1, "every stale path is logged");
        for rec in &records {
            assert_eq!(rec["action"], "surfaced-only", "no repair above the cap: {rec}");
            assert!(rec["cause"].as_str().is_some(), "a cause class: {rec}");
            assert!(rec["mtime_disk"].as_i64().is_some(), "{rec}");
        }
        for i in 0..=cap {
            let name = format!("stale{i:02}.md");
            assert!(
                records.iter().any(|rec| rec["path"] == name.as_str()),
                "{name} is in the log"
            );
        }
    }

    #[tokio::test]
    async fn an_oversized_log_rotates_before_the_new_record() {
        // The log is size-capped: a file already past the cap moves to `.1`
        // and the record that trips the rotation opens the fresh live log.
        let dir = tempdir().unwrap();
        let log_dir = tempdir().unwrap();
        let log_path = log_dir
            .path()
            .join(crate::index_staleness::STALENESS_LOG_FILE);
        let big = "x".repeat(crate::index_staleness::STALENESS_LOG_CAP_BYTES as usize + 1);
        std::fs::write(&log_path, &big).unwrap();
        let path = dir.path().join("a.md");
        std::fs::write(&path, "needle v1\n").unwrap();
        let tool = make_indexed_tool(dir.path())
            .with_staleness_log(crate::index_staleness::StalenessLog::at(log_dir.path()));
        // Edit after indexing — the edit→watcher gap.
        std::fs::write(&path, "needle v2\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let r = tool
            .execute(json!({"pattern": "needle", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        let records = read_staleness_log(log_dir.path());
        assert_eq!(records.len(), 1, "the new record opens the fresh log");
        assert_eq!(records[0]["path"], "a.md");
        let backup = std::fs::read_to_string(log_dir.path().join(format!(
            "{}{}",
            crate::index_staleness::STALENESS_LOG_FILE,
            crate::index_staleness::ROTATED_SUFFIX
        )))
        .unwrap();
        assert_eq!(backup, big, "the oversized log is the backup");
    }

    #[tokio::test]
    async fn stale_while_an_index_pass_runs_walks() {
        // Watcher coordination: while an index pass is running (the
        // indexing flag set), the inline re-index must not run — and must
        // not clear someone else's flag. The tool walks and surfaces the
        // staleness; the running pass refreshes the index shortly.
        let dir = tempdir().unwrap();
        let path = dir.path().join("readme.md");
        std::fs::write(&path, "old marker line\n").unwrap();
        let graph = crate::codegraph::CodeGraph::open_in_memory(dir.path().to_path_buf()).unwrap();
        graph.index(None).unwrap();
        let graph = std::sync::Arc::new(graph);
        let tool = SearchTool::new(
            Sandbox::new(dir.path()).unwrap(),
            Some(std::sync::Arc::clone(&graph)),
        );
        // Simulate the edit→watcher gap, then a pass "running".
        std::fs::write(&path, "old marker line\nfresh marker line\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        graph.set_indexing(true); // a pass is running
        let r = tool
            .execute(json!({"pattern": "marker", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("engine: walk"), "{}", r.output);
        assert!(
            r.output.contains("index stale for 1 file(s)"),
            "staleness surfaced: {}",
            r.output
        );
        assert!(
            !r.output.contains("reindexed"),
            "no inline re-index while a pass runs: {}",
            r.output
        );
        assert!(
            !r.output.contains("note: note:"),
            "single note prefix: {}",
            r.output
        );
        assert!(
            graph.is_indexing(),
            "the inline path must not clear someone else's flag"
        );
        graph.set_indexing(false); // clean up
    }

    #[tokio::test]
    async fn no_content_matches_falls_back_to_filename_matches() {
        // F2: a plan file never contains its own id — when the content
        // search finds nothing, path matches are surfaced instead.
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".coding/plans")).unwrap();
        std::fs::write(dir.path().join(".coding/plans/812e1f0a.md"), "step one\n").unwrap();
        let tool = make_tool(dir.path());
        let r = tool
            .execute(json!({"pattern": "812e1f0a", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.contains("file path(s) match the pattern"),
            "{}",
            r.output
        );
        assert!(
            r.output.contains(".coding/plans/812e1f0a.md"),
            "{}",
            r.output
        );

        // A pattern matching neither content nor paths stays a plain miss.
        let r = tool
            .execute(json!({"pattern": "zzz-not-anywhere", "literal": true}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(!r.output.contains("file path(s) match"), "{}", r.output);
    }

    #[tokio::test]
    async fn brace_glob_works_on_the_index_path() {
        // F7: the FTS engine post-filters through the same expanded globs —
        // a literal query with a brace glob matches both extensions and
        // none of the unlisted ones.
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.ts"), "needle here\n").unwrap();
        std::fs::write(dir.path().join("src/b.tsx"), "needle here\n").unwrap();
        std::fs::write(dir.path().join("src/c.css"), "needle here\n").unwrap();
        let tool = make_indexed_tool(dir.path());
        let r = tool
            .execute(json!({
                "pattern": "needle",
                "literal": true,
                "glob": "src/*.{ts,tsx}"
            }))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("engine: index"), "{}", r.output);
        assert!(r.output.contains("src/a.ts"), "{}", r.output);
        assert!(r.output.contains("src/b.tsx"), "{}", r.output);
        assert!(!r.output.contains("src/c.css"), "{}", r.output);
    }

    #[tokio::test]
    async fn pruned_walk_is_deterministic_and_honors_the_glob() {
        let dir = tempdir().unwrap();
        for name in ["z.rs", "a.rs", "m.rs"] {
            std::fs::write(dir.path().join(name), "findme\n").unwrap();
        }
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/nested.rs"), "findme\n").unwrap();
        std::fs::write(dir.path().join("sub/nested.txt"), "findme\n").unwrap();
        let tool = make_tool(dir.path());
        let r1 = tool.execute(json!({"pattern": "findme"})).await;
        let r2 = tool.execute(json!({"pattern": "findme"})).await;
        assert!(r1.success && r2.success, "{}", r1.output);
        assert_eq!(r1.output, r2.output, "two walks, identical order");
        // Match-line order is per-directory sorted depth-first (glob-crate
        // parity): a.rs, m.rs, sub/nested.rs, sub/nested.txt, z.rs.
        let lines: Vec<&str> = r1.output.lines().filter(|l| l.contains(":1:")).collect();
        assert_eq!(
            lines,
            vec![
                "a.rs:1: findme",
                "m.rs:1: findme",
                "sub/nested.rs:1: findme",
                "sub/nested.txt:1: findme",
                "z.rs:1: findme",
            ],
            "{}",
            r1.output
        );
        // The glob still filters the pruned walk.
        let r = tool
            .execute(json!({"pattern": "findme", "glob": "**/*.txt"}))
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("sub/nested.txt"), "{}", r.output);
        assert!(!r.output.contains("z.rs"), "{}", r.output);
    }
}
