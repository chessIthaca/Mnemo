// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Model-role settings commands for Mnemo2's Settings dialog — the
//! backend of its **Models** and **Savings** pages (plan d6a64d60).
//!
//! Mnemo2 shares the legacy Mnemo config dir, so every value here edits the
//! same `config.toml`/`endpoints.toml` the engine reads:
//!
//! - **Models page** — the per-task `[models]` slots Mnemo2's page owns
//!   (`planning`, `executing`, `bug_fixing`, `reviewing`, `summarize`),
//!   `general.vision_model`, and the code-indexing (bundled embedding)
//!   model with its catalog, install surface and status.
//! - **Savings page** — the `[general.optimizer]` levers + knobs and the
//!   `[general.budget]` caps.
//!
//! No config logic is forked: reads go through [`mnemo::config::Config`]
//! and the shared embedding catalog; every write rides the one
//! sanctioned pipeline — `Setup::patch_settings` →
//! `validate_and_apply_settings_patch` → `Config::save_all` — the same
//! one every settings write rides, so the same validation, the same
//! on-disk result and the same live rewire apply. A save rewrites
//! `config.toml` fully from the in-memory schema (comments and unknown
//! keys are dropped by design — the schema is the source of truth), but
//! keeps every schema key, including sections no page owns, and the
//! `[tiers]` table of `endpoints.toml` rides through untouched.
//!
//! **When a save takes effect** — `[models]`, `vision_model`,
//! `optimizer` and `budget` are read when the engine is
//! built, so they apply after the project is reopened (or the lead
//! restarted); on an OPEN lead the pipeline additionally re-applies
//! what it can live (vision client, embedder, model resolver — the
//! settings save's rewire). An embedding selection live-swaps the
//! embedder on an open lead; a fresh download goes live at the next
//! reopen — Mnemo2 starts the engine with `auto_install_embedder:
//! false`, so until then recall stays keyword-only for a
//! not-yet-installed model.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};

use mnemo::config::settings_dto::{
    BudgetConfigDto, MachineConfigDto, ModelRefDto, ModelsConfigDto, SettingsSaveDto, VisionModelDto,
    deserialize_optional_nullable,
};
use mnemo::config::{Config, ModelRef, EMBEDDING_MODEL_SENTINEL_HASH};
use mnemo::headless::{EventReceiver, RecvError, Setup, SetupEvent};
use mnemo::memory::embedder::EmbedderStatus;
use mnemo::provider::client_factory::vision_warning;

use crate::mnemo2::ipc::{settings_refresh, settings_setup, Mnemo2State};

/// The Tauri event channel `embedding_install` streams its download
/// progress on: a [`SetupEvent`] payload tagged `SetupStep::EmbedderModel`
/// — `Progress` events with fractions while the download runs, then
/// `Done` or `Failed`. Named like Mnemo2's other channels
/// (`mnemo2://lead-event`, `mnemo2://team-event`).
pub const EMBEDDER_EVENT_CHANNEL: &str = "mnemo2://embedder-event";
// ── Wire shapes (the `model_settings_get` snapshot) ─────────────────────────

/// The full `model_settings_get` response — one snapshot of every
/// model-role section the Models and Savings pages edit.
#[derive(Debug, Clone, Serialize)]
pub struct ModelSettingsWire {
    /// The default lead model as `"endpoint/model"`, or `null` when none is
    /// set (the lead cannot start until one is).
    pub default_model: Option<String>,
    /// The `[models]` slot this page edits (the compaction model).
    pub task_models: TaskModelsWire,
    /// The vision model as `"endpoint/model"`, or `null` (a multimodal
    /// main model serves vision directly).
    pub vision_model: Option<String>,
    /// Why the vision model yields no image tools (or only a warning that it
    /// may not): the endpoint is missing from `endpoints.toml`, is
    /// Anthropic-kind, or does not list the model. `null` when vision is unset
    /// or resolves cleanly. Shown under the page's Vision field.
    pub vision_warning: Option<String>,
    /// The code-indexing (bundled embedding) model state.
    pub embedding: EmbeddingWire,
    /// The token-optimizer levers + knobs (`[general.optimizer]`).
    pub optimizer: OptimizerWire,
    /// The deterministic budget caps (`[general.budget]`).
    pub budget: BudgetWire,
    /// The machine-wide limits + disk status (`[general.machine]`, plan
    /// d3336a8a step 3) — the Machine page.
    pub machine: MachineWire,
}

/// The Machine page's snapshot: the shared heavy-command limit and how much
/// room the volumes that grow have left, in page order.
///
/// The disk lines are READ-ONLY and re-read on every `model_settings_get`, so
/// opening Settings refreshes them. The page renders each as
/// `Free disk: N GB on <volume>`.
#[derive(Debug, Clone, Serialize)]
pub struct MachineWire {
    /// Heavy commands (builds/tests/lints) allowed to run at once across every
    /// Mnemo2 instance on this machine.
    pub heavy_commands: usize,
    /// The setting's lower bound (the page's number field).
    pub min_heavy_commands: usize,
    /// The setting's upper bound (the page's number field).
    pub max_heavy_commands: usize,
    /// One line per volume worth showing: the open project's, and the config
    /// dir's when it lives on a different volume. Empty when neither volume
    /// can be read.
    pub disks: Vec<DiskWire>,
    /// The read-only shared-build-cache line (plan d3336a8a step 7).
    pub sccache: SccacheWire,
}

/// The Machine page's read-only "Shared Rust build cache" line.
///
/// `sccache` is discovered on `PATH`, never configured: when it is there, every
/// agent command, verification and proof run gets `RUSTC_WRAPPER` pointing at
/// it, so the whole machine compiles each dependency graph once.
#[derive(Debug, Clone, Serialize)]
pub struct SccacheWire {
    /// Whether an `sccache` binary is on `PATH`.
    pub found: bool,
    /// The resolved binary, for the page to name it; `null` when not found.
    pub path: Option<String>,
}

/// One "Free disk" line of the Machine page.
#[derive(Debug, Clone, Serialize)]
pub struct DiskWire {
    /// What the line is about: `"project"` (the worktrees' `target/` folders
    /// and `node_modules`) or `"config"` (downloaded models, the memory DB).
    pub role: &'static str,
    /// The volume label, e.g. `C:` or `/`.
    pub volume: String,
    /// Whole GB free.
    pub free_gb: u64,
}

/// The one `[models]` slot Mnemo2's Models page owns — the compaction
/// model — as a compact `"endpoint/model"` string or `null` (no override:
/// the agent's own model applies).
///
/// The per-task model slots (`planning`, `executing`, `bug_fixing`,
/// `reviewing`) and the other slots outside this page (`complete`, `free`,
/// `subagent`, per-skill) are neither read nor written here and survive
/// every save. A slot carrying a `reasoning_effort` override keeps it when
/// a save names the same endpoint + model (a changed model drops the effort
/// — it belonged to the old pairing).
#[derive(Debug, Clone, Serialize)]
pub struct TaskModelsWire {
    /// The summarize (compaction) model override.
    pub summarize: Option<String>,
}

