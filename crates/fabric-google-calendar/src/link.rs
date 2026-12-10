//! The account link of the broker core (phase 2 design D.2, D.8): [`GoogleLink`] signs an
//! account in, supersedes a sign-in, revokes and forgets, and maps each answer onto the port.
//!
//! This module and the provider are the only parts of the crate that name the broker core, and
//! they name only its `ports` module (design 2.1; the lead's ruling on X21; `tests/fitness.rs`).
//!
//! **The two handles (DD18, W5-15).** [`GoogleLink::handles`] gives two values over one set of
//! shared state: the token store (clones share it), the access cache, one [`Flow`], a registry
//! of the core's names and the quit mark. The first is the sign-in worker's and has the
//! browser; the second is the unlink worker's and has none. The registry holds the flow
//! running now (the order's account, the core's generation and the adapter's [`Supersede`]
//! handle) and, for each account, the newest generation a supersede named. Its lock is held
//! while a flow is started and registered, never while a flow waits and never while a flow is
//! superseded: [`Supersede::supersede`] takes the adapter's lock of the token write, so a
//! supersede may wait for that write (W05 RK23) while the registry stays free.
//!
//! So a supersede either comes first, and the sign-in never starts, or comes after the start,
//! and [`PendingFlow::wait`](crate::oauth::PendingFlow::wait) sees it before it opens the
//! browser (W05 3.2; phase 2 design D.2, "The link's two handles").
//!
//! The quit mark is read twice: under the registry's lock before a flow starts, and again when
//! the flow asks the sign-in handle's browser to open the address. Set at either read, the
//! sign-in answers `Cancelled(Superseded)` and opens no browser; a flow whose browser is
//! already open the mark never ends (phase 2 design D.8.1; the lead's ruling R8-85).
//!
//! **The mapping (phase 2 design D.2, "How the adapter's answers map onto the port").** A
//! sign-in's scopes are the names as asked, in the order of [`Scope::ALL`]; the token reference
//! is [`token_ref`]; a missing scope of a partial grant has a fixed label (`address`,
//! `calendar_list`, `availability`, `events`), and a missing `openid` is
//! `Cancelled(IdentityCheckFailed)`; each [`CancelReason`] maps to the port's problem of the
//! same name, never to `AlreadyAnAccount`, which only the core sets.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use fabric_broker_core::ports::{
    AccountLink, ConnectOrder, ConnectOutcome, ConnectProblem, ConnectResult, RevokeOutcome,
};
use fabric_desktop_contracts::scalar::Id;

use crate::client::ClientConfig;
use crate::clock::SharedClock;
use crate::http::Transport;
use crate::oauth::{
    self, BrowserNotOpened, BrowserOpener, CancelReason, ConnectJob, Flow, Revocation, Scope,
    Supersede,
};
use crate::secret::Secret;
use crate::tokens::{self, AccessCache, TokenStore, token_ref};

/// How long the one revocation attempt of an unlink may take (W05 3.9).
const REVOKE_MS: u64 = 30_000;

/// What the two handles of the link are built over (phase 2 design D.2). The provider of the
/// same broker is built over the same parts (`GoogleProvider::over`), so an unlink reaches its
/// cached token too.
pub struct LinkParts<S> {
    /// The transport, whose endpoint set gives the authorization address.
    pub transport: Arc<Transport>,
    /// The client.
    pub client: Arc<ClientConfig>,
    /// The clock of the sign-in.
    pub clock: SharedClock,
    /// The token store; clones share it.
    pub store: S,
    /// The access cache; clones share it.
    pub cache: AccessCache,
}

/// Prints the cache's own `Debug`, a count; never a token, a subject, an address or an account
/// id.
impl<S> fmt::Debug for LinkParts<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkParts")
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

/// The mark the shell sets when it quits (phase 2 design D.8.1, "Quit"). Clones share it.
#[derive(Clone, Default)]
pub struct QuitMark {
    flag: Arc<AtomicBool>,
}

impl QuitMark {
    /// Marks the link quitting: every `connect` from now on answers `Cancelled(Superseded)`
    /// without starting, and a flow that has started but not yet opened its browser ends
    /// `Cancelled(Superseded)` without opening it (R8-85). It ends no flow whose browser is
    /// open: at quit the core supersedes that one by its generation.
    pub fn set(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    fn is_set(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

/// Prints whether it is set.
impl fmt::Debug for QuitMark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "QuitMark({})", self.is_set())
    }
}

