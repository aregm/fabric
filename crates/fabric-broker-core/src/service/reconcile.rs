//! Reconciliation (D.7): a change whose outcome is unknown is read back, each read under a
//! system proof of its own. The due time of an unknown outcome (D.7.1), the gate of a read
//! (R5-61), the read's system proof and its order (D.7.2), the read-back's answer and what it
//! leads to (D.7.2 step 4, D.7.3), the failed reads with their budget (D.7.4, R5-63 to R5-65),
//! and the changes in doubt a disconnect sends to the owner (D.8.3 step 1).

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::agent::{Action, EventView};
use fabric_desktop_contracts::common::{CalendarRef, EventRef, SendUpdates, ToolName};
use fabric_desktop_contracts::owner::AccountState;
use fabric_desktop_contracts::scalar::{Digest, Id, ProviderRef};
use fabric_storage::{
    Actor, EffectRow, Mutation, Notification, ObservationOutcome, ObservationPurpose,
    ObservationRow, OpenEffect, ProverKind, ReadTx, RequestRecord, ResolutionCause, StoreFault,
    SystemAction, SystemActionKind, WriteTx,
};

use crate::broker::{
    Attachments, Job, PROVIDER_CALL_MS, RECONCILE_FIRST_READ_DELAY_MS, RECONCILE_SECOND_READ_MS,
};
use crate::ports::{
    OrderProof, ProverStatus, ReadBack, ReadFailure, ReconcileDone, ReconcileOrder,
};
use crate::service::core::{Core, FailedReads, OrderInFlight, OrderKind};
use crate::service::observe::{evidence_digest, named_event, put_new_evidence};
use crate::service::pipeline::{
    advance, after_view, carries_out, order_watchdog_ms, retry_due, returned_evidence,
};
use crate::service::provider::resolve_target;
use crate::service::reducer::{Event, ReadVerdict};
use crate::service::requests::record_of;
use crate::service::system::{Attached, start_system_proof};
use crate::service::{Cx, invariant};

/// The kind of a reconcile's system proof, by its stored text: the key of its re-proof count.
pub(crate) const RECONCILE: &str = SystemActionKind::Reconcile.name();

/// The change of `request_id`, in `dispatching`, has an unknown outcome (D.7.1, R5-59): the
/// move to `outcome_unknown`, due `RECONCILE_FIRST_READ_DELAY_MS` after this commit. When the
/// account of `effect` is disconnected, the same commit goes on through `reconciling` to
/// `needs_owner_resolution` with the cause `account_disconnected`, and no due time.
pub(crate) fn outcome_unknown(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    effect: &EffectRow,
) -> Result<(), StoreFault> {
    let disconnected = tx
        .read()
        .account(&effect.account_id)?
        .is_some_and(|a| a.state == AccountState::Disconnected);
    if disconnected {
        advance(tx, cx, request_id, Event::Unknown, None, None)?;
        return to_owner(
            tx,
            cx,
            request_id,
            &effect.effect_id,
            ResolutionCause::AccountDisconnected,
        );
    }
    let due = cx.now_ms.saturating_add(RECONCILE_FIRST_READ_DELAY_MS);
    advance(tx, cx, request_id, Event::Unknown, None, Some(due))
}

/// The change waits for the owner (D.7.6): from `outcome_unknown` through `reconciling`, from
/// `reconciling` by one move, to `needs_owner_resolution` with no due time; then its `cause`.
fn to_owner(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    effect_id: &Id,
    cause: ResolutionCause,
) -> Result<(), StoreFault> {
    if record_of(tx, request_id)?.row.request.status.state() == RequestState::OutcomeUnknown {
        advance(tx, cx, request_id, Event::ReconcileDue, None, None)?;
    }
    advance(
        tx,
        cx,
        request_id,
        Event::ReconcileVerdict(ReadVerdict::NeedsOwner),
        None,
        None,
    )?;
    tx.apply(Mutation::ResolutionCauseRecorded {
        effect_id: effect_id.clone(),
        cause,
    })
}

