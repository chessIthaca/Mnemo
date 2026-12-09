// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Cross-tool steering helpers — structural nudges that surface memory at
//! tool-choice points.
//!
//! [`recalled_context_block`] builds the passive `RECALLED CONTEXT` rider
//! shared by `create_plan` (appended to the create result) and `spawn_agent`
//! (appended to the task, which becomes the spawned agent's FIRST PROMPT).
//! Both riders are best-effort: no store, no hits, or any store error yields
//! `None` — the steering must never block or fail the host tool.
//!
//! [`plan_recall_block`] is the narrow variant the Mnemo2 board uses for its
//! `plan_create`: the same fetch and header, but only DECISION/HOW/BUG hits
//! the new plan does not already cite, capped at three.
//!
//! Recency gate: the riders surface CURRENT project context, so broad-query
//! hits older than [`STEERING_MAX_AGE_DAYS`] are silently dropped — a
//! month-old plan/review digest matched by keyword overlap would otherwise
//! ride every plan for months (observed with 2026-08-10/08-14 PLAN digests),
//! and old knowledge stays discoverable via `memory_search`. Bug records are
//! exempt wherever they surface: a recorded root cause is durable knowledge
//! regardless of age, and it is exactly the reuse a rider exists for.

use std::sync::Arc;

use crate::memory::{MemoryFilter, MemoryRecordType, MemoryStoreTrait, MemoryTier};

/// Max age (days) of a rider hit from the BROAD query. The riders surface
/// project context that should be consulted NOW; stale digests matched by
/// keyword overlap are noise riding every plan. Bug records are exempt: a
/// recorded root cause is durable knowledge regardless of age.
const STEERING_MAX_AGE_DAYS: u64 = 14;

/// Wall-clock "now" in unix seconds — the riders' age-gate reference. A
/// single helper so the call sites read cleanly; tests needing a
/// deterministic age boundary use [`recalled_context_block_at`] instead of
/// racing `SystemTime` against this.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Seconds per day (`STEERING_MAX_AGE_DAYS` is in days).
const SECS_PER_DAY: i64 = 86_400;

/// F8: significant title terms for the rider boost — lowercase
/// alphanumeric runs of ≥4 chars (short runs match nearly every title).
fn title_terms(title: &str) -> Vec<String> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 4)
        .map(String::from)
        .collect()
}

/// F11: the working-memory event count at which the consolidation-due note
/// fires (once per session). The 2026-09-15/16 sessions accumulated ~18
/// working events with no surface ever suggesting distillation; 15 is late
/// enough to mark a genuinely long session and early enough to act on.
const CONSOLIDATION_NUDGE_THRESHOLD: usize = 15;

/// F11: fired-once-per-session gate — sessions that already saw (or were
/// due for) the consolidation note never pay for the count query again.
fn nudged_sessions() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static NUDGED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    NUDGED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Reset the fired-once gate (tests only — the gate is process-global).
#[cfg(test)]
pub(crate) fn reset_consolidation_gate() {
    match nudged_sessions().lock() {
        Ok(mut set) => set.clear(),
        Err(poisoned) => poisoned.into_inner().clear(),
    }
}

/// F11: when the session's working-memory row count crosses
/// [`CONSOLIDATION_NUDGE_THRESHOLD`], return the fired-only note directing
/// `memory_consolidate`. The count mirrors consolidation's own session
/// filter (`source_session_ids` contains the id). Best-effort: no store, no
/// session id, or any store error yields `None`; the count query stops for
/// a session once the note has fired (the static gate). The note never blocks
/// or fails the host call.
pub(crate) async fn consolidation_due_note(
    store: Option<&Arc<dyn MemoryStoreTrait>>,
    session_id: Option<&str>,
) -> Option<String> {
    let session_id = session_id?;
    let store = store?;
    // Reserve FIRST and decide under the reservation (hold-and-decide, not
    // check-then-act — review 2026-09-17 finding 2): a concurrent dispatch
    // for the same session sees the reservation and stays silent, so the
    // note fires at most once per session even under interleaving.
    {
        let mut set = match nudged_sessions().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !set.insert(session_id.to_string()) {
            return None; // already nudged — or reserved by an in-flight check
        }
    }
    let n = store
        .list_by_tier(MemoryTier::Working)
        .await
        .ok()
        .map(|working| {
            working
                .iter()
                .filter(|m| m.source_session_ids.iter().any(|s| s == session_id))
                .count()
        });
    let note = match n {
        Some(n) if n >= CONSOLIDATION_NUDGE_THRESHOLD => Some(format!(
            "NOTE: {n} working-memory events accumulated this session — run \
             memory_consolidate(session_id) to distill them"
        )),
        _ => None,
    };
    if note.is_none() {
        // Below the threshold (or the store errored) — release the
        // reservation so a later dispatch retries the count.
        match nudged_sessions().lock() {
            Ok(mut set) => {
                set.remove(session_id);
            }
            Err(poisoned) => {
                poisoned.into_inner().remove(session_id);
            }
        }
    }
    note
}

