//! The harness the core acceptance tests share (design section 9.3).
//!
//! Every test runs the broker in process with the public test key, in its own temporary
//! directory, and moves its clock by hand. It drives the broker through `Broker::handle`, plays
//! the prover and the provider from `Output.jobs`, and reads the store through the public API of
//! `fabric-storage` once the broker is stopped. The answer to a call that inserts a request is
//! held until the request settles or the hold passes, so a test learns the request's id from the
//! call's own output (`Harness::propose_call`): the reply when it left in that step, otherwise
//! the request of the classification proof job or the request a system proof job serves. A
//! later reply is found in whichever output carries it (`reply_to`). A call that names an event
//! is observed before its classification: the test plays the system proof and the provider's
//! observe answer by hand (`Harness::observe`), as it plays the prover. A change whose outcome
//! is unknown is read back the same way: the test plays the reconcile's system proof
//! (`system_done`) and finds its order in the output (`reconcile_orders`). A second SQLite
//! connection, keyed with the test key, injects faults (design 7.2) and reads the ledger and
//! audit tables of section 3.5. No test touches the Keychain or the network.

#![allow(
    dead_code,
    reason = "each test binary uses a part of the shared harness"
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fabric_broker_core::ports::{
    AgentInput, AttemptDone, AttemptReport, ConnectionId, DispatchOrder, HandshakeFailure,
    Notification, ObserveAnswer, ObserveDone, ObserveOrder, ObservedEvent, OrderProof, ProofAction,
    ProofDone, ProofJob, ProverCause, ProverIdentity, ProverKind, ProverStatus, ReadAnswer,
    ReadBack, ReadDone, ReadOrder, ReadSpan, ReconcileDone, ReconcileOrder, ReturnedEvent,
    SystemProofDone, SystemProofJob,
};
use fabric_broker_core::{
    Attachments, Broker, Input, Job, Opener, Output, ProviderKind, Seed, SeedAgent, Settings,
    format_timestamp,
};
use fabric_desktop_contracts::agent::ToolResult;
use fabric_desktop_contracts::agent::{Action, AgentCall, AgentRequest, EventView, ResponseTarget};
use fabric_desktop_contracts::common::{EventRef, FailureCode, ToolName};
use fabric_desktop_contracts::owner::{
    Account, AgentClient, Authorization, Destination, ProofOutcome, ProofPurpose, ProofReport,
    ProverProblem, Ruling,
};
use fabric_desktop_contracts::scalar::{
    ConfigurationText, Date, Digest, Explanation, Id, Label, ProviderRef,
};
use fabric_desktop_contracts::{Entry, Frame, decode, decode_record};
use fabric_storage::{
    Actor, DATABASE_FILE, Mutation, OpMeta, OpenOptions, ReadTx, Store, StoreFault, TEST_KEY,
    TestKey, TxError, UndecidedCause,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The start time of every test (design section 9): 2026-11-20T16:00:00.000Z.
pub const T0: u64 = 1_795_190_400_000;
/// The agent most tests use.
pub const AGENT: &str = "agent-a";
/// A second agent.
pub const OTHER: &str = "agent-b";
/// The account most tests use.
pub const ACCOUNT: &str = "acct-1";
/// Its selected calendar.
pub const CALENDAR: &str = "cal-primary";
/// Its Agent Drafts calendar, seeded by `setup`. Under Careful a create there proposes
/// `until_revoked` (D40).
pub const DRAFTS: &str = "cal-drafts";
/// The agent tool of every proposal the tests make.
pub const CREATE: &str = "fabric_calendar_propose_create";

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
static NEXT_PROOF: AtomicU64 = AtomicU64::new(0);

/// A directory under the system temporary directory, removed on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    #[must_use]
    pub fn new(label: &str) -> TempDir {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "fabric-broker-core-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create the temporary directory");
        TempDir { path }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// An id the tests know is valid.
#[must_use]
pub fn id(value: &str) -> Id {
    Id::new(value).unwrap_or_else(|e| panic!("{value} is not an id: {e}"))
}

/// A label the tests know is valid.
#[must_use]
pub fn label(value: &str) -> Label {
    Label::new(value).unwrap_or_else(|e| panic!("{value} is not a label: {e}"))
}

/// A contract record read from JSON as the contract reads it.
#[must_use]
pub fn record<T: DeserializeOwned>(value: &Value) -> T {
    let bytes = serde_json::to_vec(value).expect("a JSON value serializes");
    decode_record(&bytes).unwrap_or_else(|e| panic!("not a contract record ({e}): {value}"))
}

/// The contract text of a timestamp.
#[must_use]
pub fn timestamp(unix_ms: u64) -> Value {
    serde_json::to_value(format_timestamp(unix_ms)).expect("a timestamp serializes")
}

/// An Isabelle prover and the practice provider are attached. The practice provider can carry
/// out a dispatch or a read on `ACCOUNT`, which has no provider account (V17, R5-151), so a
/// read of the test account is authorized for no reason but its proof.
#[must_use]
pub fn isabelle() -> Attachments {
    Attachments {
        prover: Some(ProverIdentity {
            kind: ProverKind::Isabelle,
            health: ProverStatus::Ready,
        }),
        provider: Some(ProviderKind::Practice),
    }
}

/// An Isabelle prover that is still starting, as the release shell attaches it, and the practice
/// provider.
#[must_use]
pub fn isabelle_starting() -> Attachments {
    Attachments {
        prover: Some(ProverIdentity {
            kind: ProverKind::Isabelle,
            health: ProverStatus::Starting,
        }),
        provider: Some(ProviderKind::Practice),
    }
}

/// An Isabelle prover that is unavailable with no known problem, and the practice provider.
#[must_use]
pub fn isabelle_unavailable() -> Attachments {
    Attachments {
        prover: Some(ProverIdentity {
            kind: ProverKind::Isabelle,
            health: ProverStatus::Unavailable(None),
        }),
        provider: Some(ProviderKind::Practice),
    }
}

/// An Isabelle prover is attached; no provider is.
#[must_use]
pub fn isabelle_without_provider() -> Attachments {
    Attachments {
        provider: None,
        ..isabelle()
    }
}

/// The synthetic classifier of the debug builds is attached, and the practice provider.
#[must_use]
pub fn synthetic() -> Attachments {
    Attachments {
        prover: Some(ProverIdentity {
            kind: ProverKind::Synthetic,
            health: ProverStatus::Unavailable(Some(ProverProblem::NotConfigured)),
        }),
        provider: Some(ProviderKind::Practice),
    }
}

/// Nothing is attached.
#[must_use]
pub fn no_prover() -> Attachments {
    Attachments {
        prover: None,
        provider: None,
    }
}

/// An opener on `data_dir` with the public test key.
#[must_use]
pub fn opener(data_dir: PathBuf) -> Opener {
    Box::new(move |now_ms| {
        Store::open(OpenOptions {
            data_dir: data_dir.clone(),
            key: Box::new(TestKey),
            now_ms,
        })
    })
}

/// The path of a frozen store in the storage crate's `tests/fixtures` (design A.8.1).
#[must_use]
pub fn frozen_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fabric-storage/tests/fixtures")
        .join(name)
}

/// Keys `connection` with the test key (macOS only; the statement form of design 3.1).
#[cfg(target_os = "macos")]
fn key_with_test_key(connection: &rusqlite::Connection) {
    let hex: String = TEST_KEY.iter().map(|b| format!("{b:02x}")).collect();
    connection
        .execute_batch(&format!("PRAGMA key = \"x'{hex}'\";"))
        .expect("key the connection");
}

/// Elsewhere the test store is plain SQLite and takes no key.
#[cfg(not(target_os = "macos"))]
fn key_with_test_key(_connection: &rusqlite::Connection) {}

/// Creates `data_dir` (mode 0700 on Unix) and in it the store's database file (mode 0600 on
/// Unix), as the store does.
fn private_database(data_dir: &Path) -> PathBuf {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(data_dir).expect("create the data directory");
    let database = data_dir.join(DATABASE_FILE);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&database).expect("create the database file");
    database
}

/// Loads the frozen store `name` into `data_dir` as the store's database: a `.sql` dump goes
/// into a new database keyed with the test key (SQLCipher on macOS, plain SQLite elsewhere) in
/// one transaction; a `.macos.db` file is copied as it is. The loader of the storage crate's
/// `tests/common`, copied (rulings F-5).
pub fn load_frozen(data_dir: &Path, name: &str) {
    let file = frozen_fixture(name);
    let database = private_database(data_dir);
    if name.ends_with(".sql") {
        let dump = std::fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        fabric_storage::start_up_sqlite().expect("SQLite starts up");
        let connection = rusqlite::Connection::open(&database).expect("open the new database");
        key_with_test_key(&connection);
        connection
            .execute_batch(&format!("BEGIN;\n{dump}\nCOMMIT;"))
            .expect("load the dump");
        connection.close().expect("close the loaded database");
    } else {
        let bytes = std::fs::read(&file).unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        std::fs::write(&database, bytes).expect("copy the frozen database");
    }
}

/// A connected account whose calendars are all selected.
#[must_use]
pub fn account(account_id: &str, calendars: &[&str]) -> Account {
    let calendars: Vec<Value> = calendars
        .iter()
        .map(|calendar_id| {
            json!({
                "calendar_id": calendar_id,
                "name": "Calendar",
                "access": "owner",
                "selected": true,
                "agent_drafts": false
            })
        })
        .collect();
    record(&json!({
        "account_id": account_id,
        "revision": 1,
        "state": "connected",
        "email": "owner@example.com",
        "calendars": calendars
    }))
}

/// A connected account whose calendars are all selected: `calendars` as plain calendars and
/// `drafts` as its Agent Drafts calendar.
#[must_use]
pub fn account_with_drafts(account_id: &str, calendars: &[&str], drafts: &str) -> Account {
    let mut value = serde_json::to_value(account(account_id, calendars)).expect("an account");
    value["calendars"]
        .as_array_mut()
        .expect("calendars")
        .push(json!({
            "calendar_id": drafts,
            "name": "Agent Drafts",
            "access": "owner",
            "selected": true,
            "agent_drafts": true
        }));
    record(&value)
}

/// The arguments of a `propose_create` on `account` and `calendar`.
#[must_use]
pub fn create_params(account: &str, calendar: &str, title: &str) -> Value {
    json!({
        "account_id": account,
        "calendar_id": calendar,
        "event": {
            "title": title,
            "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
            "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"},
            "description": null,
            "location": null
        },
        "task": "Plan the week."
    })
}

/// The action of a `propose_create`, read as the contract reads it.
#[must_use]
pub fn create_action(params: Value) -> Action {
    Action::from_parts::<serde_json::Error>(ToolName::ProposeCreate, params)
        .expect("the arguments are an action")
        .expect("a create is an action")
}

/// One owner request line.
#[must_use]
pub fn owner_line(id: &str, method: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "protocol": "fabric-desktop/1",
        "id": id,
        "method": method,
        "params": params
    }))
    .expect("a JSON value serializes")
}

