// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! `keys.toml` — secrets (API keys only).
//!
//! Each table is keyed by endpoint name and contains an `api_key` field.
//! The `KeyStore` deliberately does **not** implement `Debug` with the key
//! values, to prevent accidental logging.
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

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::error::Result;

/// The fixed `keys.toml` entry holding the bearer key of a hosted
/// Jev-compatible Laya classifier (`[general.laya] hosted_url`). It is not
/// an endpoint name: endpoint saves keep it (see `Config::save_all`), and it
/// is write-only over IPC — Settings learns only whether it is set.
pub const LAYA_HOSTED_KEY: &str = "laya-hosted";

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

/// A store of API keys, keyed by endpoint name.
///
/// This type intentionally does NOT print key values in its `Debug` output.
#[derive(Clone, Default)]
pub struct KeyStore {
    keys: HashMap<String, String>,
}

impl KeyStore {
    /// Load from `keys.toml`, or return an empty store if missing.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path)?;
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let file: KeysFile = toml::from_str(&text)?;
        let keys = file.keys.into_iter().map(|(k, v)| (k, v.api_key)).collect();
        Ok(Self { keys })
    }

    /// Look up the API key for an endpoint by name.
    pub fn get(&self, endpoint_name: &str) -> Option<&str> {
        self.keys.get(endpoint_name).map(|s| s.as_str())
    }

    /// Insert or replace a key for an endpoint.
    pub fn insert(&mut self, endpoint_name: String, key: String) {
        self.keys.insert(endpoint_name, key);
    }

    /// Remove the key stored under `name`; `true` when one was there.
    pub fn remove(&mut self, name: &str) -> bool {
        self.keys.remove(name).is_some()
    }

    /// Number of stored keys.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the store is empty.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Iterate over (name, api_key) pairs.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.keys.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Serialize the store to a TOML string (sorted by endpoint name for
    /// stable output). Used by [`save`] and by `Config::save_all` staging.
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
                .map(|(k, v)| (k.clone(), KeyEntry { api_key: v.clone() }))
                .collect(),
        };
        Ok(toml::to_string_pretty(&file)?)
    }

    /// Write the store to `keys.toml`, serializing each entry as a
    /// `[<endpoint-name>]` table with an `api_key` field. Entries are sorted
    /// by endpoint name so the output is stable across writes. Uses a
    /// temp-file and rename for a crash-safe single-file write, then
    /// restricts the file's permissions to the current user only (Quality
    /// M6 — see [`restrict_permissions`]).
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = self.to_toml_string()?;
        crate::config::write_atomic(path, &text)?;
        // The live-settings watcher must treat this write as this process's own
        // save, not as a hand edit (the MCP token store writes through here on
        // every OAuth refresh).
        crate::config::record_live_file_written(path, &text);
        // Best-effort permission restriction: never block the write on a
        // hardening failure (the secrets are already safely on disk).
        if let Err(e) = restrict_permissions(path) {
            eprintln!(
                "keys: warning — could not restrict permissions on '{}': {e}",
                path.display()
            );
        }
        Ok(())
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
        match self {
            KeySource::File => KeyStore::load_or_default(keys_path)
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
        let store = KeyStore {
            keys: file.keys.into_iter().map(|(k, v)| (k, v.api_key)).collect(),
        };
        assert_eq!(store.get("openai"), Some("sk-xyz"));
        assert_eq!(store.get("missing"), None);
        assert_eq!(store.len(), 1);
        assert!(!store.is_empty());
    }

    #[test]
    fn debug_does_not_leak_keys() {
        let store = KeyStore {
            keys: [("openai".to_string(), "sk-super-secret".to_string())]
                .into_iter()
                .collect(),
        };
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
        store
            .keys
            .insert("openai".to_string(), "sk-abc".to_string());
        store
            .keys
            .insert("ollama-local".to_string(), "dummy".to_string());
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
        store.keys.insert("zeta".to_string(), "k-z".to_string());
        store.keys.insert("alpha".to_string(), "k-a".to_string());
        store.keys.insert("mid".to_string(), "k-m".to_string());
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
        store
            .keys
            .insert("openai".to_string(), "sk-secret".to_string());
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
}
