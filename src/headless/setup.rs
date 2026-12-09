// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The standalone setup + config API (§5.8 :486-589, U8) — everything the
//! GUI Settings, the project picker, and the first-run screens do,
//! reachable from code so a standalone install has no GUI dependency.
//!
//! Job 4 lands it in steps: D1 (this module) carries the readiness
//! report — [`Setup::open`], [`Setup::status`] (the [`SetupStatus`]
//! snapshot + the ordered [`SetupStep`] to-do list) and the
//! [`Engine::start`](crate::headless::Engine::start) precondition (an
//! unready config fails fast with error code `not_configured` instead
//! of deep inside the brain; a missing embedding model is NOT fatal —
//! the engine runs on the deterministic hash fallback and `semantic:
//! false` reports it). The mutating surface (endpoints + keys D2,
//! settings D4, the embeddings D6, the project group D8) threads through
//! this type.
//!
//! G4 (§5.9.4 :676-677): this module never CALLS `global_config_dir` —
//! the dir arrives explicitly (or via
//! [`crate::config::resolve_config_dir`], which owns the `$MNEMO_HOME`
//! default) and every derivation helper lives in `config/`.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::keychain::{SecretBackend, KEYCHAIN_UNSUPPORTED};
use crate::config::keys::{KeyLocation, KeySource, KeyStore, Secret};
use crate::config::mcp::McpServerWire;
use crate::config::KeyStorage;
use crate::config::settings_dto::{SettingsSaveDto, VisionModelDto};

mod endpoint_detail;
pub use endpoint_detail::{
    EndpointDetailDto, EndpointTestDto, ModelDetailDto, PriceDto, ProviderModelDto, TierDto, TiersDto,
};

/// Which agent.md a Setup method addresses (§5.8 :557): the install's
/// GLOBAL one (under the config dir) or a PROJECT's root one.
#[derive(Debug, Clone, PartialEq)]
pub enum Scope {
    /// `<config_dir>/agent.md` — the install-global constitution.
    Global,
    /// `<root>/agent.md` — the project's constitution.
    Project(std::path::PathBuf),
}

/// §5.8 :556's options: whether [`Setup::init_project`] also registers
/// the project in `projects.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InitProjectOptions {
    /// Add the project to the registry (`<config_dir>/projects.toml`).
    pub register: bool,
}

/// §5.8 :556's result: the scaffolded project's key paths + whether it
/// was registered.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectInfo {
    /// The project root.
    pub root: std::path::PathBuf,
    /// The `.coding/` side-car dir.
    pub coding_dir: std::path::PathBuf,
    /// The root `agent.md` path.
    pub agent_md: std::path::PathBuf,
    /// Was the project added to `projects.toml`?
    pub registered: bool,
}

/// §5.8 :559-560 — a project's safety rules (the `[[rule]]` set
/// `ApproveViaApi` consults at dispatch time), one entry per rule.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SafetyRulesDto {
    /// The rules, in file order.
    #[serde(default)]
    pub rules: Vec<SafetyRuleDto>,
}

/// One safety rule in the wire form (§5.8 :559).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SafetyRuleDto {
    /// The tool name (e.g. `"file_write"`).
    pub tool: String,
    /// The regex (literal rules) or the normalized safety class
    /// (command_class rules).
    pub pattern: String,
    /// How `pattern` is interpreted (defaults to `literal`).
    #[serde(default, skip_serializing_if = "crate::safety_rules::RuleKind::is_literal")]
    pub kind: crate::safety_rules::RuleKind,
}

/// §5.8 :552's result: the outcome of a Settings-style "Test" click —
/// connect to the named server and list its tools.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpTestResult {
    /// Whether connect + initialize + tools/list all succeeded.
    pub ok: bool,
    /// How many tools the server advertises (0 unless `ok`).
    pub tool_count: usize,
    /// The advertised tool names (empty unless `ok`).
    pub tool_names: Vec<String>,
    /// The failure detail (None on success).
    pub error: Option<String>,
}
use crate::config::{Config, ConfigFingerprint, EndpointKind, SafetyMode};
use crate::headless::error::EngineError;
use crate::headless::types::EventReceiver;
pub use crate::host::embed_download::EmbeddingModelDto;
#[cfg(feature = "embeddings")]
use crate::host::embed_download::EmbedderStatusSink;
use crate::memory::embedder::EmbedderStatus;

/// One to-do of a first-run flow (§5.8 :570) — the ordered list a setup
/// UI walks the user through. [`SetupStep::DefaultModel`] is the only
/// FATAL leg (it gates `Engine::start` for a caller without an injected
/// provider); the others are opt-in conveniences the engine runs
/// without (hash-fallback embeddings, an unscaffolded workspace).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupStep {
    /// Configure a usable default model: at least one endpoint (with a
    /// key, when its kind needs one) and `[general] default_model`
    /// served by it.
    DefaultModel,
    /// Install the configured bundled embedding model — optional: the
    /// engine runs on the deterministic hash fallback (`semantic:
    /// false`) until then.
    EmbedderModel,
    /// Scaffold the project (`.coding/` + the `agent.md` template) —
    /// optional: engines work on plain directories (G3).
    Project,
}

impl fmt::Display for SetupStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SetupStep::DefaultModel => write!(
                f,
                "a default model (an endpoint with a key if its kind needs one, \
                 plus [general] default_model)"
            ),
            SetupStep::EmbedderModel => {
                write!(f, "the configured embedding model (install it)")
            }
            SetupStep::Project => write!(f, "a scaffolded project (.coding + agent.md)"),
        }
    }
}

/// A setup-pipeline progress event (§5.8 :588-589) — binding-ready: the
/// installer (the embedder D6) streams `Progress` while it runs, then one
/// terminal `Done`/`Failed` naming the step.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SetupEvent {
    /// A pipeline is making progress. `fraction` is a best-effort
    /// 0.0–1.0 (`None` = indeterminate).
    Progress {
        /// The pipeline's step.
        step: SetupStep,
        /// A human-facing label (the asset being fetched, the phase).
        label: String,
        /// Best-effort completion fraction.
        fraction: Option<f64>,
    },
    /// The step completed.
    Done {
        /// The completed step.
        step: SetupStep,
    },
    /// The step failed.
    Failed {
        /// The failed step.
        step: SetupStep,
        /// The failure's description.
        error: String,
    },
}

/// One endpoint's readiness (§5.8 :564).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EndpointReadiness {
    /// The endpoint's config name.
    pub name: String,
    /// Whether a key is saved for it in `keys.toml`.
    pub has_key: bool,
    /// Whether a probe has ever reached it — `None` = not probed
    /// ([`Setup::status`] makes NO network calls; `test_endpoint` (D2)
    /// fills this).
    pub reachable: Option<bool>,
}

/// One endpoint's config wire (§5.8 :533-534, job 4 D2) — the standalone
/// surface's lean shape. The app's GUI DTO carries extra card fields
/// (per-model configs, pricing) and validates through the same lib
/// `validate_endpoint`; `has_api_key` is OUTPUT ONLY
/// ([`Setup::endpoints`] fills it; the upsert path ignores it).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EndpointDto {
    /// The endpoint's config name (unique, non-empty).
    pub name: String,
    /// The kind wire form: `"openai"`, `"local"`, or `"anthropic"`.
    pub kind: String,
    /// The base URL (non-empty; a missing trailing `/` is appended).
    pub base_url: String,
    /// The served model ids (empty entries dropped).
    pub models: Vec<String>,
    /// The endpoint-level context-window cap, if known.
    pub max_context: Option<usize>,
    /// The endpoint-level output-token cap, if known.
    pub max_output_tokens: Option<usize>,
    /// Machine-wide cap on concurrent requests to this endpoint (`None` =
    /// unlimited; OpenAI/Local kinds only, cleared for Anthropic).
    pub max_concurrent: Option<u32>,
    /// Whether the endpoint serves a multimodal default model.
    pub multimodal: bool,
    /// Whether the endpoint accepts reasoning-effort overrides.
    pub supports_reasoning_effort: bool,
    /// The endpoint-level default reasoning effort.
    pub reasoning_effort: Option<String>,
    /// The Anthropic workspace id (cleared for other kinds).
    pub workspace_id: Option<String>,
    /// OUTPUT ONLY: whether a key is available for this endpoint.
    pub has_api_key: bool,
}

impl EndpointDto {
    /// Validate + convert into the lib [`crate::config::Endpoint`] —
    /// the same `validate_endpoint` the GUI's save path uses (one
    /// implementation). The lean surface carries no per-model
    /// configs: model ids become bare specs.
    fn into_endpoint(self) -> Result<crate::config::Endpoint, String> {
        crate::config::patch::validate_endpoint(crate::config::patch::EndpointDraft {
            name: self.name,
            kind: self.kind,
            base_url: self.base_url,
            models: self.models,
            model_configs: Vec::new(),
            max_context: self.max_context,
            max_output_tokens: self.max_output_tokens,
            max_concurrent: self.max_concurrent,
            multimodal: self.multimodal,
            supports_reasoning_effort: self.supports_reasoning_effort,
            reasoning_effort: self.reasoning_effort,
            workspace_id: self.workspace_id,
        })
    }
}

/// The engine-relevant config view (G9, §5.9.9 :733-738, job 4 D3) —
/// what [`Setup::settings`] exposes: every section EXCEPT the
/// app-owned `[ui]` table (row 33: `[ui]` is read only by src-tauri; a
/// standalone consumer has no GUI). On disk nothing moves — the same
/// `config.toml` tables; this view drops the `[ui]` half.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    /// The `[general]` section — `GeneralSection` holds no `[ui]`
    /// fields (the `[ui]` table lives beside it in `GeneralConfig`).
    pub general: crate::config::general::GeneralSection,
    /// The `[models]` section (the routing/executing/free lanes).
    pub models: crate::config::general::ModelsConfig,
    /// The `[context]` section.
    pub context: crate::config::general::ContextConfig,
    /// The `[trace]` section.
    pub trace: crate::config::general::TraceConfig,
    /// The memory search config (`[memory]`).
    pub memory: crate::memory::MemorySearchConfig,
    /// The `[shell_filter]` section.
    pub shell_filter: crate::config::general::ShellFilterConfig,
    /// The endpoints (`endpoints.toml`) — the lean [`EndpointDto`]
    /// wire with key availability.
    pub endpoints: Vec<EndpointDto>,
}

/// The live-engine pieces a [`Setup::patch_settings`] applies to (D4,
/// §5.8 :538-541) — Arc-cloned out of the engine's brain by
/// [`Setup::for_engine`], so the Setup drives the live-apply without
/// owning the engine (every Arc is shared with the live runtime).
#[derive(Clone)]
struct LiveHandles {
    /// The shared agent factory (the vision slot + the live toggles +
    /// the core-operations/shell-filter handles).
    factory: Arc<crate::agent::factory::AgentLoopFactory>,
    /// The concrete memory store (the embedder swap).
    memory_store: Option<Arc<crate::memory::MemoryStore>>,
    /// The shared embedder status (Ready gates the re-embed).
    embedder_status: Arc<std::sync::RwLock<crate::memory::embedder::EmbedderStatus>>,
    /// The per-context model resolver.
    model_resolver: Arc<crate::model_resolver::ConfigModelResolver>,
    /// The live safety mode (the approval gates read it per request).
    safety_mode: Arc<std::sync::RwLock<SafetyMode>>,
    /// The shared LLM request trace (the memory limits).
    trace: Arc<crate::provider::trace::LlmRequestLog>,
    /// The brain's shared config — every later spawn reads it.
    config: Arc<tokio::sync::Mutex<Config>>,
    /// The project's MCP overrides file (the workspace's
    /// `.coding/mcp.toml`) — the live-apply MCP leg re-merges the global
    /// file with it before pushing the manager's list, the same wiring the
    /// brain performs at startup, so a reload never strips project servers.
    mcp_project_file: Option<PathBuf>,
    /// The head of the embedder-rewire chain (review finding
    /// rewireBlocksRuntime): the still-running embedder build of the
    /// LAST live apply. apply_live — always under the apply mutex —
    /// takes and re-stores this head, and each background embedder
    /// rewire first awaits its predecessor, so consecutive saves swap
    /// embedders in save order even though every build runs off the
    /// apply path (never on it — the build can block for tens of
    /// seconds).
    embedder_rewire_chain: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl fmt::Debug for LiveHandles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LiveHandles { factory, memory_store, embedder_status, … }")
    }
}

/// The semantic-search leg (§5.8 :567): which bundled model is
/// configured, whether it is installed in the cache, the embedder's
/// status, and whether semantic (vs. hash-fallback) vectors are live.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EmbedderReadiness {
    /// The configured bundled model id (`None` = the hash fallback —
    /// the `"hash"` sentinel is filtered exactly like the engine does).
    pub configured: Option<String>,
    /// Whether the configured model is present in the cache (always
    /// `false` in a build without the `embeddings` feature — semantic
    /// search is structurally unavailable there).
    pub installed: bool,
    /// The embedder status (§5.8 :567).
    pub status: EmbedderStatus,
    /// Whether real semantic vectors are live (`false` = the
    /// deterministic hash fallback — keyword ranking).
    pub semantic: bool,
}

/// The project leg (§5.8 :569) — plain fs facts about a workspace root.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectReadiness {
    /// A `.git` exists at the root.
    pub is_git_repo: bool,
    /// A `.coding/` dir exists.
    pub coding_dir: bool,
    /// The scaffold is in place (`.coding/plans/`).
    pub scaffolded: bool,
    /// The root `agent.md` constitution exists.
    pub agent_md: bool,
    /// A codegraph index exists (`.coding/codegraph.db`).
    pub codegraph_indexed: bool,
}

/// The readiness snapshot (§5.8 :562-571) — what a setup UI shows
/// first: where the config lives, which endpoints exist + have keys,
/// which model is default, whether the engine can run NOW, the
/// semantic-search leg, the project facts, and the ordered to-do list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SetupStatus {
    /// The resolved config dir backing this report.
    pub config_dir: PathBuf,
    /// One readiness row per configured endpoint.
    pub endpoints: Vec<EndpointReadiness>,
    /// `[general] default_model` (the model an unqualified spawn uses).
    pub default_model: Option<String>,
    /// Whether the engine can run on this config: the default model is
    /// served by an endpoint that has it, with a key when its kind
    /// needs one (§5.8 :563).
    pub ready_to_run: bool,
    /// The semantic-search leg (a missing model is NOT fatal — the
    /// engine runs on the hash fallback, `semantic: false`).
    pub embedder: EmbedderReadiness,
    /// The project facts, present when a workspace root was given.
    pub project: Option<ProjectReadiness>,
    /// The ordered first-run to-do list (§5.8 :570).
    pub missing: Vec<SetupStep>,
}