/// The owner response with `id` in `output`.
#[must_use]
pub fn response_frame<'a>(output: &'a Output, id: &str) -> &'a Frame {
    output
        .owner
        .iter()
        .find(|f| matches!(f, Frame::OwnerResponse(_)) && f.to_value()["id"] == json!(id))
        .unwrap_or_else(|| panic!("no owner response to {id}"))
}

/// The owner response with `id` in `output`, as JSON.
#[must_use]
pub fn response(output: &Output, id: &str) -> Value {
    response_frame(output, id).to_value()
}

/// The result of a response; panics on an error.
#[must_use]
pub fn result(response: &Value) -> Value {
    match response.get("result") {
        Some(result) => result.clone(),
        None => panic!("expected a result: {response}"),
    }
}

/// The error of a response; panics on a result.
#[must_use]
pub fn error(response: &Value) -> Value {
    match response.get("error") {
        Some(error) => error.clone(),
        None => panic!("expected an error: {response}"),
    }
}

/// The owner notices in `output`, in order, as JSON.
#[must_use]
pub fn notices(output: &Output) -> Vec<Value> {
    output
        .owner
        .iter()
        .filter(|f| matches!(f, Frame::OwnerNotice(_)))
        .map(Frame::to_value)
        .collect()
}

/// The notices in `output` whose change is of `kind`.
#[must_use]
pub fn notices_of(output: &Output, kind: &str) -> Vec<Value> {
    notices(output)
        .into_iter()
        .filter(|n| n["change"]["kind"] == json!(kind))
        .collect()
}

/// The replies on `connection` in `output`, as JSON.
#[must_use]
pub fn agent_replies(output: &Output, connection: u64) -> Vec<Value> {
    output
        .agent
        .iter()
        .filter(|r| r.connection == ConnectionId(connection))
        .map(|r| r.frame.to_value())
        .collect()
}

/// The reply to `call_id` on `connection` in `output`, if it left in that step.
#[must_use]
pub fn reply_to(output: &Output, connection: u64, call_id: &str) -> Option<Value> {
    agent_replies(output, connection)
        .into_iter()
        .find(|r| r["id"] == json!(call_id))
}

/// The request id an agent reply names; panics on an error.
#[must_use]
pub fn request_id_of(reply: &Value) -> String {
    reply["result"]["request"]["request_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the reply names no request: {reply}"))
        .to_owned()
}

/// One agent request frame from its parts.
#[must_use]
pub fn agent_request(call_id: &str, method: &str, params: Value) -> AgentRequest {
    let line = serde_json::to_vec(&json!({
        "protocol": "fabric-desktop/1",
        "id": call_id,
        "method": method,
        "params": params
    }))
    .expect("a JSON value serializes");
    match decode(Entry::AgentRequest, &line) {
        Ok(Frame::AgentRequest(request)) => request,
        other => panic!("not an agent request: {other:?}"),
    }
}

/// One agent frame as the line a connection sends, without its line feed.
#[must_use]
pub fn agent_line(frame_id: &str, method: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "protocol": "fabric-desktop/1",
        "id": frame_id,
        "method": method,
        "params": params
    }))
    .expect("a JSON value serializes")
}

/// The params of an `agent_hello` at schema version `schema_version`.
#[must_use]
pub fn hello_params(schema_version: u64, enrollment_id: &str, public_key: &str) -> Value {
    json!({"schema_version": schema_version, "enrollment_id": enrollment_id,
           "public_key": public_key})
}

/// An agent's Ed25519 key of a fixed seed, as a test signs the handshake with it.
pub struct AgentKey(ed25519_dalek::SigningKey);

impl AgentKey {
    /// The key of the 32-byte seed written in 64 hexadecimal digits.
    #[must_use]
    pub fn of_seed(seed: &str) -> AgentKey {
        let bytes: Vec<u8> = (0..32)
            .map(|n| u8::from_str_radix(&seed[2 * n..2 * n + 2], 16).expect("a hex seed"))
            .collect();
        AgentKey(ed25519_dalek::SigningKey::from_bytes(
            &bytes.try_into().expect("32 bytes"),
        ))
    }

    /// The key of the contract's first handshake fixture: RFC 8032, test 1.
    #[must_use]
    pub fn rfc_8032() -> AgentKey {
        AgentKey::of_seed("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    }

    /// The key of the contract's second handshake fixture.
    #[must_use]
    pub fn fixture_2() -> AgentKey {
        AgentKey::of_seed("ba4c2cafa66cd16ed5b68653cad1ba510f4cfd7a04ab89f653486aa3691c3992")
    }

    /// The key of the contract's third handshake fixture.
    #[must_use]
    pub fn fixture_3() -> AgentKey {
        AgentKey::of_seed("26046e16adc3cd88b04ac47bbba48d5e581c28fbb61b698d8a4e5f2e4c2c8ad0")
    }

    /// The key of the seed whose 32 bytes are all `n`: one more fixed key per number.
    #[must_use]
    pub fn numbered(n: u8) -> AgentKey {
        AgentKey(ed25519_dalek::SigningKey::from_bytes(&[n; 32]))
    }

    /// The public key as the contract writes it.
    #[must_use]
    pub fn public_key(&self) -> String {
        format!(
            "ed25519:{}",
            fabric_desktop_contracts::digest::hex(&self.0.verifying_key().to_bytes())
        )
    }

    /// The pairing code of the key.
    #[must_use]
    pub fn pairing_code(&self) -> String {
        let key = fabric_desktop_contracts::scalar::PublicKey::new(self.public_key())
            .expect("a public key");
        fabric_desktop_contracts::pairing_code(&key)
            .as_str()
            .to_owned()
    }

    /// The signature, in 128 hexadecimal digits, of the handshake text at the contract's schema
    /// version for `enrollment_id`, this key and `nonce`, as the bridge signs it.
    #[must_use]
    pub fn sign(&self, enrollment_id: &str, nonce: &str) -> String {
        use ed25519_dalek::Signer;

        let text = fabric_desktop_contracts::handshake::handshake_text(
            fabric_desktop_contracts::SCHEMA_VERSION,
            &id(enrollment_id),
            &fabric_desktop_contracts::scalar::PublicKey::new(self.public_key())
                .expect("a public key"),
            &fabric_desktop_contracts::scalar::Nonce::new(nonce).expect("a nonce"),
        );
        fabric_desktop_contracts::digest::hex(&self.0.sign(text.as_bytes()).to_bytes())
    }
}

/// The nonce of the answer to a hello on `connection` in `output`.
#[must_use]
pub fn nonce_in(output: &Output, connection: u64) -> String {
    let replies = agent_replies(output, connection);
    assert_eq!(replies.len(), 1, "{replies:?}");
    replies[0]["result"]["broker_nonce"]
        .as_str()
        .unwrap_or_else(|| panic!("no nonce: {}", replies[0]))
        .to_owned()
}

/// The request the call `call_id` made, from the call's own output: the reply when it left in
/// that step; otherwise the request of the classification proof job of `action` (for a result
/// request, the job that proves a disclosure), or the request the one system proof job serves.
/// Panics when the output names no such request or more than one.
#[must_use]
pub fn request_made(
    output: &Output,
    connection: u64,
    call_id: &str,
    action: Option<&Action>,
) -> String {
    if let Some(reply) = reply_to(output, connection, call_id) {
        return request_id_of(&reply);
    }
    let mut found: Vec<String> = proof_jobs(output)
        .into_iter()
        .filter(|j| j.purpose == ProofPurpose::Classification)
        .filter(|j| {
            action.is_none_or(|a| match a {
                Action::RequestResult(_) => matches!(j.action, ProofAction::Disclose(_)),
                _ => j.action == ProofAction::Agent(a.clone()),
            })
        })
        .map(|j| j.request_id.as_str().to_owned())
        .collect();
    if found.is_empty() {
        found = system_jobs(output)
            .into_iter()
            .filter_map(|j| j.serves.map(|s| s.as_str().to_owned()))
            .collect();
    }
    found.dedup();
    assert_eq!(
        found.len(),
        1,
        "the output of {call_id} names no single request: {found:?}"
    );
    found.remove(0)
}

/// The proof jobs in `output`.
#[must_use]
pub fn proof_jobs(output: &Output) -> Vec<ProofJob> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Prove(p) => Some(p.clone()),
            Job::Dispatch(_)
            | Job::ProveSystem(_)
            | Job::Observe(_)
            | Job::Read(_)
            | Job::Reconcile(_)
            | Job::List(_)
            | Job::Connect(_)
            | Job::Supersede(_)
            | Job::Forget(_)
            | Job::Unlink(_) => None,
        })
        .collect()
}

/// The system proof jobs in `output`.
#[must_use]
pub fn system_jobs(output: &Output) -> Vec<SystemProofJob> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::ProveSystem(s) => Some(s.clone()),
            Job::Prove(_)
            | Job::Dispatch(_)
            | Job::Observe(_)
            | Job::Read(_)
            | Job::Reconcile(_)
            | Job::List(_)
            | Job::Connect(_)
            | Job::Supersede(_)
            | Job::Forget(_)
            | Job::Unlink(_) => None,
        })
        .collect()
}

/// The observe orders in `output`.
#[must_use]
pub fn observe_orders(output: &Output) -> Vec<ObserveOrder> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Observe(o) => Some(o.clone()),
            Job::Prove(_)
            | Job::ProveSystem(_)
            | Job::Dispatch(_)
            | Job::Read(_)
            | Job::Reconcile(_)
            | Job::List(_)
            | Job::Connect(_)
            | Job::Supersede(_)
            | Job::Forget(_)
            | Job::Unlink(_) => None,
        })
        .collect()
}

/// The availability tool.
pub const AVAILABILITY: &str = "fabric_calendar_availability";

/// The event read tool.
pub const READ: &str = "fabric_calendar_read";

/// The start of the window of every read of the harness: 2026-11-27T00:00:00.000Z.
pub const WINDOW_START: &str = "2026-11-27T00:00:00.000Z";

/// The end of that window: 2026-11-28T00:00:00.000Z.
pub const WINDOW_END: &str = "2026-11-28T00:00:00.000Z";

/// `WINDOW_START` in milliseconds.
pub const WINDOW_START_MS: i64 = 1_795_737_600_000;

/// `WINDOW_END` in milliseconds.
pub const WINDOW_END_MS: i64 = 1_795_824_000_000;

/// One hour in milliseconds.
pub const HOUR_MS: i64 = 3_600_000;

/// The arguments of a `fabric_calendar_read` of `calendars` on `ACCOUNT` over the harness's
/// window, showing `fields`.
#[must_use]
pub fn read_params(calendars: &[&str], fields: &[&str]) -> Value {
    read_params_in(calendars, fields, WINDOW_START, WINDOW_END)
}

/// `read_params` over the window from `start` to `end`.
#[must_use]
pub fn read_params_in(calendars: &[&str], fields: &[&str], start: &str, end: &str) -> Value {
    json!({
        "account_id": ACCOUNT,
        "calendar_ids": calendars,
        "window": {"start": start, "end": end},
        "fields": fields,
        "task": "See what is on Friday."
    })
}

