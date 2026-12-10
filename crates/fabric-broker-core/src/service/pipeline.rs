//! The pipeline (5.7): proofs, authorizations, dispatch intents and attempt results.
//!
//! The pump takes one due request at a time and moves it as far as it can go without an
//! outside answer, in one commit; a proof result and an attempt result are each one commit.
//! Nothing leaves for a worker before the commit that records it returned (7.1).

use std::collections::btree_map;

use fabric_desktop_contracts::agent::EventView;
use fabric_desktop_contracts::common::{CalendarRef, EventRef, FailureCode, ToolName};
use fabric_desktop_contracts::owner::{
    ApprovalCard, Attempt, AttemptOutcome, Authorization, Duration, Failure, GrantTerm,
    LifecycleStatus, LifetimeSeconds, ProofOutcome, ProofPurpose, ProofReport, Ruling,
};
use fabric_desktop_contracts::scalar::{Explanation, Fixed, Id, PositiveCount};
use fabric_desktop_contracts::{AUTHORIZATION_LIFETIME_SECONDS, RequestState, canonical};
use fabric_storage::{
    Actor, AttemptRow, AuditEntry, AuthorizationRecord, AuthorizationState, EffectRow,
    MAX_EVIDENCE_BYTES, Mutation, ProofRecord, ProverKind, ReadTx, Reproofs, RequestRecord,
    ResolutionCause, StoreFault, UndecidedCause, VoidReason, WriteTx,
};

use crate::broker::{
    Attachments, Job, MAX_BEFORE_VIEW_BYTES, MAX_REPROOFS, ORDER_WATCHDOG_MARGIN_MS,
    PROVIDER_CALL_MS, RetryPolicy,
};
use crate::ports::{
    AttemptDone, AttemptReport, DispatchOrder, OrderProof, ProofDone, ProverCause, ReturnedEvent,
};
use crate::service::core::{Core, InFlight, OrderKind};
use crate::service::grants::{grant_is_valid, origin_terms};
use crate::service::held::HeldAnswer;
use crate::service::observe::{evidence_digest, fabric_created, named_event, put_new_evidence};
use crate::service::provider::{can_carry_out, has_provider_account, resolve_target};
use crate::service::reads::dispatch_read;
use crate::service::reconcile::outcome_unknown;
use crate::service::reducer::{Event, next, states_a_cause};
use crate::service::relied::set_relied;
use crate::service::requests::{calendars_of, holds_result, move_request_with, record_of};
use crate::service::results;
use crate::service::sessions::agent_not_approved;
use crate::service::system::{Attached, begin_fresh_permit, begin_observe};
use crate::service::{Activity, Cx, durations, epochs, facts, invariant, plain, timestamp};

/// The `undecided_reason` of a result naming a grant outside its job's facts (D17).
const OUTSIDE_THE_FACTS: &str = "authorizing grant outside the facts";
/// The audit kind of an `Applied` answer that does not fit its order (B.14, V9).
pub(crate) const PROVIDER_MISMATCH: &str = "provider_mismatch";
/// The audit kind of a fitting `Applied` answer that is not confirmed (B.14, V23).
pub(crate) const PROVIDER_DIFFERS: &str = "provider_differs";
/// The label of a returned event whose body or revision could not be read (W05 6.12).
const EVENT_LABEL: &str = "event";

/// The state a proof of `purpose` runs in.
#[must_use]
pub(crate) fn proving_state(purpose: ProofPurpose) -> RequestState {
    match purpose {
        ProofPurpose::Classification => RequestState::ProvingClassification,
        ProofPurpose::FreshPermit => RequestState::ProvingFreshPermit,
    }
}

/// The status `event` moves a request in `from` to; `status` is used for the states that carry
/// more than their name.
fn status_after(
    from: RequestState,
    event: Event,
    status: Option<LifecycleStatus>,
) -> Result<LifecycleStatus, StoreFault> {
    let to = next(from, event).ok_or(invariant("the reducer refuses the move"))?;
    match status {
        Some(status) if status.state() == to => Ok(status),
        Some(_) => Err(invariant("a status names the reducer's state")),
        None => plain(to),
    }
}

/// Moves the request by `event` (5.7): the reducer names the state. The move to `undecided` is
/// refused here: it states its cause, so only [`undecide`] makes it.
pub(in crate::service) fn advance(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    event: Event,
    status: Option<LifecycleStatus>,
    due_at_ms: Option<i64>,
) -> Result<(), StoreFault> {
    if states_a_cause(event) {
        return Err(invariant("undecided names its cause"));
    }
    let from = record_of(tx, request_id)?.row.request.status.state();
    let to = status_after(from, event, status)?;
    move_request_with(tx, cx, request_id, to, due_at_ms, None).map(|_| ())
}

/// Cancels a request of an agent that is not approved: the reducer event `AgentRemoved` moves
/// it to `cancelled`, and its work in memory ends once the commit is made (C.3.3 step 3, X22,
/// R5-184). The request must rest in one of the event's states.
pub(crate) fn cancel_for_removal(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
) -> Result<(), StoreFault> {
    advance(tx, cx, request_id, Event::AgentRemoved, None, None)?;
    cx.after.end(request_id.clone());
    Ok(())
}

/// X22, in the commit that has just moved the request `dispatching -> retry_wait`: a request
/// whose agent is not approved never retries, so it moves on to `cancelled` in the same commit
/// ([`cancel_for_removal`]). Nothing changes for any other agent.
pub(in crate::service) fn no_retry_when_removed(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
) -> Result<(), StoreFault> {
    let agent_id = record_of(tx, request_id)?.row.request.agent_id;
    if agent_not_approved(&tx.read(), &agent_id)? {
        cancel_for_removal(tx, cx, request_id)?;
    }
    Ok(())
}

/// Moves the request to `undecided` with `cause`, stored on the move in the same commit: the
/// only way into `undecided`. The commit is correlated to the request (`Core::meta`), where the
/// owner's details read the cause back.
pub(in crate::service) fn undecide(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    cause: UndecidedCause,
) -> Result<(), StoreFault> {
    let from = record_of(tx, request_id)?.row.request.status.state();
    let to = status_after(from, Event::Undecide, None)?;
    move_request_with(tx, cx, request_id, to, None, Some(cause)).map(|_| ())
}

/// The cause the broker stores for what a prover stated. Exhaustive: a new prover cause must be
/// given its stored cause here.
#[must_use]
pub(crate) const fn stored_cause(cause: ProverCause) -> UndecidedCause {
    match cause {
        ProverCause::Starting => UndecidedCause::ProverStarting,
        ProverCause::NotRunning => UndecidedCause::ProverNotRunning,
        ProverCause::DeadlinePassed => UndecidedCause::DeadlinePassed,
        ProverCause::CheckLimitReached => UndecidedCause::CheckLimitReached,
        ProverCause::CheckNotDecided => UndecidedCause::CheckNotDecided,
        ProverCause::ReportUnusable => UndecidedCause::ReportUnusable,
        ProverCause::JobRefused => UndecidedCause::JobRefused,
    }
}

/// True when every id the result names is among the grants its job's facts offered (5.7,
/// D17). It runs before the fence or the verdict is looked at, for every purpose and verdict.
#[must_use]
pub(crate) fn grant_check(authorizing: &[Id], offered: &[Id]) -> bool {
    authorizing.iter().all(|id| offered.contains(id))
}

/// The re-proof counts after one more re-proof of `purpose`, or `None` when its counter is at
/// `MAX_REPROOFS` (D16). Counted over the request's life, never reset.
#[must_use]
pub(crate) fn reproof(reproofs: Reproofs, purpose: ProofPurpose) -> Option<Reproofs> {
    let mut next = reproofs;
    let count = match purpose {
        ProofPurpose::Classification => &mut next.classification,
        ProofPurpose::FreshPermit => &mut next.fresh_permit,
    };
    if *count >= MAX_REPROOFS {
        return None;
    }
    *count += 1;
    Some(next)
}

/// True when an order whose `deadline_ms` is `order_deadline_ms` is past its watchdog at
/// `now_ms` (B.13, D.5): from `order_deadline_ms + ORDER_WATCHDOG_MARGIN_MS` on, the due time
/// its sending commit gave the request.
#[must_use]
pub(crate) fn order_overdue(order_deadline_ms: u64, now_ms: u64) -> bool {
    now_ms >= order_deadline_ms.saturating_add(ORDER_WATCHDOG_MARGIN_MS)
}

/// The due time of a request whose order has `order_deadline_ms`: the order's watchdog.
pub(crate) fn order_watchdog_ms(order_deadline_ms: u64) -> Result<i64, StoreFault> {
    i64::try_from(order_deadline_ms.saturating_add(ORDER_WATCHDOG_MARGIN_MS))
        .map_err(|_| invariant("a watchdog time fits"))
}

/// A dispatch with no answer (B.13, D.5): its open attempt finishes `outcome_unknown` and the
/// change's outcome is unknown, as [`outcome_unknown`] moves it.
fn no_answer(tx: &mut WriteTx<'_>, cx: &mut Cx<'_>, request_id: &Id) -> Result<(), StoreFault> {
    let effect = tx
        .read()
        .effect_of(request_id)?
        .ok_or(invariant("a dispatching request has its effect"))?;
    let open = tx
        .read()
        .attempts(&effect.effect_id)?
        .last()
        .is_some_and(|a| a.attempt.outcome.is_none());
    if open {
        tx.apply(Mutation::AttemptFinished {
            effect_id: effect.effect_id.clone(),
            number: effect.attempts_started,
            finished_at_ms: cx.now_ms,
            outcome: AttemptOutcome::OutcomeUnknown,
        })?;
    }
    outcome_unknown(tx, cx, request_id, &effect)
}

/// When a transient failure may be retried (5.7, D16): the due time of the retry, or
/// `None` when the retries or the budget are spent. `attempts_started` counts the attempts
/// handed off so far; the retries already made are one fewer.
#[must_use]
pub(crate) fn retry_due(
    policy: &RetryPolicy,
    attempts_started: u32,
    first_attempt_at_ms: i64,
    retry_after_ms: Option<u64>,
    now_ms: i64,
) -> Option<i64> {
    let retries = attempts_started.saturating_sub(1);
    if retries >= policy.max_retries {
        return None;
    }
    let base = policy
        .backoff_ms
        .get(retries as usize)
        .or(policy.backoff_ms.last())
        .copied()
        .unwrap_or(0);
    let backoff = i64::try_from(base.max(retry_after_ms.unwrap_or(0))).ok()?;
    let due = now_ms.checked_add(backoff)?;
    let budget = i64::try_from(policy.budget_ms).ok()?;
    (due <= first_attempt_at_ms.saturating_add(budget)).then_some(due)
}

/// What an accepted result does (5.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Accepted {
    /// Classification Permit from Isabelle: `allowed`, resting on the authorizing grants.
    Allow,
    /// Fresh Permit that can authorize: an authorization, then `queued`.
    Authorize,
    /// Fresh Permit of a list or a result request that can release: its result goes to the
    /// call that waits for it, and the request is `completed` (B.4.1); with no call waiting it
    /// is `cancelled` (BD3).
    Release,
    /// NeedApproval with a ruling: a card.
    Ask(Ruling),
    /// Block with a ruling.
    Block(Ruling),
    /// Anything else: `undecided`, with its cause.
    Undecided(UndecidedCause),
}

/// The kind of a request, as the acceptance of a fresh Permit tells them apart (B.6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestKind {
    /// A tool that changes a calendar: authorized, then dispatched.
    Change,
    /// An availability or an event read.
    Read,
    /// A calendar list: released to the call that waits for it.
    List,
    /// A result request that names a read: the read's held result, released to the call that
    /// waits for it.
    ReleaseOfRead,
    /// A result request that names a change: the change's outcome, released to the call that
    /// waits for it with no grant (lift c of D17).
    ReleaseOfChange,
}

impl RequestKind {
    /// The kind of a request of `tool`; `None` for a result request (`fabric_request_result`),
    /// whose kind is its target's ([`RequestKind::of_release`]), and for a status call, which
    /// makes no request.
    #[must_use]
    pub(crate) fn of(tool: ToolName) -> Option<RequestKind> {
        match tool {
            ToolName::CalendarList => Some(RequestKind::List),
            ToolName::CalendarAvailability | ToolName::CalendarRead => Some(RequestKind::Read),
            ToolName::RequestResult | ToolName::RequestStatus => None,
            ToolName::ProposeCreate
            | ToolName::ProposeUpdate
            | ToolName::ProposeInvitation
            | ToolName::ProposeResponse
            | ToolName::ProposeDelete => Some(RequestKind::Change),
        }
    }

