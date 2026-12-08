//! The observation before a proof (D.6, DD4): the event a request's action names, the answer
//! to its observe order in one `provider.observation` commit, and what the answer leads to in
//! `validating` and in `proving_fresh_permit` (D.6.3).

use fabric_desktop_contracts::agent::{Action, ResponseTarget};
use fabric_desktop_contracts::common::{CalendarRef, FailureCode};
use fabric_desktop_contracts::owner::{Failure, LifecycleStatus};
use fabric_desktop_contracts::scalar::{
    Digest, Explanation, Id, OffsetDateTime, ProviderRef, Timestamp,
};
use fabric_desktop_contracts::{RequestState, canonical};
use fabric_storage::{
    Actor, MAX_EVIDENCE_BYTES, Mutation, ObservationOutcome, ObservationPurpose, ObservationRow,
    ObservedEvent, ReadTx, RequestRecord, StoreFault, UndecidedCause, WriteTx,
};

use crate::broker::{FRESH_CREATE_ABSENT_MS, MAX_BEFORE_VIEW_BYTES};
use crate::ports::{ObserveAnswer, ObserveDone, ReadFailure};
use crate::service::core::{Core, ObserveTries, OrderInFlight, OrderKind};
use crate::service::pipeline::{advance, retry_due, undecide};
use crate::service::reducer::Event;
use crate::service::system::{Attached, held_back, prove_now};
use crate::service::{Cx, invariant};

/// The explanation of a request whose event changed since the revision it names.
const REVISION_CONFLICT: &str =
    "The event changed since the revision this request names. Nothing was changed.";
/// The explanation of a request whose observe failed for a passing reason too often.
const RETRIES_SPENT: &str =
    "The calendar could not be read to look at the event. Nothing was changed.";
/// The explanation of a request whose observe the calendar refused.
const READ_REFUSED: &str = "The calendar refused to show the event. Nothing was changed.";
/// The explanation of a request whose event is gone.
const NO_SUCH_EVENT: &str = "There is no such event.";
/// The explanation of a request whose event is past the bounds of an observation's evidence.
const TOO_LARGE: &str = "Google's copy of this event is too large for Fabric to keep a record \
     of. Nothing was changed. Make this change in Google Calendar.";

/// The event a request's action names (D.6.1): an update, an invitation, a response or a
/// delete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NamedEvent {
    /// The calendar of the event, with its account.
    pub(crate) calendar: CalendarRef,
    /// The event; for a response to an occurrence, the occurrence's instance.
    pub(crate) event_id: ProviderRef,
    /// The revision the action was written against.
    pub(crate) revision: ProviderRef,
    /// The original start of the occurrence a response names; `None` for any other target.
    pub(crate) original_start: Option<OffsetDateTime>,
}

/// The event `action` names; `None` for an action that names no event.
#[must_use]
pub(crate) fn named_event(action: &Action) -> Option<NamedEvent> {
    let named = |account_id: &Id, calendar_id: &Id, event_id: &ProviderRef, revision| NamedEvent {
        calendar: CalendarRef {
            account_id: account_id.clone(),
            calendar_id: calendar_id.clone(),
        },
        event_id: event_id.clone(),
        revision,
        original_start: None,
    };
    match action {
        Action::ProposeUpdate(a) => Some(named(
            &a.account_id,
            &a.calendar_id,
            &a.event.event_id,
            a.event.revision.clone(),
        )),
        Action::ProposeInvitation(a) => Some(named(
            &a.account_id,
            &a.calendar_id,
            &a.event.event_id,
            a.event.revision.clone(),
        )),
        Action::ProposeDelete(a) => Some(named(
            &a.account_id,
            &a.calendar_id,
            &a.event.event_id,
            a.event.revision.clone(),
        )),
        Action::ProposeResponse(a) => Some(match &a.target {
            ResponseTarget::Event(e) => named(
                &a.account_id,
                &a.calendar_id,
                &e.event_id,
                e.revision.clone(),
            ),
            ResponseTarget::Occurrence(o) => NamedEvent {
                original_start: Some(o.original_start_time.date_time.clone()),
                ..named(
                    &a.account_id,
                    &a.calendar_id,
                    &o.instance_id,
                    o.revision.clone(),
                )
            },
        }),
        Action::CalendarList(_)
        | Action::CalendarAvailability(_)
        | Action::CalendarRead(_)
        | Action::ProposeCreate(_)
        | Action::RequestResult(_) => None,
    }
}

