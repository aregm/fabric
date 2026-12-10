//! The account link of Google accounts (D.8.1 to D.8.3, D.8.6; R8-41 to R8-46, R8-52, R8-54,
//! R8-55, R8-57, R8-59): the link of this run in memory, the link jobs a commit hands out, the
//! `provider.connect` commit that applies a sign-in's outcome or a sign-in's watchdog, the
//! `provider.revoke` commit that records an unlink's revocation, and the account signals that
//! provider answers carry, with the `provider.auth_lost` commit.
//!
//! A commit hands out a link job through `AfterCommit::job`. `after_commit` gives it to this
//! file, the one place of the guard of R8-46: with any attachment but Google the job is
//! dropped and nothing of it is kept. After a restart no sign-in is under way.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use fabric_desktop_contracts::owner::{Account, AccountState, Change};
use fabric_desktop_contracts::scalar::Id;
use fabric_storage::{
    Actor, AuthLostCause, ConnectProblem, Counter, Mutation, ProviderAccountRow, RevocationState,
    StoreFault, WriteTx,
};

use crate::broker::Job;
use crate::owner::commands::next_revision;
use crate::ports::{
    AccountSignal, AccountSignalKind, ConnectOrder, ConnectOutcome, ConnectResult, FlowName,
    RevokeOutcome, UnlinkOrder,
};
use crate::service::core::{Core, OrderKind};
use crate::service::lists::put_provider_account;
use crate::service::reconcile::reads_due_of_account;
use crate::service::{Cx, epochs, invariant};

/// Google's names of the five scopes a sign-in asks for, in the port's order (W05 3.6). A
/// `Connected` outcome must carry exactly these, compared as sets.
const GOOGLE_SCOPES: [&str; 5] = [
    "openid",
    "email",
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "https://www.googleapis.com/auth/calendar.freebusy",
    "https://www.googleapis.com/auth/calendar.events",
];

/// The port's fixed label of a scope a partial grant lacked, and Google's name of that scope,
/// in the port's order (R8-42). `openid` has no label: the adapter answers its absence
/// `Cancelled(IdentityCheckFailed)`.
const MISSING_LABELS: [(&str, &str); 4] = [
    ("address", GOOGLE_SCOPES[1]),
    ("calendar_list", GOOGLE_SCOPES[2]),
    ("availability", GOOGLE_SCOPES[3]),
    ("events", GOOGLE_SCOPES[4]),
];

/// The fixed start of a token's name; the account id follows it.
const TOKEN_REF_PREFIX: &str = "refresh-token-v1.";

/// How long a sign-in may go without an outcome, counted from the commit that sent or held its
/// `Connect` (D.8.6, R8-59): the browser's wait, five provider calls and the order watchdog's
/// margin.
pub(crate) const CONNECT_WATCHDOG_MS: i64 = 455_000;

/// The account link of one run, in memory (R8-52). After a restart nothing is under way.
#[derive(Default)]
pub(in crate::service) struct Link {
    /// The latest `Connect` sent whose outcome has not arrived (D.8.1 item 4).
    sign_in: Option<FlowName>,
    /// The unlinks in flight, by account, by their ids, each with whether it asked to revoke
    /// (R8-44, R8-63).
    unlinks: HashMap<Id, BTreeMap<u64, bool>>,
    /// The id of the last unlink of this run; ids start at 1.
    next_unlink_id: u64,
    /// The `Connect` held for an account while an unlink of it is in flight (D.8.1 item 4).
    held: HashMap<Id, ConnectOrder>,
    /// The sign-in watchdogs: by account, the watched generation and its deadline on the core
    /// clock (D.8.6, R8-45).
    watchdogs: HashMap<Id, (u64, i64)>,
    /// The accounts owed a `Forget`: a `Connected` outcome of another generation came while a
    /// `Connect` of the account was sent and its outcome not applied, or a `Connected` came while
    /// a `Connect` of the account was held (R8-44, R8-55, R8-63).
    forget_owed: HashSet<Id>,
}

impl Link {
    /// A `Connect` of `flow` leaves: the sign-in it replaces, when `sign_in` named another flow,
    /// which must be superseded first. `sign_in` then names `flow` (D.8.1 item 4).
    fn connect(&mut self, flow: FlowName) -> Option<FlowName> {
        self.sign_in
            .replace(flow.clone())
            .filter(|old| *old != flow)
    }

    /// The outcome of `flow` arrived: `sign_in` is cleared when it names that flow.
    fn arrived(&mut self, flow: &FlowName) {
        if self.sign_in.as_ref() == Some(flow) {
            self.sign_in = None;
        }
    }

    /// The unlink `order` leaves (D.8.3 step 5): it takes the next id of the run, the account
    /// joins the unlinks in flight with the id and whether the order asks to revoke, a `Connect`
    /// held for it is dropped, `sign_in` is cleared when it names the account, its watchdog ends,
    /// and no `Forget` is owed for it any more: the unlink forgets the token.
    fn unlink(&mut self, mut order: UnlinkOrder) -> UnlinkOrder {
        self.next_unlink_id += 1;
        order.unlink_id = self.next_unlink_id;
        let account_id = &order.account_id;
        self.unlinks
            .entry(account_id.clone())
            .or_default()
            .insert(order.unlink_id, order.revoke);
        self.held.remove(account_id);
        if self
            .sign_in
            .as_ref()
            .is_some_and(|flow| &flow.account_id == account_id)
        {
            self.sign_in = None;
        }
        self.watchdogs.remove(account_id);
        self.forget_owed.remove(account_id);
        order
    }

