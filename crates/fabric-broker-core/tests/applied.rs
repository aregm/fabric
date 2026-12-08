//! What an attempt's answer leads to (phase 2 design B.14, D.7.1, V7, V9, V23, BD16; rulings
//! R5-51 to R5-54, R5-60 and R5-78): a confirmed, fitting `Applied` settles the change in its
//! attempt's commit; a fitting one that is not confirmed records its event and waits for the
//! owner; an unconfirmed delete and an answer that does not fit leave the outcome unknown.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{AttemptReport, DispatchOrder, ReturnedEvent};
use fabric_broker_core::{MAX_BEFORE_VIEW_BYTES, Output, RECONCILE_FIRST_READ_DELAY_MS};
use fabric_desktop_contracts::agent::EventView;
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::owner::{GrantEndReason, LifecycleStatus, ProofPurpose};
use fabric_desktop_contracts::{RequestState, owner::AttemptOutcome};
use fabric_storage::{MAX_EVIDENCE_BYTES, MIGRATIONS, Mutation, ResolutionCause};
use serde_json::{Value, json};

/// The event the changes name.
const EVENT: &str = "evt-fabric-0042";
/// The revision they name.
const NAMED: &str = "3181161799000000";
/// The revision an applied change of `EVENT` has.
const CHANGED: &str = "3181161799000100";
/// The tools that name an event.
const UPDATE: &str = "fabric_calendar_propose_update";
const DELETE: &str = "fabric_calendar_propose_delete";
/// The label the practice provider's fault gives (E.1.4 row 8a).
const PRACTICE_FAULT: &str = "practice_fault";

/// The operations of a confirmed change's commit: the attempt, the event, the move to
/// `applied`, the end of the one-request grant and its epoch, the move to `reconciled`.
const SETTLED: [&str; 6] = [
    "attempt_finished",
    "effect_event_recorded",
    "request_moved",
    "grant_ended",
    "counter_raised",
    "request_moved",
];
/// The operations of a fitting, unconfirmed answer's commit (V23).
const DIFFERS: [&str; 4] = [
    "attempt_finished",
    "effect_event_recorded",
    "request_moved",
    "resolution_cause_recorded",
];
/// The operations of a commit that leaves the outcome unknown.
const UNKNOWN: [&str; 2] = ["attempt_finished", "request_moved"];

/// The arguments of `tool` naming `EVENT` at `NAMED` on `CALENDAR`.
fn params(tool: &str) -> Value {
    let event = json!({"event_id": EVENT, "revision": NAMED});
    match tool {
        UPDATE => json!({"account_id": ACCOUNT, "calendar_id": CALENDAR, "event": event,
                         "changes": {"title": "Design review", "start": null, "end": null,
                                     "description": null, "location": null},
                         "send_updates": "none", "task": "Rename the event."}),
        DELETE => json!({"account_id": ACCOUNT, "calendar_id": CALENDAR, "event": event,
                         "send_updates": "none", "task": "Remove the event."}),
        other => panic!("{other} is not played here"),
    }
}

/// A create approved for one request and handed off: its request, its grant and its order.
fn dispatched_create(h: &mut Harness, call_id: &str) -> (String, String, DispatchOrder) {
    let (request_id, grant, fresh) = h.approved(1, call_id, "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    (request_id, grant, order)
}

/// A change of `EVENT` by `tool`, observed at `NAMED`, asked, approved for one request,
/// observed again and handed off: its request, its grant and its order.
fn dispatched_change(
    h: &mut Harness,
    tool: &str,
    call_id: &str,
) -> (String, String, DispatchOrder) {
    let (request_id, output) = h.propose_call(1, call_id, tool, params(tool));
    let output = h.observe(&output, NAMED);
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (response, output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("the approval names its grant")
        .to_owned();
    let output = h.observe(&output, NAMED);
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let order = h.dispatch(&fresh, &[&grant]);
    (request_id, grant, order)
}

/// The practice provider's canonical text of an event (R4-21): exactly its id, its revision, its
/// title, its times, its description and its location.
fn practice_raw(event_id: &str, revision: &str, title: &str) -> String {
    canonical(&json!({
        "event_id": event_id,
        "revision": revision,
        "title": title,
        "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
        "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"},
        "description": null,
        "location": null
    }))
}

/// The answer of the practice fault `applied_differs` (E.1.4 row 8a): the event at `revision`,
/// not confirmed, no notice asked, and the event's canonical text with the label
/// `practice_fault`.
fn practice_fault_answer(event_id: &str, revision: &str, raw: &str) -> AttemptReport {
    applied_report(
        Some((event_id, revision)),
        false,
        Some(ReturnedEvent {
            raw: raw.as_bytes().to_vec(),
            differs: vec![PRACTICE_FAULT],
        }),
    )
}

/// A provider's view of `event_id` at `revision` that names `calendar_id` and `fabric_created`,
/// with the practice event's title and times and every other member null.
fn view_of(event_id: &str, revision: &str, calendar_id: &str, fabric_created: bool) -> Value {
    json!({
        "event_id": event_id, "revision": revision, "calendar_id": calendar_id,
        "fabric_created": fabric_created, "occurrence": null,
        "time": {"kind": "timed",
                 "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
                 "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"}},
        "title": "Design review", "location": null, "description": null, "attendees": null,
        "organizer": null, "own_response": null
    })
}

