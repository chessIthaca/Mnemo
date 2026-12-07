// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `memory_search` — the single read path into the semantic memory system.
//!
//! One tool replaces six (`memory_recall`, `memory_list`, `plans_search`,
//! `reviews_search`, `past_fixes`, `context_pack`) that differed only by
//! parameter values: a record-type constant, a tier, or the presence of a
//! query. Read-only (auto-run); ranking goes through the store's normal
//! recall pipeline, so per-class derived caps and recency decay apply
//! automatically and a large indexed corpus stays bounded.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use crate::memory::health;
use crate::memory::{MemoryFilter, MemoryRecordType, MemoryStoreTrait};
use crate::provider::ToolSchema;
use crate::tool::{SafetyLevel, Tool, ToolCategory, ToolResult};

/// The output cap for `memory_search` SEARCH mode — sized so a full
/// DEFAULT page (limit 12, worst-case ~200-char content digests ≈
/// 12 × ~360 chars ≈ 4.4 KB) survives untruncated: the chat's expandable
/// matched-hits card parses exactly this row list, and a truncated page
/// would offer fewer expandable rows than the card's "N matched" chip
/// (backlog 41f39672 review finding 1, 2026-09-17). Explicit larger
/// limits may still exceed it — the truncation note then rides the
/// output. (Successor of the old CONTEXT_PACK_CAP_CHARS 2048, which
/// despite its name governed search output.)
const SEARCH_CAP_CHARS: usize = 6144;

/// The `[cites moved paths: a -> b; c gone]` suffix for a hit whose knowledge
/// file cites paths the repo has moved past — the memory check pass stamps
/// `data.moved_paths` (plan 373dec00 step 5). Empty for an unaffected row.
///
/// At most [`health::ANNOTATION_MAX_ENTRIES`] entries render, then `+N more`,
/// so a record citing dozens of gone paths cannot blow `SEARCH_CAP_CHARS`.
fn moved_paths_note(data: &serde_json::Value) -> String {
    let Some(entries) = data
        .get(health::MOVED_PATHS_KEY)
        .and_then(|value| value.as_array())
    else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    for entry in entries.iter().take(health::ANNOTATION_MAX_ENTRIES) {
        let Some(from) = entry.get("from").and_then(|value| value.as_str()) else {
            continue;
        };
        match entry.get("to").and_then(|value| value.as_str()) {
            Some(to) => parts.push(format!("{from} -> {to}")),
            None => parts.push(format!("{from} gone")),
        }
    }
    if parts.is_empty() {
        return String::new();
    }
    if entries.len() > health::ANNOTATION_MAX_ENTRIES {
        parts.push(format!(
            "+{} more",
            entries.len() - health::ANNOTATION_MAX_ENTRIES
        ));
    }
    format!(" [cites moved paths: {}]", parts.join("; "))
}

/// How many entries a provenance suffix names before it says `+N more`.
const PROVENANCE_MAX_ENTRIES: usize = 5;

/// The `[sources gone: test:foo, plan:abc]` suffix for a hit whose knowledge
/// record names sources the repo no longer has — the memory check pass stamps
/// `data.sources_gone` (plan 466cf90e). Empty for an unaffected row.
///
/// At most [`PROVENANCE_MAX_ENTRIES`] entries render, then `+N more`, so a
/// record naming dozens of dead sources cannot blow `SEARCH_CAP_CHARS`.
fn sources_gone_note(data: &serde_json::Value) -> String {
    let Some(entries) = data
        .get(health::SOURCES_GONE_KEY)
        .and_then(|value| value.as_array())
    else {
        return String::new();
    };
    let mut parts: Vec<String> = entries
        .iter()
        .take(PROVENANCE_MAX_ENTRIES)
        .filter_map(|entry| entry.as_str().map(str::to_string))
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    if entries.len() > PROVENANCE_MAX_ENTRIES {
        parts.push(format!(
            "+{} more",
            entries.len() - PROVENANCE_MAX_ENTRIES
        ));
    }
    format!(" [sources gone: {}]", parts.join(", "))
}

