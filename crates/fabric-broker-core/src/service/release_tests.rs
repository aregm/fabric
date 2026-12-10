//! ct30 (C.11, CD12; ruling R6-16): what a release core lets an agent do. Compiled only in a
//! release build, where `AgentInput` has no debug input, and run by the release tests of the
//! crate's library. Every store is a test-key store in a temporary directory.

use ed25519_dalek::{Signer, SigningKey};
use fabric_desktop_contracts::handshake::handshake_text;
use fabric_desktop_contracts::scalar::{Id, Nonce, PublicKey};
use fabric_desktop_contracts::{Frame, SCHEMA_VERSION};
use serde_json::{Value, json};

use super::core::testing::{self, T0, TempDir};
use crate::broker::{Attachments, Broker, Input, Output, ProviderKind, Settings};
use crate::ports::{AgentInput, ConnectionId};

/// The seed of the contract's first handshake fixture: RFC 8032, test 1.
const SEED: [u8; 32] = [
    0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c, 0xc4,
    0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae, 0x7f, 0x60,
];

/// A broker on a test-key store, driven at `now`.
struct Release {
    dir: TempDir,
    broker: Broker,
    now: u64,
}

impl Release {
    fn start() -> Release {
        let dir = TempDir::new();
        let (broker, output) = Broker::start(
            testing::opener(&dir),
            Settings::cd_w04("release test".to_owned()),
            testing::isabelle(),
            testing::no_texts(),
            T0,
        )
        .unwrap_or_else(|e| panic!("the broker does not start: {e}"));
        assert!(output.halt.is_none());
        Release {
            dir,
            broker,
            now: T0,
        }
    }

    fn handle(&mut self, input: Input) -> Output {
        self.now += 1;
        let output = self.broker.handle(input, self.now);
        assert!(output.halt.is_none(), "{:?}", output.halt);
        output
    }

