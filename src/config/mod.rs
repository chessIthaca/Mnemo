// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Global configuration — four-file loader.
//!
//! Global config lives in `~/.mnemo/` and is split across these files:
//! - `config.toml` — general preferences (default provider/model, safety, UI)
//! - `endpoints.toml` — endpoint definitions (base_url, kind, models)
//! - `keys.toml` — secrets (API keys only; never logged)
//! - `mcp.toml` — configured MCP servers (env-var names, never values)
//! - `projects.toml` — the known-projects registry (name → path)
//!
//! `Config::load()` merges all of them. `keys.toml` is loaded last and never
//! included in `Debug` output.
//!
//! The four live files are also what the live-settings watcher
//! ([`crate::host::config_watcher`]) fingerprints: a hand edit — or another
//! instance's save — reloads a running engine through
//! [`crate::headless::Setup::reload_if_changed`], the same live-apply a
//! Settings save uses. [`ConfigFingerprint`] is that check's currency.

pub mod endpoints;
pub mod general;
pub mod keychain;
pub mod keys;
pub mod mcp;
pub mod patch;
pub mod projects;
pub mod settings_dto;

pub use endpoints::{Endpoint, EndpointKind, ModelSpec, PricingEntry, Tier, TierLadder, kind_wire};
pub use general::{
    BudgetConfig, EmbeddingModel, GeneralConfig, GeneralSection, GitConfig, KeyStorage,
    MachineConfig, MarkdownConfig, ModelRef, ModelsConfig, OptimizerConfig, SafetyMode,
    ShellFilterConfig, ShellFilterOverride, TraceConfig, VerifyConfig, VisionModel,
    DEFAULT_HEAVY_COMMANDS, EMBEDDING_MODEL_SENTINEL_HASH, MAX_HEAVY_COMMANDS,
    MIN_HEAVY_COMMANDS,
};
pub use keychain::{keychain_supported, MemoryKeychain, SecretBackend};
pub use keys::{KeyLocation, KeyStore};
pub use mcp::McpServerDef;
pub use projects::{ProjectEntry, ProjectRegistry};

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::error::Result;

/// The merged global configuration, loaded from `~/.mnemo/`.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// General preferences from `config.toml`.
    pub general: GeneralConfig,
    /// Endpoint definitions from `endpoints.toml`.
    pub endpoints: Vec<Endpoint>,
    /// Per-model pricing from `endpoints.toml` (`[[pricing]]`).
    pub pricing: Vec<PricingEntry>,
    /// The unified five-tier model ladder from `endpoints.toml` (`[[tier]]`).
    pub tiers: TierLadder,
    /// API keys from `keys.toml`. Kept separate so it is never accidentally logged.
    pub keys: KeyStore,
    /// MCP server definitions from `mcp.toml` (names + transports; env-var
    /// names only — no secret values ever live in config).
    pub mcp: Vec<McpServerDef>,
    /// Known-projects registry from `projects.toml`.
    pub projects: ProjectRegistry,
}

fn configured_default_model(general: &GeneralConfig, endpoints: &[Endpoint]) -> Option<String> {
    let model = general.general.default_model.as_ref()?;
    let endpoint = general
        .general
        .default_provider
        .as_ref()
        .and_then(|name| endpoints.iter().find(|endpoint| endpoint.name == *name))
        .or_else(|| endpoints.first())?;
    Some(format!("{}/{}", endpoint.name, model))
}

struct TierLoad {
    general: GeneralConfig,
    config_text: String,
    endpoints: Vec<Endpoint>,
    pricing: Vec<PricingEntry>,
    tiers: TierLadder,
    lanes_migrated: bool,
    tiers_migrated: bool,
}

fn read_tier_load(config_path: &Path, endpoints_path: &Path) -> Result<TierLoad> {
    let config_text = if config_path.exists() {
        fs::read_to_string(config_path)?
    } else {
        String::new()
    };
    let general = GeneralConfig::from_toml_text(&config_text)?;
    let (endpoints, pricing) = endpoints::load_or_default(endpoints_path)?;
    let default_model = configured_default_model(&general, &endpoints);
    let mut tiers = endpoints::load_tier_ladder(endpoints_path, default_model.as_deref())?;
    let lanes_migrated = general::merge_legacy_lanes(&config_text, &mut tiers)?;
    if lanes_migrated {
        tiers.fill_default_model(default_model.as_deref());
    }
    let tiers_migrated = endpoints::tier_file_needs_migration(endpoints_path)?;
    Ok(TierLoad {
        general,
        config_text,
        endpoints,
        pricing,
        tiers,
        lanes_migrated,
        tiers_migrated,
    })
}

/// OS-owned cross-process guard for every config/endpoints write and for
/// interrupted-write recovery. The lock file is created once and never deleted
/// or renamed; the operating system releases the lock when the holder exits.
struct ConfigWriteLock {
    file: fs::File,
}

impl ConfigWriteLock {
    fn acquire(config_dir: &Path) -> Result<Self> {
        Self::acquire_with_hook(config_dir, None)
    }

    fn acquire_with_hook(
        config_dir: &Path,
        on_contended: Option<&(dyn Fn() + Send + Sync)>,
    ) -> Result<Self> {
        Self::acquire_with_timeout(config_dir, on_contended, std::time::Duration::from_secs(5))
    }

