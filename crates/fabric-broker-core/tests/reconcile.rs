//! Reconciliation (phase 2 design D.7.1 to D.7.4, D.5, D.6.2, B.11.3, B.13; rulings R5-56 to
//! R5-67 and R5-76): when a change whose outcome is unknown is due for a read, the gate of a
//! read, the commits of one read, the read-back's answer and what it leads to by the table of
//! D.7.3, the failed reads and their budget, the re-proofs of one read, recovery's due times, a
//! rule checker that becomes ready, and a disconnected account (D.7.1, D.8.3 steps 1 and 3,
//! R5-69).

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    AttemptReport, DispatchOrder, ObserveAnswer, OrderProof, ProverIdentity, ProverKind,
    ProverStatus, ReadBack, ReadFailure, ReconcileDone, ReconcileOrder, ReturnedEvent,
    SystemProofJob,
};
use fabric_broker_core::{
    Attachments, Input, ORDER_WATCHDOG_MARGIN_MS, Output, PROOF_WATCHDOG_MS, PROVIDER_CALL_MS,
    ProviderKind, RECONCILE_FIRST_READ_DELAY_MS, RECONCILE_SECOND_READ_MS, REOPEN_INTERVAL_MS,
};
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::common::FailureCode;
use fabric_desktop_contracts::owner::{Account, ProofPurpose};
use fabric_desktop_contracts::scalar::Digest;
use fabric_storage::{
    MAX_EVIDENCE_BYTES, Mutation, ObservationOutcome, ObservationPurpose, ObservationRow,
    SystemAction,
};
use serde_json::{Value, json};

/// The event the changes name.
const EVENT: &str = "evt-fabric-0042";
/// The revision they name.
const NAMED: &str = "3181161799000000";
/// The tools that name an event.
const UPDATE: &str = "fabric_calendar_propose_update";
const DELETE: &str = "fabric_calendar_propose_delete";

/// The operations of the commit that starts a read from `outcome_unknown`: the move to
/// `reconciling`, then the due time of the system proof.
const READ_FROM_UNKNOWN: [&str; 2] = ["request_moved", "request_scheduled"];
/// The operations of a commit that records a system proof and sends its order, or starts a new
/// proof after a changed fence, or counts a failed read of a recorded proof.
const RECORDED: [&str; 2] = ["system_proof_recorded", "request_scheduled"];
/// The operations of a commit that only sets a due time.
const SCHEDULED: [&str; 1] = ["request_scheduled"];

/// The arguments of `tool` naming `EVENT` at `NAMED` on `CALENDAR`, notifying nobody.
fn params(tool: &str) -> Value {
    params_notifying(tool, "none")
}

/// The arguments of `tool` naming `EVENT` at `NAMED` on `CALENDAR`, with `send_updates`.
fn params_notifying(tool: &str, send_updates: &str) -> Value {
    let event = json!({"event_id": EVENT, "revision": NAMED});
    match tool {
        UPDATE => json!({"account_id": ACCOUNT, "calendar_id": CALENDAR, "event": event,
                         "changes": {"title": "Design review", "start": null, "end": null,
                                     "description": null, "location": null},
                         "send_updates": send_updates, "task": "Rename the event."}),
        DELETE => json!({"account_id": ACCOUNT, "calendar_id": CALENDAR, "event": event,
                         "send_updates": send_updates, "task": "Remove the event."}),
        other => panic!("{other} is not played here"),
    }
}