/// The core's names of the sign-ins (phase 2 design D.2, DD18; build note 5a).
#[derive(Default)]
struct Registry {
    /// The flow running now: the order's account, the core's generation, the adapter's handle.
    running: Option<(Id, u64, Supersede)>,
    /// For each account, the newest generation a supersede named.
    superseded: HashMap<Id, u64>,
}

/// Locks the registry, recovering from a panic in another holder: it holds plain values whose
/// every state is valid.
fn lock(registry: &Mutex<Registry>) -> MutexGuard<'_, Registry> {
    registry.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One handle of the account link (phase 2 design D.2, DD18): the sign-in worker's, with the
/// browser, or the unlink worker's, without one.
pub struct GoogleLink<S: TokenStore + Clone> {
    transport: Arc<Transport>,
    store: S,
    cache: AccessCache,
    flow: Flow,
    registry: Arc<Mutex<Registry>>,
    quitting: QuitMark,
    /// The sign-in handle's browser; the unlink handle has none.
    browser: Option<Box<dyn BrowserOpener + Send>>,
}

impl<S: TokenStore + Clone> GoogleLink<S> {
    /// The two handles (phase 2 design D.2, DD18): the first for the sign-in worker, with the
    /// browser; the second for the unlink worker. They share the token store, the access cache,
    /// one `Flow`, the registry and the quit mark.
    #[must_use]
    pub fn handles(
        parts: LinkParts<S>,
        browser: Box<dyn BrowserOpener + Send>,
    ) -> (GoogleLink<S>, GoogleLink<S>) {
        let LinkParts {
            transport,
            client,
            clock,
            store,
            cache,
        } = parts;
        let flow = Flow::new(Arc::clone(&transport), client, clock);
        let registry = Arc::new(Mutex::new(Registry::default()));
        let quitting = QuitMark::default();
        let unlink = GoogleLink {
            transport: Arc::clone(&transport),
            store: store.clone(),
            cache: cache.clone(),
            flow: flow.clone(),
            registry: Arc::clone(&registry),
            quitting: quitting.clone(),
            browser: None,
        };
        let sign_in = GoogleLink {
            transport,
            store,
            cache,
            flow,
            registry,
            quitting,
            browser: Some(browser),
        };
        (sign_in, unlink)
    }

    /// A mark the shell sets when it quits; every `connect` after it answers
    /// `Cancelled(Superseded)`, and a flow that has not yet opened its browser ends so without
    /// opening it. It ends no flow whose browser is open: at quit the core supersedes that one
    /// by its generation (phase 2 design D.8.1; the lead's ruling R8-85).
    #[must_use]
    pub fn quit_mark(&self) -> QuitMark {
        self.quitting.clone()
    }

    /// The sign-in, in the order of phase 2 design D.2: the registry's checks and the start
    /// under its lock, the wait outside it, then the registry cleared of this flow. The flow
    /// gets the browser through `UnlessQuitting`, which reads the quit mark again right before
    /// the browser is opened (R8-85).
    fn sign_in(&mut self, order: &ConnectOrder) -> ConnectResult {
        let account = &order.account_id;
        let pending = {
            let mut registry = lock(&self.registry);
            let superseded = registry
                .superseded
                .get(account)
                .is_some_and(|newest| *newest >= order.generation);
            if self.quitting.is_set() || superseded {
                return ConnectResult::Cancelled(ConnectProblem::Superseded);
            }
            if self.browser.is_none() {
                return ConnectResult::Cancelled(ConnectProblem::BrowserNotOpened);
            }
            let job = match &order.subject {
                Some(subject) => ConnectJob::reconnect(account.clone(), subject.clone()),
                None => ConnectJob::new_account(account.clone(), order.known_subjects.clone()),
            };
            let pending = self.flow.start(job);
            registry.running = Some((
                account.clone(),
                order.generation,
                pending.supersede_handle(),
            ));
            pending
        };
        // Clears the registry of this flow when the sign-in returns, and also when `wait`
        // unwinds.
        let _running = Running {
            registry: Arc::clone(&self.registry),
            account: account.clone(),
            generation: order.generation,
        };
        let flow = pending.supersede_handle();
        let GoogleLink {
            store,
            cache,
            quitting,
            browser,
            ..
        } = self;
        let outcome = match browser.as_mut() {
            Some(browser) => {
                let mut browser = UnlessQuitting {
                    browser: browser.as_mut(),
                    quitting,
                    flow,
                };
                pending.wait(&mut browser, store, cache)
            }
            // Checked under the lock above; a handle never gains or loses its browser.
            None => oauth::ConnectOutcome::Cancelled(CancelReason::BrowserNotOpened),
        };
        connect_result(outcome, account)
    }
}