    /// The answer of the unlink `unlink_id` of `account_id`: when it was in flight, whether it
    /// asked to revoke, and it is no longer in flight; `None` when it was not in flight.
    fn unlinked(&mut self, unlink_id: u64, account_id: &Id) -> Option<bool> {
        let ids = self.unlinks.get_mut(account_id)?;
        let was = ids.remove(&unlink_id);
        if ids.is_empty() {
            self.unlinks.remove(account_id);
        }
        was
    }

    /// The earliest deadline of the sign-in watchdogs, on the core clock.
    pub(in crate::service) fn next_due_ms(&self) -> Option<i64> {
        self.watchdogs.values().map(|(_, deadline)| *deadline).min()
    }
}

/// The flow an outcome answers.
fn flow_of(outcome: &ConnectOutcome) -> FlowName {
    FlowName {
        account_id: outcome.account_id.clone(),
        generation: outcome.generation,
    }
}

/// Google's name of the first scope of the port's order that `missing` names by its label;
/// `None` when it names none of the four (the worker's text is never stored).
fn missing_scope_of(missing: &[String]) -> Option<&'static str> {
    MISSING_LABELS
        .iter()
        .find(|(label, _)| missing.iter().any(|m| m == label))
        .map(|(_, scope)| *scope)
}

/// What an applied outcome leaves (R8-54): the account's state, the connect problem and the
/// missing scope.
struct Failed {
    state: AccountState,
    problem: Option<ConnectProblem>,
    missing_scope: Option<&'static str>,
}

impl Failed {
    fn new(state: AccountState, problem: Option<ConnectProblem>) -> Failed {
        Failed {
            state,
            problem,
            missing_scope: None,
        }
    }
}

/// The checks of a `Connected` outcome, before any write (R8-41, R8-54): the first that fails,
/// or `None` when every one holds. A scope beyond the five is `cancelled` with
/// `unexpected_scope`; a missing `openid` is `cancelled` with `identity_check_failed`, as the
/// adapter answers it; a missing one of the four others is `partial_grant` with Google's name of
/// the first missing in the port's order; an empty subject is `cancelled` with
/// `identity_check_failed`; another subject on a reconnect is `account_mismatch`; a subject
/// another account holds is `account_mismatch` with `already_an_account`; a token name of
/// another form is `cancelled` with `identity_check_failed`. A subject is checked against the
/// shape the adapter accepts: 1 to 255 bytes of printable ASCII, `!` to `~`; any other is
/// `cancelled` with `identity_check_failed`.
fn check_connected(
    tx: &WriteTx<'_>,
    stored: &ProviderAccountRow,
    subject: &str,
    scopes: &[String],
    token_ref: &str,
) -> Result<Option<Failed>, StoreFault> {
    let granted: BTreeSet<&str> = scopes.iter().map(String::as_str).collect();
    if granted.iter().any(|s| !GOOGLE_SCOPES.contains(s)) {
        return Ok(Some(Failed::new(
            AccountState::Cancelled,
            Some(ConnectProblem::UnexpectedScope),
        )));
    }
    if !granted.contains(GOOGLE_SCOPES[0]) {
        return Ok(Some(Failed::new(
            AccountState::Cancelled,
            Some(ConnectProblem::IdentityCheckFailed),
        )));
    }
    if let Some(missing) = GOOGLE_SCOPES.iter().find(|s| !granted.contains(*s)) {
        return Ok(Some(Failed {
            missing_scope: Some(missing),
            ..Failed::new(AccountState::PartialGrant, None)
        }));
    }
    if !subject_shape(subject) {
        return Ok(Some(Failed::new(
            AccountState::Cancelled,
            Some(ConnectProblem::IdentityCheckFailed),
        )));
    }
    if stored.subject.as_deref().is_some_and(|s| s != subject) {
        return Ok(Some(Failed::new(AccountState::AccountMismatch, None)));
    }
    let other = tx
        .read()
        .provider_account_by_subject(subject)?
        .is_some_and(|row| row.account_id != stored.account_id);
    if other {
        return Ok(Some(Failed::new(
            AccountState::AccountMismatch,
            Some(ConnectProblem::AlreadyAnAccount),
        )));
    }
    if token_ref.strip_prefix(TOKEN_REF_PREFIX) != Some(stored.account_id.as_str()) {
        return Ok(Some(Failed::new(
            AccountState::Cancelled,
            Some(ConnectProblem::IdentityCheckFailed),
        )));
    }
    Ok(None)
}

/// True for a subject of the adapter's shape (its `oauth/id_token.rs`): 1 to 255 bytes, each
/// printable ASCII from `!` to `~`.
fn subject_shape(subject: &str) -> bool {
    (1..=255).contains(&subject.len()) && subject.bytes().all(|b| (b'!'..=b'~').contains(&b))
}

/// What the `provider.connect` commit did with an outcome.
enum Settled {
    /// Not applied, and nothing is owed.
    Ignored,
    /// A `Connected` of another generation came while a `Connect` of the account was sent and
    /// its outcome is not applied: a `Forget` is owed.
    Owed,
    /// Applied as a passing `Connected`.
    Connected,
    /// Applied as any other outcome, a `Forget` handed out or not.
    Failed,
}

