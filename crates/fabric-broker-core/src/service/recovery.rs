//! Recovery at open (5.8): the one transaction that closes what the last run left open.
//!
//! It runs in every `Core::open`, at start and at every reopen, as one `broker.started`
//! transaction (idempotency `startup`/run id): a new run; every live session ends with its
//! session grants (`broker_restart`); every issued authorization is voided; `queued` goes back
//! to a fresh proof; a change in `dispatching` becomes `outcome_unknown` with its open attempt
//! finished so; a read in `dispatching` finishes its open attempt `no_answer_in_time` and waits
//! for its retry, or fails once its retry budget is spent (BD8), and a read of an agent that is
//! not approved goes on from its retry to `cancelled` (X22); `applied` becomes `reconciled`;
//! a change in doubt is due for a read (D.7.4); a list or a release that no call can wait for
//! any more is cancelled (BD4); every other request the pipeline drives is due now; every held
//! result past its time is purged `expired`, its read's one-request grant ended
//! `result_expired` (B.9, V15); every account `awaiting_consent` with a provider account is
//! settled (D.8.4, R8-58); with Google attached, the unlinks of a start leave, then every
//! connected Google account asks for its calendar list (R8-15). Quit is the matching
//! transaction at the end of input.

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::owner::{Account, AccountState, AttemptOutcome, Change};
use fabric_storage::{
    Actor, Counter, IdempotencyScope, Mutation, ObservationPurpose, ProviderAccountRow, PurgeCause,
    ReadOutcome, RevocationState, SessionEndReason, StoreFault, VoidReason, WriteTx,
};

use crate::broker::{Job, RECONCILE_FIRST_READ_DELAY_MS, RECONCILE_SECOND_READ_MS, RetryPolicy};
use crate::owner::commands::next_revision;
use crate::ports::UnlinkOrder;
use crate::service::core::Core;
use crate::service::held::needs_its_call;
use crate::service::lists::{Lists, put_provider_account};
use crate::service::pipeline::{no_retry_when_removed, retry_due};
use crate::service::purge::purge_held;
use crate::service::reads::{budget_spent, finish_read};
use crate::service::requests::{holds_result, move_request};
use crate::service::sessions::end_session;
use crate::service::{Cx, epochs, invariant, plain};