/// The instant of `time` (`YYYY-MM-DDTHH:MM:SS±HH:MM`) in milliseconds since 1970; `None`
/// when it names no instant.
#[must_use]
pub(crate) fn offset_millis(time: &OffsetDateTime) -> Option<i64> {
    let text = time.as_str();
    let local = text.get(..19)?;
    let offset = text.get(19..)?;
    let utc = Timestamp::new(format!("{local}.000Z"))
        .ok()?
        .unix_millis()?;
    let sign = match offset.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hours: i64 = offset.get(1..3)?.parse().ok()?;
    let minutes: i64 = offset.get(4..6)?.parse().ok()?;
    Some(utc - sign * (hours * 3_600_000 + minutes * 60_000))
}

/// True when the found event is the one the action names at the revision it names: for a
/// response to an occurrence, also at the original start it names (D.6.3, W05 CD-Q05b).
fn at_named_revision(named: &NamedEvent, observed: &ObservedEvent) -> bool {
    observed.revision == named.revision.as_str()
        && named.original_start.as_ref().is_none_or(|start| {
            offset_millis(start).is_some_and(|ms| observed.occurrence_start_ms == Some(ms))
        })
}

/// DD12: true when Fabric created the event, read from the store: a create in the calendar
/// reserved its id and its request reached `applied`, `reconciled`, `resolved_as_applied`,
/// `absence_confirmed` or `resolved_as_absent`.
pub(crate) fn fabric_created(
    r: &ReadTx<'_>,
    calendar: &CalendarRef,
    event_id: &str,
) -> Result<bool, StoreFault> {
    let Some(request_id) = r.created_event(calendar, event_id)? else {
        return Ok(false);
    };
    created_by(r, &request_id)
}

/// DD12's state test: true when `request_id`, a create that reserved an event id, reached
/// `applied`, `reconciled`, `resolved_as_applied`, `absence_confirmed` or `resolved_as_absent`.
pub(crate) fn created_by(r: &ReadTx<'_>, request_id: &Id) -> Result<bool, StoreFault> {
    Ok(r.request(request_id)?.is_some_and(|q| {
        matches!(
            q.row.request.status.state(),
            RequestState::Applied
                | RequestState::Reconciled
                | RequestState::ResolvedAsApplied
                | RequestState::AbsenceConfirmed
                | RequestState::ResolvedAsAbsent
        )
    }))
}

/// True when the event is one DD12 calls Fabric-created whose create request is in `applied` or
/// `reconciled` and moved there less than `FRESH_CREATE_ABSENT_MS` before `now_ms`: the
/// provider may still answer that it is absent (D.6.3, R5-27).
fn fresh_create(
    r: &ReadTx<'_>,
    calendar: &CalendarRef,
    event_id: &str,
    now_ms: i64,
) -> Result<bool, StoreFault> {
    let Some(request_id) = r.created_event(calendar, event_id)? else {
        return Ok(false);
    };
    Ok(r.request(&request_id)?.is_some_and(|q| {
        matches!(
            q.row.request.status.state(),
            RequestState::Applied | RequestState::Reconciled
        ) && q
            .row
            .request
            .updated_at
            .unix_millis()
            .is_some_and(|moved| now_ms.saturating_sub(moved) < FRESH_CREATE_ABSENT_MS)
    }))
}

/// The digest of evidence `content` in canonical form: `sha256:` and its SHA-256 in hex.
pub(crate) fn evidence_digest(content: &str) -> Result<Digest, StoreFault> {
    Digest::new(format!(
        "sha256:{}",
        fabric_desktop_contracts::digest::sha256_hex(content)
    ))
    .map_err(|_| invariant("a SHA-256 is a digest"))
}

/// Puts `content`, whose digest is `digest`, as a new evidence row; returns its new id.
pub(crate) fn put_new_evidence(
    tx: &mut WriteTx<'_>,
    digest: &Digest,
    content: &str,
) -> Result<Id, StoreFault> {
    let evidence_id = crate::ids::new_id("evidence");
    tx.put_evidence(&evidence_id, digest, content.as_bytes())?;
    Ok(evidence_id)
}

