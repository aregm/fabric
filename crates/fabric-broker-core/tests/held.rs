//! Held answers (phase 2 design B.8, 0.5.1, BD4; rulings R5-98 to R5-107): the answer to a call
//! that inserted a request leaves at the end of the step in which the request settles, or once
//! the hold of `AGENT_ANSWER_HOLD_MS` passed on the core clock, with the status of that moment
//! and no result. A repeated call id, a status poll, a refusal and a call past the most answers
//! a connection may hold are answered at once. A disconnect, a replaced or idle session and a
//! cancel drop held answers with no reply; quit answers each held call that is still valid with
//! its status before the connections close. A list whose call no longer waits (its answer left
//! before the list settled, or its entry left with no answer) is cancelled in the same step,
//! and recovery cancels every open list.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    AttemptReport, ConnectionId, DispatchOrder, ReadAnswer, ReadBack, ReadFailure, ReturnedEvent,
};
use fabric_broker_core::{
    AGENT_ANSWER_HOLD_MS, ORDER_WATCHDOG_MARGIN_MS, Output, RECONCILE_FIRST_READ_DELAY_MS,
    RECONCILE_SECOND_READ_MS, SESSION_IDLE_MS, Settings,
};
use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::common::FailureCode;
use fabric_desktop_contracts::owner::{
    ApprovalCard, GrantEndReason, LifecycleStatus, ProofPurpose, Request,
};
use fabric_desktop_contracts::scalar::{PositiveCount, Timestamp};
use fabric_desktop_contracts::{Limits, canonical};
use fabric_storage::Mutation;
use serde_json::{Value, json};

/// The hold in the raw clock's unit.
const HOLD: u64 = AGENT_ANSWER_HOLD_MS as u64;

/// The list tool.
const LIST: &str = "fabric_calendar_list";

/// Every agent reply in `output`, with its connection.
fn replies(output: &Output) -> Vec<(u64, Value)> {
    output
        .agent
        .iter()
        .map(|r| (r.connection.0, r.frame.to_value()))
        .collect()
}

/// The line an answer with the request's status of now and no result is written as.
fn answer_line(h: &mut Harness, call_id: &str, tool: &str, request_id: &str) -> String {
    let request = h.details(request_id)["request"].clone();
    let state = request["status"]["state"].clone();
    let mut status = json!({"state": state});
    if state == json!("pending_approval") {
        status["approval_expires_at"] = request["status"]["approval_expires_at"].clone();
    }
    let mut line = canonical(&json!({
        "protocol": "fabric-desktop/1",
        "id": call_id,
        "method": tool,
        "result": {
            "request": {
                "request_id": request_id,
                "updated_at": request["updated_at"],
                "status": status
            },
            "result": null
        }
    }));
    line.push('\n');
    line
}

/// A `fabric_calendar_list` call on `connection`; returns the request id and the output.
fn list(h: &mut Harness, connection: u64, call_id: &str) -> (String, Output) {
    h.propose_call(connection, call_id, LIST, json!({}))
}

/// The ledger rows after `head`, as (operation type, correlation, operations).
fn rows_after(h: &Harness, head: i64) -> Vec<(String, Option<String>, Vec<String>)> {
    h.ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| (r.operation_type, r.correlation_id, h.operations(r.seq)))
        .collect()
}

/// The row of the commit that cancels `request_id` because its call no longer waits.
fn cancel_row(request_id: &str) -> (String, Option<String>, Vec<String>) {
    (
        "request.advance".to_owned(),
        Some(request_id.to_owned()),
        vec!["request_moved".to_owned()],
    )
}

/// The line of the answer to the cancel `id`.
fn cancel_line(id: &str, held: bool) -> String {
    let mut line = canonical(&json!({
        "protocol": "fabric-desktop/1",
        "id": id,
        "method": "agent_cancel",
        "result": {"held": held}
    }));
    line.push('\n');
    line
}

/// The one reply in `output`: it is on `connection` and its line is `line`.
fn the_one_answer(output: &Output, connection: u64, line: &str) {
    assert_eq!(output.agent.len(), 1, "{:?}", replies(output));
    assert_eq!(output.agent[0].connection, ConnectionId(connection));
    assert_eq!(output.agent[0].frame.to_line(), line);
}

/// h01. B.8.2: the answer to a call that inserted a request is not sent at `received`; it
/// leaves in the step in which the request settles (`pending_approval`), once, with that
/// status and no result.
#[test]
fn an_action_is_first_answered_when_it_settles_not_at_received() {
    let mut h = Harness::new("h01", isabelle());
    h.setup();
    let (request_id, output) = h.propose(1, "call-1");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    assert_eq!(h.state(&request_id), "proving_classification");

    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&request_id), "pending_approval");
    let line = answer_line(&mut h, "call-1", CREATE, &request_id);
    the_one_answer(&output, 1, &line);

    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "answered twice");
    h.verify();
}

