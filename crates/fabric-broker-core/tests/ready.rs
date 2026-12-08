//! The answer `prover_unavailable` (phase 2 design B.10, C.8, BD13, CD20; rulings R5-109,
//! R5-110). While no prover is attached, or the attached one is not ready, a call that would
//! create a request is refused at once with `prover_unavailable` and nothing is recorded: no
//! request, no ledger row, no audit row, no notice, no job. A repeated call id, a status call
//! and a cancel are answered as before. The synthetic classifier of a debug build counts as
//! ready.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{ConnectionId, ProverStatus};
use fabric_broker_core::{AGENT_ANSWER_HOLD_MS, Input, Output};
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::owner::ProofPurpose;
use serde_json::{Value, json};

/// The hold in the raw clock's unit.
const HOLD: u64 = AGENT_ANSWER_HOLD_MS as u64;

/// The list tool.
const LIST: &str = "fabric_calendar_list";

/// The release tool.
const RESULT: &str = "fabric_request_result";

/// B.10's sentence.
const NOT_READY: &str = "The rule checker is not ready. Nothing was recorded. Try again later.";

/// The line of the refusal of the call `call_id` to `method`.
fn refusal_line(call_id: &str, method: &str) -> String {
    let mut line = canonical(&json!({
        "protocol": "fabric-desktop/1",
        "id": call_id,
        "method": method,
        "error": {
            "code": "prover_unavailable",
            "message": NOT_READY,
            "retryable": true,
            "recovery": "retry_later",
            "correlation_id": null,
            "detail": null
        }
    }));
    line.push('\n');
    line
}

/// Asserts `output` holds only the refusal of `call_id` to `method` on connection 1: no
/// other reply, no notice, no job, no close and no halt.
fn only_the_refusal(output: &Output, call_id: &str, method: &str) {
    assert_eq!(output.agent.len(), 1, "{call_id}: {:?}", output.agent);
    assert_eq!(output.agent[0].connection, ConnectionId(1));
    assert_eq!(
        output.agent[0].frame.to_line(),
        refusal_line(call_id, method)
    );
    assert!(notices(output).is_empty(), "{call_id}: a notice");
    assert!(output.jobs.is_empty(), "{call_id}: a job");
    assert!(output.close.is_empty() && output.halt.is_none());
}

/// Every call that would create a request: a change, a list and a release.
fn creating_calls() -> [(&'static str, Value); 3] {
    [
        (CREATE, create_params(ACCOUNT, CALENDAR, "x")),
        (LIST, json!({})),
        (RESULT, json!({"request_id": "request-unknown"})),
    ]
}

/// p01. B.10, C.8, CD20, R5-109: with no prover attached, while Isabelle starts and while it
/// is unavailable, every call that would create a request (a change, a list and a release) is
/// answered at once with `prover_unavailable`, B.10's sentence and no detail. Nothing is
/// written: no request, no ledger row, no audit row, no notice, no job; the call is the
/// agent's activity and nothing more. The answer is not held: nothing leaves later.
#[test]
fn a_call_is_refused_prover_unavailable_while_not_ready_and_nothing_is_written() {
    for (label, attachments) in [
        ("p01-none", no_prover()),
        ("p01-starting", isabelle_starting()),
        ("p01-unavailable", isabelle_unavailable()),
    ] {
        let mut h = Harness::new(label, attachments);
        h.setup();
        let _ = h.subscribe();
        let head = h.ledger_head();
        let audited = h.audit().len();
        let mut calls = Vec::new();
        for (n, (method, params)) in creating_calls().into_iter().enumerate() {
            h.advance(1_000);
            let call_id = format!("call-{n}");
            let output = h.send_call(1, &call_id, method, params);
            only_the_refusal(&output, &call_id, method);
            assert_eq!(
                h.agent_view(AGENT)["last_tool_call_at"],
                timestamp(h.now),
                "{label} {method}"
            );
            calls.push(call_id);
        }
        assert_eq!(h.ledger_head(), head, "{label}");
        assert_eq!(h.audit().len(), audited, "{label}");
        assert_eq!(h.snapshot()["requests"], json!([]), "{label}");

        h.advance(HOLD);
        let output = h.tick();
        assert!(output.agent.is_empty(), "{label}: {:?}", output.agent);
        assert_eq!(h.ledger_head(), head, "{label}");
        assert_eq!(h.audit().len(), audited, "{label}");
        h.kill();
        for call_id in &calls {
            assert_eq!(
                h.read(|r| r.request_by_call(&id(AGENT), &id(call_id))),
                None,
                "{label} {call_id}"
            );
        }
        h.verify();
    }

    // A run with no prover says so: unavailable, not configured.
    let mut h = Harness::new("p01-health", no_prover());
    assert_eq!(
        h.snapshot()["health"],
        json!({"prover": "unavailable", "prover_problem": "not_configured", "store": "ready",
            "agent_channel": "not_listening", "agent_channel_problem": null})
    );
    h.verify();
}

/// ct27. C.8, CD20: once the prover's status turns `Starting`, a new action gets
/// `prover_unavailable` and no row; a repeated call id of a request made while it was ready
/// gets that request's status at once; `fabric_request_status` and `agent_cancel` are
/// answered as before. When the prover is ready again a new action makes a request.
#[test]
fn a_new_action_while_the_prover_starts_is_refused_and_a_repeat_and_a_status_call_are_answered() {
    let mut h = Harness::new("ct27", isabelle());
    h.setup();
    let (request_id, output) = h.propose(1, "call-1");
    assert!(output.agent.is_empty(), "the call was answered at received");
    let _ = h.handle(Input::ProverHealth(ProverStatus::Starting));

    let head = h.ledger_head();
    let audited = h.audit().len();
    let output = h.send_call(1, "call-2", CREATE, create_params(ACCOUNT, CALENDAR, "x"));
    only_the_refusal(&output, "call-2", CREATE);
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.audit().len(), audited);

    let (reply, output) = h.call(
        1,
        "call-1",
        CREATE,
        create_params(ACCOUNT, CALENDAR, "call-1"),
    );
    assert_eq!(output.agent.len(), 1);
    assert_eq!(request_id_of(&reply), request_id);
    assert_eq!(
        reply["result"]["request"]["status"]["state"],
        json!("proving_classification")
    );

    let (reply, output) = h.poll(1, "call-3", &request_id);
    assert_eq!(output.agent.len(), 1);
    assert_eq!(request_id_of(&reply), request_id);

    let (reply, _) = h.call(1, "call-4", "agent_cancel", json!({"call_id": "call-1"}));
    assert_eq!(reply["result"], json!({"held": true}));
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.audit().len(), audited);

    let _ = h.handle(Input::ProverHealth(ProverStatus::Ready));
    let (made, _) = h.propose(1, "call-2");
    assert_ne!(made, request_id);
    h.kill();
    assert_eq!(
        h.read(|r| r.request_by_call(&id(AGENT), &id("call-2")))
            .map(|r| r.row.request.request_id.as_str().to_owned()),
        Some(made)
    );
    h.verify();
}