/// Every change of `account_id` in doubt, in `outcome_unknown` or `reconciling`, waits for the
/// owner with the cause `account_disconnected` (D.8.3 step 1): the account may never come back.
/// A change in `dispatching` runs on. The work in memory of each moved change ends after the
/// commit (D.8.3 step 3).
pub(crate) fn owner_takes_reads_of_account(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    account_id: &Id,
) -> Result<(), StoreFault> {
    let in_doubt: Vec<(Id, Id)> = tx
        .read()
        .open_effects()?
        .into_iter()
        .filter(|open| &open.effect.account_id == account_id)
        .map(|open| (open.effect.request_id, open.effect.effect_id))
        .collect();
    for (request_id, effect_id) in in_doubt {
        let state = record_of(tx, &request_id)?.row.request.status.state();
        if !matches!(
            state,
            RequestState::OutcomeUnknown | RequestState::Reconciling
        ) {
            continue;
        }
        to_owner(
            tx,
            cx,
            &request_id,
            &effect_id,
            ResolutionCause::AccountDisconnected,
        )?;
        cx.after.end(request_id);
    }
    Ok(())
}

/// Every change of `account_id` in doubt, in `outcome_unknown` or `reconciling`, is due
/// `RECONCILE_FIRST_READ_DELAY_MS` after this commit (D.7.2): the commit that makes the account
/// `connected` again calls it.
pub(crate) fn reads_due_of_account(
    tx: &mut WriteTx<'_>,
    cx: &Cx<'_>,
    account_id: &Id,
) -> Result<(), StoreFault> {
    let in_doubt: Vec<Id> = tx
        .read()
        .open_effects()?
        .into_iter()
        .filter(|open| &open.effect.account_id == account_id)
        .map(|open| open.effect.request_id)
        .collect();
    for request_id in in_doubt {
        let record = record_of(tx, &request_id)?;
        if !matches!(
            record.row.request.status.state(),
            RequestState::OutcomeUnknown | RequestState::Reconciling
        ) {
            continue;
        }
        tx.apply(Mutation::RequestScheduled {
            request_id,
            due_at_ms: Some(cx.now_ms.saturating_add(RECONCILE_FIRST_READ_DELAY_MS)),
            reproofs: record.reproofs,
        })?;
    }
    Ok(())
}

/// The open effect of the change of `request_id`, in doubt: the effect and the event it targets
/// (the reserved id of a create, the named event of every other tool).
fn open_effect(tx: &WriteTx<'_>, request_id: &Id) -> Result<OpenEffect, StoreFault> {
    tx.read()
        .open_effects()?
        .into_iter()
        .find(|open| &open.effect.request_id == request_id)
        .ok_or(invariant("a change in doubt has its open effect"))
}

/// What the gate of a read decides (R5-61).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadGate {
    /// The account is disconnected: the change waits for the owner with the cause
    /// `account_disconnected`; nothing is read.
    Disconnected,
    /// The account is in another state than connected or is gone, this run cannot carry the
    /// action out, or the rule checker is not a ready Isabelle: no due time; nothing is read.
    Wait,
    /// A read starts.
    Read,
}

/// The gate of a read, in its order (R5-61): the account of the effect, a run that can carry
/// the request's action out, and a ready Isabelle prover. Nothing else is asked: a paused
/// agent, the profile, the calendar's access and its selection do not stop a read.
fn read_gate(
    r: &ReadTx<'_>,
    attached: &Attached,
    record: &RequestRecord,
    effect: &EffectRow,
) -> Result<ReadGate, StoreFault> {
    match r.account(&effect.account_id)?.map(|a| a.state) {
        Some(AccountState::Connected) => {}
        Some(AccountState::Disconnected) => return Ok(ReadGate::Disconnected),
        _ => return Ok(ReadGate::Wait),
    }
    if !carries_out(r, &attached.attachments, &record.row.action)? {
        return Ok(ReadGate::Wait);
    }
    if attached.prover() != Some(ProverKind::Isabelle) || attached.status != ProverStatus::Ready {
        return Ok(ReadGate::Wait);
    }
    Ok(ReadGate::Read)
}

