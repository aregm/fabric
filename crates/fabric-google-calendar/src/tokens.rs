//! Token storage (section 4, PD11, PD12).
//!
//! Only the refresh token is stored, one item per account, in a [`TokenStore`]. Access tokens
//! live in memory in an [`AccessCache`]. [`forget`] removes an account from both in one step,
//! so no access token outlives its refresh token. [`MemoryTokenStore`] keeps the tokens in
//! memory; on macOS the Keychain store (`keychain::KeychainTokenStore`) keeps them in the
//! Keychain. Both name an account's item by [`token_ref`].

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use fabric_desktop_contracts::scalar::Id;

use crate::http::Deadline;
use crate::secret::Secret;

/// Why the token store failed. Fixed labels only (section 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenStoreError {
    /// The person refused access (Keychain: `errSecUserCanceled`, `errSecAuthFailed`).
    /// Rejected `account_authentication_required` for a call.
    Refused,
    /// The store cannot be read now (Keychain: `errSecInteractionNotAllowed`, the Mac is
    /// locked). Transient for a call.
    Locked,
    /// Any other failure, with the store's status number. Rejected for a call.
    Failed {
        /// The store's status number.
        status: i32,
    },
}

impl fmt::Display for TokenStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenStoreError::Refused => f.write_str("the token store refused access"),
            TokenStoreError::Locked => f.write_str("the token store is locked"),
            TokenStoreError::Failed { status } => {
                write!(f, "the token store failed with status {status}")
            }
        }
    }
}

impl std::error::Error for TokenStoreError {}

/// Where refresh tokens are kept, one per account (section 4). The account id is the broker's
/// (`account-<32 hex>`), never the address.
pub trait TokenStore: Send {
    /// The account's refresh token, or `None` when the store holds none.
    fn read(&self, account: &Id) -> Result<Option<Secret>, TokenStoreError>;
    /// Stores the account's refresh token, replacing an older one.
    fn write(&mut self, account: &Id, refresh_token: &Secret) -> Result<(), TokenStoreError>;
    /// Deletes the account's refresh token. Deleting what is not there is `Ok`.
    fn delete(&mut self, account: &Id) -> Result<(), TokenStoreError>;
}

/// Locks `mutex`, recovering the map from a panic in another holder: the maps hold plain
/// values with no invariant a panic could break.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The in-memory token store of every run with the test key source, and of the tests (section 4).
/// Clones share one map, so the sign-in worker and the provider worker see the same tokens.
/// Its tokens end with the process.
#[derive(Clone, Default)]
pub struct MemoryTokenStore {
    tokens: Arc<Mutex<HashMap<Id, Secret>>>,
}

impl MemoryTokenStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> MemoryTokenStore {
        MemoryTokenStore::default()
    }

    /// How many accounts hold a token.
    #[must_use]
    pub fn len(&self) -> usize {
        lock(&self.tokens).len()
    }

    /// Whether no account holds a token.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        lock(&self.tokens).is_empty()
    }
}

impl TokenStore for MemoryTokenStore {
    fn read(&self, account: &Id) -> Result<Option<Secret>, TokenStoreError> {
        Ok(lock(&self.tokens)
            .get(account)
            .map(|token| Secret::from(token.expose())))
    }

    fn write(&mut self, account: &Id, refresh_token: &Secret) -> Result<(), TokenStoreError> {
        lock(&self.tokens).insert(account.clone(), Secret::from(refresh_token.expose()));
        Ok(())
    }

    fn delete(&mut self, account: &Id) -> Result<(), TokenStoreError> {
        lock(&self.tokens).remove(account);
        Ok(())
    }
}

/// Prints how many accounts, never a token or an account id.
impl fmt::Debug for MemoryTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MemoryTokenStore({} accounts)", self.len())
    }
}