/// The `provider.connect` commit of `outcome` (D.8.2, R8-41, R8-54, R8-55, R8-63). Applied only
/// when the account exists, has a provider account at the outcome's generation, and is
/// `awaiting_consent`; otherwise nothing is written. A `Connected` that is not applied, decided
/// from the store: for a `connected` account nothing follows, since its stored token is the one
/// its record names; for an account `awaiting_consent` at another generation, below or above the
/// outcome's, a `Forget` is owed, since a `Connect` of the account was sent and its outcome is
/// not applied, and a `Forget` sent now could delete the token that outcome stores; for an
/// unknown account or any other state `Forget` follows. An applied outcome writes, in this
/// order: the one raise of the revocation epoch, the provider account with its notice when the
/// owner's entry changed, and the account with its notice last. A passing `Connected` then asks
/// for the account's list and makes its changes in doubt due; any other applied outcome is
/// followed by `Forget` when the account had a token before, the outcome was `Connected`, or a
/// `Forget` is owed (`owed`).
fn connect_commit(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    outcome: &ConnectOutcome,
    owed: bool,
) -> Result<Settled, StoreFault> {
    let account_id = &outcome.account_id;
    let outcome_connected = matches!(outcome.result, ConnectResult::Connected { .. });
    /// What a `Connected` that is not applied leaves.
    enum Stale {
        Nothing,
        Owe,
        Forget,
    }
    let (found, stale) = {
        let r = tx.read();
        match (r.account(account_id)?, r.provider_account(account_id)?) {
            (Some(account), Some(provider))
                if provider.connect_generation == outcome.generation
                    && account.state == AccountState::AwaitingConsent =>
            {
                (Some((account, provider)), Stale::Nothing)
            }
            (Some(account), _) if account.state == AccountState::Connected => {
                (None, Stale::Nothing)
            }
            (Some(account), Some(provider))
                if account.state == AccountState::AwaitingConsent
                    && provider.connect_generation != outcome.generation =>
            {
                (None, Stale::Owe)
            }
            _ => (None, Stale::Forget),
        }
    };
    let Some((account, stored)) = found else {
        if !outcome_connected {
            return Ok(Settled::Ignored);
        }
        return Ok(match stale {
            Stale::Nothing => Settled::Ignored,
            Stale::Owe => Settled::Owed,
            Stale::Forget => {
                cx.after.job(Job::Forget(account_id.clone()));
                Settled::Ignored
            }
        });
    };
    let applied = apply_outcome(tx, cx, account, &stored, &outcome.result, false)?;
    if applied.connected {
        return Ok(Settled::Connected);
    }
    if applied.forget || owed {
        cx.after.job(Job::Forget(account_id.clone()));
    }
    Ok(Settled::Failed)
}

/// What an applied outcome did.
struct Applied {
    /// It was a passing `Connected`.
    connected: bool,
    /// It was any other outcome, and a `Forget` follows it: the account had a token before this
    /// sign-in, or the outcome was `Connected` (the worker stored a token).
    forget: bool,
}

/// Applies `result` to `account`, which is `awaiting_consent` at the generation of its provider
/// account `stored` (R8-41, R8-54), and writes, in this order: the one raise of the revocation
/// epoch, the provider account with its notice when the owner's entry changed, and the account
/// with its notice last. With `raise_generation` the provider account's `connect_generation`
/// rises by one too, so a late outcome of this generation is ignored (D.8.6). A passing
/// `Connected` then asks for the account's list and makes its changes in doubt due. Hands out no
/// job.
fn apply_outcome(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    account: Account,
    stored: &ProviderAccountRow,
    result: &ConnectResult,
    raise_generation: bool,
) -> Result<Applied, StoreFault> {
    let account_id = account.account_id.clone();
    let failed = match result {
        ConnectResult::Connected {
            subject,
            scopes,
            token_ref,
            ..
        } => check_connected(tx, stored, subject, scopes, token_ref)?,
        ConnectResult::ConsentDenied => Some(Failed::new(AccountState::ConsentDenied, None)),
        ConnectResult::PartialGrant { missing } => Some(Failed {
            missing_scope: missing_scope_of(missing),
            ..Failed::new(AccountState::PartialGrant, None)
        }),
        ConnectResult::AccountMismatch => Some(Failed::new(
            AccountState::AccountMismatch,
            // The order of a new account carried no subject: the adapter found the identity
            // among the other accounts' subjects.
            stored
                .subject
                .is_none()
                .then_some(ConnectProblem::AlreadyAnAccount),
        )),
        ConnectResult::Cancelled(problem) => {
            Some(Failed::new(AccountState::Cancelled, Some(*problem)))
        }
    };
    let revision = stored.revision + 1;
    let (row, record) = match (&failed, result) {
        (
            None,
            ConnectResult::Connected {
                subject,
                email,
                refresh_token_ends_at_ms,
                token_ref,
                ..
            },
        ) => (
            ProviderAccountRow {
                revision,
                subject: Some(subject.clone()),
                granted_scopes: GOOGLE_SCOPES.iter().map(|s| (*s).to_owned()).collect(),
                token_ref: Some(token_ref.clone()),
                state_before_connect: None,
                connected_at_ms: Some(cx.now_ms),
                refresh_token_ends_at_ms: *refresh_token_ends_at_ms,
                last_connect_problem: None,
                auth_lost: None,
                missing_scope: None,
                // The result of an earlier disconnect's revocation is not shown beside an
                // account connected again.
                revocation: None,
                ..stored.clone()
            },
            Account {
                revision: next_revision(account.revision.get())?,
                state: AccountState::Connected,
                email: Some(email.clone()),
                ..account.clone()
            },
        ),
        (Some(failed), _) => (
            ProviderAccountRow {
                revision,
                granted_scopes: Vec::new(),
                token_ref: None,
                // The broker holds no token, so it shows no token's end.
                refresh_token_ends_at_ms: None,
                state_before_connect: None,
                last_connect_problem: failed.problem,
                missing_scope: failed.missing_scope.map(str::to_owned),
                ..stored.clone()
            },
            Account {
                revision: next_revision(account.revision.get())?,
                state: failed.state,
                ..account.clone()
            },
        ),
        (None, _) => {
            return Err(invariant("only a connected outcome passes its checks"));
        }
    };
    let row = ProviderAccountRow {
        connect_generation: stored.connect_generation + u64::from(raise_generation),
        ..row
    };
    // The account's state changes and no grant ends, so the revocation epoch rises once.
    epochs::raise(tx, Counter::RevocationEpoch)?;
    put_provider_account(tx, Some(stored), row)?;
    tx.apply(Mutation::AccountPut {
        account: record.clone(),
    })?;
    tx.notify(Change::Account(record))?;
    if failed.is_none() {
        cx.after.list(account_id.clone());
        reads_due_of_account(tx, cx, &account_id)?;
        return Ok(Applied {
            connected: true,
            forget: false,
        });
    }
    Ok(Applied {
        connected: false,
        forget: stored.token_ref.is_some() || matches!(result, ConnectResult::Connected { .. }),
    })
}

