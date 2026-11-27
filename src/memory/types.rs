// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Memory types — `MemoryTier`, `Memory`, `MemoryData`.
//!
//! The four-tier model after agent-memory.dev:
//! - **Working** — raw tool-use events (highest recency)
//! - **Episodic** — compressed session summaries
//! - **Semantic** — distilled cross-session facts
//! - **Procedural** — learned recurring workflows

use serde::{Deserialize, Serialize};

/// The four memory tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryTier {
    /// Raw tool-use events from the current + recent sessions.
    Working,
    /// Compressed session summaries.
    Episodic,
    /// Distilled cross-session facts.
    Semantic,
    /// Learned recurring workflows.
    Procedural,
}

impl MemoryTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            MemoryTier::Working => "working",
            MemoryTier::Episodic => "episodic",
            MemoryTier::Semantic => "semantic",
            MemoryTier::Procedural => "procedural",
        }
    }

    /// Parse a tier from its string form (`_opt`: Option-returning parse —
    /// deliberately NOT `std::str::FromStr`, which would force a `Result`
    /// + error type).
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "working" => Some(Self::Working),
            "episodic" => Some(Self::Episodic),
            "semantic" => Some(Self::Semantic),
            "procedural" => Some(Self::Procedural),
            _ => None,
        }
    }
}

impl std::fmt::Display for MemoryTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The provenance class of a memory record.
///
/// - **Authored** — written by the agent or user via `memory_write` (facts,
///   decisions, workflows). Sacred: index rebuilds never touch these.
/// - **Derived** — regenerable digests built by the indexer from on-disk
///   truth (`.coding/plans/*`, `.coding/reviews/*`, backlog, git). A rebuild
///   drops and re-creates these freely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryClass {
    /// Agent/user-authored knowledge (the default).
    #[default]
    Authored,
    /// Indexer-built digest pointing at an on-disk source of truth.
    Derived,
}

impl MemoryClass {
    /// The stable string form stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            MemoryClass::Authored => "authored",
            MemoryClass::Derived => "derived",
        }
    }

    /// Parse a class from its string form (`_opt`: Option-returning parse —
    /// deliberately NOT `std::str::FromStr`, which would force a `Result`
    /// + error type).
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "authored" => Some(Self::Authored),
            "derived" => Some(Self::Derived),
            _ => None,
        }
    }
}

impl std::fmt::Display for MemoryClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The typed-record classification of a memory, parsed from its title prefix
/// (`SPEC:` / `DECISION:` / `BUG:` / `PLAN:` / `HOW:` / `REVIEW:`). Typed records
/// are pointer-first (the gist + a path/commit pointer; the file carries the
/// detail) and are filterable via `memory_list` and recall; `None` is an
/// ordinary untyped memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryRecordType {
    /// `SPEC:` — how a feature or subsystem is supposed to work.
    Spec,
    /// `DECISION:` — a choice plus its one-line rationale.
    Decision,
    /// `BUG:` — symptom → root cause → fix + regression test.
    Bug,
    /// `PLAN:` — a plan digest (goal, branch, commit, verdict, review path).
    Plan,
    /// `HOW:` — a recurring workflow recipe.
    How,
    /// `REVIEW:` — a review-report digest (verdict + findings count + path).
    /// Usually indexer-written (Phase 2 derived records).
    Review,
    /// No typed prefix — an ordinary memory (the default).
    #[default]
    None,
}

impl MemoryRecordType {
    /// The stable string form stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            MemoryRecordType::Spec => "spec",
            MemoryRecordType::Decision => "decision",
            MemoryRecordType::Bug => "bug",
            MemoryRecordType::Plan => "plan",
            MemoryRecordType::How => "how",
            MemoryRecordType::Review => "review",
            MemoryRecordType::None => "none",
        }
    }

    /// Parse a record type from its string form (`_opt`: Option-returning
    /// parse — deliberately NOT `std::str::FromStr`, which would force a
    /// `Result` + error type).
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "spec" => Some(Self::Spec),
            "decision" => Some(Self::Decision),
            "bug" => Some(Self::Bug),
            "plan" => Some(Self::Plan),
            "how" => Some(Self::How),
            "review" => Some(Self::Review),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    /// Classify a title by its typed-record prefix. Case-sensitive, prefix at
    /// position 0 (`"BUG: crash"` → `Bug`; `"bug: crash"` / `"note: BUG:"` →
    /// `None`).
    pub fn from_title(title: &str) -> Self {
        const PREFIXES: &[(&str, MemoryRecordType)] = &[
            ("SPEC:", MemoryRecordType::Spec),
            ("DECISION:", MemoryRecordType::Decision),
            ("BUG:", MemoryRecordType::Bug),
            ("PLAN:", MemoryRecordType::Plan),
            ("HOW:", MemoryRecordType::How),
            ("REVIEW:", MemoryRecordType::Review),
        ];
        for (prefix, record_type) in PREFIXES {
            if title.starts_with(prefix) {
                return *record_type;
            }
        }
        MemoryRecordType::None
    }

    /// The default auto-truncation length (in chars) for derived/captured
    /// digests of this record type (configurable via MemorySearchConfig).
    /// Typed records are pointer-first — the memory carries the gist + the
    /// path/commit, the file carries the detail. `How`/`None` have no
    /// budget (their digests use the SPEC/REVIEW default of 500).
    pub fn content_budget(&self) -> Option<usize> {
        match self {
            MemoryRecordType::Plan => Some(400),
            MemoryRecordType::Bug => Some(600),
            MemoryRecordType::Spec => Some(500),
            MemoryRecordType::Decision => Some(300),
            MemoryRecordType::Review => Some(500),
            MemoryRecordType::How | MemoryRecordType::None => None,
        }
    }
}