/// The sign-in handle's browser as a flow gets it (phase 2 design D.8.1; the lead's ruling
/// R8-85). It reads the quit mark at the moment the flow asks it to open the address. With the
/// mark set it supersedes its own flow and opens nothing, so the flow ends
/// `Cancelled(Superseded)`, as a `connect` that was still queued at the quit does. It
/// supersedes before it answers `Err`: a flow that ended `Cancelled(BrowserNotOpened)` would
/// make a reconnect forget the account's stored token, and a stop must not cost a connected
/// account its sign-in. With the mark not set it passes the address on. What stays: the mark
/// set in the few instructions between this read and the browser's start does not stop that
/// start, and a flow whose browser is already open the mark never ends.
struct UnlessQuitting<'a> {
    /// The handle's own browser.
    browser: &'a mut dyn BrowserOpener,
    /// The link's quit mark.
    quitting: &'a QuitMark,
    /// The handle that ends the flow this browser is given to.
    flow: Supersede,
}

impl BrowserOpener for UnlessQuitting<'_> {
    fn open(&mut self, address: &Secret) -> Result<(), BrowserNotOpened> {
        if self.quitting.is_set() {
            let _ = self.flow.supersede();
            return Err(BrowserNotOpened);
        }
        self.browser.open(address)
    }
}

/// The registry's entry of one sign-in, cleared when this value is dropped: when the sign-in
/// returns or unwinds (phase 2 design D.2). An entry that names another account or another
/// generation, a later sign-in's, stays.
struct Running {
    registry: Arc<Mutex<Registry>>,
    account: Id,
    generation: u64,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut registry = lock(&self.registry);
        if registry
            .running
            .as_ref()
            .is_some_and(|(a, g, _)| *a == self.account && *g == self.generation)
        {
            registry.running = None;
        }
    }
}

/// Prints which handle it is and whether the link is quitting; never a token, a subject, an
/// address or an account id.
impl<S: TokenStore + Clone> fmt::Debug for GoogleLink<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleLink")
            .field("sign_in", &self.browser.is_some())
            .field("quitting", &self.quitting.is_set())
            .finish_non_exhaustive()
    }
}

impl<S: TokenStore + Clone> AccountLink for GoogleLink<S> {
    /// Answers `Cancelled(Superseded)` without starting when the link is quitting or a supersede
    /// named this account at this generation or a later one, and `Cancelled(BrowserNotOpened)`
    /// without starting on the unlink handle; otherwise one sign-in (W05 3.2 to 3.7). A sign-in
    /// that started before the quit mark was set and has not opened its browser yet answers
    /// `Cancelled(Superseded)` without opening it (R8-85); one whose browser is open goes on.
    fn connect(&mut self, order: &ConnectOrder) -> ConnectOutcome {
        ConnectOutcome {
            account_id: order.account_id.clone(),
            generation: order.generation,
            result: self.sign_in(order),
        }
    }

    /// Raises the account's superseded generation and takes the running flow when it is this
    /// account's at `generation` or older, under the registry's lock; then, outside it, ends
    /// that flow under the adapter's lock of the token write and gives its answer. `false` when
    /// no such flow was running.
    fn supersede(&mut self, account_id: &Id, generation: u64) -> bool {
        let handle = {
            let mut registry = lock(&self.registry);
            let newest = registry.superseded.entry(account_id.clone()).or_insert(0);
            *newest = (*newest).max(generation);
            let names = registry
                .running
                .as_ref()
                .is_some_and(|(a, g, _)| a == account_id && *g <= generation);
            if names {
                registry.running.take().map(|(_, _, handle)| handle)
            } else {
                None
            }
        };
        handle.is_some_and(|handle| handle.supersede())
    }

    /// Drops the cached access token; when `revoke`, the one revocation attempt with the token
    /// still in the store (30 s at most, W05 3.9); then forgets. It does not supersede: the
    /// unlink worker calls `supersede` first (phase 2 design D.8.3).
    fn unlink(&mut self, account_id: &Id, revoke: bool) -> Option<RevokeOutcome> {
        self.cache.drop_token(account_id);
        let outcome = revoke.then(|| {
            // A bound on the monotonic clock: a step of the wall clock neither cuts nor
            // stretches it (phase 2 design B.13).
            let deadline = Instant::now() + Duration::from_millis(REVOKE_MS);
            match oauth::revoke(&self.transport, &self.store, account_id, deadline) {
                Revocation::Revoked => RevokeOutcome::Revoked,
                Revocation::NotConfirmed => RevokeOutcome::NotConfirmed,
            }
        });
        let _ = tokens::forget(&mut self.store, &self.cache, account_id);
        outcome
    }