impl Core {
    /// A `Connect` a commit handed out (D.8.1 item 4, D.8.6, R8-46, R8-52, R8-59). Without
    /// Google attached it is dropped and nothing of it is kept. Otherwise the account's watchdog
    /// watches the order's generation until the commit's time plus `CONNECT_WATCHDOG_MS`. While
    /// an unlink of the account is in flight the order is held, in place of an older held one,
    /// and nothing leaves; otherwise it leaves as `push_connect` hands it out.
    pub(in crate::service) fn send_connect(&mut self, order: ConnectOrder) {
        if !self.google_attached() {
            return;
        }
        let deadline = self.now.saturating_add(CONNECT_WATCHDOG_MS);
        self.link
            .watchdogs
            .insert(order.account_id.clone(), (order.generation, deadline));
        if self.link.unlinks.contains_key(&order.account_id) {
            self.link.held.insert(order.account_id.clone(), order);
            return;
        }
        self.push_connect(order);
    }

    /// Hands out the `Connect` `order`: when another sign-in is under way, its `Supersede`
    /// leaves first; then the `Connect`, which becomes the sign-in under way (D.8.1 item 4).
    fn push_connect(&mut self, order: ConnectOrder) {
        let flow = FlowName {
            account_id: order.account_id.clone(),
            generation: order.generation,
        };
        if let Some(older) = self.link.connect(flow) {
            self.outbox.jobs.push(Job::Supersede(older));
        }
        self.outbox.jobs.push(Job::Connect(order));
    }

    /// An `Unlink` a commit handed out (D.8.3 step 5, D.8.4, D.8.6; R8-44, R8-46, R8-52).
    /// Without Google attached it is dropped and nothing of it is kept. Otherwise it is numbered
    /// from the run's unlink ids, the account joins the unlinks in flight, a `Connect` held for
    /// the account is dropped, `sign_in` is cleared when it names the account, the account's
    /// watchdog ends, no `Forget` is owed for it any more, and the job leaves.
    pub(in crate::service) fn send_unlink(&mut self, order: UnlinkOrder) {
        if !self.google_attached() {
            return;
        }
        let order = self.link.unlink(order);
        self.outbox.jobs.push(Job::Unlink(order));
    }

    /// A `Supersede` or a `Forget` a commit handed out (R8-46, R8-52): it leaves as it is with
    /// Google attached, and is dropped otherwise.
    pub(in crate::service) fn send_link_job(&mut self, job: Job) {
        if self.google_attached() {
            self.outbox.jobs.push(job);
        }
    }

    /// The outcome of a sign-in (D.8.2, R8-41, R8-54, R8-55, R8-63), in one `provider.connect`
    /// commit by the broker. Without Google attached it is dropped, and nothing is read, written
    /// or kept. While a `Connect` of the outcome's account is held behind an unlink, that
    /// `Connect` was never sent, so the outcome is dropped unread and nothing is written; when it
    /// was `Connected`, a `Forget` is owed for the account. Otherwise `sign_in` is cleared when it
    /// names the outcome's flow. A `Connected` for an account `awaiting_consent` at another
    /// generation leaves a `Forget` owed; a passing `Connected` clears the owed mark, and any
    /// other applied outcome hands out the owed `Forget` and clears the mark. An applied outcome
    /// of the watched generation ends the account's watchdog.
    pub(crate) fn connected(&mut self, outcome: ConnectOutcome) -> Result<(), StoreFault> {
        // The account link acts only with Google attached (R8-46): nothing is read or written.
        if !self.google_attached() {
            return Ok(());
        }
        if self.link.held.contains_key(&outcome.account_id) {
            if matches!(outcome.result, ConnectResult::Connected { .. }) {
                self.link.forget_owed.insert(outcome.account_id);
            }
            return Ok(());
        }
        self.link.arrived(&flow_of(&outcome));
        let owed = self.link.forget_owed.contains(&outcome.account_id);
        let meta = self.meta("provider.connect", Actor::broker(), None, None);
        let settled = self.commit(meta, |tx, cx| connect_commit(tx, cx, &outcome, owed))?;
        match settled {
            Settled::Ignored => {}
            Settled::Owed => {
                self.link.forget_owed.insert(outcome.account_id);
            }
            Settled::Connected | Settled::Failed => {
                self.link.forget_owed.remove(&outcome.account_id);
                // An applied outcome of the watched generation ends its watchdog.
                if self
                    .link
                    .watchdogs
                    .get(&outcome.account_id)
                    .is_some_and(|(generation, _)| *generation == outcome.generation)
                {
                    self.link.watchdogs.remove(&outcome.account_id);
                }
            }
        }
        Ok(())
    }