    /// The kind of a result request whose target is a request of `target`'s tool (B.6.1):
    /// the release of a read or of a change. `None` for any other target (a list, a result
    /// request), which validation refuses before any proof.
    #[must_use]
    pub(crate) fn of_release(target: ToolName) -> Option<RequestKind> {
        match RequestKind::of(target)? {
            RequestKind::Read => Some(RequestKind::ReleaseOfRead),
            RequestKind::Change => Some(RequestKind::ReleaseOfChange),
            RequestKind::List | RequestKind::ReleaseOfRead | RequestKind::ReleaseOfChange => None,
        }
    }

    /// True for a kind whose accepted fresh Permit releases a result rather than authorizing an
    /// order: a list and both releases.
    #[must_use]
    pub(crate) const fn releases(self) -> bool {
        matches!(
            self,
            RequestKind::List | RequestKind::ReleaseOfRead | RequestKind::ReleaseOfChange
        )
    }
}

/// What the broker knows about an accepted result besides the result itself.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Context {
    pub(crate) kind: ProverKind,
    /// This run can carry out an order on the request's account (`provider::can_carry_out`).
    pub(crate) can_carry_out: bool,
    pub(crate) agent_paused: bool,
    /// The kind of the request.
    pub(crate) kind_of_request: RequestKind,
    /// The request has a scope a card can show.
    pub(crate) scoped: bool,
}

/// What an accepted result of `purpose` leads to (5.7, D13, D17, L7(d)). `stated` is the cause
/// the prover stated for an undecided verdict.
///
/// Every `undecided` names its cause. For a kind that is not Isabelle it is `no_prover`, whatever
/// the result states (D13). For a fresh Permit the checks run in a fixed order (R4-11, B.6.1):
/// the grants first (no authorizing grant: `no_grant` for a change or a read,
/// `release_not_authorizable` for a list or the release of a read; an authorizing grant for the
/// release of a change's outcome, which rests on none: `release_not_authorizable`), then a
/// paused agent, then, for a change or a read, no provider that can carry out an order on the
/// request's account, then a prover that is not Isabelle: the report's own defect first, then
/// the request, the agent and the run. A list and a release need no provider: their result is
/// the broker's own records. A change or a read is then authorized, and a list or a release
/// released.
#[must_use]
pub(crate) fn accepted(
    purpose: ProofPurpose,
    outcome: ProofOutcome,
    ruling: Option<Ruling>,
    authorizing: &[Id],
    stated: Option<UndecidedCause>,
    context: Context,
) -> Accepted {
    let isabelle = context.kind == ProverKind::Isabelle;
    let undecided = |cause| {
        Accepted::Undecided(if isabelle {
            cause
        } else {
            UndecidedCause::NoProver
        })
    };
    match outcome {
        ProofOutcome::Permit => match purpose {
            ProofPurpose::Classification if isabelle => Accepted::Allow,
            ProofPurpose::Classification => undecided(UndecidedCause::NoProver),
            ProofPurpose::FreshPermit => {
                let kind = context.kind_of_request;
                let grants_fit = if kind == RequestKind::ReleaseOfChange {
                    authorizing.is_empty()
                } else {
                    !authorizing.is_empty()
                };
                if !grants_fit {
                    undecided(match kind {
                        RequestKind::Change | RequestKind::Read => UndecidedCause::NoGrant,
                        RequestKind::List
                        | RequestKind::ReleaseOfRead
                        | RequestKind::ReleaseOfChange => UndecidedCause::ReleaseNotAuthorizable,
                    })
                } else if context.agent_paused {
                    undecided(UndecidedCause::AgentPaused)
                } else if !kind.releases() && !context.can_carry_out {
                    undecided(UndecidedCause::NoProvider)
                } else if !isabelle {
                    undecided(UndecidedCause::NoProver)
                } else if kind.releases() {
                    Accepted::Release
                } else {
                    Accepted::Authorize
                }
            }
        },
        ProofOutcome::NeedApproval => match ruling {
            Some(ruling) if context.scoped => Accepted::Ask(ruling),
            Some(_) => undecided(UndecidedCause::NoScope),
            None => undecided(UndecidedCause::NoRuling),
        },
        ProofOutcome::Block => match ruling {
            Some(ruling) => Accepted::Block(ruling),
            None => undecided(UndecidedCause::NoRuling),
        },
        ProofOutcome::Undecided => undecided(stated.unwrap_or(UndecidedCause::CheckNotDecided)),
    }
}

/// How a proof result is handled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Judgement {
    /// An authorizing grant outside the job's facts: recorded, `undecided`, relied list kept.
    OutsideFacts,
    /// No report: no check ran; `undecided` with the cause the prover stated, nothing recorded.
    NoReport,
    /// A report bound to another job (its request, purpose or action digest differs from the
    /// job's): it proves nothing about this request; `undecided`, nothing recorded, relied list
    /// kept. Never filed under the report's request, so it cannot fault the store (5.7, c18).
    Unbound,
    /// The fence changed, or a fresh Permit rests on a grant no longer valid: recorded, proved
    /// again while the purpose's counter allows.
    Discard,
    /// Accepted.
    Accept(Accepted),
}

/// True when `report` is the proof of `job`: the same request, purpose and action digest
/// (PLAN 8 step 5, proof binding).
fn bound_to(report: &ProofReport, job: &InFlight) -> bool {
    report.request_id == job.request_id
        && report.purpose == job.purpose
        && report.action_digest == job.action_digest
}

/// True when this run's provider can carry out an order on the account `action` names
/// (`provider::can_carry_out`). False for an action that names no account and for an account the
/// store does not hold.
pub(crate) fn carries_out(
    r: &ReadTx<'_>,
    attachments: &Attachments,
    action: &fabric_desktop_contracts::agent::Action,
) -> Result<bool, StoreFault> {
    let Some((account_id, _)) = calendars_of(action) else {
        return Ok(false);
    };
    let Some(account) = r.account(&account_id)? else {
        return Ok(false);
    };
    let provider_account = has_provider_account(r, &account_id)?;
    Ok(can_carry_out(attachments, &account, provider_account))
}

/// A judged proof result and what the commit that handles it needs of the same read.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Judged {
    /// The judgement.
    judgement: Judgement,
    /// Whether this run can carry out an order on the request's account (`carries_out`): the
    /// value `accepted` used, and false for a judgement that is not `Accept`, which opens no card.
    can_carry_out: bool,
    /// True for a result request released by this judgement whose target holds no result for
    /// the agent now (`result_source`, B.4.1): nothing can be released.
    source_absent: bool,
    /// True for a release whose agent is not approved (R5-184): nothing can be released.
    agent_removed: bool,
}

/// Judges a result in one read (5.7): the report's binding to its job first, then the grant
/// check, the report, the fence, the validity of a fresh Permit's grants, and the verdict.
/// `None` when the request is no longer in the job's proving state, so the result is ignored.
/// A result request takes its kind from its target's tool (B.6.1); one whose target is neither
/// a read nor a change ends `undecided` (`release_not_authorizable`), which no validated request
/// reaches. For a result request the judgement releases, the source of its result is read in
/// the same read.
fn judge(
    r: &ReadTx<'_>,
    activity: &Activity,
    now_ms: i64,
    job: &InFlight,
    done: &ProofDone,
    kind: ProverKind,
    attachments: &Attachments,
) -> Result<Option<Judged>, StoreFault> {
    let judged = |judgement| Judged {
        judgement,
        can_carry_out: false,
        source_absent: false,
        agent_removed: false,
    };
    let Some(record) = r.request(&job.request_id)? else {
        return Ok(None);
    };
    if record.row.request.status.state() != proving_state(job.purpose) {
        return Ok(None);
    }
    if done
        .report
        .as_ref()
        .is_some_and(|report| !bound_to(report, job))
    {
        return Ok(Some(judged(Judgement::Unbound)));
    }
    if !grant_check(&done.authorizing_grants, &job.grant_ids) {
        return Ok(Some(judged(Judgement::OutsideFacts)));
    }
    let Some(report) = &done.report else {
        return Ok(Some(judged(Judgement::NoReport)));
    };
    let now = epochs::fence_now(
        r.counters()?,
        epochs::observed_revision(r, &job.request_id)?,
    );
    if !epochs::fence_holds(&job.fence, &now) {
        return Ok(Some(judged(Judgement::Discard)));
    }
    if job.purpose == ProofPurpose::FreshPermit && report.outcome == ProofOutcome::Permit {
        for grant_id in &done.authorizing_grants {
            if !grant_valid_now(r, activity, now_ms, grant_id)? {
                return Ok(Some(judged(Judgement::Discard)));
            }
        }
    }
    let agent_id = &record.row.request.agent_id;
    let agent = r.agent(agent_id)?.ok_or(invariant("the agent exists"))?;
    let can_carry_out = carries_out(r, attachments, &record.row.action)?;
    let target = match &record.row.action {
        fabric_desktop_contracts::agent::Action::RequestResult(arguments) => {
            Some(&arguments.request_id)
        }
        _ => None,
    };
    let kind_of_request = match target {
        Some(target) => match r.request(target)? {
            Some(named) => RequestKind::of_release(named.row.request.tool),
            None => None,
        },
        None => RequestKind::of(record.row.action.tool()),
    };
    let Some(kind_of_request) = kind_of_request else {
        // Validation refuses a result request whose target is not a read or a change, and a
        // status call makes no request. Such a request ends undecided, and is no fault.
        let refused = Accepted::Undecided(UndecidedCause::ReleaseNotAuthorizable);
        return Ok(Some(judged(Judgement::Accept(refused))));
    };
    let context = Context {
        kind,
        can_carry_out,
        agent_paused: agent.paused,
        kind_of_request,
        scoped: record.row.scope.is_some(),
    };
    let judgement = Judgement::Accept(accepted(
        job.purpose,
        report.outcome,
        done.ruling.clone(),
        &done.authorizing_grants,
        done.cause.map(stored_cause),
        context,
    ));
    let source_absent = match target {
        Some(target) if judgement == Judgement::Accept(Accepted::Release) => {
            results::result_source(r, agent_id, target, now_ms)?.is_none()
        }
        _ => false,
    };
    let agent_removed =
        judgement == Judgement::Accept(Accepted::Release) && agent_not_approved(r, agent_id)?;
    Ok(Some(Judged {
        judgement,
        can_carry_out,
        source_absent,
        agent_removed,
    }))
}

/// The validity predicate (5.5, B.7.1) of one grant now, from the store and this run's
/// activity.
pub(in crate::service) fn grant_valid_now(
    r: &ReadTx<'_>,
    activity: &Activity,
    now_ms: i64,
    grant_id: &Id,
) -> Result<bool, StoreFault> {
    let Some(grant) = r.grant(grant_id)? else {
        return Ok(false);
    };
    let (origin_open, _) = origin_terms(r, &grant)?;
    Ok(grant_is_valid(
        &grant,
        activity.sessions.get(&grant.agent_id),
        origin_open,
        now_ms,
    ))
}

/// Starts a proof of `purpose` for the request in this transaction: with a prover, the facts
/// are read here, the watchdog is scheduled (`deadline + 1`) with `reproofs`, and the job is
/// handed out after commit; with none the request goes `undecided` with no report, cause
/// `no_prover` (D14).
pub(crate) fn start_proof(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    purpose: ProofPurpose,
    prover: Option<ProverKind>,
    reproofs: Reproofs,
) -> Result<(), StoreFault> {
    if prover.is_none() {
        return undecide(tx, cx, request_id, UndecidedCause::NoProver);
    }
    let record = record_of(tx, request_id)?;
    if record.row.request.status.state() != proving_state(purpose) {
        return Err(invariant("a proof runs in its proving state"));
    }
    let record = RequestRecord { reproofs, ..record };
    let job = facts::proof_job(&tx.read(), cx.activity, cx.now_ms, &record, purpose)?;
    let deadline = i64::try_from(job.deadline_ms).map_err(|_| invariant("a deadline fits"))?;
    tx.apply(Mutation::RequestScheduled {
        request_id: request_id.clone(),
        due_at_ms: Some(deadline + 1),
        reproofs,
    })?;
    cx.after.job(Job::Prove(job));
    Ok(())
}