/// A view of `event_id` at `revision` on `CALENDAR`, created by Fabric, whose canonical form
/// takes exactly `bytes` bytes, filled with attendees of 320-byte addresses and a description.
fn view_of_size(event_id: &str, revision: &str, bytes: usize) -> Value {
    let label = |c: char| c.to_string().repeat(63);
    let domain = format!(
        "{}.{}.{}.{}",
        label('d'),
        label('e'),
        label('f'),
        label('g')
    );
    let mut view = view_of(event_id, revision, CALENDAR, true);
    view["description"] = json!("");
    view["attendees"] = json!([]);
    let mut len = canonical(&view).len();
    let mut attendees = Vec::new();
    loop {
        let address = format!("{:a>64}@{domain}", format!("v{}", attendees.len()));
        assert_eq!(address.len(), 320);
        let attendee = json!({"email": address, "response": "needs_action"});
        let more = canonical(&attendee).len() + usize::from(!attendees.is_empty());
        if len + more > bytes {
            break;
        }
        len += more;
        attendees.push(attendee);
    }
    view["attendees"] = json!(attendees);
    view["description"] = json!("d".repeat(bytes - len));
    assert_eq!(canonical(&view).len(), bytes);
    view
}

/// The evidence a kept view gives: `{"after": view, "before": null, "raw": raw}` in canonical
/// form.
fn with_after(view: &Value, raw: &str) -> String {
    canonical(&json!({"after": view, "before": null, "raw": raw}))
}

/// The evidence with no view: `{"before": null, "raw": raw}` in canonical form.
fn without_after(raw: &str) -> String {
    canonical(&json!({"before": null, "raw": raw}))
}

/// The one ledger row the answer wrote: its operation type and its operations.
fn one_row_after(h: &Harness, head: i64) -> (String, Vec<String>) {
    let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
    assert_eq!(rows.len(), 1, "the answer wrote {} rows", rows.len());
    (rows[0].operation_type.clone(), h.operations(rows[0].seq))
}

/// The audit rows after the first `from`.
fn audit_after(h: &Harness, from: usize) -> Vec<AuditRow> {
    h.audit().into_iter().skip(from).collect()
}

/// The number of evidence rows.
fn evidence_rows(h: &Harness) -> i64 {
    h.raw()
        .query_row("SELECT count(*) FROM observation_evidence", [], |row| {
            row.get(0)
        })
        .expect("count the evidence")
}

/// The number of observations of `request_id`.
fn observation_rows(h: &Harness, request_id: &str) -> i64 {
    h.raw()
        .query_row(
            "SELECT count(*) FROM observations WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .expect("count the observations")
}

/// What the store holds of a request's change; the broker must be stopped.
struct Stored {
    /// The request's state.
    state: RequestState,
    /// Its due time.
    due_at_ms: Option<i64>,
    /// The event `EffectEventRecorded` stored, as `(event_id, revision)`, and the notice, as
    /// text; `None` before any.
    event: Option<(Option<(String, String)>, String)>,
    /// The evidence the attempt named.
    evidence: Option<String>,
    /// The stored resolution cause.
    cause: Option<ResolutionCause>,
    /// The outcomes of the attempts.
    outcomes: Vec<Option<AttemptOutcome>>,
    /// The number of observations.
    observations: usize,
}

fn stored(h: &mut Harness, request_id: &str) -> Stored {
    let request = id(request_id);
    h.read(|r| {
        let record = r.request(&request)?.expect("the request");
        let effect = r.effect_of(&request)?.expect("the effect");
        let event = r.effect_event(&effect.effect_id)?.map(|(event, notice)| {
            (
                event.map(|e| {
                    (
                        e.event_id.as_str().to_owned(),
                        e.revision.as_str().to_owned(),
                    )
                }),
                notice.name().to_owned(),
            )
        });
        let evidence = match r.effect_evidence(&effect.effect_id)? {
            Some(evidence_id) => Some(
                String::from_utf8(r.evidence(&evidence_id)?.expect("the evidence row"))
                    .expect("UTF-8 evidence"),
            ),
            None => None,
        };
        Ok(Stored {
            state: record.row.request.status.state(),
            due_at_ms: record.due_at_ms,
            event,
            evidence,
            cause: r.resolution_cause(&request)?,
            outcomes: r
                .attempts(&effect.effect_id)?
                .into_iter()
                .map(|a| a.attempt.outcome)
                .collect(),
            observations: r.observations_of(&request)?.len(),
        })
    })
}

/// The end reason of `grant`, `None` while it is live; the broker must be stopped.
fn grant_end(h: &mut Harness, grant: &str) -> Option<GrantEndReason> {
    h.read(|r| r.grant(&id(grant)))
        .expect("the grant")
        .ended
        .map(|e| e.reason)
}

/// Asserts that `output` sent no job.
fn sends_nothing(output: &Output) {
    assert!(output.halt.is_none(), "halted: {:?}", output.halt);
    assert!(
        output.jobs.is_empty(),
        "the answer sent {} jobs",
        output.jobs.len()
    );
}

/// D.7.1 (V7): a delete confirmed by the adapter's GET in its own order moves `dispatching ->
/// applied -> reconciled` in the attempt's commit, with no event and no audit row; the commit's
/// operations are pinned and its one-request grant ends consumed.
#[test]
fn a_confirmed_delete_is_applied_and_reconciled_in_its_attempts_commit() {
    let mut h = Harness::new("applied-delete", isabelle());
    h.setup();
    let (request_id, grant, order) = dispatched_change(&mut h, DELETE, "call-1");
    let (head, audit) = (h.ledger_head(), h.audit().len());
    let output = h.attempt(&order, applied_as_approved(&order));
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            SETTLED.map(str::to_owned).to_vec()
        )
    );
    assert!(
        audit_after(&h, audit).is_empty(),
        "a confirmed delete was audited"
    );
    assert_eq!(h.state(&request_id), "reconciled");
    h.kill();
    let stored = stored(&mut h, &request_id);
    assert_eq!(stored.state, RequestState::Reconciled);
    assert_eq!(stored.due_at_ms, None);
    assert_eq!(stored.event, Some((None, "not_requested".to_owned())));
    assert_eq!(stored.evidence, None);
    assert_eq!(stored.cause, None);
    assert_eq!(stored.outcomes, vec![Some(AttemptOutcome::Applied)]);
    assert_eq!(grant_end(&mut h, &grant), Some(GrantEndReason::Consumed));
    h.verify();
}