impl std::fmt::Display for MemoryRecordType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A memory entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub tier: MemoryTier,
    pub title: String,
    pub content: String,
    pub strength: f64,
    pub access_count: u32,
    pub created_at: i64,
    pub last_accessed_at: i64,
    pub source_session_ids: Vec<String>,
    /// Tier-specific payload as JSON.
    pub data: serde_json::Value,
    /// Provenance class (authored vs indexer-derived).
    #[serde(default)]
    pub record_class: MemoryClass,
    /// Typed-record classification parsed from the title prefix.
    #[serde(default)]
    pub record_type: MemoryRecordType,
    /// Id of the memory that supersedes this one; `None` while the memory is
    /// live. Superseded memories are history — excluded from recall by
    /// default, retrievable via `include_superseded`.
    #[serde(default)]
    pub superseded_by: Option<String>,
    /// Why this record was quarantined by the startup digest-integrity
    /// sweep (backlog c68a8c3b — src/memory/integrity.rs); `None` while
    /// the record is live. Quarantined records are excluded from
    /// recall/listing/primer by default, retrievable via
    /// `include_quarantined` — recoverable history, never a delete.
    #[serde(default)]
    pub quarantined: Option<String>,
    /// Optional embedding vector (not serialized to JSON normally).
    #[serde(default, skip_serializing)]
    pub embedding: Vec<f32>,
}

impl Memory {
    /// Create a new memory with default strength and timestamps.
    pub fn new(
        tier: MemoryTier,
        title: impl Into<String>,
        content: impl Into<String>,
        now: i64,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            tier,
            title: title.into(),
            content: content.into(),
            strength: 1.0,
            access_count: 0,
            created_at: now,
            last_accessed_at: now,
            source_session_ids: Vec::new(),
            data: serde_json::Value::Null,
            record_class: MemoryClass::Authored,
            record_type: MemoryRecordType::None,
            superseded_by: None,
            quarantined: None,
            embedding: Vec::new(),
        }
    }

    /// True when the record asserts something the repo or a test can check —
    /// a SPEC / DECISION / BUG / HOW claim of the semantic or procedural
    /// tier. PLAN and REVIEW digests are pointers at a file rather than
    /// claims of their own, so they are never marked (plan 373dec00 step 4).
    pub fn is_claim(&self) -> bool {
        matches!(self.tier, MemoryTier::Semantic | MemoryTier::Procedural)
            && !matches!(
                self.record_type,
                MemoryRecordType::Plan | MemoryRecordType::Review
            )
    }

    /// True when the record says how it is known: a non-blank `evidence`
    /// note, a non-blank `how_known` note (the extractor's field), or a BUG
    /// that names its regression test — in `data.regression_test` (the
    /// indexer's finding) or in the record's own text.
    ///
    /// Confirmation is a bonus, never a penalty: a row that cannot state its
    /// evidence still ranks, it just does not gain the bonus (see
    /// `recall_peek`'s scoring).
    pub fn is_confirmed(&self) -> bool {
        fn non_blank(value: &serde_json::Value, key: &str) -> bool {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        }
        if non_blank(&self.data, "evidence") || non_blank(&self.data, "how_known") {
            return true;
        }
        if self.record_type == MemoryRecordType::Bug {
            if self
                .data
                .get("regression_test")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                return true;
            }
            if self.content.to_lowercase().contains("regression") {
                return true;
            }
        }
        false
    }

    /// True when the record is a claim that does not say how it is known —
    /// `memory_search` tags the line `[unconfirmed]`. Digests, episodic rows
    /// and working rows are never marked.
    pub fn is_unconfirmed(&self) -> bool {
        self.is_claim() && !self.is_confirmed()
    }
}

/// One entry of the rolling memory-access log — surfaced in the Graph tab's
/// "Memory access" section so store activity (reads + writes) is visible at
/// a glance. Kept newest-last in a capped in-memory ring on
/// [`MemoryStore`](crate::memory::MemoryStore); a restart starts it empty.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryAccessEntry {
    /// Unix timestamp (seconds) of the access, from the store's clock.
    pub at: i64,
    /// The operation kind: `"read"` (recall / session primer) or `"write"`.
    pub op: String,
    /// The tier a write targeted, or the tier filter a read used. `None`
    /// when a read had no explicit tier (the default filter) — writes
    /// always carry a tier.
    pub tier: Option<String>,
    /// What was searched for (a recall query / `"session primer"`) or
    /// written (the memory title), truncated to a bounded length.
    pub detail: String,
    /// How many memories a read returned. `None` for writes.
    pub hits: Option<usize>,
}