/// Best-effort passive recall, shared by the `create_plan` and `spawn_agent`
/// riders (each tool's `memory` field). Queries the store PASSIVELY —
/// `recall_peek`, no access bump: being surfaced by a rider is not evidence
/// the knowledge was useful, and a bump here would feed the
/// self-reinforcement loop (diagnosed 2026-08-20). One broad query (8
/// candidates, 3 shown — see `RIDER_CANDIDATES`), plus one targeted
/// `record_type: Bug` query (limit 2) when `bug_query` is given (bug plans)
/// — a recorded root cause is the strongest reuse signal there is. When
/// `title` is given (create_plan), candidates whose TITLE shares a
/// significant term with the plan title are stably promoted before the cap
/// (F8: the broad query alone ranked an on-point SPEC below generic hits).
/// Hits are deduped by id, age-gated (broad hits of the last
/// [`STEERING_MAX_AGE_DAYS`] only; bug records exempt — see the module
/// doc), capped at 5, rendered as `- [<tier>] <title> (id: ...) — <gist>`
/// (gist = first content line, ≤140 chars), and wrapped in the stable
/// `RECALLED CONTEXT (...)` header. Returns `None` on no store, no hits,
/// or any store error — a rider must never block or fail its host tool.
pub(crate) async fn recalled_context_block(
    store: Option<&Arc<dyn MemoryStoreTrait>>,
    title: Option<&str>,
    query: &str,
    bug_query: Option<&str>,
) -> Option<String> {
    recalled_context_block_at(store, title, query, bug_query, now_secs()).await
}

/// [`recalled_context_block`] with an injected clock — the internal shape,
/// kept separate so tests can pin the age boundary deterministically
/// (`now` = the unix-seconds reference for the [`STEERING_MAX_AGE_DAYS`]
/// gate; production goes through [`recalled_context_block`]).
async fn recalled_context_block_at(
    store: Option<&Arc<dyn MemoryStoreTrait>>,
    title: Option<&str>,
    query: &str,
    bug_query: Option<&str>,
    now: i64,
) -> Option<String> {
    /// Rider rows cap — enough to point at prior work, not enough to bloat
    /// the host result.
    const RIDER_HITS: usize = 5;
    /// Max chars of a hit's gist line (pointer-first records carry the gist
    /// in line 1; long bodies must not ride along).
    const GIST_CHARS: usize = 140;
    /// F8: the broad pass fetches MORE candidates than it shows — the
    /// title-term boost needs room to promote an on-point hit ranked below
    /// generic noise.
    const RIDER_CANDIDATES: usize = 8;
    /// F8: how many broad candidates survive into the rider (the historical
    /// limit-3 broad cap; bug-pass hits ride alongside).
    const BROAD_HITS: usize = 3;

    let store = store?;
    let mut hits = store
        .recall_peek(
            query,
            &MemoryFilter {
                limit: Some(RIDER_CANDIDATES),
                ..MemoryFilter::default()
            },
        )
        .await
        .ok()?;
    // Recency gate: drop broad hits older than STEERING_MAX_AGE_DAYS (>=
    // semantics — a hit at exactly the cutoff age is kept). The riders
    // surface *current* project context; a month-old digest matched by
    // keyword overlap is noise riding every plan. Applied HERE, before the
    // bug pass appends its hits, so the bug exemption is structural.
    let min_created = now - (STEERING_MAX_AGE_DAYS as i64) * SECS_PER_DAY;
    hits.retain(|h| h.memory.created_at >= min_created);
    // F8 title-term boost: a candidate whose TITLE shares a significant
    // term with the plan title is stably promoted above the rest before
    // the broad cap. None-title callers (spawn_agent) keep pure rank order.
    if let Some(title) = title {
        let terms = title_terms(title);
        if !terms.is_empty() {
            hits.sort_by_key(|h| {
                let hit_title = h.memory.title.to_lowercase();
                !terms.iter().any(|t| hit_title.contains(t))
            });
        }
    }
    hits.truncate(BROAD_HITS);
    // Bug plans get one extra targeted recall: a recorded root cause may
    // already exist (record_type BUG) — the strongest reuse signal there is.
    // Exempt from the age gate on purpose: durable knowledge never stales,
    // and the exemption needs no special-casing here because the gate ran
    // before these hits were appended.
    if let Some(bug_query) = bug_query {
        if let Ok(mut bug_hits) = store
            .recall_peek(
                bug_query,
                &MemoryFilter {
                    limit: Some(2),
                    record_type: Some(MemoryRecordType::Bug),
                    ..MemoryFilter::default()
                },
            )
            .await
        {
            hits.append(&mut bug_hits);
        }
    }
    // Dedupe by id (a memory can win both queries), cap the rider.
    let mut seen = std::collections::HashSet::new();
    hits.retain(|h| seen.insert(h.memory.id.clone()));
    hits.truncate(RIDER_HITS);
    if hits.is_empty() {
        return None;
    }
    let lines: Vec<String> = hits
        .iter()
        .map(|h| {
            let gist: String = h
                .memory
                .content
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(GIST_CHARS)
                .collect();
            format!(
                "- [{}] {} (id: {}) — {gist}",
                h.memory.tier.as_str(),
                h.memory.title,
                h.memory.id
            )
        })
        .collect();
    Some(format!(
        "\n\nRECALLED CONTEXT ({} hit(s)) — prior knowledge matched this plan; consult it before \
         executing (memory_search for full detail):\n{}\n",
        lines.len(),
        lines.join("\n")
    ))
}