/// Access tokens in memory: account id to the token and the time it ends, in Unix ms (3.8,
/// section 4). Clones share one map.
///
/// Each account also has a generation, which [`AccessCache::drop_account`], [`forget`] and a
/// sign-in's write (`AccessCache::sign_in_with`) raise. A refresh reads it before it reads the
/// refresh token, and keeps what the refresh returned only when it is unchanged: a refresh
/// that was under way when the account was forgotten, or signed in again, stores nothing
/// (section 4). The cache also remembers whether the last raise was a forget, so that such a
/// refresh can tell the two apart (`oauth::access`).
#[derive(Clone, Default)]
pub struct AccessCache {
    inner: Arc<Mutex<CacheInner>>,
}

#[derive(Default)]
struct CacheInner {
    tokens: HashMap<Id, (Secret, u64)>,
    /// Raised by every forget and every sign-in's write; an account never forgotten or signed
    /// in is at 0.
    generations: HashMap<Id, u64>,
    /// The accounts whose generation was last raised by a forget, or by a sign-in whose write
    /// failed.
    forgotten: HashSet<Id>,
}

impl CacheInner {
    fn generation(&self, account: &Id) -> u64 {
        self.generations.get(account).copied().unwrap_or(0)
    }

    /// Drops the account's access token and raises its generation.
    fn raise(&mut self, account: &Id) {
        self.tokens.remove(account);
        let generation = self.generation(account).wrapping_add(1);
        self.generations.insert(account.clone(), generation);
    }

    /// Drops the account's access token, raises its generation and marks it forgotten.
    fn forget(&mut self, account: &Id) {
        self.raise(account);
        self.forgotten.insert(account.clone());
    }
}

impl AccessCache {
    /// An empty cache.
    #[must_use]
    pub fn new() -> AccessCache {
        AccessCache::default()
    }

    /// The account's access token when it ends later than `now_ms + margin_ms`; otherwise
    /// `None`, and the caller refreshes (3.8: a margin of 60 s).
    #[must_use]
    pub fn get_valid(&self, account: &Id, now_ms: u64, margin_ms: u64) -> Option<Secret> {
        let inner = lock(&self.inner);
        let (token, ends_at_ms) = inner.tokens.get(account)?;
        (*ends_at_ms > now_ms.saturating_add(margin_ms)).then(|| Secret::from(token.expose()))
    }

    /// Keeps `token` for the account until `ends_at_ms`, replacing an older one.
    pub fn put(&self, account: &Id, token: Secret, ends_at_ms: u64) {
        lock(&self.inner)
            .tokens
            .insert(account.clone(), (token, ends_at_ms));
    }

    /// Forgets the account in the cache: drops its access token, raises its generation and
    /// marks it forgotten, so that a refresh under way for it stores nothing when it returns
    /// (section 4). It deletes nothing from the store; [`forget`] uses
    /// `AccessCache::forget_with`, and a refresh that finds no stored token
    /// `AccessCache::forget_if_current`.
    pub fn drop_account(&self, account: &Id) {
        lock(&self.inner).forget(account);
    }

    /// Forgets the account in the cache and runs `delete` in the same section under the cache's
    /// lock: the access token is dropped, the generation raised and the account marked
    /// forgotten, then `delete` runs, and its answer is given. The cached token is dropped
    /// whatever `delete` answers (section 4).
    ///
    /// With the provider worker on another thread, a refresh could otherwise read the
    /// generation after the cache was forgotten and the refresh token before it was deleted,
    /// and then write a rotated refresh token after the delete. Under the lock, a refresh that
    /// read the generation before keeps nothing ([`AccessCache::put_if_current`] finds another
    /// generation and runs nothing), and when `delete` succeeded, one that reads it after finds
    /// no stored token. When `delete` fails, the refresh token stays in the store and a later
    /// refresh would find it: the adapter relies on the core, which sends no order for an
    /// account it disconnected and deletes again at its next start (phase 2 design D.8.3,
    /// D.8.4). The lock order is the one `put_if_current` has: the cache's lock, then the
    /// store. `delete` must not call the cache: its lock is not re-entrant.
    pub(crate) fn forget_with(
        &self,
        account: &Id,
        delete: impl FnOnce() -> Result<(), TokenStoreError>,
    ) -> Result<(), TokenStoreError> {
        let mut inner = lock(&self.inner);
        inner.forget(account);
        delete()
    }

