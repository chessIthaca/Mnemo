// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Settings-patch DTO types + validation + config assembly (review M1b).
//!
//! These types are the wire format for a settings-save patch —
//! plain serde structs with no Tauri dependencies. They live in the brain
//! (not the host app) so the validation + config-assembly logic is
//! unit-testable without Tauri state, and any host runtime can reuse the
//! same validation for its own settings-save path.
//!
//! Mnemo2's settings modules (src-tauri/src/mnemo2/**) construct these from
//! the frontend payload, call [`validate_and_apply_settings_patch`], then
//! persist + reload + re-sync the live provider — the Tauri-specific parts
//! that belong in the adapter.

use serde::{Deserialize, Serialize};

use crate::config::{Config, ModelRef};

// ── DTO types (wire format for save_settings) ─────────────────────────────

/// Optional vision model payload. Mirrors [`EmbeddingModelDto`] but is a
/// distinct type so the two config surfaces cannot be confused.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisionModelDto {
    /// Endpoint name hosting the vision model.
    pub endpoint: String,
    /// Model id.
    pub model: String,
}

/// Optional embedding model payload. Mirrors [`VisionModelDto`] but is a
/// distinct type so the two config surfaces cannot be confused.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingModelDto {
    /// Endpoint name hosting the embedding model.
    pub endpoint: String,
    /// Model id (e.g. `nomic-embed-text`, `text-embedding-3-small`).
    pub model: String,
}

/// A per-context model override payload (one entry of the `[models]` section).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRefDto {
    /// Endpoint name (matches an entry in `endpoints.toml`).
    pub endpoint: String,
    /// Model id at that endpoint.
    pub model: String,
    /// Optional per-context reasoning-effort override; absent/`None` keeps
    /// the model's own effort default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

/// The `[models]` section patch. When present, fully replaces the `[models]`
/// section. Each field is optional so the frontend can send only the overrides
/// it manages; `None` fields keep the existing value. To *clear* an override,
/// send `null` for that field.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelsConfigDto {
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub planning: Option<Option<ModelRefDto>>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub executing: Option<Option<ModelRefDto>>,
    /// Model + reasoning effort for the active plan's bug-fixing lifecycle
    /// (overrides `executing` while the active plan's kind is `bug_fixing`
    /// and the workflow is Executing/Reviewing).
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub bug_fixing: Option<Option<ModelRefDto>>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub reviewing: Option<Option<ModelRefDto>>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub complete: Option<Option<ModelRefDto>>,
    /// Model for a headless / policy-less agent loop (`[models.free]`, the
    /// `["free"]` routing key — a set slot resolves it, an unset slot rides
    /// the default; pinned by model_resolver's
    /// `free_slot_resolves_configured_or_falls_back_to_default`). Same
    /// double-Option semantics as the other slots.
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub free: Option<Option<ModelRefDto>>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub subagent: Option<Option<ModelRefDto>>,
    /// Model for compaction summaries (auto-compaction + the run-all
    /// between-items compact). Unset = the turn's model.
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub summarize: Option<Option<ModelRefDto>>,
    /// When present, fully replaces the per-skill override map (send `{}` to
    /// clear all skill overrides).
    #[serde(default)]
    pub skill: Option<std::collections::HashMap<String, ModelRefDto>>,
}

/// The `[general.routing]` section patch. Model lanes have moved to the
/// shared tier ladder; only the routing gates and enforce flag remain.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RoutingConfigDto {
    /// The calibrated-probability gate (`0.0..=1.0`; validated) for the
    /// step-lane ladder.
    #[serde(default)]
    pub threshold: Option<f64>,
    /// The first-prompt gate (`0.0..=1.0`; validated). Outer `None` keeps the
    /// stored value; an explicit `null` clears it back to the kernel default.
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub first_prompt_min_confidence: Option<Option<f64>>,
    /// Whether a confident decision actually switches the turn's model.
    #[serde(default)]
    pub enforce: Option<bool>,
}

/// The `[general.budget]` section patch (the deterministic budget layer,
/// backlog a25a5323): spend caps the model can never override. Present fields
/// replace the stored values, absent fields keep them, an absent section keeps
/// the whole section (the plain-Option convention the bool/usize scalars use).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BudgetConfigDto {
    /// Whether the caps are enforced.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Total tokens one plan may spend (`0` = off).
    #[serde(default)]
    pub max_tokens_per_plan: Option<u64>,
    /// Escalations allowed per plan (default 1).
    #[serde(default)]
    pub max_escalations_per_plan: Option<u32>,
    /// Failed-cycle retries allowed per plan step (default 3).
    #[serde(default)]
    pub max_retries_per_lane: Option<u32>,
}

/// The `[general.machine]` section patch (plan d3336a8a step 3): the limits
/// every Mnemo2 instance on this computer shares. Present fields replace the
/// stored values, absent fields keep them, an absent section keeps the whole
/// section (the plain-Option convention the other section patches use).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MachineConfigDto {
    /// Heavy commands (builds/tests/lints) allowed to run at once across every
    /// instance on this machine.
    #[serde(default)]
    pub heavy_commands: Option<usize>,
}

/// Deserialize an `Option<Option<T>>` so that a field **absent** from the JSON
/// yields `None` (outer — "keep the existing value"), while an explicit `null`
/// yields `Some(None)` (inner — "clear the override"). A present object yields
/// `Some(Some(T))` ("set/replace"). This is the standard serde workaround for
/// distinguishing absent vs null on a doubly-wrapped optional (the
/// `serde_with::DoubleOption` pattern, inlined to avoid a dependency).
pub fn deserialize_optional_nullable<'de, T, D>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    struct OptionalNullableVisitor<T>(std::marker::PhantomData<T>);

    impl<'de, T> serde::de::Visitor<'de> for OptionalNullableVisitor<T>
    where
        T: Deserialize<'de>,
    {
        type Value = Option<Option<T>>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("null or a model override object")
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(Some(None))
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(Some(None))
        }

        fn visit_some<D2: serde::Deserializer<'de>>(
            self,
            deserializer: D2,
        ) -> Result<Self::Value, D2::Error> {
            T::deserialize(deserializer).map(|v| Some(Some(v)))
        }
    }

    deserializer.deserialize_option(OptionalNullableVisitor(std::marker::PhantomData))
}

/// Pricing row for [`save_settings`](crate).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingDto {
    /// Model id.
    pub model: String,
    /// $ per 1M input tokens.
    pub input_per_1m: f64,
    /// $ per 1M output tokens.
    pub output_per_1m: f64,
    /// $ per 1M cached prompt tokens.
    pub cached_per_1m: f64,
}

/// The `[memory]` section patch — every field optional (an omitted field keeps
/// the existing value).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemorySearchDto {
    /// Recency half-life (days) for the strength decay in recall ranking.
    #[serde(default)]
    pub decay_half_life_days: Option<f64>,
    /// Default per-query result cap (an explicit filter limit always wins).
    #[serde(default)]
    pub per_query_cap: Option<usize>,
    /// Max derived records of one record type per recall result.
    #[serde(default)]
    pub derived_per_class_cap: Option<usize>,
    /// Digest auto-truncation lengths (chars) for derived/captured digests.
    #[serde(default)]
    pub plan_budget: Option<usize>,
    /// See `plan_budget`.
    #[serde(default)]
    pub bug_budget: Option<usize>,
    /// See `plan_budget`.
    #[serde(default)]
    pub spec_budget: Option<usize>,
    /// See `plan_budget`.
    #[serde(default)]
    pub decision_budget: Option<usize>,
    /// See `plan_budget`.
    #[serde(default)]
    pub review_budget: Option<usize>,
}