/// A proof of `purpose` was discarded, or a dispatch voided: prove again while the purpose's
/// counter allows; otherwise `undecided` with `reproofs_spent` (classification) or `stale`
/// (fresh permit) (D16). A fresh permit of a request whose action names an event observes the
/// event again first (D.6.1); a classification proves again from the stored observation.
fn prove_again(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    purpose: ProofPurpose,
    attached: &Attached,
) -> Result<(), StoreFault> {
    let reproofs = record_of(tx, request_id)?.reproofs;
    match reproof(reproofs, purpose) {
        Some(reproofs) => match purpose {
            ProofPurpose::Classification => {
                start_proof(tx, cx, request_id, purpose, attached.prover(), reproofs)
            }
            ProofPurpose::FreshPermit => begin_fresh_permit(tx, cx, request_id, attached, reproofs),
        },
        None => match purpose {
            ProofPurpose::Classification => {
                undecide(tx, cx, request_id, UndecidedCause::ReproofsSpent)
            }
            ProofPurpose::FreshPermit => advance(tx, cx, request_id, Event::Exhausted, None, None),
        },
    }
}

/// The sentence of VC1: the same for another agent's request and an unknown id, so a request's
/// existence never leaks (B.5.1).
pub(crate) const NO_SUCH_REQUEST: &str = "No request of this agent has that id.";
/// The sentence of VC2.
pub(crate) const LIST_KEEPS_NO_RESULT: &str =
    "A list keeps no result; call fabric_calendar_list again.";
/// The sentence of VC3.
pub(crate) const RESULT_OF_A_RESULT: &str = "A result request has no result of its own.";
/// The sentence of VC4.
pub(crate) const NO_RESULT_HELD: &str = "No result is held for that request.";

/// Why a result request of `agent_id` naming `target` names nothing to release at `now_ms`, or
/// `None` (B.5.1, in order): VC1 the target is a request of this agent; VC2 it is not a list;
/// VC3 it is not a result request; VC4 it holds a result for the agent now (`result_source`).
/// VC4 is a fast refusal only: the proof's facts and the release commit read the source again.
fn release_refusal(
    r: &ReadTx<'_>,
    agent_id: &Id,
    target: &Id,
    now_ms: i64,
) -> Result<Option<&'static str>, StoreFault> {
    let tool = match r.request(target)? {
        Some(named) if &named.row.request.agent_id == agent_id => named.row.request.tool,
        _ => return Ok(Some(NO_SUCH_REQUEST)),
    };
    if tool == ToolName::CalendarList {
        return Ok(Some(LIST_KEEPS_NO_RESULT));
    }
    if tool == ToolName::RequestResult {
        return Ok(Some(RESULT_OF_A_RESULT));
    }
    if results::result_source(r, agent_id, target, now_ms)?.is_none() {
        return Ok(Some(NO_RESULT_HELD));
    }
    Ok(None)
}

/// Why the arguments of a request of `agent_id` name nothing the broker can act on at `now_ms`,
/// or `None` when the world checks pass (5.7): a result request names a result held for the
/// agent (B.5.1); the account is connected, every calendar exists and is selected, a window
/// starts before it ends. Zones are CD-W09's.
fn invalid_arguments(
    r: &ReadTx<'_>,
    agent_id: &Id,
    now_ms: i64,
    action: &fabric_desktop_contracts::agent::Action,
) -> Result<Option<&'static str>, StoreFault> {
    use fabric_desktop_contracts::agent::Action;
    if let Action::RequestResult(arguments) = action {
        return release_refusal(r, agent_id, &arguments.request_id, now_ms);
    }
    if let Some((account_id, calendar_ids)) = calendars_of(action) {
        let Some(account) = r.account(&account_id)? else {
            return Ok(Some("The account is not known."));
        };
        if account.state != fabric_desktop_contracts::owner::AccountState::Connected {
            return Ok(Some("The account is not connected."));
        }
        for calendar_id in &calendar_ids {
            match account
                .calendars
                .iter()
                .find(|c| &c.calendar_id == calendar_id)
            {
                None => return Ok(Some("A calendar is not known in the account.")),
                Some(calendar) if !calendar.selected => {
                    return Ok(Some("A calendar is not selected for agents."));
                }
                Some(_) => {}
            }
        }
    }
    let window = match action {
        Action::CalendarAvailability(a) => Some(&a.window),
        Action::CalendarRead(a) => Some(&a.window),
        _ => None,
    };
    if let Some(window) = window {
        match (window.start.unix_millis(), window.end.unix_millis()) {
            (Some(start), Some(end)) if start < end => {}
            _ => return Ok(Some("The window must start before it ends.")),
        }
    }
    Ok(None)
}

/// A received (or, after a restart, validating) request: validated, then classified (5.7). A
/// request whose action names an event goes on to its observation first (D.6.1): it stays in
/// `validating` while a system proof and the observe run.
fn classify(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    attached: &Attached,
) -> Result<(), StoreFault> {
    let prover = attached.prover();
    let record = record_of(tx, request_id)?;
    if record.row.request.status.state() == RequestState::Received {
        advance(tx, cx, request_id, Event::Advance, None, None)?;
    }
    match invalid_arguments(
        &tx.read(),
        &record.row.request.agent_id,
        cx.now_ms,
        &record.row.action,
    )? {
        Some(reason) => {
            let failure = LifecycleStatus::TerminalFailure {
                failure: Failure {
                    code: FailureCode::InvalidArguments,
                    explanation: Explanation::new(reason)
                        .map_err(|_| invariant("a reason is an explanation"))?,
                },
            };
            advance(
                tx,
                cx,
                request_id,
                Event::Checked { valid: false },
                Some(failure),
                None,
            )
        }
        None if named_event(&record.row.action).is_some() => {
            begin_observe(tx, cx, request_id, attached)
        }
        None => {
            advance(
                tx,
                cx,
                request_id,
                Event::Checked { valid: true },
                None,
                None,
            )?;
            start_proof(
                tx,
                cx,
                request_id,
                ProofPurpose::Classification,
                prover,
                record.reproofs,
            )
        }
    }
}

/// What the dispatch check found (5.6, PLAN 8 step 7).
pub(in crate::service) enum Handoff {
    /// Every check holds: consume and hand off.
    Ready(AuthorizationRecord),
    /// A check failed: void with the reason.
    Void(AuthorizationRecord, VoidReason),
    /// No issued authorization: prove again.
    Missing,
}

/// The dispatch check of a queued request: authorization issued, of this run, unexpired, the
/// fence unchanged, every grant it rests on valid, the agent not paused.
pub(in crate::service) fn handoff(
    r: &ReadTx<'_>,
    activity: &Activity,
    now_ms: i64,
    run_id: i64,
    request: &RequestRecord,
) -> Result<Handoff, StoreFault> {
    let Some(authorization) = r.latest_authorization_of(&request.row.request.request_id)? else {
        return Ok(Handoff::Missing);
    };
    if authorization.state != AuthorizationState::Issued {
        return Ok(Handoff::Missing);
    }
    let void = |reason| -> Result<Handoff, StoreFault> {
        Ok(Handoff::Void(authorization.clone(), reason))
    };
    if authorization.run_id != run_id {
        return void(VoidReason::BrokerRestart);
    }
    let expires = authorization.authorization.expires_at.unix_millis();
    if expires.is_none_or(|expires| now_ms >= expires) {
        return void(VoidReason::Expired);
    }
    let now = epochs::fence_now(
        r.counters()?,
        epochs::observed_revision(r, &request.row.request.request_id)?,
    );
    if !epochs::fence_holds(&authorization.fence, &now) {
        return void(VoidReason::FenceChanged);
    }
    for grant_id in &authorization.grant_ids {
        if !grant_valid_now(r, activity, now_ms, grant_id)? {
            return void(VoidReason::GrantInvalid);
        }
    }
    let paused = r
        .agent(&request.row.request.agent_id)?
        .is_none_or(|a| a.paused);
    if paused {
        return void(VoidReason::AgentPaused);
    }
    Ok(Handoff::Ready(authorization))
}

impl Core {
    /// One step of a due request (5.7), in one commit.
    pub(in crate::service) fn step(&mut self, record: RequestRecord) -> Result<(), StoreFault> {
        let request_id = record.row.request.request_id.clone();
        let state = record.row.request.status.state();
        let prover = self.prover_kind();
        let now = self.now;
        if matches!(
            state,
            RequestState::Validating
                | RequestState::ProvingClassification
                | RequestState::ProvingFreshPermit
                | RequestState::OutcomeUnknown
                | RequestState::Reconciling
        ) && self.step_waiting(&record)?
        {
            return Ok(());
        }
        match state {
            RequestState::Received | RequestState::Validating => {
                if state == RequestState::Received {
                    // The request newly enters `validating`: its observe need starts afresh.
                    self.observe_tries.remove(&request_id);
                }
                // A request whose observe of this run failed passed its argument checks before
                // that observe: it goes on through the gate alone (D.6.3, R5-13).
                let retry = self.observe_tries.contains_key(&request_id);
                let attached = self.attached();
                let meta = self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                self.commit(meta, |tx, cx| {
                    if retry {
                        begin_observe(tx, cx, &request_id, &attached)
                    } else {
                        classify(tx, cx, &request_id, &attached)
                    }
                })?;
                if retry {
                    self.end_observe_unless_proving_system(&request_id);
                }
                Ok(())
            }
            RequestState::ProvingClassification | RequestState::ProvingFreshPermit => {
                let purpose = match state {
                    RequestState::ProvingClassification => ProofPurpose::Classification,
                    _ => ProofPurpose::FreshPermit,
                };
                let running = self
                    .in_flight
                    .iter()
                    .find(|(_, job)| job.request_id == request_id)
                    .map(|(job_id, job)| (*job_id, job.deadline_ms));
                match running {
                    Some((job_id, deadline)) if now > deadline => {
                        // The watchdog (D16): a late result is then ignored by its job id.
                        self.in_flight.remove(&job_id);
                        let meta =
                            self.meta("request.proof", Actor::broker(), Some(&request_id), None);
                        self.commit(meta, |tx, cx| {
                            undecide(tx, cx, &request_id, UndecidedCause::DeadlinePassed)
                        })
                    }
                    Some((_, deadline)) => {
                        let meta =
                            self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                        self.commit(meta, |tx, _| {
                            tx.apply(Mutation::RequestScheduled {
                                request_id: request_id.clone(),
                                due_at_ms: Some(deadline + 1),
                                reproofs: record.reproofs,
                            })
                        })
                    }
                    None if purpose == ProofPurpose::FreshPermit => {
                        // After a restart, or at the retry of a failed observe: the fresh permit
                        // starts again, through the observation of its event (D.6.1, D.6.3).
                        let attached = self.attached();
                        let meta =
                            self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                        self.commit(meta, |tx, cx| {
                            begin_fresh_permit(tx, cx, &request_id, &attached, record.reproofs)
                        })?;
                        self.end_observe_unless_proving_system(&request_id);
                        Ok(())
                    }
                    None => {
                        let meta =
                            self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                        self.commit(meta, |tx, cx| {
                            start_proof(tx, cx, &request_id, purpose, prover, record.reproofs)
                        })
                    }
                }
            }
            RequestState::Approved if record.row.action.tool() == ToolName::CalendarList => {
                // A list approved through a card: its call was answered when the card opened,
                // so no call waits for it and no fresh proof runs (BD5). A one-request grant it
                // made ends `consumed`; a session or until-revoked grant stays.
                let meta = self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                self.commit(meta, |tx, cx| {
                    advance(tx, cx, &request_id, Event::CallGone, None, None)?;
                    cx.after.end(request_id.clone());
                    Ok(())
                })
            }
            RequestState::Allowed | RequestState::Approved | RequestState::RetryWait => {
                // The request newly enters `proving_fresh_permit`: its observe need starts
                // afresh.
                self.observe_tries.remove(&request_id);
                let attached = self.attached();
                let meta = self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                self.commit(meta, |tx, cx| {
                    advance(tx, cx, &request_id, Event::Prove, None, None)?;
                    begin_fresh_permit(tx, cx, &request_id, &attached, record.reproofs)
                })
            }
            RequestState::PendingApproval => {
                let meta = self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                let expires = record.card_expires_at_ms;
                self.commit(meta, |tx, cx| match expires {
                    Some(expires) if now < expires => tx.apply(Mutation::RequestScheduled {
                        request_id: request_id.clone(),
                        due_at_ms: Some(expires),
                        reproofs: record.reproofs,
                    }),
                    _ => advance(tx, cx, &request_id, Event::CardExpired, None, None),
                })
            }
            RequestState::Queued => self.dispatch(&record),
            // A read changes nothing at the provider: it never reaches `no_answer`.
            RequestState::Dispatching if holds_result(record.row.request.tool) => {
                self.step_read(&record)
            }
            RequestState::Dispatching => {
                let order = self
                    .orders
                    .iter()
                    .find(|(_, o)| o.kind == OrderKind::Dispatch && o.request_id == request_id)
                    .map(|(order_id, o)| (*order_id, o.deadline_ms));
                match order {
                    Some((_, deadline))
                        if !order_overdue(deadline, u64::try_from(now).unwrap_or(0)) =>
                    {
                        let due = order_watchdog_ms(deadline)?;
                        let meta =
                            self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                        self.commit(meta, |tx, _| {
                            tx.apply(Mutation::RequestScheduled {
                                request_id: request_id.clone(),
                                due_at_ms: Some(due),
                                reproofs: record.reproofs,
                            })
                        })
                    }
                    order => {
                        // The watchdog: a late answer is then ignored by its order id. A due
                        // request with no order in flight is ended the same way.
                        if let Some((order_id, _)) = order {
                            self.orders.remove(&order_id);
                        }
                        let meta =
                            self.meta("request.attempt", Actor::broker(), Some(&request_id), None);
                        self.commit(meta, |tx, cx| no_answer(tx, cx, &request_id))
                    }
                }
            }
            RequestState::OutcomeUnknown | RequestState::Reconciling => {
                // Nothing of this run is in flight for it: a new read (D.7.2).
                self.begin_read(&request_id)
            }
            _ => {
                // Nothing is due in any other state.
                let meta = self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                self.commit(meta, |tx, _| {
                    tx.apply(Mutation::RequestScheduled {
                        request_id: request_id.clone(),
                        due_at_ms: None,
                        reproofs: record.reproofs,
                    })
                })
            }
        }
    }