/// What one live-settings check did — the result of
/// [`Setup::reload_if_changed`], and what the instance tells the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// The files on disk match what this instance already applied (or this
    /// process itself wrote them): nothing ran.
    Unchanged,
    /// The freshly loaded config was applied through the same live-apply a
    /// Settings save runs.
    Reloaded,
    /// The files changed but could not be loaded: the old config stays live
    /// (never a half-parsed apply).
    Failed {
        /// The live config files whose content differs from the applied set.
        files: Vec<&'static str>,
        /// The load error (the parser's message).
        error: String,
    },
}

impl ReloadOutcome {
    /// Whether the check found a change worth reporting (a reload or a
    /// failure) — `false` for an unchanged file set.
    pub fn changed(&self) -> bool {
        !matches!(self, ReloadOutcome::Unchanged)
    }

    /// Whether a reload ran and applied — the caller refreshes its model
    /// catalog on this.
    pub fn reloaded(&self) -> bool {
        matches!(self, ReloadOutcome::Reloaded)
    }

    /// The notice the window shows, or `None` when nothing changed.
    pub fn notice(&self) -> Option<ReloadNotice> {
        match self {
            ReloadOutcome::Unchanged => None,
            ReloadOutcome::Reloaded => Some(ReloadNotice {
                ok: true,
                message: RELOADED_NOTICE.to_string(),
            }),
            ReloadOutcome::Failed { files, error } => Some(ReloadNotice {
                ok: false,
                message: format!("Could not reload {}: {error}", notice_files(files)),
            }),
        }
    }
}

/// The toast one live-settings check produces, as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadNotice {
    /// `true` for an applied reload, `false` for a rejected one.
    pub ok: bool,
    /// The text to show.
    pub message: String,
}

/// The notice text after a live settings reload.
pub const RELOADED_NOTICE: &str = "Settings changed in another window or by hand; reloaded.";

/// The file list of a failure notice: the changed files, or "the settings"
/// when the check could not name any (a Setup with no baseline).
fn notice_files(files: &[&'static str]) -> String {
    if files.is_empty() {
        "the settings".to_string()
    } else {
        files.join(", ")
    }
}

/// The standalone setup + config handle (§5.8 :525-527) — a pure
/// config-dir handle in D1 (no engine state); the mutating surface
/// (D2+) grows on it, and `for_engine` (D4) attaches a live engine for
/// the apply-immediately legs.
#[derive(Debug, Clone)]
pub struct Setup {
    /// The resolved config dir (explicit / `$MNEMO_HOME` / `~/.mnemo`).
    config_dir: PathBuf,
    /// Where keys come from (D2, §5.8 :578-580) — `File` (`keys.toml`)
    /// is the default; `Env`/`InMemory` are host-managed READ sources
    /// (the write paths refuse them).
    key_source: KeySource,
    /// Where `keys.toml`'s keychain references resolve and keychain-held
    /// keys are written (plan 0e0f44ec): the cached OS keychain by default,
    /// a [`crate::config::MemoryKeychain`] in tests and bindings
    /// ([`Setup::with_secret_backend`]). Every config load and save of this
    /// Setup goes through it.
    secret_backend: SecretBackendHandle,
    /// The live-engine handles (D4, §5.8 :527) — `None` until
    /// [`Setup::for_engine`]; `patch_settings` applies through them.
    live: Option<LiveHandles>,
    /// The embedder status the install/select surface drives (D6) —
    /// fresh `Checking` (no live embedder yet); `for_engine` re-roots
    /// it to the brain's shared Arc.
    embedder_status_arc: Arc<std::sync::RwLock<EmbedderStatus>>,
    /// The fingerprint of the config files this Setup last loaded or applied
    /// ([`ConfigFingerprint`]) — [`Setup::reload_if_changed`]'s baseline.
    /// Shared across clones so a reload seen through the watcher's clone is
    /// the same baseline the owner sees.
    last_applied: Arc<std::sync::Mutex<Option<ConfigFingerprint>>>,
    /// Serialises every live-config change ([`Setup::patch_settings`],
    /// [`Setup::reload_if_changed`], [`Setup::refresh_live`],
    /// [`Setup::save_mcp_servers`]): each ends by
    /// swapping `live.config` and stamping its applied fingerprint, so two
    /// writers interleaving there could leave an OLDER config live or stamp
    /// state that was never applied.
    ///
    /// Process-global, keyed by the config dir (review finding reloadSaveRace):
    /// every settings IPC opens a FRESH Setup, so a per-Setup lock would never
    /// contend with the watcher's long-lived one. Every Setup this process
    /// opens on the same dir shares the same [`tokio::sync::Mutex`].
    apply_lock: Arc<tokio::sync::Mutex<()>>,
    /// A test-only checkpoint inside [`Setup::apply_live`] — see
    /// [`ApplyPause`].
    #[cfg(test)]
    apply_pause: Option<Arc<ApplyPause>>,
}

/// How long a synchronous live-config change ([`Setup::set_key_storage`])
/// waits for [`Setup::apply_lock`] before giving up.
const APPLY_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A config error as the text shown to the user: a `Config` error's own
/// message (written for the user), any other error's display.
fn user_message(error: crate::error::Error) -> String {
    match error {
        crate::error::Error::Config(message) => message,
        other => other.to_string(),
    }
}

/// The [`SecretBackend`] a [`Setup`] uses — a newtype so `Setup` keeps its
/// derived `Debug` (a backend prints as an opaque marker, never its items).
#[derive(Clone)]
struct SecretBackendHandle(Arc<dyn SecretBackend>);

impl fmt::Debug for SecretBackendHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBackend")
    }
}

/// A test-only gate that parks [`Setup::apply_live`] at its checkpoint: the
/// writer announces itself on `entered` and waits on `release`, so a test can
/// start a second live-config change while the first is mid-apply and prove
/// the apply mutex serialises them (review finding reloadSaveRace).
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct ApplyPause {
    /// One permit is granted as soon as a writer parks at the checkpoint.
    pub entered: Arc<tokio::sync::Semaphore>,
    /// The parked writer continues once the test grants a permit here.
    pub release: Arc<tokio::sync::Semaphore>,
}

#[cfg(test)]
impl ApplyPause {
    /// A fresh gate: the writer blocks until the test releases it.
    pub fn new() -> Self {
        Self {
            entered: Arc::new(tokio::sync::Semaphore::new(0)),
            release: Arc::new(tokio::sync::Semaphore::new(0)),
        }
    }
}

#[cfg(test)]
impl Default for ApplyPause {
    fn default() -> Self {
        Self::new()
    }
}

impl Setup {
    /// Open a Setup against a config dir (§5.8 :527): `None` resolves to
    /// `$MNEMO_HOME`/`~/.mnemo` — the ONE resolver the engine shares —
    /// and the dir is created when missing (`Config::load` tolerates
    /// absent files: a fresh install is a valid, if not-ready,
    /// install).
    pub fn open(config_dir: Option<PathBuf>) -> Result<Self, EngineError> {
        let config_dir = crate::config::resolve_config_dir(config_dir);
        std::fs::create_dir_all(&config_dir).map_err(|e| {
            EngineError::start_failed(format!(
                "cannot create config dir '{}': {e}",
                config_dir.display()
            ))
        })?;
        let embedder_status_arc =
            Arc::new(std::sync::RwLock::new(EmbedderStatus::Checking));
        // What is on disk right now is this Setup's applied baseline: a check
        // right after opening sees no change.
        let last_applied = Some(ConfigFingerprint::read(&config_dir));
        // The live-config apply lock is PROCESS-global, keyed by the config
        // dir (every settings IPC opens a fresh Setup; see apply_lock's doc).
        let apply_lock = crate::config::live_config_apply_lock(&config_dir);
        Ok(Self {
            config_dir,
            key_source: KeySource::default(),
            secret_backend: SecretBackendHandle(crate::config::keychain::default_backend()),
            live: None,
            embedder_status_arc,
            last_applied: Arc::new(std::sync::Mutex::new(last_applied)),
            apply_lock,
            #[cfg(test)]
            apply_pause: None,
        })
    }

    /// The resolved config dir this Setup targets.
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// Point this Setup at a different [`KeySource`] (§5.8 :578-580):
    /// `Env`/`InMemory` serve `has_api_key` reads without plaintext on
    /// disk — they are host-managed, so the write paths
    /// ([`Setup::set_api_key`], [`Setup::upsert_endpoint`]'s key)
    /// refuse; inject the keys at construction instead.
    pub fn with_key_source(mut self, source: KeySource) -> Self {
        self.key_source = source;
        self
    }

    /// Point this Setup at a different keychain backend (plan 0e0f44ec):
    /// every config load and save, [`Setup::set_api_key`],
    /// [`Setup::has_api_key`] and the key-storage switch then resolve and
    /// write keychain-held keys through `backend` instead of the OS
    /// keychain — a [`crate::config::MemoryKeychain`] for tests and bindings.
    pub fn with_secret_backend(mut self, backend: Arc<dyn SecretBackend>) -> Self {
        self.secret_backend = SecretBackendHandle(backend);
        self
    }

    /// The keychain backend this Setup loads and saves through.
    fn backend(&self) -> &dyn SecretBackend {
        &*self.secret_backend.0
    }

    /// Whether `endpoint`'s key is available through this Setup's
    /// [`KeySource`], with keychain references resolved through its backend.
    fn has_key(&self, keys_path: &Path, endpoint: &str) -> bool {
        self.key_source
            .has_key_with(keys_path, endpoint, self.backend())
    }

    /// Test seam: park [`Setup::apply_live`] at its checkpoint (see
    /// [`ApplyPause`]) so a test can interleave two live-config changes.
    #[cfg(test)]
    fn with_apply_pause(mut self, pause: Arc<ApplyPause>) -> Self {
        self.apply_pause = Some(pause);
        self
    }

    /// One endpoint's lean DTO — shared by [`Setup::endpoints`] and
    /// [`Setup::settings`].
    fn endpoint_dto(e: &crate::config::Endpoint, has_key: bool) -> EndpointDto {
        EndpointDto {
            name: e.name.clone(),
            kind: crate::config::kind_wire(e.kind).to_string(),
            base_url: e.base_url.clone(),
            models: e.models.iter().map(|m| m.id.clone()).collect(),
            max_context: e.max_context,
            max_output_tokens: e.max_output_tokens,
            max_concurrent: e.max_concurrent,
            multimodal: e.multimodal,
            supports_reasoning_effort: e.supports_reasoning_effort,
            reasoning_effort: e.reasoning_effort.clone(),
            workspace_id: e.workspace_id.clone(),
            has_api_key: has_key,
        }
    }

    /// The engine-relevant config (§5.8 :539, G9 §5.9.9) — every
    /// section EXCEPT the app-owned `[ui]` table (row 33: `Setup`
    /// exposes only `EngineConfig`).
    pub fn settings(&self) -> Result<EngineConfig, EngineError> {
        let config = self.load_config()?;
        let keys_path = self.config_dir.join("keys.toml");
        Ok(EngineConfig {
            general: config.general.general.clone(),
            models: config.general.models.clone(),
            context: config.general.context.clone(),
            trace: config.general.trace.clone(),
            memory: config.general.memory.clone(),
            shell_filter: config.general.shell_filter.clone(),
            endpoints: config
                .endpoints
                .iter()
                .map(|e| Self::endpoint_dto(e, self.has_key(&keys_path, &e.name)))
                .collect(),
        })
    }

    /// Attach a LIVE engine (§5.8 :527, job 4 D4) — the Arc handles its
    /// brain owns, Arc-cloned into this Setup — so
    /// [`Setup::patch_settings`] applies on the very next request
    /// instead of the next start. The Setup holds the shared Arcs,
    /// never the engine itself.
    pub fn for_engine(&self, engine: &crate::headless::Engine) -> Self {
        let brain = engine.brain();
        Self {
            config_dir: self.config_dir.clone(),
            key_source: self.key_source.clone(),
            secret_backend: self.secret_backend.clone(),
            embedder_status_arc: brain.embedder_status.clone(),
            last_applied: Arc::clone(&self.last_applied),
            apply_lock: Arc::clone(&self.apply_lock),
            #[cfg(test)]
            apply_pause: None,
            live: Some(LiveHandles {
                factory: brain.factory.clone(),
                memory_store: brain.own_memory_store.clone(),
                embedder_status: brain.embedder_status.clone(),
                model_resolver: brain.model_resolver.clone(),
                safety_mode: brain.safety_mode.clone(),
                trace: brain.trace.clone(),
                config: brain.config.clone(),
                // The brain wires the manager from global + project at
                // startup; the live-apply MCP leg replays that merge, so it
                // needs the same project file.
                mcp_project_file: Some(
                    engine
                        .workspace_root()
                        .join(".coding")
                        .join("mcp.toml"),
                ),
                // Every Setup for one engine shares the SAME chain head:
                // cloned from the brain, so concurrent Setups (a save
                // and a watcher reload) serialize their embedder builds
                // in apply order.
                embedder_rewire_chain: brain.embedder_rewire_chain.clone(),
            }),
        }
    }

    /// Validate + persist + LIVE-apply a settings patch (§5.8 :540) —
    /// the same rules the GUI's save path enforces
    /// (`validate_and_apply_settings_patch`), then the exact live-apply
    /// sequence: the safety mode → the moved rewire core (vision +
    /// embedder + the factory's live toggles) → the model resolver →
    /// the factory's core-operations/shell-filter handles → the trace
    /// limits → the brain's shared config. Without
    /// a live engine ([`Setup::open`], a first-run flow) only the
    /// persist happens. Effective on the next request.
    pub async fn patch_settings(&self, patch: SettingsSaveDto) -> Result<(), EngineError> {
        // One live-config change at a time: the save, the live apply and the
        // applied-fingerprint stamp are one unit (see [`Setup::apply_lock`]).
        let _apply = self.apply_lock.lock().await;
        let current = self.load_config()?;
        let new_config =
            crate::config::settings_dto::validate_and_apply_settings_patch(&current, &patch)
                .map_err(EngineError::start_failed)?;
        new_config
            .save_all_with(&self.config_dir, self.backend())
            .map_err(|e| EngineError::start_failed(e.to_string()))?;
        let Some(live) = &self.live else {
            // Nothing live to apply: the save alone is the whole effect.
            self.mark_applied(self.saved_fingerprint());
            return Ok(());
        };
        // The trace limits ride the patch only when it carries trace fields
        // (the GUI's contract); a live reload has no patch and applies both.
        let trace_limits =
            patch.trace_memory_budget_mb.is_some() || patch.trace_request_body_cap_kb.is_some();
        let pending_mcp_drop = self.apply_live(live, new_config, trace_limits).await;
        // This instance applied the save itself: the live-settings watcher
        // must not reload it a second time. The stamped fingerprint is the
        // writer's own record of the bytes it saved, never a fresh disk read
        // that a concurrent edit could have moved past.
        self.mark_applied(self.saved_fingerprint());
        // The connection drop awaits OUTSIDE the apply lock (review finding
        // mcpSwapUnderLock): the connections mutex can be held for up to
        // 300 s, and no Settings save may stall on it.
        drop(_apply);
        if let Some(manager) = pending_mcp_drop {
            manager.drop_connections().await;
        }
        Ok(())
    }