/// h03. B.8.3, R5-103: a held answer whose request does not settle leaves when the hold passes
/// on the core clock, with the state of that moment; a raw clock that went back moves the
/// deadline on the raw clock, not on the core clock.
#[test]
fn a_held_answer_leaves_at_20_s_on_the_core_clock_with_the_state_of_that_moment() {
    let mut h = Harness::new("h03", isabelle());
    h.setup();
    let (request_id, proposed) = h.propose(1, "call-1");
    assert!(proposed.agent.is_empty());

    // The raw clock goes back 10 s: the core clock stays, so the hold ends 10 s later on the
    // raw clock.
    h.now = T0 - 10_000;
    let output = h.tick();
    assert!(output.agent.is_empty());
    assert_eq!(h.broker().next_due_ms(), Some(T0 + HOLD - 10_000));

    h.now = T0 + HOLD - 10_000 - 1;
    let output = h.tick();
    assert!(output.agent.is_empty(), "left before its hold passed");

    h.now = T0 + HOLD - 10_000;
    let output = h.tick();
    assert_eq!(h.state(&request_id), "proving_classification");
    let line = answer_line(&mut h, "call-1", CREATE, &request_id);
    the_one_answer(&output, 1, &line);

    // The request settles later: its call was answered and nothing more leaves.
    let job = job_for(&proposed, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert!(output.agent.is_empty());
    h.verify();
}

/// h04. B.8.3, R5-103, B.9 and R5-162: the broker's next due time is the earliest of the hold
/// deadline, an order's deadline and a held result's purge deadline, so the main loop ticks for
/// each. Once the purge deadline is the earliest, the next due time names it; once the tick at
/// that time purged the result, nothing is due.
#[test]
fn next_due_includes_the_earliest_hold_order_and_purge_deadline() {
    let mut h = Harness::new("h04", isabelle());
    h.setup();
    let (_, grant, fresh) = h.approved(1, "call-1", "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let order_due = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    assert_eq!(h.broker().next_due_ms(), Some(order_due));

    h.advance(10_000);
    let (request_id, output) = h.propose(1, "call-2");
    assert!(output.agent.is_empty());
    let hold_due = h.now + HOLD;
    assert!(hold_due < order_due);
    assert_eq!(h.broker().next_due_ms(), Some(hold_due));

    h.now = hold_due;
    let output = h.tick();
    let line = answer_line(&mut h, "call-2", CREATE, &request_id);
    the_one_answer(&output, 1, &line);
    assert_eq!(h.broker().next_due_ms(), Some(order_due));
    h.verify();

    // The purge deadline of a held read result.
    let mut h = Harness::new("h04-purge", isabelle());
    h.setup();
    let answer = events_answer(
        vec![event_view(
            CALENDAR,
            "event-1",
            &[("title", json!("Lunch"))],
        )],
        vec![timed_span(
            WINDOW_START_MS + 10 * HOUR_MS,
            WINDOW_START_MS + 11 * HOUR_MS,
        )],
    );
    let (request_id, _, _, _) = h.read_held(
        1,
        "call-1",
        READ,
        read_params(&[CALENDAR], &["title"]),
        answer,
    );
    let purge_due = h.held_row(&request_id).expect("a held result").3;
    let purge_due = u64::try_from(purge_due).expect("a time after 1970");
    let idle_due = h.broker().next_due_ms().expect("the idle session is due");
    assert!(idle_due < purge_due);
    h.now = idle_due;
    let _ = h.tick();
    assert_eq!(h.broker().next_due_ms(), Some(purge_due));
    h.now = purge_due;
    let output = h.tick();
    assert!(output.halt.is_none());
    assert_eq!(h.broker().next_due_ms(), None);
    assert_eq!(h.held_payload(&request_id), None);
    h.verify();
}

/// h08. B.8.4, R5-106: quit answers each held call still valid with its status and no result,
/// in the output that closes its connection.
#[test]
fn quit_answers_each_held_call_with_its_status_before_its_close() {
    let mut h = Harness::new("h08", isabelle());
    let _ = h.seed(
        &[AGENT, OTHER],
        vec![account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)],
    );
    let _ = h.connect(1, AGENT);
    let _ = h.connect(2, OTHER);
    let (first, output) = h.propose(1, "call-1");
    assert!(output.agent.is_empty());
    let (second, output) = h.propose(2, "call-2");
    assert!(output.agent.is_empty());
    let lines = [
        (1, answer_line(&mut h, "call-1", CREATE, &first)),
        (2, answer_line(&mut h, "call-2", CREATE, &second)),
    ];

    let output = h.quit();
    assert!(output.halt.is_none());
    let mut sent: Vec<(u64, String)> = output
        .agent
        .iter()
        .map(|r| (r.connection.0, r.frame.to_line()))
        .collect();
    sent.sort();
    assert_eq!(sent, lines.to_vec());
    let mut closed = output.close.clone();
    closed.sort_by_key(|c| c.0);
    assert_eq!(closed, vec![ConnectionId(1), ConnectionId(2)]);
    h.verify();
}

/// B.8.4, R5-106: a quit whose commit faults answers no held call.
#[test]
fn a_quit_whose_commit_faults_answers_no_held_call() {
    let mut h = Harness::new("held-quit-fault", isabelle());
    h.setup();
    let (_, output) = h.propose(1, "call-1");
    assert!(output.agent.is_empty());
    h.inject_fault("broker.quit");
    let output = h.quit();
    assert!(output.halt.is_some());
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
}

/// h09. B.8.2, R5-105: a repeated call id is answered at once with its request's status and
/// no result, also while its original is held, and is never held; the held original is
/// answered later, once, under the same call id.
#[test]
fn a_repeated_call_id_is_answered_at_once_and_never_held() {
    let mut h = Harness::new("h09", isabelle());
    h.setup();
    let (request_id, proposed) = h.propose(1, "call-1");
    assert!(proposed.agent.is_empty());

    let (_, output) = h.propose(1, "call-1");
    let line = answer_line(&mut h, "call-1", CREATE, &request_id);
    the_one_answer(&output, 1, &line);

    let job = job_for(&proposed, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    let line = answer_line(&mut h, "call-1", CREATE, &request_id);
    the_one_answer(&output, 1, &line);

    // Once its original was answered, a repeat is answered at once and nothing leaves later.
    let (_, output) = h.propose(1, "call-1");
    the_one_answer(&output, 1, &line);
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.verify();
}

/// h10. B.8.5, R5-99: a connection holds at most 16 answers; the seventeenth call that inserts
/// a request is answered at once with its status. The test's limit is above 16 requests per
/// minute.
#[test]
fn the_seventeenth_held_call_on_a_connection_is_answered_at_once() {
    let settings = Settings {
        limits: Limits {
            requests_per_minute_per_agent: PositiveCount::of(30),
            ..Limits::CD_G0
        },
        ..Harness::settings()
    };
    let mut h = Harness::with_settings("h10", isabelle(), settings);
    h.setup();
    for n in 1..=16 {
        let (_, output) = h.propose(1, &format!("call-{n}"));
        assert!(output.agent.is_empty(), "call {n} was answered at once");
    }
    let (_, output) = h.propose(1, "call-17");
    let reply = reply_to(&output, 1, "call-17").expect("the seventeenth call is answered");
    assert_eq!(output.agent.len(), 1);
    let classified: Vec<String> = proof_jobs(&output)
        .into_iter()
        .filter(|j| j.purpose == ProofPurpose::Classification)
        .map(|j| j.request_id.as_str().to_owned())
        .collect();
    assert_eq!(classified, vec![request_id_of(&reply)]);
    assert_eq!(
        reply["result"]["request"]["status"]["state"],
        json!("received")
    );
    assert_eq!(reply["result"]["result"], Value::Null);

    // The sixteen held answers leave when their hold passes; the seventeenth never again.
    h.advance(HOLD);
    let output = h.tick();
    let mut answered: Vec<String> = replies(&output)
        .into_iter()
        .map(|(_, r)| r["id"].as_str().expect("an id").to_owned())
        .collect();
    answered.sort();
    let mut expected: Vec<String> = (1..=16).map(|n| format!("call-{n}")).collect();
    expected.sort();
    assert_eq!(answered, expected);
    h.verify();
}

/// The practice provider's canonical text of a created event at `revision`.
fn practice_raw(event_id: &str, revision: &str) -> String {
    canonical(&json!({
        "event_id": event_id,
        "revision": revision,
        "title": "Design review",
        "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
        "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"},
        "description": null,
        "location": null
    }))
}

/// The one dispatch order in `output`.
fn the_order(output: &Output) -> DispatchOrder {
    let orders = dispatches(output);
    assert_eq!(orders.len(), 1, "expected one dispatch order");
    orders.into_iter().next().expect("one order")
}

/// h17. B.8.1, X3-19: a change allowed with no card under a lasting grant is held through
/// `allowed`, its fresh permit and `dispatching`; an answer from the provider that fits but
/// differs (V23) moves it `dispatching -> needs_owner_resolution`, and its held answer leaves in
/// that step, not at 20 s.
#[test]
fn a_held_change_that_v23_moves_to_needs_owner_resolution_is_answered_in_that_step() {
    let mut h = Harness::new("h17", isabelle());
    h.setup();
    let (first, grant, fresh) = h.approved(1, "call-1", "until_revoked");
    let order = h.dispatch(&fresh, &[&grant]);
    let _ = h.attempt(&order, applied_as_approved(&order));
    assert_eq!(h.state(&first), "reconciled");

    let (request_id, output) = h.propose_on(1, "call-2", ACCOUNT, DRAFTS);
    assert!(output.agent.is_empty());
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let order = the_order(&output);
    assert_eq!(h.state(&request_id), "dispatching");

    let reserved = order_event_id(&order);
    let raw = practice_raw(&reserved, "1");
    let answer = applied_report(
        Some((&reserved, "1")),
        false,
        Some(ReturnedEvent {
            raw: raw.into_bytes(),
            differs: vec!["practice_fault"],
        }),
    );
    let output = h.attempt(&order, answer);
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    let line = answer_line(&mut h, "call-2", CREATE, &request_id);
    the_one_answer(&output, 1, &line);
    h.verify();
}

/// B.8.4: a disconnect drops the connection's held answers with no reply; the request goes on
/// and its later settling answers nobody.
#[test]
fn a_disconnect_drops_held_answers_with_no_reply() {
    let mut h = Harness::new("held-disconnect", isabelle());
    h.setup();
    let (request_id, output) = h.propose(1, "call-1");
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.disconnect(1);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));

    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&request_id), "pending_approval");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.verify();
}