    /// The handoff (PLAN 8 step 7) in one commit (`request.dispatch`): the authorization is
    /// consumed, the dispatch intent written, the order's target resolved (D.3) and the request
    /// made due at the order's watchdog; only after commit does `Job::Dispatch` leave, numbered
    /// and kept in flight then. A read writes its read intent in place of the dispatch intent
    /// and hands out `Job::Read` (B.3.3, `reads::dispatch_read`). A failed check voids the
    /// authorization and starts the fresh permit again, through the observation of the event
    /// the action names (5.7, D.6.1).
    fn dispatch(&mut self, record: &RequestRecord) -> Result<(), StoreFault> {
        let request_id = record.row.request.request_id.clone();
        let now = self.now;
        let run_id = self.run_id;
        let attached = self.attached();
        let attachments = attached.attachments.clone();
        let check = self
            .store
            .read(|r| handoff(r, &self.activity, now, run_id, record))?;
        if !matches!(check, Handoff::Ready(_)) {
            // The request newly enters `proving_fresh_permit`: its observe need starts afresh.
            self.observe_tries.remove(&request_id);
        }
        let meta = self.meta("request.dispatch", Actor::broker(), Some(&request_id), None);
        self.commit(meta, |tx, cx| match check {
            Handoff::Ready(authorization) => {
                let authorization_id = authorization.authorization.authorization_id.clone();
                tx.apply(Mutation::AuthorizationConsumed {
                    authorization_id: authorization_id.clone(),
                    at_ms: cx.now_ms,
                })?;
                if holds_result(record.row.request.tool) {
                    return dispatch_read(tx, cx, record, &authorization_id, &attachments);
                }
                let effect = tx
                    .read()
                    .effect_of(&request_id)?
                    .ok_or(invariant("a queued request has its effect"))?;
                let number = effect.attempts_started + 1;
                tx.apply(Mutation::DispatchIntent {
                    attempt: AttemptRow {
                        effect_id: effect.effect_id.clone(),
                        authorization_id: authorization_id.clone(),
                        attempt: Attempt {
                            number: PositiveCount::of(u64::from(number)),
                            proof_id: authorization.authorization.proof_id.clone(),
                            started_at: timestamp(cx.now_ms),
                            finished_at: None,
                            outcome: None,
                        },
                    },
                })?;
                let deadline_ms = u64::try_from(cx.now_ms).unwrap_or(0) + PROVIDER_CALL_MS;
                let due = order_watchdog_ms(deadline_ms)?;
                advance(tx, cx, &request_id, Event::Dispatch, None, Some(due))?;
                let consumed = tx
                    .read()
                    .authorization(&authorization_id)?
                    .ok_or(invariant("a consumed authorization stays"))?;
                let calendar = CalendarRef {
                    account_id: effect.account_id,
                    calendar_id: effect.calendar_id,
                };
                let target = resolve_target(&tx.read(), &calendar, &attachments)?;
                let order = Job::Dispatch(DispatchOrder {
                    order_id: 0,
                    request_id: request_id.clone(),
                    effect_id: effect.effect_id,
                    attempt: number,
                    proof: OrderProof::Agent(consumed.authorization),
                    action: record.row.action.clone(),
                    target,
                    provider_event_id: effect.provider_event_id,
                    deadline_ms,
                });
                cx.after.order(order, RequestState::Dispatching);
                Ok(())
            }
            Handoff::Void(authorization, reason) => {
                tx.apply(Mutation::AuthorizationVoided {
                    authorization_id: authorization.authorization.authorization_id,
                    at_ms: cx.now_ms,
                    reason,
                })?;
                advance(tx, cx, &request_id, Event::Prove, None, None)?;
                prove_again(tx, cx, &request_id, ProofPurpose::FreshPermit, &attached)
            }
            Handoff::Missing => {
                advance(tx, cx, &request_id, Event::Prove, None, None)?;
                prove_again(tx, cx, &request_id, ProofPurpose::FreshPermit, &attached)
            }
        })
    }

    /// A prover's result (5.7). A result for an unknown or expired job, or for a request no
    /// longer in the job's proving state, is ignored and not recorded; every other is recorded
    /// (when it has a report) in the commit that handles it. A fresh Permit of a list or a
    /// result request that can release is released only while its call still waits, in this
    /// step (BD3), and for a result request only while its target still holds the result
    /// (B.4.1): the commit is then `request.release`. With no call waiting it is `request.proof`
    /// and cancels the request; with a call waiting and no result held it is `request.proof` and
    /// ends the request `undecided` (`result_not_held`).
    pub(crate) fn proof_done(&mut self, done: ProofDone) -> Result<(), StoreFault> {
        let Some(job) = self.in_flight.get(&done.job_id).cloned() else {
            return Ok(());
        };
        if job.request_id != done.request_id || job.purpose != done.purpose {
            return Ok(());
        }
        let Some(kind) = self.prover_kind() else {
            return Ok(());
        };
        self.in_flight.remove(&done.job_id);
        let now = self.now;
        let attachments = &self.attachments;
        let card_ms = i64::try_from(self.settings.limits.approval_expiry_seconds.get())
            .map_err(|_| invariant("the card lifetime fits"))?
            * 1_000;
        let judged = self
            .store
            .read(|r| judge(r, &self.activity, now, &job, &done, kind, attachments))?;
        let Some(Judged {
            judgement,
            can_carry_out,
            source_absent,
            agent_removed,
        }) = judged
        else {
            return Ok(());
        };
        if judgement == Judgement::Discard {
            // A fresh permit proved again observes its event again, as a new need.
            self.observe_tries.remove(&job.request_id);
        }
        let attached = self.attached();
        let call = if judgement == Judgement::Accept(Accepted::Release) {
            self.held
                .waiting(&job.request_id, &self.connections, &self.activity, now)
        } else {
            None
        };
        let operation_type = match (&judgement, &call) {
            (Judgement::Accept(Accepted::Authorize), _) => "request.authorize",
            (Judgement::Accept(Accepted::Release), Some(_)) if !source_absent && !agent_removed => {
                "request.release"
            }
            _ => "request.proof",
        };
        let causation = done.report.as_ref().map(|r| r.proof_id.as_str().to_owned());
        let meta = self.meta(
            operation_type,
            Actor::broker(),
            Some(&job.request_id),
            causation,
        );
        // The two facts `accepted` checks before it authorizes: whether this run can carry out a
        // change on the request's account, which a card's proposed duration needs too (D40).
        // A list's card reads the prover's kind alone.
        let terms = Terms {
            kind,
            card: CardTerms {
                lifetime_ms: card_ms,
                can_change: kind == ProverKind::Isabelle && can_carry_out,
                isabelle: kind == ProverKind::Isabelle,
            },
            attached,
            call,
            source_absent,
        };
        self.commit(meta, |tx, cx| settle(tx, cx, &job, done, judgement, &terms))
    }

    /// A provider's result (5.7): one commit (`request.attempt`) that finishes the attempt and
    /// moves the request. The answer is matched by its order id among the dispatches in flight
    /// (D.5), and the matched order leaves them; an answer that matches none is ignored and not
    /// recorded. A matched answer is ignored too when its request is no longer in the state the
    /// order expects, or when its request, effect, account or attempt number is not the open
    /// attempt's. The account signal is not read. `view` is the provider's view of the event a
    /// V23 answer returned; the commit checks it and keeps it in the attempt's evidence when it
    /// names the answer's event and revision and fits the bounds (R5-56, R5-57).
    pub(crate) fn attempt_done(
        &mut self,
        done: AttemptDone,
        view: Option<EventView>,
    ) -> Result<(), StoreFault> {
        let order = match self.orders.entry(done.order_id) {
            btree_map::Entry::Occupied(entry) if entry.get().kind == OrderKind::Dispatch => {
                entry.remove()
            }
            _ => return Ok(()),
        };
        if order.request_id != done.request_id {
            return Ok(());
        }
        let policy = self.settings.retry;
        let open = self.store.read(|r| {
            let Some(record) = r.request(&order.request_id)? else {
                return Ok(None);
            };
            if record.row.request.status.state() != order.expects {
                return Ok(None);
            }
            let Some(effect) = r.effect_of(&order.request_id)? else {
                return Ok(None);
            };
            if effect.effect_id != done.effect_id
                || effect.attempts_started != done.attempt
                || effect.account_id != order.account_id
            {
                return Ok(None);
            }
            let unfinished = r
                .attempts(&effect.effect_id)?
                .last()
                .is_some_and(|a| a.attempt.outcome.is_none());
            Ok(unfinished.then_some(effect))
        })?;
        let Some(effect) = open else {
            return Ok(());
        };
        let meta = self.meta(
            "request.attempt",
            Actor::broker(),
            Some(&done.request_id),
            None,
        );
        self.commit(meta, |tx, cx| {
            finish_attempt(tx, cx, &effect, done, view, &policy)
        })
    }
}

/// What a card opened by a proof result needs of this run.
#[derive(Clone, Copy, Debug)]
struct CardTerms {
    /// The card's lifetime.
    lifetime_ms: i64,
    /// This run can carry out a change: an Isabelle prover and a provider that can carry out an
    /// order on the request's account (D40).
    can_change: bool,
    /// The prover's kind is Isabelle: a list's card reads only this fact of the run.
    isabelle: bool,
}

/// What the commit that handles a proof result needs of this run.
struct Terms {
    /// The prover's kind.
    kind: ProverKind,
    /// What a card the result opens needs.
    card: CardTerms,
    /// What this run attached, for a proof started again.
    attached: Attached,
    /// The held answer of the call that waits for a list or a result request to release, read
    /// in the step of the commit (BD3); `None` when no call waits or the result releases
    /// nothing.
    call: Option<HeldAnswer>,
    /// True when the result a released result request names is not held for its agent now,
    /// read in the judgement's read (B.4.1).
    source_absent: bool,
}

/// True when the request's agent is not approved, read in the commit that would release to it.
/// Checked first for every accepted release, of a list, of a read and of a change.
fn release_to_removed(tx: &WriteTx<'_>, request_id: &Id) -> Result<bool, StoreFault> {
    let agent_id = record_of(tx, request_id)?.row.request.agent_id;
    agent_not_approved(&tx.read(), &agent_id)
}