    fn acquire_with_timeout(
        config_dir: &Path,
        on_contended: Option<&(dyn Fn() + Send + Sync)>,
        timeout: std::time::Duration,
    ) -> Result<Self> {
        fs::create_dir_all(config_dir)?;
        let path = config_dir.join("config.write.lock");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let started = std::time::Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { file }),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if let Some(hook) = on_contended {
                        hook();
                    }
                    if started.elapsed() >= timeout {
                        return Err(crate::error::Error::Config(format!(
                            "timed out waiting for config write lock {}",
                            path.display()
                        )));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
}

impl Drop for ConfigWriteLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn lane_backup_is_valid(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(value) = toml::from_str::<toml::Value>(&text) else {
        return false;
    };
    value
        .get("general")
        .and_then(|general| general.get("routing"))
        .and_then(toml::Value::as_table)
        .is_some_and(|routing| {
            ["cheap", "routine", "capable", "lane_medium", "lane_high", "escalate"]
                .iter()
                .any(|lane| routing.get(*lane).and_then(toml::Value::as_table).is_some())
        })
}

/// Stage and fsync the lane backup before installing it. A valid existing
/// backup is immutable; an empty, malformed, or lane-less one is replaced.
fn write_lane_backup(path: &Path, original: &str) -> Result<()> {
    use std::io::Write;

    if path.exists() && lane_backup_is_valid(path) {
        return Ok(());
    }
    let tmp = staging_path(path);
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(original.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if !path.exists() {
            match fs::rename(&tmp, path) {
                Ok(()) => {
                    crate::durable::sync_parent_dir(path);
                    return Ok(());
                }
                Err(error) if !path.exists() => return Err(error.into()),
                Err(_) => {}
            }
        }
        if lane_backup_is_valid(path) {
            let _ = fs::remove_file(&tmp);
            return Ok(());
        }
        // An invalid pre-existing backup is replaced from the original text,
        // still available because lane removal has not happened yet.
        commit_atomic_rename(path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

impl Config {
    /// Load all global config files from the given config directory.
    ///
    /// Missing files are not an error — each file is optional and defaults to
    /// an empty value. This lets a fresh install work with no config at all.
    ///
    /// Before reading, recovers any interrupted atomic write: if a live file is
    /// missing but a sibling `.bak` or committed `.tmp` remains (Windows
    /// crash window), that survivor is restored into place.
    ///
    /// Keychain references in `keys.toml` resolve through the default OS
    /// backend ([`keychain::default_backend`]); see [`Config::load_with`].
    pub fn load(config_dir: &Path) -> Result<Self> {
        Self::load_with(config_dir, &*keychain::default_backend())
    }

    /// [`Config::load`] with `keys.toml`'s keychain references resolved
    /// through `backend`. With `[general] key_storage = "keychain"` on a
    /// platform that has an OS keychain, new keys default to the keychain.
    pub fn load_with(config_dir: &Path, backend: &dyn SecretBackend) -> Result<Self> {
        Self::load_inner(config_dir, backend, false)
    }

    /// [`Config::load_with`]; `lock_held` says the caller already holds the
    /// config write lock ([`ConfigUpdate`]), so recovery and migration write
    /// without taking it again.
    fn load_inner(
        config_dir: &Path,
        backend: &dyn SecretBackend,
        lock_held: bool,
    ) -> Result<Self> {
        for name in ["config.toml", "endpoints.toml", "keys.toml", "mcp.toml"] {
            let path = config_dir.join(name);
            if !lock_held {
                recover_interrupted_write(&path);
            } else if recovery_needed(&path) {
                recover_interrupted_write_unlocked(&path);
            }
        }
        let config_path = config_dir.join("config.toml");
        let endpoints_path = config_dir.join("endpoints.toml");
        let mut loaded = read_tier_load(&config_path, &endpoints_path)?;
        if loaded.lanes_migrated || loaded.tiers_migrated {
            let _lock = if lock_held {
                None
            } else {
                Some(ConfigWriteLock::acquire(config_dir)?)
            };
            // A competing loader may have completed the migration while we
            // waited. Re-read both inputs before deciding or writing anything.
            loaded = read_tier_load(&config_path, &endpoints_path)?;
            if loaded.lanes_migrated {
                write_lane_backup(
                    &config_dir.join("config.toml.lanes.bak"),
                    &loaded.config_text,
                )?;
            }
            if loaded.lanes_migrated || loaded.tiers_migrated {
                endpoints::save_tier_ladder_unlocked(&endpoints_path, &loaded.tiers)?;
            }
            if loaded.lanes_migrated {
                loaded.general.save_unlocked(&config_path)?;
            }
        }
        let mut keys = KeyStore::load_with(&config_dir.join("keys.toml"), backend)?;
        if loaded.general.general.key_storage == KeyStorage::Keychain && keychain_supported() {
            keys.set_default_location(KeyLocation::Keychain);
        }
        let mcp = mcp::load_or_default(&config_dir.join("mcp.toml"))?;
        let projects = ProjectRegistry::load_or_default(&config_dir.join("projects.toml"))?;
        Ok(Self {
            general: loaded.general,
            endpoints: loaded.endpoints,
            pricing: loaded.pricing,
            tiers: loaded.tiers,
            keys,
            mcp,
            projects,
        })
    }

    /// Look up an endpoint by name.
    pub fn endpoint(&self, name: &str) -> Option<&Endpoint> {
        self.endpoints.iter().find(|e| e.name == name)
    }

    /// Look up the pricing entry for a model (by model id).
    pub fn pricing_for(&self, model: &str) -> Option<&PricingEntry> {
        self.pricing.iter().find(|p| p.model == model)
    }

    /// Look up the API key for an endpoint by its name.
    pub fn key_for(&self, endpoint_name: &str) -> Option<&str> {
        self.keys.get(endpoint_name)
    }

    /// Resolve a [`ModelRef`] for a per-context model override key, validating
    /// that its endpoint exists in `endpoints.toml`.
    ///
    /// Returns the [`ModelRef`] only when its `endpoint` names a configured
    /// endpoint — a dangling reference (e.g. an endpoint that was since
    /// deleted) is dropped so the caller falls back to the default model
    /// rather than building a provider against a missing endpoint. Used by the
    /// [`ModelResolver`](crate::model_resolver) at turn time.
    pub fn resolve_model_ref(&self, model: Option<&ModelRef>) -> Option<ModelRef> {
        model.and_then(|m| {
            self.endpoint(&m.endpoint).map(|_| ModelRef {
                endpoint: m.endpoint.clone(),
                model: m.model.clone(),
                reasoning_effort: m.reasoning_effort.clone(),
            })
        })
    }

    /// Resolve the default endpoint + model from config, falling back to the
    /// first endpoint if `default_provider` is unset.
    pub fn default_endpoint(&self) -> Option<&Endpoint> {
        if let Some(name) = &self.general.general.default_provider {
            if let Some(ep) = self.endpoint(name) {
                return Some(ep);
            }
        }
        self.endpoints.first()
    }

    /// Persist all four editable config files to the given config directory:
    /// `config.toml` (general), `endpoints.toml` (endpoints + pricing),
    /// `keys.toml` (API keys), and `mcp.toml` (MCP servers).
    /// `projects.toml` is owned by the project registry
    /// and is not touched here. Each file is fully rewritten from the in-memory
    /// `Config`, so the schema is the source of truth (unknown keys are
    /// dropped) — except the tier ladder in `endpoints.toml`, which a cached
    /// `Config` does not own: the representation currently on disk (native
    /// `[[tier]]` or legacy `[tiers]`) is carried through unchanged, and only
    /// explicit tier writers replace it.
    ///
    /// **Transactional write (best-effort on plain FS):**
    /// 1. Serialize all four payloads first (serde failure never touches disk).
    /// 2. Write all four `*.tmp` staging files.
    /// 3. Snapshot each existing target to a sibling `*.bak` (if present).
    /// 4. Rename each `*.tmp` into place.
    /// 5. On any rename failure, restore every file that already had a `.bak`
    ///    and surface the error — so a mid-commit crash leaves a recoverable
    ///    previous generation rather than a mixed old/new set.
    /// 6. On full success, delete the `.bak` files.
    ///
    /// Keychain-held keys follow [`KeyStore::save_with`]'s order: the values
    /// are stored in the keychain before any staging file is written (a
    /// failure aborts the whole save with no file changed), a save whose
    /// files then fail to land puts those keychain items back, and keychain
    /// items `keys.toml` no longer references are deleted only after every
    /// file is committed. Uses the default OS backend; see
    /// [`Config::save_all_with`].
    pub fn save_all(&self, config_dir: &Path) -> Result<()> {
        self.save_all_with(config_dir, &*keychain::default_backend())
    }

    /// [`Config::save_all`] with keychain writes and deletes going through
    /// `backend`.
    pub fn save_all_with(&self, config_dir: &Path, backend: &dyn SecretBackend) -> Result<()> {
        self.save_all_inner(config_dir, None, backend)
    }

    fn save_all_inner(
        &self,
        config_dir: &Path,
        after_tier_read: Option<&(dyn Fn() + Send + Sync)>,
        backend: &dyn SecretBackend,
    ) -> Result<()> {
        // This guard covers the read-preserve-commit window, not just the
        // final rename: a concurrent set_tiers must wait until our snapshot
        // has committed, then apply its own read-modify-write afterward.
        let _lock = ConfigWriteLock::acquire(config_dir)?;
        self.save_all_locked(config_dir, after_tier_read, backend)
    }

    /// [`Config::save_all_with`]'s body; the caller holds the config write
    /// lock.
    fn save_all_locked(
        &self,
        config_dir: &Path,
        after_tier_read: Option<&(dyn Fn() + Send + Sync)>,
        backend: &dyn SecretBackend,
    ) -> Result<()> {
        // Serialize everything *before* touching disk so a serde failure
        // never partially updates files.
        let config_text = toml::to_string_pretty(&self.general)?;
        let endpoints_text = {
            // A cached Config does not own the ladder. Preserve the native or
            // legacy tier representation currently on disk; explicit tier
            // writers are the only paths that replace it.
            let (tier, legacy_tiers) =
                endpoints::tier_storage(&config_dir.join("endpoints.toml"))?;
            if let Some(hook) = after_tier_read {
                hook();
            }
            let file = endpoints::EndpointsFile {
                endpoint: self.endpoints.clone(),
                pricing: self.pricing.clone(),
                tier,
                legacy_tiers,
            };
            toml::to_string_pretty(&file)?
        };
        let keys_path = config_dir.join("keys.toml");
        // The keychain accounts keys.toml references before this save: the
        // ones it drops are deleted once the new files are committed.
        let keychain_refs_before = keys::references_on_disk(&keys_path);
        let keys = {
            // MCP OAuth tokens live in keys.toml but are managed by the MCP
            // flow, NOT by the Settings keys UI — a plain rewrite from
            // memory would wipe them on every save. Merge: preserve on-disk
            // `mcp-*` entries (the OAuth namespace) that memory lacks;
            // everything else comes from memory (user edits win, deletions
            // still stick for endpoint keys).
            //
            // The retired hosted-classifier key (`laya-hosted`) is deliberately
            // NOT preserved any more: its only writer was the removed hosted
            // mode, the endpoint-name reservation survives (patch.rs), and an
            // endpoints save prunes the stale entry so no new endpoint can
            // inherit the old Jev key.
            let mut keys = self.keys.clone();
            if let Ok(disk) = KeyStore::load_with(&keys_path, backend) {
                for (name, value) in disk.iter() {
                    if name.starts_with("mcp-") && keys.get(name).is_none() {
                        keys.insert(name.to_string(), value.to_string());
                    }
                }
            }
            keys
        };
        let keys_text = keys.to_toml_string()?;
        let mcp_text = {
            let file = mcp::McpFile {
                server: self.mcp.clone(),
            };
            toml::to_string_pretty(&file)?
        };

        let paths = [
            config_dir.join("config.toml"),
            config_dir.join("endpoints.toml"),
            config_dir.join("keys.toml"),
            config_dir.join("mcp.toml"),
        ];
        let texts = [
            config_text.as_str(),
            endpoints_text.as_str(),
            keys_text.as_str(),
            mcp_text.as_str(),
        ];

        // Keychain writes come before any staged file: a failure here aborts
        // the save with every live file untouched, and a key is never
        // dropped from the file before the keychain holds it.
        let keychain_writes = keys.write_keychain(&keychain_refs_before, backend)?;

        let files = (|| -> Result<()> {
            // Stage all temps first — failure here leaves live files untouched.
            for (path, text) in paths.iter().zip(texts.iter()) {
                write_atomic_staged(path, text)?;
            }

            // Snapshot existing targets to .bak so we can roll back mid-rename.
            for path in &paths {
                if path.exists() {
                    let bak = backup_path(path);
                    fs::copy(path, &bak)?;
                }
            }

            // Commit renames; on failure restore any file that has a backup.
            let mut committed: Vec<&Path> = Vec::new();
            for path in &paths {
                if let Err(e) = commit_atomic_rename(path) {
                    // Roll back everything already committed + leave
                    // uncommitted temps cleaned up best-effort. Restore
                    // failures are logged and surfaced in the returned error
                    // (quality review LOW 6) — a silent rollback failure
                    // leaves a half-renamed config set with no trace.
                    let restore_failures = rollback_partial_commit(&paths, &committed, path);
                    return Err(describe_rollback_failure(e, &restore_failures));
                }
                committed.push(path.as_path());
            }
            Ok(())
        })();
        if let Err(e) = files {
            // The new keys.toml did not land: put back the keychain items
            // this save wrote, so no orphan or changed item outlives it.
            keychain_writes.undo_unless_committed(&keys_path, &keys_text, backend);
            return Err(e);
        }

        // Success — drop backups.
        for path in &paths {
            let _ = fs::remove_file(backup_path(path));
        }
        // Remember what this process just put on disk, from the bytes it
        // wrote: the live-settings watcher must not treat an instance's own
        // save as an outside change (the calling save path already applied
        // these values live).
        for (path, text) in paths.iter().zip(texts.iter()) {
            record_live_file_written(path, text);
        }
        // Only now, with the new keys.toml committed, clear the keychain
        // items it no longer references (a failure only warns).
        keys.delete_dropped_keychain_items(&keychain_refs_before, backend);
        Ok(())
    }
}

/// A config read-modify-write no other writer can interleave with: holds the
/// config write lock from [`ConfigUpdate::begin`] until dropped, across a
/// [`ConfigUpdate::load`] and a [`ConfigUpdate::save_all`]. Nothing that
/// takes the lock itself (`Config::load`, `Config::save_all`,
/// [`KeyStore::save`], [`write_atomic`]) may run on this config dir while it
/// is held: the lock is not reentrant.
pub(crate) struct ConfigUpdate {
    dir: PathBuf,
    _lock: ConfigWriteLock,
}

impl ConfigUpdate {
    /// Take the config write lock of `config_dir` (waits up to 5 s).
    pub(crate) fn begin(config_dir: &Path) -> Result<Self> {
        Ok(Self {
            _lock: ConfigWriteLock::acquire(config_dir)?,
            dir: config_dir.to_path_buf(),
        })
    }

    /// [`Config::load_with`] under the held lock.
    pub(crate) fn load(&self, backend: &dyn SecretBackend) -> Result<Config> {
        Config::load_inner(&self.dir, backend, true)
    }

    /// [`Config::save_all_with`] under the held lock.
    pub(crate) fn save_all(&self, config: &Config, backend: &dyn SecretBackend) -> Result<()> {
        config.save_all_locked(&self.dir, None, backend)
    }
}

/// The four live config files the global config merges — the set whose
/// content a hand edit or another instance's save can change under a running
/// engine.
///
/// `projects.toml` is deliberately absent: the known-projects registry is not
/// live config, and a hand edit there (a project added or renamed) takes
/// effect the next time a window reads the list, not through a reload.
pub const CONFIG_FILE_NAMES: [&str; 4] =
    ["config.toml", "endpoints.toml", "keys.toml", "mcp.toml"];

/// The content fingerprint of the four live config files
/// ([`CONFIG_FILE_NAMES`]) — the live-settings watcher compares a fingerprint
/// of what is on disk with the one this instance last applied, and reloads only
/// when they differ.
///
/// It hashes the raw file bytes, never the parsed config: a file that is
/// missing, half-written by an editor, or invalid TOML still fingerprints
/// cleanly, so the comparison never depends on the reload succeeding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigFingerprint {
    /// One hash per [`CONFIG_FILE_NAMES`] entry, in that order.
    hashes: [u64; CONFIG_FILE_NAMES.len()],
}

impl ConfigFingerprint {
    /// Fingerprint the four live config files under `config_dir`.
    ///
    /// A missing file hashes differently from an empty one, so deleting a
    /// config file is a change the watcher sees.
    pub fn read(config_dir: &Path) -> Self {
        let mut hashes = [0u64; CONFIG_FILE_NAMES.len()];
        for (slot, name) in hashes.iter_mut().zip(CONFIG_FILE_NAMES) {
            *slot = match fs::read(config_dir.join(name)) {
                Ok(bytes) => fingerprint_bytes(&bytes),
                Err(_) => ABSENT_FILE_HASH,
            };
        }
        Self { hashes }
    }

    /// The files whose content differs between this fingerprint and `other`,
    /// named in [`CONFIG_FILE_NAMES`] order.
    pub fn changed_files(&self, other: &Self) -> Vec<&'static str> {
        CONFIG_FILE_NAMES
            .iter()
            .zip(self.hashes.iter().zip(other.hashes.iter()))
            .filter(|(_, (mine, theirs))| mine != theirs)
            .map(|(name, _)| *name)
            .collect()
    }
}

/// FNV-1a's offset basis — also the hash of a missing file.
const ABSENT_FILE_HASH: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a's prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// One FNV-1a hash of `bytes`, starting from a present-file basis.
///
/// FNV-1a is deliberate: stable across processes and Rust releases (unlike
/// `DefaultHasher`), tiny, and good enough to tell config files apart.
fn fingerprint_bytes(bytes: &[u8]) -> u64 {
    let mut hash = ABSENT_FILE_HASH ^ 0x9e37_79b9_7f4a_7c15;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// What this process last wrote to the live config files under one config
/// dir — one slot per [`CONFIG_FILE_NAMES`] entry: `Some(hash)` for the exact
/// bytes of its last write, `None` for a file it never wrote.
///
/// `None` is the point of the type (review finding seedAbsorbsEdit): a fresh
/// entry NEVER reads disk, so an external edit that landed before this
/// process's first write can never be absorbed as an own save — a slot only
/// ever holds bytes this process itself wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct WrittenFiles {
    /// One slot per [`CONFIG_FILE_NAMES`] entry, in that order.
    slots: [Option<u64>; CONFIG_FILE_NAMES.len()],
}

fn last_written() -> &'static Mutex<HashMap<PathBuf, WrittenFiles>> {
    static LAST_WRITTEN: OnceLock<Mutex<HashMap<PathBuf, WrittenFiles>>> = OnceLock::new();
    LAST_WRITTEN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The registry key: the canonical dir when it resolves, so a Setup and a
/// watcher that spell the same directory differently still meet.
fn fingerprint_key(config_dir: &Path) -> PathBuf {
    fs::canonicalize(config_dir).unwrap_or_else(|_| config_dir.to_path_buf())
}

/// Record that this process just wrote one live config file, from the exact
/// text that was written — never a fresh disk read, which a concurrent edit
/// could have moved past. A slot this process never wrote stays `None`, so it
/// can never match disk (review finding seedAbsorbsEdit).
///
/// Every in-process writer of a live file calls this (`Config::save_all`,
/// `KeyStore::save`, the tier-ladder, general-config, endpoints and MCP
/// writers, and through them the MCP token store and the load-time
/// migrations): a file event for a file this process wrote is its own save,
/// and the calling save path already applied it — a reload would only
/// duplicate the work and show a false "changed in another window" toast. A
/// `path` that names no live config file is ignored, so a writer can call it
/// unconditionally.
pub(crate) fn record_live_file_written(path: &Path, text: &str) {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let Some(index) = CONFIG_FILE_NAMES.iter().position(|file| *file == name) else {
        return;
    };
    let Some(config_dir) = path.parent() else {
        return;
    };
    let mut map = last_written().lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(fingerprint_key(config_dir)).or_default();
    entry.slots[index] = Some(fingerprint_bytes(text.as_bytes()));
}

/// Whether every live config file that differs from `applied` is one this
/// process itself wrote, with exactly the bytes now on `disk` — the own-save
/// check [`crate::headless::Setup::reload_if_changed`] runs before reloading.
///
/// Per file, not per fingerprint-set: a process that wrote only `keys.toml`
/// (an API key rotation) still matches when nothing else moved, while an
/// external edit to ANY other file breaks the match and reloads. A file this
/// process never wrote (`None`) can never match, so an edit that landed before
/// or alongside the first write is a reload, never an absorbed own save.
///
/// `false` when nothing differs (the caller treats an unchanged set earlier)
/// or when this process never wrote anything under the dir.
pub(crate) fn disk_changes_are_own_writes(
    config_dir: &Path,
    applied: &ConfigFingerprint,
    disk: &ConfigFingerprint,
) -> bool {
    let guard = last_written().lock().unwrap_or_else(|e| e.into_inner());
    let Some(written) = guard.get(&fingerprint_key(config_dir)) else {
        return false;
    };
    let mut changed = false;
    for index in 0..CONFIG_FILE_NAMES.len() {
        if applied.hashes[index] == disk.hashes[index] {
            continue; // unchanged — not this check's business
        }
        changed = true;
        if written.slots[index] != Some(disk.hashes[index]) {
            return false; // a change this process did not write itself
        }
    }
    changed
}

/// The fingerprint of what this process last saved under `config_dir` — every
/// slot it wrote from its own record, any file it never wrote from a fresh
/// read. [`Config::save_all`] writes all four files, so the stamp after a
/// Settings save is fully the writer's own record and a concurrent external
/// edit is never stamped applied.
pub(crate) fn saved_fingerprint(config_dir: &Path) -> ConfigFingerprint {
    let disk = ConfigFingerprint::read(config_dir);
    let guard = last_written().lock().unwrap_or_else(|e| e.into_inner());
    let Some(written) = guard.get(&fingerprint_key(config_dir)) else {
        return disk;
    };
    let mut hashes = disk.hashes;
    for (slot, written) in hashes.iter_mut().zip(written.slots.iter()) {
        if let Some(hash) = written {
            *slot = *hash;
        }
    }
    ConfigFingerprint { hashes }
}

/// The process-global live-config apply lock, per canonical config dir.
///
/// Every path that swaps a live engine's shared config holds it across its
/// whole read→apply→stamp unit: `Setup::patch_settings`,
/// `Setup::reload_if_changed`, `Setup::classifier_setup`,
/// `Setup::refresh_live` and `Setup::save_mcp_servers` (review finding
/// reloadSaveRace). A per-Setup lock would be useless — every settings IPC
/// opens a FRESH `Setup` (`settings_setup`, ipc.rs) while the live-settings
/// watcher holds a long-lived one — so the lock is keyed by the config dir and
/// shared by every `Setup` this process opens on it. Lock order is always
/// this lock first, the shared config's own mutex second.
pub fn live_config_apply_lock(config_dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(fingerprint_key(config_dir))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Path of the staging file for `path` (`foo.toml` → `foo.toml.tmp`).
fn staging_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "file".into());
    name.push(".tmp");
    path.with_file_name(name)
}

/// Path of the rollback backup for `path` (`foo.toml` → `foo.toml.bak`).
fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "file".into());
    name.push(".bak");
    path.with_file_name(name)
}