/// The gate for the request, in `outcome_unknown` or `reconciling`, and what it decides, in the
/// commit: the move to the owner; no due time; or, from `outcome_unknown` by `ReconcileDue`, a
/// system proof on `Reconcile` of the effect's calendar and the event the effect targets, which
/// expects `reconciling` (D.7.2, R5-62).
pub(crate) fn read_through_gate(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    attached: &Attached,
) -> Result<ReadGate, StoreFault> {
    let record = record_of(tx, request_id)?;
    let open = open_effect(tx, request_id)?;
    let gate = read_gate(&tx.read(), attached, &record, &open.effect)?;
    match gate {
        ReadGate::Disconnected => to_owner(
            tx,
            cx,
            request_id,
            &open.effect.effect_id,
            ResolutionCause::AccountDisconnected,
        )?,
        ReadGate::Wait => tx.apply(Mutation::RequestScheduled {
            request_id: request_id.clone(),
            due_at_ms: None,
            reproofs: record.reproofs,
        })?,
        ReadGate::Read => {
            if record.row.request.status.state() == RequestState::OutcomeUnknown {
                advance(tx, cx, request_id, Event::ReconcileDue, None, None)?;
            }
            let action = SystemAction::Reconcile {
                calendar: CalendarRef {
                    account_id: open.effect.account_id.clone(),
                    calendar_id: open.effect.calendar_id.clone(),
                },
                event_id: ProviderRef::new(open.event_id)
                    .map_err(|_| invariant("an open effect targets an event id"))?,
            };
            start_system_proof(
                tx,
                cx,
                request_id,
                action,
                RequestState::Reconciling,
                record.reproofs,
            )?;
        }
    }
    Ok(gate)
}

/// Sends the reconcile order an accepted system proof permits, in its commit (D.7.2 step 3,
/// R5-62): the event and the calendar the proof names, the approved action and its revision
/// (`None` for a create), the proof, and the request due at the order's watchdog. The order is
/// numbered and kept in flight after commit, expecting `reconciling`.
pub(crate) fn send_reconcile(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    action: &SystemAction,
    proof: OrderProof,
    attachments: &Attachments,
) -> Result<(), StoreFault> {
    let SystemAction::Reconcile { calendar, event_id } = action else {
        return Err(invariant("a reconcile order rests on a reconcile proof"));
    };
    let record = record_of(tx, request_id)?;
    let effect = tx
        .read()
        .effect_of(request_id)?
        .ok_or(invariant("a change in doubt has its effect"))?;
    let target = resolve_target(&tx.read(), calendar, attachments)?;
    let deadline_ms = u64::try_from(cx.now_ms).unwrap_or(0) + PROVIDER_CALL_MS;
    tx.apply(Mutation::RequestScheduled {
        request_id: request_id.clone(),
        due_at_ms: Some(order_watchdog_ms(deadline_ms)?),
        reproofs: record.reproofs,
    })?;
    let order = ReconcileOrder {
        order_id: 0,
        request_id: request_id.clone(),
        effect_id: effect.effect_id,
        target,
        event_id: event_id.clone(),
        approved_revision: named_event(&record.row.action).map(|n| n.revision.as_str().to_owned()),
        action: record.row.action,
        proof,
        deadline_ms,
    };
    cx.after
        .order(Job::Reconcile(order), RequestState::Reconciling);
    Ok(())
}

/// What a failed read led to, for the memory of the request's reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailedRead {
    /// It was counted: the next read is due.
    Counted,
    /// The reads end: the budget is spent, or the account is not connected, so nothing was
    /// counted.
    Over,
}

/// A failed read of the request in `reconciling`, in the commit that handled the failure
/// (D.7.4, R5-64, R5-65). `due` is the due time of the next read, `None` when the budget is
/// spent. On an account that is not connected the read is not counted: a disconnected one sends
/// the change to the owner with `account_disconnected`, any other state leaves no due time.
/// Otherwise the next read is due at `due`, or the change waits for the owner with
/// `reads_failed`. Nothing is stored of the read itself.
pub(crate) fn read_failed(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    due: Option<i64>,
) -> Result<FailedRead, StoreFault> {
    let record = record_of(tx, request_id)?;
    let effect = tx
        .read()
        .effect_of(request_id)?
        .ok_or(invariant("a change in doubt has its effect"))?;
    let scheduled = |tx: &mut WriteTx<'_>, due_at_ms| {
        tx.apply(Mutation::RequestScheduled {
            request_id: request_id.clone(),
            due_at_ms,
            reproofs: record.reproofs,
        })
    };
    match tx.read().account(&effect.account_id)?.map(|a| a.state) {
        Some(AccountState::Connected) => {}
        Some(AccountState::Disconnected) => {
            to_owner(
                tx,
                cx,
                request_id,
                &effect.effect_id,
                ResolutionCause::AccountDisconnected,
            )?;
            return Ok(FailedRead::Over);
        }
        _ => {
            scheduled(tx, None)?;
            return Ok(FailedRead::Over);
        }
    }
    match due {
        Some(due) => {
            scheduled(tx, Some(due))?;
            Ok(FailedRead::Counted)
        }
        None => {
            to_owner(
                tx,
                cx,
                request_id,
                &effect.effect_id,
                ResolutionCause::ReadsFailed,
            )?;
            Ok(FailedRead::Over)
        }
    }
}