/// The evidence id an observation of `named` found at `revision` names when its content has
/// `digest`: that of the latest found observation of the same event at the same revision whose
/// evidence has the same digest; `None` when there is none, and a new row is put (D.6.2,
/// R5-25).
fn evidence_to_reuse(
    r: &ReadTx<'_>,
    named: &NamedEvent,
    revision: &str,
    digest: &Digest,
) -> Result<Option<Id>, StoreFault> {
    let latest = r.latest_found_observation_of_event(&named.calendar, named.event_id.as_str())?;
    let Some(evidence_id) = latest
        .filter(|row| row.revision.as_deref() == Some(revision))
        .and_then(|row| row.evidence_id)
    else {
        return Ok(None);
    };
    Ok((r.evidence_digest(&evidence_id)?.as_ref() == Some(digest)).then_some(evidence_id))
}

/// What an observe answer led to, for the tries kept in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settled {
    /// The request's proof started, or the request ended: the need is over.
    Over,
    /// The request waits for another observe of the same need.
    Retry,
}

/// The column of D.6.3 an observe answer is handled in: the state its request waits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    /// Before the classification.
    Validating,
    /// Before a fresh permit.
    FreshPermit,
}

/// The observe need cannot go on: in `validating`, `terminal_failure` by `ObservedInvalid` with
/// `code` and `explanation`; in `proving_fresh_permit`, `undecided` with the cause
/// `observation_failed`.
fn failed(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    column: Column,
    request_id: &Id,
    code: FailureCode,
    explanation: &str,
) -> Result<Settled, StoreFault> {
    match column {
        Column::Validating => invalid(tx, cx, request_id, code, explanation),
        Column::FreshPermit => {
            undecide(tx, cx, request_id, UndecidedCause::ObservationFailed)?;
            Ok(Settled::Over)
        }
    }
}

/// The event is past the bounds of an observation's evidence (D.6.2): in `validating`,
/// `terminal_failure` `invalid_arguments` with the fixed sentence; in `proving_fresh_permit`,
/// `undecided` with the cause `observation_too_large`. Nothing is stored.
fn too_large(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    column: Column,
    request_id: &Id,
) -> Result<Settled, StoreFault> {
    match column {
        Column::Validating => invalid(tx, cx, request_id, FailureCode::InvalidArguments, TOO_LARGE),
        Column::FreshPermit => {
            undecide(tx, cx, request_id, UndecidedCause::ObservationTooLarge)?;
            Ok(Settled::Over)
        }
    }
}

/// The event changed since the revision the action names, or is gone: in `validating`,
/// `terminal_failure` by `ObservedInvalid` with `code` and `explanation`; in
/// `proving_fresh_permit`, `stale` by `ObservedStale`.
fn changed(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    column: Column,
    request_id: &Id,
    code: FailureCode,
    explanation: &str,
) -> Result<Settled, StoreFault> {
    match column {
        Column::Validating => invalid(tx, cx, request_id, code, explanation),
        Column::FreshPermit => {
            advance(tx, cx, request_id, Event::ObservedStale, None, None)?;
            Ok(Settled::Over)
        }
    }
}

/// `validating -> terminal_failure` by `ObservedInvalid`, with `code` and `explanation`.
fn invalid(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    code: FailureCode,
    explanation: &str,
) -> Result<Settled, StoreFault> {
    let failure = LifecycleStatus::TerminalFailure {
        failure: Failure {
            code,
            explanation: Explanation::new(explanation)
                .map_err(|_| invariant("a failure has an explanation"))?,
        },
    };
    advance(
        tx,
        cx,
        request_id,
        Event::ObservedInvalid,
        Some(failure),
        None,
    )?;
    Ok(Settled::Over)
}

/// The `observations` row of an answer that found the event or found none.
fn record_observation(
    tx: &mut WriteTx<'_>,
    cx: &Cx<'_>,
    request_id: &Id,
    named: &NamedEvent,
    proof_id: &Id,
    facts: Option<ObservedEvent>,
    evidence_id: Option<Id>,
) -> Result<(), StoreFault> {
    let outcome = if facts.is_some() {
        ObservationOutcome::Found
    } else {
        ObservationOutcome::Absent
    };
    tx.apply(Mutation::ObservationRecorded {
        observation: ObservationRow {
            observation_id: crate::ids::new_id("observation"),
            request_id: request_id.clone(),
            purpose: ObservationPurpose::Observe,
            proof_id: proof_id.clone(),
            account_id: named.calendar.account_id.clone(),
            calendar_id: named.calendar.calendar_id.clone(),
            event_id: named.event_id.as_str().to_owned(),
            outcome,
            revision: facts.as_ref().map(|f| f.revision.clone()),
            facts,
            matches_approved: None,
            evidence_id,
            observed_at_ms: cx.now_ms,
        },
    })
}

