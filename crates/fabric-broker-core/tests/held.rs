//! Held answers (phase 2 design B.8, 0.5.1; rulings R5-99, R5-100, R5-103, R5-105, R5-106): the
//! answer to a call that inserted a request leaves at the end of the step in which the request
//! settles, or once the hold of `AGENT_ANSWER_HOLD_MS` passed on the core clock, with the status
//! of that moment and no result. A repeated call id, a status poll, a refusal and a call past
//! the most answers a connection may hold are answered at once. A disconnect and a replaced or
//! idle session drop the connection's held answers with no reply; quit answers each held call
//! that is still valid with its status before the connections close.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{ConnectionId, DispatchOrder, ReturnedEvent};
use fabric_broker_core::{
    AGENT_ANSWER_HOLD_MS, ORDER_WATCHDOG_MARGIN_MS, Output, SESSION_IDLE_MS, Settings,
};
use fabric_desktop_contracts::owner::ProofPurpose;
use fabric_desktop_contracts::scalar::PositiveCount;
use fabric_desktop_contracts::{Limits, canonical};
use serde_json::{Value, json};

/// The hold in the raw clock's unit.
const HOLD: u64 = AGENT_ANSWER_HOLD_MS as u64;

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

/// h04. B.8.3, R5-103: the broker's next due time is the earliest of the hold deadline and an
/// order's deadline, so the main loop ticks for each. It covers the hold deadline and an
/// order's deadline; no held result is stored, so no purge deadline exists to cover.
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