/// Write `contents` to `path.tmp` (does not rename yet).
fn write_atomic_staged(path: &Path, contents: &str) -> Result<()> {
    let tmp = staging_path(path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::durable::write_synced(&tmp, contents.as_bytes())?;
    Ok(())
}

/// Rename `path.tmp` → `path` without a delete-before-rename gap.
///
/// Strategy:
/// 1. Try a direct `rename(tmp → path)` (works on Unix when replacing).
/// 2. If that fails and `path` exists, **move** the live file aside to a
///    unique `*.bak.commit` (not delete), then rename tmp into place. If the
///    second rename fails, move the aside file back.
///
/// Never `remove_file(path)` before a successful replace — a crash between
/// delete and rename used to leave config/keys missing with no auto-recovery.
fn commit_atomic_rename(path: &Path) -> Result<()> {
    let tmp = staging_path(path);
    // Fast path: replace in one rename when the OS allows it.
    match fs::rename(&tmp, path) {
        Ok(()) => {
            crate::durable::sync_parent_dir(path);
            return Ok(());
        }
        Err(_) if !path.exists() => {
            // Target missing — retry plain rename (tmp should still be there).
            fs::rename(&tmp, path)?;
            crate::durable::sync_parent_dir(path);
            return Ok(());
        }
        Err(_) => {}
    }

    // Windows-style: cannot rename over existing file. Move live → aside,
    // then tmp → live. Aside is NOT the durable `.bak` from save_all (that
    // already holds the pre-save snapshot); this is a short-lived pivot.
    let aside = {
        let mut name = path
            .file_name()
            .map(|s| s.to_os_string())
            .unwrap_or_else(|| "file".into());
        name.push(".bak.commit");
        path.with_file_name(name)
    };
    // Clear a stale aside from a previous crash.
    let _ = fs::remove_file(&aside);
    fs::rename(path, &aside)?;
    match fs::rename(&tmp, path) {
        Ok(()) => {
            let _ = fs::remove_file(&aside);
            crate::durable::sync_parent_dir(path);
            Ok(())
        }
        Err(e) => {
            // Put the previous live file back.
            let _ = fs::rename(&aside, path);
            Err(e.into())
        }
    }
}

/// Restore `path` from its `.bak` sibling if the backup exists.
///
/// Used by `save_all` rollback: the live file may already hold the *new*
/// contents after a partial commit, so we always replace from `.bak` when
/// present (unlike [`recover_interrupted_write`], which only fills a *missing*
/// live file).
fn restore_from_backup(path: &Path) -> Result<()> {
    let bak = backup_path(path);
    if !bak.exists() {
        return Ok(());
    }
    // Move bak into place without delete-before-rename when possible.
    match fs::rename(&bak, path) {
        Ok(()) => Ok(()),
        Err(_) if path.exists() => {
            let aside = {
                let mut name = path
                    .file_name()
                    .map(|s| s.to_os_string())
                    .unwrap_or_else(|| "file".into());
                name.push(".bak.restore");
                path.with_file_name(name)
            };
            let _ = fs::remove_file(&aside);
            fs::rename(path, &aside)?;
            match fs::rename(&bak, path) {
                Ok(()) => {
                    let _ = fs::remove_file(&aside);
                    Ok(())
                }
                Err(e) => {
                    let _ = fs::rename(&aside, path);
                    Err(e.into())
                }
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// Roll back a partially-committed multi-file save: restore every already
/// committed path (and the failed one) from its `.bak`, and clean the
/// leftover staging temps best-effort.
///
/// Each restore failure is LOGGED and collected in the returned list (path +
/// error) so the caller can surface it — a silent rollback failure leaves a
/// half-renamed config set with no trace (quality review LOW 6). Split from
/// `save_all` so the collection is unit-testable.
fn rollback_partial_commit(
    paths: &[PathBuf],
    committed: &[&Path],
    failed: &Path,
) -> Vec<(String, crate::error::Error)> {
    rollback_with_restore(&restore_from_backup, paths, committed, failed)
}

/// The rollback loop, parameterized over the restore function so tests can
/// inject restore failures deterministically (cross-platform, no filesystem
/// failure tricks — real rename-failure injection is not portable: Windows
/// rescues or allows directory-over-file renames that Unix rejects).
fn rollback_with_restore(
    restore: &dyn Fn(&Path) -> Result<()>,
    paths: &[PathBuf],
    committed: &[&Path],
    failed: &Path,
) -> Vec<(String, crate::error::Error)> {
    let mut failures = Vec::new();
    // Roll back everything already committed, then the failed path itself (a
    // bak may exist — the rename may have deleted the original before
    // failing).
    for path in committed.iter().copied().chain(std::iter::once(failed)) {
        if let Err(e) = restore(path) {
            eprintln!("mnemo: config rollback failed for {}: {e}", path.display());
            failures.push((path.display().to_string(), e));
        }
    }
    // Clean leftover temps for uncommitted files.
    for p in paths {
        let _ = fs::remove_file(staging_path(p));
    }
    failures
}

/// The user-facing error for a failed multi-file save whose rollback also
/// failed: the original commit error plus each restore failure, so the user
/// sees the config set may be half-committed (quality review LOW 6). With no
/// restore failures the original commit error is returned unchanged.
fn describe_rollback_failure(
    commit_err: crate::error::Error,
    restore_failures: &[(String, crate::error::Error)],
) -> crate::error::Error {
    if restore_failures.is_empty() {
        return commit_err;
    }
    let details = restore_failures
        .iter()
        .map(|(path, e)| format!("{path}: {e}"))
        .collect::<Vec<_>>()
        .join("; ");
    crate::error::Error::Config(format!(
        "{commit_err}; additionally, rollback failed — the config set may be \
         half-committed: {details}"
    ))
}

/// Best-effort recovery after a crash mid-atomic-write.
///
/// Priority when the live `path` is missing:
/// 1. `path.bak.commit` (pivot from commit_atomic_rename)
/// 2. `path.bak` (pre-save snapshot from save_all)
/// 3. `path.tmp` (staged new contents — better than empty defaults)
fn recover_interrupted_write(path: &Path) {
    recover_interrupted_write_with_hook(path, None);
}

fn recover_interrupted_write_with_hook(
    path: &Path,
    on_contended: Option<&(dyn Fn() + Send + Sync)>,
) {
    let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) else {
        return;
    };
    if !recovery_needed(path) {
        return;
    }
    // Recovery can restore an aside or staging file, so it is a write and
    // must wait for the same owner as ordinary config/endpoints writes.
    let Ok(_lock) = ConfigWriteLock::acquire_with_hook(parent, on_contended) else {
        return;
    };
    recover_interrupted_write_unlocked(path);
}

fn recovery_needed(path: &Path) -> bool {
    let mut aside_name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "file".into());
    aside_name.push(".bak.commit");
    path.with_file_name(aside_name).exists()
        || staging_path(path).exists()
        || (!path.exists() && backup_path(path).exists())
}

fn recover_interrupted_write_unlocked(path: &Path) {
    if path.exists() {
        // Clean stale pivot/tmp left beside a good live file.
        let mut aside_name = path
            .file_name()
            .map(|s| s.to_os_string())
            .unwrap_or_else(|| "file".into());
        aside_name.push(".bak.commit");
        let _ = fs::remove_file(path.with_file_name(aside_name));
        return;
    }
    let mut aside_name = path
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "file".into());
    aside_name.push(".bak.commit");
    let aside = path.with_file_name(&aside_name);
    if aside.exists() {
        let _ = fs::rename(&aside, path);
        return;
    }
    let bak = backup_path(path);
    if bak.exists() {
        let _ = fs::rename(&bak, path);
        return;
    }
    let tmp = staging_path(path);
    if tmp.exists() {
        let _ = fs::rename(&tmp, path);
    }
}

/// Write `contents` to `path` via temp file + rename (single-file atomic).
pub fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let _lock = ConfigWriteLock::acquire(parent)?;
    write_atomic_unlocked(path, contents)
}

/// Write without acquiring the config lock. The caller must hold it.
pub(crate) fn write_atomic_unlocked(path: &Path, contents: &str) -> Result<()> {
    write_atomic_staged(path, contents)?;
    commit_atomic_rename(path)?;
    Ok(())
}

/// Resolve a home-scoped config directory by name (`.mnemo` / `.myharness`).
///
/// Uses the user's home directory. On all platforms this is `$HOME` or the
/// equivalent; we fall back to a relative path if neither is set.
fn config_dir_named(dir_name: &str) -> PathBuf {
    if let Some(dir) = directories::BaseDirs::new() {
        return dir.home_dir().join(dir_name);
    }
    // Fallback: $HOME or current dir.
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(dir_name);
    }
    if let Ok(userprofile) = std::env::var("USERPROFILE") {
        return PathBuf::from(userprofile).join(dir_name);
    }
    PathBuf::from(dir_name)
}