/// The `[changed since written: 3 commits to src/a.rs]` suffix for a hit whose
/// cited files moved on since the commit it was written against — the memory
/// check pass stamps `data.changed_since` (plan 466cf90e). Empty for an
/// unaffected row.
///
/// At most [`PROVENANCE_MAX_ENTRIES`] paths render, then `+N more`.
fn changed_since_note(data: &serde_json::Value) -> String {
    let Some(changed) = data.get(health::CHANGED_SINCE_KEY) else {
        return String::new();
    };
    let commits = changed
        .get("commits")
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    if commits == 0 {
        return String::new();
    }
    let noun = if commits == 1 { "commit" } else { "commits" };
    let paths: Vec<String> = changed
        .get("paths")
        .and_then(|value| value.as_array())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut named: Vec<String> = paths
        .iter()
        .take(PROVENANCE_MAX_ENTRIES)
        .cloned()
        .collect();
    if paths.len() > PROVENANCE_MAX_ENTRIES {
        named.push(format!("+{} more", paths.len() - PROVENANCE_MAX_ENTRIES));
    }
    if named.is_empty() {
        return format!(" [changed since written: {commits} {noun}]");
    }
    format!(
        " [changed since written: {commits} {noun} to {}]",
        named.join(", ")
    )
}

/// Format one scored memory as a recall-style line — the same
/// `[tier] title (id: …, score: …)` shape as `memory_recall` (the frontend
/// parser's regexes match it), with the content capped at 200 chars.
fn format_hit(sm: &crate::memory::ScoredMemory) -> String {
    // Superseded rows only appear when the caller opted into history — flag
    // them so a stale fact is never mistaken for live knowledge. The suffix
    // sits AFTER the pinned "(id/score/strength)" group so the frontend
    // parser's tier/title/snippet regexes are unaffected.
    let superseded = if sm.memory.superseded_by.is_some() {
        " [superseded]"
    } else {
        ""
    };
    // Quarantined rows likewise only appear when the caller opted into
    // the sweep's finds — flag them so a malformed record is never
    // mistaken for live knowledge (backlog c68a8c3b).
    let quarantined = if sm.memory.quarantined.is_some() {
        " [quarantined]"
    } else {
        ""
    };
    // A claim that does not say how it is known (plan 373dec00 step 4):
    // flag it so an unverified recollection is never mistaken for checked
    // knowledge. The suffix sits AFTER the pinned "(id/score/strength)"
    // group, with the other tags, so the frontend parser still matches.
    let unconfirmed = if sm.memory.is_unconfirmed() {
        " [unconfirmed]"
    } else {
        ""
    };
    // A knowledge record whose cited source paths the repo has moved past:
    // say so before the agent trusts the claim (the memory check pass stamps
    // `data.moved_paths`; plan 373dec00 step 5).
    // A record indexed from the MACHINE knowledge corpus (`<config dir>/
    // knowledge/`, plan d3336a8a step 8) holds for every project on the
    // machine — label it so a project-specific claim is never confused with a
    // shared one. Like the tags below it sits AFTER the pinned
    // "(id/score/strength)" group, so the frontend parser still matches.
    let machine = if is_machine_record(&sm.memory) {
        " [machine]"
    } else {
        ""
    };
    let moved = moved_paths_note(&sm.memory.data);
    // A record naming sources the repo no longer has, or whose cited code has
    // moved on since it was written (plan 466cf90e): say so where the reader
    // decides whether to trust it, after the moved-path mark.
    let sources_gone = sources_gone_note(&sm.memory.data);
    let changed_since = changed_since_note(&sm.memory.data);
    format!(
        "[{}] {} (id: {}, score: {:.2}, strength: {:.2}){}{}{}{}{}{}{}\n  {}\n\n",
        sm.memory.tier,
        sm.memory.title,
        sm.memory.id,
        sm.score,
        sm.memory.strength,
        machine,
        superseded,
        quarantined,
        unconfirmed,
        moved,
        sources_gone,
        changed_since,
        sm.memory.content.chars().take(200).collect::<String>(),
    )
}

/// Whether a memory row came from the MACHINE knowledge corpus rather than
/// this project's own (its derived-metadata `data.source` is `"machine"`).
fn is_machine_record(m: &crate::memory::Memory) -> bool {
    m.data.get("source").and_then(|v| v.as_str()) == Some(crate::memory::indexer::MACHINE_SOURCE)
}

