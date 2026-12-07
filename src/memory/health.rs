// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The memory check pass — the deterministic, model-free sweep that flags
//! knowledge records the repo has moved past (plan 373dec00 step 5).
//!
//! Six checks, all read against the record files plus git history:
//!
//! - **stale paths**: a record body citing a repo path that no longer exists
//!   (the citation rule is [`CITATION_PATTERN`]). A path git can follow through
//!   a rename is reported with its new home (`a -> b`); one that was simply
//!   deleted is reported `gone`.
//! - **sources gone**: a record whose front-matter `sources` name something the
//!   repo no longer has — a `commit:` git cannot resolve, a `test:` word no
//!   tracked file contains, a `file:`/`plan:`/`review:` path that is missing (a
//!   renamed file source is reported with its new home, `a -> b`).
//!   `transcript:` sources are never checked: the index they name may have been
//!   pruned, so absence there proves nothing (plan 466cf90e).
//! - **changed since written**: a record whose write-time `commit` is followed
//!   by commits touching the paths it cites (`file:` sources plus its body
//!   citations) — how far the code it describes has moved on since it was
//!   written.
//! - **unresolved links**: `[[wiki-links]]` whose target matches no knowledge
//!   file stem, no record title, and no file on disk.
//! - **duplicate titles**: live typed semantic records sharing a record type
//!   *and* a normalized title — the corpus' one real duplication risk, because
//!   a slug carries its date and the same title on two dates yields two files.
//! - **constitution size**: `agent.md` measured the way a session loads it —
//!   through [`Constitution::scoped`] per workflow — against the 200-line /
//!   25 KB guidance.
//!
//! Results go to `.coding/knowledge/HEALTH.md` (generated and gitignored;
//! rewritten only when its bytes change) and into each affected record's
//! derived row: `data.moved_paths`, `data.sources_gone` and
//! `data.changed_since`, which `memory_search` renders as
//! `[cites moved paths: a -> b; c gone]`, `[sources gone: test:foo]` and
//! `[changed since written: 3 commits to src/a.rs]`. Authored record bodies are
//! never edited: the file is the truth, and its author supersedes it.
//!
//! The pass is cheap on a warm cache. Existence checks are `stat` calls; the
//! git spawns are rename lookups for paths the cache has never resolved, one
//! `rev-parse HEAD` per pass when a record carries provenance, and one probe
//! per uncovered source (or cited path set). A source answer is filed under the
//! record's write-time commit, HEAD and its source list, so an unchanged HEAD
//! does no per-record git work at all, and a git failure reports nothing gone
//! and caches nothing: a broken checkout must not make the corpus look dead.
//! `.coding/knowledge/.health-state.json` remembers each resolution
//! (`{"version":1,"resolved":{"<from>":"<to>"|null},"sources":{…}}`) — git
//! history only grows, so a resolution stays valid until its `to` vanishes from
//! disk.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::memory::indexer::knowledge_id;
use crate::memory::knowledge::{self, KnowledgeLink, KnowledgeLinkKind, KnowledgeRecord, KnowledgeStatus};
use crate::memory::types::{Memory, MemoryFilter, MemoryRecordType, MemoryTier};
use crate::memory::MemoryStoreTrait;
use crate::project::agent_md::{Constitution, ConstitutionScope};

/// The generated report's path, relative to the workspace root.
pub const REPORT_REL_PATH: &str = ".coding/knowledge/HEALTH.md";

/// The rename-resolution cache, relative to the workspace root (gitignored
/// together with the report).
pub const STATE_REL_PATH: &str = ".coding/knowledge/.health-state.json";

/// The `data` key the pass stamps onto an affected knowledge row.
pub const MOVED_PATHS_KEY: &str = "moved_paths";

/// How many moved-path entries `memory_search` renders before `+N more`.
pub const ANNOTATION_MAX_ENTRIES: usize = 4;

/// The `data` key the pass stamps onto a knowledge row whose sources are gone
/// (`[sources gone: test:foo, plan:abc]` in `memory_search`).
pub const SOURCES_GONE_KEY: &str = "sources_gone";

/// The `data` key the pass stamps onto a knowledge row whose cited files have
/// changed since it was written (`[changed since written: 3 commits to a]` in
/// `memory_search`).
pub const CHANGED_SINCE_KEY: &str = "changed_since";

/// How many records each provenance section of the report lists before it says
/// how many more there are.
const REPORT_MAX_RECORDS: usize = 50;

/// Where a `plan:<id>` source looks for the plan it names.
const PLANS_REL_DIR: &str = ".coding/plans";

/// Where a `review:<path>` source looks when it names a bare file name or stem
/// instead of a repo-relative path.
const REVIEWS_REL_DIR: &str = ".coding/reviews";

/// The report's first line — the decision's wording, so nobody edits it.
pub const REPORT_HEADER: &str =
    "Generated by the memory check pass. Do not edit: fix or supersede the cited record.";

/// The citation rule: a repo-relative path with a file extension, under one of
/// the project's source trees. URLs and `[[wiki-link]]` targets are blanked
/// before the match, and `.coding/…` paths carry no listed prefix, so none of
/// them count as citations.
pub(crate) const CITATION_PATTERN: &str = r"\b((?:src|src-tauri|mnemo2|frontend|tests|scripts|docs)/[\w./-]+\.\w+)";

/// Scheme-qualified tokens (URLs) — blanked before citation matching so a path
/// embedded in a link never reads as a citation of this repo.
pub(crate) const URL_PATTERN: &str = r"\S*://\S*";

/// How many rename hops a moved path may take before it counts as gone.
const MAX_RENAME_HOPS: usize = 5;

/// The cache's on-disk shape version.
const STATE_VERSION: u32 = 1;

/// The article's guidance for an injected instruction file (lines / bytes).
const CONSTITUTION_MAX_LINES: usize = 200;
/// See [`CONSTITUTION_MAX_LINES`].
const CONSTITUTION_MAX_BYTES: usize = 25 * 1024;

/// The knowledge corpus' type dirs — the same four the indexer scans.
const KNOWLEDGE_TYPES: [MemoryRecordType; 4] = [
    MemoryRecordType::Spec,
    MemoryRecordType::Decision,
    MemoryRecordType::Bug,
    MemoryRecordType::How,
];

/// One stale citation: the path a record names and where it went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedPath {
    /// The cited path, repo-relative with forward slashes.
    pub from: String,
    /// Where git says it went; `None` when the path was deleted outright.
    pub to: Option<String>,
}

/// One knowledge file citing at least one path the repo no longer has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleRecord {
    /// The record's path relative to the knowledge root
    /// (`decision/2026-08-23-….md`).
    pub rel_path: String,
    /// The missing citations, sorted by `from`.
    pub moved: Vec<MovedPath>,
}

/// One live knowledge record naming at least one source the repo no longer has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoneSource {
    /// The record's path relative to the knowledge root
    /// (`decision/2026-08-23-….md`).
    pub id: String,
    /// The record's bare title.
    pub title: String,
    /// The gone sources, in the record's own order (`test:foo`, `plan:abc`,
    /// `file:src/a.rs -> src/b.rs`).
    pub sources: Vec<String>,
}

/// One live knowledge record whose cited files changed since the commit it was
/// written against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedSince {
    /// The record's path relative to the knowledge root.
    pub id: String,
    /// The record's bare title.
    pub title: String,
    /// How many commits touched the cited paths since the record's commit.
    pub commits: usize,
    /// The cited paths those commits touched, sorted.
    pub paths: Vec<String>,
}

/// The `data.changed_since` payload — the same figure without the record's
/// identity, which its derived row already carries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedStamp {
    /// How many commits touched the cited paths since the record's commit.
    pub commits: usize,
    /// The cited paths those commits touched, sorted.
    pub paths: Vec<String>,
}

/// Everything one live record earns in this pass: the moved paths it cites, the
/// sources the repo no longer has, and how far its cited files moved on. Empty
/// everywhere means "drop every stamp the pass writes".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RowStamp {
    moved: Vec<MovedPath>,
    sources_gone: Vec<String>,
    changed_since: Option<ChangedStamp>,
}

impl RowStamp {
    /// Whether this stamp writes nothing — the record earns no stamp at all.
    fn is_empty(&self) -> bool {
        self.moved.is_empty() && self.sources_gone.is_empty() && self.changed_since.is_none()
    }
}

/// What checking one record's sources found.
#[derive(Debug, Clone, Default)]
struct SourceOutcome {
    /// The sources the repo no longer has, in the record's own order.
    gone: Vec<String>,
    /// How far the record's cited paths have moved on since its write-time
    /// commit — `None` when it has no commit, cites no path, or nothing
    /// changed.
    changed: Option<ChangedStamp>,
    /// Whether this record's cached answers changed.
    cache_changed: bool,
}

/// One `[[target]]` that resolves to nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedLink {
    /// The record holding the link, relative to the knowledge root.
    pub rel_path: String,
    /// The link target, verbatim.
    pub target: String,
}

/// Live typed records sharing a record type and a normalized title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateTitle {
    /// The shared record type (typed rows only — `None` never groups).
    pub record_type: MemoryRecordType,
    /// The bare title (no typed prefix), as one member spells it.
    pub title: String,
    /// Where each member lives, sorted: the record's `rel_path` for a
    /// knowledge row, `id <uuid>` for anything else.
    pub records: Vec<String>,
}

/// A line/byte count for one measured text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    /// `str::lines().count()` of the measured text.
    pub lines: usize,
    /// UTF-8 byte length of the measured text.
    pub bytes: usize,
}

impl Size {
    /// Whether the text exceeds either guidance limit.
    pub fn over_budget(&self) -> bool {
        self.lines > CONSTITUTION_MAX_LINES || self.bytes > CONSTITUTION_MAX_BYTES
    }
}

/// `agent.md`'s size, raw and per workflow scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConstitutionSize {
    /// Whether the project has an `agent.md` at all.
    pub present: bool,
    /// The file as written (every scope's text included).
    pub raw: Size,
    /// What a Classic-workflow session loads.
    pub classic: Size,
    /// What a Mnemo2 lead/worker session loads.
    pub team: Size,
}

/// What one pass found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthReport {
    /// Records citing paths the repo no longer has, sorted by rel path.
    pub stale_paths: Vec<StaleRecord>,
    /// Records naming sources the repo no longer has, sorted by rel path.
    pub sources_gone: Vec<GoneSource>,
    /// Records whose cited files changed since they were written, most commits
    /// first.
    pub changed_since: Vec<ChangedSince>,
    /// `[[links]]` that resolve to nothing, sorted by (record, target).
    pub unresolved_links: Vec<UnresolvedLink>,
    /// Duplicate-title groups, sorted by (record type, title).
    pub duplicate_titles: Vec<DuplicateTitle>,
    /// `agent.md`'s size per scope.
    pub constitution: ConstitutionSize,
    /// The generated report's absolute path.
    pub report_path: PathBuf,
    /// Whether this pass rewrote the report (its bytes changed).
    pub report_written: bool,
    /// Whether this pass rewrote the rename cache.
    pub cache_written: bool,
    /// How many derived rows this pass re-stamped with `moved_paths`.
    pub rows_updated: usize,
}