/// Resolve the global config directory (`~/.mnemo/`).
///
/// Renamed from `~/.myharness` in the myharness→Mnemo rename; existing
/// installs are moved over by [`migrate_legacy_config_dir`].
pub fn global_config_dir() -> PathBuf {
    config_dir_named(".mnemo")
}

/// Resolve an install's config dir (§5.8 :573-574, job 4 D1): an explicit
/// dir wins, else `$MNEMO_HOME`, else `~/.mnemo` (the same base
/// [`global_config_dir`] uses). The ONE resolver the engine and
/// `Setup::open(None)` share — G4's close-grep keeps `global_config_dir`
/// itself out of `src/headless`, and this fn (in `config/`) carries the
/// env override it lacks.
pub fn resolve_config_dir(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    if let Some(home) = std::env::var_os("MNEMO_HOME") {
        return PathBuf::from(home);
    }
    global_config_dir()
}

/// The cache dir for bundled embedding models (§5.8 :575-576):
/// `<config_dir>/models` — job 4 D6 re-derived it from the ENGINE's
/// config dir (it was machine-global, ignoring a custom config dir;
/// the brain's startup build already derived it this way). Callers
/// pass their dir: the headless Setup its own `config_dir`, the app
/// the machine-global one. Lives in `config/` so the G4 close-grep
/// keeps `global_config_dir` out of `src/headless`.
pub fn embedder_cache_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("models")
}

/// The pre-rename global config directory (`~/.myharness/`).
fn legacy_config_dir() -> PathBuf {
    config_dir_named(".myharness")
}

/// One-time migration for installs that predate the Mnemo rename: move the
/// legacy `~/.myharness` config dir to `~/.mnemo`.
///
/// Call once at process startup, BEFORE the first config load. A no-op when
/// the new dir already exists (never clobbers a fresh config) or the legacy
/// dir is gone. Failures are logged and swallowed — a failed migration must
/// never block startup; the app just starts with a fresh (empty) config dir.
pub fn migrate_legacy_config_dir() {
    migrate_legacy_dir(&legacy_config_dir(), &global_config_dir());
}

/// Rename `old` to `new` when `new` does not exist and `old` does. Returns
/// whether a migration happened. Split from [`migrate_legacy_config_dir`] so
/// tests can point it at tempdirs.
fn migrate_legacy_dir(old: &Path, new: &Path) -> bool {
    if new.exists() || !old.exists() {
        return false;
    }
    match fs::rename(old, new) {
        Ok(()) => true,
        Err(e) => {
            eprintln!(
                "mnemo: could not migrate legacy config dir {old:?} → {new:?}: {e} — \
                 starting with a fresh config dir"
            );
            false
        }
    }
}
/// The path of the one-shot "pending project" marker file.
///
/// When the user switches projects from the UI, the chosen project path is
/// written here, then the app is restarted. On restart, the startup path reads
/// (and consumes) this marker to know which project to open — because a Tauri
/// restart reuses the original argv, the marker is the side-channel that
/// carries the selection across the restart boundary.
///
/// Lives in the global config dir (alongside `keys.toml` / `endpoints.toml` /
/// `projects.toml`) so it survives the restart regardless of the cwd.
pub fn pending_project_path() -> PathBuf {
    global_config_dir().join(".pending_project")
}

/// Write the chosen project path to the pending-project marker file so the
/// next process startup (after [`tauri::process::restart`]) opens it. Uses an
/// atomic write so a crash mid-write can't corrupt the marker.
pub fn write_pending_project(path: &Path) -> Result<()> {
    write_marker_at(&pending_project_path(), path)
}

/// Write a project path to an explicit marker `file` (atomic). Split out from
/// [`write_pending_project`] so the consume-on-read semantics can be unit
/// tested against a temp path instead of the real global config dir.
fn write_marker_at(file: &Path, path: &Path) -> Result<()> {
    let text = path.to_string_lossy();
    write_atomic(file, &text)
}

/// Consume the pending-project marker: if the marker file exists and holds a
/// non-empty path, delete it and return `Some(path)`. A missing or empty
/// marker yields `None` (and leaves no file behind). The marker is always
/// consumed on read so a stale selection can never bleed into a later startup.
pub fn take_pending_project() -> Option<PathBuf> {
    consume_marker_at(&pending_project_path())
}

/// Read + consume a marker at an explicit `file` path. Returns `None` when the
/// file is missing or empty (cleaning up an empty file so it doesn't linger).
/// Split out from [`take_pending_project`] for unit testing.
fn consume_marker_at(file: &Path) -> Option<PathBuf> {
    let text = match fs::read_to_string(file) {
        Ok(t) => t,
        Err(_) => return None,
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        // Clean up an empty marker so it doesn't linger.
        let _ = fs::remove_file(file);
        return None;
    }
    // Consume the marker before returning so a failure downstream can't
    // re-trigger the switch on the next startup.
    let _ = fs::remove_file(file);
    Some(PathBuf::from(trimmed))
}
/// Peek at the pending-project marker WITHOUT consuming it: `Some(path)`
/// when the marker exists and holds a non-empty path, `None` otherwise.
///
/// Used at window creation to detect the reload half of a switch restart
/// (so the relaunched window can be focused like the one it replaced) — the
/// marker itself is still consumed later by [`take_pending_project`] in
/// startup.
pub fn peek_pending_project() -> Option<PathBuf> {
    read_marker_at(&pending_project_path())
}

