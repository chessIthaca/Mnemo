// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `keys.toml` — secrets (API keys only).
//!
//! Each table is keyed by endpoint name and contains an `api_key` field.
//! The `KeyStore` deliberately does **not** implement `Debug` with the key
//! values, to prevent accidental logging.
//!
//! ## Keychain references (plan 0e0f44ec)
//!
//! An endpoint key may live in the OS keychain instead
//! ([`crate::config::keychain`]): its table then holds the reference
//! `api_key = "keychain:<endpoint>"`, so the file still lists which endpoints
//! have a key. Every entry carries a [`KeyLocation`]:
//! - `File` — the value is in this file (the default, and always for the
//!   MCP OAuth tokens under `mcp-*`);
//! - `Keychain` — the value was read from (or will be written to) the OS
//!   keychain, and only the reference is ever serialized;
//! - `Unresolved` — a reference the keychain could not answer (item deleted
//!   outside Mnemo, access denied, another OS). It is kept byte-for-byte and
//!   reported by [`KeyStore::unresolved`], never dropped or replaced, and the
//!   endpoint counts as having no key.
//!
//! [`KeyStore::save_with`] never loses a key: under the config write lock it
//! writes the keychain first, then the file, and only then deletes keychain
//! items the file no longer references (accounts compared ignoring ASCII
//! case, as the Windows Credential Manager does). A failure puts back the
//! items the save wrote. Two keychain-held names that differ only in letter
//! case are refused.
//!
//! ## File permissions (Quality M6)
//!
//! `keys.toml` is plaintext on disk, so after every write [`KeyStore::save`]
//! calls [`restrict_permissions`] to lock the file down to the current user:
//! - **Unix**: `chmod 0600` (owner read/write only) via
//!   `std::os::unix::fs::PermissionsExt`.
//! - **Windows**: a user-only DACL (the current user's SID gets `GENERIC_ALL`,
//!   everyone else is denied) via `windows-sys`'s `SetNamedSecurityInfoW`.
//!
//! The permission step is **fail-safe**: if it errors (e.g. the SID lookup
//! fails on an unusual Windows configuration), the failure is logged at
//! `warn` but does **not** block the write — the secrets are already safely
//! on disk via the atomic temp-file + rename. A missing restriction is a
//! hardening gap, not a data-loss risk.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::config::keychain::{default_backend, keychain_supported, SecretBackend};
use crate::error::Result;

/// Formerly the hosted Laya classifier's key; the name stays reserved and a
/// stale entry is pruned on save.
pub const LAYA_HOSTED_KEY: &str = "laya-hosted";

/// The `api_key` prefix of a keychain reference: `keychain:<account>`, the
/// account being the endpoint name.
pub const KEYCHAIN_REF_PREFIX: &str = "keychain:";

/// The name prefix of the MCP OAuth token entries: they always stay in the
/// file.
const MCP_TOKEN_PREFIX: &str = "mcp-";

/// Where an entry's key lives (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyLocation {
    /// The value is in `keys.toml`.
    #[default]
    File,
    /// The value is in the OS keychain; the file holds `keychain:<name>`.
    Keychain,
    /// A keychain reference the keychain could not answer: kept as read,
    /// reported, and treated as no key.
    Unresolved,
}

/// One store entry: where it lives and what it holds.
#[derive(Clone)]
struct StoredKey {
    location: KeyLocation,
    /// The key itself for `File` and `Keychain`; for `Unresolved`, the
    /// reference exactly as read (it is written back unchanged).
    value: String,
}

/// The account a keychain reference names, or `None` when `value` is not a
/// reference.
fn reference_account(value: &str) -> Option<&str> {
    value.strip_prefix(KEYCHAIN_REF_PREFIX)
}

fn is_mcp_token(name: &str) -> bool {
    name.starts_with(MCP_TOKEN_PREFIX)
}

/// The keychain accounts `keys.toml` at `path` references right now. A
/// missing or unreadable file references none — the conservative answer, as
/// it only ever decides which keychain items may be deleted.
pub(crate) fn references_on_disk(path: &Path) -> BTreeSet<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeSet::new();
    };
    let Ok(file) = toml::from_str::<KeysFile>(&text) else {
        return BTreeSet::new();
    };
    file.keys
        .into_iter()
        .filter(|(name, _)| !is_mcp_token(name))
        .filter_map(|(_, entry)| reference_account(&entry.api_key).map(str::to_string))
        .collect()
}

/// One entry in `keys.toml`: `[<endpoint-name>]` with an `api_key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyEntry {
    pub api_key: String,
}

/// The wire-format file: a map of endpoint-name → `KeyEntry`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeysFile {
    #[serde(flatten)]
    pub keys: HashMap<String, KeyEntry>,
}

/// A store of API keys, keyed by endpoint name, each with its
/// [`KeyLocation`].
///
/// This type intentionally does NOT print key values in its `Debug` output.
#[derive(Clone, Default)]
pub struct KeyStore {
    keys: HashMap<String, StoredKey>,
    /// Where a key inserted under a new name goes: `File` (the default) or
    /// `Keychain` (`[general] key_storage = "keychain"` on a supported OS).
    default_location: KeyLocation,
}

impl KeyStore {
    /// Load from `keys.toml`, or return an empty store if missing. Keychain
    /// references resolve through the default OS backend
    /// ([`crate::config::keychain::default_backend`]).
    pub fn load_or_default(path: &Path) -> Result<Self> {
        Self::load_with(path, &*default_backend())
    }