/// What one read-back found, as D.7.3 reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadFound<'a> {
    /// The event exists at `revision`; `matches` is true when it is as approved.
    Event {
        /// Its revision.
        revision: &'a str,
        /// True when it matches the approved action.
        matches: bool,
    },
    /// The event is cancelled.
    Cancelled,
    /// No event has the id.
    NotFound,
}

/// What a read-back leads to (D.7.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReadOutcome {
    /// The change was made as approved: the revision of its event (`None` for a delete) and
    /// whether its attendees were notified.
    Applied {
        /// The event's revision; `None` for a delete.
        revision: Option<String>,
        /// Whether Google was asked to notify the attendees.
        notification: Notification,
    },
    /// The change was not made.
    Absent,
    /// The owner must say what happened, for this cause.
    NeedsOwner(ResolutionCause),
    /// Not yet: the next read is due at this time.
    ReadAgain(i64),
}

/// The verdict of D.7.3 on one read-back of a change by `tool`, the same table as GC's
/// `reconcile::decide`. `approved_revision` is the revision the action names (`None` for a
/// create); `may_notify` is true when the action asked Google to notify someone;
/// `first_not_yet_ms` is the time of the request's first reconcile row, every one of which is a
/// read that found the change not yet made (`None` when there is none); `now_ms` is this read's
/// commit time. A second "not yet" concludes the change is absent only when it comes at least
/// `RECONCILE_SECOND_READ_MS` after the first; otherwise the next read is due then. A delete
/// found at another revision is absent at the first read.
pub(crate) fn verdict(
    tool: ToolName,
    approved_revision: Option<&str>,
    may_notify: bool,
    first_not_yet_ms: Option<i64>,
    found: ReadFound<'_>,
    now_ms: i64,
) -> ReadOutcome {
    let not_yet = || match first_not_yet_ms {
        Some(first) if now_ms >= first.saturating_add(RECONCILE_SECOND_READ_MS) => {
            ReadOutcome::Absent
        }
        Some(first) => ReadOutcome::ReadAgain(first.saturating_add(RECONCILE_SECOND_READ_MS)),
        None => ReadOutcome::ReadAgain(now_ms.saturating_add(RECONCILE_SECOND_READ_MS)),
    };
    let notification = if may_notify {
        Notification::Unknown
    } else {
        Notification::NotRequested
    };
    let at_approved = |revision: &str| approved_revision == Some(revision);
    match (tool, found) {
        (ToolName::ProposeCreate, ReadFound::Event { revision, matches }) => {
            if matches {
                ReadOutcome::Applied {
                    revision: Some(revision.to_owned()),
                    notification: Notification::NotRequested,
                }
            } else {
                ReadOutcome::NeedsOwner(ResolutionCause::CreatedFoundDiffers)
            }
        }
        (ToolName::ProposeCreate, ReadFound::Cancelled) => {
            ReadOutcome::NeedsOwner(ResolutionCause::CreatedFoundCancelled)
        }
        (ToolName::ProposeCreate, ReadFound::NotFound) => not_yet(),
        (ToolName::ProposeDelete, ReadFound::Event { revision, .. }) => {
            if at_approved(revision) {
                not_yet()
            } else {
                // The conditional delete cannot apply to a changed event.
                ReadOutcome::Absent
            }
        }
        (ToolName::ProposeDelete, ReadFound::Cancelled | ReadFound::NotFound) => {
            ReadOutcome::Applied {
                revision: None,
                notification,
            }
        }
        (_, ReadFound::Event { revision, matches }) => {
            if matches {
                ReadOutcome::Applied {
                    revision: Some(revision.to_owned()),
                    notification,
                }
            } else if at_approved(revision) {
                not_yet()
            } else {
                ReadOutcome::NeedsOwner(ResolutionCause::FoundChanged)
            }
        }
        (_, ReadFound::Cancelled | ReadFound::NotFound) => {
            ReadOutcome::NeedsOwner(ResolutionCause::FoundGone)
        }
    }
}

/// True when `action` asked Google to notify someone: its `send_updates` is not `none`. An
/// action with no `send_updates` notifies nobody.
fn may_notify(action: &Action) -> bool {
    let send_updates = match action {
        Action::ProposeUpdate(a) => a.send_updates,
        Action::ProposeInvitation(a) => a.send_updates,
        Action::ProposeResponse(a) => a.send_updates,
        Action::ProposeDelete(a) => a.send_updates,
        _ => return false,
    };
    send_updates != SendUpdates::None
}

