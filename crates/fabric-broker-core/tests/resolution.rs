//! What the owner reads of a change and how the owner resolves one that waits for the owner
//! (phase 2 design B.14, D.7.5, D.7.6, P2-31 to P2-34; rulings R5-68 and R5-73): the reason of
//! each way into `needs_owner_resolution`, the recorded event and notification, the view of what
//! the provider holds with its bounds, and `resolve_outcome`.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    AttemptReport, DispatchOrder, ObserveAnswer, ReadBack, ReconcileOrder, ReturnedEvent,
};
use fabric_broker_core::{
    MAX_BEFORE_VIEW_BYTES, MAX_DETAIL_VIEWS_BYTES, Output, RECONCILE_FIRST_READ_DELAY_MS,
};
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::owner::ProofPurpose;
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

/// The arguments of `tool` naming `EVENT` at `NAMED` on `CALENDAR`, notifying nobody.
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

/// Plays the observation the output's one system job starts: a permit, then a provider that
/// found `EVENT` at `NAMED` with the before-view `view`. Returns the answer's output.
fn observe_with(h: &mut Harness, output: &Output, view: &Value) -> Output {
    let jobs = system_jobs(output);
    assert_eq!(jobs.len(), 1, "expected one system job");
    let permitted = h.prove_system(system_done(&jobs[0], Outcome::Permit));
    let orders = observe_orders(&permitted);
    assert_eq!(orders.len(), 1, "expected one observe order");
    let answer = ObserveAnswer::Found {
        event: observed_event(&orders[0], NAMED),
        before: record(view),
        evidence: br#"{"id":"evt-fabric-0042"}"#.to_vec(),
    };
    h.answer_observe(&orders[0], answer)
}

/// A change of `EVENT` by `tool`, observed at `NAMED` with the before-view `before`, asked,
/// approved for one request, observed again and handed off: its request, its grant and its
/// order.
fn dispatched_change_with(
    h: &mut Harness,
    tool: &str,
    call_id: &str,
    before: &Value,
) -> (String, String, DispatchOrder) {
    let (reply, output) = h.call(1, call_id, tool, params(tool));
    let request_id = request_id_of(&reply);
    let output = observe_with(h, &output, before);
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (response, output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("the approval names its grant")
        .to_owned();
    let output = observe_with(h, &output, before);
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let order = h.dispatch(&fresh, &[&grant]);
    (request_id, grant, order)
}

/// A change of `EVENT` by `tool`, observed at `NAMED` with a small before-view and handed off.
fn dispatched_change(
    h: &mut Harness,
    tool: &str,
    call_id: &str,
) -> (String, String, DispatchOrder) {
    let before = view_of(EVENT, NAMED, CALENDAR, false);
    dispatched_change_with(h, tool, call_id, &before)
}

/// The practice provider's canonical text of an event (R4-21).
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

/// A fitting `Applied` of `event_id` at `revision` that is not confirmed (V23), with the
/// practice provider's text of the event.
fn differs_answer(event_id: &str, revision: &str) -> AttemptReport {
    applied_report(
        Some((event_id, revision)),
        false,
        Some(ReturnedEvent {
            raw: practice_raw(event_id, revision, "Another title").into_bytes(),
            differs: vec!["title"],
        }),
    )
}

/// A provider's view of `event_id` at `revision` that names `calendar_id` and `fabric_created`.
fn view_of(event_id: &str, revision: &str, calendar_id: &str, fabric_created: bool) -> Value {
    json!({
        "event_id": event_id, "revision": revision, "calendar_id": calendar_id,
        "fabric_created": fabric_created, "occurrence": null,
        "time": {"kind": "timed",
                 "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
                 "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"}},
        "title": "Another title", "location": null, "description": null, "attendees": null,
        "organizer": null, "own_response": null
    })
}