/// The request an observe answer is for: its record, the event its action names and the system
/// proof that permitted the observe.
#[derive(Clone, Copy)]
struct Need<'a> {
    record: &'a RequestRecord,
    named: &'a NamedEvent,
    proof_id: &'a Id,
}

/// Handles one observe answer of a request in `validating` or `proving_fresh_permit` inside its
/// commit (D.6.2, D.6.3). `retry` is the due time of another try for a transient failure or for
/// the absent answer of a fresh create (`None` inside when the tries are spent).
fn settle(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    need: &Need<'_>,
    answer: ObserveAnswer,
    retry: Option<Option<i64>>,
    attached: &Attached,
) -> Result<Settled, StoreFault> {
    let Need {
        record,
        named,
        proof_id,
    } = *need;
    let request_id = &record.row.request.request_id;
    let column = match record.row.request.status.state() {
        RequestState::Validating => Column::Validating,
        RequestState::ProvingFreshPermit => Column::FreshPermit,
        _ => {
            return Err(invariant(
                "an observe is sent from validating or a fresh permit",
            ));
        }
    };
    // D.6.3's first paragraph: a paused agent or a blocked row learns nothing of the event; the
    // proof starts with no new observation stored.
    if held_back(&tx.read(), record)? {
        prove_now(tx, cx, record, attached.prover())?;
        return Ok(Settled::Over);
    }
    match answer {
        ObserveAnswer::Found {
            event: mut observed,
            mut before,
            evidence,
        } => {
            let created = fabric_created(&tx.read(), &named.calendar, named.event_id.as_str())?;
            observed.calendar = named.calendar.clone();
            observed.fabric_created = created;
            before.calendar_id = named.calendar.calendar_id.clone();
            before.fabric_created = created;
            let fits = observed.event_id == named.event_id.as_str()
                && before.event_id.as_str() == observed.event_id
                && before.revision.as_str() == observed.revision;
            let raw = String::from_utf8(evidence).ok();
            let Some(raw) = raw.filter(|_| fits) else {
                return failed(
                    tx,
                    cx,
                    column,
                    request_id,
                    FailureCode::ProviderRejected,
                    READ_REFUSED,
                );
            };
            let view = serde_json::to_value(&before).map_err(|_| invariant("a view serializes"))?;
            let view_bytes = canonical(&view).len();
            let content = canonical(&serde_json::json!({"before": view, "raw": raw}));
            // Both bounds are measured before anything is stored (D.6.2, R5-24).
            if view_bytes > MAX_BEFORE_VIEW_BYTES || content.len() > MAX_EVIDENCE_BYTES {
                return too_large(tx, cx, column, request_id);
            }
            let digest = evidence_digest(&content)?;
            let reused = evidence_to_reuse(&tx.read(), named, &observed.revision, &digest)?;
            let evidence_id = match reused {
                Some(evidence_id) => evidence_id,
                None => put_new_evidence(tx, &digest, &content)?,
            };
            let named_revision = at_named_revision(named, &observed);
            record_observation(
                tx,
                cx,
                request_id,
                named,
                proof_id,
                Some(observed),
                Some(evidence_id),
            )?;
            if named_revision {
                prove_now(tx, cx, record, attached.prover())?;
                Ok(Settled::Over)
            } else {
                changed(
                    tx,
                    cx,
                    column,
                    request_id,
                    FailureCode::RevisionConflict,
                    REVISION_CONFLICT,
                )
            }
        }
        ObserveAnswer::Absent => {
            // A create Fabric applied a moment ago may still be missing: it is tried again as for a
            // transient failure; when the tries are spent the absence is recorded (R5-27).
            let again = match retry.flatten() {
                Some(due) if column == Column::Validating => fresh_create(
                    &tx.read(),
                    &named.calendar,
                    named.event_id.as_str(),
                    cx.now_ms,
                )?
                .then_some(due),
                _ => None,
            };
            if let Some(due) = again {
                tx.apply(Mutation::RequestScheduled {
                    request_id: request_id.clone(),
                    due_at_ms: Some(due),
                    reproofs: record.reproofs,
                })?;
                return Ok(Settled::Retry);
            }
            record_observation(tx, cx, request_id, named, proof_id, None, None)?;
            changed(
                tx,
                cx,
                column,
                request_id,
                FailureCode::InvalidArguments,
                NO_SUCH_EVENT,
            )
        }
        ObserveAnswer::Failed(ReadFailure::Transient { .. }) => match retry.flatten() {
            Some(due) => {
                tx.apply(Mutation::RequestScheduled {
                    request_id: request_id.clone(),
                    due_at_ms: Some(due),
                    reproofs: record.reproofs,
                })?;
                Ok(Settled::Retry)
            }
            None => failed(
                tx,
                cx,
                column,
                request_id,
                FailureCode::RetryBudgetExhausted,
                RETRIES_SPENT,
            ),
        },
        ObserveAnswer::Failed(ReadFailure::Rejected { code }) => {
            failed(tx, cx, column, request_id, code, READ_REFUSED)
        }
    }
}

