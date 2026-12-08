//! The agent channel before a session (design C.5, C.6, C.7.3; rulings R6-14, R6-15): one line
//! by the phase of its connection, `agent_hello` and its challenge, the refusals of the
//! handshake and their audit windows, and the unavailable broker. Every line goes in as
//! `AgentInput::Line`, as the adapter passes it. No session starts through the handshake in
//! this core: `agent_prove` is refused, and the tests of its rows (ct04 to ct13, ct16) are not
//! here.

#![cfg(debug_assertions)]

mod common;

use std::collections::BTreeSet;

use common::*;
use fabric_broker_core::ports::{ConnectionId, HandshakeFailure};
use fabric_broker_core::{HANDSHAKE_AUDIT_WINDOW_MS, HANDSHAKE_MS, MAX_HANDSHAKES, Output};
use fabric_desktop_contracts::owner::{AgentClient, Destination};
use fabric_desktop_contracts::scalar::{Label, PublicKey};
use fabric_storage::{AgentRow, EnrollmentRow, EnrollmentState, Mutation, SCHEMA_VERSION};
use serde_json::{Value, json};

/// The message of every `not_permitted` of the handshake (ruling R6-15).
const REFUSED: &str = "The broker refused this connection.";
/// The public key of the contract's first handshake fixture (RFC 8032 test 1).
const KEY: &str = "ed25519:d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
/// A second key.
const OTHER_KEY: &str = "ed25519:095acc33714f1c29e75bc9445d03e517ee55a0ebeb01b7a420e96e505abf5429";
/// A signature of the right form; this core checks none.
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

/// The rows of an agent the owner approved and, with `removed`, then removed, written by hand
/// in one write: the enrollment `add_agent` writes, the key a proof writes, the agents row and
/// the approval `approve_agent` writes, and the removal `remove_agent` writes. Those commands
/// make these states; `approve_agent` and `remove_agent` do not run in this core.
fn enrolled_by_hand(h: &mut Harness, agent_id: &str, key: &str, removed: bool) {
    let name = Label::new("By hand").expect("a label");
    let destination = Destination::Cloud {
        processor: Label::new("Anthropic").expect("a label"),
    };
    let at = i64::try_from(h.now).expect("a time");
    let pending = EnrollmentRow {
        enrollment_id: id(agent_id),
        revision: 1,
        registered_name: name.clone(),
        destination: destination.clone(),
        client: AgentClient::ClaudeCode,
        state: EnrollmentState::Pending,
        public_key: None,
        added_at_ms: at,
        key_proven_at_ms: None,
        approved_at_ms: None,
        removed_at_ms: None,
    };
    let proved = EnrollmentRow {
        revision: 2,
        public_key: Some(PublicKey::new(key).expect("a key")),
        key_proven_at_ms: Some(at),
        ..pending.clone()
    };
    let approved = EnrollmentRow {
        revision: 3,
        state: EnrollmentState::Approved,
        approved_at_ms: Some(at),
        ..proved.clone()
    };
    let mut mutations = vec![
        Mutation::EnrollmentPut {
            enrollment: pending,
        },
        Mutation::EnrollmentPut { enrollment: proved },
        Mutation::AgentPut {
            agent: AgentRow {
                agent_id: id(agent_id),
                revision: 1,
                registered_name: name,
                destination,
                paused: false,
                enrolled_at_ms: at,
            },
        },
        Mutation::EnrollmentPut {
            enrollment: approved.clone(),
        },
    ];
    if removed {
        mutations.push(Mutation::EnrollmentPut {
            enrollment: EnrollmentRow {
                revision: 4,
                state: EnrollmentState::Removed,
                removed_at_ms: Some(at),
                ..approved
            },
        });
    }
    h.kill();
    h.write(mutations);
    let _ = h.start();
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
    enrolled_by_hand(&mut h, "agent-approved", KEY, false);
    enrolled_by_hand(&mut h, "agent-removed", OTHER_KEY, true);
    let _ = h.subscribe();
    let head = h.ledger_head();
    let audit = h.audit().len();

    let ids = [
        "agent-unknown",
        pending.as_str(),
        "agent-approved",
        "agent-removed",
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

/// C.6.4 step 1 as far as this core goes: a prove on a challenged connection gets the
/// handshake's `not_permitted` and a close; no session starts, nothing is written and nothing
/// is counted, and the challenge is forgotten. Once the connection disconnected, a prove on its
/// id is a frame before the hello.
#[test]
fn a_prove_is_refused_and_its_challenge_forgotten() {
    let mut h = Harness::new("prove", isabelle());
    let _ = h.seed(&[AGENT], vec![]);
    let _ = h.subscribe();
    let head = h.ledger_head();
    let _ = nonce_of(&h.hello_on(1, AGENT, KEY), 1);
    let output = h.send_line(1, "prove-1", "agent_prove", signature());
    assert_refused(&output, 1, "prove-1", "agent_prove");
    assert!(output.bound.is_empty());
    assert!(output.owner.is_empty(), "{:?}", output.owner);
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.broker().next_due_ms(), None);
    assert_eq!(h.agent_view(AGENT)["session"], Value::Null);

    assert_silent(&h.disconnect(1));
    let output = h.send_line(1, "prove-2", "agent_prove", signature());
    assert_refused(&output, 1, "prove-2", "agent_prove");
    end_windows(&mut h);
    assert_eq!(
        windows(&h),
        vec![("frame_before_hello".to_owned(), Value::Null, 1)]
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
/// connection with no answer, and a count of refusals and a disconnect are dropped; nothing is
/// written. The store is marked as written by a newer build, a state that only a newer broker
/// makes and that this broker never writes.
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
    assert_eq!(h.ledger_head(), head);
    assert!(h.handshake_rows().is_empty());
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