    /// Load from `keys.toml` (a missing or empty file is an empty store),
    /// resolving each `keychain:<account>` reference with `backend.get`: a
    /// found secret makes a `Keychain` entry; no item, or an error, makes an
    /// `Unresolved` entry that keeps the reference. The keychain never fails
    /// a load. `mcp-*` entries are always `File`, whatever they hold.
    pub fn load_with(path: &Path, backend: &dyn SecretBackend) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path)?;
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let file: KeysFile = toml::from_str(&text)?;
        let mut store = Self::default();
        for (name, entry) in file.keys {
            let api_key = entry.api_key;
            let stored = match reference_account(&api_key) {
                Some(account) if !is_mcp_token(&name) => match backend.get(account) {
                    Ok(Some(value)) => StoredKey {
                        location: KeyLocation::Keychain,
                        value,
                    },
                    Ok(None) | Err(_) => StoredKey {
                        location: KeyLocation::Unresolved,
                        value: api_key,
                    },
                },
                _ => StoredKey {
                    location: KeyLocation::File,
                    value: api_key,
                },
            };
            store.keys.insert(name, stored);
        }
        Ok(store)
    }

    /// Look up the API key for an endpoint by name. An `Unresolved` entry
    /// has no key.
    pub fn get(&self, endpoint_name: &str) -> Option<&str> {
        self.keys
            .get(endpoint_name)
            .filter(|key| key.location != KeyLocation::Unresolved)
            .map(|key| key.value.as_str())
    }

    /// Where the entry under `name` lives, if there is one.
    pub fn location(&self, name: &str) -> Option<KeyLocation> {
        self.keys.get(name).map(|key| key.location)
    }

    /// The names whose keychain reference could not be read, sorted.
    pub fn unresolved(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .keys
            .iter()
            .filter(|(_, key)| key.location == KeyLocation::Unresolved)
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    }

    /// Where a key inserted under a new name goes: `File` or `Keychain`.
    pub fn default_location(&self) -> KeyLocation {
        self.default_location
    }

    /// Set where a key inserted under a new name goes. Only `File` and
    /// `Keychain` are places; `Unresolved` is ignored.
    pub fn set_default_location(&mut self, location: KeyLocation) {
        if location != KeyLocation::Unresolved {
            self.default_location = location;
        }
    }

    /// The location [`KeyStore::insert`] gives a value stored under `name`:
    /// `mcp-*` names are always `File`; an existing entry keeps its place
    /// (an `Unresolved` one goes where [`reentry_location`] says); a new
    /// name takes the default location.
    pub fn insert_location(&self, name: &str) -> KeyLocation {
        if is_mcp_token(name) {
            return KeyLocation::File;
        }
        match self.keys.get(name).map(|key| key.location) {
            Some(KeyLocation::Unresolved) => reentry_location(keychain_supported()),
            Some(location) => location,
            None => self.default_location,
        }
    }

    /// Insert or replace a key for an endpoint, at the place
    /// [`KeyStore::insert_location`] names.
    pub fn insert(&mut self, endpoint_name: String, key: String) {
        let location = self.insert_location(&endpoint_name);
        self.keys.insert(
            endpoint_name,
            StoredKey {
                location,
                value: key,
            },
        );
    }

    /// Insert or replace an entry at an explicit location (`mcp-*` names are
    /// always `File`). For `Unresolved`, `value` is the reference to keep; a
    /// value that is not a reference is replaced by `keychain:<name>`, so no
    /// plain value can ever be written for an unresolved entry.
    pub fn insert_at(&mut self, name: String, value: String, location: KeyLocation) {
        let stored = if is_mcp_token(&name) {
            StoredKey {
                location: KeyLocation::File,
                value,
            }
        } else if location == KeyLocation::Unresolved {
            let reference = if reference_account(&value).is_some() {
                value
            } else {
                format!("{KEYCHAIN_REF_PREFIX}{name}")
            };
            StoredKey {
                location,
                value: reference,
            }
        } else {
            StoredKey { location, value }
        };
        self.keys.insert(name, stored);
    }

    /// The entry under `name` as an endpoint save carries it
    /// (`patch::apply_endpoints`): the key and its location, or for an
    /// `Unresolved` entry its reference and `Unresolved`.
    pub fn carry(&self, name: &str) -> Option<(String, KeyLocation)> {
        self.keys
            .get(name)
            .map(|key| (key.value.clone(), key.location))
    }

    /// An empty store with this one's default location: the starting point
    /// when a save rebuilds the key set.
    pub fn empty_like(&self) -> Self {
        Self {
            keys: HashMap::new(),
            default_location: self.default_location,
        }
    }

    /// Remove the key stored under `name`; `true` when one was there.
    pub fn remove(&mut self, name: &str) -> bool {
        self.keys.remove(name).is_some()
    }

    /// Number of stored entries (unresolved references included).
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the store is empty.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Iterate over (name, api_key) pairs that have a key (an `Unresolved`
    /// entry has none).
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.keys
            .iter()
            .filter(|(_, key)| key.location != KeyLocation::Unresolved)
            .map(|(name, key)| (name.as_str(), key.value.as_str()))
    }

    /// Move every endpoint key (every entry but the `mcp-*` tokens) to `to`
    /// (`File` or `Keychain`) and make it the default location; returns how
    /// many entries changed place. `Unresolved` entries stay as they are;
    /// `to = Unresolved` moves nothing. The move happens at the next save.
    pub fn move_all_to(&mut self, to: KeyLocation) -> usize {
        if to == KeyLocation::Unresolved {
            return 0;
        }
        let mut moved = 0;
        for (name, key) in &mut self.keys {
            if is_mcp_token(name)
                || key.location == KeyLocation::Unresolved
                || key.location == to
            {
                continue;
            }
            key.location = to;
            moved += 1;
        }
        self.default_location = to;
        moved
    }

    /// Serialize the store to a TOML string (sorted by endpoint name for
    /// stable output). Used by [`save`] and by `Config::save_all` staging.
    ///
    /// `File` entries are written as their value; `Keychain` entries as
    /// `keychain:<name>` and `Unresolved` ones as the reference they were
    /// read with. A keychain-held value is never written.
    pub fn to_toml_string(&self) -> Result<String> {
        use std::collections::BTreeMap;
        #[derive(Serialize)]
        struct OrderedKeysFile {
            #[serde(flatten)]
            keys: BTreeMap<String, KeyEntry>,
        }
        let file = OrderedKeysFile {
            keys: self
                .keys
                .iter()
                .map(|(name, key)| {
                    let api_key = match key.location {
                        KeyLocation::File | KeyLocation::Unresolved => key.value.clone(),
                        KeyLocation::Keychain => format!("{KEYCHAIN_REF_PREFIX}{name}"),
                    };
                    (name.clone(), KeyEntry { api_key })
                })
                .collect(),
        };
        Ok(toml::to_string_pretty(&file)?)
    }

    /// The keychain accounts this store's file text references.
    fn referenced_accounts(&self) -> BTreeSet<String> {
        self.keys
            .iter()
            .filter_map(|(name, key)| match key.location {
                KeyLocation::File => None,
                KeyLocation::Keychain => Some(name.clone()),
                KeyLocation::Unresolved => reference_account(&key.value).map(str::to_string),
            })
            .collect()
    }

    /// Refuse a key set the OS keychain cannot keep apart: a `Keychain`
    /// entry whose account differs from another referenced account only in
    /// ASCII letter case. The Windows Credential Manager matches names
    /// ignoring case, so one key would overwrite the other.
    fn refuse_case_collisions(&self) -> Result<()> {
        let mut accounts: Vec<(&str, &str)> = self
            .keys
            .iter()
            .filter_map(|(name, key)| match key.location {
                KeyLocation::File => None,
                KeyLocation::Keychain => Some((name.as_str(), name.as_str())),
                KeyLocation::Unresolved => {
                    reference_account(&key.value).map(|account| (account, name.as_str()))
                }
            })
            .collect();
        accounts.sort_unstable();
        for (account, name) in &accounts {
            if self.location(name) != Some(KeyLocation::Keychain) {
                continue;
            }
            if let Some((_, other)) = accounts
                .iter()
                .find(|(other, _)| other != account && other.eq_ignore_ascii_case(account))
            {
                let (first, second) = if name <= other { (name, other) } else { (other, name) };
                return Err(crate::error::Error::Config(format!(
                    "The endpoints '{first}' and '{second}' differ only in letter case, and \
                     the OS keychain cannot tell their keys apart. Rename one of them to keep \
                     both keys in the keychain."
                )));
            }
        }
        Ok(())
    }

    /// Save step 2: store every `Keychain` entry in the keychain, under the
    /// config write lock. `on_disk` is what the file on disk references now
    /// ([`references_on_disk`], read under that lock).
    ///
    /// A write is skipped only when the file on disk already references the
    /// account and `backend` (for the OS store: the process-wide cache,
    /// which every delete clears) holds the same value; every other entry is
    /// written. The first failure puts back what this call already wrote
    /// and aborts with an error naming the account, never the key. A key set
    /// with two accounts differing only in letter case is refused before
    /// anything is written. On success the returned [`KeychainWrites`] lets
    /// a save whose file write then fails put the items back.
    pub(crate) fn write_keychain(
        &self,
        on_disk: &BTreeSet<String>,
        backend: &dyn SecretBackend,
    ) -> Result<KeychainWrites> {
        self.refuse_case_collisions()?;
        let mut pending: Vec<(&String, &String)> = self
            .keys
            .iter()
            .filter(|(_, key)| key.location == KeyLocation::Keychain)
            .map(|(name, key)| (name, &key.value))
            .collect();
        pending.sort();
        let mut writes = KeychainWrites::default();
        for (account, value) in pending {
            let prior = match backend.get(account) {
                Ok(Some(held)) if held == *value && on_disk.contains(account) => continue,
                Ok(Some(held)) => Prior::Held(held),
                Ok(None) => Prior::Absent,
                Err(_) => Prior::Unknown,
            };
            if let Err(e) = backend.set(account, value) {
                writes.undo(backend);
                return Err(crate::error::Error::Config(format!(
                    "could not store the key for '{account}' in the OS keychain: {e}"
                )));
            }
            writes.written.push((account.clone(), prior));
        }
        Ok(writes)
    }

    /// Save step 4: delete every keychain account the file referenced before
    /// the save (`before`) and no longer references, comparing accounts
    /// ignoring ASCII case (a case-only rename on the case-insensitive
    /// Windows store keeps the one item). Runs only after the new file is on
    /// disk; a failed delete only warns (the item is orphaned, no key is
    /// lost).
    pub(crate) fn delete_dropped_keychain_items(
        &self,
        before: &BTreeSet<String>,
        backend: &dyn SecretBackend,
    ) {
        let now = self.referenced_accounts();
        for account in before {
            if now.iter().any(|kept| kept.eq_ignore_ascii_case(account)) {
                continue;
            }
            if let Err(e) = backend.delete(account) {
                eprintln!(
                    "keys: warning — could not remove an OS keychain item this store no longer \
                     uses: {e}"
                );
            }
        }
    }

    /// Write the store to `keys.toml` through the default OS keychain
    /// backend; see [`KeyStore::save_with`].
    pub fn save(&self, path: &Path) -> Result<()> {
        self.save_with(path, &*default_backend())
    }

    /// Write the store to `keys.toml`, serializing each entry as a
    /// `[<endpoint-name>]` table with an `api_key` field. Entries are sorted
    /// by endpoint name so the output is stable across writes. Uses a
    /// temp-file and rename for a crash-safe single-file write, then
    /// restricts the file's permissions to the current user only (Quality
    /// M6 — see [`restrict_permissions`]).
    ///
    /// The whole save holds the config write lock, and its order never
    /// loses a key:
    /// 1. read the references the file on disk holds now;
    /// 2. store the `Keychain` values with [`KeyStore::write_keychain`] —
    ///    any failure puts back what it wrote and leaves the file untouched;
    /// 3. write the file — if that fails, the keychain items step 2 wrote
    ///    are put back as they were;
    /// 4. delete each account the old file referenced and the new one does
    ///    not (a failure only warns).
    ///
    /// With no keychain entries and no references on disk the backend is
    /// never called, and the file is exactly what it always was.
    pub fn save_with(&self, path: &Path, backend: &dyn SecretBackend) -> Result<()> {
        let dir = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let _lock = super::ConfigWriteLock::acquire(dir)?;
        let text = self.to_toml_string()?;
        let before = references_on_disk(path);
        let writes = self.write_keychain(&before, backend)?;
        if let Err(e) = crate::config::write_atomic_unlocked(path, &text) {
            writes.undo_unless_committed(path, &text, backend);
            return Err(e);
        }
        // The live-settings watcher must treat this write as this process's own
        // save, not as a hand edit (the MCP token store writes through here on
        // every OAuth refresh).
        crate::config::record_live_file_written(path, &text);
        // Best-effort permission restriction: never block the write on a
        // hardening failure (the secrets are already safely on disk).
        if let Err(e) = restrict_permissions(path) {
            eprintln!("keys: warning — could not restrict permissions on the keys file: {e}");
        }
        self.delete_dropped_keychain_items(&before, backend);
        Ok(())
    }
}

