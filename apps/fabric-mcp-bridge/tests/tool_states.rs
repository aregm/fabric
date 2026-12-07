#![cfg(all(unix, debug_assertions))]
//! Process tests p03 to p06 of design 10.2 and p22 of design 14.5: request states and broker
//! errors as the agent sees them (design 3.7), and the practice run (design 14.1 B3).

mod support;

use std::time::{Duration, Instant};

use serde_json::json;
use support::broker::{Answer, Enrollment, Reply, StandIn};
use support::client::{Bridge, result_of};
use support::scratch::Scratch;
use support::{
    AGENT, PRACTICE, create_arguments, fixture_error, fixture_outcome, pairing_codes,
    plain_outcome, tool_view,
};

// p03: a create answered pending_approval after the stand-in holds its answer; a later status
// call answers applied.
#[test]
fn p03_pending_approval_then_applied() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    let pending = fixture_outcome("accept-agent-response-pending-approval");
    let request_id = pending["request"]["request_id"]
        .as_str()
        .expect("id")
        .to_owned();
    let expires = pending["request"]["status"]["approval_expires_at"]
        .as_str()
        .expect("expiry")
        .to_owned();
    broker.script(
        Reply::outcome("fabric_calendar_propose_create", pending.clone())
            .delayed(Duration::from_millis(300)),
    );
    let applied = plain_outcome(&request_id, "applied");
    broker.script(Reply::outcome("fabric_request_status", applied.clone()));
    let mut bridge = Bridge::start(&scratch, AGENT);

    let started = Instant::now();
    let response = bridge.call_modern(
        json!(1),
        "fabric_calendar_propose_create",
        create_arguments("Planning block"),
    );
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "the answer was held"
    );
    let view = tool_view(result_of(&response));
    assert!(
        !view.is_error,
        "design 3.7: pending_approval is not an error: {view:?}"
    );
    assert_eq!(view.outcome("fabric_calendar_propose_create"), &pending);
    assert!(view.guidance.contains(&request_id), "{}", view.guidance);
    assert!(
        view.guidance.contains("fabric_request_status"),
        "{}",
        view.guidance
    );
    assert!(
        view.guidance.contains(&expires),
        "design 3.7: the card's expiry: {}",
        view.guidance
    );

    let response = bridge.call_modern(
        json!(2),
        "fabric_request_status",
        json!({"request_id": request_id}),
    );
    let view = tool_view(result_of(&response));
    assert!(!view.is_error, "{view:?}");
    assert_eq!(view.outcome("fabric_request_status"), &applied);
    assert!(view.guidance.contains(&request_id), "{}", view.guidance);

    let received = broker.received();
    assert_eq!(
        received.len(),
        2,
        "design A11: only the client's calls are sent"
    );
    assert_eq!(received[1].raw["params"], json!({"request_id": request_id}));
    broker.assert_clean();
}

// p04: a blocked request shows its rule.
#[test]
fn p04_blocked_shows_rule() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    let blocked = fixture_outcome("accept-agent-response-blocked");
    let mut outcome = blocked.clone();
    // The fixture answers an update; the outcome itself is not tied to a tool (CR 14, 26).
    outcome["request"]["request_id"] = json!("request-22");
    broker.script(Reply::outcome(
        "fabric_calendar_propose_create",
        outcome.clone(),
    ));
    let mut bridge = Bridge::start(&scratch, AGENT);

    let response = bridge.call_modern(
        json!(1),
        "fabric_calendar_propose_create",
        create_arguments("Block"),
    );
    let view = tool_view(result_of(&response));
    assert!(view.is_error, "design 3.7: blocked is an error");
    assert_eq!(view.outcome("fabric_calendar_propose_create"), &outcome);
    let rule = outcome["request"]["status"]["denial"]["rule"]
        .as_str()
        .expect("rule");
    let explanation = outcome["request"]["status"]["denial"]["explanation"]
        .as_str()
        .expect("explanation");
    assert!(view.guidance.contains(rule), "{}", view.guidance);
    assert!(
        !view.guidance.contains(explanation),
        "design A27: the explanation is data only: {}",
        view.guidance
    );
    broker.assert_clean();
}

// p05: a paused agent's call shows blocked by agent_not_paused.
#[test]
fn p05_paused_agent_blocked() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    let outcome = json!({
        "request": {
            "request_id": "request-40",
            "updated_at": "2026-11-20T15:40:00.000Z",
            "status": {
                "state": "blocked",
                "denial": {"rule": "agent_not_paused", "explanation": "The owner paused this agent."},
            },
        },
        "result": null,
    });
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()));
    let mut bridge = Bridge::start(&scratch, AGENT);

    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(view.is_error);
    assert_eq!(view.outcome("fabric_calendar_list"), &outcome);
    assert!(
        view.guidance.contains("agent_not_paused"),
        "{}",
        view.guidance
    );
    broker.assert_clean();
}