/// Applies a judgement in the commit that handles the result (5.7, D36).
fn settle(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    job: &InFlight,
    done: ProofDone,
    judgement: Judgement,
    terms: &Terms,
) -> Result<(), StoreFault> {
    let Terms { kind, card, .. } = *terms;
    let request_id = &job.request_id;
    let record_proof =
        |tx: &mut WriteTx<'_>, now_ms: i64, reason: Option<String>| match &done.report {
            Some(report) => tx.apply(Mutation::ProofRecorded {
                proof: ProofRecord {
                    report: report.clone(),
                    prover: kind,
                    ruling: done.ruling.clone(),
                    authorizing_grants: done.authorizing_grants.clone(),
                    undecided_reason: reason,
                    fence: job.fence.clone(),
                    check_theory_text: done.check_theory_text.clone(),
                },
                at_ms: now_ms,
            }),
            None => Ok(()),
        };
    match judgement {
        Judgement::OutsideFacts => {
            record_proof(tx, cx.now_ms, Some(OUTSIDE_THE_FACTS.to_owned()))?;
            undecide(tx, cx, request_id, UndecidedCause::ReportUnusable)
        }
        Judgement::NoReport => {
            // The prover states why no check ran; only an Isabelle prover's word counts (D13).
            let cause = if kind == ProverKind::Isabelle {
                done.cause.map_or(UndecidedCause::NotStated, stored_cause)
            } else {
                UndecidedCause::NoProver
            };
            undecide(tx, cx, request_id, cause)
        }
        Judgement::Unbound => undecide(tx, cx, request_id, UndecidedCause::ReportUnusable),
        Judgement::Discard => {
            record_proof(tx, cx.now_ms, done.undecided_reason.clone())?;
            prove_again(tx, cx, request_id, job.purpose, &terms.attached)
        }
        Judgement::Accept(accepted) => {
            record_proof(tx, cx.now_ms, done.undecided_reason.clone())?;
            if job.purpose == ProofPurpose::FreshPermit {
                set_relied(tx, request_id, done.authorizing_grants.clone())?;
            }
            match accepted {
                Accepted::Allow => {
                    set_relied(tx, request_id, done.authorizing_grants.clone())?;
                    let now = cx.now_ms;
                    advance(tx, cx, request_id, Event::Allow, None, Some(now))
                }
                Accepted::Authorize => authorize(tx, cx, job, &done),
                Accepted::Release if release_to_removed(tx, request_id)? => {
                    // The agent is not approved: nothing is released, so the store's guard on
                    // `ResultReleased` is never reached (R5-184).
                    cancel_for_removal(tx, cx, request_id)
                }
                Accepted::Release => match &terms.call {
                    Some(_) if terms.source_absent => {
                        // The result is no longer held: nothing is released (B.4.1).
                        undecide(tx, cx, request_id, UndecidedCause::ResultNotHeld)
                    }
                    Some(call) => results::release(tx, cx, job, &done, call),
                    None => {
                        // No call waits for the request any more: nothing is released (BD3).
                        advance(tx, cx, request_id, Event::CallGone, None, None)?;
                        cx.after.end(request_id.clone());
                        Ok(())
                    }
                },
                Accepted::Ask(ruling) => open_card(tx, cx, request_id, ruling, card),
                Accepted::Block(ruling) => advance(
                    tx,
                    cx,
                    request_id,
                    Event::Block,
                    Some(LifecycleStatus::Blocked { denial: ruling }),
                    None,
                ),
                Accepted::Undecided(cause) => undecide(tx, cx, request_id, cause),
            }
        }
    }
}

/// `proving_fresh_permit -> queued`: the authorization (60 s; `grant_id` the first authorizing
/// grant, the store keeping the list, L7(c)) and, the first time for a change, the effect with
/// a create's provider event id reserved before any call. A read never gets an effect (I19).
fn authorize(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    job: &InFlight,
    done: &ProofDone,
) -> Result<(), StoreFault> {
    let request_id = &job.request_id;
    let record = record_of(tx, request_id)?;
    let report = done
        .report
        .as_ref()
        .ok_or(invariant("an authorizing proof has its report"))?;
    let first = done
        .authorizing_grants
        .first()
        .ok_or(invariant("an authorization rests on a grant"))?;
    let action = &record.row.action;
    let attempt = tx
        .read()
        .latest_authorization_of(request_id)?
        .map_or(1, |latest| latest.attempt + 1);
    let lifetime_ms = i64::try_from(AUTHORIZATION_LIFETIME_SECONDS)
        .map_err(|_| invariant("the lifetime fits"))?
        * 1_000;
    let authorization = Authorization {
        profile: Fixed::new(),
        authorization_id: crate::ids::new_id("authorization"),
        request_id: request_id.clone(),
        agent_id: record.row.request.agent_id.clone(),
        action_digest: action.digest(),
        proof_id: report.proof_id.clone(),
        grant_id: first.clone(),
        issued_at: timestamp(cx.now_ms),
        expires_at: timestamp(cx.now_ms + lifetime_ms),
        lifetime_seconds: LifetimeSeconds,
        consumed_at: None,
    };
    tx.apply(Mutation::AuthorizationIssued {
        record: AuthorizationRecord {
            authorization,
            grant_ids: done.authorizing_grants.clone(),
            attempt,
            run_id: cx.run_id,
            fence: job.fence.clone(),
            state: AuthorizationState::Issued,
        },
    })?;
    if !holds_result(action.tool()) && tx.read().effect_of(request_id)?.is_none() {
        let (account_id, calendar_ids) =
            calendars_of(action).ok_or(invariant("a change names its calendar"))?;
        let calendar_id = calendar_ids
            .into_iter()
            .next()
            .ok_or(invariant("a change names its calendar"))?;
        let tool = action.tool();
        tx.apply(Mutation::EffectReserved {
            effect: EffectRow {
                effect_id: crate::ids::new_id("effect"),
                request_id: request_id.clone(),
                tool,
                account_id,
                calendar_id,
                action_digest: action.digest(),
                provider_event_id: (tool
                    == fabric_desktop_contracts::common::ToolName::ProposeCreate)
                    .then(crate::ids::provider_event_id),
                created_at_ms: cx.now_ms,
                attempts_started: 0,
                first_attempt_at_ms: None,
            },
        })?;
    }
    let now = cx.now_ms;
    advance(tx, cx, request_id, Event::Authorize, None, Some(now))
}

/// `-> pending_approval`: a 24 h card with the request's scope, the ruling and the duration
/// `durations::proposed_duration` proposes (5.7, D40). The facts it reads are this
/// transaction's: the profile in force and the selected calendars, as the proof read them, and
/// whether a lasting grant of the agent already has the request as its origin. The open-card
/// limit is not checked here (5.9, R18).
fn open_card(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    ruling: Ruling,
    card: CardTerms,
) -> Result<(), StoreFault> {
    let record = record_of(tx, request_id)?;
    let (profile, calendars, lasting_origin) = {
        let r = tx.read();
        let profile = r.active_profile()?.2;
        let (_, calendars) = facts::selected_calendars(&r)?;
        let lasting_origin = r
            .grants_of_agent(&record.row.request.agent_id)?
            .iter()
            .any(|g| {
                g.origin.request_id() == Some(request_id)
                    && matches!(g.term, GrantTerm::Session { .. } | GrantTerm::UntilRevoked)
            });
        (profile, calendars, lasting_origin)
    };
    let kind = durations::proposed_duration(
        &record.row.action,
        &profile,
        &calendars,
        card.can_change,
        card.isabelle,
        lasting_origin,
    );
    let scope = record.row.scope.ok_or(invariant("a card shows a scope"))?;
    let expires_ms = cx.now_ms + card.lifetime_ms;
    let expires_at = timestamp(expires_ms);
    tx.apply(Mutation::CardOpened {
        request_id: request_id.clone(),
        card: ApprovalCard {
            scope,
            proposed_duration: Duration { kind },
            insufficiency: ruling,
            expires_at: expires_at.clone(),
        },
        opened_at_ms: cx.now_ms,
    })?;
    advance(
        tx,
        cx,
        request_id,
        Event::Ask,
        Some(LifecycleStatus::PendingApproval {
            approval_expires_at: expires_at,
        }),
        Some(expires_ms),
    )
}

/// What an `Applied` answer is to the order it answers (B.14, V7, V9, V23).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fit {
    /// It fits and is confirmed: the change was made as approved (V7).
    Confirmed,
    /// It fits and is not confirmed: the change was made and differs from the approval (V23).
    Differs,
    /// A delete that is not confirmed: its outcome is unknown (BD16).
    UnconfirmedDelete,
    /// It does not fit the order (V9).
    Mismatch,
}

/// What an `Applied` answer is to its order (B.14). `target` is the event the effect targets,
/// the store's own value (`OpenEffect.event_id`). A delete fits only with no event. Any other
/// tool fits with the target's event, or with no event when it is not confirmed and its
/// returned labels hold `event` (I.9 row 10). A confirmed answer ignores what it returned.
#[must_use]
pub(crate) fn fit(
    tool: ToolName,
    target: &str,
    event: Option<&EventRef>,
    confirmed: bool,
    returned: Option<&ReturnedEvent>,
) -> Fit {
    let fits = match (tool, event) {
        (ToolName::ProposeDelete, event) => event.is_none(),
        (_, Some(event)) => event.event_id.as_str() == target,
        (_, None) => !confirmed && returned.is_some_and(|r| r.differs.contains(&EVENT_LABEL)),
    };
    match (fits, confirmed, tool) {
        (false, _, _) => Fit::Mismatch,
        (true, true, _) => Fit::Confirmed,
        (true, false, ToolName::ProposeDelete) => Fit::UnconfirmedDelete,
        (true, false, _) => Fit::Differs,
    }
}

/// The evidence of a V23 attempt or of a read-back in canonical form (B.14, D.7.2, R5-57).
/// With a kept view `after` of at most `MAX_BEFORE_VIEW_BYTES` and a whole of at most
/// `MAX_EVIDENCE_BYTES`, it is `{"after": view, "before": null, "raw": text}`; otherwise
/// `{"before": null, "raw": text}` when that is at most `MAX_EVIDENCE_BYTES`. `None` when the
/// returned bytes are not UTF-8 or neither form fits.
pub(crate) fn returned_evidence(
    raw: &[u8],
    after: Option<&EventView>,
) -> Result<Option<String>, StoreFault> {
    let Ok(raw) = std::str::from_utf8(raw) else {
        return Ok(None);
    };
    if let Some(after) = after {
        let view = serde_json::to_value(after).map_err(|_| invariant("a view serializes"))?;
        if canonical(&view).len() <= MAX_BEFORE_VIEW_BYTES {
            let content =
                canonical(&serde_json::json!({"after": view, "before": null, "raw": raw}));
            if content.len() <= MAX_EVIDENCE_BYTES {
                return Ok(Some(content));
            }
        }
    }
    let content = canonical(&serde_json::json!({"before": null, "raw": raw}));
    Ok((content.len() <= MAX_EVIDENCE_BYTES).then_some(content))
}

/// The provider's view of an event it returned, as the core keeps it (R5-56, R5-58). Its
/// calendar becomes the effect's and its `fabric_created` the core's value: true for the
/// request's own create under its reserved id, DD12's value otherwise. It is kept only when it
/// names `target` and, when the answer names a `revision`, that revision; `None` otherwise.
pub(crate) fn after_view(
    r: &ReadTx<'_>,
    effect: &EffectRow,
    target: &str,
    revision: Option<&str>,
    mut view: EventView,
) -> Result<Option<EventView>, StoreFault> {
    let calendar = CalendarRef {
        account_id: effect.account_id.clone(),
        calendar_id: effect.calendar_id.clone(),
    };
    view.calendar_id = calendar.calendar_id.clone();
    view.fabric_created = if effect.tool == ToolName::ProposeCreate
        && effect.provider_event_id.as_deref() == Some(view.event_id.as_str())
    {
        true
    } else {
        fabric_created(r, &calendar, view.event_id.as_str())?
    };
    let fits = view.event_id.as_str() == target
        && revision.is_none_or(|revision| view.revision.as_str() == revision);
    Ok(fits.then_some(view))
}

/// The event `effect` targets, as the store computes it for its open effects.
fn open_target(tx: &WriteTx<'_>, effect: &EffectRow) -> Result<String, StoreFault> {
    tx.read()
        .open_effects()?
        .into_iter()
        .find(|open| open.effect.effect_id == effect.effect_id)
        .map(|open| open.event_id)
        .ok_or(invariant("a dispatching request's effect is open"))
}