/// A read-back the core can keep: the event found with its evidence in canonical form, or no
/// event.
enum Kept {
    /// The event exists at `revision`.
    Found {
        /// Its revision, a provider reference.
        revision: ProviderRef,
        /// True when it matches the approved action.
        matches: bool,
        /// The evidence in canonical form, within `MAX_EVIDENCE_BYTES`.
        content: String,
    },
    /// The event is cancelled.
    Cancelled,
    /// No event has the id.
    NotFound,
}

impl Kept {
    /// What the read-back found, as the verdict reads it.
    fn found(&self) -> ReadFound<'_> {
        match self {
            Kept::Found {
                revision, matches, ..
            } => ReadFound::Event {
                revision: revision.as_str(),
                matches: *matches,
            },
            Kept::Cancelled => ReadFound::Cancelled,
            Kept::NotFound => ReadFound::NotFound,
        }
    }
}

/// The read-back `read_back` of the change of `effect`, which targets `target`, as the core
/// keeps it (D.7.2 step 4, R5-56, R5-57); `None` for a failed read: a `Failed` answer, a
/// revision that is not a provider reference, evidence that is not UTF-8 or past
/// `MAX_EVIDENCE_BYTES` in its two-member form. `view` is read only for a create found with
/// other content, and kept only when it names `target` at the revision found.
fn keep(
    r: &ReadTx<'_>,
    effect: &EffectRow,
    target: &str,
    read_back: ReadBack,
    view: Option<EventView>,
) -> Result<Option<Kept>, StoreFault> {
    match read_back {
        ReadBack::Found {
            revision,
            matches_approved,
            evidence,
        } => {
            let Ok(revision) = ProviderRef::new(revision) else {
                return Ok(None);
            };
            let after = match view {
                Some(view) if effect.tool == ToolName::ProposeCreate && !matches_approved => {
                    after_view(r, effect, target, Some(revision.as_str()), view)?
                }
                _ => None,
            };
            Ok(
                returned_evidence(&evidence, after.as_ref())?.map(|content| Kept::Found {
                    revision,
                    matches: matches_approved,
                    content,
                }),
            )
        }
        ReadBack::Cancelled => Ok(Some(Kept::Cancelled)),
        ReadBack::NotFound => Ok(Some(Kept::NotFound)),
        ReadBack::Failed(_) => Ok(None),
    }
}

/// The evidence id a reconcile row of the event `event_id` of `calendar` found at `revision`
/// names when its content has `digest`: that of the latest found observation of the event when
/// it is a reconcile row at the same revision whose evidence has the same digest; `None`
/// otherwise, and a new row is put. A row written by an observe is never reused (R5-66). Only
/// the latest found observation is read, of any purpose: when an observe row of the event came
/// after an equal reconcile row, a new evidence row is put with the same content. No row ever
/// names evidence of another content.
fn evidence_to_reuse(
    r: &ReadTx<'_>,
    calendar: &CalendarRef,
    event_id: &str,
    revision: &str,
    digest: &Digest,
) -> Result<Option<Id>, StoreFault> {
    let latest = r.latest_found_observation_of_event(calendar, event_id)?;
    let Some(evidence_id) = latest
        .filter(|row| {
            row.purpose == ObservationPurpose::Reconcile
                && row.revision.as_deref() == Some(revision)
        })
        .and_then(|row| row.evidence_id)
    else {
        return Ok(None);
    };
    Ok((r.evidence_digest(&evidence_id)?.as_ref() == Some(digest)).then_some(evidence_id))
}

/// What a read-back's commit did, for the memory of the request's reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadBackDone {
    /// A reconcile row was recorded.
    Recorded,
    /// The read failed.
    Failed(FailedRead),
}

