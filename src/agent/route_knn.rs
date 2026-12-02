// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The kNN overlay for dispatch routing — online learning with no fine-tune.
//!
//! Laya 0.3.20 has no fine-tune surface, so a served backend never learns from
//! the dispatch log it writes. [`RouteKnn`] closes that gap the same way
//! [`KnnClassifier`](super::failure_triage_knn::KnnClassifier) does for failure
//! triage: it embeds the labelled dispatch corpus with the app's shared
//! embedder, retrieves the K nearest labelled rows for the incoming routing
//! text, and returns a majority vote whose vote share is the answer's
//! confidence. A dispatch asks this overlay before Laya; a cold index, a
//! below-threshold vote or an embedder failure leaves the answer to Laya.
//!
//! # Which rows are labels
//!
//! Only rows carrying a tier label the lead or user actually chose (or that
//! the outcome derivation proves) contribute:
//!
//! - an `outcome` row's derived `label` (the merged step's trustworthy tier);
//! - a `lead_reroute` / `user_reroute` row's `to_tier` (a hand model change is
//!   a learning, even when routing is off) — `custom` is not a tier;
//! - a `lead_override` row's `lead_tier` (the lead chose another tier than
//!   Laya's);
//! - a `label_import` row's `tier` (a judged or synthetic label, plan
//!   d4d7605c) — imported training data, never a real label and never an
//!   evaluation case.
//!
//! Legacy rows keep their bytes on disk and are mapped when read:
//! `simple` → `trivial`, `average` → `routine`, `difficult` → `high`
//! ([`TierLadder::convert_old_id`]). `escalate` is not on the ladder — an
//! escalation row is never indexed, so the overlay can never vote or return
//! it (design §3.1: `escalate` is never a first pick).
//!
//! Rows without their own `text` borrow the `route` row of the same
//! `worker_id`; a label row with no text at all is skipped. A later label for
//! the same worker supersedes the earlier one, so every worker casts at most
//! one vote no matter how often it was rerouted.
//!
//! Imported labels weigh half a vote: a real label counts 1.0, an imported
//! one 0.5, and the vote share is the winner's weight over the total weight
//! of the K neighbours. Real beats imported — an import is never indexed for
//! a text a real label already owns, and a real label arriving later
//! withdraws the import's vote. Among imports for the same text the later
//! row wins (one vote per text, like one vote per worker). The `min_rows`
//! floor counts REAL labelled workers only, so imports alone can never warm a
//! cold log.
//!
//! The index is incremental: when `dispatch_routing.jsonl` grows only the
//! appended rows are embedded, and a vector is reused whenever its row's text
//! is unchanged (a reroute that only changes the label does not re-embed it). A
//! log shrink or an embedder model change rebuilds the whole index. The JSON
//! row shape is parsed field by field here rather than importing Mnemo2's
//! `DispatchRoutingRow`: this crate is the headless kernel and does not depend
//! on the src-tauri application crate.
//!
//! # Never on the dispatch path
//!
//! A refresh can embed a whole cold log, which may outlast a dispatch's
//! classification timeout. [`RouteKnn::classify`] therefore never waits for
//! one: it starts (or joins) a background refresh and votes on the index as it
//! stands now. A cold or still-building index answers `None`, so Laya always
//! gets the remaining dispatch budget; the completed build is published for
//! the next dispatch. [`RouteKnn::indexed_rows`] and
//! [`RouteKnn::classify_excluding`] are the synchronous seams for the
//! offline eval and tests, which may wait for a build.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use serde_json::Value;

use super::failure_triage_knn::EmbedderGetter;
use super::route_question::OfferedLabels;
use crate::config::endpoints::TierLadder;

/// How many logged neighbours vote. With an inclusive 0.80 gate a 5-neighbour
/// vote needs at least 4 agreeing labels to answer.
pub const ROUTE_KNN_K: usize = 5;

/// The pickable rungs of the tier ladder, cheapest first (interface contract,
/// 2026-11-04). `escalate` is deliberately absent: it is never a first pick, so
/// it is never indexed, voted or returned.
const TIER_LADDER: [&str; 4] = ["trivial", "routine", "medium", "high"];

/// The weight of a real label — an outcome, reroute or override the lead or
/// user actually chose (or the outcome derivation proved): a full vote (plan
/// d4d7605c).
const REAL_WEIGHT: f32 = 1.0;

/// The weight of an imported `label_import` label — judged or synthetic
/// training data: half a vote, so real outcomes dominate (plan d4d7605c).
const IMPORT_WEIGHT: f32 = 0.5;

/// One kNN answer: the winning offered tier, its vote share and the neighbours
/// that voted.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteKnnVote {
    /// The offered tier with the most votes (`trivial`, `routine`, `medium`
    /// or `high` — never `escalate`). Un-offered labels are folded onto their
    /// nearest offered neighbour by [`RouteKnn::classify`].
    pub tier: String,
    /// The winner's share of the vote weight (`winner_weight / total_weight`,
    /// 0.0–1.0): a real label counts 1.0, an imported one 0.5 (plan d4d7605c).
    pub share: f64,
    /// How many neighbours voted (at most [`ROUTE_KNN_K`], exactly the number
    /// of indexed rows when the log is smaller than K).
    pub k: usize,
    /// How many of the `k` voting neighbours were imported `label_import`
    /// rows (their half-weight votes).
    pub imported_votes: usize,
    /// The vote share of every offered tier that received a vote, keyed by
    /// tier name.
    pub probabilities: BTreeMap<String, f64>,
}

/// One indexed labelled dispatch, in log order.
#[derive(Clone)]
struct RouteEntry {
    /// The routing text the vector came from.
    text: String,
    /// The hex SHA-256 of `text` — the id that joins this entry to the row it
    /// came from and to the imported labels it supersedes.
    text_sha: String,
    /// The labelled tier (one of [`TIER_LADDER`]).
    tier: String,
    /// How much this entry's vote counts: [`REAL_WEIGHT`] for a real label,
    /// [`IMPORT_WEIGHT`] for an imported one, and 0.0 for an import a real
    /// label superseded (a withdrawn vote never counts anywhere).
    weight: f32,
    /// The embedded routing text, shared so an index snapshot is cheap.
    vector: Arc<Vec<f32>>,
}

/// The cached index plus the watermarks a refresh needs.
#[derive(Clone, Default)]
struct RouteIndex {
    /// Bytes of complete rows already parsed.
    byte_len: u64,
    /// The embedder model the vectors belong to; a change forces a rebuild.
    model_id: String,
    /// `worker_id` → that worker's `route` row text.
    route_texts: BTreeMap<String, String>,
    /// One entry per label, in first-label order; a superseded import keeps
    /// its slot with weight 0.0.
    entries: Vec<RouteEntry>,
    /// `worker_id` → its slot in `entries` (real labels only).
    by_worker: BTreeMap<String, usize>,
    /// `sha256(text)` → the slot of the imported label for that text (one
    /// vote per case, like one vote per worker).
    by_case: BTreeMap<String, usize>,
    /// `sha256(text)` → how many workers with a REAL label own that text.
    /// An import never votes for a text this map owns.
    labelled_text_shas: BTreeMap<String, usize>,
}