/// D.7.1 (BD16): a delete that is not confirmed is handled as no answer, with no audit row and
/// nothing written to the effect's event: the attempt finishes `outcome_unknown` and the request
/// moves to `outcome_unknown`, due for its first read `RECONCILE_FIRST_READ_DELAY_MS` after the
/// answer's commit (R5-59).
#[test]
fn an_unconfirmed_delete_goes_to_reconciliation_with_no_audit_row() {
    let mut h = Harness::new("applied-delete-unconfirmed", isabelle());
    h.setup();
    let (request_id, grant, order) = dispatched_change(&mut h, DELETE, "call-1");
    let (head, audit) = (h.ledger_head(), h.audit().len());
    let answered = i64::try_from(h.now).expect("a time fits");
    let output = h.attempt(&order, applied_report(None, false, None));
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            UNKNOWN.map(str::to_owned).to_vec()
        )
    );
    assert!(
        audit_after(&h, audit).is_empty(),
        "an unconfirmed delete was audited"
    );
    h.kill();
    let stored = stored(&mut h, &request_id);
    assert_eq!(stored.state, RequestState::OutcomeUnknown);
    assert_eq!(
        stored.due_at_ms,
        Some(answered + RECONCILE_FIRST_READ_DELAY_MS)
    );
    assert_eq!(stored.event, None);
    assert_eq!(stored.outcomes, vec![Some(AttemptOutcome::OutcomeUnknown)]);
    assert_eq!(grant_end(&mut h, &grant), None);
    h.verify();
}

/// D.7.1 and V23 on the practice fault `applied_differs` (E.1.4 row 8a), whose exact answer is
/// built here by hand (R5-79): a create and an update each record the event and its evidence
/// `{"before": null, "raw": text}`, write one `provider_differs` row naming the request, and move
/// `dispatching -> needs_owner_resolution` by the one edge, with the cause `attempt_differs`, in
/// the attempt's commit, whose operations are pinned. No order follows, no observation is
/// written, the one-request grant stays live, and the request recovered at `broker.started` gets
/// no due time. An `Applied` with another id still goes to reconciliation with
/// `provider_mismatch`.
#[test]
fn a_fitting_unconfirmed_applied_waits_for_the_owner_with_its_event_recorded_and_no_read() {
    let mut h = Harness::new("applied-differs", isabelle());
    h.setup();
    let (create, create_grant, order) = dispatched_create(&mut h, "call-1");
    let reserved = order_event_id(&order);
    let create_raw = practice_raw(&reserved, "1", "Design review");
    let (update, update_grant, update_order) = dispatched_change(&mut h, UPDATE, "call-2");
    let update_raw = practice_raw(EVENT, CHANGED, "Design review");
    let observations = [observation_rows(&h, &create), observation_rows(&h, &update)];

    let answers = [
        (
            &create,
            &order,
            practice_fault_answer(&reserved, "1", &create_raw),
        ),
        (
            &update,
            &update_order,
            practice_fault_answer(EVENT, CHANGED, &update_raw),
        ),
    ];
    for (request_id, order, answer) in answers {
        let (head, audit) = (h.ledger_head(), h.audit().len());
        let output = h.attempt(order, answer);
        sends_nothing(&output);
        assert_eq!(
            one_row_after(&h, head),
            (
                "request.attempt".to_owned(),
                DIFFERS.map(str::to_owned).to_vec()
            )
        );
        let rows = audit_after(&h, audit);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].kind, "provider_differs");
        assert_eq!(rows[0].actor_agent_id, None);
        assert_eq!(rows[0].request_id.as_deref(), Some(request_id.as_str()));
        assert_eq!(rows[0].detail, json!({"differs": [PRACTICE_FAULT]}));
        assert_eq!(h.state(request_id), "needs_owner_resolution");
    }

    // A third create answered with another id than its reserved one.
    let (mismatched, _, order) = dispatched_create(&mut h, "call-3");
    let audit = h.audit().len();
    let output = h.attempt(
        &order,
        practice_fault_answer("fabricother", "1", &create_raw),
    );
    sends_nothing(&output);
    let rows = audit_after(&h, audit);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].kind, "provider_mismatch");
    assert_eq!(rows[0].request_id.as_deref(), Some(mismatched.as_str()));
    assert_eq!(rows[0].detail, json!({}));
    assert_eq!(h.state(&mismatched), "outcome_unknown");

    // A restart gives the requests that wait for the owner no due time.
    let output = h.restart();
    sends_nothing(&output);
    h.kill();
    let expected = [
        (
            &create,
            &create_grant,
            (reserved.as_str(), "1"),
            &create_raw,
        ),
        (&update, &update_grant, (EVENT, CHANGED), &update_raw),
    ];
    for ((request_id, grant, (event_id, revision), raw), before) in
        expected.into_iter().zip(observations)
    {
        let stored = stored(&mut h, request_id);
        assert_eq!(stored.state, RequestState::NeedsOwnerResolution);
        assert_eq!(stored.due_at_ms, None);
        assert_eq!(
            stored.event,
            Some((
                Some((event_id.to_owned(), revision.to_owned())),
                "not_requested".to_owned()
            ))
        );
        assert_eq!(
            stored.evidence.as_deref(),
            Some(canonical(&json!({"before": null, "raw": raw})).as_str())
        );
        assert_eq!(stored.cause, Some(ResolutionCause::AttemptDiffers));
        assert_eq!(stored.outcomes, vec![Some(AttemptOutcome::Applied)]);
        assert_eq!(
            i64::try_from(stored.observations).expect("a count"),
            before,
            "the answer wrote an observation"
        );
        assert_eq!(grant_end(&mut h, grant), None);
    }
    let stored = stored(&mut h, &mismatched);
    assert_eq!(stored.state, RequestState::OutcomeUnknown);
    assert_eq!(stored.event, None);
    h.verify();
}