/// The read-back `read_back` of the request in `reconciling`, permitted by the system proof
/// `proof_id`, in its `request.reconcile` commit (D.7.2 step 4, D.7.3, R5-66). A failed read
/// stores nothing and goes as [`read_failed`] says, with `due` the due time of the next read.
/// Otherwise: the evidence of a found event (reused when the latest found reconcile row of the
/// event at the same revision has the same content); the reconcile row, `NotFound` stored as
/// absent; then the verdict. "Applied" records the event with no evidence and moves the
/// request to `applied` and on to `reconciled`; "absent" moves it to `absence_confirmed`; a
/// verdict that waits for the owner moves it to `needs_owner_resolution` and stores its cause;
/// "not yet" makes the next read due.
fn record_read_back(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    proof_id: &Id,
    read_back: ReadBack,
    view: Option<EventView>,
    due: Option<i64>,
) -> Result<ReadBackDone, StoreFault> {
    let record = record_of(tx, request_id)?;
    let open = open_effect(tx, request_id)?;
    let effect = &open.effect;
    let target = open.event_id.as_str();
    let Some(kept) = keep(&tx.read(), effect, target, read_back, view)? else {
        return read_failed(tx, cx, request_id, due).map(ReadBackDone::Failed);
    };
    // Every reconcile row of a request in `reconciling` is a read that found the change not yet
    // made: a read with any other verdict moved the request on.
    let first_not_yet = tx
        .read()
        .observations_of(request_id)?
        .into_iter()
        .filter(|o| o.purpose == ObservationPurpose::Reconcile)
        .map(|o| o.observed_at_ms)
        .min();
    let calendar = CalendarRef {
        account_id: effect.account_id.clone(),
        calendar_id: effect.calendar_id.clone(),
    };
    let (outcome, revision, matches_approved, evidence_id) = match &kept {
        Kept::Found {
            revision,
            matches,
            content,
        } => {
            let digest = evidence_digest(content)?;
            let reused =
                evidence_to_reuse(&tx.read(), &calendar, target, revision.as_str(), &digest)?;
            let evidence_id = match reused {
                Some(evidence_id) => evidence_id,
                None => put_new_evidence(tx, &digest, content)?,
            };
            (
                ObservationOutcome::Found,
                Some(revision.as_str().to_owned()),
                Some(*matches),
                Some(evidence_id),
            )
        }
        Kept::Cancelled => (ObservationOutcome::Cancelled, None, None, None),
        Kept::NotFound => (ObservationOutcome::Absent, None, None, None),
    };
    tx.apply(Mutation::ObservationRecorded {
        observation: ObservationRow {
            observation_id: crate::ids::new_id("observation"),
            request_id: request_id.clone(),
            purpose: ObservationPurpose::Reconcile,
            proof_id: proof_id.clone(),
            account_id: calendar.account_id.clone(),
            calendar_id: calendar.calendar_id.clone(),
            event_id: target.to_owned(),
            outcome,
            revision,
            facts: None,
            matches_approved,
            evidence_id,
            observed_at_ms: cx.now_ms,
        },
    })?;
    let approved = named_event(&record.row.action).map(|n| n.revision);
    let outcome = verdict(
        effect.tool,
        approved.as_ref().map(ProviderRef::as_str),
        may_notify(&record.row.action),
        first_not_yet,
        kept.found(),
        cx.now_ms,
    );
    match outcome {
        ReadOutcome::Applied {
            revision,
            notification,
        } => {
            let event = match revision {
                Some(revision) => Some(EventRef {
                    event_id: ProviderRef::new(target)
                        .map_err(|_| invariant("an open effect targets an event id"))?,
                    revision: ProviderRef::new(revision)
                        .map_err(|_| invariant("a kept revision is a provider reference"))?,
                }),
                None => None,
            };
            tx.apply(Mutation::EffectEventRecorded {
                effect_id: effect.effect_id.clone(),
                event,
                notification,
                evidence_id: None,
                at_ms: cx.now_ms,
            })?;
            advance(
                tx,
                cx,
                request_id,
                Event::ReconcileVerdict(ReadVerdict::Applied),
                None,
                None,
            )?;
            advance(tx, cx, request_id, Event::Settle, None, None)?;
        }
        ReadOutcome::Absent => advance(
            tx,
            cx,
            request_id,
            Event::ReconcileVerdict(ReadVerdict::Absent),
            None,
            None,
        )?,
        ReadOutcome::NeedsOwner(cause) => {
            to_owner(tx, cx, request_id, &effect.effect_id, cause)?;
        }
        ReadOutcome::ReadAgain(due_at_ms) => tx.apply(Mutation::RequestScheduled {
            request_id: request_id.clone(),
            due_at_ms: Some(due_at_ms),
            reproofs: record.reproofs,
        })?,
    }
    Ok(ReadBackDone::Recorded)
}

