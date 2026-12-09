//! System proofs (B.11): the proof of an action the broker takes itself. A refresh of a calendar
//! comes before the core observes the event a request names, before its classification and
//! before each fresh permit (D.6.1); a reconcile comes before each read back of a change whose
//! outcome is unknown (D.7.2). The gate that decides whether a refresh starts (R5-13), the job
//! in flight, its result in one `system.proof` commit and its watchdog.

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::common::CalendarAccess;
use fabric_desktop_contracts::owner::{
    AccountState, Mode, ProfileRows, ProofOutcome, ProofPurpose,
};
use fabric_desktop_contracts::scalar::Id;
use fabric_storage::{
    Actor, Mutation, ProverKind, ReadTx, Reproofs, RequestRecord, StoreFault, SystemAction,
    SystemProofRecord, SystemProofRow, UndecidedCause, WriteTx,
};

use crate::broker::{Attachments, Job, MAX_REPROOFS, PROVIDER_CALL_MS};
use crate::ports::{ObserveOrder, OrderProof, ProverStatus, SystemProofDone};
use crate::service::core::{Core, OrderKind, SystemInFlight};
use crate::service::observe::{NamedEvent, fabric_created, named_event};
use crate::service::pipeline::{
    advance, carries_out, order_overdue, order_watchdog_ms, start_proof, stored_cause, undecide,
};
use crate::service::provider::resolve_target;
use crate::service::reconcile::{
    FailedRead, ReadGate, read_failed, read_through_gate, send_reconcile,
};
use crate::service::reducer::Event;
use crate::service::requests::record_of;
use crate::service::{Cx, epochs, facts, invariant};

/// What this run attached and the prover's status now: what the gate reads besides the store.
#[derive(Clone, Debug)]
pub(crate) struct Attached {
    /// The prover and the provider of this run.
    pub(crate) attachments: Attachments,
    /// The prover's status.
    pub(crate) status: ProverStatus,
}

impl Attached {
    /// The prover's kind; `None` when no prover is attached.
    pub(crate) fn prover(&self) -> Option<ProverKind> {
        self.attachments.prover.as_ref().map(|p| p.kind)
    }
}

/// What the gate decides for a request whose action names an event (R5-13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// A system proof on `Refresh { calendar }` starts; its permit sends the observe.
    Observe,
    /// No system proof and no observe: the request's own proof starts at once.
    ProveNow,
    /// The Isabelle prover is not ready: the request is handled as a system proof that does not
    /// permit, with this cause.
    NotReady(UndecidedCause),
}

/// True when the profile `profile` blocks the row of `action` as D.6.1 reads it, from facts
/// that need no event: `respond_to_invitation` for a response, `send_or_change_invitations`
/// for an invitation, both edit rows for an update. A delete's row always asks.
#[must_use]
pub(crate) fn row_blocks(profile: &ProfileRows, action: &Action) -> bool {
    match action {
        Action::ProposeResponse(_) => profile.respond_to_invitation == Mode::Block,
        Action::ProposeInvitation(_) => profile.send_or_change_invitations == Mode::Block,
        Action::ProposeUpdate(_) => {
            profile.edit_fabric_created_event == Mode::Block
                && profile.edit_preexisting_event == Mode::Block
        }
        _ => false,
    }
}

/// True when the request's agent is paused or the profile in force blocks its action's row
/// (D.6.1): then no event is observed for it.
pub(crate) fn held_back(r: &ReadTx<'_>, record: &RequestRecord) -> Result<bool, StoreFault> {
    let paused = r
        .agent(&record.row.request.agent_id)?
        .is_none_or(|a| a.paused);
    Ok(paused || row_blocks(&r.active_profile()?.2, &record.row.action))
}