/// The narrow `plan_create` rider the Mnemo2 board appends — the same
/// candidate fetch as [`recalled_context_block`], filtered down to knowledge
/// the new plan does not already carry.
///
/// The curated-memory measurement (2026-12-07, plan fb2770b8) found the broad
/// rider changed a decision in 1 of 20 recalls, arrived after the plan was
/// already written, and spent 48% of its lines on PLAN records (often the
/// plan's own predecessor). So this variant keeps the fetch — one broad
/// `recall_peek` of `RIDER_CANDIDATES`, the [`STEERING_MAX_AGE_DAYS`] gate,
/// the title-term boost, and the bug-plan pass exempt from the age gate — and
/// then keeps only DECISION/HOW/BUG hits: a hit is dropped when `plan_text`
/// names its id (or the first eight characters of it), its knowledge file
/// path, or a plan id its own title/content also names. At most three lines
/// survive; `None` when nothing does.
///
/// `plan_text` is the plan's own text (its context joined with its steps).
/// The `RECALLED CONTEXT` header prefix is load-bearing: the steering marker
/// counts it ([`crate::agent::steering_stats`]).
// Only the app slice calls it (the plan_create rider in src/app/tool/workflow/board.rs); a kernel,headless build (the second-consumer example) compiles this module without it.
#[cfg_attr(not(feature = "app"), allow(dead_code))]
pub(crate) async fn plan_recall_block(
    store: Option<&Arc<dyn MemoryStoreTrait>>,
    title: &str,
    query: &str,
    bug_query: Option<&str>,
    plan_text: &str,
) -> Option<String> {
    plan_recall_block_at(store, title, query, bug_query, plan_text, now_secs()).await
}

