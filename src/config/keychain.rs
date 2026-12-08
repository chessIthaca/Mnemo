// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The optional OS keychain for endpoint API keys (plan 0e0f44ec).
//!
//! With `[general] key_storage = "keychain"` on Windows or macOS, each
//! endpoint key lives in the OS store (Windows Credential Manager, macOS
//! Keychain) as one item with service [`KEYCHAIN_SERVICE`] and the endpoint
//! name as its account; `keys.toml` then holds only the reference
//! `api_key = "keychain:<endpoint>"` (see [`crate::config::keys`]).
//!
//! Everything that touches the store goes through [`SecretBackend`]:
//! - [`default_backend`] is the real OS store behind a process-wide cache
//!   (successful gets and sets are cached, deletes evict), so a config reload
//!   does not hit the OS store per key and macOS asks for access at most once
//!   per key per process. Other platforms get a backend whose every call
//!   fails with [`KEYCHAIN_UNSUPPORTED`].
//! - [`MemoryKeychain`] is an in-memory store for tests and bindings: tests
//!   never touch the real OS keychain.
//!
//! Error strings never contain a secret.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The service name every Mnemo keychain item carries; the account is the
/// endpoint name.
pub const KEYCHAIN_SERVICE: &str = "mnemo";

/// The error every keychain call returns on a platform without an OS
/// keychain backend (anything but Windows and macOS). Shown to the user
/// verbatim.
pub const KEYCHAIN_UNSUPPORTED: &str = "The OS keychain is only available on Windows and macOS.";

/// A store of secrets keyed by account name (the endpoint name).
///
/// - `get` answers `Ok(None)` for an account the store does not hold.
/// - Deleting an account the store does not hold is `Ok`.
/// - Error strings never contain the secret.
pub trait SecretBackend: Send + Sync {
    /// The secret stored for `account`, or `None` when there is none.
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    /// Store (create or replace) the secret for `account`.
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    /// Remove the secret for `account`; a missing item is `Ok`.
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// Whether this build has an OS keychain backend: true on Windows and macOS
/// only.
pub fn keychain_supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// The backend the default (non-`_with`) load and save paths use: the cached
/// OS keychain where [`keychain_supported`], else a backend whose every call
/// returns [`KEYCHAIN_UNSUPPORTED`].
///
/// The OS backend is one process-wide instance, so every caller shares its
/// cache.
pub fn default_backend() -> Arc<dyn SecretBackend> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        use std::sync::OnceLock;
        static OS: OnceLock<Arc<CachedBackend<OsKeychain>>> = OnceLock::new();
        let backend: Arc<CachedBackend<OsKeychain>> =
            Arc::clone(OS.get_or_init(|| Arc::new(CachedBackend::new(OsKeychain))));
        backend
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Arc::new(Unsupported)
    }
}

/// The backend of platforms without an OS keychain: every call fails with
/// [`KEYCHAIN_UNSUPPORTED`].
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
struct Unsupported;

impl SecretBackend for Unsupported {
    fn get(&self, _account: &str) -> Result<Option<String>, String> {
        Err(KEYCHAIN_UNSUPPORTED.to_string())
    }

    fn set(&self, _account: &str, _secret: &str) -> Result<(), String> {
        Err(KEYCHAIN_UNSUPPORTED.to_string())
    }

    fn delete(&self, _account: &str) -> Result<(), String> {
        Err(KEYCHAIN_UNSUPPORTED.to_string())
    }
}

/// An in-memory [`SecretBackend`] for tests and bindings: nothing reaches the
/// OS store. [`MemoryKeychain::failing`] builds one whose `set` always fails,
/// and [`MemoryKeychain::stored`] / [`MemoryKeychain::accounts`] let a test
/// assert what it holds.
///
/// Its `Debug` output names the accounts, never the secrets.
#[derive(Default)]
pub struct MemoryKeychain {
    items: Mutex<HashMap<String, String>>,
    fail_set: bool,
}