/// Tier-specific payloads (stored as JSON in the `data` column).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryData {
    /// Raw tool event: tool_name, tool_input, tool_output, error.
    Working(WorkingData),
    /// Session summary: narrative, key_decisions, files_modified, concepts.
    Episodic(EpisodicData),
    /// Distilled fact: fact, confidence (0-1, rises with reinforcement).
    Semantic(SemanticData),
    /// Learned workflow: name, steps[], trigger_condition, expected_outcome, frequency.
    Procedural(ProceduralData),
}

/// Working-memory payload — a raw tool event.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkingData {
    pub tool_name: String,
    pub tool_input: serde_json::Value,
    pub tool_output: String,
    pub error: Option<String>,
}

/// Episodic-memory payload — a session summary.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EpisodicData {
    pub narrative: String,
    pub key_decisions: Vec<String>,
    pub files_modified: Vec<String>,
    pub concepts: Vec<String>,
}

/// Semantic-memory payload — a distilled fact.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SemanticData {
    pub fact: String,
    /// 0.0–1.0; rises with reinforcement across sessions.
    pub confidence: f64,
    /// What shows the fact is true — a test, a file, a run, or that the user
    /// said so (plan 373dec00). Optional: extraction output that omits it and
    /// rows written before the field existed deserialize as `None`, and a
    /// `None` is serialized away so those rows keep their old shape byte for
    /// byte (no schema migration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub how_known: Option<String>,
}

/// Procedural-memory payload — a learned workflow.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProceduralData {
    pub name: String,
    pub steps: Vec<String>,
    pub trigger_condition: String,
    pub expected_outcome: String,
    pub frequency: u32,
}

/// A filter for memory recall.
///
/// Serialisable so a remote worker node can relay a recall call's filter to
/// the hub, which answers against the one shared store. Every field is
/// optional on the wire (`#[serde(default)]`): an omitted field takes
/// [`MemoryFilter::default`]'s value, so the exclusion defaults stay
/// `true` for a link payload that only names a tier or a limit.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryFilter {
    pub tier: Option<MemoryTier>,
    pub limit: Option<usize>,
    /// When `true` (the default), working-tier memories are excluded from
    /// recall. Working memories are raw tool-output snapshots meant as
    /// consolidation *input*, not recall *output* — left in, they crowd out
    /// distilled facts (they match common keywords and carry fresh strength).
    /// Set to `false` via [`MemoryFilter::include_working`] to recall raw
    /// events (rarely needed). Ignored when `tier` is explicitly set (an
    /// explicit tier always wins).
    pub exclude_working: bool,
    /// When `true` (the default), superseded memories are excluded from
    /// recall/listing — supersession is history, not live knowledge. Set to
    /// `false` via [`MemoryFilter::include_superseded`] to retrieve history.
    pub exclude_superseded: bool,
    /// When `true` (the default), quarantined records (the startup
    /// digest-integrity sweep's finds, backlog c68a8c3b) are excluded
    /// from recall/listing and the session primer — a malformed or
    /// self-contradicted record is not live knowledge. Set to `false`
    /// via [`MemoryFilter::include_quarantined`] to retrieve them
    /// (recoverable history — quarantine never deletes).
    pub exclude_quarantined: bool,
    /// Optional typed-record filter — restrict results to one record type
    /// (`SPEC:`/`DECISION:`/`BUG:`/`PLAN:`/`HOW:`/`REVIEW:`). `None` matches all.
    pub record_type: Option<MemoryRecordType>,
    /// Optional title prefix filter (case-sensitive, position 0 — e.g.
    /// `"BUG: login"`). Used by `memory_list` to browse a title namespace.
    /// `None` matches all.
    pub title_prefix: Option<String>,
}

impl Default for MemoryFilter {
    fn default() -> Self {
        Self {
            tier: None,
            limit: None,
            exclude_working: true,
            exclude_superseded: true,
            exclude_quarantined: true,
            record_type: None,
            title_prefix: None,
        }
    }
}

impl MemoryFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tier(mut self, tier: MemoryTier) -> Self {
        self.tier = Some(tier);
        self
    }

    pub fn limit(mut self, n: usize) -> Self {
        self.limit = Some(n);
        self
    }

    /// Opt into recalling working-tier (raw tool-event) memories. Off by
    /// default — working memories are consolidation input, not recall output.
    pub fn include_working(mut self) -> Self {
        self.exclude_working = false;
        self
    }

    /// Opt into recalling superseded memories (history). Off by default —
    /// superseded records are excluded entirely, not merely downranked.
    pub fn include_superseded(mut self) -> Self {
        self.exclude_superseded = false;
        self
    }

    /// Opt into listing/recalling quarantined records (the startup
    /// digest-integrity sweep's finds — recoverable history). Off by
    /// default — quarantined records are excluded entirely, not merely
    /// downranked.
    pub fn include_quarantined(mut self) -> Self {
        self.exclude_quarantined = false;
        self
    }

    /// Restrict results to one typed-record class.
    pub fn record_type(mut self, record_type: MemoryRecordType) -> Self {
        self.record_type = Some(record_type);
        self
    }

    /// Restrict results to memories whose title starts with `prefix`
    /// (case-sensitive, position 0 — e.g. `"BUG: login"`). A browse
    /// convenience for `memory_list`; recall rarely needs it (the query
    /// already covers keywords).
    pub fn title_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.title_prefix = Some(prefix.into());
        self
    }
}