/// Patch payload for non-endpoint Settings sections.
///
/// All fields are optional — only present fields are applied. Endpoints and
/// API keys continue to use `save_endpoints`. After a successful write the
/// in-memory config is reloaded and, if `safety` changed, the runtime
/// `safety_mode` lock is updated to match.
///
/// Vision model: set `clear_vision_model: true` to remove it, or pass
/// `vision_model: { endpoint, model }` to set/replace. If both are sent,
/// clear wins.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SettingsSaveDto {
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    /// When true, clear `default_provider` / `default_model`.
    #[serde(default)]
    pub clear_default_provider: bool,
    #[serde(default)]
    pub clear_default_model: bool,
    #[serde(default)]
    pub safety: Option<String>,
    #[serde(default)]
    pub vision_model: Option<VisionModelDto>,
    #[serde(default)]
    pub clear_vision_model: bool,
    /// Optional embedding model for memory recall.
    #[serde(default)]
    pub embedding_model: Option<EmbeddingModelDto>,
    #[serde(default)]
    pub clear_embedding_model: bool,
    /// Bundled in-process embedding model id (e.g. `"all-MiniLM-L6-v2"`).
    #[serde(default)]
    pub bundled_embedding_model: Option<String>,
    #[serde(default)]
    pub clear_bundled_embedding_model: bool,
    /// Laya classifier (opt-in): enable/disable it. Absent = keep the
    /// current value (see `GeneralSection::laya`).
    #[serde(default)]
    pub laya_enabled: Option<bool>,
    /// Laya auto-typing of memory records (opt-in; enable only against a
    /// fine-tuned checkpoint — base checkpoints mis-classify). Absent =
    /// keep the current value.
    #[serde(default)]
    pub laya_auto_type_memories: Option<bool>,
    /// Laya tool-choice steering (opt-in; enable only against a fine-tuned
    /// checkpoint). Absent = keep the current value.
    #[serde(default)]
    pub laya_steer_tool_choice: Option<bool>,
    /// Laya failure triage (opt-in; enable only against a fine-tuned
    /// checkpoint). Absent = keep the current value.
    #[serde(default)]
    pub laya_failure_triage: Option<bool>,
    /// The kNN overlay for failure triage (opt-in; local — rides the
    /// memory embedder, needs no `laya-serve`, consulted only while
    /// `failure_triage` itself is on). Absent = keep the current value.
    #[serde(default)]
    pub laya_failure_triage_knn: Option<bool>,
    /// Laya pre-prompt MODEL ROUTING (opt-in; enable only against a
    /// fine-tuned checkpoint, and expect shadow mode first). Absent = keep
    /// the current value.
    #[serde(default)]
    pub laya_routing: Option<bool>,
    /// Laya compound reflex (opt-in; enable only against a fine-tuned
    /// checkpoint). Absent = keep the current value.
    #[serde(default)]
    pub laya_reflex: Option<bool>,
    /// The hosted Jev-compatible classifier's base URL (`[general.laya]
    /// hosted_url`). Absent = keep; `Some("")` (blank) clears it — back to the
    /// managed sidecar; anything else must be an `http://` or `https://` URL.
    /// The bearer key never rides this patch (it lives in `keys.toml`).
    #[serde(default)]
    pub laya_hosted_url: Option<String>,
    /// Token-optimizer levers (`[general.optimizer]`, backlog e4a50d22 — all
    /// ON by default since 2027-01-25; uncheck to opt out). Absent = keep the
    /// current value, so a dialog that never touched a lever leaves the section
    /// exactly as it was.
    ///
    /// **Lever 1 — outline reads**: a whole read of a source file over 500
    /// lines serves its signature outline. On by default.
    #[serde(default)]
    pub optimizer_delta_reads: Option<bool>,
    /// **Lever 2 — semantic command-output compression**: large shell output
    /// from known command families collapses to distinct error/warning lines
    /// + counts. On by default.
    #[serde(default)]
    pub optimizer_compress_output: Option<bool>,
    /// **Lever 3 — archive/expand progressive disclosure**: tool results over
    /// `optimizer_archive_min_chars` are archived in full and the context
    /// carries a preview the model can expand. On by default.
    #[serde(default)]
    pub optimizer_archive: Option<bool>,
    /// **Lever 4 — compaction survival**: a pre-compaction checkpoint + a
    /// must-preserve decisions block + a post-compaction digest. On by
    /// default.
    #[serde(default)]
    pub optimizer_compaction_survival: Option<bool>,
    /// **Quality score**: the S-F context-quality grade in the ctx popup.
    /// On by default.
    #[serde(default)]
    pub optimizer_quality_score: Option<bool>,
    /// **Lean-output nudge**: a cache-safe note pushing concise visible output
    /// once context fill passes `optimizer_lean_output_fill_pct`. On by
    /// default.
    #[serde(default)]
    pub optimizer_lean_output_nudge: Option<bool>,
    /// **Recall delta**: a repeat auto-recall of an unchanged memory renders a
    /// compact reference instead of re-sending its content snippet. On by
    /// default.
    #[serde(default)]
    pub optimizer_recall_delta: Option<bool>,
    /// **Idle compaction**: an idle conversation whose prompt cache has gone
    /// cold is summarized by the compaction model. On by default.
    #[serde(default)]
    pub optimizer_idle_compaction: Option<bool>,
    /// Minimum tool-result length (chars) before lever 3 archives it.
    /// Default 20000.
    #[serde(default)]
    pub optimizer_archive_min_chars: Option<usize>,
    /// Minimum filtered shell-output length (chars) before lever 2 attempts
    /// compression. Default 2000.
    #[serde(default)]
    pub optimizer_compress_min_chars: Option<usize>,
    /// Context fill percentage that triggers the lean-output nudge.
    /// Default 25.
    #[serde(default)]
    pub optimizer_lean_output_fill_pct: Option<u8>,
    /// Requests between nudges (a cooldown, so a long session is not nagged).
    /// Default 10.
    #[serde(default)]
    pub optimizer_nudge_cooldown_requests: Option<u32>,
    /// Extra command patterns (regexes) eligible for lever 2 compression.
    /// Absent = keep; `[]` clears the list. Entries are trimmed and blanks
    /// dropped on apply.
    #[serde(default)]
    pub optimizer_compress_extra_commands: Option<Vec<String>>,
    #[serde(default)]
    pub summarize_at_fill_rate: Option<f64>,
    // G9 (§5.9.9 :733-738, job 4 D3): the `[ui]` fields (theme, the
    // show_*/chat_*/sound_* toggles, steering_notes) are ABSENT from
    // the engine patch — compile-time absent (row 33: "SettingsPatch
    // cannot set [ui] fields"). The app owns the `[ui]` table: the
    // GUI's wire splits at the app boundary — Mnemo2's appearance
    // module (src-tauri/src/mnemo2/appearance_settings.rs) applies the
    // UI half app-side. On disk nothing moves — same file, same tables.
    #[serde(default)]
    pub models: Option<ModelsConfigDto>,
    /// Pre-prompt model routing (`[general.routing]`, backlog 091e694d).
    /// Absent = keep the stored section; see [`RoutingConfigDto`].
    #[serde(default)]
    pub routing: Option<RoutingConfigDto>,
    /// The deterministic budget layer (`[general.budget]`, backlog
    /// a25a5323). Absent = keep the stored section; see [`BudgetConfigDto`].
    #[serde(default)]
    pub budget: Option<BudgetConfigDto>,
    /// The machine-wide limits (`[general.machine]`, plan d3336a8a). Absent =
    /// keep the stored section; see [`MachineConfigDto`].
    #[serde(default)]
    pub machine: Option<MachineConfigDto>,
    #[serde(default)]
    pub pricing: Option<Vec<PricingDto>>,
    #[serde(default)]
    pub skip_dirs: Option<Vec<String>>,
    #[serde(default)]
    pub core_operations: Option<Vec<String>>,
    #[serde(default)]
    pub trace_memory_budget_mb: Option<usize>,
    #[serde(default)]
    pub trace_request_body_cap_kb: Option<usize>,
    #[serde(default)]
    pub memory: Option<MemorySearchDto>,
}