    /// Forgets the account as [`AccessCache::forget_with`] does, but only when its generation
    /// is still `generation`, in one section under the cache's lock: a refresh answered
    /// `invalid_grant`, or one that finds no stored token, forgets the account only when no forget and no sign-in came while it was
    /// under way (section 4). Gives `None`, and runs nothing, when the generation is another;
    /// otherwise `delete`'s answer. `delete` must not call the cache: its lock is not
    /// re-entrant.
    pub(crate) fn forget_if_current(
        &self,
        account: &Id,
        generation: u64,
        delete: impl FnOnce() -> Result<(), TokenStoreError>,
    ) -> Option<Result<(), TokenStoreError>> {
        let mut inner = lock(&self.inner);
        if inner.generation(account) != generation {
            return None;
        }
        inner.forget(account);
        Some(delete())
    }

    /// A sign-in's write, in one section under the cache's lock (section 4, W05 3.3): drops the
    /// account's access token and raises its generation, runs `write` (the store's write of
    /// the new refresh token), and when `write` is `Ok` clears the account's forgotten mark and
    /// keeps `token` until `ends_at_ms`. When `write` fails, nothing is cached, the generation
    /// stays raised, the account counts as forgotten, and the error is given.
    ///
    /// A refresh of the old refresh token under way on the provider worker read the generation
    /// before: it keeps nothing, writes no rotated refresh token over the new one, and forgets
    /// nothing ([`AccessCache::put_if_current`] and [`AccessCache::forget_if_current`] find
    /// another generation). The lock order is the sign-in's turn, then the cache's lock, then
    /// the store. `write` must not call the cache: its lock is not re-entrant.
    pub(crate) fn sign_in_with(
        &self,
        account: &Id,
        token: Secret,
        ends_at_ms: u64,
        write: impl FnOnce() -> Result<(), TokenStoreError>,
    ) -> Result<(), TokenStoreError> {
        let mut inner = lock(&self.inner);
        inner.raise(account);
        match write() {
            Ok(()) => {
                inner.forgotten.remove(account);
                inner.tokens.insert(account.clone(), (token, ends_at_ms));
                Ok(())
            }
            Err(error) => {
                inner.forgotten.insert(account.clone());
                Err(error)
            }
        }
    }

    /// Whether the account's generation was last raised by a forget (or by a sign-in whose
    /// write failed), not by a sign-in that stored its token. A refresh that found its
    /// generation stale asks it to choose its answer (`oauth::access`).
    pub(crate) fn is_forgotten(&self, account: &Id) -> bool {
        lock(&self.inner).forgotten.contains(account)
    }

    /// Drops the account's access token only, after a 401 from a Calendar call (3.8). This is
    /// not a forget: the generation stays, and a refresh under way still keeps its token.
    pub fn drop_token(&self, account: &Id) {
        lock(&self.inner).tokens.remove(account);
    }

    /// The account's generation, read by a refresh before it reads the refresh token.
    pub(crate) fn generation(&self, account: &Id) -> u64 {
        lock(&self.inner).generation(account)
    }

    /// When the account's generation is still `generation`: runs `first` and then keeps
    /// `token` until `ends_at_ms`, both under the cache's lock, so that no [`forget`] and no
    /// sign-in's write (`AccessCache::sign_in_with`) can come between them; one that follows
    /// deletes or replaces what `first` stored. Otherwise does nothing. Gives whether the
    /// token was kept.
    pub(crate) fn put_if_current(
        &self,
        account: &Id,
        generation: u64,
        token: Secret,
        ends_at_ms: u64,
        first: impl FnOnce(),
    ) -> bool {
        let mut inner = lock(&self.inner);
        if inner.generation(account) != generation {
            return false;
        }
        first();
        inner.tokens.insert(account.clone(), (token, ends_at_ms));
        true
    }
}

/// Prints how many accounts, never a token or an account id.
impl fmt::Debug for AccessCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AccessCache({} accounts)",
            lock(&self.inner).tokens.len()
        )
    }
}