/// Default recency half-life (days) for recall/primer ranking.
pub const DEFAULT_DECAY_HALF_LIFE_DAYS: f64 = 20.0;

/// Default cap on derived (indexer/captured) records per class in one result
/// set.
pub const DEFAULT_DERIVED_PER_CLASS_CAP: usize = 10;

/// The retrieval/indexing scale knobs (Phase 2), live-editable from
/// Settings → Memory. Persisted as the `[memory]` section of `config.toml`;
/// the store holds a snapshot that recall and the indexer read per call,
/// so a Settings save takes effect without a restart. Defaults mirror the
/// historical hardcoded behavior for the per-query cap and the budgets; the
/// decay half-life and the derived per-class cap were raised on 2026-11-11
/// (see the field docs) — an untouched config otherwise changes nothing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MemorySearchConfig {
    /// Recency half-life (days) for the Ebbinghaus strength decay used in
    /// recall/primer ranking. Default [`DEFAULT_DECAY_HALF_LIFE_DAYS`] (20
    /// days, raised from 7 on 2026-11-11).
    pub decay_half_life_days: f64,
    /// Default per-query result cap when the caller passes no explicit limit
    /// (an explicit filter limit always wins). Default 50 — the effective
    /// ceiling today (the FTS candidate pool is 50).
    pub per_query_cap: usize,
    /// Max DERIVED records of one record type in a single recall result
    /// (authored records are never capped). Default
    /// [`DEFAULT_DERIVED_PER_CLASS_CAP`] (10, raised from 5 on 2026-11-11) —
    /// the scale backstop that keeps thousands of indexer digests from
    /// crowding authored knowledge out of a result set.
    pub derived_per_class_cap: usize,
    /// Digest auto-truncation lengths (chars) for derived/captured digests,
    /// read by the indexer and finish-capture. Defaults mirror
    /// [`MemoryRecordType::content_budget`].
    pub plan_budget: usize,
    /// See `plan_budget`.
    pub bug_budget: usize,
    /// See `plan_budget`.
    pub spec_budget: usize,
    /// See `plan_budget`.
    pub decision_budget: usize,
    /// See `plan_budget`.
    pub review_budget: usize,
}

impl Default for MemorySearchConfig {
    fn default() -> Self {
        // Budgets derive from content_budget() so the two can never drift.
        Self {
            decay_half_life_days: DEFAULT_DECAY_HALF_LIFE_DAYS,
            per_query_cap: 50,
            derived_per_class_cap: DEFAULT_DERIVED_PER_CLASS_CAP,
            plan_budget: MemoryRecordType::Plan.content_budget().unwrap_or(400),
            bug_budget: MemoryRecordType::Bug.content_budget().unwrap_or(600),
            spec_budget: MemoryRecordType::Spec.content_budget().unwrap_or(500),
            decision_budget: MemoryRecordType::Decision.content_budget().unwrap_or(300),
            review_budget: MemoryRecordType::Review.content_budget().unwrap_or(500),
        }
    }
}

impl MemorySearchConfig {
    /// The content budget for a record type under this config — the
    /// configurable counterpart of [`MemoryRecordType::content_budget`].
    pub fn digest_budget(&self, record_type: MemoryRecordType) -> Option<usize> {
        match record_type {
            MemoryRecordType::Plan => Some(self.plan_budget),
            MemoryRecordType::Bug => Some(self.bug_budget),
            MemoryRecordType::Spec => Some(self.spec_budget),
            MemoryRecordType::Decision => Some(self.decision_budget),
            MemoryRecordType::Review => Some(self.review_budget),
            MemoryRecordType::How | MemoryRecordType::None => None,
        }
    }

    /// Clamp every knob into a sane range — a typo in `config.toml` must not
    /// disable recall or unbound the result set (mirrors
    /// `TraceConfig::clamped`). A non-finite half-life (TOML allows `nan`)
    /// falls back to the default rather than producing NaN scores.
    pub fn clamped(self) -> Self {
        Self {
            decay_half_life_days: if self.decay_half_life_days.is_finite() {
                self.decay_half_life_days.clamp(0.1, 365.0)
            } else {
                DEFAULT_DECAY_HALF_LIFE_DAYS
            },
            per_query_cap: self.per_query_cap.clamp(1, 500),
            derived_per_class_cap: self.derived_per_class_cap.clamp(1, 100),
            plan_budget: self.plan_budget.clamp(50, 5000),
            bug_budget: self.bug_budget.clamp(50, 5000),
            spec_budget: self.spec_budget.clamp(50, 5000),
            decision_budget: self.decision_budget.clamp(50, 5000),
            review_budget: self.review_budget.clamp(50, 5000),
        }
    }
}

/// A session record (for provenance + episodic summaries).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub project: String,
    pub created_at: i64,
    pub ended_at: Option<i64>,
}

impl Session {
    pub fn new(project: impl Into<String>, now: i64) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            project: project.into(),
            created_at: now,
            ended_at: None,
        }
    }
}