/// The code-indexing model section: what is selected, what can replace
/// it, and where the embedder stands.
#[derive(Debug, Clone, Serialize)]
pub struct EmbeddingWire {
    /// The effective bundled model id — the configured one, or the
    /// out-of-box default (`all-MiniLM-L6-v2`) when none is. The
    /// `"hash"` sentinel means explicit keyword-only.
    pub selected: String,
    /// The curated catalog (each flagged `installed`), plus the
    /// `"hash"` (Keyword only) entry.
    pub options: Vec<EmbeddingOptionWire>,
    /// One of `"ready"` (installed — semantic recall from the next
    /// reopen), `"missing"` (not installed — Install to use it),
    /// `"downloading"` (an install is in progress), `"failed"` (the
    /// last download or load failed), `"keyword_only"` (the hash
    /// sentinel is selected).
    pub status: &'static str,
}

/// One selectable code-indexing model.
#[derive(Debug, Clone, Serialize)]
pub struct EmbeddingOptionWire {
    /// The config value (`general.bundled_embedding_model`).
    pub id: String,
    /// Human-friendly display name (the `"hash"` sentinel shows as
    /// "Keyword only").
    pub label: String,
    /// Approximate download size in MB (`0` for the built-in hash
    /// embedder).
    pub size_mb: usize,
    /// Installed in this config dir's cache (`<config>/models`)?
    pub installed: bool,
}

/// The token-optimizer levers (bools, all on by default) + knobs —
/// `[general.optimizer]`, the Savings page's switches and numbers.
#[derive(Debug, Clone, Serialize)]
pub struct OptimizerWire {
    /// Lever: signature/diff re-reads instead of full file content.
    pub delta_reads: bool,
    /// Lever: semantic shell-output compression.
    pub compress_output: bool,
    /// Lever: archive/expand progressive disclosure of big results.
    pub archive: bool,
    /// Lever: compaction survival (checkpoint + decisions + digest).
    pub compaction_survival: bool,
    /// Lever: the S-F context-quality score rides usage events.
    pub quality_score: bool,
    /// Lever: lean-output nudge at high context fill.
    pub lean_output_nudge: bool,
    /// Lever: compact auto-recall re-injections of unchanged memories.
    pub recall_delta: bool,
    /// Lever: summarize an idle conversation once its cache has gone cold.
    pub idle_compaction: bool,
    /// Knob: minimum tool-result length (chars) lever 3 archives.
    pub archive_min_chars: usize,
    /// Knob: minimum filtered-output length (chars) lever 2 compresses.
    pub compress_min_chars: usize,
    /// Knob: context fill % that triggers the lean-output nudge.
    pub lean_output_fill_pct: u8,
    /// Knob: requests between nudges (cooldown).
    pub nudge_cooldown_requests: u32,
    /// Knob: user-added command patterns eligible for compression.
    pub compress_extra_commands: Vec<String>,
}

/// The deterministic budget caps (`[general.budget]`). Every field is
/// reported explicitly (the config section omits default values on
/// disk; the page needs the full picture).
#[derive(Debug, Clone, Serialize)]
pub struct BudgetWire {
    /// Whether the caps are enforced at all.
    pub enabled: bool,
    /// Total prompt+completion tokens a single plan may spend (`0` =
    /// no token cap).
    pub max_tokens_per_plan: u64,
    /// Escalations a single plan may arm before the budget asks.
    pub max_escalations_per_plan: u32,
    /// Failed-cycle retries a single plan step may take.
    pub max_retries_per_lane: u32,
}// ── Read (the `model_settings_get` core) ───────────────────────────────────

/// Read every model-role section from the config dir this `Setup`
/// targets — the core of `model_settings_get`, testable without Tauri
/// state. The embedding catalog is checked against the same dir, and
/// `status` reflects the live embedder when a lead is open. Test-only view: the
/// command goes through [`model_settings_read_for`] so it can name the open
/// project's volume on the Machine page.
#[cfg(test)]
pub(crate) fn model_settings_read(setup: &Setup) -> Result<ModelSettingsWire, String> {
    model_settings_read_for(setup, None)
}

/// The same snapshot, told which checkout is open so the Machine section can
/// report the volume that holds its `target/` folders (plan d3336a8a step 3).
/// `None` reports the config dir's volume only.
pub(crate) fn model_settings_read_for(
    setup: &Setup,
    project_root: Option<&Path>,
) -> Result<ModelSettingsWire, String> {
    let config = Config::load(setup.config_dir()).map_err(|err| err.to_string())?;
    let general = &config.general.general;
    Ok(ModelSettingsWire {
        default_model: default_model_ref(&config),
        task_models: TaskModelsWire {
            summarize: compact_model_ref(config.general.models.summarize.as_ref()),
        },
        vision_model: general
            .vision_model
            .as_ref()
            .map(|v| format!("{}/{}", v.endpoint, v.model)),
        // One shared rule with the client factory, so the warning shown here
        // and the tools the workers get never disagree.
        vision_warning: vision_warning(&config),
        embedding: embedding_wire(setup, &config),
        optimizer: OptimizerWire {
            delta_reads: general.optimizer.delta_reads,
            compress_output: general.optimizer.compress_output,
            archive: general.optimizer.archive,
            compaction_survival: general.optimizer.compaction_survival,
            quality_score: general.optimizer.quality_score,
            lean_output_nudge: general.optimizer.lean_output_nudge,
            recall_delta: general.optimizer.recall_delta,
            idle_compaction: general.optimizer.idle_compaction,
            archive_min_chars: general.optimizer.archive_min_chars,
            compress_min_chars: general.optimizer.compress_min_chars,
            lean_output_fill_pct: general.optimizer.lean_output_fill_pct,
            nudge_cooldown_requests: general.optimizer.nudge_cooldown_requests,
            compress_extra_commands: general.optimizer.compress_extra_commands.clone(),
        },
        budget: BudgetWire {
            enabled: general.budget.enabled,
            max_tokens_per_plan: general.budget.max_tokens_per_plan,
            max_escalations_per_plan: general.budget.max_escalations_per_plan,
            max_retries_per_lane: general.budget.max_retries_per_lane,
        },
        machine: MachineWire {
            heavy_commands: general.machine.heavy_commands,
            min_heavy_commands: mnemo::config::MIN_HEAVY_COMMANDS,
            max_heavy_commands: mnemo::config::MAX_HEAVY_COMMANDS,
            disks: disk_wires(setup.config_dir(), project_root),
            sccache: sccache_wire(),
        },
    })
}