/// Where a key entered again for an `Unresolved` entry goes: the keychain
/// its reference points at where this build has one, else the file (another
/// OS never reaches that keychain, so a keychain write would fail every
/// time and the endpoint would stay without a key).
fn reentry_location(keychain_available: bool) -> KeyLocation {
    if keychain_available {
        KeyLocation::Keychain
    } else {
        KeyLocation::File
    }
}

/// What a keychain account held before a save wrote it.
enum Prior {
    /// No item: undone by deleting the one the save created.
    Absent,
    /// This secret: undone by storing it again.
    Held(String),
    /// The keychain could not say: the write cannot be undone.
    Unknown,
}

/// The keychain items one save wrote ([`KeyStore::write_keychain`]), each
/// with what it held before, so a save that fails afterwards can put them
/// back.
#[derive(Default)]
#[must_use = "a failed save must put the keychain items back"]
pub(crate) struct KeychainWrites {
    written: Vec<(String, Prior)>,
}

impl KeychainWrites {
    /// Put every written item back as it was, the last write first: delete
    /// one the save created, store the old secret of one it replaced. A
    /// failure, or an item whose earlier state was unknown, only warns.
    pub(crate) fn undo(self, backend: &dyn SecretBackend) {
        for (account, prior) in self.written.into_iter().rev() {
            let undone = match prior {
                Prior::Absent => backend.delete(&account),
                Prior::Held(secret) => backend.set(&account, &secret),
                Prior::Unknown => Err("its earlier state is unknown".to_string()),
            };
            if let Err(e) = undone {
                eprintln!(
                    "keys: warning — could not put back an OS keychain item after a failed \
                     save: {e}"
                );
            }
        }
    }