/// A single LLM-request usage record (one row in `request_stats`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestStats {
    /// Unique row id (a UUID string).
    pub id: String,
    /// The memory session this request belongs to, when known.
    pub session_id: Option<String>,
    /// The model that served the request (from the provider snapshot).
    pub model: String,
    /// The endpoint/provider name from `endpoints.toml` that served the
    /// request. `None` for rows recorded before the endpoint dimension
    /// existed and for unnamed test mocks (empty `provider_name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Input tokens (includes cached + reasoning-prompt tokens).
    pub prompt_tokens: u32,
    /// Output tokens (includes reasoning tokens).
    pub completion_tokens: u32,
    /// Reasoning tokens (a subset of `completion_tokens`).
    pub reasoning_tokens: u32,
    /// Prompt tokens served from the provider's cache (a subset of
    /// `prompt_tokens` — already included, reported for pricing). `None`
    /// when the provider never reported usage for this request (an error
    /// row) — distinct from `Some(0)`, a real reported cache miss.
    pub cached_tokens: Option<u32>,
    /// Time-to-first-token (ms). `None` when timing wasn't captured.
    pub ttft_ms: Option<u32>,
    /// Generation time (ms): first chunk → usage event. `None` when timing
    /// wasn't captured.
    pub generation_ms: Option<u32>,
    /// Unix timestamp (seconds) of the request.
    pub created_at: i64,
    /// Outcome tag: `None` for a normal successful request, `Some("error")`
    /// when the request died before a usage report (the prompt token count
    /// is our estimate, `cached_tokens` is `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Purpose tag: `None` for main-loop requests, `Some("summarize")` for
    /// compaction's own call (its mega-prompt is invisible to the main
    /// loop's Usage arm otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

/// One token-savings ledger row (one row in `savings_events`) — a single
/// context-optimization event (backlog e4a50d22 / 652ae094): what was
/// about to enter the context, what actually entered, and the difference.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavingsEvent {
    /// Unique row id (a UUID string).
    pub id: String,
    /// The memory session this event belongs to, when known.
    pub session_id: Option<String>,
    /// The lever that produced the event: `truncation`, `compaction`
    /// (the existing levers, instrumented by backlog 652ae094) or the
    /// optimizer kinds `outline`, `outline_followup`, `compression`,
    /// `archive`, `archive_expand`, `recall_delta`, `old_result_trim`,
    /// `compaction_checkpoint`. Older rows may carry the retired
    /// `delta_read` and `skeleton`, which the reports skip.
    pub kind: String,
    /// Free-form detail — the file path, the command line, or the archive
    /// id, depending on the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Token count of the original form (what would have entered the
    /// context). Non-negative.
    pub tokens_before: i64,
    /// Token count of the served form (what actually entered the context).
    /// Non-negative.
    pub tokens_after: i64,
    /// `tokens_before − tokens_after`. Negative for re-expansions (an
    /// `archive_expand` re-adds archived content, subtracting from
    /// savings).
    pub tokens_saved: i64,
    /// Whether the counts come from a metered source (provider-reported
    /// usage) or an estimate (chars-per-token heuristics). Kept as a flag
    /// so the dashboard can present metered vs estimated savings apart.
    pub measured: bool,
    /// Unix timestamp (seconds) of the event.
    pub created_at: i64,
}

/// One per-decision spend ledger row (one row in `spend_events`) — the
/// budget layer's bill (backlog a25a5323): which plan, step, lane and model
/// a request ran on, what it cost, and WHY that model ran, so the per-plan
/// cost report cites real numbers from real decisions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpendEvent {
    /// Unique row id (a UUID string).
    pub id: String,
    /// The memory session this row belongs to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The turn the request belonged to, when known (the route decision's
    /// turn id, or one minted for the turn). `None` for rows recorded
    /// outside a turn, e.g. a harness-verify evidence row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// The agent that spent the tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// The plan this spend belongs to. Never `None` — only plan-scoped
    /// requests are ledgered.
    pub plan_id: String,
    /// The plan step in progress when the request ran (the plan file's
    /// 0-indexed `Step` indexing), when a step was active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    /// The lane the request ran on (`cheap` / `medium` / `high` / `escalate`),
    /// when a lane decision applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// The model that served the request (the effective model id).
    pub model: String,
    /// Why this model ran: `route` (a lane/turn routing decision), `retry`
    /// (a failed-cycle retry), `escalate` (an escalation arm), `default`
    /// (no lane decision — the plan token cap still counts it), or `verify`
    /// (a deterministic-check evidence row from the harness-verify layer).
    pub reason: String,
    /// Prompt tokens billed.
    pub tokens_in: i64,
    /// Completion tokens billed.
    pub tokens_out: i64,
    /// Cached prompt tokens (a subset of `tokens_in`), when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<i64>,
    /// Free-form detail — the evidence-note head for `verify` rows, the
    /// retry class for `retry` rows, etc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Unix timestamp (seconds) of the row.
    pub created_at: i64,
}

/// Aggregated token savings across the whole project (all sessions) — the read
/// path behind the Dashboard view (backlog 652ae094). It aggregates the
/// `savings_events` ledger that the optimizer levers write (backlog
/// e4a50d22); it never writes to it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavingsStats {
    /// Sum of `tokens_saved` across every event.
    pub saved_tokens_total: i64,
    /// Total number of ledger events.
    pub event_count: u64,
    /// Per-kind breakdown, largest saving first.
    pub per_kind: Vec<SavingsKindBreakdown>,
    /// Per-day savings, oldest day first (for the time-series bars).
    pub per_day: Vec<SavingsDayBreakdown>,
    /// The most recent events, newest first (bounded, for the event list).
    pub recent: Vec<SavingsEvent>,
    /// Prompt-cache efficiency from `request_stats`, so the dashboard can show
    /// what caching saved beside what the levers saved.
    pub cache: CacheEfficiency,
}