/// B.8.4: a session replaced by a connect of the same agent drops the held answers of the old
/// connection with no reply, and none reaches the new connection.
#[test]
fn a_replaced_session_drops_held_answers_with_no_reply() {
    let mut h = Harness::new("held-replaced", isabelle());
    h.setup();
    let (request_id, output) = h.propose(1, "call-1");
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.connect(2, AGENT);
    assert_eq!(output.close, vec![ConnectionId(1)]);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));

    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&request_id), "pending_approval");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.verify();
}

/// B.8.3, B.8.4: a session that went idle while its call was held (the broker did not tick for
/// longer than `SESSION_IDLE_MS`) ends in the step's first pump; its connection closes and its
/// held answer is dropped with no reply.
#[test]
fn an_idle_session_drops_held_answers_with_no_reply() {
    let mut h = Harness::new("held-idle", isabelle());
    h.setup();
    let (_, output) = h.propose(1, "call-1");
    assert!(output.agent.is_empty());
    h.advance(SESSION_IDLE_MS as u64 + 1);
    let output = h.tick();
    assert_eq!(output.close, vec![ConnectionId(1)]);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.verify();
}

/// B.8.1: a held answer leaves only on the connection of its call: not on another agent's
/// connection, and not on a connection that took the same connection id for a new session.
#[test]
fn a_held_answer_is_never_sent_to_another_connection() {
    let mut h = Harness::new("held-other", isabelle());
    let _ = h.seed(
        &[AGENT, OTHER],
        vec![account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)],
    );
    let _ = h.connect(1, AGENT);
    let _ = h.connect(2, OTHER);
    let (first, output) = h.propose(1, "call-1");
    let first_job = job_for(&output, &first, ProofPurpose::Classification);
    let (second, output) = h.propose(2, "call-2");
    let second_job = job_for(&output, &second, ProofPurpose::Classification);

    let output = h.prove(&second_job, Outcome::NeedApproval, &[]);
    let line = answer_line(&mut h, "call-2", CREATE, &second);
    the_one_answer(&output, 2, &line);

    // The agent of connection 1 connects again on the same connection id: a new session, so
    // the answer held for the old one is dropped.
    let output = h.connect(1, AGENT);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let output = h.prove(&first_job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&first), "pending_approval");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.verify();
}

/// True when `output` carries nothing and the store's ledger is still at `head`: an input that
/// changed nothing, as a Tick at the same time.
fn changes_nothing(h: &mut Harness, output: &Output, head: i64) {
    assert!(output.halt.is_none());
    assert!(output.agent.is_empty(), "{:?}", replies(output));
    assert!(output.jobs.is_empty());
    assert!(output.owner.is_empty());
    assert!(output.close.is_empty());
    assert_eq!(h.ledger_head(), head);
    let tick = h.tick();
    assert!(tick.agent.is_empty() && tick.jobs.is_empty() && tick.close.is_empty());
    assert_eq!(h.ledger_head(), head);
}

/// h06. B.8.4, BD4, R5-98, R5-100, R5-102: a disconnect drops the connection's held answers
/// with no reply. A list among them is cancelled in the same step, in one `request.advance`
/// commit after the disconnect's that holds only its move; a change goes on and its settling
/// answers nobody. The list's late classification changes nothing.
#[test]
fn a_disconnect_drops_held_answers_and_cancels_a_waiting_list() {
    let mut h = Harness::new("h06", isabelle());
    h.setup();
    let (change, output) = h.propose(1, "call-1");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let change_job = job_for(&output, &change, ProofPurpose::Classification);
    let (listed, output) = list(&mut h, 1, "call-2");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let list_job = job_for(&output, &listed, ProofPurpose::Classification);
    assert_eq!(h.state(&listed), "proving_classification");

    let head = h.ledger_head();
    let output = h.disconnect(1);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let rows = rows_after(&h, head);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "agent.disconnect");
    assert_eq!(rows[1], cancel_row(&listed));
    assert_eq!(h.state(&listed), "cancelled");
    assert_eq!(h.state(&change), "proving_classification");

    let head = h.ledger_head();
    let output = h.prove(&list_job, Outcome::Permit, &[]);
    changes_nothing(&mut h, &output, head);
    assert_eq!(h.state(&listed), "cancelled");

    let output = h.prove(&change_job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&change), "pending_approval");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.verify();
}

/// B.8.4, BD4: a session replaced by a connect of the same agent drops the old connection's
/// held answers; a list among them is cancelled in the connect's step, after its commit.
#[test]
fn a_replaced_session_cancels_its_waiting_list() {
    let mut h = Harness::new("held-replaced-list", isabelle());
    h.setup();
    let (listed, output) = list(&mut h, 1, "call-1");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let head = h.ledger_head();
    let output = h.connect(2, AGENT);
    assert_eq!(output.close, vec![ConnectionId(1)]);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let rows = rows_after(&h, head);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "agent.connect");
    assert_eq!(rows[1], cancel_row(&listed));
    assert_eq!(h.state(&listed), "cancelled");
    h.verify();
}

/// R5-135, B.8.4, BD4: a connect of an unknown agent on a bound connection id first does what a
/// disconnect does: the held answers of the connection are dropped with no reply, its binding
/// removed and its live session ended (`agent.disconnect`), and a held list is cancelled in
/// that step in one `request.advance` commit; then the connection closes and the
/// `unknown_agent` audit row is written. The list's later fresh Permit releases nothing.
#[test]
fn an_unknown_agent_on_a_bound_connection_ends_it_as_a_disconnect_and_cancels_its_list() {
    let mut h = Harness::new("held-unknown-bound", isabelle());
    h.setup();
    let grant = h
        .list_grant(AGENT)
        .expect("the seeded agent holds the list grant");
    let (listed, output) = list(&mut h, 1, "call-1");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let fresh = job_for(&output, &listed, ProofPurpose::FreshPermit);
    assert_eq!(h.state(&listed), "proving_fresh_permit");
    assert_ne!(h.agent_view(AGENT)["session"], Value::Null);

    let head = h.ledger_head();
    let audited = h.audit().len();
    let output = h.connect(1, "agent-unknown");
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    assert_eq!(output.close, vec![ConnectionId(1)]);
    let rows = rows_after(&h, head);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "agent.disconnect");
    assert_eq!(rows[1], cancel_row(&listed));
    assert_eq!(h.state(&listed), "cancelled");
    assert_eq!(h.agent_view(AGENT)["session"], Value::Null);
    let audit = h.audit();
    assert_eq!(audit.len(), audited + 1);
    assert_eq!(audit[audited].kind, "unknown_agent");
    assert_eq!(
        audit[audited].detail,
        json!({"agent_id": "agent-unknown", "connection": 1})
    );

    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    changes_nothing(&mut h, &output, head);
    assert_eq!(h.state(&listed), "cancelled");
    assert_eq!(
        h.raw()
            .query_row("SELECT COUNT(*) FROM releases", [], |row| row
                .get::<_, i64>(0))
            .expect("count releases"),
        0
    );
    assert_eq!(h.list_grant(AGENT), Some(grant));
    h.verify();
}

