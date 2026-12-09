//! The agent channel before a session (design C.5, C.6, C.7; rulings R6-14 to R6-16): one line
//! by the phase of its connection, `agent_hello` and its challenge, `agent_prove` and each of
//! its decisions, the session a proof starts, the refusals of the handshake and their audit
//! windows, and the unavailable broker. Every line goes in as `AgentInput::Line`, as the
//! adapter passes it, and every key is the key of a fixed seed: the contract's handshake
//! fixtures, RFC 8032's test key, and seeds of one repeated byte.

#![cfg(debug_assertions)]

mod common;

use std::collections::BTreeSet;

use common::*;
use fabric_broker_core::ports::{ConnectionId, HandshakeFailure, ProverStatus};
use fabric_broker_core::{
    HANDSHAKE_AUDIT_WINDOW_MS, HANDSHAKE_MS, Input, KEY_CHANGE_INTERVAL_MS, MAX_HANDSHAKES,
    MAX_KEY_CHANGES, Output, SESSION_START_WINDOW_MS, SESSIONS_PER_AGENT_WINDOW,
};
use fabric_desktop_contracts::owner::{AgentChannelProblem, ProofPurpose};
use fabric_desktop_contracts::scalar::PublicKey;
use fabric_storage::SCHEMA_VERSION;
use serde_json::{Value, json};

/// The message of every `not_permitted` of the handshake (ruling R6-15).
const REFUSED: &str = "The broker refused this connection.";
/// The public key of the contract's first handshake fixture (RFC 8032 test 1).
const KEY: &str = "ed25519:d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
/// The public key of the contract's second handshake fixture.
const OTHER_KEY: &str = "ed25519:095acc33714f1c29e75bc9445d03e517ee55a0ebeb01b7a420e96e505abf5429";
/// A signature of the right form that no key made.
fn signature() -> Value {
    json!({"signature": "0".repeat(128)})
}

/// A status call's params.
fn status_params() -> Value {
    json!({"request_id": "request-1"})
}

/// The one reply on `connection` in `output`.
fn the_reply(output: &Output, connection: u64) -> Value {
    let replies = agent_replies(output, connection);
    assert_eq!(replies.len(), 1, "{replies:?}");
    replies[0].clone()
}

/// The error of the one reply on `connection`.
fn the_error(output: &Output, connection: u64) -> Value {
    let reply = the_reply(output, connection);
    reply
        .get("error")
        .cloned()
        .unwrap_or_else(|| panic!("expected an error: {reply}"))
}

/// Asserts the one reply on `connection` is the handshake's `not_permitted` to `frame_id` and
/// `method`, and that `connection` closes in the same output.
fn assert_refused(output: &Output, connection: u64, frame_id: &str, method: &str) {
    let reply = the_reply(output, connection);
    assert_eq!(reply["id"], json!(frame_id), "{reply}");
    assert_eq!(reply["method"], json!(method), "{reply}");
    assert_eq!(reply["error"]["code"], json!("not_permitted"), "{reply}");
    assert_eq!(reply["error"]["message"], json!(REFUSED), "{reply}");
    assert_eq!(output.close, vec![ConnectionId(connection)]);
}

/// Asserts `output` answers nothing, closes nothing and binds nothing.
fn assert_silent(output: &Output) {
    assert!(output.agent.is_empty(), "{:?}", output.agent);
    assert!(output.close.is_empty(), "{:?}", output.close);
    assert!(output.bound.is_empty());
    assert!(output.halt.is_none());
}

/// The handshake windows' rows as `(cause, enrollment_id, count)`, ordered.
fn windows(h: &Harness) -> Vec<(String, Value, u64)> {
    let mut rows: Vec<_> = h
        .handshake_rows()
        .into_iter()
        .map(|row| {
            assert_eq!(row.actor_agent_id, None, "{row:?}");
            assert_eq!(row.request_id, None, "{row:?}");
            (
                row.detail["cause"].as_str().expect("a cause").to_owned(),
                row.detail["enrollment_id"].clone(),
                row.detail["count"].as_u64().expect("a count"),
            )
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

/// Moves the clock past every open handshake window and runs the pump.
fn end_windows(h: &mut Harness) {
    h.advance(u64::try_from(HANDSHAKE_AUDIT_WINDOW_MS).expect("a window"));
    let output = h.tick();
    assert!(output.halt.is_none());
}

/// The nonce of a hello's answer on `connection`, checked to be 64 lowercase hex digits at
/// schema version 3.
fn nonce_of(output: &Output, connection: u64) -> String {
    let reply = the_reply(output, connection);
    assert_eq!(reply["method"], json!("agent_hello"), "{reply}");
    assert_eq!(reply["result"]["schema_version"], json!(3), "{reply}");
    let nonce = reply["result"]["broker_nonce"]
        .as_str()
        .unwrap_or_else(|| panic!("no nonce: {reply}"))
        .to_owned();
    assert_eq!(nonce.len(), 64);
    assert!(nonce.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    nonce
}

/// An agent the owner added, that proved `key` on `connection`, was approved and then
/// removed by `remove_agent`; returns its id.
fn removed(h: &mut Harness, key: &AgentKey, connection: u64) -> String {
    let agent_id = h.enroll("Removed", key, connection);
    let (response, output) = h.remove_agent(&agent_id);
    assert!(output.halt.is_none());
    assert_eq!(result(&response)["agent"]["enrollment"], json!("removed"));
    agent_id
}

/// ct02 (C.6.3). `agent_hello` for an unknown, a pending, an approved, a removed and a seeded
/// id gets answers of one shape, each with a fresh nonce of 64 hex digits; no hello reads or
/// writes anything: the ledger head, the audit and the notices are unchanged, and nothing
/// closes.
#[test]
fn a_hello_answers_every_id_alike_and_writes_nothing() {
    let mut h = Harness::new("ct02", isabelle());
    let _ = h.seed(&[AGENT], vec![]);
    let pending = h.add_agent("Pending", "claude_code")["agent"]["agent_id"]
        .as_str()
        .expect("an id")
        .to_owned();
    let approved = h.enroll("Approved", &AgentKey::fixture_3(), 90);
    let removed = removed(&mut h, &AgentKey::fixture_2(), 91);
    let _ = h.subscribe();
    let head = h.ledger_head();
    let audit = h.audit().len();

    let ids = [
        "agent-unknown",
        pending.as_str(),
        approved.as_str(),
        removed.as_str(),
        AGENT,
    ];
    let mut nonces = BTreeSet::new();
    for (n, agent) in ids.iter().enumerate() {
        let connection = 10 + u64::try_from(n).expect("a small number");
        let output = h.hello_on(connection, agent, KEY);
        assert!(output.close.is_empty() && output.bound.is_empty());
        assert!(output.owner.is_empty(), "{:?}", output.owner);
        let reply = the_reply(&output, connection);
        assert_eq!(reply["id"], json!(format!("hello-{connection}")));
        let members: BTreeSet<&str> = reply["result"]
            .as_object()
            .expect("a result")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(members, BTreeSet::from(["broker_nonce", "schema_version"]));
        assert!(
            nonces.insert(nonce_of(&output, connection)),
            "a nonce came twice"
        );
    }
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.audit().len(), audit);
    h.verify();
}

/// ct03 (C.6.3 step 2). A hello at schema version 2 gets `unsupported_schema_version` with
/// what it sent and what the broker speaks, its connection closes, and the window counts it
/// `unsupported_schema`, with no id.
#[test]
fn a_hello_at_another_schema_version_is_refused_and_counted() {
    let mut h = Harness::new("ct03", isabelle());
    let output = h.send_line(4, "hello-4", "agent_hello", hello_params(2, AGENT, KEY));
    let error = the_error(&output, 4);
    assert_eq!(error["code"], json!("unsupported_schema_version"));
    assert_eq!(error["detail"], json!({"received": 2, "supported": 3}));
    assert_eq!(the_reply(&output, 4)["id"], json!("hello-4"));
    assert_eq!(output.close, vec![ConnectionId(4)]);
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("unsupported_schema".to_owned(), Value::Null, 1)]
    );
    h.verify();
}

/// ct14 (C.6.5). Failed handshakes are counted in memory and written as one
/// `handshake_failed` row per cause and known id per window, actor the broker, with the count:
/// 100 tool frames before a hello make one row of 100, three oversized lines one of 3, and the
/// adapter's refusals at accept one row per cause with their counts; a count of 0 opens
/// nothing. Nothing is written per attempt, the window's end is the broker's next due time, and
/// no id a peer claimed reaches the audit.
#[test]
fn failed_handshakes_are_one_audit_row_per_cause_and_window() {
    let mut h = Harness::new("ct14", isabelle());
    let claimed = "agent-claimed-by-a-peer";
    let start = h.now;
    let audit = h.audit().len();
    for n in 0..100 {
        let output = h.send_line(
            1_000 + n,
            &format!("{claimed}-{n}"),
            "fabric_request_status",
            status_params(),
        );
        assert_eq!(output.close, vec![ConnectionId(1_000 + n)]);
    }
    for n in 0..3 {
        let output = h.oversized_on(2_000 + n);
        assert!(output.agent.is_empty());
        assert_eq!(output.close, vec![ConnectionId(2_000 + n)]);
    }
    let output = h.send_line(
        3_000,
        "hello-x",
        "agent_hello",
        hello_params(9, claimed, KEY),
    );
    assert_eq!(
        the_error(&output, 3_000)["code"],
        json!("unsupported_schema_version")
    );
    for (cause, count) in [
        (HandshakeFailure::TooMany, 5),
        (HandshakeFailure::TimedOut, 2),
        (HandshakeFailure::PeerUser, 0),
    ] {
        assert_silent(&h.refused_at_accept(cause, count));
    }
    assert_eq!(h.audit().len(), audit, "a row was written per attempt");
    let window = u64::try_from(HANDSHAKE_AUDIT_WINDOW_MS).expect("a window");
    assert_eq!(h.broker().next_due_ms(), Some(start + window));

    h.advance(window - 1);
    let _ = h.tick();
    assert_eq!(h.audit().len(), audit);
    h.advance(1);
    let _ = h.tick();
    assert_eq!(
        windows(&h),
        vec![
            ("frame_before_hello".to_owned(), Value::Null, 100),
            ("oversized".to_owned(), Value::Null, 3),
            ("timed_out".to_owned(), Value::Null, 2),
            ("too_many".to_owned(), Value::Null, 5),
            ("unsupported_schema".to_owned(), Value::Null, 1),
        ]
    );
    for row in h.handshake_rows() {
        assert_eq!(row.detail["window_start_ms"], json!(start));
        assert_eq!(row.detail["window_end_ms"], json!(start + window));
        assert!(!row.detail.to_string().contains("claimed"), "{row:?}");
    }
    assert_eq!(h.broker().next_due_ms(), None);
    h.verify();
}

/// C.6.5: the quit writes every open handshake window in its own commit, ended at the quit.
#[test]
fn the_quit_writes_the_open_handshake_windows() {
    let mut h = Harness::new("handshake-quit", isabelle());
    let start = h.now;
    let _ = h.oversized_on(7);
    h.advance(1_000);
    let _ = h.quit();
    let rows = h.handshake_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].detail["cause"], json!("oversized"));
    assert_eq!(rows[0].detail["window_start_ms"], json!(start));
    assert_eq!(rows[0].detail["window_end_ms"], json!(start + 1_000));
    h.verify();
}