    /// Forgets the account's stored token and cached access token; a store's error is not
    /// carried (the port's `forget` answers nothing).
    fn forget(&mut self, account_id: &Id) {
        let _ = tokens::forget(&mut self.store, &self.cache, account_id);
    }
}

/// The fixed label of a scope a partial grant misses (phase 2 design D.2); `None` for `openid`,
/// which is never a partial grant.
const fn missing_label(scope: Scope) -> Option<&'static str> {
    match scope {
        Scope::OpenId => None,
        Scope::Email => Some("address"),
        Scope::CalendarList => Some("calendar_list"),
        Scope::FreeBusy => Some("availability"),
        Scope::Events => Some("events"),
    }
}

/// The port's problem of a cancelled sign-in: the same name (0.4.7).
const fn problem(reason: CancelReason) -> ConnectProblem {
    match reason {
        CancelReason::TimedOut => ConnectProblem::TimedOut,
        CancelReason::Superseded => ConnectProblem::Superseded,
        CancelReason::BrowserNotOpened => ConnectProblem::BrowserNotOpened,
        CancelReason::GoogleError => ConnectProblem::GoogleError,
        CancelReason::ClientRejected => ConnectProblem::ClientRejected,
        CancelReason::Network => ConnectProblem::Network,
        CancelReason::IdentityCheckFailed(_) => ConnectProblem::IdentityCheckFailed,
        CancelReason::UnexpectedScope => ConnectProblem::UnexpectedScope,
        CancelReason::NoRefreshToken => ConnectProblem::NoRefreshToken,
        CancelReason::TokenStore(_) => ConnectProblem::TokenStore,
    }
}