impl MemoryKeychain {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty store whose `set` always fails (the write-before-file abort
    /// path); `get` and `delete` work.
    pub fn failing() -> Self {
        Self {
            items: Mutex::default(),
            fail_set: true,
        }
    }

    /// A store already holding `items` (account, secret).
    pub fn with_items<A, S>(items: impl IntoIterator<Item = (A, S)>) -> Self
    where
        A: Into<String>,
        S: Into<String>,
    {
        Self {
            items: Mutex::new(
                items
                    .into_iter()
                    .map(|(account, secret)| (account.into(), secret.into()))
                    .collect(),
            ),
            fail_set: false,
        }
    }

    /// The secret stored for `account`, if any.
    pub fn stored(&self, account: &str) -> Option<String> {
        self.lock().get(account).cloned()
    }

    /// Every account the store holds, sorted.
    pub fn accounts(&self) -> Vec<String> {
        let mut accounts: Vec<String> = self.lock().keys().cloned().collect();
        accounts.sort();
        accounts
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SecretBackend for MemoryKeychain {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self.lock().get(account).cloned())
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        if self.fail_set {
            return Err(format!("the test keychain refused to store '{account}'"));
        }
        self.lock().insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        self.lock().remove(account);
        Ok(())
    }
}

impl std::fmt::Debug for MemoryKeychain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryKeychain")
            .field("accounts", &self.accounts())
            .field("fail_set", &self.fail_set)
            .finish()
    }
}

/// A cache in front of a backend: successful gets (a found secret) and sets
/// are remembered, deletes evict. A miss and an error are not cached, so an
/// item restored outside Mnemo is found on the next load.
///
/// One mutex serializes every call through it, cache and OS store alike: the
/// Windows store does not reliably order operations on one item from
/// different threads, and a macOS access prompt is asked once rather than
/// once per waiting thread.
#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
struct CachedBackend<B> {
    inner: B,
    cache: Mutex<HashMap<String, String>>,
}

#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
impl<B: SecretBackend> CachedBackend<B> {
    fn new(inner: B) -> Self {
        Self {
            inner,
            cache: Mutex::new(HashMap::new()),
        }
    }
}

impl<B: SecretBackend> SecretBackend for CachedBackend<B> {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(secret) = cache.get(account) {
            return Ok(Some(secret.clone()));
        }
        let found = self.inner.get(account)?;
        if let Some(secret) = &found {
            cache.insert(account.to_string(), secret.clone());
        }
        Ok(found)
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        // Evict first: a failed write leaves the OS item in an unknown state.
        cache.remove(account);
        self.inner.set(account, secret)?;
        cache.insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.remove(account);
        self.inner.delete(account)
    }
}

/// The OS keychain through the `keyring` crate: the Windows Credential
/// Manager (a generic credential named `<account>.mnemo`) or the macOS
/// login Keychain (a generic password, service `mnemo`). Uncached: the
/// process-wide instance [`default_backend`] hands out wraps it in a
/// [`CachedBackend`].
#[cfg(any(windows, target_os = "macos"))]
struct OsKeychain;

