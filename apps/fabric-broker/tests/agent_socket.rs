//! Process tests of the agent channel's socket (C.14.2): the built `fabric-broker` executable,
//! started with the public test key on a short scratch data directory, and clients of this file
//! that connect to its socket by the absolute path and speak the handshake with fixed test keys
//! (rulings R6-26, R6-67). No broker here opens a store with the Keychain, and no test reads the
//! peer's process id.
//!
//! The broker under test is `FABRIC_BROKER_UNDER_TEST` when it is set (an absolute path, for
//! example the broker inside a packaged app) and otherwise the binary Cargo built. Every start
//! removes each inherited variable whose name starts with `FABRIC_BROKER_`.
//!
//! The rows of C.14.2 here: bt01 to bt13, the second half of bt15, bt17, bt19 (a connection
//! closed before its first frame), and bt20 (the end of a connection the broker closes reaches
//! a client that waits in a blocking read with no timeout). bt14 and the first half of bt15
//! are unit tests of the shell with a real listener and a prover that holds jobs
//! (`src/shell.rs`); bt16 is a unit test of the listener (`src/listener.rs`); bt18 is CI's
//! Windows build, which compiles neither the listener nor `nix`. Two tests, marked ignored,
//! run the real debug bridge against the broker: one with no rule prover, and one in a practice
//! run whose stand-in Isabelle cannot start.
//!
//! The client is built from the bridge library's own frames and the fixed seeds of
//! [`key`]: it never calls the bridge's connect, which changes the working directory of the
//! whole test process. Every test holds [`SERIAL`] for its whole run, so the timing and flood
//! tests never overlap, and every spawn and every client socket is made under [`SPAWN`].
//!
//! Only unix has the listener, and only a debug build takes the test key.

#![cfg(all(unix, debug_assertions))]

use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fabric_broker::listener::{READ_POLL_MS, SUN_PATH_MAX, path_fits};
use fabric_broker::shell::{BRIDGE_EXECUTABLE, BRIDGE_KEY_DIR, agent_socket};
use fabric_broker_core::{HANDSHAKE_MS, MAX_HANDSHAKES, MAX_HELD_PER_CONNECTION, format_timestamp};
use fabric_desktop_contracts::error::ErrorCode;
use fabric_desktop_contracts::scalar::{Id, Nonce, PairingCode};
use fabric_desktop_contracts::{Entry, Limits, SCHEMA_VERSION, canonical, decode};
use fabric_desktop_relay::QUIT_DRAIN;
use fabric_mcp_bridge::bridge::ANSWER_LIMIT_MS;
use fabric_mcp_bridge::broker::handshake::{
    HelloAnswer, ProveAnswer, hello_line, prove_line, read_hello_answer, read_prove_answer,
    signature,
};
use fabric_mcp_bridge::broker::key::AgentKey;
use fabric_mcp_bridge::config_text::{Client, DebugPaths, PathRule, TEST_LINE, config_text};
use fabric_mcp_bridge::mcp::render::{self, PRACTICE};
use serde_json::{Value, json};

/// The bound of every wait for something that is due promptly; it only catches a hang.
const WATCHDOG: Duration = Duration::from_secs(30);
/// The time a connection has for its handshake, from its accept (C.9.7).
const HANDSHAKE: Duration = Duration::from_millis(HANDSHAKE_MS.unsigned_abs());
/// The margin over the handshake's time within which a connection that did not prove a key is
/// closed (C.14.2 bt07).
const HANDSHAKE_MARGIN: Duration = Duration::from_secs(1);
/// The bound on an owner `hello` while agents flood the broker (C.14.2 bt11 and bt12; OPC7).
const OWNER_BOUND: Duration = Duration::from_secs(1);
/// The bound on "at once": a refused connection, or the close of a removed agent's connection,
/// reads the end within it, far inside the handshake's time.
const AT_ONCE: Duration = Duration::from_secs(1);

/// The variables the broker reads.
const DATA_DIR: &str = "FABRIC_BROKER_DATA_DIR";
const KEY_SOURCE: &str = "FABRIC_BROKER_KEY_SOURCE";
const SYNTHETIC_AGENT: &str = "FABRIC_BROKER_SYNTHETIC_AGENT";

/// Held by each test for its whole run, so the timing and flood tests never overlap.
static SERIAL: Mutex<()> = Mutex::new(());

/// Held across every spawn of a child and every connect of a client. On macOS `std` makes a
/// child's pipes and a socket and marks them close-on-exec in two steps; a child spawned in
/// between inherits them, and the peer then never sees the end while that child lives.
static SPAWN: Mutex<()> = Mutex::new(());

/// The serial lock, also after a test that held it failed.
fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn broker_path() -> PathBuf {
    match std::env::var_os("FABRIC_BROKER_UNDER_TEST") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_BIN_EXE_fabric-broker")),
    }
}

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// A fresh directory with mode 0700 under the system's temporary directory, removed on drop
/// with the socket it holds. Its name is short and the socket path of its data directory is
/// asserted to fit the system's limit (R6-26, R6-67).
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("fas-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .expect("a fresh scratch directory");
        let scratch = Scratch(root);
        let socket = scratch.socket();
        assert!(
            path_fits(&socket),
            "the scratch socket path {} is {} bytes, over {SUN_PATH_MAX}",
            socket.display(),
            socket.as_os_str().len()
        );
        scratch
    }

    /// The broker's data directory, which the store makes.
    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    fn run_dir(&self) -> PathBuf {
        self.data().join("run")
    }

    fn socket(&self) -> PathBuf {
        agent_socket(&self.data())
    }

    fn key_dir(&self) -> PathBuf {
        self.data().join(BRIDGE_KEY_DIR)
    }

    /// The data directory made by the test, with mode 0700 as the store asks.
    fn make_data(&self) {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(self.data())
            .expect("the data directory");
    }

    /// A copy of the broker in the directory `b` with a stand-in file of the bridge beside it;
    /// the copy's path and the stand-in's.
    fn broker_beside_a_bridge(&self) -> (PathBuf, PathBuf) {
        let dir = self.0.join("b");
        std::fs::create_dir(&dir).expect("the copy's directory");
        let copy = dir.join("fabric-broker");
        // `fs::copy` keeps the permission bits, so the copy stays executable.
        std::fs::copy(broker_path(), &copy).expect("the broker can be copied");
        let bridge = dir.join(BRIDGE_EXECUTABLE);
        std::fs::write(&bridge, "a stand-in: no test runs it").expect("the stand-in");
        (copy, bridge)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The user id of this test process: the owner of a file it makes.
fn own_uid(scratch: &Scratch) -> u32 {
    let probe = scratch.0.join("probe");
    std::fs::write(&probe, "").expect("a probe file");
    let uid = std::fs::metadata(&probe).expect("the probe").uid();
    std::fs::remove_file(&probe).expect("the probe removed");
    uid
}

/// The mode bits of a path, read without following a link (the full mask, as R6-25 asks).
fn mode_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).expect("the path").mode() & 0o7777
}