/// One lever kind's savings — a row in the Dashboard's per-kind table.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavingsKindBreakdown {
    /// The lever kind (`truncation`, `compaction`, `outline`, …).
    pub kind: String,
    /// Number of events of this kind.
    pub event_count: u64,
    /// Sum of `tokens_saved` for this kind. Signed, because an
    /// `archive_expand` event re-adds archived content and subtracts.
    pub saved_tokens: i64,
}

/// One day's savings — a bar in the Dashboard's time series.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavingsDayBreakdown {
    /// The UTC day the events fell on, as epoch DAYS (`created_at / 86_400`).
    /// Days rather than an instant because this is a day bucket; the frontend
    /// formats it for display.
    pub day: i64,
    /// Number of events on that day.
    pub event_count: u64,
    /// Sum of `tokens_saved` on that day. Signed (see
    /// [`SavingsKindBreakdown::saved_tokens`]).
    pub saved_tokens: i64,
}

/// Prompt-cache efficiency across the project's recorded requests, so the
/// Dashboard can pair caching's effect with the levers'.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CacheEfficiency {
    /// Total prompt tokens across all recorded requests.
    pub prompt_tokens: u64,
    /// Of those, the tokens served from the provider's prompt cache.
    pub cached_tokens: u64,
    /// Requests that reported a cache figure at all (`cached_tokens IS NOT
    /// NULL`). This gates whether a hit rate is shown at all, and it is the
    /// numerator of the "requests reporting cache" ratio. The displayed rate
    /// itself is `cached_tokens / prompt_tokens` over EVERY recorded request —
    /// including error/cancelled rows that never reported usage.
    pub cached_not_null_requests: u64,
    /// Total recorded requests.
    pub request_count: u64,
}

/// One lever kind's savings at a given re-send count — the input the Cost tab
/// needs to value the ledger without a correlated subquery per row.
///
/// A saved token is only worth something if it would have been re-sent, so the
/// ledger rows of one kind are grouped by how many requests followed them
/// (capped at [`crate::memory::SAVED_TOKEN_LIFETIME_REQUESTS`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavingsValuationRow {
    /// The memory session the rows belong to, when known. `None` rows fall back
    /// to the project's realized rates.
    pub session_id: Option<String>,
    /// The ledger kind (`archive`, `compression`, `archive_expand`, …).
    pub kind: String,
    /// How many requests followed the events, capped at the saved-token
    /// lifetime; a re-send count of `later - 1`.
    pub later_requests: u32,
    /// Number of ledger rows in this group.
    pub events: u64,
    /// Summed saving of the group, already clamped to the result baseline
    /// (`archive` / `compression`) and signed (`archive_expand` /
    /// `outline_followup` subtract).
    pub saved_tokens: i64,
}

/// One (session, model) pair's prompt volume — the denominator the Cost tab
/// needs to price that session's saved tokens at the rates it actually paid.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionModelUsage {
    /// The memory session, when known (`NULL` for pre-session rows).
    pub session_id: Option<String>,
    /// The model that served the session's requests.
    pub model: String,
    /// Prompt tokens billed across the pair's requests.
    pub prompt_tokens: u64,
    /// Of those, the tokens served from the provider's prompt cache.
    pub cached_tokens: u64,
    /// Completion tokens billed across the pair's requests.
    pub completion_tokens: u64,
    /// Number of requests in the pair.
    pub requests: u64,
}

/// The two reads the Cost tab needs to value the savings ledger: per-(kind,
/// re-send count) savings groups plus per-(session, model) prompt volume.
///
/// Both are read in one pass so the tab never issues a correlated subquery per
/// ledger row — it refreshes every 30 seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavingsValuation {
    /// The ledger's savings, grouped by (session, kind, later requests).
    pub rows: Vec<SavingsValuationRow>,
    /// Per-(session, model) prompt volume, so per-session rates are possible.
    pub sessions: Vec<SessionModelUsage>,
}

/// One archived tool result (one row in `tool_result_archive`) — the full
/// original of a tool result too large to keep in context (backlog
/// e4a50d22 lever 3), retrievable by id through the `expand_result` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchivedToolResult {
    /// Unique row id (a UUID string) — the handle the context preview names.
    pub id: String,
    /// The memory session this result belongs to, when known.
    pub session_id: Option<String>,
    /// The tool that produced the result (`shell`, `read_files`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Free-form detail — the command line or file path, when the tool call had
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The full original output.
    pub content: String,
    /// `content`'s character count (denormalized so a listing need not load
    /// the body).
    pub char_count: i64,
    /// Unix timestamp (seconds) of the archive write.
    pub created_at: i64,
}

/// One keyword-search hit over the tool-result archive (backlog e4a50d22
/// lever 3): the row id, its provenance, and a surrounding snippet — never
/// the full content (that costs another `expand_result` by id).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveSearchHit {
    /// The row id to pass back to `expand_result`.
    pub id: String,
    /// The tool that produced the archived result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The archived result's detail (command line / file path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// A short excerpt around the match.
    pub snippet: String,
}