/// [`plan_recall_block`] with an injected clock — the internal shape, kept
/// separate so tests can pin the age boundary deterministically (`now` = the
/// unix-seconds reference for the [`STEERING_MAX_AGE_DAYS`] gate; production
/// goes through [`plan_recall_block`]).
#[cfg_attr(not(feature = "app"), allow(dead_code))]
async fn plan_recall_block_at(
    store: Option<&Arc<dyn MemoryStoreTrait>>,
    title: &str,
    query: &str,
    bug_query: Option<&str>,
    plan_text: &str,
    now: i64,
) -> Option<String> {
    /// Narrow-rider rows cap: the measurement's useful hits were few.
    const RIDER_HITS: usize = 3;
    /// Max chars of a hit's gist line (the broad rider's budget).
    const GIST_CHARS: usize = 140;
    /// The broad pass fetches more candidates than it shows, so the
    /// title-term boost and the type filter still find an on-point hit.
    const RIDER_CANDIDATES: usize = 8;
    /// How many broad candidates survive into the rider (as in the broad
    /// rider; the bug pass appends its hits after this cap).
    const BROAD_HITS: usize = 3;

    let store = store?;
    // Same candidate fetch as `recalled_context_block_at`, deliberately kept
    // in step with it; only the filter and the header below differ.
    let mut hits = store
        .recall_peek(
            query,
            &MemoryFilter {
                limit: Some(RIDER_CANDIDATES),
                ..MemoryFilter::default()
            },
        )
        .await
        .ok()?;
    // Recency gate: broad hits older than STEERING_MAX_AGE_DAYS are dropped
    // (>= semantics). Applied BEFORE the bug pass appends its hits, so the
    // bug exemption is structural.
    let min_created = now - (STEERING_MAX_AGE_DAYS as i64) * SECS_PER_DAY;
    hits.retain(|h| h.memory.created_at >= min_created);
    // The title-term boost the broad rider applies (F8).
    let terms = title_terms(title);
    if !terms.is_empty() {
        hits.sort_by_key(|h| {
            let hit_title = h.memory.title.to_lowercase();
            !terms.iter().any(|t| hit_title.contains(t))
        });
    }
    // Typed hits only — applied BEFORE the broad cap so a PLAN/SPEC/REVIEW
    // candidate never consumes one of the three broad slots and crowds out a
    // typed hit ranked lower among the RIDER_CANDIDATES (review finding,
    // plan fb2770b8 step 1).
    hits.retain(|h| rides_the_plan_rider(&h.memory.title));
    hits.truncate(BROAD_HITS);
    // A bug plan's targeted root-cause pass — exempt from the age gate
    // because it runs after it (see the broad rider).
    if let Some(bug_query) = bug_query {
        if let Ok(mut bug_hits) = store
            .recall_peek(
                bug_query,
                &MemoryFilter {
                    limit: Some(2),
                    record_type: Some(MemoryRecordType::Bug),
                    ..MemoryFilter::default()
                },
            )
            .await
        {
            hits.append(&mut bug_hits);
        }
    }
    // The bug pass queries `record_type: Bug`, but a legacy bug row may carry
    // no "BUG:" title prefix, so the class filter still applies to the
    // appended hits.
    hits.retain(|h| rides_the_plan_rider(&h.memory.title));
    // Drop what the plan already carries, dedupe by id, cap.
    let plan_ids = plan_ids_in(plan_text);
    let mut seen = std::collections::HashSet::new();
    hits.retain(|h| {
        seen.insert(h.memory.id.clone())
            && !plan_text.contains(&h.memory.id)
            && !id_prefix8(&h.memory.id).is_some_and(|p| plan_text.contains(p))
            && !cites_knowledge_path(plan_text, &h.memory)
            && !names_a_shared_plan(&h.memory, &plan_ids)
    });
    hits.truncate(RIDER_HITS);
    if hits.is_empty() {
        return None;
    }
    let lines: Vec<String> = hits
        .iter()
        .map(|h| {
            let gist: String = h
                .memory
                .content
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(GIST_CHARS)
                .collect();
            format!(
                "- [{}] {} (id: {}) — {gist}",
                h.memory.tier.as_str(),
                h.memory.title,
                h.memory.id
            )
        })
        .collect();
    Some(format!(
        "\n\nRECALLED CONTEXT ({} hit(s)) — decisions, how-tos and bugs this plan does not \
         cite yet (memory_search for more):\n{}\n",
        lines.len(),
        lines.join("\n")
    ))
}

/// Whether a hit belongs to the three record classes the narrow rider keeps:
/// DECISION/HOW/BUG are what the measurement found useful. PLAN and REVIEW
/// digests are mostly the plan's own neighbours, SPEC records are the spec the
/// plan already reads, and untyped rows are not curated knowledge at all.
#[cfg_attr(not(feature = "app"), allow(dead_code))]
fn rides_the_plan_rider(title: &str) -> bool {
    matches!(
        MemoryRecordType::from_title(title),
        MemoryRecordType::Decision | MemoryRecordType::How | MemoryRecordType::Bug
    )
}