/// The arguments of a `fabric_calendar_availability` of `calendars` on `ACCOUNT` over the
/// harness's window.
#[must_use]
pub fn availability_params(calendars: &[&str]) -> Value {
    json!({
        "account_id": ACCOUNT,
        "calendar_ids": calendars,
        "window": {"start": WINDOW_START, "end": WINDOW_END},
        "task": "Find a free hour."
    })
}

/// The read orders in `output`.
#[must_use]
pub fn read_orders(output: &Output) -> Vec<ReadOrder> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Read(o) => Some(o.clone()),
            Job::Prove(_)
            | Job::ProveSystem(_)
            | Job::Dispatch(_)
            | Job::Observe(_)
            | Job::Reconcile(_)
            | Job::List(_)
            | Job::Connect(_)
            | Job::Supersede(_)
            | Job::Forget(_)
            | Job::Unlink(_) => None,
        })
        .collect()
}

/// The text of the instant `ms` as the contract writes a timestamp.
#[must_use]
pub fn instant(ms: i64) -> String {
    format_timestamp(u64::try_from(ms).expect("an instant after 1970"))
        .as_str()
        .to_owned()
}

/// An availability answer: one busy interval on each `(calendar, start_ms, end_ms)`, no span.
#[must_use]
pub fn busy_answer(intervals: &[(&str, i64, i64)]) -> ReadAnswer {
    let busy: Vec<Value> = intervals
        .iter()
        .map(|(calendar, start, end)| {
            json!({"calendar_id": calendar, "start": instant(*start), "end": instant(*end)})
        })
        .collect();
    let result: ToolResult = record(&json!({
        "kind": "availability",
        "observed_at": WINDOW_START,
        "busy": busy
    }));
    ReadAnswer::Done {
        result,
        spans: Vec::new(),
    }
}

/// An event as a read shows it, on `calendar` with `event_id`: every content member null, then
/// each `(member, value)` of `members` set.
#[must_use]
pub fn event_view(calendar: &str, event_id: &str, members: &[(&str, Value)]) -> Value {
    let mut view = json!({
        "event_id": event_id, "revision": "1", "calendar_id": calendar,
        "fabric_created": false, "occurrence": null, "time": null, "title": null,
        "location": null, "description": null, "attendees": null, "organizer": null,
        "own_response": null
    });
    for (member, value) in members {
        view[*member] = value.clone();
    }
    view
}

/// The `time` member of a timed event from `start` to `end`, offset date-times in UTC.
#[must_use]
pub fn timed_time(start: &str, end: &str) -> Value {
    json!({"kind": "timed", "start": {"date_time": start, "zone": "Etc/UTC"},
           "end": {"date_time": end, "zone": "Etc/UTC"}})
}

/// The `time` member of an all-day event from `start` to `end`, the end date exclusive.
#[must_use]
pub fn all_day_time(start: &str, end: &str) -> Value {
    json!({"kind": "all_day", "start_date": start, "end_date": end})
}

/// The span of a timed event.
#[must_use]
pub fn timed_span(start_ms: i64, end_ms: i64) -> ReadSpan {
    ReadSpan::Timed { start_ms, end_ms }
}

/// The span of an all-day event, the end date exclusive.
#[must_use]
pub fn all_day_span(start: &str, end: &str) -> ReadSpan {
    ReadSpan::AllDay {
        start_date: Date::new(start).expect("a date"),
        end_date: Date::new(end).expect("a date"),
    }
}

/// An events answer of `views` with `spans`, one for each event in order.
#[must_use]
pub fn events_answer(views: Vec<Value>, spans: Vec<ReadSpan>) -> ReadAnswer {
    let result: ToolResult = record(&json!({
        "kind": "events",
        "observed_at": WINDOW_START,
        "events": views
    }));
    ReadAnswer::Done { result, spans }
}

/// The reconcile orders in `output`.
#[must_use]
pub fn reconcile_orders(output: &Output) -> Vec<ReconcileOrder> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Reconcile(o) => Some(o.clone()),
            Job::Prove(_)
            | Job::ProveSystem(_)
            | Job::Dispatch(_)
            | Job::Observe(_)
            | Job::Read(_)
            | Job::List(_)
            | Job::Connect(_)
            | Job::Supersede(_)
            | Job::Forget(_)
            | Job::Unlink(_) => None,
        })
        .collect()
}

/// A result for the system job `job` with `outcome` and a report bound to the job's digest, as
/// the Isabelle prover gives one.
#[must_use]
pub fn system_done(job: &SystemProofJob, outcome: Outcome) -> SystemProofDone {
    let n = NEXT_PROOF.fetch_add(1, Ordering::Relaxed);
    let (outcome, failing_rule) = match outcome {
        Outcome::Permit => (ProofOutcome::Permit, None),
        Outcome::NeedApproval => (ProofOutcome::NeedApproval, Some(RULE.to_owned())),
        Outcome::Block => (ProofOutcome::Block, Some(RULE.to_owned())),
        Outcome::Undecided => (ProofOutcome::Undecided, None),
    };
    SystemProofDone {
        job_id: job.job_id,
        proof_id: Some(id(&format!("sysproof-{}-{n}", job.job_id))),
        outcome,
        action_digest: Some(job.action_digest.clone()),
        failing_rule,
        undecided_reason: None,
        check_theory_text: None,
        cause: None,
    }
}

/// A result for the system job `job` with no report.
#[must_use]
pub fn system_no_report(job: &SystemProofJob) -> SystemProofDone {
    SystemProofDone {
        job_id: job.job_id,
        proof_id: None,
        outcome: ProofOutcome::Undecided,
        action_digest: None,
        failing_rule: None,
        undecided_reason: Some("the test prover did not check".to_owned()),
        check_theory_text: None,
        cause: None,
    }
}

/// The facts of the event `order` names, found at `revision`. Its calendar and its Fabric mark
/// are the provider's own guess; the core puts its own values in their place.
#[must_use]
pub fn observed_event(order: &ObserveOrder, revision: &str) -> ObservedEvent {
    ObservedEvent {
        calendar: order.target.calendar.clone(),
        event_id: order.event_id.as_str().to_owned(),
        revision: revision.to_owned(),
        fabric_created: false,
        recurring: false,
        default_type: true,
        timed: true,
        invitation: false,
        attendees: Vec::new(),
        occurrence_start_ms: None,
    }
}

/// The event `order` names as the agent would see it, at `revision`.
#[must_use]
pub fn before_view(order: &ObserveOrder, revision: &str) -> EventView {
    record(&json!({
        "event_id": order.event_id.as_str(),
        "revision": revision,
        "calendar_id": order.target.calendar.calendar_id,
        "fabric_created": false,
        "occurrence": null,
        "time": null,
        "title": null,
        "location": null,
        "description": null,
        "attendees": null,
        "organizer": null,
        "own_response": null
    }))
}

/// The answer of a provider that found the event `order` names at `revision`.
#[must_use]
pub fn found(order: &ObserveOrder, revision: &str) -> ObserveAnswer {
    ObserveAnswer::Found {
        event: observed_event(order, revision),
        before: before_view(order, revision),
        evidence: serde_json::to_vec(&json!({"id": order.event_id.as_str(), "etag": revision}))
            .expect("a JSON value serializes"),
    }
}

/// The agent's authorization a dispatch order carries.
#[must_use]
pub fn authorization_of(order: &DispatchOrder) -> &Authorization {
    match &order.proof {
        OrderProof::Agent(authorization) => authorization,
        OrderProof::System { .. } => panic!("a dispatch order carries an agent's authorization"),
    }
}

/// The dispatch orders in `output`.
#[must_use]
pub fn dispatches(output: &Output) -> Vec<DispatchOrder> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Dispatch(d) => Some(d.clone()),
            Job::Prove(_)
            | Job::ProveSystem(_)
            | Job::Observe(_)
            | Job::Read(_)
            | Job::Reconcile(_)
            | Job::List(_)
            | Job::Connect(_)
            | Job::Supersede(_)
            | Job::Forget(_)
            | Job::Unlink(_) => None,
        })
        .collect()
}

/// The proof jobs of `request_id` in `output`.
#[must_use]
pub fn jobs_of(output: &Output, request_id: &str) -> Vec<ProofJob> {
    proof_jobs(output)
        .into_iter()
        .filter(|j| j.request_id.as_str() == request_id)
        .collect()
}

/// The one proof job of `request_id` for `purpose` in `output`.
#[must_use]
pub fn job_for(output: &Output, request_id: &str, purpose: ProofPurpose) -> ProofJob {
    let jobs: Vec<ProofJob> = jobs_of(output, request_id)
        .into_iter()
        .filter(|j| j.purpose == purpose)
        .collect();
    assert_eq!(
        jobs.len(),
        1,
        "expected one {purpose:?} job for {request_id}, found {}",
        jobs.len()
    );
    jobs.into_iter().next().expect("one job")
}

/// The ids of the grants a job's facts offer, with their `ended` mark.
#[must_use]
pub fn offered_grants(job: &ProofJob) -> Vec<(String, bool)> {
    job.facts
        .grants
        .iter()
        .map(|f| (f.grant.grant_id.as_str().to_owned(), f.ended))
        .collect()
}

/// The relied list of a job's facts.
#[must_use]
pub fn relied(job: &ProofJob) -> Vec<String> {
    job.facts
        .relied
        .iter()
        .map(|g| g.as_str().to_owned())
        .collect()
}

/// Ids as strings.
#[must_use]
pub fn strings(ids: &[Id]) -> Vec<String> {
    ids.iter().map(|i| i.as_str().to_owned()).collect()
}

/// What the test prover answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Permit,
    NeedApproval,
    Block,
    Undecided,
}

/// The rule a test Block or NeedApproval names.
pub const RULE: &str = "test_rule";

/// A prover result for `job`: a report, a ruling for Block and NeedApproval, and `grants` as the
/// authorizing grants.
#[must_use]
pub fn proof_done(job: &ProofJob, outcome: Outcome, grants: &[&str]) -> ProofDone {
    let n = NEXT_PROOF.fetch_add(1, Ordering::Relaxed);
    let proof_id = format!("proof-{}-{n}", job.job_id);
    let (name, rule) = match outcome {
        Outcome::Permit => ("permit", None),
        Outcome::NeedApproval => ("need_approval", Some(RULE)),
        Outcome::Block => ("block", Some(RULE)),
        Outcome::Undecided => ("undecided", None),
    };
    let report: ProofReport = record(&json!({
        "proof_id": proof_id,
        "request_id": job.request_id,
        "purpose": job.purpose,
        "outcome": name,
        "failing_rule": rule,
        "rule_verdicts": [],
        "isabelle_version": "Isabelle2025",
        "theory_hash": format!("sha256:{}", "a".repeat(64)),
        "context_digest": format!("sha256:{}", "b".repeat(64)),
        "action_digest": job.action_digest,
        "started_at": timestamp(job.started_at_ms),
        "elapsed_ms": 10
    }));
    let ruling = rule.map(|rule| {
        record::<Ruling>(&json!({
            "rule": rule,
            "explanation": "The test prover says so.",
            "proof_id": proof_id
        }))
    });
    ProofDone {
        job_id: job.job_id,
        request_id: job.request_id.clone(),
        purpose: job.purpose,
        report: Some(report),
        ruling,
        authorizing_grants: grants.iter().map(|g| id(g)).collect(),
        undecided_reason: None,
        check_theory_text: None,
        cause: None,
    }
}