    /// After a failed file write: [`KeychainWrites::undo`], unless the file
    /// at `path` holds `text` after all (the new file landed and references
    /// the items written).
    pub(crate) fn undo_unless_committed(
        self,
        path: &Path,
        text: &str,
        backend: &dyn SecretBackend,
    ) {
        if fs::read_to_string(path).ok().as_deref() != Some(text) {
            self.undo(backend);
        }
    }
}

/// A write-only API-key wrapper (§5.8 :577-580, job 4 D2): the value is
/// zeroized on drop and never rendered by `Debug` — it moves only into
/// the key store's write paths ([`KeyStore::insert`]) through the
/// crate-internal accessor. No `Serialize`/`Deserialize` by design: a
/// binding receives the plain string on its wire and wraps it here.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    /// Wrap a raw key value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The raw value — crate-internal (the store's write paths).
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Where keys come from (§5.8 :578-580, job 4 D2): `keys.toml` under
/// the config dir (the default — the only persistent source), one
/// environment variable, or an in-memory map — a binding or daemon
/// can serve keys WITHOUT plaintext landing on disk. `Env` and
/// `InMemory` are host-managed: the read paths consult them, the
/// write paths refuse (inject keys at construction).
#[derive(Debug, Clone, Default)]
pub enum KeySource {
    /// `keys.toml` under the config dir (the default).
    #[default]
    File,
    /// One environment variable holding THE key (any endpoint name
    /// resolves to it) — host-managed, read-only here.
    Env(String),
    /// An in-memory name → key map, never written to disk.
    InMemory(HashMap<String, String>),
}

impl KeySource {
    /// Whether `endpoint`'s key is available through this source.
    /// `File` loads `keys.toml` from `keys_path` (a missing file = no
    /// keys); `Env` checks the variable; `InMemory` checks the map. No
    /// source ever CREATES or writes the file.
    pub fn has_key(&self, keys_path: &Path, endpoint: &str) -> bool {
        self.has_key_with(keys_path, endpoint, &*default_backend())
    }

    /// [`KeySource::has_key`] with keychain references resolved through
    /// `backend` (the `File` source only). An unresolved reference counts as
    /// no key.
    pub fn has_key_with(
        &self,
        keys_path: &Path,
        endpoint: &str,
        backend: &dyn SecretBackend,
    ) -> bool {
        match self {
            KeySource::File => KeyStore::load_with(keys_path, backend)
                .map(|store| store.get(endpoint).is_some())
                .unwrap_or(false),
            KeySource::Env(var) => std::env::var(var).is_ok(),
            KeySource::InMemory(map) => map.contains_key(endpoint),
        }
    }
}

/// Restrict a file's permissions to the current user only (Quality M6).
///
/// - **Unix**: sets the mode to `0o600` (owner read/write).
/// - **Windows**: replaces the DACL with one granting the current user
///   `GENERIC_ALL` and denying everyone else, via `SetNamedSecurityInfoW`.
///
/// This is best-effort: callers (notably [`KeyStore::save`]) treat an error
/// here as a warning, not a hard failure — the atomic write has already
/// landed the data safely. Returns `Ok(())` on success or when the platform
/// has no restriction to apply.
///
/// Shared with the provider trace log ([`crate::provider::trace`]) so the
/// `.coding/logs/*.jsonl` files — which persist full request/response bodies
/// that may embed secrets — get the same user-only restriction as `keys.toml`.
///
/// Public so the Mnemo2 shell can protect its run file (which carries a
/// bearer token) the same way.
pub fn restrict_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_mode(0o600);
        fs::set_permissions(path, perms)?;
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::GENERIC_ALL;
        use windows_sys::Win32::Security::NO_INHERITANCE;
        restrict_permissions_windows(path, GENERIC_ALL, NO_INHERITANCE)?;
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
    }

    Ok(())
}

/// Restrict a directory to the current user only, including what is created
/// in it later.
///
/// - **Unix**: sets the mode to `0o700`.
/// - **Windows**: the same user-only DACL as [`restrict_permissions`], but
///   inherited by new files and folders inside. Without inheritance a file
///   another process creates there gets an empty DACL, and nobody, its
///   creator included, can open it again.
pub fn restrict_dir_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::SUB_CONTAINERS_AND_OBJECTS_INHERIT;
        use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
        // FILE_ALL_ACCESS, not GENERIC_ALL: an inheritable generic right is
        // split into a second, inherit-only entry.
        restrict_permissions_windows(path, FILE_ALL_ACCESS, SUB_CONTAINERS_AND_OBJECTS_INHERIT)?;
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
    }

    Ok(())
}

/// Windows user-only DACL via `windows-sys` (Quality M6).
///
/// Builds a DACL that grants the current user `access` (full control) with
/// `inheritance`, and attaches it via `SetNamedSecurityInfoW` with
/// `DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION`. The
/// `PROTECTED` flag prevents inherited ACEs from re-granting access, so only
/// the current user can read/write the file.
#[cfg(windows)]
fn restrict_permissions_windows(
    path: &Path,
    access: u32,
    inheritance: windows_sys::Win32::Security::ACE_FLAGS,
) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W, SET_ACCESS, SE_FILE_OBJECT,
        TRUSTEE_IS_SID, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    };

    // 1. Current user's SID (owned bytes; a SID is variable-length).
    let user_sid = current_user_sid()?;

    // 2. One explicit-access entry: the user gets `access` (set, not
    //    merged) with `inheritance`. TRUSTEE_IS_SID means ptstrName points at
    //    the SID bytes (cast to PWSTR — the union is discriminated by the form).
    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: access,
        grfAccessMode: SET_ACCESS,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: 0,
            ptstrName: user_sid.as_ptr() as *mut _,
        },
    };

    // 3. Build the ACL. SetEntriesInAclW allocates it via LocalAlloc.
    let mut new_acl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `ea` is a valid stack struct; `new_acl` receives an ACL the API
    // allocates (freed with LocalFree below). Returns ERROR_SUCCESS (0).
    let rc = unsafe { SetEntriesInAclW(1, &ea, std::ptr::null(), &mut new_acl) };
    if rc != 0 {
        return Err(std::io::Error::from_raw_os_error(rc as i32));
    }

    // 4. Attach the DACL to the file. SE_FILE_OBJECT = 1.
    let path_w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let rc = unsafe {
        SetNamedSecurityInfoW(
            path_w.as_ptr() as *const _,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(), // owner — unchanged
            std::ptr::null_mut(), // group — unchanged
            new_acl as *const _,
            std::ptr::null(), // SACL — unchanged
        )
    };
    // Free the ACL the API allocated (LocalAlloc → LocalFree).
    unsafe { LocalFree(new_acl as *mut _) };
    if rc != 0 {
        return Err(std::io::Error::from_raw_os_error(rc as i32));
    }
    Ok(())
}

