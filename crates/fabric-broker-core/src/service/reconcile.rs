//! Reconciliation (D.7): a change whose outcome is unknown is read back, each read under a
//! system proof of its own. The due time of an unknown outcome (D.7.1), the gate of a read
//! (R5-61), the read's system proof and its order (D.7.2), and the failed reads with their
//! budget (D.7.4, R5-63 to R5-65).

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::common::CalendarRef;
use fabric_desktop_contracts::owner::AccountState;
use fabric_desktop_contracts::scalar::{Id, ProviderRef};
use fabric_storage::{
    Actor, EffectRow, Mutation, ProverKind, ReadTx, RequestRecord, ResolutionCause, StoreFault,
    SystemAction, SystemActionKind, WriteTx,
};

use crate::broker::{Attachments, Job, PROVIDER_CALL_MS, RECONCILE_FIRST_READ_DELAY_MS};
use crate::ports::{OrderProof, ProverStatus, ReconcileOrder};
use crate::service::core::{Core, FailedReads, OrderInFlight};
use crate::service::observe::named_event;
use crate::service::pipeline::{advance, carries_out, order_watchdog_ms, retry_due};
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
    let open = tx
        .read()
        .open_effects()?
        .into_iter()
        .find(|open| &open.effect.request_id == request_id)
        .ok_or(invariant("a change in doubt has its open effect"))?;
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

impl Core {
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