/// The gate of R5-13, in its order: the checks of D.6.1 (the agent not paused, the row not
/// blocked, the calendar writable), the account connected and the calendar selected, a
/// provider that can carry out an order on the account, an Isabelle prover, and its status.
pub(crate) fn gate(
    r: &ReadTx<'_>,
    attached: &Attached,
    record: &RequestRecord,
    named: &NamedEvent,
) -> Result<Gate, StoreFault> {
    if held_back(r, record)? {
        return Ok(Gate::ProveNow);
    }
    let Some(account) = r.account(&named.calendar.account_id)? else {
        return Ok(Gate::ProveNow);
    };
    let calendar = account
        .calendars
        .iter()
        .find(|c| c.calendar_id == named.calendar.calendar_id);
    let writable = calendar
        .is_some_and(|c| matches!(c.access, CalendarAccess::Owner | CalendarAccess::Writer));
    if !writable {
        return Ok(Gate::ProveNow);
    }
    if account.state != AccountState::Connected || !calendar.is_some_and(|c| c.selected) {
        return Ok(Gate::ProveNow);
    }
    if !carries_out(r, &attached.attachments, &record.row.action)? {
        return Ok(Gate::ProveNow);
    }
    if attached.prover() != Some(ProverKind::Isabelle) {
        return Ok(Gate::ProveNow);
    }
    Ok(match attached.status {
        ProverStatus::Ready => Gate::Observe,
        ProverStatus::Starting => Gate::NotReady(UndecidedCause::ProverStarting),
        ProverStatus::Unavailable(_) => Gate::NotReady(UndecidedCause::ProverNotRunning),
    })
}

/// The request, in `validating` or `proving_fresh_permit`, goes on to the observation of the
/// event its action names, through the gate: a system proof starts and the request stays where
/// it is; or its own proof starts at once; or it is handled as a system proof that does not
/// permit.
pub(crate) fn begin_observe(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    attached: &Attached,
) -> Result<(), StoreFault> {
    let record = record_of(tx, request_id)?;
    observe_through_gate(tx, cx, &record, attached)
}

/// The fresh-permit proof of a request in `proving_fresh_permit`, with the re-proof counts
/// `reproofs` (D.6.1): a request whose action names an event is observed first, through the
/// gate; any other request's proof starts at once.
pub(crate) fn begin_fresh_permit(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    attached: &Attached,
    reproofs: Reproofs,
) -> Result<(), StoreFault> {
    let record = RequestRecord {
        reproofs,
        ..record_of(tx, request_id)?
    };
    if named_event(&record.row.action).is_some() {
        observe_through_gate(tx, cx, &record, attached)
    } else {
        start_proof(
            tx,
            cx,
            request_id,
            ProofPurpose::FreshPermit,
            attached.prover(),
            reproofs,
        )
    }
}

/// The gate for `record`, whose re-proof counts are the ones the request keeps, and what it
/// decides.
fn observe_through_gate(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    record: &RequestRecord,
    attached: &Attached,
) -> Result<(), StoreFault> {
    let named =
        named_event(&record.row.action).ok_or(invariant("an observed request names an event"))?;
    match gate(&tx.read(), attached, record, &named)? {
        Gate::Observe => start_system_proof(
            tx,
            cx,
            &record.row.request.request_id,
            SystemAction::Refresh {
                calendar: named.calendar.clone(),
            },
            record.row.request.status.state(),
            record.reproofs,
        ),
        Gate::ProveNow => prove_now(tx, cx, record, attached.prover()),
        Gate::NotReady(cause) => does_not_permit(tx, cx, &record.row.request.request_id, cause),
    }
}