/// R5-135, 5.5: a connect of an unknown agent on a connection id that is not bound writes what
/// it wrote before: the connection closes, one `unknown_agent` audit row is written, and no
/// ledger row, reply or job follows; the bound connection of another agent is untouched.
#[test]
fn an_unknown_agent_on_an_unbound_connection_is_closed_and_audited_only() {
    let mut h = Harness::new("held-unknown-unbound", isabelle());
    h.setup();
    let head = h.ledger_head();
    let audited = h.audit().len();
    let session = h.agent_view(AGENT)["session"].clone();
    let output = h.connect(9, "agent-unknown");
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    assert!(output.jobs.is_empty());
    assert_eq!(output.close, vec![ConnectionId(9)]);
    assert_eq!(h.ledger_head(), head);
    let audit = h.audit();
    assert_eq!(audit.len(), audited + 1);
    assert_eq!(audit[audited].kind, "unknown_agent");
    assert_eq!(audit[audited].actor_agent_id, None);
    assert_eq!(audit[audited].request_id, None);
    assert_eq!(
        audit[audited].detail,
        json!({"agent_id": "agent-unknown", "connection": 9})
    );
    assert_eq!(h.agent_view(AGENT)["session"], session);
    h.verify();
}

/// h10, BD4, R5-99: when the seventeenth held call on a connection is a list, it is answered at
/// once with its status at insert, and its request is cancelled in that step: the call, the
/// step that starts its classification, then one `request.advance` commit that holds only its
/// move. Its late classification changes nothing, and it is never answered again.
#[test]
fn the_seventeenth_held_call_that_is_a_list_is_answered_at_once_and_cancelled() {
    let settings = Settings {
        limits: Limits {
            requests_per_minute_per_agent: PositiveCount::of(30),
            ..Limits::CD_G0
        },
        ..Harness::settings()
    };
    let mut h = Harness::with_settings("h10-list", isabelle(), settings);
    h.setup();
    for n in 1..=16 {
        let (_, output) = h.propose(1, &format!("call-{n}"));
        assert!(output.agent.is_empty(), "call {n} was answered at once");
    }
    let head = h.ledger_head();
    let (listed, output) = list(&mut h, 1, "call-17");
    let reply = reply_to(&output, 1, "call-17").expect("the seventeenth call is answered");
    assert_eq!(output.agent.len(), 1);
    assert_eq!(request_id_of(&reply), listed);
    assert_eq!(
        reply["result"]["request"]["status"]["state"],
        json!("received")
    );
    assert_eq!(reply["result"]["result"], Value::Null);
    let rows = rows_after(&h, head);
    let kinds: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(kinds, ["agent.call", "request.advance", "request.advance"]);
    assert_eq!(rows[2], cancel_row(&listed));
    assert_eq!(h.state(&listed), "cancelled");

    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let head = h.ledger_head();
    let output = h.prove(&job, Outcome::Permit, &[]);
    changes_nothing(&mut h, &output, head);

    h.advance(HOLD);
    let output = h.tick();
    assert_eq!(output.agent.len(), 16);
    assert!(reply_to(&output, 1, "call-17").is_none());
    h.verify();
}

/// BD4, B.8.3, R5-100 (K-20): a list whose hold passes while it is in
/// `proving_classification` is answered with that state and no result, and is cancelled in the
/// same step after its answer, in one `request.advance` commit that holds only its move. Its
/// late classification changes nothing.
#[test]
fn a_list_whose_hold_passes_is_answered_with_its_state_and_cancelled_in_that_step() {
    let mut h = Harness::new("held-list-deadline", isabelle());
    h.setup();
    let (listed, output) = list(&mut h, 1, "call-1");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let line = answer_line(&mut h, "call-1", LIST, &listed);
    assert!(line.contains("\"proving_classification\""));

    h.advance(HOLD);
    let head = h.ledger_head();
    let output = h.tick();
    the_one_answer(&output, 1, &line);
    assert_eq!(rows_after(&h, head), vec![cancel_row(&listed)]);
    assert_eq!(h.state(&listed), "cancelled");

    let head = h.ledger_head();
    let output = h.prove(&job, Outcome::Permit, &[]);
    changes_nothing(&mut h, &output, head);
    assert_eq!(h.state(&listed), "cancelled");
    h.verify();
}

/// BD4: only a list or a release is cancelled when its call no longer waits. A change whose
/// hold passes is answered with its state, nothing is written in that step, and it goes on to
/// its card.
#[test]
fn a_change_whose_hold_passes_is_answered_and_goes_on() {
    let mut h = Harness::new("held-change-deadline", isabelle());
    h.setup();
    let (change, output) = h.propose(1, "call-1");
    let job = job_for(&output, &change, ProofPurpose::Classification);
    let line = answer_line(&mut h, "call-1", CREATE, &change);

    h.advance(HOLD);
    let head = h.ledger_head();
    let output = h.tick();
    the_one_answer(&output, 1, &line);
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.state(&change), "proving_classification");

    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    assert_eq!(h.state(&change), "pending_approval");
    h.verify();
}

/// B.8.4, R5-104, X3-16: a cancel on a bound connection is answered at once `{held: true}` when
/// it dropped the held answer of that call, and is not activity. The list's request is then
/// cancelled in the same step, in one `request.advance` commit that holds only its move, and
/// the cancelled call is never answered. A second cancel of the same call, and a cancel of a
/// call id that is not held, are answered `{held: false}` and change nothing.
#[test]
fn a_cancel_drops_the_held_answer_and_cancels_its_list() {
    let mut h = Harness::new("held-cancel-list", isabelle());
    h.setup();
    let (listed, output) = list(&mut h, 1, "call-1");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let before = h.agent_view(AGENT);

    h.advance(1_000);
    let head = h.ledger_head();
    let output = h.send_call(1, "cancel-1", "agent_cancel", json!({"call_id": "call-1"}));
    the_one_answer(&output, 1, &cancel_line("cancel-1", true));
    assert_eq!(rows_after(&h, head), vec![cancel_row(&listed)]);
    assert_eq!(h.state(&listed), "cancelled");
    let after = h.agent_view(AGENT);
    assert_eq!(after["last_tool_call_at"], before["last_tool_call_at"]);
    assert_eq!(
        after["session"]["last_active_at"],
        before["session"]["last_active_at"]
    );

    for (cancel, call) in [("cancel-2", "call-1"), ("cancel-3", "call-9")] {
        let head = h.ledger_head();
        let output = h.send_call(1, cancel, "agent_cancel", json!({"call_id": call}));
        the_one_answer(&output, 1, &cancel_line(cancel, false));
        assert_eq!(h.ledger_head(), head);
    }

    let head = h.ledger_head();
    let output = h.prove(&job, Outcome::Permit, &[]);
    changes_nothing(&mut h, &output, head);
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.verify();
}

/// B.8.4, R5-104: a cancel names a call of its own connection only. A cancel of a held change
/// drops its answer and the change goes on: its settling answers nobody. A cancel on another
/// connection of a call id held on this one drops nothing.
#[test]
fn a_cancelled_change_goes_on_and_is_never_answered() {
    let mut h = Harness::new("held-cancel-change", isabelle());
    let _ = h.seed(
        &[AGENT, OTHER],
        vec![account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)],
    );
    let _ = h.connect(1, AGENT);
    let _ = h.connect(2, OTHER);
    let (change, output) = h.propose(1, "call-1");
    let job = job_for(&output, &change, ProofPurpose::Classification);

    let output = h.send_call(2, "cancel-1", "agent_cancel", json!({"call_id": "call-1"}));
    the_one_answer(&output, 2, &cancel_line("cancel-1", false));
    let output = h.send_call(1, "cancel-2", "agent_cancel", json!({"call_id": "call-1"}));
    the_one_answer(&output, 1, &cancel_line("cancel-2", true));
    assert_eq!(h.state(&change), "proving_classification");

    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&change), "pending_approval");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    h.verify();
}

