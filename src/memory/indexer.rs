// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Phase 2 derived-record indexer — scans the project's `.coding/` corpus
//! (plans, review reports, backlog, OpenSpec requirements, and the knowledge
//! corpus of typed semantic records) and emits budgeted typed digest memories
//! (`record_class = Derived`) that point back at the on-disk truth.
//!
//! Design invariants:
//!
//! - **Idempotent + incremental.** Every source has a stable key
//!   (`plan:<id>` / `review:<file-stem>` / `backlog:<id>`); its memory id is
//!   the UUIDv5 of that key, and the content hash lives in
//!   `derived_index_state`. A re-run skips unchanged sources entirely (no
//!   re-embed, no write) and updates changed ones in place.
//! - **Removal detection.** State keys not seen on the current run lose
//!   their derived memory and their state row.
//! - **Pointer-first.** Digests are budgeted by construction — the pointer
//!   line (`path …` / `commit …`) is mandatory and the gist truncates to fit
//!   whatever room remains; a digest must never lose its pointer.
//! - **Graceful degradation.** A file that fails structured parsing still
//!   indexes (title + path + first content line); one bad file lands in
//!   [`IndexReport::errors`] and never aborts the run.
//!
//! Layout: the per-source indexers live in submodules — `plans`, `reviews`,
//! `backlog`, and `knowledge` (which also carries the targeted knowledge
//! reindex, the `[[wiki-link]]` resolution surface, and the authored-row
//! migration) — re-exported here so the public surface stays
//! `crate::memory::indexer::*`.

use std::collections::HashSet;
use std::path::Path;

use uuid::Uuid;

use crate::error::{Error, Result};
use crate::memory::knowledge::{KNOWLEDGE_DIR_NAME, KnowledgeRecord};
use crate::memory::{
    Memory, MemoryClass, MemoryRecordType, MemorySearchConfig, MemoryStoreTrait, MemoryTier,
};

mod backlog;
mod knowledge;
mod openspec;
mod plans;
mod reviews;

use backlog::scan_backlog;
use knowledge::{build_knowledge_metas, scan_knowledge};
use openspec::scan_openspec;
use plans::scan_plans;
use reviews::scan_reviews;

// Public surface: the knowledge-family items live in the `knowledge`
// submodule and are re-exported here so `crate::memory::indexer::*` paths
// are unchanged for every consumer.
pub use knowledge::{
    backlinks_for, knowledge_id, knowledge_key, machine_knowledge_id, migrate_authored_typed_rows,
    reindex_knowledge_files, resolve_link, MigrateReport, ResolvedLink, MACHINE_KEY_PREFIX,
    MACHINE_SOURCE,
};

/// What an index run did — surfaced by the IPC layer as the completion
/// summary (mirrors [`crate::memory::maintenance::RebuildReport`]).
#[derive(Debug, Default)]
pub struct IndexReport {
    /// Sources (re)written this run (new or changed content).
    pub indexed: usize,
    /// Sources skipped unchanged (content hash matched the state table).
    pub skipped: usize,
    /// Derived memories removed because their source vanished.
    pub removed: usize,
    /// Per-source problems (degraded parses, unreadable files). The run
    /// continues past these; they surface for visibility.
    pub errors: Vec<String>,
}

/// One scanned source, ready to diff against the index state.
struct SourceRecord {
    /// Stable identity: `plan:<id>` / `review:<stem>` / `backlog:<id>`.
    key: String,
    /// The memory title (typed prefix included).
    title: String,
    /// The budgeted digest content (fits its typed budget by construction).
    content: String,
    /// Derived metadata the source itself carries (OpenSpec requirements:
    /// kind / capability / requirement / path). Knowledge rows take theirs from
    /// the corpus-wide meta map instead and leave this `None`.
    data: Option<serde_json::Value>,
}