/// A prover result for `job` with no report: no check ran, for `cause` (`None`: a prover that
/// broke the port's rule and stated none).
#[must_use]
pub fn no_report_done(job: &ProofJob, cause: Option<ProverCause>) -> ProofDone {
    ProofDone {
        job_id: job.job_id,
        request_id: job.request_id.clone(),
        purpose: job.purpose,
        report: None,
        ruling: None,
        authorizing_grants: Vec::new(),
        undecided_reason: Some("the test prover did not check".to_owned()),
        check_theory_text: None,
        cause,
    }
}

/// A prover result for `job` whose report is undecided, stating `cause`.
#[must_use]
pub fn undecided_done(job: &ProofJob, cause: Option<ProverCause>) -> ProofDone {
    ProofDone {
        undecided_reason: Some("the test prover did not decide".to_owned()),
        cause,
        ..proof_done(job, Outcome::Undecided, &[])
    }
}

/// The report id of a prover result.
#[must_use]
pub fn proof_id(done: &ProofDone) -> String {
    done.report
        .as_ref()
        .expect("the result carries a report")
        .proof_id
        .as_str()
        .to_owned()
}

/// A provider refusal.
#[must_use]
pub fn rejected() -> AttemptReport {
    AttemptReport::Rejected {
        code: FailureCode::ProviderRejected,
        explanation: Explanation::new("Google refused the change.").expect("an explanation"),
    }
}

/// The event `order` changes: a create's reserved id, or the event its action names (for a
/// response to one occurrence, the occurrence's instance).
#[must_use]
pub fn order_event_id(order: &DispatchOrder) -> String {
    if let Some(reserved) = &order.provider_event_id {
        return reserved.clone();
    }
    let event_id = match &order.action {
        Action::ProposeUpdate(a) => &a.event.event_id,
        Action::ProposeInvitation(a) => &a.event.event_id,
        Action::ProposeDelete(a) => &a.event.event_id,
        Action::ProposeResponse(a) => match &a.target {
            ResponseTarget::Event(e) => &e.event_id,
            ResponseTarget::Occurrence(o) => &o.instance_id,
        },
        _ => panic!("the order's action names no event"),
    };
    event_id.as_str().to_owned()
}

/// An `Applied` answer naming `event_id` at `revision`.
#[must_use]
pub fn applied_report(
    event: Option<(&str, &str)>,
    confirmed: bool,
    returned: Option<ReturnedEvent>,
) -> AttemptReport {
    AttemptReport::Applied {
        event: event.map(|(event_id, revision)| EventRef {
            event_id: ProviderRef::new(event_id).expect("an event id"),
            revision: ProviderRef::new(revision).expect("a revision"),
        }),
        confirmed,
        notification: Notification::NotRequested,
        returned,
    }
}

/// A confirmed `Applied` of `order`: for a delete with no event, otherwise the order's event at
/// revision 1 for a create and 2 for any other change.
#[must_use]
pub fn applied_as_approved(order: &DispatchOrder) -> AttemptReport {
    match order.action.tool() {
        ToolName::ProposeDelete => applied_report(None, true, None),
        ToolName::ProposeCreate => applied_report(Some((&order_event_id(order), "1")), true, None),
        _ => applied_report(Some((&order_event_id(order), "2")), true, None),
    }
}

/// One ledger row, read with a second connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerRow {
    pub seq: i64,
    pub operation_type: String,
    pub committed_at_ms: i64,
    pub correlation_id: Option<String>,
}

/// One move to `undecided` in the ledger, read with a second connection.
struct UndecidedMove {
    seq: i64,
    correlation_id: Option<String>,
    request_id: String,
    /// The JSON type of `undecided_cause`; `None` when the member is absent.
    kind: Option<String>,
    cause: Option<String>,
}

/// One audit row, read with a second connection.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditRow {
    pub kind: String,
    pub actor_agent_id: Option<String>,
    pub request_id: Option<String>,
    pub detail: Value,
}

/// One entry of a harness's transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Said {
    /// A frame sent to an agent connection, as the line the shell writes.
    Agent { connection: u64, line: String },
    /// A frame sent on the owner channel, as the line the shell writes.
    Owner(String),
    /// A line for stderr.
    Stderr(String),
}

/// A place the scan of B.16.1 looks in.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// The agent frame at this index of the transcript.
    AgentFrame(usize),
    /// The owner frame at this index of the transcript.
    OwnerFrame(usize),
    /// The stderr line at this index of the transcript.
    Stderr(usize),
    /// The answer to `get_request_details` for the request, with the redaction named.
    Details(String, String),
    /// The payload of the ledger row with this sequence.
    Ledger(i64),
    /// The audit row with this id.
    Audit(i64),
    /// A projection table of the store, dumped as text.
    Table(String),
    /// The table `held_result_payloads`.
    HeldPayloads,
    /// A file of a backup.
    Backup(PathBuf),
}

/// The tables the scan reports under a place of their own.
const SCANNED_APART: [&str; 3] = ["ledger", "audit", "held_result_payloads"];

/// The text of one stored value: text and blobs as UTF-8 (lossy), numbers in decimal.
fn value_text(value: rusqlite::types::ValueRef<'_>) -> String {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => String::new(),
        ValueRef::Integer(n) => n.to_string(),
        ValueRef::Real(x) => x.to_string(),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }
}

/// Every row of `table` in `connection`, each as its first column's text and the text of all
/// its columns.
fn dump_rows(connection: &rusqlite::Connection, table: &str) -> Vec<(String, String)> {
    let mut statement = connection
        .prepare(&format!("SELECT * FROM \"{table}\""))
        .unwrap_or_else(|e| panic!("read {table}: {e}"));
    let columns = statement.column_count();
    let mut rows = statement
        .query([])
        .unwrap_or_else(|e| panic!("query {table}: {e}"));
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .unwrap_or_else(|e| panic!("a row of {table}: {e}"))
    {
        let cells: Vec<String> = (0..columns)
            .map(|i| value_text(row.get_ref(i).expect("a column")))
            .collect();
        out.push((cells[0].clone(), cells.join("\u{1f}")));
    }
    out
}

/// The names of the tables of `connection`, SQLite's own left out.
fn table_names(connection: &rusqlite::Connection) -> rusqlite::Result<Vec<String>> {
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
         ORDER BY name",
    )?;
    let names = statement
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    Ok(names)
}

/// True when `file` is a database file of a backup: its name ends in `.db`, or it starts with
/// SQLite's header (a plain database; on macOS a keyed one shows no header).
fn looks_like_database(file: &Path, bytes: &[u8]) -> bool {
    file.extension().is_some_and(|e| e == "db") || bytes.starts_with(b"SQLite format 3\0")
}

/// Every file under `dir`, recursively, in name order.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("a directory entry").path())
        .collect();
    entries.sort();
    let mut files = Vec::new();
    for entry in entries {
        if entry.is_dir() {
            files.extend(files_under(&entry));
        } else {
            files.push(entry);
        }
    }
    files
}

/// True when `text` holds one of `needles`.
fn holds(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| text.contains(n))
}

/// The scan of B.16.1: every place that holds one of `needles`, in order. It looks at the
/// transcript (every agent frame, owner frame and stderr line), at the answers to
/// `get_request_details` for every stored request, redacted and full (while the broker runs;
/// those answers are added to the transcript after it was scanned), at every ledger row's
/// payload, every audit row, every other table of the store dumped as text,
/// `held_result_payloads`, and, when `backup` names a directory, every file under it: its bytes,
/// and the tables of each database file, opened with the test key. A database file of a backup
/// whose tables cannot be read fails the scan.
pub fn scan(h: &mut Harness, needles: &[&str], backup: Option<&Path>) -> Vec<Place> {
    let mut found = Vec::new();
    for (i, said) in h.transcript.iter().enumerate() {
        match said {
            Said::Agent { line, .. } if holds(line, needles) => found.push(Place::AgentFrame(i)),
            Said::Owner(line) if holds(line, needles) => found.push(Place::OwnerFrame(i)),
            Said::Stderr(line) if holds(line, needles) => found.push(Place::Stderr(i)),
            _ => {}
        }
    }
    let connection = h.raw();
    if h.running() {
        let requests: Vec<String> = dump_rows(&connection, "requests")
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        for request_id in requests {
            for redaction in ["redacted", "full"] {
                let answer = h.ok(
                    "get_request_details",
                    json!({"request_id": request_id, "redaction": redaction}),
                );
                if holds(&answer.to_string(), needles) {
                    found.push(Place::Details(request_id.clone(), redaction.to_owned()));
                }
            }
        }
    }
    let ledger: Vec<(i64, String)> = {
        let mut statement = connection
            .prepare("SELECT seq, payload FROM ledger ORDER BY seq")
            .expect("read the ledger");
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query the ledger")
            .collect::<Result<_, _>>()
            .expect("read the ledger payloads")
    };
    for (seq, payload) in ledger {
        if holds(&payload, needles) {
            found.push(Place::Ledger(seq));
        }
    }
    for (audit_id, row) in dump_rows(&connection, "audit") {
        if holds(&row, needles) {
            found.push(Place::Audit(audit_id.parse().expect("an audit id")));
        }
    }
    for table in table_names(&connection).expect("read the tables of the store") {
        if SCANNED_APART.contains(&table.as_str()) {
            continue;
        }
        if dump_rows(&connection, &table)
            .iter()
            .any(|(_, row)| holds(row, needles))
        {
            found.push(Place::Table(table));
        }
    }
    if dump_rows(&connection, "held_result_payloads")
        .iter()
        .any(|(_, row)| holds(row, needles))
    {
        found.push(Place::HeldPayloads);
    }
    if let Some(dir) = backup {
        for file in files_under(dir) {
            let bytes =
                std::fs::read(&file).unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
            let mut seen = holds(&String::from_utf8_lossy(&bytes), needles);
            if looks_like_database(&file, &bytes) {
                let copy = open_keyed(&file);
                let tables = table_names(&copy)
                    .unwrap_or_else(|e| panic!("read the tables of {}: {e}", file.display()));
                assert!(!tables.is_empty(), "no table in {}", file.display());
                seen = seen
                    || tables.iter().any(|t| {
                        dump_rows(&copy, t)
                            .iter()
                            .any(|(_, row)| holds(row, needles))
                    });
            }
            if seen {
                found.push(Place::Backup(file));
            }
        }
    }
    found
}