/// R5-104: a cancel on a connection with no live session is refused `not_permitted` with the
/// audit row of any such call.
#[test]
fn a_cancel_on_a_connection_with_no_live_session_is_not_permitted() {
    let mut h = Harness::new("held-cancel-unbound", isabelle());
    h.setup();
    let output = h.send_call(9, "cancel-1", "agent_cancel", json!({"call_id": "call-1"}));
    let reply = reply_to(&output, 9, "cancel-1").expect("the cancel is answered");
    assert_eq!(output.agent.len(), 1);
    assert_eq!(reply["method"], json!("agent_cancel"));
    assert_eq!(reply["error"]["code"], json!("not_permitted"));
    let audit = h.audit();
    let row = audit.last().expect("an audit row");
    assert_eq!(row.kind, "not_permitted");
    assert_eq!(
        row.detail,
        json!({"connection": 9, "call_id": "cancel-1", "tool": "agent_cancel"})
    );
    h.verify();
}

/// R5-100: when a cancel commit of a step faults, the broker halts and the answers that step
/// woke do not leave.
#[test]
fn a_cancel_whose_commit_faults_sends_no_answer_of_its_step() {
    let mut h = Harness::new("held-cancel-fault", isabelle());
    h.setup();
    let (_, output) = h.propose(1, "call-1");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let (_, output) = list(&mut h, 1, "call-2");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));

    h.advance(HOLD);
    h.inject_fault("request.advance");
    let output = h.tick();
    assert!(output.halt.is_some());
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
}

/// BD4, R5-99, R5-100: a list or release that has no call left to wait for is cancelled only
/// while `CallGone` moves it. A `fabric_request_result` that is the seventeenth held call is
/// answered at once, its validation ends it `terminal_failure` in that step, and its cancel
/// then writes nothing.
#[test]
fn a_request_result_past_the_cap_that_ends_at_validation_is_not_cancelled() {
    let settings = Settings {
        limits: Limits {
            requests_per_minute_per_agent: PositiveCount::of(30),
            ..Limits::CD_G0
        },
        ..Harness::settings()
    };
    let mut h = Harness::with_settings("held-result-cap", isabelle(), settings);
    h.setup();
    let mut first = String::new();
    for n in 1..=16 {
        let (request_id, output) = h.propose(1, &format!("call-{n}"));
        assert!(output.agent.is_empty(), "call {n} was answered at once");
        if n == 1 {
            first = request_id;
        }
    }
    let head = h.ledger_head();
    let (result, output) = h.propose_call(
        1,
        "call-17",
        "fabric_request_result",
        json!({"request_id": first}),
    );
    let reply = reply_to(&output, 1, "call-17").expect("the seventeenth call is answered");
    assert_eq!(output.agent.len(), 1);
    assert_eq!(request_id_of(&reply), result);
    assert!(output.halt.is_none());
    assert_eq!(h.state(&result), "terminal_failure");
    let moved = vec!["request_moved".to_owned(), "request_moved".to_owned()];
    assert_eq!(
        rows_after(&h, head),
        vec![
            (
                "agent.call".to_owned(),
                Some(result.clone()),
                vec!["request_inserted".to_owned()]
            ),
            ("request.advance".to_owned(), Some(result.clone()), moved),
        ]
    );

    let head = h.ledger_head();
    let tick = h.tick();
    assert!(tick.agent.is_empty() && tick.jobs.is_empty());
    assert_eq!(h.ledger_head(), head);
    h.verify();
}

/// The plain status of `state`.
fn plain_status(state: RequestState) -> LifecycleStatus {
    LifecycleStatus::Plain(state.plain().expect("a plain state"))
}

/// BD4, R5-107: recovery cancels every open list in `received`, `validating`,
/// `proving_classification`, `allowed`, `approved` and `proving_fresh_permit` with a plain move
/// inside `broker.started`, and a list in `pending_approval` keeps its card. The list in
/// `proving_classification` and the list in `pending_approval` (a real `NeedApproval`
/// classification) are the broker's own, left by a kill. The others are written by hand from
/// the first list's row; each models the state a kill between two commits leaves: `received`,
/// `validating` and `allowed` a kill between two commits of the pipeline before the proof that
/// follows was started; `proving_fresh_permit` a kill while the fresh proof ran; `approved` a
/// kill after the owner's approval of the card and before the pump's BD5 cancel.
/// The hand-written `approved` row carries no grant; an approved list with its live
/// one-request grant, as a real approval leaves it, is covered by
/// `recovery_cancels_an_approved_list_and_consumes_its_one_request_grant`.
#[test]
fn recovery_cancels_every_open_list_and_a_list_keeps_its_card() {
    let mut h = Harness::new("held-recovery", isabelle());
    h.setup();
    let (listed, output) = list(&mut h, 1, "call-1");
    assert!(output.agent.is_empty(), "{:?}", replies(&output));
    let (waiting, output) = list(&mut h, 1, "call-pending");
    let job = job_for(&output, &waiting, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&waiting), "pending_approval");
    h.kill();
    let template = h.read(|r| r.request(&id(&listed))).expect("the list").row;

    h.advance(1_000);
    let at_ms = i64::try_from(h.now).expect("a time fits");
    let expires_ms = at_ms + 86_400_000;
    let instant =
        |ms: u64| -> Timestamp { serde_json::from_value(timestamp(ms)).expect("a timestamp") };
    let expires_at = instant(u64::try_from(expires_ms).expect("a time fits"));
    let pending = LifecycleStatus::PendingApproval {
        approval_expires_at: expires_at.clone(),
    };
    let card: ApprovalCard = record(&json!({
        "scope": {"calendars": [], "window": null, "fields": null, "recipients": null,
                  "send_updates": null},
        "proposed_duration": {"kind": "one_request"},
        "insufficiency": {"rule": RULE, "explanation": "Because.", "proof_id": "proof-card"},
        "expires_at": expires_at
    }));
    use RequestState as S;
    let paths: [(&str, Vec<RequestState>); 5] = [
        ("received", vec![]),
        ("validating", vec![S::Validating]),
        (
            "allowed",
            vec![S::Validating, S::ProvingClassification, S::Allowed],
        ),
        (
            "fresh",
            vec![
                S::Validating,
                S::ProvingClassification,
                S::Allowed,
                S::ProvingFreshPermit,
            ],
        ),
        (
            "approved",
            vec![
                S::Validating,
                S::ProvingClassification,
                S::PendingApproval,
                S::Approved,
            ],
        ),
    ];
    let mut mutations = Vec::new();
    let mut written = Vec::new();
    for (name, path) in paths {
        let request_id = id(&format!("request-list-{name}"));
        let mut row = template.clone();
        row.call_id = id(&format!("call-{name}"));
        row.request = Request {
            request_id: request_id.clone(),
            revision: PositiveCount::of(1),
            received_at: instant(h.now),
            updated_at: instant(h.now),
            status: plain_status(S::Received),
            ..template.request.clone()
        };
        mutations.push(Mutation::RequestInserted {
            row,
            due_at_ms: Some(at_ms),
        });
        for (n, state) in path.into_iter().enumerate() {
            let status = if state == S::PendingApproval {
                mutations.push(Mutation::CardOpened {
                    request_id: request_id.clone(),
                    card: card.clone(),
                    opened_at_ms: at_ms,
                });
                pending.clone()
            } else {
                plain_status(state)
            };
            mutations.push(Mutation::RequestMoved {
                request_id: request_id.clone(),
                revision: n as u64 + 2,
                status,
                at_ms,
                due_at_ms: Some(if state == S::PendingApproval {
                    expires_ms
                } else {
                    at_ms
                }),
                undecided_cause: None,
            });
        }
        written.push((name, request_id.as_str().to_owned()));
    }
    h.write(mutations);

    h.advance(1_000);
    let head = h.ledger_head();
    let output = h.start();
    assert!(output.halt.is_none(), "the start halted: {:?}", output.halt);
    let rows = rows_after(&h, head);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "broker.started");
    assert_eq!(
        rows[0].2,
        [
            "run_started",
            "session_ended",
            "agent_put",
            "request_moved",
            "request_moved",
            "request_moved",
            "request_moved",
            "request_moved",
            "request_moved",
        ]
    );

    assert_eq!(h.state(&listed), "cancelled");
    for (name, request_id) in &written {
        assert_eq!(h.state(request_id), "cancelled", "{name}");
    }
    assert_eq!(h.state(&waiting), "pending_approval");
    let details = h.details(&waiting);
    assert_eq!(details["card"]["scope"]["calendars"], json!([]));
    h.verify();
}