    /// The result of one owner request, which must succeed.
    fn owner(&mut self, method: &str, params: Value) -> Value {
        let line = serde_json::to_vec(&json!({"protocol": "fabric-desktop/1",
            "id": format!("{method}-1"), "method": method, "params": params}))
        .unwrap();
        let output = self.handle(Input::OwnerLine(line));
        let response = output
            .owner
            .iter()
            .map(Frame::to_value)
            .find(|frame| frame["id"] == json!(format!("{method}-1")))
            .unwrap_or_else(|| panic!("no answer to {method}"));
        response
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("{method} was refused: {response}"))
    }

    /// One agent line on `connection`; returns the output and its one reply on it.
    fn line(
        &mut self,
        connection: u64,
        frame_id: &str,
        method: &str,
        params: Value,
    ) -> (Output, Value) {
        let line = serde_json::to_vec(&json!({"protocol": "fabric-desktop/1", "id": frame_id,
            "method": method, "params": params}))
        .unwrap();
        let output = self.handle(Input::Agent(AgentInput::Line {
            connection: ConnectionId(connection),
            line,
        }));
        let replies: Vec<Value> = output
            .agent
            .iter()
            .filter(|reply| reply.connection == ConnectionId(connection))
            .map(|reply| reply.frame.to_value())
            .collect();
        assert_eq!(replies.len(), 1, "{replies:?}");
        let reply = replies[0].clone();
        (output, reply)
    }

    /// The operation types of the ledger, in order, read with a second connection.
    fn ledger(&self) -> Vec<String> {
        fabric_storage::start_up_sqlite().expect("SQLite starts up");
        let connection =
            rusqlite::Connection::open(self.dir.data().join(fabric_storage::DATABASE_FILE))
                .unwrap();
        #[cfg(target_os = "macos")]
        {
            let hex: String = fabric_storage::TEST_KEY
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            connection
                .execute_batch(&format!("PRAGMA key = \"x'{hex}'\";"))
                .unwrap();
        }
        let mut statement = connection
            .prepare("SELECT operation_type FROM ledger ORDER BY seq")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

/// The signature in hexadecimal of the handshake text for `agent_id`, `public_key` and
/// `nonce` at the contract's schema version, made with `key`.
fn sign(key: &SigningKey, agent_id: &str, public_key: &str, nonce: &str) -> String {
    let text = handshake_text(
        SCHEMA_VERSION,
        &Id::new(agent_id).unwrap(),
        &PublicKey::new(public_key).unwrap(),
        &Nonce::new(nonce).unwrap(),
    );
    fabric_desktop_contracts::digest::hex(&key.sign(text.as_bytes()).to_bytes())
}

/// ct30, compile-time half: in a release build `AgentInput` has the four inputs of a real
/// connection and no other, so a session or a call with no handshake cannot be asked for. This
/// match is exhaustive only while `Connect` and `Call` do not exist.
fn inputs(input: AgentInput) {
    match input {
        AgentInput::Line { .. }
        | AgentInput::Oversized { .. }
        | AgentInput::Refused { .. }
        | AgentInput::Disconnect { .. } => {}
    }
}

/// ct30, compile-time half (ruling R6-110): in a release build Google is the only provider, so
/// no run can attach the practice provider. This match is exhaustive only while `Practice` does
/// not exist.
fn providers(kind: ProviderKind) {
    match kind {
        ProviderKind::Google => {}
    }
}

/// ct30, run-time half: a release core reaches a session only through the handshake. An agent
/// the owner added proves a key with a fixed test seed and is told `pending` with no practice;
/// the owner approves it by its pairing code; a tool line on a fresh connection, with no
/// handshake, is then refused `not_permitted` and closed, and no session starts; a proof of
/// the approved key then starts one, again with no practice. The owner's `hello` lists no
/// capability (ruling R6-16).
#[test]
fn a_release_core_reaches_a_session_only_through_the_handshake() {
    inputs(AgentInput::Disconnect {
        connection: ConnectionId(0),
    });
    providers(ProviderKind::Google);
    let mut run = Release::start();
    let hello = run.owner(
        "hello",
        json!({"client": {"name": "test", "build": "1"}, "schema_version": SCHEMA_VERSION}),
    );
    assert_eq!(hello["capabilities"], json!([]));

    let added = run.owner(
        "add_agent",
        json!({"registered_name": "Released", "client": "claude_code"}),
    );
    let agent_id = added["agent"]["agent_id"].as_str().unwrap().to_owned();
    let key = SigningKey::from_bytes(&SEED);
    let public_key = format!(
        "ed25519:{}",
        fabric_desktop_contracts::digest::hex(&key.verifying_key().to_bytes())
    );
    let (_, reply) = run.line(
        10,
        "hello-10",
        "agent_hello",
        json!({"schema_version": SCHEMA_VERSION, "enrollment_id": agent_id,
               "public_key": public_key}),
    );
    let nonce = reply["result"]["broker_nonce"].as_str().unwrap().to_owned();
    let (output, reply) = run.line(
        10,
        "prove-10",
        "agent_prove",
        json!({"signature": sign(&key, &agent_id, &public_key, &nonce)}),
    );
    assert_eq!(
        reply["result"],
        json!({"enrollment": "pending", "practice": false})
    );
    assert_eq!(output.close, vec![ConnectionId(10)]);
    let _ = run.handle(Input::Agent(AgentInput::Disconnect {
        connection: ConnectionId(10),
    }));

    let shown = run.owner("get_snapshot", json!({}))["agents"][0].clone();
    assert_eq!(shown["agent_id"], json!(agent_id));
    let approved = run.owner(
        "approve_agent",
        json!({"agent_id": agent_id, "expected_revision": shown["revision"],
               "pairing_code": shown["pairing_code"]}),
    );
    assert_eq!(approved["agent"]["enrollment"], json!("approved"));

    let (output, reply) = run.line(
        11,
        "call-1",
        "fabric_request_status",
        json!({"request_id": "request-1"}),
    );
    assert_eq!(reply["error"]["code"], json!("not_permitted"), "{reply}");
    assert_eq!(output.close, vec![ConnectionId(11)]);
    assert!(output.bound.is_empty());
    let agent = run.owner("get_snapshot", json!({}))["agents"][0].clone();
    assert_eq!(agent["session"], Value::Null);
    assert!(
        !run.ledger().iter().any(|op| op == "agent.connect"),
        "{:?}",
        run.ledger()
    );

    // The handshake is the way: a proof of the approved key starts the session.
    let (_, reply) = run.line(
        12,
        "hello-12",
        "agent_hello",
        json!({"schema_version": SCHEMA_VERSION, "enrollment_id": agent_id,
               "public_key": public_key}),
    );
    let nonce = reply["result"]["broker_nonce"].as_str().unwrap().to_owned();
    let (output, reply) = run.line(
        12,
        "prove-12",
        "agent_prove",
        json!({"signature": sign(&key, &agent_id, &public_key, &nonce)}),
    );
    assert_eq!(
        reply["result"],
        json!({"enrollment": "approved", "practice": false})
    );
    assert_eq!(output.bound, vec![ConnectionId(12)]);
    let agent = run.owner("get_snapshot", json!({}))["agents"][0].clone();
    assert_ne!(agent["session"], Value::Null);
}

/// README section 7 of the contract (R8-85): a release core lists `google_calendar` in the
/// owner's `hello` when the Google provider is attached, as a debug core does, both on a ready
/// store and while another opener holds the store at the start, so that no core runs; the name
/// is not debug-only. The name compared is the contract crate's constant.
#[test]
fn a_release_core_lists_google_calendar_with_the_google_provider() {
    let google = json!([fabric_desktop_contracts::owner::CAPABILITY_GOOGLE_CALENDAR]);
    let start = |dir: &TempDir| {
        Broker::start(
            testing::opener(dir),
            Settings::cd_w04("release test".to_owned()),
            Attachments {
                provider: Some(ProviderKind::Google),
                ..testing::isabelle()
            },
            testing::no_texts(),
            T0,
        )
        .unwrap_or_else(|e| panic!("the broker does not start: {e}"))
    };
    let params =
        json!({"client": {"name": "test", "build": "1"}, "schema_version": SCHEMA_VERSION});
    let dir = TempDir::new();
    let (broker, output) = start(&dir);
    assert!(output.halt.is_none());
    assert!(broker.store_ready());
    let mut run = Release {
        dir,
        broker,
        now: T0,
    };
    let hello = run.owner("hello", params.clone());
    assert_eq!(hello["capabilities"], google, "ready");

    let Release { dir, broker, .. } = run;
    drop(broker);
    let held = (testing::opener(&dir))(i64::try_from(T0).unwrap()).unwrap();
    let (broker, _) = start(&dir);
    assert!(!broker.store_ready());
    let mut run = Release {
        dir,
        broker,
        now: T0,
    };
    let hello = run.owner("hello", params);
    assert_eq!(hello["capabilities"], google, "store held");
    held.close().unwrap();
}