// p06: undecided, prover_unavailable and busy are relayed as design 3.7 says.
#[test]
fn p06_undecided_prover_unavailable_busy() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    let undecided = fixture_outcome("accept-agent-response-undecided");
    broker.script(Reply::outcome(
        "fabric_calendar_propose_create",
        undecided.clone(),
    ));
    broker.script(Reply::error(
        "fabric_calendar_list",
        fixture_error("accept-agent-response-error-prover-unavailable"),
    ));
    let mut busy = fixture_error("accept-agent-response-error-busy-open-requests-per-agent");
    busy["detail"]["retry_after_ms"] = json!(7000);
    broker.script(Reply::error("fabric_calendar_propose_create", busy.clone()));
    let mut bridge = Bridge::start(&scratch, AGENT);

    // undecided: an error state, the outcome relayed, no reason added (CR 8).
    let response = bridge.call_modern(
        json!(1),
        "fabric_calendar_propose_create",
        create_arguments("U"),
    );
    let view = tool_view(result_of(&response));
    assert!(view.is_error, "design 3.7: undecided is an error");
    assert_eq!(view.outcome("fabric_calendar_propose_create"), &undecided);

    // prover_unavailable: relayed, not retried (design 3.7).
    let response = bridge.call_modern(json!(2), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(view.is_error);
    assert_eq!(
        view.error_code("fabric_calendar_list"),
        "prover_unavailable"
    );
    assert_eq!(
        view.data["error"],
        fixture_error("accept-agent-response-error-prover-unavailable")
    );

    // busy: the limit, its maximum and the wait in seconds.
    let response = bridge.call_modern(
        json!(3),
        "fabric_calendar_propose_create",
        create_arguments("B"),
    );
    let view = tool_view(result_of(&response));
    assert!(view.is_error);
    assert_eq!(view.error_code("fabric_calendar_propose_create"), "busy");
    assert_eq!(view.data["error"], busy);
    assert!(
        view.guidance.contains("open_requests_per_agent"),
        "{}",
        view.guidance
    );
    assert!(view.guidance.contains("25"), "{}", view.guidance);
    assert!(view.guidance.contains('7'), "{}", view.guidance);

    let tools: Vec<String> = broker.received().into_iter().map(|r| r.tool).collect();
    assert_eq!(
        tools,
        [
            "fabric_calendar_propose_create",
            "fabric_calendar_list",
            "fabric_calendar_propose_create"
        ],
        "design A11 and 3.7: no retry"
    );
    broker.assert_clean();
}

/// The first blocks of three results made while an approved connection is up (a result, a
/// pending approval, a broker error), then of a call whose connection the stand-in closes,
/// with the stand-in answering `practice`; and the stderr of the run.
fn approved_run(practice: bool) -> (Vec<String>, String, String) {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    broker.set_practice(practice);
    broker.script(Reply::outcome(
        "fabric_calendar_list",
        fixture_outcome("accept-agent-response-calendars"),
    ));
    broker.script(Reply::outcome(
        "fabric_calendar_propose_create",
        fixture_outcome("accept-agent-response-pending-approval"),
    ));
    broker.script(Reply::error(
        "fabric_calendar_list",
        fixture_error("accept-agent-response-error-prover-unavailable"),
    ));
    broker.script(Reply::new("fabric_calendar_list", Answer::Close));
    let mut bridge = Bridge::start(&scratch, AGENT);

    let mut up = Vec::new();
    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    up.push(tool_view(result_of(&response)).guidance);
    let response = bridge.call_modern(
        json!(2),
        "fabric_calendar_propose_create",
        create_arguments("P"),
    );
    up.push(tool_view(result_of(&response)).guidance);
    let response = bridge.call_modern(json!(3), "fabric_calendar_list", json!({}));
    up.push(tool_view(result_of(&response)).guidance);

    // The stand-in closes the connection with the call in flight: broker_not_running, made
    // when no connection is up.
    let response = bridge.call_modern(json!(4), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert_eq!(
        view.error_code("fabric_calendar_list"),
        "broker_not_running"
    );
    let after = view.guidance;

    let connections = broker.connections();
    assert_eq!(connections.len(), 2, "{connections:?}");
    assert_eq!(connections[1].practice, Some(practice));
    bridge.close_stdin();
    assert!(bridge.wait_exit(Duration::from_secs(10)).is_some());
    broker.assert_clean();
    (up, after, bridge.stderr_text())
}

/// The first block of the pending answer, with the stand-in answering `practice`.
fn pending_answer(practice: bool) -> String {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Pending);
    broker.set_practice(practice);
    let mut bridge = Bridge::start(&scratch, AGENT);
    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert_eq!(view.error_code("fabric_calendar_list"), "not_permitted");
    assert_eq!(broker.connections()[1].practice, Some(practice));
    view.guidance
}

// p22 (design 14.5, 14.1 B3): the stand-in answers practice: true: every result begins with
// the sentence; with pending too; with practice: false none does.
#[test]
fn p22_practice_run_sentence() {
    let (real, real_after, real_stderr) = approved_run(false);
    let (practice, practice_after, practice_stderr) = approved_run(true);

    for guidance in real.iter().chain([&real_after]) {
        assert!(
            !guidance.contains("Practice run"),
            "practice: false: {guidance}"
        );
    }
    assert_eq!(practice.len(), real.len());
    for (with, without) in practice.iter().zip(&real) {
        assert_eq!(
            with,
            &format!("{PRACTICE}{without}"),
            "the sentence, one space, then the usual wording"
        );
    }
    assert_eq!(
        practice_after, real_after,
        "design 14.1 B3: no sentence on an answer made when the connection ended"
    );
    assert!(
        practice_stderr
            .lines()
            .any(|l| l == "fabric-mcp-bridge: connected, practice run"),
        "{practice_stderr}"
    );
    assert!(
        !real_stderr.contains("practice run"),
        "practice: false is no practice run:\n{real_stderr}"
    );

    // The pending answer.
    let pending = pending_answer(true);
    let rest = pending
        .strip_prefix(PRACTICE)
        .unwrap_or_else(|| panic!("the pending answer of a practice proof: {pending}"));
    assert!(
        rest.starts_with("This agent waits for the owner's approval"),
        "{rest}"
    );
    assert_eq!(pairing_codes(rest).len(), 1, "{rest}");
    let pending = pending_answer(false);
    assert!(
        pending.starts_with("This agent waits for the owner's approval"),
        "{pending}"
    );
}