/// The Machine page's build-cache line: re-resolved on every Settings read, so
/// a `cargo install sccache` done while the app runs shows up the next time the
/// page opens, without a restart (plan d3336a8a step 7).
fn sccache_wire() -> SccacheWire {
    let found = mnemo::sccache::refresh();
    SccacheWire {
        path: found.as_ref().map(|path| path.display().to_string()),
        found: found.is_some(),
    }
}

/// The Machine page's disk lines: the open project's volume, plus the config
/// dir's when it is a DIFFERENT volume (the two things that fill a machine's
/// disk). With no project open, the config dir's volume alone.
fn disk_wires(config_dir: &Path, project_root: Option<&Path>) -> Vec<DiskWire> {
    let config = mnemo::disk::free_space(config_dir);
    let project = project_root.and_then(mnemo::disk::free_space);
    match (project, config) {
        (Some(project), Some(config)) if project.volume == config.volume => vec![DiskWire {
            role: "project",
            volume: project.volume,
            free_gb: project.free_gb,
        }],
        (Some(project), Some(config)) => vec![
            DiskWire {
                role: "project",
                volume: project.volume,
                free_gb: project.free_gb,
            },
            DiskWire {
                role: "config",
                volume: config.volume,
                free_gb: config.free_gb,
            },
        ],
        (Some(project), None) => vec![DiskWire {
            role: "project",
            volume: project.volume,
            free_gb: project.free_gb,
        }],
        (None, Some(config)) => vec![DiskWire {
            role: "config",
            volume: config.volume,
            free_gb: config.free_gb,
        }],
        (None, None) => Vec::new(),
    }
}

/// Compact wire form of one `[models]` slot: `"endpoint/model"`.
fn compact_model_ref(r: Option<&ModelRef>) -> Option<String> {
    r.map(|r| format!("{}/{}", r.endpoint, r.model))
}

/// Build the code-indexing section: the curated catalog flagged against
/// THIS config dir's cache, the effective selection, and the status.
fn embedding_wire(setup: &Setup, config: &Config) -> EmbeddingWire {
    let catalog = setup.embedding_models();
    let selected = config
        .general
        .general
        .bundled_embedding_model
        .clone()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| {
            mnemo::config::general::default_bundled_embedding_model()
                .unwrap_or_else(|| EMBEDDING_MODEL_SENTINEL_HASH.to_string())
        });
    let installed = catalog
        .iter()
        .any(|m| m.installed && m.id.eq_ignore_ascii_case(&selected));
    let status = if selected.eq_ignore_ascii_case(EMBEDDING_MODEL_SENTINEL_HASH) {
        "keyword_only"
    } else {
        match setup.embedder_status() {
            EmbedderStatus::Downloading { .. } => "downloading",
            // Fallback = the embedder degraded to hash mode after a
            // failure; the chosen model is not serving.
            EmbedderStatus::Failed | EmbedderStatus::Fallback => "failed",
            _ if installed => "ready",
            _ => "missing",
        }
    };
    let mut options: Vec<EmbeddingOptionWire> = catalog
        .into_iter()
        .map(|m| EmbeddingOptionWire {
            id: m.id,
            label: m.name,
            size_mb: m.size_mb,
            installed: m.installed,
        })
        .collect();
    options.push(EmbeddingOptionWire {
        id: EMBEDDING_MODEL_SENTINEL_HASH.to_string(),
        label: "Keyword only".to_string(),
        size_mb: 0,
        installed: true,
    });
    EmbeddingWire {
        selected,
        options,
        status,
    }
}// ── Save (the `model_settings_save` core) ──────────────────────────────────

/// Apply one page-owned section. `section` is one of `"default"`,
/// `"models"`, `"vision"`, `"embedding"`, `"optimizer"`, `"budget"` or
/// `"machine"`
/// (anything else rejects); `value` is that section's payload. Every
/// write rides `Setup::patch_settings` — the shared validate → persist
/// → live-rewire pipeline — so only the named section changes.
pub(crate) async fn model_settings_apply(
    setup: &Setup,
    section: &str,
    value: Value,
) -> Result<(), String> {
    match section {
        "default" => apply_default(setup, value).await,
        "models" => apply_models(setup, value).await,
        "vision" => apply_vision(setup, value).await,
        "embedding" => apply_embedding(setup, value).await,
        "optimizer" => apply_optimizer(setup, value).await,
        "budget" => apply_budget(setup, value).await,
        "machine" => apply_machine(setup, value).await,
        other => Err(format!(
            "unknown model-settings section '{other}' \
             (expected default, models, vision, embedding, optimizer, budget or machine)"
        )),
    }
}

/// Split a compact `"endpoint/model"` picker value at the FIRST slash:
/// endpoint names cannot contain a slash, model ids like
/// `org/model-name` survive intact.
fn parse_model_ref(text: &str) -> Result<(String, String), String> {
    let text = text.trim();
    let invalid = || format!("model must be 'endpoint/model' (got '{text}')");
    let Some((endpoint, model)) = text.split_once('/') else {
        return Err(invalid());
    };
    let (endpoint, model) = (endpoint.trim(), model.trim());
    if endpoint.is_empty() || model.is_empty() {
        return Err(invalid());
    }
    Ok((endpoint.to_string(), model.to_string()))
}

/// The `"models"` save payload: the one slot the page owns, with the shared
/// double-Option semantics — absent keeps, `null` clears, a string sets.
/// Everything else under `[models.*]` is absent from the DTO this patch
/// builds, so the shared pipeline leaves it exactly as it was.
#[derive(Default, Deserialize)]
#[serde(default)]
struct TaskModelsPatch {
    #[serde(deserialize_with = "deserialize_optional_nullable")]
    summarize: Option<Option<String>>,
}

/// Convert one slot patch to its DTO form, preserving the stored
/// `reasoning_effort` when the endpoint + model are unchanged.
fn slot_dto(
    patch: Option<Option<String>>,
    current: Option<&ModelRef>,
) -> Result<Option<Option<ModelRefDto>>, String> {
    match patch {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(text)) => {
            let (endpoint, model) = parse_model_ref(&text)?;
            let reasoning_effort = current
                .filter(|r| r.endpoint == endpoint && r.model == model)
                .and_then(|r| r.reasoning_effort.clone());
            Ok(Some(Some(ModelRefDto {
                endpoint,
                model,
                reasoning_effort,
            })))
        }
    }
}