/// ct15 (C.6.3 step 1). With `MAX_HANDSHAKES` connections challenged, one more hello closes its
/// connection with no answer and is counted `too_many`; once a challenged connection
/// disconnects, a hello is answered again.
#[test]
fn a_hello_past_the_cap_of_challenges_is_closed_and_counted() {
    let mut h = Harness::new("ct15", isabelle());
    let cap = u64::try_from(MAX_HANDSHAKES).expect("a cap");
    for connection in 1..=cap {
        let output = h.hello_on(connection, AGENT, KEY);
        let _ = nonce_of(&output, connection);
    }
    let output = h.hello_on(cap + 1, AGENT, KEY);
    assert!(output.agent.is_empty(), "{:?}", output.agent);
    assert_eq!(output.close, vec![ConnectionId(cap + 1)]);

    assert_silent(&h.disconnect(1));
    let output = h.hello_on(cap + 2, AGENT, KEY);
    let _ = nonce_of(&output, cap + 2);
    end_windows(&mut h);
    assert_eq!(windows(&h), vec![("too_many".to_owned(), Value::Null, 1)]);
    h.verify();
}

/// ct22 (C.6.2 "new", CD11). Before a hello, a tool frame, a cancel and a prove get the
/// handshake's `not_permitted`; a line that is not strict JSON gets `malformed_frame` with no
/// id, a frame of another protocol `unsupported_protocol` with its id, a method the channel
/// does not have `unknown_method`. Each closes its connection and counts `frame_before_hello`.
#[test]
fn a_frame_before_the_hello_is_refused_closed_and_counted() {
    let mut h = Harness::new("ct22", isabelle());
    let output = h.send_line(1, "call-1", "fabric_request_status", status_params());
    assert_refused(&output, 1, "call-1", "fabric_request_status");
    let output = h.send_line(2, "cancel-1", "agent_cancel", json!({"call_id": "call-1"}));
    assert_refused(&output, 2, "cancel-1", "agent_cancel");
    let output = h.send_line(3, "prove-1", "agent_prove", signature());
    assert_refused(&output, 3, "prove-1", "agent_prove");

    let output = h.line(4, b"not json");
    let reply = the_reply(&output, 4);
    assert_eq!(reply["error"]["code"], json!("malformed_frame"), "{reply}");
    assert_eq!(reply["id"], Value::Null);
    assert_eq!(output.close, vec![ConnectionId(4)]);

    let line = serde_json::to_vec(&json!({"protocol": "other/1", "id": "x-1",
        "method": "agent_hello", "params": {}}))
    .expect("a line");
    let output = h.line(5, &line);
    let reply = the_reply(&output, 5);
    assert_eq!(
        reply["error"]["code"],
        json!("unsupported_protocol"),
        "{reply}"
    );
    assert_eq!(reply["id"], json!("x-1"));
    assert_eq!(output.close, vec![ConnectionId(5)]);

    let output = h.send_line(6, "x-2", "agent_dance", json!({}));
    let reply = the_reply(&output, 6);
    assert_eq!(reply["error"]["code"], json!("unknown_method"), "{reply}");
    assert_eq!(output.close, vec![ConnectionId(6)]);

    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("frame_before_hello".to_owned(), Value::Null, 6)]
    );
    h.verify();
}