/// A create approved for one request and handed off: its request and its order.
fn dispatched_create(h: &mut Harness, call_id: &str) -> (String, DispatchOrder) {
    let (request_id, grant, fresh) = h.approved(1, call_id, "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    (request_id, order)
}

/// A change of `EVENT` by `tool`, observed at `NAMED`, asked, approved for one request,
/// observed again and handed off: its request and its order.
fn dispatched_change(h: &mut Harness, tool: &str, call_id: &str) -> (String, DispatchOrder) {
    dispatched_with(h, tool, params(tool), call_id)
}

/// A change of `EVENT` by `tool` with the arguments `params`, observed at `NAMED`, asked,
/// approved for one request, observed again and handed off: its request and its order.
fn dispatched_with(
    h: &mut Harness,
    tool: &str,
    params: Value,
    call_id: &str,
) -> (String, DispatchOrder) {
    let (reply, output) = h.call(1, call_id, tool, params);
    let request_id = request_id_of(&reply);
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
    (request_id, order)
}

/// The core clock now: the raw clock, which the tests only move forward.
fn now_ms(h: &Harness) -> i64 {
    i64::try_from(h.now).expect("a time fits")
}

/// A create whose answer was lost: its request and the time of the answer's commit.
fn lost_create(h: &mut Harness, call_id: &str) -> (String, i64) {
    let (request_id, order) = dispatched_create(h, call_id);
    let answered = now_ms(h);
    let output = h.attempt(&order, AttemptReport::NoAnswer);
    assert!(output.jobs.is_empty(), "a lost answer sent a job");
    assert_eq!(h.state(&request_id), "outcome_unknown");
    (request_id, answered)
}

/// The stored due time of `request_id`, read with a second connection.
fn due_of(h: &Harness, request_id: &str) -> Option<i64> {
    h.raw()
        .query_row(
            "SELECT due_at_ms FROM requests WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .expect("read the due time")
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

/// The rows written after `head`: their operation types and operations, in order.
fn rows_after(h: &Harness, head: i64) -> Vec<(String, Vec<String>)> {
    h.ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| (r.operation_type.clone(), h.operations(r.seq)))
        .collect()
}

/// One row of `operation_type` with exactly `operations`.
fn row(operation_type: &str, operations: &[&str]) -> (String, Vec<String>) {
    (
        operation_type.to_owned(),
        operations.iter().map(|o| (*o).to_owned()).collect(),
    )
}

/// The one system job in `output`, a reconcile serving `request_id` that expects
/// `reconciling`.
fn reconcile_job(output: &Output, request_id: &str) -> SystemProofJob {
    assert!(output.halt.is_none(), "halted: {:?}", output.halt);
    let jobs = system_jobs(output);
    assert_eq!(jobs.len(), 1, "expected one system job");
    let job = jobs.into_iter().next().expect("one job");
    assert!(
        matches!(job.action, SystemAction::Reconcile { .. }),
        "{:?}",
        job.action
    );
    assert_eq!(
        job.serves.as_ref().map(|r| r.as_str()),
        Some(request_id),
        "the job serves another request"
    );
    assert_eq!(
        job.expects,
        Some(fabric_desktop_contracts::RequestState::Reconciling)
    );
    job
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

/// Moves the clock to `due` and ticks; first one millisecond before it, where nothing may
/// happen. Returns the output at `due`.
fn tick_at(h: &mut Harness, due: i64) -> Output {
    h.now = u64::try_from(due - 1).expect("a time fits");
    let head = h.ledger_head();
    let early = h.tick();
    sends_nothing(&early);
    assert_eq!(h.ledger_head(), head, "the read started early");
    h.now = u64::try_from(due).expect("a time fits");
    h.tick()
}

/// Rewrites the account `ACCOUNT` of the stopped broker's store with `change` applied to its
/// record, at the next revision.
fn change_account(h: &mut Harness, change: impl FnOnce(&mut Value)) {
    let account = h.read(|r| r.account(&id(ACCOUNT))).expect("the account");
    let mut value = serde_json::to_value(&account).expect("an account serializes");
    change(&mut value);
    value["revision"] = json!(account.revision.get() + 1);
    let account: Account = record(&value);
    h.write(vec![Mutation::AccountPut { account }]);
}

/// The revision of `EVENT` after another change than the one approved.
const MOVED: &str = "3181161799000100";
/// The operations of a read-back that finds the change applied: the reconcile row, the event,
/// the move to `applied`, the end of the one-request grant and its epoch, the move to
/// `reconciled`.
const APPLIED_READ: [&str; 6] = [
    "observation_recorded",
    "effect_event_recorded",
    "request_moved",
    "grant_ended",
    "counter_raised",
    "request_moved",
];
/// The operations of a read-back that waits for the owner: the reconcile row, the move to
/// `needs_owner_resolution` and its cause.
const OWNER_READ: [&str; 3] = [
    "observation_recorded",
    "request_moved",
    "resolution_cause_recorded",
];
/// The operations of a read-back that finds the change not made yet: the reconcile row and the
/// due time of the next read.
const NOT_YET: [&str; 2] = ["observation_recorded", "request_scheduled"];
/// The operations of a read-back that concludes the change is absent: the reconcile row, the
/// end of the one-request grant and its epoch, the move to `absence_confirmed`.
const ABSENT_READ: [&str; 4] = [
    "observation_recorded",
    "grant_ended",
    "counter_raised",
    "request_moved",
];
/// The operations of the commit that ends the reads at the end of the budget.
const READS_FAILED: [&str; 2] = ["request_moved", "resolution_cause_recorded"];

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

/// A read-back that found `event_id` at `revision`, matching the approval or not, with the
/// practice provider's text of it titled `title`.
fn found_back(event_id: &str, revision: &str, matches: bool, title: &str) -> ReadBack {
    ReadBack::Found {
        revision: revision.to_owned(),
        matches_approved: matches,
        evidence: practice_raw(event_id, revision, title).into_bytes(),
    }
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
        "title": "Another title", "location": null, "description": null, "attendees": null,
        "organizer": null, "own_response": null
    })
}

/// The evidence with no view: `{"before": null, "raw": raw}` in canonical form.
fn without_after(raw: &str) -> String {
    canonical(&json!({"before": null, "raw": raw}))
}

/// The evidence with a kept view: `{"after": view, "before": null, "raw": raw}` in canonical
/// form.
fn with_after(view: &Value, raw: &str) -> String {
    canonical(&json!({"after": view, "before": null, "raw": raw}))
}

/// A change by `tool` (`CREATE`, `UPDATE` or `DELETE`, notifying nobody) whose answer was lost:
/// its request and the time of the answer's commit.
fn lost(h: &mut Harness, tool: &str, call_id: &str) -> (String, i64) {
    let (request_id, order) = if tool == CREATE {
        dispatched_create(h, call_id)
    } else {
        dispatched_change(h, tool, call_id)
    };
    let answered = now_ms(h);
    sends_nothing(&h.attempt(&order, AttemptReport::NoAnswer));
    assert_eq!(h.state(&request_id), "outcome_unknown");
    (request_id, answered)
}

/// The reconcile order of the one reconcile job in `output`, permitted by Isabelle.
fn permitted(h: &mut Harness, output: &Output, request_id: &str) -> ReconcileOrder {
    let job = reconcile_job(output, request_id);
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    let mut orders = reconcile_orders(&output);
    assert_eq!(orders.len(), 1, "the permit sent no order");
    orders.remove(0)
}

/// The read of `request_id` due at `due`, up to its order.
fn read_at(h: &mut Harness, request_id: &str, due: i64) -> ReconcileOrder {
    let output = tick_at(h, due);
    permitted(h, &output, request_id)
}

/// The first reconcile order of a change by `tool` whose answer was lost.
fn first_order(h: &mut Harness, tool: &str) -> (String, ReconcileOrder) {
    let (request_id, answered) = lost(h, tool, "call-1");
    let order = read_at(h, &request_id, answered + RECONCILE_FIRST_READ_DELAY_MS);
    (request_id, order)
}

/// The system proof that permits `order`.
fn proof_of(order: &ReconcileOrder) -> String {
    match &order.proof {
        OrderProof::System { proof_id, .. } => proof_id.as_str().to_owned(),
        OrderProof::Agent(_) => panic!("a reconcile rests on a system proof"),
    }
}

/// Plays `read_back` to `order` with `view` and returns the one row it wrote; nothing is sent.
fn answer_with_view(
    h: &mut Harness,
    order: &ReconcileOrder,
    read_back: ReadBack,
    view: Option<Value>,
) -> (String, Vec<String>) {
    let head = h.ledger_head();
    let output = h.answer_reconcile_with_view(order, read_back, view.map(|v| record(&v)));
    sends_nothing(&output);
    let rows = rows_after(h, head);
    assert_eq!(rows.len(), 1, "the answer wrote {rows:?}");
    let written = h.ledger().into_iter().last().expect("the row");
    assert_eq!(
        written.correlation_id.as_deref(),
        Some(order.request_id.as_str())
    );
    rows.into_iter().next().expect("one row")
}

/// Plays `read_back` to `order` with no view and returns the one row it wrote.
fn answer(h: &mut Harness, order: &ReconcileOrder, read_back: ReadBack) -> (String, Vec<String>) {
    answer_with_view(h, order, read_back, None)
}

/// The latest observation of `request_id`, read with a second connection: its purpose,
/// outcome, revision, match, evidence id, proof id, event id and time.
fn latest_row(h: &Harness, request_id: &str) -> Value {
    h.raw()
        .query_row(
            "SELECT purpose, outcome, revision, matches_approved, evidence_id, proof_id, event_id, \
             observed_at_ms, facts FROM observations WHERE request_id = ?1 \
             ORDER BY observed_at_ms DESC, rowid DESC LIMIT 1",
            [request_id],
            |row| {
                Ok(json!({
                    "purpose": row.get::<_, String>(0)?,
                    "outcome": row.get::<_, String>(1)?,
                    "revision": row.get::<_, Option<String>>(2)?,
                    "matches_approved": row.get::<_, Option<i64>>(3)?,
                    "evidence_id": row.get::<_, Option<String>>(4)?,
                    "proof_id": row.get::<_, String>(5)?,
                    "event_id": row.get::<_, String>(6)?,
                    "observed_at_ms": row.get::<_, i64>(7)?,
                    "facts": row.get::<_, Option<String>>(8)?,
                }))
            },
        )
        .expect("read the latest observation")
}

/// The number of reconcile rows of `request_id`.
fn reconcile_rows(h: &Harness, request_id: &str) -> i64 {
    h.raw()
        .query_row(
            "SELECT count(*) FROM observations WHERE request_id = ?1 AND purpose = 'reconcile'",
            [request_id],
            |row| row.get(0),
        )
        .expect("count the reconcile rows")
}

/// The content of the evidence row `evidence_id`, read with a second connection.
fn evidence_of(h: &Harness, evidence_id: &str) -> String {
    let content: Vec<u8> = h
        .raw()
        .query_row(
            "SELECT content FROM observation_evidence WHERE evidence_id = ?1",
            [evidence_id],
            |row| row.get(0),
        )
        .expect("read the evidence");
    String::from_utf8(content).expect("UTF-8 evidence")
}

/// The number of evidence rows.
fn evidence_rows(h: &Harness) -> i64 {
    h.raw()
        .query_row("SELECT count(*) FROM observation_evidence", [], |row| {
            row.get(0)
        })
        .expect("count the evidence")
}

/// The event columns of `request_id`'s effect: the event id and revision recorded, the
/// notification and the evidence the attempt named.
fn effect_event(h: &Harness, request_id: &str) -> Value {
    h.raw()
        .query_row(
            "SELECT event_id_after, revision_after, notification, evidence_id_after FROM effects \
             WHERE request_id = ?1",
            [request_id],
            |row| {
                Ok(json!({
                    "event_id": row.get::<_, Option<String>>(0)?,
                    "revision": row.get::<_, Option<String>>(1)?,
                    "notification": row.get::<_, Option<String>>(2)?,
                    "evidence_id": row.get::<_, Option<String>>(3)?,
                }))
            },
        )
        .expect("read the effect")
}

/// The event columns of an effect with nothing recorded.
fn nothing_recorded() -> Value {
    json!({"event_id": null, "revision": null, "notification": null, "evidence_id": null})
}

/// Asserts that the latest observation of `request_id` is a reconcile row permitted by the proof
/// of `order`, of the event `event_id`, with `outcome`, `revision` and `matches`, written now;
/// returns its evidence id.
fn assert_reconcile_row(
    h: &Harness,
    request_id: &str,
    order: &ReconcileOrder,
    outcome: &str,
    revision: Option<&str>,
    matches: Option<bool>,
) -> Option<String> {
    let row = latest_row(h, request_id);
    assert_eq!(row["purpose"], "reconcile", "{row}");
    assert_eq!(row["outcome"], outcome, "{row}");
    assert_eq!(row["revision"], json!(revision), "{row}");
    assert_eq!(
        row["matches_approved"],
        json!(matches.map(i64::from)),
        "{row}"
    );
    assert_eq!(row["proof_id"], proof_of(order), "{row}");
    assert_eq!(row["event_id"], order.event_id.as_str(), "{row}");
    assert_eq!(row["observed_at_ms"], now_ms(h), "{row}");
    assert_eq!(row["facts"], Value::Null, "{row}");
    assert_eq!(row["evidence_id"].is_string(), outcome == "found", "{row}");
    row["evidence_id"].as_str().map(ToOwned::to_owned)
}

/// Makes `request_id` due at `due` with a second connection: no path of the broker makes a
/// second read come early, so a test does it by hand. The next commit of the request sets its
/// due time again.
fn set_due(h: &Harness, request_id: &str, due: i64) {
    h.raw()
        .execute(
            "UPDATE requests SET due_at_ms = ?2 WHERE request_id = ?1",
            rusqlite::params![request_id, due],
        )
        .expect("set the due time");
}

/// D.7.1 and R5-59: each of the four ways into `outcome_unknown` from an attempt (no answer,
/// the dispatch watchdog, a mismatched `Applied`, an unconfirmed delete) makes the request due
/// `RECONCILE_FIRST_READ_DELAY_MS` after the commit that moved it, and not one millisecond
/// before: then its read starts with a reconcile system proof.
#[test]
fn a_lost_answer_is_due_for_its_first_read_ten_seconds_after_its_commit() {
    let mut h = Harness::new("reconcile-due", isabelle());
    h.setup();

    let (watched, order) = dispatched_create(&mut h, "call-1");
    let watchdog = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    h.now = watchdog;
    sends_nothing(&h.tick());
    assert_eq!(h.state(&watched), "outcome_unknown");
    let watched_at = now_ms(&h);

    h.advance(1_000);
    let (lost, answered) = lost_create(&mut h, "call-2");

    h.advance(1_000);
    let (mismatched, order) = dispatched_create(&mut h, "call-3");
    let mismatched_at = now_ms(&h);
    sends_nothing(&h.attempt(
        &order,
        applied_report(Some(("fabricother", "1")), true, None),
    ));
    assert_eq!(h.state(&mismatched), "outcome_unknown");

    h.advance(1_000);
    let (deleted, order) = dispatched_change(&mut h, DELETE, "call-4");
    let deleted_at = now_ms(&h);
    sends_nothing(&h.attempt(&order, applied_report(None, false, None)));
    assert_eq!(h.state(&deleted), "outcome_unknown");

    let expected = [
        (&watched, watched_at),
        (&lost, answered),
        (&mismatched, mismatched_at),
        (&deleted, deleted_at),
    ];
    for (request_id, at) in expected {
        assert_eq!(
            due_of(&h, request_id),
            Some(at + RECONCILE_FIRST_READ_DELAY_MS),
            "{request_id}"
        );
    }
    for (request_id, at) in expected {
        let output = tick_at(&mut h, at + RECONCILE_FIRST_READ_DELAY_MS);
        let _ = reconcile_job(&output, request_id);
        assert_eq!(h.state(request_id), "reconciling");
    }
    h.verify();
}

/// D.7.2 step 1 and R5-61 (1): a change in `dispatching` at a disconnect runs on; when a restart
/// lost its answer, recovery moves it to `outcome_unknown` with a due time, and when it is due
/// it moves `outcome_unknown -> reconciling -> needs_owner_resolution` in one `request.advance`
/// commit, with the stored cause `account_disconnected`; nothing is read and no due time is
/// left.
#[test]
fn a_lost_answer_of_a_disconnected_account_ends_needs_owner_resolution_account_disconnected() {
    let mut h = Harness::new("reconcile-disconnected", isabelle());
    h.setup();
    let (request_id, _) = dispatched_create(&mut h, "call-1");
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    assert_eq!(h.state(&request_id), "dispatching");
    let started = now_ms(&h);
    sends_nothing(&h.restart());
    assert_eq!(h.state(&request_id), "outcome_unknown");
    let head = h.ledger_head();
    let output = tick_at(&mut h, started + RECONCILE_FIRST_READ_DELAY_MS);
    sends_nothing(&output);
    assert_eq!(
        rows_after(&h, head),
        [row(
            "request.advance",
            &[
                "request_moved",
                "request_moved",
                "resolution_cause_recorded"
            ]
        )]
    );
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    assert_eq!(
        cause_of(&h, &request_id).as_deref(),
        Some("account_disconnected")
    );
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(observation_rows(&h, &request_id), 0);
    h.verify();
}

/// R5-59: an answer that leaves the outcome unknown on an account disconnected while the
/// change was in flight goes on to `needs_owner_resolution` in the attempt's own commit, with
/// the cause `account_disconnected` and no due time.
#[test]
fn an_unknown_outcome_on_a_disconnected_account_goes_to_the_owner_in_the_answers_commit() {
    let mut h = Harness::new("reconcile-disconnected-answer", isabelle());
    h.setup();
    let (lost, lost_order) = dispatched_create(&mut h, "call-1");
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    let head = h.ledger_head();
    sends_nothing(&h.attempt(&lost_order, AttemptReport::NoAnswer));
    assert_eq!(
        rows_after(&h, head),
        [row(
            "request.attempt",
            &[
                "attempt_finished",
                "request_moved",
                "request_moved",
                "request_moved",
                "resolution_cause_recorded"
            ]
        )]
    );
    assert_eq!(h.state(&lost), "needs_owner_resolution");
    assert_eq!(cause_of(&h, &lost).as_deref(), Some("account_disconnected"));
    assert_eq!(due_of(&h, &lost), None);
    assert_eq!(observation_rows(&h, &lost), 0);
    h.verify();
}

/// D.7.1 and R5-59: the dispatch watchdog of a change whose account was disconnected while it
/// was in flight is handled as no answer: its commit goes on to `needs_owner_resolution` with
/// the cause `account_disconnected` and no due time, and nothing is read.
#[test]
fn the_dispatch_watchdog_on_a_disconnected_account_goes_to_the_owner_in_its_commit() {
    let mut h = Harness::new("reconcile-disconnected-watchdog", isabelle());
    h.setup();
    let (watched, order) = dispatched_create(&mut h, "call-1");
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    let watchdog = i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).expect("fits");
    let head = h.ledger_head();
    sends_nothing(&tick_at(&mut h, watchdog));
    assert_eq!(
        rows_after(&h, head),
        [row(
            "request.attempt",
            &[
                "attempt_finished",
                "request_moved",
                "request_moved",
                "request_moved",
                "resolution_cause_recorded"
            ]
        )]
    );
    assert_eq!(h.state(&watched), "needs_owner_resolution");
    assert_eq!(
        cause_of(&h, &watched).as_deref(),
        Some("account_disconnected")
    );
    assert_eq!(due_of(&h, &watched), None);
    assert_eq!(observation_rows(&h, &watched), 0);
    // A late answer of the order is ignored.
    let head = h.ledger_head();
    sends_nothing(&h.attempt(&order, AttemptReport::NoAnswer));
    assert_eq!(h.ledger_head(), head);
    h.verify();
}