/// The adapter's sign-in outcome for `account` as the port's result (phase 2 design D.2).
fn connect_result(outcome: oauth::ConnectOutcome, account: &Id) -> ConnectResult {
    match outcome {
        oauth::ConnectOutcome::Connected {
            subject,
            email,
            scopes,
            refresh_token_ends_at,
        } => ConnectResult::Connected {
            subject,
            email,
            scopes: Scope::ALL
                .into_iter()
                .filter(|scope| scopes.contains(scope))
                .map(|scope| scope.as_str().to_owned())
                .collect(),
            refresh_token_ends_at_ms: refresh_token_ends_at.and_then(|ms| i64::try_from(ms).ok()),
            token_ref: token_ref(account),
        },
        oauth::ConnectOutcome::ConsentDenied => ConnectResult::ConsentDenied,
        oauth::ConnectOutcome::AccountMismatch => ConnectResult::AccountMismatch,
        oauth::ConnectOutcome::PartialGrant { missing } => {
            let labels: Option<Vec<String>> = missing
                .iter()
                .map(|scope| missing_label(*scope).map(str::to_owned))
                .collect();
            match labels {
                Some(labels) if !labels.is_empty() => {
                    ConnectResult::PartialGrant { missing: labels }
                }
                // A missing `openid` leaves no identity to check; an empty list names nothing
                // missing. Neither is a partial grant (phase 2 design D.2).
                _ => ConnectResult::Cancelled(ConnectProblem::IdentityCheckFailed),
            }
        }
        oauth::ConnectOutcome::Cancelled(reason) => ConnectResult::Cancelled(problem(reason)),
    }
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::scalar::Email;

    use super::*;
    use crate::oauth::IdentityProblem;
    use crate::tokens::TokenStoreError;

    fn account() -> Id {
        Id::new(format!("account-{:032x}", 7)).expect("an id")
    }

    #[test]
    fn every_cancel_reason_maps_to_the_problem_of_its_name() {
        for (reason, expected) in [
            (CancelReason::TimedOut, ConnectProblem::TimedOut),
            (CancelReason::Superseded, ConnectProblem::Superseded),
            (
                CancelReason::BrowserNotOpened,
                ConnectProblem::BrowserNotOpened,
            ),
            (CancelReason::GoogleError, ConnectProblem::GoogleError),
            (CancelReason::ClientRejected, ConnectProblem::ClientRejected),
            (CancelReason::Network, ConnectProblem::Network),
            (
                CancelReason::IdentityCheckFailed(IdentityProblem::Nonce),
                ConnectProblem::IdentityCheckFailed,
            ),
            (
                CancelReason::IdentityCheckFailed(IdentityProblem::NoOpenId),
                ConnectProblem::IdentityCheckFailed,
            ),
            (
                CancelReason::UnexpectedScope,
                ConnectProblem::UnexpectedScope,
            ),
            (CancelReason::NoRefreshToken, ConnectProblem::NoRefreshToken),
            (
                CancelReason::TokenStore(TokenStoreError::Refused),
                ConnectProblem::TokenStore,
            ),
            (
                CancelReason::TokenStore(TokenStoreError::Failed { status: -1 }),
                ConnectProblem::TokenStore,
            ),
        ] {
            assert_eq!(
                connect_result(oauth::ConnectOutcome::Cancelled(reason), &account()),
                ConnectResult::Cancelled(expected),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn each_partial_grant_maps_to_its_labels_and_a_missing_openid_is_an_identity_failure() {
        let partial = |missing: Vec<Scope>| {
            connect_result(oauth::ConnectOutcome::PartialGrant { missing }, &account())
        };
        let labels = |names: &[&str]| ConnectResult::PartialGrant {
            missing: names.iter().map(|n| (*n).to_owned()).collect(),
        };
        assert_eq!(partial(vec![Scope::Email]), labels(&["address"]));
        assert_eq!(
            partial(vec![Scope::CalendarList]),
            labels(&["calendar_list"])
        );
        assert_eq!(partial(vec![Scope::FreeBusy]), labels(&["availability"]));
        assert_eq!(partial(vec![Scope::Events]), labels(&["events"]));
        assert_eq!(
            partial(vec![
                Scope::Email,
                Scope::CalendarList,
                Scope::FreeBusy,
                Scope::Events
            ]),
            labels(&["address", "calendar_list", "availability", "events"])
        );
        for missing in [
            vec![Scope::OpenId],
            vec![Scope::Email, Scope::OpenId],
            vec![],
        ] {
            assert_eq!(
                partial(missing),
                ConnectResult::Cancelled(ConnectProblem::IdentityCheckFailed)
            );
        }
    }

    #[test]
    fn a_connected_outcome_carries_the_five_names_the_end_and_the_token_reference() {
        let connected = |ends: Option<u64>| {
            connect_result(
                oauth::ConnectOutcome::Connected {
                    subject: "111".to_owned(),
                    email: Email::new("ann@example.com").expect("an email"),
                    scopes: Scope::ALL.to_vec(),
                    refresh_token_ends_at: ends,
                },
                &account(),
            )
        };
        assert_eq!(
            connected(Some(1_000)),
            ConnectResult::Connected {
                subject: "111".to_owned(),
                email: Email::new("ann@example.com").expect("an email"),
                scopes: vec![
                    "openid".to_owned(),
                    "email".to_owned(),
                    "https://www.googleapis.com/auth/calendar.calendarlist.readonly".to_owned(),
                    "https://www.googleapis.com/auth/calendar.freebusy".to_owned(),
                    "https://www.googleapis.com/auth/calendar.events".to_owned(),
                ],
                refresh_token_ends_at_ms: Some(1_000),
                token_ref: token_ref(&account()),
            }
        );
        let ConnectResult::Connected {
            refresh_token_ends_at_ms,
            ..
        } = connected(Some(u64::MAX))
        else {
            panic!("connected");
        };
        assert_eq!(refresh_token_ends_at_ms, None, "past i64::MAX");
        assert_eq!(
            connect_result(oauth::ConnectOutcome::ConsentDenied, &account()),
            ConnectResult::ConsentDenied
        );
        assert_eq!(
            connect_result(oauth::ConnectOutcome::AccountMismatch, &account()),
            ConnectResult::AccountMismatch
        );
    }

    #[test]
    fn the_running_guard_clears_its_own_entry_and_leaves_another_generation() {
        let registry = Arc::new(Mutex::new(Registry::default()));
        let entry = |generation: u64| (account(), generation, Supersede::default());
        let guard = |generation: u64| Running {
            registry: Arc::clone(&registry),
            account: account(),
            generation,
        };

        lock(&registry).running = Some(entry(3));
        drop(guard(3));
        assert!(lock(&registry).running.is_none(), "its own entry is gone");

        lock(&registry).running = Some(entry(4));
        drop(guard(3));
        assert!(
            lock(&registry)
                .running
                .as_ref()
                .is_some_and(|(_, g, _)| *g == 4),
            "an entry of another generation stays"
        );
        let other = Id::new(format!("account-{:032x}", 8)).expect("an id");
        drop(Running {
            registry: Arc::clone(&registry),
            account: other,
            generation: 4,
        });
        assert!(
            lock(&registry).running.is_some(),
            "an entry of another account stays"
        );
    }

    #[test]
    fn the_quit_mark_is_shared_by_its_clones() {
        let mark = QuitMark::default();
        let other = mark.clone();
        assert!(!other.is_set());
        mark.set();
        assert!(other.is_set());
        assert_eq!(format!("{other:?}"), "QuitMark(true)");
    }
}