/// A view of `event_id` at `revision` on `CALENDAR` with `fabric_created`, whose canonical form
/// takes exactly `bytes` bytes: attendees of 320-byte addresses, the rest in the description.
fn view_of_size(event_id: &str, revision: &str, fabric_created: bool, bytes: usize) -> Value {
    let label = |c: char| c.to_string().repeat(63);
    let domain = format!(
        "{}.{}.{}.{}",
        label('d'),
        label('e'),
        label('f'),
        label('g')
    );
    let mut view = view_of(event_id, revision, CALENDAR, fabric_created);
    view["description"] = json!("");
    view["attendees"] = json!([]);
    let mut len = canonical(&view).len();
    let mut attendees = Vec::new();
    loop {
        let address = format!("{:a>64}@{domain}", format!("v{}", attendees.len()));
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

/// The core clock now.
fn now_ms(h: &Harness) -> i64 {
    i64::try_from(h.now).expect("a time fits")
}

/// Asserts that `output` sent no job and did not halt.
fn sends_nothing(output: &Output) {
    assert!(output.halt.is_none(), "halted: {:?}", output.halt);
    assert!(
        output.jobs.is_empty(),
        "{} jobs were sent",
        output.jobs.len()
    );
}

/// Moves the clock to `due` and ticks.
fn tick_at(h: &mut Harness, due: i64) -> Output {
    h.now = u64::try_from(due).expect("a time fits");
    h.tick()
}

/// The reconcile order the one reconcile job in `output` sends once Isabelle permits it.
fn permitted(h: &mut Harness, output: &Output) -> ReconcileOrder {
    let jobs = system_jobs(output);
    assert_eq!(jobs.len(), 1, "expected one system job");
    let output = h.prove_system(system_done(&jobs[0], Outcome::Permit));
    let mut orders = reconcile_orders(&output);
    assert_eq!(orders.len(), 1, "the permit sent no order");
    orders.remove(0)
}

/// A change whose answer was lost: its request and the time of the answer's commit.
fn lost(h: &mut Harness, tool: &str, call_id: &str) -> (String, i64) {
    let (request_id, _, order) = if tool == CREATE {
        dispatched_create(h, call_id)
    } else {
        dispatched_change(h, tool, call_id)
    };
    let answered = now_ms(h);
    sends_nothing(&h.attempt(&order, AttemptReport::NoAnswer));
    assert_eq!(h.state(&request_id), "outcome_unknown");
    (request_id, answered)
}

/// The first reconcile order of a change by `tool` whose answer was lost.
fn first_order(h: &mut Harness, tool: &str, call_id: &str) -> (String, ReconcileOrder) {
    let (request_id, answered) = lost(h, tool, call_id);
    let output = tick_at(h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let order = permitted(h, &output);
    (request_id, order)
}

/// The stored resolution cause of `request_id`'s change, read with a second connection.
fn cause_of(h: &Harness, request_id: &str) -> Option<String> {
    h.raw()
        .query_row(
            "SELECT resolution_cause FROM effects WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .expect("read the resolution cause")
}

/// The full details of `request_id`.
fn full(h: &mut Harness, request_id: &str) -> Value {
    h.ok(
        "get_request_details",
        json!({"request_id": request_id, "redaction": "full"}),
    )
}

/// Asserts that `request_id` waits for the owner with the stored cause `cause`, and that both
/// the full and the redacted details give the owner the reason `reason`; returns the full
/// details.
fn waits_with(h: &mut Harness, request_id: &str, cause: &str, reason: &str) -> Value {
    assert_eq!(cause_of(h, request_id).as_deref(), Some(cause));
    let details = full(h, request_id);
    assert_eq!(
        details["request"]["status"]["state"],
        json!("needs_owner_resolution"),
        "{details}"
    );
    assert_eq!(
        details["owner_resolution_reason"],
        json!(reason),
        "{details}"
    );
    assert_eq!(
        h.details(request_id)["owner_resolution_reason"],
        json!(reason)
    );
    details
}

/// A create that waits for the owner after a V23 answer with the view `view`: its request, its
/// grant and its reserved id.
fn create_that_differs(
    h: &mut Harness,
    call_id: &str,
    view: Option<Value>,
) -> (String, String, String) {
    let (request_id, grant, order) = dispatched_create(h, call_id);
    let reserved = order_event_id(&order);
    let view = view.map(|mut v| {
        v["event_id"] = json!(reserved);
        record(&v)
    });
    sends_nothing(&h.attempt_with_view(&order, differs_answer(&reserved, "1"), view));
    (request_id, grant, reserved)
}

/// An update whose event was read back gone: it waits for the owner with `found_gone`, a reason
/// the owner can resolve either way. Returns its request and its grant.
fn update_found_gone(h: &mut Harness, call_id: &str) -> (String, String) {
    let (request_id, answered) = lost(h, UPDATE, call_id);
    let grant = h.details(&request_id)["approval"]["grant_id"]
        .as_str()
        .expect("the approval names its grant")
        .to_owned();
    let output = tick_at(h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let order = permitted(h, &output);
    sends_nothing(&h.answer_reconcile(&order, ReadBack::NotFound));
    assert_eq!(cause_of(h, &request_id).as_deref(), Some("found_gone"));
    (request_id, grant)
}

/// The params of `resolve_outcome` for `request_id` at its revision now.
fn resolve_params(h: &mut Harness, request_id: &str, resolution: &str) -> Value {
    let revision = h.details(request_id)["request"]["revision"].clone();
    json!({"request_id": request_id, "expected_revision": revision, "resolution": resolution})
}

/// D.7.6, way in `attempt_differs`: a V23 answer; the owner reads `applied_differs` and sees
/// what the provider holds.
#[test]
fn the_owner_reads_applied_differs_for_attempt_differs() {
    let mut h = Harness::new("reason-attempt-differs", isabelle());
    h.setup();
    let given = view_of("RESERVED", "1", "cal-elsewhere", false);
    let (request_id, _, reserved) = create_that_differs(&mut h, "call-1", Some(given));
    let details = waits_with(&mut h, &request_id, "attempt_differs", "applied_differs");
    assert_eq!(
        details["private"]["after"],
        view_of(&reserved, "1", CALENDAR, true)
    );
    h.verify();
}

/// D.7.6, way in `created_found_differs`: a create read back under its reserved id with other
/// content; the owner reads `applied_differs` and sees the read-back's view.
#[test]
fn the_owner_reads_applied_differs_for_created_found_differs() {
    let mut h = Harness::new("reason-created-found-differs", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE, "call-1");
    let reserved = order.event_id.as_str().to_owned();
    let read_back = ReadBack::Found {
        revision: "2".to_owned(),
        matches_approved: false,
        evidence: practice_raw(&reserved, "2", "Another title").into_bytes(),
    };
    let view = view_of(&reserved, "2", "cal-elsewhere", false);
    sends_nothing(&h.answer_reconcile_with_view(&order, read_back, Some(record(&view))));
    let details = waits_with(
        &mut h,
        &request_id,
        "created_found_differs",
        "applied_differs",
    );
    assert_eq!(
        details["private"]["after"],
        view_of(&reserved, "2", CALENDAR, true)
    );
    h.verify();
}

/// D.7.6, way in `created_found_cancelled`: a create read back cancelled; the owner reads
/// `event_gone`.
#[test]
fn the_owner_reads_event_gone_for_created_found_cancelled() {
    let mut h = Harness::new("reason-created-cancelled", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE, "call-1");
    sends_nothing(&h.answer_reconcile(&order, ReadBack::Cancelled));
    let details = waits_with(&mut h, &request_id, "created_found_cancelled", "event_gone");
    assert_eq!(details["private"]["after"], Value::Null);
    h.verify();
}

/// D.7.6, way in `found_changed`: an update read back at another revision, not matching; the
/// owner reads `event_changed`, and no view of the read-back is shown even when one came.
#[test]
fn the_owner_reads_event_changed_for_found_changed() {
    let mut h = Harness::new("reason-found-changed", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, UPDATE, "call-1");
    let read_back = ReadBack::Found {
        revision: CHANGED.to_owned(),
        matches_approved: false,
        evidence: practice_raw(EVENT, CHANGED, "Another title").into_bytes(),
    };
    let view = view_of(EVENT, CHANGED, CALENDAR, false);
    sends_nothing(&h.answer_reconcile_with_view(&order, read_back, Some(record(&view))));
    let details = waits_with(&mut h, &request_id, "found_changed", "event_changed");
    assert_eq!(details["private"]["after"], Value::Null);
    assert!(details["private"]["before"].is_object(), "{details}");
    h.verify();
}

/// D.7.6, way in `found_gone`: an update whose event was read back gone; the owner reads
/// `event_gone`.
#[test]
fn the_owner_reads_event_gone_for_found_gone() {
    let mut h = Harness::new("reason-found-gone", isabelle());
    h.setup();
    let (request_id, _) = update_found_gone(&mut h, "call-1");
    let details = waits_with(&mut h, &request_id, "found_gone", "event_gone");
    assert_eq!(details["private"]["after"], Value::Null);
    h.verify();
}

/// D.7.6, way in `reads_failed`: the read-backs fail until the budget ends; the owner reads
/// `reads_failed`.
#[test]
fn the_owner_reads_reads_failed_for_reads_failed() {
    let mut h = Harness::new("reason-reads-failed", isabelle());
    h.setup();
    let (request_id, answered) = lost(&mut h, CREATE, "call-1");
    let mut due = answered + RECONCILE_FIRST_READ_DELAY_MS;
    for _ in 0..4 {
        let output = tick_at(&mut h, due);
        let jobs = system_jobs(&output);
        assert_eq!(jobs.len(), 1, "expected one reconcile job");
        sends_nothing(&h.prove_system(system_no_report(&jobs[0])));
        if let Some(next) = h
            .raw()
            .query_row(
                "SELECT due_at_ms FROM requests WHERE request_id = ?1",
                [&request_id],
                |row| row.get::<_, Option<i64>>(0),
            )
            .expect("read the due time")
        {
            due = next;
        }
    }
    let details = waits_with(&mut h, &request_id, "reads_failed", "reads_failed");
    assert_eq!(details["private"]["after"], Value::Null);
    h.verify();
}

/// D.7.6, way in `account_disconnected`: an answer lost on an account disconnected while the
/// change was in flight; the owner reads `account_disconnected`.
#[test]
fn the_owner_reads_account_disconnected_for_account_disconnected() {
    let mut h = Harness::new("reason-account-disconnected", isabelle());
    h.setup();
    let (request_id, _, order) = dispatched_create(&mut h, "call-1");
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    sends_nothing(&h.attempt(&order, AttemptReport::NoAnswer));
    let details = waits_with(
        &mut h,
        &request_id,
        "account_disconnected",
        "account_disconnected",
    );
    assert_eq!(details["private"]["after"], Value::Null);
    h.verify();
}

/// R5-73: `owner_resolution_reason` is null in every state but `needs_owner_resolution`,
/// `resolved_as_applied` and `resolved_as_absent`, and a resolution keeps it. A cause is stored
/// only on a move into `needs_owner_resolution`, so the null cases here hold because no other
/// state has a cause to show; the unit test `the_resolution_reason_is_shown_only_in_the_three_states`
/// of the core checks the state gate over every state.
#[test]
fn owner_resolution_reason_is_null_in_every_other_state_and_kept_after_a_resolution() {
    let mut h = Harness::new("reason-other-states", isabelle());
    h.setup();
    let pending = h.pending(1, "call-pending");
    let (dispatching, _, _) = dispatched_create(&mut h, "call-dispatching");
    let (settled, _, order) = dispatched_create(&mut h, "call-settled");
    sends_nothing(&h.attempt(&order, applied_as_approved(&order)));
    let (reconciling, answered) = lost(&mut h, CREATE, "call-reconciling");
    let _ = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let (unknown, _) = lost(&mut h, CREATE, "call-unknown");
    for (request_id, state) in [
        (&pending, "pending_approval"),
        (&dispatching, "dispatching"),
        (&settled, "reconciled"),
        (&unknown, "outcome_unknown"),
        (&reconciling, "reconciling"),
    ] {
        let details = full(&mut h, request_id);
        assert_eq!(
            details["request"]["status"]["state"],
            json!(state),
            "{details}"
        );
        assert_eq!(details["owner_resolution_reason"], Value::Null, "{details}");
    }
    h.verify();

    let mut h = Harness::new("reason-resolved", isabelle());
    h.setup();
    let (applied, _) = update_found_gone(&mut h, "call-applied");
    let (absent, _) = update_found_gone(&mut h, "call-absent");
    for (request_id, resolution) in [(&applied, "applied"), (&absent, "absent")] {
        let params = resolve_params(&mut h, request_id, resolution);
        let _ = h.ok("resolve_outcome", params);
        let details = full(&mut h, request_id);
        assert_eq!(
            details["request"]["status"]["state"],
            json!(format!("resolved_as_{resolution}")),
            "{details}"
        );
        assert_eq!(details["owner_resolution_reason"], json!("event_gone"));
        assert_eq!(
            h.details(request_id)["owner_resolution_reason"],
            json!("event_gone")
        );
    }
    h.verify();
}

/// R5-73: `provider_event` and `notification` are what the change recorded: the event and the
/// notice of a settled create; no event and the notice of a settled delete; the event of a V23
/// answer, or none when the answer named none; and both null for a create found under its
/// reserved id with other content and for a request with no change.
#[test]
fn provider_event_and_notification_are_those_the_change_recorded() {
    let mut h = Harness::new("details-provider-event", isabelle());
    h.setup();
    let pending = h.pending(1, "call-pending");

    let (created, _, order) = dispatched_create(&mut h, "call-create");
    let reserved = order_event_id(&order);
    sends_nothing(&h.attempt(&order, applied_as_approved(&order)));

    let (deleted, _, order) = dispatched_change(&mut h, DELETE, "call-delete");
    sends_nothing(&h.attempt(&order, applied_as_approved(&order)));

    let (differs, _, differs_reserved) = create_that_differs(&mut h, "call-differs", None);

    let (no_event, _, order) = dispatched_create(&mut h, "call-no-event");
    let answer = applied_report(
        None,
        false,
        Some(ReturnedEvent {
            raw: br#"{"id":"unreadable"}"#.to_vec(),
            differs: vec!["event"],
        }),
    );
    sends_nothing(&h.attempt(&order, answer));

    let (found, order) = first_order(&mut h, CREATE, "call-found");
    let found_reserved = order.event_id.as_str().to_owned();
    let read_back = ReadBack::Found {
        revision: "2".to_owned(),
        matches_approved: false,
        evidence: practice_raw(&found_reserved, "2", "Another title").into_bytes(),
    };
    sends_nothing(&h.answer_reconcile(&order, read_back));

    let expected = [
        (&pending, "pending_approval", Value::Null, Value::Null),
        (
            &created,
            "reconciled",
            json!({"event_id": reserved, "revision": "1"}),
            json!("not_requested"),
        ),
        (&deleted, "reconciled", Value::Null, json!("not_requested")),
        (
            &differs,
            "needs_owner_resolution",
            json!({"event_id": differs_reserved, "revision": "1"}),
            json!("not_requested"),
        ),
        (
            &no_event,
            "needs_owner_resolution",
            Value::Null,
            json!("not_requested"),
        ),
        (&found, "needs_owner_resolution", Value::Null, Value::Null),
    ];
    for (request_id, state, event, notification) in expected {
        for details in [full(&mut h, request_id), h.details(request_id)] {
            assert_eq!(
                details["request"]["status"]["state"],
                json!(state),
                "{details}"
            );
            assert_eq!(details["provider_event"], event, "{details}");
            assert_eq!(details["notification"], notification, "{details}");
        }
    }
    h.verify();
}

/// R5-73: a V23 view of exactly `MAX_BEFORE_VIEW_BYTES` is shown as `private.after`; one past
/// it is not kept, and the owner reads null.
#[test]
fn private_after_is_null_when_the_view_passes_its_bound() {
    let mut h = Harness::new("details-after-bound", isabelle());
    h.setup();
    for (call_id, bytes, shown) in [
        ("call-1", MAX_BEFORE_VIEW_BYTES, true),
        ("call-2", MAX_BEFORE_VIEW_BYTES + 1, false),
    ] {
        let (request_id, _, order) = dispatched_create(&mut h, call_id);
        let reserved = order_event_id(&order);
        let view = view_of_size(&reserved, "1", true, bytes);
        sends_nothing(&h.attempt_with_view(
            &order,
            differs_answer(&reserved, "1"),
            Some(record(&view)),
        ));
        let details = waits_with(&mut h, &request_id, "attempt_differs", "applied_differs");
        let expected = if shown { view } else { Value::Null };
        assert_eq!(details["private"]["after"], expected, "{call_id}");
        assert_eq!(details["private"]["before"], Value::Null, "{call_id}");
    }
    h.verify();
}

/// R5-73: a stored after-view that passes `MAX_BEFORE_VIEW_BYTES`, or that does not decode, is
/// read as null, and the before-view stays. The view is put in the stored evidence with a second
/// connection, under the digest of its new content.
#[test]
fn private_after_is_null_when_the_stored_view_passes_its_bound_or_does_not_decode() {
    let mut h = Harness::new("details-after-stored", isabelle());
    h.setup();
    let before = view_of(EVENT, NAMED, CALENDAR, false);
    let after = view_of(EVENT, CHANGED, CALENDAR, false);
    let (request_id, _, order) = dispatched_change_with(&mut h, UPDATE, "call-1", &before);
    sends_nothing(&h.attempt_with_view(
        &order,
        differs_answer(EVENT, CHANGED),
        Some(record(&after)),
    ));
    let details = waits_with(&mut h, &request_id, "attempt_differs", "applied_differs");
    assert_eq!(details["private"]["after"], after);
    assert_eq!(details["private"]["before"], before);

    let evidence_id: String = h
        .raw()
        .query_row(
            "SELECT evidence_id_after FROM effects WHERE request_id = ?1",
            [&request_id],
            |row| row.get(0),
        )
        .expect("read the evidence id");
    let stored: Vec<u8> = h
        .raw()
        .query_row(
            "SELECT content FROM observation_evidence WHERE evidence_id = ?1",
            [&evidence_id],
            |row| row.get(0),
        )
        .expect("read the evidence");
    let stored: Value = serde_json::from_slice(&stored).expect("the evidence is JSON");
    assert_eq!(stored["after"], after, "{stored}");
    for (label, view) in [
        (
            "past",
            view_of_size(EVENT, CHANGED, false, MAX_BEFORE_VIEW_BYTES + 1),
        ),
        ("undecodable", json!({"event_id": 7})),
    ] {
        let mut evidence = stored.clone();
        evidence["after"] = view;
        let content = canonical(&evidence);
        let digest = format!(
            "sha256:{}",
            fabric_desktop_contracts::digest::sha256_hex(&content)
        );
        let changed = h
            .raw()
            .execute(
                "UPDATE observation_evidence SET digest = ?1, content = ?2 WHERE evidence_id = ?3",
                rusqlite::params![digest, content.as_bytes(), evidence_id],
            )
            .expect("rewrite the evidence");
        assert_eq!(changed, 1);
        let details = waits_with(&mut h, &request_id, "attempt_differs", "applied_differs");
        assert_eq!(details["private"]["after"], Value::Null, "{label}");
        assert_eq!(details["private"]["before"], before, "{label}");
    }
    h.verify();
}

/// R5-48 and R5-73: an update whose before-view and V23 after-view together take exactly
/// `MAX_DETAIL_VIEWS_BYTES` shows both; one byte past it, `private.after` is null and the
/// before-view stays.
#[test]
fn private_after_is_null_when_the_two_views_pass_their_joint_bound() {
    let before_bytes = MAX_DETAIL_VIEWS_BYTES / 2;
    for (label, after_bytes, shown) in [
        ("at", MAX_DETAIL_VIEWS_BYTES - before_bytes, true),
        ("past", MAX_DETAIL_VIEWS_BYTES - before_bytes + 1, false),
    ] {
        let mut h = Harness::new(&format!("details-views-{label}"), isabelle());
        h.setup();
        let before = view_of_size(EVENT, NAMED, false, before_bytes);
        let after = view_of_size(EVENT, CHANGED, false, after_bytes);
        let (request_id, _, order) = dispatched_change_with(&mut h, UPDATE, "call-1", &before);
        sends_nothing(&h.attempt_with_view(
            &order,
            differs_answer(EVENT, CHANGED),
            Some(record(&after)),
        ));
        let details = waits_with(&mut h, &request_id, "attempt_differs", "applied_differs");
        assert_eq!(details["private"]["before"], before, "{label}");
        let expected = if shown { after } else { Value::Null };
        assert_eq!(details["private"]["after"], expected, "{label}");
        h.verify();
    }
}

/// D.7.5 check 3 (P2-34): `absent` is refused at `/params/resolution` for a change whose reason
/// is `applied_differs`, by V23 or by a create found with other content; nothing is written,
/// and `applied` is then accepted. After it the full details still show the reason
/// `applied_differs` and the kept view as `private.after` (R5-84).
#[test]
fn resolve_outcome_refuses_absent_for_a_request_that_applied_and_differs() {
    let mut h = Harness::new("resolve-applied-differs", isabelle());
    h.setup();
    let given = view_of("RESERVED", "1", "cal-elsewhere", false);
    let (v23, _, v23_reserved) = create_that_differs(&mut h, "call-1", Some(given));
    let (found, order) = first_order(&mut h, CREATE, "call-2");
    let found_reserved = order.event_id.as_str().to_owned();
    let read_back = ReadBack::Found {
        revision: "2".to_owned(),
        matches_approved: false,
        evidence: practice_raw(&found_reserved, "2", "Another title").into_bytes(),
    };
    let view = view_of(&found_reserved, "2", "cal-elsewhere", false);
    sends_nothing(&h.answer_reconcile_with_view(&order, read_back, Some(record(&view))));
    let cases = [
        (
            &v23,
            "attempt_differs",
            view_of(&v23_reserved, "1", CALENDAR, true),
        ),
        (
            &found,
            "created_found_differs",
            view_of(&found_reserved, "2", CALENDAR, true),
        ),
    ];
    for (request_id, cause, after) in cases {
        let _ = waits_with(&mut h, request_id, cause, "applied_differs");
        let params = resolve_params(&mut h, request_id, "absent");
        let head = h.ledger_head();
        let refusal = h.refused("resolve_outcome", params);
        assert_eq!(refusal["code"], json!("invalid_params"), "{refusal}");
        assert_eq!(refusal["detail"]["pointer"], json!("/params/resolution"));
        let written: Vec<_> = h
            .ledger()
            .into_iter()
            .filter(|r| r.seq > head)
            .map(|r| r.operation_type)
            .collect();
        assert_eq!(written, ["owner.refused"]);
        assert_eq!(h.state(request_id), "needs_owner_resolution");
        let params = resolve_params(&mut h, request_id, "applied");
        let resolved = h.ok("resolve_outcome", params);
        assert_eq!(
            resolved["request"]["status"]["state"],
            json!("resolved_as_applied")
        );
        let details = full(&mut h, request_id);
        assert_eq!(
            details["request"]["status"]["state"],
            json!("resolved_as_applied"),
            "{details}"
        );
        assert_eq!(
            details["owner_resolution_reason"],
            json!("applied_differs"),
            "{details}"
        );
        assert_eq!(details["private"]["after"], after, "{details}");
    }
    h.verify();
}

/// D.7.5 check 1: a request the broker does not have is `not_found`.
#[test]
fn resolve_outcome_answers_not_found_for_an_unknown_request() {
    let mut h = Harness::new("resolve-not-found", isabelle());
    h.setup();
    let refusal = h.refused(
        "resolve_outcome",
        json!({"request_id": "request-unknown", "expected_revision": 1,
               "resolution": "applied"}),
    );
    assert_eq!(refusal["code"], json!("not_found"), "{refusal}");
    h.verify();
}

/// D.7.5 check 2: another revision than the request's, or a request in another state than
/// `needs_owner_resolution`, is `stale_request`; nothing moves.
#[test]
fn resolve_outcome_answers_stale_request_for_another_revision_or_state() {
    let mut h = Harness::new("resolve-stale", isabelle());
    h.setup();
    let (waiting, _) = update_found_gone(&mut h, "call-1");
    let mut params = resolve_params(&mut h, &waiting, "applied");
    let revision = params["expected_revision"].as_u64().expect("a revision");
    params["expected_revision"] = json!(revision - 1);
    let refusal = h.refused("resolve_outcome", params);
    assert_eq!(refusal["code"], json!("stale_request"), "{refusal}");
    assert_eq!(h.state(&waiting), "needs_owner_resolution");

    let (unknown, _) = lost(&mut h, CREATE, "call-2");
    let params = resolve_params(&mut h, &unknown, "absent");
    let refusal = h.refused("resolve_outcome", params);
    assert_eq!(refusal["code"], json!("stale_request"), "{refusal}");
    assert_eq!(h.state(&unknown), "outcome_unknown");
    h.verify();
}

/// D.7.5 and R5-68: a change whose reason allows both is resolved as applied or as absent in one
/// commit `owner.resolve_outcome` correlated to the request: its one-request grant ends
/// `consumed`, the grant notice comes before the request notice, and the result's
/// `commit_sequence` is the request notice's sequence. A repeated command is answered from the
/// stored answer and writes nothing.
#[test]
fn resolve_outcome_ends_a_request_as_applied_or_absent() {
    let mut h = Harness::new("resolve-both", isabelle());
    h.setup();
    let _ = h.subscribe();
    for (call_id, resolution) in [("call-1", "applied"), ("call-2", "absent")] {
        let (request_id, grant) = update_found_gone(&mut h, call_id);
        let params = resolve_params(&mut h, &request_id, resolution);
        let command_id = format!("resolve-{call_id}");
        let head = h.ledger_head();
        let (response, output) = h.send(&command_id, "resolve_outcome", params.clone());
        let answer = result(&response);
        let state = format!("resolved_as_{resolution}");
        assert_eq!(answer["request"]["status"]["state"], json!(state));
        assert_eq!(answer["request"]["request_id"], json!(request_id));

        let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].operation_type, "owner.resolve_outcome");
        assert_eq!(rows[0].correlation_id.as_deref(), Some(request_id.as_str()));
        assert_eq!(
            h.operations(rows[0].seq),
            [
                "grant_ended",
                "counter_raised",
                "request_moved",
                "command_answered"
            ]
        );

        let notices = notices(&output);
        let kinds: Vec<_> = notices
            .iter()
            .map(|n| n["change"]["kind"].as_str().expect("a kind").to_owned())
            .collect();
        assert_eq!(kinds, ["grant", "request"], "{notices:?}");
        assert_eq!(notices[0]["change"]["grant"]["grant_id"], json!(grant));
        assert_eq!(
            notices[0]["change"]["grant"]["ended"]["reason"],
            json!("consumed")
        );
        assert_eq!(answer["commit_sequence"], notices[1]["sequence"]);
        assert_eq!(notices[1]["change"]["request"], answer["request"]);
        assert!(!h.live_grants().contains(&grant));

        // The same command again: the stored answer, byte for byte, and nothing written.
        let head = h.ledger_head();
        let (again, output) = h.send(&command_id, "resolve_outcome", params);
        assert_eq!(again, response);
        assert!(notices_of(&output, "request").is_empty());
        assert_eq!(h.ledger_head(), head);
        assert_eq!(h.state(&request_id), state);
    }
    h.verify();
}