    /// The answer of an unlink (D.8.3 step 5, R8-44, R8-63). Without Google attached it is
    /// dropped, and nothing is read, written or kept. An answer whose id is not in flight for its
    /// account is ignored. Otherwise the id leaves. Only the answer of an unlink that asked to
    /// revoke records a revocation's outcome, in one `provider.revoke` commit by the broker, which
    /// puts the provider account with `revoked` or `not_confirmed` and its notice only while its
    /// `revocation` is `pending`; the answer of an unlink that did not ask writes nothing, so it
    /// never records a revocation that nobody attempted. No outcome writes nothing. Then, when
    /// no unlink of the account is left in flight, a `Connect` held for it leaves, with the
    /// `Supersede` it needs, while its generation is still the account's and the account is
    /// still `awaiting_consent`; otherwise it is dropped with its watchdog (D.8.1 item 4). That
    /// drop is a guard: every commit that raises the generation or ends `awaiting_consent` while
    /// a `Connect` is held either hands out a newer `Connect`, which replaces the held one, or an
    /// `Unlink`, which drops it earlier.
    pub(crate) fn unlinked(
        &mut self,
        unlink_id: u64,
        account_id: &Id,
        outcome: Option<RevokeOutcome>,
    ) -> Result<(), StoreFault> {
        // The account link acts only with Google attached (R8-46): nothing is read or written.
        if !self.google_attached() {
            return Ok(());
        }
        let Some(asked) = self.link.unlinked(unlink_id, account_id) else {
            return Ok(());
        };
        if let Some(outcome) = outcome.filter(|_| asked) {
            let meta = self.meta("provider.revoke", Actor::broker(), None, None);
            self.commit(meta, |tx, _| revoke_commit(tx, account_id, &outcome))?;
        }
        if self.link.unlinks.contains_key(account_id) {
            return Ok(());
        }
        let Some(order) = self.link.held.remove(account_id) else {
            return Ok(());
        };
        let current = self.read(|r| {
            let awaiting = r
                .account(account_id)?
                .is_some_and(|a| a.state == AccountState::AwaitingConsent);
            let generation = r
                .provider_account(account_id)?
                .map(|p| p.connect_generation);
            Ok(awaiting && generation == Some(order.generation))
        })?;
        if current {
            self.push_connect(order);
        } else if self
            .link
            .watchdogs
            .get(account_id)
            .is_some_and(|(generation, _)| *generation == order.generation)
        {
            // The dropped order's sign-in never starts, so nothing is left to watch.
            self.link.watchdogs.remove(account_id);
        }
        Ok(())
    }

    /// The sign-in watchdogs past their deadline, from the pump (D.8.6; R8-45, R8-59). Each
    /// leaves, and one `provider.connect` commit by the broker reads the account again: when it
    /// is still `awaiting_consent` at the watched generation, it is applied as the outcome
    /// `Cancelled(timed_out)` with its generation raised by one more, so a late outcome is
    /// ignored, `sign_in` is cleared when it names the watched flow, and `Unlink` with no
    /// revocation and the watched generation to supersede follows; otherwise nothing is
    /// written. No `Forget` follows: the unlink forgets the token, and the sign-in worker may
    /// still be inside the flow. Watchdogs that pass together are handled in the order of their
    /// deadlines, then of their account ids, so their commits, their notices and the ids of their
    /// unlinks are the same from run to run (R8-65).
    pub(in crate::service) fn link_due(&mut self) -> Result<(), StoreFault> {
        if self.link.watchdogs.is_empty() {
            return Ok(());
        }
        let now = self.now;
        let mut due: Vec<(i64, Id, u64)> = self
            .link
            .watchdogs
            .iter()
            .filter(|(_, (_, deadline))| now >= *deadline)
            .map(|(account_id, (generation, deadline))| {
                (*deadline, account_id.clone(), *generation)
            })
            .collect();
        due.sort();
        for (_, account_id, generation) in due {
            self.link.watchdogs.remove(&account_id);
            let meta = self.meta("provider.connect", Actor::broker(), None, None);
            let applied = self.commit(meta, |tx, cx| {
                watchdog_commit(tx, cx, &account_id, generation)
            })?;
            if applied {
                self.link.arrived(&FlowName {
                    account_id,
                    generation,
                });
            }
        }
        Ok(())
    }

    /// At quit, with Google attached: the `Supersede` of the sign-in under way, when there is
    /// one, goes out with the quit's jobs (D.8.1 item 4, R8-59). Then the account link of this
    /// run is forgotten.
    pub(in crate::service) fn quit_link(&mut self) {
        if self.google_attached()
            && let Some(flow) = self.link.sign_in.take()
        {
            self.outbox.jobs.push(Job::Supersede(flow));
        }
        self.link = Link::default();
    }
}