    /// The live-apply sequence a settings change runs on a live engine —
    /// shared by [`Setup::patch_settings`] and [`Setup::reload_if_changed`]:
    /// the safety mode → the moved rewire core (vision + embedder + the
    /// factory's live toggles) → the model resolver → the factory's
    /// core-operations/shell-filter handles → the trace limits → the MCP leg
    /// → the brain's shared config. Effective on the next request.
    ///
    /// `trace_limits` distinguishes the patch contract (the GUI sends the
    /// trace fields only when its trace page saved them) from a reload, which
    /// applies whatever the loaded file says.
    ///
    /// Returns the manager whose connection drop is pending when the apply
    /// changed the MCP server set (review findings reloadSkipsMcp +
    /// mcpListAtomic): the list push happens HERE — under the same apply
    /// lock and config guard as the config swap — and the caller awaits
    /// [`McpManager::drop_connections`] only AFTER releasing the apply lock
    /// (review finding mcpSwapUnderLock: the connections mutex can be held
    /// by a first-use tool call for up to 300 s).
    async fn apply_live(
        &self,
        live: &LiveHandles,
        new_config: Config,
        trace_limits: bool,
    ) -> Option<Arc<crate::mcp::McpManager>> {
        // Safety mode (the engine's approval gates read the flag per
        // request; the app additionally auto-resolves pending IPC
        // approvals — a headless engine has none parked by the GUI).
        *live.safety_mode.write().expect("safety mode lock poisoned") =
            new_config.general.general.safety;
        // Test seam (review finding reloadSaveRace): park after the first live
        // effect, while the apply mutex is held, so a test can start a second
        // writer and prove it waits.
        #[cfg(test)]
        if let Some(pause) = &self.apply_pause {
            pause.entered.add_permits(1);
            let _ = pause.release.acquire().await;
        }
        // The rewire core, split by pacing (review finding
        // rewireBlocksRuntime): the FAST factory leg — vision + the live
        // toggles — runs inline, order-coherent with the config swap
        // below; the SLOW embedder leg runs OFF the apply critical path
        // (the build can block for tens of seconds: the shared models
        // host's acquire — probe loops, the 30 s spawn-lock wait, the
        // spawn and its health wait — or the in-process ONNX load, a
        // first use possibly a download), on a blocking thread chained
        // after the last apply's build, so consecutive saves swap
        // embedders in save order. The re-embed future spawns on tokio
        // once the swap lands.
        let targets = crate::host::rewire::RewireTargets {
            factory: Some(live.factory.clone()),
            memory_store: live.memory_store.clone(),
            embedder_status: live.embedder_status.clone(),
            model_resolver: Some(live.model_resolver.clone()),
            // D6: the embedder cache derives from THIS Setup's config
            // dir — install isolation for custom-dir Setups.
            config_dir: Some(self.config_dir.clone()),
        };
        crate::host::rewire::rewire_vision_embedder(&targets, &new_config);
        self.spawn_embedder_rewire(live, targets, new_config.clone());
        // `[models]` overrides on the next request.
        crate::host::rewire::sync_model_resolver(Some(&live.model_resolver), &new_config);
        // The factory's shared tool handles.
        live.factory
            .set_core_operations(new_config.general.git.core_operations.clone());
        live.factory
            .set_shell_filter_config(new_config.general.shell_filter.clone());
        // The trace limits (retroactive budget; the cap from now on).
        if trace_limits {
            live.trace
                .set_memory_budget(new_config.general.trace.memory_budget_mb * 1024 * 1024);
            live.trace
                .set_request_body_cap(new_config.general.trace.request_body_cap_kb * 1024);
        }
        // The brain's shared config: every later spawn reads the reloaded
        // values. The MCP leg shares this critical section (review findings
        // reloadSkipsMcp + mcpListAtomic): when the server set changed, the
        // running manager gets the new list HERE — next to the config swap,
        // under the same apply lock and config guard — because config.mcp
        // alone changes nothing for built agents' tool groups, and a list
        // push outside the guard could interleave a concurrent save and leave
        // the manager different from the config.
        let mut pending_mcp_drop = None;
        {
            let mut config = live.config.lock().await;
            if config.mcp != new_config.mcp {
                if let Some(manager) = live.factory.mcp_manager() {
                    // The brain's startup wiring, replayed on a live apply
                    // (brain.rs:1136-1138): the manager's set is the global
                    // file merged with the project's `.coding/mcp.toml`
                    // overrides, so a reload never strips project servers.
                    // A missing/unparsable project file falls back to the
                    // global set alone — the reload must not fail over a
                    // file the engine tolerates at startup.
                    let project = match &live.mcp_project_file {
                        Some(path) => crate::config::mcp::load_or_default(path)
                            .unwrap_or_default(),
                        None => Vec::new(),
                    };
                    manager.set_servers(crate::config::mcp::merge_servers(
                        &new_config.mcp,
                        &project,
                    ));
                    pending_mcp_drop = Some(manager);
                }
            }
            *config = new_config;
        }
        pending_mcp_drop
    }

