//! The access tokens of Calendar calls, refreshed when needed (3.8, section 4).
//!
//! [`GoogleAccess`] implements [`AccessTokens`]: the cached access token when it has at least
//! [`MARGIN_MS`] left; otherwise one refresh inside the call's deadline (`POST` to the token
//! endpoint with `grant_type=refresh_token`, `refresh_token`, `client_id`, `client_secret`).
//!
//! | Answer | Result |
//! |---|---|
//! | 2xx with `access_token` and `expires_in` (held to 60..86 400 s) | the token; a new `refresh_token` replaces the stored one; a `scope` member other than the five is `AuthLost(GrantEnded)` |
//! | `invalid_grant` (any subtype), `admin_policy_enforced` | `AuthLost(GrantEnded)`, the account forgotten |
//! | `invalid_client`, `unauthorized_client` | `AuthLost(ClientRejected)`, the account forgotten |
//! | anything else, or no answer | `Transient` |
//!
//! Token-store failures (section 4): `Locked` is `Transient`; `Refused` and `Failed` are
//! `Store(..)`. No stored refresh token is `AuthLost(GrantEnded)`. A failed write of a rotated
//! refresh token is not the call's failure (the new access token is kept). In every case
//! nothing was sent to the Calendar host.
//!
//! A refresh reads the account's generation in the [`AccessCache`] before it reads the
//! refresh token. When it was raised while the refresh was under way, the refresh keeps
//! nothing (no access token, no rotated refresh token) and forgets nothing (section 4). The
//! call then ends:
//!
//! - `AuthLost(GrantEnded)` (after a refusal of the refresh token, `AuthLost` of its cause)
//!   when [`crate::tokens::forget`] raised it: the account is gone;
//! - `Transient` when a sign-in stored a new refresh token for the account since: the refresh
//!   says nothing about the new sign-in, nothing was sent to the Calendar host, and the core
//!   may repeat the order.

use std::fmt;
use std::sync::Arc;

use fabric_desktop_contracts::scalar::Id;

use crate::client::ClientConfig;
use crate::clock::SharedClock;
use crate::http::{BodyBound, Deadline, Method, Request, Target, Transport};
use crate::secret::Secret;
use crate::tokens::{
    AccessCache, AccessFailure, AccessTokens, AuthLostCause, TokenStore, TokenStoreError,
};

use super::exchange::{self, AnswerProblem, OAuthError};
use super::scopes::{self, Grant};

/// An access token is used from the cache only when it has at least this long left (3.8).
pub const MARGIN_MS: u64 = 60_000;

/// The access tokens of every account, over one token store and one cache (3.8).
pub struct GoogleAccess<S: TokenStore> {
    transport: Arc<Transport>,
    client: Arc<ClientConfig>,
    store: S,
    cache: AccessCache,
    clock: SharedClock,
}

impl<S: TokenStore> GoogleAccess<S> {
    /// Access tokens refreshed through `transport` with `client`'s id and secret, kept in
    /// `cache`, with refresh tokens from `store`.
    #[must_use]
    pub fn new(
        transport: Arc<Transport>,
        client: Arc<ClientConfig>,
        store: S,
        cache: AccessCache,
        clock: SharedClock,
    ) -> GoogleAccess<S> {
        GoogleAccess {
            transport,
            client,
            store,
            cache,
            clock,
        }
    }

    /// The token store.
    pub fn store(&self) -> &S {
        &self.store
    }

    /// The cache.
    pub fn cache(&self) -> &AccessCache {
        &self.cache
    }

    fn lost(&mut self, account: &Id, generation: u64, cause: AuthLostCause) -> AccessFailure {
        // The check of the generation and the forget in one section under the cache's lock;
        // the cached token is dropped whatever the store answers (section 4). An account whose
        // generation was raised while the refresh was under way is not forgotten again: a
        // sign-in may have stored a new token for it since.
        let store = &mut self.store;
        match self
            .cache
            .forget_if_current(account, generation, || store.delete(account))
        {
            Some(_) => AccessFailure::AuthLost(cause),
            None => self.stale(account, AccessFailure::AuthLost(cause)),
        }
    }