/// The `provider.revoke` commit of a revocation's `outcome` (D.8.3 step 5): the account's
/// provider account is put with `revoked` or `not_confirmed`, revision plus one, and its notice,
/// only while its `revocation` is `pending`; otherwise nothing is written.
fn revoke_commit(
    tx: &mut WriteTx<'_>,
    account_id: &Id,
    outcome: &RevokeOutcome,
) -> Result<(), StoreFault> {
    let Some(stored) = tx.read().provider_account(account_id)? else {
        return Ok(());
    };
    if stored.revocation != Some(RevocationState::Pending) {
        return Ok(());
    }
    let revocation = match outcome {
        RevokeOutcome::Revoked => RevocationState::Revoked,
        RevokeOutcome::NotConfirmed => RevocationState::NotConfirmed,
    };
    let after = ProviderAccountRow {
        revision: stored.revision + 1,
        revocation: Some(revocation),
        ..stored.clone()
    };
    put_provider_account(tx, Some(&stored), after)
}

/// The `provider.connect` commit of a sign-in watchdog of `account_id` at `generation`
/// (D.8.6): applied as `Cancelled(timed_out)` with the generation raised by one, then `Unlink`
/// with no revocation and `generation` to supersede, only when the account is still
/// `awaiting_consent` at `generation`. True when it was applied.
fn watchdog_commit(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    account_id: &Id,
    generation: u64,
) -> Result<bool, StoreFault> {
    let (account, stored) = {
        let r = tx.read();
        match (r.account(account_id)?, r.provider_account(account_id)?) {
            (Some(account), Some(stored))
                if account.state == AccountState::AwaitingConsent
                    && stored.connect_generation == generation =>
            {
                (account, stored)
            }
            _ => return Ok(false),
        }
    };
    let result = ConnectResult::Cancelled(ConnectProblem::TimedOut);
    // No `Forget` follows, whatever the account held: the unlink forgets the token.
    let _ = apply_outcome(tx, cx, account, &stored, &result, true)?;
    cx.after.job(Job::Unlink(UnlinkOrder {
        unlink_id: 0,
        account_id: account_id.clone(),
        revoke: false,
        supersede: Some(generation),
    }));
    Ok(true)
}

/// The kind of a provider order whose answer carries an account signal (R8-57).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answered {
    /// A dispatch's attempt (`AttemptDone`).
    Dispatch,
    /// An observe (`ObserveDone`).
    Observe,
    /// A read (`ReadDone`).
    Read,
    /// A reconcile's read back (`ReconcileDone`).
    Reconcile,
    /// A calendar list (`ListDone`).
    List,
}

/// An account signal as the broker noted it before the answer that carried it was handled
/// (R8-57).
#[derive(Debug)]
pub(crate) struct NotedSignal {
    /// The signal's account.
    account_id: Id,
    /// What it learned.
    kind: AccountSignalKind,
    /// True when the answer's order was in flight, by its id, its kind and the signal's account,
    /// and the answer is not a list's: only then does `AccessChanged` ask for a list (R8-22,
    /// R8-61).
    asks: bool,
}

impl Core {
    /// Notes the account signal `signal` of an answer of a provider order of kind `answered`
    /// with id `order_id`, before the answer is handled (R8-57, R8-61): for a dispatch, an
    /// observe, a read and a reconcile, whether the core's orders hold that id with that kind and
    /// with the signal's account. A signal that names another account than its order's asks for
    /// nothing. A list's own answer never asks for a list, so whether its order is in the lists'
    /// map is not read. What the handler then decides about the answer is not read either.
    /// Without Google attached nothing is read and nothing is noted.
    pub(crate) fn note_signal(
        &self,
        signal: Option<&AccountSignal>,
        order_id: u64,
        answered: Answered,
    ) -> Option<NotedSignal> {
        if !self.google_attached() {
            return None;
        }
        let signal = signal?;
        let kind = match answered {
            Answered::Dispatch => Some(OrderKind::Dispatch),
            Answered::Observe => Some(OrderKind::Observe),
            Answered::Read => Some(OrderKind::Read),
            Answered::Reconcile => Some(OrderKind::Reconcile),
            Answered::List => None,
        };
        let asks = kind.is_some_and(|kind| {
            self.orders
                .get(&order_id)
                .is_some_and(|order| order.kind == kind && order.account_id == signal.account_id)
        });
        Some(NotedSignal {
            account_id: signal.account_id.clone(),
            kind: signal.kind.clone(),
            asks,
        })
    }