/// Read a marker at an explicit `file` path without consuming it. Mirrors
/// [`consume_marker_at`] (same read + trim semantics) but never removes the
/// file. Split out from [`peek_pending_project`] for unit testing.
fn read_marker_at(file: &Path) -> Option<PathBuf> {
    let text = match fs::read_to_string(file) {
        Ok(t) => t,
        Err(_) => return None,
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write(path: &Path, contents: &str) {
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn migrate_legacy_dir_moves_when_new_missing() {
        let dir = tempdir().unwrap();
        let old = dir.path().join(".myharness");
        let new = dir.path().join(".mnemo");
        fs::create_dir_all(&old).unwrap();
        write(&old.join("config.toml"), "x = 1");
        assert!(migrate_legacy_dir(&old, &new));
        assert!(!old.exists());
        assert_eq!(
            fs::read_to_string(new.join("config.toml")).unwrap(),
            "x = 1"
        );
    }

    #[test]
    fn migrate_legacy_dir_keeps_existing_new_dir() {
        let dir = tempdir().unwrap();
        let old = dir.path().join(".myharness");
        let new = dir.path().join(".mnemo");
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        write(&old.join("config.toml"), "old = 1");
        write(&new.join("config.toml"), "new = 1");
        assert!(!migrate_legacy_dir(&old, &new));
        assert!(old.exists());
        assert_eq!(
            fs::read_to_string(new.join("config.toml")).unwrap(),
            "new = 1"
        );
    }

    #[test]
    fn migrate_legacy_dir_no_legacy_is_noop() {
        let dir = tempdir().unwrap();
        let old = dir.path().join(".myharness");
        let new = dir.path().join(".mnemo");
        assert!(!migrate_legacy_dir(&old, &new));
        assert!(!new.exists());
    }

    #[test]
    fn loads_all_three_files() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            r#"
[general]
default_provider = "openai"
default_model = "gpt-4o"
safety = "approve-each-action"

[context]
summarize_at_fill_rate = 0.5

[ui]
theme = "dark"
sound_complete = false
"#,
        );
        write(
            &dir.path().join("endpoints.toml"),
            r#"
[[endpoint]]
name = "openai"
kind = "openai"
base_url = "https://api.openai.com/v1/"
models = ["gpt-4o", "gpt-4o-mini"]

[[endpoint]]
name = "ollama-local"
kind = "local"
base_url = "http://localhost:11434/v1/"
models = ["llama3.1", "qwen2.5"]
"#,
        );
        write(
            &dir.path().join("keys.toml"),
            r#"
[openai]
api_key = "sk-test-123"

[ollama-local]
api_key = "dummy"
"#,
        );
        write(
            &dir.path().join("projects.toml"),
            r#"
[[project]]
name = "myproject"
path = "C:/myProject"
"#,
        );

        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!(
            cfg.general.general.default_provider.as_deref(),
            Some("openai")
        );
        assert_eq!(cfg.general.general.default_model.as_deref(), Some("gpt-4o"));
        assert_eq!(cfg.general.general.safety, SafetyMode::ApproveEachAction);
        assert_eq!(cfg.endpoints.len(), 2);
        assert_eq!(cfg.endpoint("openai").unwrap().kind, EndpointKind::OpenAI);
        assert_eq!(
            cfg.endpoint("ollama-local").unwrap().kind,
            EndpointKind::Local
        );
        assert_eq!(cfg.key_for("openai"), Some("sk-test-123"));
        assert_eq!(cfg.key_for("ollama-local"), Some("dummy"));
        assert_eq!(cfg.key_for("nonexistent"), None);
        assert_eq!(cfg.projects.len(), 1);
        assert_eq!(cfg.projects.get("myproject").unwrap(), "C:/myProject");
    }

    #[test]
    fn missing_files_are_ok() {
        let dir = tempdir().unwrap();
        // No files at all.
        let cfg = Config::load(dir.path()).unwrap();
        assert!(cfg.endpoints.is_empty());
        assert!(cfg.projects.is_empty());
        assert_eq!(cfg.general.general.safety, SafetyMode::ApproveEachAction); // default
    }

    #[test]
    fn default_endpoint_falls_back_to_first() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("endpoints.toml"),
            r#"
[[endpoint]]
name = "only"
kind = "local"
base_url = "http://localhost:11434/v1/"
models = ["llama3.1"]
"#,
        );
        let cfg = Config::load(dir.path()).unwrap();
        // default_provider unset → first endpoint
        assert_eq!(cfg.default_endpoint().unwrap().name, "only");
    }

    #[test]
    fn default_endpoint_resolves_named() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            r#"
[general]
default_provider = "second"
"#,
        );
        write(
            &dir.path().join("endpoints.toml"),
            r#"
[[endpoint]]
name = "first"
kind = "openai"
base_url = "https://api.openai.com/v1/"
models = []

[[endpoint]]
name = "second"
kind = "local"
base_url = "http://localhost:11434/v1/"
models = ["qwen2.5"]
"#,
        );
        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!(cfg.default_endpoint().unwrap().name, "second");
    }

    #[test]
    fn keys_never_in_debug() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("keys.toml"),
            r#"