/// The request's own proof starts at once, with the facts of its stored observation: the
/// classification from `validating`, the fresh permit in `proving_fresh_permit`.
pub(crate) fn prove_now(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    record: &RequestRecord,
    prover: Option<ProverKind>,
) -> Result<(), StoreFault> {
    let request_id = &record.row.request.request_id;
    match record.row.request.status.state() {
        RequestState::Validating => {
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
        RequestState::ProvingFreshPermit => start_proof(
            tx,
            cx,
            request_id,
            ProofPurpose::FreshPermit,
            prover,
            record.reproofs,
        ),
        _ => Err(invariant(
            "a request is observed in validating or a fresh permit",
        )),
    }
}

/// D.6.3's row "the system proof does not permit": `undecided` with `cause`. From `validating`,
/// which has no edge to `undecided`, the request first passes its argument checks to
/// `proving_classification` in the same commit.
pub(crate) fn does_not_permit(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    cause: UndecidedCause,
) -> Result<(), StoreFault> {
    if record_of(tx, request_id)?.row.request.status.state() == RequestState::Validating {
        advance(
            tx,
            cx,
            request_id,
            Event::Checked { valid: true },
            None,
            None,
        )?;
    }
    undecide(tx, cx, request_id, cause)
}

/// Starts a system proof on `action` for the request, which is in `expects`, the state a result
/// must find it in: the facts are read here, the request is due at the job's deadline plus 1
/// with its re-proof counts `reproofs`, and the job is handed out after commit.
pub(crate) fn start_system_proof(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    action: SystemAction,
    expects: RequestState,
    reproofs: Reproofs,
) -> Result<(), StoreFault> {
    let job = facts::system_proof_job(
        &tx.read(),
        cx.now_ms,
        action,
        Some(request_id.clone()),
        Some(expects),
    )?;
    let deadline = i64::try_from(job.deadline_ms).map_err(|_| invariant("a deadline fits"))?;
    tx.apply(Mutation::RequestScheduled {
        request_id: request_id.clone(),
        due_at_ms: Some(deadline + 1),
        reproofs,
    })?;
    cx.after.job(Job::ProveSystem(job));
    Ok(())
}

/// How a matched system proof result is handled (B.11.3, R5-11, R5-36).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::service) enum Verdict {
    /// No report: nothing is recorded; undecided with the cause the prover stated.
    NoReport,
    /// A report bound to another digest, handled as no report: nothing is recorded; undecided
    /// with the cause of a report bound to another job.
    Unbound,
    /// Recorded; another prover kind, or a `Block` or `NeedApproval`: refused.
    Refused,
    /// Recorded; an undecided verdict: undecided with the cause the prover stated.
    Undecided,
    /// Recorded; a permit whose fence changed: a new system proof for the same need.
    FenceChanged,
    /// Recorded; a permit whose fence changed after the re-proofs are spent: refused.
    Spent,
    /// Recorded; the order follows in the same commit.
    Accepted,
}

impl Verdict {
    /// True when the result's report is recorded.
    pub(in crate::service) fn recorded(self) -> bool {
        !matches!(self, Verdict::NoReport | Verdict::Unbound)
    }
}

/// Judges a matched result in one read (R5-11): the report and its digest first, then the
/// prover's kind, the outcome and the fence, which names no event revision.
pub(in crate::service) fn judge_system(
    r: &ReadTx<'_>,
    job: &SystemInFlight,
    done: &SystemProofDone,
    kind: Option<ProverKind>,
) -> Result<Verdict, StoreFault> {
    if done.proof_id.is_none() {
        return Ok(Verdict::NoReport);
    }
    if done.action_digest.as_ref() != Some(&job.action_digest) {
        return Ok(Verdict::Unbound);
    }
    if kind != Some(ProverKind::Isabelle) {
        return Ok(Verdict::Refused);
    }
    match done.outcome {
        ProofOutcome::Permit => {}
        ProofOutcome::Undecided => return Ok(Verdict::Undecided),
        ProofOutcome::Block | ProofOutcome::NeedApproval => return Ok(Verdict::Refused),
    }
    let now = epochs::fence_now(r.counters()?, None);
    if !epochs::fence_holds(&job.fence, &now) {
        return Ok(Verdict::FenceChanged);
    }
    Ok(Verdict::Accepted)
}

/// The cause a served request is undecided with when its system proof does not permit
/// (R5-36): with no report, an unbound report or an undecided verdict, the cause an agent proof
/// gets for the same result; `observation_failed` when Isabelle decided and did not permit,
/// when the re-proofs are spent, or when the result is of another prover kind.
fn refusal_cause(
    verdict: Verdict,
    done: &SystemProofDone,
    kind: Option<ProverKind>,
) -> UndecidedCause {
    if kind != Some(ProverKind::Isabelle) {
        return UndecidedCause::ObservationFailed;
    }
    match verdict {
        Verdict::NoReport => done.cause.map_or(UndecidedCause::NotStated, stored_cause),
        Verdict::Unbound => UndecidedCause::ReportUnusable,
        Verdict::Undecided => done
            .cause
            .map_or(UndecidedCause::CheckNotDecided, stored_cause),
        Verdict::Refused | Verdict::Spent | Verdict::FenceChanged | Verdict::Accepted => {
            UndecidedCause::ObservationFailed
        }
    }
}

/// The account a system action reads.
fn account_of(action: &SystemAction) -> &Id {
    match action {
        SystemAction::Refresh { calendar } | SystemAction::Reconcile { calendar, .. } => {
            &calendar.account_id
        }
        SystemAction::ListCalendars { account_id } => account_id,
    }
}