/// D.7.1, D.7.6 and R5-59: a fitting, unconfirmed answer (V23) on an account disconnected while
/// the change was in flight keeps the cause `attempt_differs`, because the change was made: the
/// attempt's commit records the event and moves the request by the one edge to
/// `needs_owner_resolution`, with no due time and no read.
#[test]
fn a_v23_answer_on_a_disconnected_account_ends_attempt_differs() {
    let mut h = Harness::new("reconcile-disconnected-v23", isabelle());
    h.setup();
    let (differs, differs_order) = dispatched_create(&mut h, "call-1");
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    let reserved = order_event_id(&differs_order);
    let head = h.ledger_head();
    sends_nothing(&h.attempt(
        &differs_order,
        applied_report(
            Some((&reserved, "1")),
            false,
            Some(ReturnedEvent {
                raw: b"{}".to_vec(),
                differs: vec!["title"],
            }),
        ),
    ));
    assert_eq!(
        rows_after(&h, head),
        [row(
            "request.attempt",
            &[
                "attempt_finished",
                "effect_event_recorded",
                "request_moved",
                "resolution_cause_recorded"
            ]
        )]
    );
    assert_eq!(h.state(&differs), "needs_owner_resolution");
    assert_eq!(cause_of(&h, &differs).as_deref(), Some("attempt_differs"));
    assert_eq!(due_of(&h, &differs), None);
    assert_eq!(observation_rows(&h, &differs), 0);
    h.verify();
}

/// R5-61 (1): an account in another state than connected or disconnected gives the read no due
/// time; nothing is read and the request stays in `outcome_unknown`.
#[test]
fn a_read_on_an_account_that_is_not_connected_waits_with_no_due_time() {
    let mut h = Harness::new("reconcile-not-connected", isabelle());
    h.setup();
    let (request_id, _) = lost_create(&mut h, "call-1");
    h.kill();
    change_account(&mut h, |account| {
        account["state"] = json!("reauthentication_required");
    });
    let started = now_ms(&h);
    sends_nothing(&h.start());
    let head = h.ledger_head();
    let output = tick_at(&mut h, started + RECONCILE_FIRST_READ_DELAY_MS);
    sends_nothing(&output);
    assert_eq!(rows_after(&h, head), [row("request.advance", &SCHEDULED)]);
    assert_eq!(h.state(&request_id), "outcome_unknown");
    assert_eq!(due_of(&h, &request_id), None);
    h.verify();
}

/// R5-61 (2): a run that cannot carry the action out gives the read no due time.
#[test]
fn a_read_in_a_run_that_cannot_carry_the_action_out_waits_with_no_due_time() {
    let mut h = Harness::new("reconcile-no-provider", isabelle());
    h.setup();
    let (request_id, _) = lost_create(&mut h, "call-1");
    h.kill();
    h.attachments = isabelle_without_provider();
    let started = now_ms(&h);
    sends_nothing(&h.start());
    let head = h.ledger_head();
    let output = tick_at(&mut h, started + RECONCILE_FIRST_READ_DELAY_MS);
    sends_nothing(&output);
    assert_eq!(rows_after(&h, head), [row("request.advance", &SCHEDULED)]);
    assert_eq!(h.state(&request_id), "outcome_unknown");
    assert_eq!(due_of(&h, &request_id), None);
    h.verify();
}