    /// The answer of a refresh that found its generation raised (section 4): `forgotten` when
    /// the account was forgotten since; `Transient` when a sign-in holds it since, since the
    /// refresh says nothing about the new sign-in.
    fn stale(&self, account: &Id, forgotten: AccessFailure) -> AccessFailure {
        if self.cache.is_forgotten(account) {
            forgotten
        } else {
            AccessFailure::Transient
        }
    }

    fn store_failure(error: TokenStoreError) -> AccessFailure {
        match error {
            TokenStoreError::Locked => AccessFailure::Transient,
            other => AccessFailure::Store(other),
        }
    }
}

impl<S: TokenStore> AccessTokens for GoogleAccess<S> {
    fn access_token(&mut self, account: &Id, deadline: Deadline) -> Result<Secret, AccessFailure> {
        if let Some(token) = self
            .cache
            .get_valid(account, self.clock.now_ms(), MARGIN_MS)
        {
            return Ok(token);
        }
        // Read before the refresh token: a forget or a sign-in's write after this point makes
        // the refresh store nothing (section 4). It matters for a store that holds no token
        // too: a sign-in that writes between this read and the store's read raises the
        // generation, so the forget below finds another generation and drops nothing.
        let generation = self.cache.generation(account);
        let refresh_token = match self.store.read(account) {
            Ok(Some(token)) => token,
            Ok(None) => {
                // Forgets in the cache only at this refresh's own generation, in one section
                // under the cache's lock; there is nothing to delete from the store.
                let lost = AccessFailure::AuthLost(AuthLostCause::GrantEnded);
                return Err(
                    match self.cache.forget_if_current(account, generation, || Ok(())) {
                        Some(_) => lost,
                        None => self.stale(account, lost),
                    },
                );
            }
            Err(error) => return Err(Self::store_failure(error)),
        };
        let request = Request::new(Method::Post, Target::Token, BodyBound::Small)
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token.expose()),
                ("client_id", self.client.client_id()),
                ("client_secret", self.client.client_secret().expose()),
            ])
            .map_err(|_| AccessFailure::Transient)?;
        let answer = match exchange::read_token_exchange(self.transport.send(request, deadline)) {
            Ok(answer) => answer,
            Err(AnswerProblem::Error(
                OAuthError::InvalidGrant | OAuthError::AdminPolicyEnforced,
            )) => return Err(self.lost(account, generation, AuthLostCause::GrantEnded)),
            Err(AnswerProblem::Error(
                OAuthError::InvalidClient | OAuthError::UnauthorizedClient,
            )) => {
                return Err(self.lost(account, generation, AuthLostCause::ClientRejected));
            }
            Err(_) => return Err(AccessFailure::Transient),
        };
        // The account was forgotten, or signed in again, while the refresh was under way:
        // nothing is kept (section 4).
        if self.cache.generation(account) != generation {
            return Err(self.stale(account, AccessFailure::AuthLost(AuthLostCause::GrantEnded)));
        }
        if let Some(scope) = answer.scope.as_deref()
            && scopes::classify(scope) != Grant::Complete
        {
            return Err(self.lost(account, generation, AuthLostCause::GrantEnded));
        }
        let ends_at = self
            .clock
            .now_ms()
            .saturating_add(answer.expires_in_s.saturating_mul(1000));
        let store = &mut self.store;
        let kept = self.cache.put_if_current(
            account,
            generation,
            Secret::from(answer.access_token.expose()),
            ends_at,
            || {
                if let Some(rotated) = answer.refresh_token.as_ref() {
                    // A failed write is not this call's failure: the new access token is
                    // kept and the call goes on. The rotation is then lost: the store keeps
                    // the old refresh token, and if Google ended it with the rotation, the
                    // next refresh ends `AuthLost(GrantEnded)` and the owner signs in again.
                    let _ = store.write(account, rotated);
                }
            },
        );
        if !kept {
            return Err(self.stale(account, AccessFailure::AuthLost(AuthLostCause::GrantEnded)));
        }
        Ok(Secret::from(answer.access_token.expose()))
    }

    fn drop_cached(&mut self, account: &Id) {
        // A 401 is not a forget (3.8): the generation stays.
        self.cache.drop_token(account);
    }
}