/// `file` opened read only as a database keyed with the test key on macOS.
pub fn open_keyed(file: &Path) -> rusqlite::Connection {
    fabric_storage::start_up_sqlite().expect("SQLite starts up");
    let connection =
        rusqlite::Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap_or_else(|e| panic!("open {}: {e}", file.display()));
    key_with_test_key(&connection);
    connection
}

/// `assert_marker_only_where_allowed` of B.16.1: scans as `scan` does and asserts that every
/// place holding one of `needles` is in `allowed`. Returns the places found, so a case can also
/// assert where the marker must be.
pub fn assert_marker_only_where_allowed(
    h: &mut Harness,
    needles: &[&str],
    allowed: &[Place],
    backup: Option<&Path>,
) -> Vec<Place> {
    let found = scan(h, needles, backup);
    let outside: Vec<&Place> = found.iter().filter(|p| !allowed.contains(p)).collect();
    assert!(
        outside.is_empty(),
        "the marker is where it may not be: {outside:?} (allowed: {allowed:?})"
    );
    found
}

/// The configuration text of an agent as the harness's broker gives it (C.10).
pub type Texts = fn(&Id, AgentClient) -> Option<ConfigurationText>;

/// Configuration texts that name no bridge, as a broker with no bridge beside it gives.
#[must_use]
pub fn no_texts(_: &Id, _: AgentClient) -> Option<ConfigurationText> {
    None
}

/// One broker in one data directory, with a clock the test moves.
pub struct Harness {
    tmp: TempDir,
    pub data_dir: PathBuf,
    pub attachments: Attachments,
    /// The settings every start of this harness uses.
    pub settings: Settings,
    /// The configuration texts every start of this harness passes; [`no_texts`] unless a test
    /// sets another and starts again.
    pub texts: Texts,
    broker: Option<Broker>,
    /// The raw wall clock passed to the broker.
    pub now: u64,
    counter: u64,
    /// Every agent frame, owner frame and stderr line that `start`, `handle`, `seed` and `quit`
    /// returned, in order (R5-176).
    pub transcript: Vec<Said>,
}

impl Harness {
    /// A new data directory (a child of the temporary directory that does not exist yet) and a
    /// broker started on it at `T0`. Panics if the store is not ready after the start.
    #[must_use]
    pub fn new(label: &str, attachments: Attachments) -> Harness {
        Harness::with_settings(label, attachments, Harness::settings())
    }

    /// `new` with `settings` in place of `Harness::settings()`.
    #[must_use]
    pub fn with_settings(label: &str, attachments: Attachments, settings: Settings) -> Harness {
        let tmp = TempDir::new(label);
        let data_dir = tmp.path().join("data");
        let mut h = Harness {
            tmp,
            data_dir,
            attachments,
            settings,
            texts: no_texts,
            broker: None,
            now: T0,
            counter: 0,
            transcript: Vec::new(),
        };
        let _ = h.start();
        h.expect_store_ready();
        h
    }

    /// A new data directory holding the frozen store `fixture` (written by an earlier main, see
    /// `frozen_fixture`) and a broker started on it at `now`, which must be past the fixture's
    /// last commit. The start migrates the store and recovers its unfinished run. Returns the
    /// start's output; nothing is seeded. Panics if the store is not ready after the start.
    #[must_use]
    pub fn on_frozen(
        label: &str,
        attachments: Attachments,
        fixture: &str,
        now: u64,
    ) -> (Harness, Output) {
        let tmp = TempDir::new(label);
        let data_dir = tmp.path().join("data");
        load_frozen(&data_dir, fixture);
        let mut h = Harness {
            tmp,
            data_dir,
            attachments,
            settings: Harness::settings(),
            texts: no_texts,
            broker: None,
            now,
            counter: 0,
            transcript: Vec::new(),
        };
        let output = h.start();
        h.expect_store_ready();
        (h, output)
    }

    /// The broker's settings: `Limits::CD_G0` and `RetryPolicy::PLAN`.
    #[must_use]
    pub fn settings() -> Settings {
        Settings::cd_w04("0.1.0 CD-W04 test".to_owned())
    }

    /// Starts a broker on the data directory at `now`.
    pub fn start(&mut self) -> Output {
        assert!(self.broker.is_none(), "a broker is already running");
        let (broker, output) = Broker::start(
            opener(self.data_dir.clone()),
            self.settings.clone(),
            self.attachments.clone(),
            Box::new(self.texts),
            self.now,
        )
        .unwrap_or_else(|e| panic!("the broker does not start: {e}"));
        self.broker = Some(broker);
        self.keep(&output);
        output
    }

    /// Panics unless the store of the running broker is open. The start's output says nothing
    /// about a store that did not open, so the panic gives the broker's answer to one owner
    /// frame, which names the reason. That frame is sent only when the store is not ready, and
    /// it cannot reopen the store while the clock has not moved since the start.
    pub fn expect_store_ready(&mut self) {
        if self.broker().store_ready() {
            return;
        }
        let id = "harness-store-check";
        let output = self.handle(Input::OwnerLine(owner_line(id, "get_snapshot", json!({}))));
        let answer = response(&output, id);
        let said = answer["error"]["message"]
            .as_str()
            .unwrap_or("(no message)");
        panic!(
            "the store in {} is not ready after the start: {said}",
            self.data_dir.display()
        );
    }

    /// Drops the broker without `quit`: a kill after its last commit (design 7.2).
    pub fn kill(&mut self) {
        self.broker = None;
    }

    /// A kill and a new start on the same directory.
    pub fn restart(&mut self) -> Output {
        self.kill();
        self.start()
    }

    /// End of input (design 5.8).
    pub fn quit(&mut self) -> Output {
        let now = self.now;
        let output = self.broker_mut().quit(now);
        self.broker = None;
        self.keep(&output);
        output
    }

    /// End of input, then the close of the store as the shell does it once its workers stopped
    /// (R5-160); returns the quit's output. The broker is gone after it.
    pub fn quit_and_close(&mut self) -> Output {
        let now = self.now;
        let output = self.broker_mut().quit(now);
        self.keep(&output);
        self.close().expect("the store closes");
        output
    }

    /// Closes the broker's store as the shell does once its workers stopped (R5-160); the
    /// broker is gone after it.
    pub fn close(&mut self) -> Result<(), StoreFault> {
        self.broker.take().expect("the broker is running").close()
    }

    /// The length of the store's `-wal` file; 0 when it is absent.
    #[must_use]
    pub fn wal_len(&self) -> u64 {
        std::fs::metadata(self.data_dir.join(format!("{DATABASE_FILE}-wal"))).map_or(0, |m| m.len())
    }

    #[must_use]
    pub fn running(&self) -> bool {
        self.broker.is_some()
    }

    #[must_use]
    pub fn broker(&self) -> &Broker {
        self.broker.as_ref().expect("the broker is running")
    }

    pub fn broker_mut(&mut self) -> &mut Broker {
        self.broker.as_mut().expect("the broker is running")
    }

    pub fn advance(&mut self, ms: u64) {
        self.now += ms;
    }