/// Index all derived sources of the project: `.coding/plans/*.md`,
/// `.coding/reviews/*.md` (the plans dir's sibling), the pending items of
/// `backlog.jsonl`, and the knowledge corpus (`.coding/knowledge/<type>/*.md`
/// — typed semantic records whose FILES are the truth and whose derived rows
/// are pointers). Incremental: unchanged sources skip via the
/// `derived_index_state` content hash; changed sources update in place
/// (same memory id, re-embedded); vanished sources are removed. `progress`
/// ticks `(done, total)` after each processed source — throttling is the
/// caller's concern (the IPC layer uses its `should_forward_progress`).
///
/// `machine_knowledge_dir` is the machine-wide corpus (`<config dir>/
/// knowledge/`, see [`machine_knowledge_dir`]): its `how/` and `decision/`
/// records hold for every project on the machine and are indexed READ-ONLY
/// here, in the SAME pass so removal detection sees their `machine:` keys
/// (plan d3336a8a step 8). `None` means no machine tier is configured.
pub async fn index_derived(
    store: &dyn MemoryStoreTrait,
    plans_dir: &Path,
    backlog_path: &Path,
    machine_knowledge_dir: Option<&Path>,
    progress: &(dyn Fn(usize, usize) + Send + Sync),
) -> Result<IndexReport> {
    // The scan phase is blocking fs (hundreds of small files) — one hop onto
    // the blocking pool; each store op then does its own per-call hop.
    let plans = plans_dir.to_path_buf();
    let backlog = backlog_path.to_path_buf();
    // The knowledge dir is the plans dir's sibling (`.coding/knowledge/`),
    // mirroring how the reviews dir is derived.
    let knowledge_dir = plans_dir
        .parent()
        .map(|p| p.join(KNOWLEDGE_DIR_NAME));
    // Keep a handle for the INDEX.md regeneration after the loop — the scan
    // closure below takes ownership of the original.
    let knowledge_dir_for_index = knowledge_dir.clone();
    let machine = machine_knowledge_dir.map(Path::to_path_buf);
    let config = store.memory_search_config();
    let scanned = tokio::task::spawn_blocking(move || {
        scan_sources(
            &plans,
            &backlog,
            knowledge_dir.as_deref(),
            machine.as_deref(),
            &config,
        )
    })
    .await
    .map_err(|e| Error::Memory(format!("index scan task failed: {e}")))?;
    let (sources, knowledge_records, machine_records, scan_errors, machine_retained) = (
        scanned.sources,
        scanned.knowledge,
        scanned.machine_knowledge,
        scanned.errors,
        scanned.machine_retained,
    );

    let mut report = IndexReport {
        errors: scan_errors,
        ..IndexReport::default()
    };
    // Knowledge rows carry extra derived metadata (the links `data` JSON +
    // supersede state) resolved from the FULL corpus — a successor file
    // changes its predecessor's row, so resolution happens before the
    // per-source hash loop.
    let mut metas = build_knowledge_metas(&knowledge_records, false, &mut report.errors);
    // The machine corpus resolves its own supersede chains (its keys live in
    // the `machine:` family), merged into the same key->meta map.
    metas.extend(build_knowledge_metas(
        &machine_records,
        true,
        &mut report.errors,
    ));
    let mut knowledge_touched = false;
    let total = sources.len();
    let mut seen: HashSet<String> = HashSet::with_capacity(total);
    for (done, source) in sources.iter().enumerate() {
        seen.insert(source.key.clone());
        let hash = content_hash(source);
        let memory_id = Uuid::new_v5(&Uuid::NAMESPACE_URL, source.key.as_bytes()).to_string();
        let state = store.index_state_get(&source.key).await?;
        // Unchanged requires the row to mirror its source, not just the
        // content hash: the hash lives in `derived_index_state` and never
        // sees a row another writer overwrote, so a hash-only test would
        // skip a drifted row for ever.
        let unchanged = match &state {
            Some((old_hash, _)) if *old_hash == hash => {
                row_matches_source(store, &memory_id, source).await?
            }
            _ => false,
        };
        match state {
            // Unchanged: the stored hash matches AND the row still mirrors
            // the source — no re-embed, no write. (A knowledge row may still
            // need metadata reconciliation — the post-loop pass handles
            // that, not the skip path.)
            Some(_) if unchanged => report.skipped += 1,
            // Changed — or hash-equal but the row drifted from its source or
            // vanished: update in place (re-embeds + re-derives the record
            // type from the title). If the row vanished out from under the
            // state table, fall back to a fresh write. The in-place update
            // leaves `superseded_by`/`data` alone for the post-loop
            // reconciliation pass to re-assert.
            Some((_, old_id)) => {
                knowledge_touched |= metas.contains_key(&source.key);
                let id = if store
                    .update_memory(&old_id, Some(&source.title), Some(&source.content))
                    .await?
                {
                    old_id
                } else {
                    write_derived(
                        store,
                        &memory_id,
                        source,
                        metas
                            .get(&source.key)
                            .map(|m| &m.data)
                            .or(source.data.as_ref()),
                        metas
                            .get(&source.key)
                            .and_then(|m| m.superseded_by.as_deref()),
                    )
                    .await?;
                    memory_id
                };
                // The in-place update leaves `data` alone: re-assert the
                // metadata a source carries itself (an existing OpenSpec row
                // without the marker gets it here).
                if let Some(data) = &source.data {
                    store.set_derived_metadata(&id, None, data).await?;
                }
                store.index_state_upsert(&source.key, &hash, &id).await?;
                report.indexed += 1;
            }
            // New source.
            None => {
                knowledge_touched |= metas.contains_key(&source.key);
                let meta = metas.get(&source.key);
                write_derived(
                    store,
                    &memory_id,
                    source,
                    meta.map(|m| &m.data).or(source.data.as_ref()),
                    meta.and_then(|m| m.superseded_by.as_deref()),
                )
                .await?;
                store
                    .index_state_upsert(&source.key, &hash, &memory_id)
                    .await?;
                report.indexed += 1;
            }
        }
        progress(done + 1, total);
    }
    // Removal detection: state keys not seen this run lose memory + state.
    // A machine corpus that could not be listed right now (absent root, a
    // transient permission or mount failure) keeps its rows: the shared
    // records must never be deleted because one scan could not see them.
    for key in store.index_state_keys().await? {
        if !seen.contains(&key) {
            if machine_retained && key.starts_with(MACHINE_KEY_PREFIX) {
                continue;
            }
            if let Some((_, memory_id)) = store.index_state_get(&key).await? {
                store.delete_memory(&memory_id).await?;
            }
            store.index_state_remove(&key).await?;
            knowledge_touched |=
                key.starts_with("knowledge:") || key.starts_with(MACHINE_KEY_PREFIX);
            report.removed += 1;
        }
    }
    // Knowledge reconciliation: when the corpus changed at all, re-assert
    // every knowledge row's metadata. This is the git-merge convergence
    // case — an UNCHANGED predecessor (skipped by the hash check above)
    // still needs its `superseded_by` flipped when a successor file arrived
    // via a merge, and rows already carrying the right values rewrite them
    // identically (idempotent point ops keyed by the deterministic id).
    if knowledge_touched {
        for (key, meta) in &metas {
            let memory_id = Uuid::new_v5(&Uuid::NAMESPACE_URL, key.as_bytes()).to_string();
            let Some(row) = store.get_memory(&memory_id).await? else {
                continue;
            };
            // The check pass owns `moved_paths` — a reconcile re-asserts the
            // FILE's metadata and would otherwise drop the stamp it wrote
            // (plan 373dec00 step 13). Everything else comes from the file.
            let data = crate::memory::health::keep_moved_paths(&meta.data, &row.data);
            store
                .set_derived_metadata(&memory_id, meta.superseded_by.as_deref(), &data)
                .await?;
        }
    }
    // The generated knowledge map follows the corpus (plan 373dec00 step 6).
    // It is a convenience file: a failure is one stderr line, never an indexing
    // error, and the regenerate pass is a no-op when nothing changed.
    if let Some(dir) = knowledge_dir_for_index {
        crate::memory::knowledge_index::regenerate_blocking(dir).await;
    }
    Ok(report)
}