impl Core {
    /// A provider's answer to a reconcile order (D.5, D.7.2 step 4): matched by its order id
    /// among the reconciles in flight, and the matched order leaves them; an answer that matches
    /// none, or whose request is no longer in the state the order expects, is ignored and not
    /// recorded, and the request's reads are then forgotten when it no longer reads. Otherwise
    /// one `request.reconcile` commit that names the order's system proof: the hint of a
    /// transient failure sets the next read's due time. A recorded row forgets the request's
    /// failed reads and the re-proof count of its read. The account signal is not read.
    pub(crate) fn reconciled(
        &mut self,
        done: ReconcileDone,
        view: Option<EventView>,
    ) -> Result<(), StoreFault> {
        let matched = self
            .orders
            .get(&done.order_id)
            .is_some_and(|o| o.kind == OrderKind::Reconcile);
        if !matched {
            return Ok(());
        }
        let Some(order) = self.orders.remove(&done.order_id) else {
            return Ok(());
        };
        let request_id = order.request_id.clone();
        let state = self
            .store
            .read(|r| r.request(&request_id))?
            .map(|r| r.row.request.status.state());
        if state != Some(order.expects) {
            self.end_read_outside(&request_id, state);
            return Ok(());
        }
        let proof_id = order
            .proof_id
            .clone()
            .ok_or(invariant("a reconcile rests on a system proof"))?;
        let hint = match &done.read_back {
            ReadBack::Failed(ReadFailure::Transient { retry_after_ms }) => *retry_after_ms,
            _ => None,
        };
        let (reads, due) = self.next_read(&request_id, hint);
        let meta = self.meta(
            "request.reconcile",
            Actor::broker(),
            Some(&request_id),
            Some(proof_id.as_str().to_owned()),
        );
        let read_back = done.read_back;
        let recorded = self.commit(meta, |tx, cx| {
            record_read_back(tx, cx, &request_id, &proof_id, read_back, view, due)
        })?;
        match recorded {
            ReadBackDone::Recorded => self.forget_reads(&request_id),
            ReadBackDone::Failed(failed) => self.after_failed_read(&request_id, reads, failed),
        }
        Ok(())
    }

    /// The step of a due request in `outcome_unknown` or `reconciling` that waits for no system
    /// proof and no order of this run: a new read through the gate, in one `request.advance`
    /// commit. The read's re-proof count starts at zero. When the gate starts no read, the
    /// request's failed reads are forgotten.
    pub(in crate::service) fn begin_read(&mut self, request_id: &Id) -> Result<(), StoreFault> {
        self.system_reproofs
            .remove(&(request_id.clone(), RECONCILE));
        let attached = self.attached();
        let meta = self.meta("request.advance", Actor::broker(), Some(request_id), None);
        let gate = self.commit(meta, |tx, cx| {
            read_through_gate(tx, cx, request_id, &attached)
        })?;
        if gate != ReadGate::Read {
            self.forget_reads(request_id);
        }
        Ok(())
    }

    /// The request's failed reads now, and the due time of its next read after one more failed
    /// read with the provider's hint `hint`: `retry_due` of the run's policy with the count of
    /// the failed reads before this one plus 1 and the time of the first; `None` when the budget
    /// is spent.
    pub(in crate::service) fn next_read(
        &self,
        request_id: &Id,
        hint: Option<u64>,
    ) -> (FailedReads, Option<i64>) {
        let now = self.now;
        let reads = self
            .failed_reads
            .get(request_id)
            .copied()
            .unwrap_or(FailedReads {
                failed: 0,
                first_ms: now,
            });
        let due = retry_due(
            &self.settings.retry,
            reads.failed + 1,
            reads.first_ms,
            hint,
            now,
        );
        (reads, due)
    }

    /// Keeps in memory what a failed read led to: one more failed read after `reads`, or none
    /// when the reads are over.
    pub(in crate::service) fn after_failed_read(
        &mut self,
        request_id: &Id,
        reads: FailedReads,
        failed: FailedRead,
    ) {
        match failed {
            FailedRead::Counted => {
                self.failed_reads.insert(
                    request_id.clone(),
                    FailedReads {
                        failed: reads.failed + 1,
                        first_ms: reads.first_ms,
                    },
                );
            }
            FailedRead::Over => self.forget_reads(request_id),
        }
    }

    /// Forgets the request's failed reads and the re-proof count of its read.
    pub(in crate::service) fn forget_reads(&mut self, request_id: &Id) {
        self.failed_reads.remove(request_id);
        self.system_reproofs
            .remove(&(request_id.clone(), RECONCILE));
    }