/// R5-137, R5-109, B.10: the check "the rule checker is ready" comes before the limits. An
/// agent at its limit of open requests is refused `busy` while the checker is ready; once it is
/// not ready, one more call that would make a request is answered with exactly the
/// `prover_unavailable` refusal, and nothing is written: no ledger row and no audit row, right
/// after the call and after a quit (a busy refusal is audited at quit).
#[test]
fn the_check_that_the_checker_is_ready_comes_before_the_limits() {
    let mut h = Harness::new("ready-before-limits", isabelle());
    h.setup();
    let limits = Harness::settings().limits;
    let open = limits.open_requests_per_agent.get();
    let rate = limits.requests_per_minute_per_agent.get();
    let a_minute = 61_000;

    // One request waits for the owner's resolution with an until-revoked grant; each other
    // request rests on that grant and waits for the owner too. At most `rate - 1` calls a
    // minute.
    let (first, grant, fresh) = h.approved(1, "call-0", "until_revoked");
    let order = h.dispatch(&fresh, &[&grant]);
    let differs = applied_report(Some((&order_event_id(&order), "1")), false, None);
    let _ = h.attempt(&order, differs);
    assert_eq!(h.state(&first), "needs_owner_resolution");
    for n in 1..open {
        if n % (rate - 1) == 0 {
            h.advance(a_minute);
        }
        let (request_id, output) = h.propose(1, &format!("call-{n}"));
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        let output = h.prove(&job, Outcome::Permit, &[&grant]);
        let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
        let order = h.dispatch(&fresh, &[&grant]);
        let differs = applied_report(Some((&order_event_id(&order), "1")), false, None);
        let _ = h.attempt(&order, differs);
        assert_eq!(h.state(&request_id), "needs_owner_resolution");
    }
    h.advance(a_minute);

    // While the checker is ready, one more call is refused `busy`.
    let (reply, _) = h.call(
        1,
        "call-busy",
        CREATE,
        create_params(ACCOUNT, CALENDAR, "x"),
    );
    assert_eq!(error(&reply)["code"], json!("busy"), "{reply}");
    assert_eq!(
        error(&reply)["detail"]["limit"],
        json!("open_requests_per_agent")
    );
    // The busy window ends and its audit row is written; then the baseline.
    h.advance(a_minute);
    let _ = h.tick();
    assert!(h.audit().iter().any(|row| row.kind == "agent_busy"));
    let head = h.ledger_head();
    let audited = h.audit().len();

    let _ = h.handle(Input::ProverHealth(ProverStatus::Starting));
    assert_eq!(h.ledger_head(), head);
    let output = h.send_call(
        1,
        "call-late",
        CREATE,
        create_params(ACCOUNT, CALENDAR, "x"),
    );
    only_the_refusal(&output, "call-late", CREATE);
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.audit().len(), audited);

    let _ = h.quit();
    let after: Vec<String> = h
        .ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| r.operation_type)
        .collect();
    assert_eq!(after, ["broker.quit"]);
    assert_eq!(h.audit().len(), audited);
    assert_eq!(
        h.read(|r| r.request_by_call(&id(AGENT), &id("call-late"))),
        None
    );
    h.verify();
}

/// p02. B.10, I.3 B-8, R5-109: the synthetic classifier reports its status as unavailable and
/// counts as ready in a debug build, so a synthetic run still creates requests and opens
/// cards: a change goes to classification and its card opens on the classifier's
/// `need_approval`, and a list makes a request.
#[test]
fn a_synthetic_classifier_run_still_creates_requests_and_opens_cards() {
    let mut h = Harness::new("p02", synthetic());
    h.setup();
    assert_eq!(h.snapshot()["health"]["prover"], json!("unavailable"));
    let (request_id, output) = h.propose(1, "call-1");
    assert!(output.agent.is_empty(), "the call was answered at received");
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&request_id), "pending_approval");
    let reply = reply_to(&output, 1, "call-1").expect("the held answer leaves");
    assert_eq!(
        reply["result"]["request"]["status"]["state"],
        json!("pending_approval")
    );
    assert_ne!(h.details(&request_id)["card"], Value::Null);

    let (list, output) = h.propose_call(1, "call-2", LIST, json!({}));
    assert!(output.halt.is_none());
    assert_ne!(list, request_id);
    h.kill();
    assert!(
        h.read(|r| r.request(&id(&list))).is_some(),
        "the list made no request"
    );
    h.verify();
}