/// C.6.2 "challenged": after a hello, anything but a prove (a tool frame, a cancel, a second
/// hello, a line that does not decode) forgets the challenge, is refused, closes the connection
/// and counts `frame_before_hello`.
#[test]
fn a_challenged_connection_takes_only_a_prove() {
    let mut h = Harness::new("challenged", isabelle());
    let cases: [(&str, &str, Value); 3] = [
        ("call-1", "fabric_request_status", status_params()),
        ("cancel-1", "agent_cancel", json!({"call_id": "call-1"})),
        ("hello-again", "agent_hello", hello_params(3, AGENT, KEY)),
    ];
    for (n, (frame_id, method, params)) in cases.into_iter().enumerate() {
        let connection = 1 + u64::try_from(n).expect("a small number");
        let _ = nonce_of(&h.hello_on(connection, AGENT, KEY), connection);
        let output = h.send_line(connection, frame_id, method, params);
        assert_refused(&output, connection, frame_id, method);
    }
    let _ = nonce_of(&h.hello_on(9, AGENT, KEY), 9);
    let output = h.line(9, b"{");
    assert_eq!(the_error(&output, 9)["code"], json!("malformed_frame"));
    assert_eq!(output.close, vec![ConnectionId(9)]);
    // Every challenge is forgotten: nothing waits on its deadline.
    assert_eq!(
        h.broker().next_due_ms(),
        Some(h.now + u64::try_from(HANDSHAKE_AUDIT_WINDOW_MS).expect("a window"))
    );
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("frame_before_hello".to_owned(), Value::Null, 4)]
    );
    h.verify();
}

/// ct23 (C.6.2, oversized). An oversized line on a new or a challenged connection closes it
/// with no answer and counts `oversized`; on a bound connection it gets `malformed_frame` with
/// no id, the connection stays open and nothing is counted. The bound connection comes from the
/// debug connect of a seeded agent.
#[test]
fn an_oversized_line_closes_a_handshake_and_spares_a_session() {
    let mut h = Harness::new("ct23", isabelle());
    h.setup();
    let output = h.oversized_on(2);
    assert!(output.agent.is_empty());
    assert_eq!(output.close, vec![ConnectionId(2)]);

    let _ = nonce_of(&h.hello_on(3, AGENT, KEY), 3);
    let output = h.oversized_on(3);
    assert!(output.agent.is_empty());
    assert_eq!(output.close, vec![ConnectionId(3)]);

    let output = h.oversized_on(1);
    let reply = the_reply(&output, 1);
    assert_eq!(reply["error"]["code"], json!("malformed_frame"), "{reply}");
    assert_eq!(reply["id"], Value::Null);
    assert_eq!(reply["method"], Value::Null);
    assert!(output.close.is_empty());
    let output = h.send_line(1, "call-1", "fabric_request_status", status_params());
    assert_eq!(the_error(&output, 1)["code"], json!("not_found"));

    end_windows(&mut h);
    assert_eq!(windows(&h), vec![("oversized".to_owned(), Value::Null, 2)]);
    h.verify();
}

/// C.6.2 "bound": a tool frame on a bound connection is a call; a line that does not decode
/// gets the layer's error and the connection stays open; a hello or a prove gets the
/// handshake's `not_permitted` and the connection closes with no count (ruling R6-15). The
/// session lives until the connection's `Disconnect`, which ends it `disconnected`.
#[test]
fn a_bound_connection_takes_calls_and_refuses_the_handshake() {
    let mut h = Harness::new("bound", isabelle());
    h.setup();
    let output = h.send_line(1, "call-1", "fabric_request_status", status_params());
    assert_eq!(the_error(&output, 1)["code"], json!("not_found"));
    assert!(output.close.is_empty());
    let output = h.line(1, b"[]");
    assert_eq!(the_error(&output, 1)["code"], json!("malformed_frame"));
    assert!(output.close.is_empty());
    let output = h.send_line(1, "x-1", "fabric_calendar_list", json!({"extra": 1}));
    let reply = the_reply(&output, 1);
    assert_eq!(reply["error"]["code"], json!("invalid_params"), "{reply}");
    assert_eq!(reply["id"], json!("x-1"));
    assert!(output.close.is_empty());

    let output = h.hello_on(1, AGENT, KEY);
    assert_refused(&output, 1, "hello-1", "agent_hello");
    assert_ne!(h.agent_view(AGENT)["session"], Value::Null);
    // A line on the closed connection is dropped.
    assert_silent(&h.send_line(1, "call-2", "fabric_request_status", status_params()));
    let output = h.disconnect(1);
    assert!(output.halt.is_none());
    assert_eq!(h.agent_view(AGENT)["session"], Value::Null);
    let last = h.ledger().last().expect("a row").operation_type.clone();
    assert_eq!(last, "agent.disconnect");

    let _ = h.connect(2, AGENT);
    let output = h.send_line(2, "prove-1", "agent_prove", signature());
    assert_refused(&output, 2, "prove-1", "agent_prove");
    end_windows(&mut h);
    assert!(windows(&h).is_empty(), "{:?}", windows(&h));
    h.verify();
}

/// ct24 (CD13). A line or an oversized line on a connection the core closed, before its
/// `Disconnect`, is dropped with no answer and no count; after the `Disconnect` the id is a new
/// connection again. A debug connect on a closing id binds it, and its lines are read again.
#[test]
fn a_line_on_a_closing_connection_is_dropped() {
    let mut h = Harness::new("ct24", isabelle());
    let _ = h.seed(&[AGENT], vec![]);
    let output = h.send_line(5, "call-1", "fabric_request_status", status_params());
    assert_refused(&output, 5, "call-1", "fabric_request_status");
    assert_silent(&h.send_line(5, "call-2", "fabric_request_status", status_params()));
    assert_silent(&h.hello_on(5, AGENT, KEY));
    assert_silent(&h.oversized_on(5));
    assert_silent(&h.line(5, b"not json"));

    assert_silent(&h.disconnect(5));
    let _ = nonce_of(&h.hello_on(5, AGENT, KEY), 5);

    let output = h.send_line(6, "call-3", "fabric_request_status", status_params());
    assert_refused(&output, 6, "call-3", "fabric_request_status");
    let _ = h.connect(6, AGENT);
    let output = h.send_line(6, "call-4", "fabric_request_status", status_params());
    assert_eq!(the_error(&output, 6)["code"], json!("not_found"));

    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("frame_before_hello".to_owned(), Value::Null, 2)]
    );
    h.verify();
}

/// ct25 (CD14; ruling R6-15). A challenge has `HANDSHAKE_MS` on the core clock: its deadline is
/// the broker's next due time, the pump closes its connection once the deadline comes, with no
/// answer, and counts nothing, since the adapter counted it. A line on it is then dropped.
#[test]
fn a_late_challenge_is_closed_by_the_pump_and_not_counted() {
    let mut h = Harness::new("ct25", isabelle());
    let start = h.now;
    let deadline = u64::try_from(HANDSHAKE_MS).expect("a deadline");
    let _ = nonce_of(&h.hello_on(1, AGENT, KEY), 1);
    assert_eq!(h.broker().next_due_ms(), Some(start + deadline));
    h.advance(deadline - 1);
    assert_silent(&h.tick());
    h.advance(1);
    let output = h.tick();
    assert!(output.agent.is_empty());
    assert_eq!(output.close, vec![ConnectionId(1)]);
    assert_eq!(h.broker().next_due_ms(), None);
    assert_silent(&h.send_line(1, "prove-1", "agent_prove", signature()));
    end_windows(&mut h);
    assert!(h.handshake_rows().is_empty());
    h.verify();
}