/// The kNN overlay over `dispatch_routing.jsonl`.
///
/// Cheap to clone and safe to share across dispatch tasks: the index is
/// read-locked for lookups and written only by a serialized refresh.
#[derive(Clone)]
pub struct RouteKnn {
    /// Live embedder access — read fresh on every refresh and query, so a
    /// settings swap reaches the overlay without rebuilding it.
    embedder: EmbedderGetter,
    /// The append-only dispatch routing log.
    log_path: PathBuf,
    /// Serializes refreshes: concurrent dispatches do not embed the same new
    /// rows twice, and a background build is not duplicated.
    refresh: Arc<tokio::sync::Mutex<()>>,
    /// The cached index.
    index: Arc<RwLock<RouteIndex>>,
    /// One background refresh at a time (the async mutex is the real
    /// serializer; this flag keeps `classify` from spawning a queued duplicate).
    building: Arc<AtomicBool>,
}

impl RouteKnn {
    /// A cold overlay over `log_path`. The first [`classify`](Self::classify)
    /// starts a background build and votes on whatever is already indexed;
    /// [`indexed_rows`](Self::indexed_rows) waits for a build to complete.
    pub fn new(embedder: EmbedderGetter, log_path: impl Into<PathBuf>) -> Self {
        Self {
            embedder,
            log_path: log_path.into(),
            refresh: Arc::new(tokio::sync::Mutex::new(())),
            index: Arc::new(RwLock::new(RouteIndex::default())),
            building: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The number of labelled rows currently indexed — real labels plus
    /// imported `label_import` labels, without superseded imports.
    ///
    /// Waits for any in-flight background refresh and catches up with the log,
    /// so a caller can report a live corpus size. This is the synchronous seam
    /// for the offline eval and tests; dispatch never calls it.
    pub async fn indexed_rows(&self) -> usize {
        self.refresh().await;
        self.index
            .read()
            .map(|index| {
                index
                    .entries
                    .iter()
                    .filter(|entry| entry.weight > 0.0)
                    .count()
            })
            .unwrap_or(0)
    }

    /// How many workers carry a REAL label (an outcome, reroute or override),
    /// never counting imported `label_import` rows: the count the
    /// `min_rows` floor of [`classify`](Self::classify) compares against, so
    /// imports alone cannot warm a cold log (plan d4d7605c).
    ///
    /// Waits for any in-flight background refresh, like
    /// [`indexed_rows`](Self::indexed_rows).
    pub async fn real_label_count(&self) -> usize {
        self.refresh().await;
        self.index
            .read()
            .map(|index| index.by_worker.len())
            .unwrap_or(0)
    }

    /// Vote on `text` among the nearest labelled rows that map onto an offered
    /// tier.
    ///
    /// This never waits for an index build: it starts a background refresh (or
    /// joins the one already running) and votes on the index as it stands now.
    /// `None` when the log holds fewer than `min_rows` workers with a REAL
    /// label (the cold-start / not-enough-learning floor — imported
    /// `label_import` rows never count toward it), when no neighbour maps onto
    /// an offered tier, when the embedder returns an all-zero query vector, or
    /// on any I/O / lock failure. The caller compares [`RouteKnnVote::share`]
    /// with its own gate; an under-gate vote still returns `Some` so the eval
    /// can report the overlay's coverage and near-misses.
    pub async fn classify(
        &self,
        text: &str,
        offered: OfferedLabels,
        min_rows: usize,
    ) -> Option<RouteKnnVote> {
        if text.trim().is_empty() || offered.count() < 2 {
            return None;
        }
        self.start_background_refresh();
        let rows = self.index.read().ok()?.by_worker.len();
        if rows < min_rows {
            return None;
        }
        let embedder = (self.embedder)();
        let query = embedder.embed(text).await;
        if !has_signal(&query) {
            return None;
        }
        self.vote(&query, offered)
    }

    /// Vote on `text` as [`classify`](Self::classify) does, but leave the
    /// given text out: every indexed entry whose `text_sha256` equals
    /// `exclude_text_sha` is skipped, so a case never votes for itself and
    /// duplicate texts cannot leak into their own answer (the leave-one-out
    /// eval, plan d4d7605c).
    ///
    /// Unlike `classify` this MAY wait for a refresh — it is the synchronous
    /// eval seam, never the dispatch path. `min_rows` counts REAL labelled
    /// workers only, exactly as in `classify`; imported `label_import` rows
    /// vote at half weight but never count toward the floor.
    pub async fn classify_excluding(
        &self,
        text: &str,
        offered: OfferedLabels,
        min_rows: usize,
        exclude_text_sha: &str,
    ) -> Option<RouteKnnVote> {
        if text.trim().is_empty() || offered.count() < 2 {
            return None;
        }
        self.refresh().await;
        if self.index.read().ok()?.by_worker.len() < min_rows {
            return None;
        }
        let embedder = (self.embedder)();
        let query = embedder.embed(text).await;
        if !has_signal(&query) {
            return None;
        }
        self.vote_excluding(&query, offered, Some(exclude_text_sha))
    }

    /// Kick off one background build if none is running. The caller (dispatch)
    /// does not await it, so a build that takes longer than the classification
    /// timeout still finishes and publishes its index for the next dispatch.
    fn start_background_refresh(&self) {
        if self
            .building
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.building.store(false, Ordering::Release);
            return;
        };
        let knn = self.clone();
        handle.spawn(async move {
            knn.refresh().await;
            knn.building.store(false, Ordering::Release);
        });
    }

    /// Bring the index up to date with the log.
    ///
    /// A missing log is an empty corpus, not an error: the overlay has simply
    /// learned nothing yet. A file ending in a partial line stops the watermark
    /// before that line, so the next refresh parses it once it is complete.
    /// Callers wait for this (`indexed_rows`, tests, eval) or run it on a
    /// spawned task (`classify`); dispatch never blocks on it.
    async fn refresh(&self) {
        let bytes = match std::fs::read(&self.log_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return,
        };
        let file_len = bytes.len() as u64;
        let embedder = (self.embedder)();
        let model_id = embedder.model_id().to_string();
        {
            let Ok(index) = self.index.read() else {
                return;
            };
            if index.byte_len == file_len && index.model_id == model_id {
                return;
            }
        }
        // Serialize refreshes. Dispatch does not wait here; the offline eval
        // and tests may, and `indexed_rows` waits for an in-flight build.
        let _guard = self.refresh.lock().await;
        // Re-read after taking the refresh lock: the other refresher may have
        // completed while we waited for the fast-path check. Copy the state the
        // refresh needs out of the lock in one scoped section: a std guard must
        // never live across the embeds below.
        let (current_len, mut draft, rebuild) = {
            let Ok(index) = self.index.read() else {
                return;
            };
            let current_len = index.byte_len;
            let current_model = index.model_id.clone();
            if current_len == file_len && current_model == model_id {
                return;
            }
            let rebuild = current_model != model_id || file_len < current_len;
            // The whole index is cloned shallowly: the entry vectors are
            // `Arc`-shared, so this snapshot stays as cheap as the per-field
            // copies it replaces.
            (
                current_len,
                if rebuild {
                    RouteIndex::default()
                } else {
                    index.clone()
                },
                rebuild,
            )
        };
        let start = if rebuild { 0 } else { current_len as usize };

        // Only whole JSONL lines are consumed. A concurrent append can leave a
        // partial last line; it waits for the next refresh.
        let complete_len = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map(|position| position + 1)
            .unwrap_or(0);
        if start >= complete_len && !rebuild {
            return;
        }
        let chunk = &bytes[start.min(complete_len)..complete_len];
        let Ok(text) = std::str::from_utf8(chunk) else {
            return;
        };
        let rows: Vec<Value> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect();

        // Work on the draft's fields; the borrows end before the publish
        // below, and a std guard never lives across the embeds here.
        let RouteIndex {
            route_texts,
            entries,
            by_worker,
            by_case,
            labelled_text_shas,
            ..
        } = &mut draft;

        // Pass 1: every route row in the chunk supplies its worker's text.
        // Two passes mean a reroute or outcome row appended in the same chunk
        // as its route row still finds it. A fix-downshift route row is NOT
        // the worker's dispatch text: review.rs reuses the worker id for a
        // row whose text is the review finding (skip fix_downshift_*), so
        // ignoring it here keeps the worker's label on the text it was
        // actually dispatched with — otherwise the real label indexes the
        // finding text, an import of the real step text votes, and the
        // leave-one-out eval excludes the wrong sha (plan d4d7605c).
        for row in &rows {
            if row.get("event").and_then(Value::as_str) != Some("route") {
                continue;
            }
            if row
                .get("skip")
                .and_then(Value::as_str)
                .is_some_and(|skip| skip.starts_with("fix_downshift"))
            {
                continue;
            }
            let Some(worker_id) = row.get("worker_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(row_text) = row
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
            else {
                continue;
            };
            route_texts.insert(worker_id.to_string(), row_text.to_string());
        }

        // Pass 2: apply this chunk's labels in file order. A later label for
        // the same worker replaces its entry (label and, if the text changed,
        // its vector) so each worker votes once; a later import for the same
        // case replaces the earlier one the same way (plan d4d7605c).
        for row in &rows {
            if row.get("event").and_then(Value::as_str) == Some("label_import") {
                // An imported label: `escalate`, `custom` and unknown tiers
                // are never indexed, and the case id is the text's own sha,
                // recomputed here — never trusted from the row.
                let Some(tier) = row
                    .get("tier")
                    .and_then(Value::as_str)
                    .map(logged_tier)
                    .filter(|tier| tier_rank(tier).is_some())
                else {
                    continue;
                };
                let Some(row_text) = row
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                else {
                    continue;
                };
                let case = text_sha256(row_text);
                // Real beats imported: a text a real label already owns never
                // takes an import's half vote.
                if labelled_text_shas.contains_key(&case) {
                    continue;
                }
                if let Some(&slot) = by_case.get(&case) {
                    // One vote per case: the later import replaces the earlier
                    // entry. The text is unchanged (the shared case id is its
                    // hash), so its vector is reused.
                    let entry = &mut entries[slot];
                    entry.tier = tier.to_string();
                    entry.weight = IMPORT_WEIGHT;
                } else {
                    let vector = embedder.embed(row_text).await;
                    if !has_signal(&vector) {
                        continue;
                    }
                    by_case.insert(case.clone(), entries.len());
                    entries.push(RouteEntry {
                        text: row_text.to_string(),
                        text_sha: case,
                        tier: tier.to_string(),
                        weight: IMPORT_WEIGHT,
                        vector: Arc::new(vector),
                    });
                }
                continue;
            }
            let Some(worker_id) = row.get("worker_id").and_then(Value::as_str) else {
                continue;
            };
            // `escalate` and anything else off the pickable ladder is not a
            // training label — the row is not indexed at all, so the overlay
            // can never vote or return it (design §3.1: an escalation is
            // never a first pick).
            let Some(tier) =
                row_label(row).map(logged_tier).filter(|tier| tier_rank(tier).is_some())
            else {
                continue;
            };
            let Some(row_text) = route_texts.get(worker_id).cloned() else {
                continue;
            };
            let row_sha = text_sha256(&row_text);
            // Ownership of the text and the withdrawal of any import for it
            // need no vector, so both happen BEFORE the embed: a transient
            // embedder failure must not leave an import's half vote on a
            // text that has a real label, and the watermark moves past the
            // row either way — the next full rebuild re-embeds it.
            if let Some(&slot) = by_worker.get(worker_id) {
                if entries[slot].text != row_text {
                    // The worker's old text is no longer the text its real
                    // label owns; the new one is.
                    discount_labelled_sha(labelled_text_shas, &entries[slot].text_sha);
                    *labelled_text_shas.entry(row_sha.clone()).or_insert(0) += 1;
                    withdraw_import(by_case, entries, &row_sha);
                    let entry = &mut entries[slot];
                    entry.text = row_text;
                    entry.text_sha = row_sha.clone();
                    let vector = embedder.embed(&entry.text).await;
                    if has_signal(&vector) {
                        entry.vector = Arc::new(vector);
                    }
                    // A failed embed leaves the previous vector in place;
                    // ownership has already moved with the label.
                }
                entries[slot].tier = tier.to_string();
            } else {
                *labelled_text_shas.entry(row_sha.clone()).or_insert(0) += 1;
                withdraw_import(by_case, entries, &row_sha);
                let vector = embedder.embed(&row_text).await;
                if !has_signal(&vector) {
                    // The worker stays unindexed until a rebuild re-embeds
                    // it, but its text is owned and the import withdrawn.
                    continue;
                }
                by_worker.insert(worker_id.to_string(), entries.len());
                entries.push(RouteEntry {
                    text: row_text,
                    text_sha: row_sha.clone(),
                    tier: tier.to_string(),
                    weight: REAL_WEIGHT,
                    vector: Arc::new(vector),
                });
            }
        }

        draft.byte_len = complete_len as u64;
        draft.model_id = model_id;
        if let Ok(mut index) = self.index.write() {
            *index = draft;
        }
    }

    /// Majority vote among the K nearest entries that map onto an offered
    /// tier. Ties go to the cheaper tier (the earlier ladder rank), and the
    /// share is the winner's weight over the total weight of the voters, so
    /// a tie can never clear an inclusive 0.80 gate and an imported label
    /// counts half a real one (plan d4d7605c).
    fn vote(&self, query: &[f32], offered: OfferedLabels) -> Option<RouteKnnVote> {
        self.vote_excluding(query, offered, None)
    }

    /// [`vote`](Self::vote) with every entry whose text hashes to `exclude`
    /// left out — the leave-one-out seam the eval queries so a case can never
    /// vote for itself and duplicate texts cannot leak into their own answer.
    fn vote_excluding(
        &self,
        query: &[f32],
        offered: OfferedLabels,
        exclude: Option<&str>,
    ) -> Option<RouteKnnVote> {
        let index = self.index.read().ok()?;
        // Similarity, folded tier rank, weight, imported.
        let mut neighbors: Vec<(f32, usize, f32, bool)> = index
            .entries
            .iter()
            .filter(|entry| entry.weight > 0.0)
            .filter(|entry| Some(entry.text_sha.as_str()) != exclude)
            .filter_map(|entry| {
                let rank = tier_rank(&entry.tier)?;
                let folded = fold_rank(rank, offered)?;
                Some((
                    cosine(query, &entry.vector),
                    folded,
                    entry.weight,
                    entry.weight == IMPORT_WEIGHT,
                ))
            })
            .collect();
        if neighbors.is_empty() {
            return None;
        }
        // Stable sort: equal similarities keep log order, so the vote is
        // deterministic.
        neighbors.sort_by(|left, right| right.0.total_cmp(&left.0));
        neighbors.truncate(ROUTE_KNN_K.min(neighbors.len()));
        let k = neighbors.len();
        let mut weights = [0.0f32; TIER_LADDER.len()];
        let mut imported_votes = 0usize;
        for (_, rank, weight, imported) in &neighbors {
            weights[*rank] += *weight;
            imported_votes += usize::from(*imported);
        }
        let total: f32 = weights.iter().sum();
        // First maximum, so a tie goes to the cheaper tier.
        let mut winner = 0;
        for rank in 1..TIER_LADDER.len() {
            if weights[rank] > weights[winner] {
                winner = rank;
            }
        }
        let share = weights[winner] as f64 / total as f64;
        let probabilities = (0..TIER_LADDER.len())
            .filter(|rank| weights[*rank] > 0.0)
            .map(|rank| {
                (
                    TIER_LADDER[rank].to_string(),
                    weights[rank] as f64 / total as f64,
                )
            })
            .collect();
        Some(RouteKnnVote {
            tier: TIER_LADDER[winner].to_string(),
            share,
            k,
            imported_votes,
            probabilities,
        })
    }
}

/// The tier label a row contributes, if any.
///
/// `outcome` rows use their derived `label`; reroutes use `to_tier` (a
/// `custom` destination is not a tier and is skipped); a `lead_override` uses
/// `lead_tier`. Every other row type is not a training label.
fn row_label(row: &Value) -> Option<&str> {
    match row.get("event").and_then(Value::as_str)? {
        "outcome" => row.get("label").and_then(Value::as_str),
        "lead_reroute" | "user_reroute" => row
            .get("to_tier")
            .and_then(Value::as_str)
            .filter(|tier| *tier != "custom"),
        "lead_override" => row.get("lead_tier").and_then(Value::as_str),
        _ => None,
    }
}

/// The lowercase hex SHA-256 of a routing text — the single hashing scheme
/// for routing text (the application crate's `text_sha256` helper delegates
/// here, so the kernel and src-tauri can never drift apart). The id a
/// `route` row's `text_sha256` field and a `label_import` row's `case_id`
/// carry, recomputed here and never trusted from the row.
pub fn text_sha256(text: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Drop one real label from a text sha's ownership count, removing the key
/// when the count reaches zero.
fn discount_labelled_sha(counts: &mut BTreeMap<String, usize>, sha: &str) {
    let Some(count) = counts.get_mut(sha) else {
        return;
    };
    *count = count.saturating_sub(1);
    if *count == 0 {
        counts.remove(sha);
    }
}

/// Withdraw an imported label's half vote for a text a real label owns: the
/// import's entry is superseded (its weight drops to zero, so it never votes
/// or counts again) and its case key is freed (plan d4d7605c).
fn withdraw_import(by_case: &mut BTreeMap<String, usize>, entries: &mut [RouteEntry], sha: &str) {
    if let Some(&slot) = by_case.get(sha) {
        entries[slot].weight = 0.0;
        by_case.remove(sha);
    }
}

/// The ladder id a stored row carries, mapping the legacy ids on read
/// (`simple` → `trivial`, `average` → `routine`, `difficult` → `high` —
/// interface contract, 2026-11-04: old rows keep their bytes and are
/// converted when read). Anything else stays as it is, so `tier_rank` then
/// refuses `escalate` and unknown strings: they are never indexed, voted or
/// returned.
fn logged_tier(tier: &str) -> &str {
    TierLadder::convert_old_id(tier).unwrap_or(tier)
}

/// The ladder rank of a tier name, `None` for `custom` or any unknown string.
fn tier_rank(tier: &str) -> Option<usize> {
    TIER_LADDER.iter().position(|candidate| *candidate == tier)
}

/// Map a logged label's rank onto an offered tier with the kernel's folding
/// rule ([`route_question`](super::route_question)): an offered label passes
/// through; otherwise the nearest offered label above, else the nearest one
/// below.
fn fold_rank(rank: usize, offered: OfferedLabels) -> Option<usize> {
    let is_offered = |rank: usize| match rank {
        0 => offered.trivial,
        1 => offered.routine,
        2 => offered.involved,
        _ => offered.hard,
    };
    if is_offered(rank) {
        return Some(rank);
    }
    if let Some(above) = (rank + 1..TIER_LADDER.len()).find(|rank| is_offered(*rank)) {
        return Some(above);
    }
    (0..rank).rev().find(|rank| is_offered(*rank))
}

/// Whether an embedding carries a signal. The shared embedder's failure mode
/// is an all-zero vector, which must never win a vote.
fn has_signal(vector: &[f32]) -> bool {
    vector.iter().any(|value| *value != 0.0)
}

/// Cosine similarity; 0.0 for a zero vector or a dimension mismatch (neither
/// can be a useful neighbour).
fn cosine(left: &[f32], right: &[f32]) -> f32 {
    if left.len() != right.len() || left.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut left_norm = 0.0f32;
    let mut right_norm = 0.0f32;
    for (a, b) in left.iter().zip(right) {
        dot += a * b;
        left_norm += a * a;
        right_norm += b * b;
    }
    if left_norm == 0.0 || right_norm == 0.0 {
        return 0.0;
    }
    dot / (left_norm.sqrt() * right_norm.sqrt())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use async_trait::async_trait;
    use serde_json::json;

    use crate::memory::embedder::Embedder;

    use super::*;

    /// A tiny deterministic bag-of-words embedder: each whitespace token sets
    /// one dimension, so identical texts are identical and shared words pull
    /// vectors together. The counter proves the refresh embeds only new rows.
    struct TokenEmbedder {
        calls: AtomicUsize,
        failing: AtomicBool,
    }

    impl TokenEmbedder {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                failing: AtomicBool::new(false),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl Embedder for TokenEmbedder {
        async fn embed(&self, text: &str) -> Vec<f32> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.failing.load(Ordering::Relaxed) {
                return vec![0.0; 8];
            }
            let mut vector = vec![0.0f32; 8];
            let dims = vector.len();
            for word in text.split_whitespace() {
                let hash = word
                    .bytes()
                    .fold(0usize, |hash, byte| hash.wrapping_mul(31) + byte as usize);
                vector[hash % dims] += 1.0;
            }
            vector
        }

        fn model_id(&self) -> &str {
            "token-test"
        }
    }

    fn all_offered() -> OfferedLabels {
        OfferedLabels {
            trivial: true,
            routine: true,
            involved: true,
            hard: true,
        }
    }

    fn getter(embedder: Arc<TokenEmbedder>) -> EmbedderGetter {
        Arc::new(move || embedder.clone() as Arc<dyn Embedder>)
    }

    fn knn(dir: &Path, embedder: Arc<TokenEmbedder>) -> RouteKnn {
        RouteKnn::new(getter(embedder), dir.join("dispatch_routing.jsonl"))
    }

    fn append(path: &Path, value: Value) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open log");
        writeln!(file, "{value}").expect("append row");
    }

    fn route(path: &Path, worker: &str, text: &str) {
        append(
            path,
            json!({"event": "route", "worker_id": worker, "text": text}),
        );
    }

    fn outcome(path: &Path, worker: &str, label: Option<&str>) {
        append(
            path,
            json!({"event": "outcome", "worker_id": worker, "label": label}),
        );
    }

    fn reroute(path: &Path, worker: &str, to_tier: &str) {
        append(
            path,
            json!({"event": "user_reroute", "worker_id": worker, "to_tier": to_tier}),
        );
    }

    /// An imported label row. The `case_id` is deliberately wrong: the overlay
    /// recomputes the text's own sha and never trusts the row's id.
    fn import(path: &Path, text: &str, tier: &str) {
        append(
            path,
            json!({
                "event": "label_import",
                "case_id": "not-a-real-sha",
                "text": text,
                "tier": tier,
                "origin": "judged",
                "judge": "opus",
                "source_ref": "route:worker-1",
            }),
        );
    }

    #[tokio::test]
    async fn cold_start_has_no_vote() {
        let dir = tempfile::tempdir().expect("tempdir");
        let embedder = Arc::new(TokenEmbedder::new());
        let cold = knn(dir.path(), embedder.clone());
        assert!(cold
            .classify("implement the routing overlay", all_offered(), 30)
            .await
            .is_none());
        let empty = dir.path().join("empty.jsonl");
        std::fs::write(&empty, "").expect("empty log");
        let empty_knn = RouteKnn::new(getter(embedder), empty);
        assert!(empty_knn
            .classify("implement the routing overlay", all_offered(), 30)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn consistent_labelled_rows_answer_with_their_share() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let embedder = Arc::new(TokenEmbedder::new());
        let knn = knn(dir.path(), embedder);
        for index in 0..30 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        knn.indexed_rows().await;
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 30)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "routine");
        assert_eq!(vote.k, ROUTE_KNN_K);
        assert!((vote.share - 1.0).abs() < 1e-9);
        assert!((vote.probabilities["routine"] - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn split_vote_returns_its_share_for_the_caller_to_gate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        // Five identical-text neighbours: three label trivial, two routine.
        // The share is 0.6, under the default 0.80 kNN gate; the overlay still
        // reports the vote so the caller/eval can see the near miss.
        for index in 0..3 {
            let worker = format!("trivial-{index}");
            route(&path, &worker, "alpha beta gamma");
            reroute(&path, &worker, "trivial");
        }
        for index in 0..2 {
            let worker = format!("routine-{index}");
            route(&path, &worker, "alpha beta gamma");
            reroute(&path, &worker, "routine");
        }
        knn.indexed_rows().await;
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 5)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "trivial");
        assert_eq!(vote.k, 5);
        assert!((vote.share - 0.6).abs() < 1e-9);
    }

    #[tokio::test]
    async fn a_tie_cannot_clear_an_inclusive_eighty_percent_gate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        for (index, tier) in [
            ("a", "trivial"),
            ("b", "trivial"),
            ("c", "high"),
            ("d", "high"),
        ]
        .into_iter()
        {
            route(&path, &format!("worker-{index}"), "alpha beta");
            reroute(&path, &format!("worker-{index}"), tier);
        }
        knn.indexed_rows().await;
        let vote = knn
            .classify("alpha beta", all_offered(), 4)
            .await
            .expect("vote");
        assert_eq!(vote.k, 4);
        assert!((vote.share - 0.5).abs() < 1e-9);
        // Ties go to the cheaper tier.
        assert_eq!(vote.tier, "trivial");
    }

