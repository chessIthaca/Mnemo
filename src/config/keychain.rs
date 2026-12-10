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
//!   (every get answer, found, missing or refused, and every successful set
//!   is remembered; a set or delete clears its account first), so a config
//!   reload does not hit the OS store per key and macOS asks for access at
//!   most once per key per process. Other platforms get a backend whose
//!   every call fails with [`KEYCHAIN_UNSUPPORTED`].
//! - [`MemoryKeychain`] is an in-memory store for tests and bindings: tests
//!   never touch the real OS keychain.
//!
//! Error strings never contain a secret.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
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
/// [`MemoryKeychain::failing_set`] one whose n-th `set` fails,
/// [`MemoryKeychain::case_insensitive`] one that matches accounts ignoring
/// ASCII case (as the Windows Credential Manager does), and
/// [`MemoryKeychain::stored`] / [`MemoryKeychain::accounts`] let a test assert
/// what it holds.
///
/// Its `Debug` output names the accounts, never the secrets.
#[derive(Default)]
pub struct MemoryKeychain {
    items: Mutex<HashMap<String, String>>,
    fail: FailSets,
    /// The `set` calls made so far, failed ones included.
    sets: AtomicUsize,
    /// Accounts match ignoring ASCII case; they are held lowercased.
    fold_case: bool,
}

/// Which [`MemoryKeychain`] `set` calls fail.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum FailSets {
    #[default]
    Never,
    Always,
    /// Only the n-th call (1-based).
    Nth(usize),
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
            fail: FailSets::Always,
            ..Self::default()
        }
    }

    /// This store, with only its `nth` `set` call (1-based, counted from
    /// now) failing: the earlier and later ones work.
    pub fn failing_set(mut self, nth: usize) -> Self {
        self.fail = FailSets::Nth(nth);
        *self.sets.get_mut() = 0;
        self
    }

    /// This store, matching accounts ignoring ASCII case like the Windows
    /// Credential Manager: `OpenAI` and `openai` are one item. Accounts are
    /// held (and listed by [`MemoryKeychain::accounts`]) lowercased.
    pub fn case_insensitive(mut self) -> Self {
        let items = self.items.get_mut().unwrap_or_else(|e| e.into_inner());
        *items = std::mem::take(items)
            .into_iter()
            .map(|(account, secret)| (account.to_ascii_lowercase(), secret))
            .collect();
        self.fold_case = true;
        self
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
            ..Self::default()
        }
    }

    /// The secret stored for `account`, if any.
    pub fn stored(&self, account: &str) -> Option<String> {
        self.lock().get(&self.key(account)).cloned()
    }

    /// Every account the store holds, sorted.
    pub fn accounts(&self) -> Vec<String> {
        let mut accounts: Vec<String> = self.lock().keys().cloned().collect();
        accounts.sort();
        accounts
    }

    fn key(&self, account: &str) -> String {
        if self.fold_case {
            account.to_ascii_lowercase()
        } else {
            account.to_string()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SecretBackend for MemoryKeychain {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self.lock().get(&self.key(account)).cloned())
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        let call = self.sets.fetch_add(1, Ordering::SeqCst) + 1;
        let fails = match self.fail {
            FailSets::Never => false,
            FailSets::Always => true,
            FailSets::Nth(nth) => call == nth,
        };
        if fails {
            return Err(format!("the test keychain refused to store '{account}'"));
        }
        self.lock().insert(self.key(account), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        self.lock().remove(&self.key(account));
        Ok(())
    }
}

impl std::fmt::Debug for MemoryKeychain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryKeychain")
            .field("accounts", &self.accounts())
            .field("fail", &self.fail)
            .field("fold_case", &self.fold_case)
            .finish()
    }
}

/// What [`CachedBackend`] remembers about one account: the last answer the
/// store gave, or the value this process last wrote there.
#[derive(Clone)]
#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
enum Cached {
    Found(String),
    Missing,
    /// The store refused (access denied, a locked keychain, ...): its error
    /// text, which never carries a secret.
    Failed(String),
}

#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
impl Cached {
    fn of(answer: &Result<Option<String>, String>) -> Self {
        match answer {
            Ok(Some(secret)) => Self::Found(secret.clone()),
            Ok(None) => Self::Missing,
            Err(error) => Self::Failed(error.clone()),
        }
    }

