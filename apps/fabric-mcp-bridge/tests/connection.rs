#![cfg(all(unix, debug_assertions))]
//! Process tests p07 to p10 and p15 of design 10.2 and p19 to p21 of design 14.5: the socket,
//! the handshake, enrollment and sessions.
//!
//! Phase 2 (design 14.2): the first tool call of a bridge process makes one connection that
//! ends before its first frame (index 0 at the stand-in), then the handshake connection.

mod support;

use std::path::Path;
use std::thread;
use std::time::Duration;

use serde_json::json;
use support::broker::{Enrollment, Reply, StandIn, pairing_code};
use support::client::{Bridge, bridge_exe, result_of};
use support::scratch::{Scratch, set_mode};
use support::{AGENT, code_command, entries_under, fixture_outcome, pairing_codes, tool_view};

// p07: with no socket, tools/list works and a call answers broker_not_running; after the
// stand-in starts, the next call works with the same bridge process.
#[test]
fn p07_no_broker_then_broker() {
    let scratch = Scratch::new();
    let mut bridge = Bridge::start(&scratch, AGENT);

    let response = bridge.tools_list_modern(json!(1));
    assert_eq!(
        result_of(&response)["tools"].as_array().map(Vec::len),
        Some(10)
    );

    let response = bridge.call_modern(json!(2), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(view.is_error);
    assert_eq!(
        view.error_code("fabric_calendar_list"),
        "broker_not_running"
    );

    let broker = StandIn::start(&scratch, Enrollment::Approved);
    let outcome = fixture_outcome("accept-agent-response-calendars");
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()));
    let response = bridge.call_modern(json!(3), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(!view.is_error, "{view:?}");
    assert_eq!(view.outcome("fabric_calendar_list"), &outcome);
    assert!(
        bridge.wait_exit(Duration::ZERO).is_none(),
        "design A5: the bridge keeps running"
    );
    broker.assert_clean();
}

// p08: a key the stand-in refuses gets not_permitted with the bridge's code; nothing but the
// handshake was sent.
#[test]
fn p08_refused_key_not_permitted() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::NotPermitted);
    let mut bridge = Bridge::start(&scratch, AGENT);

    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(view.is_error);
    assert_eq!(view.error_code("fabric_calendar_list"), "not_permitted");
    let codes = pairing_codes(&view.guidance);
    assert_eq!(codes.len(), 1, "one pairing code in: {}", view.guidance);
    // Design 14.1 B4 (d): not_permitted answered in the handshake.
    assert_eq!(
        view.guidance,
        format!(
            "Fabric Calendar does not accept this agent. Its code is {}. The owner can look in \
             Fabric Calendar, Agents, or wait a minute and call again.",
            codes[0]
        )
    );

    // Design 14.2: connection 0 ended before its first frame; connection 1 is the handshake.
    broker.wait_ended_before_first_frame(0);
    let connections = broker.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[1].signature_ok, Some(true));
    assert_eq!(connections[1].enrollment, Some(Enrollment::NotPermitted));
    let key = connections[1].hello.as_ref().expect("hello")["public_key"]
        .as_str()
        .expect("key")
        .to_owned();
    assert_eq!(
        codes[0],
        pairing_code(&key),
        "design 5.3: the code of the proven key"
    );
    assert_eq!(
        codes[0],
        code_command(Path::new(bridge_exe()), &scratch.key_dir)
    );

    // Give a stray frame time to arrive, then check that none did on the handshake
    // connection, and that connection 0 still carried none.
    thread::sleep(Duration::from_millis(300));
    let connections = broker.connections();
    assert!(
        connections[1].lines_after_handshake.is_empty(),
        "sent after the handshake: {:?}",
        connections[1].lines_after_handshake
    );
    assert!(connections[0].ended_before_first_frame && connections[0].hello_frame.is_none());
    assert_eq!(connections.len(), 2, "no further connection");
    assert!(broker.received().is_empty());
}