/// Why an account's sign-in is gone (3.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthLostCause {
    /// Google no longer honours the refresh token (`invalid_grant`, `admin_policy_enforced`,
    /// a token whose scopes changed). The account must sign in again.
    GrantEnded,
    /// Google no longer accepts the client (`invalid_client`, `unauthorized_client`). Signing
    /// in again will not help until the client is repaired.
    ClientRejected,
}

/// Why no access token could be had for a call (3.8, section 4). In every case nothing was
/// sent to the Calendar host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessFailure {
    /// The refresh was not answered, or answered with a failure that may pass, or the token
    /// store is locked. Transient for the call.
    Transient,
    /// The account's sign-in is gone. Its cached access token is dropped. Its stored refresh
    /// token was deleted, with three exceptions: none was stored; the store refused or failed
    /// the delete, and the token stays stored (RK26); a sign-in whose write failed overtook the
    /// refresh, and nothing was deleted. Rejected `account_authentication_required` for the
    /// call.
    AuthLost(AuthLostCause),
    /// The token store refused or failed (`Refused` or `Failed`, never `Locked`). Rejected
    /// `account_authentication_required` for the call.
    Store(TokenStoreError),
}

/// Where a Calendar call gets the access token of its account (3.8). `oauth::access`
/// implements it with the token store, the cache and the token endpoint; a test may implement
/// it with fixed tokens.
pub trait AccessTokens: Send {
    /// The account's access token, valid for at least 60 s more, refreshed when needed. One
    /// refresh attempt at most, inside `deadline`.
    fn access_token(&mut self, account: &Id, deadline: Deadline) -> Result<Secret, AccessFailure>;
    /// Drops the account's cached access token, after a 401 from a Calendar call (3.8). This
    /// is not a forget: the stored refresh token stays.
    fn drop_cached(&mut self, account: &Id);
}

/// The name of an account's stored token: `refresh-token-v1.<account id>` (section 4, PD12,
/// OQ4). The one function that builds it: the account link gives it as the token reference of
/// a sign-in, and the Keychain store names its item with it.
#[must_use]
pub fn token_ref(account: &Id) -> String {
    format!("refresh-token-v1.{}", account.as_str())
}