// ── Validation + config assembly ──────────────────────────────────────────

/// Validate a settings patch against the current config and apply it,
/// returning the new [`Config`]. This is pure domain logic — no I/O, no Tauri
/// state. The caller persists + reloads + re-syncs the live provider.
///
/// Validation rejects out-of-range values with clear errors (rather than
/// silently clamping a typo), and cross-references vision/embedding/default
/// provider / `[models]` overrides against the current endpoints. On any
/// error the original config is unchanged (no partial application).
pub fn validate_and_apply_settings_patch(
    current: &Config,
    patch: &SettingsSaveDto,
) -> Result<Config, String> {
    // ── 1. Validate scalar fields ─────────────────────────────────────────
    if let Some(rate) = patch.summarize_at_fill_rate {
        if !(0.05..=0.95).contains(&rate) {
            return Err(format!(
                "summarize_at_fill_rate must be between 0.05 and 0.95 (got {rate})"
            ));
        }
    }
    if let Some(mb) = patch.trace_memory_budget_mb {
        if !(1..=512).contains(&mb) {
            return Err(format!(
                "trace_memory_budget_mb must be between 1 and 512 (got {mb})"
            ));
        }
    }
    if let Some(kb) = patch.trace_request_body_cap_kb {
        if !(16..=8192).contains(&kb) {
            return Err(format!(
                "trace_request_body_cap_kb must be between 16 and 8192 (got {kb})"
            ));
        }
    }
    if let Some(machine) = &patch.machine {
        if let Some(slots) = machine.heavy_commands {
            if !(super::MIN_HEAVY_COMMANDS..=super::MAX_HEAVY_COMMANDS).contains(&slots) {
                return Err(format!(
                    "machine.heavy_commands must be between {} and {} (got {slots})",
                    super::MIN_HEAVY_COMMANDS,
                    super::MAX_HEAVY_COMMANDS
                ));
            }
        }
    }
    if let Some(memory) = &patch.memory {
        if let Some(d) = memory.decay_half_life_days {
            if !(d.is_finite() && (0.1..=365.0).contains(&d)) {
                return Err(format!(
                    "memory.decay_half_life_days must be between 0.1 and 365 (got {d})"
                ));
            }
        }
        if let Some(c) = memory.per_query_cap {
            if !(1..=500).contains(&c) {
                return Err(format!(
                    "memory.per_query_cap must be between 1 and 500 (got {c})"
                ));
            }
        }
        if let Some(c) = memory.derived_per_class_cap {
            if !(1..=100).contains(&c) {
                return Err(format!(
                    "memory.derived_per_class_cap must be between 1 and 100 (got {c})"
                ));
            }
        }
        for (name, budget) in [
            ("plan_budget", memory.plan_budget),
            ("bug_budget", memory.bug_budget),
            ("spec_budget", memory.spec_budget),
            ("decision_budget", memory.decision_budget),
            ("review_budget", memory.review_budget),
        ] {
            if let Some(b) = budget {
                if !(50..=5000).contains(&b) {
                    return Err(format!(
                        "memory.{name} must be between 50 and 5000 (got {b})"
                    ));
                }
            }
        }
    }
    let parsed_safety = match &patch.safety {
        Some(s) => Some(super::patch::parse_safety_mode(s)?),
        None => None,
    };
    if let Some(vm) = &patch.vision_model {
        if !patch.clear_vision_model {
            if vm.endpoint.trim().is_empty() {
                return Err("vision_model.endpoint must not be empty".into());
            }
            if vm.model.trim().is_empty() {
                return Err("vision_model.model must not be empty".into());
            }
        }
    }
    if let Some(pricing) = &patch.pricing {
        for p in pricing {
            if p.model.trim().is_empty() {
                return Err("pricing model name must not be empty".into());
            }
            if p.input_per_1m < 0.0 || p.output_per_1m < 0.0 || p.cached_per_1m < 0.0 {
                return Err(format!(
                    "pricing for '{}' must have non-negative rates",
                    p.model
                ));
            }
        }
    }

    // ── 2. Cross-reference validation against current endpoints ───────────
    let has_endpoints = !current.endpoints.is_empty();
    if let Some(dp) = &patch.default_provider {
        if !patch.clear_default_provider
            && has_endpoints
            && !current.endpoints.iter().any(|e| e.name == *dp)
        {
            return Err(format!(
                "default_provider '{dp}' does not match any configured endpoint"
            ));
        }
    }
    if let Some(vm) = &patch.vision_model {
        if !patch.clear_vision_model {
            let ep = vm.endpoint.trim();
            if has_endpoints && !current.endpoints.iter().any(|e| e.name == ep) {
                return Err(format!(
                    "vision_model.endpoint '{ep}' does not match any configured endpoint"
                ));
            }
        }
    }
    if let Some(em) = &patch.embedding_model {
        if !patch.clear_embedding_model {
            if em.endpoint.trim().is_empty() {
                return Err("embedding_model.endpoint must not be empty".into());
            }
            if em.model.trim().is_empty() {
                return Err("embedding_model.model must not be empty".into());
            }
            let ep = em.endpoint.trim();
            if has_endpoints && !current.endpoints.iter().any(|e| e.name == ep) {
                return Err(format!(
                    "embedding_model.endpoint '{ep}' does not match any configured endpoint"
                ));
            }
        }
    }
    if let Some(models) = &patch.models {
        let check = |m: &ModelRefDto| -> Result<(), String> {
            let ep = m.endpoint.trim();
            if ep.is_empty() {
                return Err("models override endpoint must not be empty".into());
            }
            if m.model.trim().is_empty() {
                return Err("models override model must not be empty".into());
            }
            if has_endpoints && !current.endpoints.iter().any(|e| e.name == ep) {
                return Err(format!(
                    "models override endpoint '{ep}' does not match any configured endpoint"
                ));
            }
            Ok(())
        };
        for field in [
            &models.planning,
            &models.executing,
            &models.bug_fixing,
            &models.reviewing,
            &models.complete,
            &models.free,
            &models.subagent,
            &models.summarize,
        ] {
            if let Some(Some(m)) = field {
                check(m)?;
            }
        }
        if let Some(skill_map) = &models.skill {
            for m in skill_map.values() {
                check(m)?;
            }
        }
    }
    if let Some(routing) = &patch.routing {
        if let Some(threshold) = routing.threshold {
            if !(0.0..=1.0).contains(&threshold) {
                return Err(format!(
                    "routing threshold must be between 0.0 and 1.0 (got {threshold})"
                ));
            }
        }
        if let Some(Some(gate)) = routing.first_prompt_min_confidence {
            if !(0.0..=1.0).contains(&gate) {
                return Err(format!(
                    "first-prompt gate must be between 0.0 and 1.0 (got {gate})"
                ));
            }
        }
    }

    // ── 3. Apply patch into a new Config ──────────────────────────────────
    let mut general = current.general.clone();

    if patch.clear_default_provider {
        general.general.default_provider = None;
    } else if let Some(dp) = &patch.default_provider {
        general.general.default_provider = Some(dp.clone());
    }
    if patch.clear_default_model {
        general.general.default_model = None;
    } else if let Some(dm) = &patch.default_model {
        general.general.default_model = Some(dm.clone());
    }
    if let Some(mode) = parsed_safety {
        general.general.safety = mode;
    }
    if patch.clear_vision_model {
        general.general.vision_model = None;
    } else if let Some(vm) = &patch.vision_model {
        general.general.vision_model = Some(super::general::VisionModel {
            endpoint: vm.endpoint.trim().to_string(),
            model: vm.model.trim().to_string(),
        });
    }
    if patch.clear_embedding_model {
        general.general.embedding_model = None;
    } else if let Some(em) = &patch.embedding_model {
        general.general.embedding_model = Some(super::general::EmbeddingModel {
            endpoint: em.endpoint.trim().to_string(),
            model: em.model.trim().to_string(),
        });
    }
    if patch.clear_bundled_embedding_model {
        general.general.bundled_embedding_model =
            Some(crate::config::EMBEDDING_MODEL_SENTINEL_HASH.to_string());
    } else if let Some(bm) = &patch.bundled_embedding_model {
        let trimmed = bm.trim();
        if !trimmed.is_empty() {
            general.general.bundled_embedding_model = Some(trimmed.to_string());
        }
    }
    if let Some(enabled) = patch.laya_enabled {
        general.general.laya.enabled = enabled;
    }
    if let Some(auto_type) = patch.laya_auto_type_memories {
        general.general.laya.auto_type_memories = auto_type;
    }
    if let Some(steer) = patch.laya_steer_tool_choice {
        general.general.laya.steer_tool_choice = steer;
    }
    if let Some(triage) = patch.laya_failure_triage {
        general.general.laya.failure_triage = triage;
    }
    if let Some(knn) = patch.laya_failure_triage_knn {
        general.general.laya.failure_triage_knn = knn;
    }
    if let Some(routing) = patch.laya_routing {
        general.general.laya.routing = routing;
    }
    if let Some(reflex) = patch.laya_reflex {
        general.general.laya.reflex = reflex;
    }
    if let Some(url) = &patch.laya_hosted_url {
        general.general.laya.hosted_url = super::general::LayaConfig::normalize_hosted_url(url)?;
    }
    // Token-optimizer levers ([general.optimizer]): absent = keep, so an
    // untouched dialog never rewrites the section — and a config still on
    // defaults keeps it omitted from config.toml entirely.
    if let Some(v) = patch.optimizer_delta_reads {
        general.general.optimizer.delta_reads = v;
    }
    if let Some(v) = patch.optimizer_compress_output {
        general.general.optimizer.compress_output = v;
    }
    if let Some(v) = patch.optimizer_archive {
        general.general.optimizer.archive = v;
    }
    if let Some(v) = patch.optimizer_compaction_survival {
        general.general.optimizer.compaction_survival = v;
    }
    if let Some(v) = patch.optimizer_quality_score {
        general.general.optimizer.quality_score = v;
    }
    if let Some(v) = patch.optimizer_lean_output_nudge {
        general.general.optimizer.lean_output_nudge = v;
    }
    if let Some(v) = patch.optimizer_recall_delta {
        general.general.optimizer.recall_delta = v;
    }
    if let Some(v) = patch.optimizer_idle_compaction {
        general.general.optimizer.idle_compaction = v;
    }
    if let Some(v) = patch.optimizer_archive_min_chars {
        general.general.optimizer.archive_min_chars = v;
    }
    if let Some(v) = patch.optimizer_compress_min_chars {
        general.general.optimizer.compress_min_chars = v;
    }
    if let Some(v) = patch.optimizer_lean_output_fill_pct {
        general.general.optimizer.lean_output_fill_pct = v;
    }
    if let Some(v) = patch.optimizer_nudge_cooldown_requests {
        general.general.optimizer.nudge_cooldown_requests = v;
    }
    if let Some(cmds) = &patch.optimizer_compress_extra_commands {
        general.general.optimizer.compress_extra_commands = cmds
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty())
            .map(|c| c.to_string())
            .collect();
    }
    if let Some(rate) = patch.summarize_at_fill_rate {
        general.context.summarize_at_fill_rate = rate;
    }
    if let Some(mb) = patch.trace_memory_budget_mb {
        general.trace.memory_budget_mb = super::TraceConfig::clamp_budget(mb);
    }
    if let Some(kb) = patch.trace_request_body_cap_kb {
        general.trace.request_body_cap_kb = super::TraceConfig::clamp_request_cap(kb);
    }
    if let Some(memory) = &patch.memory {
        let cur = &mut general.memory;
        if let Some(v) = memory.decay_half_life_days {
            cur.decay_half_life_days = v;
        }
        if let Some(v) = memory.per_query_cap {
            cur.per_query_cap = v;
        }
        if let Some(v) = memory.derived_per_class_cap {
            cur.derived_per_class_cap = v;
        }
        if let Some(v) = memory.plan_budget {
            cur.plan_budget = v;
        }
        if let Some(v) = memory.bug_budget {
            cur.bug_budget = v;
        }
        if let Some(v) = memory.spec_budget {
            cur.spec_budget = v;
        }
        if let Some(v) = memory.decision_budget {
            cur.decision_budget = v;
        }
        if let Some(v) = memory.review_budget {
            cur.review_budget = v;
        }
    }
    // Model-ref conversion shared by the [models] and [general.routing]
    // patches: a trimmed endpoint + model and an optional trimmed effort (an
    // absent or whitespace-only effort normalizes to None = the model's own
    // default).
    let to_ref = |m: &ModelRefDto| ModelRef {
        endpoint: m.endpoint.trim().to_string(),
        model: m.model.trim().to_string(),
        reasoning_effort: m
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_string),
    };
    if let Some(models) = &patch.models {
        if let Some(p) = &models.planning {
            general.models.planning = p.as_ref().map(to_ref);
        }
        if let Some(e) = &models.executing {
            general.models.executing = e.as_ref().map(to_ref);
        }
        if let Some(b) = &models.bug_fixing {
            general.models.bug_fixing = b.as_ref().map(to_ref);
        }
        if let Some(r) = &models.reviewing {
            general.models.reviewing = r.as_ref().map(to_ref);
        }
        if let Some(c) = &models.complete {
            general.models.complete = c.as_ref().map(to_ref);
        }
        if let Some(f) = &models.free {
            // Lint-clean form (clippy redundant_closure): pass the mapper
            // directly — every arm has since the efd1f4c3 clippy sweep.
            general.models.free = f.as_ref().map(to_ref);
        }
        if let Some(s) = &models.subagent {
            general.models.subagent = s.as_ref().map(to_ref);
        }
        if let Some(s) = &models.summarize {
            general.models.summarize = s.as_ref().map(to_ref);
        }
        if let Some(skill_map) = &models.skill {
            general.models.skill = skill_map
                .iter()
                .map(|(k, v)| (k.clone(), to_ref(v)))
                .collect();
        }
    }

    if let Some(routing) = &patch.routing {
        if let Some(threshold) = routing.threshold {
            general.general.routing.threshold = threshold;
        }
        if let Some(gate) = routing.first_prompt_min_confidence {
            general.general.routing.first_prompt_min_confidence = gate;
        }
        if let Some(enforce) = routing.enforce {
            general.general.routing.enforce = enforce;
        }
    }

    if let Some(budget) = &patch.budget {
        if let Some(enabled) = budget.enabled {
            general.general.budget.enabled = enabled;
        }
        if let Some(tokens) = budget.max_tokens_per_plan {
            general.general.budget.max_tokens_per_plan = tokens;
        }
        if let Some(escalations) = budget.max_escalations_per_plan {
            general.general.budget.max_escalations_per_plan = escalations;
        }
        if let Some(retries) = budget.max_retries_per_lane {
            general.general.budget.max_retries_per_lane = retries;
        }
    }
    if let Some(machine) = &patch.machine {
        if let Some(slots) = machine.heavy_commands {
            general.general.machine.heavy_commands =
                super::general::MachineConfig::clamp_heavy_commands(slots);
        }
    }

    let pricing = if let Some(rows) = &patch.pricing {
        rows.iter()
            .map(|p| super::PricingEntry {
                model: p.model.trim().to_string(),
                input_per_1m: p.input_per_1m,
                output_per_1m: p.output_per_1m,
                cached_per_1m: p.cached_per_1m,
            })
            .collect()
    } else {
        current.pricing.clone()
    };

    if let Some(sd) = &patch.skip_dirs {
        general.markdown.skip_dirs = sd
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }

    if let Some(ops) = &patch.core_operations {
        general.git.core_operations = ops
            .iter()
            .map(|s| s.trim().to_lowercase().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }

    Ok(Config {
        general,
        endpoints: current.endpoints.clone(),
        pricing,
        tiers: current.tiers.clone(),
        keys: current.keys.clone(),
        mcp: current.mcp.clone(),
        projects: current.projects.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config with one configured endpoint, so the cross-reference checks
    /// actually run (`has_endpoints` gates them).
    fn config_with_endpoint(name: &str) -> Config {
        let mut config = Config::default();
        config.endpoints = vec![crate::config::Endpoint {
            name: name.to_string(),
            ..Default::default()
        }];
        config
    }

    #[test]
    fn ui_fields_are_absent_from_the_engine_patch() {
        // G9 (§5.9.9, job 4 D3; row 33 leg 2): the [ui] fields are
        // COMPILE-TIME ABSENT from the engine patch — a wire still
        // carrying them deserializes (serde drops unknown keys) and the
        // apply leaves the [ui] table untouched. The app owns [ui]; the
        // GUI's wire splits at the app boundary (Mnemo2's appearance
        // module, src-tauri/src/mnemo2/appearance_settings.rs).
        let current = Config::default();
        let patch = serde_json::from_value::<SettingsSaveDto>(serde_json::json!({
            "theme": "dark",
            "sound_complete": false,
        }))
        .unwrap();
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        let fresh = Config::default();
        assert_eq!(next.general.ui.theme, fresh.general.ui.theme);
        assert_eq!(
            next.general.ui.sound_complete,
            fresh.general.ui.sound_complete
        );
    }

    #[test]
    fn ui_table_survives_an_engine_patch() {
        // G9 (job 4 D3): "on disk nothing moves" — the app-owned [ui]
        // table rides through an ENGINE patch untouched (the GUI's
        // theme survives a standalone consumer's engine-side save).
        let mut current = Config::default();
        current.general.ui.theme = "dark".to_string();
        current.general.ui.sound_complete = false;
        let patch = SettingsSaveDto {
            summarize_at_fill_rate: Some(0.5),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(next.general.ui.theme, "dark");
        assert!(!next.general.ui.sound_complete);
    }

    #[test]
    fn laya_patch_applies_enabled() {
        // The opt-in Laya classifier rides the save path: Some flips the
        // enable flag, absent fields keep the current values.
        let current = Config::default();
        let patch = SettingsSaveDto {
            laya_enabled: Some(true),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert!(next.general.general.laya.enabled);
        // Defaults: nothing set, nothing enabled.
        let empty = Config::default();
        assert!(!empty.general.general.laya.enabled);
    }

    #[test]
    fn laya_patch_applies_auto_typing() {
        // The auto-typing opt-in rides the same save path: Some flips it,
        // absent keeps the current value.
        let current = Config::default();
        assert!(!current.general.general.laya.auto_type_memories);
        let patch = SettingsSaveDto {
            laya_auto_type_memories: Some(true),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert!(next.general.general.laya.auto_type_memories);
        // Absent keeps it on.
        let patch = SettingsSaveDto::default();
        let next = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(next.general.general.laya.auto_type_memories);
    }

    #[test]
    fn laya_patch_applies_steer_tool_choice() {
        // The tool-choice opt-in rides the same save path: Some flips it,
        // absent keeps the current value.
        let current = Config::default();
        assert!(!current.general.general.laya.steer_tool_choice);
        let patch = SettingsSaveDto {
            laya_steer_tool_choice: Some(true),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert!(next.general.general.laya.steer_tool_choice);
        // Absent keeps it on.
        let patch = SettingsSaveDto::default();
        let next = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(next.general.general.laya.steer_tool_choice);
    }

    #[test]
    fn laya_patch_applies_failure_triage_flags() {
        // The triage flags ride the same save path: Some flips them, absent
        // keeps the current value — and an untouched config stays default.
        let current = Config::default();
        assert!(!current.general.general.laya.failure_triage);
        assert!(!current.general.general.laya.failure_triage_knn);
        let patch = SettingsSaveDto {
            laya_failure_triage: Some(true),
            laya_failure_triage_knn: Some(true),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert!(next.general.general.laya.failure_triage);
        assert!(next.general.general.laya.failure_triage_knn);
        // Absent keeps both on.
        let patch = SettingsSaveDto::default();
        let next = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(next.general.general.laya.failure_triage);
        assert!(next.general.general.laya.failure_triage_knn);
    }

    #[test]
    fn optimizer_patch_applies_levers() {
        // The token-optimizer levers ride the same save path as the Laya
        // fields: Some flips a flag (both directions), absent keeps the
        // current value — so a dialog that never touched a lever cannot
        // rewrite the section, and a default config (every lever ON) keeps it
        // omitted from config.toml entirely.
        let current = Config::default();
        assert!(current.general.general.optimizer.delta_reads);
        assert!(current.general.general.optimizer.recall_delta);
        assert!(current.general.general.optimizer.archive);
        assert!(current.general.general.optimizer.idle_compaction);
        let patch = SettingsSaveDto {
            optimizer_delta_reads: Some(false),
            optimizer_archive: Some(false),
            optimizer_idle_compaction: Some(false),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert!(!next.general.general.optimizer.delta_reads);
        assert!(!next.general.general.optimizer.archive);
        assert!(!next.general.general.optimizer.idle_compaction);
        // Every lever the patch did not name keeps the default, ON.
        assert!(next.general.general.optimizer.compress_output);
        assert!(next.general.general.optimizer.compaction_survival);
        assert!(next.general.general.optimizer.quality_score);
        assert!(next.general.general.optimizer.lean_output_nudge);
        assert!(next.general.general.optimizer.recall_delta);
        // Flip delta reads back on and the recall delta off; a lever the patch
        // does not name keeps its current value.
        let patch = SettingsSaveDto {
            optimizer_delta_reads: Some(true),
            optimizer_recall_delta: Some(false),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(next.general.general.optimizer.delta_reads);
        assert!(!next.general.general.optimizer.recall_delta);
        assert!(!next.general.general.optimizer.archive);
        assert!(
            !next.general.general.optimizer.idle_compaction,
            "a lever the patch does not name keeps its current value"
        );
        // Idle compaction flips back on; an absent field then leaves that
        // true value alone.
        let patch = SettingsSaveDto {
            optimizer_idle_compaction: Some(true),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(next.general.general.optimizer.idle_compaction);
        // An empty patch changes nothing at all.
        let patch = SettingsSaveDto::default();
        let after = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(!after.general.general.optimizer.archive);
        assert!(after.general.general.optimizer.delta_reads);
        assert!(!after.general.general.optimizer.recall_delta);
        assert!(
            after.general.general.optimizer.idle_compaction,
            "an absent field keeps a true value"
        );
    }

    #[test]
    fn optimizer_patch_applies_knobs_and_extra_commands() {
        // The knobs + the extra-command list ride the same path: Some sets
        // (trimmed where textual), absent keeps, and Some(vec![]) clears the
        // list back to empty.
        let current = Config::default();
        let patch = SettingsSaveDto {
            optimizer_archive_min_chars: Some(5_000),
            optimizer_compress_min_chars: Some(500),
            optimizer_lean_output_fill_pct: Some(60),
            optimizer_nudge_cooldown_requests: Some(3),
            optimizer_compress_extra_commands: Some(vec![
                "  dotnet build  ".into(),
                "".into(),
                "   ".into(),
                "make .*".into(),
            ]),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(next.general.general.optimizer.archive_min_chars, 5_000);
        assert_eq!(next.general.general.optimizer.compress_min_chars, 500);
        assert_eq!(next.general.general.optimizer.lean_output_fill_pct, 60);
        assert_eq!(next.general.general.optimizer.nudge_cooldown_requests, 3);
        // Trimmed, blanks dropped, order kept.
        assert_eq!(
            next.general.general.optimizer.compress_extra_commands,
            vec!["dotnet build".to_string(), "make .*".to_string()]
        );
        // An empty list clears the entries (absent would have kept them); the
        // knobs are untouched by that patch.
        let patch = SettingsSaveDto {
            optimizer_compress_extra_commands: Some(Vec::new()),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(next.general.general.optimizer.compress_extra_commands.is_empty());
        assert_eq!(next.general.general.optimizer.archive_min_chars, 5_000);
        assert_eq!(
            Config::default().general.general.optimizer.archive_min_chars,
            crate::config::general::OptimizerConfig::DEFAULT_ARCHIVE_MIN_CHARS
        );
    }

    #[test]
    fn models_patch_double_option_semantics() {
        // Ported from the removed patch.rs twin (quality review HIGH 3): the
        // [models] overrides are double-Option — outer None keeps the
        // existing value, Some(None) clears it, Some(Some(m)) sets it.
        let mut current = Config::default();
        current.general.models.planning = Some(ModelRef {
            endpoint: "ep".into(),
            model: "old".into(),
            reasoning_effort: None,
        });
        // Set: Some(Some(m)) replaces.
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto {
                planning: Some(Some(ModelRefDto {
                    endpoint: "ep2".into(),
                    model: "m2".into(),
                    reasoning_effort: None,
                })),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(
            next.general.models.planning,
            Some(ModelRef {
                endpoint: "ep2".into(),
                model: "m2".into(),
                reasoning_effort: None,
            })
        );
        // Clear: Some(None) → None.
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto {
                planning: Some(None),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(next.general.models.planning, None);
        // Keep: outer None → unchanged.
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto::default()),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(
            next.general.models.planning,
            Some(ModelRef {
                endpoint: "ep".into(),
                model: "old".into(),
                reasoning_effort: None,
            })
        );
    }

    #[test]
    fn bug_fixing_patch_set_clear_keep() {
        // 2027-01-07: the bug-fixing slot rides the [models] patch like the
        // other slots — Some(Some(m)) replaces, Some(None) clears, outer None
        // keeps — and validates against the configured endpoints.
        let mut current = Config::default();
        current.general.models.bug_fixing = Some(ModelRef {
            endpoint: "ep".into(),
            model: "old".into(),
            reasoning_effort: None,
        });
        // Set: Some(Some(m)) replaces (effort included).
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto {
                bug_fixing: Some(Some(ModelRefDto {
                    endpoint: "ep2".into(),
                    model: "m2".into(),
                    reasoning_effort: Some("max".into()),
                })),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(
            next.general.models.bug_fixing,
            Some(ModelRef {
                endpoint: "ep2".into(),
                model: "m2".into(),
                reasoning_effort: Some("max".into()),
            })
        );
        // Clear: Some(None) → None.
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto {
                bug_fixing: Some(None),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(next.general.models.bug_fixing, None);
        // Keep: outer None → unchanged.
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto::default()),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(
            next.general.models.bug_fixing,
            Some(ModelRef {
                endpoint: "ep".into(),
                model: "old".into(),
                reasoning_effort: None,
            })
        );
    }

    #[test]
    fn free_patch_set_clear_keep() {
        // 2c.6 (§5.2 :270-271): the free slot rides the [models] patch like
        // the other slots — Some(Some(m)) replaces, Some(None) clears,
        // outer None keeps — and validates against the configured endpoints.
        // (The set→used / unset→default-ride WALK is pinned separately in
        // model_resolver's free_slot_resolves_configured_or_falls_back_to_default
        // — 2a.6, verify-only here per A8's row-7 verdict.)
        let mut current = Config::default();
        current.general.models.free = Some(ModelRef {
            endpoint: "ep".into(),
            model: "old".into(),
            reasoning_effort: None,
        });
        // Set: Some(Some(m)) replaces (effort included).
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto {
                free: Some(Some(ModelRefDto {
                    endpoint: "ep2".into(),
                    model: "m2".into(),
                    reasoning_effort: Some("max".into()),
                })),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(
            next.general.models.free,
            Some(ModelRef {
                endpoint: "ep2".into(),
                model: "m2".into(),
                reasoning_effort: Some("max".into()),
            })
        );
        // Clear: Some(None) → None.
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto {
                free: Some(None),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(next.general.models.free, None);
        // Keep: outer None → unchanged.
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto::default()),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(
            next.general.models.free,
            Some(ModelRef {
                endpoint: "ep".into(),
                model: "old".into(),
                reasoning_effort: None,
            })
        );
    }

    #[test]
    fn models_patch_carries_reasoning_effort() {
        // The per-context effort rides the [models] patch end-to-end; absent
        // or whitespace-only effort normalizes to None (model default).
        let current = Config::default();
        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto {
                planning: Some(Some(ModelRefDto {
                    endpoint: "ep".into(),
                    model: "m".into(),
                    reasoning_effort: Some("low".into()),
                })),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        let p = next.general.models.planning.expect("planning set");
        assert_eq!(p.reasoning_effort.as_deref(), Some("low"));

        let patch = SettingsSaveDto {
            models: Some(ModelsConfigDto {
                executing: Some(Some(ModelRefDto {
                    endpoint: "ep".into(),
                    model: "m".into(),
                    reasoning_effort: Some("   ".into()),
                })),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        let e = next.general.models.executing.expect("executing set");
        assert_eq!(e.reasoning_effort, None);
    }

    #[test]
    fn routing_patch_set_clear_keep_and_threshold_validation() {
        let current = Config::default();
        let patch = SettingsSaveDto {
            laya_routing: Some(true),
            routing: Some(RoutingConfigDto {
                threshold: Some(0.9),
                first_prompt_min_confidence: Some(Some(0.55)),
                enforce: Some(true),
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert!(next.general.general.laya.routing);
        assert!(next.general.general.routing.enforce);
        assert!((next.general.general.routing.threshold - 0.9).abs() < 1e-9);
        assert_eq!(next.general.general.routing.first_prompt_min_confidence, Some(0.55));

        let patch = SettingsSaveDto {
            routing: Some(RoutingConfigDto {
                first_prompt_min_confidence: Some(None),
                ..Default::default()
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(next.general.general.routing.first_prompt_min_confidence.is_none());
        assert!(next.general.general.routing.enforce);
        assert!((next.general.general.routing.threshold - 0.9).abs() < 1e-9);

        let next = validate_and_apply_settings_patch(
            &next,
            &SettingsSaveDto {
                routing: Some(RoutingConfigDto::default()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(next.general.general.laya.routing);
        assert!(next.general.general.routing.enforce);

        for bad in [-0.1_f64, 1.5_f64] {
            let patch = SettingsSaveDto {
                routing: Some(RoutingConfigDto {
                    threshold: Some(bad),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let err = validate_and_apply_settings_patch(&current, &patch).unwrap_err();
            assert!(err.contains("routing threshold"), "got: {err}");
        }
        for bad in [-0.1_f64, 1.5_f64] {
            let patch = SettingsSaveDto {
                routing: Some(RoutingConfigDto {
                    first_prompt_min_confidence: Some(Some(bad)),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let err = validate_and_apply_settings_patch(&current, &patch).unwrap_err();
            assert!(err.contains("first-prompt gate"), "got: {err}");
        }
    }

    #[test]
    fn laya_reflex_patch_round_trips_and_keeps() {
        // The compound reflex opt-in (LayaConfig.reflex, plan e02de747's
        // seventh flag): present sets, absent keeps — the same semantics
        // as the other laya_* patch fields.
        let current = Config::default();
        let patch = SettingsSaveDto {
            laya_reflex: Some(true),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert!(next.general.general.laya.reflex);

        // Absent keeps — an all-default patch never touches it.
        let next = validate_and_apply_settings_patch(&next, &SettingsSaveDto::default()).unwrap();
        assert!(next.general.general.laya.reflex);

        // And a `false` rides back off.
        let patch = SettingsSaveDto {
            laya_reflex: Some(false),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&next, &patch).unwrap();
        assert!(!next.general.general.laya.reflex);
    }

    #[test]
    fn budget_patch_sets_keeps_and_round_trips() {
        // The [general.budget] patch (backlog a25a5323): present fields
        // replace, absent fields keep, an absent section keeps everything —
        // and the save → reload → save round-trip is stable.
        let current = Config::default();
        let patch = SettingsSaveDto {
            budget: Some(BudgetConfigDto {
                enabled: Some(true),
                max_tokens_per_plan: Some(250_000),
                max_escalations_per_plan: None,
                max_retries_per_lane: Some(5),
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert!(next.general.general.budget.enabled);
        assert_eq!(next.general.general.budget.max_tokens_per_plan, 250_000);
        assert_eq!(
            next.general.general.budget.max_escalations_per_plan, 1,
            "an absent field keeps the stored value"
        );
        assert_eq!(next.general.general.budget.max_retries_per_lane, 5);

        // The section survives a serialize → parse round-trip (the DTO's
        // field names match the config's, so a saved patch reloads).
        let json = serde_json::to_string(&patch).unwrap();
        let back: SettingsSaveDto = serde_json::from_str(&json).unwrap();
        let next2 = validate_and_apply_settings_patch(&next, &back).unwrap();
        assert!(next2.general.general.budget.enabled);
        assert_eq!(next2.general.general.budget.max_tokens_per_plan, 250_000);
        assert_eq!(next2.general.general.budget.max_retries_per_lane, 5);

        // An absent section keeps the stored values entirely.
        let patch = SettingsSaveDto::default();
        let next3 = validate_and_apply_settings_patch(&next2, &patch).unwrap();
        assert!(next3.general.general.budget.enabled);
        assert_eq!(next3.general.general.budget.max_tokens_per_plan, 250_000);
    }

    /// The `[general.machine]` patch (plan d3336a8a step 3): sets the shared
    /// build limit, keeps it when the field is absent, and REJECTS an
    /// out-of-range number instead of silently clamping a typo.
    #[test]
    fn machine_patch_sets_keeps_and_rejects_out_of_range() {
        let current = Config::default();
        assert_eq!(
            current.general.general.machine.heavy_commands, 2,
            "the out-of-box limit is 2 builds at once"
        );
        let patch = SettingsSaveDto {
            machine: Some(MachineConfigDto {
                heavy_commands: Some(1),
            }),
            ..Default::default()
        };
        let next = validate_and_apply_settings_patch(&current, &patch).unwrap();
        assert_eq!(next.general.general.machine.heavy_commands, 1);

        // The section survives a serialize → parse round-trip.
        let json = serde_json::to_string(&patch).unwrap();
        let back: SettingsSaveDto = serde_json::from_str(&json).unwrap();
        let next2 = validate_and_apply_settings_patch(&next, &back).unwrap();
        assert_eq!(next2.general.general.machine.heavy_commands, 1);

        // An absent section keeps the stored value entirely.
        let next3 = validate_and_apply_settings_patch(&next2, &SettingsSaveDto::default()).unwrap();
        assert_eq!(next3.general.general.machine.heavy_commands, 1);

        // A typo is an ERROR, not a silently different limit.
        for bad in [0, 17, 1000] {
            let patch = SettingsSaveDto {
                machine: Some(MachineConfigDto {
                    heavy_commands: Some(bad),
                }),
                ..Default::default()
            };
            let err = validate_and_apply_settings_patch(&current, &patch)
                .expect_err("out-of-range must be rejected");
            assert!(
                err.contains("machine.heavy_commands"),
                "the error names the key: {err}"
            );
        }
    }

    /// A hand-edited config.toml is CLAMPED on load: a `0` still runs one build
    /// (the limit may never wedge the machine shut) and 1000 opens 16 slots.
    #[test]
    fn hand_edited_heavy_commands_are_clamped_on_load() {
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[general.machine]\nheavy_commands = 0\n").unwrap();
        let cfg = Config::load(dir.path()).expect("config loads");
        assert_eq!(cfg.general.general.machine.heavy_commands, 1);
        std::fs::write(&path, "[general.machine]\nheavy_commands = 1000\n").unwrap();
        let cfg = Config::load(dir.path()).expect("config loads");
        assert_eq!(cfg.general.general.machine.heavy_commands, 16);
        // The default is omitted from a saved config, so an untouched file keeps
        // its exact pre-machine shape.
        let default = Config::default();
        let text = serde_norway::to_string(&default.general).unwrap();
        assert!(!text.contains("machine"), "{text}");
    }

    #[test]
    fn routing_patch_distinguishes_absent_from_null() {
        let dto: SettingsSaveDto =
            serde_json::from_str(r#"{"routing":{"first_prompt_min_confidence":null}}"#)
                .expect("patch parses");
        let routing = dto.routing.expect("routing present");
        assert!(matches!(routing.first_prompt_min_confidence, Some(None)));
        assert!(routing.threshold.is_none());
        assert!(routing.enforce.is_none());

        let dto: SettingsSaveDto =
            serde_json::from_str(r#"{"routing":{"threshold":0.75}}"#).expect("patch parses");
        let routing = dto.routing.expect("routing present");
        assert!(routing.first_prompt_min_confidence.is_none());
        assert!(matches!(routing.threshold, Some(t) if (t - 0.75).abs() < 1e-9));
    }

    #[test]
    fn settings_patch_rejects_out_of_range_scalars() {
        // A typo is an error, never a silent clamp, and the message names the
        // field and the value that was rejected so the form can point at it.
        let current = Config::default();
        let cases = [
            (serde_json::json!({"summarize_at_fill_rate": 0.99}), "summarize_at_fill_rate"),
            (serde_json::json!({"trace_memory_budget_mb": 0}), "trace_memory_budget_mb"),
            (serde_json::json!({"trace_request_body_cap_kb": 4}), "trace_request_body_cap_kb"),
            (serde_json::json!({"memory": {"per_query_cap": 0}}), "memory.per_query_cap"),
            (serde_json::json!({"memory": {"decay_half_life_days": 0.0}}), "memory.decay_half_life_days"),
            (serde_json::json!({"memory": {"plan_budget": 10}}), "memory.plan_budget"),
            (serde_json::json!({"machine": {"heavy_commands": 0}}), "machine.heavy_commands"),
            (serde_json::json!({"routing": {"threshold": 1.5}}), "routing threshold"),
        ];
        for (payload, field) in cases {
            let patch: SettingsSaveDto =
                serde_json::from_value(payload.clone()).expect("patch parses");
            let error = validate_and_apply_settings_patch(&current, &patch)
                .expect_err(&format!("{payload} must be rejected"));
            assert!(error.contains(field), "the error must name {field:?}: {error}");
            assert!(error.contains("got"), "the error must carry the rejected value: {error}");
        }
    }

    #[test]
    fn settings_patch_rejects_unknown_endpoint_and_model_references() {
        let current = config_with_endpoint("openai");
        let rejected = [
            (
                serde_json::json!({"default_provider": "ghost"}),
                "default_provider 'ghost' does not match any configured endpoint",
            ),
            (
                serde_json::json!({"vision_model": {"endpoint": "ghost", "model": "gpt-4o"}}),
                "vision_model.endpoint 'ghost' does not match any configured endpoint",
            ),
            (
                serde_json::json!({"embedding_model": {"endpoint": "ghost", "model": "nomic"}}),
                "embedding_model.endpoint 'ghost' does not match any configured endpoint",
            ),
            (
                serde_json::json!({"models": {"planning": {"endpoint": "ghost", "model": "o3"}}}),
                "models override endpoint 'ghost' does not match any configured endpoint",
            ),
            (
                serde_json::json!({"models": {"skill": {"review": {"endpoint": "ghost", "model": "o3"}}}}),
                "models override endpoint 'ghost' does not match any configured endpoint",
            ),
        ];
        for (payload, expected) in rejected {
            let patch: SettingsSaveDto =
                serde_json::from_value(payload.clone()).expect("patch parses");
            let error = validate_and_apply_settings_patch(&current, &patch)
                .expect_err(&format!("{payload} must be rejected"));
            assert_eq!(error, expected);
        }

        // The configured endpoint is accepted, so the check is a lookup, not a
        // blanket rejection.
        let patch: SettingsSaveDto = serde_json::from_value(serde_json::json!({
            "default_provider": "openai",
            "vision_model": {"endpoint": "openai", "model": "gpt-4o"},
            "embedding_model": {"endpoint": "openai", "model": "nomic-embed-text"},
            "models": {"planning": {"endpoint": "openai", "model": "o3"}},
        }))
        .expect("patch parses");
        let next = validate_and_apply_settings_patch(&current, &patch).expect("known endpoint");
        assert_eq!(next.general.general.default_provider.as_deref(), Some("openai"));
        assert_eq!(
            next.general.general.vision_model.as_ref().map(|m| m.endpoint.as_str()),
            Some("openai")
        );
        assert_eq!(
            next.general.general.embedding_model.as_ref().map(|m| m.model.as_str()),
            Some("nomic-embed-text")
        );
        assert_eq!(next.general.models.planning.as_ref().map(|m| m.model.as_str()), Some("o3"));
    }

    #[test]
    fn settings_patch_clear_flags_beat_present_top_level_values() {
        // "If both are sent, clear wins": a clear flag drops the stored value
        // instead of validating or keeping the stale payload beside it, so a
        // form that posts its now-empty editor value still clears.
        let mut current = config_with_endpoint("openai");
        current.general.general.default_provider = Some("openai".to_string());
        current.general.general.default_model = Some("gpt-4o".to_string());
        current.general.general.vision_model = Some(crate::config::general::VisionModel {
            endpoint: "openai".to_string(),
            model: "gpt-4o".to_string(),
        });
        current.general.general.embedding_model = Some(crate::config::general::EmbeddingModel {
            endpoint: "openai".to_string(),
            model: "nomic-embed-text".to_string(),
        });
        let patch: SettingsSaveDto = serde_json::from_value(serde_json::json!({
            "default_provider": "ghost",
            "clear_default_provider": true,
            "default_model": "",
            "clear_default_model": true,
            // Empty endpoint + model beside the clear flag: rejected nowhere.
            "vision_model": {"endpoint": "", "model": ""},
            "clear_vision_model": true,
            "embedding_model": {"endpoint": "ghost", "model": "nomic"},
            "clear_embedding_model": true,
        }))
        .expect("patch parses");
        let next =
            validate_and_apply_settings_patch(&current, &patch).expect("clear wins over the value");
        assert_eq!(next.general.general.default_provider, None);
        assert_eq!(next.general.general.default_model, None);
        assert_eq!(next.general.general.vision_model, None);
        assert_eq!(next.general.general.embedding_model, None);
    }

    #[test]
    fn settings_patch_errors_name_the_offending_field() {
        // Every rejection names the field (and, where there is one, the
        // offending value): a bare "invalid settings" leaves the user guessing.
        let current = config_with_endpoint("openai");
        let cases = [
            (
                serde_json::json!({"summarize_at_fill_rate": 0.01}),
                "summarize_at_fill_rate must be between 0.05 and 0.95 (got 0.01)",
            ),
            (
                serde_json::json!({"memory": {"bug_budget": 10}}),
                "memory.bug_budget must be between 50 and 5000 (got 10)",
            ),
            (
                serde_json::json!({"memory": {"derived_per_class_cap": 101}}),
                "memory.derived_per_class_cap must be between 1 and 100 (got 101)",
            ),
            (
                serde_json::json!({"routing": {"first_prompt_min_confidence": 2.0}}),
                "first-prompt gate must be between 0.0 and 1.0 (got 2)",
            ),
            (
                serde_json::json!({"models": {"executing": {"endpoint": "", "model": "o3"}}}),
                "models override endpoint must not be empty",
            ),
            (
                serde_json::json!({"models": {"executing": {"endpoint": "openai", "model": " "}}}),
                "models override model must not be empty",
            ),
            (
                serde_json::json!({"vision_model": {"endpoint": "openai", "model": ""}}),
                "vision_model.model must not be empty",
            ),
            (
                serde_json::json!({"pricing": [{"model": "gpt", "input_per_1m": -1.0, "output_per_1m": 0.0, "cached_per_1m": 0.0}]}),
                "pricing for 'gpt' must have non-negative rates",
            ),
            (
                serde_json::json!({"safety": "yolo"}),
                "unknown safety mode 'yolo'",
            ),
        ];
        for (payload, expected) in cases {
            let patch: SettingsSaveDto =
                serde_json::from_value(payload.clone()).expect("patch parses");
            let error = validate_and_apply_settings_patch(&current, &patch)
                .expect_err(&format!("{payload} must be rejected"));
            assert!(error.contains(expected), "expected {expected:?}, got {error:?}");
        }
    }
}