/// Obtain the current user's SID as an owned `Vec<u8>` (a `SID` is a
/// variable-length struct; we hold its raw bytes). Used to build the
/// user-only DACL on Windows.
#[cfg(windows)]
fn current_user_sid() -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, IsValidSid, TokenUser, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // Open the current process's token with TOKEN_QUERY.
    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error());
    }

    // First call to learn the required buffer size.
    let mut len: u32 = 0;
    unsafe {
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
    }
    let mut buf = vec![0u8; len as usize];
    let ok =
        unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as *mut _, len, &mut len) };
    if ok == 0 {
        let e = std::io::Error::last_os_error();
        unsafe { CloseHandle(token) };
        return Err(e);
    }
    unsafe { CloseHandle(token) };

    // TOKEN_USER { User: SID_AND_ATTRIBUTES { Sid: PSID, Attributes: u32 } }.
    // The SID pointer aliases into `buf` (which owns the storage).
    let user: &TOKEN_USER = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let sid_ptr: *const u8 = user.User.Sid as *const u8;
    if sid_ptr.is_null() {
        return Err(std::io::Error::other("token user SID is null"));
    }
    if unsafe { IsValidSid(user.User.Sid) } == 0 {
        return Err(std::io::Error::other("invalid user SID"));
    }
    // SID layout: Revision(1) + SubAuthorityCount(1) + IdentifierAuthority(6)
    //             + SubAuthority[SubAuthorityCount](4 each) = 8 + 4*count.
    let sub_auth_count = unsafe { *sid_ptr.add(1) } as usize;
    let sid_len = 8 + 4 * sub_auth_count;
    let sid_bytes = unsafe { std::slice::from_raw_parts(sid_ptr, sid_len) };
    Ok(sid_bytes.to_vec())
}