    fn answer(&self) -> Result<Option<String>, String> {
        match self {
            Self::Found(secret) => Ok(Some(secret.clone())),
            Self::Missing => Ok(None),
            Self::Failed(error) => Err(error.clone()),
        }
    }
}

/// A cache in front of a backend, for the life of the process: every get
/// answer (a found secret, a miss, a refusal) and every successful set is
/// remembered, so a config reload does not ask the OS store again and macOS
/// asks for access at most once per key per run. A set or delete first
/// clears what is remembered for its account in every letter case (the
/// Windows store matches names ignoring case); a failed set leaves it
/// cleared, as the item's state is then unknown.
///
/// OS calls on one item never overlap: each account (ignoring ASCII case)
/// has its own lock, held across the OS call, because the Windows store does
/// not reliably order operations on one item from different threads and a
/// macOS prompt should be asked once, not once per waiting thread. The cache
/// map's mutex is never held across an OS call, so a slow call (a prompt
/// waiting for the user) never stalls the lookups of other accounts.
#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
struct CachedBackend<B> {
    inner: B,
    cache: Mutex<HashMap<String, Cached>>,
    /// One lock per OS item, keyed by the ASCII-lowercased account.
    items: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
impl<B: SecretBackend> CachedBackend<B> {
    fn new(inner: B) -> Self {
        Self {
            inner,
            cache: Mutex::new(HashMap::new()),
            items: Mutex::new(HashMap::new()),
        }
    }

    fn cached(&self, account: &str) -> Option<Result<Option<String>, String>> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account)
            .map(Cached::answer)
    }

    fn remember(&self, account: &str, entry: Cached) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(account.to_string(), entry);
    }

    /// Forget every answer for `account`, in any letter case.
    fn forget(&self, account: &str) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|cached, _| !cached.eq_ignore_ascii_case(account));
    }

    /// The lock of `account`'s OS item.
    fn item_lock(&self, account: &str) -> Arc<Mutex<()>> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(items.entry(account.to_ascii_lowercase()).or_default())
    }
}