/// Rebuild the derived index from scratch: wipe every derived memory + the
/// incremental state table, then run a full index. Authored memories are
/// sacred — `delete_derived` is class-scoped and never touches them (the
/// wipe/rescan is what the Settings → Memory "Rebuild index" button runs).
pub async fn rebuild_derived(
    store: &dyn MemoryStoreTrait,
    plans_dir: &Path,
    backlog_path: &Path,
    machine_knowledge_dir: Option<&Path>,
    progress: &(dyn Fn(usize, usize) + Send + Sync),
) -> Result<IndexReport> {
    store.delete_derived().await?;
    store.index_state_clear().await?;
    index_derived(
        store,
        plans_dir,
        backlog_path,
        machine_knowledge_dir,
        progress,
    )
    .await
}

/// Insert a new derived memory for a source. `record_type` is derived from
/// the title's typed prefix inside `write` (the prefix wins — the same rule
/// as every write path). Knowledge sources additionally carry their derived
/// metadata: the links `data` JSON and the resolved `superseded_by`
/// (plans/reviews/backlog pass `None`/`None`).
async fn write_derived(
    store: &dyn MemoryStoreTrait,
    id: &str,
    source: &SourceRecord,
    data: Option<&serde_json::Value>,
    superseded_by: Option<&str>,
) -> Result<()> {
    let mut memory = Memory::new(
        MemoryTier::Semantic,
        source.title.clone(),
        source.content.clone(),
        utc_now_secs(),
    );
    memory.id = id.to_string();
    memory.record_class = MemoryClass::Derived;
    if let Some(data) = data {
        memory.data = data.clone();
    }
    memory.superseded_by = superseded_by.map(str::to_string);
    store.write(memory).await?;
    Ok(())
}