/// Whether a socket is at `path`, read without following a link.
fn socket_at(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

/// The test's fixed agent key `n`: the seed is 32 bytes of `n`. Each agent of a test has its
/// own `n`, so no key is held twice.
fn key(n: u8) -> Box<AgentKey> {
    AgentKey::from_seed(&[n; 32])
}

fn id(text: &str) -> Id {
    Id::new(text).expect("an id")
}

/// An agent frame's line, with its line feed.
fn agent_line(call_id: &str, method: &str, params: &Value) -> String {
    let mut line = canonical(&json!({
        "protocol": "fabric-desktop/1", "id": call_id, "method": method, "params": params
    }));
    line.push('\n');
    line
}

/// A status call for a request no one made: answered at once `not_found`.
fn status_call(call_id: &str) -> String {
    agent_line(
        call_id,
        "fabric_request_status",
        &json!({"request_id": "request-1"}),
    )
}

/// A `propose_create` on the synthetic calendar of a one-hour block `n` hours after a week
/// from now, so that no two proposals are the same.
fn proposal(call_id: &str, n: u64) -> String {
    const HOUR_MS: u64 = 3_600_000;
    let now_ms = fabric_broker::shell::now_ms();
    let start_ms = (now_ms / HOUR_MS + 7 * 24 + n) * HOUR_MS;
    let at = |ms: u64| {
        let text = format_timestamp(ms);
        json!({"date_time": format!("{}+00:00", &text.as_str()[..19]), "zone": "Etc/UTC"})
    };
    agent_line(
        call_id,
        "fabric_calendar_propose_create",
        &json!({
            "account_id": fabric_broker::synthetic::ACCOUNT_ID,
            "calendar_id": fabric_broker::synthetic::CALENDAR_ID,
            "event": {
                "title": "Socket test block",
                "start": at(start_ms),
                "end": at(start_ms + HOUR_MS),
                "description": null,
                "location": null
            },
            "task": "Please hold an hour."
        }),
    )
}

/// A line as JSON.
fn value(line: &[u8]) -> Value {
    serde_json::from_slice(line).expect("a JSON line")
}

/// Decodes one owner line, without its line feed, as a frame of the contract, or fails.
fn owner_frame(line: &[u8]) -> Value {
    let text = String::from_utf8_lossy(line);
    let value: Value = serde_json::from_slice(line).unwrap_or_else(|e| panic!("{e}: {text}"));
    let entry = if value.get("sequence").is_some() {
        Entry::OwnerNotice
    } else {
        Entry::OwnerResponse
    };
    decode(entry, line).unwrap_or_else(|r| panic!("not an owner frame ({r}): {text}"));
    value
}

/// A broker process and the owner's side of it: stdin, and stdout read on a thread that
/// stamps each line with the instant it arrived.
struct Broker {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<(Instant, Vec<u8>)>,
    stderr: Option<JoinHandle<String>>,
    /// Notices read while waiting for a response, in order, that no wait has taken.
    notices: Vec<Value>,
    frames: u64,
}

impl Broker {
    /// The built broker on `data_dir` with the test key.
    fn on(data_dir: &Path) -> Broker {
        Broker::spawn(&broker_path(), data_dir, false)
    }

    /// `program` on `data_dir` with the test key, and the synthetic agent when asked. Its
    /// stderr is read.
    fn spawn(program: &Path, data_dir: &Path, synthetic: bool) -> Broker {
        Broker::spawn_with(program, data_dir, synthetic, &[])
    }

    /// The same with the variables `more` added.
    fn spawn_with(
        program: &Path,
        data_dir: &Path,
        synthetic: bool,
        more: &[(&str, PathBuf)],
    ) -> Broker {
        let mut command = Command::new(program);
        for (name, _) in std::env::vars_os() {
            if name
                .as_encoded_bytes()
                .to_ascii_uppercase()
                .starts_with(b"FABRIC_BROKER_")
            {
                command.env_remove(name);
            }
        }
        command.env(DATA_DIR, data_dir).env(KEY_SOURCE, "test");
        if synthetic {
            command.env(SYNTHETIC_AGENT, "1");
        }
        for (name, value) in more {
            command.env(name, value);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = {
            let _spawning = SPAWN.lock().unwrap_or_else(PoisonError::into_inner);
            command.spawn().expect("the broker starts")
        };
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        let at = Instant::now();
                        if line.last() == Some(&b'\n') {
                            line.pop();
                        }
                        if sender.send((at, line)).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        let mut broker = Broker {
            child,
            stdin,
            lines,
            stderr: Some(stderr),
            notices: Vec::new(),
            frames: 0,
        };
        broker.hello();
        broker
    }

    /// Writes one owner frame; the instant just before it was written.
    fn send(&mut self, method: &str, params: Value) -> (String, Instant) {
        self.frames += 1;
        let frame_id = format!("owner-{}", self.frames);
        let mut line = canonical(&json!({
            "protocol": "fabric-desktop/1", "id": frame_id, "method": method, "params": params
        }))
        .into_bytes();
        line.push(b'\n');
        let stdin = self.stdin.as_mut().expect("stdin is open");
        let sent = Instant::now();
        stdin
            .write_all(&line)
            .and_then(|()| stdin.flush())
            .expect("the broker reads stdin");
        (frame_id, sent)
    }

    /// The next owner line within `within`.
    fn next(&mut self, within: Duration) -> (Instant, Value) {
        match self.lines.recv_timeout(within) {
            Ok((at, line)) => (at, owner_frame(&line)),
            Err(RecvTimeoutError::Timeout) => panic!("no owner frame within {within:?}"),
            Err(RecvTimeoutError::Disconnected) => panic!("the broker closed stdout"),
        }
    }

    /// The response to `frame_id` and the instant it arrived; notices before it are kept.
    fn response(&mut self, frame_id: &str) -> (Value, Instant) {
        let deadline = Instant::now() + WATCHDOG;
        loop {
            let (at, frame) = self.next(deadline.saturating_duration_since(Instant::now()));
            if frame.get("sequence").is_some() {
                self.notices.push(frame);
            } else if frame["id"] == json!(frame_id) {
                return (frame, at);
            } else {
                panic!("an answer to another frame: {frame}");
            }
        }
    }

    /// The whole response to one owner frame.
    fn ask(&mut self, method: &str, params: Value) -> Value {
        let (frame_id, _) = self.send(method, params);
        self.response(&frame_id).0
    }

    /// The result of one owner frame, which must not be an error.
    fn result(&mut self, method: &str, params: Value) -> Value {
        let response = self.ask(method, params);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    /// An owner `hello`, answered; the time from its write to its answer's arrival.
    fn hello(&mut self) -> Duration {
        let (frame_id, sent) = self.send(
            "hello",
            json!({"client": {"name": "socket test", "build": "0"}, "schema_version": SCHEMA_VERSION}),
        );
        let (response, at) = self.response(&frame_id);
        assert!(response.get("error").is_none(), "{response}");
        at.saturating_duration_since(sent)
    }

    fn snapshot(&mut self) -> Value {
        self.result("get_snapshot", json!({}))
    }

    /// The agent channel's two members of health.
    fn channel(&mut self) -> (Value, Value) {
        let health = self.snapshot()["health"].clone();
        (
            health["agent_channel"].clone(),
            health["agent_channel_problem"].clone(),
        )
    }

    /// Subscribes at the current cursor, so only later notices come.
    fn subscribe_now(&mut self) {
        let cursor = self.snapshot()["cursor"].clone();
        self.result("subscribe", json!({ "cursor": cursor }));
        self.notices.clear();
    }

    /// The first notice that `wanted` accepts, kept or new; it and every notice before it are
    /// taken.
    fn notice(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        if let Some(at) = self.notices.iter().position(&wanted) {
            return self.notices.drain(..=at).next_back().expect("the notice");
        }
        self.notices.clear();
        let deadline = Instant::now() + WATCHDOG;
        loop {
            let (_, frame) = self.next(deadline.saturating_duration_since(Instant::now()));
            assert!(frame.get("sequence").is_some(), "not a notice: {frame}");
            if wanted(&frame) {
                return frame;
            }
        }
    }

    /// The owner's view of the agent `agent`.
    fn agent(&mut self, agent: &Id) -> Value {
        self.snapshot()["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|a| a["agent_id"] == json!(agent.as_str()))
            .cloned()
            .expect("the agent in the snapshot")
    }

    /// Adds an agent for `client`; its id.
    fn add_agent(&mut self, name: &str, client: &str) -> Id {
        let added = self.result(
            "add_agent",
            json!({"registered_name": name, "client": client}),
        );
        id(added["agent"]["agent_id"].as_str().expect("an id"))
    }

    /// An agent the owner added, which proved `key` on a first connection (answered pending
    /// and closed, P2-16) and which the owner approved by the code of that key; its id.
    fn enroll(&mut self, socket: &Path, name: &str, key: &AgentKey) -> Id {
        let agent = self.add_agent(name, "claude_code");
        let (mut first, answer) = Agent::prove(socket, &agent, key);
        assert_eq!(answer, ProveAnswer::Pending { practice: false });
        first.expect_end(WATCHDOG);
        first.hang_up();
        let view = self.agent(&agent);
        assert_eq!(
            view["pairing_code"],
            serde_json::to_value(key.pairing_code()).expect("a code")
        );
        self.result(
            "approve_agent",
            json!({"agent_id": agent.as_str(), "expected_revision": view["revision"],
                   "pairing_code": view["pairing_code"]}),
        );
        agent
    }

    /// A connection on which the approved agent `agent` proved `key` and was bound.
    fn bind(socket: &Path, agent: &Id, key: &AgentKey) -> Agent {
        let (client, answer) = Agent::prove(socket, agent, key);
        assert_eq!(answer, ProveAnswer::Approved { practice: false });
        client
    }

    /// Closes stdin and waits for the exit; the status, the time from the close and stderr.
    fn finish(mut self) -> (ExitStatus, Duration, String) {
        drop(self.stdin.take());
        let closed = Instant::now();
        let status = wait_with_bound(&mut self.child, WATCHDOG);
        let took = closed.elapsed();
        let stderr = self
            .stderr
            .take()
            .expect("stderr is read")
            .join()
            .expect("the stderr reader");
        (status, took, stderr)
    }

    /// Kills the broker with SIGKILL and reaps it.
    fn kill(mut self) {
        self.child.kill().expect("the broker can be killed");
        let _ = self.child.wait();
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_with_bound(child: &mut Child, bound: Duration) -> ExitStatus {
    let deadline = Instant::now() + bound;
    loop {
        if let Some(status) = child.try_wait().expect("the child can be waited for") {
            return status;
        }
        assert!(Instant::now() < deadline, "the process did not exit");
        thread::sleep(Duration::from_millis(2));
    }
}

/// What a client read.
#[derive(Debug, PartialEq, Eq)]
enum Got {
    /// One whole line, without its line feed.
    Line(Vec<u8>),
    /// The end of the stream.
    End,
    /// Nothing within the time given.
    Late,
}

/// A client of the agent socket. Its socket never waits in the kernel: reads and writes poll,
/// so every wait has a bound and a closed peer gives no error the client must handle first.
struct Agent {
    stream: UnixStream,
    read: Vec<u8>,
    /// An instant taken before the connect began: the listener took the handshake's deadline
    /// at the accept, which is no earlier, so the handshake's time runs from no earlier.
    connected: Instant,
}

impl Agent {
    fn connect(socket: &Path) -> Agent {
        Agent::try_connect(socket).expect("a connection")
    }

    /// A connection by the absolute path, made under [`SPAWN`]. Its instant is taken before
    /// the connect, so it is no later than the accept that starts the handshake's time.
    fn try_connect(socket: &Path) -> io::Result<Agent> {
        let (stream, connected) = {
            let _spawning = SPAWN.lock().unwrap_or_else(PoisonError::into_inner);
            let connected = Instant::now();
            (UnixStream::connect(socket)?, connected)
        };
        stream.set_nonblocking(true)?;
        Ok(Agent {
            stream,
            read: Vec::new(),
            connected,
        })
    }

    /// A second handle on the same connection.
    fn clone_handle(&self) -> Agent {
        Agent {
            stream: self.stream.try_clone().expect("a second handle"),
            read: Vec::new(),
            connected: self.connected,
        }
    }

    /// Writes `line` whole, or fails; a write that cannot go on for [`WATCHDOG`] is `TimedOut`.
    fn send(&mut self, line: &str) -> io::Result<()> {
        let began = Instant::now();
        let mut rest = line.as_bytes();
        while !rest.is_empty() {
            match (&self.stream).write(rest) {
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if began.elapsed() > WATCHDOG {
                        return Err(ErrorKind::TimedOut.into());
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The next line, the end, or nothing within `within`.
    fn next(&mut self, within: Duration) -> Got {
        let deadline = Instant::now() + within;
        let mut buf = [0_u8; 65_536];
        loop {
            if let Some(end) = self.read.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.read.drain(..=end).collect();
                line.pop();
                return Got::Line(line);
            }
            match (&self.stream).read(&mut buf) {
                Ok(0) => return Got::End,
                Ok(n) => self.read.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Got::Late;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Got::End,
            }
        }
    }

    /// The next line, which must come within [`WATCHDOG`].
    fn line(&mut self) -> Vec<u8> {
        match self.next(WATCHDOG) {
            Got::Line(line) => line,
            other => panic!("no line: {other:?}"),
        }
    }

    /// Reads to the end, which must come within `within`; the lines read before it.
    fn expect_end(&mut self, within: Duration) -> Vec<Vec<u8>> {
        let deadline = Instant::now() + within;
        let mut lines = Vec::new();
        loop {
            match self.next(deadline.saturating_duration_since(Instant::now())) {
                Got::Line(line) => lines.push(line),
                Got::End => return lines,
                Got::Late => panic!("no end within {within:?}"),
            }
        }
    }

    /// The broker's nonce for a hello of `enrollment` with `key`, or `None` when the
    /// connection ended with no answer (a refusal at the accept or at the hello).
    fn try_hello(&mut self, enrollment: &Id, key: &AgentKey) -> Option<Nonce> {
        let frame = id("hello-1");
        self.send(&hello_line(&frame, enrollment, key)).ok()?;
        match self.next(WATCHDOG) {
            Got::Line(line) => match read_hello_answer(&line, &frame) {
                HelloAnswer::Nonce(nonce) => Some(nonce),
                other => panic!("not a nonce: {other:?}"),
            },
            Got::End => None,
            Got::Late => panic!("no answer to a hello within {WATCHDOG:?}"),
        }
    }

    /// A connection whose hello of `enrollment` with `key` was answered with a nonce, and the
    /// nonce. A connection refused because the shell has not freed the places of connections
    /// that just ended is closed, and a new one is made, within [`WATCHDOG`].
    fn admitted(socket: &Path, enrollment: &Id, key: &AgentKey) -> (Agent, Nonce) {
        let began = Instant::now();
        loop {
            assert!(began.elapsed() < WATCHDOG, "no connection was admitted");
            let mut agent = Agent::connect(socket);
            if let Some(nonce) = agent.try_hello(enrollment, key) {
                return (agent, nonce);
            }
            agent.hang_up();
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// A connection on which `key` was proved for `enrollment`, and the answer to the proof.
    fn prove(socket: &Path, enrollment: &Id, key: &AgentKey) -> (Agent, ProveAnswer) {
        let (mut agent, nonce) = Agent::admitted(socket, enrollment, key);
        let frame = id("prove-1");
        agent
            .send(&prove_line(&frame, signature(key, enrollment, &nonce)))
            .expect("the proof is sent");
        let answer = read_prove_answer(&agent.line(), &frame, true);
        (agent, answer)
    }

    /// A hello, then a proof signed with another key, which does not hold: answered
    /// `not_permitted` and closed. Whether a nonce came.
    fn prove_badly(&mut self, enrollment: &Id, key: &AgentKey, other: &AgentKey) -> bool {
        let Some(nonce) = self.try_hello(enrollment, key) else {
            return false;
        };
        let frame = id("prove-1");
        if self
            .send(&prove_line(&frame, signature(other, enrollment, &nonce)))
            .is_err()
        {
            return true;
        }
        if let Got::Line(line) = self.next(WATCHDOG) {
            let answer = value(&line);
            assert_eq!(answer["error"]["code"], json!("not_permitted"), "{answer}");
        }
        true
    }

    /// Ends the client: shut down first, so a descriptor that leaked into a child process
    /// cannot keep the end from the broker.
    fn hang_up(self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// Makes connections until `round` says one reached the core, within [`WATCHDOG`]: a
/// connection refused because the shell has not freed the places of connections that just
/// ended gives `false`. Each connection is hung up after its round.
fn until_admitted(socket: &Path, mut round: impl FnMut(&mut Agent) -> bool) {
    let began = Instant::now();
    loop {
        assert!(began.elapsed() < WATCHDOG, "no connection was admitted");
        let mut agent = Agent::connect(socket);
        let admitted = round(&mut agent);
        agent.hang_up();
        if admitted {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// `count` connections, each of which said hello and holds its nonce, made once the counts of
/// earlier connections are back: while a connection is refused, all are closed and the round
/// begins again, within [`WATCHDOG`].
fn handshakes(socket: &Path, count: usize) -> Vec<Agent> {
    let began = Instant::now();
    let key = key(200);
    'round: loop {
        assert!(
            began.elapsed() < WATCHDOG,
            "{count} handshakes were not accepted"
        );
        let mut held = Vec::new();
        for n in 0..count {
            let mut agent = Agent::connect(socket);
            if agent.try_hello(&id(&format!("probe-{n}")), &key).is_none() {
                agent.hang_up();
                for agent in held {
                    Agent::hang_up(agent);
                }
                thread::sleep(Duration::from_millis(20));
                continue 'round;
            }
            held.push(agent);
        }
        return held;
    }
}

/// Asserts that a new connection is refused at once: the end comes within [`AT_ONCE`] and no
/// byte before it.
fn assert_refused(socket: &Path) {
    let mut refused = Agent::connect(socket);
    let lines = refused.expect_end(AT_ONCE);
    assert!(lines.is_empty() && refused.read.is_empty(), "{lines:?}");
    refused.hang_up();
}

/// Waits until a new connection's hello is answered with a nonce, within [`WATCHDOG`]; that
/// connection.
fn accepted(socket: &Path) -> Agent {
    handshakes(socket, 1).pop().expect("one connection")
}

/// Asserts that a place freed by one hang-up is taken again before any of `held` reaches its
/// handshake's time: a new connection's hello is answered with a nonce within [`AT_ONCE`], and
/// the oldest of `held` was connected less than [`HANDSHAKE`] before that answer. So the place
/// came from the hang-up, not from a timeout of a held connection.
fn accepted_before_the_held_time_out(socket: &Path, held: &[Agent]) {
    let oldest = held
        .iter()
        .map(|agent| agent.connected)
        .min()
        .expect("a held connection");
    let began = Instant::now();
    let key = key(201);
    loop {
        assert!(
            began.elapsed() < AT_ONCE,
            "the freed place was not taken within {AT_ONCE:?}"
        );
        let mut agent = Agent::connect(socket);
        let nonce = agent.try_hello(&id("after-a-hang-up"), &key);
        agent.hang_up();
        if nonce.is_some() {
            assert!(
                began.elapsed() < AT_ONCE,
                "the freed place was not taken within {AT_ONCE:?}"
            );
            assert!(
                oldest.elapsed() < HANDSHAKE,
                "a held connection may have timed out before the place was taken"
            );
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// bt01: after the start `run/` is 0700 and `run/agent.sock` a 0600 socket of this user, and
/// in this debug build with the test key the bridge's key directory is 0700 too (C.9.1 step
/// 5); health says the channel listens; after a clean quit the socket is gone.
#[test]
fn bt01_the_socket_and_its_directory_are_private_and_the_socket_goes_at_a_clean_quit() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::on(&scratch.data());
    assert_eq!(broker.channel(), (json!("listening"), Value::Null));
    let uid = own_uid(&scratch);
    for dir in [scratch.run_dir(), scratch.key_dir()] {
        let meta = std::fs::symlink_metadata(&dir).expect("the directory");
        assert!(meta.file_type().is_dir(), "{}", dir.display());
        assert_eq!(meta.mode() & 0o7777, 0o700, "{}", dir.display());
        assert_eq!(meta.uid(), uid, "{}", dir.display());
    }
    let meta = std::fs::symlink_metadata(scratch.socket()).expect("the socket");
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.mode() & 0o7777, 0o600);
    assert_eq!(meta.uid(), uid);

    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert!(
        std::fs::symlink_metadata(scratch.socket()).is_err(),
        "the socket is left"
    );
    assert_eq!(stderr, "");
}

/// bt02: a broker killed with SIGKILL leaves its socket; the next broker on the directory
/// removes it, binds, and a client completes a handshake.
#[test]
fn bt02_the_next_broker_removes_a_killed_broker_s_socket_and_binds() {
    let _serial = serial();
    let scratch = Scratch::new();
    let first = Broker::on(&scratch.data());
    assert!(socket_at(&scratch.socket()));
    first.kill();
    assert!(socket_at(&scratch.socket()), "the killed broker's socket");
    // Nobody listens on the killed broker's socket: a connect to it is refused. A bind on a path
    // that still holds a socket fails, so the handshake below shows that the next broker removed
    // the stale socket and bound its own. The file's number is no evidence of that: a file
    // system may give a new file the number of the one just removed.
    let refused = match Agent::try_connect(&scratch.socket()) {
        Ok(_) => panic!("a connection to the socket of a killed broker"),
        Err(refused) => refused,
    };
    assert_eq!(refused.kind(), ErrorKind::ConnectionRefused, "{refused}");

    let mut next = Broker::on(&scratch.data());
    assert_eq!(next.channel(), (json!("listening"), Value::Null));
    assert!(socket_at(&scratch.socket()));
    let key = key(1);
    let agent = next.enroll(&scratch.socket(), "Agent after a kill", &key);
    Broker::bind(&scratch.socket(), &agent, &key).hang_up();
    let (status, _, stderr) = next.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// bt03 (CD15, R6-47, R6-57): a second broker on the same directory neither binds nor removes:
/// the socket is the first broker's, whose clients still connect. Once the first broker quits,
/// the second opens the store at its next attempt, binds, and its health says it listens; a
/// client completes a handshake with it.
#[test]
fn bt03_a_second_broker_neither_binds_nor_removes_and_binds_once_the_first_quit() {
    let _serial = serial();
    let scratch = Scratch::new();
    let first = Broker::on(&scratch.data());
    let bound = std::fs::symlink_metadata(scratch.socket())
        .expect("the socket")
        .ino();

    let mut second = Broker::on(&scratch.data());
    let refused = second.ask("get_snapshot", json!({}));
    assert_eq!(
        refused["error"]["code"],
        json!("store_unavailable"),
        "{refused}"
    );
    assert_eq!(
        std::fs::symlink_metadata(scratch.socket())
            .expect("the first broker's socket")
            .ino(),
        bound
    );
    accepted(&scratch.socket()).hang_up();

    let (status, _, _) = first.finish();
    assert!(status.success(), "{status:?}");
    let began = Instant::now();
    loop {
        assert!(
            began.elapsed() < WATCHDOG,
            "the second broker did not listen"
        );
        let response = second.ask("get_snapshot", json!({}));
        if response.get("error").is_none()
            && response["result"]["health"]["agent_channel"] == json!("listening")
        {
            assert_eq!(
                response["result"]["health"]["agent_channel_problem"],
                Value::Null
            );
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(socket_at(&scratch.socket()));
    let key = key(3);
    let agent = second.enroll(&scratch.socket(), "Agent after a reopen", &key);
    Broker::bind(&scratch.socket(), &agent, &key).hang_up();
    let (status, _, stderr) = second.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// bt04: a regular file at `run/agent.sock` is left as it is; one stderr line names the
/// problem; the owner's `hello` is answered and health says `stale_not_socket`.
#[test]
fn bt04_a_regular_file_at_the_socket_s_path_is_left_and_named_once() {
    let _serial = serial();
    let scratch = Scratch::new();
    scratch.make_data();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(scratch.run_dir())
        .expect("run/");
    std::fs::write(scratch.socket(), "not a socket").expect("a regular file");
    let mut broker = Broker::on(&scratch.data());
    broker.hello();
    assert_eq!(
        broker.channel(),
        (json!("not_listening"), json!("stale_not_socket"))
    );
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(
        std::fs::read_to_string(scratch.socket()).expect("the file"),
        "not a socket"
    );
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines.len(), 1, "{stderr}");
    assert!(lines[0].contains("(stale_not_socket)"), "{stderr}");
    assert!(
        lines[0].contains(scratch.socket().to_str().expect("text")),
        "{stderr}"
    );
}

/// bt05 (R6-25): `run/` at 0755, and at 0o1700 (the sticky bit, which a mask of 0o777 would not
/// see): refused as `run_dir_unsafe`, its mode unchanged, one stderr line, and the owner's
/// channel works.
#[test]
fn bt05_a_run_directory_with_a_wrong_mode_is_refused_and_left() {
    let _serial = serial();
    for mode in [0o755, 0o1700] {
        let scratch = Scratch::new();
        scratch.make_data();
        std::fs::create_dir(scratch.run_dir()).expect("run/");
        std::fs::set_permissions(scratch.run_dir(), std::fs::Permissions::from_mode(mode))
            .expect("the test's mode");
        assert_eq!(mode_of(&scratch.run_dir()), mode);
        let mut broker = Broker::on(&scratch.data());
        assert_eq!(
            broker.channel(),
            (json!("not_listening"), json!("run_dir_unsafe")),
            "{mode:o}"
        );
        let (status, _, stderr) = broker.finish();
        assert!(status.success(), "{status:?}");
        assert_eq!(mode_of(&scratch.run_dir()), mode, "the mode was changed");
        assert!(!scratch.socket().exists());
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines.len(), 1, "{stderr}");
        assert!(lines[0].contains("(run_dir_unsafe)"), "{stderr}");
    }
}

/// bt06 (R6-66): a socket path over the system's limit: nothing is bound, one stderr line
/// names the problem, the owner's channel works, health says `path_too_long`, and the
/// configuration text stays, naming that socket.
#[test]
fn bt06_a_socket_path_over_the_limit_is_not_bound_and_the_text_stays() {
    let _serial = serial();
    let scratch = Scratch::new();
    let (copy, _) = scratch.broker_beside_a_bridge();
    let parent = scratch.0.join("x".repeat(150));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .expect("a long directory");
    let data = parent.join("data");
    let socket = agent_socket(&data);
    assert!(socket.as_os_str().len() > SUN_PATH_MAX);
    let mut broker = Broker::spawn(&copy, &data, false);
    assert_eq!(
        broker.channel(),
        (json!("not_listening"), json!("path_too_long"))
    );
    let agent = broker.add_agent("Agent on a long path", "claude_code");
    let text = broker.result(
        "get_agent_configuration",
        json!({"agent_id": agent.as_str()}),
    )["configuration"]
        .as_str()
        .expect("a text")
        .to_owned();
    assert!(
        text.contains(socket.to_str().expect("text")),
        "the text does not name the socket: {text}"
    );
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert!(
        !data.join("run").exists(),
        "something was made for the bind"
    );
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines.len(), 1, "{stderr}");
    assert!(lines[0].contains("(path_too_long)"), "{stderr}");
}

/// bt07 (C.9.4, C.9.7, R6-58): a silent client and a client that drips a byte a second are
/// both closed at the handshake's time from their accept, with the design's margin of one
/// second. The clock starts before the connect, so the lower bound is exact.
#[test]
fn bt07_a_silent_client_and_a_dripping_client_are_closed_at_the_handshake_s_time() {
    let _serial = serial();
    let scratch = Scratch::new();
    let broker = Broker::on(&scratch.data());
    let socket = scratch.socket();

    let silent_began = Instant::now();
    let mut silent = Agent::connect(&socket);
    let dripping_began = Instant::now();
    let mut dripping = Agent::connect(&socket);
    let mut writer = dripping.clone_handle();
    let stop = Arc::new(AtomicBool::new(false));
    let drip = {
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            for byte in b"{\"protocol\":\"fabric-desktop/1\"" {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let line = String::from(char::from(*byte));
                if writer.send(&line).is_err() {
                    return;
                }
                thread::sleep(Duration::from_secs(1));
            }
        })
    };
    let bound = HANDSHAKE + HANDSHAKE_MARGIN + Duration::from_secs(1);
    let dripped = thread::spawn(move || {
        let lines = dripping.expect_end(bound);
        let took = dripping_began.elapsed();
        dripping.hang_up();
        (lines, took)
    });
    let lines = silent.expect_end(bound);
    let silent_took = silent_began.elapsed();
    let (dripped, dripping_took) = dripped.join().expect("the dripping reader");
    stop.store(true, Ordering::SeqCst);
    drip.join().expect("the dripping writer");
    assert!(lines.is_empty() && dripped.is_empty());
    for (took, which) in [(silent_took, "silent"), (dripping_took, "dripping")] {
        assert!(
            took >= HANDSHAKE && took <= HANDSHAKE + HANDSHAKE_MARGIN,
            "the {which} client was closed after {took:?}"
        );
    }
    silent.hang_up();
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// A connection of the approved agent `agent` that writes status calls and never reads,
/// until a write fails because the broker closed it. The error that ended it.
fn fill(socket: &Path, agent: &Id, key: &AgentKey) -> io::Error {
    let mut flooding = Broker::bind(socket, agent, key);
    let mut n = 0_u64;
    loop {
        n += 1;
        if let Err(error) = flooding.send(&status_call(&format!("flood-{n}"))) {
            flooding.hang_up();
            return error;
        }
    }
}

/// bt08 (CD17, R6-59, R6-64): eight silent connections take every handshake place: a ninth is
/// closed at once, and after one of the eight closes a new connection is accepted. Then, after
/// eight connections that end each way a handshake or a session fails (a proof that does not
/// hold, for an unknown id and for an approved agent's id; a frame before the hello; a writer
/// that filled), the counts are back: eight handshakes are accepted again, the ninth is closed
/// at once, and after one closes a new one is accepted. Each place freed by a hang-up is taken
/// within [`AT_ONCE`] and before any held connection reaches its handshake's time, so no
/// timeout can free it. A leaking count would refuse the freed place. The failure rounds run
/// one connection at a time, and a count stops at zero, so a count lowered twice is caught only
/// when another connection is open at that moment (R6-85).
#[test]
fn bt08_the_ninth_handshake_is_refused_and_the_counts_return_after_each_failure() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::on(&scratch.data());
    let socket = scratch.socket();

    let mut silent: Vec<Agent> = (0..MAX_HANDSHAKES)
        .map(|_| Agent::connect(&socket))
        .collect();
    assert_refused(&socket);
    silent.pop().expect("a silent connection").hang_up();
    accepted_before_the_held_time_out(&socket, &silent);
    for agent in silent {
        agent.hang_up();
    }

    let stranger = id("agent-unknown");
    let (own, other) = (key(10), key(11));
    for _ in 0..MAX_HANDSHAKES {
        until_admitted(&socket, |agent| {
            let admitted = agent.prove_badly(&stranger, &own, &other);
            if admitted {
                agent.expect_end(WATCHDOG);
            }
            admitted
        });
    }
    for n in 0..MAX_HANDSHAKES {
        until_admitted(&socket, |agent| {
            if agent.send(&status_call(&format!("early-{n}"))).is_err() {
                return false;
            }
            let lines = agent.expect_end(WATCHDOG);
            match lines.as_slice() {
                [] => false,
                [line] => {
                    let answer = value(line);
                    assert_eq!(answer["error"]["code"], json!("not_permitted"), "{answer}");
                    true
                }
                more => panic!("{more:?}"),
            }
        });
    }
    let keys = [key(12), key(13)];
    let agents = [
        broker.enroll(&socket, "First flooding agent", &keys[0]),
        broker.enroll(&socket, "Second flooding agent", &keys[1]),
    ];
    let forger = key(14);
    for n in 0..MAX_HANDSHAKES {
        let agent = &agents[n % 2];
        let (mut client, nonce) = Agent::admitted(&socket, agent, &keys[n % 2]);
        let frame = id("prove-1");
        client
            .send(&prove_line(&frame, signature(&forger, agent, &nonce)))
            .expect("the proof is sent");
        let answer = read_prove_answer(&client.line(), &frame, true);
        let ProveAnswer::Error(error) = answer else {
            panic!("round {n}: a proof by another key was not refused: {answer:?}")
        };
        assert_eq!(error.code(), ErrorCode::NotPermitted, "round {n}");
        client.expect_end(WATCHDOG);
        client.hang_up();
    }
    for n in 0..MAX_HANDSHAKES {
        let error = fill(&socket, &agents[n % 2], &keys[n % 2]);
        assert_ne!(error.kind(), ErrorKind::TimedOut, "round {n}: {error}");
    }

    let mut held = handshakes(&socket, MAX_HANDSHAKES);
    assert_refused(&socket);
    held.pop().expect("a handshake").hang_up();
    accepted_before_the_held_time_out(&socket, &held);
    for agent in held {
        agent.hang_up();
    }
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// bt09: a client enrolls end to end over the owner and agent channels: `add_agent`, a proof
/// answered `pending`, `approve_agent` with the code, a proof answered `approved`, and a
/// `fabric_request_status` answered; the owner sees the session.
#[test]
fn bt09_a_client_enrolls_end_to_end() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::on(&scratch.data());
    let key = key(20);
    let agent = broker.enroll(&scratch.socket(), "Enrolling agent", &key);
    let mut client = Broker::bind(&scratch.socket(), &agent, &key);
    assert!(broker.agent(&agent)["session"].is_object());
    client
        .send(&status_call("call-1"))
        .expect("the call is sent");
    let answer = value(&client.line());
    assert_eq!(answer["id"], json!("call-1"), "{answer}");
    assert_eq!(answer["error"]["code"], json!("not_found"), "{answer}");
    client.hang_up();
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// bt10: two agents on two connections each get only their own replies; closing one leaves
/// the other working.
#[test]
fn bt10_two_agents_each_get_only_their_own_replies() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::on(&scratch.data());
    let socket = scratch.socket();
    let (key_a, key_b) = (key(30), key(31));
    let agent_a = broker.enroll(&socket, "Agent A", &key_a);
    let agent_b = broker.enroll(&socket, "Agent B", &key_b);
    let mut a = Broker::bind(&socket, &agent_a, &key_a);
    let mut b = Broker::bind(&socket, &agent_b, &key_b);
    for n in 1..=3 {
        a.send(&status_call(&format!("a-{n}")))
            .expect("a's call is sent");
        b.send(&status_call(&format!("b-{n}")))
            .expect("b's call is sent");
    }
    for (client, side) in [(&mut a, "a"), (&mut b, "b")] {
        let ids: Vec<Value> = (0..3)
            .map(|_| value(&client.line())["id"].clone())
            .collect();
        assert_eq!(
            ids,
            [
                json!(format!("{side}-1")),
                json!(format!("{side}-2")),
                json!(format!("{side}-3"))
            ]
        );
        assert_eq!(client.next(Duration::from_millis(200)), Got::Late);
    }
    a.hang_up();
    b.send(&status_call("b-4")).expect("b's call is sent");
    assert_eq!(value(&b.line())["id"], json!("b-4"));
    b.hang_up();
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// bt11 (C.9.6, OPC7): a client that floods status calls and never reads: its writer fills,
/// the broker closes it, and every owner `hello` sent meanwhile is answered within a second.
#[test]
fn bt11_a_client_that_never_reads_is_closed_and_the_owner_is_answered() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::on(&scratch.data());
    let key = key(40);
    let agent = broker.enroll(&scratch.socket(), "Flooding agent", &key);
    let socket = scratch.socket();
    let flood = thread::spawn(move || fill(&socket, &agent, &key));
    let mut hellos = 0;
    while hellos < 5 || !flood.is_finished() {
        let took = broker.hello();
        assert!(took <= OWNER_BOUND, "an owner hello took {took:?}");
        hellos += 1;
        thread::sleep(Duration::from_millis(20));
    }
    let error = flood.join().expect("the flood");
    assert_ne!(error.kind(), ErrorKind::TimedOut, "{error}");
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// One peer without a key in the flood of bt12: until `stop`, it connects, says hello for an
/// unknown id, proves with a key that does not hold, reads the close, and connects again. The
/// rounds that got a nonce.
fn keyless(socket: PathBuf, n: u8, stop: Arc<AtomicBool>) -> usize {
    let stranger = id(&format!("stranger-{n}"));
    let (own, other) = (key(100 + n), key(150 + n));
    let mut rounds = 0;
    while !stop.load(Ordering::SeqCst) {
        let Ok(mut agent) = Agent::try_connect(&socket) else {
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        if agent.prove_badly(&stranger, &own, &other) {
            rounds += 1;
            let _ = agent.expect_end(WATCHDOG);
        }
        agent.hang_up();
    }
    rounds
}

/// bt12 (OPC7, R6-26, R6-67): an approved agent, bound first, floods status calls and reads
/// its answers, while eight peers without a key loop through a hello for an unknown id, a
/// proof that does not hold, the close and a new connection. Every owner `hello` is answered
/// within a second; the agent's connection stays open and its answers keep coming in each
/// second of the flood; and a quit during the flood ends within the relay's drain time. The
/// agent keeps at most `MAX_HELD_PER_CONNECTION` calls unanswered (R6-85), so the broker's
/// queue for it cannot fill however late the test's reader runs: the flood tests starvation,
/// not bt11's close of a client that does not read.
#[test]
fn bt12_an_agent_flood_does_not_starve_the_owner_and_a_quit_ends_in_time() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::on(&scratch.data());
    let socket = scratch.socket();
    let key = key(50);
    let agent = broker.enroll(&socket, "Flooding reader", &key);
    let mut writer = Broker::bind(&socket, &agent, &key);
    let mut reader = writer.clone_handle();
    let stop = Arc::new(AtomicBool::new(false));
    let answers = Arc::new(AtomicUsize::new(0));

    let reading = {
        let answers = Arc::clone(&answers);
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match reader.next(Duration::from_millis(100)) {
                    Got::Line(_) => {
                        answers.fetch_add(1, Ordering::SeqCst);
                    }
                    Got::End => return,
                    Got::Late => {}
                }
            }
        })
    };
    let writing = {
        let answers = Arc::clone(&answers);
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            let mut n = 0_usize;
            while !stop.load(Ordering::SeqCst) {
                if n.saturating_sub(answers.load(Ordering::SeqCst)) >= MAX_HELD_PER_CONNECTION {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                n += 1;
                if writer.send(&status_call(&format!("call-{n}"))).is_err() {
                    return;
                }
            }
        })
    };
    let peers: Vec<JoinHandle<usize>> = (0..8)
        .map(|n| {
            let (socket, stop) = (socket.clone(), Arc::clone(&stop));
            thread::spawn(move || keyless(socket, n, stop))
        })
        .collect();

    let flooding = Instant::now();
    let mut slowest = Duration::ZERO;
    let mut hellos = 0;
    // The agent's answers so far, taken at the start and after each second of the flood.
    let mut answered = vec![answers.load(Ordering::SeqCst)];
    let mut next_count = Duration::from_secs(1);
    while flooding.elapsed() < Duration::from_secs(3) {
        slowest = slowest.max(broker.hello());
        hellos += 1;
        thread::sleep(Duration::from_millis(50));
        if flooding.elapsed() >= next_count {
            answered.push(answers.load(Ordering::SeqCst));
            next_count += Duration::from_secs(1);
        }
    }
    assert!(
        slowest <= OWNER_BOUND,
        "an owner hello took {slowest:?} of {hellos}"
    );
    // The agent's connection stayed open and its answers kept coming through the window.
    assert!(!writing.is_finished(), "the agent's connection was closed");
    assert!(!reading.is_finished(), "the agent's connection was closed");
    // The count at the third second, unless the loop took it already.
    if answered.len() < 4 {
        answered.push(answers.load(Ordering::SeqCst));
    }
    assert!(
        answered.windows(2).all(|pair| pair[1] > pair[0]),
        "the agent's answers stalled: {answered:?}"
    );

    let (status, took, stderr) = broker.finish();
    stop.store(true, Ordering::SeqCst);
    assert!(status.success(), "{status:?}");
    assert!(took <= QUIT_DRAIN, "the quit took {took:?}");
    reading.join().expect("the reader");
    writing.join().expect("the writer");
    let rounds: usize = peers
        .into_iter()
        .map(|peer| peer.join().expect("a peer"))
        .sum();
    assert!(rounds > 0, "no peer got a nonce");
    assert_eq!(stderr, "");
}

/// bt13 (LR-C6, C.7): the owner removes an agent: its connection reads the end right after the
/// owner's answer, and a new proof of its key is refused `not_permitted`.
#[test]
fn bt13_removing_an_agent_closes_its_connection() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::on(&scratch.data());
    let socket = scratch.socket();
    let key = key(60);
    let agent = broker.enroll(&socket, "Agent to remove", &key);
    let mut client = Broker::bind(&socket, &agent, &key);
    let revision = broker.agent(&agent)["revision"].clone();
    broker.result(
        "remove_agent",
        json!({"agent_id": agent.as_str(), "expected_revision": revision}),
    );
    client.expect_end(AT_ONCE);
    client.hang_up();

    let (mut again, answer) = Agent::prove(&socket, &agent, &key);
    let ProveAnswer::Error(error) = answer else {
        panic!("the removed agent's proof was not refused: {answer:?}")
    };
    assert_eq!(error.code(), ErrorCode::NotPermitted);
    again.expect_end(WATCHDOG);
    again.hang_up();
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// bt15, second half (CD19, B.8.4): a quit while an agent's calls are in the broker. In a
/// synthetic run an approved agent sends as many proposals as it may have open approval cards
/// (more are answered `busy` at once); once the owner saw each request received, the owner's
/// input ends at once. Every call's answer was written before the process exited: the test
/// reads them only after the exit. Whether an answer was still held at the quit depends on the
/// classifier's speed; the held path itself is shown by the shell's unit test of bt15.
#[test]
fn bt15_a_quit_writes_every_answer_before_the_process_exits() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::spawn(&broker_path(), &scratch.data(), true);
    let socket = scratch.socket();
    broker.result("subscribe", json!({"cursor": 0}));
    broker.notice(|n| n["change"]["kind"] == json!("account"));
    let key = key(70);
    let agent = broker.enroll(&socket, "Agent at the quit", &key);
    let mut client = Broker::bind(&socket, &agent, &key);
    let calls =
        usize::try_from(Limits::CD_G0.open_approval_cards_per_agent.get()).expect("a small count");
    assert!(calls < MAX_HELD_PER_CONNECTION);
    for n in 1..=calls {
        client
            .send(&proposal(&format!("call-{n}"), n as u64))
            .expect("the proposal is sent");
    }
    let mut received = Vec::new();
    while received.len() < calls {
        let notice = broker.notice(|n| {
            n["change"]["kind"] == json!("request")
                && n["change"]["request"]["agent_id"] == json!(agent.as_str())
                && n["change"]["request"]["status"]["state"] == json!("received")
        });
        received.push(notice["change"]["request"]["request_id"].clone());
    }

    let (status, _, _) = broker.finish();
    assert!(status.success(), "{status:?}");
    let lines = client.expect_end(WATCHDOG);
    let mut ids: Vec<String> = lines
        .iter()
        .map(|line| value(line)["id"].as_str().expect("an id").to_owned())
        .collect();
    ids.sort();
    let mut expected: Vec<String> = (1..=calls).map(|n| format!("call-{n}")).collect();
    expected.sort();
    assert_eq!(ids, expected);
    for line in &lines {
        let answer = value(line);
        assert!(
            answer["result"]["request"]["status"].is_object(),
            "{answer}"
        );
    }
    client.hang_up();
}

/// bt17 (C.10): `get_agent_configuration` from a debug broker with a bridge beside it (here a
/// copy of the broker and a stand-in file): the text is the bridge's own text for the agent's
/// stored client, with the test line, the stand-in's absolute path, the scratch socket and the
/// key directory, which the bind made.
#[test]
fn bt17_the_configuration_text_names_the_bridge_beside_the_broker_and_the_scratch_paths() {
    let _serial = serial();
    let scratch = Scratch::new();
    let (copy, bridge) = scratch.broker_beside_a_bridge();
    let mut broker = Broker::spawn(&copy, &scratch.data(), false);
    let bridge = bridge.to_str().expect("text").to_owned();
    let socket = scratch.socket().to_str().expect("text").to_owned();
    let key_dir = scratch.key_dir().to_str().expect("text").to_owned();
    assert_eq!(mode_of(&scratch.key_dir()), 0o700);
    let paths = DebugPaths {
        socket: socket.clone(),
        key_dir: Some(key_dir.clone()),
    };
    let rule = PathRule {
        debug_build: true,
        home: None,
    };
    for (client, name) in [
        (Client::ClaudeCode, "claude_code"),
        (Client::Codex, "codex_desktop"),
    ] {
        let agent = broker.add_agent(&format!("Agent of {name}"), name);
        let text = broker.result(
            "get_agent_configuration",
            json!({"agent_id": agent.as_str()}),
        )["configuration"]
            .as_str()
            .expect("a text")
            .to_owned();
        let expected =
            config_text(client, &bridge, &agent, Some(&paths), &rule).expect("the bridge's text");
        assert_eq!(text, expected);
        for part in [TEST_LINE, &bridge, &socket, &key_dir] {
            assert!(text.contains(part), "{part} is not in {text}");
        }
    }
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// bt19 (R6-17, R6-33, R6-34): connections closed before their first frame, as the bridge's
/// first connect is, are closed quietly: nothing is written to stderr, and the counts are
/// back, so eight handshakes are accepted, a ninth is closed at once, and a client then
/// enrolls. A proof written just before its client closes is not lost: the owner sees the
/// session start and then end.
#[test]
fn bt19_a_connection_closed_before_its_first_frame_is_closed_quietly() {
    let _serial = serial();
    let scratch = Scratch::new();
    let mut broker = Broker::on(&scratch.data());
    let socket = scratch.socket();
    for _ in 0..50 {
        Agent::connect(&socket).hang_up();
    }
    let mut held = handshakes(&socket, MAX_HANDSHAKES);
    assert_refused(&socket);
    for agent in held.drain(..) {
        agent.hang_up();
    }
    let key = key(80);
    let agent = broker.enroll(&socket, "Agent after quiet closes", &key);

    broker.subscribe_now();
    let (mut client, nonce) = Agent::admitted(&socket, &agent, &key);
    client
        .send(&prove_line(&id("prove-1"), signature(&key, &agent, &nonce)))
        .expect("the proof is sent");
    client.hang_up();
    let of_agent = |n: &Value| {
        n["change"]["kind"] == json!("agent")
            && n["change"]["agent"]["agent_id"] == json!(agent.as_str())
    };
    broker.notice(|n| of_agent(n) && n["change"]["agent"]["session"].is_object());
    broker.notice(|n| of_agent(n) && n["change"]["agent"]["session"].is_null());
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// One round of bt20: a connection whose second handle is read to the end by a thread that
/// waits in a blocking read with no timeout from before the call is sent. The call comes
/// before a hello, so the handshake answers it `not_permitted` and closes the connection. The
/// time from just before the call to the end the thread read, or `None` when the connection
/// was refused at the accept, before the call.
fn waiting_round(socket: &Path, n: usize) -> Option<Duration> {
    let (stream, reading) = {
        let _spawning = SPAWN.lock().unwrap_or_else(PoisonError::into_inner);
        let stream = UnixStream::connect(socket).expect("a connection");
        let reading = stream.try_clone().expect("a second handle");
        (stream, reading)
    };
    assert_eq!(
        reading.read_timeout().expect("the read timeout"),
        None,
        "the client waits with no timeout"
    );
    let (started, running) = mpsc::channel();
    let (done, ended) = mpsc::channel();
    thread::spawn(move || {
        let mut reading = reading;
        let mut bytes = Vec::new();
        let _ = started.send(());
        let read = reading.read_to_end(&mut bytes).map(|_| bytes);
        let _ = done.send((Instant::now(), read));
    });
    running
        .recv_timeout(WATCHDOG)
        .expect("the reading thread runs");
    // The thread is waiting in its read when the call is sent.
    thread::sleep(Duration::from_millis(5));
    let asked = Instant::now();
    let sent = (&stream).write_all(status_call(&format!("early-{n}")).as_bytes());
    // A thread that missed the end is left behind: the round fails through the channel's
    // timeout and never joins it.
    let Ok((at, read)) = ended.recv_timeout(WATCHDOG) else {
        panic!("round {n}: the client waited in its read for {WATCHDOG:?} and saw no end");
    };
    drop(stream);
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(_) if sent.is_err() => return None,
        Err(e) => panic!("round {n}: the read failed: {e}"),
    };
    if bytes.is_empty() {
        return None;
    }
    let line = bytes.strip_suffix(b"\n").expect("one whole line");
    assert!(!line.contains(&b'\n'), "round {n}: one answer");
    let answer = value(line);
    assert_eq!(answer["error"]["code"], json!("not_permitted"), "{answer}");
    Some(at.saturating_duration_since(asked))
}

/// bt20 (C.9.4, C.9.6, R6-75, R6-78): the end of a connection the broker closes reaches a
/// client that waits for it in a blocking read with no timeout. In each of one hundred rounds
/// a call before the hello is answered and its connection closed, and a thread that has waited
/// in its read since before the call reads the answer and then the end within twice
/// `READ_POLL_MS` plus [`HANDSHAKE_MARGIN`]. It prints how many rounds took longer than 100 ms.
#[test]
fn bt20_a_client_that_waits_in_a_blocking_read_sees_the_end_of_a_closed_connection() {
    const ROUNDS: usize = 100;
    let _serial = serial();
    let scratch = Scratch::new();
    let broker = Broker::on(&scratch.data());
    let socket = scratch.socket();
    let bound = 2 * Duration::from_millis(READ_POLL_MS) + HANDSHAKE_MARGIN;
    let mut late = 0;
    let mut longest = Duration::ZERO;
    for n in 0..ROUNDS {
        let began = Instant::now();
        let took = loop {
            assert!(
                began.elapsed() < WATCHDOG,
                "round {n}: no connection was admitted"
            );
            if let Some(took) = waiting_round(&socket, n) {
                break took;
            }
            thread::sleep(Duration::from_millis(20));
        };
        assert!(
            took <= bound,
            "round {n}: the end came {took:?} after the call, over {bound:?}"
        );
        longest = longest.max(took);
        if took > Duration::from_millis(100) {
            late += 1;
        }
    }
    println!(
        "bt20: {late} of {ROUNDS} rounds took longer than 100 ms to read the end; the longest \
         took {longest:?}"
    );
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    assert_eq!(stderr, "");
}

/// A child that is killed and reaped when dropped, also when its test fails.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One JSON-RPC line to the bridge's stdin.
fn rpc(stdin: &mut ChildStdin, message: &Value) {
    let mut line = serde_json::to_vec(message).expect("JSON");
    line.push(b'\n');
    stdin
        .write_all(&line)
        .and_then(|()| stdin.flush())
        .expect("the bridge reads stdin");
}

/// How long the real-bridge test waits for each answer of the bridge. It is longer than the
/// bridge's own 30 s for an answer, so a call that stalls shows the answer the bridge gives at
/// its limit.
const BRIDGE_ANSWER_WAIT: Duration = Duration::from_secs(40);
const _: () = assert!(BRIDGE_ANSWER_WAIT.as_secs() * 1000 > ANSWER_LIMIT_MS);

/// The bridge's response with `id`, or the error of the wait when none came within `wait`;
/// notifications before it are skipped.
fn rpc_response(
    lines: &Receiver<Vec<u8>>,
    id: u64,
    wait: Duration,
) -> Result<Value, RecvTimeoutError> {
    let deadline = Instant::now() + wait;
    loop {
        let line = lines.recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
        let message = value(&line);
        if message["id"] == json!(id) {
            return Ok(message);
        }
    }
}

/// A thread that reads the child's error output to its end into a buffer the test can show at
/// any time, so the child never blocks on a full pipe and the test never blocks on a read.
fn collect(mut from: impl Read + Send + 'static) -> Arc<Mutex<Vec<u8>>> {
    let collected = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&collected);
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match from.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(n) => into
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(&buffer[..n]),
            }
        }
    });
    collected
}

/// Paths laid out as the three Isabelle variables need them, under `root`: `bin/isabelle` a
/// script that exits 1 at once, an empty user home, and the repository's rule theory. A broker
/// given them is a practice run whose rule prover cannot start, so every call that would make a
/// request is answered `prover_unavailable`.
fn stand_in_isabelle(root: &Path) -> Vec<(&'static str, PathBuf)> {
    let home = root.join("isabelle");
    let user = root.join("user");
    std::fs::create_dir_all(home.join("bin")).expect("the stand-in's home");
    std::fs::create_dir_all(&user).expect("the stand-in's user home");
    let program = home.join("bin").join("isabelle");
    std::fs::write(&program, b"#!/bin/sh\nexit 1\n").expect("the stand-in");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in's mode");
    vec![
        ("FABRIC_BROKER_ISABELLE_HOME", home),
        ("FABRIC_BROKER_ISABELLE_USER_HOME", user),
        (
            "FABRIC_BROKER_RULES_DIR",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../isabelle"),
        ),
    ]
}

/// The real debug bridge against the broker (R6-67): the bridge named by the variable
/// `FABRIC_BRIDGE_UNDER_TEST`, started with `--socket` and `--key-dir` in the scratch
/// directory and a home there, so it never opens the Keychain. Its first tool call answers
/// with the pairing code the owner sees; after the owner approves, its next call reaches the
/// broker, which has no rule prover, and is answered `prover_unavailable`. Neither answer has
/// the practice sentence. Each failure shows what the bridge wrote to its error output so far.
/// Marked ignored: it needs the built bridge, and `scripts/verify-desktop.sh` runs it by name
/// with that bridge.
#[test]
#[ignore = "needs the bridge in FABRIC_BRIDGE_UNDER_TEST; scripts/verify-desktop.sh runs it by name"]
fn the_real_debug_bridge_enrolls_and_reaches_the_broker() {
    real_bridge(false);
}

/// The same in a practice run without the synthetic agent (R6-106, row 4 of E.1.2): the broker
/// has the test key and the stand-in Isabelle, so its proof answers say practice and its rule
/// prover cannot start. Both answers, the pending one and `prover_unavailable`, begin with the
/// bridge's practice sentence, and the broker's stderr holds its practice line once. Marked
/// ignored: it needs the built bridge, and `scripts/verify-desktop.sh` runs it by name with
/// that bridge.
#[test]
#[ignore = "needs the bridge in FABRIC_BRIDGE_UNDER_TEST; scripts/verify-desktop.sh runs it by name"]
fn the_real_debug_bridge_is_told_practice_in_a_practice_run() {
    real_bridge(true);
}

/// The run of the two real-bridge tests: in a practice run when `practice`, otherwise with no
/// rule prover.
fn real_bridge(practice: bool) {
    let _serial = serial();
    let bridge = std::env::var_os("FABRIC_BRIDGE_UNDER_TEST").unwrap_or_else(|| {
        panic!("FABRIC_BRIDGE_UNDER_TEST is not set: it must name a debug fabric-mcp-bridge")
    });
    let scratch = Scratch::new();
    let home = scratch.0.join("home");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&home)
        .expect("a home");
    let mut broker = if practice {
        let isabelle = stand_in_isabelle(&scratch.0.join("fake"));
        Broker::spawn_with(&broker_path(), &scratch.data(), false, &isabelle)
    } else {
        Broker::on(&scratch.data())
    };
    let agent = broker.add_agent("Real bridge", "claude_code");

    let mut command = Command::new(bridge);
    command
        .arg("--enrollment")
        .arg(agent.as_str())
        .arg("--socket")
        .arg(scratch.socket())
        .arg("--key-dir")
        .arg(scratch.key_dir())
        .env("HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = Reaped({
        let _spawning = SPAWN.lock().unwrap_or_else(PoisonError::into_inner);
        command.spawn().expect("the bridge starts")
    });
    let mut stdin = child.0.stdin.take().expect("piped stdin");
    let stdout = child.0.stdout.take().expect("piped stdout");
    let stderr = collect(child.0.stderr.take().expect("piped stderr"));
    let bridge_stderr = || {
        String::from_utf8_lossy(&stderr.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    };
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).split(b'\n') {
            let Ok(line) = line else { return };
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    // Each answer is waited for 40 s, longer than the bridge's own 30 s for an answer.
    let response = |id: u64| {
        rpc_response(&lines, id, BRIDGE_ANSWER_WAIT).unwrap_or_else(|e| {
            panic!(
                "no response {id} from the bridge: {e}; its error output: {}",
                bridge_stderr()
            )
        })
    };

    rpc(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "fabric-broker-socket-test", "version": "0"}}}),
    );
    let initialized = response(1);
    assert!(
        initialized.get("result").is_some(),
        "{initialized}; the bridge's error output: {}",
        bridge_stderr()
    );
    rpc(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );
    let call = |n: u64| {
        json!({"jsonrpc": "2.0", "id": n, "method": "tools/call",
               "params": {"name": "fabric_calendar_list", "arguments": {}}})
    };
    rpc(&mut stdin, &call(2));
    let pending = response(2);
    let view = broker.agent(&agent);
    let code = view["pairing_code"].as_str().expect("a pairing code");
    // The first answer is the bridge's tool result for an agent that waits for the owner's
    // approval: an error whose first block says so with the pairing code the owner sees, and
    // begins with the practice sentence exactly in a practice run.
    let mut waiting = render::pending(&PairingCode::new(code).expect("the broker's pairing code"));
    if practice {
        waiting = waiting.practice();
    }
    assert_eq!(
        pending["result"]["isError"],
        json!(true),
        "{pending}; the bridge's error output: {}",
        bridge_stderr()
    );
    let first_block = pending["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "{pending} has no first text block; the bridge's error output: {}",
                bridge_stderr()
            )
        });
    assert_eq!(
        first_block.starts_with(PRACTICE),
        practice,
        "{pending}; the bridge's error output: {}",
        bridge_stderr()
    );
    assert_eq!(
        first_block.contains(PRACTICE),
        practice,
        "{pending}; the bridge's error output: {}",
        bridge_stderr()
    );
    assert_eq!(
        pending["result"]["content"],
        waiting.content(),
        "{pending}; the bridge's error output: {}",
        bridge_stderr()
    );
    // The same answer in the bridge's own words, quoted from `pending` in
    // apps/fabric-mcp-bridge/src/mcp/render.rs, so a change of that wording fails here.
    let waits = format!(
        "This agent waits for the owner's approval in Fabric Calendar, Agents. Its code is {code}."
    );
    assert!(
        first_block.contains(&waits),
        "{pending}; the bridge's error output: {}",
        bridge_stderr()
    );
    let waiting_block = pending["result"]["content"][1]["text"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "{pending} has no second text block; the bridge's error output: {}",
                bridge_stderr()
            )
        });
    let waiting_error: Value = serde_json::from_str(waiting_block).unwrap_or_else(|e| {
        panic!(
            "{e}: {pending}; the bridge's error output: {}",
            bridge_stderr()
        )
    });
    assert_eq!(
        waiting_error["error"]["code"],
        json!("not_permitted"),
        "{pending}; the bridge's error output: {}",
        bridge_stderr()
    );
    broker.result(
        "approve_agent",
        json!({"agent_id": agent.as_str(), "expected_revision": view["revision"],
               "pairing_code": code}),
    );
    rpc(&mut stdin, &call(3));
    let answered = response(3);
    // The second answer is a tool error whose second block, the contract's agent error, has the
    // code `prover_unavailable`.
    assert_eq!(
        answered["result"]["isError"],
        json!(true),
        "{answered}; the bridge's error output: {}",
        bridge_stderr()
    );
    let answered_first = answered["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "{answered} has no first text block; the bridge's error output: {}",
                bridge_stderr()
            )
        });
    assert_eq!(
        answered_first.starts_with(PRACTICE),
        practice,
        "{answered}; the bridge's error output: {}",
        bridge_stderr()
    );
    let error_block = answered["result"]["content"][1]["text"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "{answered} has no second text block; the bridge's error output: {}",
                bridge_stderr()
            )
        });
    let error: Value = serde_json::from_str(error_block).unwrap_or_else(|e| {
        panic!(
            "{e}: {answered}; the bridge's error output: {}",
            bridge_stderr()
        )
    });
    assert_eq!(
        error["error"]["code"],
        json!("prover_unavailable"),
        "{answered}; the bridge's error output: {}",
        bridge_stderr()
    );
    drop(stdin);
    let deadline = Instant::now() + WATCHDOG;
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("the bridge can be waited for") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the bridge did not exit at the end of its input; its error output: {}",
            bridge_stderr()
        );
        thread::sleep(Duration::from_millis(2));
    };
    assert!(
        status.success(),
        "{status:?}; the bridge's error output: {}",
        bridge_stderr()
    );
    let (status, _, stderr) = broker.finish();
    assert!(status.success(), "{status:?}");
    let practice_lines = stderr
        .lines()
        .filter(|line| {
            *line
                == "fabric-broker: practice run: approved changes go to a practice calendar in memory; nothing real changes"
        })
        .count();
    assert_eq!(practice_lines, usize::from(practice), "{stderr}");
}