/// B.14 and V23: a returned event whose evidence passes `MAX_EVIDENCE_BYTES` in canonical form
/// is recorded without evidence: the id and revision are stored, no evidence row is written, the
/// audit row and the move are as for any V23 answer, and `private.after` is null. A view alone
/// past `MAX_BEFORE_VIEW_BYTES` is not kept, and the row is kept in the two-member form; a view
/// of exactly that bound is kept in the three-member form (R5-57).
#[test]
fn a_returned_event_past_the_evidence_bound_is_recorded_without_evidence() {
    let mut h = Harness::new("applied-differs-large", isabelle());
    h.setup();
    let (request_id, _, order) = dispatched_create(&mut h, "call-1");
    let reserved = order_event_id(&order);
    let frame = canonical(&json!({"before": null, "raw": ""})).len();
    let raw = "x".repeat(MAX_EVIDENCE_BYTES - frame + 1);
    assert_eq!(
        canonical(&json!({"before": null, "raw": raw})).len(),
        MAX_EVIDENCE_BYTES + 1
    );
    let (head, audit, rows) = (h.ledger_head(), h.audit().len(), evidence_rows(&h));
    let output = h.attempt(&order, practice_fault_answer(&reserved, "1", &raw));
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            DIFFERS.map(str::to_owned).to_vec()
        )
    );
    assert_eq!(evidence_rows(&h), rows, "an evidence row past the bound");
    let audits = audit_after(&h, audit);
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].kind, "provider_differs");
    let details = h.ok(
        "get_request_details",
        json!({"request_id": request_id, "redaction": "full"}),
    );
    assert_eq!(
        details["request"]["status"]["state"],
        json!("needs_owner_resolution")
    );
    assert_eq!(details["private"]["after"], Value::Null, "{details}");

    // A view one byte past its own bound with the core's calendar and `fabric_created`, beside
    // a small returned event.
    let (small, _, order) = dispatched_create(&mut h, "call-2");
    let small_reserved = order_event_id(&order);
    let small_raw = practice_raw(&small_reserved, "1", "Design review");
    let view = view_of_size(&small_reserved, "1", MAX_BEFORE_VIEW_BYTES + 1);
    let (head, rows) = (h.ledger_head(), evidence_rows(&h));
    let output = h.attempt_with_view(
        &order,
        practice_fault_answer(&small_reserved, "1", &small_raw),
        Some(record(&view)),
    );
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            DIFFERS.map(str::to_owned).to_vec()
        )
    );
    assert_eq!(evidence_rows(&h), rows + 1);

    // A view of exactly its bound is kept in the three-member form.
    let (edge, _, order) = dispatched_create(&mut h, "call-3");
    let edge_reserved = order_event_id(&order);
    let edge_raw = practice_raw(&edge_reserved, "1", "Design review");
    let edge_view = view_of_size(&edge_reserved, "1", MAX_BEFORE_VIEW_BYTES);
    let (head, rows) = (h.ledger_head(), evidence_rows(&h));
    let output = h.attempt_with_view(
        &order,
        practice_fault_answer(&edge_reserved, "1", &edge_raw),
        Some(record(&edge_view)),
    );
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            DIFFERS.map(str::to_owned).to_vec()
        )
    );
    assert_eq!(evidence_rows(&h), rows + 1);

    h.kill();
    let stored_small = stored(&mut h, &small);
    assert_eq!(stored_small.evidence, Some(without_after(&small_raw)));
    assert_eq!(stored_small.cause, Some(ResolutionCause::AttemptDiffers));
    let stored_edge = stored(&mut h, &edge);
    assert_eq!(
        stored_edge.evidence,
        Some(with_after(&edge_view, &edge_raw))
    );
    assert_eq!(stored_edge.cause, Some(ResolutionCause::AttemptDiffers));
    let stored = stored(&mut h, &request_id);
    assert_eq!(
        stored.event,
        Some((
            Some((reserved.clone(), "1".to_owned())),
            "not_requested".to_owned()
        ))
    );
    assert_eq!(stored.evidence, None);
    assert_eq!(stored.cause, Some(ResolutionCause::AttemptDiffers));
    h.verify();
}