#[cfg(any(windows, target_os = "macos"))]
impl OsKeychain {
    fn entry(account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(|e| describe_keyring_error(&e))
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl SecretBackend for OsKeychain {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match Self::entry(account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(describe_keyring_error(&e)),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        Self::entry(account)?
            .set_password(secret)
            .map_err(|e| describe_keyring_error(&e))
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(describe_keyring_error(&e)),
        }
    }
}

/// A keyring error as text that never carries secret bytes: the variants
/// that hold the retrieved data are described without it. The callers name
/// the account.
#[cfg(any(windows, target_os = "macos"))]
fn describe_keyring_error(error: &keyring::Error) -> String {
    match error {
        keyring::Error::BadEncoding(_) => "the stored key is not valid UTF-8".to_string(),
        keyring::Error::BadDataFormat(..) => "the stored key is malformed".to_string(),
        keyring::Error::Ambiguous(items) => format!("{} keychain items match", items.len()),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_keychain_round_trips_and_deletes_missing_items() {
        let store = MemoryKeychain::new();
        assert_eq!(store.get("a").unwrap(), None);
        store.set("a", "sk-a").unwrap();
        assert_eq!(store.get("a").unwrap().as_deref(), Some("sk-a"));
        assert_eq!(store.stored("a").as_deref(), Some("sk-a"));
        store.delete("a").unwrap();
        store.delete("a").unwrap();
        assert!(store.accounts().is_empty());
    }

    #[test]
    fn failing_memory_keychain_refuses_set_without_the_secret() {
        let store = MemoryKeychain::failing();
        let error = store.set("a", "sk-secret").unwrap_err();
        assert!(!error.contains("sk-secret"), "{error}");
        assert_eq!(store.stored("a"), None);
    }

    #[test]
    fn memory_keychain_debug_names_accounts_only() {
        let store = MemoryKeychain::with_items([("openai", "sk-super-secret")]);
        let debug = format!("{store:?}");
        assert!(debug.contains("openai"), "{debug}");
        assert!(!debug.contains("sk-super-secret"), "{debug}");
    }

    /// Counts the calls that reach the wrapped store.
    #[derive(Default)]
    struct Counting {
        store: MemoryKeychain,
        gets: std::sync::atomic::AtomicUsize,
    }

    impl SecretBackend for Counting {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.store.get(account)
        }
        fn set(&self, account: &str, secret: &str) -> Result<(), String> {
            self.store.set(account, secret)
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.store.delete(account)
        }
    }

    #[test]
    fn cache_answers_repeat_gets_and_forgets_deleted_items() {
        let cached = CachedBackend::new(Counting::default());
        cached.inner.store.set("a", "sk-a").unwrap();
        assert_eq!(cached.get("a").unwrap().as_deref(), Some("sk-a"));
        assert_eq!(cached.get("a").unwrap().as_deref(), Some("sk-a"));
        let gets = || cached.inner.gets.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(gets(), 1, "the second get is served from the cache");
        cached.set("b", "sk-b").unwrap();
        assert_eq!(cached.get("b").unwrap().as_deref(), Some("sk-b"));
        assert_eq!(gets(), 1, "a set is cached too");
        cached.delete("a").unwrap();
        assert_eq!(cached.get("a").unwrap(), None);
        assert_eq!(gets(), 2, "a delete evicts");
    }

    #[test]
    fn unsupported_backend_reports_the_platform_note() {
        assert_eq!(Unsupported.get("a").unwrap_err(), KEYCHAIN_UNSUPPORTED);
        assert_eq!(Unsupported.set("a", "k").unwrap_err(), KEYCHAIN_UNSUPPORTED);
        assert_eq!(Unsupported.delete("a").unwrap_err(), KEYCHAIN_UNSUPPORTED);
    }

    #[test]
    fn keychain_is_supported_on_windows_and_macos_only() {
        assert_eq!(
            keychain_supported(),
            cfg!(windows) || cfg!(target_os = "macos")
        );
    }

    /// The one test that touches the real OS keychain: a unique throwaway
    /// account is stored, read back through a fresh, uncached `OsKeychain`,
    /// deleted, and confirmed gone. The item is deleted even when an
    /// assertion fails. Run it with
    /// `cargo test -p mnemo --lib os_keychain_round_trip -- --ignored`.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    #[ignore = "touches the real OS keychain"]
    fn os_keychain_round_trip() {
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = OsKeychain.delete(&self.0);
            }
        }

        let account = format!("mnemo-test-{}", uuid::Uuid::new_v4());
        let _cleanup = Cleanup(account.clone());
        let secret = format!("sk-test-{}", uuid::Uuid::new_v4());

        OsKeychain
            .set(&account, &secret)
            .expect("store the test item");
        let read = OsKeychain.get(&account).expect("read the test item back");
        assert_eq!(read.as_deref(), Some(secret.as_str()));
        OsKeychain.delete(&account).expect("delete the test item");
        assert_eq!(OsKeychain.get(&account).expect("read after delete"), None);
        OsKeychain
            .delete(&account)
            .expect("deleting a missing item is Ok");
    }
}