/// Files the report of a system proof in `system_proofs`, with the job's digest.
pub(in crate::service) fn record_system_proof(
    tx: &mut WriteTx<'_>,
    cx: &Cx<'_>,
    job: &SystemInFlight,
    done: &SystemProofDone,
    proof_id: Id,
    kind: ProverKind,
) -> Result<(), StoreFault> {
    tx.apply(Mutation::SystemProofRecorded {
        proof: SystemProofRow {
            proof_id,
            action_kind: job.action.kind(),
            account_id: account_of(&job.action).clone(),
            serves_request_id: job.serves.clone(),
            action_digest: job.action_digest.clone(),
            prover_kind: kind,
            record: SystemProofRecord {
                action: job.action.clone(),
                outcome: done.outcome,
                failing_rule: done.failing_rule.clone(),
                fence: job.fence.clone(),
                undecided_reason: done.undecided_reason.clone(),
                check_theory_text: done.check_theory_text.clone(),
            },
            recorded_at_ms: cx.now_ms,
        },
    })
}

/// Sends the observe order an accepted system proof permits, in its commit: the named event of
/// the request's action on the calendar's target, DD12's mark, the proof, and the request due
/// at the order's watchdog. The order is numbered and kept in flight after commit.
fn send_observe(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    job: &SystemInFlight,
    proof_id: Id,
    attachments: &Attachments,
) -> Result<(), StoreFault> {
    let record = record_of(tx, request_id)?;
    let named =
        named_event(&record.row.action).ok_or(invariant("an observed request names an event"))?;
    let target = resolve_target(&tx.read(), &named.calendar, attachments)?;
    let fabric_created = fabric_created(&tx.read(), &named.calendar, named.event_id.as_str())?;
    let deadline_ms = u64::try_from(cx.now_ms).unwrap_or(0) + PROVIDER_CALL_MS;
    tx.apply(Mutation::RequestScheduled {
        request_id: request_id.clone(),
        due_at_ms: Some(order_watchdog_ms(deadline_ms)?),
        reproofs: record.reproofs,
    })?;
    let order = ObserveOrder {
        order_id: 0,
        request_id: request_id.clone(),
        target,
        event_id: named.event_id,
        fabric_created,
        proof: OrderProof::System {
            proof_id,
            action_digest: job.action_digest.clone(),
        },
        deadline_ms,
    };
    cx.after
        .order(Job::Observe(order), record.row.request.status.state());
    Ok(())
}

impl Core {
    /// What this run attached and the prover's status now.
    pub(in crate::service) fn attached(&self) -> Attached {
        Attached {
            attachments: self.attachments.clone(),
            status: self.prover_health,
        }
    }

    /// A prover's result for a system job (B.11.3): one `system.proof` commit. A result whose
    /// job is not in flight, or whose request is no longer in the state the job expects, is
    /// ignored and not recorded. Every other result with a report is recorded. For a refresh,
    /// an accepted permit sends the observe in the same commit; a permit whose fence changed
    /// starts a new system proof through the gate, at most `MAX_REPROOFS` times per request
    /// and kind in this run; every other result is handled as a system proof that does not
    /// permit, with the cause of [`refusal_cause`]. A reconcile goes on as `reconcile_proved`
    /// says, and a list's proof, which serves no request, as `list_proved` says.
    pub(crate) fn system_proof_done(&mut self, done: SystemProofDone) -> Result<(), StoreFault> {
        let Some(job) = self.system_in_flight.remove(&done.job_id) else {
            return Ok(());
        };
        if job.serves.is_none() && matches!(job.action, SystemAction::ListCalendars { .. }) {
            return self.list_proved(&job, &done);
        }
        let (Some(request_id), Some(expects)) = (job.serves.clone(), job.expects) else {
            return Ok(());
        };
        let kind = self.prover_kind();
        let judged = self.store.read(|r| {
            let state = r
                .request(&request_id)?
                .map(|q| q.row.request.status.state());
            if state != Some(expects) {
                return Ok(Err(state));
            }
            judge_system(r, &job, &done, kind).map(Ok)
        })?;
        let verdict = match judged {
            Ok(verdict) => verdict,
            Err(state) => {
                self.end_observe_outside(&request_id, state);
                self.end_read_outside(&request_id, state);
                return Ok(());
            }
        };
        let verdict = if verdict == Verdict::FenceChanged {
            let count = self
                .system_reproofs
                .entry((request_id.clone(), job.action.kind().name()))
                .or_insert(0);
            if *count < MAX_REPROOFS {
                *count += 1;
                Verdict::FenceChanged
            } else {
                Verdict::Spent
            }
        } else {
            verdict
        };
        let report = match (&done.proof_id, kind) {
            (Some(proof_id), Some(kind)) if verdict.recorded() => Some((proof_id.clone(), kind)),
            _ => None,
        };
        if matches!(job.action, SystemAction::Reconcile { .. }) {
            return self.reconcile_proved(&request_id, &job, &done, verdict, report);
        }
        if !matches!(verdict, Verdict::Accepted | Verdict::FenceChanged) {
            self.observe_tries.remove(&request_id);
        }
        let cause = refusal_cause(verdict, &done, kind);
        let attached = self.attached();
        let causation = report.as_ref().map(|(p, _)| p.as_str().to_owned());
        let meta = self.meta(
            "system.proof",
            Actor::broker(),
            Some(&request_id),
            causation,
        );
        self.commit(meta, |tx, cx| {
            if let Some((proof_id, kind)) = report.clone() {
                record_system_proof(tx, cx, &job, &done, proof_id, kind)?;
            }
            match (verdict, report) {
                (Verdict::Accepted, Some((proof_id, _))) => {
                    send_observe(tx, cx, &request_id, &job, proof_id, &attached.attachments)
                }
                (Verdict::FenceChanged, _) => begin_observe(tx, cx, &request_id, &attached),
                _ => does_not_permit(tx, cx, &request_id, cause),
            }
        })?;
        if verdict == Verdict::FenceChanged {
            // The gate may have started no new system proof: then the need is over.
            self.end_observe_unless_proving_system(&request_id);
        }
        Ok(())
    }