impl HealthReport {
    /// The counts, as one status-line fragment: `"117 records cite missing
    /// paths · 2 sources gone · 3 changed since written · 2 unresolved links ·
    /// 3 duplicate titles"`.
    pub fn summary(&self) -> String {
        format!(
            "{} records cite missing paths · {} sources gone · {} changed since written · {} unresolved links · {} duplicate titles",
            self.stale_paths.len(),
            self.sources_gone.len(),
            self.changed_since.len(),
            self.unresolved_links.len(),
            self.duplicate_titles.len()
        )
    }
}

/// How the pass reaches git history. The production probe spawns `git`
/// through the engine's hardened helper; tests inject a counter or a stub, so
/// a pass's spawn count is observable.
trait GitProbe: Send + Sync {
    /// Run one git command in `root` and return its raw stdout.
    fn run(&self, root: &Path, args: &[&str]) -> std::result::Result<String, String>;

    /// Run one git command and keep its EXIT CODE with that stdout. `Err` when
    /// git could not run at all.
    ///
    /// A source probe needs the difference: `git grep -q` exits 1 for "no such
    /// word", `git rev-parse --verify --quiet` exits 1 for "no such commit",
    /// and [`GitProbe::run`] folds those legitimate answers into the same error
    /// as a broken git — which the spec forbids reporting as "gone".
    fn run_status(
        &self,
        root: &Path,
        args: &[&str],
    ) -> std::result::Result<GitStatus, String>;
}

/// What one probed git command answered: its exit code (`None` when the process
/// died without one) and its stdout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct GitStatus {
    /// The exit code; `Some(1)` is a legitimate "no" for the probes here.
    code: Option<i32>,
    /// Standard output, untrimmed.
    stdout: String,
}

/// The production probe: the engine's hardened `git` spawn (no console
/// window, environment scrubbed).
struct RealGit;

impl GitProbe for RealGit {
    fn run(&self, root: &Path, args: &[&str]) -> std::result::Result<String, String> {
        crate::project::git_ops::git_raw(root, args)
    }

    fn run_status(
        &self,
        root: &Path,
        args: &[&str],
    ) -> std::result::Result<GitStatus, String> {
        let output = crate::project::git_ops::git_status(root, args)?;
        Ok(GitStatus {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        })
    }
}

/// Run the memory check pass for one project: read the knowledge corpus and
/// the live semantic rows, check them, write the report and the caches, and
/// stamp the findings onto the affected derived rows.
///
/// Never blocks the caller's thread on the scan (it runs on the blocking
/// pool), never edits an authored record, and never deletes anything. The
/// call fails only on a store error, so a caller can treat a failure as a
/// warning rather than a project-open failure.
pub async fn run(store: &dyn MemoryStoreTrait, workspace_root: &Path) -> Result<HealthReport> {
    run_with_git(store, workspace_root, Arc::new(RealGit)).await
}

/// [`run`] with an injectable git probe (tests count the spawns).
async fn run_with_git(
    store: &dyn MemoryStoreTrait,
    workspace_root: &Path,
    git: Arc<dyn GitProbe>,
) -> Result<HealthReport> {
    // Live semantic rows carry the titles (links, duplicates) and the
    // `moved_paths` a previous pass stamped.
    let rows = store
        .list_filtered(&MemoryFilter::new().tier(MemoryTier::Semantic))
        .await?;
    let root = workspace_root.to_path_buf();
    let scanned = tokio::task::spawn_blocking(move || scan(&root, &rows, git.as_ref()))
        .await
        .map_err(|e| Error::Memory(format!("memory health scan task failed: {e}")))?;

    // Re-stamp only rows whose value changed — a settled pass writes nothing.
    let mut rows_updated = 0;
    for (id, stamp) in &scanned.row_updates {
        let Some(row) = store.get_memory(id).await? else {
            continue;
        };
        let Some(data) = merge_row_stamps(&row.data, stamp) else {
            continue;
        };
        if store
            .set_derived_metadata(id, row.superseded_by.as_deref(), &data)
            .await?
        {
            rows_updated += 1;
        }
    }
    // An open rebuilds a missing index file (plan 373dec00 step 6): the
    // generation is cheap, deterministic and a no-op when the bytes match.
    crate::memory::knowledge_index::regenerate_blocking(
        workspace_root.join(".coding").join(knowledge::KNOWLEDGE_DIR_NAME),
    )
    .await;
    Ok(HealthReport {
        rows_updated,
        ..scanned.report
    })
}

/// The pass's blocking half: everything that touches the filesystem or git.
struct Scan {
    report: HealthReport,
    /// Derived rows to (re)stamp: memory id plus every stamp the row should
    /// carry. An all-empty stamp means "drop the keys" (the record no longer
    /// earns them).
    row_updates: Vec<(String, RowStamp)>,
}

/// Run the six checks over `root` and write what changed. Pure with respect to
/// the store — the async half applies [`Scan::row_updates`].
fn scan(root: &Path, rows: &[Memory], git: &dyn GitProbe) -> Scan {
    let knowledge_dir = root.join(".coding").join(knowledge::KNOWLEDGE_DIR_NAME);
    let records = read_corpus(&knowledge_dir);
    let citation_re = Regex::new(CITATION_PATTERN).expect("the citation pattern is a fixed regex");
    let url_re = Regex::new(URL_PATTERN).expect("the URL pattern is a fixed regex");

    // Superseded files are history: never reported, never stamped — but they
    // still resolve a `[[link]]` (see `link_names`).
    let live: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, (_, record))| record.status != KnowledgeStatus::Superseded)
        .map(|(index, _)| index)
        .collect();

    // Every live record's citations, sorted and deduped (an empty body costs
    // one regex scan and yields nothing).
    let cited: Vec<(String, Vec<String>)> = live
        .iter()
        .map(|&index| {
            let (rel, record) = &records[index];
            (
                rel.clone(),
                extract_citations(&citation_re, &url_re, &record.body),
            )
        })
        .collect();

    // The distinct missing paths, resolved once per pass. A `file:` source is a
    // repo path too, so it joins the set: a missing source path resolves through
    // the same rename lookup, and is reported as a gone source rather than as a
    // stale citation.
    let mut missing: BTreeSet<String> = BTreeSet::new();
    for (_, paths) in &cited {
        for path in paths {
            if !root.join(path).exists() {
                missing.insert(path.clone());
            }
        }
    }
    for &index in &live {
        for path in file_source_paths(&records[index].1) {
            if !root.join(&path).exists() {
                missing.insert(path);
            }
        }
    }
    let state_path = root.join(STATE_REL_PATH);
    let mut state = load_state(&state_path);
    let (resolved, resolution_changed) = resolve_missing_paths(root, &missing, &mut state, git);

    // The project HEAD: the revision a "changed since written" count measures up
    // to, and part of the key every source answer is filed under. Read once per
    // pass, and only when some live record carries provenance — a corpus
    // without sources spawns no git at all.
    let head = if live.iter().any(|&index| has_provenance(&records[index].1)) {
        head_sha(root, git)
    } else {
        None
    };
    let mut state_changed = resolution_changed;

    // The per-record findings, plus the row stamp for each affected record.
    let mut stale_paths: Vec<StaleRecord> = Vec::new();
    let mut sources_gone: Vec<GoneSource> = Vec::new();
    let mut changes: Vec<ChangedSince> = Vec::new();
    let mut row_updates: Vec<(String, RowStamp)> = Vec::new();
    let mut earned: BTreeSet<String> = BTreeSet::new();
    for (&index, (rel, body_paths)) in live.iter().zip(&cited) {
        let record = &records[index].1;
        let moved: Vec<MovedPath> = body_paths
            .iter()
            .filter(|path| missing.contains(*path))
            .map(|path| MovedPath {
                from: path.clone(),
                to: resolved.get(path).cloned().flatten(),
            })
            .collect();
        let outcome = check_sources(
            root,
            &SourceQuery {
                rel,
                record,
                body_paths,
                resolved: &resolved,
                head: head.as_deref(),
            },
            &mut state,
            git,
        );
        state_changed |= outcome.cache_changed;
        if !moved.is_empty() {
            stale_paths.push(StaleRecord {
                rel_path: rel.clone(),
                moved: moved.clone(),
            });
        }
        if !outcome.gone.is_empty() {
            sources_gone.push(GoneSource {
                id: rel.clone(),
                title: record.title.clone(),
                sources: outcome.gone.clone(),
            });
        }
        if let Some(changed) = &outcome.changed {
            changes.push(ChangedSince {
                id: rel.clone(),
                title: record.title.clone(),
                commits: changed.commits,
                paths: changed.paths.clone(),
            });
        }
        let stamp = RowStamp {
            moved,
            sources_gone: outcome.gone,
            changed_since: outcome.changed,
        };
        if stamp.is_empty() {
            continue;
        }
        earned.insert(rel.clone());
        row_updates.push((knowledge_id(rel), stamp));
    }
    // The report and the search mark name the records whose code moved on most,
    // most commits first.
    changes.sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.id.cmp(&b.id)));
    // Source answers describe the live corpus only: a superseded or deleted
    // record's entry is dropped (the same reason its row is left alone).
    {
        let live_rels: BTreeSet<&str> =
            live.iter().map(|&index| records[index].0.as_str()).collect();
        let before = state.sources.len();
        state.sources.retain(|rel, _| live_rels.contains(rel.as_str()));
        state_changed |= state.sources.len() != before;
    }
    // A record that no longer earns a stamp loses it. A superseded record is
    // history: it is left exactly as it is.
    let superseded: BTreeSet<&str> = records
        .iter()
        .filter(|(_, record)| record.status == KnowledgeStatus::Superseded)
        .map(|(rel, _)| rel.as_str())
        .collect();
    for row in rows {
        let Some(rel) = row.data.get("rel_path").and_then(|value| value.as_str()) else {
            continue;
        };
        if earned.contains(rel) || superseded.contains(rel) {
            continue;
        }
        if [MOVED_PATHS_KEY, SOURCES_GONE_KEY, CHANGED_SINCE_KEY]
            .iter()
            .any(|key| row.data.get(*key).is_some())
        {
            row_updates.push((row.id.clone(), RowStamp::default()));
        }
    }

    // Wiki-links that resolve to nothing. Only real link shapes count here:
    // TOML array headers (`[[bin]]`, `[[patch.unused]]`) and word mentions
    // (`[[links]]`) look like links to `extract_links` but never name a record.
    let names = link_names(&records, rows);
    let mut unresolved: BTreeSet<(String, String)> = BTreeSet::new();
    for &index in &live {
        let (rel, record) = &records[index];
        for link in &record.links {
            if !looks_like_link_target(&link.target) {
                continue;
            }
            if !link_resolves(root, &knowledge_dir, &names, link) {
                unresolved.insert((rel.clone(), link.target.clone()));
            }
        }
    }
    let unresolved_links: Vec<UnresolvedLink> = unresolved
        .into_iter()
        .map(|(rel_path, target)| UnresolvedLink { rel_path, target })
        .collect();

    let duplicate_titles = duplicate_titles(rows);
    let constitution = measure_constitution(root);

    // Write the report only when its bytes change (a settled pass writes
    // nothing). The guard skips a project with no knowledge corpus at all:
    // this pass reports on knowledge records, it never creates the corpus.
    let report_path = root.join(REPORT_REL_PATH);
    let report_written = if knowledge_dir.is_dir() {
        write_if_changed(
            &report_path,
            &render_report(
                &stale_paths,
                &sources_gone,
                &changes,
                &unresolved_links,
                &duplicate_titles,
                &constitution,
            ),
        )
    } else {
        false
    };

    let cache_written = state_changed && write_state(&state_path, &state);

    Scan {
        report: HealthReport {
            stale_paths,
            sources_gone,
            changed_since: changes,
            unresolved_links,
            duplicate_titles,
            constitution,
            report_path,
            report_written,
            cache_written,
            rows_updated: 0,
        },
        row_updates,
    }
}