/// Whether the stored row still mirrors its source: a derived, semantic-tier
/// row whose title and content equal the source's and whose record type is the
/// one its title prefix implies. The content hash alone cannot tell — it lives
/// in `derived_index_state` and never sees the row, so a row overwritten by
/// another writer would be skipped for ever. A missing row does not match.
async fn row_matches_source(
    store: &dyn MemoryStoreTrait,
    memory_id: &str,
    source: &SourceRecord,
) -> Result<bool> {
    Ok(match store.get_memory(memory_id).await? {
        Some(row) => {
            row.record_class == MemoryClass::Derived
                && row.tier == MemoryTier::Semantic
                && row.title == source.title
                && row.content == source.content
                && row.record_type == MemoryRecordType::from_title(&source.title)
                && source.data.as_ref().is_none_or(|data| row.data == *data)
        }
        None => false,
    })
}

// ── Scanning ────────────────────────────────────────────────────────────────

/// Everything one scan pass produced, plus the machine-corpus guard signal.
struct ScannedSources {
    /// Digest sources from every family, machine records included.
    sources: Vec<SourceRecord>,
    /// Parsed PROJECT knowledge records (supersede-metadata resolution).
    knowledge: Vec<KnowledgeRecord>,
    /// Parsed MACHINE knowledge records (same resolution, own key family).
    machine_knowledge: Vec<KnowledgeRecord>,
    /// Per-source problems (degraded parses, unreadable files).
    errors: Vec<String>,
    /// The machine root was configured but could not be listed: keep every
    /// existing `machine:` state key instead of treating its records as
    /// vanished.
    machine_retained: bool,
}