    /// The result of a reconcile's system proof, matched and judged, in one `system.proof`
    /// commit that records its report when it has one (D.7.2, R5-62, R5-63). An accepted permit
    /// sends the reconcile order; a permit whose fence changed goes through the gate of a read
    /// again, at most `MAX_REPROOFS` times for this read; every other result, the spent
    /// re-proofs among them, is a failed read. No result moves the request to `undecided`.
    fn reconcile_proved(
        &mut self,
        request_id: &Id,
        job: &SystemInFlight,
        done: &SystemProofDone,
        verdict: Verdict,
        report: Option<(Id, ProverKind)>,
    ) -> Result<(), StoreFault> {
        let (reads, due) = self.next_read(request_id, None);
        let attached = self.attached();
        let causation = report.as_ref().map(|(p, _)| p.as_str().to_owned());
        let meta = self.meta("system.proof", Actor::broker(), Some(request_id), causation);
        let after = self.commit(meta, |tx, cx| {
            if let Some((proof_id, kind)) = report.clone() {
                record_system_proof(tx, cx, job, done, proof_id, kind)?;
            }
            match (verdict, report) {
                (Verdict::Accepted, Some((proof_id, _))) => {
                    let proof = OrderProof::System {
                        proof_id,
                        action_digest: job.action_digest.clone(),
                    };
                    send_reconcile(
                        tx,
                        cx,
                        request_id,
                        &job.action,
                        proof,
                        &attached.attachments,
                    )?;
                    Ok(None)
                }
                (Verdict::FenceChanged, _) => {
                    let gate = read_through_gate(tx, cx, request_id, &attached)?;
                    Ok((gate != ReadGate::Read).then_some(FailedRead::Over))
                }
                _ => read_failed(tx, cx, request_id, due).map(Some),
            }
        })?;
        if let Some(failed) = after {
            self.after_failed_read(request_id, reads, failed);
        }
        Ok(())
    }