    /// Forgets the request's reads when `state`, its state now (`None` when it is gone), is not
    /// one that reads (`outcome_unknown` or `reconciling`).
    pub(in crate::service) fn end_read_outside(
        &mut self,
        request_id: &Id,
        state: Option<RequestState>,
    ) {
        let reading = matches!(
            state,
            Some(RequestState::OutcomeUnknown | RequestState::Reconciling)
        );
        if !reading {
            self.forget_reads(request_id);
        }
    }

    /// A reconcile system proof past its deadline (R5-63): a failed read in one `system.proof`
    /// commit. The job has left the jobs in flight.
    pub(in crate::service) fn reconcile_proof_overdue(
        &mut self,
        request_id: &Id,
    ) -> Result<(), StoreFault> {
        let (reads, due) = self.next_read(request_id, None);
        let meta = self.meta("system.proof", Actor::broker(), Some(request_id), None);
        let failed = self.commit(meta, |tx, cx| read_failed(tx, cx, request_id, due))?;
        self.after_failed_read(request_id, reads, failed);
        Ok(())
    }

    /// A reconcile order past its watchdog (D.5, R5-63): a failed read in one
    /// `request.reconcile` commit that names the order's system proof. The order has left the
    /// orders in flight, so a late answer is ignored.
    pub(in crate::service) fn reconcile_overdue(
        &mut self,
        order: &OrderInFlight,
    ) -> Result<(), StoreFault> {
        let request_id = order.request_id.clone();
        let (reads, due) = self.next_read(&request_id, None);
        let causation = order.proof_id.as_ref().map(|p| p.as_str().to_owned());
        let meta = self.meta(
            "request.reconcile",
            Actor::broker(),
            Some(&request_id),
            causation,
        );
        let failed = self.commit(meta, |tx, cx| read_failed(tx, cx, &request_id, due))?;
        self.after_failed_read(&request_id, reads, failed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_795_190_400_000;

    fn event(revision: &str, matches: bool) -> ReadFound<'_> {
        ReadFound::Event { revision, matches }
    }

    fn applied(revision: Option<&str>, notification: Notification) -> ReadOutcome {
        ReadOutcome::Applied {
            revision: revision.map(str::to_owned),
            notification,
        }
    }

    /// D.7.3, the rows of an update, an invitation and a response (GC's `reconcile::decide` is
    /// the same table), for the invitation and the response, which no integration test drives.
    #[test]
    fn an_invitation_and_a_response_follow_the_rows_of_an_update() {
        for tool in [ToolName::ProposeInvitation, ToolName::ProposeResponse] {
            for (may_notify, notification) in [
                (false, Notification::NotRequested),
                (true, Notification::Unknown),
            ] {
                let read = |first: Option<i64>, found: ReadFound<'_>, now: i64| {
                    verdict(tool, Some("5"), may_notify, first, found, now)
                };
                // Found as approved, at the approved revision or another one: applied.
                assert_eq!(
                    read(None, event("6", true), NOW),
                    applied(Some("6"), notification)
                );
                assert_eq!(
                    read(None, event("5", true), NOW),
                    applied(Some("5"), notification)
                );
                // Found at the approved revision, not as approved: not yet, then absent 60 s
                // after the first "not yet", and read again then when it is too early.
                assert_eq!(
                    read(None, event("5", false), NOW),
                    ReadOutcome::ReadAgain(NOW + 60_000)
                );
                assert_eq!(
                    read(Some(NOW), event("5", false), NOW + 60_000),
                    ReadOutcome::Absent
                );
                assert_eq!(
                    read(Some(NOW), event("5", false), NOW + 59_999),
                    ReadOutcome::ReadAgain(NOW + 60_000)
                );
                // Found at another revision, not as approved: the owner, found_changed.
                assert_eq!(
                    read(None, event("7", false), NOW),
                    ReadOutcome::NeedsOwner(ResolutionCause::FoundChanged)
                );
                // Cancelled or not found: the owner, found_gone.
                assert_eq!(
                    read(None, ReadFound::Cancelled, NOW),
                    ReadOutcome::NeedsOwner(ResolutionCause::FoundGone)
                );
                assert_eq!(
                    read(Some(NOW), ReadFound::NotFound, NOW + 60_000),
                    ReadOutcome::NeedsOwner(ResolutionCause::FoundGone)
                );
            }
        }
    }
}