/// Removes the account from the token store and from the cache in one step (section 4): a
/// failed reconnect, an unlink (`disconnect_google`, the sign-in watchdog, a start) and the
/// port's `forget` go through it. A refresh that ends `AuthLost` takes the same step through
/// `AccessCache::forget_if_current`, which first checks the refresh's generation. A Calendar
/// call answered 403 `insufficientPermissions` signals `AuthLost` and forgets nothing (6.10).
///
/// The cached access token is dropped first and always, so it never outlives the refresh
/// token in the cache even when the store fails; the store's error is returned. The account's
/// generation is raised and the store's delete runs in the same section under the cache's
/// lock (`AccessCache::forget_with`), so a refresh under way stores nothing when it returns,
/// not even a rotated refresh token. When the delete fails, the refresh token stays in the store
/// and a later refresh would find it; the core sends no order for an account it disconnected
/// and deletes again at its next start (phase 2 design D.8.3, D.8.4).
pub fn forget(
    store: &mut dyn TokenStore,
    cache: &AccessCache,
    account: &Id,
) -> Result<(), TokenStoreError> {
    cache.forget_with(account, || store.delete(account))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(n: u32) -> Id {
        Id::new(format!("account-{n:032x}")).expect("a valid id")
    }

    /// A store that fails every call with a chosen error (g17's double, local to these tests).
    struct Failing(TokenStoreError);

    impl TokenStore for Failing {
        fn read(&self, _: &Id) -> Result<Option<Secret>, TokenStoreError> {
            Err(self.0)
        }
        fn write(&mut self, _: &Id, _: &Secret) -> Result<(), TokenStoreError> {
            Err(self.0)
        }
        fn delete(&mut self, _: &Id) -> Result<(), TokenStoreError> {
            Err(self.0)
        }
    }

    #[test]
    fn the_memory_store_reads_what_was_written_and_deletes_idempotently() {
        let mut store = MemoryTokenStore::new();
        let a = account(1);
        assert!(store.read(&a).expect("read").is_none());
        store
            .write(&a, &Secret::from("1//refresh-a"))
            .expect("write");
        assert_eq!(
            store.read(&a).expect("read").expect("present").expose(),
            "1//refresh-a"
        );
        store
            .write(&a, &Secret::from("1//refresh-b"))
            .expect("write");
        assert_eq!(
            store.read(&a).expect("read").expect("present").expose(),
            "1//refresh-b"
        );
        store.delete(&a).expect("delete");
        store.delete(&a).expect("deleting what is not there is Ok");
        assert!(store.read(&a).expect("read").is_none());
        assert!(store.is_empty());
    }

    #[test]
    fn clones_of_the_memory_store_share_one_map_across_threads() {
        let store = MemoryTokenStore::new();
        let mut writer = store.clone();
        let a = account(2);
        let a2 = a.clone();
        std::thread::spawn(move || writer.write(&a2, &Secret::from("t")).expect("write"))
            .join()
            .expect("the thread ends");
        assert_eq!(
            store.read(&a).expect("read").expect("present").expose(),
            "t"
        );
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn the_cache_gives_a_token_only_when_it_ends_after_now_plus_margin() {
        let cache = AccessCache::new();
        let a = account(3);
        assert!(cache.get_valid(&a, 0, 0).is_none());
        cache.put(&a, Secret::from("ya29.x"), 100_000);
        assert_eq!(
            cache.get_valid(&a, 39_999, 60_000).expect("valid").expose(),
            "ya29.x"
        );
        assert!(cache.get_valid(&a, 40_000, 60_000).is_none());
        assert!(cache.get_valid(&a, 100_000, 0).is_none());
        assert!(cache.get_valid(&a, u64::MAX, u64::MAX).is_none());
        assert!(cache.get_valid(&account(4), 0, 0).is_none());
        cache.drop_account(&a);
        assert!(cache.get_valid(&a, 0, 0).is_none());
    }

    #[test]
    fn forget_removes_the_account_from_store_and_cache() {
        let mut store = MemoryTokenStore::new();
        let cache = AccessCache::new();
        let (a, b) = (account(5), account(6));
        for id in [&a, &b] {
            store.write(id, &Secret::from("r")).expect("write");
            cache.put(id, Secret::from("t"), u64::MAX);
        }
        forget(&mut store, &cache, &a).expect("forget");
        assert!(store.read(&a).expect("read").is_none());
        assert!(cache.get_valid(&a, 0, 0).is_none());
        assert!(store.read(&b).expect("read").is_some());
        assert!(cache.get_valid(&b, 0, 0).is_some());
    }

    #[test]
    fn forget_drops_the_access_token_even_when_the_store_fails() {
        let cache = AccessCache::new();
        let a = account(7);
        for error in [
            TokenStoreError::Locked,
            TokenStoreError::Refused,
            TokenStoreError::Failed { status: -25_300 },
        ] {
            cache.put(&a, Secret::from("t"), u64::MAX);
            let mut store = Failing(error);
            assert_eq!(forget(&mut store, &cache, &a), Err(error));
            assert!(cache.get_valid(&a, 0, 0).is_none());
        }
    }

    #[test]
    fn only_a_forget_raises_the_generation_and_a_stale_put_keeps_nothing() {
        let mut store = MemoryTokenStore::new();
        let cache = AccessCache::new();
        let a = account(9);
        let before = cache.generation(&a);
        cache.put(&a, Secret::from("t"), u64::MAX);
        cache.drop_token(&a);
        assert!(cache.get_valid(&a, 0, 0).is_none());
        assert_eq!(cache.generation(&a), before, "a 401 is not a forget");
        let mut ran = false;
        assert!(cache.put_if_current(&a, before, Secret::from("t2"), u64::MAX, || ran = true));
        assert!(ran);
        assert_eq!(cache.get_valid(&a, 0, 0).expect("kept").expose(), "t2");

        forget(&mut store, &cache, &a).expect("forget");
        assert_ne!(cache.generation(&a), before);
        let mut ran = false;
        assert!(!cache.put_if_current(&a, before, Secret::from("t3"), u64::MAX, || ran = true));
        assert!(!ran, "nothing runs for a stale generation");
        assert!(cache.get_valid(&a, 0, 0).is_none());
        // Another account is not touched.
        assert_eq!(cache.generation(&account(10)), 0);
    }

    /// A store whose `delete` checks that the cache's lock is held while it runs. It never
    /// calls the cache: the lock is not re-entrant.
    struct LockChecking {
        cache: AccessCache,
        deletes: u32,
    }

    impl TokenStore for LockChecking {
        fn read(&self, _: &Id) -> Result<Option<Secret>, TokenStoreError> {
            Ok(None)
        }
        fn write(&mut self, _: &Id, _: &Secret) -> Result<(), TokenStoreError> {
            Ok(())
        }
        fn delete(&mut self, _: &Id) -> Result<(), TokenStoreError> {
            assert!(
                self.cache.inner.try_lock().is_err(),
                "the delete runs under the cache's lock"
            );
            self.deletes += 1;
            Ok(())
        }
    }

    #[test]
    fn forget_deletes_from_the_store_under_the_cache_lock() {
        let cache = AccessCache::new();
        let a = account(11);
        cache.put(&a, Secret::from("t"), u64::MAX);
        let before = cache.generation(&a);
        let mut store = LockChecking {
            cache: cache.clone(),
            deletes: 0,
        };
        forget(&mut store, &cache, &a).expect("forget");
        assert_eq!(store.deletes, 1);
        assert!(cache.inner.try_lock().is_ok(), "the lock is released after");
        assert!(cache.get_valid(&a, 0, 0).is_none());
        assert_ne!(cache.generation(&a), before);
    }

    #[test]
    fn a_put_with_a_generation_read_before_a_forget_keeps_nothing_and_runs_nothing() {
        let mut store = MemoryTokenStore::new();
        let cache = AccessCache::new();
        let a = account(12);
        store.write(&a, &Secret::from("1//old")).expect("write");
        // A refresh reads the generation, then the account is forgotten.
        let generation = cache.generation(&a);
        forget(&mut store, &cache, &a).expect("forget");
        let mut ran = false;
        assert!(!cache.put_if_current(&a, generation, Secret::from("t"), u64::MAX, || ran = true));
        assert!(!ran, "no rotated refresh token is written");
        assert!(cache.get_valid(&a, 0, 0).is_none());
        assert!(store.read(&a).expect("read").is_none());
    }

    #[test]
    fn a_sign_in_writes_under_the_cache_lock_and_keeps_its_token() {
        let cache = AccessCache::new();
        let a = account(13);
        cache.put(&a, Secret::from("old"), u64::MAX);
        let before = cache.generation(&a);
        let mut ran = 0;
        cache
            .sign_in_with(&a, Secret::from("new"), u64::MAX, || {
                assert!(
                    cache.inner.try_lock().is_err(),
                    "the write runs under the cache's lock"
                );
                ran += 1;
                Ok(())
            })
            .expect("written");
        assert_eq!(ran, 1);
        assert!(cache.inner.try_lock().is_ok(), "the lock is released after");
        assert_ne!(
            cache.generation(&a),
            before,
            "a sign-in raises the generation"
        );
        assert!(!cache.is_forgotten(&a));
        assert_eq!(cache.get_valid(&a, 0, 0).expect("kept").expose(), "new");
    }

    #[test]
    fn a_put_with_a_generation_read_before_a_sign_in_keeps_nothing_and_runs_nothing() {
        let mut store = MemoryTokenStore::new();
        let cache = AccessCache::new();
        let a = account(14);
        store.write(&a, &Secret::from("1//old")).expect("write");
        // A refresh of the old token reads the generation, then a sign-in writes.
        let generation = cache.generation(&a);
        let mut writer = store.clone();
        cache
            .sign_in_with(&a, Secret::from("ya29.sign-in"), u64::MAX, || {
                writer.write(&a, &Secret::from("1//sign-in"))
            })
            .expect("written");
        let mut ran = false;
        assert!(!cache.put_if_current(
            &a,
            generation,
            Secret::from("ya29.refresh"),
            u64::MAX,
            || ran = true
        ));
        assert!(!ran, "no rotated refresh token is written");
        assert_eq!(
            cache.get_valid(&a, 0, 0).expect("cached").expose(),
            "ya29.sign-in"
        );
        assert_eq!(
            store.read(&a).expect("read").expect("present").expose(),
            "1//sign-in"
        );
        assert!(!cache.is_forgotten(&a));
    }

    #[test]
    fn a_sign_in_whose_write_fails_caches_nothing_and_leaves_the_account_forgotten() {
        let cache = AccessCache::new();
        let a = account(15);
        cache.put(&a, Secret::from("old"), u64::MAX);
        let before = cache.generation(&a);
        assert!(!cache.is_forgotten(&a));
        let error = TokenStoreError::Failed { status: -1 };
        assert_eq!(
            cache.sign_in_with(&a, Secret::from("new"), u64::MAX, || Err(error)),
            Err(error)
        );
        assert!(cache.get_valid(&a, 0, 0).is_none());
        assert_ne!(cache.generation(&a), before);
        assert!(cache.is_forgotten(&a));
    }

    #[test]
    fn a_forget_if_current_with_a_stale_generation_deletes_nothing() {
        let cache = AccessCache::new();
        let a = account(16);
        let stale = cache.generation(&a);
        cache
            .sign_in_with(&a, Secret::from("t"), u64::MAX, || Ok(()))
            .expect("written");
        let mut deleted = false;
        assert_eq!(
            cache.forget_if_current(&a, stale, || {
                deleted = true;
                Ok(())
            }),
            None
        );
        assert!(!deleted, "no delete for a stale generation");
        assert!(cache.get_valid(&a, 0, 0).is_some(), "the token stays");
        assert!(!cache.is_forgotten(&a));

        // With the current generation it forgets, the delete under the cache's lock.
        let current = cache.generation(&a);
        let mut deleted = false;
        assert_eq!(
            cache.forget_if_current(&a, current, || {
                assert!(cache.inner.try_lock().is_err());
                deleted = true;
                Ok(())
            }),
            Some(Ok(()))
        );
        assert!(deleted);
        assert!(cache.get_valid(&a, 0, 0).is_none());
        assert!(cache.is_forgotten(&a));
        assert_ne!(cache.generation(&a), current);
    }

    #[test]
    fn a_sign_in_after_a_forget_clears_the_forgotten_mark() {
        let mut store = MemoryTokenStore::new();
        let cache = AccessCache::new();
        let a = account(17);
        assert!(!cache.is_forgotten(&a));
        forget(&mut store, &cache, &a).expect("forget");
        assert!(cache.is_forgotten(&a));
        cache
            .sign_in_with(&a, Secret::from("t"), u64::MAX, || Ok(()))
            .expect("written");
        assert!(!cache.is_forgotten(&a));
        cache.drop_account(&a);
        assert!(cache.is_forgotten(&a), "a drop is a forget");
        // Another account is not touched.
        assert!(!cache.is_forgotten(&account(18)));
    }

    #[test]
    fn the_token_reference_is_the_versioned_name_of_the_account() {
        assert_eq!(
            token_ref(&account(1)),
            "refresh-token-v1.account-00000000000000000000000000000001"
        );
    }

    #[test]
    fn debug_and_errors_print_no_token_and_no_account() {
        let mut store = MemoryTokenStore::new();
        let cache = AccessCache::new();
        let a = account(8);
        store
            .write(&a, &Secret::from("1//secret-refresh"))
            .expect("write");
        cache.put(&a, Secret::from("ya29.secret-access"), 1);
        let text = format!(
            "{store:?} {cache:?} {} {:?}",
            TokenStoreError::Failed { status: 3 },
            TokenStoreError::Locked
        );
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains("account-"), "{text}");
    }
}