/// The first eight characters of a memory id — the shape a plan cites a
/// record by. `None` for an id shorter than eight bytes.
#[cfg_attr(not(feature = "app"), allow(dead_code))]
fn id_prefix8(id: &str) -> Option<&str> {
    id.get(..8)
}

/// Whether `plan_text` already names the hit's knowledge file. Knowledge rows
/// carry the file under `data.rel_path` (`decision/<slug>.md` — the relative
/// path `memory_search` renders under `.coding/knowledge/`); other rows carry
/// no path field, so nothing matches. Both the bare relative path and the
/// project-shaped form count.
#[cfg_attr(not(feature = "app"), allow(dead_code))]
fn cites_knowledge_path(plan_text: &str, memory: &crate::memory::Memory) -> bool {
    let Some(rel) = memory.data.get("rel_path").and_then(|v| v.as_str()) else {
        return false;
    };
    plan_text.contains(rel) || plan_text.contains(&format!(".coding/knowledge/{rel}"))
}

/// Whether the hit's own title/content names a plan id `plan_text` also names
/// — a record about a plan this one already refers to.
#[cfg_attr(not(feature = "app"), allow(dead_code))]
fn names_a_shared_plan(
    memory: &crate::memory::Memory,
    plan_ids: &std::collections::HashSet<String>,
) -> bool {
    if plan_ids.is_empty() {
        return false;
    }
    let mut text = String::with_capacity(memory.title.len() + memory.content.len() + 1);
    text.push_str(&memory.title);
    text.push('\n');
    text.push_str(&memory.content);
    plan_ids_in(&text).iter().any(|id| plan_ids.contains(id))
}