/// R5-138, BD5, R5-107: a list card approved for one request whose BD5 cancel commit fails
/// halts the broker with the list `approved` and its one-request grant live, the state a kill
/// between the approval's commit and the pump's cancel leaves. The next start cancels the list
/// inside `broker.started`, ending the grant `consumed` (with its epoch raise) before the move;
/// no release is written.
#[test]
fn recovery_cancels_an_approved_list_and_consumes_its_one_request_grant() {
    let mut h = Harness::new("held-recovery-approved", isabelle());
    h.setup();
    let seeded = h
        .list_grant(AGENT)
        .expect("the seeded agent holds the list grant");
    let _ = h.revoke(&seeded);
    let (listed, output) = list(&mut h, 1, "call-1");
    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&listed), "pending_approval");

    h.inject_fault("request.advance");
    let (response, output) = h.decide(&listed, "approve", json!({"kind": "one_request"}));
    assert!(output.halt.is_some(), "the failed cancel did not halt");
    assert!(output.jobs.is_empty());
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("the approval names its grant")
        .to_owned();
    h.kill();
    h.clear_faults();
    let stored = h.read(|r| r.request(&id(&listed))).expect("the list");
    assert_eq!(stored.row.request.status.state(), RequestState::Approved);
    let live = h.read(|r| r.grant(&id(&grant))).expect("the grant");
    assert!(live.ended.is_none(), "the grant ended before the start");

    h.advance(1_000);
    let head = h.ledger_head();
    let output = h.start();
    assert!(output.halt.is_none(), "the start halted: {:?}", output.halt);
    let rows = rows_after(&h, head);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "broker.started");
    assert_eq!(
        rows[0].2,
        [
            "run_started",
            "session_ended",
            "agent_put",
            "grant_ended",
            "counter_raised",
            "request_moved",
        ]
    );
    assert_eq!(h.state(&listed), "cancelled");
    assert_eq!(
        h.raw()
            .query_row("SELECT COUNT(*) FROM releases", [], |row| row
                .get::<_, i64>(0))
            .expect("count releases"),
        0
    );
    h.kill();
    let ended = h
        .read(|r| r.grant(&id(&grant)))
        .expect("the grant")
        .ended
        .map(|e| e.reason);
    assert_eq!(ended, Some(GrantEndReason::Consumed));
    h.verify();
}

// h11 over the rows a running broker stores.

/// The states a request passes within one step: no step ends with a request in one of them.
const PASSED: [&str; 5] = ["received", "allowed", "approved", "queued", "applied"];

/// The update tool, and the event and revision it names.
const UPDATE: &str = "fabric_calendar_propose_update";
const EVENT: &str = "evt-fabric-0042";
const NAMED: &str = "3181161799000000";

/// The result request tool.
const RESULT: &str = "fabric_request_result";

/// The arguments of an update of `EVENT` at `NAMED` on `CALENDAR`, notifying nobody.
fn update_params() -> Value {
    json!({"account_id": ACCOUNT, "calendar_id": CALENDAR,
           "event": {"event_id": EVENT, "revision": NAMED},
           "changes": {"title": "Design review", "start": null, "end": null,
                       "description": null, "location": null},
           "send_updates": "none", "task": "Rename the event."})
}

/// The kinds of request h11 polls, and the states each is polled in.
#[derive(Default)]
struct Rests {
    /// Every (kind, state) a status call was answered in.
    seen: std::collections::BTreeSet<(&'static str, String)>,
    /// The status calls made so far.
    calls: u64,
}

impl Rests {
    /// A status call of `AGENT` on connection 1 on `request_id`, of `kind`: its one frame is
    /// the request's status as the owner reads it now, in the agent's form, and a null result,
    /// the bytes checked. Records the state, and checks that no stored request rests in a state
    /// of `PASSED`.
    fn poll(&mut self, h: &mut Harness, kind: &'static str, request_id: &str) {
        self.calls += 1;
        let call_id = format!("status-{}", self.calls);
        let (_, output) = h.poll(1, &call_id, request_id);
        let request = h.details(request_id)["request"].clone();
        let state = request["status"]["state"]
            .as_str()
            .expect("a state")
            .to_owned();
        let status = match state.as_str() {
            "pending_approval" => json!({
                "state": state,
                "approval_expires_at": request["status"]["approval_expires_at"]
            }),
            "blocked" => json!({
                "state": state,
                "denial": {
                    "rule": request["status"]["denial"]["rule"],
                    "explanation": request["status"]["denial"]["explanation"]
                }
            }),
            "terminal_failure" => json!({
                "state": state,
                "failure_code": request["status"]["failure"]["code"]
            }),
            _ => json!({"state": state}),
        };
        let mut line = canonical(&json!({
            "protocol": "fabric-desktop/1",
            "id": call_id,
            "method": "fabric_request_status",
            "result": {
                "request": {
                    "request_id": request_id,
                    "updated_at": request["updated_at"],
                    "status": status
                },
                "result": null
            }
        }));
        line.push('\n');
        the_one_answer(&output, 1, &line);
        let stored: Vec<String> = {
            let connection = h.raw();
            let mut statement = connection
                .prepare("SELECT state FROM requests")
                .expect("read the states");
            statement
                .query_map([], |row| row.get(0))
                .expect("query the states")
                .collect::<Result<_, _>>()
                .expect("read the state rows")
        };
        for passed in PASSED {
            assert!(
                !stored.iter().any(|s| s == passed),
                "a request rests in {passed}"
            );
        }
        self.seen.insert((kind, state));
    }

    /// The states `kind` was polled in.
    fn of(&self, kind: &str) -> Vec<String> {
        self.seen
            .iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, s)| s.clone())
            .collect()
    }
}

/// The answer to a read of `CALENDAR`'s titles: one event.
fn titles() -> ReadAnswer {
    events_answer(
        vec![event_view(
            CALENDAR,
            "event-1",
            &[("title", json!("Design review"))],
        )],
        vec![timed_span(
            WINDOW_START_MS + 9 * HOUR_MS,
            WINDOW_START_MS + 10 * HOUR_MS,
        )],
    )
}

