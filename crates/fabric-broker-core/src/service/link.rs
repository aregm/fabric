//! The account link of Google accounts (D.8.1, D.8.2; R8-41, R8-42, R8-46, R8-52, R8-54,
//! R8-55): the link of this run in memory, the link jobs a commit hands out, and the
//! `provider.connect` commit that applies a sign-in's outcome.
//!
//! A commit hands out a link job through `AfterCommit::job`. `after_commit` gives it to this
//! file, the one place of the guard of R8-46: with any attachment but Google the job is
//! dropped and nothing of it is kept. After a restart no sign-in is under way.

use std::collections::{BTreeSet, HashSet};

use fabric_desktop_contracts::owner::{Account, AccountState, Change};
use fabric_desktop_contracts::scalar::Id;
use fabric_storage::{
    Actor, ConnectProblem, Counter, Mutation, ProviderAccountRow, StoreFault, WriteTx,
};

use crate::broker::Job;
use crate::owner::commands::next_revision;
use crate::ports::{ConnectOrder, ConnectOutcome, ConnectResult, FlowName};
use crate::service::core::Core;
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

/// The account link of one run, in memory (R8-52). After a restart nothing is under way.
#[derive(Default)]
pub(in crate::service) struct Link {
    /// The latest `Connect` sent whose outcome has not arrived (D.8.1 item 4).
    sign_in: Option<FlowName>,
    /// The accounts owed a `Forget`: a stale `Connected` outcome came while a newer `Connect` of
    /// the account was sent and its outcome not applied (R8-44, R8-55).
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
    /// A stale `Connected` came while a newer `Connect` of the account was sent and its outcome
    /// is not applied: a `Forget` is owed.
    Owed,
    /// Applied as a passing `Connected`.
    Connected,
    /// Applied as any other outcome, a `Forget` handed out or not.
    Failed,
}

/// The `provider.connect` commit of `outcome` (D.8.2, R8-41, R8-54, R8-55). Applied only when
/// the account exists, has a provider account at the outcome's generation, and is
/// `awaiting_consent`; otherwise nothing is written. A `Connected` that is not applied, decided
/// from the store: for a `connected` account nothing follows, since its stored token is the one
/// its record names; for an account `awaiting_consent` at a newer generation a `Forget` is owed,
/// since a newer `Connect` was sent and its outcome is not applied, and a `Forget` sent now could
/// delete the token that outcome stores; for an unknown account or any other state `Forget`
/// follows. An applied
/// outcome writes, in this order: the one raise of the revocation epoch, the provider account
/// with its notice when the owner's entry changed, and the account with its notice last. A
/// passing `Connected` then asks for the account's list and makes its changes in doubt due; any
/// other applied outcome is followed by `Forget` when the account had a token before, the
/// outcome was `Connected`, or a `Forget` is owed (`owed`).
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
                    && provider.connect_generation > outcome.generation =>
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
    let failed = match &outcome.result {
        ConnectResult::Connected {
            subject,
            scopes,
            token_ref,
            ..
        } => check_connected(tx, &stored, subject, scopes, token_ref)?,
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
    let (row, record) = match (&failed, &outcome.result) {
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
    // The account's state changes and no grant ends, so the revocation epoch rises once.
    epochs::raise(tx, Counter::RevocationEpoch)?;
    put_provider_account(tx, Some(&stored), row)?;
    tx.apply(Mutation::AccountPut {
        account: record.clone(),
    })?;
    tx.notify(Change::Account(record))?;
    if failed.is_none() {
        cx.after.list(account_id.clone());
        reads_due_of_account(tx, cx, account_id)?;
        return Ok(Settled::Connected);
    }
    if stored.token_ref.is_some() || outcome_connected || owed {
        cx.after.job(Job::Forget(account_id.clone()));
    }
    Ok(Settled::Failed)
}

impl Core {
    /// A `Connect` a commit handed out (D.8.1 item 4, R8-46, R8-52). Without Google attached it
    /// is dropped and nothing of it is kept. Otherwise, when another sign-in is under way, its
    /// `Supersede` leaves first, then the `Connect`, which becomes the sign-in under way.
    pub(in crate::service) fn send_connect(&mut self, order: ConnectOrder) {
        if !self.google_attached() {
            return;
        }
        let flow = FlowName {
            account_id: order.account_id.clone(),
            generation: order.generation,
        };
        if let Some(older) = self.link.connect(flow) {
            self.outbox.jobs.push(Job::Supersede(older));
        }
        self.outbox.jobs.push(Job::Connect(order));
    }

    /// A `Supersede` or a `Forget` a commit handed out (R8-46, R8-52): it leaves as it is with
    /// Google attached, and is dropped otherwise.
    pub(in crate::service) fn send_link_job(&mut self, job: Job) {
        if self.google_attached() {
            self.outbox.jobs.push(job);
        }
    }

    /// The outcome of a sign-in (D.8.2, R8-41, R8-54, R8-55), in one `provider.connect` commit
    /// by the broker. Without Google attached it is dropped, and nothing is read, written or
    /// kept. `sign_in` is cleared when it names the outcome's flow. A stale `Connected` for an
    /// account `awaiting_consent` at a newer generation leaves a `Forget` owed; a
    /// passing `Connected` clears the owed mark, and any other applied outcome hands out the
    /// owed `Forget` and clears the mark.
    pub(crate) fn connected(&mut self, outcome: ConnectOutcome) -> Result<(), StoreFault> {
        // The account link acts only with Google attached (R8-46): nothing is read or written.
        if !self.google_attached() {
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
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::scalar::Label;

    use super::*;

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
}