/// Aggregated token usage + timing for a single session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionStats {
    /// The session's id (matches `sessions.id`).
    pub session_id: String,
    /// Sum of prompt tokens across the session's requests.
    pub prompt_tokens: u64,
    /// Sum of completion tokens across the session's requests.
    pub completion_tokens: u64,
    /// Sum of reasoning tokens (subset of `completion_tokens`).
    pub reasoning_tokens: u64,
    /// Sum of cached prompt tokens (subset of `prompt_tokens`).
    pub cached_tokens: u64,
    /// Total TTFT across requests that reported it (for averages).
    pub ttft_ms_total: u64,
    /// Total generation time across requests that reported it.
    pub generation_ms_total: u64,
    /// Number of requests that reported TTFT (for averages).
    pub timed_requests: u64,
    /// Total number of requests in the session.
    pub request_count: u64,
    /// Per-model × endpoint breakdown: one row per (model, endpoint) — the
    /// same model on different endpoints is separate rows.
    pub per_model: Vec<ModelBreakdown>,
    /// Unix timestamp (seconds) the session started.
    pub created_at: i64,
    /// Unix timestamp (seconds) the session ended, when it has.
    pub ended_at: Option<i64>,
}

/// Token usage for a single model within a session or project.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelBreakdown {
    /// The model name.
    pub model: String,
    /// The endpoint that served these requests; `None` groups pre-endpoint
    /// rows (and unnamed test mocks) — same model on different endpoints
    /// renders as separate rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Sum of prompt tokens for this model.
    pub prompt_tokens: u64,
    /// Sum of completion tokens for this model.
    pub completion_tokens: u64,
    /// Sum of reasoning tokens (subset of `completion_tokens`).
    pub reasoning_tokens: u64,
    /// Sum of cached prompt tokens (subset of `prompt_tokens`).
    pub cached_tokens: u64,
    /// Total TTFT across this model's timed requests.
    pub ttft_ms_total: u64,
    /// Total generation time across this model's timed requests.
    pub generation_ms_total: u64,
    /// Number of requests that reported TTFT/generation timing.
    pub timed_requests: u64,
    /// Total number of requests for this model.
    pub request_count: u64,
}

/// Aggregated token usage + timing across the whole project (all sessions).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectStats {
    /// Sum of prompt tokens across all sessions.
    pub prompt_tokens: u64,
    /// Sum of completion tokens across all sessions.
    pub completion_tokens: u64,
    /// Sum of reasoning tokens (subset of `completion_tokens`).
    pub reasoning_tokens: u64,
    /// Sum of cached prompt tokens (subset of `prompt_tokens`).
    pub cached_tokens: u64,
    /// Total TTFT across all timed requests.
    pub ttft_ms_total: u64,
    /// Total generation time across all timed requests.
    pub generation_ms_total: u64,
    /// Number of requests that reported TTFT/generation timing.
    pub timed_requests: u64,
    /// Total number of requests across all sessions.
    pub request_count: u64,
    /// Number of sessions in the project.
    pub session_count: u64,
    /// Per-model × endpoint breakdown across the whole project.
    pub per_model: Vec<ModelBreakdown>,
    /// Tokens per day (epoch-day → totals). For the time-series view.
    pub per_day: Vec<DayBreakdown>,
}

/// One day's worth of token usage (for the project time series).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DayBreakdown {
    /// Unix timestamp of the start of the day (UTC midnight, in seconds).
    pub day: i64,
    /// Sum of prompt tokens on that day.
    pub prompt_tokens: u64,
    /// Sum of completion tokens on that day.
    pub completion_tokens: u64,
    /// Sum of reasoning tokens (subset of `completion_tokens`).
    pub reasoning_tokens: u64,
    /// Sum of cached prompt tokens (subset of `prompt_tokens`).
    pub cached_tokens: u64,
    /// Number of requests on that day.
    pub request_count: u64,
}