/// R5-56 and R5-57: a view that names another event than the answer's, or another revision, is
/// dropped; the answer is handled as if no view had come, and the row is kept in the two-member
/// form, in a commit of the same operations.
#[test]
fn a_view_of_another_event_or_revision_is_dropped_and_the_row_is_kept() {
    let mut h = Harness::new("applied-view-dropped", isabelle());
    h.setup();
    let mut kept = Vec::new();
    for (call_id, (event_id, revision)) in [("call-1", ("fabricother", "1")), ("call-2", ("", "2"))]
    {
        let (request_id, _, order) = dispatched_create(&mut h, call_id);
        let reserved = order_event_id(&order);
        let event_id = if event_id.is_empty() {
            reserved.as_str()
        } else {
            event_id
        };
        let raw = practice_raw(&reserved, "1", "Design review");
        let head = h.ledger_head();
        let output = h.attempt_with_view(
            &order,
            practice_fault_answer(&reserved, "1", &raw),
            Some(record(&view_of(event_id, revision, CALENDAR, true))),
        );
        sends_nothing(&output);
        assert_eq!(
            one_row_after(&h, head),
            (
                "request.attempt".to_owned(),
                DIFFERS.map(str::to_owned).to_vec()
            ),
            "{call_id}"
        );
        assert_eq!(h.state(&request_id), "needs_owner_resolution");
        kept.push((request_id, raw));
    }
    h.kill();
    for (request_id, raw) in kept {
        let stored = stored(&mut h, &request_id);
        assert_eq!(stored.evidence, Some(without_after(&raw)), "{request_id}");
        assert_eq!(stored.cause, Some(ResolutionCause::AttemptDiffers));
    }
    h.verify();
}

/// R5-57: a fitting, unconfirmed answer whose returned body is not UTF-8 keeps no evidence row
/// and no view, even beside a valid view of its target. A create and an update each record the
/// event with no evidence, write one `provider_differs` row naming the request, and move to
/// `needs_owner_resolution` with the cause `attempt_differs`, in a commit of the V23 operations;
/// the owner's `private.after` is null.
#[test]
fn a_returned_event_that_is_not_utf8_keeps_no_evidence_and_no_view() {
    let mut h = Harness::new("applied-differs-not-utf8", isabelle());
    h.setup();
    let (create, _, create_order) = dispatched_create(&mut h, "call-1");
    let reserved = order_event_id(&create_order);
    let (update, _, update_order) = dispatched_change(&mut h, UPDATE, "call-2");
    let not_utf8 = |event_id: &str, revision: &str| {
        applied_report(
            Some((event_id, revision)),
            false,
            Some(ReturnedEvent {
                raw: vec![0xff, 0xfe],
                differs: vec![PRACTICE_FAULT],
            }),
        )
    };
    let cases = [
        (
            &create,
            &create_order,
            not_utf8(&reserved, "1"),
            view_of(&reserved, "1", CALENDAR, true),
            (reserved.clone(), "1".to_owned()),
        ),
        (
            &update,
            &update_order,
            not_utf8(EVENT, CHANGED),
            view_of(EVENT, CHANGED, CALENDAR, false),
            (EVENT.to_owned(), CHANGED.to_owned()),
        ),
    ];
    let mut recorded = Vec::new();
    for (request_id, order, answer, view, event) in cases {
        let (head, audit, rows) = (h.ledger_head(), h.audit().len(), evidence_rows(&h));
        let output = h.attempt_with_view(order, answer, Some(record(&view)));
        sends_nothing(&output);
        assert_eq!(
            one_row_after(&h, head),
            (
                "request.attempt".to_owned(),
                DIFFERS.map(str::to_owned).to_vec()
            ),
            "{request_id}"
        );
        assert_eq!(
            evidence_rows(&h),
            rows,
            "an evidence row of bytes not UTF-8"
        );
        let audits = audit_after(&h, audit);
        assert_eq!(audits.len(), 1, "{audits:?}");
        assert_eq!(audits[0].kind, "provider_differs");
        assert_eq!(audits[0].request_id.as_deref(), Some(request_id.as_str()));
        let details = h.ok(
            "get_request_details",
            json!({"request_id": request_id, "redaction": "full"}),
        );
        assert_eq!(
            details["request"]["status"]["state"],
            json!("needs_owner_resolution")
        );
        assert_eq!(details["private"]["after"], Value::Null, "{details}");
        recorded.push((request_id.clone(), event));
    }
    h.kill();
    for (request_id, event) in recorded {
        let stored = stored(&mut h, &request_id);
        assert_eq!(
            stored.event.map(|(event, _)| event),
            Some(Some(event)),
            "{request_id}"
        );
        assert_eq!(stored.evidence, None, "{request_id}");
        assert_eq!(stored.cause, Some(ResolutionCause::AttemptDiffers));
        assert_eq!(stored.state, RequestState::NeedsOwnerResolution);
    }
    h.verify();
}