/// Ruling R6-15: every `not_permitted` of the handshake, whatever its reason, carries one
/// fixed message, so a peer cannot tell why it was refused.
#[test]
fn every_refusal_of_the_handshake_has_one_message() {
    let mut h = Harness::new("one-message", isabelle());
    h.setup();
    let mut outputs = Vec::new();
    // Bound: a hello and a prove.
    outputs.push((1, h.hello_on(1, AGENT, KEY)));
    let _ = h.connect(2, AGENT);
    outputs.push((2, h.send_line(2, "prove-1", "agent_prove", signature())));
    // New: a tool frame, a cancel and a prove.
    outputs.push((
        3,
        h.send_line(3, "call-1", "fabric_request_status", status_params()),
    ));
    outputs.push((
        4,
        h.send_line(4, "cancel-1", "agent_cancel", json!({"call_id": "x"})),
    ));
    outputs.push((5, h.send_line(5, "prove-2", "agent_prove", signature())));
    // Challenged: a tool frame, a second hello and a prove.
    for (connection, frame_id, method, params) in [
        (6, "call-2", "fabric_request_status", status_params()),
        (7, "hello-again", "agent_hello", hello_params(3, AGENT, KEY)),
        (8, "prove-3", "agent_prove", signature()),
    ] {
        let _ = nonce_of(
            &h.hello_on(connection, "agent-unknown", OTHER_KEY),
            connection,
        );
        outputs.push((
            connection,
            h.send_line(connection, frame_id, method, params),
        ));
    }
    let messages: BTreeSet<String> = outputs
        .iter()
        .map(|(connection, output)| {
            let error = the_error(output, *connection);
            assert_eq!(error["code"], json!("not_permitted"), "{error}");
            error["message"].as_str().expect("a message").to_owned()
        })
        .collect();
    assert_eq!(messages, BTreeSet::from([REFUSED.to_owned()]));
    h.verify();
}

/// C.6.2: a `Disconnect` forgets the connection's challenge, so it frees a place under the cap
/// and its deadline is no longer due.
#[test]
fn a_disconnect_forgets_the_challenge() {
    let mut h = Harness::new("disconnect-challenge", isabelle());
    let _ = nonce_of(&h.hello_on(1, AGENT, KEY), 1);
    assert!(h.broker().next_due_ms().is_some());
    assert_silent(&h.disconnect(1));
    assert_eq!(h.broker().next_due_ms(), None);
    let cap = u64::try_from(MAX_HANDSHAKES).expect("a cap");
    for connection in 10..10 + cap {
        let _ = nonce_of(&h.hello_on(connection, AGENT, KEY), connection);
    }
    h.verify();
}

/// C.6.1: a connection is closed once. A hello on a bound connection closes it and leaves it
/// bound; when its session then ends, here by the debug connect of the same agent on another
/// connection, no second close goes out, and the quit closes each open connection once.
#[test]
fn a_closing_connection_is_not_closed_again() {
    let mut h = Harness::new("close-once", isabelle());
    h.setup();
    let output = h.hello_on(1, AGENT, KEY);
    assert_eq!(output.close, vec![ConnectionId(1)]);
    let output = h.connect(2, AGENT);
    assert!(
        !output.close.contains(&ConnectionId(1)),
        "{:?}",
        output.close
    );
    let _ = nonce_of(&h.hello_on(3, AGENT, KEY), 3);
    let output = h.quit();
    assert_eq!(output.close, vec![ConnectionId(2), ConnectionId(3)]);
    h.verify();
}

/// C.7.3 at quit: a challenged connection closes with the bound ones, and nothing is answered
/// on it.
#[test]
fn the_quit_closes_the_challenged_connections() {
    let mut h = Harness::new("quit-challenged", isabelle());
    h.setup();
    let _ = nonce_of(&h.hello_on(3, AGENT, KEY), 3);
    let output = h.quit();
    assert!(agent_replies(&output, 3).is_empty());
    assert!(output.close.contains(&ConnectionId(1)));
    assert!(output.close.contains(&ConnectionId(3)));
    h.verify();
}

/// ct26 (C.5). While the store cannot be used, a line and an oversized line close their
/// connection with no answer, and a count of refusals, a disconnect and the listener's state
/// are dropped; nothing is written. The store is marked as written by a newer build, a state
/// that only a newer broker makes and that this broker never writes.
#[test]
fn an_unavailable_broker_closes_lines_and_drops_counts() {
    let mut h = Harness::new("ct26", no_prover());
    let _ = h.quit();
    h.raw()
        .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
        .expect("mark the store as written by a newer build");
    h.advance(1_000);
    let output = h.start();
    assert!(output.halt.is_none());
    assert!(!h.broker().store_ready());
    let head = h.ledger_head();

    let output = h.hello_on(1, AGENT, KEY);
    assert!(output.agent.is_empty());
    assert_eq!(output.close, vec![ConnectionId(1)]);
    let output = h.oversized_on(2);
    assert!(output.agent.is_empty());
    assert_eq!(output.close, vec![ConnectionId(2)]);
    assert_silent(&h.refused_at_accept(HandshakeFailure::PeerUser, 3));
    assert_silent(&h.disconnect(1));
    for state in [Ok(()), Err(AgentChannelProblem::BindFailed)] {
        let output = h.handle(Input::AgentChannel(state));
        assert_silent(&output);
        assert!(output.owner.is_empty(), "{:?}", output.owner);
    }
    assert_eq!(h.ledger_head(), head);
    assert!(h.handshake_rows().is_empty());
}

/// The contract's name of a problem of the agent channel. The match has no catch-all, so a
/// seventh problem fails to compile here until ct41 covers it.
fn problem_name(problem: AgentChannelProblem) -> &'static str {
    match problem {
        AgentChannelProblem::PathTooLong => "path_too_long",
        AgentChannelProblem::RunDirUnsafe => "run_dir_unsafe",
        AgentChannelProblem::RunDirOwner => "run_dir_owner",
        AgentChannelProblem::StaleNotSocket => "stale_not_socket",
        AgentChannelProblem::SocketMode => "socket_mode",
        AgentChannelProblem::BindFailed => "bind_failed",
    }
}

/// The contract's six problems of the agent channel.
const PROBLEMS: [AgentChannelProblem; 6] = [
    AgentChannelProblem::PathTooLong,
    AgentChannelProblem::RunDirUnsafe,
    AgentChannelProblem::RunDirOwner,
    AgentChannelProblem::StaleNotSocket,
    AgentChannelProblem::SocketMode,
    AgentChannelProblem::BindFailed,
];

/// The agent channel's two members of the snapshot's health.
fn channel(h: &mut Harness) -> Value {
    let health = h.snapshot()["health"].clone();
    json!([health["agent_channel"], health["agent_channel_problem"]])
}

/// Feeds the listener's state `state` to a subscribed broker; returns the health notices it
/// sent, after checking that it answered no agent, closed nothing and wrote no ledger row.
fn feed_channel(h: &mut Harness, state: Result<(), AgentChannelProblem>) -> Vec<Value> {
    let head = h.ledger_head();
    let output = h.handle(Input::AgentChannel(state));
    assert_silent(&output);
    assert_eq!(h.ledger_head(), head, "{state:?}");
    let all = notices(&output);
    let health = notices_of(&output, "health");
    assert_eq!(all.len(), health.len(), "{all:?}");
    health
}