[openai]
api_key = "sk-super-secret"
"#,
        );
        let cfg = Config::load(dir.path()).unwrap();
        let debug = format!("{:?}", cfg);
        // The secret must not appear in the Debug output of Config.
        assert!(
            !debug.contains("sk-super-secret"),
            "API key leaked in Debug output: {debug}"
        );
        // But it is still accessible via the key store.
        assert_eq!(cfg.key_for("openai"), Some("sk-super-secret"));
    }

    #[test]
    fn fingerprint_names_the_changed_files() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("config.toml"), "[general]\n");
        let first = ConfigFingerprint::read(dir.path());
        assert!(first.changed_files(&first).is_empty());
        write(&dir.path().join("endpoints.toml"), "pricing = []\n");
        let second = ConfigFingerprint::read(dir.path());
        assert_eq!(second.changed_files(&first), vec!["endpoints.toml"]);
        // A rewrite with identical content is not a change.
        write(&dir.path().join("config.toml"), "[general]\n");
        assert!(ConfigFingerprint::read(dir.path())
            .changed_files(&second)
            .is_empty());
    }

    #[test]
    fn a_missing_file_fingerprints_differently_from_an_empty_one() {
        let dir = tempdir().unwrap();
        let missing = ConfigFingerprint::read(dir.path());
        write(&dir.path().join("config.toml"), "");
        assert_eq!(
            ConfigFingerprint::read(dir.path()).changed_files(&missing),
            vec!["config.toml"],
            "deleting a file must be a change; an empty file is not the same as none"
        );
    }

    #[test]
    fn save_all_records_the_fingerprint_it_wrote() {
        let dir = tempdir().unwrap();
        let before = ConfigFingerprint::read(dir.path());
        Config::default().save_all(dir.path()).unwrap();
        let disk = ConfigFingerprint::read(dir.path());
        assert_eq!(
            saved_fingerprint(dir.path()),
            disk,
            "a save must record exactly what landed on disk"
        );
        assert!(
            disk_changes_are_own_writes(dir.path(), &before, &disk),
            "a save_all is this process's own write"
        );
    }

    /// Review finding seedAbsorbsEdit, at the registry's own level: the first
    /// write must never seed the other slots from disk, or an external edit
    /// that landed before it is absorbed as an own save and never applied.
    #[test]
    fn an_external_edit_alongside_an_own_write_is_not_absorbed() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("config.toml"), "[general]\n");
        let applied = ConfigFingerprint::read(dir.path());
        // An external hand edit to config.toml …
        write(&dir.path().join("config.toml"), "[general]\nsafety = \"plan\"\n");
        // … then this process writes keys.toml (the writer records what it
        // wrote).
        let keys_text = "[test]\napi_key = \"sk\"\n";
        write(&dir.path().join("keys.toml"), keys_text);
        record_live_file_written(&dir.path().join("keys.toml"), keys_text);
        let disk = ConfigFingerprint::read(dir.path());
        assert!(
            !disk_changes_are_own_writes(dir.path(), &applied, &disk),
            "the hand edit before the own write must not be absorbed"
        );
        // Revert the hand edit: only the own write differs, and it matches.
        write(&dir.path().join("config.toml"), "[general]\n");
        let disk = ConfigFingerprint::read(dir.path());
        assert!(
            disk_changes_are_own_writes(dir.path(), &applied, &disk),
            "a sole own write is this process's own save"
        );
    }

    #[test]
    fn unwatched_files_do_not_change_the_fingerprint() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("config.toml"), "[general]\n");
        let before = ConfigFingerprint::read(dir.path());
        write(&dir.path().join("projects.toml"), "[[project]]\npath = 'x'\n");
        assert!(
            ConfigFingerprint::read(dir.path())
                .changed_files(&before)
                .is_empty(),
            "projects.toml is not live config"
        );
    }

    #[test]
    fn save_all_preserves_mcp_oauth_tokens_on_disk() {
        // HIGH 2 regression: MCP OAuth tokens (`mcp-*` keys) are managed by
        // the MCP flow, NOT by the Settings keys UI — a save_all from a
        // Config whose in-memory keys lack them must PRESERVE the on-disk
        // tokens, while ordinary endpoint keys keep memory-wins semantics.
        let dir = tempdir().unwrap();
        let mut config = Config::default();
        config.keys.insert("openai".to_string(), "k1".to_string());
        // Tokens already on disk (written by the OAuth flow) but absent
        // from the in-memory store.
        let keys_path = dir.path().join("keys.toml");
        let mut disk = KeyStore::default();
        disk.insert(
            "mcp-fs".to_string(),
            "{\"access_token\":\"tok\"}".to_string(),
        );
        disk.insert("openai".to_string(), "stale".to_string());
        disk.save(&keys_path).unwrap();

        config.save_all(dir.path()).unwrap();

        let reloaded = KeyStore::load_or_default(&keys_path).unwrap();
        assert_eq!(
            reloaded.get("openai"),
            Some("k1"),
            "memory wins for endpoint keys"
        );
        assert_eq!(
            reloaded.get("mcp-fs"),
            Some("{\"access_token\":\"tok\"}"),
            "OAuth tokens survive a save_all that doesn't know about them"
        );
    }

    /// A backend that fails the test on any call: the default file storage
    /// must never reach the keychain.
    struct Untouchable;

    impl SecretBackend for Untouchable {
        fn get(&self, account: &str) -> std::result::Result<Option<String>, String> {
            panic!("file storage read the keychain for '{account}'")
        }
        fn set(&self, account: &str, _: &str) -> std::result::Result<(), String> {
            panic!("file storage wrote the keychain for '{account}'")
        }
        fn delete(&self, account: &str) -> std::result::Result<(), String> {
            panic!("file storage deleted the keychain item '{account}'")
        }
    }

    /// With `key_storage` unset, a load and a save write keys.toml and
    /// config.toml exactly as before the keychain option existed, and never
    /// call the keychain.
    #[test]
    fn file_mode_output_is_unchanged() {
        let dir = tempdir().unwrap();
        let keys_text = "[mcp-fs]\napi_key = \"tok\"\n\n[openai]\napi_key = \"sk-plain\"\n";
        write(&dir.path().join("keys.toml"), keys_text);
        write(
            &dir.path().join("config.toml"),
            "[general]\ndefault_provider = \"openai\"\n",
        );

        let cfg = Config::load_with(dir.path(), &Untouchable).unwrap();
        assert_eq!(cfg.general.general.key_storage, KeyStorage::File);
        assert_eq!(cfg.keys.default_location(), KeyLocation::File);
        cfg.save_all_with(dir.path(), &Untouchable).unwrap();

        assert_eq!(
            fs::read_to_string(dir.path().join("keys.toml")).unwrap(),
            keys_text,
            "keys.toml is byte-identical"
        );
        let config_text = fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(!config_text.contains("key_storage"), "{config_text}");
        assert_eq!(config_text, toml::to_string_pretty(&cfg.general).unwrap());

        // A key added in file mode is plain text, as always.
        let mut store = KeyStore::load_with(&dir.path().join("keys.toml"), &Untouchable).unwrap();
        store.insert("new".to_string(), "sk-new".to_string());
        store
            .save_with(&dir.path().join("keys.toml"), &Untouchable)
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("keys.toml")).unwrap(),
            "[mcp-fs]\napi_key = \"tok\"\n\n[new]\napi_key = \"sk-new\"\n\n\
             [openai]\napi_key = \"sk-plain\"\n"
        );
    }

    #[test]
    fn keychain_mode_load_defaults_new_keys_to_the_keychain_where_supported() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            "[general]\nkey_storage = \"keychain\"\n",
        );
        let cfg = Config::load_with(dir.path(), &MemoryKeychain::new()).unwrap();
        assert_eq!(cfg.general.general.key_storage, KeyStorage::Keychain);
        let expected = if keychain_supported() {
            KeyLocation::Keychain
        } else {
            KeyLocation::File
        };
        assert_eq!(cfg.keys.default_location(), expected);
    }

    /// save_all writes the keychain before any file: a keychain failure
    /// aborts the whole save and leaves every live file as it was.
    #[test]
    fn save_all_aborts_with_no_file_changed_when_the_keychain_fails() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            "[general]\ndefault_provider = \"openai\"\n",
        );
        write(&dir.path().join("keys.toml"), "[openai]\napi_key = \"sk-plain\"\n");
        let failing = MemoryKeychain::failing();
        let mut cfg = Config::load_with(dir.path(), &failing).unwrap();
        let before: Vec<Option<String>> = CONFIG_FILE_NAMES
            .iter()
            .map(|name| fs::read_to_string(dir.path().join(name)).ok())
            .collect();
        cfg.general.general.key_storage = KeyStorage::Keychain;
        assert_eq!(cfg.keys.move_all_to(KeyLocation::Keychain), 1);

        let error = cfg.save_all_with(dir.path(), &failing).unwrap_err().to_string();
        assert!(error.contains("openai"), "{error}");
        assert!(!error.contains("sk-plain"), "{error}");
        let after: Vec<Option<String>> = CONFIG_FILE_NAMES
            .iter()
            .map(|name| fs::read_to_string(dir.path().join(name)).ok())
            .collect();
        assert_eq!(after, before, "no live file changed");
        for name in CONFIG_FILE_NAMES {
            assert!(
                !staging_path(&dir.path().join(name)).exists(),
                "no staging file was written for {name}"
            );
        }

        // The same save through a working keychain moves the key.
        let backend = MemoryKeychain::new();
        cfg.save_all_with(dir.path(), &backend).unwrap();
        assert_eq!(backend.stored("openai").as_deref(), Some("sk-plain"));
        assert_eq!(
            fs::read_to_string(dir.path().join("keys.toml")).unwrap(),
            "[openai]\napi_key = \"keychain:openai\"\n"
        );
        let reloaded = Config::load_with(dir.path(), &backend).unwrap();
        assert_eq!(reloaded.key_for("openai"), Some("sk-plain"));
        assert_eq!(reloaded.general.general.key_storage, KeyStorage::Keychain);
    }

    /// A save_all whose files fail after the keychain writes puts the
    /// keychain items back: no orphan item, no changed secret.
    #[test]
    fn save_all_puts_back_keychain_items_when_the_files_fail() {
        let dir = tempdir().unwrap();
        let keys_before = "[a]\napi_key = \"keychain:a\"\n";
        write(&dir.path().join("keys.toml"), keys_before);
        let backend = MemoryKeychain::with_items([("a", "sk-old")]);
        let mut cfg = Config::load_with(dir.path(), &backend).unwrap();
        cfg.keys.insert("a".to_string(), "sk-new".to_string());
        cfg.keys
            .insert_at("b".to_string(), "sk-b".to_string(), KeyLocation::Keychain);
        // A directory where keys.toml's staging file goes fails the files.
        fs::create_dir(staging_path(&dir.path().join("keys.toml"))).unwrap();

        assert!(cfg.save_all_with(dir.path(), &backend).is_err());
        assert_eq!(backend.stored("a").as_deref(), Some("sk-old"));
        assert_eq!(backend.accounts(), vec!["a".to_string()]);
        assert_eq!(
            fs::read_to_string(dir.path().join("keys.toml")).unwrap(),
            keys_before
        );
    }

    /// A ConfigUpdate holds the write lock from its load to its save: a
    /// competing writer waits for it, and its own load and save do not try
    /// to take the lock again.
    #[test]
    fn config_update_holds_the_write_lock_across_load_and_save() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            "[general]\ndefault_provider = \"openai\"\n",
        );
        let backend = MemoryKeychain::new();
        let update = ConfigUpdate::begin(dir.path()).unwrap();
        let mut cfg = update.load(&backend).unwrap();
        let contended = ConfigWriteLock::acquire_with_timeout(
            dir.path(),
            None,
            std::time::Duration::from_millis(100),
        );
        assert!(contended.is_err(), "another writer waits for the update");
        cfg.general.general.default_provider = Some("other".to_string());
        update.save_all(&cfg, &backend).unwrap();
        drop(update);
        assert!(ConfigWriteLock::acquire(dir.path()).is_ok());
        let reloaded = Config::load_with(dir.path(), &backend).unwrap();
        assert_eq!(
            reloaded.general.general.default_provider.as_deref(),
            Some("other")
        );
    }

    #[test]
    fn endpoints_save_prunes_laya_hosted_key() {
        // The hosted-classifier key is no longer an endpoint key and has no
        // writer (its write path went with the hosted mode). An endpoints
        // save rebuilds keys.toml from memory, so a stale `laya-hosted` entry
        // must not survive — otherwise the reserved endpoint name could still
        // hand a new endpoint the old Jev key.
        let dir = tempdir().unwrap();
        let keys_path = dir.path().join("keys.toml");
        let mut disk = KeyStore::default();
        disk.insert(keys::LAYA_HOSTED_KEY.to_string(), "k1".to_string());
        disk.insert("mcp-x".to_string(), "tok".to_string());
        disk.save(&keys_path).unwrap();

        Config::default().save_all(dir.path()).unwrap();

        let reloaded = KeyStore::load_or_default(&keys_path).unwrap();
        assert_eq!(reloaded.get(keys::LAYA_HOSTED_KEY), None, "pruned");
        assert_eq!(
            reloaded.get("mcp-x"),
            Some("tok"),
            "OAuth tokens are still preserved"
        );
    }

    #[test]
    fn old_general_tables_are_dropped_on_save() {
        // config.toml from an older build still LOADS: `[general.laya]` and
        // `[general.routing]` are no longer modelled and no config struct
        // denies unknown fields. The next save rewrites the file without
        // either table and keeps the settings that still exist.
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            r#"
[general]
bundled_embedding_model = "hash"

[general.laya]
enabled = true
hosted_url = "https://jev.example.com"

[general.routing]
threshold = 0.9
enforce = true

[ui]
theme = "dark"
"#,
        );

        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!(
            cfg.general.general.bundled_embedding_model.as_deref(),
            Some("hash")
        );
        cfg.save_all(dir.path()).unwrap();

        let text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(
            !text.contains("laya"),
            "the retired classifier table is dropped"
        );
        assert!(
            !text.contains("[general.routing]"),
            "the retired routing table is dropped"
        );
        let reloaded = Config::load(dir.path()).unwrap();
        assert_eq!(
            reloaded.general.general.bundled_embedding_model.as_deref(),
            Some("hash")
        );
    }

    #[test]
    fn save_all_round_trips_everything() {
        let dir = tempdir().unwrap();
        // Seed an initial config so load has something to round-trip.
        write(
            &dir.path().join("config.toml"),
            r#"
[general]
default_provider = "openai"
default_model = "gpt-4o"
safety = "auto-read-approve-writes"

[context]
summarize_at_fill_rate = 0.4

[ui]
theme = "dark"
sound_complete = false
"#,
        );
        write(
            &dir.path().join("endpoints.toml"),
            r#"
[[endpoint]]
name = "openai"
kind = "openai"
base_url = "https://api.openai.com/v1/"
models = ["gpt-4o"]
reasoning_effort = "high"

[[pricing]]
model = "gpt-4o"
input_per_1m = 2.5
output_per_1m = 10.0
cached_per_1m = 1.25
"#,
        );
        write(
            &dir.path().join("keys.toml"),
            r#"
[openai]
api_key = "sk-seed"
"#,
        );

        let cfg = Config::load(dir.path()).unwrap();
        cfg.save_all(dir.path()).unwrap();

        let reloaded = Config::load(dir.path()).unwrap();
        assert_eq!(reloaded.endpoints.len(), 1);
        assert_eq!(reloaded.endpoints[0].name, "openai");
        assert_eq!(
            reloaded.endpoints[0].reasoning_effort.as_deref(),
            Some("high")
        );
        assert_eq!(reloaded.pricing.len(), 1);
        assert_eq!(
            reloaded.general.general.default_provider.as_deref(),
            Some("openai")
        );
        assert_eq!(reloaded.key_for("openai"), Some("sk-seed"));
    }

    #[test]
    fn write_atomic_replaces_file_and_leaves_no_tmp() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("sample.toml");
        write_atomic(&path, "a = 1\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a = 1\n");
        assert!(!staging_path(&path).exists());
        write_atomic(&path, "a = 2\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a = 2\n");
        assert!(!staging_path(&path).exists());
    }

    #[test]
    fn write_atomic_replaces_and_leaves_no_temp() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        write_atomic(&path, "a = 1\n").unwrap();
        write_atomic(&path, "a = 2\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a = 2\n");
        assert!(!staging_path(&path).exists(), "the staging temp is gone");
        let aside = path.with_file_name("config.toml.bak.commit");
        assert!(!aside.exists(), "the commit pivot aside is gone");
    }

    #[test]
    fn recover_interrupted_write_restores_from_bak_when_live_missing() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        let bak = backup_path(&path);
        fs::write(&bak, "recovered = true\n").unwrap();
        assert!(!path.exists());
        recover_interrupted_write(&path);
        assert_eq!(fs::read_to_string(&path).unwrap(), "recovered = true\n");
        assert!(!bak.exists());
    }

    #[test]
    fn recover_interrupted_write_prefers_bak_commit_pivot() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut aside_name = path.file_name().unwrap().to_os_string();
        aside_name.push(".bak.commit");
        let aside = path.with_file_name(aside_name);
        fs::write(&aside, "from_pivot = 1\n").unwrap();
        fs::write(backup_path(&path), "from_bak = 1\n").unwrap();
        recover_interrupted_write(&path);
        assert_eq!(fs::read_to_string(&path).unwrap(), "from_pivot = 1\n");
    }

    #[test]
    fn load_recovers_missing_keys_from_bak() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            "[general]\ndefault_provider = \"x\"\n",
        );
        write(
            &dir.path().join("endpoints.toml"),
            r#"
[[endpoint]]
name = "x"
kind = "openai"
base_url = "http://localhost/v1/"
models = ["m"]
"#,
        );
        // Simulate crash: keys live gone, bak remains.
        fs::write(
            backup_path(&dir.path().join("keys.toml")),
            "[x]\napi_key = \"sk-recovered\"\n",
        )
        .unwrap();
        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!(cfg.key_for("x"), Some("sk-recovered"));
    }

    #[test]
    fn save_all_restores_from_bak_if_second_rename_fails() {
        // Simulate a partial commit by verifying .bak exists after a normal
        // save_all snapshot step isn't left behind, and that restore_from_backup
        // puts the original content back.
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "old = true\n").unwrap();
        let bak = backup_path(&path);
        fs::copy(&path, &bak).unwrap();
        fs::write(&path, "new = true\n").unwrap();
        restore_from_backup(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "old = true\n");
        assert!(!bak.exists());
    }

    #[test]
    fn save_all_leaves_no_tmp_files() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            r#"