    /// The embedder half of a live apply, run OFF the apply critical
    /// path (review finding rewireBlocksRuntime): the embedder build —
    /// the shared models host's acquire (probe loops, the spawn-lock
    /// wait, the spawn and its health wait) or the in-process ONNX
    /// load, a first use possibly a download — runs on a blocking
    /// thread, so no Settings save or config-watcher reload stalls the
    /// apply mutex for it. `rewire::rewire_memory_embedder` is the
    /// work; this method owns its pacing and ordering.
    ///
    /// Consecutive saves must still swap embedders in SAVE order: each
    /// spawned task first awaits the chain head on [`LiveHandles`] —
    /// the last apply's still-running build — so an older config's
    /// embedder can never land after a newer save's. The head is taken
    /// and re-stored here, under the apply lock apply_live's callers
    /// hold, so the bookkeeping never interleaves.
    fn spawn_embedder_rewire(
        &self,
        live: &LiveHandles,
        targets: crate::host::rewire::RewireTargets,
        cfg: Config,
    ) {
        let previous = live
            .embedder_rewire_chain
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        // The re-embed pass holds the store: tracked in the host's register
        // so the engine's shutdown joins it like a consolidation.
        let background_tasks = live.factory.background_tasks();
        let head = tokio::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let reembed = tokio::task::spawn_blocking(move || {
                crate::host::rewire::rewire_memory_embedder(&targets, &cfg)
            })
            .await
            .ok()
            .flatten();
            if let Some(reembed) = reembed {
                background_tasks.register(tokio::spawn(reembed));
            }
        });
        *live
            .embedder_rewire_chain
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(head);
    }

    /// Record a fingerprint as this Setup's applied baseline — after a save
    /// (the writer's own record) and after a successful reload (the bytes it
    /// loaded). Never a fresh disk read at mark time: an edit landing between
    /// the load/apply and the mark would be stamped applied without ever being
    /// applied.
    fn mark_applied(&self, fingerprint: ConfigFingerprint) {
        *self.last_applied.lock().unwrap_or_else(|e| e.into_inner()) = Some(fingerprint);
    }

    /// The fingerprint this process last saved under the config dir — the
    /// writer's own record ([`crate::config::saved_fingerprint`]), which every
    /// in-process writer of a live file updates.
    fn saved_fingerprint(&self) -> ConfigFingerprint {
        crate::config::saved_fingerprint(&self.config_dir)
    }

    /// One live-settings check: when the four config files on disk
    /// ([`crate::config::CONFIG_FILE_NAMES`]) differ from what this Setup last
    /// applied, load them and apply them through the same live-apply sequence
    /// a Settings save runs ([`Setup::apply_live`]).
    ///
    /// - A file set whose fingerprint still matches the applied baseline is
    ///   unchanged: nothing runs. The same holds for a change set this
    ///   process itself wrote
    ///   ([`crate::config::disk_changes_are_own_writes`]) — the save already
    ///   applied its values live, so its file events reload nothing.
    /// - A load error (broken TOML, a half-written file) keeps the old config
    ///   live — never a half-parsed apply — and reports the changed file(s)
    ///   plus the error.
    ///
    /// A Setup without a live engine has nothing to apply and reports
    /// [`ReloadOutcome::Unchanged`].
    pub async fn reload_if_changed(&self) -> ReloadOutcome {
        // One live-config change at a time (see [`Setup::apply_lock`]): the
        // fingerprint read, the load, the live apply and the baseline stamp
        // are one unit, so a Settings save cannot interleave and leave an
        // older config live.
        let _apply = self.apply_lock.lock().await;
        // Fingerprint BEFORE the load: an edit landing in between makes the
        // next check reload once more (safe), while fingerprinting after the
        // load could stamp bytes as applied that never were.
        let disk = ConfigFingerprint::read(&self.config_dir);
        let baseline = *self.last_applied.lock().unwrap_or_else(|e| e.into_inner());
        if baseline == Some(disk) {
            return ReloadOutcome::Unchanged;
        }
        // This process's own save already applied its values live: the file
        // events it caused must not reload a second time. Only files this
        // process itself wrote can match — a file it never wrote never does,
        // so an external edit that landed before its first write still
        // reloads (review findings ownSaveWriters + seedAbsorbsEdit).
        let applied = baseline.unwrap_or_else(|| ConfigFingerprint::read(&self.config_dir));
        if crate::config::disk_changes_are_own_writes(&self.config_dir, &applied, &disk) {
            self.mark_applied(disk);
            return ReloadOutcome::Unchanged;
        }
        let files = match baseline {
            Some(baseline) => baseline.changed_files(&disk),
            // No baseline (a Setup built without one): name every file.
            None => crate::config::CONFIG_FILE_NAMES.to_vec(),
        };
        // A first-run Setup has no live pieces — nothing to reload.
        let Some(live) = &self.live else {
            return ReloadOutcome::Unchanged;
        };
        let new_config = match self.load_config() {
            Ok(config) => config,
            Err(error) => {
                return ReloadOutcome::Failed {
                    files,
                    error: error.to_string(),
                }
            }
        };
        // A reload applies the whole loaded file, trace limits included.
        let pending_mcp_drop = self.apply_live(live, new_config, true).await;
        self.mark_applied(disk);
        // The connection drop awaits OUTSIDE the apply lock (review finding
        // mcpSwapUnderLock): the connections mutex can be held for up to
        // 300 s, and no Settings save may stall on it.
        drop(_apply);
        if let Some(manager) = pending_mcp_drop {
            manager.drop_connections().await;
        }
        ReloadOutcome::Reloaded
    }

    /// The brain's LIVE config Arc — the shared config every later
    /// spawn re-reads, re-rooted here by [`Setup::for_engine`]. The
    /// last piece the startup fine-tune needs (`spawn_startup_finetune`
    /// — main.rs:844 passes `brain.config` today). Engine-backed only:
    /// `None` on a standalone Setup.
    pub fn live_config(&self) -> Option<Arc<tokio::sync::Mutex<Config>>> {
        self.live.as_ref().map(|live| Arc::clone(&live.config))
    }

    /// The curated embedding-model catalog, each entry flagged
    /// `installed` against THIS Setup's cache (`<config_dir>/models`,
    /// D6 — the global coupling died). Without the `embeddings`
    /// feature the catalog is empty (the deterministic hash embedder
    /// is the only one).
    pub fn embedding_models(&self) -> Vec<EmbeddingModelDto> {
        crate::host::embed_download::embedding_model_catalog(
            &crate::config::embedder_cache_dir(&self.config_dir),
        )
    }

    /// Download a bundled embedding model in the background (§5.8
    /// :543): progress streams as [`SetupEvent`]s tagged
    /// [`SetupStep::EmbedderModel`] — download fractions, then
    /// `Done`/`Failed`. The model lands in THIS Setup's cache
    /// (`<config_dir>/models`); the live embedder is swapped by the
    /// next settings save (the same split the GUI's Download button
    /// has — the rewire rebuilds from the on-disk model).
    #[cfg(feature = "embeddings")]
    pub fn install_embedding_model(
        &self,
        id: &str,
    ) -> Result<EventReceiver<SetupEvent>, EngineError> {
        let cache_dir = crate::config::embedder_cache_dir(&self.config_dir);
        let info = crate::host::embed_download::embedding_model_catalog(&cache_dir)
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| {
                EngineError::start_failed(format!("unknown embedding model '{id}'"))
            })?;
        let (tx, rx) = tokio::sync::broadcast::channel::<SetupEvent>(64);
        let sink: EmbedderStatusSink = Arc::new(move |s: &EmbedderStatus| {
            let _ = tx.send(Self::embedder_status_to_event(s, SetupStep::EmbedderModel));
        });
        crate::host::embed_download::spawn_download(
            Some(sink),
            Arc::clone(&self.embedder_status_arc),
            id.to_string(),
            info.size_mb,
            cache_dir,
            crate::host::embed_download::DownloadOutcome::StatusOnly,
        );
        Ok(EventReceiver { rx })
    }

    /// Without the ONNX runtime there is nothing to download — the
    /// deterministic hash embedder is the only one this build runs.
    #[cfg(not(feature = "embeddings"))]
    pub fn install_embedding_model(
        &self,
        id: &str,
    ) -> Result<EventReceiver<SetupEvent>, EngineError> {
        Err(EngineError::start_failed(format!(
            "the embeddings feature is required to download embedding models \
             (this build runs the deterministic hash embedder; '{id}' cannot install)"
        )))
    }

    /// Air-gapped install (§5.8 :544): copy an already-downloaded
    /// model tree from `dir` (the HuggingFace cache layout) into THIS
    /// Setup's cache. Plain fs — no network; works in every build.
    pub fn install_embedding_model_from(
        &self,
        id: &str,
        dir: &Path,
    ) -> Result<(), EngineError> {
        let cache_dir = crate::config::embedder_cache_dir(&self.config_dir);
        crate::host::embed_download::copy_model_from(dir, id, &cache_dir)
            .map(|_| ())
            .map_err(|e| EngineError::start_failed(format!("copying '{id}' failed: {e}")))
    }

    /// Select the embedding model (§5.8 :545): persist the choice +
    /// live-apply — the FULL settings pipeline (validate → persist →
    /// the rewire's embedder rebuild + re-embed + the resolver), the
    /// same one the GUI's save runs. `"hash"` is the explicit
    /// opt-out (keyword-only memory). An unknown id rejects before
    /// touching the config.
    pub async fn select_embedding_model(&self, id: &str) -> Result<(), EngineError> {
        let known = id.eq_ignore_ascii_case(crate::config::EMBEDDING_MODEL_SENTINEL_HASH)
            || self.embedding_models().iter().any(|m| m.id == id);
        if !known {
            return Err(EngineError::start_failed(format!(
                "unknown embedding model '{id}'"
            )));
        }
        let patch = SettingsSaveDto {
            bundled_embedding_model: Some(id.to_string()),
            ..SettingsSaveDto::default()
        };
        self.patch_settings(patch).await
    }

    /// The LIVE embedder status (§5.8 :546) — the brain's shared Arc
    /// when engine-backed, this Setup's own install/select pipeline
    /// otherwise.
    pub fn embedder_status(&self) -> EmbedderStatus {
        self.embedder_status_arc
            .read()
            .expect("embedder status lock poisoned")
            .clone()
    }

    /// Re-embed all memories with the CURRENT config's embedder
    /// (§5.8 :547) — the live-store swap the settings save performs,
    /// re-run without a config change (e.g. after an air-gapped install
    /// made the configured model loadable). Streams the status as
    /// [`SetupEvent`]s tagged [`SetupStep::EmbedderModel`]. Needs the
    /// live store — a standalone Setup rejects.
    #[cfg(feature = "embeddings")]
    pub async fn reembed(&self) -> Result<EventReceiver<SetupEvent>, EngineError> {
        let Some(live) = &self.live else {
            return Err(EngineError::start_failed(
                "no live engine attached — reembed needs the live memory store \
                 (call for_engine first)",
            ));
        };
        let Some(store) = live.memory_store.clone() else {
            return Err(EngineError::start_failed(
                "the attached engine runs without the memory store — reembed has \
                 nothing to swap",
            ));
        };
        let config = self.load_config()?;
        let status = Arc::clone(&self.embedder_status_arc);
        let cache_dir = crate::config::embedder_cache_dir(&self.config_dir);
        let (tx, rx) = tokio::sync::broadcast::channel::<SetupEvent>(64);
        let sink: EmbedderStatusSink = Arc::new(move |s: &EmbedderStatus| {
            let _ = tx.send(Self::embedder_status_to_event(s, SetupStep::EmbedderModel));
        });
        let task_sink = Arc::clone(&sink);
        // The install re-embeds with the store held: tracked in the host's
        // register so the engine's shutdown joins it.
        live.factory.background_tasks().register(tokio::spawn(async move {
            // The build flips the shared status itself (Ready or the
            // hash fallback); the install does the fingerprint check
            // + re-embed + swap — the settings save's sequence minus
            // the config change.
            let built = tokio::task::spawn_blocking(move || {
                crate::provider::client_factory::build_embedder(&config, &cache_dir, status)
            })
            .await;
            match built {
                Ok(embedder) => {
                    crate::host::embed_download::install_embedder(store, embedder).await;
                }
                Err(e) => {
                    eprintln!("error: the reembed build task panicked: {e}");
                    task_sink(&EmbedderStatus::Failed);
                }
            }
        }));
        Ok(EventReceiver { rx })
    }

    /// Without the ONNX runtime there is no re-embed to run — the hash
    /// embedder is the only one, and its vectors are already stored.
    #[cfg(not(feature = "embeddings"))]
    pub async fn reembed(&self) -> Result<EventReceiver<SetupEvent>, EngineError> {
        Err(EngineError::start_failed(
            "the embeddings feature is required to re-embed (this build runs the \
             deterministic hash embedder only)",
        ))
    }

    /// Set or clear the vision model (§5.8 :549): `Some` sets/replaces
    /// (`{ endpoint, model }`), `None` clears. Rides the full settings
    /// pipeline (validate → persist → the rewire's vision rebuild).
    pub async fn vision_model(&self, m: Option<VisionModelDto>) -> Result<(), EngineError> {
        let mut patch = SettingsSaveDto::default();
        match m {
            Some(vm) => patch.vision_model = Some(vm),
            None => patch.clear_vision_model = true,
        }
        self.patch_settings(patch).await
    }

    /// Map the embedder status onto the setup pipeline's event (§5.8
    /// :543/:547): the download fractions are `Progress`, `Ready` is
    /// terminal `Done`, `Failed` carries a description. The interim
    /// states (`Checking`/`Pulling`) surface as progress; the
    /// `Fallback` degradation as a failed step.
    #[cfg(feature = "embeddings")]
    fn embedder_status_to_event(s: &EmbedderStatus, step: SetupStep) -> SetupEvent {
        match s {
            EmbedderStatus::Ready => SetupEvent::Done { step },
            EmbedderStatus::Failed => SetupEvent::Failed {
                step,
                error: "the embedding model failed to load (see the config dir's \
                        models/ tree)"
                    .to_string(),
            },
            EmbedderStatus::Checking => SetupEvent::Progress {
                step,
                label: "checking the embedding model".to_string(),
                fraction: None,
            },
            EmbedderStatus::Pulling => SetupEvent::Progress {
                step,
                label: "pulling the embedding model".to_string(),
                fraction: None,
            },
            EmbedderStatus::Downloading { model, progress } => SetupEvent::Progress {
                step,
                label: format!("downloading {model}"),
                fraction: Some(*progress),
            },
            EmbedderStatus::Fallback => SetupEvent::Failed {
                step,
                error: "the embedder degraded to the hash fallback".to_string(),
            },
        }
    }

    /// §5.8 :556 — initialize a project directory at `root`: scaffold
    /// `.coding/` (plans + the shipped skills) + the kernel scaffold
    /// core's git-file entries + the root `agent.md` template, and
    /// (when `opts.register`) add the project to `projects.toml`.
    /// Idempotent: every piece is write-if-missing / merge-append, so a
    /// re-run only self-heals deleted artifacts.
    pub fn init_project(
        &self,
        root: &Path,
        opts: InitProjectOptions,
    ) -> Result<ProjectInfo, EngineError> {
        let fs = |e: std::io::Error| {
            EngineError::start_failed(format!("initializing the project failed: {e}"))
        };
        let coding_dir = root.join(".coding");
        std::fs::create_dir_all(&coding_dir).map_err(fs)?;
        std::fs::create_dir_all(coding_dir.join("plans")).map_err(fs)?;
        crate::project::skills_seed::seed_skills(&coding_dir.join("skills"))
            .map_err(|e| {
                EngineError::start_failed(format!("seeding the skills failed: {e}"))
            })?;
        crate::project::scaffold::seed_git_files(root).map_err(|e| {
            EngineError::start_failed(format!("seeding the git files failed: {e}"))
        })?;
        let agent_md = root.join("agent.md");
        if !agent_md.exists() {
            std::fs::write(&agent_md, crate::project::agent_md::DEFAULT_PROJECT_TEMPLATE)
                .map_err(fs)?;
        }
        let registered = if opts.register {
            let registry_path = self.config_dir.join("projects.toml");
            let mut registry =
                crate::config::ProjectRegistry::load_or_default(&registry_path).map_err(
                    |e| EngineError::start_failed(format!("loading projects.toml failed: {e}")),
                )?;
            let name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.display().to_string());
            registry.add(&name, &root.display().to_string());
            registry.save(&registry_path).map_err(|e| {
                EngineError::start_failed(format!("saving projects.toml failed: {e}"))
            })?;
            true
        } else {
            false
        };
        Ok(ProjectInfo {
            root: root.to_path_buf(),
            coding_dir,
            agent_md,
            registered,
        })
    }

    /// §5.8 :557 — read an agent.md constitution. `Scope::Global` maps to
    /// `<config_dir>/agent.md` (install isolation), `Scope::Project` to
    /// the project root's. A missing file reads as the empty string.
    pub fn agent_md(&self, scope: Scope) -> String {
        let path = match scope {
            Scope::Global => self.config_dir.join("agent.md"),
            Scope::Project(root) => root.join("agent.md"),
        };
        std::fs::read_to_string(&path).unwrap_or_default()
    }

    /// §5.8 :558 — write an agent.md constitution (creating the file;
    /// the parent must exist for a project scope — `init_project`
    /// creates it).
    pub async fn set_agent_md(&self, scope: Scope, text: String) -> Result<(), EngineError> {
        let path = match scope {
            Scope::Global => self.config_dir.join("agent.md"),
            Scope::Project(root) => root.join("agent.md"),
        };
        std::fs::write(&path, text).map_err(|e| {
            EngineError::start_failed(format!("writing {} failed: {e}", path.display()))
        })
    }

    /// §5.8 :559 — read a project's safety rules
    /// (`<project>/.coding/safety.toml`, the `ApproveViaApi` set). A
    /// missing file reads as the empty DTO; a malformed one degrades to
    /// empty (same best-effort letter as the agent's own loader — the
    /// live rules skip invalid entries rather than fail the session).
    pub async fn safety_rules(&self, project: &Path) -> SafetyRulesDto {
        let path = project.join(".coding").join("safety.toml");
        SafetyRulesDto {
            rules: crate::safety_rules::read_rules(&path)
                .unwrap_or_default()
                .into_iter()
                .map(|r| SafetyRuleDto {
                    tool: r.tool,
                    pattern: r.pattern,
                    kind: r.kind,
                })
                .collect(),
        }
    }

    /// §5.8 :560 — REPLACE a project's safety rules (writes
    /// `<project>/.coding/safety.toml` in the kernel's exact format; a
    /// live `SafetyRules` re-reads it on the next dispatch via the
    /// mtime check).
    pub async fn set_safety_rules(
        &self,
        project: &Path,
        rules: SafetyRulesDto,
    ) -> Result<(), EngineError> {
        let path = project.join(".coding").join("safety.toml");
        let entries: Vec<crate::safety_rules::RuleEntry> = rules
            .rules
            .into_iter()
            .map(|r| crate::safety_rules::RuleEntry {
                tool: r.tool,
                pattern: r.pattern,
                kind: r.kind,
            })
            .collect();
        crate::safety_rules::write_rules(&path, &entries).map_err(|e| {
            EngineError::start_failed(format!("writing the safety rules failed: {e}"))
        })
    }

    /// §5.8 :551 — list the configured MCP servers (the global file +
    /// the project's, when given), each tagged with its source, the
    /// project definition winning by name. A listing never fails —
    /// read errors degrade to the readable set.
    pub fn mcp_servers(&self, project: Option<&Path>) -> Vec<McpServerWire> {
        let global = self.config_dir.join("mcp.toml");
        let project_path = project.map(|p| p.join(".coding").join("mcp.toml"));
        crate::config::mcp::list_wires(&global, project_path.as_deref())
    }

    /// §5.8 :551 — save the MCP servers split by source (the exact core
    /// the GUI's save runs, moved lib-side): global entries to
    /// `<config_dir>/mcp.toml`, project entries to the project's
    /// `.coding/mcp.toml` (never materialized for a purely-global save),
    /// shadowed global twins restored. Live-apply when an engine is
    /// attached: the shared config's `mcp` field + the factory's manager
    /// swap (agents built after this save see the new set).
    pub async fn save_mcp_servers(
        &self,
        project: Option<&Path>,
        servers: Vec<McpServerWire>,
    ) -> Result<String, EngineError> {
        // One live-config change at a time (see [`Setup::apply_lock`]): the
        // file write and the live config swap are one unit, so a concurrent
        // reload cannot interleave and leave an older set live.
        let pending = {
            let _apply = self.apply_lock.lock().await;
            let global_path = self.config_dir.join("mcp.toml");
            let project_path = project.map(|p| p.join(".coding").join("mcp.toml"));
            let outcome =
                crate::config::mcp::save_split(&global_path, project_path.as_deref(), servers)
                    .map_err(|e| {
                        EngineError::start_failed(format!(
                            "saving the MCP servers failed: {e}"
                        ))
                    })?;
            let mut manager = None;
            if let Some(live) = &self.live {
                let mut config = live.config.lock().await;
                config.mcp = outcome.global;
                manager = live.factory.mcp_manager();
                // The list push shares the config swap's critical section
                // (review findings mcpListAtomic + reloadSkipsMcp): a save is
                // the one writer that owns both, so overlapping saves can
                // never leave the manager's list different from config.mcp.
                if let Some(manager) = &manager {
                    manager.set_servers(outcome.merged);
                }
            }
            manager
            // Both guards drop here, at the end of the block — before the
            // connection drop's await.
        };
        // The connection drop is the slow half — the connections mutex can
        // be held by a first-use tool call for up to 300 s — and awaits
        // OUTSIDE both guards (review finding mcpSwapUnderLock): no Settings
        // save, reload or brain-config reader may stall on it.
        if let Some(manager) = pending {
            manager.drop_connections().await;
        }
        Ok(
            "saved — servers apply to agents built after this save (a restart always picks them \
             up); use Test to verify a connection now"
                .into(),
        )
    }

    /// §5.8 :552 — connect to the named MCP server and list its tools
    /// (the 45 s budget the GUI's Test uses). With an engine attached the
    /// factory's LIVE manager answers; a standalone Setup builds a
    /// transient manager over the current global file.
    pub async fn test_mcp(&self, name: &str) -> Result<McpTestResult, EngineError> {
        let name = name.trim().to_string();
        let manager = match self.live.as_ref().and_then(|live| live.factory.mcp_manager()) {
            Some(manager) => manager,
            None => {
                let defs = crate::config::mcp::load_or_default(
                    &self.config_dir.join("mcp.toml"),
                )
                .map_err(|e| {
                    EngineError::start_failed(format!("reading the MCP config failed: {e}"))
                })?;
                std::sync::Arc::new(crate::mcp::McpManager::from_config(&defs))
            }
        };
        let fail = |msg: String| McpTestResult {
            ok: false,
            tool_count: 0,
            tool_names: Vec::new(),
            error: Some(msg),
        };
        match tokio::time::timeout(std::time::Duration::from_secs(45), manager.server_tools(&name))
            .await
        {
            Ok(Ok(tools)) => Ok(McpTestResult {
                ok: true,
                tool_count: tools.len(),
                tool_names: tools.iter().map(|t| t.name.clone()).collect(),
                error: None,
            }),
            Ok(Err(e)) => Ok(fail(e.to_string())),
            Err(_) => Ok(fail(
                "timed out after 45s connecting / listing tools — is the command on PATH and \
                 does the server start?"
                    .into(),
            )),
        }
    }

    /// §5.8 :552 — the live per-server status (connected, tool count, last
    /// error, restarts) from the attached engine's shared manager, sorted by
    /// name. A standalone Setup holds no connections, so the list is empty
    /// without a live engine.
    pub async fn mcp_statuses(&self) -> Vec<(String, crate::mcp::ServerStatus)> {
        match self.live.as_ref().and_then(|live| live.factory.mcp_manager()) {
            Some(manager) => manager.statuses().await,
            None => Vec::new(),
        }
    }

    /// Load the config for the endpoints group — one error mapping for
    /// every read.
    fn load_config(&self) -> Result<Config, EngineError> {
        Config::load_with(&self.config_dir, self.backend()).map_err(|e| {
            EngineError::start_failed(format!(
                "config load from '{}' failed: {e}",
                self.config_dir.display()
            ))
        })
    }

    /// The configured endpoints (§5.8 :533) with per-endpoint key
    /// availability — the lean [`EndpointDto`] wire.
    pub fn endpoints(&self) -> Result<Vec<EndpointDto>, EngineError> {
        let config = self.load_config()?;
        let keys_path = self.config_dir.join("keys.toml");
        Ok(config
            .endpoints
            .iter()
            .map(|e| Self::endpoint_dto(e, self.has_key(&keys_path, &e.name)))
            .collect())
    }

    /// Upsert one endpoint (§5.8 :534): the same lib validation the
    /// GUI's save path enforces (`validate_endpoint` + the SET
    /// re-validation — the default provider/model must still resolve),
    /// replace-or-append by name, then persist. `key`: `Some` stores
    /// the key alongside (the `File` source only); `None` PRESERVES
    /// the endpoint's existing key.
    pub fn upsert_endpoint(
        &self,
        dto: EndpointDto,
        key: Option<Secret>,
    ) -> Result<(), EngineError> {
        let endpoint = dto.into_endpoint().map_err(EngineError::start_failed)?;
        let current = self.load_config()?;

        // Preserve the set's order: replace-or-append by name.
        let mut built = current.endpoints.clone();
        match built.iter().position(|e| e.name == endpoint.name) {
            Some(i) => built[i] = endpoint.clone(),
            None => built.push(endpoint.clone()),
        }

        // The surviving endpoints' keys merged with the provided one
        // (apply_endpoints rebuilds the store keeping keys for
        // existing endpoints only), each with its location so a
        // keychain-held key stays in the keychain.
        let mut api_keys: HashMap<String, (String, KeyLocation)> = HashMap::new();
        for ep in &built {
            if let Some(entry) = current.keys.carry(&ep.name) {
                api_keys.insert(ep.name.clone(), entry);
            }
        }
        if let Some(secret) = &key {
            match &self.key_source {
                KeySource::File => {
                    api_keys.insert(
                        endpoint.name.clone(),
                        (
                            secret.expose().to_string(),
                            current.keys.insert_location(&endpoint.name),
                        ),
                    );
                }
                _ => {
                    return Err(EngineError::start_failed(
                        "storing a key requires the File key source — Env and InMemory \
                         sources are host-managed (inject keys at construction)",
                    ));
                }
            }
        }

        let default_provider = current.general.general.default_provider.clone();
        let default_model = current.general.general.default_model.clone();
        crate::config::patch::validate_endpoint_set(
            &built,
            default_provider.as_deref(),
            default_model.as_deref(),
            default_model.as_deref(),
        )
        .map_err(EngineError::start_failed)?;
        let new_config = crate::config::patch::apply_endpoints(
            &current,
            built,
            default_provider,
            default_model,
            &api_keys,
        );
        new_config
            .save_all_with(&self.config_dir, self.backend())
            .map_err(|e| EngineError::start_failed(e.to_string()))?;
        Ok(())
    }

    /// Remove one endpoint by name (§5.8 :534): its key drops with it
    /// (the rebuilt store keeps keys for surviving endpoints only).
    /// Refused when the default provider still references it (the SET
    /// re-validation).
    pub fn remove_endpoint(&self, name: &str) -> Result<(), EngineError> {
        let current = self.load_config()?;
        let built: Vec<crate::config::Endpoint> = current
            .endpoints
            .iter()
            .filter(|e| e.name != name)
            .cloned()
            .collect();
        if built.len() == current.endpoints.len() {
            return Err(EngineError::start_failed(format!(
                "endpoint '{name}' does not exist"
            )));
        }
        let mut api_keys: HashMap<String, (String, KeyLocation)> = HashMap::new();
        for ep in &built {
            if let Some(entry) = current.keys.carry(&ep.name) {
                api_keys.insert(ep.name.clone(), entry);
            }
        }
        let default_provider = current.general.general.default_provider.clone();
        let default_model = current.general.general.default_model.clone();
        crate::config::patch::validate_endpoint_set(
            &built,
            default_provider.as_deref(),
            default_model.as_deref(),
            default_model.as_deref(),
        )
        .map_err(EngineError::start_failed)?;
        let mut new_config = crate::config::patch::apply_endpoints(
            &current,
            built,
            default_provider,
            default_model,
            &api_keys,
        );
        // Prices no remaining endpoint needs go with the endpoint.
        let served: std::collections::HashSet<String> = new_config
            .endpoints
            .iter()
            .flat_map(|e| e.models.iter().map(|m| m.id.clone()))
            .collect();
        let gone: Vec<String> = current
            .endpoints
            .iter()
            .filter(|e| e.name == name)
            .flat_map(|e| e.models.iter().map(|m| m.id.clone()))
            .collect();
        new_config
            .pricing
            .retain(|p| !gone.contains(&p.model) || served.contains(&p.model));
        // Tier entries naming the endpoint drop with it.
        let tiers_path = self.config_dir.join("endpoints.toml");
        let old_tiers = crate::config::endpoints::load_tier_ladder(&tiers_path, None)
            .map_err(|e| EngineError::start_failed(e.to_string()))?;
        let mut tiers = old_tiers.clone();
        let prefix = format!("{name}/");
        for tier in &mut tiers.tiers {
            tier.models.retain(|s| !s.starts_with(&prefix));
        }
        if old_tiers.first_model("trivial").is_some()
            && tiers.first_model("trivial").is_none()
        {
            return Err(EngineError::start_failed(format!(
                "The trivial tier needs a model; give it another model before removing {name}"
            )));
        }
        new_config
            .save_all_with(&self.config_dir, self.backend())
            .map_err(|e| EngineError::start_failed(e.to_string()))?;
        if tiers != old_tiers {
            crate::config::endpoints::save_tier_ladder(&tiers_path, &tiers)
                .map_err(|e| EngineError::start_failed(e.to_string()))?;
        }
        Ok(())
    }

    /// Store an API key for an endpoint (§5.8 :535) — WRITE-ONLY: there
    /// is no getter (only [`Setup::has_api_key`]). The `File` source
    /// persists to `keys.toml` (atomic write + user-only permissions);
    /// `Env`/`InMemory` refuse (host-managed).
    ///
    /// The key goes where the endpoint's key already lives; a new one goes
    /// where the saved `[general] key_storage` says (the OS keychain only on
    /// Windows and macOS). A keychain-held key reaches `keys.toml` only as
    /// its `keychain:<endpoint>` reference.
    pub fn set_api_key(&self, endpoint_name: &str, secret: Secret) -> Result<(), EngineError> {
        match &self.key_source {
            KeySource::File => {
                let keys_path = self.config_dir.join("keys.toml");
                let mut store = KeyStore::load_with(&keys_path, self.backend())
                    .map_err(|e| EngineError::start_failed(e.to_string()))?;
                if self.key_storage()? == KeyStorage::Keychain
                    && crate::config::keychain_supported()
                {
                    store.set_default_location(KeyLocation::Keychain);
                }
                store.insert(endpoint_name.to_string(), secret.expose().to_string());
                store
                    .save_with(&keys_path, self.backend())
                    .map_err(|e| EngineError::start_failed(e.to_string()))?;
                Ok(())
            }
            _ => Err(EngineError::start_failed(
                "set_api_key requires the File key source — Env and InMemory sources are \
                 host-managed (inject keys at construction)",
            )),
        }
    }

    /// Whether a key is AVAILABLE for an endpoint (§5.8 :535) — never
    /// the value. Consults the [`KeySource`] (file/env/map); a keychain
    /// reference the keychain cannot answer counts as no key.
    pub fn has_api_key(&self, endpoint_name: &str) -> bool {
        self.has_key(&self.config_dir.join("keys.toml"), endpoint_name)
    }

    /// Where endpoint API keys are stored: the saved `[general]
    /// key_storage` (`file` when unset).
    pub fn key_storage(&self) -> Result<KeyStorage, EngineError> {
        let path = self.config_dir.join("config.toml");
        crate::config::GeneralConfig::load_or_default(&path)
            .map(|general| general.general.key_storage)
            .map_err(|e| {
                EngineError::start_failed(format!(
                    "config load from '{}' failed: {e}",
                    path.display()
                ))
            })
    }

    /// Switch where endpoint API keys are stored and move every endpoint key
    /// there (plan 0e0f44ec); returns how many keys moved. The MCP OAuth
    /// tokens stay in `keys.toml`.
    ///
    /// - The storage already saved: `Ok(0)`, nothing written.
    /// - `Keychain` on a platform without an OS keychain: refused with
    ///   exactly [`KEYCHAIN_UNSUPPORTED`].
    /// - `File` while keychain references cannot be read: refused, naming
    ///   them — their keys would be lost.
    /// - Otherwise the new place is written before the old one is cleared:
    ///   keychain items first, then the config files (one `save_all`, which
    ///   records them as this process's own write for the live-settings
    ///   watcher), then the keychain items the file no longer references.
    ///   A failure leaves every file unchanged and puts back the keychain
    ///   items it wrote.
    ///
    /// The switch is one live-config change ([`Setup::apply_lock`]) and holds
    /// the config write lock from its load to its save, so no other writer's
    /// change can land in between and be lost. It blocks the calling thread
    /// while it waits for either lock: from async code, call it through
    /// `spawn_blocking`.
    ///
    /// Error messages ([`EngineError::message`]) are meant for the user
    /// verbatim.
    pub fn set_key_storage(&self, storage: KeyStorage) -> Result<usize, EngineError> {
        let _apply = self.lock_apply_blocking()?;
        let update = crate::config::ConfigUpdate::begin(&self.config_dir)
            .map_err(|e| EngineError::start_failed(user_message(e)))?;
        let mut config = update.load(self.backend()).map_err(|e| {
            EngineError::start_failed(format!(
                "config load from '{}' failed: {e}",
                self.config_dir.display()
            ))
        })?;
        if config.general.general.key_storage == storage {
            return Ok(0);
        }
        if storage == KeyStorage::Keychain && !crate::config::keychain_supported() {
            return Err(EngineError::start_failed(KEYCHAIN_UNSUPPORTED));
        }
        let unresolved = config.keys.unresolved();
        if storage == KeyStorage::File && !unresolved.is_empty() {
            return Err(EngineError::start_failed(format!(
                "These keys are in the OS keychain but cannot be read: {}. Enter them again \
                 on the Endpoints page, then switch.",
                unresolved.join(", ")
            )));
        }
        config.general.general.key_storage = storage;
        let moved = config.keys.move_all_to(match storage {
            KeyStorage::File => KeyLocation::File,
            KeyStorage::Keychain => KeyLocation::Keychain,
        });
        update
            .save_all(&config, self.backend())
            .map_err(|e| EngineError::start_failed(user_message(e)))?;
        drop(update);
        // The same stamp a Settings save leaves: this Setup's baseline is
        // what it just wrote.
        self.mark_applied(self.saved_fingerprint());
        Ok(moved)
    }

    /// Take [`Setup::apply_lock`] from synchronous code, waiting up to
    /// [`APPLY_LOCK_WAIT`]. It polls: `blocking_lock` panics inside an async
    /// runtime, and a sync caller may be on one.
    fn lock_apply_blocking(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, EngineError> {
        let started = std::time::Instant::now();
        loop {
            if let Ok(guard) = self.apply_lock.try_lock() {
                return Ok(guard);
            }
            if started.elapsed() >= APPLY_LOCK_WAIT {
                return Err(EngineError::start_failed(
                    "Another settings change is still being applied. Try again in a moment.",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The endpoint names whose `keychain:` reference in `keys.toml` cannot
    /// be read (item deleted outside Mnemo, access denied, another OS),
    /// sorted. Those endpoints have no key until it is entered again. Empty
    /// when `keys.toml` cannot be read at all.
    pub fn unresolved_keychain_keys(&self) -> Vec<String> {
        KeyStore::load_with(&self.config_dir.join("keys.toml"), self.backend())
            .map(|store| store.unresolved())
            .unwrap_or_default()
    }

    /// Fetch the live model list for an endpoint (§5.8 :536) — the
    /// shared credential resolution (override args first, then the
    /// saved endpoint + `keys.toml` key, then the kind-aware env
    /// fallback, then `"dummy"`), then the kind-selected fetcher.
    /// Never writes config.
    pub async fn list_models(
        &self,
        endpoint_name: &str,
        base_url: Option<String>,
        api_key: Option<String>,
        kind: Option<String>,
    ) -> Result<Vec<crate::provider::models::ModelWithVision>, EngineError> {
        let config = self.load_config()?;
        let (base_url, api_key, kind) =
            crate::provider::models::resolve_endpoint_credentials(
                &config,
                endpoint_name,
                base_url,
                api_key,
                kind,
            )
            .map_err(EngineError::start_failed)?;
        crate::provider::models::fetch_by_kind(&kind, &base_url, &api_key)
            .await
            .map_err(|e| EngineError::start_failed(e.to_string()))
    }

    /// Probe an endpoint's `/models` (§5.8 :536): `true` when the probe
    /// returns a list — `false` on ANY error (the detail rides
    /// [`Setup::list_models`] when a diagnosis is needed).
    pub async fn test_endpoint(
        &self,
        endpoint_name: &str,
        base_url: Option<String>,
        api_key: Option<String>,
        kind: Option<String>,
    ) -> bool {
        self.list_models(endpoint_name, base_url, api_key, kind)
            .await
            .is_ok()
    }

    /// The readiness snapshot (§5.8 :562-571) for this config — and,
    /// when given, a workspace root's project facts. Pure fs + config
    /// reads; NO network calls (endpoints report `reachable: None`
    /// until `test_endpoint` (D2) probes one).
    pub fn status(&self, project: Option<&Path>) -> Result<SetupStatus, EngineError> {
        let config = self.load_config()?;
        Ok(Self::status_from_config(&self.config_dir, &config, project))
    }

    /// The shared status computation — the engine's start precondition
    /// passes its ALREADY-LOADED config (no double load); the public
    /// [`Setup::status`] re-loads from disk.
    pub(crate) fn status_from_config(
        config_dir: &Path,
        config: &Config,
        project: Option<&Path>,
    ) -> SetupStatus {
        let general = &config.general.general;

        let endpoints: Vec<EndpointReadiness> = config
            .endpoints
            .iter()
            .map(|e| EndpointReadiness {
                name: e.name.clone(),
                has_key: config.keys.get(&e.name).is_some(),
                reachable: None,
            })
            .collect();

        // The host rule (patch.rs's `validate_endpoint_set`): the
        // default provider's endpoint, else the first.
        let host = general
            .default_provider
            .as_deref()
            .and_then(|n| config.endpoints.iter().find(|e| e.name == n))
            .or_else(|| config.endpoints.first());

        let default_model = general.default_model.clone().filter(|m| !m.is_empty());

        // ready_to_run (§5.8 :563): the default model served by an
        // endpoint that has it, with a key when its kind needs one
        // (Local endpoints run keyless).
        let ready_to_run = match (&default_model, host) {
            (Some(model), Some(ep)) => {
                ep.has_model(model)
                    && (ep.kind == EndpointKind::Local || config.keys.get(&ep.name).is_some())
            }
            _ => false,
        };

        // The embedder leg (§5.8 :567) — the same sentinel filter the
        // engine applies (engine.rs's configured_embedding_model).
        let configured = general
            .bundled_embedding_model
            .clone()
            .filter(|m| !m.eq_ignore_ascii_case(crate::config::EMBEDDING_MODEL_SENTINEL_HASH));
        let cache_dir = crate::config::embedder_cache_dir(config_dir);
        #[cfg(feature = "embeddings")]
        let installed = configured
            .as_deref()
            .map(|id| crate::memory::embedder::is_model_installed(&cache_dir, id))
            .unwrap_or(false);
        #[cfg(not(feature = "embeddings"))]
        let installed = {
            // No ONNX runtime in this build: semantic search is
            // structurally unavailable — the hash fallback is the only
            // embedder.
            let _ = &cache_dir;
            false
        };
        let semantic = installed;
        let status = if configured.is_none() || installed {
            // No model configured: the deterministic hash embedder is
            // genuinely ready (keyword mode). Installed: the real one.
            EmbedderStatus::Ready
        } else {
            // Configured but missing from the cache — the engine
            // falls back to hash on start; the missing list carries
            // the install step.
            EmbedderStatus::Failed
        };

        let project = project.map(|root| ProjectReadiness {
            is_git_repo: root.join(".git").exists(),
            coding_dir: root.join(".coding").is_dir(),
            scaffolded: root.join(".coding").join("plans").is_dir(),
            agent_md: root.join("agent.md").is_file(),
            codegraph_indexed: root.join(".coding").join("codegraph.db").exists(),
        });

        // The ordered to-do list (§5.8 :570): the fatal leg first.
        let mut missing = Vec::new();
        if !ready_to_run {
            missing.push(SetupStep::DefaultModel);
        }
        if configured.is_some() && !installed {
            missing.push(SetupStep::EmbedderModel);
        }
        if let Some(p) = &project {
            if !p.scaffolded {
                missing.push(SetupStep::Project);
            }
        }

        SetupStatus {
            config_dir: config_dir.to_path_buf(),
            endpoints,
            default_model,
            ready_to_run,
            embedder: EmbedderReadiness {
                configured,
                installed,
                status,
                semantic,
            },
            project,
            missing,
        }
    }

    /// The `not_configured` message's missing list ("a; b; c").
    pub(crate) fn format_missing(missing: &[SetupStep]) -> String {
        missing
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::policy::PermissionPolicy;
    use crate::config::SafetyMode;
    use crate::headless::{Engine, EngineOptions, MemoryBackend};
    use crate::workspace::Workspace;

    /// The ready config the engine fixture needs (the sibling suites'
    /// `write_ready_config` twin — this suite is self-contained). The
    /// endpoint serves a SECOND model so the `default_model` patch
    /// has a visible live change to make.
    fn write_ready_config(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            "[general]\ndefault_provider = \"test\"\ndefault_model = \"test-model\"\nbundled_embedding_model = \"hash\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("endpoints.toml"),
            "[[endpoint]]\nname = \"test\"\nkind = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1/\"\nmodels = [\"test-model\", \"alt-model\"]\n",
        )
        .unwrap();
        std::fs::write(dir.join("keys.toml"), "[test]\napi_key = \"sk-test\"\n").unwrap();
    }

    /// D4's live-apply pin (§5.8 :540): `patch_settings` through a
    /// `for_engine` Setup flips the LIVE brain pieces — the safety flag
    /// + the shared config the next spawn reads — without a restart.
    #[tokio::test]
    async fn patch_settings_live_applies_through_for_engine() {
        let root = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        write_ready_config(cfg.path());
        let engine = Engine::start(EngineOptions {
            workspace: Workspace::new(root.path()),
            config_dir: Some(cfg.path().to_path_buf()),
            permissions: PermissionPolicy::OverridePermissions,
            memory: MemoryBackend::Sqlite { path: None },
            index_codegraph: false,
            require_git: false,
            auto_install_embedder: false,
        })
        .await
        .expect("a ready config starts");
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let patch = SettingsSaveDto {
            safety: Some("autonomous".into()),
            default_model: Some("alt-model".into()),
            ..Default::default()
        };
        setup.patch_settings(patch).await.expect("patch applies");
        // The LIVE safety flag flipped…
        assert_eq!(
            *engine.brain().safety_mode.read().expect("safety lock"),
            SafetyMode::Autonomous
        );
        // …and the shared config the next spawn reads carries the patch.
        let shared = engine.brain().config.lock().await;
        assert_eq!(
            shared.general.general.default_model.as_deref(),
            Some("alt-model")
        );
        drop(shared);
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding reloadSaveRace: a reload already mid-apply must not be
    /// overtaken by a Settings save. The apply mutex serialises them, so the
    /// final live config equals what is on disk — no older config wins, and no
    /// fingerprint is stamped for bytes that were never applied.
    #[tokio::test]
    async fn a_reload_and_a_save_are_serialised_so_disk_wins() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        // An external hand edit to reload.
        let mut text = std::fs::read_to_string(cfg.path().join("config.toml")).expect("fixture");
        text.push_str("\n[general.vision_model]\nendpoint = \"test\"\nmodel = \"hand-edit\"\n");
        std::fs::write(cfg.path().join("config.toml"), text).expect("hand edit");

        let pause = Arc::new(ApplyPause::new());
        let reload_setup = setup.clone().with_apply_pause(Arc::clone(&pause));
        let reload = tokio::spawn(async move { reload_setup.reload_if_changed().await });
        // Wait until the reload is parked INSIDE apply_live, holding the apply
        // mutex.
        let _entered = pause.entered.acquire().await.expect("the gate is open");

        // The save carries its OWN checkpoint: it announces itself there only
        // once it is inside apply_live, i.e. after it got the apply mutex.
        let save_pause = Arc::new(ApplyPause::new());
        let patch_setup = setup.clone().with_apply_pause(Arc::clone(&save_pause));
        let patch = tokio::spawn(async move {
            patch_setup
                .patch_settings(SettingsSaveDto {
                    safety: Some("autonomous".to_string()),
                    ..Default::default()
                })
                .await
        });
        // The save must WAIT for the reload's apply to finish: run it until it
        // can make no more progress, then it must be neither done nor inside
        // apply_live.
        settle().await;
        assert!(
            !patch.is_finished() && save_pause.entered.available_permits() == 0,
            "the save must wait for the in-flight reload"
        );
        pause.release.add_permits(1);
        let outcome = reload.await.expect("reload task");
        assert!(outcome.reloaded(), "{outcome:?}");
        // Positive proof the save ran only AFTER the reload: it now enters.
        let _save_entered = save_pause.entered.acquire().await.expect("the save enters");
        save_pause.release.add_permits(1);
        patch.await.expect("patch task").expect("the save applies");

        // The final live config equals what is on disk: the save (loaded from
        // the reloaded file) won, and nothing was stamped without applying.
        let on_disk = Config::load(cfg.path()).expect("reload the saved config");
        let live = engine.brain().config.lock().await.clone();
        assert_eq!(live.general.general.safety, on_disk.general.general.safety);
        assert_eq!(
            live.general.general.vision_model, on_disk.general.general.vision_model,
            "the hand edit survived the save"
        );
        assert_eq!(
            live.general
                .general
                .vision_model
                .as_ref()
                .map(|model| model.model.as_str()),
            Some("hand-edit"),
            "the hand edit is the live vision model"
        );
        // And a follow-up check is quiet: the stamped baseline matches disk.
        assert_eq!(setup.reload_if_changed().await, ReloadOutcome::Unchanged);
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding reloadSaveRace (delta audit F1/F2), through the
    /// production shape: every settings IPC opens a FRESH Setup
    /// (ipc.rs `settings_setup`), so the lock must be process-global — three
    /// SEPARATELY OPENED Setups on one config dir (one reloading, one saving
    /// via patch_settings, one via upsert_endpoint_detail) serialise on it,
    /// and the live config equals what is on disk at the end.
    #[tokio::test]
    async fn separately_opened_setups_serialise_and_disk_wins() {
        let (_root, cfg, engine) = ready_engine().await;
        let reloading = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let saving = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let upserting = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        // The external hand edit lands AFTER the Setups opened (each stamps
        // its baseline), exactly like a hand edit mid-session.
        let mut text = std::fs::read_to_string(cfg.path().join("config.toml")).expect("fixture");
        text.push_str("\n[general.vision_model]\nendpoint = \"test\"\nmodel = \"hand-edit\"\n");
        std::fs::write(cfg.path().join("config.toml"), text).expect("hand edit");

        let pause = Arc::new(ApplyPause::new());
        let reload_setup = reloading.with_apply_pause(Arc::clone(&pause));
        let reload = tokio::spawn(async move { reload_setup.reload_if_changed().await });
        // The reload is parked INSIDE apply_live, holding the process-global
        // apply lock.
        let _entered = pause.entered.acquire().await.expect("the gate is open");

        // The save has its own checkpoint: it fires only once the save is
        // inside apply_live, i.e. holds the apply lock. (An upsert re-publishes
        // through `refresh_live`, which has no checkpoint; it runs to the lock
        // wait below, and `settle` lets it make all the progress it can.)
        let save_pause = Arc::new(ApplyPause::new());
        let patch = {
            let saving = saving.clone().with_apply_pause(Arc::clone(&save_pause));
            tokio::spawn(async move {
                saving
                    .patch_settings(SettingsSaveDto {
                        safety: Some("autonomous".to_string()),
                        ..Default::default()
                    })
                    .await
            })
        };
        let upsert = {
            let upserting = upserting.clone();
            tokio::spawn(async move {
                let mut dto = upserting.endpoints_detail().expect("details").remove(0);
                dto.temperature = Some(0.7);
                upserting.upsert_endpoint_detail(dto, None).await
            })
        };
        // Neither a save nor an upsert on ANOTHER Setup may interleave with
        // the in-flight reload: both must wait for the apply lock.
        settle().await;
        assert!(
            !patch.is_finished() && save_pause.entered.available_permits() == 0,
            "a patch_settings on a fresh Setup must wait for the in-flight reload"
        );
        assert!(
            !upsert.is_finished(),
            "an upsert on a fresh Setup must wait for the in-flight reload"
        );
        pause.release.add_permits(1);
        assert!(reload.await.expect("reload task").reloaded());
        // Positive proof the save ran only after the reload: it now enters.
        let _save_entered = save_pause.entered.acquire().await.expect("the save enters");
        save_pause.release.add_permits(1);
        patch.await.expect("patch task").expect("the save applies");
        upsert.await.expect("upsert task").expect("the upsert applies");

        // The final live config equals what is on disk — every change is in
        // (the hand edit survived both saves) and nothing older won.
        let on_disk = Config::load(cfg.path()).expect("reload the saved config");
        let live = engine.brain().config.lock().await.clone();
        assert_eq!(live.general.general.safety, on_disk.general.general.safety);
        assert_eq!(live.general.general.safety, SafetyMode::Autonomous);
        assert_eq!(
            live.general.general.vision_model,
            on_disk.general.general.vision_model,
            "the hand edit survived both saves"
        );
        assert_eq!(
            live.general
                .general
                .vision_model
                .as_ref()
                .map(|model| model.model.as_str()),
            Some("hand-edit"),
            "the hand edit is the live vision model"
        );
        assert_eq!(
            live.endpoint("test").expect("endpoint").temperature,
            on_disk.endpoint("test").expect("endpoint").temperature,
            "the upsert's change is live"
        );
        assert_eq!(live.endpoint("test").expect("endpoint").temperature, Some(0.7));
        // A follow-up check on the saving Setup is quiet: the stamped
        // baseline matches disk.
        assert_eq!(saving.reload_if_changed().await, ReloadOutcome::Unchanged);
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding mcpSaveUnrecorded: `save_mcp_servers` writes `mcp.toml`
    /// through the MCP writer — an in-process save, so the watcher must not
    /// reload it (a false "changed in another window" toast + a full rewire,
    /// embedder rebuild included).
    #[tokio::test]
    async fn a_mcp_servers_save_is_not_reloaded() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let def: crate::config::mcp::McpServerDef = toml::from_str(
            "name = \"filesystem\"\ncommand = \"npx\"\nargs = [\"-y\", \"server\"]\n",
        )
        .expect("server def");
        setup
            .save_mcp_servers(
                None,
                vec![McpServerWire {
                    def,
                    source: crate::config::mcp::SOURCE_GLOBAL.to_string(),
                }],
            )
            .await
            .expect("the MCP save");
        assert_eq!(
            setup.reload_if_changed().await,
            ReloadOutcome::Unchanged,
            "save_mcp_servers is this instance's own save"
        );
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding mcpSwapUnderLock: the manager swap can wait on the
    /// connections mutex for a first-use tool call (up to 300 s across
    /// initialize + list_tools), so the MCP save must not hold the
    /// process-global apply lock — or the shared-config guard — across it:
    /// a Settings save on another Setup completes while the swap is still
    /// blocked.
    #[tokio::test]
    async fn an_mcp_save_does_not_stall_other_settings_saves() {
        let (_root, cfg, engine) = ready_engine_with_mcp().await;
        let saving = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let patching = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        // Hold the manager's connections mutex the way a first-use tool call
        // does, on a gate — the exact wait drop_connections blocks on.
        let manager = saving
            .live
            .as_ref()
            .and_then(|live| live.factory.mcp_manager())
            .expect("the fixture engine has an MCP manager");
        let held = Arc::new(tokio::sync::Semaphore::new(0));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let holder = {
            let manager = Arc::clone(&manager);
            let held = Arc::clone(&held);
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                manager.test_hold_connections(&held, &release).await;
            })
        };
        let _ = held.acquire().await; // the connections mutex is held

        // The MCP save: its file write + live config swap complete, but the
        // manager swap blocks on the connections mutex.
        let save = {
            let saving = saving.clone();
            tokio::spawn(async move { saving.save_mcp_servers(None, vec![]).await })
        };
        // set_servers emptied the list inside the save's locked unit — the
        // emptied list plus the unfinished task proves the save is past its
        // guarded unit and parked in the blocked drop_connections, not
        // before it.
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            while !manager.servers().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the save never reached the manager swap");
        assert!(
            manager.servers().is_empty(),
            "the save is parked inside the blocked manager swap"
        );
        assert!(!save.is_finished());

        // A Settings save on another Setup completes WHILE the swap is
        // blocked — the apply lock was released before the swap's await.
        let patch = {
            let patching = patching.clone();
            tokio::spawn(async move {
                patching
                    .patch_settings(SettingsSaveDto {
                        safety: Some("autonomous".to_string()),
                        ..Default::default()
                    })
                    .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(120), patch)
            .await
            .expect("a Settings save completes while the MCP swap is blocked")
            .expect("patch task")
            .expect("the patch applies");
        // And a brain-config reader is not stalled either — the
        // shared-config guard was released before the swap too.
        let _guard = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            engine.brain().config.lock(),
        )
        .await
        .expect("the shared-config guard is free while the swap is blocked");
        drop(_guard);

        // Release the gate: the save completes with its message.
        release.add_permits(1);
        holder.await.expect("the holder task ends");
        let message = tokio::time::timeout(std::time::Duration::from_secs(120), save)
            .await
            .expect("the MCP save completes once the gate opens")
            .expect("save task")
            .expect("the MCP save applies");
        assert!(!message.is_empty());
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding rewireBlocksRuntime: the embedder half of the
    /// rewire runs OFF the apply critical path — a slow models-host
    /// acquire must never stall a Settings save behind the apply
    /// mutex.
    #[cfg(feature = "embeddings")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_models_host_acquire_does_not_block_apply_live() {
        let (_root, cfg, engine) = ready_engine().await;
        // Hold the models-host spawn lock: every acquire now waits for
        // it (the holder signals once it HAS the lock, so the apply
        // cannot race ahead of it).
        let dir = crate::host::shared_service::service_dir(
            cfg.path(),
            crate::host::models_host::SERVICE_NAME,
        );
        std::fs::create_dir_all(&dir).expect("create the service dir");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let (locked, took) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _ = crate::host::shared_service::with_spawn_lock_wait(
                &dir,
                std::time::Duration::from_secs(60),
                |held| {
                    if held {
                        locked.send(()).expect("signal the lock is held");
                        let _ = gate.recv_timeout(std::time::Duration::from_secs(60));
                    }
                    Ok(())
                },
            );
        });
        took.recv_timeout(std::time::Duration::from_secs(5))
            .expect("the holder took the spawn lock");
        // A bundled model the catalog does not know: the background leg
        // waits on the lock above, and its eventual in-process fallback
        // fails fast in the catalog — this test can neither spawn a
        // host nor download a model. The apply runs on its own task
        // with its own Setup (the shape of a real settings IPC), so an
        // in-line acquire — the old code — parks the TASK and this
        // timeout still fires on a free worker.
        let applying = {
            let setup = Setup::open(Some(cfg.path().to_path_buf()))
                .expect("a fresh Setup for the apply")
                .for_engine(&engine);
            let live = setup.live.clone().expect("live handles");
            let mut new_config = setup.load_config().expect("the engine's config");
            new_config.general.general.bundled_embedding_model = Some("no-such-model".into());
            tokio::spawn(async move { setup.apply_live(&live, new_config, true).await })
        };
        let _pending_mcp = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            applying,
        )
        .await
        .expect("apply_live returned while the acquire still waited")
        .expect("the apply task ran");
        // Free the lock so the background leg can finish: the swap
        // lands (the unknown model parks the status on Failed — the
        // hash fallback the store keeps serving with).
        release.send(()).expect("release the spawn lock");
        holder.join().expect("the lock holder ends");
        let status = engine.brain().embedder_status.clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while *status.read().expect("embedder status lock")
            != crate::memory::embedder::EmbedderStatus::Failed
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the off-path embedder rewire never landed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding reloadSkipsMcp: a reload of `mcp.toml` must reach the
    /// RUNNING manager, not just `config.mcp` — a hand edit (or another
    /// instance's MCP save) changes nothing for built agents' tool groups
    /// otherwise, contradicting the live-settings contract.
    #[tokio::test]
    async fn a_mcp_hand_edit_reaches_the_manager() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        // A hand edit adds a server to mcp.toml (the fixture starts with
        // none — the manager is live with an empty list).
        std::fs::write(
            cfg.path().join("mcp.toml"),
            "[[server]]\nname = \"hand-added\"\ncommand = \"npx\"\nargs = [\"-y\"]\n",
        )
        .expect("hand edit");
        assert_eq!(
            setup.reload_if_changed().await,
            ReloadOutcome::Reloaded,
            "the mcp.toml edit must reload"
        );
        let live = engine.brain().config.lock().await;
        assert!(
            live.mcp.iter().any(|server| server.name == "hand-added"),
            "the edit reached the shared config"
        );
        drop(live);
        let manager = setup
            .live
            .as_ref()
            .and_then(|live| live.factory.mcp_manager())
            .expect("the engine has an MCP manager");
        assert!(
            manager.servers().iter().any(|server| server.name == "hand-added"),
            "the hand edit reached the RUNNING manager (the tool groups agents \
             are built with)"
        );
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding mcpListAtomic: overlapping MCP saves must end with the
    /// manager's list equal to `config.mcp` — the list push shares the
    /// config swap's critical section, so no scheduling window can leave
    /// them different.
    #[tokio::test]
    async fn overlapping_mcp_saves_keep_the_manager_list_equal_to_config() {
        let (_root, cfg, engine) = ready_engine_with_mcp().await;
        let a = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let b = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let single = |name: &str| {
            McpServerWire {
                def: toml::from_str(&format!(
                    "name = \"{name}\"\ncommand = \"npx\"\nargs = [\"-y\"]\n"
                ))
                .expect("server def"),
                source: crate::config::mcp::SOURCE_GLOBAL.to_string(),
            }
        };
        // Two saves with different sets, racing.
        let save_a = {
            let a = a.clone();
            tokio::spawn(async move { a.save_mcp_servers(None, vec![single("alpha")]).await })
        };
        let save_b = {
            let b = b.clone();
            tokio::spawn(async move { b.save_mcp_servers(None, vec![single("beta")]).await })
        };
        save_a.await.expect("save A task").expect("the first save applies");
        save_b.await.expect("save B task").expect("the second save applies");
        // The invariant: whichever save won, the manager's list equals the
        // shared config's set.
        let live = engine.brain().config.lock().await;
        let mut config_names: Vec<String> =
            live.mcp.iter().map(|server| server.name.clone()).collect();
        config_names.sort();
        drop(live);
        let manager = a
            .live
            .as_ref()
            .and_then(|live| live.factory.mcp_manager())
            .expect("the engine has an MCP manager");
        let mut manager_names: Vec<String> =
            manager.servers().iter().map(|server| server.name.clone()).collect();
        manager_names.sort();
        assert_eq!(
            manager_names, config_names,
            "overlapping saves must leave the manager's list equal to config.mcp"
        );
        // Whichever save ran last, its set is what BOTH the config and the
        // manager hold — exactly one winner, no divergence.
        assert_eq!(config_names.len(), 1);
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding seedAbsorbsEdit: an external edit that landed BEFORE
    /// this process's first own write must not be absorbed as an own save —
    /// the registry's never-written slots can never match disk, so the edit
    /// still reloads and applies.
    #[tokio::test]
    async fn an_external_edit_before_an_own_save_still_reloads() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        // 1. An external hand edit to config.toml.
        let mut text = std::fs::read_to_string(cfg.path().join("config.toml")).expect("fixture");
        text.push_str("\n[general.vision_model]\nendpoint = \"test\"\nmodel = \"hand-edit\"\n");
        std::fs::write(cfg.path().join("config.toml"), text).expect("hand edit");
        // 2. This process writes keys.toml (its own save, recorded) — the
        // first write must NOT stamp the other slots from disk.
        setup
            .set_api_key("test", Secret::new("sk-rotated"))
            .expect("the key save");
        // 3. The own write must not absorb the hand edit: it still reloads.
        assert_eq!(
            setup.reload_if_changed().await,
            ReloadOutcome::Reloaded,
            "the hand edit before the own save must still be applied"
        );
        let live = engine.brain().config.lock().await;
        assert_eq!(
            live.general
                .general
                .vision_model
                .as_ref()
                .map(|model| model.model.as_str()),
            Some("hand-edit"),
            "the hand edit was applied live"
        );
        assert_eq!(live.keys.get("test"), Some("sk-rotated"));
        drop(live);
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding ownSaveWriters: `set_tiers` writes `endpoints.toml`
    /// through the tier-ladder writer — an in-process save, so the watcher must
    /// not reload it (a false "changed in another window" toast + a full
    /// rewire, embedder rebuild included).
    #[tokio::test]
    async fn a_set_tiers_save_is_not_reloaded() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let mut tiers = setup.tiers().expect("tiers");
        // A valid ladder change the fixture can resolve.
        tiers.tiers[0].models = vec!["test/test-model".to_string()];
        setup.set_tiers(tiers).await.expect("the tiers save");
        assert_eq!(
            setup.reload_if_changed().await,
            ReloadOutcome::Unchanged,
            "set_tiers is this instance's own save"
        );
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding ownSaveWriters: `set_api_key` writes `keys.toml` through
    /// `KeyStore::save` — same rule.
    #[tokio::test]
    async fn a_set_api_key_save_is_not_reloaded() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        setup
            .set_api_key("test", Secret::new("sk-rotated"))
            .expect("the key save");
        assert_eq!(
            setup.reload_if_changed().await,
            ReloadOutcome::Unchanged,
            "set_api_key is this instance's own save"
        );
        engine.shutdown().await.expect("shutdown");
    }

    /// Review finding ownSaveWriters: the MCP OAuth token store writes
    /// `keys.toml` on every refresh — a background write, never a reload.
    #[tokio::test]
    async fn an_mcp_token_store_save_is_not_reloaded() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let store = crate::mcp::oauth::McpTokenStore::new(cfg.path().join("keys.toml"));
        store
            .store(
                "server",
                &crate::mcp::oauth::OAuthTokens {
                    access_token: "tok".to_string(),
                    ..Default::default()
                },
            )
            .expect("the token write");
        assert_eq!(
            setup.reload_if_changed().await,
            ReloadOutcome::Unchanged,
            "an OAuth token refresh is this instance's own save"
        );
        engine.shutdown().await.expect("shutdown");
    }

    /// A ready engine over fresh temp dirs: the config fixture answers
    /// [`Setup::open`] and the engine starts offline (the `"hash"` embedder).
    /// The caller keeps both `TempDir`s alive for the engine's lifetime.
    /// Run every other task on this (current-thread) test runtime until each
    /// has made all the progress it can: a bounded number of scheduler turns,
    /// not a wall-clock wait. A task parked on a lock stays parked.
    async fn settle() {
        for _ in 0..500 {
            tokio::task::yield_now().await;
        }
    }

    async fn ready_engine() -> (tempfile::TempDir, tempfile::TempDir, Engine) {
        let root = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        write_ready_config(cfg.path());
        let engine = Engine::start(EngineOptions {
            workspace: Workspace::new(root.path()),
            config_dir: Some(cfg.path().to_path_buf()),
            permissions: PermissionPolicy::OverridePermissions,
            memory: MemoryBackend::Sqlite { path: None },
            index_codegraph: false,
            require_git: false,
            auto_install_embedder: false,
        })
        .await
        .expect("a ready config starts");
        (root, cfg, engine)
    }

    /// A ready engine over fresh temp dirs WITH one configured MCP server —
    /// the brain wires a live `McpManager` (brain.rs:1138) so the save path
    /// has a manager to swap. The server is never connected: the manager is
    /// inert until a tool call first uses it, so the fixture is offline.
    async fn ready_engine_with_mcp() -> (tempfile::TempDir, tempfile::TempDir, Engine) {
        let root = tempfile::tempdir().unwrap();
        let cfg = tempfile::tempdir().unwrap();
        write_ready_config(cfg.path());
        std::fs::write(
            cfg.path().join("mcp.toml"),
            "[[server]]\nname = \"filesystem\"\ncommand = \"npx\"\nargs = [\"-y\", \"server\"]\n",
        )
        .unwrap();
        let engine = Engine::start(EngineOptions {
            workspace: Workspace::new(root.path()),
            config_dir: Some(cfg.path().to_path_buf()),
            permissions: PermissionPolicy::OverridePermissions,
            memory: MemoryBackend::Sqlite { path: None },
            index_codegraph: false,
            require_git: false,
            auto_install_embedder: false,
        })
        .await
        .expect("a ready config starts");
        (root, cfg, engine)
    }

    /// Live settings (plan d3336a8a step 6): a hand edit of `config.toml` — no
    /// Settings save in this process — reloads through the same live-apply,
    /// rebuilds the vision client and swaps the brain's shared config.
    #[tokio::test]
    async fn external_edit_reloads_and_rewires_vision() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let factory = Arc::clone(&engine.brain().factory);
        assert!(
            !factory.vision_slot().is_configured(),
            "the fixture has no vision fallback"
        );
        // A hand edit in an editor: add the vision fallback model.
        let mut text = std::fs::read_to_string(cfg.path().join("config.toml")).expect("fixture");
        text.push_str("\n[general.vision_model]\nendpoint = \"test\"\nmodel = \"alt-model\"\n");
        std::fs::write(cfg.path().join("config.toml"), text).expect("hand edit");

        let outcome = setup.reload_if_changed().await;
        assert_eq!(
            outcome,
            ReloadOutcome::Reloaded,
            "the hand edit must reload"
        );
        // The live vision slot was rebuilt from the reloaded config…
        assert!(
            factory.vision_slot().is_configured(),
            "the rewire installed the vision fallback"
        );
        // …and the brain's shared config (the next spawn's) carries it.
        assert_eq!(
            engine
                .brain()
                .config
                .lock()
                .await
                .general
                .general
                .vision_model,
            Some(crate::config::VisionModel {
                endpoint: "test".to_string(),
                model: "alt-model".to_string(),
            })
        );
        assert_eq!(
            outcome.notice().expect("a change is reported"),
            ReloadNotice {
                ok: true,
                message: RELOADED_NOTICE.to_string()
            }
        );
        engine.shutdown().await.expect("shutdown");
    }

    /// An instance's OWN save must not reload a second time: the save records
    /// the fingerprint it wrote (process-wide) and its Setup's baseline, so the
    /// watcher's immediate check sees nothing new — no toast, no re-apply.
    #[tokio::test]
    async fn own_save_does_not_reload_twice() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        setup
            .patch_settings(SettingsSaveDto {
                safety: Some("autonomous".to_string()),
                ..Default::default()
            })
            .await
            .expect("patch applies");
        assert_eq!(
            crate::config::saved_fingerprint(cfg.path()),
            ConfigFingerprint::read(cfg.path()),
            "the save must record the fingerprint it wrote"
        );
        assert_eq!(
            setup.reload_if_changed().await,
            ReloadOutcome::Unchanged,
            "this instance's own save must not reload again"
        );
        // A second check stays quiet too — a stray event cannot ping-pong.
        assert_eq!(setup.reload_if_changed().await, ReloadOutcome::Unchanged);
        engine.shutdown().await.expect("shutdown");
    }

    /// A broken hand edit keeps the old config live (never a half-parsed
    /// apply) and reports the changed file plus the parser's error.
    #[tokio::test]
    async fn broken_toml_keeps_old_config() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let before = engine
            .brain()
            .config
            .lock()
            .await
            .general
            .general
            .default_model
            .clone();
        std::fs::write(
            cfg.path().join("config.toml"),
            "[general\ndefault_model = = 3\n",
        )
        .expect("broken hand edit");

        let outcome = setup.reload_if_changed().await;
        let ReloadOutcome::Failed { files, error } = &outcome else {
            panic!("a broken config must fail the reload, got {outcome:?}");
        };
        assert_eq!(files, &["config.toml"], "the toast names the changed file");
        assert!(!error.is_empty(), "the parser's message is reported");
        // The OLD config is still live — nothing was half-applied.
        assert_eq!(
            engine
                .brain()
                .config
                .lock()
                .await
                .general
                .general
                .default_model,
            before,
            "a failed reload never swaps the live config"
        );
        let notice = outcome.notice().expect("a failure is reported");
        assert!(!notice.ok);
        assert!(
            notice.message.contains("config.toml") && notice.message.contains(error.as_str()),
            "the notice names the file and the error: {}",
            notice.message
        );
        engine.shutdown().await.expect("shutdown");
    }

    /// A hand edit of `keys.toml` reloads: the rotated key reaches the brain's
    /// shared config (the next spawn's key store).
    #[tokio::test]
    async fn keys_change_reloads() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        std::fs::write(cfg.path().join("keys.toml"), "[test]\napi_key = \"sk-rotated\"\n")
            .expect("key rotation");

        let outcome = setup.reload_if_changed().await;
        assert_eq!(
            outcome,
            ReloadOutcome::Reloaded,
            "a keys-only edit must reload"
        );
        assert_eq!(
            engine.brain().config.lock().await.keys.get("test"),
            Some("sk-rotated"),
            "the rotated key is live"
        );
        engine.shutdown().await.expect("shutdown");
    }

    /// A plain reload reports `Reloaded` with the generic message: the Laya
    /// restart notice went with the classifier's runtime leg, so nothing in
    /// the notice names it any more.
    #[tokio::test]
    async fn reload_outcome_reloaded_carries_no_laya_notice() {
        let (_root, cfg, engine) = ready_engine().await;
        let setup = Setup::open(Some(cfg.path().to_path_buf()))
            .expect("open")
            .for_engine(&engine);
        let mut text = std::fs::read_to_string(cfg.path().join("config.toml")).expect("read");
        text.push_str("\n[general.ui]\ntheme = \"dark\"\n");
        std::fs::write(cfg.path().join("config.toml"), text).expect("hand edit");

        let outcome = setup.reload_if_changed().await;
        assert_eq!(outcome, ReloadOutcome::Reloaded, "a config edit must reload");
        assert!(outcome.reloaded(), "the reload counts as a change");
        let notice = outcome.notice().expect("a change is reported");
        assert_eq!(
            notice.message, RELOADED_NOTICE,
            "the generic reload message, verbatim"
        );
        assert!(
            !notice.message.to_lowercase().contains("laya"),
            "the notice names nothing that was removed: {}",
            notice.message
        );
        engine.shutdown().await.expect("shutdown");
    }

    // ── Key storage (plan 0e0f44ec). Every test runs on a MemoryKeychain
    // through `with_secret_backend`: none touches the real OS keychain.

    use crate::config::MemoryKeychain;

    const KEYS_IN_FILE: &str = "[a]\napi_key = \"sk-secret-a\"\n\n[b]\napi_key = \"sk-secret-b\"\n\n\
                                [mcp-fs]\napi_key = \"tok\"\n";

    /// A config dir with endpoints `a` and `b`, the given `[general]` extra
    /// line and keys.toml, opened on `backend`.
    fn key_storage_fixture(
        general_extra: &str,
        keys: &str,
        backend: Arc<MemoryKeychain>,
    ) -> (tempfile::TempDir, Setup) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            format!(
                "[general]\ndefault_provider = \"a\"\ndefault_model = \"m\"\n\
                 bundled_embedding_model = \"hash\"\n{general_extra}"
            ),
        )
        .unwrap();
        let endpoint = |name: &str| {
            format!(
                "[[endpoint]]\nname = \"{name}\"\nkind = \"openai\"\n\
                 base_url = \"http://127.0.0.1:9/v1/\"\nmodels = [\"m\"]\n\n"
            )
        };
        std::fs::write(
            dir.path().join("endpoints.toml"),
            [endpoint("a"), endpoint("b")].concat(),
        )
        .unwrap();
        std::fs::write(dir.path().join("keys.toml"), keys).unwrap();
        let setup = Setup::open(Some(dir.path().to_path_buf()))
            .unwrap()
            .with_secret_backend(backend);
        (dir, setup)
    }

    fn read(dir: &tempfile::TempDir, name: &str) -> String {
        std::fs::read_to_string(dir.path().join(name)).unwrap()
    }

    #[test]
    fn set_key_storage_moves_keys_both_ways() {
        if !crate::config::keychain_supported() {
            // Covered by set_key_storage_keychain_is_refused_where_unsupported.
            return;
        }
        let backend = Arc::new(MemoryKeychain::new());
        let (dir, setup) = key_storage_fixture("", KEYS_IN_FILE, backend.clone());
        assert_eq!(setup.key_storage().unwrap(), KeyStorage::File);

        // File → keychain: the backend holds the values, keys.toml only the
        // references (the MCP token stays in the file).
        assert_eq!(setup.set_key_storage(KeyStorage::Keychain).unwrap(), 2);
        let keys = read(&dir, "keys.toml");
        assert!(!keys.contains("sk-secret"), "{keys}");
        assert!(keys.contains("[a]\napi_key = \"keychain:a\""), "{keys}");
        assert!(keys.contains("[b]\napi_key = \"keychain:b\""), "{keys}");
        assert!(keys.contains("[mcp-fs]\napi_key = \"tok\""), "{keys}");
        assert_eq!(backend.accounts(), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(backend.stored("a").as_deref(), Some("sk-secret-a"));
        assert_eq!(backend.stored("b").as_deref(), Some("sk-secret-b"));
        assert!(read(&dir, "config.toml").contains("key_storage = \"keychain\""));
        assert_eq!(setup.key_storage().unwrap(), KeyStorage::Keychain);
        // Requests still authenticate: the loaded config resolves the keys.
        let config = setup.load_config().unwrap();
        assert_eq!(config.key_for("a"), Some("sk-secret-a"));
        assert!(setup.has_api_key("a") && setup.has_api_key("b"));
        assert!(setup.unresolved_keychain_keys().is_empty());

        // The saved storage again: nothing moves, nothing is written.
        let (keys_before, config_before) = (read(&dir, "keys.toml"), read(&dir, "config.toml"));
        assert_eq!(setup.set_key_storage(KeyStorage::Keychain).unwrap(), 0);
        assert_eq!(read(&dir, "keys.toml"), keys_before);
        assert_eq!(read(&dir, "config.toml"), config_before);

        // Keychain → file: plain text again, the keychain emptied.
        assert_eq!(setup.set_key_storage(KeyStorage::File).unwrap(), 2);
        assert_eq!(read(&dir, "keys.toml"), KEYS_IN_FILE);
        assert!(backend.accounts().is_empty());
        assert!(!read(&dir, "config.toml").contains("key_storage"));
        assert_eq!(setup.key_storage().unwrap(), KeyStorage::File);
        assert!(setup.has_api_key("a") && setup.has_api_key("b"));
    }

    #[test]
    fn set_key_storage_refuses_file_with_unresolved_refs() {
        let backend = Arc::new(MemoryKeychain::with_items([("a", "sk-secret-a")]));
        let (dir, setup) = key_storage_fixture(
            "key_storage = \"keychain\"\n",
            "[a]\napi_key = \"keychain:a\"\n\n[b]\napi_key = \"keychain:b\"\n",
            backend.clone(),
        );
        assert_eq!(setup.unresolved_keychain_keys(), vec!["b".to_string()]);
        assert!(setup.has_api_key("a"));
        assert!(!setup.has_api_key("b"), "an unreadable reference is no key");

        let (keys_before, config_before) = (read(&dir, "keys.toml"), read(&dir, "config.toml"));
        let error = setup.set_key_storage(KeyStorage::File).unwrap_err();
        assert_eq!(
            error.message(),
            "These keys are in the OS keychain but cannot be read: b. Enter them again on \
             the Endpoints page, then switch."
        );
        assert_eq!(read(&dir, "keys.toml"), keys_before, "nothing was written");
        assert_eq!(read(&dir, "config.toml"), config_before);
        assert_eq!(backend.accounts(), vec!["a".to_string()]);

        // Entering the key again resolves the reference — in the keychain
        // where there is one, else in the file (a keychain write there would
        // fail every time); then the switch goes through.
        setup
            .set_api_key("b", Secret::new("sk-secret-b"))
            .unwrap();
        assert!(setup.unresolved_keychain_keys().is_empty());
        let keys = read(&dir, "keys.toml");
        if crate::config::keychain_supported() {
            assert!(keys.contains("[b]\napi_key = \"keychain:b\""), "{keys}");
            assert!(!keys.contains("sk-secret"), "{keys}");
            assert_eq!(setup.set_key_storage(KeyStorage::File).unwrap(), 2);
        } else {
            assert!(keys.contains("[b]\napi_key = \"sk-secret-b\""), "{keys}");
            assert_eq!(setup.set_key_storage(KeyStorage::File).unwrap(), 1);
        }
        let keys = read(&dir, "keys.toml");
        assert!(keys.contains("[a]\napi_key = \"sk-secret-a\""), "{keys}");
        assert!(keys.contains("[b]\napi_key = \"sk-secret-b\""), "{keys}");
        assert!(backend.accounts().is_empty());
    }

    /// The switch is one live-config change: it waits for a change in flight
    /// (here: the apply lock held by the test) and writes nothing until that
    /// one is done.
    #[test]
    fn set_key_storage_waits_for_the_apply_lock() {
        let supported = crate::config::keychain_supported();
        let backend = Arc::new(MemoryKeychain::new());
        let (dir, setup) = key_storage_fixture("", KEYS_IN_FILE, backend);
        let held = setup.apply_lock.clone();
        let guard = held.try_lock().unwrap();
        let switch = {
            let setup = setup.clone();
            let target = if supported {
                KeyStorage::Keychain
            } else {
                KeyStorage::File
            };
            std::thread::spawn(move || setup.set_key_storage(target))
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!switch.is_finished(), "the switch waits for the apply lock");
        assert_eq!(read(&dir, "keys.toml"), KEYS_IN_FILE, "nothing written yet");
        drop(guard);
        let moved = switch.join().unwrap().unwrap();
        assert_eq!(moved, if supported { 2 } else { 0 });
    }

    #[test]
    fn set_api_key_in_keychain_mode_writes_no_plaintext() {
        if !crate::config::keychain_supported() {
            // Keychain mode is never the default for new keys there.
            return;
        }
        let backend = Arc::new(MemoryKeychain::with_items([("a", "sk-secret-a")]));
        let (dir, setup) = key_storage_fixture(
            "key_storage = \"keychain\"\n",
            "[a]\napi_key = \"keychain:a\"\n\n[mcp-fs]\napi_key = \"tok\"\n",
            backend.clone(),
        );
        // A new key and a rotated one.
        setup.set_api_key("b", Secret::new("sk-secret-new")).unwrap();
        setup
            .set_api_key("a", Secret::new("sk-secret-rotated"))
            .unwrap();
        let keys = read(&dir, "keys.toml");
        assert!(!keys.contains("sk-secret"), "{keys}");
        assert!(keys.contains("[a]\napi_key = \"keychain:a\""), "{keys}");
        assert!(keys.contains("[b]\napi_key = \"keychain:b\""), "{keys}");
        assert!(keys.contains("[mcp-fs]\napi_key = \"tok\""), "{keys}");
        assert_eq!(backend.stored("a").as_deref(), Some("sk-secret-rotated"));
        assert_eq!(backend.stored("b").as_deref(), Some("sk-secret-new"));
        assert!(setup.has_api_key("b"));

        // An endpoint save (here: removing `b`) keeps `a` in the keychain
        // and clears `b`'s item after the file drops it.
        setup.remove_endpoint("b").unwrap();
        let keys = read(&dir, "keys.toml");
        assert!(!keys.contains("sk-secret"), "{keys}");
        assert!(keys.contains("[a]\napi_key = \"keychain:a\""), "{keys}");
        assert!(!keys.contains("[b]"), "{keys}");
        assert_eq!(backend.accounts(), vec!["a".to_string()]);
    }

    #[test]
    fn set_key_storage_keychain_is_refused_where_unsupported() {
        if crate::config::keychain_supported() {
            // Covered by set_key_storage_moves_keys_both_ways.
            return;
        }
        let backend = Arc::new(MemoryKeychain::new());
        let (dir, setup) = key_storage_fixture("", KEYS_IN_FILE, backend.clone());
        let error = setup.set_key_storage(KeyStorage::Keychain).unwrap_err();
        assert_eq!(
            error.message(),
            "The OS keychain is only available on Windows and macOS."
        );
        assert_eq!(read(&dir, "keys.toml"), KEYS_IN_FILE);
        assert!(!read(&dir, "config.toml").contains("key_storage"));
        assert!(backend.accounts().is_empty());
    }
}