    /// The step of a due request in `validating`, a proving state, `outcome_unknown` or
    /// `reconciling` that waits for a system proof, an observe or a reconcile of this run
    /// (R5-30, R5-62); `false` when it waits for none. A refresh past its deadline ends by its
    /// watchdog in a `system.proof` commit, as a system proof that does not permit with the
    /// cause `deadline_passed` (R5-14, R5-36); a reconcile's system proof past its deadline is a
    /// failed read in a `system.proof` commit. An observe past its watchdog ends as a transient
    /// failure in a `provider.observation` commit (D.5); a reconcile past its watchdog is a
    /// failed read in a `request.reconcile` commit (R5-63). Before that, the request is made due
    /// again at the watchdog. A job or an order whose request left the state it expects is
    /// forgotten, and so are the request's observe tries when it no longer observes and its
    /// reads when it no longer reads.
    pub(in crate::service) fn step_waiting(
        &mut self,
        record: &RequestRecord,
    ) -> Result<bool, StoreFault> {
        let request_id = record.row.request.request_id.clone();
        let state = record.row.request.status.state();
        let now = self.now;
        let job = self
            .system_in_flight
            .iter()
            .find(|(_, j)| j.serves.as_ref() == Some(&request_id))
            .map(|(job_id, j)| {
                let reconcile = matches!(j.action, SystemAction::Reconcile { .. });
                (*job_id, j.expects, j.deadline_ms, reconcile)
            });
        if let Some((job_id, expects, deadline, reconcile)) = job {
            if expects != Some(state) {
                self.system_in_flight.remove(&job_id);
                self.end_observe_outside(&request_id, Some(state));
                self.end_read_outside(&request_id, Some(state));
            } else if now > deadline && reconcile {
                // The watchdog: a failed read; a late result is then ignored by its job id.
                self.system_in_flight.remove(&job_id);
                self.reconcile_proof_overdue(&request_id)?;
                return Ok(true);
            } else if now > deadline {
                // The watchdog: undecided with the cause an agent proof's watchdog gives.
                self.system_in_flight.remove(&job_id);
                self.observe_tries.remove(&request_id);
                let meta = self.meta("system.proof", Actor::broker(), Some(&request_id), None);
                self.commit(meta, |tx, cx| {
                    does_not_permit(tx, cx, &request_id, UndecidedCause::DeadlinePassed)
                })?;
                return Ok(true);
            } else {
                self.reschedule(record, deadline + 1)?;
                return Ok(true);
            }
        }
        let order = self
            .orders
            .iter()
            .find(|(_, o)| {
                matches!(o.kind, OrderKind::Observe | OrderKind::Reconcile)
                    && o.request_id == request_id
            })
            .map(|(order_id, o)| (*order_id, o.expects, o.deadline_ms));
        if let Some((order_id, expects, deadline)) = order {
            if expects != state {
                self.orders.remove(&order_id);
                self.end_observe_outside(&request_id, Some(state));
                self.end_read_outside(&request_id, Some(state));
            } else if order_overdue(deadline, u64::try_from(now).unwrap_or(0)) {
                // The watchdog: a late answer is then ignored by its order id.
                let order = self
                    .orders
                    .remove(&order_id)
                    .ok_or(invariant("the order is in flight"))?;
                if order.kind == OrderKind::Reconcile {
                    self.reconcile_overdue(&order)?;
                    return Ok(true);
                }
                self.settle_observe(
                    &order,
                    record.clone(),
                    crate::ports::ObserveAnswer::Failed(crate::ports::ReadFailure::Transient {
                        retry_after_ms: None,
                    }),
                )?;
                return Ok(true);
            } else {
                self.reschedule(record, order_watchdog_ms(deadline)?)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Forgets the observe tries of the request unless a system proof serves it now: when the
    /// gate started none, its observe need is over.
    pub(in crate::service) fn end_observe_unless_proving_system(&mut self, request_id: &Id) {
        let proving = self
            .system_in_flight
            .values()
            .any(|j| j.serves.as_ref() == Some(request_id));
        if !proving {
            self.observe_tries.remove(request_id);
        }
    }

    /// Forgets the observe tries of the request when `state`, its state now (`None` when it is
    /// gone), is not one that observes (`validating` or `proving_fresh_permit`): the need the
    /// tries counted is over. A request in one of those states keeps the tries of its need.
    pub(in crate::service) fn end_observe_outside(
        &mut self,
        request_id: &Id,
        state: Option<RequestState>,
    ) {
        let observing = matches!(
            state,
            Some(RequestState::Validating | RequestState::ProvingFreshPermit)
        );
        if !observing {
            self.observe_tries.remove(request_id);
        }
    }

    /// Makes the request due again at `due_ms`, in one `request.advance` commit.
    fn reschedule(&mut self, record: &RequestRecord, due_ms: i64) -> Result<(), StoreFault> {
        let request_id = record.row.request.request_id.clone();
        let reproofs = record.reproofs;
        let meta = self.meta("request.advance", Actor::broker(), Some(&request_id), None);
        self.commit(meta, |tx, _| {
            tx.apply(Mutation::RequestScheduled {
                request_id: request_id.clone(),
                due_at_ms: Some(due_ms),
                reproofs,
            })
        })
    }
}