/// R5-61 (3) and R5-64: a rule checker that is not ready gives the read no due time and drops
/// the request's failed reads: after one failed read and a wait for the checker, the next
/// failed read is the first again, due at the plan's first wait.
#[test]
fn a_read_while_the_rule_checker_is_not_ready_waits_and_forgets_the_failed_reads() {
    let mut h = Harness::new("reconcile-not-ready", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let job = reconcile_job(&output, &request_id);
    sends_nothing(&h.prove_system(system_no_report(&job)));
    let retry = now_ms(&h) + 2_000;
    assert_eq!(due_of(&h, &request_id), Some(retry));

    sends_nothing(&h.handle(Input::ProverHealth(ProverStatus::Starting)));
    let head = h.ledger_head();
    let output = tick_at(&mut h, retry);
    sends_nothing(&output);
    assert_eq!(rows_after(&h, head), [row("request.advance", &SCHEDULED)]);
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(h.state(&request_id), "reconciling");

    h.advance(1_000);
    let output = h.handle(Input::ProverHealth(ProverStatus::Ready));
    let job = reconcile_job(&output, &request_id);
    sends_nothing(&h.prove_system(system_no_report(&job)));
    assert_eq!(due_of(&h, &request_id), Some(now_ms(&h) + 2_000));
    h.verify();
}

/// R5-93: a prover status told while the store is unavailable is kept, and the reopened core
/// starts from it. The run starts with the Isabelle checker starting and its store in use; the
/// checker becomes ready before the store opens; once the store reopens, the change in doubt
/// that recovery found is read at its due time with no further status, and the owner reads the
/// checker as ready.
#[test]
fn a_rule_checker_ready_while_the_store_was_unavailable_is_ready_after_the_reopen() {
    let mut h = Harness::new("reconcile-reopen-ready", isabelle());
    h.setup();
    let (request_id, _) = lost_create(&mut h, "call-1");
    h.kill();
    h.attachments = isabelle_starting();

    let held = h.open_store();
    h.advance(1_000);
    let started = h.now;
    sends_nothing(&h.start());
    assert!(!h.broker().store_ready());
    sends_nothing(&h.handle(Input::ProverHealth(ProverStatus::Ready)));
    assert!(!h.broker().store_ready());

    held.close().expect("release the store");
    h.now = started + REOPEN_INTERVAL_MS + 1;
    let reopened = now_ms(&h);
    let (response, output) = h.owner("get_snapshot", json!({}));
    sends_nothing(&output);
    assert!(h.broker().store_ready());
    assert_eq!(result(&response)["health"]["prover"], json!("ready"));
    assert_eq!(h.state(&request_id), "outcome_unknown");
    assert_eq!(
        due_of(&h, &request_id),
        Some(reopened + RECONCILE_FIRST_READ_DELAY_MS)
    );

    let head = h.ledger_head();
    let output = tick_at(&mut h, reopened + RECONCILE_FIRST_READ_DELAY_MS);
    let _ = reconcile_job(&output, &request_id);
    assert_eq!(
        rows_after(&h, head),
        [row("request.advance", &READ_FROM_UNKNOWN)]
    );
    assert_eq!(h.state(&request_id), "reconciling");
    h.verify();
}

/// R5-61 (3): only an Isabelle checker lets a read start. A run whose checker is the synthetic
/// classifier, ready, and whose provider can carry the action out gives the read no due time:
/// nothing is read and the request stays in `outcome_unknown`. The same holds for a run with the
/// practice provider and no checker attached.
#[test]
fn a_read_in_a_run_whose_rule_checker_is_not_isabelle_waits_with_no_due_time() {
    for (label, attachments) in [
        (
            "reconcile-synthetic",
            Attachments {
                prover: Some(ProverIdentity {
                    kind: ProverKind::Synthetic,
                    health: ProverStatus::Ready,
                }),
                provider: Some(ProviderKind::Practice),
            },
        ),
        (
            "reconcile-provider-only",
            Attachments {
                prover: None,
                provider: Some(ProviderKind::Practice),
            },
        ),
    ] {
        let mut h = Harness::new(label, isabelle());
        h.setup();
        let (request_id, _) = lost_create(&mut h, "call-1");
        h.kill();
        h.attachments = attachments;
        let started = now_ms(&h);
        sends_nothing(&h.start());
        let head = h.ledger_head();
        let output = tick_at(&mut h, started + RECONCILE_FIRST_READ_DELAY_MS);
        sends_nothing(&output);
        assert_eq!(
            rows_after(&h, head),
            [row("request.advance", &SCHEDULED)],
            "{label}"
        );
        assert_eq!(h.state(&request_id), "outcome_unknown", "{label}");
        assert_eq!(due_of(&h, &request_id), None, "{label}");
        h.verify();
    }
}

/// R5-61: a paused agent and a calendar no longer selected do not stop a read: the theory asks
/// neither of `System_reconcile`. The read's system proof starts and its permit sends the order.
#[test]
fn a_paused_agent_and_a_calendar_no_longer_selected_do_not_stop_a_read() {
    let mut h = Harness::new("reconcile-paused", isabelle());
    h.setup();
    let (request_id, _) = lost_create(&mut h, "call-1");
    let _ = h.pause(AGENT, true);
    h.kill();
    change_account(&mut h, |account| {
        for calendar in account["calendars"].as_array_mut().expect("the calendars") {
            if calendar["calendar_id"] == json!(CALENDAR) {
                calendar["selected"] = json!(false);
            }
        }
    });
    let started = now_ms(&h);
    sends_nothing(&h.start());
    let output = tick_at(&mut h, started + RECONCILE_FIRST_READ_DELAY_MS);
    let job = reconcile_job(&output, &request_id);
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    assert_eq!(reconcile_orders(&output).len(), 1);
    assert_eq!(h.state(&request_id), "reconciling");
    h.verify();
}

/// D.7.2 steps 2 and 3, R5-62: the commits of one read up to its order. A `request.advance`
/// moves the request to `reconciling` and starts the system proof on `Reconcile` of the
/// effect's calendar and target, due at its deadline plus 1; the `system.proof` commit records
/// the permit, names it as its cause, and sends the order with the approved action, its revision
/// (none for a create), the system proof and a deadline, the request due at the order's
/// watchdog. Each commit is correlated to the request and its operations are pinned.
#[test]
fn one_read_proves_its_reconcile_and_sends_its_order() {
    let mut h = Harness::new("reconcile-one-read", isabelle());
    h.setup();
    let (create, create_order) = dispatched_create(&mut h, "call-1");
    let reserved = order_event_id(&create_order);
    let create_at = now_ms(&h);
    sends_nothing(&h.attempt(&create_order, AttemptReport::NoAnswer));
    let (update, update_order) = dispatched_change(&mut h, UPDATE, "call-2");
    let update_at = now_ms(&h);
    sends_nothing(&h.attempt(&update_order, AttemptReport::NoAnswer));
    let cases = [
        (&create, &create_order, reserved.as_str(), None),
        (&update, &update_order, EVENT, Some(NAMED.to_owned())),
    ];
    let observed = [observation_rows(&h, &create), observation_rows(&h, &update)];

    let due = create_at.max(update_at) + RECONCILE_FIRST_READ_DELAY_MS;
    h.now = u64::try_from(due).expect("a time fits");
    let head = h.ledger_head();
    let output = h.tick();
    let jobs = system_jobs(&output);
    assert_eq!(jobs.len(), 2);
    let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
    assert_eq!(rows.len(), 2, "one commit per read");
    for ((request_id, dispatched, event_id, revision), observed) in cases.into_iter().zip(observed)
    {
        let started = rows
            .iter()
            .find(|r| r.correlation_id.as_deref() == Some(request_id.as_str()))
            .expect("the read's commit is correlated to its request");
        assert_eq!(started.operation_type, "request.advance");
        assert_eq!(h.operations(started.seq), READ_FROM_UNKNOWN);
        let job = jobs
            .iter()
            .find(|j| j.serves.as_ref().map(|r| r.as_str()) == Some(request_id.as_str()))
            .expect("a system job serves the request");
        match &job.action {
            SystemAction::Reconcile {
                calendar,
                event_id: proved,
            } => {
                assert_eq!(calendar, &dispatched.target.calendar);
                assert_eq!(proved.as_str(), event_id);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(job.deadline_ms, h.now + PROOF_WATCHDOG_MS);
        assert_eq!(
            due_of(&h, request_id),
            Some(i64::try_from(job.deadline_ms).expect("a time fits") + 1)
        );
        assert_eq!(h.state(request_id), "reconciling");

        let head = h.ledger_head();
        let done = system_done(job, Outcome::Permit);
        let proof_id = done.proof_id.clone().expect("a report");
        let output = h.prove_system(done);
        let orders = reconcile_orders(&output);
        assert_eq!(orders.len(), 1);
        assert_eq!(output.jobs.len(), 1, "the permit sent more than its order");
        let order = &orders[0];
        assert!(
            order.order_id > dispatched.order_id,
            "the order is numbered"
        );
        assert_eq!(order.request_id.as_str(), request_id.as_str());
        assert_eq!(order.effect_id, dispatched.effect_id);
        assert_eq!(order.target, dispatched.target);
        assert_eq!(order.event_id.as_str(), event_id);
        assert_eq!(order.action, dispatched.action);
        assert_eq!(order.approved_revision, revision);
        assert_eq!(
            order.proof,
            OrderProof::System {
                proof_id: proof_id.clone(),
                action_digest: job.action_digest.clone(),
            }
        );
        assert_eq!(order.deadline_ms, h.now + PROVIDER_CALL_MS);
        assert_eq!(rows_after(&h, head), [row("system.proof", &RECORDED)]);
        let written = h.ledger().into_iter().last().expect("the row");
        assert_eq!(written.correlation_id.as_deref(), Some(request_id.as_str()));
        assert_eq!(
            due_of(&h, request_id),
            Some(i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).expect("a time fits"))
        );
        assert_eq!(h.state(request_id), "reconciling");
        assert_eq!(
            observation_rows(&h, request_id),
            observed,
            "a read observed"
        );
    }
    h.verify();
}

/// D.5, B.13 and R5-63: a reconcile order with no answer waits one millisecond before its
/// deadline plus the margin; at it, its watchdog ends it as a failed read in one
/// `request.reconcile` row: the request stays in `reconciling`, due at the plan's first wait,
/// and nothing is observed. A late answer is then ignored and stores nothing, and the pump does
/// not repeat the watchdog.
#[test]
fn the_reconcile_orders_watchdog_ends_it_as_a_failed_read() {
    let mut h = Harness::new("reconcile-watchdog", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let job = reconcile_job(&output, &request_id);
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    let order = reconcile_orders(&output).remove(0);
    let watchdog = i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).expect("fits");

    let head = h.ledger_head();
    let output = tick_at(&mut h, watchdog);
    sends_nothing(&output);
    assert_eq!(rows_after(&h, head), [row("request.reconcile", &SCHEDULED)]);
    assert_eq!(h.state(&request_id), "reconciling");
    assert_eq!(due_of(&h, &request_id), Some(watchdog + 2_000));
    let tick = h.tick();
    sends_nothing(&tick);

    // The late answer changes nothing a `Tick` at the same time does not.
    let late = h.answer_reconcile(&order, ReadBack::NotFound);
    sends_nothing(&late);
    assert_eq!(late.owner.len(), tick.owner.len());
    assert_eq!(
        h.ledger_head(),
        head + 1,
        "a late answer or a repeat was stored"
    );
    assert_eq!(observation_rows(&h, &request_id), 0);
    assert_eq!(h.state(&request_id), "reconciling");
    h.verify();
}

/// R5-62: a reconcile answer is matched by its order's id and kind. One that names a dispatch
/// order in flight, or an observe order in flight, changes nothing: no row, no job, no halt, and
/// the order stays, so its own answer is then handled as usual.
#[test]
fn a_reconcile_answer_that_names_an_order_of_another_kind_changes_nothing() {
    let mut h = Harness::new("reconcile-other-kind", isabelle());
    h.setup();

    // A dispatch order in flight.
    let (create, order) = dispatched_create(&mut h, "call-1");
    let head = h.ledger_head();
    let output = h.handle(Input::Reconciled(
        ReconcileDone {
            order_id: order.order_id,
            read_back: ReadBack::NotFound,
            finished_at_ms: h.now,
            account_signal: None,
        },
        None,
    ));
    sends_nothing(&output);
    assert_eq!(
        h.ledger_head(),
        head,
        "a reconcile answer to a dispatch was stored"
    );
    assert_eq!(h.state(&create), "dispatching");
    sends_nothing(&h.attempt(&order, applied_as_approved(&order)));
    assert_eq!(h.state(&create), "reconciled");

    // An observe order in flight, on the system proof of an event-naming call.
    let (reply, output) = h.call(1, "call-2", UPDATE, params(UPDATE));
    let update = request_id_of(&reply);
    let jobs = system_jobs(&output);
    assert_eq!(jobs.len(), 1, "expected one system job");
    let permitted = h.prove_system(system_done(&jobs[0], Outcome::Permit));
    let observes = observe_orders(&permitted);
    assert_eq!(observes.len(), 1, "expected one observe order");
    let observe = &observes[0];
    let state = h.state(&update);
    let head = h.ledger_head();
    let output = h.handle(Input::Reconciled(
        ReconcileDone {
            order_id: observe.order_id,
            read_back: ReadBack::NotFound,
            finished_at_ms: h.now,
            account_signal: None,
        },
        None,
    ));
    sends_nothing(&output);
    assert_eq!(
        h.ledger_head(),
        head,
        "a reconcile answer to an observe was stored"
    );
    assert_eq!(h.state(&update), state);
    let output = h.answer_observe(observe, found(observe, NAMED));
    let _ = job_for(&output, &update, ProofPurpose::Classification);
    h.verify();
}

/// R5-62 and R5-63: a reconcile's system proof that does not permit is a failed read in its
/// `system.proof` commit, never `undecided`: a block, a need for approval and an undecided
/// verdict are recorded; a result with no report records nothing, and so does a permit bound to
/// another action digest; a proof past its deadline ends by its watchdog, after its deadline and
/// not at it, and its late result is ignored. Each request stays in `reconciling`, due at the
/// plan's first wait, and no order is sent.
#[test]
fn a_reconcile_proof_that_does_not_permit_is_a_failed_read() {
    let mut h = Harness::new("reconcile-refused", isabelle());
    h.setup();
    let mut requests = Vec::new();
    for n in 1..=5 {
        let (request_id, _) = lost_create(&mut h, &format!("call-{n}"));
        requests.push(request_id);
    }
    h.advance(u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).expect("fits"));
    let output = h.tick();
    let jobs = system_jobs(&output);
    assert_eq!(jobs.len(), 5);
    let job_of = |request_id: &str| {
        jobs.iter()
            .find(|j| j.serves.as_ref().map(|r| r.as_str()) == Some(request_id))
            .cloned()
            .expect("a job serves the request")
    };
    let results = [
        (
            system_done(&job_of(&requests[0]), Outcome::Block),
            &RECORDED[..],
        ),
        (
            system_done(&job_of(&requests[1]), Outcome::NeedApproval),
            &RECORDED[..],
        ),
        (
            system_done(&job_of(&requests[2]), Outcome::Undecided),
            &RECORDED[..],
        ),
        (system_no_report(&job_of(&requests[3])), &SCHEDULED[..]),
        (
            {
                let mut unbound = system_done(&job_of(&requests[4]), Outcome::Permit);
                unbound.action_digest =
                    Some(Digest::new(format!("sha256:{}", "e".repeat(64))).expect("a digest"));
                unbound
            },
            &SCHEDULED[..],
        ),
    ];
    for (request_id, (done, operations)) in requests.iter().zip(results) {
        let head = h.ledger_head();
        sends_nothing(&h.prove_system(done));
        assert_eq!(rows_after(&h, head), [row("system.proof", operations)]);
        assert_eq!(h.state(request_id), "reconciling");
        assert_eq!(due_of(&h, request_id), Some(now_ms(&h) + 2_000));
        assert_eq!(observation_rows(&h, request_id), 0);
    }
    h.verify();

    let mut h = Harness::new("reconcile-proof-watchdog", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let job = reconcile_job(&output, &request_id);
    let deadline = i64::try_from(job.deadline_ms).expect("fits");
    assert_eq!(due_of(&h, &request_id), Some(deadline + 1));
    h.now = job.deadline_ms;
    let head = h.ledger_head();
    sends_nothing(&h.tick());
    assert_eq!(h.ledger_head(), head, "the watchdog fired at the deadline");
    h.now = job.deadline_ms + 1;
    sends_nothing(&h.tick());
    assert_eq!(rows_after(&h, head), [row("system.proof", &SCHEDULED)]);
    assert_eq!(h.state(&request_id), "reconciling");
    assert_eq!(due_of(&h, &request_id), Some(deadline + 1 + 2_000));
    let head = h.ledger_head();
    let late = h.prove_system(system_done(&job, Outcome::Permit));
    sends_nothing(&late);
    assert_eq!(h.ledger_head(), head, "a late result was recorded");
    h.verify();
}

/// D.7.4, R5-64: failed reads are counted in memory: the next read is due after 2, 4 and 8
/// seconds, then the budget is spent and the request moves `reconciling ->
/// needs_owner_resolution` with the stored cause `reads_failed`, in the `system.proof` commit
/// that handled the fourth failure, with no due time and nothing observed. The first read
/// starts from `outcome_unknown` by a move; each later read starts from `reconciling` in a
/// `request.advance` commit that only sets the due time of its system proof.
#[test]
fn the_failed_reads_end_needs_owner_resolution_reads_failed_at_the_end_of_the_budget() {
    let mut h = Harness::new("reconcile-budget", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let mut due = answered + RECONCILE_FIRST_READ_DELAY_MS;
    let mut start: &[&str] = &READ_FROM_UNKNOWN;
    for wait in [2_000, 4_000, 8_000] {
        let head = h.ledger_head();
        let output = tick_at(&mut h, due);
        let job = reconcile_job(&output, &request_id);
        assert_eq!(rows_after(&h, head), [row("request.advance", start)]);
        assert_eq!(h.state(&request_id), "reconciling");
        start = &SCHEDULED;
        let head = h.ledger_head();
        sends_nothing(&h.prove_system(system_no_report(&job)));
        assert_eq!(rows_after(&h, head), [row("system.proof", &SCHEDULED)]);
        due = now_ms(&h) + wait;
        assert_eq!(due_of(&h, &request_id), Some(due));
    }
    let head = h.ledger_head();
    let output = tick_at(&mut h, due);
    let job = reconcile_job(&output, &request_id);
    assert_eq!(rows_after(&h, head), [row("request.advance", &SCHEDULED)]);
    assert_eq!(h.state(&request_id), "reconciling");
    let head = h.ledger_head();
    sends_nothing(&h.prove_system(system_no_report(&job)));
    assert_eq!(
        rows_after(&h, head),
        [row(
            "system.proof",
            &["request_moved", "resolution_cause_recorded"]
        )]
    );
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    assert_eq!(cause_of(&h, &request_id).as_deref(), Some("reads_failed"));
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(observation_rows(&h, &request_id), 0);
    h.verify();
}

/// R5-62, R5-63 and R5-64: the re-proofs after a changed fence are counted per read. In the
/// first read three changed fences each start a new system proof in their `system.proof`
/// commit, and the fourth is a failed read; in the next read three changed fences again each
/// start a new proof, and a permit with the fence unchanged sends the order.
#[test]
fn the_reproofs_of_a_reconcile_are_counted_per_read() {
    let mut h = Harness::new("reconcile-reproofs", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let mut job = reconcile_job(&output, &request_id);
    for _ in 0..3 {
        h.change_fence();
        let head = h.ledger_head();
        let output = h.prove_system(system_done(&job, Outcome::Permit));
        assert!(reconcile_orders(&output).is_empty());
        assert_eq!(rows_after(&h, head), [row("system.proof", &RECORDED)]);
        job = reconcile_job(&output, &request_id);
    }
    h.change_fence();
    let head = h.ledger_head();
    sends_nothing(&h.prove_system(system_done(&job, Outcome::Permit)));
    assert_eq!(rows_after(&h, head), [row("system.proof", &RECORDED)]);
    let retry = now_ms(&h) + 2_000;
    assert_eq!(due_of(&h, &request_id), Some(retry));

    let output = tick_at(&mut h, retry);
    let mut job = reconcile_job(&output, &request_id);
    for _ in 0..3 {
        h.change_fence();
        let output = h.prove_system(system_done(&job, Outcome::Permit));
        assert!(reconcile_orders(&output).is_empty());
        job = reconcile_job(&output, &request_id);
    }
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    assert_eq!(reconcile_orders(&output).len(), 1);
    h.verify();
}

/// R5-61 (1): a change in `reconciling` whose account a store holds as disconnected goes to the
/// owner when its next read is due, by one move in one `request.advance` commit, with the
/// stored cause `account_disconnected`; nothing is read and no due time is left. A disconnect
/// itself moves such a change at once, so the store is changed by hand while the broker is
/// stopped.
#[test]
fn a_read_due_from_reconciling_on_a_disconnected_account_goes_to_the_owner() {
    let mut h = Harness::new("reconcile-disconnected-later", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let job = reconcile_job(&output, &request_id);
    sends_nothing(&h.prove_system(system_no_report(&job)));
    assert_eq!(h.state(&request_id), "reconciling");
    h.kill();
    change_account(&mut h, |account| {
        account["state"] = json!("disconnected");
    });
    let started = now_ms(&h);
    sends_nothing(&h.start());
    assert_eq!(
        due_of(&h, &request_id),
        Some(started + RECONCILE_FIRST_READ_DELAY_MS)
    );

    let head = h.ledger_head();
    sends_nothing(&tick_at(&mut h, started + RECONCILE_FIRST_READ_DELAY_MS));
    assert_eq!(
        rows_after(&h, head),
        [row(
            "request.advance",
            &["request_moved", "resolution_cause_recorded"]
        )]
    );
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    assert_eq!(
        cause_of(&h, &request_id).as_deref(),
        Some("account_disconnected")
    );
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(observation_rows(&h, &request_id), 0);
    h.verify();
}

/// D.5, D.7.4 and R5-64: when the order of the last read the budget allows passes its watchdog,
/// the change moves `reconciling -> needs_owner_resolution` with the stored cause
/// `reads_failed` in that order's `request.reconcile` commit, with no due time.
#[test]
fn an_order_past_its_watchdog_at_the_end_of_the_budget_ends_reads_failed() {
    let mut h = Harness::new("reconcile-budget-order", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let mut due = answered + RECONCILE_FIRST_READ_DELAY_MS;
    for wait in [2_000, 4_000, 8_000] {
        let output = tick_at(&mut h, due);
        let job = reconcile_job(&output, &request_id);
        sends_nothing(&h.prove_system(system_no_report(&job)));
        due = now_ms(&h) + wait;
        assert_eq!(due_of(&h, &request_id), Some(due));
    }
    let output = tick_at(&mut h, due);
    let job = reconcile_job(&output, &request_id);
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    let order = reconcile_orders(&output).remove(0);
    let watchdog = i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).expect("fits");

    let head = h.ledger_head();
    sends_nothing(&tick_at(&mut h, watchdog));
    assert_eq!(
        rows_after(&h, head),
        [row(
            "request.reconcile",
            &["request_moved", "resolution_cause_recorded"]
        )]
    );
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    assert_eq!(cause_of(&h, &request_id).as_deref(), Some("reads_failed"));
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(observation_rows(&h, &request_id), 0);
    h.verify();
}

/// D.7.4's recovery table and R5-60: at start, a change left `dispatching` moves to
/// `outcome_unknown`, and a change in `outcome_unknown` or in `reconciling` with no reconcile
/// row is due `RECONCILE_FIRST_READ_DELAY_MS` after the start; nothing is read before then. The
/// change in `outcome_unknown` was due earlier, before the restart; a change in `reconciling`
/// waited for its next read, or for a system proof in flight at the restart.
#[test]
fn recovery_makes_each_change_in_doubt_due_for_a_read() {
    let mut h = Harness::new("reconcile-recovery", isabelle());
    h.setup();
    let (dispatching, _) = dispatched_create(&mut h, "call-1");
    let (failed, answered) = lost_create(&mut h, "call-2");
    let (reconciling, _) = lost_create(&mut h, "call-3");
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    assert_eq!(system_jobs(&output).len(), 2);
    let failed_job = system_jobs(&output)
        .into_iter()
        .find(|j| j.serves.as_ref().map(|r| r.as_str()) == Some(failed.as_str()))
        .expect("a job serves the request");
    // The first read of `failed` ends with no report; it waits for its next read. The proof of
    // `reconciling` is in flight at the restart.
    sends_nothing(&h.prove_system(system_no_report(&failed_job)));
    assert_eq!(h.state(&failed), "reconciling");
    // `unknown` lost its answer after the reads started: it is not due before the restart.
    let (unknown, unknown_at) = lost_create(&mut h, "call-4");
    assert_eq!(
        due_of(&h, &unknown),
        Some(unknown_at + RECONCILE_FIRST_READ_DELAY_MS)
    );

    h.advance(500);
    let started = now_ms(&h);
    let output = h.restart();
    sends_nothing(&output);
    for request_id in [&dispatching, &failed, &reconciling, &unknown] {
        assert_eq!(
            due_of(&h, request_id),
            Some(started + RECONCILE_FIRST_READ_DELAY_MS),
            "{request_id}"
        );
    }
    assert_eq!(h.state(&dispatching), "outcome_unknown");
    assert_eq!(h.state(&failed), "reconciling");
    assert_eq!(h.state(&reconciling), "reconciling");
    assert_eq!(h.state(&unknown), "outcome_unknown");
    let output = tick_at(&mut h, started + RECONCILE_FIRST_READ_DELAY_MS);
    assert_eq!(system_jobs(&output).len(), 4);
    h.verify();
}

/// D.7.2 step 1 and R5-67: when the rule checker becomes ready, the commit that sends the health
/// notice makes every change in doubt that waits with no due time due at once, and its read
/// starts; a change that waits for a time is left alone. A change to ready with nothing parked
/// writes no ledger row.
#[test]
fn a_ready_rule_checker_makes_the_parked_reads_due_at_once() {
    let mut h = Harness::new("reconcile-ready", isabelle());
    h.setup();
    let (parked, answered) = lost_create(&mut h, "call-1");
    h.advance(5_000);
    let (waiting, waiting_at) = lost_create(&mut h, "call-2");
    let head = h.ledger_head();
    sends_nothing(&h.handle(Input::ProverHealth(ProverStatus::Starting)));
    assert_eq!(h.ledger_head(), head, "a change to starting wrote a row");
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    sends_nothing(&output);
    assert_eq!(due_of(&h, &parked), None);

    h.advance(1_000);
    let head = h.ledger_head();
    let output = h.handle(Input::ProverHealth(ProverStatus::Ready));
    let _ = reconcile_job(&output, &parked);
    let rows = rows_after(&h, head);
    assert_eq!(rows[0], row("request.advance", &SCHEDULED));
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1], row("request.advance", &READ_FROM_UNKNOWN));
    assert_eq!(
        due_of(&h, &waiting),
        Some(waiting_at + RECONCILE_FIRST_READ_DELAY_MS)
    );
    assert_eq!(h.state(&waiting), "outcome_unknown");

    sends_nothing(&h.handle(Input::ProverHealth(ProverStatus::Starting)));
    let head = h.ledger_head();
    let output = h.handle(Input::ProverHealth(ProverStatus::Ready));
    sends_nothing(&output);
    assert_eq!(
        h.ledger_head(),
        head,
        "a change to ready with nothing parked wrote a row"
    );
    h.verify();
}

// The table of D.7.3, row by row. It is the same table as GC's `reconcile::decide`.

/// D.7.3 row 1 and R5-66: a create read back `Found` as approved records its reconcile row with
/// the evidence `{"before": null, "raw": text}`, records the event under its reserved id at the
/// revision found with no notice asked and no evidence, and moves `reconciling -> applied ->
/// reconciled` in one `request.reconcile` commit that names the order's system proof; the
/// commit's operations are pinned and the one-request grant ends consumed.
#[test]
fn a_create_read_back_as_approved_is_applied_and_reconciled() {
    let mut h = Harness::new("reconcile-create-applied", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let reserved = order.event_id.as_str().to_owned();
    let (evidence, head) = (evidence_rows(&h), h.ledger_head());
    let raw = practice_raw(&reserved, "1", "Design review");
    let written = answer(
        &mut h,
        &order,
        found_back(&reserved, "1", true, "Design review"),
    );
    assert_eq!(written, row("request.reconcile", &APPLIED_READ));
    let causation: Option<String> = h
        .raw()
        .query_row(
            "SELECT causation_id FROM ledger WHERE seq = ?1",
            [head + 1],
            |row| row.get(0),
        )
        .expect("read the causation");
    assert_eq!(causation.as_deref(), Some(proof_of(&order).as_str()));
    let evidence_id = assert_reconcile_row(&h, &request_id, &order, "found", Some("1"), Some(true))
        .expect("the row names its evidence");
    assert_eq!(evidence_of(&h, &evidence_id), without_after(&raw));
    assert_eq!(evidence_rows(&h), evidence + 1);
    assert_eq!(
        effect_event(&h, &request_id),
        json!({"event_id": reserved, "revision": "1", "notification": "not_requested",
               "evidence_id": null})
    );
    assert_eq!(h.state(&request_id), "reconciled");
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(cause_of(&h, &request_id), None);
    assert!(h.live_grants().is_empty(), "the one-request grant is live");
    h.verify();
}

/// D.7.3 row 2, D.7.6 and R5-55 to R5-58: a create found under its reserved id with other
/// content waits for the owner with the cause `created_found_differs` in one commit whose
/// operations are pinned (the row, the move, the cause); nothing is recorded of the event. The
/// provider's view is kept in the evidence, in tier 1, with the core's calendar and
/// `fabric_created` true; a view of another revision is dropped, and with no view the evidence
/// keeps the two-member form.
#[test]
fn a_create_found_with_other_content_waits_for_the_owner_created_found_differs() {
    let given = view_of("RESERVED", "2", "cal-elsewhere", false);
    let other_revision = view_of("RESERVED", "3", "cal-elsewhere", false);
    for (label, view, kept) in [
        ("kept", Some(given), true),
        ("other-revision", Some(other_revision), false),
        ("none", None, false),
    ] {
        let mut h = Harness::new(&format!("reconcile-create-differs-{label}"), isabelle());
        h.setup();
        let (request_id, order) = first_order(&mut h, CREATE);
        let reserved = order.event_id.as_str().to_owned();
        let view = view.map(|mut v| {
            v["event_id"] = json!(reserved);
            v
        });
        let raw = practice_raw(&reserved, "2", "Another title");
        let written = answer_with_view(
            &mut h,
            &order,
            found_back(&reserved, "2", false, "Another title"),
            view,
        );
        assert_eq!(written, row("request.reconcile", &OWNER_READ), "{label}");
        let evidence_id =
            assert_reconcile_row(&h, &request_id, &order, "found", Some("2"), Some(false))
                .expect("the row names its evidence");
        let expected = if kept {
            with_after(&view_of(&reserved, "2", CALENDAR, true), &raw)
        } else {
            without_after(&raw)
        };
        assert_eq!(evidence_of(&h, &evidence_id), expected, "{label}");
        assert_eq!(h.state(&request_id), "needs_owner_resolution");
        assert_eq!(
            cause_of(&h, &request_id).as_deref(),
            Some("created_found_differs")
        );
        assert_eq!(due_of(&h, &request_id), None);
        assert_eq!(effect_event(&h, &request_id), nothing_recorded());
        assert_eq!(h.live_grants().len(), 1, "the one-request grant ended");
        h.verify();
    }
}

/// D.7.3 row 3: a create read back `Cancelled` waits for the owner with the cause
/// `created_found_cancelled`; the row is stored with no revision and no evidence.
#[test]
fn a_cancelled_create_waits_for_the_owner_created_found_cancelled() {
    let mut h = Harness::new("reconcile-create-cancelled", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let evidence = evidence_rows(&h);
    let written = answer(&mut h, &order, ReadBack::Cancelled);
    assert_eq!(written, row("request.reconcile", &OWNER_READ));
    assert_reconcile_row(&h, &request_id, &order, "cancelled", None, None);
    assert_eq!(evidence_rows(&h), evidence);
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    assert_eq!(
        cause_of(&h, &request_id).as_deref(),
        Some("created_found_cancelled")
    );
    assert_eq!(effect_event(&h, &request_id), nothing_recorded());
    h.verify();
}

/// D.7.3 row 4 and R5-66: a create read back `NotFound` is stored as absent and is not yet:
/// the next read is due `RECONCILE_SECOND_READ_MS` after this commit, and not before; the second
/// `NotFound` then moves the request to `absence_confirmed`, its one-request grant ending
/// consumed, in a commit whose operations are pinned.
#[test]
fn a_create_not_found_twice_sixty_seconds_apart_is_absence_confirmed() {
    let mut h = Harness::new("reconcile-create-absent", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let first = now_ms(&h);
    let written = answer(&mut h, &order, ReadBack::NotFound);
    assert_eq!(written, row("request.reconcile", &NOT_YET));
    assert_reconcile_row(&h, &request_id, &order, "absent", None, None);
    assert_eq!(h.state(&request_id), "reconciling");
    assert_eq!(
        due_of(&h, &request_id),
        Some(first + RECONCILE_SECOND_READ_MS)
    );

    let order = read_at(&mut h, &request_id, first + RECONCILE_SECOND_READ_MS);
    let written = answer(&mut h, &order, ReadBack::NotFound);
    assert_eq!(written, row("request.reconcile", &ABSENT_READ));
    assert_reconcile_row(&h, &request_id, &order, "absent", None, None);
    assert_eq!(observation_rows(&h, &request_id), 2);
    assert_eq!(h.state(&request_id), "absence_confirmed");
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(cause_of(&h, &request_id), None);
    assert_eq!(effect_event(&h, &request_id), nothing_recorded());
    assert!(h.live_grants().is_empty(), "the one-request grant is live");
    h.verify();
}

/// D.7.3 ("not yet" twice) and R5-66: a second read that finds the change not yet made less
/// than `RECONCILE_SECOND_READ_MS` after the first such row waits again: its row is stored and
/// the next read is due at the first row's time plus `RECONCILE_SECOND_READ_MS`. A third
/// `NotFound` at that time concludes the change is absent. No path of the broker makes the
/// second read come early, so the test makes the request due early by hand.
#[test]
fn a_second_not_yet_read_that_comes_too_early_waits_for_sixty_seconds_after_the_first() {
    let mut h = Harness::new("reconcile-too-early", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let first = now_ms(&h);
    let _ = answer(&mut h, &order, ReadBack::NotFound);

    let early = first + 20_000;
    set_due(&h, &request_id, early);
    let order = read_at(&mut h, &request_id, early);
    let written = answer(&mut h, &order, ReadBack::NotFound);
    assert_eq!(written, row("request.reconcile", &NOT_YET));
    assert_eq!(h.state(&request_id), "reconciling");
    assert_eq!(
        due_of(&h, &request_id),
        Some(first + RECONCILE_SECOND_READ_MS)
    );
    assert_eq!(observation_rows(&h, &request_id), 2);

    let order = read_at(&mut h, &request_id, first + RECONCILE_SECOND_READ_MS);
    let written = answer(&mut h, &order, ReadBack::NotFound);
    assert_eq!(written, row("request.reconcile", &ABSENT_READ));
    assert_eq!(h.state(&request_id), "absence_confirmed");
    h.verify();
}

/// D.7.3 row 5: an update read back `Found` as approved is applied at any revision: the event
/// is recorded at the revision found with the notice the action asked for (`not_requested` for
/// `send_updates` `none`, `unknown` otherwise) and the request ends `reconciled`.
#[test]
fn an_update_read_back_as_approved_is_applied_at_any_revision() {
    for (send_updates, notification, revision) in
        [("none", "not_requested", MOVED), ("all", "unknown", NAMED)]
    {
        let mut h = Harness::new(
            &format!("reconcile-update-applied-{send_updates}"),
            isabelle(),
        );
        h.setup();
        let (request_id, dispatched) = dispatched_with(
            &mut h,
            UPDATE,
            params_notifying(UPDATE, send_updates),
            "call-1",
        );
        let answered = now_ms(&h);
        sends_nothing(&h.attempt(&dispatched, AttemptReport::NoAnswer));
        let order = read_at(
            &mut h,
            &request_id,
            answered + RECONCILE_FIRST_READ_DELAY_MS,
        );
        assert_eq!(order.approved_revision.as_deref(), Some(NAMED));
        let written = answer(
            &mut h,
            &order,
            found_back(EVENT, revision, true, "Design review"),
        );
        assert_eq!(written, row("request.reconcile", &APPLIED_READ));
        let evidence_id =
            assert_reconcile_row(&h, &request_id, &order, "found", Some(revision), Some(true))
                .expect("the row names its evidence");
        assert_eq!(
            evidence_of(&h, &evidence_id),
            without_after(&practice_raw(EVENT, revision, "Design review"))
        );
        assert_eq!(
            effect_event(&h, &request_id),
            json!({"event_id": EVENT, "revision": revision, "notification": notification,
                   "evidence_id": null})
        );
        assert_eq!(h.state(&request_id), "reconciled");
        h.verify();
    }
}

/// D.7.3 row 6: an update read back `Found` at its approved revision and not as approved is not
/// yet; a second such read `RECONCILE_SECOND_READ_MS` later concludes the change is absent.
#[test]
fn an_update_found_unchanged_at_its_approved_revision_twice_is_absence_confirmed() {
    let mut h = Harness::new("reconcile-update-not-yet", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, UPDATE);
    let first = now_ms(&h);
    let written = answer(&mut h, &order, found_back(EVENT, NAMED, false, "Old title"));
    assert_eq!(written, row("request.reconcile", &NOT_YET));
    assert_reconcile_row(&h, &request_id, &order, "found", Some(NAMED), Some(false));
    assert_eq!(
        due_of(&h, &request_id),
        Some(first + RECONCILE_SECOND_READ_MS)
    );
    let order = read_at(&mut h, &request_id, first + RECONCILE_SECOND_READ_MS);
    let written = answer(&mut h, &order, found_back(EVENT, NAMED, false, "Old title"));
    assert_eq!(written, row("request.reconcile", &ABSENT_READ));
    assert_eq!(h.state(&request_id), "absence_confirmed");
    assert_eq!(effect_event(&h, &request_id), nothing_recorded());
    h.verify();
}

/// D.7.3 row 7: an update read back `Found` at another revision and not as approved waits for
/// the owner with the cause `found_changed`.
#[test]
fn an_update_found_changed_otherwise_waits_for_the_owner_found_changed() {
    let mut h = Harness::new("reconcile-update-changed", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, UPDATE);
    let written = answer(&mut h, &order, found_back(EVENT, MOVED, false, "Other"));
    assert_eq!(written, row("request.reconcile", &OWNER_READ));
    assert_reconcile_row(&h, &request_id, &order, "found", Some(MOVED), Some(false));
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    assert_eq!(cause_of(&h, &request_id).as_deref(), Some("found_changed"));
    assert_eq!(effect_event(&h, &request_id), nothing_recorded());
    h.verify();
}

/// D.7.3 row 8: an update read back `Cancelled` or `NotFound` waits for the owner with the
/// cause `found_gone`; `NotFound` is stored as absent.
#[test]
fn an_update_whose_event_is_gone_waits_for_the_owner_found_gone() {
    for (label, read_back, outcome) in [
        ("cancelled", ReadBack::Cancelled, "cancelled"),
        ("not-found", ReadBack::NotFound, "absent"),
    ] {
        let mut h = Harness::new(&format!("reconcile-update-gone-{label}"), isabelle());
        h.setup();
        let (request_id, order) = first_order(&mut h, UPDATE);
        let written = answer(&mut h, &order, read_back);
        assert_eq!(written, row("request.reconcile", &OWNER_READ));
        assert_reconcile_row(&h, &request_id, &order, outcome, None, None);
        assert_eq!(h.state(&request_id), "needs_owner_resolution");
        assert_eq!(cause_of(&h, &request_id).as_deref(), Some("found_gone"));
        h.verify();
    }
}

/// D.7.3 row 9: a delete read back `Cancelled` or `NotFound` is applied: no event is recorded,
/// the notice is the one the action asked for, and the request ends `reconciled`.
#[test]
fn a_delete_whose_event_is_gone_is_applied_and_reconciled() {
    for (label, read_back, outcome, send_updates, notification) in [
        (
            "cancelled",
            ReadBack::Cancelled,
            "cancelled",
            "none",
            "not_requested",
        ),
        ("not-found", ReadBack::NotFound, "absent", "all", "unknown"),
    ] {
        let mut h = Harness::new(&format!("reconcile-delete-applied-{label}"), isabelle());
        h.setup();
        let (request_id, dispatched) = dispatched_with(
            &mut h,
            DELETE,
            params_notifying(DELETE, send_updates),
            "call-1",
        );
        let answered = now_ms(&h);
        sends_nothing(&h.attempt(&dispatched, AttemptReport::NoAnswer));
        let order = read_at(
            &mut h,
            &request_id,
            answered + RECONCILE_FIRST_READ_DELAY_MS,
        );
        let written = answer(&mut h, &order, read_back);
        assert_eq!(written, row("request.reconcile", &APPLIED_READ));
        assert_reconcile_row(&h, &request_id, &order, outcome, None, None);
        assert_eq!(
            effect_event(&h, &request_id),
            json!({"event_id": null, "revision": null, "notification": notification,
                   "evidence_id": null})
        );
        assert_eq!(h.state(&request_id), "reconciled");
        h.verify();
    }
}

/// D.7.3 row 10: a delete read back `Found` at its approved revision is not yet; a second such
/// read `RECONCILE_SECOND_READ_MS` later concludes the change is absent.
#[test]
fn a_delete_found_at_its_approved_revision_twice_is_absence_confirmed() {
    let mut h = Harness::new("reconcile-delete-not-yet", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, DELETE);
    let first = now_ms(&h);
    let written = answer(
        &mut h,
        &order,
        found_back(EVENT, NAMED, false, "Design review"),
    );
    assert_eq!(written, row("request.reconcile", &NOT_YET));
    assert_eq!(
        due_of(&h, &request_id),
        Some(first + RECONCILE_SECOND_READ_MS)
    );
    let order = read_at(&mut h, &request_id, first + RECONCILE_SECOND_READ_MS);
    let written = answer(
        &mut h,
        &order,
        found_back(EVENT, NAMED, false, "Design review"),
    );
    assert_eq!(written, row("request.reconcile", &ABSENT_READ));
    assert_eq!(h.state(&request_id), "absence_confirmed");
    h.verify();
}

/// D.7.3 row 11, the one exception to the two-read rule: a delete read back `Found` at another
/// revision is absent at the first read; whether it matches is not read.
#[test]
fn a_delete_found_at_another_revision_is_absence_confirmed_at_the_first_read() {
    for matches in [false, true] {
        let mut h = Harness::new(&format!("reconcile-delete-changed-{matches}"), isabelle());
        h.setup();
        let (request_id, order) = first_order(&mut h, DELETE);
        let written = answer(&mut h, &order, found_back(EVENT, MOVED, matches, "Moved"));
        assert_eq!(written, row("request.reconcile", &ABSENT_READ));
        assert_reconcile_row(&h, &request_id, &order, "found", Some(MOVED), Some(matches));
        assert_eq!(reconcile_rows(&h, &request_id), 1);
        assert_eq!(h.state(&request_id), "absence_confirmed");
        assert_eq!(effect_event(&h, &request_id), nothing_recorded());
        h.verify();
    }
}

/// D.7.3 row 12 and D.7.4: a `Failed` read-back is a failed read: no row is stored, and the
/// next read is due at the plan's first wait, or at the provider's hint of a transient failure
/// when it is longer. A rejection gives no hint.
#[test]
fn a_failed_read_back_stores_nothing_and_is_read_again() {
    for (label, failure, wait) in [
        (
            "transient",
            ReadFailure::Transient {
                retry_after_ms: None,
            },
            2_000,
        ),
        (
            "hint",
            ReadFailure::Transient {
                retry_after_ms: Some(6_000),
            },
            6_000,
        ),
        (
            "rejected",
            ReadFailure::Rejected {
                code: FailureCode::ProviderRejected,
            },
            2_000,
        ),
    ] {
        let mut h = Harness::new(&format!("reconcile-failed-{label}"), isabelle());
        h.setup();
        let (request_id, order) = first_order(&mut h, CREATE);
        let written = answer(&mut h, &order, ReadBack::Failed(failure));
        assert_eq!(written, row("request.reconcile", &SCHEDULED), "{label}");
        assert_eq!(observation_rows(&h, &request_id), 0);
        assert_eq!(h.state(&request_id), "reconciling");
        assert_eq!(due_of(&h, &request_id), Some(now_ms(&h) + wait), "{label}");
        h.verify();
    }
}

// What else a read-back leads to.

/// D.7.2 step 4, D.7.4 and R5-63: a read-back whose evidence passes `MAX_EVIDENCE_BYTES` in its
/// two-member form is a failed read: it stores no row and no evidence, never counts as
/// `NotFound`, and does not end the two reads of D.7.3. After a first `NotFound`, four oversized
/// reads spend the budget and the request ends `needs_owner_resolution` with the cause
/// `reads_failed`, never `absence_confirmed`.
#[test]
fn an_oversized_reconcile_read_back_is_a_failed_read_and_never_absence_confirmed() {
    let mut h = Harness::new("reconcile-oversized", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let reserved = order.event_id.as_str().to_owned();
    let first = now_ms(&h);
    let _ = answer(&mut h, &order, ReadBack::NotFound);
    let evidence = evidence_rows(&h);
    let oversized = || ReadBack::Found {
        revision: "1".to_owned(),
        matches_approved: true,
        evidence: "x".repeat(MAX_EVIDENCE_BYTES).into_bytes(),
    };
    // One byte inside the bound is kept: the frame of the two-member form takes the rest.
    let frame = without_after("").len();
    assert!(without_after(&"x".repeat(MAX_EVIDENCE_BYTES - frame)).len() <= MAX_EVIDENCE_BYTES);
    let mut due = first + RECONCILE_SECOND_READ_MS;
    for wait in [2_000, 4_000, 8_000] {
        let order = read_at(&mut h, &request_id, due);
        let written = answer(&mut h, &order, oversized());
        assert_eq!(written, row("request.reconcile", &SCHEDULED));
        due = now_ms(&h) + wait;
        assert_eq!(due_of(&h, &request_id), Some(due));
    }
    let order = read_at(&mut h, &request_id, due);
    assert_eq!(order.event_id.as_str(), reserved);
    let written = answer(&mut h, &order, oversized());
    assert_eq!(written, row("request.reconcile", &READS_FAILED));
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    assert_eq!(cause_of(&h, &request_id).as_deref(), Some("reads_failed"));
    assert_eq!(observation_rows(&h, &request_id), 1);
    assert_eq!(evidence_rows(&h), evidence);
    h.verify();
}

/// D.7.4 and R5-64: a create read back `NotFound` once, whose later reads then fail, ends
/// `needs_owner_resolution` with the cause `reads_failed` after four failed reads; the row of
/// the first read does not make it absent.
#[test]
fn a_create_read_not_found_then_failing_to_the_budget_ends_reads_failed() {
    let mut h = Harness::new("reconcile-not-found-then-failing", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let first = now_ms(&h);
    let _ = answer(&mut h, &order, ReadBack::NotFound);
    let transient = || {
        ReadBack::Failed(ReadFailure::Transient {
            retry_after_ms: None,
        })
    };
    let mut due = first + RECONCILE_SECOND_READ_MS;
    for wait in [2_000, 4_000, 8_000] {
        let order = read_at(&mut h, &request_id, due);
        let written = answer(&mut h, &order, transient());
        assert_eq!(written, row("request.reconcile", &SCHEDULED));
        due = now_ms(&h) + wait;
        assert_eq!(due_of(&h, &request_id), Some(due));
    }
    let order = read_at(&mut h, &request_id, due);
    let written = answer(&mut h, &order, transient());
    assert_eq!(written, row("request.reconcile", &READS_FAILED));
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    assert_eq!(cause_of(&h, &request_id).as_deref(), Some("reads_failed"));
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(observation_rows(&h, &request_id), 1);
    h.verify();
}

/// R5-57 and R5-63: a `Found` read-back whose evidence is not UTF-8, or whose revision is not a
/// provider reference, is a failed read, never `NotFound`: no row is stored and the next read is
/// due after the plan's next wait.
#[test]
fn a_read_back_that_is_not_utf8_or_has_an_invalid_revision_is_a_failed_read() {
    let mut h = Harness::new("reconcile-defects", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let reserved = order.event_id.as_str().to_owned();
    let not_utf8 = ReadBack::Found {
        revision: "1".to_owned(),
        matches_approved: true,
        evidence: vec![0xff, 0xfe, 0xfd],
    };
    let written = answer(&mut h, &order, not_utf8);
    assert_eq!(written, row("request.reconcile", &SCHEDULED));
    let mut due = now_ms(&h) + 2_000;
    assert_eq!(due_of(&h, &request_id), Some(due));
    for (revision, wait) in [("", 4_000), ("has space", 8_000)] {
        let order = read_at(&mut h, &request_id, due);
        let invalid = ReadBack::Found {
            revision: revision.to_owned(),
            matches_approved: true,
            evidence: practice_raw(&reserved, "1", "Design review").into_bytes(),
        };
        let written = answer(&mut h, &order, invalid);
        assert_eq!(written, row("request.reconcile", &SCHEDULED));
        due = now_ms(&h) + wait;
        assert_eq!(due_of(&h, &request_id), Some(due));
    }
    assert_eq!(observation_rows(&h, &request_id), 0);
    assert_eq!(h.state(&request_id), "reconciling");
    h.verify();
}

/// R5-64: a recorded reconcile row forgets the request's failed reads. A first read fails; the
/// second, after three changed fences, records a "not yet" row; the third, after three changed
/// fences again, fails and is due after the plan's first wait, not its second. The re-proof
/// count restarts with every read, so after a recorded row only the failed-read memory is
/// observable.
#[test]
fn a_recorded_read_back_forgets_the_failed_reads_and_the_reproofs() {
    let mut h = Harness::new("reconcile-forget", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let transient = || {
        ReadBack::Failed(ReadFailure::Transient {
            retry_after_ms: None,
        })
    };
    let _ = answer(&mut h, &order, transient());
    let retry = now_ms(&h) + 2_000;
    assert_eq!(due_of(&h, &request_id), Some(retry));

    let reproved = |h: &mut Harness, due: i64| {
        let output = tick_at(h, due);
        let mut job = reconcile_job(&output, &request_id);
        for _ in 0..3 {
            h.change_fence();
            let output = h.prove_system(system_done(&job, Outcome::Permit));
            assert!(reconcile_orders(&output).is_empty());
            job = reconcile_job(&output, &request_id);
        }
        let output = h.prove_system(system_done(&job, Outcome::Permit));
        reconcile_orders(&output).remove(0)
    };
    let order = reproved(&mut h, retry);
    let not_yet = now_ms(&h);
    let written = answer(&mut h, &order, ReadBack::NotFound);
    assert_eq!(written, row("request.reconcile", &NOT_YET));

    let order = reproved(&mut h, not_yet + RECONCILE_SECOND_READ_MS);
    let written = answer(&mut h, &order, transient());
    assert_eq!(written, row("request.reconcile", &SCHEDULED));
    assert_eq!(due_of(&h, &request_id), Some(now_ms(&h) + 2_000));
    h.verify();
}

/// D.6.2 and R5-66: evidence an observe wrote is never named by a reconcile row, even when its
/// content is the same; a second reconcile row of the same event, revision and content names
/// the first reconcile row's evidence and puts no new row.
#[test]
fn observe_evidence_is_never_reused_and_a_second_reconcile_row_reuses_the_first() {
    let mut h = Harness::new("reconcile-evidence-reuse", isabelle());
    h.setup();
    let (request_id, answered) = lost(&mut h, UPDATE, "call-1");
    let raw = practice_raw(EVENT, NAMED, "Old title");
    // An observe row of the event at `NAMED` whose evidence has the content a read-back of it
    // keeps, written by hand: an observe's evidence always holds a before-view.
    h.kill();
    let observed = h.read(|r| r.observations_of(&id(&request_id)));
    let latest = observed.last().expect("an observe row").clone();
    assert_eq!(latest.purpose, ObservationPurpose::Observe);
    assert_eq!(latest.outcome, ObservationOutcome::Found);
    let hand = id("evidence-observe-by-hand");
    h.write_with_evidence(
        vec![Mutation::ObservationRecorded {
            observation: ObservationRow {
                observation_id: id("observation-by-hand"),
                facts: None,
                evidence_id: Some(hand.clone()),
                observed_at_ms: now_ms(&h),
                ..latest
            },
        }],
        vec![(hand.clone(), without_after(&raw))],
    );
    let started = now_ms(&h);
    let _ = h.start();
    let evidence = evidence_rows(&h);
    let due = (started + RECONCILE_FIRST_READ_DELAY_MS).max(answered);
    let order = read_at(&mut h, &request_id, due);
    let _ = answer(&mut h, &order, found_back(EVENT, NAMED, false, "Old title"));
    let first = assert_reconcile_row(&h, &request_id, &order, "found", Some(NAMED), Some(false))
        .expect("the row names its evidence");
    assert_ne!(first, hand.as_str(), "an observe's evidence was reused");
    assert_eq!(evidence_of(&h, &first), without_after(&raw));
    assert_eq!(evidence_rows(&h), evidence + 1);

    let second = now_ms(&h) + RECONCILE_SECOND_READ_MS;
    let order = read_at(&mut h, &request_id, second);
    let written = answer(&mut h, &order, found_back(EVENT, NAMED, false, "Old title"));
    assert_eq!(written, row("request.reconcile", &ABSENT_READ));
    let second = assert_reconcile_row(&h, &request_id, &order, "found", Some(NAMED), Some(false))
        .expect("the row names its evidence");
    assert_eq!(
        second, first,
        "the first reconcile row's evidence was not reused"
    );
    assert_eq!(evidence_rows(&h), evidence + 1);
    h.verify();
}

/// R5-82: evidence is reused only from the latest found observation of the event, of any
/// purpose. A change in `reconciling` reads its event back unchanged (a "not yet" row); a
/// second call names the same event, and the broker writes its observe row of the event at the
/// same revision with the same raw text; the next read-back of the change then answers as the
/// first and puts a new evidence row of the same content: it names neither the first reconcile
/// row's evidence nor the observe's.
#[test]
fn an_observe_row_between_two_equal_reconcile_rows_costs_a_new_evidence_row() {
    let mut h = Harness::new("reconcile-evidence-between", isabelle());
    h.setup();
    let (request_id, answered) = lost(&mut h, UPDATE, "call-1");
    let raw = practice_raw(EVENT, NAMED, "Old title");
    let order = read_at(
        &mut h,
        &request_id,
        answered + RECONCILE_FIRST_READ_DELAY_MS,
    );
    let not_yet = now_ms(&h);
    let written = answer(&mut h, &order, found_back(EVENT, NAMED, false, "Old title"));
    assert_eq!(written, row("request.reconcile", &NOT_YET));
    let first = assert_reconcile_row(&h, &request_id, &order, "found", Some(NAMED), Some(false))
        .expect("the row names its evidence");
    assert_eq!(evidence_of(&h, &first), without_after(&raw));

    // A second call names the same event; its observe finds it at `NAMED` with the same raw
    // text, after the first reconcile row.
    h.advance(1_000);
    let (reply, output) = h.call(1, "call-2", UPDATE, params(UPDATE));
    let other = request_id_of(&reply);
    let jobs = system_jobs(&output);
    assert_eq!(jobs.len(), 1, "expected the observe's system job");
    let permitted = h.prove_system(system_done(&jobs[0], Outcome::Permit));
    let orders = observe_orders(&permitted);
    assert_eq!(orders.len(), 1, "expected one observe order");
    let evidence = evidence_rows(&h);
    let output = h.answer_observe(
        &orders[0],
        ObserveAnswer::Found {
            event: observed_event(&orders[0], NAMED),
            before: before_view(&orders[0], NAMED),
            evidence: raw.clone().into_bytes(),
        },
    );
    let observe = latest_row(&h, &other);
    assert_eq!(observe["purpose"], "observe", "{observe}");
    assert_eq!(observe["outcome"], "found", "{observe}");
    assert_eq!(observe["revision"], NAMED, "{observe}");
    assert_eq!(observe["event_id"], EVENT, "{observe}");
    assert_eq!(observe["observed_at_ms"], now_ms(&h), "{observe}");
    let observed = observe["evidence_id"]
        .as_str()
        .expect("the observe row names its evidence")
        .to_owned();
    assert_ne!(
        observed, first,
        "an observe reused a reconcile row's evidence"
    );
    let kept: Value = serde_json::from_str(&evidence_of(&h, &observed)).expect("JSON evidence");
    assert_eq!(kept["raw"], raw.as_str());
    assert_eq!(evidence_rows(&h), evidence + 1);
    // The second call is blocked, so that it holds no job while the change waits for its read.
    let job = job_for(&output, &other, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::Block, &[]);
    assert_eq!(h.state(&request_id), "reconciling");

    let evidence = evidence_rows(&h);
    let order = read_at(&mut h, &request_id, not_yet + RECONCILE_SECOND_READ_MS);
    let written = answer(&mut h, &order, found_back(EVENT, NAMED, false, "Old title"));
    assert_eq!(written, row("request.reconcile", &ABSENT_READ));
    let second = assert_reconcile_row(&h, &request_id, &order, "found", Some(NAMED), Some(false))
        .expect("the row names its evidence");
    assert_ne!(second, first, "evidence was reused past an observe row");
    assert_ne!(second, observed, "an observe's evidence was reused");
    assert_eq!(evidence_of(&h, &second), evidence_of(&h, &first));
    assert_eq!(evidence_rows(&h), evidence + 1);
    h.verify();
}

/// R5-76: a change in doubt at a restart is read back from what the calendar holds then, by
/// the table as designed. Each answer was lost before the restart; after it, each read finds
/// nothing: the create is not yet and, at its second read, `absence_confirmed`; the update
/// waits for the owner as its event is gone (`found_gone`); the delete is `reconciled`.
#[test]
fn after_a_restart_a_lost_practice_change_is_read_back_as_the_table_says() {
    let mut h = Harness::new("reconcile-after-restart", isabelle());
    h.setup();
    let (create, _) = lost(&mut h, CREATE, "call-1");
    let (update, _) = lost(&mut h, UPDATE, "call-2");
    let (delete, _) = lost(&mut h, DELETE, "call-3");
    h.advance(1_000);
    let started = now_ms(&h);
    sends_nothing(&h.restart());
    let output = tick_at(&mut h, started + RECONCILE_FIRST_READ_DELAY_MS);
    let jobs = system_jobs(&output);
    assert_eq!(jobs.len(), 3);
    let order_of = |h: &mut Harness, request_id: &str| {
        let job = jobs
            .iter()
            .find(|j| j.serves.as_ref().map(|r| r.as_str()) == Some(request_id))
            .expect("a job serves the request");
        let output = h.prove_system(system_done(job, Outcome::Permit));
        reconcile_orders(&output).remove(0)
    };
    let expected = [
        (&create, &NOT_YET[..], "reconciling", None),
        (
            &update,
            &OWNER_READ[..],
            "needs_owner_resolution",
            Some("found_gone"),
        ),
        (&delete, &APPLIED_READ[..], "reconciled", None),
    ];
    for (request_id, operations, state, cause) in expected {
        let order = order_of(&mut h, request_id);
        let written = answer(&mut h, &order, ReadBack::NotFound);
        assert_eq!(
            written,
            row("request.reconcile", operations),
            "{request_id}"
        );
        assert_eq!(h.state(request_id), state);
        assert_eq!(cause_of(&h, request_id).as_deref(), cause);
    }
    let second = now_ms(&h) + RECONCILE_SECOND_READ_MS;
    let order = read_at(&mut h, &create, second);
    let written = answer(&mut h, &order, ReadBack::NotFound);
    assert_eq!(written, row("request.reconcile", &ABSENT_READ));
    assert_eq!(h.state(&create), "absence_confirmed");
    h.verify();
}

/// D.7.4's recovery table and R5-60: a change in `reconciling` with a "not yet" row is due at
/// the later of the start plus `RECONCILE_FIRST_READ_DELAY_MS` and the row's time plus
/// `RECONCILE_SECOND_READ_MS`; its next read then concludes the change is absent.
#[test]
fn recovery_waits_for_the_second_read_after_a_not_yet_row() {
    let mut h = Harness::new("reconcile-recovery-not-yet", isabelle());
    h.setup();
    let (request_id, order) = first_order(&mut h, CREATE);
    let first = now_ms(&h);
    let _ = answer(&mut h, &order, ReadBack::NotFound);

    h.advance(5_000);
    sends_nothing(&h.restart());
    assert_eq!(
        due_of(&h, &request_id),
        Some(first + RECONCILE_SECOND_READ_MS)
    );
    h.advance(50_000);
    let started = now_ms(&h);
    sends_nothing(&h.restart());
    assert_eq!(
        due_of(&h, &request_id),
        Some(started + RECONCILE_FIRST_READ_DELAY_MS)
    );
    assert!(started + RECONCILE_FIRST_READ_DELAY_MS > first + RECONCILE_SECOND_READ_MS);

    let order = read_at(&mut h, &request_id, started + RECONCILE_FIRST_READ_DELAY_MS);
    let written = answer(&mut h, &order, ReadBack::NotFound);
    assert_eq!(written, row("request.reconcile", &ABSENT_READ));
    assert_eq!(h.state(&request_id), "absence_confirmed");
    h.verify();
}

/// D.8.3 steps 1 and 3, D.7.6, R5-69: `disconnect_google` sends every change of the account in
/// doubt to the owner in its own commit, with the stored cause `account_disconnected`: one in
/// `outcome_unknown` through `reconciling`, one in `reconciling` by one move. The moves come
/// after the ended grants and before the account, whose notice is the last and is the result's
/// `commit_sequence`. The reconcile order and the reconcile system proof of the moved changes
/// are dropped, so their late answers store nothing; the observe order of a change the
/// disconnect did not move still runs, and its answer is handled as usual. The harness cannot
/// see the core's memory: the unit test
/// `a_disconnect_ends_the_work_in_memory_of_the_changes_it_moves` in `service/tests.rs` shows
/// the moved changes leave no order, job, try or failed read in it.
#[test]
fn a_disconnect_moves_its_unknown_outcomes_to_the_owner_and_drops_their_reconcile_orders() {
    let mut h = Harness::new("reconcile-disconnect", isabelle());
    h.setup();
    let (proving, answered) = lost_create(&mut h, "call-1");
    let (ordered, _) = lost_create(&mut h, "call-2");
    h.now = u64::try_from(answered + RECONCILE_FIRST_READ_DELAY_MS).expect("a time fits");
    let output = h.tick();
    let jobs = system_jobs(&output);
    assert_eq!(jobs.len(), 2);
    let job_of = |request_id: &str| {
        jobs.iter()
            .find(|j| j.serves.as_ref().map(|r| r.as_str()) == Some(request_id))
            .cloned()
            .expect("a job serves the request")
    };
    let proving_job = job_of(&proving);
    let output = h.prove_system(system_done(&job_of(&ordered), Outcome::Permit));
    let order = reconcile_orders(&output).remove(0);
    assert_eq!(h.state(&proving), "reconciling");
    assert_eq!(h.state(&ordered), "reconciling");
    h.advance(1_000);
    let (unknown, _) = lost_create(&mut h, "call-3");
    let (reply, output) = h.call(1, "call-4", UPDATE, params(UPDATE));
    let observing = request_id_of(&reply);
    let jobs = system_jobs(&output);
    assert_eq!(jobs.len(), 1);
    let permitted = h.prove_system(system_done(&jobs[0], Outcome::Permit));
    let observe = observe_orders(&permitted).remove(0);
    assert_eq!(h.state(&observing), "validating");
    let _ = h.subscribe();

    let head = h.ledger_head();
    let (response, output) = h.owner(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    let answer = result(&response);
    sends_nothing(&output);
    assert_eq!(
        rows_after(&h, head),
        [row(
            "owner.disconnect_google",
            &[
                "grant_ended",
                "counter_raised",
                "grant_ended",
                "counter_raised",
                "grant_ended",
                "counter_raised",
                "request_moved",
                "resolution_cause_recorded",
                "request_moved",
                "resolution_cause_recorded",
                "request_moved",
                "request_moved",
                "resolution_cause_recorded",
                "account_put",
                "command_answered"
            ]
        )]
    );
    let sent = notices(&output);
    let kinds: Vec<&str> = sent
        .iter()
        .map(|n| n["change"]["kind"].as_str().expect("a kind"))
        .collect();
    assert_eq!(
        kinds,
        [
            "grant", "grant", "grant", "request", "request", "request", "request", "account"
        ]
    );
    let moves: Vec<(String, String)> = sent[3..7]
        .iter()
        .map(|n| {
            let request = &n["change"]["request"];
            (
                request["request_id"].as_str().expect("an id").to_owned(),
                request["status"]["state"]
                    .as_str()
                    .expect("a state")
                    .to_owned(),
            )
        })
        .collect();
    let owner = "needs_owner_resolution".to_owned();
    // The two changes in `reconciling` were handed off in the same millisecond: the store
    // orders their effects by id.
    let mut first_two = moves[..2].to_vec();
    first_two.sort();
    let mut expected = vec![
        (proving.clone(), owner.clone()),
        (ordered.clone(), owner.clone()),
    ];
    expected.sort();
    assert_eq!(first_two, expected);
    assert_eq!(
        moves[2..],
        [
            (unknown.clone(), "reconciling".to_owned()),
            (unknown.clone(), owner.clone())
        ]
    );
    assert_eq!(answer["commit_sequence"], sent[7]["sequence"]);
    assert_eq!(answer["account"]["state"], json!("disconnected"));
    for request_id in [&proving, &ordered, &unknown] {
        assert_eq!(h.state(request_id), "needs_owner_resolution");
        assert_eq!(
            cause_of(&h, request_id).as_deref(),
            Some("account_disconnected")
        );
        assert_eq!(due_of(&h, request_id), None);
        assert_eq!(observation_rows(&h, request_id), 0);
    }
    assert_eq!(h.state(&observing), "validating");

    // The late answers of the dropped order and the dropped system proof store nothing.
    let head = h.ledger_head();
    sends_nothing(&h.answer_reconcile(&order, ReadBack::NotFound));
    sends_nothing(&h.prove_system(system_done(&proving_job, Outcome::Permit)));
    assert_eq!(h.ledger_head(), head);

    // The observe order the disconnect did not drop is answered as usual.
    let output = h.answer_observe(&observe, found(&observe, NAMED));
    assert!(output.halt.is_none(), "halted: {:?}", output.halt);
    let rows = rows_after(&h, head);
    assert_eq!(
        rows.first()
            .map(|(operation_type, _)| operation_type.as_str()),
        Some("provider.observation")
    );
    h.verify();
}