/// Finishes the open attempt and moves the request by the report (5.7). An `Applied` answer
/// leads where B.14 says: a confirmed, fitting one records its event and settles the change; a
/// fitting one that is not confirmed records its event and waits for the owner; an unconfirmed
/// delete, an answer that does not fit and no answer leave the outcome unknown, due for its
/// first read (D.7.1). `view` is read only for a
/// fitting answer that is not confirmed, and only with a returned event.
fn finish_attempt(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    effect: &EffectRow,
    done: AttemptDone,
    view: Option<EventView>,
    policy: &RetryPolicy,
) -> Result<(), StoreFault> {
    let finish = |tx: &mut WriteTx<'_>, now_ms: i64, outcome| {
        tx.apply(Mutation::AttemptFinished {
            effect_id: effect.effect_id.clone(),
            number: effect.attempts_started,
            finished_at_ms: now_ms,
            outcome,
        })
    };
    let request_id = &done.request_id;
    let terminal = |code, explanation: &str| -> Result<LifecycleStatus, StoreFault> {
        Ok(LifecycleStatus::TerminalFailure {
            failure: Failure {
                code,
                explanation: Explanation::new(explanation)
                    .map_err(|_| invariant("a failure has an explanation"))?,
            },
        })
    };
    match done.report {
        AttemptReport::Applied {
            event,
            confirmed,
            notification,
            returned,
        } => {
            let target = open_target(tx, effect)?;
            match fit(
                effect.tool,
                &target,
                event.as_ref(),
                confirmed,
                returned.as_ref(),
            ) {
                Fit::Confirmed => {
                    finish(tx, cx.now_ms, AttemptOutcome::Applied)?;
                    tx.apply(Mutation::EffectEventRecorded {
                        effect_id: effect.effect_id.clone(),
                        event,
                        notification,
                        evidence_id: None,
                        at_ms: cx.now_ms,
                    })?;
                    advance(tx, cx, request_id, Event::Applied, None, None)?;
                    advance(tx, cx, request_id, Event::Settle, None, None)
                }
                Fit::Differs => {
                    finish(tx, cx.now_ms, AttemptOutcome::Applied)?;
                    // A view never refuses the answer: the change has happened (R5-56).
                    let content = match &returned {
                        Some(returned) => {
                            let revision = event.as_ref().map(|e| e.revision.as_str());
                            let after = match view {
                                Some(view) => {
                                    after_view(&tx.read(), effect, &target, revision, view)?
                                }
                                None => None,
                            };
                            returned_evidence(&returned.raw, after.as_ref())?
                        }
                        None => None,
                    };
                    let evidence_id = match content {
                        Some(content) => {
                            let digest = evidence_digest(&content)?;
                            Some(put_new_evidence(tx, &digest, &content)?)
                        }
                        None => None,
                    };
                    tx.apply(Mutation::EffectEventRecorded {
                        effect_id: effect.effect_id.clone(),
                        event,
                        notification,
                        evidence_id,
                        at_ms: cx.now_ms,
                    })?;
                    let labels = returned.map(|r| r.differs).unwrap_or_default();
                    tx.audit(AuditEntry {
                        kind: PROVIDER_DIFFERS,
                        actor: Actor::broker(),
                        request_id: Some(request_id.clone()),
                        detail: serde_json::json!({ "differs": labels }),
                    })?;
                    advance(tx, cx, request_id, Event::AppliedDiffers, None, None)?;
                    tx.apply(Mutation::ResolutionCauseRecorded {
                        effect_id: effect.effect_id.clone(),
                        cause: ResolutionCause::AttemptDiffers,
                    })
                }
                Fit::UnconfirmedDelete => {
                    finish(tx, cx.now_ms, AttemptOutcome::OutcomeUnknown)?;
                    outcome_unknown(tx, cx, request_id, effect)
                }
                Fit::Mismatch => {
                    finish(tx, cx.now_ms, AttemptOutcome::OutcomeUnknown)?;
                    tx.audit(AuditEntry {
                        kind: PROVIDER_MISMATCH,
                        actor: Actor::broker(),
                        request_id: Some(request_id.clone()),
                        detail: serde_json::json!({}),
                    })?;
                    outcome_unknown(tx, cx, request_id, effect)
                }
            }
        }
        AttemptReport::Transient { retry_after_ms } => {
            /// The explanation of a change that ends `retry_budget_exhausted`. It names no provider.
            const RETRY_BUDGET_SPENT: &str =
                "The calendar failed for a passing reason too often; the retry budget is spent.";
            finish(tx, cx.now_ms, AttemptOutcome::TransientFailure)?;
            let first = effect.first_attempt_at_ms.unwrap_or(cx.now_ms);
            match retry_due(
                policy,
                effect.attempts_started,
                first,
                retry_after_ms,
                cx.now_ms,
            ) {
                Some(due) => {
                    advance(tx, cx, request_id, Event::Retry, None, Some(due))?;
                    no_retry_when_removed(tx, cx, request_id)
                }
                None => advance(
                    tx,
                    cx,
                    request_id,
                    Event::Fail,
                    Some(terminal(
                        FailureCode::RetryBudgetExhausted,
                        RETRY_BUDGET_SPENT,
                    )?),
                    None,
                ),
            }
        }
        AttemptReport::Rejected { code, explanation } => {
            finish(tx, cx.now_ms, AttemptOutcome::TerminalFailure)?;
            advance(
                tx,
                cx,
                request_id,
                Event::Fail,
                Some(LifecycleStatus::TerminalFailure {
                    failure: Failure { code, explanation },
                }),
                None,
            )
        }
        AttemptReport::NoAnswer => {
            finish(tx, cx.now_ms, AttemptOutcome::OutcomeUnknown)?;
            outcome_unknown(tx, cx, request_id, effect)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabric_desktop_contracts::scalar::ProviderRef;

    fn id(text: &str) -> Id {
        Id::new(text).unwrap()
    }

    fn ruling() -> Ruling {
        fabric_desktop_contracts::decode_record(
            br#"{"rule": "test_rule", "explanation": "Because.", "proof_id": "proof-1"}"#,
        )
        .unwrap()
    }

    const ISABELLE: Context = Context {
        kind: ProverKind::Isabelle,
        can_carry_out: true,
        agent_paused: false,
        kind_of_request: RequestKind::Change,
        scoped: true,
    };

    #[test]
    fn the_grant_check_refuses_any_id_outside_the_facts() {
        let offered = [id("grant-1"), id("grant-2")];
        assert!(grant_check(&[], &offered));
        assert!(grant_check(&[id("grant-2"), id("grant-1")], &offered));
        assert!(!grant_check(&[id("grant-3")], &offered));
        assert!(!grant_check(
            &[id("grant-1"), id("grant-other-agent")],
            &offered
        ));
        assert!(!grant_check(&[id("grant-1")], &[]));
    }

    #[test]
    fn only_an_isabelle_permit_allows_a_classification() {
        let permit = |context| {
            accepted(
                ProofPurpose::Classification,
                ProofOutcome::Permit,
                None,
                &[],
                None,
                context,
            )
        };
        assert_eq!(permit(ISABELLE), Accepted::Allow);
        let synthetic = Context {
            kind: ProverKind::Synthetic,
            ..ISABELLE
        };
        assert_eq!(
            permit(synthetic),
            Accepted::Undecided(UndecidedCause::NoProver)
        );
    }

    #[test]
    fn a_fresh_permit_authorizes_only_when_everything_it_needs_is_there() {
        let grants = [id("grant-1")];
        let permit = |grants: &[Id], context| {
            accepted(
                ProofPurpose::FreshPermit,
                ProofOutcome::Permit,
                None,
                grants,
                None,
                context,
            )
        };
        assert_eq!(permit(&grants, ISABELLE), Accepted::Authorize);
        // L7(d): no authorizing grant.
        assert_eq!(
            permit(&[], ISABELLE),
            Accepted::Undecided(UndecidedCause::NoGrant)
        );
        // D17: no provider; D13: not Isabelle.
        let without_provider = Context {
            can_carry_out: false,
            ..ISABELLE
        };
        assert_eq!(
            permit(&grants, without_provider),
            Accepted::Undecided(UndecidedCause::NoProvider)
        );
        let synthetic = Context {
            kind: ProverKind::Synthetic,
            ..ISABELLE
        };
        assert_eq!(
            permit(&grants, synthetic),
            Accepted::Undecided(UndecidedCause::NoProver)
        );
        let paused = Context {
            agent_paused: true,
            ..ISABELLE
        };
        assert_eq!(
            permit(&grants, paused),
            Accepted::Undecided(UndecidedCause::AgentPaused)
        );
        // A read is authorized as a change is, and needs a provider too (B.6.1, R5-151).
        let read = Context {
            kind_of_request: RequestKind::Read,
            ..ISABELLE
        };
        assert_eq!(permit(&grants, read), Accepted::Authorize);
        assert_eq!(
            permit(
                &grants,
                Context {
                    can_carry_out: false,
                    ..read
                }
            ),
            Accepted::Undecided(UndecidedCause::NoProvider)
        );
    }

    #[test]
    fn block_and_need_approval_need_a_ruling() {
        let no_ruling = Accepted::Undecided(UndecidedCause::NoRuling);
        for purpose in [ProofPurpose::Classification, ProofPurpose::FreshPermit] {
            let verdict = |outcome, ruling| accepted(purpose, outcome, ruling, &[], None, ISABELLE);
            assert_eq!(
                verdict(ProofOutcome::Block, Some(ruling())),
                Accepted::Block(ruling())
            );
            assert_eq!(verdict(ProofOutcome::Block, None), no_ruling);
            assert_eq!(
                verdict(ProofOutcome::NeedApproval, Some(ruling())),
                Accepted::Ask(ruling())
            );
            assert_eq!(verdict(ProofOutcome::NeedApproval, None), no_ruling);
            assert_eq!(
                verdict(ProofOutcome::Undecided, Some(ruling())),
                Accepted::Undecided(UndecidedCause::CheckNotDecided)
            );
        }
        // A request with no scope cannot be put on a card.
        let unscoped = Context {
            scoped: false,
            ..ISABELLE
        };
        assert_eq!(
            accepted(
                ProofPurpose::Classification,
                ProofOutcome::NeedApproval,
                Some(ruling()),
                &[],
                None,
                unscoped
            ),
            Accepted::Undecided(UndecidedCause::NoScope)
        );
    }

    /// c33. 5.7: every undecided verdict of `accepted` names its cause, one row per case, the overlap
    /// of no grant and no provider included (the report's own defect comes first).
    #[test]
    fn accepted_states_each_cause() {
        use UndecidedCause as C;
        let grants = [id("grant-1")];
        let synthetic = Context {
            kind: ProverKind::Synthetic,
            ..ISABELLE
        };
        let no_provider = Context {
            can_carry_out: false,
            ..ISABELLE
        };
        let read = Context {
            kind_of_request: RequestKind::Read,
            ..ISABELLE
        };
        let paused = Context {
            agent_paused: true,
            ..ISABELLE
        };
        let unscoped = Context {
            scoped: false,
            ..ISABELLE
        };
        let classification = ProofPurpose::Classification;
        let fresh = ProofPurpose::FreshPermit;
        let deadline = Some(C::DeadlinePassed);
        let permit = |purpose, authorizing: &[Id], context| {
            accepted(
                purpose,
                ProofOutcome::Permit,
                None,
                authorizing,
                None,
                context,
            )
        };
        let ask = |purpose, ruling, context| {
            accepted(
                purpose,
                ProofOutcome::NeedApproval,
                ruling,
                &[],
                None,
                context,
            )
        };
        let undecided = |purpose, stated, context| {
            accepted(purpose, ProofOutcome::Undecided, None, &[], stated, context)
        };
        let block =
            |purpose, context| accepted(purpose, ProofOutcome::Block, None, &[], None, context);
        let rows = [
            (
                "synthetic classification permit",
                permit(classification, &[], synthetic),
                C::NoProver,
            ),
            (
                "synthetic fresh permit",
                permit(fresh, &grants, synthetic),
                C::NoProver,
            ),
            (
                "synthetic undecided with a cause",
                undecided(classification, deadline, synthetic),
                C::NoProver,
            ),
            (
                "synthetic unscoped ask",
                ask(
                    classification,
                    Some(ruling()),
                    Context {
                        scoped: false,
                        ..synthetic
                    },
                ),
                C::NoProver,
            ),
            ("no grant", permit(fresh, &[], ISABELLE), C::NoGrant),
            (
                "a read without a provider",
                permit(
                    fresh,
                    &grants,
                    Context {
                        can_carry_out: false,
                        ..read
                    },
                ),
                C::NoProvider,
            ),
            ("paused", permit(fresh, &grants, paused), C::AgentPaused),
            (
                "no provider",
                permit(fresh, &grants, no_provider),
                C::NoProvider,
            ),
            // The fresh-permit order of 5.7, one row for each neighbouring pair.
            ("no grant on a read", permit(fresh, &[], read), C::NoGrant),
            (
                "a paused read without a provider",
                permit(
                    fresh,
                    &grants,
                    Context {
                        agent_paused: true,
                        can_carry_out: false,
                        ..read
                    },
                ),
                C::AgentPaused,
            ),
            (
                "paused and no provider",
                permit(
                    fresh,
                    &grants,
                    Context {
                        can_carry_out: false,
                        ..paused
                    },
                ),
                C::AgentPaused,
            ),
            (
                "no grant and no provider",
                permit(fresh, &[], no_provider),
                C::NoGrant,
            ),
            (
                "ask without a ruling",
                ask(classification, None, ISABELLE),
                C::NoRuling,
            ),
            (
                "ask without a scope",
                ask(fresh, Some(ruling()), unscoped),
                C::NoScope,
            ),
            (
                "block without a ruling",
                block(fresh, ISABELLE),
                C::NoRuling,
            ),
            (
                "undecided stating the deadline",
                undecided(classification, deadline, ISABELLE),
                C::DeadlinePassed,
            ),
            (
                "undecided stating the limit",
                undecided(fresh, Some(C::CheckLimitReached), ISABELLE),
                C::CheckLimitReached,
            ),
            (
                "undecided stating nothing",
                undecided(fresh, None, ISABELLE),
                C::CheckNotDecided,
            ),
        ];
        for (case, verdict, cause) in rows {
            assert_eq!(verdict, Accepted::Undecided(cause), "{case}");
        }
    }

    /// A fresh Permit of a request of `kind` under `context`, with `authorizing` as its grants.
    fn fresh_permit(kind: RequestKind, authorizing: &[Id], context: Context) -> Accepted {
        accepted(
            ProofPurpose::FreshPermit,
            ProofOutcome::Permit,
            None,
            authorizing,
            None,
            Context {
                kind_of_request: kind,
                ..context
            },
        )
    }

    /// r05, the row `Change` of B.6.1 (R5-116): authorized with Isabelle, a provider that can
    /// carry it out, an agent not paused and an authorizing grant; otherwise `undecided`, in
    /// the order no grant, paused, no provider, no prover.
    #[test]
    fn the_accepted_table_of_b6_change() {
        use UndecidedCause as C;
        let grants = [id("grant-1")];
        let change = RequestKind::Change;
        let undecided = |cause| Accepted::Undecided(cause);
        assert_eq!(fresh_permit(change, &grants, ISABELLE), Accepted::Authorize);
        assert_eq!(fresh_permit(change, &[], ISABELLE), undecided(C::NoGrant));
        let paused = Context {
            agent_paused: true,
            ..ISABELLE
        };
        assert_eq!(
            fresh_permit(change, &grants, paused),
            undecided(C::AgentPaused)
        );
        let no_provider = Context {
            can_carry_out: false,
            ..ISABELLE
        };
        assert_eq!(
            fresh_permit(change, &grants, no_provider),
            undecided(C::NoProvider)
        );
        let synthetic = Context {
            kind: ProverKind::Synthetic,
            ..ISABELLE
        };
        assert_eq!(
            fresh_permit(change, &grants, synthetic),
            undecided(C::NoProver)
        );
        // Neighbouring causes: the earlier one wins.
        assert_eq!(fresh_permit(change, &[], paused), undecided(C::NoGrant));
        assert_eq!(
            fresh_permit(
                change,
                &grants,
                Context {
                    can_carry_out: false,
                    ..paused
                }
            ),
            undecided(C::AgentPaused)
        );
    }

    /// r05, the row `Read` of B.6.1 (R5-151): authorized with Isabelle, a provider that can
    /// carry it out, an agent not paused and an authorizing grant; otherwise `undecided`, in the
    /// order no grant, paused, no provider, no prover.
    #[test]
    fn the_accepted_table_of_b6_read() {
        use UndecidedCause as C;
        let grants = [id("grant-1")];
        let read = RequestKind::Read;
        let undecided = |cause| Accepted::Undecided(cause);
        assert_eq!(fresh_permit(read, &grants, ISABELLE), Accepted::Authorize);
        assert_eq!(fresh_permit(read, &[], ISABELLE), undecided(C::NoGrant));
        let paused = Context {
            agent_paused: true,
            ..ISABELLE
        };
        assert_eq!(
            fresh_permit(read, &grants, paused),
            undecided(C::AgentPaused)
        );
        let no_provider = Context {
            can_carry_out: false,
            ..ISABELLE
        };
        assert_eq!(
            fresh_permit(read, &grants, no_provider),
            undecided(C::NoProvider)
        );
        let synthetic = Context {
            kind: ProverKind::Synthetic,
            ..ISABELLE
        };
        assert_eq!(
            fresh_permit(read, &grants, synthetic),
            undecided(C::NoProver)
        );
        // Neighbouring causes: the earlier one wins.
        assert_eq!(fresh_permit(read, &[], paused), undecided(C::NoGrant));
        assert_eq!(
            fresh_permit(
                read,
                &grants,
                Context {
                    can_carry_out: false,
                    ..paused
                }
            ),
            undecided(C::AgentPaused)
        );
        assert_eq!(
            fresh_permit(
                read,
                &grants,
                Context {
                    kind: ProverKind::Synthetic,
                    ..no_provider
                }
            ),
            undecided(C::NoProver)
        );
        // No fresh Permit produces `read_tool`; the store keeps the cause.
        for kind in [
            RequestKind::Change,
            RequestKind::Read,
            RequestKind::List,
            RequestKind::ReleaseOfRead,
            RequestKind::ReleaseOfChange,
        ] {
            for authorizing in [&grants[..], &[]] {
                for context in [ISABELLE, paused, no_provider, synthetic] {
                    assert_ne!(
                        fresh_permit(kind, authorizing, context),
                        undecided(C::ReadTool)
                    );
                }
            }
        }
    }

    /// r05, the row `List` of B.6.1 (R5-116): released with Isabelle, an agent not paused and
    /// an authorizing grant, whether or not a provider could carry out an order; with no
    /// authorizing grant `release_not_authorizable`, then paused, then no prover.
    #[test]
    fn the_accepted_table_of_b6_list() {
        use UndecidedCause as C;
        let grants = [id("grant-1")];
        let list = RequestKind::List;
        let undecided = |cause| Accepted::Undecided(cause);
        assert_eq!(fresh_permit(list, &grants, ISABELLE), Accepted::Release);
        let no_provider = Context {
            can_carry_out: false,
            ..ISABELLE
        };
        assert_eq!(fresh_permit(list, &grants, no_provider), Accepted::Release);
        assert_eq!(
            fresh_permit(list, &[], ISABELLE),
            undecided(C::ReleaseNotAuthorizable)
        );
        let paused = Context {
            agent_paused: true,
            ..no_provider
        };
        assert_eq!(
            fresh_permit(list, &grants, paused),
            undecided(C::AgentPaused)
        );
        assert_eq!(
            fresh_permit(list, &[], paused),
            undecided(C::ReleaseNotAuthorizable)
        );
        let synthetic = Context {
            kind: ProverKind::Synthetic,
            ..ISABELLE
        };
        assert_eq!(
            fresh_permit(list, &grants, synthetic),
            undecided(C::NoProver)
        );
        assert_eq!(fresh_permit(list, &[], synthetic), undecided(C::NoProver));
        // A classification Permit of a list is allowed like any other.
        assert_eq!(
            accepted(
                ProofPurpose::Classification,
                ProofOutcome::Permit,
                None,
                &[],
                None,
                Context {
                    kind_of_request: list,
                    ..ISABELLE
                }
            ),
            Accepted::Allow
        );
    }

    /// r05, the row `ReleaseOfRead` of B.6.1 (lift b, R5-168): released with Isabelle, an
    /// agent not paused and an authorizing grant, whether or not a provider could carry out an
    /// order; with no authorizing grant `release_not_authorizable`, then paused, then no prover.
    #[test]
    fn the_accepted_table_of_b6_release_of_read() {
        use UndecidedCause as C;
        let grants = [id("grant-1")];
        let release = RequestKind::ReleaseOfRead;
        let undecided = |cause| Accepted::Undecided(cause);
        assert_eq!(fresh_permit(release, &grants, ISABELLE), Accepted::Release);
        let no_provider = Context {
            can_carry_out: false,
            ..ISABELLE
        };
        assert_eq!(
            fresh_permit(release, &grants, no_provider),
            Accepted::Release
        );
        assert_eq!(
            fresh_permit(release, &[], no_provider),
            undecided(C::ReleaseNotAuthorizable)
        );
        let paused = Context {
            agent_paused: true,
            ..no_provider
        };
        assert_eq!(
            fresh_permit(release, &grants, paused),
            undecided(C::AgentPaused)
        );
        assert_eq!(
            fresh_permit(release, &[], paused),
            undecided(C::ReleaseNotAuthorizable)
        );
        let synthetic = Context {
            kind: ProverKind::Synthetic,
            ..no_provider
        };
        assert_eq!(
            fresh_permit(release, &grants, synthetic),
            undecided(C::NoProver)
        );
        assert_eq!(
            fresh_permit(release, &[], synthetic),
            undecided(C::NoProver)
        );
        // A classification Permit is allowed; a NeedApproval asks no one: a release has no
        // scope (BD12).
        let classified = |outcome| {
            accepted(
                ProofPurpose::Classification,
                outcome,
                Some(ruling()),
                &grants,
                None,
                Context {
                    kind_of_request: release,
                    scoped: false,
                    ..no_provider
                },
            )
        };
        assert_eq!(classified(ProofOutcome::Permit), Accepted::Allow);
        assert_eq!(
            classified(ProofOutcome::NeedApproval),
            undecided(C::NoScope)
        );
        assert_eq!(classified(ProofOutcome::Block), Accepted::Block(ruling()));
    }

    /// r05, the row `ReleaseOfChange` of B.6.1 (lift c, R5-168): released with Isabelle, an
    /// agent not paused and no authorizing grant, whether or not a provider could carry out an
    /// order; a Permit that names a grant contradicts the theory and ends
    /// `release_not_authorizable`, then paused, then no prover.
    #[test]
    fn the_accepted_table_of_b6_release_of_change() {
        use UndecidedCause as C;
        let grants = [id("grant-1")];
        let release = RequestKind::ReleaseOfChange;
        let undecided = |cause| Accepted::Undecided(cause);
        assert_eq!(fresh_permit(release, &[], ISABELLE), Accepted::Release);
        let no_provider = Context {
            can_carry_out: false,
            ..ISABELLE
        };
        assert_eq!(fresh_permit(release, &[], no_provider), Accepted::Release);
        assert_eq!(
            fresh_permit(release, &grants, no_provider),
            undecided(C::ReleaseNotAuthorizable)
        );
        let paused = Context {
            agent_paused: true,
            ..no_provider
        };
        assert_eq!(
            fresh_permit(release, &[], paused),
            undecided(C::AgentPaused)
        );
        assert_eq!(
            fresh_permit(release, &grants, paused),
            undecided(C::ReleaseNotAuthorizable)
        );
        let synthetic = Context {
            kind: ProverKind::Synthetic,
            ..no_provider
        };
        assert_eq!(
            fresh_permit(release, &[], synthetic),
            undecided(C::NoProver)
        );
        assert_eq!(
            fresh_permit(release, &grants, synthetic),
            undecided(C::NoProver)
        );
    }

    /// The kind of each tool: a result request and a status call have none; a result request
    /// takes its kind from its target's tool, and a target that is not a read or a change gives
    /// none.
    #[test]
    fn each_tool_has_its_kind() {
        for tool in ToolName::ALL {
            let expected = match tool {
                ToolName::CalendarList => Some(RequestKind::List),
                ToolName::CalendarAvailability | ToolName::CalendarRead => Some(RequestKind::Read),
                ToolName::RequestResult | ToolName::RequestStatus => None,
                _ => Some(RequestKind::Change),
            };
            assert_eq!(RequestKind::of(tool), expected, "{tool:?}");
            let released = match tool {
                ToolName::CalendarAvailability | ToolName::CalendarRead => {
                    Some(RequestKind::ReleaseOfRead)
                }
                ToolName::CalendarList | ToolName::RequestResult | ToolName::RequestStatus => None,
                _ => Some(RequestKind::ReleaseOfChange),
            };
            assert_eq!(RequestKind::of_release(tool), released, "{tool:?}");
        }
    }

    /// Every cause a prover states has its own stored cause.
    #[test]
    fn each_prover_cause_has_its_stored_cause() {
        let table = [
            (ProverCause::Starting, UndecidedCause::ProverStarting),
            (ProverCause::NotRunning, UndecidedCause::ProverNotRunning),
            (ProverCause::DeadlinePassed, UndecidedCause::DeadlinePassed),
            (
                ProverCause::CheckLimitReached,
                UndecidedCause::CheckLimitReached,
            ),
            (
                ProverCause::CheckNotDecided,
                UndecidedCause::CheckNotDecided,
            ),
            (ProverCause::ReportUnusable, UndecidedCause::ReportUnusable),
            (ProverCause::JobRefused, UndecidedCause::JobRefused),
        ];
        for (stated, stored) in table {
            assert_eq!(stored_cause(stated), stored, "{stated:?}");
        }
    }

    #[test]
    fn the_reproof_counters_are_per_purpose_and_stop_at_the_maximum() {
        let mut reproofs = Reproofs::default();
        for n in 1..=MAX_REPROOFS {
            reproofs = reproof(reproofs, ProofPurpose::Classification).unwrap();
            assert_eq!(reproofs.classification, n);
            assert_eq!(reproofs.fresh_permit, 0);
        }
        assert_eq!(reproof(reproofs, ProofPurpose::Classification), None);
        let fresh = reproof(reproofs, ProofPurpose::FreshPermit).unwrap();
        assert_eq!(fresh.fresh_permit, 1);
        assert_eq!(fresh.classification, MAX_REPROOFS);
    }

    const FIRST: i64 = 1_795_190_400_000;

    #[test]
    fn transient_failures_wait_2_4_and_8_s_then_end() {
        let policy = RetryPolicy::PLAN;
        let mut now = FIRST;
        for (attempts, wait) in [(1, 2_000), (2, 4_000), (3, 8_000)] {
            assert_eq!(
                retry_due(&policy, attempts, FIRST, None, now),
                Some(now + wait),
                "attempt {attempts}"
            );
            now += wait;
        }
        // `retries` = `attempts_started - 1`: the fourth transient attempt ends the request.
        assert_eq!(retry_due(&policy, 4, FIRST, None, now), None);
    }

    #[test]
    fn a_provider_hint_longer_than_the_backoff_is_used_within_the_budget() {
        let policy = RetryPolicy::PLAN;
        assert_eq!(
            retry_due(&policy, 1, FIRST, Some(30_000), FIRST),
            Some(FIRST + 30_000)
        );
        assert_eq!(
            retry_due(&policy, 1, FIRST, Some(500), FIRST),
            Some(FIRST + 2_000)
        );
        assert_eq!(
            retry_due(&policy, 1, FIRST, Some(120_000), FIRST),
            Some(FIRST + 120_000)
        );
        // A hint past the budget ends the request at once.
        assert_eq!(retry_due(&policy, 1, FIRST, Some(121_000), FIRST), None);
        // So does a backoff that would wake after the budget.
        assert_eq!(retry_due(&policy, 2, FIRST, None, FIRST + 117_000), None);
    }

    /// The event `event_id` at `revision`.
    fn event(event_id: &str, revision: &str) -> EventRef {
        EventRef {
            event_id: ProviderRef::new(event_id).unwrap(),
            revision: ProviderRef::new(revision).unwrap(),
        }
    }

    /// What a provider returned with `labels`.
    fn returned(labels: &[&'static str]) -> ReturnedEvent {
        ReturnedEvent {
            raw: br#"{"event_id":"evt-1"}"#.to_vec(),
            differs: labels.to_vec(),
        }
    }

    /// The tools whose answer names the event they changed.
    const NAMING: [ToolName; 4] = [
        ToolName::ProposeCreate,
        ToolName::ProposeUpdate,
        ToolName::ProposeInvitation,
        ToolName::ProposeResponse,
    ];

    /// B.14, rows 1 and 2: a confirmed answer naming the target fits, for a create (its reserved
    /// id), an update, an invitation and a response, also a response to one occurrence, whose
    /// target is the occurrence's instance.
    #[test]
    fn a_confirmed_answer_naming_the_target_is_applied() {
        let target = event("evt-1", "3");
        for tool in NAMING {
            assert_eq!(
                fit(tool, "evt-1", Some(&target), true, None),
                Fit::Confirmed,
                "{tool:?}"
            );
        }
        let instance = event("evt-1_20261127T160000Z", "3");
        assert_eq!(
            fit(
                ToolName::ProposeResponse,
                "evt-1_20261127T160000Z",
                Some(&instance),
                true,
                None
            ),
            Fit::Confirmed
        );
        // The series of the occurrence is another event.
        assert_eq!(
            fit(
                ToolName::ProposeResponse,
                "evt-1_20261127T160000Z",
                Some(&target),
                true,
                None
            ),
            Fit::Mismatch
        );
    }

    /// B.14, row 3: a confirmed delete fits only with no event.
    #[test]
    fn a_confirmed_delete_with_no_event_is_applied() {
        assert_eq!(
            fit(ToolName::ProposeDelete, "evt-1", None, true, None),
            Fit::Confirmed
        );
    }

    /// B.14, row 4 and R5-53: a fitting answer that is not confirmed differs, also when it
    /// returned nothing.
    #[test]
    fn a_fitting_unconfirmed_answer_differs() {
        let target = event("evt-1", "3");
        for tool in NAMING {
            let differs = returned(&["title"]);
            assert_eq!(
                fit(tool, "evt-1", Some(&target), false, Some(&differs)),
                Fit::Differs,
                "{tool:?}"
            );
            assert_eq!(
                fit(tool, "evt-1", Some(&target), false, None),
                Fit::Differs,
                "{tool:?} with nothing returned"
            );
        }
    }

    /// B.14, row 5 (I.9 row 10): an answer with no event fits a create, an update, an invitation
    /// or a response only unconfirmed and with the label `event`.
    #[test]
    fn an_unconfirmed_answer_with_no_event_differs_only_with_the_label_event() {
        for tool in NAMING {
            let labelled = returned(&["title", "event"]);
            assert_eq!(
                fit(tool, "evt-1", None, false, Some(&labelled)),
                Fit::Differs,
                "{tool:?}"
            );
            let unlabelled = returned(&["title"]);
            assert_eq!(
                fit(tool, "evt-1", None, false, Some(&unlabelled)),
                Fit::Mismatch,
                "{tool:?} without the label"
            );
            assert_eq!(
                fit(tool, "evt-1", None, false, None),
                Fit::Mismatch,
                "{tool:?} with nothing returned"
            );
            assert_eq!(
                fit(tool, "evt-1", None, true, Some(&labelled)),
                Fit::Mismatch,
                "{tool:?} confirmed"
            );
        }
    }

    /// B.14, row 6: a delete that is not confirmed has an unknown outcome, whatever it returned.
    #[test]
    fn an_unconfirmed_delete_is_an_unknown_outcome() {
        assert_eq!(
            fit(ToolName::ProposeDelete, "evt-1", None, false, None),
            Fit::UnconfirmedDelete
        );
        let labelled = returned(&["event"]);
        assert_eq!(
            fit(
                ToolName::ProposeDelete,
                "evt-1",
                None,
                false,
                Some(&labelled)
            ),
            Fit::UnconfirmedDelete
        );
    }

    /// B.14, row 7: an event on a delete, another id, or no event on a confirmed non-delete is a
    /// mismatch; a create answered with another id than its reserved one too.
    #[test]
    fn an_answer_that_does_not_fit_is_a_mismatch() {
        let target = event("evt-1", "3");
        for confirmed in [true, false] {
            assert_eq!(
                fit(
                    ToolName::ProposeDelete,
                    "evt-1",
                    Some(&target),
                    confirmed,
                    None
                ),
                Fit::Mismatch,
                "an event on a delete, confirmed {confirmed}"
            );
            let other = event("evt-2", "3");
            for tool in NAMING {
                let differs = returned(&["title"]);
                assert_eq!(
                    fit(tool, "evt-1", Some(&other), confirmed, Some(&differs)),
                    Fit::Mismatch,
                    "{tool:?} with another id, confirmed {confirmed}"
                );
            }
        }
        for tool in NAMING {
            assert_eq!(
                fit(tool, "evt-1", None, true, None),
                Fit::Mismatch,
                "{tool:?}"
            );
        }
        let reserved = "fabric0123456789abcdef0123456789";
        assert_eq!(
            fit(
                ToolName::ProposeCreate,
                reserved,
                Some(&event("fabricother", "1")),
                true,
                None
            ),
            Fit::Mismatch
        );
    }

    /// R5-53: a confirmed answer ignores what it returned.
    #[test]
    fn a_confirmed_answer_ignores_a_stray_returned_event() {
        let stray = returned(&["title"]);
        let target = event("evt-1", "3");
        for tool in NAMING {
            assert_eq!(
                fit(tool, "evt-1", Some(&target), true, Some(&stray)),
                Fit::Confirmed,
                "{tool:?}"
            );
        }
        assert_eq!(
            fit(ToolName::ProposeDelete, "evt-1", None, true, Some(&stray)),
            Fit::Confirmed
        );
    }

    /// B.14: with no view, the evidence of a V23 attempt is `{"before": null, "raw": text}` in
    /// canonical form, kept only for UTF-8 bytes whose whole is at most `MAX_EVIDENCE_BYTES`.
    #[test]
    fn the_returned_event_is_kept_in_the_two_member_form_within_the_bound() {
        let two = |raw: &[u8]| returned_evidence(raw, None).expect("no view to serialize");
        assert_eq!(
            two(br#"{"a":1}"#).as_deref(),
            Some(r#"{"before":null,"raw":"{\"a\":1}"}"#)
        );
        assert_eq!(two(&[0xff, 0xfe]), None);
        let frame = r#"{"before":null,"raw":""}"#.len();
        let fits = "x".repeat(MAX_EVIDENCE_BYTES - frame);
        assert_eq!(
            two(fits.as_bytes()).map(|c| c.len()),
            Some(MAX_EVIDENCE_BYTES)
        );
        let past = "x".repeat(MAX_EVIDENCE_BYTES - frame + 1);
        assert_eq!(two(past.as_bytes()), None);
    }

    /// R5-57: a kept view within its own bound keeps the three-member form while the whole is
    /// at most `MAX_EVIDENCE_BYTES`; one byte more falls to the two-member form, which still
    /// fits. Raw that is not UTF-8 beside a view keeps nothing.
    #[test]
    fn the_returned_event_falls_to_the_two_member_form_when_the_whole_passes_the_bound() {
        let view: EventView = fabric_desktop_contracts::decode_record(
            br#"{"event_id": "evt-fabric-0042", "revision": "3181161799000000",
                 "calendar_id": "cal-primary", "fabric_created": true, "occurrence": null,
                 "time": {"kind": "timed",
                          "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
                          "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"}},
                 "title": "Another title", "location": null, "description": null,
                 "attendees": null, "organizer": null, "own_response": null}"#,
        )
        .unwrap();
        let value = serde_json::to_value(&view).unwrap();
        assert!(canonical(&value).len() <= MAX_BEFORE_VIEW_BYTES);
        let frame =
            canonical(&serde_json::json!({"after": value, "before": null, "raw": ""})).len();

        let edge = "x".repeat(MAX_EVIDENCE_BYTES - frame);
        let kept = returned_evidence(edge.as_bytes(), Some(&view))
            .unwrap()
            .expect("the three-member form at the bound is kept");
        assert_eq!(kept.len(), MAX_EVIDENCE_BYTES);
        assert_eq!(
            kept,
            canonical(&serde_json::json!({"after": value, "before": null, "raw": edge}))
        );

        let past = "x".repeat(MAX_EVIDENCE_BYTES - frame + 1);
        let two = returned_evidence(past.as_bytes(), Some(&view))
            .unwrap()
            .expect("the two-member form still fits");
        assert_eq!(
            two,
            canonical(&serde_json::json!({"before": null, "raw": past}))
        );
        assert_eq!(Some(two), returned_evidence(past.as_bytes(), None).unwrap());

        assert_eq!(returned_evidence(&[0xff, 0xfe], Some(&view)).unwrap(), None);
    }
}