/// Arguments for `memory_search` — the union of the six read tools it
/// replaced. Every field is optional: the presence of `query` is what selects
/// SEARCH mode over BROWSE mode.
#[derive(Debug, Deserialize, Default)]
struct MemorySearchArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    record_type: Option<String>,
    #[serde(default)]
    tier: Option<String>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    include_superseded: bool,
    /// Include quarantined records (the startup digest-integrity sweep's
    /// finds — recoverable history), annotated `[quarantined]`.
    #[serde(default)]
    include_quarantined: bool,
}

/// `memory_search` — the single read path into the memory store.
///
/// Replaces six tools that were one decision wearing six hats: `memory_recall`
/// (search all tiers), `memory_list` (browse with no query), `plans_search` /
/// `reviews_search` / `past_fixes` (the SAME `typed_recall` function with
/// three different `MemoryRecordType` constants) and `context_pack` (search
/// across all record types).
///
/// They differed only by parameter values, never by what the caller had to
/// decide — so the model paid ~3.3k characters of schema to be handed an
/// arbitrary six-way choice, on top of the real decision ("should I look
/// something up?"). The MANDATORY triggers that used to be attached to the
/// tool *names* now live in TOOL STRATEGY, attached to `record_type` values.
///
/// Two modes, selected by `query`:
/// - **absent** → BROWSE: `list_filtered`, newest first, one line per record.
/// - **present** → SEARCH: ranked `recall`, the `[tier] title (id, score,
///   strength)` shape the frontend's memory parser matches.
pub struct MemorySearchTool {
    store: Arc<dyn MemoryStoreTrait>,
}