/// R5-56: a V23 answer that names no event keeps a view whose id is the target's, whatever its
/// revision, since the answer names none: the evidence holds the view beside the returned body.
#[test]
fn an_unconfirmed_applied_with_no_event_keeps_a_view_of_its_target() {
    let mut h = Harness::new("applied-no-event-view", isabelle());
    h.setup();
    let (request_id, _, order) = dispatched_create(&mut h, "call-1");
    let reserved = order_event_id(&order);
    let raw = r#"{"id":"unreadable"}"#;
    let view = view_of(&reserved, "7", CALENDAR, true);
    let head = h.ledger_head();
    let output = h.attempt_with_view(
        &order,
        applied_report(
            None,
            false,
            Some(ReturnedEvent {
                raw: raw.as_bytes().to_vec(),
                differs: vec!["event"],
            }),
        ),
        Some(record(&view)),
    );
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            DIFFERS.map(str::to_owned).to_vec()
        )
    );
    h.kill();
    let stored = stored(&mut h, &request_id);
    assert_eq!(stored.event, Some((None, "not_requested".to_owned())));
    assert_eq!(stored.evidence, Some(with_after(&view, raw)));
    h.verify();
}

/// R5-57 and R5-58: the evidence of a kept view has exactly the members `after`, `before` (null)
/// and `raw`, and the view's calendar and `fabric_created` are the core's values, whatever the
/// provider said: the effect's calendar, true for the request's own create under its reserved
/// id, and DD12's value (false) for an update of an event Fabric did not create.
#[test]
fn a_kept_view_is_stored_with_the_cores_calendar_and_fabric_created() {
    let mut h = Harness::new("applied-view-kept", isabelle());
    h.setup();
    let (create, _, order) = dispatched_create(&mut h, "call-1");
    let reserved = order_event_id(&order);
    let create_raw = practice_raw(&reserved, "1", "Design review");
    let (update, _, update_order) = dispatched_change(&mut h, UPDATE, "call-2");
    let update_raw = practice_raw(EVENT, CHANGED, "Design review");
    let answers = [
        (
            &order,
            practice_fault_answer(&reserved, "1", &create_raw),
            view_of(&reserved, "1", "cal-elsewhere", false),
        ),
        (
            &update_order,
            practice_fault_answer(EVENT, CHANGED, &update_raw),
            view_of(EVENT, CHANGED, "cal-elsewhere", true),
        ),
    ];
    for (order, answer, view) in answers {
        let head = h.ledger_head();
        let output = h.attempt_with_view(order, answer, Some(record(&view)));
        sends_nothing(&output);
        assert_eq!(
            one_row_after(&h, head),
            (
                "request.attempt".to_owned(),
                DIFFERS.map(str::to_owned).to_vec()
            )
        );
    }
    h.kill();
    let expected = [
        (
            &create,
            view_of(&reserved, "1", CALENDAR, true),
            &create_raw,
        ),
        (
            &update,
            view_of(EVENT, CHANGED, CALENDAR, false),
            &update_raw,
        ),
    ];
    for (request_id, view, raw) in expected {
        let stored = stored(&mut h, request_id);
        let evidence = stored.evidence.expect("the evidence");
        assert_eq!(evidence, with_after(&view, raw), "{request_id}");
        let members: Value = serde_json::from_str(&evidence).expect("JSON evidence");
        let names: Vec<&str> = members
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(names, ["after", "before", "raw"]);
        let after: EventView = record(&members["after"]);
        assert_eq!(after.calendar_id.as_str(), CALENDAR);
    }
    h.verify();
}

/// I.9 row 10: a fitting `Applied` that names no event, is not confirmed and carries the label
/// `event` records no id and no revision, keeps its returned body as evidence, writes the audit
/// row with the label `event`, and waits for the owner.
#[test]
fn an_unconfirmed_applied_with_no_event_records_no_revision_and_waits_for_the_owner() {
    let mut h = Harness::new("applied-no-event", isabelle());
    h.setup();
    let (request_id, grant, order) = dispatched_create(&mut h, "call-1");
    let raw = r#"{"id":"unreadable"}"#;
    let (head, audit) = (h.ledger_head(), h.audit().len());
    let output = h.attempt(
        &order,
        applied_report(
            None,
            false,
            Some(ReturnedEvent {
                raw: raw.as_bytes().to_vec(),
                differs: vec!["event"],
            }),
        ),
    );
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            DIFFERS.map(str::to_owned).to_vec()
        )
    );
    let rows = audit_after(&h, audit);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "provider_differs");
    assert_eq!(rows[0].request_id.as_deref(), Some(request_id.as_str()));
    assert_eq!(rows[0].detail, json!({"differs": ["event"]}));
    h.kill();
    let stored = stored(&mut h, &request_id);
    assert_eq!(stored.state, RequestState::NeedsOwnerResolution);
    assert_eq!(stored.due_at_ms, None);
    assert_eq!(stored.event, Some((None, "not_requested".to_owned())));
    assert_eq!(
        stored.evidence.as_deref(),
        Some(canonical(&json!({"before": null, "raw": raw})).as_str())
    );
    assert_eq!(stored.cause, Some(ResolutionCause::AttemptDiffers));
    assert_eq!(grant_end(&mut h, &grant), None);
    h.verify();
}