    #[tokio::test]
    async fn a_later_label_supersedes_the_earlier_one_for_the_same_worker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        route(&path, "worker-1", "alpha beta gamma");
        // The lead first overrode to trivial, then the worker merged on a
        // harder tier. One worker casts one vote: high, k = 1.
        append(
            &path,
            json!({"event": "lead_override", "worker_id": "worker-1", "lead_tier": "trivial"}),
        );
        outcome(&path, "worker-1", Some("high"));
        knn.indexed_rows().await;
        let vote = knn
            .classify("alpha beta", all_offered(), 1)
            .await
            .expect("vote");
        assert_eq!(vote.k, 1);
        assert_eq!(vote.tier, "high");
        assert!((vote.share - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn reroute_without_its_own_text_borrows_the_workers_route_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        route(&path, "worker-1", "alpha beta gamma");
        reroute(&path, "worker-1", "trivial");
        knn.indexed_rows().await;
        let vote = knn
            .classify("alpha beta", all_offered(), 1)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "trivial");
        assert!((vote.share - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn a_custom_reroute_and_a_textless_label_are_not_training_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        route(&path, "worker-1", "alpha beta gamma");
        reroute(&path, "worker-1", "custom");
        outcome(&path, "worker-without-a-route-row", Some("high"));
        assert_eq!(knn.indexed_rows().await, 0);
        assert!(knn.classify("alpha", all_offered(), 1).await.is_none());
    }

    #[tokio::test]
    async fn labels_fold_onto_the_offered_tiers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        route(&path, "worker-1", "alpha beta");
        outcome(&path, "worker-1", Some("high"));
        // `high` is not offered and nothing above it is either: it folds DOWN
        // to the hardest offered tier below it (`routine`).
        let only_bottom_two = OfferedLabels {
            trivial: true,
            routine: true,
            involved: false,
            hard: false,
        };
        knn.indexed_rows().await;
        let vote = knn
            .classify("alpha beta", only_bottom_two, 1)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "routine");
        assert_eq!(vote.k, 1);
        // `trivial` is not offered: it folds UP to the nearest offered tier
        // (`medium`), while `high` stays put; the 1–1 tie goes to the cheaper
        // tier.
        route(&path, "worker-2", "alpha beta");
        reroute(&path, "worker-2", "trivial");
        let only_top_two = OfferedLabels {
            trivial: false,
            routine: false,
            involved: true,
            hard: true,
        };
        knn.indexed_rows().await;
        let vote = knn
            .classify("alpha beta", only_top_two, 1)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "medium");
        assert_eq!(vote.k, 2);
        assert!((vote.share - 0.5).abs() < 1e-9);
    }

    #[tokio::test]
    async fn old_tier_ids_are_converted_when_read() {
        // Legacy rows keep their bytes on disk; the overlay maps them onto
        // the ladder when it reads them (interface contract, 2026-11-04), so
        // an old `difficult` outcome votes `high` and the legacy id never
        // leaks into a vote.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        for index in 0..5 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta");
            outcome(&path, &worker, Some("difficult"));
        }
        knn.indexed_rows().await;
        let vote = knn.classify("alpha beta", all_offered(), 5).await.expect("vote");
        assert_eq!(vote.tier, "high");
        assert!(!vote.probabilities.contains_key("difficult"), "the legacy id never votes");
        // An old `average` reroute maps onto `routine` the same way: its own
        // text makes it the nearest neighbour, so it lands inside the k=5
        // vote and the converted id is what counts.
        route(&path, "legacy-average", "alpha beta gamma delta");
        reroute(&path, "legacy-average", "average");
        knn.indexed_rows().await;
        let vote =
            knn.classify("alpha beta gamma delta", all_offered(), 6).await.expect("vote");
        assert_eq!(vote.tier, "high");
        assert!(
            vote.probabilities.contains_key("routine"),
            "the old average row voted routine: {:?}",
            vote.probabilities
        );
        assert!(!vote.probabilities.contains_key("average"), "the legacy id never votes");
    }

    #[tokio::test]
    async fn escalate_is_never_indexed_voted_or_returned() {
        // `escalate` is never a first pick: escalation rows are not training
        // labels, so the overlay cannot index, vote or return them.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        for index in 0..3 {
            let worker = format!("escalated-{index}");
            route(&path, &worker, "alpha beta");
            reroute(&path, &worker, "escalate");
        }
        assert_eq!(knn.indexed_rows().await, 0, "an escalation row is never a label");
        assert!(knn.classify("alpha beta", all_offered(), 1).await.is_none());
        // Two real labels beside them still vote — never `escalate`.
        for index in 0..2 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta");
            outcome(&path, &worker, Some("high"));
        }
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 2);
        let vote = knn.classify("alpha beta", all_offered(), 2).await.expect("vote");
        assert_eq!(vote.tier, "high");
        assert!(
            !vote.probabilities.contains_key("escalate"),
            "escalate is never among the voted tiers"
        );
    }

    #[tokio::test]
    async fn growing_the_log_embeds_only_the_appended_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let embedder = Arc::new(TokenEmbedder::new());
        let knn = knn(dir.path(), embedder.clone());
        for index in 0..30 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        knn.indexed_rows().await;
        knn.classify("alpha beta", all_offered(), 30)
            .await
            .expect("vote");
        // 30 row embeddings + 1 query embedding.
        assert_eq!(embedder.calls(), 31);
        for index in 30..32 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        knn.indexed_rows().await;
        knn.classify("alpha beta", all_offered(), 30)
            .await
            .expect("vote");
        // Only the two appended rows re-embed, plus the new query.
        assert_eq!(embedder.calls(), 31 + 2 + 1);
    }

    #[tokio::test]
    async fn embedder_failure_falls_back_to_laya() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let embedder = Arc::new(TokenEmbedder::new());
        let knn = knn(dir.path(), embedder.clone());
        for index in 0..30 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        embedder.failing.store(true, Ordering::Relaxed);
        assert_eq!(knn.indexed_rows().await, 0);
        assert!(knn
            .classify("alpha beta", all_offered(), 30)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn imported_label_votes_at_half_weight() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        // Two real routine labels and three imported high labels: the
        // imports count half, so routine wins 2.0 of 3.5 total weight.
        for index in 0..2 {
            let worker = format!("real-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        for index in 0..3 {
            import(&path, &format!("delta-{index} epsilon zeta"), "high");
        }
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 5);
        assert_eq!(knn.real_label_count().await, 2);
        let vote = knn
            .classify("alpha beta gamma delta epsilon zeta", all_offered(), 2)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "routine");
        assert_eq!(vote.k, 5);
        assert_eq!(vote.imported_votes, 3);
        assert!((vote.share - 2.0 / 3.5).abs() < 1e-9);
        assert!((vote.probabilities["routine"] - 2.0 / 3.5).abs() < 1e-9);
        assert!((vote.probabilities["high"] - 1.5 / 3.5).abs() < 1e-9);
    }

    #[tokio::test]
    async fn real_label_supersedes_import_for_same_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        // The import arrives first, the real label later: the import's vote
        // is withdrawn at that refresh.
        import(&path, "alpha beta gamma", "high");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        route(&path, "worker-1", "alpha beta gamma");
        outcome(&path, "worker-1", Some("routine"));
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        assert_eq!(knn.real_label_count().await, 1);
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 1)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "routine");
        assert_eq!(vote.k, 1);
        assert_eq!(vote.imported_votes, 0);
        assert!((vote.share - 1.0).abs() < 1e-9);
        // A later import for the same text is skipped outright.
        import(&path, "alpha beta gamma", "medium");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 1)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "routine");
        assert_eq!(vote.imported_votes, 0);
        assert!((vote.share - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn later_import_replaces_earlier_for_same_case() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let embedder = Arc::new(TokenEmbedder::new());
        let knn = knn(dir.path(), embedder.clone());
        import(&path, "alpha beta gamma", "high");
        import(&path, "alpha beta gamma", "trivial");
        knn.indexed_rows().await;
        // One vote per case: the later import replaced the earlier one, and
        // the unchanged text reuses its vector (no re-embed).
        assert_eq!(embedder.calls(), 1);
        let vote = knn
            .classify("alpha beta", all_offered(), 0)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "trivial");
        assert_eq!(vote.k, 1);
        assert_eq!(vote.imported_votes, 1);
        assert!((vote.share - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn imports_do_not_count_toward_min_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        for index in 0..29 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        for index in 0..50 {
            import(&path, &format!("delta-{index} epsilon zeta"), "high");
        }
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 79);
        assert_eq!(knn.real_label_count().await, 29);
        // 29 real labels stay below the 30-row floor however many imports
        // exist: the overlay does not answer.
        assert!(knn
            .classify("alpha beta gamma", all_offered(), 30)
            .await
            .is_none());
        // At 29 the floor is met and the vote happens.
        assert!(knn
            .classify("alpha beta gamma", all_offered(), 29)
            .await
            .is_some());
    }

    #[tokio::test]
    async fn classify_excluding_skips_every_entry_with_that_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        for index in 0..30 {
            let worker = format!("routine-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        for index in 0..2 {
            let worker = format!("high-{index}");
            route(&path, &worker, "alpha beta delta");
            outcome(&path, &worker, Some("high"));
        }
        knn.indexed_rows().await;
        let query = "alpha beta delta";
        let vote = knn
            .classify_excluding(query, all_offered(), 30, &text_sha256(query))
            .await
            .expect("vote");
        // The two high entries share the query's text and are excluded: the
        // five nearest remaining neighbours are routine.
        assert_eq!(vote.tier, "routine");
        assert_eq!(vote.k, 5);
        assert_eq!(vote.imported_votes, 0);
        assert!((vote.share - 1.0).abs() < 1e-9);
        // Excluding a text nobody owns leaves the high entries in the vote.
        let vote = knn
            .classify_excluding(query, all_offered(), 30, &"0".repeat(64))
            .await
            .expect("vote");
        assert!(vote.probabilities.contains_key("high"));
        assert_eq!(vote.imported_votes, 0);
    }

    #[tokio::test]
    async fn escalate_import_is_never_indexed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        for index in 0..30 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        import(&path, "delta epsilon zeta", "escalate");
        import(&path, "eta theta iota", "custom");
        import(&path, "kappa lambda mu", "unknown-tier");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 30, "no import was indexed");
        assert_eq!(knn.real_label_count().await, 30);
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 30)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "routine");
        assert_eq!(vote.imported_votes, 0);
        assert!((vote.share - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn classify_excluding_guards_and_floor() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        for index in 0..3 {
            let worker = format!("worker-{index}");
            route(&path, &worker, "alpha beta gamma");
            outcome(&path, &worker, Some("routine"));
        }
        knn.indexed_rows().await;
        // A sha no entry owns, so the exclusion itself removes nobody.
        let nobody = text_sha256("no such text");
        // No empty text.
        assert!(knn
            .classify_excluding("   ", all_offered(), 3, &nobody)
            .await
            .is_none());
        // At least two offered tiers.
        let only_bottom = OfferedLabels {
            trivial: true,
            routine: false,
            involved: false,
            hard: false,
        };
        assert!(knn
            .classify_excluding("alpha beta gamma", only_bottom, 3, &nobody)
            .await
            .is_none());
        // EXACTLY two offered tiers (routine and high) is the last admissible
        // choice and must still answer: `count() <= 2` would refuse it.
        let two = OfferedLabels {
            trivial: false,
            routine: true,
            involved: false,
            hard: true,
        };
        assert!(knn
            .classify_excluding("alpha beta gamma", two, 3, &nobody)
            .await
            .is_some());
        assert!(knn.classify("alpha beta gamma", two, 3).await.is_some());
        // Exactly min_rows real labels: the floor is met and it answers;
        // one more required: None.
        assert!(knn
            .classify_excluding("alpha beta gamma", all_offered(), 3, &nobody)
            .await
            .is_some());
        assert!(knn
            .classify_excluding("alpha beta gamma", all_offered(), 4, &nobody)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn relabelled_worker_still_owns_its_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        // A second real label for an already-labelled worker (a reroute) is
        // for the SAME text: the text stays owned, so an import of it must
        // not be indexed and must not vote.
        route(&path, "worker-1", "alpha beta gamma");
        outcome(&path, "worker-1", Some("routine"));
        reroute(&path, "worker-1", "medium");
        import(&path, "alpha beta gamma", "high");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        assert_eq!(knn.real_label_count().await, 1);
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 1)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "medium", "the later reroute label won");
        assert_eq!(vote.imported_votes, 0);
        assert!((vote.share - 1.0).abs() < 1e-9);
        // A worker whose route text changed frees the OLD text: an import of
        // the old text then votes, at half weight, while the NEW text stays
        // owned and its import is skipped.
        route(&path, "worker-1", "eta theta iota");
        outcome(&path, "worker-1", Some("high"));
        import(&path, "alpha beta gamma", "trivial");
        import(&path, "eta theta iota", "routine");
        knn.indexed_rows().await;
        // The real label plus the one import of the freed old text.
        assert_eq!(knn.indexed_rows().await, 2);
        assert_eq!(knn.real_label_count().await, 1);
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 1)
            .await
            .expect("vote");
        assert_eq!(vote.k, 2);
        assert_eq!(vote.imported_votes, 1);
        // The import's half vote is visible in the share: high 1.0 of 1.5.
        assert!((vote.share - 1.0 / 1.5).abs() < 1e-9);
        assert!((vote.probabilities["trivial"] - 0.5 / 1.5).abs() < 1e-9);
    }

    #[tokio::test]
    async fn a_fix_downshift_route_row_is_not_the_workers_text() {
        // review.rs reuses a worker's id for a route row whose text is the
        // review finding (skip fix_downshift_*): pass 1 must ignore it, or
        // the worker's real label indexes the finding text — an import of
        // the real step text would then vote, and the leave-one-out eval
        // would exclude the wrong sha (plan d4d7605c review).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        route(&path, "worker-1", "alpha beta gamma");
        outcome(&path, "worker-1", Some("routine"));
        append(
            &path,
            json!({"event": "route", "worker_id": "worker-1", "skip": "fix_downshift_too_low", "text": "finding text zeta"}),
        );
        // The review reroutes the worker: a second real label, which without
        // the fix would re-index the entry with the finding text.
        reroute(&path, "worker-1", "medium");
        import(&path, "alpha beta gamma", "high");
        knn.indexed_rows().await;
        // The dispatch text is what the real label owns: the import of it is
        // not indexed and does not vote, and the later label won.
        assert_eq!(knn.indexed_rows().await, 1);
        assert_eq!(knn.real_label_count().await, 1);
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 1)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "medium");
        assert_eq!(vote.imported_votes, 0);
        // Leave-one-out excludes the worker's entry by the DISPATCH text's
        // sha, not the finding text's.
        assert!(knn
            .classify_excluding(
                "alpha beta gamma",
                all_offered(),
                1,
                &text_sha256("alpha beta gamma")
            )
            .await
            .is_none());
        let vote = knn
            .classify_excluding(
                "alpha beta gamma",
                all_offered(),
                1,
                &text_sha256("finding text zeta"),
            )
            .await
            .expect("vote");
        assert_eq!(vote.tier, "medium");
        assert_eq!(vote.k, 1);
    }

    #[tokio::test]
    async fn a_failed_embed_still_withdraws_the_import() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let embedder = Arc::new(TokenEmbedder::new());
        let knn = knn(dir.path(), embedder.clone());
        // A first real label whose embed fails still withdraws an import of
        // the same text: ownership and the withdrawal need no vector, and
        // the watermark moves past the row either way.
        import(&path, "alpha beta gamma", "high");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        route(&path, "worker-1", "alpha beta gamma");
        outcome(&path, "worker-1", Some("routine"));
        embedder.failing.store(true, Ordering::Relaxed);
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 0, "the import no longer votes");
        // The text stays owned: a retrying import is skipped even after the
        // embedder recovers, until a full rebuild re-embeds the worker.
        embedder.failing.store(false, Ordering::Relaxed);
        import(&path, "alpha beta gamma", "medium");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 0);
        assert!(knn
            .classify("alpha beta gamma", all_offered(), 0)
            .await
            .is_none());
        // The same holds when an already-labelled worker's text changes: the
        // import of the NEW text is withdrawn even though its embed fails.
        route(&path, "worker-2", "delta epsilon zeta");
        outcome(&path, "worker-2", Some("routine"));
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        route(&path, "worker-2", "eta theta iota");
        import(&path, "eta theta iota", "high");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 2, "the new-text import votes");
        embedder.failing.store(true, Ordering::Relaxed);
        outcome(&path, "worker-2", Some("high"));
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1, "the import was withdrawn");
        embedder.failing.store(false, Ordering::Relaxed);
        import(&path, "eta theta iota", "routine");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
    }

    #[tokio::test]
    async fn two_new_workers_share_a_text_until_both_leave() {
        // The FIRST-label increment grows the ownership count per worker, not
        // just per text: two new workers labelled on one text in the same
        // refresh leave an owner behind when the first moves away, so an
        // import of that text stays silent until the LAST worker leaves
        // (route_knn.rs pass 2, the first-label `labelled_text_shas` step).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        // Both FIRST labels on the same text, in one refresh.
        for worker in ["worker-1", "worker-2"] {
            route(&path, worker, "alpha beta gamma");
            outcome(&path, worker, Some("routine"));
        }
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 2);
        // worker-1 moves on: worker-2 still owns the shared text, so an
        // import of it is not indexed and does not vote.
        route(&path, "worker-1", "omega sigma tau");
        outcome(&path, "worker-1", Some("routine"));
        knn.indexed_rows().await;
        import(&path, "alpha beta gamma", "trivial");
        knn.indexed_rows().await;
        assert_eq!(
            knn.indexed_rows().await,
            2,
            "the import must not be indexed while one owner remains"
        );
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 2)
            .await
            .expect("vote");
        assert_eq!(vote.imported_votes, 0);
        assert!(
            !vote.probabilities.contains_key("trivial"),
            "the import never voted: {:?}",
            vote.probabilities
        );
        // The last owner leaves too: the text is free, so a NEW import of it
        // votes at half weight beside the two real labels.
        route(&path, "worker-2", "delta epsilon zeta");
        outcome(&path, "worker-2", Some("high"));
        knn.indexed_rows().await;
        import(&path, "alpha beta gamma", "trivial");
        knn.indexed_rows().await;
        assert_eq!(
            knn.indexed_rows().await,
            3,
            "two real labels and the freed text's import"
        );
        let vote = knn
            .classify("alpha beta gamma", all_offered(), 2)
            .await
            .expect("vote");
        assert_eq!(vote.k, 3);
        assert_eq!(vote.imported_votes, 1);
        assert!((vote.probabilities["trivial"] - 0.5 / 2.5).abs() < 1e-9);
    }

    #[tokio::test]
    async fn a_relabelled_worker_still_owns_its_new_text() {
        // A worker whose route text changed records ownership of its NEW
        // text (route_knn.rs, pass 2's slot branch). Losing that count lets
        // an import of the new text vote beside the real label.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        route(&path, "worker-1", "alpha beta gamma");
        outcome(&path, "worker-1", Some("routine"));
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        // The worker's route text changes and its label moves with it.
        route(&path, "worker-1", "delta epsilon zeta");
        outcome(&path, "worker-1", Some("high"));
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        // The new text is owned: an import of it is not indexed and does not
        // vote.
        import(&path, "delta epsilon zeta", "trivial");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 1);
        let vote = knn
            .classify("delta epsilon zeta", all_offered(), 1)
            .await
            .expect("vote");
        assert_eq!(vote.tier, "high");
        assert_eq!(vote.k, 1);
        assert_eq!(vote.imported_votes, 0);
        assert!((vote.share - 1.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn a_shared_text_stays_owned_until_its_last_worker_leaves() {
        // The ownership count is shared: two workers on one text leave one
        // owner when the first moves away, so the text stays owned until the
        // LAST worker leaves. A per-worker flag (or a count that never
        // increments past the first owner) would free the text too early and
        // let an import vote beside a real label.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        for worker in ["worker-1", "worker-2"] {
            route(&path, worker, "alpha beta gamma");
            outcome(&path, worker, Some("routine"));
            knn.indexed_rows().await;
        }
        assert_eq!(knn.indexed_rows().await, 2);
        // Both workers move to the same new text, then ONE moves on again.
        for worker in ["worker-1", "worker-2"] {
            route(&path, worker, "delta epsilon zeta");
            outcome(&path, worker, Some("high"));
            knn.indexed_rows().await;
        }
        route(&path, "worker-1", "omega sigma tau");
        outcome(&path, "worker-1", Some("routine"));
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 2);
        // worker-2 still owns the shared text: an import of it is not
        // indexed and does not vote.
        import(&path, "delta epsilon zeta", "trivial");
        knn.indexed_rows().await;
        assert_eq!(knn.indexed_rows().await, 2);
        let vote = knn
            .classify("delta epsilon zeta", all_offered(), 2)
            .await
            .expect("vote");
        // Both real owners vote (a 1.0/1.0 tie, so the cheaper tier wins);
        // the import's `trivial` label must not appear at all.
        assert_eq!(vote.k, 2);
        assert_eq!(vote.imported_votes, 0);
        assert!(
            !vote.probabilities.contains_key("trivial"),
            "the import never voted: {:?}",
            vote.probabilities
        );
    }

    #[tokio::test]
    async fn forty_real_and_hundred_imports_answer_with_half_weight_imports() {
        // The plan's first acceptance scenario: 40 real labels and 100
        // label_import rows. The overlay answers (the min_rows floor counts
        // real workers only), imported neighbours count half, and
        // imported_votes reports how many of the K were imported.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dispatch_routing.jsonl");
        let knn = knn(dir.path(), Arc::new(TokenEmbedder::new()));
        // Two real labels on the query's exact text and 38 on an unrelated
        // one: the five nearest neighbours are the two real labels and
        // three imports.
        for index in 0..2 {
            let worker = format!("near-{index}");
            route(&path, &worker, "alpha beta gamma delta");
            outcome(&path, &worker, Some("routine"));
        }
        for index in 0..38 {
            let worker = format!("far-{index}");
            route(&path, &worker, "omega sigma tau");
            outcome(&path, &worker, Some("routine"));
        }
        for index in 0..100 {
            import(
                &path,
                &format!("alpha beta gamma delta import-{index}"),
                "high",
            );
        }
        knn.indexed_rows().await;
        assert_eq!(knn.real_label_count().await, 40);
        assert_eq!(knn.indexed_rows().await, 140);
        let vote = knn
            .classify("alpha beta gamma delta", all_offered(), 30)
            .await
            .expect("the overlay answers");
        assert_eq!(vote.k, 5);
        assert_eq!(vote.imported_votes, 3);
        // Two real routine labels (weight 2.0) beat three imported high
        // labels (weight 1.5): routine wins 2.0 of 3.5 total weight.
        assert_eq!(vote.tier, "routine");
        assert!((vote.share - 2.0 / 3.5).abs() < 1e-9);
        assert!((vote.probabilities["routine"] - 2.0 / 3.5).abs() < 1e-9);
        assert!((vote.probabilities["high"] - 1.5 / 3.5).abs() < 1e-9);
    }
}