/// Every `.md` record in the corpus' four type dirs, as `(rel_path, record)`,
/// sorted by rel path so every downstream list is deterministic.
///
/// Shared with [`crate::memory::knowledge_index`], which renders the same
/// corpus as `.coding/knowledge/INDEX.md`.
pub(crate) fn read_corpus(knowledge_dir: &Path) -> Vec<(String, KnowledgeRecord)> {
    let mut records = Vec::new();
    for record_type in KNOWLEDGE_TYPES {
        let Some(dir_name) = knowledge::dir_for_record_type(record_type) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(knowledge_dir.join(dir_name)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            // Forward-slash rel path regardless of platform separators —
            // `parse_file` splits on '/'.
            let rel = format!("{dir_name}/{}", entry.file_name().to_string_lossy());
            if let Some(record) = knowledge::parse_file(&rel, &text) {
                records.push((rel, record));
            }
        }
    }
    records.sort_by(|a, b| a.0.cmp(&b.0));
    records
}

/// The repo paths one record body cites, sorted and deduped.
///
/// Shared with [`crate::memory::knowledge_index`]: the generated INDEX.md's
/// area rule is the same citation rule this pass checks against the repo.
pub(crate) fn extract_citations(citation_re: &Regex, url_re: &Regex, body: &str) -> Vec<String> {
    let without_urls = url_re.replace_all(body, " ");
    let text = strip_links(&without_urls);
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for capture in citation_re.captures_iter(&text) {
        if let Some(path) = capture.get(1) {
            paths.insert(path.as_str().to_string());
        }
    }
    paths.into_iter().collect()
}

/// Replace every `[[target]]` span with spaces, so a wiki-link target is never
/// also read as a citation (links have their own check).
fn strip_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        match tail.find("]]") {
            Some(end) => {
                out.push_str(&" ".repeat(end + 2));
                rest = &tail[end + 2..];
            }
            None => {
                out.push_str(tail);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Resolve every missing path, through the cache when it still holds, through
/// git otherwise. Returns the resolution map and whether the cache changed —
/// the caller writes the state once, after the source checks have added their
/// answers.
fn resolve_missing_paths(
    root: &Path,
    missing: &BTreeSet<String>,
    state: &mut HealthState,
    git: &dyn GitProbe,
) -> (BTreeMap<String, Option<String>>, bool) {
    let mut changed = false;
    let mut resolved = BTreeMap::new();
    // One git failure ends the lookups for this pass: a non-git project must
    // not spawn once per path on every open, and a transient failure must not
    // be cached as "gone".
    let mut git_failed = false;
    for path in missing {
        match state.resolved.get(path) {
            // A cached new home holds while it still exists on disk.
            Some(Some(to)) if root.join(to).exists() => {
                resolved.insert(path.clone(), Some(to.clone()));
                continue;
            }
            // A cached "gone" is final: git history only grows.
            Some(None) => {
                resolved.insert(path.clone(), None);
                continue;
            }
            // Uncached, or the cached home has vanished: resolve again.
            _ => {}
        }
        if git_failed {
            // Unknown for this pass — reported gone, never cached: the next
            // pass tries again.
            resolved.insert(path.clone(), None);
            continue;
        }
        match resolve_missing(root, git, path) {
            Resolved::Answered(to) => {
                if state.resolved.get(path) != Some(&to) {
                    state.resolved.insert(path.clone(), to.clone());
                    changed = true;
                }
                resolved.insert(path.clone(), to);
            }
            Resolved::Failed => {
                git_failed = true;
                resolved.insert(path.clone(), None);
            }
        }
    }
    (resolved, changed)
}

/// One rename lookup's answer. A git failure is [`Resolved::Failed`], never
/// "gone": an unknown path must not be cached as a dead end for every later
/// pass.
enum Resolved {
    /// The path's new home, or `None` when it was deleted outright.
    Answered(Option<String>),
    /// Git could not answer (binary missing, a lock, a timeout, not a repo).
    Failed,
}

/// Follow one missing path to its new home: the commit that deleted it, then
/// that commit's rename entry. A chain (`a → b → c`) is followed up to
/// [`MAX_RENAME_HOPS`]. `Answered(None)` means gone; [`Resolved::Failed`] means
/// git could not answer.
fn resolve_missing(root: &Path, git: &dyn GitProbe, path: &str) -> Resolved {
    let mut current = path.to_string();
    for _ in 0..MAX_RENAME_HOPS {
        if root.join(&current).exists() {
            return Resolved::Answered(Some(current));
        }
        let deleted = match git.run(
            root,
            &["log", "-1", "--diff-filter=D", "--format=%H", "--", &current],
        ) {
            Ok(output) => output,
            Err(_) => return Resolved::Failed,
        };
        let commit = deleted.trim();
        if commit.is_empty() {
            return Resolved::Answered(None);
        }
        let diff = match git.run(
            root,
            &[
                "diff-tree",
                "-r",
                "-M",
                "--name-status",
                "--no-commit-id",
                commit,
            ],
        ) {
            Ok(output) => output,
            Err(_) => return Resolved::Failed,
        };
        match rename_target(&diff, &current) {
            Some(next) => current = next,
            None => return Resolved::Answered(None),
        }
    }
    Resolved::Answered(root.join(&current).exists().then_some(current))
}

/// The `to` side of the rename entry for `from` in a `--name-status` diff.
fn rename_target(diff: &str, from: &str) -> Option<String> {
    for line in diff.lines() {
        let mut fields = line.split('\t');
        let Some(status) = fields.next() else {
            continue;
        };
        if !status.starts_with('R') {
            continue;
        }
        let (Some(old), Some(new)) = (fields.next(), fields.next()) else {
            continue;
        };
        if old == from {
            return Some(new.to_string());
        }
    }
    None
}

/// The cache's on-disk shape.
#[derive(Debug, Default, Serialize, Deserialize)]
struct HealthState {
    /// [`STATE_VERSION`]; a different shape is discarded, never migrated.
    version: u32,
    /// Cited path → its resolution (`null` = gone).
    resolved: BTreeMap<String, Option<String>>,
    /// Knowledge record (rel path) → the git answers its sources earned, valid
    /// while the record's write-time commit, HEAD and source list are all
    /// unchanged (plan 466cf90e). `#[serde(default)]` so a state file written
    /// before this field existed still loads.
    #[serde(default)]
    sources: BTreeMap<String, CachedSources>,
}

/// One record's cached git answers, plus the key they hold under.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct CachedSources {
    /// The record's write-time commit, `""` when it has none.
    #[serde(default)]
    commit: String,
    /// The project HEAD the answers were computed at.
    #[serde(default)]
    head: String,
    /// The record's sources, joined with `'\n'`.
    #[serde(default)]
    sources: String,
    /// The `commit:`/`test:` sources git found gone, in the record's order.
    #[serde(default)]
    gone: Vec<String>,
    /// Commits touching the cited paths since `commit`.
    #[serde(default)]
    changed_commits: usize,
    /// The cited paths those commits touched.
    #[serde(default)]
    changed_paths: Vec<String>,
}

impl CachedSources {
    /// Whether this answer still holds for `(commit, head, sources)`.
    fn matches(&self, commit: &str, head: Option<&str>, sources: &str) -> bool {
        self.commit == commit
            && self.head == head.unwrap_or_default()
            && self.sources == sources
    }
}

/// Load the rename cache; anything missing, unreadable or from another shape
/// starts empty — the cache is an optimization, never a dependency.
fn load_state(path: &Path) -> HealthState {
    let parsed = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<HealthState>(&text).ok());
    match parsed {
        Some(state) if state.version == STATE_VERSION => state,
        _ => HealthState {
            version: STATE_VERSION,
            resolved: BTreeMap::new(),
            sources: BTreeMap::new(),
        },
    }
}

/// Persist the rename cache when it changed.
fn write_state(path: &Path, state: &HealthState) -> bool {
    let Ok(text) = serde_json::to_string_pretty(state) else {
        return false;
    };
    write_if_changed(path, &(text + "\n"))
}

/// Write `text` to `path` only when the file's bytes differ; `true` when the
/// file was written. A write failure is a no-op, never an error: the pass is
/// advisory, and the next open retries.
fn write_if_changed(path: &Path, text: &str) -> bool {
    if std::fs::read_to_string(path).ok().as_deref() == Some(text) {
        return false;
    }
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    std::fs::write(path, text).is_ok()
}


/// Whether a `[[target]]` is a real link shape for the health check: a path
/// (`decision/…`, `src/…`) or a bare knowledge slug (`2026-08-23-…`). TOML
/// array headers (`[[bin]]`, `[[patch.unused]]`) and word mentions
/// (`[[links]]`) are not links — `extract_links` cannot tell them apart, so
/// the check filters here. `extract_links` itself is left alone: its output
/// feeds the row data the wiki-link surface resolves.
fn looks_like_link_target(target: &str) -> bool {
    let target = target.trim();
    target.contains('/') || starts_with_date(target)
}

/// `YYYY-MM-DD-…` — a bare knowledge slug.
fn starts_with_date(target: &str) -> bool {
    let bytes = target.as_bytes();
    bytes.len() >= 11
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && bytes[10] == b'-'
}

/// The names a `[[link]]` may match by name alone: every knowledge file stem
/// and every live record title, lowercased.
fn link_names(records: &[(String, KnowledgeRecord)], rows: &[Memory]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (_, record) in records {
        names.insert(record.slug.to_lowercase());
        names.insert(normalize_title(&record.title));
    }
    for row in rows {
        if row.superseded_by.is_some() || row.quarantined.is_some() {
            continue;
        }
        let bare = bare_title(&row.title);
        let normalized = normalize_title(&bare);
        if !normalized.is_empty() {
            names.insert(normalized);
        }
    }
    names
}

/// Whether one link points at something that exists.
fn link_resolves(
    root: &Path,
    knowledge_dir: &Path,
    names: &BTreeSet<String>,
    link: &KnowledgeLink,
) -> bool {
    let target = link.target.trim();
    if target.is_empty() {
        return true;
    }
    let named =
        |name: &str| names.contains(&name.to_lowercase()) || names.contains(&normalize_title(name));
    match link.kind {
        KnowledgeLinkKind::Knowledge => {
            knowledge_dir.join(format!("{target}.md")).is_file()
                || target
                    .split_once('/')
                    .is_some_and(|(_, slug)| named(slug))
        }
        KnowledgeLinkKind::Plan => {
            let id = target.strip_prefix("plan/").unwrap_or(target);
            root.join(".coding/plans").join(format!("{id}.md")).is_file() || named(id)
        }
        KnowledgeLinkKind::Review => {
            let stem = target.strip_prefix("review/").unwrap_or(target);
            root.join(".coding/reviews")
                .join(format!("{stem}.md"))
                .is_file()
                || named(stem)
        }
        KnowledgeLinkKind::File => root.join(target).exists() || named(target),
        KnowledgeLinkKind::Other => named(target),
    }
}