// Manual Debug impl: never print key values.
impl std::fmt::Debug for KeyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyStore")
            .field("len", &self.keys.len())
            .field("keys", &"<redacted>".to_string())
            .field("default_location", &self.default_location)
            .field("unresolved", &self.unresolved())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_keys() {
        let text = r#"
[openai]
api_key = "sk-abc"

[ollama-local]
api_key = "dummy"
"#;
        let file: KeysFile = toml::from_str(text).unwrap();
        assert_eq!(file.keys.len(), 2);
        assert_eq!(file.keys.get("openai").unwrap().api_key, "sk-abc");
        assert_eq!(file.keys.get("ollama-local").unwrap().api_key, "dummy");
    }

    #[test]
    fn store_lookup() {
        let text = r#"
[openai]
api_key = "sk-xyz"
"#;
        let file: KeysFile = toml::from_str(text).unwrap();
        let mut store = KeyStore::default();
        for (name, entry) in file.keys {
            store.insert(name, entry.api_key);
        }
        assert_eq!(store.get("openai"), Some("sk-xyz"));
        assert_eq!(store.get("missing"), None);
        assert_eq!(store.len(), 1);
        assert!(!store.is_empty());
    }

    #[test]
    fn debug_does_not_leak_keys() {
        let mut store = KeyStore::default();
        store.insert("openai".to_string(), "sk-super-secret".to_string());
        let debug = format!("{:?}", store);
        assert!(
            !debug.contains("sk-super-secret"),
            "key leaked in Debug: {debug}"
        );
        assert!(debug.contains("len"));
    }

    #[test]
    fn save_round_trips_keys() {
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        let mut store = KeyStore::default();
        store.insert("openai".to_string(), "sk-abc".to_string());
        store.insert("ollama-local".to_string(), "dummy".to_string());
        store.save(&path).unwrap();

        // The written file must not be empty and must re-parse to the same map.
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("api_key"));
        let reloaded = KeyStore::load_or_default(&path).unwrap();
        assert_eq!(reloaded.get("openai"), Some("sk-abc"));
        assert_eq!(reloaded.get("ollama-local"), Some("dummy"));
        assert_eq!(reloaded.len(), 2);
    }

    #[test]
    fn remove_drops_only_the_named_key() {
        let mut store = KeyStore::default();
        store.insert(LAYA_HOSTED_KEY.to_string(), "k1".to_string());
        store.insert("openai".to_string(), "sk".to_string());
        assert!(store.remove(LAYA_HOSTED_KEY));
        assert!(!store.remove(LAYA_HOSTED_KEY), "a second remove finds nothing");
        assert_eq!(store.get(LAYA_HOSTED_KEY), None);
        assert_eq!(store.get("openai"), Some("sk"));
    }

    #[test]
    fn save_writes_entries_sorted_by_name() {
        // The on-disk order must be deterministic (sorted by endpoint name) so
        // repeated saves don't churn the file regardless of HashMap iteration
        // order. Insert in non-sorted order and verify the file lists them
        // alphabetically.
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        let mut store = KeyStore::default();
        store.insert("zeta".to_string(), "k-z".to_string());
        store.insert("alpha".to_string(), "k-a".to_string());
        store.insert("mid".to_string(), "k-m".to_string());
        store.save(&path).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let alpha = text.find("[alpha]").unwrap();
        let mid = text.find("[mid]").unwrap();
        let zeta = text.find("[zeta]").unwrap();
        assert!(alpha < mid && mid < zeta, "keys not sorted: {text}");
    }

    #[test]
    fn save_empty_store_writes_empty_file() {
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        KeyStore::default().save(&path).unwrap();
        let reloaded = KeyStore::load_or_default(&path).unwrap();
        assert!(reloaded.is_empty());
    }

    #[test]
    fn save_restricts_permissions_to_user_only() {
        // Quality M6: after save, the file must be restricted to the current
        // user only (Unix 0600; Windows user-only DACL). The save itself must
        // not panic and the data must still round-trip.
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        let mut store = KeyStore::default();
        store.insert("openai".to_string(), "sk-secret".to_string());
        store.save(&path).unwrap();

        // The file exists + round-trips.
        assert!(path.exists());
        let reloaded = KeyStore::load_or_default(&path).unwrap();
        assert_eq!(reloaded.get("openai"), Some("sk-secret"));

        // Platform-specific permission assertion.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o777,
                0o600,
                "keys.toml should be 0600, got {:o}",
                mode
            );
        }
        // On Windows we assert only that save succeeded without panicking —
        // the DACL is applied best-effort and asserting the exact ACE set
        // would couple the test to the OS account layout.
    }

    /// Read a file's DACL state as `(protected, explicit_ace_count)` —
    /// `protected` means no inherited ACE can re-grant access
    /// (`SE_DACL_PROTECTED`). The restrictor's contract is "one explicit ACE,
    /// no inheritance", so a restrictor that silently did nothing fails on
    /// this state instead of on an `unwrap`.
    #[cfg(windows)]
    fn user_only_dacl_state(path: &Path) -> (bool, u32) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
        use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
        use windows_sys::Win32::Security::{
            GetSecurityDescriptorControl, ACL, DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED,
        };

        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut sd: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated and outlives the call; the returned
        // descriptor is owned by us and freed with LocalFree below.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(status, ERROR_SUCCESS, "GetNamedSecurityInfoW failed: {status}");
        let mut control: u16 = 0;
        let mut revision: u32 = 0;
        // SAFETY: `sd` is the live descriptor the call above returned.
        let ok = unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) };
        assert_ne!(ok, 0, "GetSecurityDescriptorControl failed");
        let aces = if dacl.is_null() {
            0
        } else {
            // SAFETY: a non-null DACL from GetNamedSecurityInfoW is a valid ACL.
            unsafe { u32::from((*dacl).AceCount) }
        };
        // SAFETY: `sd` came from GetNamedSecurityInfoW and is ours to free.
        unsafe { LocalFree(sd) };
        (control & SE_DACL_PROTECTED != 0, aces)
    }

    #[test]
    fn restrict_permissions_is_idempotent() {
        // Calling restrict_permissions twice (e.g. across repeated saves) must
        // not error — and it must actually restrict: the permission state is
        // asserted after the first call, and the second call must leave that
        // state unchanged. A restrictor that silently does nothing fails the
        // first assertion.
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        fs::write(&path, "[x]\napi_key = \"k\"\n").unwrap();

        restrict_permissions(&path).unwrap();

        #[cfg(unix)]
        let restricted = {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "keys.toml should be 0600, got {mode:o}");
            mode
        };
        #[cfg(windows)]
        let restricted = {
            let (protected, aces) = user_only_dacl_state(&path);
            assert!(protected, "the DACL must be protected from inherited re-grants");
            assert_eq!(aces, 1, "exactly the current user's ACE, got {aces}");
            (protected, aces)
        };

        restrict_permissions(&path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, restricted, "a second call must not change the mode");
        }
        #[cfg(windows)]
        assert_eq!(
            user_only_dacl_state(&path),
            restricted,
            "a second call must not change the DACL"
        );
    }

    /// A file created in a restricted folder after the fact (by another
    /// process, without restricting it itself) stays readable and removable
    /// by the user: the folder's entry is inherited.
    #[test]
    fn files_created_in_a_restricted_dir_stay_usable() {
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let sub = dir.path().join("run");
        fs::create_dir(&sub).unwrap();
        restrict_dir_permissions(&sub).unwrap();
        restrict_dir_permissions(&sub).unwrap();
        let late = sub.join("late.lock");
        fs::write(&late, "token").unwrap();
        assert_eq!(fs::read_to_string(&late).unwrap(), "token");
        fs::remove_file(&late).unwrap();
        #[cfg(windows)]
        {
            let output = std::process::Command::new("icacls").arg(&sub).output().unwrap();
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            // One inheritable entry for the user, nobody else.
            assert_eq!(text.matches(":(").count(), 1, "{text}");
            assert!(text.contains("(OI)(CI)(F)"), "{text}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&sub).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    // ── Keychain references (plan 0e0f44ec). Every test goes through a
    // MemoryKeychain: none touches the real OS keychain.

    use crate::config::keychain::MemoryKeychain;

    fn keys_file(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn keychain_ref_resolves_on_load() {
        let (_dir, path) = keys_file(
            "[openai]\napi_key = \"keychain:openai\"\n\n[local]\napi_key = \"dummy\"\n",
        );
        let backend = MemoryKeychain::with_items([("openai", "sk-from-keychain")]);
        let store = KeyStore::load_with(&path, &backend).unwrap();
        assert_eq!(store.get("openai"), Some("sk-from-keychain"));
        assert_eq!(store.location("openai"), Some(KeyLocation::Keychain));
        assert_eq!(store.get("local"), Some("dummy"));
        assert_eq!(store.location("local"), Some(KeyLocation::File));
        assert!(store.unresolved().is_empty());
    }

    #[test]
    fn unresolved_ref_is_kept_and_reported() {
        let text = "[gone]\napi_key = \"keychain:gone\"\n\n[openai]\napi_key = \"sk-file\"\n";
        let (_dir, path) = keys_file(text);
        let backend = MemoryKeychain::new();
        let store = KeyStore::load_with(&path, &backend).unwrap();
        assert_eq!(store.get("gone"), None, "an unreadable reference is no key");
        assert_eq!(store.location("gone"), Some(KeyLocation::Unresolved));
        assert_eq!(store.unresolved(), vec!["gone".to_string()]);
        assert!(
            !store.iter().any(|(name, _)| name == "gone"),
            "iter lists keys only"
        );
        // The reference survives a save byte-for-byte, and nothing is
        // written to or deleted from the keychain for it.
        store.save_with(&path, &backend).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(backend.accounts().is_empty());
        // Has-key treats it as no key.
        assert!(!KeySource::File.has_key_with(&path, "gone", &backend));
        assert!(KeySource::File.has_key_with(&path, "openai", &backend));
    }

    #[test]
    fn unresolved_ref_is_kept_byte_for_byte_even_when_hand_edited() {
        // A reference naming another account is kept exactly as written.
        let text = "[alpha]\napi_key = \"keychain:beta\"\n";
        let (_dir, path) = keys_file(text);
        let backend = MemoryKeychain::new();
        KeyStore::load_with(&path, &backend)
            .unwrap()
            .save_with(&path, &backend)
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn keychain_entry_never_serializes_its_value() {
        let mut store = KeyStore::default();
        store.set_default_location(KeyLocation::Keychain);
        store.insert("openai".to_string(), "sk-super-secret".to_string());
        store.insert_at(
            "pinned".to_string(),
            "sk-pinned-secret".to_string(),
            KeyLocation::Keychain,
        );
        // An Unresolved entry given a plain value can never write it either.
        store.insert_at(
            "odd".to_string(),
            "sk-odd-secret".to_string(),
            KeyLocation::Unresolved,
        );
        let text = store.to_toml_string().unwrap();
        assert!(!text.contains("secret"), "a keychain value leaked: {text}");
        assert!(text.contains("api_key = \"keychain:openai\""), "{text}");
        assert!(text.contains("api_key = \"keychain:pinned\""), "{text}");
        assert!(text.contains("api_key = \"keychain:odd\""), "{text}");
        let debug = format!("{store:?}");
        assert!(!debug.contains("secret"), "{debug}");
    }

    #[test]
    fn save_writes_keychain_before_file_and_aborts_on_failure() {
        let before = "[openai]\napi_key = \"sk-plain\"\n";
        let (_dir, path) = keys_file(before);
        let failing = MemoryKeychain::failing();
        let mut store = KeyStore::load_with(&path, &failing).unwrap();
        assert_eq!(store.move_all_to(KeyLocation::Keychain), 1);
        let error = store.save_with(&path, &failing).unwrap_err().to_string();
        assert!(error.contains("openai"), "{error}");
        assert!(!error.contains("sk-plain"), "the error names no key: {error}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            before,
            "a failed keychain write leaves the file untouched"
        );

        // A working keychain holds the value before the file drops it.
        let backend = MemoryKeychain::new();
        store.save_with(&path, &backend).unwrap();
        assert_eq!(backend.stored("openai").as_deref(), Some("sk-plain"));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[openai]\napi_key = \"keychain:openai\"\n"
        );
    }

    #[test]
    fn save_deletes_dropped_keychain_accounts_after_write() {
        let (_dir, path) = keys_file(
            "[keep]\napi_key = \"keychain:keep\"\n\n[old]\napi_key = \"keychain:old\"\n\n\
             [back]\napi_key = \"keychain:back\"\n",
        );
        let backend =
            MemoryKeychain::with_items([("keep", "sk-keep"), ("old", "sk-old"), ("back", "sk-back")]);
        let mut store = KeyStore::load_with(&path, &backend).unwrap();
        // A dropped endpoint, and one moved back to the file.
        assert!(store.remove("old"));
        store.insert_at("back".to_string(), "sk-back".to_string(), KeyLocation::File);
        store.save_with(&path, &backend).unwrap();

        assert_eq!(backend.accounts(), vec!["keep".to_string()]);
        let reloaded = KeyStore::load_with(&path, &backend).unwrap();
        assert_eq!(reloaded.get("back"), Some("sk-back"), "the key moved, not lost");
        assert_eq!(reloaded.location("back"), Some(KeyLocation::File));
        assert_eq!(reloaded.get("keep"), Some("sk-keep"));
        assert_eq!(reloaded.get("old"), None);
    }

    #[test]
    fn save_skips_keychain_writes_it_already_holds() {
        /// Fails every `set`, so any write the store does not skip fails the
        /// save.
        struct NoWrites(MemoryKeychain);
        impl SecretBackend for NoWrites {
            fn get(&self, account: &str) -> std::result::Result<Option<String>, String> {
                self.0.get(account)
            }
            fn set(&self, account: &str, _: &str) -> std::result::Result<(), String> {
                Err(format!("unexpected write of '{account}'"))
            }
            fn delete(&self, account: &str) -> std::result::Result<(), String> {
                self.0.delete(account)
            }
        }
        let (_dir, path) = keys_file("[openai]\napi_key = \"keychain:openai\"\n");
        let backend = NoWrites(MemoryKeychain::with_items([("openai", "sk-a")]));
        let store = KeyStore::load_with(&path, &backend).unwrap();
        // Unchanged loaded values, also through a clone and a rebuilt store.
        store.save_with(&path, &backend).unwrap();
        store.clone().save_with(&path, &backend).unwrap();
        let mut rebuilt = store.empty_like();
        let (value, location) = store.carry("openai").unwrap();
        rebuilt.insert_at("openai".to_string(), value, location);
        rebuilt.save_with(&path, &backend).unwrap();
    }

    /// A write is skipped only when the keychain really holds the value: an
    /// item deleted after the load is written again.
    #[test]
    fn save_recreates_an_item_deleted_between_load_and_save() {
        let (_dir, path) = keys_file("[openai]\napi_key = \"keychain:openai\"\n");
        let backend = MemoryKeychain::with_items([("openai", "sk-a")]);
        let store = KeyStore::load_with(&path, &backend).unwrap();
        backend.delete("openai").unwrap();
        store.save_with(&path, &backend).unwrap();
        assert_eq!(backend.stored("openai").as_deref(), Some("sk-a"));
        assert_eq!(
            KeyStore::load_with(&path, &backend).unwrap().get("openai"),
            Some("sk-a")
        );
    }

    /// Two writers race: one moves the key to the file (deleting the item),
    /// then one that loaded before it saves the key back into the keychain.
    /// The later save must store the item again, not trust its stale load.
    #[test]
    fn save_after_a_racing_move_to_the_file_keeps_the_key() {
        let (_dir, path) = keys_file("[openai]\napi_key = \"keychain:openai\"\n");
        let backend = MemoryKeychain::with_items([("openai", "sk-a")]);
        let stale = KeyStore::load_with(&path, &backend).unwrap();
        let mut racing = KeyStore::load_with(&path, &backend).unwrap();
        assert_eq!(racing.move_all_to(KeyLocation::File), 1);
        racing.save_with(&path, &backend).unwrap();
        assert!(backend.accounts().is_empty());

        stale.save_with(&path, &backend).unwrap();
        let reloaded = KeyStore::load_with(&path, &backend).unwrap();
        assert_eq!(reloaded.get("openai"), Some("sk-a"));
        assert_eq!(reloaded.location("openai"), Some(KeyLocation::Keychain));
    }

    /// On a case-insensitive store (the Windows Credential Manager) a
    /// case-only rename writes the item the old name already held: deleting
    /// the old name would delete the key.
    #[test]
    fn case_only_rename_keeps_the_keychain_item() {
        let (_dir, path) = keys_file("[OpenAI]\napi_key = \"keychain:OpenAI\"\n");
        let backend = MemoryKeychain::with_items([("OpenAI", "sk-a")]).case_insensitive();
        let store = KeyStore::load_with(&path, &backend).unwrap();
        let mut renamed = store.empty_like();
        let (value, location) = store.carry("OpenAI").unwrap();
        renamed.insert_at("openai".to_string(), value, location);
        renamed.save_with(&path, &backend).unwrap();

        assert_eq!(backend.stored("openai").as_deref(), Some("sk-a"));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[openai]\napi_key = \"keychain:openai\"\n"
        );
        let reloaded = KeyStore::load_with(&path, &backend).unwrap();
        assert_eq!(reloaded.get("openai"), Some("sk-a"));
        assert!(reloaded.unresolved().is_empty());
    }

    #[test]
    fn keychain_names_differing_only_in_case_are_refused() {
        let before = "[OpenAI]\napi_key = \"keychain:OpenAI\"\n";
        let (_dir, path) = keys_file(before);
        let backend = MemoryKeychain::with_items([("OpenAI", "sk-a")]).case_insensitive();
        let mut store = KeyStore::load_with(&path, &backend).unwrap();
        store.insert_at("openai".to_string(), "sk-b".to_string(), KeyLocation::Keychain);
        let error = store.save_with(&path, &backend).unwrap_err().to_string();
        assert!(
            error.contains(
                "The endpoints 'OpenAI' and 'openai' differ only in letter case, and the OS \
                 keychain cannot tell their keys apart."
            ),
            "{error}"
        );
        assert!(!error.contains("sk-"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert_eq!(backend.stored("OpenAI").as_deref(), Some("sk-a"), "nothing was written");

        // An unreadable reference collides too; in the file both names are fine.
        let (_dir, path) = keys_file("[OpenAI]\napi_key = \"keychain:OpenAI\"\n");
        let empty = MemoryKeychain::new().case_insensitive();
        let mut store = KeyStore::load_with(&path, &empty).unwrap();
        store.insert_at("openai".to_string(), "sk-b".to_string(), KeyLocation::Keychain);
        assert!(store.save_with(&path, &empty).is_err());
        assert!(empty.accounts().is_empty());
        store.insert_at("openai".to_string(), "sk-b".to_string(), KeyLocation::File);
        store.save_with(&path, &empty).unwrap();
    }

    /// A save that fails part-way puts back the keychain items it already
    /// wrote: a replaced one gets its old secret back, a created one is
    /// deleted.
    #[test]
    fn failed_keychain_write_puts_back_the_items_already_written() {
        // `a` is replaced, then storing `b` (the second set) fails.
        let before = "[a]\napi_key = \"keychain:a\"\n";
        let (_dir, path) = keys_file(before);
        let backend = MemoryKeychain::with_items([("a", "sk-old")]).failing_set(2);
        let mut store = KeyStore::load_with(&path, &backend).unwrap();
        store.insert("a".to_string(), "sk-new".to_string());
        store.insert_at("b".to_string(), "sk-b".to_string(), KeyLocation::Keychain);
        let error = store.save_with(&path, &backend).unwrap_err().to_string();
        assert!(error.contains("'b'"), "{error}");
        assert_eq!(backend.stored("a").as_deref(), Some("sk-old"));
        assert_eq!(backend.accounts(), vec!["a".to_string()]);
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        // Two new items: the one created first is deleted again.
        let (_dir, path) = keys_file("");
        let backend = MemoryKeychain::new().failing_set(2);
        let mut store = KeyStore::default();
        store.set_default_location(KeyLocation::Keychain);
        store.insert("a".to_string(), "sk-a".to_string());
        store.insert("b".to_string(), "sk-b".to_string());
        assert!(store.save_with(&path, &backend).is_err());
        assert!(backend.accounts().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn failed_file_write_puts_back_the_keychain_items() {
        let before = "[a]\napi_key = \"keychain:a\"\n";
        let (dir, path) = keys_file(before);
        let backend = MemoryKeychain::with_items([("a", "sk-old")]);
        let mut store = KeyStore::load_with(&path, &backend).unwrap();
        store.insert("a".to_string(), "sk-new".to_string());
        store.insert_at("b".to_string(), "sk-b".to_string(), KeyLocation::Keychain);
        // A directory where the staging file goes fails the file write.
        fs::create_dir(dir.path().join("keys.toml.tmp")).unwrap();
        assert!(store.save_with(&path, &backend).is_err());
        assert_eq!(backend.stored("a").as_deref(), Some("sk-old"));
        assert_eq!(backend.accounts(), vec!["a".to_string()]);
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn reentered_unresolved_key_goes_to_the_keychain_only_where_there_is_one() {
        assert_eq!(reentry_location(true), KeyLocation::Keychain);
        assert_eq!(reentry_location(false), KeyLocation::File);
        let (_dir, path) = keys_file("[gone]\napi_key = \"keychain:gone\"\n");
        let store = KeyStore::load_with(&path, &MemoryKeychain::new()).unwrap();
        assert_eq!(
            store.insert_location("gone"),
            reentry_location(keychain_supported())
        );
    }

    #[test]
    fn mcp_entries_always_stay_in_the_file() {
        let mut store = KeyStore::default();
        store.set_default_location(KeyLocation::Keychain);
        store.insert("mcp-fs".to_string(), "{\"access_token\":\"tok\"}".to_string());
        store.insert_at("mcp-gh".to_string(), "tok2".to_string(), KeyLocation::Keychain);
        store.insert("openai".to_string(), "sk".to_string());
        assert_eq!(store.location("mcp-fs"), Some(KeyLocation::File));
        assert_eq!(store.location("mcp-gh"), Some(KeyLocation::File));
        assert_eq!(store.location("openai"), Some(KeyLocation::Keychain));

        let mut back = store.clone();
        assert_eq!(back.move_all_to(KeyLocation::File), 1, "only the endpoint key moves");
        assert_eq!(store.move_all_to(KeyLocation::Keychain), 0);
        assert_eq!(store.location("mcp-fs"), Some(KeyLocation::File));

        let (_dir, path) = keys_file("");
        let backend = MemoryKeychain::new();
        store.save_with(&path, &backend).unwrap();
        assert_eq!(backend.accounts(), vec!["openai".to_string()]);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("access_token"), "{text}");
        assert!(text.contains("tok2"), "{text}");

        // An `mcp-*` value that looks like a reference is never resolved.
        let (_dir, path) = keys_file("[mcp-x]\napi_key = \"keychain:mcp-x\"\n");
        let backend = MemoryKeychain::with_items([("mcp-x", "from-keychain")]);
        let loaded = KeyStore::load_with(&path, &backend).unwrap();
        assert_eq!(loaded.get("mcp-x"), Some("keychain:mcp-x"));
        assert_eq!(loaded.location("mcp-x"), Some(KeyLocation::File));
    }

    /// The MCP token store (src/mcp/oauth.rs) loads keys.toml, inserts its
    /// `mcp-*` token and saves on every refresh. In keychain mode that
    /// load-then-save must keep every reference intact and write no
    /// keychain-held value — resolved and unresolved alike.
    #[test]
    fn mcp_style_load_then_save_keeps_references() {
        let text = "[gone]\napi_key = \"keychain:gone\"\n\n\
                    [openai]\napi_key = \"keychain:openai\"\n";
        let (_dir, path) = keys_file(text);
        let backend = MemoryKeychain::with_items([("openai", "sk-secret-openai")]);

        let mut store = KeyStore::load_with(&path, &backend).unwrap();
        store.insert(
            "mcp-fs".to_string(),
            "{\"access_token\":\"tok\"}".to_string(),
        );
        store.save_with(&path, &backend).unwrap();

        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("sk-secret-openai"), "{saved}");
        assert!(saved.contains("[gone]\napi_key = \"keychain:gone\""), "{saved}");
        assert!(saved.contains("[openai]\napi_key = \"keychain:openai\""), "{saved}");
        assert!(saved.contains("access_token"), "{saved}");
        assert_eq!(
            backend.stored("openai").as_deref(),
            Some("sk-secret-openai"),
            "the keychain item is untouched"
        );
        let reloaded = KeyStore::load_with(&path, &backend).unwrap();
        assert_eq!(reloaded.get("openai"), Some("sk-secret-openai"));
        assert_eq!(reloaded.unresolved(), vec!["gone".to_string()]);
    }
}