/// I.9 row 10 and V9: an `Applied` that names no event on a change that is not a delete fits only
/// unconfirmed and with the label `event`. Confirmed, or without the label, it is a provider
/// mismatch: the outcome is unknown, due for its first read (R5-59), one `provider_mismatch` row
/// names the request, and nothing is written to the effect's event.
#[test]
fn an_applied_non_delete_with_no_event_without_the_label_event_is_a_provider_mismatch() {
    let mut h = Harness::new("applied-no-event-mismatch", isabelle());
    h.setup();
    let answers = [
        ("call-1", applied_report(None, true, None)),
        (
            "call-2",
            applied_report(
                None,
                true,
                Some(ReturnedEvent {
                    raw: b"{}".to_vec(),
                    differs: vec!["event"],
                }),
            ),
        ),
        (
            "call-3",
            applied_report(
                None,
                false,
                Some(ReturnedEvent {
                    raw: b"{}".to_vec(),
                    differs: vec!["title"],
                }),
            ),
        ),
        ("call-4", applied_report(None, false, None)),
    ];
    let mut requests = Vec::new();
    for (call_id, answer) in answers {
        let (request_id, _, order) = dispatched_create(&mut h, call_id);
        let (head, audit) = (h.ledger_head(), h.audit().len());
        let answered = i64::try_from(h.now).expect("a time fits");
        let output = h.attempt(&order, answer);
        sends_nothing(&output);
        assert_eq!(
            one_row_after(&h, head),
            (
                "request.attempt".to_owned(),
                UNKNOWN.map(str::to_owned).to_vec()
            ),
            "{call_id}"
        );
        let rows = audit_after(&h, audit);
        assert_eq!(rows.len(), 1, "{call_id}");
        assert_eq!(rows[0].kind, "provider_mismatch", "{call_id}");
        assert_eq!(rows[0].actor_agent_id, None, "{call_id}");
        assert_eq!(rows[0].request_id.as_deref(), Some(request_id.as_str()));
        assert_eq!(rows[0].detail, json!({}), "{call_id}");
        requests.push((request_id, answered));
    }
    h.kill();
    for (request_id, answered) in &requests {
        let stored = stored(&mut h, request_id);
        assert_eq!(stored.state, RequestState::OutcomeUnknown, "{request_id}");
        assert_eq!(
            stored.due_at_ms,
            Some(answered + RECONCILE_FIRST_READ_DELAY_MS),
            "{request_id}"
        );
        assert_eq!(stored.event, None, "{request_id}");
        assert_eq!(stored.evidence, None, "{request_id}");
        assert_eq!(
            stored.outcomes,
            vec![Some(AttemptOutcome::OutcomeUnknown)],
            "{request_id}"
        );
    }
    h.verify();
}

/// r07 (B.16.2, BD16): a confirmed create answered with its reserved id records that event and
/// is reconciled in its attempt's commit, its one-request grant consumed; a confirmed create
/// answered with another id goes to reconciliation with `provider_mismatch` and nothing written
/// to its event. Both commits' operations are pinned.
#[test]
fn the_applied_event_is_recorded_and_a_mismatched_one_goes_to_reconciliation() {
    let mut h = Harness::new("r07", isabelle());
    h.setup();
    let (applied, applied_grant, order) = dispatched_create(&mut h, "call-1");
    let reserved = order_event_id(&order);
    let (head, audit) = (h.ledger_head(), h.audit().len());
    let output = h.attempt(&order, applied_as_approved(&order));
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            SETTLED.map(str::to_owned).to_vec()
        )
    );
    assert!(audit_after(&h, audit).is_empty());
    assert_eq!(h.state(&applied), "reconciled");

    let (mismatched, mismatched_grant, order) = dispatched_create(&mut h, "call-2");
    let (head, audit) = (h.ledger_head(), h.audit().len());
    let output = h.attempt(
        &order,
        applied_report(Some(("fabricother", "1")), true, None),
    );
    sends_nothing(&output);
    assert_eq!(
        one_row_after(&h, head),
        (
            "request.attempt".to_owned(),
            UNKNOWN.map(str::to_owned).to_vec()
        )
    );
    let rows = audit_after(&h, audit);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "provider_mismatch");
    assert_eq!(rows[0].request_id.as_deref(), Some(mismatched.as_str()));
    assert_eq!(rows[0].detail, json!({}));

    h.kill();
    let stored_applied = stored(&mut h, &applied);
    assert_eq!(stored_applied.state, RequestState::Reconciled);
    assert_eq!(
        stored_applied.event,
        Some((Some((reserved, "1".to_owned())), "not_requested".to_owned()))
    );
    assert_eq!(stored_applied.evidence, None);
    assert_eq!(
        grant_end(&mut h, &applied_grant),
        Some(GrantEndReason::Consumed)
    );
    let stored_mismatched = stored(&mut h, &mismatched);
    assert_eq!(stored_mismatched.state, RequestState::OutcomeUnknown);
    assert_eq!(stored_mismatched.event, None);
    assert_eq!(
        stored_mismatched.outcomes,
        vec![Some(AttemptOutcome::OutcomeUnknown)]
    );
    assert_eq!(grant_end(&mut h, &mismatched_grant), None);
    h.verify();
}

/// The six requests the frozen stores hold in `applied`.
const FROZEN_APPLIED: [&str; 6] = [
    "request-8",
    "request-41",
    "request-48",
    "request-55",
    "request-61",
    "request-68",
];