/// Live typed semantic records grouped by record type and normalized title.
///
/// Only the authored knowledge classes (SPEC / DECISION / BUG / HOW) are
/// listed: plan and review digests are generated from files nobody can
/// supersede, and on the live store they made 141 of 143 groups — enough to
/// hide the one real collision.
fn duplicate_titles(rows: &[Memory]) -> Vec<DuplicateTitle> {
    let mut groups: BTreeMap<(String, String), Vec<(String, String)>> = BTreeMap::new();
    for row in rows {
        if row.tier != MemoryTier::Semantic
            || !matches!(
                row.record_type,
                MemoryRecordType::Spec
                    | MemoryRecordType::Decision
                    | MemoryRecordType::Bug
                    | MemoryRecordType::How
            )
        {
            continue;
        }
        if row.superseded_by.is_some() || row.quarantined.is_some() {
            continue;
        }
        let bare = bare_title(&row.title);
        let key = normalize_title(&bare);
        if key.is_empty() {
            continue;
        }
        let place = row
            .data
            .get("rel_path")
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("id {}", row.id));
        groups
            .entry((row.record_type.as_str().to_string(), key))
            .or_default()
            .push((place, bare));
    }
    let mut out = Vec::new();
    for ((record_type, _), mut members) in groups {
        if members.len() < 2 {
            continue;
        }
        members.sort();
        let Some(record_type) = MemoryRecordType::from_str_opt(&record_type) else {
            continue;
        };
        out.push(DuplicateTitle {
            record_type,
            title: members[0].1.clone(),
            records: members.into_iter().map(|(place, _)| place).collect(),
        });
    }
    out
}

/// The title without its typed prefix (`"BUG: crash"` → `"crash"`).
///
/// `pub(crate)` for the digest sweep in `integrity.rs`, which groups plan and
/// review digests by the same bare title the health report uses.
pub(crate) fn bare_title(title: &str) -> String {
    for prefix in ["SPEC:", "DECISION:", "BUG:", "PLAN:", "HOW:", "REVIEW:"] {
        if let Some(rest) = title.strip_prefix(prefix) {
            return rest.trim().to_string();
        }
    }
    title.trim().to_string()
}

/// Lowercase; every run of non-alphanumeric characters collapses to one space;
/// trimmed. `"BUG:  Same  crash!"` and `"bug: same crash"` normalize alike.
///
/// `pub(crate)` for the digest sweep in `integrity.rs`, so a twin is matched
/// exactly as the health report matches duplicate titles.
pub(crate) fn normalize_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut pending_space = false;
    for ch in title.chars() {
        if ch.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        } else {
            pending_space = true;
        }
    }
    out
}

/// `agent.md`'s size, raw and as each workflow scope loads it.
fn measure_constitution(root: &Path) -> ConstitutionSize {
    let Ok(raw_text) = std::fs::read_to_string(root.join("agent.md")) else {
        return ConstitutionSize::default();
    };
    let constitution = Constitution {
        global: String::new(),
        project: raw_text.clone(),
    };
    let scoped = |scope: ConstitutionScope| {
        let text = constitution.scoped(scope).project;
        Size {
            lines: text.lines().count(),
            bytes: text.len(),
        }
    };
    ConstitutionSize {
        present: true,
        raw: Size {
            lines: raw_text.lines().count(),
            bytes: raw_text.len(),
        },
        classic: scoped(ConstitutionScope::Classic),
        team: scoped(ConstitutionScope::Team),
    }
}

/// The report's full text — deterministic: no timestamp, no commit, every list
/// sorted, so unchanged findings produce identical bytes.
fn render_report(
    stale_paths: &[StaleRecord],
    sources_gone: &[GoneSource],
    changed_since: &[ChangedSince],
    unresolved_links: &[UnresolvedLink],
    duplicate_titles: &[DuplicateTitle],
    constitution: &ConstitutionSize,
) -> String {
    let mut out = String::new();
    out.push_str(REPORT_HEADER);
    out.push_str("\n\n# Memory health\n\n");
    out.push_str(&format!(
        "- {} records cite missing paths\n",
        stale_paths.len()
    ));
    out.push_str(&format!(
        "- {} records whose sources are gone\n",
        sources_gone.len()
    ));
    out.push_str(&format!(
        "- {} records changed since written\n",
        changed_since.len()
    ));
    out.push_str(&format!("- {} unresolved links\n", unresolved_links.len()));
    out.push_str(&format!(
        "- {} duplicate titles\n",
        duplicate_titles.len()
    ));
    out.push_str(&render_constitution_counts(constitution));

    out.push_str("\n## Stale paths\n\n");
    if stale_paths.is_empty() {
        out.push_str("none\n");
    }
    for record in stale_paths {
        out.push_str(&format!("- `{}`\n", record.rel_path));
        for moved in &record.moved {
            match &moved.to {
                Some(to) => out.push_str(&format!("  - `{}` -> `{to}`\n", moved.from)),
                None => out.push_str(&format!("  - `{}` gone\n", moved.from)),
            }
        }
    }

    out.push_str("\n## Records whose sources are gone\n\n");
    if sources_gone.is_empty() {
        out.push_str("none\n");
    }
    for record in sources_gone.iter().take(REPORT_MAX_RECORDS) {
        let sources: Vec<String> = record.sources.iter().map(|s| format!("`{s}`")).collect();
        out.push_str(&format!(
            "- `{}` \"{}\": {}\n",
            record.id,
            record.title,
            sources.join(", ")
        ));
    }
    if sources_gone.len() > REPORT_MAX_RECORDS {
        out.push_str(&format!(
            "- … and {} more\n",
            sources_gone.len() - REPORT_MAX_RECORDS
        ));
    }

    out.push_str("\n## Records whose cited files changed since they were written\n\n");
    if changed_since.is_empty() {
        out.push_str("none\n");
    }
    for record in changed_since.iter().take(REPORT_MAX_RECORDS) {
        let noun = if record.commits == 1 { "commit" } else { "commits" };
        let paths: Vec<String> = record.paths.iter().map(|p| format!("`{p}`")).collect();
        out.push_str(&format!(
            "- `{}` \"{}\": {} {} to {}\n",
            record.id,
            record.title,
            record.commits,
            noun,
            paths.join(", ")
        ));
    }
    if changed_since.len() > REPORT_MAX_RECORDS {
        out.push_str(&format!(
            "- … and {} more\n",
            changed_since.len() - REPORT_MAX_RECORDS
        ));
    }

    out.push_str("\n## Unresolved links\n\n");
    if unresolved_links.is_empty() {
        out.push_str("none\n");
    }
    for link in unresolved_links {
        out.push_str(&format!(
            "- `{}`: `[[{}]]`\n",
            link.rel_path, link.target
        ));
    }

    out.push_str("\n## Duplicate titles\n\n");
    if duplicate_titles.is_empty() {
        out.push_str("none\n");
    }
    for group in duplicate_titles {
        out.push_str(&format!(
            "- {} \"{}\" — {} live records ({})\n",
            group.record_type.as_str().to_uppercase(),
            group.title,
            group.records.len(),
            group.records.join(", ")
        ));
    }

    out.push_str("\n## agent.md size\n\n");
    if !constitution.present {
        out.push_str("absent\n");
    } else {
        out.push_str(&format!(
            "- raw: {} lines, {} KB\n",
            constitution.raw.lines,
            kb(constitution.raw.bytes)
        ));
        out.push_str(&render_constitution_scope("classic", &constitution.classic));
        out.push_str(&render_constitution_scope("team", &constitution.team));
    }
    out
}

/// The counts line for `agent.md` in the report's summary block.
fn render_constitution_counts(constitution: &ConstitutionSize) -> String {
    if !constitution.present {
        return "- agent.md: absent\n".to_string();
    }
    let over: Vec<&str> = [("classic", constitution.classic), ("team", constitution.team)]
        .iter()
        .filter(|(_, size)| size.over_budget())
        .map(|(name, _)| *name)
        .collect();
    let verdict = if over.is_empty() {
        "within budget".to_string()
    } else {
        format!("over budget: {}", over.join(", "))
    };
    format!(
        "- agent.md: {} lines / {} KB (classic), {} lines / {} KB (team) — {verdict}\n",
        constitution.classic.lines,
        kb(constitution.classic.bytes),
        constitution.team.lines,
        kb(constitution.team.bytes)
    )
}

/// One scoped `agent.md` line in the report's size section.
fn render_constitution_scope(name: &str, size: &Size) -> String {
    let verdict = if size.over_budget() {
        "over budget"
    } else {
        "within budget"
    };
    format!(
        "- {name}: {} lines, {} KB — {verdict} ({} lines / {} KB)\n",
        size.lines,
        kb(size.bytes),
        CONSTITUTION_MAX_LINES,
        kb(CONSTITUTION_MAX_BYTES)
    )
}

/// Bytes as a one-decimal kilobyte figure (`25.0 KB`).
fn kb(bytes: usize) -> String {
    format!("{:.1}", bytes as f64 / 1024.0)
}

