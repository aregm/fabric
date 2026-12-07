//! Reconciliation up to the order (phase 2 design D.7.1, D.7.2, D.7.4, D.5, B.11.3, B.13;
//! rulings R5-59 to R5-64 and R5-67): when a change whose outcome is unknown is due for a read,
//! the gate of a read, the commits of one read up to its order, the failed reads and their
//! budget, the re-proofs of one read, recovery's due times and a rule checker that becomes ready.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    AttemptReport, DispatchOrder, OrderProof, ProverStatus, ReadBack, ReturnedEvent, SystemProofJob,
};
use fabric_broker_core::{
    Input, ORDER_WATCHDOG_MARGIN_MS, Output, PROOF_WATCHDOG_MS, PROVIDER_CALL_MS,
    RECONCILE_FIRST_READ_DELAY_MS,
};
use fabric_desktop_contracts::owner::{Account, ProofPurpose};
use fabric_storage::{Mutation, SystemAction};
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

/// A create approved for one request and handed off: its request and its order.
fn dispatched_create(h: &mut Harness, call_id: &str) -> (String, DispatchOrder) {
    let (request_id, grant, fresh) = h.approved(1, call_id, "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    (request_id, order)
}

/// A change of `EVENT` by `tool`, observed at `NAMED`, asked, approved for one request,
/// observed again and handed off: its request and its order.
fn dispatched_change(h: &mut Harness, tool: &str, call_id: &str) -> (String, DispatchOrder) {
    let (reply, output) = h.call(1, call_id, tool, params(tool));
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

/// D.7.2 step 1 and R5-61 (1): a lost answer whose account was disconnected before its read is
/// due moves `outcome_unknown -> reconciling -> needs_owner_resolution` in one
/// `request.advance` commit, with the stored cause `account_disconnected`; nothing is read and
/// no due time is left.
#[test]
fn a_lost_answer_of_a_disconnected_account_ends_needs_owner_resolution_account_disconnected() {
    let mut h = Harness::new("reconcile-disconnected", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    assert_eq!(h.state(&request_id), "outcome_unknown");
    let head = h.ledger_head();
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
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
/// the cause `account_disconnected` and no due time; a fitting, unconfirmed answer (V23) there
/// keeps the cause `attempt_differs`, because the change was made.
#[test]
fn an_unknown_outcome_on_a_disconnected_account_goes_to_the_owner_in_the_answers_commit() {
    let mut h = Harness::new("reconcile-disconnected-answer", isabelle());
    h.setup();
    let (lost, lost_order) = dispatched_create(&mut h, "call-1");
    let (differs, differs_order) = dispatched_create(&mut h, "call-2");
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

    let reserved = order_event_id(&differs_order);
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
    assert_eq!(h.state(&differs), "needs_owner_resolution");
    assert_eq!(cause_of(&h, &differs).as_deref(), Some("attempt_differs"));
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

/// R5-62 and R5-63: a reconcile's system proof that does not permit is a failed read in its
/// `system.proof` commit, never `undecided`: a block, a need for approval and an undecided
/// verdict are recorded; a result with no report records nothing; a proof past its deadline
/// ends by its watchdog, after its deadline and not at it, and its late result is ignored. Each
/// request stays in `reconciling`, due at the plan's first wait, and no order is sent.
#[test]
fn a_reconcile_proof_that_does_not_permit_is_a_failed_read() {
    let mut h = Harness::new("reconcile-refused", isabelle());
    h.setup();
    let mut requests = Vec::new();
    for n in 1..=4 {
        let (request_id, _) = lost_create(&mut h, &format!("call-{n}"));
        requests.push(request_id);
    }
    h.advance(u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).expect("fits"));
    let output = h.tick();
    let jobs = system_jobs(&output);
    assert_eq!(jobs.len(), 4);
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

/// R5-61 (1): a change in `reconciling` whose account was disconnected after a failed read goes
/// to the owner when its next read is due, by one move in one `request.advance` commit, with
/// the stored cause `account_disconnected`; nothing is read and no due time is left.
#[test]
fn a_read_due_from_reconciling_on_a_disconnected_account_goes_to_the_owner() {
    let mut h = Harness::new("reconcile-disconnected-later", isabelle());
    h.setup();
    let (request_id, answered) = lost_create(&mut h, "call-1");
    let output = tick_at(&mut h, answered + RECONCILE_FIRST_READ_DELAY_MS);
    let job = reconcile_job(&output, &request_id);
    sends_nothing(&h.prove_system(system_no_report(&job)));
    let retry = now_ms(&h) + 2_000;
    assert_eq!(due_of(&h, &request_id), Some(retry));
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    assert_eq!(h.state(&request_id), "reconciling");

    let head = h.ledger_head();
    sends_nothing(&tick_at(&mut h, retry));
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

/// R5-65: a read that fails on an account disconnected while the read was in flight is not
/// counted: the change goes to the owner with the stored cause `account_disconnected` in the
/// commit that handled the failure, `system.proof` for a system proof with no report and
/// `request.reconcile` for an order past its watchdog, by one move from `reconciling`.
#[test]
fn a_failed_read_on_a_disconnected_account_goes_to_the_owner() {
    let mut h = Harness::new("reconcile-disconnected-failure", isabelle());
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
    let output = h.prove_system(system_done(&job_of(&ordered), Outcome::Permit));
    let order = reconcile_orders(&output).remove(0);
    let watchdog = i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).expect("fits");
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );

    let head = h.ledger_head();
    sends_nothing(&h.prove_system(system_no_report(&job_of(&proving))));
    assert_eq!(
        rows_after(&h, head),
        [row(
            "system.proof",
            &["request_moved", "resolution_cause_recorded"]
        )]
    );

    let head = h.ledger_head();
    sends_nothing(&tick_at(&mut h, watchdog));
    assert_eq!(
        rows_after(&h, head),
        [row(
            "request.reconcile",
            &["request_moved", "resolution_cause_recorded"]
        )]
    );
    for request_id in [&proving, &ordered] {
        assert_eq!(h.state(request_id), "needs_owner_resolution");
        assert_eq!(
            cause_of(&h, request_id).as_deref(),
            Some("account_disconnected")
        );
        assert_eq!(due_of(&h, request_id), None);
        assert_eq!(observation_rows(&h, request_id), 0);
    }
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