/// The `"models"` section: `{summarize?}`, each `"endpoint/model"` (set),
/// `null` (clear) or absent (keep). Every other `[models.*]` key —
/// the per-task model slots, `complete`, `free`, `subagent`, per-skill —
/// is untouched.
async fn apply_models(setup: &Setup, value: Value) -> Result<(), String> {
    let patch: TaskModelsPatch = serde_json::from_value(value)
        .map_err(|err| format!("invalid models section: {err}"))?;
    let current = Config::load(setup.config_dir()).map_err(|err| err.to_string())?;
    let slots = &current.general.models;
    let dto = SettingsSaveDto {
        models: Some(ModelsConfigDto {
            summarize: slot_dto(patch.summarize, slots.summarize.as_ref())?,
            ..Default::default()
        }),
        ..Default::default()
    };
    setup
        .patch_settings(dto)
        .await
        .map_err(|err| err.to_string())
}

/// The configured default model as `"endpoint/model"`: `[general]
/// default_model` at `default_provider`, or at the first endpoint when no
/// provider is named (the engine's own rule). `None` when no default is set.
fn default_model_ref(config: &Config) -> Option<String> {
    let general = &config.general.general;
    let model = general.default_model.as_deref()?;
    let endpoint = general
        .default_provider
        .as_deref()
        .or_else(|| config.endpoints.first().map(|e| e.name.as_str()))?;
    Some(format!("{endpoint}/{model}"))
}

/// The `"default"` section: the default lead model as `"endpoint/model"`.
/// The model must be listed by that endpoint. `null` is rejected: the lead
/// cannot start without a default, so the page only offers to change it.
async fn apply_default(setup: &Setup, value: Value) -> Result<(), String> {
    let Value::String(text) = value else {
        return Err("default model must be 'endpoint/model'".into());
    };
    let (endpoint, model) = parse_model_ref(&text)?;
    let config = Config::load(setup.config_dir()).map_err(|err| err.to_string())?;
    let Some(host) = config.endpoints.iter().find(|e| e.name == endpoint) else {
        return Err(format!("no endpoint named '{endpoint}'"));
    };
    if !host.has_model(&model) {
        return Err(format!("endpoint '{endpoint}' does not list the model '{model}'"));
    }
    let dto = SettingsSaveDto {
        default_provider: Some(endpoint),
        default_model: Some(model),
        ..Default::default()
    };
    setup
        .patch_settings(dto)
        .await
        .map_err(|err| err.to_string())
}

/// The `"vision"` section: `"endpoint/model"` sets, `null` clears.
async fn apply_vision(setup: &Setup, value: Value) -> Result<(), String> {
    let dto = match value {
        Value::Null => SettingsSaveDto {
            clear_vision_model: true,
            ..Default::default()
        },
        Value::String(text) => {
            let (endpoint, model) = parse_model_ref(&text)?;
            SettingsSaveDto {
                vision_model: Some(VisionModelDto { endpoint, model }),
                ..Default::default()
            }
        }
        _ => return Err("vision_model must be 'endpoint/model' or null".into()),
    };
    setup
        .patch_settings(dto)
        .await
        .map_err(|err| err.to_string())
}

/// The `"embedding"` section: a known bundled model id (or `"hash"`)
/// selects, riding `Setup::select_embedding_model`'s known-id guard +
/// full pipeline; `null` is the same opt-out as `"hash"` (the shared
/// patch's clear leg writes the sentinel).
async fn apply_embedding(setup: &Setup, value: Value) -> Result<(), String> {
    match value {
        Value::Null => {
            let dto = SettingsSaveDto {
                clear_bundled_embedding_model: true,
                ..Default::default()
            };
            setup
                .patch_settings(dto)
                .await
                .map_err(|err| err.to_string())
        }
        Value::String(id) => setup
            .select_embedding_model(id.trim())
            .await
            .map_err(|err| err.to_string()),
        _ => Err("embedding model must be a model id, 'hash' or null".into()),
    }
}

/// The `"optimizer"` save payload — mirrors [`OptimizerWire`]'s field
/// names; every field optional (absent = keep).
#[derive(Default, Deserialize)]
#[serde(default)]
struct OptimizerPatch {
    delta_reads: Option<bool>,
    compress_output: Option<bool>,
    archive: Option<bool>,
    compaction_survival: Option<bool>,
    quality_score: Option<bool>,
    lean_output_nudge: Option<bool>,
    recall_delta: Option<bool>,
    idle_compaction: Option<bool>,
    archive_min_chars: Option<usize>,
    compress_min_chars: Option<usize>,
    lean_output_fill_pct: Option<u8>,
    nudge_cooldown_requests: Option<u32>,
    compress_extra_commands: Option<Vec<String>>,
}

/// The `"optimizer"` section: a partial lever/knob object; absent fields
/// keep.
async fn apply_optimizer(setup: &Setup, value: Value) -> Result<(), String> {
    let patch: OptimizerPatch = serde_json::from_value(value)
        .map_err(|err| format!("invalid optimizer section: {err}"))?;
    let dto = SettingsSaveDto {
        optimizer_delta_reads: patch.delta_reads,
        optimizer_compress_output: patch.compress_output,
        optimizer_archive: patch.archive,
        optimizer_compaction_survival: patch.compaction_survival,
        optimizer_quality_score: patch.quality_score,
        optimizer_lean_output_nudge: patch.lean_output_nudge,
        optimizer_recall_delta: patch.recall_delta,
        optimizer_idle_compaction: patch.idle_compaction,
        optimizer_archive_min_chars: patch.archive_min_chars,
        optimizer_compress_min_chars: patch.compress_min_chars,
        optimizer_lean_output_fill_pct: patch.lean_output_fill_pct,
        optimizer_nudge_cooldown_requests: patch.nudge_cooldown_requests,
        optimizer_compress_extra_commands: patch.compress_extra_commands,
        ..Default::default()
    };
    setup
        .patch_settings(dto)
        .await
        .map_err(|err| err.to_string())
}

/// The `"budget"` section: a partial caps object; absent fields keep.
async fn apply_budget(setup: &Setup, value: Value) -> Result<(), String> {
    let caps: BudgetConfigDto = serde_json::from_value(value)
        .map_err(|err| format!("invalid budget section: {err}"))?;
    let dto = SettingsSaveDto {
        budget: Some(caps),
        ..Default::default()
    };
    setup
        .patch_settings(dto)
        .await
        .map_err(|err| err.to_string())
}

/// The `"machine"` section (plan d3336a8a step 3): the machine-wide
/// heavy-command limit. A partial object; an absent field keeps the stored
/// value. Out-of-range numbers are REJECTED by the shared pipeline (a typo in
/// the dialog must never silently become a different limit); a hand-edited
/// `config.toml` is clamped on load instead, so the machine always runs at
/// least one build and never more than [`MAX_HEAVY_COMMANDS`].
///
/// The disk lines are read-only status, so they are not part of the patch.
async fn apply_machine(setup: &Setup, value: Value) -> Result<(), String> {
    let machine: MachineConfigDto = serde_json::from_value(value)
        .map_err(|err| format!("invalid machine section: {err}"))?;
    let dto = SettingsSaveDto {
        machine: Some(machine),
        ..Default::default()
    };
    setup
        .patch_settings(dto)
        .await
        .map_err(|err| err.to_string())
} // ── Tauri commands ───────────────────────────────────────────────────────────