/// The `data` JSON with every stamp the pass writes for one record —
/// [`MOVED_PATHS_KEY`], [`SOURCES_GONE_KEY`], [`CHANGED_SINCE_KEY`], each removed
/// when its stamp is empty — or `None` when the stored value already matches: an
/// unchanged row is never rewritten.
fn merge_row_stamps(data: &serde_json::Value, stamp: &RowStamp) -> Option<serde_json::Value> {
    let mut map = match data {
        serde_json::Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    let mut changed = false;
    if stamp.moved.is_empty() {
        changed |= map.remove(MOVED_PATHS_KEY).is_some();
    } else {
        let value = serde_json::to_value(&stamp.moved).ok()?;
        if map.get(MOVED_PATHS_KEY) != Some(&value) {
            map.insert(MOVED_PATHS_KEY.to_string(), value);
            changed = true;
        }
    }
    if stamp.sources_gone.is_empty() {
        changed |= map.remove(SOURCES_GONE_KEY).is_some();
    } else {
        let value = serde_json::to_value(&stamp.sources_gone).ok()?;
        if map.get(SOURCES_GONE_KEY) != Some(&value) {
            map.insert(SOURCES_GONE_KEY.to_string(), value);
            changed = true;
        }
    }
    match &stamp.changed_since {
        None => changed |= map.remove(CHANGED_SINCE_KEY).is_some(),
        Some(changed_since) => {
            let value = serde_json::to_value(changed_since).ok()?;
            if map.get(CHANGED_SINCE_KEY) != Some(&value) {
                map.insert(CHANGED_SINCE_KEY.to_string(), value);
                changed = true;
            }
        }
    }
    changed.then_some(serde_json::Value::Object(map))
}

/// The indexer's fresh metadata `data` carrying the row's existing pass stamps
/// over — the reconcile-safe form of a knowledge row's metadata (plan 373dec00
/// step 13, extended by plan 466cf90e).
///
/// Both reconcile paths re-assert a knowledge row's `data` from its FILE (a full
/// [`crate::memory::indexer::index_derived`] run when the corpus changed, and the
/// targeted reindex on every knowledge write). That fresh value knows nothing
/// about the stamps this pass writes, so without this carry-over a routine
/// reconcile — which happens on any open whose corpus moved — would silently
/// erase them. Only the pass' own keys ([`MOVED_PATHS_KEY`],
/// [`SOURCES_GONE_KEY`], [`CHANGED_SINCE_KEY`]) are inherited: `links`,
/// `rel_path` and the rest always come from the file, which is their truth. The
/// name is historical and kept for its callers — it carries every stamp the pass
/// writes now — and the pass itself ([`merge_row_stamps`]) stays the one writer
/// that sets or removes them.
pub(crate) fn keep_moved_paths(
    fresh: &serde_json::Value,
    existing: &serde_json::Value,
) -> serde_json::Value {
    let carried: Vec<(&str, &serde_json::Value)> = [MOVED_PATHS_KEY, SOURCES_GONE_KEY, CHANGED_SINCE_KEY]
        .iter()
        .filter_map(|key| existing.get(*key).map(|value| (*key, value)))
        .collect();
    if carried.is_empty() {
        return fresh.clone();
    }
    match fresh {
        serde_json::Value::Object(map) => {
            let mut merged = map.clone();
            for (key, value) in carried {
                merged.insert(key.to_string(), value.clone());
            }
            serde_json::Value::Object(merged)
        }
        // A non-object fresh value cannot carry the keys; the fresh value
        // stands (the next pass re-stamps it if the record still earns them).
        other => other.clone(),
    }
}

/// Whether a record carries anything the source checks can read.
fn has_provenance(record: &KnowledgeRecord) -> bool {
    !record.sources.is_empty() || record.commit.is_some()
}

/// The repo paths a record's `file:` sources name, without any `:line` suffix.
fn file_source_paths(record: &KnowledgeRecord) -> Vec<String> {
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for source in &record.sources {
        if let Some(value) = source.strip_prefix("file:") {
            let path = strip_line_suffix(value);
            if !path.is_empty() {
                paths.insert(path.to_string());
            }
        }
    }
    paths.into_iter().collect()
}

/// `src/a.rs:12` → `src/a.rs`: a `file:` source may name a line in the file.
fn strip_line_suffix(value: &str) -> &str {
    match value.rsplit_once(':') {
        Some((path, line)) if !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit()) => path,
        _ => value,
    }
}

/// The paths whose history a record's "changed since written" count covers: its
/// `file:` sources plus the repo paths its body cites, deduplicated and sorted.
fn changed_paths(record: &KnowledgeRecord, body_paths: &[String]) -> Vec<String> {
    let mut paths: BTreeSet<String> = body_paths.iter().cloned().collect();
    for path in file_source_paths(record) {
        paths.insert(path);
    }
    paths.into_iter().collect()
}

/// Whether a source naming something on disk (`file:`, `plan:`, `review:`) still
/// exists; `None` for the forms git answers (`commit:`, `test:`) and for
/// `transcript:`, which is never checked — the index it names may have been
/// pruned, so absence there proves nothing.
fn on_disk_source_exists(root: &Path, source: &str) -> Option<bool> {
    if let Some(value) = source.strip_prefix("file:") {
        return Some(root.join(strip_line_suffix(value)).exists());
    }
    if let Some(value) = source.strip_prefix("plan:") {
        let stem = value.trim().trim_end_matches(".md");
        return Some(root.join(PLANS_REL_DIR).join(format!("{stem}.md")).exists());
    }
    if let Some(value) = source.strip_prefix("review:") {
        return Some(review_source_exists(root, value.trim()));
    }
    None
}

/// Whether a `review:<path>` source still exists: the path as written
/// (repo-relative), or — for a bare file name or stem — under
/// `.coding/reviews/`.
fn review_source_exists(root: &Path, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if root.join(value).exists() {
        return true;
    }
    if value.contains('/') || value.contains('\\') {
        return false;
    }
    let reviews = root.join(REVIEWS_REL_DIR);
    reviews.join(value).exists() || reviews.join(format!("{value}.md")).exists()
}

/// The project's HEAD sha, or `None` when git cannot answer — not a repository,
/// no commit yet, a broken run. Never a failure of the pass.
fn head_sha(root: &Path, git: &dyn GitProbe) -> Option<String> {
    let status = git
        .run_status(root, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .ok()?;
    if status.code != Some(0) {
        return None;
    }
    let sha = status.stdout.trim();
    (!sha.is_empty()).then(|| sha.to_string())
}

/// `git rev-parse --verify --quiet <sha>^{commit}`: `Ok(true)` when the commit
/// is in the repository, `Ok(false)` when git answered "no such commit", `Err`
/// when git could not answer at all.
///
/// The design names `git cat-file -e`, which exits 128 both for a missing object
/// and for a broken repository — it cannot tell a gone source from a git
/// failure, and the spec forbids reporting the second as the first. `rev-parse
/// --verify --quiet` answers a clean 1 for "no such commit".
fn git_commit_exists(
    git: &dyn GitProbe,
    root: &Path,
    sha: &str,
) -> std::result::Result<bool, String> {
    let object = format!("{sha}^{{commit}}");
    let status = git.run_status(root, &["rev-parse", "--verify", "--quiet", &object])?;
    match status.code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        code => Err(format!("git rev-parse --verify exited with {code:?}")),
    }
}

/// `git grep -q -w -F -- <name>` over the tracked files: `Ok(true)` when the
/// whole word appears, `Ok(false)` when git answered "no such word" (exit 1).
///
/// `.coding/` is excluded: a record's own front matter spells its `test:`
/// source out (`sources = ["test:foo"]`), and plans, reviews and the generated
/// report quote the same names — searched as evidence that a test still exists,
/// they would make every committed record vouch for itself.
fn git_word_tracked(
    git: &dyn GitProbe,
    root: &Path,
    name: &str,
) -> std::result::Result<bool, String> {
    let status = git.run_status(
        root,
        &["grep", "-q", "-w", "-F", "--", name, "--", ".", ":(exclude).coding"],
    )?;
    match status.code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        code => Err(format!("git grep exited with {code:?}")),
    }
}

/// `git rev-list --count <since>..<head> -- <paths>`: how many commits touched
/// any of `paths` since `since`.
fn git_commits_since(
    git: &dyn GitProbe,
    root: &Path,
    since: &str,
    head: &str,
    paths: &[String],
) -> std::result::Result<usize, String> {
    let range = format!("{since}..{head}");
    let mut args: Vec<&str> = vec!["rev-list", "--count", &range, "--"];
    args.extend(paths.iter().map(String::as_str));
    let status = git.run_status(root, &args)?;
    match status.code {
        Some(0) => status
            .stdout
            .trim()
            .parse::<usize>()
            .map_err(|e| format!("git rev-list --count printed {:?}: {e}", status.stdout.trim())),
        code => Err(format!("git rev-list --count exited with {code:?}")),
    }
}

/// `git diff --name-only <since> <head> -- <paths>`: which of `paths` differ
/// between the commit the record was written against and HEAD.
fn git_changed_paths(
    git: &dyn GitProbe,
    root: &Path,
    since: &str,
    head: &str,
    paths: &[String],
) -> std::result::Result<Vec<String>, String> {
    let mut args: Vec<&str> = vec!["diff", "--name-only", since, head, "--"];
    args.extend(paths.iter().map(String::as_str));
    let status = git.run_status(root, &args)?;
    if status.code != Some(0) {
        return Err(format!("git diff --name-only exited with {:?}", status.code));
    }
    let mut changed: BTreeSet<String> = BTreeSet::new();
    for line in status.stdout.lines() {
        let path = line.trim();
        if !path.is_empty() {
            changed.insert(path.to_string());
        }
    }
    Ok(changed.into_iter().collect())
}

/// One record's inputs to the source check, gathered so the check reads as one
/// question instead of eight arguments.
struct SourceQuery<'a> {
    /// The record's path relative to the knowledge root — its cache key.
    rel: &'a str,
    /// The record whose sources and write-time commit are checked.
    record: &'a KnowledgeRecord,
    /// The repo paths the record's body cites.
    body_paths: &'a [String],
    /// The rename resolutions this pass computed.
    resolved: &'a BTreeMap<String, Option<String>>,
    /// The project HEAD, `None` when git could not answer.
    head: Option<&'a str>,
}