impl MemorySearchTool {
    pub fn new(store: Arc<dyn MemoryStoreTrait>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Tool for MemorySearchTool {
    fn name(&self) -> &str {
        "memory_search"
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Memory
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "memory_search",
            "Read the memory store — the ONE way to look anything up. With a \
             `query` it ranks matches semantically; without one it browses \
             newest-first. Narrow with `record_type`, `tier` or `prefix`. A \
             typed record carries the gist plus a path/commit pointer: read \
             the file for detail.",
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Natural-language query. Omit to browse instead of search."},
                    "record_type": {"type": "string", "enum": ["spec", "decision", "bug", "plan", "how", "review", "none"], "description": "Restrict to one typed-record class. Omit to span all of them."},
                    "tier": {"type": "string", "enum": ["working", "episodic", "semantic", "procedural"], "description": "Optional: restrict to one tier."},
                    "prefix": {"type": "string", "description": "Optional: title starts-with filter (case-sensitive), e.g. \"BUG: login\"."},
                    "limit": {"type": "integer", "description": "Max rows (default 12 searching, 50 browsing)."},
                    "include_superseded": {"type": "boolean", "description": "Include superseded records (history), annotated [superseded]. Default false."},
                    "include_quarantined": {"type": "boolean", "description": "Include quarantined records (recoverable history), annotated [quarantined]. Default false."}
                }
            }),
        )
    }

    fn safety(&self) -> SafetyLevel {
        SafetyLevel::AutoRun
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args: MemorySearchArgs = match serde_json::from_value(args.clone()) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(crate::tool::error_message::sanitize_arguments_error_with(self.name(), &e, &args)),
        };

        let mut filter = MemoryFilter::new();
        if let Some(tier_str) = &args.tier {
            match crate::memory::MemoryTier::from_str_opt(tier_str) {
                Some(t) => filter = filter.tier(t),
                None => return ToolResult::error(format!("unknown tier '{tier_str}'")),
            }
        }
        if let Some(rt_str) = &args.record_type {
            match MemoryRecordType::from_str_opt(rt_str) {
                Some(rt) => filter = filter.record_type(rt),
                None => {
                    return ToolResult::error(format!(
                        "unknown record_type '{rt_str}' — valid: spec, decision, bug, plan, how, review, none"
                    ))
                }
            }
        }
        if let Some(prefix) = &args.prefix {
            filter = filter.title_prefix(prefix.clone());
        }
        if args.include_superseded {
            filter = filter.include_superseded();
        }
        if args.include_quarantined {
            filter = filter.include_quarantined();
        }

        let query = args
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty());
        match query {
            // ── BROWSE ──────────────────────────────────────────────────
            None => {
                filter = filter.limit(args.limit.unwrap_or(50));
                match self.store.list_filtered(&filter).await {
                    Ok(memories) => {
                        if memories.is_empty() {
                            return ToolResult::success("no memories match the filter");
                        }
                        let mut out = format!("{} memories (newest first):\n\n", memories.len());
                        for m in &memories {
                            let superseded = if m.superseded_by.is_some() {
                                " [superseded]"
                            } else {
                                ""
                            };
                            // Quarantined rows likewise only appear on an
                            // explicit history opt-in — flag them (backlog
                            // c68a8c3b).
                            let quarantined = if m.quarantined.is_some() {
                                " [quarantined]"
                            } else {
                                ""
                            };
                            // The same tags as a search hit, in the same
                            // order, after the title (plan 373dec00 step 4).
                            let unconfirmed = if m.is_unconfirmed() {
                                " [unconfirmed]"
                            } else {
                                ""
                            };
                            let moved = moved_paths_note(&m.data);
                            // The same provenance marks as a search hit, in the
                            // same order (plan 466cf90e).
                            let sources_gone = sources_gone_note(&m.data);
                            let changed_since = changed_since_note(&m.data);
                            // A machine-corpus record (plan d3336a8a step 8)
                            // leads the tags in browse too — same tag, same
                            // place, whether searched or listed.
                            let machine = if is_machine_record(m) {
                                " [machine]"
                            } else {
                                ""
                            };
                            out.push_str(&format!(
                                "{}  {}  {}  {}  {}{}{}{}{}{}{}{}\n",
                                m.id,
                                m.tier,
                                m.record_type,
                                crate::tool::memory::format_epoch_date(m.created_at),
                                m.title,
                                machine,
                                superseded,
                                quarantined,
                                unconfirmed,
                                moved,
                                sources_gone,
                                changed_since,
                            ));
                        }
                        ToolResult::success(out)
                    }
                    Err(e) => ToolResult::error(format!("failed to list memories: {e}")),
                }
            }
            // ── SEARCH ──────────────────────────────────────────────────
            Some(q) => {
                filter = filter.limit(args.limit.unwrap_or(12));
                match self.store.recall(q, &filter).await {
                    Ok(results) => {
                        if results.is_empty() {
                            return ToolResult::success("no memories matched the query");
                        }
                        let mut out = format!("{} memories matched:\n\n", results.len());
                        for sm in &results {
                            out.push_str(&format_hit(sm));
                        }
                        // Beyond a full default page (SEARCH_CAP_CHARS —
                        // see the const), keep the bundle bounded; the
                        // note tells the model to narrow the query.
                        if out.chars().count() > SEARCH_CAP_CHARS {
                            out = out.chars().take(SEARCH_CAP_CHARS).collect();
                            out.push_str("\n… [truncated — narrow the query]");
                        }
                        ToolResult::success(out)
                    }
                    Err(e) => ToolResult::error(format!("failed to search memories: {e}")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::embedder::HashEmbedder;
    use crate::memory::{Memory, MemoryClass, MemoryStore, MemoryTier};

    fn make_store() -> Arc<dyn MemoryStoreTrait> {
        let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap())
    }

    /// Seed a store with one record of each typed class (authored) plus one
    /// derived PLAN digest, all mentioning a shared keyword.
    async fn seed(store: &Arc<dyn MemoryStoreTrait>) {
        for (title, content) in [
            (
                "PLAN: storage migration",
                "migrate storage to sqlite with a plan file",
            ),
            (
                "REVIEW: storage review",
                "review verdict: pass, 2 findings, report path",
            ),
            (
                "BUG: storage crash",
                "root cause: unwrap on None in storage open",
            ),
            ("DECISION: storage engine", "we use sqlite for storage"),
            (
                "SPEC: storage api",
                "the storage api exposes open/close/read",
            ),
        ] {
            store
                .write(Memory::new(MemoryTier::Semantic, title, content, 1000))
                .await
                .unwrap();
        }
        // One derived PLAN digest (indexer-style) — must rank through the
        // same pipeline and be capped by the per-class backstop.
        let mut derived = Memory::new(
            MemoryTier::Semantic,
            "PLAN: derived digest",
            "indexer-built plan digest about storage",
            1000,
        );
        derived.record_class = MemoryClass::Derived;
        store.write(derived).await.unwrap();
    }

    #[tokio::test]
    async fn record_type_scopes_the_search() {
        // What plans_search / reviews_search / past_fixes each used to be:
        // the same query, narrowed by one record_type constant.
        let store = make_store();
        seed(&store).await;
        let tool = MemorySearchTool::new(store);

        for (record_type, marker, absent) in [
            ("plan", "PLAN:", "REVIEW:"),
            ("review", "REVIEW:", "BUG:"),
            ("bug", "BUG:", "PLAN:"),
        ] {
            let result = tool
                .execute(json!({"query": "storage", "record_type": record_type}))
                .await;
            assert!(result.success, "{}", result.output);
            assert!(
                result.output.contains(marker),
                "{record_type} search surfaces {marker}: {}",
                result.output
            );
            assert!(
                !result.output.contains(absent),
                "{record_type} search excludes {absent}: {}",
                result.output
            );
        }
    }

    #[tokio::test]
    async fn search_marks_rows_without_evidence_unconfirmed() {
        // Plan 373dec00 step 4: an unconfirmed claim is flagged in SEARCH and
        // BROWSE, as a SUFFIX after the pinned `(id/score/strength)` group —
        // a leading tag would read as the tier to the frontend's parser.
        let store = make_store();
        let mut confirmed = Memory::new(
            MemoryTier::Semantic,
            "SPEC: the clamp",
            "the clamp guards the storage pipeline",
            1000,
        );
        confirmed.data = serde_json::json!({ "evidence": "tests/clamp.rs::guards" });
        store.write(confirmed).await.unwrap();
        store
            .write(Memory::new(
                MemoryTier::Semantic,
                "SPEC: the hatch",
                "the hatch guards the storage pipeline",
                1000,
            ))
            .await
            .unwrap();
        let tool = MemorySearchTool::new(store);

        let result = tool.execute(json!({"query": "clamp hatch storage"})).await;
        assert!(result.success, "{}", result.output);
        let confirmed_line = result
            .output
            .lines()
            .find(|line| line.contains("the clamp"))
            .unwrap_or_else(|| panic!("confirmed hit missing: {}", result.output));
        let unconfirmed_line = result
            .output
            .lines()
            .find(|line| line.contains("the hatch"))
            .unwrap_or_else(|| panic!("unconfirmed hit missing: {}", result.output));
        assert!(
            !confirmed_line.contains("[unconfirmed]"),
            "an evidenced row is not marked: {confirmed_line}"
        );
        assert!(
            unconfirmed_line.ends_with("[unconfirmed]"),
            "the unconfirmed row carries the suffix: {unconfirmed_line}"
        );
        let group_end = unconfirmed_line.find("strength: ").expect("pinned group");
        assert!(
            unconfirmed_line[group_end..].contains("[unconfirmed]"),
            "the suffix sits after the (id, score, strength) group: {unconfirmed_line}"
        );

        // BROWSE carries the same tag, in the same position.
        let browse = tool.execute(json!({})).await;
        assert!(browse.success, "{}", browse.output);
        let browse_unconfirmed = browse
            .output
            .lines()
            .find(|line| line.contains("the hatch"))
            .unwrap();
        assert!(
            browse_unconfirmed.ends_with("[unconfirmed]"),
            "browse marks it too: {browse_unconfirmed}"
        );
        assert!(
            !browse
                .output
                .lines()
                .find(|line| line.contains("the clamp"))
                .unwrap()
                .contains("[unconfirmed]"),
            "and does not mark the evidenced row: {}",
            browse.output
        );
    }

    #[tokio::test]
    async fn search_without_record_type_spans_all_classes_and_stays_capped() {
        // What context_pack used to be: one query across every record class,
        // pointer-first and bounded.
        let store = make_store();
        seed(&store).await;
        let tool = MemorySearchTool::new(store);
        let result = tool.execute(json!({"query": "storage"})).await;
        assert!(result.success, "{}", result.output);
        assert!(result.output.contains("PLAN:"), "{}", result.output);
        assert!(result.output.contains("REVIEW:"), "{}", result.output);
        assert!(result.output.contains("BUG:"), "{}", result.output);
        assert!(result.output.contains("(id: "), "{}", result.output);
        assert!(result.output.contains("score:"), "{}", result.output);

        // A store with many hits must not blow the budget.
        let big = make_store();
        for i in 0..40 {
            big.write(Memory::new(
                MemoryTier::Semantic,
                format!("PLAN: digest {i}"),
                format!("storage plan digest number {i} with a long tail of detail"),
                1000,
            ))
            .await
            .unwrap();
        }
        let tool = MemorySearchTool::new(big);
        let result = tool.execute(json!({"query": "storage"})).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.chars().count() <= SEARCH_CAP_CHARS + 128,
            "bundle stays near the cap: {} chars",
            result.output.chars().count()
        );
    }

    #[tokio::test]
    async fn search_default_page_survives_untruncated() {
        // Backlog 41f39672 review finding 1: the search-mode cap must let a
        // full DEFAULT page (limit 12) through untruncated — the expandable
        // matched-hits card parses exactly these rows, and its chip says
        // "12 matched" while a truncated page would offer fewer rows.
        let store = make_store();
        for i in 0..12 {
            store
                .write(Memory::new(
                    MemoryTier::Semantic,
                    format!("PLAN: page row {i}"),
                    format!("storage digest {i} {}", "x".repeat(180)),
                    1000,
                ))
                .await
                .unwrap();
        }
        let tool = MemorySearchTool::new(store);
        let result = tool.execute(json!({"query": "storage"})).await;
        assert!(result.success, "{}", result.output);
        assert_eq!(
            result.output.matches("(id: ").count(),
            12,
            "all 12 default-page rows present: {}",
            result.output
        );
        assert!(
            !result.output.contains("[truncated"),
            "a full default page is never truncated: {}",
            result.output
        );

        // An explicitly huge page still truncates gracefully with the note.
        let big = make_store();
        for i in 0..30 {
            big.write(Memory::new(
                MemoryTier::Semantic,
                format!("PLAN: wide row {i}"),
                format!("storage digest {i} {}", "y".repeat(180)),
                1000,
            ))
            .await
            .unwrap();
        }
        let tool = MemorySearchTool::new(big);
        let result = tool.execute(json!({"query": "storage", "limit": 30})).await;
        assert!(result.success, "{}", result.output);
        assert!(
            result.output.contains("[truncated"),
            "an over-cap explicit page still truncates: {}",
            result.output
        );
    }

    #[tokio::test]
    async fn omitting_the_query_browses_instead_of_searching() {
        // What memory_list used to be. The presence of `query` is the only
        // thing that selects between the two modes.
        let store = make_store();
        seed(&store).await;
        let tool = MemorySearchTool::new(store);

        let browsed = tool.execute(json!({})).await;
        assert!(browsed.success, "{}", browsed.output);
        assert!(
            browsed.output.contains("newest first"),
            "browse mode lists newest-first: {}",
            browsed.output
        );

        // Browsing accepts the same narrowing filters as searching.
        let typed = tool.execute(json!({"record_type": "bug"})).await;
        assert!(typed.success, "{}", typed.output);
        assert!(typed.output.contains("BUG:"), "{}", typed.output);
        assert!(!typed.output.contains("REVIEW:"), "{}", typed.output);

        // An empty/whitespace query is treated as absent rather than as a
        // query that matches nothing — a model emitting "" still gets a
        // useful browse instead of a dead end.
        let blank = tool.execute(json!({"query": "   "})).await;
        assert!(blank.success, "{}", blank.output);
        assert!(blank.output.contains("newest first"), "{}", blank.output);
    }

    #[tokio::test]
    async fn empty_store_returns_no_match_success() {
        let store = make_store();
        let tool = MemorySearchTool::new(store);
        for args in [
            json!({"query": "x"}),
            json!({"query": "x", "record_type": "plan"}),
            json!({"query": "x", "record_type": "bug"}),
            json!({}),
        ] {
            let result = tool.execute(args.clone()).await;
            assert!(result.success, "{args}: {}", result.output);
            assert!(
                result.output.starts_with("no memories"),
                "{args}: {}",
                result.output
            );
        }
    }

    #[tokio::test]
    async fn unknown_filter_values_error_with_the_valid_set() {
        let tool = MemorySearchTool::new(make_store());
        let r = tool
            .execute(json!({"query": "x", "record_type": "nope"}))
            .await;
        assert!(!r.success);
        assert!(r.output.contains("spec, decision, bug"), "{}", r.output);

        let r = tool.execute(json!({"query": "x", "tier": "nope"})).await;
        assert!(!r.success);
        assert!(r.output.contains("unknown tier"), "{}", r.output);
    }

    #[tokio::test]
    async fn superseded_records_stay_hidden_by_default() {
        let store = make_store();
        let old_id = store
            .write(Memory::new(
                MemoryTier::Semantic,
                "BUG: old crash",
                "old root cause: null deref",
                1000,
            ))
            .await
            .unwrap();
        store
            .supersede_memory(
                &old_id,
                Memory::new(
                    MemoryTier::Semantic,
                    "BUG: old crash",
                    "new root cause: use-after-free",
                    1001,
                ),
            )
            .await
            .unwrap();
        let tool = MemorySearchTool::new(store);
        let result = tool
            .execute(json!({"query": "crash", "record_type": "bug"}))
            .await;
        assert!(result.success, "{}", result.output);
        assert!(
            !result.output.contains("null deref"),
            "superseded content stays hidden: {}",
            result.output
        );
        assert!(
            result.output.contains("use-after-free"),
            "{}",
            result.output
        );

        // ...and opting into history brings it back, annotated.
        let hist = tool
            .execute(json!({"query": "crash", "record_type": "bug", "include_superseded": true}))
            .await;
        assert!(hist.success, "{}", hist.output);
        assert!(hist.output.contains("[superseded]"), "{}", hist.output);
    }

    /// A record indexed from the MACHINE corpus (`data.source = "machine"`)
    /// carries the `[machine]` label in search results, in browse, and in the
    /// prompt's recalled block — so a claim that holds for every project on
    /// the machine is never mistaken for this project's own (plan d3336a8a
    /// step 8).
    #[tokio::test]
    async fn machine_record_carries_the_machine_label() {
        let store = make_store();
        let mut shared = Memory::new(
            MemoryTier::Semantic,
            "HOW: one embedding host per machine",
            "every instance attaches to the same mnemo-models process",
            1000,
        );
        shared.id = "machine-row".to_string();
        shared.record_class = MemoryClass::Derived;
        shared.data = json!({
            "kind": "knowledge",
            "rel_path": "how/2026-11-19-embedding-host.md",
            "source": "machine",
        });
        store.write(shared).await.unwrap();
        store
            .write(Memory::new(
                MemoryTier::Semantic,
                "HOW: this project builds",
                "this project builds with cargo here",
                1000,
            ))
            .await
            .unwrap();

        let labelled = "HOW: one embedding host per machine [machine]";
        // Search output places the tag right after the pinned
        // "(id/score/strength)" group, so the frontend parser still matches.
        let searched = MemorySearchTool::new(store.clone())
            .execute(json!({"query": "shared mnemo-models embedding host"}))
            .await;
        assert!(searched.success, "{}", searched.output);
        assert!(searched.output.contains(") [machine]"), "{}", searched.output);

        // Browse: the same tag right after the title.
        let browsed = MemorySearchTool::new(store.clone())
            .execute(json!({}))
            .await;
        assert!(browsed.success, "{}", browsed.output);
        assert!(browsed.output.contains(labelled), "{}", browsed.output);
        assert!(
            !browsed.output.contains("HOW: this project builds [machine]"),
            "a project row carries no machine label: {}",
            browsed.output
        );

        // The prompt's recalled block renders the same tag.
        let memory = store
            .get_memory("machine-row")
            .await
            .unwrap()
            .expect("machine row");
        let block = crate::agent::prompt::format_recall_context(&[crate::memory::ScoredMemory {
            memory,
            score: 0.9,
        }]);
        assert!(block.contains(labelled), "{block}");
    }
}