/// Starts the broker on the frozen store `fixture` whose ledger ends at `head`, written at
/// `last_commit_ms`, and checks that its first start leaves no request in `applied`. With
/// `causes_stated` false the store's moves to `undecided` state no cause, so only the chain and
/// the replay are verified.
fn no_applied_after_the_first_start(
    label: &str,
    fixture: &str,
    head: i64,
    last_commit_ms: u64,
    causes_stated: bool,
) {
    let (mut h, output) = Harness::on_frozen(label, no_prover(), fixture, last_commit_ms + 60_000);
    assert!(output.halt.is_none(), "the start halted: {:?}", output.halt);
    let written: Vec<String> = h
        .ledger()
        .into_iter()
        .filter(|row| row.seq > head)
        .map(|row| row.operation_type)
        .collect();
    // One migration row per migration after the first, then the start's own row.
    let mut expected = vec!["schema.migrated"; MIGRATIONS.len() - 1];
    expected.push("broker.started");
    assert_eq!(written, expected, "{fixture}");
    h.kill();
    for request_id in FROZEN_APPLIED {
        let stored = stored(&mut h, request_id);
        assert_eq!(
            stored.state,
            RequestState::Reconciled,
            "{fixture} {request_id}"
        );
        assert_eq!(stored.due_at_ms, None, "{fixture} {request_id}");
        assert_eq!(stored.event, None, "{fixture} {request_id}");
    }
    let applied = h
        .read(|r| r.open_requests())
        .into_iter()
        .filter(|record| record.row.request.status.state() == RequestState::Applied);
    assert_eq!(applied.count(), 0, "{fixture}");
    // Every grant of the frozen stores had ended: the start ends none.
    let ended_at_start: i64 = h
        .raw()
        .query_row(
            "SELECT count(*) FROM grants WHERE ended_at_ms > ?1",
            [i64::try_from(last_commit_ms).expect("a time fits")],
            |row| row.get(0),
        )
        .expect("count the grants");
    assert_eq!(ended_at_start, 0, "{fixture}");
    if causes_stated {
        h.verify();
        return;
    }
    let store = h.open_store();
    store
        .verify_chain()
        .unwrap_or_else(|e| panic!("{fixture}: the chain does not verify: {e}"));
    store
        .verify_replay()
        .unwrap_or_else(|e| panic!("{fixture}: the replay does not match: {e}"));
    store.close().expect("the store closes");
}

/// B.14's recovery paragraph and A.8.2: on every frozen store written by main, the first start
/// moves each request it finds in `applied` to `reconciled` inside `broker.started`, with no
/// event recorded.
#[test]
fn a_store_written_by_main_has_no_request_in_applied_after_its_first_start() {
    no_applied_after_the_first_start(
        "applied-frozen-20eb2d8",
        "store-v1-20eb2d8.sql",
        130,
        1_795_276_990_000,
        true,
    );
    // The moves to `undecided` of rows 41 and 65 of this store state no cause.
    no_applied_after_the_first_start(
        "applied-frozen-2d41210",
        "store-v1-2d41210.sql",
        129,
        1_795_276_989_000,
        false,
    );
    #[cfg(target_os = "macos")]
    no_applied_after_the_first_start(
        "applied-frozen-20eb2d8-db",
        "store-v1-20eb2d8.macos.db",
        130,
        1_795_276_990_000,
        true,
    );
}

/// R5-60 and D18: a store that holds a request in `applied` whose one-request grant is live (as
/// main left a confirmed change) is settled at the next start: the request moves to
/// `reconciled` and the grant ends `consumed`, both inside `broker.started`.
#[test]
fn a_live_one_request_grant_of_an_applied_request_ends_consumed_at_start() {
    let mut h = Harness::new("applied-recovered-grant", isabelle());
    h.setup();
    let (request_id, grant, order) = dispatched_create(&mut h, "call-1");
    h.kill();
    let request = id(&request_id);
    let (revision, effect) = h.read(|r| {
        Ok((
            r.request(&request)?
                .expect("the request")
                .row
                .request
                .revision
                .get(),
            r.effect_of(&request)?.expect("the effect"),
        ))
    });
    let at_ms = i64::try_from(h.now).expect("a time fits");
    h.write(vec![
        Mutation::AttemptFinished {
            effect_id: effect.effect_id,
            number: order.attempt,
            finished_at_ms: at_ms,
            outcome: AttemptOutcome::Applied,
        },
        Mutation::RequestMoved {
            request_id: request.clone(),
            revision: revision + 1,
            status: LifecycleStatus::Plain(RequestState::Applied.plain().expect("a plain state")),
            at_ms,
            due_at_ms: None,
            undecided_cause: None,
        },
    ]);
    assert_eq!(
        grant_end(&mut h, &grant),
        None,
        "the hand-built grant is live"
    );
    h.advance(1_000);
    let head = h.ledger_head();
    let output = h.start();
    assert!(output.halt.is_none(), "the start halted: {:?}", output.halt);
    let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].operation_type, "broker.started");
    let operations = h.operations(rows[0].seq);
    assert_eq!(
        operations,
        [
            "run_started",
            "session_ended",
            "agent_put",
            "grant_ended",
            "counter_raised",
            "request_moved",
        ],
        "the start did not settle the request"
    );
    h.kill();
    let stored = stored(&mut h, &request_id);
    assert_eq!(stored.state, RequestState::Reconciled);
    assert_eq!(stored.event, None);
    assert_eq!(grant_end(&mut h, &grant), Some(GrantEndReason::Consumed));
    h.verify();
}