/// A session summary row (for listing sessions in the Stats tab).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    /// The session's id (matches `sessions.id`).
    pub session_id: String,
    /// Unix timestamp (seconds) the session started.
    pub created_at: i64,
    /// Unix timestamp (seconds) the session ended, when it has.
    pub ended_at: Option<i64>,
    /// Number of requests in the session.
    pub request_count: u64,
    /// Sum of prompt tokens in the session.
    pub prompt_tokens: u64,
    /// Sum of completion tokens in the session.
    pub completion_tokens: u64,
    /// Sum of reasoning tokens (subset of `completion_tokens`).
    pub reasoning_tokens: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_roundtrip() {
        for tier in [
            MemoryTier::Working,
            MemoryTier::Episodic,
            MemoryTier::Semantic,
            MemoryTier::Procedural,
        ] {
            let s = tier.as_str();
            assert_eq!(MemoryTier::from_str_opt(s), Some(tier));
        }
        // The persisted strings are database values: a rename would orphan
        // existing rows, so they are written out literally.
        for (tier, persisted) in [
            (MemoryTier::Working, "working"),
            (MemoryTier::Episodic, "episodic"),
            (MemoryTier::Semantic, "semantic"),
            (MemoryTier::Procedural, "procedural"),
        ] {
            assert_eq!(tier.as_str(), persisted);
            assert_eq!(MemoryTier::from_str_opt(persisted), Some(tier));
        }
        assert_eq!(MemoryTier::from_str_opt("bogus"), None);
    }

    #[test]
    fn memories_get_distinct_ids() {
        let a = Memory::new(MemoryTier::Working, "title", "content", 1000);
        let b = Memory::new(MemoryTier::Working, "title", "content", 1000);
        assert!(!a.id.is_empty());
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn memory_data_serde() {
        let d = MemoryData::Semantic(SemanticData {
            fact: "uses jose for JWT".into(),
            confidence: 0.8,
            how_known: None,
        });
        let json = serde_json::to_string(&d).unwrap();
        let back: MemoryData = serde_json::from_str(&json).unwrap();
        match back {
            MemoryData::Semantic(s) => {
                assert_eq!(s.fact, "uses jose for JWT");
                assert!((s.confidence - 0.8).abs() < 1e-9);
            }
            _ => panic!("expected semantic"),
        }
    }

    #[test]
    fn record_enums_roundtrip() {
        for class in [MemoryClass::Authored, MemoryClass::Derived] {
            assert_eq!(MemoryClass::from_str_opt(class.as_str()), Some(class));
        }
        // Persisted strings are database values, so they are literals here.
        assert_eq!(MemoryClass::Authored.as_str(), "authored");
        assert_eq!(MemoryClass::Derived.as_str(), "derived");
        for (rt, persisted) in [
            (MemoryRecordType::Spec, "spec"),
            (MemoryRecordType::Decision, "decision"),
            (MemoryRecordType::Bug, "bug"),
            (MemoryRecordType::Plan, "plan"),
            (MemoryRecordType::How, "how"),
            (MemoryRecordType::Review, "review"),
            (MemoryRecordType::None, "none"),
        ] {
            assert_eq!(rt.as_str(), persisted);
            assert_eq!(MemoryRecordType::from_str_opt(persisted), Some(rt));
        }
        assert_eq!(MemoryClass::from_str_opt("bogus"), None);
        for rt in [
            MemoryRecordType::Spec,
            MemoryRecordType::Decision,
            MemoryRecordType::Bug,
            MemoryRecordType::Plan,
            MemoryRecordType::How,
            MemoryRecordType::Review,
            MemoryRecordType::None,
        ] {
            assert_eq!(MemoryRecordType::from_str_opt(rt.as_str()), Some(rt));
        }
        assert_eq!(MemoryRecordType::from_str_opt("bogus"), None);
    }

    #[test]
    fn record_type_from_title() {
        assert_eq!(
            MemoryRecordType::from_title("SPEC: browser tab"),
            MemoryRecordType::Spec
        );
        assert_eq!(
            MemoryRecordType::from_title("DECISION: use sqlite"),
            MemoryRecordType::Decision
        );
        assert_eq!(
            MemoryRecordType::from_title("BUG: crash on open"),
            MemoryRecordType::Bug
        );
        assert_eq!(
            MemoryRecordType::from_title("PLAN: 1c9ba6c8"),
            MemoryRecordType::Plan
        );
        assert_eq!(
            MemoryRecordType::from_title("HOW: run tests"),
            MemoryRecordType::How
        );
        assert_eq!(
            MemoryRecordType::from_title("REVIEW: phase-1 report"),
            MemoryRecordType::Review
        );
        // No prefix / lowercase / mid-string prefix → None.
        assert_eq!(
            MemoryRecordType::from_title("a plain title"),
            MemoryRecordType::None
        );
        assert_eq!(
            MemoryRecordType::from_title("bug: lowercase prefix"),
            MemoryRecordType::None
        );
        assert_eq!(
            MemoryRecordType::from_title("note SPEC: mid-string"),
            MemoryRecordType::None
        );
    }

    #[test]
    fn record_type_content_budgets() {
        assert_eq!(MemoryRecordType::Plan.content_budget(), Some(400));
        assert_eq!(MemoryRecordType::Bug.content_budget(), Some(600));
        assert_eq!(MemoryRecordType::Spec.content_budget(), Some(500));
        assert_eq!(MemoryRecordType::Decision.content_budget(), Some(300));
        assert_eq!(MemoryRecordType::Review.content_budget(), Some(500));
        assert_eq!(MemoryRecordType::How.content_budget(), None);
        assert_eq!(MemoryRecordType::None.content_budget(), None);
    }

    #[test]
    fn memory_search_config_defaults_are_20_days_and_cap_10() {
        // The compiled-in [memory] defaults (raised 2026-11-11): a 20-day
        // recency half-life and a derived per-class cap of 10.
        let cfg = MemorySearchConfig::default();
        assert_eq!(cfg.decay_half_life_days, 20.0);
        assert_eq!(cfg.derived_per_class_cap, 10);
    }

    #[test]
    fn clamped_non_finite_half_life_falls_back_to_the_default() {
        // TOML allows nan/inf; clamped() must fall back to the SAME constant
        // default() uses so the two values cannot drift apart.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let clamped = MemorySearchConfig {
                decay_half_life_days: bad,
                ..MemorySearchConfig::default()
            }
            .clamped();
            assert_eq!(
                clamped.decay_half_life_days, DEFAULT_DECAY_HALF_LIFE_DAYS,
                "a non-finite half-life ({bad}) falls back to the default"
            );
        }
    }
}