/// Read every model-role section for the Models and Savings pages.
/// With a lead open this targets the lead's config dir (and reports the
/// live embedder status); otherwise the machine-global one.
#[tauri::command]
pub async fn model_settings_get(
    state: State<'_, Mnemo2State>,
) -> Result<ModelSettingsWire, String> {
    let (setup, _) = settings_setup(&state).await?;
    // The Machine page's disk lines name the volume the open project's
    // `target/` folders live on (plan d3336a8a step 3).
    let project = state
        .open_lead()
        .await
        .map(|lead| lead.workspace_root().to_path_buf());
    model_settings_read_for(&setup, project.as_deref())
}

/// Save one page-owned section (`"models"`, `"vision"`, `"embedding"`,
/// `"optimizer"`, `"budget"` or `"machine"`), writing only that section
/// and keeping every other key. The engine reads `[models]`,
/// `vision_model`, `optimizer`, `budget` and `[general.machine]` at build or
/// command time, so those apply after the project is reopened (the machine
/// limit is read per heavy command, so it applies even sooner); an open lead
/// additionally gets the pipeline's live rewire, and the lead/team catalog is
/// refreshed so the next dispatch sees the new models.
#[tauri::command]
pub async fn model_settings_save(
    state: State<'_, Mnemo2State>,
    section: String,
    value: Value,
) -> Result<(), String> {
    let (setup, runtime) = settings_setup(&state).await?;
    model_settings_apply(&setup, &section, value).await?;
    settings_refresh(runtime).await
}

/// Download a bundled code-indexing model in the background, streaming
/// [`SetupEvent`] progress (fractions, then `Done`/`Failed`) on
/// [`EMBEDDER_EVENT_CHANNEL`]. Fails fast on an unknown id. The download
/// lands in this config dir's cache; the model goes live at the next
/// settings save or reopen.
#[tauri::command]
pub async fn embedding_install(
    state: State<'_, Mnemo2State>,
    app: AppHandle,
    model_id: String,
) -> Result<(), String> {
    let (setup, _) = settings_setup(&state).await?;
    let events = setup
        .install_embedding_model(model_id.trim())
        .map_err(|err| err.to_string())?;
    spawn_embedder_forwarder(app, events);
    Ok(())
}