/// ct41 (C.9.1; ruling R6-57). The listener's state reaches health through its own input. A
/// core that has not been fed one shows not listening with no problem. A change is one health
/// notice that carries the new state and writes no ledger row; the same state again sends
/// nothing; a health notice for a change of the rule checker carries the listener's state; each
/// of the six problems shows as not listening with that problem. A new core, after a quit and a
/// start, has not been fed one again.
#[test]
fn the_listener_s_state_is_one_health_notice_per_change() {
    let mut h = Harness::new("ct41", isabelle());
    assert_eq!(channel(&mut h), json!(["not_listening", null]));
    let cursor = h.subscribe();

    let sent = feed_channel(&mut h, Ok(()));
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["sequence"], json!(cursor + 1));
    assert_eq!(
        sent[0]["change"]["health"]["agent_channel"],
        json!("listening")
    );
    assert_eq!(
        sent[0]["change"]["health"]["agent_channel_problem"],
        Value::Null
    );
    assert_eq!(channel(&mut h), json!(["listening", null]));
    assert_eq!(h.snapshot()["health"], sent[0]["change"]["health"]);
    assert!(feed_channel(&mut h, Ok(())).is_empty());

    for status in [ProverStatus::Starting, ProverStatus::Ready] {
        let output = h.handle(Input::ProverHealth(status));
        let sent = notices_of(&output, "health");
        assert_eq!(sent.len(), 1, "{status:?}: {sent:?}");
        let health = &sent[0]["change"]["health"];
        assert_eq!(
            json!([health["agent_channel"], health["agent_channel_problem"]]),
            json!(["listening", null]),
            "{status:?}"
        );
    }

    for problem in PROBLEMS {
        let sent = feed_channel(&mut h, Err(problem));
        assert_eq!(sent.len(), 1, "{problem:?}: {sent:?}");
        let expected = json!(["not_listening", problem_name(problem)]);
        let health = &sent[0]["change"]["health"];
        assert_eq!(
            json!([health["agent_channel"], health["agent_channel_problem"]]),
            expected,
            "{problem:?}"
        );
        assert_eq!(channel(&mut h), expected, "{problem:?}");
        assert!(feed_channel(&mut h, Err(problem)).is_empty(), "{problem:?}");
    }

    let sent = feed_channel(&mut h, Ok(()));
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(channel(&mut h), json!(["listening", null]));

    let _ = h.quit();
    h.advance(1_000);
    let output = h.start();
    assert!(output.halt.is_none());
    assert_eq!(channel(&mut h), json!(["not_listening", null]));
    h.verify();
}

/// C.5: the causes are the fourteen of 0.4.6, each written in the audit by its own name.
#[test]
fn the_handshake_causes_have_their_audit_names() {
    let names: Vec<&str> = HandshakeFailure::ALL.iter().map(|c| c.name()).collect();
    assert_eq!(
        names,
        [
            "frame_before_hello",
            "oversized",
            "unsupported_schema",
            "too_many",
            "timed_out",
            "peer_user",
            "bad_signature",
            "unknown_id",
            "removed",
            "wrong_key",
            "key_in_use",
            "key_change_too_soon",
            "too_many_keys",
            "too_many_sessions",
        ]
    );
}

/// Ruling R6-14: the debug inputs keep their meaning. A debug connect on an id in use ends the
/// old binding as a disconnect does (`agent.disconnect`, then `agent.connect`), closes nothing,
/// and is not a handshake: nothing is in `Output.bound`. A debug call that carries a hello or a
/// prove is refused `not_permitted` with the handshake's message and closes nothing.
#[test]
fn the_debug_inputs_keep_their_meaning() {
    let mut h = Harness::new("debug-inputs", isabelle());
    h.setup();
    let head = h.ledger_head();
    let output = h.connect(1, AGENT);
    assert!(output.close.is_empty() && output.bound.is_empty());
    let rows: Vec<String> = h
        .ledger()
        .into_iter()
        .filter(|row| row.seq > head)
        .map(|row| row.operation_type)
        .collect();
    assert_eq!(rows, ["agent.disconnect", "agent.connect"]);
    assert_ne!(h.agent_view(AGENT)["session"], Value::Null);

    for (frame_id, method, params) in [
        ("hello-1", "agent_hello", hello_params(3, AGENT, KEY)),
        ("prove-1", "agent_prove", signature()),
    ] {
        let output = h.send_call(1, frame_id, method, params);
        let error = the_error(&output, 1);
        assert_eq!(error["code"], json!("not_permitted"), "{error}");
        assert_eq!(error["message"], json!(REFUSED));
        assert!(output.close.is_empty());
    }
    let output = h.send_line(1, "call-1", "fabric_request_status", status_params());
    assert_eq!(the_error(&output, 1)["code"], json!("not_found"));
    h.verify();
}

// agent_prove (C.6.4), the session it starts (C.7.1) and pause (C.7.2).

/// An agent the owner added; returns its id.
fn added(h: &mut Harness, name: &str) -> String {
    h.add_agent(name, "claude_code")["agent"]["agent_id"]
        .as_str()
        .expect("an id")
        .to_owned()
}

/// Asserts the one reply on `connection` answers the proof `prove-<connection>` with
/// `enrollment` and the practice fact of a run with the practice provider.
fn assert_proved(output: &Output, connection: u64, enrollment: &str) {
    let reply = the_reply(output, connection);
    assert_eq!(reply["id"], json!(format!("prove-{connection}")), "{reply}");
    assert_eq!(reply["method"], json!("agent_prove"), "{reply}");
    assert_eq!(
        reply["result"],
        json!({"enrollment": enrollment, "practice": true}),
        "{reply}"
    );
}

/// The ledger rows after `head`, as `(operation type, its operations, its agent actor)`.
fn rows_after(h: &Harness, head: i64) -> Vec<(String, Vec<String>, Option<String>)> {
    h.ledger()
        .into_iter()
        .filter(|row| row.seq > head)
        .map(|row| {
            let actor: Option<String> = h
                .raw()
                .query_row(
                    "SELECT actor_agent_id FROM ledger WHERE seq = ?1",
                    [row.seq],
                    |r| r.get(0),
                )
                .expect("a ledger row");
            (row.operation_type, h.operations(row.seq), actor)
        })
        .collect()
}

/// The signature `signature` with the lowest bit of its first byte flipped.
fn flipped(signature: &str) -> String {
    let first = signature[..1].chars().next().expect("a digit");
    let digit = first.to_digit(16).expect("a hex digit") ^ 1;
    format!(
        "{}{}",
        char::from_digit(digit, 16).expect("a hex digit"),
        &signature[1..]
    )
}

/// ct04 (C.6.4 step 2, CD8). A signature with one bit flipped, and the signature of a key of
/// small order that the plain check accepts and the strict check refuses, are refused
/// `not_permitted` with the handshake's one message: the connection closes, nothing is bound
/// and nothing is written. Each is counted `bad_signature` with no id, though the store knows
/// the id, because the store is read only once a signature holds.
#[test]
fn a_signature_that_does_not_hold_is_refused_and_counted_with_no_id() {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    let mut h = Harness::new("ct04", isabelle());
    let agent = added(&mut h, "Waiting");
    let _ = h.subscribe();
    let head = h.ledger_head();
    let key = AgentKey::rfc_8032();
    let nonce = nonce_in(&h.hello_on(1, &agent, &key.public_key()), 1);
    let output = h.send_line(
        1,
        "prove-1",
        "agent_prove",
        json!({"signature": flipped(&key.sign(&agent, &nonce))}),
    );
    assert_refused(&output, 1, "prove-1", "agent_prove");
    assert!(output.bound.is_empty() && output.owner.is_empty());

    // The identity point as the key, and R the identity and S zero as the signature.
    let weak = format!("ed25519:01{}", "0".repeat(62));
    let nonce = nonce_in(&h.hello_on(2, &agent, &weak), 2);
    let text = fabric_desktop_contracts::handshake::handshake_text(
        fabric_desktop_contracts::SCHEMA_VERSION,
        &id(&agent),
        &PublicKey::new(weak.as_str()).expect("a key"),
        &fabric_desktop_contracts::scalar::Nonce::new(nonce).expect("a nonce"),
    );
    let mut key_bytes = [0_u8; 32];
    key_bytes[0] = 1;
    let mut signature_bytes = [0_u8; 64];
    signature_bytes[0] = 1;
    let weak_key = VerifyingKey::from_bytes(&key_bytes).expect("a point");
    let weak_signature = Signature::from_bytes(&signature_bytes);
    assert!(weak_key.verify(text.as_bytes(), &weak_signature).is_ok());
    assert!(
        weak_key
            .verify_strict(text.as_bytes(), &weak_signature)
            .is_err()
    );
    let output = h.send_line(
        2,
        "prove-2",
        "agent_prove",
        json!({"signature": format!("01{}", "0".repeat(126))}),
    );
    assert_refused(&output, 2, "prove-2", "agent_prove");
    assert!(output.bound.is_empty() && output.owner.is_empty());

    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.agent_view(&agent)["pairing_code"], Value::Null);
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("bad_signature".to_owned(), Value::Null, 2)]
    );
    h.verify();
}