impl Core {
    /// A provider's answer to an observe order (D.5, D.6.2): matched by its order id among the
    /// observes in flight, and the matched order leaves them; an answer that matches none, or
    /// whose request is no longer in the state the order expects, is ignored and not recorded;
    /// the request's observe tries are then forgotten when it no longer observes. The account
    /// signal is not read.
    pub(crate) fn observed(&mut self, done: ObserveDone) -> Result<(), StoreFault> {
        let matched = self
            .orders
            .get(&done.order_id)
            .is_some_and(|o| o.kind == OrderKind::Observe);
        if !matched {
            return Ok(());
        }
        let Some(order) = self.orders.remove(&done.order_id) else {
            return Ok(());
        };
        let record = self.store.read(|r| r.request(&order.request_id))?;
        let state = record.as_ref().map(|r| r.row.request.status.state());
        let Some(record) = record.filter(|_| state == Some(order.expects)) else {
            self.end_observe_outside(&order.request_id, state);
            return Ok(());
        };
        self.settle_observe(&order, record, done.answer)
    }

    /// Handles the answer to `order` of a request in the state it expects, in one
    /// `provider.observation` commit: the answer, or the watchdog's transient failure. A
    /// transient failure is tried again at `retry_due` of the need's tries, counted in memory.
    pub(in crate::service) fn settle_observe(
        &mut self,
        order: &OrderInFlight,
        record: RequestRecord,
        answer: ObserveAnswer,
    ) -> Result<(), StoreFault> {
        let request_id = record.row.request.request_id.clone();
        let proof_id = order
            .proof_id
            .clone()
            .ok_or(invariant("an observe rests on a system proof"))?;
        let named = named_event(&record.row.action)
            .ok_or(invariant("an observed request names an event"))?;
        let now = self.now;
        let tries = self
            .observe_tries
            .get(&request_id)
            .copied()
            .unwrap_or(ObserveTries {
                failed: 0,
                first_ms: now,
            });
        let retry_after = match &answer {
            ObserveAnswer::Failed(ReadFailure::Transient { retry_after_ms }) => {
                Some(*retry_after_ms)
            }
            ObserveAnswer::Absent => Some(None),
            _ => None,
        };
        let retry = retry_after.map(|retry_after_ms| {
            retry_due(
                &self.settings.retry,
                tries.failed + 1,
                tries.first_ms,
                retry_after_ms,
                now,
            )
        });
        let attached = self.attached();
        let meta = self.meta(
            "provider.observation",
            Actor::broker(),
            Some(&request_id),
            Some(proof_id.as_str().to_owned()),
        );
        let need = Need {
            record: &record,
            named: &named,
            proof_id: &proof_id,
        };
        let settled = self.commit(meta, |tx, cx| {
            settle(tx, cx, &need, answer, retry, &attached)
        })?;
        match settled {
            Settled::Retry => {
                self.observe_tries.insert(
                    request_id,
                    ObserveTries {
                        failed: tries.failed + 1,
                        first_ms: tries.first_ms,
                    },
                );
            }
            Settled::Over => {
                self.observe_tries.remove(&request_id);
            }
        }
        Ok(())
    }
}