/// Forward the install's [`SetupEvent`]s to the webview until the stream
/// closes, tolerating broadcast lag (the frontend re-fetches status on
/// the terminal event).
fn spawn_embedder_forwarder(app: AppHandle, mut events: EventReceiver<SetupEvent>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    let _ = app.emit(EMBEDDER_EVENT_CHANNEL, &event);
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// The shared model host's status for the Settings pages (plan d3336a8a
/// step 11). Both the Models page and the Machine page show the same line;
/// it comes from the run files, so it is a cheap read. The bearer token is
/// never part of this shape.
#[derive(Debug, Clone, Serialize)]
pub struct ModelsHostStatusWire {
    /// Whether a live host holds the service record.
    pub running: bool,
    /// The port it serves on.
    pub port: Option<u16>,
    /// The models it serves.
    pub models: Vec<String>,
    /// How many windows hold a live lease.
    pub windows: usize,
}

/// Read the shared model host's status (plan d3336a8a step 11) — running,
/// port, served models, attached windows — from `~/.mnemo/run/models/`.
#[tauri::command]
pub async fn models_host_status(
    state: State<'_, Mnemo2State>,
) -> Result<ModelsHostStatusWire, String> {
    let (setup, _) = settings_setup(&state).await?;
    let status = mnemo::models_host::status(setup.config_dir());
    Ok(ModelsHostStatusWire {
        running: status.running,
        port: status.port,
        models: status.models,
        windows: status.windows,
    })
}

// ── Tests ──────────────────────────────────────────────────────────────────
//
// The round-trip tests run against a fixture config with sections the
// pages do NOT own (safety, [context], [ui], [markdown], the foreign
// [models] slots, [tiers]) and assert those survive every save — the
// shared pipeline rewrites config.toml fully from the schema, so
// surviving keys prove only the named section was patched. Comments
// and unknown keys are dropped by that same documented design (the
// schema is the source of truth — the same drop the sanctioned
// settings patch applies).

#[cfg(test)]
mod tests {
    use super::*;
    use mnemo::config::general::SafetyMode;
    use serde_json::json;

    /// A temp config dir with a rich fixture: a `config.toml` whose
    /// page-owned sections sit beside ones no page touches, and an
    /// `endpoints.toml` with an endpoint, a pricing row and tiers.
    /// Returns the TempDir (kept alive) and a `Setup` on it.
    fn fixture() -> (tempfile::TempDir, Setup) {
        let dir = tempfile::tempdir().expect("config dir");
        std::fs::write(
            dir.path().join("config.toml"),
            r#"[general]
safety = "auto-approve-project"

[general.vision_model]
endpoint = "ep1"
model = "vision-x"

[general.optimizer]
archive = false
archive_min_chars = 1234

[general.budget]
enabled = true
max_tokens_per_plan = 5000

[models]
planning = { endpoint = "ep1", model = "plan-model", reasoning_effort = "high" }
executing = { endpoint = "ep1", model = "exec-model" }
bug_fixing = { endpoint = "ep1", model = "plan-model" }
reviewing = { endpoint = "ep1", model = "complete-model" }
complete = { endpoint = "ep1", model = "complete-model" }
subagent = { endpoint = "ep1", model = "sub-model" }
free = { endpoint = "ep1", model = "sub-model" }
summarize = { endpoint = "ep1", model = "sum-model", reasoning_effort = "high" }

[models.skill]
mnemo-review = { endpoint = "ep1", model = "sub-model" }

[context]
summarize_at_fill_rate = 0.5

[ui]
theme = "dark"

[markdown]
skip_dirs = ["target"]
"#,
        )
        .expect("write config.toml");
        std::fs::write(
            dir.path().join("endpoints.toml"),
            r#"[[endpoint]]
name = "ep1"
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
models = ["plan-model", "exec-model", "complete-model", "sub-model", "sum-model", "vision-x", "other-model"]

[[pricing]]
model = "plan-model"
input_per_1m = 1.5
output_per_1m = 2.5
cached_per_1m = 0.1

[tiers]
difficult = ["ep1/plan-model"]
average = ["ep1/exec-model"]
simple = ["ep1/exec-model"]
"#,
        )
        .expect("write endpoints.toml");
        let setup = Setup::open(Some(dir.path().to_path_buf())).expect("setup");
        (dir, setup)
    }

    /// Every `[models.*]` key the fixture carries, as `key = "endpoint/model"`,
    /// sorted — so "everything else survived the save" is one comparison.
    fn model_slots(config: &Config) -> Vec<String> {
        let models = &config.general.models;
        let mut out: Vec<String> = [
            ("planning", &models.planning),
            ("executing", &models.executing),
            ("bug_fixing", &models.bug_fixing),
            ("reviewing", &models.reviewing),
            ("complete", &models.complete),
            ("subagent", &models.subagent),
            ("free", &models.free),
            ("summarize", &models.summarize),
        ]
        .iter()
        .filter_map(|(key, slot)| {
            slot.as_ref()
                .map(|r| format!("{key} = {}/{}", r.endpoint, r.model))
        })
        .collect();
        out.extend(
            models
                .skill
                .iter()
                .map(|(name, r)| format!("skill.{name} = {}/{}", r.endpoint, r.model)),
        );
        out.sort();
        out
    }

    /// The `[models.*]` keys a compaction save must leave exactly as the
    /// fixture set them — the per-task model slots, the complete/free/subagent
    /// slots and the per-skill table.
    const UNTOUCHED_MODEL_SLOTS: [&str; 8] = [
        "bug_fixing = ep1/plan-model",
        "complete = ep1/complete-model",
        "executing = ep1/exec-model",
        "free = ep1/sub-model",
        "planning = ep1/plan-model",
        "reviewing = ep1/complete-model",
        "skill.mnemo-review = ep1/sub-model",
        "subagent = ep1/sub-model",
    ];

    #[test]
    fn get_reads_every_section_from_the_fixture() {
        let (_dir, setup) = fixture();
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.task_models.summarize.as_deref(), Some("ep1/sum-model"));
        assert_eq!(wire.vision_model.as_deref(), Some("ep1/vision-x"));
        assert!(!wire.optimizer.archive, "the fixture opts lever 3 out");
        assert_eq!(wire.optimizer.archive_min_chars, 1234);
        assert!(wire.optimizer.delta_reads, "untouched levers stay default");
        assert!(wire.optimizer.idle_compaction, "the idle lever defaults on");
        assert!(wire.budget.enabled);
        assert_eq!(wire.budget.max_tokens_per_plan, 5000);
        assert_eq!(wire.budget.max_escalations_per_plan, 1, "the default fills in");
        assert_eq!(wire.budget.max_retries_per_lane, 3, "the default fills in");
        // Nothing is configured, so the out-of-box default resolves; it
        // is not installed in the temp dir, and the hash sentinel rides
        // along as an option.
        assert_eq!(wire.embedding.selected, "all-MiniLM-L6-v2");
        assert_eq!(wire.embedding.status, "missing");
        assert!(wire
            .embedding
            .options
            .iter()
            .any(|o| o.id == "hash" && o.label == "Keyword only"));
        assert!(wire
            .embedding
            .options
            .iter()
            .any(|o| o.id == "all-MiniLM-L6-v2" && !o.installed));
    }

    /// A temp config dir holding only a vision model and the endpoints it names
    /// (plus an empty fixture where needed) — enough for the warning rules,
    /// which read nothing else.
    fn vision_fixture(
        endpoint: &str,
        model: &str,
        endpoints: &str,
    ) -> (tempfile::TempDir, Setup) {
        let dir = tempfile::tempdir().expect("config dir");
        std::fs::write(
            dir.path().join("config.toml"),
            format!("[general.vision_model]\nendpoint = \"{endpoint}\"\nmodel = \"{model}\"\n"),
        )
        .expect("write config.toml");
        std::fs::write(dir.path().join("endpoints.toml"), endpoints)
            .expect("write endpoints.toml");
        let setup = Setup::open(Some(dir.path().to_path_buf())).expect("setup");
        (dir, setup)
    }

    /// With vision pointing at an endpoint `endpoints.toml` does not have (what
    /// deleting an endpoint leaves behind), the page must SAY why the image tools
    /// are missing instead of leaving the user with a silently dead feature.
    #[test]
    fn vision_warning_names_a_missing_endpoint() {
        let (dir, setup) = fixture();
        // The save path validates the endpoint, so seed the dangling one on disk.
        let path = dir.path().join("config.toml");
        let text = std::fs::read_to_string(&path).expect("read config.toml");
        let seeded = text.replace(
            "[general.vision_model]\nendpoint = \"ep1\"",
            "[general.vision_model]\nendpoint = \"ghost\"",
        );
        assert_ne!(seeded, text, "the fixture carries the vision block");
        std::fs::write(&path, seeded).expect("write config.toml");
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(
            wire.vision_warning.as_deref(),
            Some(
                "Vision endpoint 'ghost' is not in endpoints.toml, so workers and agents have no image tools."
            )
        );
    }

    /// A vision model that resolves carries no warning — neither a listed model
    /// nor an endpoint that lists no models at all.
    #[test]
    fn vision_warning_absent_for_a_valid_endpoint() {
        let (_dir, setup) = fixture();
        assert_eq!(model_settings_read(&setup).expect("read").vision_warning, None);
        let (_listed, listed) = vision_fixture(
            "ep1",
            "vision-x",
            "[[endpoint]]\nname = \"ep1\"\nkind = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodels = [\"plan-model\", \"vision-x\"]\n",
        );
        assert_eq!(model_settings_read(&listed).expect("read").vision_warning, None);
        let (_empty, empty) = vision_fixture(
            "ep1",
            "any-model",
            "[[endpoint]]\nname = \"ep1\"\nkind = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodels = []\n",
        );
        assert_eq!(model_settings_read(&empty).expect("read").vision_warning, None);
    }

    /// The vision client is OpenAI-compatible only, so an Anthropic-kind vision
    /// endpoint yields no image tools — and the page says which endpoint it is.
    #[test]
    fn vision_warning_for_an_anthropic_endpoint() {
        let (_dir, setup) = vision_fixture(
            "claude",
            "claude-sonnet-4-5",
            "[[endpoint]]\nname = \"claude\"\nkind = \"anthropic\"\nbase_url = \"https://api.anthropic.com/v1/\"\nmodels = [\"claude-sonnet-4-5\"]\n",
        );
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(
            wire.vision_warning.as_deref(),
            Some(
                "Vision endpoint 'claude' is an Anthropic endpoint, which the vision client does not support."
            )
        );
    }

    /// An id the endpoint does not list is a warning, never a dead feature —
    /// unlisted ids can still work (the reason this one is not an error).
    #[test]
    fn vision_warning_for_an_unlisted_model() {
        let (_dir, setup) = vision_fixture(
            "ep1",
            "deepseek-v4.1-flash:1017",
            "[[endpoint]]\nname = \"ep1\"\nkind = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodels = [\"plan-model\"]\n",
        );
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(
            wire.vision_warning.as_deref(),
            Some(
                "Vision model 'deepseek-v4.1-flash:1017' is not listed for endpoint 'ep1'; it may still work."
            )
        );
    }

    #[test]
    fn an_installed_model_reports_ready() {
        let (dir, setup) = fixture();
        let cache = dir
            .path()
            .join("models")
            .join("models--Qdrant--all-MiniLM-L6-v2-onnx")
            .join("snapshots")
            .join("rev1");
        std::fs::create_dir_all(&cache).expect("create cache");
        std::fs::write(cache.join("model.onnx"), b"fake onnx").expect("write onnx");
        let wire = model_settings_read(&setup).expect("read");
        assert!(wire
            .embedding
            .options
            .iter()
            .any(|o| o.id == "all-MiniLM-L6-v2" && o.installed));
        assert_eq!(wire.embedding.status, "ready");
    }

    #[tokio::test]
    async fn save_compaction_leaves_every_other_model_slot_alone() {
        let (dir, setup) = fixture();
        model_settings_apply(&setup, "models", json!({ "summarize": "ep1/other-model" }))
            .await
            .expect("save");
        // The one slot the page owns takes the save...
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.task_models.summarize.as_deref(), Some("ep1/other-model"));
        // ...and every other [models.*] key — the per-task model slots, the
        // complete/free/subagent slots and the per-skill table — is untouched.
        let config = Config::load(dir.path()).expect("reload");
        let mut expected: Vec<String> = UNTOUCHED_MODEL_SLOTS.iter().map(|s| s.to_string()).collect();
        expected.push("summarize = ep1/other-model".to_string());
        assert_eq!(model_slots(&config), expected);
        assert_eq!(
            config.general.models.planning.as_ref().unwrap().reasoning_effort.as_deref(),
            Some("high"),
            "the per-task planning slot keeps its reasoning effort"
        );
        // Unrelated schema keys survive the rewrite.
        assert_eq!(config.general.general.safety, SafetyMode::AutoApproveProject);
        assert_eq!(config.general.context.summarize_at_fill_rate, 0.5);
        assert_eq!(config.general.ui.theme, "dark");
        assert_eq!(config.general.markdown.skip_dirs, vec!["target".to_string()]);
        // And so does the [tiers] table save_all carries through.
        let tiers = mnemo::config::endpoints::load_tier_ladder(
            &dir.path().join("endpoints.toml"),
            None,
        )
        .unwrap();
        assert_eq!(tiers.get("high").unwrap().models, vec!["ep1/plan-model".to_string()]);

        // Clearing the slot keeps them too.
        model_settings_apply(&setup, "models", json!({ "summarize": null }))
            .await
            .expect("clear");
        assert_eq!(model_settings_read(&setup).expect("read").task_models.summarize, None);
        let expected: Vec<String> = UNTOUCHED_MODEL_SLOTS.iter().map(|s| s.to_string()).collect();
        assert_eq!(model_slots(&Config::load(dir.path()).expect("reload")), expected);

        // A stale client still sending the old five-slot shape — the
        // per-task slots as nulls — must not clear them either: those fields are gone
        // from the patch, so the shared pipeline never sees them. Before this
        // page owned only `summarize`, these nulls cleared the slots (the red
        // case this test pins).
        model_settings_apply(
            &setup,
            "models",
            json!({
                "planning": null,
                "executing": null,
                "bug_fixing": null,
                "reviewing": null,
                "summarize": "ep1/other-model",
            }),
        )
        .await
        .expect("stale save");
        let mut expected: Vec<String> = UNTOUCHED_MODEL_SLOTS.iter().map(|s| s.to_string()).collect();
        expected.push("summarize = ep1/other-model".to_string());
        assert_eq!(model_slots(&Config::load(dir.path()).expect("reload")), expected);
    }

    #[tokio::test]
    async fn save_compaction_preserves_reasoning_effort_and_validates() {
        let (dir, setup) = fixture();
        // An identity match keeps the stored reasoning effort.
        model_settings_apply(&setup, "models", json!({ "summarize": "ep1/sum-model" }))
            .await
            .expect("save");
        let config = Config::load(dir.path()).expect("reload");
        assert_eq!(
            config.general.models.summarize.as_ref().unwrap().reasoning_effort.as_deref(),
            Some("high")
        );
        // A changed model drops it — the effort belonged to the old pair.
        model_settings_apply(&setup, "models", json!({ "summarize": "ep1/other-model" }))
            .await
            .expect("save");
        let config = Config::load(dir.path()).expect("reload");
        assert_eq!(config.general.models.summarize.as_ref().unwrap().reasoning_effort, None);
        // The shared pipeline's cross-reference validation rejects an
        // unknown endpoint, and the compact form must be "endpoint/model".
        let err = model_settings_apply(&setup, "models", json!({ "summarize": "ep9/x" }))
            .await
            .expect_err("unknown endpoint");
        assert!(err.contains("does not match any configured endpoint"), "{err}");
        let err = model_settings_apply(&setup, "models", json!({ "summarize": "ep1" }))
            .await
            .expect_err("no slash");
        assert!(err.contains("endpoint/model"), "{err}");
    }    #[tokio::test]
    async fn save_vision_sets_clears_and_validates() {
        let (_dir, setup) = fixture();
        model_settings_apply(&setup, "vision", json!("ep1/other-model"))
            .await
            .expect("save");
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.vision_model.as_deref(), Some("ep1/other-model"));
        model_settings_apply(&setup, "vision", Value::Null)
            .await
            .expect("clear");
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.vision_model, None);
        let err = model_settings_apply(&setup, "vision", json!("ep9/x"))
            .await
            .expect_err("unknown endpoint");
        assert!(err.contains("does not match any configured endpoint"), "{err}");
        let err = model_settings_apply(&setup, "vision", json!(42))
            .await
            .expect_err("not a string");
        assert!(err.contains("vision_model must be"), "{err}");
    }

    /// A fresh config has no default lead model; the "default" section sets
    /// one (provider and model together), and only to a model the endpoint
    /// lists — the page cannot clear it, since the lead needs one to start.
    #[tokio::test]
    async fn save_default_model_sets_and_validates() {
        let (dir, setup) = fixture();
        assert_eq!(model_settings_read(&setup).expect("read").default_model, None);
        model_settings_apply(&setup, "default", json!("ep1/other-model"))
            .await
            .expect("save");
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.default_model.as_deref(), Some("ep1/other-model"));
        let config = Config::load(dir.path()).expect("load");
        assert_eq!(config.general.general.default_provider.as_deref(), Some("ep1"));
        assert_eq!(config.general.general.default_model.as_deref(), Some("other-model"));

        let err = model_settings_apply(&setup, "default", json!("ep1/not-listed"))
            .await
            .expect_err("unlisted model");
        assert!(err.contains("does not list the model"), "{err}");
        let err = model_settings_apply(&setup, "default", json!("ep9/x"))
            .await
            .expect_err("unknown endpoint");
        assert!(err.contains("no endpoint named 'ep9'"), "{err}");
        let err = model_settings_apply(&setup, "default", Value::Null)
            .await
            .expect_err("cannot clear");
        assert!(err.contains("default model must be"), "{err}");
        assert_eq!(
            model_settings_read(&setup).expect("read").default_model.as_deref(),
            Some("ep1/other-model"),
            "a rejected save keeps the saved default",
        );
    }

    #[tokio::test]
    async fn save_embedding_selects_known_ids_and_reports_status() {
        let (_dir, setup) = fixture();
        model_settings_apply(&setup, "embedding", json!("all-MiniLM-L6-v2"))
            .await
            .expect("save");
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.embedding.selected, "all-MiniLM-L6-v2");
        assert_eq!(wire.embedding.status, "missing", "nothing is installed yet");
        // The hash sentinel is the explicit keyword-only opt-out…
        model_settings_apply(&setup, "embedding", json!("hash"))
            .await
            .expect("opt out");
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.embedding.selected, "hash");
        assert_eq!(wire.embedding.status, "keyword_only");
        // …and null clears the selection the same way.
        model_settings_apply(&setup, "embedding", Value::Null)
            .await
            .expect("clear");
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.embedding.selected, "hash");
        assert_eq!(wire.embedding.status, "keyword_only");
        // A typo never reaches config.toml — the known-id guard rejects.
        let err = model_settings_apply(&setup, "embedding", json!("no-such-model"))
            .await
            .expect_err("unknown id");
        assert!(err.contains("unknown embedding model"), "{err}");
    }

    #[tokio::test]
    async fn save_optimizer_updates_only_present_fields() {
        let (dir, setup) = fixture();
        model_settings_apply(
            &setup,
            "optimizer",
            json!({
                "compress_output": false,
                "nudge_cooldown_requests": 20,
                "idle_compaction": false,
            }),
        )
        .await
        .expect("save");
        let wire = model_settings_read(&setup).expect("read");
        assert!(!wire.optimizer.compress_output, "the patch flipped the lever");
        assert_eq!(wire.optimizer.nudge_cooldown_requests, 20);
        assert!(!wire.optimizer.idle_compaction, "the patch flipped the idle lever");
        assert!(!wire.optimizer.archive, "the fixture value survives");
        assert_eq!(wire.optimizer.archive_min_chars, 1234);
        assert!(wire.optimizer.delta_reads, "untouched levers stay default");
        let config = Config::load(dir.path()).expect("reload");
        assert!(!config.general.general.optimizer.idle_compaction, "the patch landed in the config");
    }

    #[tokio::test]
    async fn pricing_section_is_refused_and_leaves_the_table_alone() {
        let (dir, setup) = fixture();
        let err = model_settings_apply(&setup, "pricing", json!([]))
            .await
            .expect_err("pricing is no longer a section");
        assert!(err.contains("unknown model-settings section"), "{err}");
        let config = Config::load(dir.path()).expect("reload");
        let row = config
            .pricing_for("plan-model")
            .expect("the fixture row survives");
        assert_eq!(row.input_per_1m, 1.5);
    }

    #[tokio::test]
    async fn other_saves_keep_the_pricing_table_and_the_tier_ladder() {
        let (dir, setup) = fixture();
        model_settings_apply(&setup, "budget", json!({ "max_tokens_per_plan": 999 }))
            .await
            .expect("save");
        let config = Config::load(dir.path()).expect("reload");
        let row = config
            .pricing_for("plan-model")
            .expect("the fixture row survives");
        assert_eq!(row.input_per_1m, 1.5);
        assert_eq!(row.output_per_1m, 2.5);
        assert_eq!(row.cached_per_1m, 0.1);
        let tiers = mnemo::config::endpoints::load_tier_ladder(
            &dir.path().join("endpoints.toml"),
            None,
        )
        .unwrap();
        assert_eq!(
            tiers.get("routine").unwrap().models,
            vec!["ep1/exec-model".to_string()]
        );
    }

    #[tokio::test]
    async fn save_budget_updates_caps_and_keeps_the_flag() {
        let (_dir, setup) = fixture();
        model_settings_apply(&setup, "budget", json!({ "max_tokens_per_plan": 999 }))
            .await
            .expect("save");
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.budget.max_tokens_per_plan, 999, "the patch set the cap");
        assert!(wire.budget.enabled, "the fixture flag survives");
    }

    /// The Machine section (plan d3336a8a step 3): the read reports the shared
    /// build limit with its bounds and at least the config dir's disk line; a
    /// save writes `[general.machine] heavy_commands`; an out-of-range number is
    /// refused instead of written.
    #[tokio::test]
    async fn machine_section_round_trips_and_rejects_out_of_range() {
        let (_dir, setup) = fixture();
        let wire = model_settings_read(&setup).expect("read");
        assert_eq!(wire.machine.heavy_commands, 2, "the out-of-box limit");
        assert_eq!(wire.machine.min_heavy_commands, 1);
        assert_eq!(wire.machine.max_heavy_commands, 16);
        assert!(
            !wire.machine.disks.is_empty(),
            "the config dir's volume is readable in a temp dir"
        );
        assert_eq!(
            wire.machine.disks[0].role, "config",
            "with no project open the config dir's volume is the line"
        );

        model_settings_apply(&setup, "machine", json!({ "heavy_commands": 1 }))
            .await
            .expect("save");
        let wire = model_settings_read(&setup).expect("read back");
        assert_eq!(wire.machine.heavy_commands, 1);
        let text = std::fs::read_to_string(setup.config_dir().join("config.toml")).unwrap();
        assert!(
            text.contains("[general.machine]") && text.contains("heavy_commands = 1"),
            "the setting lands in config.toml: {text}"
        );

        let err = model_settings_apply(&setup, "machine", json!({ "heavy_commands": 99 }))
            .await
            .expect_err("out of range");
        assert!(err.contains("machine.heavy_commands"), "{err}");
        let wire = model_settings_read(&setup).expect("read back");
        assert_eq!(wire.machine.heavy_commands, 1, "a refused save changes nothing");
    }

    #[tokio::test]
    async fn an_unknown_section_rejects() {
        let (_dir, setup) = fixture();
        let err = model_settings_apply(&setup, "nope", json!({}))
            .await
            .expect_err("unknown section");
        assert!(err.contains("unknown model-settings section 'nope'"), "{err}");
    }
}