/// ct05 (C.6.4 step 2). The nonce is in the signed text and is the connection's own: a
/// signature made for connection 1's nonce is refused on connection 2, and holds on 1.
#[test]
fn a_signature_for_another_connection_s_nonce_is_refused() {
    let mut h = Harness::new("ct05", isabelle());
    let agent = added(&mut h, "Waiting");
    let key = AgentKey::fixture_2();
    let first = nonce_in(&h.hello_on(1, &agent, &key.public_key()), 1);
    let second = nonce_in(&h.hello_on(2, &agent, &key.public_key()), 2);
    assert_ne!(first, second);
    let signature = json!({"signature": key.sign(&agent, &first)});
    let output = h.send_line(2, "prove-2", "agent_prove", signature.clone());
    assert_refused(&output, 2, "prove-2", "agent_prove");
    let output = h.send_line(1, "prove-1", "agent_prove", signature);
    assert_proved(&output, 1, "pending");
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("bad_signature".to_owned(), Value::Null, 1)]
    );
    h.verify();
}

/// ct06 (C.6.4 step 1). A nonce serves one proof: the challenge leaves memory at the proof, so
/// the same proof again on its connection is dropped while the connection closes, and after
/// its `Disconnect` it is a frame before the hello. A proof again on a connection it bound is
/// refused and closes it with no count (ruling R6-15), and the session lives on. The proof that
/// binds leaves no challenge behind: `MAX_HANDSHAKES` hellos on other connections are all
/// answered, and at `HANDSHAKE_MS` the pump closes those and not the bound connection.
#[test]
fn a_nonce_serves_one_proof() {
    let mut h = Harness::new("ct06", isabelle());
    let agent = added(&mut h, "Waiting");
    let key = AgentKey::fixture_3();
    let nonce = nonce_in(&h.hello_on(1, &agent, &key.public_key()), 1);
    let line = agent_line(
        "prove-1",
        "agent_prove",
        json!({"signature": key.sign(&agent, &nonce)}),
    );
    assert_proved(&h.line(1, &line), 1, "pending");
    let head = h.ledger_head();
    assert_silent(&h.line(1, &line));
    assert_silent(&h.disconnect(1));
    let output = h.line(1, &line);
    assert_refused(&output, 1, "prove-1", "agent_prove");
    assert_eq!(h.ledger_head(), head);

    let (response, _) = h.approve_agent(&agent);
    let _ = result(&response);
    let nonce = nonce_in(&h.hello_on(2, &agent, &key.public_key()), 2);
    let line = agent_line(
        "prove-2",
        "agent_prove",
        json!({"signature": key.sign(&agent, &nonce)}),
    );
    let output = h.line(2, &line);
    assert_proved(&output, 2, "approved");
    assert_eq!(output.bound, vec![ConnectionId(2)]);

    let cap = u64::try_from(MAX_HANDSHAKES).expect("a cap");
    let challenged: Vec<u64> = (10..10 + cap).collect();
    for &connection in &challenged {
        let _ = nonce_of(
            &h.hello_on(connection, "agent-unknown", OTHER_KEY),
            connection,
        );
    }
    h.advance(u64::try_from(HANDSHAKE_MS).expect("a deadline"));
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", output.agent);
    assert_eq!(
        output.close,
        challenged
            .iter()
            .map(|&c| ConnectionId(c))
            .collect::<Vec<_>>()
    );

    let output = h.line(2, &line);
    assert_refused(&output, 2, "prove-2", "agent_prove");
    assert!(output.bound.is_empty());
    assert_ne!(h.agent_view(&agent)["session"], Value::Null);
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("frame_before_hello".to_owned(), Value::Null, 1)]
    );
    h.verify();
}

/// ct07 and ct08 (C.6.4 rows h and k, CD9). A waiting agent's first proof stores its key in one
/// `agent.prove_key` commit by the agent: the answer is `pending` with the practice fact, the
/// connection closes, nothing is bound, and the agent notice shows the pairing code of the key,
/// its proof time and revision 2. The same key proved again is answered `pending` and closed,
/// and writes and sends nothing: the proof time stays the first one's.
#[test]
fn a_waiting_agent_s_key_is_stored_once() {
    let mut h = Harness::new("ct07", isabelle());
    let agent = added(&mut h, "Waiting");
    let _ = h.subscribe();
    let head = h.ledger_head();
    let key = AgentKey::rfc_8032();
    let proved_at = h.now;
    let output = h.prove_on(3, &agent, &key);
    assert_proved(&output, 3, "pending");
    assert_eq!(output.close, vec![ConnectionId(3)]);
    assert!(output.bound.is_empty());
    assert_eq!(
        rows_after(&h, head),
        vec![(
            "agent.prove_key".to_owned(),
            vec!["enrollment_put".to_owned()],
            Some(agent.clone())
        )]
    );
    let sent = notices_of(&output, "agent");
    assert_eq!(sent.len(), 1);
    let view = sent[0]["change"]["agent"].clone();
    assert_eq!(view["enrollment"], json!("pending"));
    assert_eq!(view["revision"], json!(2));
    assert_eq!(view["pairing_code"], json!(key.pairing_code()));
    assert_eq!(view["pairing_code"], json!("100D-25BE-C78D"));
    assert_eq!(view["key_proven_at"], timestamp(proved_at));
    assert_eq!(h.agent_view(&agent), view);

    h.advance(1_000);
    let head = h.ledger_head();
    let output = h.prove_on(4, &agent, &key);
    assert_proved(&output, 4, "pending");
    assert_eq!(output.close, vec![ConnectionId(4)]);
    assert!(notices(&output).is_empty());
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.agent_view(&agent), view);
    end_windows(&mut h);
    assert!(windows(&h).is_empty(), "{:?}", windows(&h));
    h.verify();
}

/// Ruling R6-16: the proof's answer says practice exactly when the run has the practice
/// provider attached.
#[test]
fn the_proof_says_practice_only_with_the_practice_provider() {
    for (attachments, practice) in [(isabelle(), true), (isabelle_without_provider(), false)] {
        let mut h = Harness::new("practice-fact", attachments);
        let agent = added(&mut h, "Waiting");
        let output = h.prove_on(1, &agent, &AgentKey::fixture_2());
        assert_eq!(
            the_reply(&output, 1)["result"],
            json!({"enrollment": "pending", "practice": practice})
        );
        h.verify();
    }
}