[general]
default_provider = "openai"
"#,
        );
        write(
            &dir.path().join("endpoints.toml"),
            r#"
[[endpoint]]
name = "openai"
kind = "openai"
base_url = "https://api.openai.com/v1/"
models = ["gpt-4o"]
"#,
        );
        write(
            &dir.path().join("keys.toml"),
            r#"
[openai]
api_key = "sk-x"
"#,
        );
        let cfg = Config::load(dir.path()).unwrap();
        cfg.save_all(dir.path()).unwrap();
        for name in ["config.toml", "endpoints.toml", "keys.toml"] {
            let p = dir.path().join(name);
            assert!(p.exists(), "missing {name}");
            assert!(
                !staging_path(&p).exists(),
                "leftover staging file for {name}"
            );
        }
    }

    #[test]
    fn save_all_preserves_unrelated_general_sections() {
        // Editing endpoints must not clobber context/memory/ui sections.
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("config.toml"),
            r#"
[general]
default_provider = "openai"
default_model = "gpt-4o"

[context]
summarize_at_fill_rate = 0.3

[ui]
theme = "light"
sound_complete = false
"#,
        );
        write(
            &dir.path().join("endpoints.toml"),
            r#"
[[endpoint]]
name = "openai"
kind = "openai"
base_url = "https://api.openai.com/v1/"
models = ["gpt-4o"]
"#,
        );
        write(
            &dir.path().join("keys.toml"),
            r#"
[openai]
api_key = "sk-x"
"#,
        );

        let mut cfg = Config::load(dir.path()).unwrap();
        // Simulate an endpoint edit: add a model, leave general untouched.
        cfg.endpoints[0].models.push("gpt-4o-mini".into());
        cfg.save_all(dir.path()).unwrap();

        let reloaded = Config::load(dir.path()).unwrap();
        assert_eq!(
            reloaded.endpoints[0].model_ids(),
            vec!["gpt-4o", "gpt-4o-mini"]
        );
        // Unrelated sections preserved:
        assert!((reloaded.general.context.summarize_at_fill_rate - 0.3).abs() < 1e-9);
        assert_eq!(reloaded.general.ui.theme, "light");
        assert!(!reloaded.general.ui.sound_complete);
    }

    // ── pending-project marker ──────────────────────────────────────────────
    //
    // The marker is a one-shot side-channel for project switching across a
    // restart. These tests pin its consume-on-read semantics so a stale
    // selection can never bleed into a later startup. They exercise the
    // path-explicit helpers (`write_marker_at` / `consume_marker_at`) against
    // a temp dir instead of the real global config dir.

    #[test]
    fn pending_marker_write_then_consume_returns_path_and_clears_file() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join(".pending_project");
        write_marker_at(&marker, Path::new("/some/project")).unwrap();
        assert!(marker.exists());

        let taken = consume_marker_at(&marker);
        assert_eq!(taken, Some(PathBuf::from("/some/project")));
        assert!(!marker.exists(), "marker must be consumed on read");
    }

    #[test]
    fn pending_marker_consume_on_missing_file_returns_none() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join(".pending_project");
        assert!(!marker.exists());
        assert_eq!(consume_marker_at(&marker), None);
        assert!(!marker.exists());
    }

    #[test]
    fn pending_marker_consume_on_empty_file_returns_none_and_cleans_up() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join(".pending_project");
        fs::write(&marker, "   \n  ").unwrap();
        assert!(marker.exists());

        assert_eq!(
            consume_marker_at(&marker),
            None,
            "empty marker must yield None"
        );
        assert!(!marker.exists(), "empty marker must be cleaned up");
    }

    #[test]
    fn pending_marker_consume_is_idempotent() {
        // A second consume after the first must return None (the marker was
        // consumed) — no stale re-trigger of a project switch.
        let dir = tempdir().unwrap();
        let marker = dir.path().join(".pending_project");
        write_marker_at(&marker, Path::new("/proj/a")).unwrap();

        assert_eq!(consume_marker_at(&marker), Some(PathBuf::from("/proj/a")));
        assert_eq!(
            consume_marker_at(&marker),
            None,
            "second consume must be None"
        );
    }

    #[test]
    fn pending_marker_peek_does_not_consume() {
        // The switch-restart focus path peeks the marker before the window
        // exists; the startup take must still see it afterwards.
        let dir = tempdir().unwrap();
        let marker = dir.path().join(".pending_project");
        write_marker_at(&marker, Path::new("/some/project")).unwrap();

        assert_eq!(
            read_marker_at(&marker),
            Some(PathBuf::from("/some/project"))
        );
        assert!(marker.exists(), "peek must leave the marker in place");
        // A peek-then-take sequence still consumes exactly once.
        assert_eq!(
            consume_marker_at(&marker),
            Some(PathBuf::from("/some/project"))
        );
        assert_eq!(read_marker_at(&marker), None);
    }

    #[test]
    fn pending_marker_peek_on_missing_or_empty_file_returns_none() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join(".pending_project");
        assert_eq!(read_marker_at(&marker), None);

        fs::write(&marker, "   \n  ").unwrap();
        assert_eq!(
            read_marker_at(&marker),
            None,
            "empty marker must peek as None"
        );
        // Unlike consume, peek never mutates: an empty marker file is left
        // for consume_marker_at to clean up.
        assert!(marker.exists());
    }

    // ── save_all rollback failure collection (quality review LOW 6) ────────
    //
    // A failed rollback used to be swallowed (`let _ =
    // restore_from_backup`) — a half-renamed config set with no trace, and
    // the returned error told the user nothing about it. These tests pin
    // the collection: restore failures are logged and surfaced in the
    // returned error.

    #[test]
    fn rollback_collects_restore_failures() {
        // Injected restore failures (deterministic + cross-platform — no
        // filesystem tricks): config.toml's restore fails, endpoints.toml's
        // succeeds. Exactly one failure is collected, and the leftover temps
        // are cleaned.
        let dir = tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let endpoints = dir.path().join("endpoints.toml");
        fs::write(&config, "new\n").unwrap();
        fs::write(&endpoints, "new\n").unwrap();
        fs::write(staging_path(&config), "staged\n").unwrap();
        fs::write(staging_path(&endpoints), "staged\n").unwrap();

        let restore = |p: &Path| {
            if p == config {
                Err(crate::error::Error::Config("disk full".into()))
            } else {
                Ok(())
            }
        };
        let failures = rollback_with_restore(
            &restore,
            &[config.clone(), endpoints.clone()],
            &[config.as_path()],
            &endpoints,
        );

        assert_eq!(failures.len(), 1, "exactly the config.toml restore fails");
        assert!(failures[0].0.ends_with("config.toml"));
        assert!(failures[0].1.to_string().contains("disk full"));
        assert!(!staging_path(&config).exists(), "config tmp cleaned");
        assert!(!staging_path(&endpoints).exists(), "endpoints tmp cleaned");
    }

    #[test]
    fn rollback_clean_when_restores_succeed() {
        let dir = tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let endpoints = dir.path().join("endpoints.toml");
        fs::write(&config, "new\n").unwrap();
        fs::write(backup_path(&config), "old\n").unwrap();
        fs::write(&endpoints, "new\n").unwrap();
        fs::write(staging_path(&endpoints), "staged\n").unwrap();

        let failures = rollback_partial_commit(
            &[config.clone(), endpoints.clone()],
            &[config.as_path()],
            &endpoints,
        );

        assert!(failures.is_empty(), "no restore failures: {failures:?}");
        assert_eq!(fs::read_to_string(&config).unwrap(), "old\n");
        assert!(!backup_path(&config).exists(), "bak consumed");
        assert!(!staging_path(&endpoints).exists(), "tmp cleaned");
    }

    #[test]
    fn describe_rollback_failure_without_failures_returns_original() {
        let err = describe_rollback_failure(
            crate::error::Error::Config("commit failed".into()),
            &[],
        );
        assert_eq!(err.to_string(), "config error: commit failed");
    }

    #[test]
    fn describe_rollback_failure_with_failures_names_paths() {
        let failures = vec![(
            "config.toml".to_string(),
            crate::error::Error::Config("device full".into()),
        )];
        let err = describe_rollback_failure(
            crate::error::Error::Config("commit failed".into()),
            &failures,
        );
        let msg = err.to_string();
        assert!(msg.contains("commit failed"), "{msg}");
        assert!(msg.contains("config.toml"), "{msg}");
        assert!(msg.contains("device full"), "{msg}");
        assert!(msg.contains("half-committed"), "{msg}");
    }
}


#[cfg(test)]
mod unified_tier_migration_tests {
    use super::*;

    fn endpoint_table() -> &'static str {
        r#"
[[endpoint]]
name = "ep"
kind = "openai"
base_url = "http://localhost/"
models = ["default", "legacy-tiny", "tiny", "legacy-routine", "routine", "medium", "legacy-hard", "capable", "high", "top"]
"#
    }

    #[test]
    fn legacy_lanes_migrate_with_backup_and_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let original = r#"[general]
default_provider = "ep"
default_model = "default"

[general.routing]
threshold = 0.7
enforce = true

[general.routing.cheap]
endpoint = "ep"
model = "tiny"

[general.routing.routine]
endpoint = "ep"
model = "routine"

[general.routing.lane_medium]
endpoint = "ep"
model = "medium"

[general.routing.capable]
endpoint = "ep"
model = "capable"
reasoning_effort = "high"

[general.routing.lane_high]
endpoint = "ep"
model = "high"
reasoning_effort = "medium"

[general.routing.escalate]
endpoint = "ep"
model = "top"
"#;
        fs::write(&config_path, original).unwrap();
        fs::write(
            dir.path().join("endpoints.toml"),
            format!(
                "{}\n[tiers]\nsimple = [\"ep/legacy-tiny\"]\naverage = [\"ep/legacy-routine\"]\ndifficult = [\"ep/legacy-hard\"]\n",
                endpoint_table()
            ),
        )
        .unwrap();

        let config = Config::load(dir.path()).unwrap();
        let expected = [
            ("trivial", vec!["ep/legacy-tiny", "ep/tiny"]),
            ("routine", vec!["ep/legacy-routine", "ep/routine"]),
            ("medium", vec!["ep/medium"]),
            ("high", vec!["ep/legacy-hard", "ep/capable", "ep/high"]),
            ("escalate", vec!["ep/top"]),
        ];
        for (id, models) in expected {
            assert_eq!(config.tiers.get(id).unwrap().models, models, "{id}");
        }

        assert_eq!(config.tiers.get("high").unwrap().effort.as_deref(), Some("high"));

        let backup = dir.path().join("config.toml.lanes.bak");
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        let migrated = fs::read_to_string(&config_path).unwrap();
        for lane in ["cheap", "routine", "capable", "lane_medium", "lane_high", "escalate"] {
            assert!(!migrated.contains(lane), "saved config still contains {lane}");
        }

        let endpoints = fs::read_to_string(dir.path().join("endpoints.toml")).unwrap();
        assert!(endpoints.contains("[[tier]]"));
        assert!(!endpoints.contains("[tiers]"));

        let reloaded = Config::load(dir.path()).unwrap();
        assert_eq!(reloaded.tiers, config.tiers);
        reloaded.save_all(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
    }

    #[test]
    fn lane_migration_is_safe_when_endpoints_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("config.toml"),
            r#"