/// The recovery's changes, inside its transaction; `policy` is the run's retry policy, which a
/// read left in `dispatching` retries under (BD8, R5-155). Every account `awaiting_consent` with
/// a provider account is settled, whatever is attached (D.8.4). With `google`, true when Google
/// is attached, the unlinks of a start are handed out first (R8-58): one with a revocation for
/// each provider account whose revocation is `pending`, and one without for each other account
/// with a provider account that is not `connected` after recovery; then every account that has a
/// provider account and is `connected` after recovery asks for its calendar list (R8-15).
fn recover(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    policy: &RetryPolicy,
    google: bool,
) -> Result<(), StoreFault> {
    let now = cx.now_ms;
    let first_read = now.saturating_add(RECONCILE_FIRST_READ_DELAY_MS);
    tx.apply(Mutation::RunStarted {
        run_id: cx.run_id,
        at_ms: now,
    })?;
    for session in tx.read().live_sessions()? {
        end_session(tx, cx, &session.session_id, SessionEndReason::BrokerRestart)?;
    }
    for authorization in tx.read().issued_authorizations()? {
        tx.apply(Mutation::AuthorizationVoided {
            authorization_id: authorization.authorization.authorization_id,
            at_ms: now,
            reason: VoidReason::BrokerRestart,
        })?;
    }
    for record in tx.read().open_requests()? {
        let request_id = record.row.request.request_id.clone();
        match record.row.request.status.state() {
            RequestState::Queued => {
                move_request(
                    tx,
                    cx,
                    &request_id,
                    plain(RequestState::ProvingFreshPermit)?,
                    Some(now),
                )?;
            }
            // A read changes nothing at the provider, so it is never in doubt: its open attempt
            // ends with no answer in time, and BD8 decides with no hint.
            RequestState::Dispatching if holds_result(record.row.request.tool) => {
                let (attempts, first_ms) =
                    finish_read(tx, cx, &request_id, ReadOutcome::NoAnswerInTime)?;
                match retry_due(policy, attempts, first_ms, None, now) {
                    Some(due) => {
                        move_request(
                            tx,
                            cx,
                            &request_id,
                            plain(RequestState::RetryWait)?,
                            Some(due),
                        )?;
                        no_retry_when_removed(tx, cx, &request_id)?;
                    }
                    None => {
                        move_request(tx, cx, &request_id, budget_spent()?, None)?;
                    }
                }
            }
            RequestState::Dispatching => {
                if let Some(effect) = tx.read().effect_of(&request_id)? {
                    let open = tx
                        .read()
                        .attempts(&effect.effect_id)?
                        .last()
                        .is_some_and(|a| a.attempt.outcome.is_none());
                    if open {
                        tx.apply(Mutation::AttemptFinished {
                            effect_id: effect.effect_id,
                            number: effect.attempts_started,
                            finished_at_ms: now,
                            outcome: AttemptOutcome::OutcomeUnknown,
                        })?;
                    }
                }
                move_request(
                    tx,
                    cx,
                    &request_id,
                    plain(RequestState::OutcomeUnknown)?,
                    Some(first_read),
                )?;
            }
            RequestState::OutcomeUnknown => {
                tx.apply(Mutation::RequestScheduled {
                    request_id,
                    due_at_ms: Some(first_read),
                    reproofs: record.reproofs,
                })?;
            }
            // Every reconcile row of a request in `reconciling` is a read that waits for a second
            // one: the next read waits for the second read's time after the first such row.
            RequestState::Reconciling => {
                let not_yet = tx
                    .read()
                    .observations_of(&request_id)?
                    .into_iter()
                    .filter(|o| o.purpose == ObservationPurpose::Reconcile)
                    .map(|o| o.observed_at_ms)
                    .min();
                let due = not_yet.map_or(first_read, |at| {
                    first_read.max(at.saturating_add(RECONCILE_SECOND_READ_MS))
                });
                tx.apply(Mutation::RequestScheduled {
                    request_id,
                    due_at_ms: Some(due),
                    reproofs: record.reproofs,
                })?;
            }
            // No commit leaves a request in `applied`; one found there is settled with no event
            // recorded (B.14). The move is terminal, so its one-request grants end consumed.
            RequestState::Applied => {
                move_request(tx, cx, &request_id, plain(RequestState::Reconciled)?, None)?;
            }
            // A held answer does not outlive its run, so no call waits for a list or a release
            // any more: a plain move cancels it. One in `pending_approval` keeps its card.
            RequestState::Received
            | RequestState::Validating
            | RequestState::ProvingClassification
            | RequestState::ProvingFreshPermit
            | RequestState::Allowed
            | RequestState::Approved
                if needs_its_call(record.row.request.tool) =>
            {
                move_request(tx, cx, &request_id, plain(RequestState::Cancelled)?, None)?;
            }
            RequestState::Received
            | RequestState::Validating
            | RequestState::ProvingClassification
            | RequestState::ProvingFreshPermit
            | RequestState::Allowed
            | RequestState::Approved => {
                tx.apply(Mutation::RequestScheduled {
                    request_id,
                    due_at_ms: Some(now),
                    reproofs: record.reproofs,
                })?;
            }
            _ => {}
        }
    }
    for row in tx.read().due_purges(now)? {
        let _ = purge_held(tx, cx, &row, PurgeCause::Expired)?;
    }
    recover_accounts(tx)?;
    if google {
        let mut connected = Vec::new();
        for row in tx.read().provider_accounts()? {
            let account = tx
                .read()
                .account(&row.account_id)?
                .ok_or(invariant("a provider account has its account"))?;
            let is_connected = account.state == AccountState::Connected;
            let revoke = row.revocation == Some(RevocationState::Pending);
            if revoke || !is_connected {
                cx.after.job(Job::Unlink(UnlinkOrder {
                    unlink_id: 0,
                    account_id: row.account_id.clone(),
                    revoke,
                    supersede: None,
                }));
            }
            if is_connected {
                connected.push(row.account_id);
            }
        }
        // The unlinks of a start leave before the lists are asked for (R8-58).
        for account_id in connected {
            cx.after.list(account_id);
        }
    }
    Ok(())
}