/// ct09 (C.6.4 rows i, j and k, ruling R6-15). A waiting agent's new key is refused
/// `key_change_too_soon` less than `KEY_CHANGE_INTERVAL_MS` after the current key's proof and
/// stored once that much time passed, raising the revision; after `MAX_KEY_CHANGES` changes
/// the next one is refused `too_many_keys`. A refused key leaves the stored one, and each
/// refusal is counted with the agent's id.
#[test]
fn a_waiting_agent_changes_its_key_once_a_minute_and_twenty_times_at_most() {
    let mut h = Harness::new("ct09", isabelle());
    let agent = added(&mut h, "Waiting");
    let interval = u64::try_from(KEY_CHANGE_INTERVAL_MS).expect("an interval");
    assert_proved(&h.prove_on(1, &agent, &AgentKey::numbered(1)), 1, "pending");
    h.advance(interval - 1);
    let output = h.prove_on(2, &agent, &AgentKey::numbered(2));
    assert_refused(&output, 2, "prove-2", "agent_prove");
    assert_eq!(
        h.agent_view(&agent)["pairing_code"],
        json!(AgentKey::numbered(1).pairing_code())
    );
    h.advance(1);
    assert_proved(&h.prove_on(3, &agent, &AgentKey::numbered(2)), 3, "pending");
    let view = h.agent_view(&agent);
    assert_eq!(view["revision"], json!(3));
    assert_eq!(
        view["pairing_code"],
        json!(AgentKey::numbered(2).pairing_code())
    );
    let max = u8::try_from(MAX_KEY_CHANGES).expect("a small count");
    for n in 3..=max + 1 {
        h.advance(interval);
        let connection = 10 + u64::from(n);
        assert_proved(
            &h.prove_on(connection, &agent, &AgentKey::numbered(n)),
            connection,
            "pending",
        );
    }
    assert_eq!(h.agent_view(&agent)["revision"], json!(MAX_KEY_CHANGES + 2));
    h.advance(interval);
    let output = h.prove_on(99, &agent, &AgentKey::numbered(max + 2));
    assert_refused(&output, 99, "prove-99", "agent_prove");
    assert_eq!(
        h.agent_view(&agent)["pairing_code"],
        json!(AgentKey::numbered(max + 1).pairing_code())
    );
    let proofs = h
        .ledger()
        .into_iter()
        .filter(|row| row.operation_type == "agent.prove_key")
        .count();
    assert_eq!(proofs, usize::from(max) + 1);
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![
            ("key_change_too_soon".to_owned(), json!(agent), 1),
            ("too_many_keys".to_owned(), json!(agent), 1),
        ]
    );
    h.verify();
}

/// ct10 (C.6.4 row g). A key another enrollment holds, whether that one waits, is approved or
/// was removed, is refused `key_in_use` for the waiting agent that proves it: nothing is
/// written, so the store's one key per enrollment is never refused and the broker does not
/// halt. `remove_agent` removes the removed holder.
#[test]
fn a_key_another_enrollment_holds_is_refused_and_the_broker_runs_on() {
    let mut h = Harness::new("ct10", isabelle());
    let _ = removed(&mut h, &AgentKey::numbered(3), 90);
    let holder = added(&mut h, "Holder");
    assert_proved(
        &h.prove_on(1, &holder, &AgentKey::numbered(1)),
        1,
        "pending",
    );
    let _ = h.enroll("Approved", &AgentKey::numbered(2), 2);
    let claimant = added(&mut h, "Claimant");
    let head = h.ledger_head();
    for n in 1..=3 {
        let connection = 10 + u64::from(n);
        let output = h.prove_on(connection, &claimant, &AgentKey::numbered(n));
        assert!(output.halt.is_none());
        assert_refused(
            &output,
            connection,
            &format!("prove-{connection}"),
            "agent_prove",
        );
    }
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.agent_view(&claimant)["pairing_code"], Value::Null);
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("key_in_use".to_owned(), json!(claimant), 3)]
    );
    h.verify();
}

/// C.6.4 rows a, b and c. A proof that holds for an id nothing has is counted `unknown_id`
/// with no id; for a seeded agent, which has no key and connects only by the debug connect,
/// `unknown_id` with its id; for a removed agent `removed` with its id. Each is the
/// handshake's `not_permitted` and a close, and nothing is written. `remove_agent` removes the
/// removed agent.
#[test]
fn unknown_seeded_and_removed_ids_are_refused_with_their_causes() {
    let mut h = Harness::new("rows-a-to-c", isabelle());
    let _ = h.seed(&[AGENT], vec![]);
    let removed = removed(&mut h, &AgentKey::numbered(3), 90);
    let head = h.ledger_head();
    for (connection, agent, key) in [
        (1, "agent-unknown", AgentKey::rfc_8032()),
        (2, AGENT, AgentKey::numbered(1)),
        (3, removed.as_str(), AgentKey::numbered(3)),
    ] {
        let output = h.prove_on(connection, agent, &key);
        assert_refused(
            &output,
            connection,
            &format!("prove-{connection}"),
            "agent_prove",
        );
        assert!(output.bound.is_empty());
    }
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.agent_view(AGENT)["session"], Value::Null);
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![
            ("removed".to_owned(), json!(removed), 1),
            ("unknown_id".to_owned(), Value::Null, 1),
            ("unknown_id".to_owned(), json!(AGENT), 1),
        ]
    );
    h.verify();
}

/// ct14 for proofs (C.6.5). 100 proofs that hold for ids nothing has, in one window, make one
/// `unknown_id` row with no id and a count of 100; no claimed id reaches the audit.
#[test]
fn failed_proofs_for_unknown_ids_are_one_audit_row() {
    let mut h = Harness::new("ct14-unknown", isabelle());
    let claimed = "agent-claimed-by-a-peer";
    let key = AgentKey::fixture_2();
    for n in 0..100 {
        let connection = 1_000 + n;
        let output = h.prove_on(connection, &format!("{claimed}-{n}"), &key);
        assert_refused(
            &output,
            connection,
            &format!("prove-{connection}"),
            "agent_prove",
        );
    }
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("unknown_id".to_owned(), Value::Null, 100)]
    );
    for row in h.audit() {
        assert!(!row.detail.to_string().contains("claimed"), "{row:?}");
    }
    h.verify();
}

/// ct12 (C.6.4 row f, C.7.1). An approved agent that proves its stored key gets `approved` with
/// the practice fact, its connection is bound and listed in `Output.bound` and stays open, and
/// one `agent.connect` commit by the agent starts its session. A tool line on the connection
/// is then a call.
#[test]
fn an_approved_agent_s_proof_starts_a_session_and_binds_its_connection() {
    let mut h = Harness::new("ct12", isabelle());
    let key = AgentKey::fixture_2();
    let agent = h.enroll("Approved", &key, 1);
    let _ = h.subscribe();
    let head = h.ledger_head();
    let output = h.prove_on(2, &agent, &key);
    assert_proved(&output, 2, "approved");
    assert_eq!(output.bound, vec![ConnectionId(2)]);
    assert!(output.close.is_empty());
    assert_eq!(
        rows_after(&h, head),
        vec![(
            "agent.connect".to_owned(),
            vec!["session_started".to_owned(), "agent_put".to_owned()],
            Some(agent.clone())
        )]
    );
    let sent = notices_of(&output, "agent");
    assert_eq!(sent.len(), 1);
    assert_ne!(sent[0]["change"]["agent"]["session"], Value::Null);
    assert_eq!(h.agent_view(&agent), sent[0]["change"]["agent"]);
    let output = h.send_line(2, "call-1", "fabric_request_status", status_params());
    assert_eq!(the_error(&output, 2)["code"], json!("not_found"));
    assert!(output.close.is_empty());
    end_windows(&mut h);
    assert!(windows(&h).is_empty(), "{:?}", windows(&h));
    h.verify();
}