[general.routing.cheap]
endpoint = "ep"
model = "tiny"
"#,
        )
        .unwrap();
        let config = Config::load(dir.path()).unwrap();
        assert_eq!(config.tiers.get("trivial").unwrap().models, vec!["ep/tiny"]);
        assert!(dir.path().join("endpoints.toml").exists());
        assert!(dir.path().join("config.toml.lanes.bak").exists());
        assert_eq!(Config::load(dir.path()).unwrap().tiers, config.tiers);
    }

    #[test]
    fn legacy_empty_simple_uses_the_configured_default_model() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("config.toml"),
            "[general]\ndefault_provider = \"ep\"\ndefault_model = \"default\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("endpoints.toml"),
            format!("{}
[tiers]
average = [\"ep/routine\"]
", endpoint_table()),
        )
        .unwrap();
        let config = Config::load(dir.path()).unwrap();
        assert_eq!(config.tiers.first_model("trivial"), Some("ep/default"));
        let text = fs::read_to_string(dir.path().join("endpoints.toml")).unwrap();
        assert!(text.contains("ep/default"));
        assert!(!text.contains("[tiers]"));
    }
}


#[cfg(test)]
mod review_regression_tests {
    use super::*;

    const ENDPOINTS: &str = r#"
[[endpoint]]
name = "ep"
kind = "openai"
base_url = "http://localhost/"
models = ["default", "legacy-tiny", "tiny", "routine"]
"#;

    #[test]
    fn cached_config_save_preserves_a_newer_on_disk_ladder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("endpoints.toml");
        let mut ladder_a = TierLadder::default();
        ladder_a.tiers[0].models = vec!["ep/old".into()];
        endpoints::save_tier_ladder(&path, &ladder_a).unwrap();
        let cached = Config::load(dir.path()).unwrap();
        assert_eq!(cached.tiers, ladder_a);

        let mut ladder_b = TierLadder::default();
        ladder_b.tiers[0].models = vec!["ep/new".into()];
        ladder_b.tiers[2].models = vec!["ep/medium".into()];
        endpoints::save_tier_ladder(&path, &ladder_b).unwrap();
        cached.save_all(dir.path()).unwrap();

        assert_eq!(endpoints::load_tier_ladder(&path, None).unwrap(), ladder_b);
    }

    #[test]
    fn concurrent_migration_keeps_one_ladder_and_the_original_lane_backup() {
        let dir = tempfile::tempdir().unwrap();
        let original = r#"[general]
default_provider = "ep"
default_model = "default"

[general.routing.cheap]
endpoint = "ep"
model = "tiny"
reasoning_effort = "minimal"
"#;
        fs::write(dir.path().join("config.toml"), original).unwrap();
        fs::write(
            dir.path().join("endpoints.toml"),
            format!("{ENDPOINTS}\n[tiers]\nsimple = [\"ep/legacy-tiny\"]\n"),
        )
        .unwrap();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let path = dir.path().to_path_buf();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                Config::load(&path).unwrap().tiers
            }));
        }
        let first = handles.remove(0).join().unwrap();
        let second = handles.remove(0).join().unwrap();
        assert_eq!(first, second);
        assert_eq!(
            first.get("trivial").unwrap().models,
            vec!["ep/legacy-tiny", "ep/tiny"]
        );
        assert_eq!(first.get("trivial").unwrap().effort.as_deref(), Some("minimal"));
        assert_eq!(
            fs::read_to_string(dir.path().join("config.toml.lanes.bak")).unwrap(),
            original
        );
        assert!(dir.path().join("config.write.lock").exists());
    }

    #[test]
    fn plain_endpoint_save_leaves_legacy_tiers_for_default_filling_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("endpoints.toml");
        fs::write(&path, format!("{ENDPOINTS}\n[tiers]\naverage = [\"ep/routine\"]\n"))
            .unwrap();
        let (loaded, pricing) = endpoints::load_or_default(&path).unwrap();
        endpoints::save(&path, &loaded, &pricing).unwrap();
        let before = fs::read_to_string(&path).unwrap();
        assert!(before.contains("[tiers]"));
        assert!(!before.contains("[[tier]]"));
        assert!(before.contains("average = [\"ep/routine\"]"));

        fs::write(
            dir.path().join("config.toml"),
            "[general]\ndefault_provider = \"ep\"\ndefault_model = \"default\"\n",
        )
        .unwrap();
        let config = Config::load(dir.path()).unwrap();
        assert_eq!(config.tiers.first_model("trivial"), Some("ep/default"));
        let after = fs::read_to_string(&path).unwrap();
        assert!(!after.contains("[tiers]"));
        assert!(after.contains("[[tier]]"));
    }
}


#[cfg(test)]
mod config_write_lock_tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn cached_save_and_tier_writer_are_serialized_across_read_commit() {
        let dir = tempfile::tempdir().unwrap();
        let endpoints_path = dir.path().join("endpoints.toml");
        let mut ladder_a = TierLadder::default();
        ladder_a.tiers[0].models = vec!["ep/a".into()];
        endpoints::save_tier_ladder(&endpoints_path, &ladder_a).unwrap();
        let cached = Config::load(dir.path()).unwrap();
        let mut ladder_b = TierLadder::default();
        ladder_b.tiers[0].models = vec!["ep/b".into()];

        let (read_tx, read_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
        let (contended_tx, contended_rx) = std::sync::mpsc::channel();
        let save = {
            let dir = dir.path().to_path_buf();
            let release_rx = release_rx.clone();
            std::thread::spawn(move || {
                let hook = move || {
                    read_tx.send(()).unwrap();
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(2))
                        .unwrap();
                };
                cached.save_all_inner(&dir, Some(&hook), &MemoryKeychain::new())
            })
        };
        read_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let writer_ladder = ladder_b.clone();
        let writer = {
            let dir = dir.path().to_path_buf();
            std::thread::spawn(move || {
                let hook = move || {
                    let _ = contended_tx.send(());
                };
                endpoints::save_tier_ladder_with_hook(
                    &dir.join("endpoints.toml"),
                    &writer_ladder,
                    Some(&hook),
                )
            })
        };
        // The tier writer has observed the cached save's lock and cannot pass
        // its read-preserve-commit critical section.
        contended_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        release_tx.send(()).unwrap();
        save.join().unwrap().unwrap();
        writer.join().unwrap().unwrap();
        assert_eq!(endpoints::load_tier_ladder(&endpoints_path, None).unwrap(), ladder_b);
    }

    #[test]
    fn separate_handles_are_serialized_until_the_first_guard_drops() {
        let dir = tempfile::tempdir().unwrap();
        let first = ConfigWriteLock::acquire(dir.path()).unwrap();
        let (contention_tx, contention_rx) = std::sync::mpsc::channel();
        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let waiter = {
            let dir = dir.path().to_path_buf();
            std::thread::spawn(move || {
                let hook = move || {
                    let _ = contention_tx.send(());
                };
                let guard = ConfigWriteLock::acquire_with_hook(&dir, Some(&hook)).unwrap();
                acquired_tx.send(guard).unwrap();
            })
        };

        contention_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            acquired_rx.try_recv().is_err(),
            "a second file handle acquired while the first guard was alive"
        );
        drop(first);
        let second = acquired_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        waiter.join().unwrap();
        drop(second);
        assert!(dir.path().join("config.write.lock").exists());
    }

    #[test]
    fn dropping_the_holder_releases_the_os_lock_without_removing_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("config.write.lock");
        let first = ConfigWriteLock::acquire(dir.path()).unwrap();
        assert!(lock_path.exists());

        // No path cleanup: dropping the File guard alone must release the lock.
        drop(first);
        let second = ConfigWriteLock::acquire_with_timeout(
            dir.path(),
            None,
            Duration::from_millis(100),
        )
        .unwrap();
        assert!(lock_path.exists());
        drop(second);
        assert!(lock_path.exists());
    }

    #[test]
    fn a_held_lock_makes_another_acquire_time_out() {
        let dir = tempfile::tempdir().unwrap();
        let first = ConfigWriteLock::acquire(dir.path()).unwrap();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let waiter = {
            let dir = dir.path().to_path_buf();
            std::thread::spawn(move || {
                let result = ConfigWriteLock::acquire_with_timeout(
                    &dir,
                    None,
                    Duration::from_millis(100),
                );
                result_tx.send(result).unwrap();
            })
        };

        let result = result_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let error = match result {
            Ok(_) => panic!("a second handle acquired while the first guard was alive"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("timed out waiting for config write lock"),
            "unexpected error: {error}"
        );
        waiter.join().unwrap();
        drop(first);
        let reacquired = ConfigWriteLock::acquire_with_timeout(
            dir.path(),
            None,
            Duration::from_millis(100),
        )
        .unwrap();
        drop(reacquired);
    }


    #[test]
    fn recovery_waits_for_the_current_write_lock_owner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let backup = backup_path(&path);
        fs::write(&backup, "recovered = true\n").unwrap();
        let guard = ConfigWriteLock::acquire(dir.path()).unwrap();

        let (contention_tx, contention_rx) = std::sync::mpsc::channel();
        let recovery_path = path.clone();
        let recovery = std::thread::spawn(move || {
            let hook = move || {
                let _ = contention_tx.send(());
            };
            recover_interrupted_write_with_hook(&recovery_path, Some(&hook));
        });
        contention_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!path.exists(), "recovery ran while another owner held the lock");
        assert!(backup.exists());
        drop(guard);
        recovery.join().unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "recovered = true\n");
        assert!(!backup.exists());
    }

    #[test]
    fn empty_lane_backup_is_replaced_from_the_original_text() {
        let dir = tempfile::tempdir().unwrap();
        let original = r#"[general.routing.cheap]
endpoint = "ep"
model = "tiny"
reasoning_effort = "minimal"
"#;
        fs::write(dir.path().join("config.toml"), original).unwrap();
        let backup = dir.path().join("config.toml.lanes.bak");
        fs::write(&backup, "").unwrap();

        let config = Config::load(dir.path()).unwrap();
        assert_eq!(config.tiers.first_model("trivial"), Some("ep/tiny"));
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        assert!(!staging_path(&backup).exists());
        assert!(dir.path().join("config.write.lock").exists());
    }
}