    fn next(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}-{}", self.counter)
    }

    pub fn handle(&mut self, input: Input) -> Output {
        let now = self.now;
        let output = self.broker_mut().handle(input, now);
        self.keep(&output);
        output
    }

    /// Adds the frames and stderr lines of `output` to the transcript.
    fn keep(&mut self, output: &Output) {
        for reply in &output.agent {
            self.transcript.push(Said::Agent {
                connection: reply.connection.0,
                line: reply.frame.to_line(),
            });
        }
        for frame in &output.owner {
            self.transcript.push(Said::Owner(frame.to_line()));
        }
        for line in &output.stderr {
            self.transcript.push(Said::Stderr(line.clone()));
        }
    }

    pub fn tick(&mut self) -> Output {
        self.handle(Input::Tick)
    }

    /// Seeds `agents` and `accounts` (debug builds; design 5.10, 10.4).
    pub fn seed(&mut self, agents: &[&str], accounts: Vec<Account>) -> Output {
        let seed = Seed {
            agents: agents
                .iter()
                .map(|a| SeedAgent {
                    agent_id: id(a),
                    registered_name: label(a),
                    destination: Destination::Local {
                        endpoint: label("in-process"),
                    },
                })
                .collect(),
            accounts,
        };
        let now = self.now;
        let output = self.broker_mut().seed(&seed, now);
        self.keep(&output);
        output
    }

    /// Seeds `AGENT` and `ACCOUNT` with `CALENDAR` and the Agent Drafts calendar `DRAFTS`, and
    /// connects `AGENT` on connection 1.
    pub fn setup(&mut self) {
        let _ = self.seed(
            &[AGENT],
            vec![account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)],
        );
        let _ = self.connect(1, AGENT);
    }

    // Owner channel.

    /// Sends one owner line with `id`; returns its response and the whole output.
    pub fn send(&mut self, id: &str, method: &str, params: Value) -> (Value, Output) {
        let output = self.handle(Input::OwnerLine(owner_line(id, method, params)));
        let response = response(&output, id);
        (response, output)
    }

    /// Sends one owner request with a fresh id.
    pub fn owner(&mut self, method: &str, params: Value) -> (Value, Output) {
        let id = self.next("owner");
        self.send(&id, method, params)
    }

    /// The result of an owner request that must succeed.
    pub fn ok(&mut self, method: &str, params: Value) -> Value {
        result(&self.owner(method, params).0)
    }

    /// The error of an owner request that must be refused.
    pub fn refused(&mut self, method: &str, params: Value) -> Value {
        error(&self.owner(method, params).0)
    }

    pub fn snapshot(&mut self) -> Value {
        self.ok("get_snapshot", json!({}))
    }

    /// Subscribes from the snapshot's cursor; returns that cursor.
    pub fn subscribe(&mut self) -> u64 {
        let cursor = self.snapshot()["cursor"].as_u64().expect("a cursor");
        let answer = self.ok("subscribe", json!({"cursor": cursor}));
        assert_eq!(answer["cursor"], json!(cursor));
        cursor
    }

    /// The redacted details of a request.
    pub fn details(&mut self, request_id: &str) -> Value {
        self.ok(
            "get_request_details",
            json!({"request_id": request_id, "redaction": "redacted"}),
        )
    }

    /// The state of a request, from its details.
    pub fn state(&mut self, request_id: &str) -> String {
        self.details(request_id)["request"]["status"]["state"]
            .as_str()
            .expect("a state")
            .to_owned()
    }

    /// The agent `agent_id` in the snapshot.
    pub fn agent_view(&mut self, agent_id: &str) -> Value {
        self.snapshot()["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|a| a["agent_id"] == json!(agent_id))
            .cloned()
            .unwrap_or_else(|| panic!("no agent {agent_id} in the snapshot"))
    }

    /// The live grants in the snapshot whose origin is not an enrollment: a seeded agent's
    /// list grant is left out.
    pub fn live_grants(&mut self) -> Vec<String> {
        self.snapshot()["grants"]
            .as_array()
            .expect("grants")
            .iter()
            .filter(|g| g["origin"]["enrollment_id"].is_null())
            .map(|g| g["grant_id"].as_str().expect("a grant id").to_owned())
            .collect()
    }

    /// The live list grant from the enrollment of `agent_id`, if any.
    pub fn list_grant(&mut self, agent_id: &str) -> Option<String> {
        self.snapshot()["grants"]
            .as_array()
            .expect("grants")
            .iter()
            .find(|g| g["origin"]["enrollment_id"] == json!(agent_id))
            .map(|g| g["grant_id"].as_str().expect("a grant id").to_owned())
    }

    /// Revokes a live grant at its current revision; returns the result.
    pub fn revoke(&mut self, grant_id: &str) -> Value {
        let grants = self.snapshot()["grants"].clone();
        let grant = grants
            .as_array()
            .expect("grants")
            .iter()
            .find(|g| g["grant_id"] == json!(grant_id))
            .cloned()
            .unwrap_or_else(|| panic!("no live grant {grant_id}"));
        self.ok(
            "revoke_grant",
            json!({"grant_id": grant_id, "expected_revision": grant["revision"]}),
        )
    }

    /// Pauses or resumes one agent at its current revision.
    pub fn pause(&mut self, agent_id: &str, paused: bool) -> Value {
        let revision = self.agent_view(agent_id)["revision"].clone();
        self.ok(
            "pause_agent",
            json!({
                "target": {"kind": "agent", "agent_id": agent_id, "expected_revision": revision},
                "paused": paused
            }),
        )
    }

    /// Creates a recipient set; returns its id. Raises the revocation epoch (design 5.6).
    pub fn create_group(&mut self, name: &str, members: &[&str]) -> Value {
        self.ok(
            "save_group",
            json!({
                "expected_revision": 0,
                "change": {
                    "kind": "save",
                    "recipient_set_id": null,
                    "definition": {"name": name, "members": members, "domains": []}
                }
            }),
        )["recipient_set"]
            .clone()
    }

    /// Changes the fence of every proof in flight, through a new recipient set.
    pub fn change_fence(&mut self) {
        let name = self.next("Group");
        let _ = self.create_group(&name, &[]);
    }

    /// Activates the profile `profile_id` at the profiles revision of the snapshot.
    pub fn activate(&mut self, profile_id: &str) -> Value {
        let revision = self.snapshot()["profiles"]["revision"].clone();
        self.ok(
            "save_profile",
            json!({
                "expected_revision": revision,
                "change": {"kind": "activate", "profile_id": profile_id}
            }),
        )
    }

    /// Decides a pending request at its current revision and digest.
    pub fn decide(&mut self, request_id: &str, decision: &str, duration: Value) -> (Value, Output) {
        let details = self.details(request_id);
        let request = &details["request"];
        self.owner(
            "decide_request",
            json!({
                "request_id": request_id,
                "request_digest": request["request_digest"],
                "expected_revision": request["revision"],
                "decision": decision,
                "selected": null,
                "duration": duration
            }),
        )
    }

    // Agent channel.

    pub fn connect(&mut self, connection: u64, agent_id: &str) -> Output {
        self.handle(Input::Agent(AgentInput::Connect {
            connection: ConnectionId(connection),
            agent_id: id(agent_id),
        }))
    }

    /// One raw line on `connection`, as the adapter passes it.
    pub fn line(&mut self, connection: u64, line: &[u8]) -> Output {
        self.handle(Input::Agent(AgentInput::Line {
            connection: ConnectionId(connection),
            line: line.to_vec(),
        }))
    }

    /// One agent frame sent as a line on `connection`.
    pub fn send_line(
        &mut self,
        connection: u64,
        frame_id: &str,
        method: &str,
        params: Value,
    ) -> Output {
        self.line(connection, &agent_line(frame_id, method, params))
    }

    /// An `agent_hello` at the contract's schema version on `connection`.
    pub fn hello_on(&mut self, connection: u64, enrollment_id: &str, public_key: &str) -> Output {
        self.send_line(
            connection,
            &format!("hello-{connection}"),
            "agent_hello",
            hello_params(3, enrollment_id, public_key),
        )
    }

    /// A line over the frame bound on `connection`, as the adapter reports it.
    pub fn oversized_on(&mut self, connection: u64) -> Output {
        self.handle(Input::Agent(AgentInput::Oversized {
            connection: ConnectionId(connection),
        }))
    }

    /// `count` connections the adapter refused for `cause` before any frame of theirs.
    pub fn refused_at_accept(&mut self, cause: HandshakeFailure, count: u32) -> Output {
        self.handle(Input::Agent(AgentInput::Refused { cause, count }))
    }

    /// `add_agent` with `name` and `client`; returns the result (`commit_sequence`, `agent`).
    pub fn add_agent(&mut self, name: &str, client: &str) -> Value {
        self.ok(
            "add_agent",
            json!({"registered_name": name, "client": client}),
        )
    }

    /// A hello for `enrollment_id` with `key` on `connection`, then the proof of its challenge
    /// signed with `key`; returns the output of the proof.
    pub fn prove_on(&mut self, connection: u64, enrollment_id: &str, key: &AgentKey) -> Output {
        let output = self.hello_on(connection, enrollment_id, &key.public_key());
        let nonce = nonce_in(&output, connection);
        self.send_line(
            connection,
            &format!("prove-{connection}"),
            "agent_prove",
            json!({"signature": key.sign(enrollment_id, &nonce)}),
        )
    }

    /// `approve_agent` of `agent_id` at its current revision with the pairing code it shows;
    /// returns the response and the whole output.
    pub fn approve_agent(&mut self, agent_id: &str) -> (Value, Output) {
        let agent = self.agent_view(agent_id);
        self.owner(
            "approve_agent",
            json!({"agent_id": agent_id, "expected_revision": agent["revision"],
                   "pairing_code": agent["pairing_code"]}),
        )
    }

    /// An agent the owner added as `name`, that proved `key` on `connection`, which then
    /// disconnected, and that the owner approved by its pairing code; returns its id.
    pub fn enroll(&mut self, name: &str, key: &AgentKey, connection: u64) -> String {
        let agent_id = self.add_agent(name, "claude_code")["agent"]["agent_id"]
            .as_str()
            .expect("an id")
            .to_owned();
        let output = self.prove_on(connection, &agent_id, key);
        let replies = agent_replies(&output, connection);
        assert_eq!(
            replies.last().map(|r| r["result"]["enrollment"].clone()),
            Some(json!("pending")),
            "{replies:?}"
        );
        let _ = self.disconnect(connection);
        let (response, output) = self.approve_agent(&agent_id);
        assert!(output.halt.is_none());
        let _ = result(&response);
        agent_id
    }

    /// `remove_agent` of `agent_id` at its current revision; returns the response and the whole
    /// output.
    pub fn remove_agent(&mut self, agent_id: &str) -> (Value, Output) {
        let agent = self.agent_view(agent_id);
        self.owner(
            "remove_agent",
            json!({"agent_id": agent_id, "expected_revision": agent["revision"]}),
        )
    }

    /// `get_agent_configuration` of `agent_id`; returns the response.
    pub fn configuration_of(&mut self, agent_id: &str) -> Value {
        self.owner("get_agent_configuration", json!({"agent_id": agent_id}))
            .0
    }

    /// The audit rows of failed handshakes (C.6.5), in order.
    #[must_use]
    pub fn handshake_rows(&self) -> Vec<AuditRow> {
        self.audit()
            .into_iter()
            .filter(|row| row.kind == "handshake_failed")
            .collect()
    }

    pub fn disconnect(&mut self, connection: u64) -> Output {
        self.handle(Input::Agent(AgentInput::Disconnect {
            connection: ConnectionId(connection),
        }))
    }

    /// One agent call answered in its own step; returns the reply to it and the whole output.
    /// Panics when the reply did not leave in that step.
    pub fn call(
        &mut self,
        connection: u64,
        call_id: &str,
        method: &str,
        params: Value,
    ) -> (Value, Output) {
        let output = self.send_call(connection, call_id, method, params);
        let reply = reply_to(&output, connection, call_id)
            .unwrap_or_else(|| panic!("no reply to {call_id}"));
        (reply, output)
    }

    /// One agent call that inserts a request, whether its answer leaves in its step or is
    /// held; returns the request's id, learned from the call's own output, and the output.
    pub fn propose_call(
        &mut self,
        connection: u64,
        call_id: &str,
        method: &str,
        params: Value,
    ) -> (String, Output) {
        let request = agent_request(call_id, method, params);
        let action = match &request.call {
            AgentCall::Action(action) => Some(action.clone()),
            _ => None,
        };
        let output = self.handle(Input::Agent(AgentInput::Call {
            connection: ConnectionId(connection),
            request,
        }));
        let request_id = request_made(&output, connection, call_id, action.as_ref());
        (request_id, output)
    }

    /// One agent call, whether or not it is answered.
    pub fn send_call(
        &mut self,
        connection: u64,
        call_id: &str,
        method: &str,
        params: Value,
    ) -> Output {
        let request = agent_request(call_id, method, params);
        self.handle(Input::Agent(AgentInput::Call {
            connection: ConnectionId(connection),
            request,
        }))
    }

    /// A `propose_create` on `account` and `calendar`; returns the request id.
    pub fn propose_on(
        &mut self,
        connection: u64,
        call_id: &str,
        account: &str,
        calendar: &str,
    ) -> (String, Output) {
        self.propose_call(
            connection,
            call_id,
            CREATE,
            create_params(account, calendar, call_id),
        )
    }

    /// A `propose_create` on `ACCOUNT` and `CALENDAR`.
    pub fn propose(&mut self, connection: u64, call_id: &str) -> (String, Output) {
        self.propose_on(connection, call_id, ACCOUNT, CALENDAR)
    }

    /// A status poll of `request_id`.
    pub fn poll(&mut self, connection: u64, call_id: &str, request_id: &str) -> (Value, Output) {
        self.call(
            connection,
            call_id,
            "fabric_request_status",
            json!({"request_id": request_id}),
        )
    }

    // Prover and provider.

    pub fn prove_with(&mut self, done: ProofDone) -> Output {
        self.handle(Input::ProofDone(done))
    }

    pub fn prove(&mut self, job: &ProofJob, outcome: Outcome, grants: &[&str]) -> Output {
        self.prove_with(proof_done(job, outcome, grants))
    }

    /// A prover's result for a system job.
    pub fn prove_system(&mut self, done: SystemProofDone) -> Output {
        self.handle(Input::SystemProofDone(done))
    }

    /// The provider's answer to the observe `order`.
    pub fn answer_observe(&mut self, order: &ObserveOrder, answer: ObserveAnswer) -> Output {
        let done = ObserveDone {
            order_id: order.order_id,
            answer,
            finished_at_ms: self.now,
            account_signal: None,
        };
        self.handle(Input::Observed(done))
    }

    /// The provider's answer `read_back` to the reconcile `order`, with no view.
    pub fn answer_reconcile(&mut self, order: &ReconcileOrder, read_back: ReadBack) -> Output {
        self.answer_reconcile_with_view(order, read_back, None)
    }

    /// The provider's answer `read_back` to the reconcile `order`, with the provider's view
    /// `view` of the event it found.
    pub fn answer_reconcile_with_view(
        &mut self,
        order: &ReconcileOrder,
        read_back: ReadBack,
        view: Option<EventView>,
    ) -> Output {
        let done = ReconcileDone {
            order_id: order.order_id,
            read_back,
            finished_at_ms: self.now,
            account_signal: None,
        };
        self.handle(Input::Reconciled(done, view))
    }

    /// Plays the observation an event-naming call started (R5-32): an Isabelle `Permit` for the
    /// one system job in `output`, then a provider that found the event at `revision`. Returns
    /// the output of the answer, which holds the classification job.
    pub fn observe(&mut self, output: &Output, revision: &str) -> Output {
        let jobs = system_jobs(output);
        assert_eq!(jobs.len(), 1, "expected one system job");
        let permitted = self.prove_system(system_done(&jobs[0], Outcome::Permit));
        let orders = observe_orders(&permitted);
        assert_eq!(orders.len(), 1, "expected one observe order");
        self.answer_observe(&orders[0], found(&orders[0], revision))
    }

    /// The provider's answer `answer` to the read `order`.
    pub fn answer_read(&mut self, order: &ReadOrder, answer: ReadAnswer) -> Output {
        let done = ReadDone {
            order_id: order.order_id,
            answer,
            finished_at_ms: self.now,
            account_signal: None,
        };
        self.handle(Input::ReadDone(done))
    }

    pub fn attempt(&mut self, order: &DispatchOrder, report: AttemptReport) -> Output {
        self.attempt_with_view(order, report, None)
    }

    /// Plays the provider's answer `report` to `order` with the provider's view `view` of the
    /// event it returned.
    pub fn attempt_with_view(
        &mut self,
        order: &DispatchOrder,
        report: AttemptReport,
        view: Option<EventView>,
    ) -> Output {
        let done = AttemptDone {
            order_id: order.order_id,
            request_id: order.request_id.clone(),
            effect_id: order.effect_id.clone(),
            attempt: order.attempt,
            report,
            finished_at_ms: self.now,
            account_signal: None,
        };
        self.handle(Input::Attempt(done, view))
    }

    // Flows.

    /// A proposal on `account` whose classification asks the owner: the request waits in
    /// `pending_approval`.
    pub fn pending_on(
        &mut self,
        connection: u64,
        call_id: &str,
        account: &str,
        calendar: &str,
    ) -> String {
        let (request_id, output) = self.propose_on(connection, call_id, account, calendar);
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        let _ = self.prove(&job, Outcome::NeedApproval, &[]);
        assert_eq!(self.state(&request_id), "pending_approval");
        request_id
    }

    pub fn pending(&mut self, connection: u64, call_id: &str) -> String {
        self.pending_on(connection, call_id, ACCOUNT, CALENDAR)
    }

    /// A pending create on the Agent Drafts calendar, whose card proposes `until_revoked` under
    /// Careful in a run with an Isabelle prover and the practice provider.
    pub fn pending_lasting(&mut self, connection: u64, call_id: &str) -> String {
        self.pending_on(connection, call_id, ACCOUNT, DRAFTS)
    }

    /// Approves a pending request for `duration`; returns the new grant and the fresh-permit
    /// job the approval started.
    pub fn approve(&mut self, request_id: &str, duration: &str) -> (String, ProofJob) {
        let (response, output) = self.decide(request_id, "approve", json!({"kind": duration}));
        let grant = result(&response)["approval"]["grant_id"]
            .as_str()
            .expect("the approval names its grant")
            .to_owned();
        let job = job_for(&output, request_id, ProofPurpose::FreshPermit);
        (grant, job)
    }

    /// A proposal on `account`, asked and approved for `duration`.
    pub fn approved_on(
        &mut self,
        connection: u64,
        call_id: &str,
        account: &str,
        calendar: &str,
        duration: &str,
    ) -> (String, String, ProofJob) {
        let request_id = self.pending_on(connection, call_id, account, calendar);
        let (grant, job) = self.approve(&request_id, duration);
        (request_id, grant, job)
    }

    /// A proposal asked and approved for `duration`. A lasting duration (`session`,
    /// `until_revoked`) is approved on the Agent Drafts calendar, the only one whose card
    /// proposes it under Careful; `one_request` on `CALENDAR`.
    pub fn approved(
        &mut self,
        connection: u64,
        call_id: &str,
        duration: &str,
    ) -> (String, String, ProofJob) {
        let calendar = if duration == "one_request" {
            CALENDAR
        } else {
            DRAFTS
        };
        self.approved_on(connection, call_id, ACCOUNT, calendar, duration)
    }

    /// Feeds a fresh Permit naming `grants`; returns the one dispatch order that follows.
    pub fn dispatch(&mut self, job: &ProofJob, grants: &[&str]) -> DispatchOrder {
        let output = self.prove(job, Outcome::Permit, grants);
        assert!(output.halt.is_none(), "the permit halted the broker");
        let orders = dispatches(&output);
        assert_eq!(orders.len(), 1, "expected one dispatch order");
        let order = orders.into_iter().next().expect("one order");
        assert_eq!(order.request_id, job.request_id);
        order
    }

    /// A read call of `tool` with `params` asked to the owner and approved for `one_request`;
    /// returns the request and its grant. Its call was answered when the card opened.
    pub fn approved_read(
        &mut self,
        connection: u64,
        call_id: &str,
        tool: &str,
        params: Value,
    ) -> (String, String, ProofJob) {
        let (request_id, output) = self.propose_call(connection, call_id, tool, params);
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        let _ = self.prove(&job, Outcome::NeedApproval, &[]);
        assert_eq!(self.state(&request_id), "pending_approval");
        let (grant, fresh) = self.approve(&request_id, "one_request");
        (request_id, grant, fresh)
    }

    /// Feeds a read's fresh Permit naming `grants`; returns the one read order that follows.
    pub fn read_order(&mut self, job: &ProofJob, grants: &[&str]) -> ReadOrder {
        let output = self.prove(job, Outcome::Permit, grants);
        assert!(output.halt.is_none(), "the permit halted the broker");
        let orders = read_orders(&output);
        assert_eq!(orders.len(), 1, "expected one read order");
        let order = orders.into_iter().next().expect("one order");
        assert_eq!(order.request_id, job.request_id);
        order
    }

    /// A read call of `tool` with `params` approved for `one_request` and dispatched; returns
    /// the request, its grant and its read order.
    pub fn dispatched_read(
        &mut self,
        connection: u64,
        call_id: &str,
        tool: &str,
        params: Value,
    ) -> (String, String, ReadOrder) {
        let (request_id, grant, fresh) = self.approved_read(connection, call_id, tool, params);
        let order = self.read_order(&fresh, &[&grant]);
        assert_eq!(self.state(&request_id), "dispatching");
        (request_id, grant, order)
    }

    /// A read call of `tool` with `params` brought to `reconciled` with a held result: proposed,
    /// asked to the owner, approved for `one_request`, permitted, dispatched and answered with
    /// `answer`, which must fit the order. Returns the request, its grant, its order and the
    /// output of the answer.
    pub fn read_held(
        &mut self,
        connection: u64,
        call_id: &str,
        tool: &str,
        params: Value,
        answer: ReadAnswer,
    ) -> (String, String, ReadOrder, Output) {
        let (request_id, grant, order) = self.dispatched_read(connection, call_id, tool, params);
        let output = self.answer_read(&order, answer);
        assert!(output.halt.is_none(), "the answer halted the broker");
        assert_eq!(self.state(&request_id), "reconciled");
        (request_id, grant, order, output)
    }

    /// The outcomes of the read attempts of `request_id`, in order; `None` for an open one.
    #[must_use]
    pub fn read_outcomes(&self, request_id: &str) -> Vec<Option<String>> {
        let connection = self.raw();
        let mut statement = connection
            .prepare("SELECT outcome FROM read_attempts WHERE request_id = ?1 ORDER BY number")
            .expect("read the read attempts");
        statement
            .query_map([request_id], |row| row.get(0))
            .expect("query the read attempts")
            .collect::<Result<_, _>>()
            .expect("read the read attempt rows")
    }

    /// The held result of `request_id` as (kind, bytes, stored at, purge due, purged), and
    /// whether its payload is kept; `None` when it holds none.
    #[must_use]
    pub fn held_row(&self, request_id: &str) -> Option<(String, i64, i64, i64, bool, bool)> {
        let connection = self.raw();
        connection
            .query_row(
                "SELECT kind, bytes, stored_at_ms, purge_due_at_ms, purged_at_ms IS NOT NULL, \
                 EXISTS (SELECT 1 FROM held_result_payloads p \
                 WHERE p.held_result_id = h.held_result_id) \
                 FROM held_results h WHERE request_id = ?1",
                [request_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .map_or_else(
                |e| match e {
                    rusqlite::Error::QueryReturnedNoRows => None,
                    e => panic!("read the held result: {e}"),
                },
                Some,
            )
    }

    /// The stored payload of the held result of `request_id`, as text.
    #[must_use]
    pub fn held_payload(&self, request_id: &str) -> Option<String> {
        let connection = self.raw();
        connection
            .query_row(
                "SELECT p.content FROM held_result_payloads p JOIN held_results h \
                 ON h.held_result_id = p.held_result_id WHERE h.request_id = ?1",
                [request_id],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .map_or_else(
                |e| match e {
                    rusqlite::Error::QueryReturnedNoRows => None,
                    e => panic!("read the held payload: {e}"),
                },
                |bytes| Some(String::from_utf8(bytes).expect("a payload is text")),
            )
    }

    // Store.

    /// The store, opened directly with the test key; the broker must be stopped.
    #[must_use]
    pub fn open_store(&self) -> Store {
        Store::open(OpenOptions {
            data_dir: self.data_dir.clone(),
            key: Box::new(TestKey),
            now_ms: i64::try_from(self.now).expect("a time fits i64"),
        })
        .unwrap_or_else(|e| panic!("the store does not open: {e}"))
    }

    /// One read of the stopped broker's store.
    pub fn read<T>(&mut self, f: impl FnOnce(&ReadTx<'_>) -> Result<T, StoreFault>) -> T {
        assert!(
            self.broker.is_none(),
            "stop the broker before reading its store"
        );
        let store = self.open_store();
        let value = store
            .read(f)
            .unwrap_or_else(|e| panic!("the read failed: {e}"));
        store.close().expect("the store closes");
        value
    }

    /// One write of the stopped broker's store, as the broker's seed writes it.
    pub fn write(&mut self, mutations: Vec<Mutation>) {
        self.write_with_evidence(mutations, Vec::new());
    }

    /// One write of the stopped broker's store, as the broker's seed writes it, that also puts
    /// each `(evidence_id, content)` of `evidence` under the SHA-256 of its content.
    pub fn write_with_evidence(&mut self, mutations: Vec<Mutation>, evidence: Vec<(Id, String)>) {
        assert!(
            self.broker.is_none(),
            "stop the broker before writing its store"
        );
        let mut store = self.open_store();
        let meta = OpMeta {
            operation_type: "broker.seed",
            actor: Actor::broker(),
            idempotency: None,
            causation_id: None,
            correlation_id: None,
            now_ms: i64::try_from(self.now).expect("a time fits i64"),
        };
        store
            .write(meta, |tx| {
                for (evidence_id, content) in &evidence {
                    let digest = Digest::new(format!(
                        "sha256:{}",
                        fabric_desktop_contracts::digest::sha256_hex(content)
                    ))
                    .expect("a SHA-256 is a digest");
                    tx.put_evidence(evidence_id, &digest, content.as_bytes())?;
                }
                for mutation in mutations {
                    tx.apply(mutation)?;
                }
                Ok::<(), TxError<()>>(())
            })
            .unwrap_or_else(|e| panic!("the write failed: {e:?}"));
        store.close().expect("the store closes");
    }

    /// Stops the broker and checks the ledger chain, the replay (design section 9) and every move
    /// to `undecided` (c34).
    pub fn verify(&mut self) {
        self.kill();
        self.check_undecided_moves();
        let store = self.open_store();
        store
            .verify_chain()
            .unwrap_or_else(|e| panic!("the chain does not verify: {e}"));
        store
            .verify_replay()
            .unwrap_or_else(|e| panic!("the replay does not match: {e}"));
        store.close().expect("the store closes");
    }

    // A second connection (design 7.2).

    /// A second connection to `broker.db`, keyed with the test key on macOS.
    #[must_use]
    pub fn raw(&self) -> rusqlite::Connection {
        fabric_storage::start_up_sqlite().expect("SQLite starts up");
        let connection = rusqlite::Connection::open(self.data_dir.join(DATABASE_FILE))
            .expect("open a second connection");
        #[cfg(target_os = "macos")]
        {
            let hex: String = TEST_KEY.iter().map(|b| format!("{b:02x}")).collect();
            connection
                .execute_batch(&format!("PRAGMA key = \"x'{hex}'\";"))
                .expect("key the second connection");
        }
        #[cfg(not(target_os = "macos"))]
        let _ = TEST_KEY;
        connection
            .busy_timeout(std::time::Duration::from_secs(10))
            .expect("set a busy timeout");
        connection
    }

    /// c34. 5.7: every move to `undecided` in the ledger states a cause this build knows, as text, in a
    /// row correlated to the request it moves, where the owner's details read it back.
    pub fn check_undecided_moves(&self) {
        let connection = self.raw();
        let mut statement = connection
            .prepare(
                "SELECT l.seq, l.correlation_id, json_extract(m.value, '$.request_id'), \
                 json_type(m.value, '$.undecided_cause'), json_extract(m.value, '$.undecided_cause') \
                 FROM ledger AS l, json_each(l.payload, '$.mutations') AS m \
                 WHERE json_extract(m.value, '$.op') = 'request_moved' \
                 AND json_extract(m.value, '$.status.state') = 'undecided' ORDER BY l.seq",
            )
            .expect("read the moves to undecided");
        let moves: Vec<UndecidedMove> = statement
            .query_map([], |row| {
                Ok(UndecidedMove {
                    seq: row.get(0)?,
                    correlation_id: row.get(1)?,
                    request_id: row.get(2)?,
                    kind: row.get(3)?,
                    cause: row.get(4)?,
                })
            })
            .expect("query the moves to undecided")
            .collect::<Result<_, _>>()
            .expect("read the moves to undecided");
        for UndecidedMove {
            seq,
            correlation_id,
            request_id,
            kind,
            cause,
        } in moves
        {
            assert_eq!(
                kind.as_deref(),
                Some("text"),
                "row {seq}: the move of {request_id} to undecided states no cause"
            );
            let cause = cause.unwrap_or_default();
            assert!(
                UndecidedCause::of_name(&cause).is_some(),
                "row {seq}: {request_id} names an unknown cause {cause}"
            );
            assert_eq!(
                correlation_id.as_deref(),
                Some(request_id.as_str()),
                "row {seq}: the move of {request_id} to undecided is correlated elsewhere"
            );
        }
    }

    /// The cause text stored on the newest move of `request_id` to `undecided` in a row
    /// correlated to it; `None` when there is none or it is not text.
    #[must_use]
    pub fn stored_cause(&self, request_id: &str) -> Option<String> {
        self.raw()
            .query_row(
                "SELECT CASE WHEN json_type(m.value, '$.undecided_cause') = 'text' \
                 THEN json_extract(m.value, '$.undecided_cause') END \
                 FROM ledger AS l, json_each(l.payload, '$.mutations') AS m \
                 WHERE l.correlation_id = ?1 \
                 AND json_extract(m.value, '$.op') = 'request_moved' \
                 AND json_extract(m.value, '$.request_id') = ?1 \
                 AND json_extract(m.value, '$.status.state') = 'undecided' \
                 ORDER BY l.seq DESC, m.key DESC LIMIT 1",
                [request_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })
            .expect("read the stored cause")
    }

    /// Inserts a forged ledger row through a second connection while the broker runs: `payload`
    /// as its payload text, correlated to `correlation_id`, actor broker, its own operation id and
    /// envelope hash, a sequence far above the head, and the last row's commit time, so the
    /// broker's next commit is not refused for time. Nothing checks it: the chain does not verify
    /// afterwards, so a test that forges ends without `verify`.
    pub fn forge_ledger_row(&self, payload: &str, correlation_id: &str) {
        let connection = self.raw();
        let (head, committed_at_ms): (i64, i64) = connection
            .query_row(
                "SELECT max(seq), max(committed_at_ms) FROM ledger",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read the ledger head");
        let seq = head + 1_000_000;
        let operation_id = format!("op-forged-{seq}");
        let payload_hash = fabric_desktop_contracts::digest::sha256_hex(payload);
        let envelope_hash =
            fabric_desktop_contracts::digest::sha256_hex(&format!("forged\n{operation_id}"));
        connection
            .execute(
                "INSERT INTO ledger (seq, operation_id, operation_type, payload_version, \
                 committed_at_ms, run_id, actor_kind, actor_agent_id, idempotency_scope, \
                 idempotency_key, causation_id, correlation_id, payload, payload_hash, \
                 previous_hash, envelope_hash) \
                 VALUES (?1, ?2, 'request.proof', 1, ?3, NULL, 'broker', NULL, NULL, NULL, NULL, \
                 ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    seq,
                    operation_id,
                    committed_at_ms,
                    correlation_id,
                    payload,
                    payload_hash,
                    "0".repeat(64),
                    envelope_hash
                ],
            )
            .expect("insert the forged ledger row");
    }

    /// A trigger that fails every ledger insert matching `when` (SQL on `NEW`).
    pub fn inject_when(&self, name: &str, when: &str) {
        self.raw()
            .execute_batch(&format!(
                "CREATE TRIGGER fault_{name} BEFORE INSERT ON ledger WHEN {when} \
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;"
            ))
            .expect("create the fault trigger");
    }

    /// A trigger that fails every commit of `operation_type` (design 7.2).
    pub fn inject_fault(&self, operation_type: &str) {
        let name: String = operation_type
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        self.inject_when(&name, &format!("NEW.operation_type = '{operation_type}'"));
    }

    /// Drops every fault trigger.
    pub fn clear_faults(&self) {
        let connection = self.raw();
        let names: Vec<String> = {
            let mut statement = connection
                .prepare(
                    "SELECT name FROM sqlite_schema WHERE type = 'trigger' AND name LIKE 'fault_%'",
                )
                .expect("list the fault triggers");
            statement
                .query_map([], |row| row.get(0))
                .expect("query the fault triggers")
                .collect::<Result<_, _>>()
                .expect("read the fault triggers")
        };
        for name in names {
            connection
                .execute_batch(&format!("DROP TRIGGER {name};"))
                .expect("drop a fault trigger");
        }
    }

    /// Every ledger row, in order.
    #[must_use]
    pub fn ledger(&self) -> Vec<LedgerRow> {
        let connection = self.raw();
        let mut statement = connection
            .prepare(
                "SELECT seq, operation_type, committed_at_ms, correlation_id FROM ledger ORDER BY seq",
            )
            .expect("read the ledger");
        statement
            .query_map([], |row| {
                Ok(LedgerRow {
                    seq: row.get(0)?,
                    operation_type: row.get(1)?,
                    committed_at_ms: row.get(2)?,
                    correlation_id: row.get(3)?,
                })
            })
            .expect("query the ledger")
            .collect::<Result<_, _>>()
            .expect("read the ledger rows")
    }

    /// The operations of the ledger row `seq`, in order: the `op` of each mutation.
    #[must_use]
    pub fn operations(&self, seq: i64) -> Vec<String> {
        let payload: String = self
            .raw()
            .query_row("SELECT payload FROM ledger WHERE seq = ?1", [seq], |row| {
                row.get(0)
            })
            .expect("read the ledger row");
        let payload: Value = serde_json::from_str(&payload).expect("a JSON payload");
        payload["mutations"]
            .as_array()
            .expect("the row's mutations")
            .iter()
            .map(|m| m["op"].as_str().expect("an op").to_owned())
            .collect()
    }

    /// The highest ledger sequence, 0 when empty.
    #[must_use]
    pub fn ledger_head(&self) -> i64 {
        self.raw()
            .query_row("SELECT coalesce(max(seq), 0) FROM ledger", [], |row| {
                row.get(0)
            })
            .expect("read the ledger head")
    }

    /// Every audit row, in order.
    #[must_use]
    pub fn audit(&self) -> Vec<AuditRow> {
        let connection = self.raw();
        let mut statement = connection
            .prepare("SELECT kind, actor_agent_id, request_id, detail FROM audit ORDER BY audit_id")
            .expect("read the audit table");
        statement
            .query_map([], |row| {
                let detail: String = row.get(3)?;
                Ok(AuditRow {
                    kind: row.get(0)?,
                    actor_agent_id: row.get(1)?,
                    request_id: row.get(2)?,
                    detail: serde_json::from_str(&detail).unwrap_or(Value::Null),
                })
            })
            .expect("query the audit table")
            .collect::<Result<_, _>>()
            .expect("read the audit rows")
    }

    /// The void reason of an authorization (column `void_reason`, section 3.5).
    #[must_use]
    pub fn void_reason(&self, authorization_id: &str) -> Option<String> {
        self.raw()
            .query_row(
                "SELECT void_reason FROM authorizations WHERE authorization_id = ?1",
                [authorization_id],
                |row| row.get(0),
            )
            .expect("read the authorization")
    }

    /// The number of attempt rows of the store.
    #[must_use]
    pub fn attempt_rows(&self) -> i64 {
        self.raw()
            .query_row("SELECT count(*) FROM attempts", [], |row| row.get(0))
            .expect("count the attempts")
    }
}