/// Scan all source kinds into records (+ non-fatal per-source errors):
/// plans, reviews, the knowledge corpus, the machine knowledge corpus, and
/// the backlog.
fn scan_sources(
    plans_dir: &Path,
    backlog_path: &Path,
    knowledge_dir: Option<&Path>,
    machine_knowledge_dir: Option<&Path>,
    config: &MemorySearchConfig,
) -> ScannedSources {
    let mut out = Vec::new();
    let mut knowledge = Vec::new();
    let mut machine_knowledge = Vec::new();
    let mut errors = Vec::new();
    scan_plans(plans_dir, &mut out, &mut errors, config);
    // The reviews dir is the plans dir's sibling (`.coding/reviews/`).
    if let Some(reviews_dir) = plans_dir.parent().map(|p| p.join("reviews")) {
        scan_reviews(&reviews_dir, &mut out, &mut errors, config);
    }
    if let Some(knowledge_dir) = knowledge_dir {
        scan_knowledge(
            knowledge_dir,
            false,
            &mut out,
            &mut knowledge,
            &mut errors,
            config,
        );
    }
    // The machine corpus (`<config dir>/knowledge/`) is shared by every
    // project on the machine and indexed READ-ONLY, in the same pass, so the
    // removal detection sees its `machine:` keys (plan d3336a8a step 8). A
    // root that cannot be listed right now (never created, or a transient
    // failure) keeps its rows rather than reading as "every machine record
    // vanished".
    let mut machine_retained = false;
    if let Some(machine_dir) = machine_knowledge_dir {
        if std::fs::read_dir(machine_dir).is_ok() {
            scan_knowledge(
                machine_dir,
                true,
                &mut out,
                &mut machine_knowledge,
                &mut errors,
                config,
            );
        } else {
            machine_retained = true;
        }
    }
    if let Some(specs_dir) = plans_dir.parent().map(|p| p.join("openspec/specs")) {
        scan_openspec(&specs_dir, &mut out, &mut errors, config);
    }
    scan_backlog(backlog_path, &mut out, &mut errors, config);
    ScannedSources {
        sources: out,
        knowledge,
        machine_knowledge,
        errors,
        machine_retained,
    }
}

/// Cheap staleness pre-check for the startup reconciliation: does the
/// on-disk corpus (plans, reviews, knowledge, the machine knowledge corpus,
/// OpenSpec requirements, backlog) differ from what the derived index state
/// already covers? Walks the same sources the indexer scans, compares content
/// hashes against `derived_index_state`, and includes removal detection (a
/// state key with no on-disk source is a change). A missing/empty state table
/// (fresh project, or a deleted `memory.db` awaiting a rebuild) counts as
/// stale — the run then rebuilds from the files, which are the truth.
///
/// `machine_knowledge_dir` mirrors [`index_derived`]: a machine record
/// written by ANOTHER instance makes this project's store stale, so the
/// live-settings watcher's reconcile picks it up. A machine root that cannot
/// be listed keeps its `machine:` keys (never "vanished").
///
/// This is what lets the startup reconcile stay SILENT when nothing
/// changed (no events, no dialog) and only stream progress + show the
/// wait dialog when the corpus actually drifted (a git merge landed, a
/// record was edited, the DB was deleted).
pub async fn corpus_is_stale(
    store: &dyn MemoryStoreTrait,
    plans_dir: &Path,
    backlog_path: &Path,
    machine_knowledge_dir: Option<&Path>,
) -> Result<bool> {
    let plans = plans_dir.to_path_buf();
    let backlog = backlog_path.to_path_buf();
    let knowledge_dir = plans_dir
        .parent()
        .map(|p| p.join(KNOWLEDGE_DIR_NAME));
    let machine = machine_knowledge_dir.map(Path::to_path_buf);
    let config = store.memory_search_config();
    let scanned = tokio::task::spawn_blocking(move || {
        scan_sources(
            &plans,
            &backlog,
            knowledge_dir.as_deref(),
            machine.as_deref(),
            &config,
        )
    })
    .await
    .map_err(|e| Error::Memory(format!("staleness scan task failed: {e}")))?;

    let state_keys = store.index_state_keys().await?;
    let mut seen: HashSet<String> = HashSet::with_capacity(scanned.sources.len());
    for source in &scanned.sources {
        seen.insert(source.key.clone());
        match store.index_state_get(&source.key).await? {
            Some((old_hash, _)) if old_hash == content_hash(source) => {
                // The hash lives in the state table and never sees the row —
                // a row that drifted from its (unchanged) source must count
                // as stale so the startup reconcile repairs it.
                let memory_id =
                    Uuid::new_v5(&Uuid::NAMESPACE_URL, source.key.as_bytes()).to_string();
                if !row_matches_source(store, &memory_id, source).await? {
                    return Ok(true);
                }
            }
            _ => return Ok(true), // new or changed source
        }
    }
    // Removal detection: any indexed key whose source vanished is stale —
    // except a `machine:` key while the machine root could not be listed.
    if state_keys
        .iter()
        .any(|k| !seen.contains(k) && !(scanned.machine_retained && k.starts_with(MACHINE_KEY_PREFIX)))
    {
        return Ok(true);
    }
    // A scan error (unreadable source) is not "stale" — the index run would
    // report it; treat it as unchanged so the dialog doesn't appear for a
    // transient read failure (the error surfaces in the report instead).
    if !scanned.errors.is_empty() {
        eprintln!("warning: reconcile staleness scan: {:?}", scanned.errors);
    }
    Ok(false)
}