    /// Applies an account signal the broker noted (DD15, D.8.2, R8-57), once the answer that
    /// carried it was handled and before the step's due work: one way for all five kinds of
    /// answer, applied or ignored. Without Google attached it returns at once, unread. A signal
    /// changes an account only when it has a provider account. `AuthLost` is one
    /// `provider.auth_lost` commit by the broker, whether or not the answer's order was in flight;
    /// it changes only a `connected` account, and on any other account or state writes nothing.
    /// `AuthLost` is applied to the signal's account, whatever account the answer's order was
    /// for. `AccessChanged` writes nothing: it asks for the account's list, not before
    /// `LIST_MIN_INTERVAL_MS` after its last list's start (R8-22), only when the answer's order
    /// was in flight for the signal's account and the answer is not a list's (R8-61).
    pub(crate) fn account_signal(&mut self, noted: Option<NotedSignal>) -> Result<(), StoreFault> {
        // The account link acts only with Google attached (R8-46): nothing is read or written.
        if !self.google_attached() {
            return Ok(());
        }
        let Some(noted) = noted else {
            return Ok(());
        };
        match noted.kind {
            AccountSignalKind::AuthLost(cause) => {
                let meta = self.meta("provider.auth_lost", Actor::broker(), None, None);
                self.commit(meta, |tx, cx| {
                    auth_lost_commit(tx, cx, &noted.account_id, cause)
                })
            }
            AccountSignalKind::AccessChanged => {
                if !noted.asks {
                    return Ok(());
                }
                let google = self.read(|r| r.provider_account(&noted.account_id))?;
                if google.is_some() {
                    let now = self.now;
                    self.lists.want_after_change(noted.account_id, now);
                }
                Ok(())
            }
        }
    }
}