/// Prints the store's and the cache's own `Debug` (counts only), never a token.
impl<S: TokenStore + fmt::Debug> fmt::Debug for GoogleAccess<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAccess")
            .field("store", &self.store)
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

/// A refresh of the old refresh token that a sign-in of the same account overtakes, against
/// the fake on loopback (section 4). The token store double performs the sign-in's write
/// (`AccessCache::sign_in_with`) inside the refresh's `read`, which the refresh calls right
/// after it read the generation: the interleaving is fixed, with no timing. Debug builds only:
/// the loopback endpoint set exists only there.
#[cfg(all(test, debug_assertions))]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use fabric_google_fake::{
        ASKED_SCOPES, Account, Client, FakeGoogle, Fault, FaultAction, TokenFault,
    };

    use super::*;
    use crate::clock::SystemClock;
    use crate::endpoints::Endpoints;
    use crate::tokens::MemoryTokenStore;

    const CLIENT_ID: &str = "fabric-test-client.apps.googleusercontent.com";
    const CLIENT_SECRET: &str = "GOCSPX-fabric-test-secret-value";
    const SUBJECT: &str = "100000000000000000001";
    const SIGN_IN_REFRESH: &str = "1//the-sign-in-refresh-token";
    const SIGN_IN_ACCESS: &str = "ya29.the-sign-in-access-token";

    fn account() -> Id {
        Id::new(format!("account-{:032x}", 1)).expect("an id")
    }

    /// A memory store whose first `read` gives what the store held (the old refresh token, or
    /// none) and, before it returns, stores the sign-in's refresh token and caches its access token through
    /// `sign_in_with`, as the sign-in worker's `finish` does.
    struct SignInDuringRead {
        inner: MemoryTokenStore,
        cache: AccessCache,
        sign_in: Mutex<Option<(Secret, Secret)>>,
    }

    impl TokenStore for SignInDuringRead {
        fn read(&self, account: &Id) -> Result<Option<Secret>, TokenStoreError> {
            let old = self.inner.read(account)?;
            let sign_in = self
                .sign_in
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some((access, refresh)) = sign_in {
                let mut writer = self.inner.clone();
                self.cache
                    .sign_in_with(account, access, u64::MAX, || {
                        writer.write(account, &refresh)
                    })
                    .expect("the sign-in's write");
            }
            Ok(old)
        }
        fn write(&mut self, account: &Id, refresh_token: &Secret) -> Result<(), TokenStoreError> {
            self.inner.write(account, refresh_token)
        }
        fn delete(&mut self, account: &Id) -> Result<(), TokenStoreError> {
            self.inner.delete(account)
        }
    }

    /// The fake with the client and one account, a cache with no access token, and the access
    /// part over a store that signs in during the read. With a fault, the account's old
    /// refresh token is stored and the fault is armed on its refresh; with none, the store
    /// holds no token and the old token is empty.
    fn rig(
        fault: Option<FaultAction>,
    ) -> (
        FakeGoogle,
        MemoryTokenStore,
        AccessCache,
        GoogleAccess<SignInDuringRead>,
        String,
    ) {
        let fake = FakeGoogle::start();
        fake.add_client(Client::new(CLIENT_ID, CLIENT_SECRET));
        fake.add_account(Account::new(SUBJECT, "ann@example.com"));
        let mut store = MemoryTokenStore::new();
        let old = match fault {
            Some(fault) => {
                let old = fake.issue_refresh_token(SUBJECT, CLIENT_ID, &ASKED_SCOPES);
                fake.arm(Fault::token(fault).grant_type("refresh_token"));
                store
                    .write(&account(), &Secret::from(old.as_str()))
                    .expect("write");
                old
            }
            None => String::new(),
        };
        let cache = AccessCache::new();
        let clock: SharedClock = Arc::new(SystemClock);
        let transport = Arc::new(
            Transport::new(Endpoints::loopback(fake.port()), Arc::clone(&clock))
                .expect("a transport"),
        );
        let client =
            Arc::new(ClientConfig::new(CLIENT_ID, Secret::from(CLIENT_SECRET)).expect("a client"));
        let double = SignInDuringRead {
            inner: store.clone(),
            cache: cache.clone(),
            sign_in: Mutex::new(Some((
                Secret::from(SIGN_IN_ACCESS),
                Secret::from(SIGN_IN_REFRESH),
            ))),
        };
        let access = GoogleAccess::new(transport, client, double, cache.clone(), clock);
        (fake, store, cache, access, old)
    }

    fn in_time() -> Deadline {
        Deadline::from(Instant::now() + Duration::from_secs(60))
    }

    /// The sign-in's tokens are the account's, and the refresh sent the old token once.
    fn assert_the_sign_in_holds(
        fake: &FakeGoogle,
        store: &MemoryTokenStore,
        cache: &AccessCache,
        old: &str,
    ) {
        assert_eq!(
            store
                .read(&account())
                .expect("read")
                .expect("stored")
                .expose(),
            SIGN_IN_REFRESH
        );
        assert_eq!(
            cache.get_valid(&account(), 0, 0).expect("cached").expose(),
            SIGN_IN_ACCESS
        );
        assert!(!cache.is_forgotten(&account()));
        let refreshes = fake.log().token_requests();
        assert_eq!(refreshes.len(), 1, "one refresh");
        assert_eq!(
            refreshes
                .last()
                .and_then(|request| request.form_value("refresh_token").map(str::to_owned)),
            Some(old.to_owned()),
            "the refresh sent the old token"
        );
        assert!(fake.log().calendar().is_empty(), "no Calendar request");
    }

    #[test]
    fn a_refresh_of_the_old_token_refused_after_a_sign_in_is_transient_and_forgets_nothing() {
        let (fake, store, cache, mut access, old) = rig(Some(FaultAction::invalid_grant()));
        assert_eq!(
            access.access_token(&account(), in_time()).err(),
            Some(AccessFailure::Transient)
        );
        assert_the_sign_in_holds(&fake, &store, &cache, &old);
    }

    #[test]
    fn a_rotating_refresh_of_the_old_token_after_a_sign_in_is_transient_and_keeps_nothing() {
        let (fake, store, cache, mut access, old) =
            rig(Some(FaultAction::Token(TokenFault::RotateRefreshToken)));
        assert_eq!(
            access.access_token(&account(), in_time()).err(),
            Some(AccessFailure::Transient)
        );
        assert_the_sign_in_holds(&fake, &store, &cache, &old);
    }

    #[test]
    fn a_refresh_that_finds_no_token_before_a_sign_in_is_transient_and_drops_nothing() {
        let (fake, store, cache, mut access, _) = rig(None);
        assert_eq!(
            access.access_token(&account(), in_time()).err(),
            Some(AccessFailure::Transient)
        );
        assert_eq!(
            cache.get_valid(&account(), 0, 0).expect("cached").expose(),
            SIGN_IN_ACCESS
        );
        assert!(!cache.is_forgotten(&account()));
        assert_eq!(
            store
                .read(&account())
                .expect("read")
                .expect("stored")
                .expose(),
            SIGN_IN_REFRESH
        );
        assert!(fake.log().is_empty(), "the fake logged no request");
    }
}