// ── Helpers ─────────────────────────────────────────────────────────────────

/// The first non-empty, non-heading line — the fallback gist for legacy
/// files without structured sections.
fn first_content_line(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
}

/// Assemble a two-line digest that ALWAYS fits `budget`: the pointer line is
/// mandatory; the gist is char-safely truncated to the room that remains.
/// (A digest that loses its pointer is useless — pointer-first by
/// construction, not by after-the-fact truncation.) Shared with the finish
/// auto-capture (`finish_capture`) so both digest builders stay in sync.
pub(crate) fn budgeted_digest(gist: &str, pointer: &str, budget: usize) -> String {
    let room = budget.saturating_sub(pointer.chars().count() + 1);
    let gist: String = gist.chars().take(room).collect();
    if gist.is_empty() {
        pointer.to_string()
    } else {
        format!("{gist}\n{pointer}")
    }
}

/// Cap a memory title — plan/review headings can run to a paragraph, but the
/// title is a label, not the digest.
fn truncate_title(title: &str) -> String {
    const MAX_TITLE: usize = 120;
    if title.chars().count() <= MAX_TITLE {
        title.to_string()
    } else {
        title.chars().take(MAX_TITLE).collect()
    }
}

/// The first commit-hash-looking token in the text (7–40 lowercase hex with
/// at least one digit, so words like `facaded` don't false-positive).
/// Plan-referenced commits only — the indexer NEVER walks git log. Shared
/// with the finish auto-capture (`finish_capture`).
pub(crate) fn first_commit_hash(text: &str) -> Option<&str> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"\b[0-9a-f]{7,40}\b").expect("commit-hash regex compiles")
    });
    re.find_iter(text)
        .map(|m| m.as_str())
        .find(|s| s.bytes().any(|b| b.is_ascii_digit()))
}

/// FNV-1a 64-bit over title + content — a tiny persist-stable content hash
/// for the incremental skip check. (std's DefaultHasher is explicitly NOT
/// stable across builds, so it must never be persisted; a sha2 dependency
/// would be overkill here.)
fn content_hash(source: &SourceRecord) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in source
        .title
        .as_bytes()
        .iter()
        .chain(source.content.as_bytes())
    {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Wall-clock seconds since the Unix epoch — `created_at` for new derived
/// memories (indexing happens live; re-indexes keep the original stamp via
/// `update_memory`).
fn utc_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