/// The `provider.auth_lost` commit of `AuthLost(cause)` on `account_id` (DD15, D.8.2, R8-57).
/// Only an account that exists, has a provider account and is `connected` changes; otherwise
/// nothing is written. It writes, in this order: the one raise of the revocation epoch, the
/// provider account with `auth_lost` the cause, the token's name, the token's end and the
/// scopes cleared, revision plus one, and its notice when the owner's entry changed, then the
/// account `reauthentication_required`, revision plus one, with its notice last. The account's
/// list ends with the commit. No job (R8-64, R8-66). Where a refresh failed, the adapter has
/// deleted the stored token before it signals, unless the delete failed. Where a call was
/// refused for a missing permission, the token stays stored under the account's name until a
/// reconnect replaces it, a disconnect's unlink removes it or the unlink of the next start with
/// Google forgets it. No new order leaves for the account meanwhile.
fn auth_lost_commit(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    account_id: &Id,
    cause: AuthLostCause,
) -> Result<(), StoreFault> {
    let (account, stored) = {
        let r = tx.read();
        match (r.account(account_id)?, r.provider_account(account_id)?) {
            (Some(account), Some(stored)) if account.state == AccountState::Connected => {
                (account, stored)
            }
            _ => return Ok(()),
        }
    };
    // The account's state changes and no grant ends, so the revocation epoch rises once.
    epochs::raise(tx, Counter::RevocationEpoch)?;
    let row = ProviderAccountRow {
        revision: stored.revision + 1,
        auth_lost: Some(cause),
        token_ref: None,
        // The token's end goes with the token's name (R8-54).
        refresh_token_ends_at_ms: None,
        granted_scopes: Vec::new(),
        ..stored.clone()
    };
    put_provider_account(tx, Some(&stored), row)?;
    let record = Account {
        revision: next_revision(account.revision.get())?,
        state: AccountState::ReauthenticationRequired,
        ..account
    };
    tx.apply(Mutation::AccountPut {
        account: record.clone(),
    })?;
    tx.notify(Change::Account(record))?;
    cx.after.drop_list(account_id.clone());
    Ok(())
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::scalar::Label;
    use fabric_storage::ProverKind;

    use super::*;
    use crate::broker::{Attachments, ProviderKind};
    use crate::ports::{ProverIdentity, ProverStatus};
    use crate::service::core::testing::{self, T0, TempDir};

    fn flow(account: &str, generation: u64) -> FlowName {
        FlowName {
            account_id: Id::new(account).unwrap(),
            generation,
        }
    }

    /// I.20, R8-41: the core's copy of the five scope names is Google's, in the port's order.
    /// Each is a contract label, so a stored missing scope is always one.
    #[test]
    fn the_five_scope_names_are_googles() {
        assert_eq!(
            GOOGLE_SCOPES,
            [
                "openid",
                "email",
                "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
                "https://www.googleapis.com/auth/calendar.freebusy",
                "https://www.googleapis.com/auth/calendar.events",
            ]
        );
        for scope in GOOGLE_SCOPES {
            assert!(Label::new(scope).is_ok(), "{scope}");
        }
    }

    /// I.20, R8-42: the four labels of the port map to Google's names, in the port's order.
    #[test]
    fn the_four_labels_map_to_googles_names() {
        assert_eq!(
            MISSING_LABELS,
            [
                ("address", "email"),
                (
                    "calendar_list",
                    "https://www.googleapis.com/auth/calendar.calendarlist.readonly"
                ),
                (
                    "availability",
                    "https://www.googleapis.com/auth/calendar.freebusy"
                ),
                ("events", "https://www.googleapis.com/auth/calendar.events"),
            ]
        );
        let names =
            |labels: &[&str]| -> Vec<String> { labels.iter().map(|l| (*l).to_owned()).collect() };
        assert_eq!(missing_scope_of(&names(&["address"])), Some("email"));
        assert_eq!(
            missing_scope_of(&names(&["events", "availability"])),
            Some("https://www.googleapis.com/auth/calendar.freebusy"),
            "the first of the port's order wins, whatever the worker's order"
        );
        assert_eq!(missing_scope_of(&names(&["openid", "something"])), None);
        assert_eq!(missing_scope_of(&[]), None);
    }

    /// D.8.1 item 4: a `Connect` supersedes the sign-in under way when it is another flow, of
    /// another account or of this account at another generation, and becomes the one under way;
    /// an outcome clears only its own flow.
    #[test]
    fn a_connect_supersedes_another_flow_and_an_outcome_clears_only_its_own() {
        let mut link = Link::default();
        assert_eq!(link.connect(flow("acct-a", 1)), None);
        assert_eq!(link.connect(flow("acct-b", 1)), Some(flow("acct-a", 1)));
        assert_eq!(link.connect(flow("acct-b", 2)), Some(flow("acct-b", 1)));
        link.arrived(&flow("acct-b", 1));
        assert_eq!(link.sign_in, Some(flow("acct-b", 2)), "an older outcome");
        link.arrived(&flow("acct-b", 2));
        assert_eq!(link.sign_in, None);
        assert_eq!(link.connect(flow("acct-a", 2)), None, "nothing under way");
    }

    /// A `Connect` of `account` at `generation`, for a new account.
    fn connect_order(account: &str, generation: u64) -> ConnectOrder {
        ConnectOrder {
            account_id: Id::new(account).unwrap(),
            generation,
            subject: None,
            known_subjects: Vec::new(),
        }
    }

    /// An `Unlink` of `account` with no revocation, not numbered yet.
    fn unlink_order(account: &str) -> UnlinkOrder {
        UnlinkOrder {
            unlink_id: 0,
            account_id: Id::new(account).unwrap(),
            revoke: false,
            supersede: Some(1),
        }
    }

    /// True when the link of this run holds nothing.
    fn empty(link: &Link) -> bool {
        link.sign_in.is_none()
            && link.unlinks.is_empty()
            && link.next_unlink_id == 0
            && link.held.is_empty()
            && link.watchdogs.is_empty()
            && link.forget_owed.is_empty()
    }

    /// Google with a ready Isabelle prover.
    fn google_isabelle() -> Attachments {
        Attachments {
            prover: Some(ProverIdentity {
                kind: ProverKind::Isabelle,
                health: ProverStatus::Ready,
            }),
            provider: Some(ProviderKind::Google),
        }
    }

    /// D.8.3 step 5, R8-44, R8-52: unlinks are numbered from 1 in the run; an unlink drops the
    /// `Connect` held for its account, clears `sign_in` when it names the account, ends its
    /// watchdog and its owed `Forget`; an answer leaves only its own id, and only for its account.
    /// It sets a state of the link's memory that the broker never makes: a held `Connect` with no
    /// unlink in flight.
    #[test]
    fn an_unlink_is_numbered_and_clears_what_its_account_held() {
        let mut link = Link::default();
        let a = Id::new("acct-a").unwrap();
        assert_eq!(link.connect(flow("acct-a", 1)), None);
        link.held.insert(a.clone(), connect_order("acct-a", 2));
        link.watchdogs.insert(a.clone(), (2, 10));
        link.forget_owed.insert(a.clone());
        let first = link.unlink(unlink_order("acct-a"));
        let second = link.unlink(unlink_order("acct-b"));
        assert_eq!((first.unlink_id, second.unlink_id), (1, 2));
        assert!(link.sign_in.is_none());
        assert!(link.held.is_empty() && link.watchdogs.is_empty() && link.forget_owed.is_empty());
        assert_eq!(link.unlinked(2, &a), None, "another account's id");
        assert_eq!(link.unlinked(7, &a), None, "an unknown id");
        assert_eq!(
            link.unlinked(1, &a),
            Some(false),
            "it did not ask to revoke"
        );
        assert_eq!(link.unlinked(1, &a), None, "twice");
        assert!(!link.unlinks.contains_key(&a));
    }

    /// R8-59: quit with Google attached hands out the `Supersede` of the sign-in under way and
    /// leaves the account link of the run empty, with an unlink in flight, a held `Connect` and a
    /// watchdog: no next due time is left for it.
    #[test]
    fn quit_leaves_the_link_empty() {
        let dir = TempDir::new();
        let mut core = testing::open(&dir, google_isabelle(), T0);
        core.send_connect(connect_order("acct-a", 1));
        core.send_unlink(unlink_order("acct-b"));
        core.send_connect(connect_order("acct-b", 2));
        assert!(core.link.held.contains_key(&Id::new("acct-b").unwrap()));
        assert!(core.link.next_due_ms().is_some());
        let _ = core.take_outbox();
        core.quit().unwrap();
        let jobs = core.take_outbox().jobs;
        assert!(
            matches!(jobs.as_slice(), [Job::Supersede(f)] if *f == flow("acct-a", 1)),
            "the quit's Supersede"
        );
        assert!(empty(&core.link));
        assert_eq!(core.link.next_due_ms(), None);
    }

    /// R8-46, R8-52: without Google attached a link job is dropped and nothing of it is kept,
    /// and quit hands out no `Supersede`. The `sign_in` set by hand is a state the broker never
    /// makes without Google.
    #[test]
    fn without_google_nothing_of_a_link_job_is_kept() {
        let dir = TempDir::new();
        let attachments = Attachments {
            provider: None,
            ..google_isabelle()
        };
        let mut core = testing::open(&dir, attachments, T0);
        let _ = core.take_outbox();
        core.send_connect(connect_order("acct-a", 1));
        core.send_unlink(unlink_order("acct-a"));
        assert!(empty(&core.link));
        assert!(core.take_outbox().jobs.is_empty());
        core.link.sign_in = Some(flow("acct-a", 1));
        core.quit().unwrap();
        assert!(core.take_outbox().jobs.is_empty());
        assert!(empty(&core.link));
    }
}