/// ct13 (C.6.4 row d). An approved agent that proves another key is refused `wrong_key` with
/// its id: no session starts and the stored key stays.
#[test]
fn an_approved_agent_that_proves_another_key_is_refused() {
    let mut h = Harness::new("ct13", isabelle());
    let key = AgentKey::fixture_2();
    let agent = h.enroll("Approved", &key, 1);
    let head = h.ledger_head();
    let output = h.prove_on(2, &agent, &AgentKey::fixture_3());
    assert_refused(&output, 2, "prove-2", "agent_prove");
    assert!(output.bound.is_empty());
    assert_eq!(h.ledger_head(), head);
    let view = h.agent_view(&agent);
    assert_eq!(view["pairing_code"], json!(key.pairing_code()));
    assert_eq!(view["session"], Value::Null);
    end_windows(&mut h);
    assert_eq!(windows(&h), vec![("wrong_key".to_owned(), json!(agent), 1)]);
    h.verify();
}

/// ct16 (C.6.4 rows e and f, CD10). One agent's good handshakes in one minute start at most
/// `SESSIONS_PER_AGENT_WINDOW` sessions. Each new session replaces the one before, whose
/// connection closes in the same step and whose held answer is dropped with no reply; past the
/// limit a proof gets `busy` with the limit, its maximum and the wait until the oldest start
/// leaves the window, and a close, and is counted `too_many_sessions` with the agent's id.
/// Once the window passed, a proof starts a session again.
#[test]
fn an_agent_starts_at_most_six_sessions_a_minute() {
    let mut h = Harness::new("ct16", isabelle());
    let key = AgentKey::fixture_3();
    let agent = h.enroll("Approved", &key, 1);
    let head = h.ledger_head();
    let output = h.prove_on(100, &agent, &key);
    assert_eq!(output.bound, vec![ConnectionId(100)]);
    let output = h.send_line(100, "list-1", "fabric_calendar_list", json!({}));
    assert!(
        agent_replies(&output, 100).is_empty(),
        "the list was answered"
    );
    let limit = u64::try_from(SESSIONS_PER_AGENT_WINDOW).expect("a limit");
    let window = u64::try_from(SESSION_START_WINDOW_MS).expect("a window");
    for n in 1..100 {
        let connection = 100 + n;
        let output = h.prove_on(connection, &agent, &key);
        assert!(output.halt.is_none());
        if n < limit {
            assert_proved(&output, connection, "approved");
            assert_eq!(output.bound, vec![ConnectionId(connection)]);
            assert_eq!(output.close, vec![ConnectionId(connection - 1)]);
            assert!(agent_replies(&output, connection - 1).is_empty());
        } else {
            let error = the_error(&output, connection);
            assert_eq!(error["code"], json!("busy"), "{error}");
            assert_eq!(
                error["detail"],
                json!({"limit": "sessions_per_minute_per_agent", "maximum": limit,
                       "retry_after_ms": window})
            );
            assert_eq!(output.close, vec![ConnectionId(connection)]);
            assert!(output.bound.is_empty());
        }
    }
    let connects = rows_after(&h, head)
        .into_iter()
        .filter(|(operation, ..)| operation == "agent.connect")
        .count();
    assert_eq!(connects, SESSIONS_PER_AGENT_WINDOW);
    let list_answered = h.transcript.iter().any(
        |said| matches!(said, Said::Agent { connection: 100, line } if line.contains("list-1")),
    );
    assert!(!list_answered, "the dropped list was answered");
    h.advance(window);
    let output = h.prove_on(300, &agent, &key);
    assert_proved(&output, 300, "approved");
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("too_many_sessions".to_owned(), json!(agent), 100 - limit)]
    );
    h.verify();
}

/// C.7.2 with a session from a handshake: pausing the agent leaves its session and its
/// connection open, a paused agent's proof still starts a session, and once resumed its call
/// makes a request.
#[test]
fn a_paused_agent_keeps_its_handshake_session() {
    let mut h = Harness::new("pause-handshake", isabelle());
    let _ = h.seed(&[], vec![account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)]);
    let key = AgentKey::fixture_2();
    let agent = h.enroll("Approved", &key, 1);
    let _ = h.prove_on(2, &agent, &key);
    let session = h.agent_view(&agent)["session"]["session_id"].clone();
    let revision = h.agent_view(&agent)["revision"].clone();
    let (response, output) = h.owner(
        "pause_agent",
        json!({"target": {"kind": "agent", "agent_id": agent, "expected_revision": revision},
               "paused": true}),
    );
    let _ = result(&response);
    assert!(output.close.is_empty());
    let view = h.agent_view(&agent);
    assert_eq!(view["paused"], json!(true));
    assert_eq!(view["session"]["session_id"], session);
    let output = h.send_line(2, "call-1", "fabric_request_status", status_params());
    assert_eq!(the_error(&output, 2)["code"], json!("not_found"));

    let output = h.prove_on(3, &agent, &key);
    assert_proved(&output, 3, "approved");
    assert_eq!(output.close, vec![ConnectionId(2)]);
    let _ = h.pause(&agent, false);
    assert_eq!(h.agent_view(&agent)["paused"], json!(false));
    let (request_id, output) = h.propose(3, "call-2");
    assert!(output.halt.is_none());
    assert_eq!(h.details(&request_id)["request"]["agent_id"], json!(agent));
    h.verify();
}

/// An approved agent's calls after its handshake are carried as a seeded agent's are: a change
/// is asked, approved, dispatched and applied, and a read is asked, approved, read and its
/// held result released to the agent, through the store's guards for an enrolled agent's
/// requests, grants, session and release.
#[test]
fn an_approved_agent_s_calls_go_through_the_pipeline() {
    let mut h = Harness::new("enrolled-calls", isabelle());
    let _ = h.seed(&[], vec![account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)]);
    let key = AgentKey::fixture_2();
    let agent = h.enroll("Approved", &key, 9);
    assert_eq!(h.prove_on(1, &agent, &key).bound, vec![ConnectionId(1)]);

    let (change, grant, job) = h.approved(1, "call-1", "one_request");
    let order = h.dispatch(&job, &[&grant]);
    let output = h.attempt(&order, applied_as_approved(&order));
    assert!(output.halt.is_none());
    assert_eq!(h.state(&change), "reconciled");
    assert_eq!(h.details(&change)["request"]["agent_id"], json!(agent));

    let answer = busy_answer(&[(
        CALENDAR,
        WINDOW_START_MS + 9 * HOUR_MS,
        WINDOW_START_MS + 10 * HOUR_MS,
    )]);
    let (read, grant, _, _) = h.read_held(
        1,
        "call-2",
        AVAILABILITY,
        availability_params(&[CALENDAR]),
        answer,
    );
    let (release, output) = h.propose_call(
        1,
        "call-3",
        "fabric_request_result",
        json!({"request_id": read}),
    );
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none());
    assert_eq!(h.state(&release), "completed");
    let reply = reply_to(&output, 1, "call-3").expect("the result was released");
    assert_eq!(
        reply["result"]["result"]["kind"],
        json!("availability"),
        "{reply}"
    );
    h.verify();
}