impl<B: SecretBackend> SecretBackend for CachedBackend<B> {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        if let Some(answer) = self.cached(account) {
            return answer;
        }
        let item = self.item_lock(account);
        let _item = item.lock().unwrap_or_else(|e| e.into_inner());
        // Another caller may have asked, or written, while this one waited.
        if let Some(answer) = self.cached(account) {
            return answer;
        }
        let answer = self.inner.get(account);
        self.remember(account, Cached::of(&answer));
        answer
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        let item = self.item_lock(account);
        let _item = item.lock().unwrap_or_else(|e| e.into_inner());
        self.forget(account);
        self.inner.set(account, secret)?;
        self.remember(account, Cached::Found(secret.to_string()));
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let item = self.item_lock(account);
        let _item = item.lock().unwrap_or_else(|e| e.into_inner());
        self.forget(account);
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
        assert!(!error.contains("sk-secret"), "the error text names the secret");
        assert_eq!(store.stored("a"), None);
    }

    #[test]
    fn memory_keychain_debug_names_accounts_only() {
        let store = MemoryKeychain::with_items([("openai", "sk-super-secret")]);
        let debug = format!("{store:?}");
        assert!(debug.contains("openai"), "{debug}");
        assert!(!debug.contains("sk-super-secret"), "{debug}");
    }

    #[test]
    fn memory_keychain_can_fold_case_and_fail_one_set() {
        let store = MemoryKeychain::with_items([("OpenAI", "sk-a")]).case_insensitive();
        assert_eq!(store.get("openai").unwrap().as_deref(), Some("sk-a"));
        store.set("OPENAI", "sk-b").unwrap();
        assert_eq!(store.accounts(), vec!["openai".to_string()]);
        assert_eq!(store.stored("OpenAI").as_deref(), Some("sk-b"));
        store.delete("Openai").unwrap();
        assert!(store.accounts().is_empty());

        let store = MemoryKeychain::new().failing_set(2);
        store.set("a", "sk-a").unwrap();
        assert!(store.set("b", "sk-b").is_err());
        store.set("c", "sk-c").unwrap();
        assert_eq!(store.accounts(), vec!["a".to_string(), "c".to_string()]);
    }

    /// Counts the calls that reach the wrapped store; `get` fails while
    /// `deny` is set.
    #[derive(Default)]
    struct Counting {
        store: MemoryKeychain,
        gets: AtomicUsize,
        deny: std::sync::atomic::AtomicBool,
    }

    impl Counting {
        fn gets(&self) -> usize {
            self.gets.load(Ordering::SeqCst)
        }
    }

    impl SecretBackend for Counting {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            if self.deny.load(Ordering::SeqCst) {
                return Err("access denied".to_string());
            }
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
        assert_eq!(
            cached.inner.gets(),
            1,
            "the second get is served from the cache"
        );
        cached.set("b", "sk-b").unwrap();
        assert_eq!(cached.get("b").unwrap().as_deref(), Some("sk-b"));
        assert_eq!(cached.inner.gets(), 1, "a set is cached too");
        cached.delete("a").unwrap();
        assert_eq!(cached.get("a").unwrap(), None);
        assert_eq!(cached.inner.gets(), 2, "a delete clears the entry");
    }

    #[test]
    fn cache_remembers_misses_and_refusals_until_a_write() {
        let cached = CachedBackend::new(Counting::default());
        // A miss is asked once.
        assert_eq!(cached.get("gone").unwrap(), None);
        assert_eq!(cached.get("gone").unwrap(), None);
        assert_eq!(cached.inner.gets(), 1, "a miss is cached");
        // An item restored outside this process stays unseen until a write
        // or delete through the cache clears the entry.
        cached.inner.store.set("gone", "sk-back").unwrap();
        assert_eq!(cached.get("gone").unwrap(), None);
        assert_eq!(cached.inner.gets(), 1);
        cached.delete("gone").unwrap();
        assert_eq!(cached.get("gone").unwrap(), None);
        assert_eq!(cached.inner.gets(), 2, "a delete clears the cached miss");

        // A refusal is asked once, and a write clears it.
        cached.inner.deny.store(true, Ordering::SeqCst);
        assert_eq!(cached.get("denied").unwrap_err(), "access denied");
        cached.inner.deny.store(false, Ordering::SeqCst);
        assert_eq!(cached.get("denied").unwrap_err(), "access denied");
        assert_eq!(cached.inner.gets(), 3, "a refusal is cached");
        cached.set("denied", "sk-new").unwrap();
        assert_eq!(cached.get("denied").unwrap().as_deref(), Some("sk-new"));
        assert_eq!(cached.inner.gets(), 3);
    }

    #[test]
    fn cache_write_clears_every_letter_case_of_the_account() {
        let cached = CachedBackend::new(Counting {
            store: MemoryKeychain::with_items([("openai", "sk-old")]).case_insensitive(),
            ..Counting::default()
        });
        assert_eq!(cached.get("OpenAI").unwrap().as_deref(), Some("sk-old"));
        cached.set("openai", "sk-new").unwrap();
        assert_eq!(
            cached.get("OpenAI").unwrap().as_deref(),
            Some("sk-new"),
            "a case-insensitive store changed both names"
        );
        cached.delete("OPENAI").unwrap();
        assert_eq!(cached.get("openai").unwrap(), None);
    }

    /// A slow OS call on one account (a macOS prompt waiting for the user)
    /// must not stall a lookup of another: the cache mutex is not held
    /// across the call.
    #[test]
    fn cache_does_not_hold_its_mutex_across_an_os_call() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct Slow {
            entered: Mutex<mpsc::Sender<()>>,
            release: Mutex<mpsc::Receiver<()>>,
        }
        impl SecretBackend for Slow {
            fn get(&self, account: &str) -> Result<Option<String>, String> {
                if account == "slow" {
                    self.entered.lock().unwrap().send(()).unwrap();
                    self.release
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                }
                Ok(Some(format!("sk-{account}")))
            }
            fn set(&self, _: &str, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let cached = Arc::new(CachedBackend::new(Slow {
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        }));
        let slow = {
            let cached = Arc::clone(&cached);
            std::thread::spawn(move || cached.get("slow"))
        };
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();

        let (done_tx, done_rx) = mpsc::channel();
        {
            let cached = Arc::clone(&cached);
            std::thread::spawn(move || done_tx.send(cached.get("fast")).unwrap());
        }
        let fast = done_rx.recv_timeout(Duration::from_secs(5));
        release_tx.send(()).unwrap();
        assert_eq!(
            fast.expect("the other account's lookup finished while the slow call ran")
                .unwrap()
                .as_deref(),
            Some("sk-fast")
        );
        assert_eq!(slow.join().unwrap().unwrap().as_deref(), Some("sk-slow"));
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