// p09: a pending agent answers with the pairing code, the same as `code` prints; after the
// stand-in approves, the next call gets a session.
#[test]
fn p09_pending_then_approved() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Pending);
    let mut bridge = Bridge::start(&scratch, AGENT);

    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(view.is_error, "design 3.7: the pending answer is an error");
    assert_eq!(view.error_code("fabric_calendar_list"), "not_permitted");
    let codes = pairing_codes(&view.guidance);
    assert_eq!(codes.len(), 1, "one pairing code in: {}", view.guidance);
    let printed = code_command(Path::new(bridge_exe()), &scratch.key_dir);
    assert_eq!(codes[0], printed);
    // Design 14.2: connection 0 ended before its first frame; connection 1 is the handshake.
    broker.wait_ended_before_first_frame(0);
    let key = broker.connections()[1].hello.as_ref().expect("hello")["public_key"]
        .as_str()
        .expect("key")
        .to_owned();
    assert_eq!(printed, pairing_code(&key));

    // Design 4.4, 14.1 B2: on pending the bridge closes the handshake connection itself.
    broker.wait_until(
        "the pending handshake connection closed",
        Duration::from_secs(5),
        |c, _| c.get(1).is_some_and(|c| c.closed),
    );
    let connections = broker.connections();
    assert!(
        !connections[1].closed_by_stand_in,
        "the bridge closed it, not the stand-in"
    );
    assert!(connections[1].lines_after_handshake.is_empty());

    broker.set_enrollment(Enrollment::Approved);
    let outcome = fixture_outcome("accept-agent-response-calendars");
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()));
    let response = bridge.call_modern(json!(2), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(!view.is_error, "{view:?}");
    assert_eq!(view.outcome("fabric_calendar_list"), &outcome);
    // Design 14.1 B10: the key is in memory, so only the handshake connection is made.
    let connections = broker.connections();
    assert_eq!(connections.len(), 3, "one new connection");
    assert!(!connections[2].ended_before_first_frame);
    let second_key = &connections[2].hello.as_ref().expect("hello")["public_key"];
    assert_eq!(second_key, &json!(key), "the same key is proven again");
    assert_eq!(broker.received()[0].connection, 2);
    broker.assert_clean();
}

// p10, first half: one connection per run; end of input closes it.
#[test]
fn p10_one_connection_end_of_input() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    let outcome = fixture_outcome("accept-agent-response-calendars");
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()));
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()));
    let mut bridge = Bridge::start(&scratch, AGENT);

    // Design A15: no connection before the first tool call.
    let _ = bridge.tools_list_modern(json!(1));
    thread::sleep(Duration::from_millis(200));
    assert!(
        broker.connections().is_empty(),
        "connected before a tool call"
    );

    for id in [2, 3] {
        let response = bridge.call_modern(json!(id), "fabric_calendar_list", json!({}));
        assert!(!tool_view(result_of(&response)).is_error);
    }
    // Design 14.2: connection 0 ended before its first frame; connection 1, the handshake
    // connection, carried both calls.
    broker.wait_ended_before_first_frame(0);
    assert_eq!(
        broker.connections().len(),
        2,
        "one handshake connection for both calls"
    );
    let on: Vec<usize> = broker.received().iter().map(|r| r.connection).collect();
    assert_eq!(on, [1, 1], "both calls on the handshake connection");

    bridge.close_stdin();
    let status = bridge
        .wait_exit(Duration::from_secs(10))
        .expect("the bridge exits");
    assert_eq!(status.code(), Some(0), "design 2.3: exit 0 at end of input");
    broker.wait_until(
        "the handshake connection closed",
        Duration::from_secs(5),
        |c, _| c.get(1).is_some_and(|c| c.closed),
    );
    assert!(!broker.connections()[1].closed_by_stand_in);
    broker.assert_clean();
}

// p10, second half: a connection the stand-in closes is replaced at the next call.
#[test]
fn p10_closed_connection_replaced() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    let outcome = fixture_outcome("accept-agent-response-calendars");
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()).then_close());
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()));
    let mut bridge = Bridge::start(&scratch, AGENT);

    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    assert!(!tool_view(result_of(&response)).is_error);
    broker.wait_ended_before_first_frame(0);
    broker.wait_until(
        "the stand-in's close of the handshake connection",
        Duration::from_secs(5),
        |c, _| c.get(1).is_some_and(|c| c.closed),
    );
    // Let the bridge read the end of the connection before the next call.
    thread::sleep(Duration::from_millis(200));

    let response = bridge.call_modern(json!(2), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(!view.is_error, "{view:?}");
    // Design 14.1 B10: the key is in memory, so the replacement is a handshake connection only.
    let connections = broker.connections();
    assert_eq!(connections.len(), 3, "one new connection");
    assert!(connections[2].hello.is_some() && !connections[2].ended_before_first_frame);
    let on: Vec<usize> = broker.received().iter().map(|r| r.connection).collect();
    assert_eq!(on, [1, 2]);
    broker.assert_clean();
}

/// Checks that a call answers broker_not_running and the stand-in sees no connection.
fn assert_refused_before_connecting(scratch: &Scratch, broker: &StandIn) {
    let mut bridge = Bridge::start(scratch, AGENT);
    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(view.is_error);
    assert_eq!(
        view.error_code("fabric_calendar_list"),
        "broker_not_running"
    );
    thread::sleep(Duration::from_millis(200));
    assert!(broker.connections().is_empty(), "design 4.2: no connection");
}

// p15, first half: a socket of mode 0666 is refused.
#[test]
fn p15_socket_mode_0666_refused() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    set_mode(&scratch.socket, 0o666);
    assert_refused_before_connecting(&scratch, &broker);
}

// p15, second half: a directory of mode 0755 is refused.
#[test]
fn p15_directory_mode_0755_refused() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    set_mode(&scratch.run_dir, 0o755);
    assert_refused_before_connecting(&scratch, &broker);
}