/// The eight-hex plan ids a text names. Only a standalone run of exactly
/// eight hex digits counts: a longer hex run (a 40-char commit sha, say) is
/// not a plan id, so a record citing a commit never looks like a cited plan.
#[cfg_attr(not(feature = "app"), allow(dead_code))]
fn plan_ids_in(text: &str) -> std::collections::HashSet<String> {
    let mut ids = std::collections::HashSet::new();
    let mut run = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_hexdigit() {
            run.push(c);
        } else {
            if run.len() == 8 {
                ids.insert(run.clone());
            }
            run.clear();
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::embedder::HashEmbedder;
    use crate::memory::{Memory, MemoryStore, MemoryTier};
    use std::sync::Arc;

    fn make_store() -> Arc<MemoryStore> {
        let embedder: Arc<dyn crate::memory::Embedder> = Arc::new(HashEmbedder::new());
        Arc::new(MemoryStore::open_in_memory(embedder).unwrap())
    }

    /// The test clock `now`, the fresh/stale/boundary seeds, and the day.
    const NOW: i64 = 1_800_000_000;
    const ONE_DAY: i64 = 86_400;
    /// Exactly at the cutoff (`created_at == now - 14d`) — kept (>=).
    const BOUNDARY: i64 = NOW - 14 * ONE_DAY;
    const STALE: i64 = NOW - 30 * ONE_DAY;
    const FRESH: i64 = NOW - ONE_DAY;

    async fn write(store: &MemoryStore, title: &str, content: &str, created: i64) -> String {
        let m = Memory::new(MemoryTier::Semantic, title, content, created);
        let id = m.id.clone();
        store.write(m).await.unwrap();
        id
    }

    fn harness(store: Arc<MemoryStore>) -> Option<Arc<dyn MemoryStoreTrait>> {
        Some(store as Arc<dyn MemoryStoreTrait>)
    }

    #[tokio::test]
    async fn fresh_broad_hit_rides_and_stale_is_dropped() {
        let store = make_store();
        write(
            &store,
            "PLAN: fresh plan digest",
            "Fresh plan summary — query match needle",
            FRESH,
        )
        .await;
        write(
            &store,
            "PLAN: month-old plan digest",
            "A month-old summary — query match needle",
            STALE,
        )
        .await;

        // Only the fresh hit survives the age gate; the output is unchanged
        // in shape (no dropped-hit marker, no rider at all when stale-only).
        let block = recalled_context_block_at(
            harness(store.clone()).as_ref(),
            None,
            "query match needle",
            None,
            NOW,
        )
        .await
        .expect("fresh hit rides");
        assert!(
            block.contains("PLAN: fresh plan digest"),
            "fresh hit surfaced: {block}"
        );
        assert!(
            !block.contains("month-old"),
            "stale digest silently dropped: {block}"
        );

        // A store holding ONLY a stale broad hit → rider silently absent
        // (None), exactly like a no-hit store.
        let stale_only = make_store();
        write(
            &stale_only,
            "PLAN: ancient digest",
            "ancient summary — query match needle",
            STALE,
        )
        .await;
        assert!(
            recalled_context_block_at(
                harness(stale_only).as_ref(),
                None,
                "query match needle",
                None,
                NOW,
            )
            .await
            .is_none(),
            "stale-only store must not produce a rider"
        );
    }

    #[tokio::test]
    async fn stale_bug_hit_still_rides_from_the_bug_pass() {
        let store = make_store();
        // A month-old BUG record: exempt from the age gate (durable
        // knowledge — a recorded root cause never stales).
        write(
            &store,
            "BUG: kettle crashes when water is empty",
            "SYMPTOM: kettle crashes on empty water → ROOT CAUSE: divide-by-zero in boil()",
            STALE,
        )
        .await;
        // A stale broad-class hit the bug query does not match (proves the
        // exemption is specific to the bug pass, not the whole gate).
        write(
            &store,
            "PLAN: unrelated old digest",
            "unrelated old summary — query match needle",
            STALE,
        )
        .await;

        let block = recalled_context_block_at(
            harness(store).as_ref(),
            None,
            "query match needle",
            Some("SYPTOM kettle crash root cause"),
            NOW,
        )
        .await
        .expect("bug-pass hit rides even when only stale hits match");
        assert!(
            block.contains("BUG: kettle crashes"),
            "stale bug hit surfaced via the bug pass: {block}"
        );
        assert!(
            !block.contains("unrelated old digest"),
            "stale broad hit still dropped alongside the bug hit: {block}"
        );
    }

    #[tokio::test]
    async fn age_boundary_keeps_hit_at_exactly_the_cutoff() {
        let store = make_store();
        write(
            &store,
            "PLAN: boundary digest",
            "boundary summary — query match needle",
            BOUNDARY,
        )
        .await;
        let block = recalled_context_block_at(
            harness(store).as_ref(),
            None,
            "query match needle",
            None,
            NOW,
        )
        .await
        .expect(">= semantics: hit at exactly the cutoff age is kept");
        assert!(
            block.contains("PLAN: boundary digest"),
            "boundary hit kept: {block}"
        );

        // One second past the cutoff is dropped.
        let store = make_store();
        write(
            &store,
            "PLAN: past cutoff digest",
            "past cutoff summary — query match needle",
            BOUNDARY - 1,
        )
        .await;
        assert!(
            recalled_context_block_at(
                harness(store).as_ref(),
                None,
                "query match needle",
                None,
                NOW,
            )
            .await
            .is_none(),
            "hit one second past the cutoff is dropped"
        );
    }

    #[tokio::test]
    async fn production_wrapper_uses_the_wall_clock_gate() {
        // The production entry point (wall-clock now) gates age the same
        // way: a hit written with created_at = now (created moments before
        // the call) rides; a 2001 hit would not.
        let store = make_store();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        write(
            &store,
            "PLAN: just created digest",
            "just created summary — query match needle",
            now,
        )
        .await;
        let block =
            recalled_context_block(harness(store).as_ref(), None, "query match needle", None)
                .await
                .expect("fresh production hit rides");
        assert!(
            block.contains("PLAN: just created digest"),
            "production rider surfaced: {block}"
        );
    }

    #[tokio::test]
    async fn consolidation_note_fires_once_at_the_threshold() {
        // F11: crossing the working-event threshold fires the note exactly
        // once per session; below the threshold it stays silent, and other
        // sessions are unaffected.
        reset_consolidation_gate();
        let store = make_store();
        for i in 0..14 {
            let mut m = Memory::new(
                MemoryTier::Working,
                format!("event {i}"),
                "tool event body",
                NOW - i as i64,
            );
            m.source_session_ids = vec!["session-f11".to_string()];
            store.write(m).await.unwrap();
        }
        assert!(
            consolidation_due_note(harness(store.clone()).as_ref(), Some("session-f11"))
                .await
                .is_none(),
            "below the threshold the note stays silent"
        );
        // The 15th event crosses it — the note fires with the count.
        let mut m = Memory::new(MemoryTier::Working, "event 14", "tool event body", NOW);
        m.source_session_ids = vec!["session-f11".to_string()];
        store.write(m).await.unwrap();
        let note = consolidation_due_note(harness(store.clone()).as_ref(), Some("session-f11"))
            .await
            .expect("crossing the threshold fires the note");
        // The note embeds the session id, so it is deliberately not printed in
        // the failure messages (CodeQL rust/cleartext-logging alerts 6/7); the
        // messages name what was expected instead.
        assert!(
            note.contains("15 working-memory events"),
            "the note reports the crossing count"
        );
        assert!(
            note.contains("memory_consolidate"),
            "the note names the consolidation tool"
        );
        // Fired once — the gate holds for subsequent calls.
        assert!(
            consolidation_due_note(harness(store).as_ref(), Some("session-f11"))
                .await
                .is_none(),
            "the note fires at most once per session"
        );
    }

    #[tokio::test]
    async fn title_term_overlap_promotes_an_on_point_hit() {
        // F8: the broad query alone ranked an on-point SPEC below generic
        // fresh hits (the limit-3 rider missed it) despite title-term
        // overlap with the plan title. The boost stably promotes
        // title-matching rows into the broad cap.
        let store = make_store();
        // Three generic fresh hits (recency decay ranks the SPEC — the
        // oldest fresh row — last among equal-FTS candidates).
        for (i, age) in [100, 200, 300].iter().enumerate() {
            write(
                &store,
                &format!("PLAN: unrelated digest {i}"),
                "query match needle stacked asks",
                NOW - age,
            )
            .await;
        }
        // The on-point SPEC: oldest fresh hit (ranks 4th), but its TITLE
        // shares the plan title's significant terms.
        write(
            &store,
            "SPEC: expandable memory-search matches",
            "query match needle stacked asks",
            NOW - 400,
        )
        .await;
        let block = recalled_context_block(
            harness(store.clone()).as_ref(),
            Some("Expandable memory-search matches — ship the stacked asks"),
            "expandable memory-search matches stacked asks",
            None,
        )
        .await
        .expect("the title-boosted SPEC rides");
        assert!(
            block.contains("expandable memory-search matches"),
            "title-boosted hit surfaced: {block}"
        );

        // None-title callers (spawn_agent) keep pure rank order.
        let block = recalled_context_block(
            harness(store).as_ref(),
            None,
            "expandable memory-search matches stacked asks",
            None,
        )
        .await
        .expect("rider");
        assert!(
            !block.contains("expandable memory-search matches"),
            "without a title, rank order is untouched: {block}"
        );
    }

    #[tokio::test]
    async fn plan_rider_drops_plan_and_spec_records() {
        // The narrow board rider (plan fb2770b8) carries the three classes the
        // measurement found useful: DECISION/HOW/BUG. PLAN digests are mostly
        // the plan's own neighbours and SPEC records are the spec the plan
        // already reads, so neither rides — even when the query matches.
        let store = make_store();
        write(
            &store,
            "PLAN: predecessor plan digest",
            "query match needle plan body",
            FRESH,
        )
        .await;
        write(
            &store,
            "SPEC: the spec this plan reads",
            "query match needle spec body",
            FRESH,
        )
        .await;
        let decision = write(
            &store,
            "DECISION: steering layer over grep habits",
            "query match needle decision body",
            FRESH,
        )
        .await;

        let block = plan_recall_block_at(
            harness(store).as_ref(),
            "plan title needs nothing",
            "query match needle",
            None,
            "a plan context that cites no record",
            NOW,
        )
        .await
        .expect("the DECISION hit rides");
        assert!(
            block.contains("DECISION: steering layer over grep habits"),
            "a DECISION record rides: {block}"
        );
        assert!(block.contains(&decision), "the hit names its id: {block}");
        assert!(
            !block.contains("predecessor plan digest"),
            "a PLAN record never rides: {block}"
        );
        assert!(!block.contains("SPEC:"), "a SPEC record never rides: {block}");
        assert!(
            block.contains(
                "RECALLED CONTEXT (1 hit(s)) — decisions, how-tos and bugs this plan does \
                 not cite yet (memory_search for more):"
            ),
            "the narrow header keeps the RECALLED CONTEXT prefix: {block}"
        );
    }

    #[tokio::test]
    async fn plan_rider_drops_records_the_plan_cites() {
        // A record the plan's own text already names (by id prefix, here) adds
        // nothing the plan does not already carry; an uncited sibling rides.
        let store = make_store();
        let cited = write(
            &store,
            "HOW: already known how-to",
            "query match needle cited body",
            FRESH,
        )
        .await;
        write(
            &store,
            "HOW: brand new how-to",
            "query match needle uncited body",
            FRESH,
        )
        .await;
        let plan_text = format!(
            "The context cites the prefix {} of a record it already read.",
            &cited[..8]
        );

        let block = plan_recall_block_at(
            harness(store).as_ref(),
            "plan title needs nothing",
            "query match needle",
            None,
            &plan_text,
            NOW,
        )
        .await
        .expect("the uncited HOW hit rides");
        assert!(
            !block.contains("already known how-to"),
            "a cited record is dropped: {block}"
        );
        assert!(
            block.contains("brand new how-to"),
            "an uncited record still rides: {block}"
        );
    }

    #[tokio::test]
    async fn plan_rider_caps_at_three() {
        let store = make_store();
        for i in 0..5 {
            write(
                &store,
                &format!("DECISION: rider cap case {i}"),
                &format!("query match needle decision body {i}"),
                FRESH - i,
            )
            .await;
        }

        let block = plan_recall_block_at(
            harness(store).as_ref(),
            "plan title needs nothing",
            "query match needle",
            None,
            "a plan context that cites no record",
            NOW,
        )
        .await
        .expect("hits ride");
        assert_eq!(
            block.matches("- [").count(),
            3,
            "at most three hit lines: {block}"
        );
        assert!(
            block.contains("RECALLED CONTEXT (3 hit(s))"),
            "the header counts the capped hits: {block}"
        );
    }

    #[tokio::test]
    async fn plan_rider_keeps_old_bug_records_for_bug_plans() {
        // A recorded root cause is durable knowledge: the bug pass is exempt
        // from the age gate, so a month-old BUG record still rides the rider.
        let store = make_store();
        write(
            &store,
            "BUG: kettle crashes when water is empty",
            "SYMPTOM: kettle crash on empty water → ROOT CAUSE: divide-by-zero in boil()",
            STALE,
        )
        .await;

        let block = plan_recall_block_at(
            harness(store).as_ref(),
            "kettle bug plan title",
            "empty water",
            Some("kettle crash root cause"),
            "a plan context that cites no record",
            NOW,
        )
        .await
        .expect("the stale BUG hit rides via the bug pass");
        assert!(
            block.contains("BUG: kettle crashes when water is empty"),
            "the stale bug record rides: {block}"
        );
        assert_eq!(
            block.matches("- [").count(),
            1,
            "one deduped hit line: {block}"
        );
    }

    #[tokio::test]
    async fn plan_rider_filters_types_before_the_broad_cap() {
        // The three broad slots belong to hits the rider can actually show: a
        // PLAN/SPEC/REVIEW candidate must not eat one of them and push a
        // DECISION ranked lower among the eight candidates out of the block
        // (review finding "type-filter-after-truncate", plan fb2770b8 step 1).
        let store = make_store();
        for (title, body) in [
            (
                "PLAN: needle alpha beta gamma delta plan",
                "needle alpha beta gamma delta plan body",
            ),
            (
                "SPEC: needle alpha beta gamma delta spec",
                "needle alpha beta gamma delta spec body",
            ),
            (
                "REVIEW: needle alpha beta gamma delta review",
                "needle alpha beta gamma delta review body",
            ),
        ] {
            write(&store, title, body, FRESH).await;
        }
        // Weak overlap with the query, so it ranks below all three typed-out
        // candidates — but inside the eight-candidate pool.
        let decision = write(
            &store,
            "DECISION: needle only",
            "needle only body",
            FRESH,
        )
        .await;

        let block = plan_recall_block_at(
            harness(store).as_ref(),
            "",
            "needle alpha beta gamma delta",
            None,
            "a plan context that cites no record",
            NOW,
        )
        .await
        .expect("the lower-ranked DECISION still rides");
        assert!(
            block.contains("DECISION: needle only"),
            "the DECISION rides past the typed-out candidates: {block}"
        );
        assert!(block.contains(&decision), "the hit names its id: {block}");
        assert!(
            block.contains("RECALLED CONTEXT (1 hit(s))"),
            "only the DECISION survives: {block}"
        );
    }
}