/// The one system job of `output` permitted by Isabelle; returns the output of its result.
fn permit_system(h: &mut Harness, output: &Output) -> Output {
    let jobs = system_jobs(output);
    assert_eq!(jobs.len(), 1, "expected one system job");
    h.prove_system(system_done(&jobs[0], Outcome::Permit))
}

/// Moves the clock on by `ms` and ticks.
fn tick_after(h: &mut Harness, ms: i64) -> Output {
    h.advance(ms.unsigned_abs());
    h.tick()
}

/// `select_calendars` on `ACCOUNT` at its revision now, keeping only the Agent Drafts calendar
/// selected: the cards that name `CALENDAR` go stale.
fn untick_calendar(h: &mut Harness) {
    let revision = h.snapshot()["accounts"][0]["revision"].clone();
    let _ = h.ok(
        "select_calendars",
        json!({"account_id": ACCOUNT, "expected_revision": revision,
               "selected": [DRAFTS], "agent_drafts": DRAFTS}),
    );
}

/// A change in each state a change can rest in, polled there: an update while its event is
/// observed (`validating`), classified, waiting for its card and denied; creates that are
/// blocked, undecided, waiting for their fresh proof, handed off, waiting to retry, settled,
/// refused by the provider and staled by an unticked calendar; and, after lost answers, a create
/// whose outcome is unknown, read back and confirmed absent, and two updates found gone that
/// wait for the owner and are resolved as applied and as absent.
fn change_states(rests: &mut Rests) {
    let mut h = Harness::new("h11-changes", isabelle());
    h.setup();
    let (update, output) = h.propose_call(1, "call-update", UPDATE, update_params());
    rests.poll(&mut h, "change", &update);
    let output = h.observe(&output, NAMED);
    rests.poll(&mut h, "change", &update);
    let job = job_for(&output, &update, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    rests.poll(&mut h, "change", &update);
    let _ = h.decide(&update, "deny", Value::Null);
    rests.poll(&mut h, "change", &update);

    for (call_id, outcome) in [
        ("call-block", Outcome::Block),
        ("call-undecided", Outcome::Undecided),
    ] {
        let (create, output) = h.propose(1, call_id);
        let job = job_for(&output, &create, ProofPurpose::Classification);
        let _ = h.prove(&job, outcome, &[]);
        rests.poll(&mut h, "change", &create);
    }

    let (create, grant, fresh) = h.approved(1, "call-retry", "one_request");
    rests.poll(&mut h, "change", &create);
    let order = h.dispatch(&fresh, &[&grant]);
    rests.poll(&mut h, "change", &create);
    let _ = h.attempt(
        &order,
        AttemptReport::Transient {
            retry_after_ms: None,
        },
    );
    rests.poll(&mut h, "change", &create);
    for (call_id, settled) in [("call-applied", true), ("call-refused", false)] {
        let (create, grant, fresh) = h.approved(1, call_id, "one_request");
        let order = h.dispatch(&fresh, &[&grant]);
        let report = if settled {
            applied_as_approved(&order)
        } else {
            rejected()
        };
        let _ = h.attempt(&order, report);
        rests.poll(&mut h, "change", &create);
    }
    let pending = h.pending(1, "call-stale");
    untick_calendar(&mut h);
    rests.poll(&mut h, "change", &pending);
    h.verify();

    let mut h = Harness::new("h11-outcomes", isabelle());
    h.setup();
    let (create, grant, fresh) = h.approved(1, "call-lost", "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let _ = h.attempt(&order, AttemptReport::NoAnswer);
    rests.poll(&mut h, "change", &create);
    let output = tick_after(&mut h, RECONCILE_FIRST_READ_DELAY_MS);
    rests.poll(&mut h, "change", &create);
    let read = permit_system(&mut h, &output);
    let _ = h.answer_reconcile(&reconcile_orders(&read)[0], ReadBack::NotFound);
    let output = tick_after(&mut h, RECONCILE_SECOND_READ_MS);
    let read = permit_system(&mut h, &output);
    let _ = h.answer_reconcile(&reconcile_orders(&read)[0], ReadBack::NotFound);
    rests.poll(&mut h, "change", &create);

    for (n, resolution) in ["applied", "absent"].into_iter().enumerate() {
        let (update, output) =
            h.propose_call(1, &format!("call-gone-{n}"), UPDATE, update_params());
        let output = h.observe(&output, NAMED);
        let job = job_for(&output, &update, ProofPurpose::Classification);
        let _ = h.prove(&job, Outcome::NeedApproval, &[]);
        let (response, output) = h.decide(&update, "approve", json!({"kind": "one_request"}));
        let grant = result(&response)["approval"]["grant_id"]
            .as_str()
            .expect("the approval names its grant")
            .to_owned();
        let output = h.observe(&output, NAMED);
        let fresh = job_for(&output, &update, ProofPurpose::FreshPermit);
        let order = h.dispatch(&fresh, &[&grant]);
        let _ = h.attempt(&order, AttemptReport::NoAnswer);
        let output = tick_after(&mut h, RECONCILE_FIRST_READ_DELAY_MS);
        let read = permit_system(&mut h, &output);
        let _ = h.answer_reconcile(&reconcile_orders(&read)[0], ReadBack::NotFound);
        rests.poll(&mut h, "change", &update);
        let revision = h.details(&update)["request"]["revision"].clone();
        let _ = h.ok(
            "resolve_outcome",
            json!({"request_id": update, "expected_revision": revision,
                   "resolution": resolution}),
        );
        rests.poll(&mut h, "change", &update);
    }
    h.verify();
}

/// A read in each state a read can rest in, polled there: classified, waiting for its card and
/// denied; blocked; undecided; waiting for its fresh proof, handed off and waiting to retry after
/// `Stopped`; stored with its result held; refused by the provider; staled by an unticked
/// calendar.
fn read_states(rests: &mut Rests) {
    let mut h = Harness::new("h11-reads", isabelle());
    h.setup();
    let params = || read_params(&[CALENDAR], &["title"]);
    let (read, output) = h.propose_call(1, "call-denied", READ, params());
    rests.poll(&mut h, "read", &read);
    let job = job_for(&output, &read, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    rests.poll(&mut h, "read", &read);
    let _ = h.decide(&read, "deny", Value::Null);
    rests.poll(&mut h, "read", &read);
    for (call_id, outcome) in [
        ("call-block", Outcome::Block),
        ("call-undecided", Outcome::Undecided),
    ] {
        let (read, output) = h.propose_call(1, call_id, READ, params());
        let job = job_for(&output, &read, ProofPurpose::Classification);
        let _ = h.prove(&job, outcome, &[]);
        rests.poll(&mut h, "read", &read);
    }
    let (read, grant, fresh) = h.approved_read(1, "call-retry", READ, params());
    rests.poll(&mut h, "read", &read);
    let order = h.read_order(&fresh, &[&grant]);
    rests.poll(&mut h, "read", &read);
    let _ = h.answer_read(&order, ReadAnswer::Stopped);
    rests.poll(&mut h, "read", &read);
    let (read, _, _, _) = h.read_held(1, "call-held", READ, params(), titles());
    rests.poll(&mut h, "read", &read);
    let (read, _, order) = h.dispatched_read(1, "call-refused", READ, params());
    let _ = h.answer_read(
        &order,
        ReadAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }),
    );
    rests.poll(&mut h, "read", &read);
    let (read, output) = h.propose_call(1, "call-stale", READ, params());
    let job = job_for(&output, &read, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    untick_calendar(&mut h);
    rests.poll(&mut h, "read", &read);
    h.verify();
}

/// A list in each state a list can rest in, polled there: classified, waiting for its fresh
/// proof and completed on the list grant; blocked; undecided; waiting for its card and denied;
/// cancelled once its hold passed.
fn list_states(rests: &mut Rests) {
    let mut h = Harness::new("h11-lists", isabelle());
    h.setup();
    let grant = h.list_grant(AGENT).expect("the list grant");
    let (listed, output) = list(&mut h, 1, "call-completed");
    rests.poll(&mut h, "list", &listed);
    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    rests.poll(&mut h, "list", &listed);
    let fresh = job_for(&output, &listed, ProofPurpose::FreshPermit);
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    rests.poll(&mut h, "list", &listed);
    for (call_id, outcome) in [
        ("call-block", Outcome::Block),
        ("call-undecided", Outcome::Undecided),
    ] {
        let (listed, output) = list(&mut h, 1, call_id);
        let job = job_for(&output, &listed, ProofPurpose::Classification);
        let _ = h.prove(&job, outcome, &[]);
        rests.poll(&mut h, "list", &listed);
    }
    let (listed, output) = list(&mut h, 1, "call-denied");
    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    rests.poll(&mut h, "list", &listed);
    let _ = h.decide(&listed, "deny", Value::Null);
    rests.poll(&mut h, "list", &listed);
    let (listed, _) = list(&mut h, 1, "call-left");
    h.advance(HOLD);
    let _ = h.tick();
    rests.poll(&mut h, "list", &listed);
    h.verify();
}

/// A result request of `kind` for `target`, which holds a result, in each state one can rest in
/// before a release, polled there: one blocked; one undecided; one classified and waiting for
/// its fresh proof, permitted on `grants`, then cancelled once its hold passed; and one for
/// `refused`, which holds no result, refused at validation. Nothing is released.
fn release_states(
    rests: &mut Rests,
    h: &mut Harness,
    kind: &'static str,
    target: &str,
    grants: &[&str],
    refused: &str,
) {
    for (call_id, outcome) in [
        ("call-block", Outcome::Block),
        ("call-undecided", Outcome::Undecided),
    ] {
        let (release, output) = h.propose_call(1, call_id, RESULT, json!({"request_id": target}));
        let job = job_for(&output, &release, ProofPurpose::Classification);
        let _ = h.prove(&job, outcome, &[]);
        rests.poll(h, kind, &release);
    }
    let (release, output) = h.propose_call(1, "call-left", RESULT, json!({"request_id": target}));
    rests.poll(h, kind, &release);
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::Permit, grants);
    rests.poll(h, kind, &release);
    h.advance(HOLD);
    let _ = h.tick();
    rests.poll(h, kind, &release);
    let (release, _) = h.propose_call(1, "call-refused", RESULT, json!({"request_id": refused}));
    rests.poll(h, kind, &release);
}

/// h11. B.2 R5: the answer to `fabric_request_status` never carries a result, over the rows a
/// running broker stores. A request of each kind (a change, a read, a list, the release of a
/// read's result and the release of a change's outcome) is brought into each state that kind
/// can rest in between two steps, and a status call is made there: its one frame is the
/// request's status and a null result, the bytes checked. The read whose result-request states
/// are polled keeps its result held throughout. Together the kinds rest in 21 of the 26 states;
/// at no poll is a stored request found in the other five, which a request passes within one
/// step (`received`, `allowed`, `approved`, `queued` and `applied`). The core's unit test of the
/// same name checks the frame of every state.
#[test]
fn fabric_request_status_never_carries_a_result_in_any_of_26_states() {
    let mut rests = Rests::default();
    change_states(&mut rests);
    read_states(&mut rests);
    list_states(&mut rests);

    let mut h = Harness::new("h11-read-releases", isabelle());
    h.setup();
    let params = || read_params(&[CALENDAR], &["title"]);
    let (released, grant, _, _) = h.read_held(1, "call-released", READ, params(), titles());
    let (held, kept, _, _) = h.read_held(1, "call-held", READ, params(), titles());
    let (release, output) =
        h.propose_call(1, "call-release", RESULT, json!({"request_id": released}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    rests.poll(&mut h, "release of a read", &release);
    release_states(
        &mut rests,
        &mut h,
        "release of a read",
        &held,
        &[&kept],
        &released,
    );
    assert_eq!(h.state(&held), "reconciled");
    assert!(h.held_payload(&held).is_some(), "the result was released");
    h.verify();

    let mut h = Harness::new("h11-change-releases", isabelle());
    h.setup();
    let (change, grant, fresh) = h.approved(1, "call-change", "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let _ = h.attempt(&order, applied_as_approved(&order));
    let (release, output) =
        h.propose_call(1, "call-release", RESULT, json!({"request_id": change}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[]);
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    let _ = h.prove(&fresh, Outcome::Permit, &[]);
    rests.poll(&mut h, "release of a change", &release);
    let pending = h.pending(1, "call-pending");
    release_states(
        &mut rests,
        &mut h,
        "release of a change",
        &change,
        &[],
        &pending,
    );
    h.verify();

    let mut h = Harness::new("h11-expired", isabelle());
    h.setup();
    let change = h.pending(1, "call-change");
    let (read, output) = h.propose_call(1, "call-read", READ, read_params(&[CALENDAR], &["title"]));
    let job = job_for(&output, &read, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (listed, output) = list(&mut h, 1, "call-list");
    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    h.advance(86_400_000);
    let _ = h.tick();
    let _ = h.connect(1, AGENT);
    for (kind, request_id) in [("change", &change), ("read", &read), ("list", &listed)] {
        rests.poll(&mut h, kind, request_id);
    }
    h.verify();

    let states = |names: &[&str]| -> Vec<String> {
        let mut names: Vec<String> = names.iter().map(|s| (*s).to_owned()).collect();
        names.sort();
        names
    };
    assert_eq!(
        rests.of("change"),
        states(&[
            "validating",
            "proving_classification",
            "pending_approval",
            "denied",
            "blocked",
            "undecided",
            "expired",
            "stale",
            "proving_fresh_permit",
            "dispatching",
            "retry_wait",
            "reconciled",
            "terminal_failure",
            "outcome_unknown",
            "reconciling",
            "absence_confirmed",
            "needs_owner_resolution",
            "resolved_as_applied",
            "resolved_as_absent",
        ])
    );
    assert_eq!(
        rests.of("read"),
        states(&[
            "proving_classification",
            "pending_approval",
            "denied",
            "blocked",
            "undecided",
            "expired",
            "stale",
            "proving_fresh_permit",
            "dispatching",
            "retry_wait",
            "reconciled",
            "terminal_failure",
        ])
    );
    assert_eq!(
        rests.of("list"),
        states(&[
            "proving_classification",
            "proving_fresh_permit",
            "completed",
            "blocked",
            "undecided",
            "pending_approval",
            "denied",
            "expired",
            "cancelled",
        ])
    );
    let releases = states(&[
        "proving_classification",
        "proving_fresh_permit",
        "completed",
        "blocked",
        "undecided",
        "cancelled",
        "terminal_failure",
    ]);
    assert_eq!(rests.of("release of a read"), releases);
    assert_eq!(rests.of("release of a change"), releases);
    let rested: std::collections::BTreeSet<String> =
        rests.seen.iter().map(|(_, s)| s.clone()).collect();
    let every: std::collections::BTreeSet<String> = RequestState::ALL
        .iter()
        .map(|s| s.as_str().to_owned())
        .filter(|s| !PASSED.contains(&s.as_str()))
        .collect();
    assert_eq!(rested, every);
    assert_eq!(rested.len(), 21);
}