/// Checks a `broker_not_running` answer with no pairing code (design 14.1 B9).
fn assert_not_running_without_code(response: &serde_json::Value) {
    let view = tool_view(result_of(response));
    assert!(view.is_error);
    assert_eq!(
        view.error_code("fabric_calendar_list"),
        "broker_not_running"
    );
    assert!(
        pairing_codes(&response.to_string()).is_empty(),
        "a pairing code where nothing listens: {response}"
    );
}

// p19 (design 14.5, 14.1 B9, B14): not on macOS. `--socket` alone at a path where nothing
// exists answers broker_not_running with no pairing code; stderr gives the socket's reason and
// not the key store's; no file is made anywhere in the scratch directory.
#[cfg(not(target_os = "macos"))]
#[test]
fn p19_socket_alone_nothing_there() {
    let scratch = Scratch::new();
    let before = entries_under(&scratch.root);
    let mut bridge = Bridge::start_socket_only(&scratch.socket, &scratch.root, AGENT);
    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    assert_not_running_without_code(&response);

    bridge.close_stdin();
    assert!(
        bridge.wait_exit(Duration::from_secs(10)).is_some(),
        "the bridge exits"
    );
    let stderr = bridge.stderr_text();
    assert!(
        stderr.contains("there is no socket"),
        "the socket's reason:\n{stderr}"
    );
    assert!(
        !stderr.contains("no key store on this system") && !stderr.contains("the key was read"),
        "design 14.2 step 4: no key store is opened where nothing listens:\n{stderr}"
    );
    assert_eq!(
        entries_under(&scratch.root),
        before,
        "no file is made in the scratch directory"
    );
}

// p20 (design 14.5, 14.1 B9): `--socket` with `--key-dir` at a path where nothing exists:
// broker_not_running, no pairing code and no key file.
#[test]
fn p20_nothing_there_no_key_file() {
    let scratch = Scratch::new();
    let before = entries_under(&scratch.root);
    let mut bridge = Bridge::start(&scratch, AGENT);
    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    assert_not_running_without_code(&response);
    let response = bridge.call_modern(json!(2), "fabric_calendar_list", json!({}));
    assert_not_running_without_code(&response);

    bridge.close_stdin();
    assert!(
        bridge.wait_exit(Duration::from_secs(10)).is_some(),
        "the bridge exits"
    );
    let stderr = bridge.stderr_text();
    assert!(
        stderr.contains("there is no socket"),
        "the socket's reason:\n{stderr}"
    );
    assert!(!stderr.contains("the key was read"), "{stderr}");
    assert!(
        entries_under(&scratch.key_dir).is_empty(),
        "design 14.1 B9: no key file where nothing listens"
    );
    assert_eq!(entries_under(&scratch.root), before, "no file is made");
}

// p21 (design 14.5, 14.2): the first tool call makes two connections: the stand-in sees one
// end before any frame, then the handshake on the second; a second call uses the same
// connection.
#[test]
fn p21_first_call_two_connections() {
    let scratch = Scratch::new();
    let broker = StandIn::start(&scratch, Enrollment::Approved);
    let outcome = fixture_outcome("accept-agent-response-calendars");
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()));
    broker.script(Reply::outcome("fabric_calendar_list", outcome.clone()));
    let mut bridge = Bridge::start(&scratch, AGENT);

    let response = bridge.call_modern(json!(1), "fabric_calendar_list", json!({}));
    let view = tool_view(result_of(&response));
    assert!(!view.is_error, "{view:?}");
    assert_eq!(view.outcome("fabric_calendar_list"), &outcome);

    // Connection 0 ended before any frame; connection 1 carried the handshake and the call.
    broker.wait_ended_before_first_frame(0);
    let connections = broker.connections();
    assert_eq!(connections.len(), 2, "{connections:?}");
    assert!(!connections[1].ended_before_first_frame);
    assert_eq!(
        connections[1].hello.as_ref().expect("hello")["enrollment_id"],
        json!(AGENT)
    );
    assert_eq!(connections[1].signature_ok, Some(true));
    assert_eq!(connections[1].enrollment, Some(Enrollment::Approved));
    assert_eq!(connections[1].practice, Some(false));
    // The key was made only after the first connect showed a listener.
    assert_eq!(entries_under(&scratch.key_dir).len(), 1, "one key file");

    // A second call uses the same connection.
    let response = bridge.call_modern(json!(2), "fabric_calendar_list", json!({}));
    assert!(!tool_view(result_of(&response)).is_error);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(broker.connections().len(), 2, "no further connection");
    let on: Vec<usize> = broker.received().iter().map(|r| r.connection).collect();
    assert_eq!(on, [1, 1], "both calls on the handshake connection");
    assert!(
        !broker.connections()[1].closed,
        "the handshake connection stays"
    );

    bridge.close_stdin();
    assert!(bridge.wait_exit(Duration::from_secs(10)).is_some());
    let stderr = bridge.stderr_text();
    assert_eq!(
        stderr
            .lines()
            .filter(|l| *l == "fabric-mcp-bridge: the key was read")
            .count(),
        1,
        "the key is read once:\n{stderr}"
    );
    broker.assert_clean();
}