/// Recovery of accounts (D.8.4; R8-40, R8-42, R8-58): every account that has a provider account
/// and is `awaiting_consent` takes the state in `state_before_connect` when its provider account
/// has a subject and that state is not `awaiting_consent`, and becomes `cancelled` otherwise. Its provider account is put
/// with `state_before_connect` cleared, and when it becomes `cancelled` also `missing_scope`,
/// `last_connect_problem`, the token's name and end and the scopes, with its notice when the
/// owner's entry changed; the account is
/// put with revision plus one and its notice. The revocation epoch rises once, first, when any
/// account changes.
fn recover_accounts(tx: &mut WriteTx<'_>) -> Result<(), StoreFault> {
    let mut changes = Vec::new();
    for row in tx.read().provider_accounts()? {
        let account = tx
            .read()
            .account(&row.account_id)?
            .ok_or(invariant("a provider account has its account"))?;
        if account.state == AccountState::AwaitingConsent {
            changes.push((account, row));
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    // The accounts' states change and no grant ends, so the revocation epoch rises once.
    epochs::raise(tx, Counter::RevocationEpoch)?;
    for (account, stored) in changes {
        // The core never leaves an account `awaiting_consent` across a start (R8-40), so a
        // stored state before of `awaiting_consent` recovers as none does.
        let state = match (&stored.subject, stored.state_before_connect) {
            (Some(_), Some(state)) if state != AccountState::AwaitingConsent => state,
            _ => AccountState::Cancelled,
        };
        let restored = ProviderAccountRow {
            revision: stored.revision + 1,
            state_before_connect: None,
            ..stored.clone()
        };
        // A cancelled account names no token, like every write that leaves an account without
        // a usable one; the start's `Unlink` forgets the token.
        let after = if state == AccountState::Cancelled {
            ProviderAccountRow {
                missing_scope: None,
                last_connect_problem: None,
                token_ref: None,
                refresh_token_ends_at_ms: None,
                granted_scopes: Vec::new(),
                ..restored
            }
        } else {
            restored
        };
        put_provider_account(tx, Some(&stored), after)?;
        let account = Account {
            revision: next_revision(account.revision.get())?,
            state,
            ..account
        };
        tx.apply(Mutation::AccountPut {
            account: account.clone(),
        })?;
        tx.notify(Change::Account(account))?;
    }
    Ok(())
}

impl Core {
    /// The recovery transaction of 5.8.
    pub(in crate::service) fn recover(&mut self) -> Result<(), StoreFault> {
        let mut meta = self.meta("broker.started", Actor::broker(), None, None);
        meta.idempotency = Some((IdempotencyScope::Startup, self.run_id.to_string()));
        let policy = self.settings.retry;
        let google = self.google_attached();
        self.commit(meta, |tx, cx| recover(tx, cx, &policy, google))
    }

    /// End of input (5.8): one `broker.quit` transaction ends the live sessions and their
    /// session grants (`app_quit`), writes the open `busy` and `handshake_failed` windows and
    /// ends the run cleanly.
    /// The held answers still valid before it are answered with their status once it returned,
    /// before the connections close; a fault of the commit answers nothing (B.8.4). No
    /// job begins after it and no answer is matched: the agent and system proofs and the orders
    /// in flight are forgotten, and so are the observe tries, the failed reconcile reads, the
    /// system re-proof counts and the calendar lists wanted and in flight (R8-23); `dispatching`
    /// effects are left for the next start. Every bound connection and every connection in a
    /// handshake is closed, and the core forgets every connection it knew. With Google attached,
    /// the `Supersede` of the sign-in under way goes out with the quit's jobs; then the account
    /// link of this run is forgotten (R8-59).
    pub(crate) fn quit(&mut self) -> Result<(), StoreFault> {
        let answers = self.take_held_for_quit()?;
        let windows = self.take_windows(true);
        let run_id = self.run_id;
        let meta = self.meta("broker.quit", Actor::broker(), None, None);
        self.commit(meta, |tx, cx| {
            for session in tx.read().live_sessions()? {
                end_session(tx, cx, &session.session_id, SessionEndReason::AppQuit)?;
            }
            for entry in windows {
                tx.audit(entry)?;
            }
            tx.apply(Mutation::RunEnded {
                run_id,
                at_ms: cx.now_ms,
                clean: true,
            })
        })?;
        self.outbox.agent.extend(answers);
        let mut open: Vec<_> = self.connections.drain().map(|(c, _)| c).collect();
        open.extend(self.handshakes.keys().copied());
        open.sort_by_key(|connection| connection.0);
        for connection in open {
            self.close_connection(connection);
        }
        self.handshakes.clear();
        self.closing.clear();
        self.session_starts.clear();
        self.in_flight.clear();
        self.system_in_flight.clear();
        self.system_reproofs.clear();
        self.observe_tries.clear();
        self.failed_reads.clear();
        self.orders.clear();
        self.lists = Lists::default();
        self.quit_link();
        Ok(())
    }
}