/// Check one live record's sources and its "changed since written" count,
/// reusing the cached answers when the record's write-time commit, HEAD and
/// source list are all unchanged — so a settled HEAD runs no per-record git.
///
/// A git failure reports nothing gone, changes nothing, and drops the record's
/// cached answer so the next pass asks again.
fn check_sources(
    root: &Path,
    query: &SourceQuery<'_>,
    state: &mut HealthState,
    git: &dyn GitProbe,
) -> SourceOutcome {
    let SourceQuery {
        rel,
        record,
        body_paths,
        resolved,
        head,
    } = *query;
    let mut outcome = SourceOutcome::default();
    if !has_provenance(record) {
        // Nothing to check and nothing to cache: an entry left by an older
        // version of this record is dropped.
        outcome.cache_changed = state.sources.remove(rel).is_some();
        return outcome;
    }
    let commit = record.commit.clone().unwrap_or_default();
    let sources_key = record.sources.join("\n");
    let cached = state
        .sources
        .get(rel)
        .filter(|entry| entry.matches(&commit, head, &sources_key))
        .cloned();

    let mut git_gone: BTreeSet<String> = BTreeSet::new();
    let mut changed: Option<ChangedStamp> = None;
    match &cached {
        Some(entry) => {
            git_gone = entry.gone.iter().cloned().collect();
            if entry.changed_commits > 0 {
                changed = Some(ChangedStamp {
                    commits: entry.changed_commits,
                    paths: entry.changed_paths.clone(),
                });
            }
        }
        None => {
            let mut failed = false;
            for source in &record.sources {
                if let Some(sha) = source.strip_prefix("commit:") {
                    match git_commit_exists(git, root, sha) {
                        Ok(true) => {}
                        Ok(false) => {
                            git_gone.insert(source.clone());
                        }
                        Err(_) => failed = true,
                    }
                } else if let Some(name) = source.strip_prefix("test:") {
                    match git_word_tracked(git, root, name) {
                        Ok(true) => {}
                        Ok(false) => {
                            git_gone.insert(source.clone());
                        }
                        Err(_) => failed = true,
                    }
                }
            }
            if record.commit.is_some() {
                let paths = changed_paths(record, body_paths);
                if !paths.is_empty() {
                    match head {
                        // Without HEAD there is no "since" to count to: a git
                        // failure, never "nothing changed".
                        None => failed = true,
                        Some(head) => match git_commits_since(git, root, &commit, head, &paths) {
                            Ok(0) => {}
                            Ok(commits) => match git_changed_paths(git, root, &commit, head, &paths) {
                                // The count found commits the tree diff did not
                                // name (a path deleted and re-added, say): report
                                // the cited paths rather than an empty list.
                                Ok(named) if !named.is_empty() => {
                                    changed = Some(ChangedStamp {
                                        commits,
                                        paths: named,
                                    });
                                }
                                Ok(_) => changed = Some(ChangedStamp { commits, paths }),
                                Err(_) => failed = true,
                            },
                            Err(_) => failed = true,
                        },
                    }
                }
            }
            if failed {
                outcome.cache_changed = state.sources.remove(rel).is_some();
                return outcome;
            }
            let entry = CachedSources {
                commit: commit.clone(),
                head: head.unwrap_or_default().to_string(),
                sources: sources_key,
                gone: record
                    .sources
                    .iter()
                    .filter(|source| git_gone.contains(*source))
                    .cloned()
                    .collect(),
                changed_commits: changed.as_ref().map(|stamp| stamp.commits).unwrap_or(0),
                changed_paths: changed
                    .as_ref()
                    .map(|stamp| stamp.paths.clone())
                    .unwrap_or_default(),
            };
            if state.sources.get(rel) != Some(&entry) {
                state.sources.insert(rel.to_string(), entry);
                outcome.cache_changed = true;
            }
        }
    }

    // The on-disk half: one `stat` per source, never cached (a file can vanish
    // without a commit).
    for source in &record.sources {
        let gone = match on_disk_source_exists(root, source) {
            Some(exists) => !exists,
            None => git_gone.contains(source),
        };
        if !gone {
            continue;
        }
        // A missing `file:` source whose path git followed through a rename is
        // reported with its new home.
        if let Some(value) = source.strip_prefix("file:") {
            let path = strip_line_suffix(value);
            if let Some(Some(to)) = resolved.get(path) {
                outcome.gone.push(format!("file:{path} -> {to}"));
                continue;
            }
        }
        outcome.gone.push(source.clone());
    }
    outcome.changed = changed;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::embedder::HashEmbedder;
    use crate::memory::types::MemoryClass;
    use crate::memory::MemoryStore;
    use crate::tool::memory::retrieval::MemorySearchTool;
    use crate::tool::Tool;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_store() -> Arc<dyn MemoryStoreTrait> {
        let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap())
    }

    /// A git probe that counts the spawns it forwards — the observable behind
    /// `a_second_pass_with_nothing_changed_spawns_no_git_and_writes_nothing`.
    struct CountingGit {
        calls: AtomicUsize,
    }

    impl CountingGit {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl GitProbe for CountingGit {
        fn run(&self, root: &Path, args: &[&str]) -> std::result::Result<String, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            RealGit.run(root, args)
        }

        fn run_status(
            &self,
            root: &Path,
            args: &[&str],
        ) -> std::result::Result<GitStatus, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            RealGit.run_status(root, args)
        }
    }

    /// A scratch project: a real git repo plus `.coding/knowledge/<type>/`.
    struct Project {
        dir: tempfile::TempDir,
    }

    impl Project {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("temp project");
            for sub in ["spec", "decision", "bug", "how"] {
                std::fs::create_dir_all(
                    dir.path().join(".coding").join("knowledge").join(sub),
                )
                .unwrap();
            }
            let project = Self { dir };
            project.git(&["init", "--quiet"]);
            project.git(&["config", "user.name", "Test"]);
            project.git(&["config", "user.email", "test@example.com"]);
            project.write("README.md", "# project\n");
            project.commit_all("base");
            project
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        /// Run git in the project; panics on failure (the tests own the repo).
        fn git(&self, args: &[&str]) {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(self.root())
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn commit_all(&self, message: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "--quiet", "-m", message]);
        }

        fn write(&self, rel: &str, text: &str) {
            let path = self.root().join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, text).unwrap();
        }

        /// Write one knowledge record and return its rel path.
        fn record(&self, rel: &str, title: &str, body: &str) -> String {
            let text = format!("+++\ntitle = \"{title}\"\n+++\n\n{body}\n");
            self.write(&format!(".coding/knowledge/{rel}"), &text);
            rel.to_string()
        }

        /// Write one knowledge record whose front matter also carries
        /// `sources` and the write-time `commit` (plan 466cf90e).
        fn record_with_provenance(
            &self,
            rel: &str,
            title: &str,
            sources: &[&str],
            commit: Option<&str>,
            body: &str,
        ) -> String {
            let mut text = format!("+++\ntitle = \"{title}\"\n");
            if !sources.is_empty() {
                let list: Vec<String> = sources.iter().map(|s| format!("\"{s}\"")).collect();
                text.push_str(&format!("sources = [{}]\n", list.join(", ")));
            }
            if let Some(commit) = commit {
                text.push_str(&format!("commit = \"{commit}\"\n"));
            }
            text.push_str(&format!("+++\n\n{body}\n"));
            self.write(&format!(".coding/knowledge/{rel}"), &text);
            rel.to_string()
        }

        /// The repository's current HEAD sha.
        fn head(&self) -> String {
            let out = std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(self.root())
                .output()
                .expect("git runs");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }

        /// Seed the derived row the indexer would build for a knowledge file.
        async fn seed_row(&self, store: &Arc<dyn MemoryStoreTrait>, rel: &str, title: &str) {
            let mut memory = Memory::new(
                MemoryTier::Semantic,
                title,
                format!("detail for {title}"),
                1_700_000_000,
            );
            memory.id = knowledge_id(rel);
            memory.record_class = MemoryClass::Derived;
            memory.record_type = MemoryRecordType::from_title(title);
            memory.data = json!({"kind": "knowledge", "rel_path": rel, "links": []});
            store.write(memory).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_renamed_path_reports_its_new_home() {
        let project = Project::new();
        let store = make_store();

        // A single rename: src/old.rs -> src/new.rs.
        project.write("src/old.rs", "fn old() {}\n");
        project.commit_all("add src/old.rs");
        project.git(&["mv", "src/old.rs", "src/new.rs"]);
        project.commit_all("rename old to new");

        // A rename chain: src/a.rs -> src/b.rs -> src/c.rs.
        project.write("src/a.rs", "fn a() {}\n");
        project.commit_all("add src/a.rs");
        project.git(&["mv", "src/a.rs", "src/b.rs"]);
        project.commit_all("rename a to b");
        project.git(&["mv", "src/b.rs", "src/c.rs"]);
        project.commit_all("rename b to c");

        let rel = project.record(
            "decision/2026-11-08-rename.md",
            "renamed paths",
            "Both live in `src/old.rs` and `src/a.rs` today.",
        );
        project
            .seed_row(&store, &rel, "DECISION: renamed paths")
            .await;

        let report = run(store.as_ref(), project.root()).await.expect("health pass");
        assert_eq!(report.stale_paths.len(), 1, "{report:?}");
        assert_eq!(report.stale_paths[0].rel_path, rel);
        assert_eq!(
            report.stale_paths[0].moved,
            vec![
                MovedPath {
                    from: "src/a.rs".into(),
                    to: Some("src/c.rs".into()),
                },
                MovedPath {
                    from: "src/old.rs".into(),
                    to: Some("src/new.rs".into()),
                },
            ],
            "a single rename and a rename chain both land on the file's new home"
        );

        // The row now carries the annotation `memory_search` renders.
        let row = store
            .get_memory(&knowledge_id(&rel))
            .await
            .unwrap()
            .expect("row");
        assert_eq!(row.data[MOVED_PATHS_KEY], json!(report.stale_paths[0].moved));
    }

    #[tokio::test]
    async fn a_deleted_path_reports_gone() {
        let project = Project::new();
        let store = make_store();
        project.write("src/doomed.rs", "fn doomed() {}\n");
        project.commit_all("add doomed");
        project.git(&["rm", "--quiet", "src/doomed.rs"]);
        project.commit_all("delete doomed");

        let rel = project.record(
            "bug/2026-11-08-doomed.md",
            "doomed file",
            "The crash lived in `src/doomed.rs`.",
        );
        project.seed_row(&store, &rel, "BUG: doomed file").await;

        let report = run(store.as_ref(), project.root()).await.expect("health pass");
        assert_eq!(report.stale_paths.len(), 1, "{report:?}");
        assert_eq!(
            report.stale_paths[0].moved,
            vec![MovedPath {
                from: "src/doomed.rs".into(),
                to: None,
            }]
        );
        let text = std::fs::read_to_string(project.root().join(REPORT_REL_PATH)).unwrap();
        assert!(text.contains("`src/doomed.rs` gone"), "{text}");
        assert!(text.starts_with(REPORT_HEADER), "{text}");
    }

    #[tokio::test]
    async fn a_superseded_record_is_not_reported() {
        let project = Project::new();
        let store = make_store();
        project.write("src/gone.rs", "fn gone() {}\n");
        project.commit_all("add gone");
        project.git(&["rm", "--quiet", "src/gone.rs"]);
        project.commit_all("delete gone");

        // History: a superseded record is never listed, stamped or reported.
        let superseded = "decision/2026-01-01-old.md";
        project.write(
            &format!(".coding/knowledge/{superseded}"),
            "+++\ntitle = \"old\"\nstatus = \"superseded\"\n+++\n\nSee `src/gone.rs`.",
        );
        project.seed_row(&store, superseded, "DECISION: old").await;
        // ...but its slug still resolves a link.
        project.record(
            "how/2026-11-08-linking.md",
            "linking",
            "See [[2026-01-01-old]].",
        );

        let report = run(store.as_ref(), project.root()).await.expect("health pass");
        assert!(report.stale_paths.is_empty(), "{report:?}");
        assert!(report.unresolved_links.is_empty(), "{report:?}");
        let row = store
            .get_memory(&knowledge_id(superseded))
            .await
            .unwrap()
            .expect("row");
        assert!(row.data.get(MOVED_PATHS_KEY).is_none(), "{:?}", row.data);
    }

    #[tokio::test]
    async fn an_unresolved_link_is_listed() {
        let project = Project::new();
        let store = make_store();
        project.record("decision/2026-11-08-known.md", "known record", "no citations");
        // A path-shaped link that resolves to a file.
        project.record(
            "how/2026-11-08-linking.md",
            "linking",
            "See [[decision/2026-11-08-known]].",
        );
        // One path-shaped target matches nothing: a record that does not exist.
        project.record(
            "how/2026-11-08-broken.md",
            "broken",
            "See [[spec/no-such-record]].",
        );

        let report = run(store.as_ref(), project.root()).await.expect("health pass");
        assert_eq!(
            report.unresolved_links,
            vec![UnresolvedLink {
                rel_path: "how/2026-11-08-broken.md".into(),
                target: "spec/no-such-record".into(),
            }]
        );
    }

    #[tokio::test]
    async fn toml_headers_are_not_links() {
        let project = Project::new();
        let store = make_store();
        // Shapes taken from this repo's Cargo.toml: `extract_links` reads each
        // of them as a wiki-link target, but none names a knowledge record.
        project.record(
            "how/2026-11-08-toml.md",
            "toml shapes",
            "Cargo sections: [[bin]], [[patch.unused]] and [[tier]].",
        );
        let report = run(store.as_ref(), project.root()).await.expect("health pass");
        assert!(report.unresolved_links.is_empty(), "{report:?}");
    }

    #[tokio::test]
    async fn duplicate_titles_are_listed() {
        let project = Project::new();
        let store = make_store();
        // The slug carries the date, so one title on two dates is two files.
        let first = project.record("bug/2026-01-01-same-crash.md", "same crash", "one");
        let second = project.record("bug/2026-02-02-same-crash.md", "same  crash!", "two");
        project.seed_row(&store, &first, "BUG: same crash").await;
        project.seed_row(&store, &second, "BUG: Same  crash!").await;
        // A different record type and a superseded twin never group.
        project
            .seed_row(&store, "spec/2026-03-03-same-crash.md", "SPEC: same crash")
            .await;
        project
            .seed_row(&store, "bug/2026-04-04-old.md", "BUG: same crash")
            .await;
        store
            .set_derived_metadata(
                &knowledge_id("bug/2026-04-04-old.md"),
                Some("successor"),
                &json!({"kind": "knowledge", "rel_path": "bug/2026-04-04-old.md"}),
            )
            .await
            .unwrap();
        // Plan digests are not listed: nobody can supersede a generated row.
        project
            .seed_row(
                &store,
                ".coding/plans/373dec00.md",
                "PLAN: Memory that earns its place",
            )
            .await;
        project
            .seed_row(
                &store,
                ".coding/plans/99999999.md",
                "PLAN: Memory that earns its place",
            )
            .await;

        let report = run(store.as_ref(), project.root()).await.expect("health pass");
        assert_eq!(report.duplicate_titles.len(), 1, "{report:?}");
        let group = &report.duplicate_titles[0];
        assert_eq!(group.record_type, MemoryRecordType::Bug);
        assert_eq!(group.records, vec![first, second]);
    }

    #[tokio::test]
    async fn the_report_is_not_rewritten_when_unchanged() {
        let project = Project::new();
        let store = make_store();
        project.write("src/kept.rs", "fn kept() {}\n");
        project.commit_all("add kept");
        let rel = project.record(
            "how/2026-11-08-kept.md",
            "kept",
            "See `src/kept.rs` and `src/missing.rs`.",
        );
        project.seed_row(&store, &rel, "HOW: kept").await;

        let first = run(store.as_ref(), project.root()).await.expect("first pass");
        assert!(first.report_written);
        let path = project.root().join(REPORT_REL_PATH);
        let bytes = std::fs::read(&path).unwrap();
        // Stamp a distinctive old mtime: a rewrite would replace it.
        let sentinel =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(sentinel))
            .unwrap();

        let second = run(store.as_ref(), project.root()).await.expect("second pass");
        assert!(!second.report_written, "unchanged findings rewrite nothing");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            sentinel
        );
    }

    #[tokio::test]
    async fn a_gone_test_source_is_reported() {
        let project = Project::new();
        let store = make_store();
        project.write("src/live.rs", "fn live() {}\n");
        project.commit_all("add live");
        let rel = project.record_with_provenance(
            "bug/2026-11-08-gone-test.md",
            "gone test",
            &[
                "test:live",
                "test:a_word_no_tracked_file_has",
                "file:src/live.rs",
            ],
            None,
            "Checked by `src/live.rs`.",
        );
        project.seed_row(&store, &rel, "BUG: gone test").await;

        let report = run(store.as_ref(), project.root())
            .await
            .expect("health pass");
        assert_eq!(report.sources_gone.len(), 1, "{report:?}");
        assert_eq!(report.sources_gone[0].id, rel);
        assert_eq!(
            report.sources_gone[0].sources,
            vec!["test:a_word_no_tracked_file_has".to_string()]
        );

        let text = std::fs::read_to_string(project.root().join(REPORT_REL_PATH)).unwrap();
        assert!(text.contains("## Records whose sources are gone"), "{text}");
        assert!(text.contains("test:a_word_no_tracked_file_has"), "{text}");

        let row = knowledge_row(&store, &rel).await;
        assert_eq!(
            row.data.get(SOURCES_GONE_KEY),
            Some(&json!(["test:a_word_no_tracked_file_has"])),
            "{:?}",
            row.data
        );
    }

    #[tokio::test]
    async fn a_gone_commit_source_is_reported() {
        let project = Project::new();
        let store = make_store();
        let live = format!("commit:{}", project.head());
        let ghost = format!("commit:{}", "0".repeat(40));
        let rel = project.record_with_provenance(
            "decision/2026-11-08-gone-commit.md",
            "gone commit",
            &[&live, &ghost],
            None,
            "No citations.",
        );
        project.seed_row(&store, &rel, "DECISION: gone commit").await;

        let report = run(store.as_ref(), project.root())
            .await
            .expect("health pass");
        assert_eq!(report.sources_gone.len(), 1, "{report:?}");
        assert_eq!(report.sources_gone[0].sources, vec![ghost]);
    }

    #[tokio::test]
    async fn files_changed_since_writing_are_counted() {
        let project = Project::new();
        let store = make_store();
        project.write("src/a.rs", "fn a() {}\n");
        project.commit_all("add a");
        let base = project.head();
        // The commits land BEFORE the records exist, so the record files do not
        // ride along in the history the pass counts.
        for step in 1..=3 {
            project.write("src/a.rs", &format!("fn a() {{ /* {step} */ }}\n"));
            project.commit_all(&format!("touch a {step}"));
        }
        let rel = project.record_with_provenance(
            "how/2026-11-08-changed.md",
            "changed",
            &[],
            Some(&base),
            "The layout lives in `src/a.rs`.",
        );
        project.seed_row(&store, &rel, "HOW: changed").await;

        let report = run(store.as_ref(), project.root())
            .await
            .expect("health pass");
        assert_eq!(report.changed_since.len(), 1, "{report:?}");
        assert_eq!(report.changed_since[0].id, rel);
        assert_eq!(report.changed_since[0].commits, 3);
        assert_eq!(
            report.changed_since[0].paths,
            vec!["src/a.rs".to_string()]
        );

        let row = knowledge_row(&store, &rel).await;
        assert_eq!(
            row.data.get(CHANGED_SINCE_KEY),
            Some(&json!({"commits": 3, "paths": ["src/a.rs"]})),
            "{:?}",
            row.data
        );
    }

    #[tokio::test]
    async fn an_unchanged_head_reuses_the_cached_result() {
        let project = Project::new();
        let store = make_store();
        project.write("src/live.rs", "fn live() {}\n");
        project.commit_all("add live");
        let ghost = format!("commit:{}", "0".repeat(40));
        let rel = project.record_with_provenance(
            "bug/2026-11-08-cache.md",
            "cached sources",
            &["test:a_word_no_tracked_file_has", &ghost],
            None,
            "No citations.",
        );
        project.seed_row(&store, &rel, "BUG: cached sources").await;

        let git = CountingGit::new();
        let first = run_with_git(store.as_ref(), project.root(), git.clone())
            .await
            .expect("first pass");
        let calls_after_first = git.calls();
        assert!(calls_after_first >= 3, "{} spawns", calls_after_first);

        let second = run_with_git(store.as_ref(), project.root(), git.clone())
            .await
            .expect("second pass");
        // Every per-record probe comes from the cache: the single spawn is the
        // HEAD read the cache key is validated against.
        assert_eq!(
            git.calls(),
            calls_after_first + 1,
            "an unchanged HEAD re-runs no source probe"
        );
        assert_eq!(second.sources_gone, first.sources_gone);
        assert_eq!(second.changed_since, first.changed_since);
    }

    #[tokio::test]
    async fn search_shows_gone_sources_and_changes() {
        let project = Project::new();
        let store = make_store();
        project.write("src/a.rs", "fn a() {}\n");
        project.commit_all("add a");
        let base = project.head();
        // The commits land BEFORE the records exist, so a record's own front
        // matter cannot vouch for its sources.
        for step in 1..=3 {
            project.write("src/a.rs", &format!("fn a() {{ /* {step} */ }}\n"));
            project.commit_all(&format!("touch a {step}"));
        }

        let gone_rel = project.record_with_provenance(
            "bug/2026-11-08-search-gone.md",
            "search gone",
            &["test:a_word_no_tracked_file_has", "plan:0123abcd"],
            None,
            "No citations.",
        );
        project.seed_row(&store, &gone_rel, "BUG: search gone").await;
        let changed_rel = project.record_with_provenance(
            "how/2026-11-08-search-changed.md",
            "search changed",
            &[],
            Some(&base),
            "The layout lives in `src/a.rs`.",
        );
        project
            .seed_row(&store, &changed_rel, "HOW: search changed")
            .await;

        run(store.as_ref(), project.root())
            .await
            .expect("health pass");

        let tool = MemorySearchTool::new(store);
        let gone = tool.execute(json!({"query": "search gone"})).await;
        assert!(gone.success, "{}", gone.output);
        assert!(
            gone
                .output
                .contains("[sources gone: test:a_word_no_tracked_file_has, plan:0123abcd]"),
            "{}",
            gone.output
        );
        let changed = tool.execute(json!({"query": "search changed"})).await;
        assert!(changed.success, "{}", changed.output);
        assert!(
            changed
                .output
                .contains("[changed since written: 3 commits to src/a.rs]"),
            "{}",
            changed.output
        );
    }

    #[tokio::test]
    async fn search_annotates_a_moved_path() {
        let project = Project::new();
        let store = make_store();
        project.write("src/old.rs", "fn old() {}\n");
        project.commit_all("add old");
        project.git(&["mv", "src/old.rs", "src/new.rs"]);
        project.commit_all("rename");
        let rel = project.record(
            "decision/2026-11-08-annotate.md",
            "annotated",
            "The storage layout lives in `src/old.rs`.",
        );
        project.seed_row(&store, &rel, "DECISION: annotated").await;

        let report = run(store.as_ref(), project.root()).await.expect("health pass");
        assert_eq!(report.rows_updated, 1, "{report:?}");

        let tool = MemorySearchTool::new(store);
        let result = tool.execute(json!({"query": "storage layout"})).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result
                .output
                .contains("[cites moved paths: src/old.rs -> src/new.rs]"),
            "the hit warns before the claim is trusted: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn a_second_pass_with_nothing_changed_spawns_no_git_and_writes_nothing() {
        let project = Project::new();
        let store = make_store();
        project.write("src/old.rs", "fn old() {}\n");
        project.commit_all("add old");
        project.git(&["mv", "src/old.rs", "src/new.rs"]);
        project.commit_all("rename");
        let rel = project.record(
            "decision/2026-11-08-cached.md",
            "cached",
            "See `src/old.rs`.",
        );
        project.seed_row(&store, &rel, "DECISION: cached").await;

        let git = CountingGit::new();
        let first = run_with_git(store.as_ref(), project.root(), git.clone())
            .await
            .expect("first pass");
        assert!(
            git.calls() >= 2,
            "the first pass resolves through git: {} spawns",
            git.calls()
        );
        assert_eq!(first.rows_updated, 1);
        let report_path = project.root().join(REPORT_REL_PATH);
        let state_path = project.root().join(STATE_REL_PATH);
        let report_bytes = std::fs::read(&report_path).unwrap();
        let state_bytes = std::fs::read(&state_path).unwrap();
        let row_before = store
            .get_memory(&knowledge_id(&rel))
            .await
            .unwrap()
            .expect("row");
        let version_before = store.version();
        let calls_before = git.calls();

        let second = run_with_git(store.as_ref(), project.root(), git.clone())
            .await
            .expect("second pass");
        assert_eq!(git.calls(), calls_before, "a warm cache spawns no git");
        assert!(!second.report_written, "the report bytes did not change");
        assert!(!second.cache_written, "the cache bytes did not change");
        assert_eq!(second.rows_updated, 0, "no row is rewritten");
        assert_eq!(std::fs::read(&report_path).unwrap(), report_bytes);
        assert_eq!(std::fs::read(&state_path).unwrap(), state_bytes);
        let row_after = store
            .get_memory(&knowledge_id(&rel))
            .await
            .unwrap()
            .expect("row");
        assert_eq!(row_after.data, row_before.data);
        assert_eq!(store.version(), version_before);
    }

    /// A probe that always fails: a machine without git, or a transient error.
    struct FailingGit;

    impl GitProbe for FailingGit {
        fn run(&self, _root: &Path, _args: &[&str]) -> std::result::Result<String, String> {
            Err("git is unavailable".to_string())
        }

        fn run_status(
            &self,
            _root: &Path,
            _args: &[&str],
        ) -> std::result::Result<GitStatus, String> {
            Err("git is unavailable".to_string())
        }
    }

    #[tokio::test]
    async fn a_git_failure_is_not_cached_as_gone() {
        let project = Project::new();
        let store = make_store();
        project.write("src/old.rs", "fn old() {}\n");
        project.commit_all("add old");
        project.git(&["mv", "src/old.rs", "src/new.rs"]);
        project.commit_all("rename");
        let rel = project.record(
            "decision/2026-11-08-retry.md",
            "retry",
            "See `src/old.rs`.",
        );
        project.seed_row(&store, &rel, "DECISION: retry").await;

        let failed = run_with_git(store.as_ref(), project.root(), Arc::new(FailingGit))
            .await
            .expect("first pass");
        assert_eq!(failed.stale_paths.len(), 1, "{failed:?}");
        assert_eq!(
            failed.stale_paths[0].moved[0].to, None,
            "an unknown path reads as gone for this pass"
        );
        assert!(!failed.cache_written, "a git failure is never cached");
        let state =
            std::fs::read_to_string(project.root().join(STATE_REL_PATH)).unwrap_or_default();
        assert!(!state.contains("src/old.rs"), "not cached as gone: {state}");

        // Git is back: the next pass finds the new home.
        let ok = run(store.as_ref(), project.root()).await.expect("second pass");
        assert_eq!(ok.stale_paths[0].moved[0].to, Some("src/new.rs".into()));
    }

    #[tokio::test]
    async fn a_git_failure_reports_nothing_gone() {
        let project = Project::new();
        let store = make_store();
        let ghost = format!("commit:{}", "0".repeat(40));
        let rel = project.record_with_provenance(
            "decision/2026-11-08-failing-git.md",
            "failing git",
            &[&ghost, "test:a_word_no_tracked_file_has"],
            Some("0000000000000000000000000000000000000000"),
            "The layout lives in `src/a.rs`.",
        );
        project.seed_row(&store, &rel, "DECISION: failing git").await;

        let report = run_with_git(store.as_ref(), project.root(), Arc::new(FailingGit))
            .await
            .expect("health pass");
        assert!(report.sources_gone.is_empty(), "{report:?}");
        assert!(report.changed_since.is_empty(), "{report:?}");
        assert!(!report.cache_written, "a git failure caches nothing");
        let row = knowledge_row(&store, &rel).await;
        assert!(
            row.data.get(SOURCES_GONE_KEY).is_none(),
            "nothing gone is stamped: {:?}",
            row.data
        );
        assert!(
            row.data.get(CHANGED_SINCE_KEY).is_none(),
            "nothing changed is stamped: {:?}",
            row.data
        );
    }

    #[test]
    fn citations_ignore_urls_links_and_dot_coding_paths() {
        let citation = Regex::new(CITATION_PATTERN).unwrap();
        let url = Regex::new(URL_PATTERN).unwrap();
        let body = "Read `src/memory/mod.rs`, not https://example.com/src/fake.rs, \
                    not [[src/also/fake.rs]], not .coding/plans/373dec00.md — and docs/README.md.";
        assert_eq!(
            extract_citations(&citation, &url, body),
            vec!["docs/README.md".to_string(), "src/memory/mod.rs".to_string()]
        );
    }

    #[test]
    fn the_constitution_is_measured_per_scope() {
        let project = Project::new();
        project.write(
            "agent.md",
            "always\n\
             <!-- mnemo:classic -->\nclassic only\n<!-- /mnemo:classic -->\n\
             <!-- mnemo:team -->\nteam only\n<!-- /mnemo:team -->\n",
        );
        let size = measure_constitution(project.root());
        assert!(size.present);
        assert_eq!(size.raw.lines, 7);
        assert_eq!(size.classic.lines, 2, "{size:?}");
        assert_eq!(size.team.lines, 2, "{size:?}");
        assert!(size.classic.bytes < size.raw.bytes);
        assert!(!size.team.over_budget());
    }

    /// Index the project's corpus the way a project open does — the knowledge
    /// dir is the plans dir's sibling, so this sees `.coding/knowledge/`.
    async fn index_corpus(project: &Project, store: &Arc<dyn MemoryStoreTrait>) {
        let coding = project.root().join(".coding");
        crate::memory::indexer::index_derived(
            store.as_ref(),
            &coding.join("plans"),
            &coding.join("backlog.jsonl"),
            None,
            &|_, _| {},
        )
        .await
        .expect("index run");
    }

    /// The knowledge row for a rel path (the pass stamps rows by that id).
    async fn knowledge_row(store: &Arc<dyn MemoryStoreTrait>, rel: &str) -> Memory {
        store
            .get_memory(&knowledge_id(rel))
            .await
            .unwrap()
            .expect("knowledge row")
    }

    #[test]
    fn keep_moved_paths_copies_only_that_key() {
        let fresh = json!({"kind": "knowledge", "rel_path": "bug/x.md", "links": ["fresh"]});
        let stamped = json!([{"from": "src/gone.rs", "to": null}]);
        let existing = json!({
            "kind": "knowledge",
            "rel_path": "bug/x.md",
            "links": ["stale"],
            "moved_paths": stamped.clone(),
        });

        let merged = keep_moved_paths(&fresh, &existing);
        assert_eq!(merged[MOVED_PATHS_KEY], stamped, "the stamp is carried over");
        assert_eq!(merged["links"], json!(["fresh"]), "every other key is fresh");
        assert_eq!(
            merged.as_object().unwrap().len(),
            fresh.as_object().unwrap().len() + 1
        );

        // Nothing to keep: the fresh value comes back untouched.
        let plain = json!({"kind": "knowledge", "rel_path": "bug/x.md"});
        assert_eq!(keep_moved_paths(&fresh, &plain), fresh);
        // A non-object existing value carries no key at all.
        assert_eq!(keep_moved_paths(&fresh, &serde_json::Value::Null), fresh);
        assert_eq!(keep_moved_paths(&fresh, &json!("a string")), fresh);
    }

    #[tokio::test]
    async fn a_project_without_a_coding_dir_is_not_an_error() {
        let project = Project::new();
        std::fs::remove_dir_all(project.root().join(".coding")).unwrap();
        let store = make_store();
        let report = run(store.as_ref(), project.root()).await.expect("never fails");
        assert!(!report.report_written);
        assert!(report.stale_paths.is_empty());
    }

    #[tokio::test]
    async fn a_reconcile_keeps_the_stamp() {
        let project = Project::new();
        let store = make_store();
        project.write("src/kept.rs", "fn kept() {}\n");
        let stamped = project.record(
            "bug/2026-11-08-moved.md",
            "Moved fact",
            "Fixed in `src/gone.rs`. See [[how/2026-11-08-other]].",
        );
        project.record("how/2026-11-08-other.md", "Other", "See `src/kept.rs`.");
        index_corpus(&project, &store).await;
        let links = knowledge_row(&store, &stamped).await.data["links"].clone();
        assert!(
            !links.as_array().unwrap().is_empty(),
            "the file's links indexed: {links}"
        );

        let report = run(store.as_ref(), project.root()).await.expect("pass");
        assert_eq!(report.rows_updated, 1, "{report:?}");
        let expected = json!([{"from": "src/gone.rs", "to": null}]);
        assert_eq!(
            knowledge_row(&store, &stamped).await.data[MOVED_PATHS_KEY],
            expected
        );

        // The corpus changed (a third record lands), so the open's reconcile
        // re-asserts every knowledge row's metadata from its file.
        project.record("spec/2026-11-08-third.md", "Third", "Unrelated.");
        index_corpus(&project, &store).await;

        let after = knowledge_row(&store, &stamped).await;
        assert_eq!(after.data[MOVED_PATHS_KEY], expected, "{after:?}");
        assert_eq!(after.data["links"], links, "links are still the file's");
    }

    #[tokio::test]
    async fn a_targeted_reindex_keeps_the_stamp() {
        let project = Project::new();
        let store = make_store();
        let rel = project.record(
            "decision/2026-11-08-stamped.md",
            "Stamped fact",
            "Uses `src/ghost.rs`. See [[how/2026-11-08-helper]].",
        );
        project.record("how/2026-11-08-helper.md", "Helper", "A helper.");
        index_corpus(&project, &store).await;
        let links = knowledge_row(&store, &rel).await.data["links"].clone();

        let report = run(store.as_ref(), project.root()).await.expect("pass");
        assert_eq!(report.rows_updated, 1, "{report:?}");
        let expected = json!([{"from": "src/ghost.rs", "to": null}]);

        // Every knowledge write takes the targeted reindex path.
        crate::memory::indexer::reindex_knowledge_files(
            store.as_ref(),
            &project.root().join(".coding").join("knowledge"),
            std::slice::from_ref(&rel),
            false,
        )
        .await
        .expect("targeted reindex");

        let after = knowledge_row(&store, &rel).await;
        assert_eq!(after.data[MOVED_PATHS_KEY], expected, "{after:?}");
        assert_eq!(after.data["links"], links, "links are still the file's");
    }

    #[tokio::test]
    async fn the_pass_still_clears_a_stamp_the_record_no_longer_earns() {
        let project = Project::new();
        let store = make_store();
        let rel = project.record(
            "bug/2026-11-08-restored.md",
            "Restored fact",
            "Fixed in `src/restored.rs`.",
        );
        index_corpus(&project, &store).await;
        let first = run(store.as_ref(), project.root()).await.expect("pass");
        assert_eq!(first.rows_updated, 1, "{first:?}");
        assert!(knowledge_row(&store, &rel)
            .await
            .data
            .get(MOVED_PATHS_KEY)
            .is_some());

        // The path comes back: the record no longer earns the stamp.
        project.write("src/restored.rs", "fn restored() {}\n");
        let second = run(store.as_ref(), project.root()).await.expect("pass");
        assert_eq!(second.rows_updated, 1, "{second:?}");
        assert!(knowledge_row(&store, &rel)
            .await
            .data
            .get(MOVED_PATHS_KEY)
            .is_none());

        // A later reconcile does not resurrect it.
        project.record("spec/2026-11-08-again.md", "Again", "Unrelated.");
        index_corpus(&project, &store).await;
        assert!(knowledge_row(&store, &rel)
            .await
            .data
            .get(MOVED_PATHS_KEY)
            .is_none());
    }
}
