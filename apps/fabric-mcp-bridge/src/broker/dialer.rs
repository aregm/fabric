//! The dialer: steps 1 to 5 of W06 14.2, the socket before the key (B9 to B11, B14). Unix only.
//!
//! It holds the socket's path (or why there is none), the key source, the key once it was
//! read, whether a read runs, and until when a refusal is remembered. It is handed the time and
//! the way to start the read, so a test runs it without a thread or a clock.
//!
//! 1. No socket path: `broker_not_running`.
//! 2. The key is in memory: step 5.
//! 3. A refusal is remembered: `KeyRefused`. A read runs: nothing more; its answer will come.
//! 4. The first connect, closed without a frame. It fails: `broker_not_running`, and no key
//!    store was opened. It succeeds: with no key store on this system, `broker_not_running`;
//!    otherwise the read is started, and its result comes back through [`Dialer::key_read`].
//! 5. The handshake connect ([`socket::handshake`]).

use std::path::PathBuf;
use std::sync::Arc;

use fabric_desktop_contracts::scalar::Id;

use super::key::file::FileKeyStore;
use super::key::{AgentKey, KeyError};
use super::socket::{self, Connection, Listening, SocketError};
use crate::bridge::{ConnectOutcome, not_running};
use crate::mcp::render::BridgeFault;

/// How long a refusal by the owner is remembered (W06 14.1 B10).
pub const REFUSAL_MS: u64 = 60_000;

/// Opens a key store and reads the key, or makes it when there is none (W06 5.4). Only a
/// [`Listening`] opens it, and the read uses it up (W06 14.1 B9, B14).
pub trait OpenKey: Send + Sync {
    /// Whether this system has a key store for this source (W06 14.1 B7).
    fn exists(&self) -> bool;
    /// Opens the store and reads or makes the key of `id`.
    fn read(&self, listening: Listening, id: &Id) -> Result<Box<AgentKey>, KeyError>;
}

/// Where the key is (W06 14.1 B7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// The key file store of `--key-dir`.
    Dir(PathBuf),
    /// The macOS Keychain, under this build's service.
    #[cfg(target_os = "macos")]
    Keychain { service: &'static str },
    /// No key store on this system.
    None,
}

impl OpenKey for KeySource {
    fn exists(&self) -> bool {
        !matches!(self, KeySource::None)
    }

    fn read(&self, listening: Listening, id: &Id) -> Result<Box<AgentKey>, KeyError> {
        match self {
            KeySource::Dir(dir) => {
                let _used = listening;
                FileKeyStore::new(dir.clone()).load_or_create(id)
            }
            #[cfg(target_os = "macos")]
            KeySource::Keychain { service } => {
                super::keychain::system::KeychainStore::new(listening, service).load_or_create(id)
            }
            KeySource::None => {
                let _used = listening;
                Err(KeyError::NoStore)
            }
        }
    }
}

/// One read of the key, ready to run on a thread of its own (W06 14.1 B11).
pub struct ReadJob {
    keys: Arc<dyn OpenKey>,
    listening: Listening,
    enrollment: Id,
}

impl ReadJob {
    /// Opens the key store and reads the key. The key is made on the heap and stays there
    /// for the life of the process (W06 14.1 B10).
    pub fn run(self) -> Result<Box<AgentKey>, KeyError> {
        self.keys.read(self.listening, &self.enrollment)
    }
}

/// The thread could not be started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotStarted;

/// Starts a read. The loop runs it on a thread of its own and hands its result back to
/// [`Dialer::key_read`]; a test runs it inline or holds it.
pub trait StartRead {
    fn start(&mut self, job: ReadJob) -> Result<(), NotStarted>;
}

/// What a connect gave.
#[allow(
    clippy::large_enum_variant,
    reason = "one value per connect, moved once into the loop"
)]
pub enum Dial {
    /// The outcome now, with the connection when the handshake was approved.
    Done(ConnectOutcome, Option<Connection>),
    /// A read was started or runs: the outcome comes later.
    Later,
}

/// The dialer of W06 14.2.
pub struct Dialer {
    enrollment: Id,
    socket: Result<PathBuf, SocketError>,
    keys: Arc<dyn OpenKey>,
    key: Option<Box<AgentKey>>,
    reading: bool,
    refused_until: Option<u64>,
    debug_build: bool,
}

impl Dialer {
    #[must_use]
    pub fn new(
        enrollment: Id,
        socket: Result<PathBuf, SocketError>,
        keys: Arc<dyn OpenKey>,
        debug_build: bool,
    ) -> Dialer {
        Dialer {
            enrollment,
            socket,
            keys,
            key: None,
            reading: false,
            refused_until: None,
            debug_build,
        }
    }

    /// Whether the key is in memory.
    #[must_use]
    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// Whether a read runs.
    #[must_use]
    pub fn is_reading(&self) -> bool {
        self.reading
    }

    /// The next step of 14.2 at time `now_ms`.
    pub fn connect(&mut self, now_ms: u64, start: &mut dyn StartRead) -> Dial {
        // Step 1.
        let path = match &self.socket {
            Ok(path) => path.clone(),
            Err(e) => return Dial::Done(not_running(e.as_str()), None),
        };
        // Step 2, then 5.
        if let Some(key) = &self.key {
            let (outcome, connection) =
                socket::handshake(&path, &self.enrollment, key, self.debug_build);
            return Dial::Done(outcome, connection);
        }
        // Step 3.
        if self.refused_until.is_some_and(|until| now_ms < until) {
            return Dial::Done(
                ConnectOutcome::Fault {
                    fault: BridgeFault::KeyRefused,
                    pairing_code: None,
                    reason: "the keychain refused within the last minute".to_owned(),
                },
                None,
            );
        }
        if self.reading {
            return Dial::Later;
        }
        // Step 4.
        let listening = match socket::first_connect(&path) {
            Ok(listening) => listening,
            Err(e) => return Dial::Done(not_running(e.as_str()), None),
        };
        if !self.keys.exists() {
            let _used = listening;
            return Dial::Done(not_running(KeyError::NoStore.as_str()), None);
        }
        let job = ReadJob {
            keys: Arc::clone(&self.keys),
            listening,
            enrollment: self.enrollment.clone(),
        };
        match start.start(job) {
            Ok(()) => {
                self.reading = true;
                Dial::Later
            }
            Err(NotStarted) => Dial::Done(key_fault(KeyError::Start), None),
        }
    }

    /// The result of a read at time `now_ms`: `None` when the key was kept, else the outcome
    /// for the waiting calls. A failed read keeps no key; a refusal is remembered for 60 s.
    pub fn key_read(
        &mut self,
        result: Result<Box<AgentKey>, KeyError>,
        now_ms: u64,
    ) -> Option<ConnectOutcome> {
        self.reading = false;
        match result {
            Ok(key) => {
                self.key = Some(key);
                self.refused_until = None;
                None
            }
            Err(error) => {
                if matches!(error, KeyError::Refused { .. }) {
                    self.refused_until = Some(now_ms.saturating_add(REFUSAL_MS));
                }
                Some(key_fault(error))
            }
        }
    }
}

fn key_fault(error: KeyError) -> ConnectOutcome {
    ConnectOutcome::Fault {
        fault: error.fault(),
        pairing_code: None,
        reason: error.describe(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::time::Duration;

    use fabric_desktop_contracts::agent::{AgentCall, AgentResponse};
    use fabric_desktop_contracts::error::AgentFault;
    use fabric_desktop_contracts::handshake::{
        AgentHelloResult, AgentProveResult, ProvedEnrollment,
    };
    use fabric_desktop_contracts::scalar::{Nonce, PositiveCount};
    use fabric_desktop_contracts::{Entry, Frame, SCHEMA_VERSION, decode};

    use super::*;
    use crate::bridge::{Bridge, Effect, Event};
    use crate::broker::socket::tests_support::{Scratch, cwd_lock};

    /// A key store that records its calls and answers from a script.
    struct Recording {
        calls: Mutex<Vec<String>>,
        answers: Mutex<Vec<Result<u8, KeyError>>>,
    }

    impl Recording {
        fn new(answers: Vec<Result<u8, KeyError>>) -> Arc<Recording> {
            Arc::new(Recording {
                calls: Mutex::new(Vec::new()),
                answers: Mutex::new(answers),
            })
        }

        fn calls(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    impl OpenKey for Recording {
        fn exists(&self) -> bool {
            true
        }

        fn read(&self, listening: Listening, id: &Id) -> Result<Box<AgentKey>, KeyError> {
            let _used = listening;
            self.calls.lock().unwrap().push(id.as_str().to_owned());
            let answer = self.answers.lock().unwrap().remove(0);
            answer.map(|seed| AgentKey::from_seed(&[seed; 32]))
        }
    }

    /// Runs the read inline and keeps its result for the test to hand back.
    #[derive(Default)]
    struct Inline {
        started: usize,
        results: Vec<Result<Box<AgentKey>, KeyError>>,
    }

    impl StartRead for Inline {
        fn start(&mut self, job: ReadJob) -> Result<(), NotStarted> {
            self.started += 1;
            self.results.push(job.run());
            Ok(())
        }
    }

    /// Holds the read without running it.
    #[derive(Default)]
    struct Holding {
        jobs: Vec<ReadJob>,
    }

    impl StartRead for Holding {
        fn start(&mut self, job: ReadJob) -> Result<(), NotStarted> {
            self.jobs.push(job);
            Ok(())
        }
    }

    struct Refusing;

    impl StartRead for Refusing {
        fn start(&mut self, _job: ReadJob) -> Result<(), NotStarted> {
            Err(NotStarted)
        }
    }

    /// What the stand-in saw on one connection.
    #[derive(Debug, PartialEq, Eq)]
    enum Seen {
        /// The connection ended before its first frame.
        Empty,
        /// A handshake: the hello's id, the prove's id.
        Handshake,
        /// Anything else.
        Other(String),
    }

    /// A stand-in that accepts `count` connections: one that ends before a frame is recorded
    /// as such; a hello is answered with a nonce and the proof with `approved`.
    fn stand_in(
        listener: UnixListener,
        count: usize,
    ) -> (mpsc::Receiver<Seen>, std::thread::JoinHandle<UnixListener>) {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            for _ in 0..count {
                let (stream, _) = listener.accept().unwrap();
                let _ = tx.send(serve(stream));
            }
            listener
        });
        (rx, handle)
    }

    fn serve(stream: UnixStream) -> Seen {
        // macOS refuses the option (EINVAL) on a socket whose peer has already closed it.
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return Seen::Empty;
        }
        let Ok(Frame::AgentRequest(hello)) =
            decode(Entry::AgentRequest, line.trim_end().as_bytes())
        else {
            return Seen::Other(line);
        };
        if !matches!(hello.call, AgentCall::Hello(_)) {
            return Seen::Other(line);
        }
        let answer = Frame::AgentResponse(AgentResponse::Hello {
            id: hello.id,
            result: AgentHelloResult {
                schema_version: PositiveCount::of(SCHEMA_VERSION),
                broker_nonce: Nonce::new("ab".repeat(32)).unwrap(),
            },
        });
        writer.write_all(answer.to_line().as_bytes()).unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let Ok(Frame::AgentRequest(prove)) =
            decode(Entry::AgentRequest, line.trim_end().as_bytes())
        else {
            return Seen::Other(line);
        };
        let answer = Frame::AgentResponse(AgentResponse::Prove {
            id: prove.id,
            result: AgentProveResult {
                enrollment: ProvedEnrollment::Approved,
                practice: false,
            },
        });
        writer.write_all(answer.to_line().as_bytes()).unwrap();
        // Wait until the bridge's side closes.
        let mut rest = Vec::new();
        let _ = reader.read_to_end(&mut rest);
        Seen::Handshake
    }

    fn id() -> Id {
        Id::new("agent-b10").unwrap()
    }

    fn done(dial: Dial) -> (ConnectOutcome, Option<Connection>) {
        match dial {
            Dial::Done(outcome, connection) => (outcome, connection),
            Dial::Later => panic!("expected an outcome now"),
        }
    }

    fn is_not_running(outcome: &ConnectOutcome) -> bool {
        matches!(
            outcome,
            ConnectOutcome::Refused { error, pairing_code: None, .. }
                if matches!(error.fault, AgentFault::BrokerNotRunning)
        )
    }

    // b10: with a listener in a scratch directory and a key store that records its calls: no
    // listener calls the store never and answers with no pairing code; a listener sees one
    // connection end before a frame, then the store is called once, then the handshake comes
    // on a second connection; a later connect calls the store not at all; a read that fails
    // keeps no key and the next connect reads again; a refusal answers KeyRefused for 60 s
    // with no connect; while a read runs a second connect starts none; a key that comes when
    // no call waits starts no connection.
    #[test]
    fn b10_dialer() {
        let _guard = cwd_lock();

        // No listener: the store is never called, and there is no pairing code.
        let mut scratch = Scratch::new("b10a");
        scratch.listener = None;
        let store = Recording::new(vec![]);
        let mut dialer = Dialer::new(id(), Ok(scratch.socket.clone()), store.clone(), true);
        let mut inline = Inline::default();
        let (outcome, connection) = done(dialer.connect(0, &mut inline));
        assert!(is_not_running(&outcome), "{outcome:?}");
        assert!(connection.is_none());
        assert_eq!((store.calls(), inline.started), (0, 0));
        // No socket path at all (no HOME): the same.
        let mut no_path = Dialer::new(id(), Err(SocketError::NoHome), store.clone(), true);
        assert!(is_not_running(&done(no_path.connect(0, &mut inline)).0));
        assert_eq!(store.calls(), 0);
        drop(scratch);

        // A listener: one connection ends before a frame, then the store is called once,
        // then the handshake comes on a second connection.
        let mut scratch = Scratch::new("b10b");
        let (seen, server) = stand_in(scratch.listener.take().unwrap(), 2);
        let store = Recording::new(vec![Ok(7)]);
        let mut dialer = Dialer::new(id(), Ok(scratch.socket.clone()), store.clone(), true);
        let mut inline = Inline::default();
        assert!(matches!(dialer.connect(0, &mut inline), Dial::Later));
        assert_eq!(seen.recv_timeout(Duration::from_secs(5)), Ok(Seen::Empty));
        assert_eq!(store.calls(), 1);
        assert!(dialer.is_reading() && !dialer.has_key());
        let result = inline.results.remove(0);
        assert!(dialer.key_read(result, 1).is_none());
        assert!(dialer.has_key() && !dialer.is_reading());
        // Nothing connected when the key came.
        assert!(seen.recv_timeout(Duration::from_millis(100)).is_err());
        let (outcome, connection) = done(dialer.connect(2, &mut inline));
        let code = AgentKey::from_seed(&[7; 32]).pairing_code();
        assert_eq!(
            outcome,
            ConnectOutcome::Approved {
                pairing_code: code,
                practice: false
            }
        );
        drop(connection);
        assert_eq!(
            seen.recv_timeout(Duration::from_secs(5)),
            Ok(Seen::Handshake)
        );
        let listener = server.join().unwrap();
        assert_eq!(store.calls(), 1);

        // A later connect calls the store not at all: the key is in memory.
        let (seen, server) = stand_in(listener, 1);
        let (outcome, connection) = done(dialer.connect(3, &mut inline));
        assert!(matches!(outcome, ConnectOutcome::Approved { .. }));
        drop(connection);
        assert_eq!(
            seen.recv_timeout(Duration::from_secs(5)),
            Ok(Seen::Handshake)
        );
        server.join().unwrap();
        assert_eq!((store.calls(), inline.started), (1, 1));
        drop(scratch);

        // A read that fails keeps no key, and the next connect reads again.
        let mut scratch = Scratch::new("b10c");
        let (seen, server) = stand_in(scratch.listener.take().unwrap(), 3);
        let store = Recording::new(vec![Err(KeyError::FileMode), Ok(3)]);
        let mut dialer = Dialer::new(id(), Ok(scratch.socket.clone()), store.clone(), true);
        let mut inline = Inline::default();
        assert!(matches!(dialer.connect(0, &mut inline), Dial::Later));
        let failed = dialer.key_read(inline.results.remove(0), 1).unwrap();
        assert_eq!(
            failed,
            ConnectOutcome::Fault {
                fault: BridgeFault::Key,
                pairing_code: None,
                reason: KeyError::FileMode.describe(),
            }
        );
        assert!(!dialer.has_key());
        assert!(matches!(dialer.connect(2, &mut inline), Dial::Later));
        assert_eq!(store.calls(), 2);
        assert!(dialer.key_read(inline.results.remove(0), 3).is_none());
        let (outcome, connection) = done(dialer.connect(4, &mut inline));
        assert!(matches!(outcome, ConnectOutcome::Approved { .. }));
        drop(connection);
        let saw: Vec<Seen> = (0..3)
            .map(|_| seen.recv_timeout(Duration::from_secs(5)).unwrap())
            .collect();
        assert_eq!(saw, vec![Seen::Empty, Seen::Empty, Seen::Handshake]);
        server.join().unwrap();
        drop(scratch);

        // A refusal answers KeyRefused for 60 s with no connect, then the next connect reads
        // again. A connection the dialer makes would be accepted here; none is.
        let mut scratch = Scratch::new("b10d");
        let listener = scratch.listener.take().unwrap();
        listener.set_nonblocking(true).unwrap();
        let store = Recording::new(vec![Err(KeyError::Refused { status: -128 }), Ok(4)]);
        let mut dialer = Dialer::new(id(), Ok(scratch.socket.clone()), store.clone(), true);
        let mut inline = Inline::default();
        assert!(matches!(dialer.connect(1_000, &mut inline), Dial::Later));
        assert!(listener.accept().is_ok());
        let refused = dialer.key_read(inline.results.remove(0), 1_000).unwrap();
        assert!(matches!(
            refused,
            ConnectOutcome::Fault { fault: BridgeFault::KeyRefused, ref reason, .. }
                if reason == "the keychain refused: the request was denied (status -128)"
        ));
        for now in [1_000, 30_000, 60_999] {
            let (outcome, _) = done(dialer.connect(now, &mut inline));
            assert!(matches!(
                outcome,
                ConnectOutcome::Fault {
                    fault: BridgeFault::KeyRefused,
                    pairing_code: None,
                    ..
                }
            ));
        }
        assert!(listener.accept().is_err(), "no connect while refused");
        assert_eq!((store.calls(), inline.started), (1, 1));
        assert!(matches!(dialer.connect(61_000, &mut inline), Dial::Later));
        assert!(listener.accept().is_ok());
        assert_eq!(store.calls(), 2);
        // A locked keychain is not remembered.
        let store = Recording::new(vec![Err(KeyError::Locked { status: -25308 })]);
        let mut locked = Dialer::new(id(), Ok(scratch.socket.clone()), store.clone(), true);
        assert!(matches!(locked.connect(0, &mut inline), Dial::Later));
        assert!(matches!(
            locked.key_read(inline.results.pop().unwrap(), 0),
            Some(ConnectOutcome::Fault {
                fault: BridgeFault::KeyLocked,
                ..
            })
        ));
        assert!(matches!(
            locked.connect(1, &mut Holding::default()),
            Dial::Later
        ));

        // While a read runs, a second connect starts none and connects nowhere.
        while listener.accept().is_ok() {}
        let store = Recording::new(vec![Ok(5)]);
        let mut dialer = Dialer::new(id(), Ok(scratch.socket.clone()), store.clone(), true);
        let mut holding = Holding::default();
        assert!(matches!(dialer.connect(0, &mut holding), Dial::Later));
        assert!(listener.accept().is_ok());
        assert!(matches!(dialer.connect(1, &mut holding), Dial::Later));
        assert!(matches!(dialer.connect(2, &mut holding), Dial::Later));
        assert!(listener.accept().is_err());
        assert_eq!(holding.jobs.len(), 1);
        assert_eq!(store.calls(), 0, "a held read opened nothing");
        let result = holding.jobs.remove(0).run();
        assert_eq!(store.calls(), 1);
        assert!(dialer.key_read(result, 3).is_none());
        // A key that comes when no call waits starts no connection: the dialer connected
        // nowhere, and a bridge whose link is connecting, with its only call answered
        // KeyWait at 20 s, asks for no connect when the key comes.
        assert!(listener.accept().is_err());
        let mut bridge = Bridge::new(Box::new(|| Some([1; 16])));
        let call = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "fabric_request_status", "arguments": {"request_id": "req-1"},
                "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
                          "io.modelcontextprotocol/clientCapabilities": {}}},
        });
        let asked = bridge.handle(Event::McpLine(call.to_string().into_bytes()), 0);
        assert!(asked.contains(&Effect::Connect));
        let expired = bridge.handle(Event::Tick, 20_000);
        assert!(expired.iter().any(|e| matches!(e, Effect::Stdout(_))));
        assert_eq!(bridge.calls_in_flight(), 0);
        assert!(
            bridge
                .handle(Event::KeyCame, 20_001)
                .iter()
                .all(|e| *e != Effect::Connect)
        );

        // A thread that cannot be started is the fault Key.
        let store = Recording::new(vec![]);
        let mut dialer = Dialer::new(id(), Ok(scratch.socket.clone()), store.clone(), true);
        let (outcome, _) = done(dialer.connect(0, &mut Refusing));
        assert!(matches!(
            outcome,
            ConnectOutcome::Fault {
                fault: BridgeFault::Key,
                ..
            }
        ));
        assert!(!dialer.is_reading());
        // With no key store on this system: broker_not_running after the first connect.
        let mut none = Dialer::new(
            id(),
            Ok(scratch.socket.clone()),
            Arc::new(KeySource::None),
            true,
        );
        let (outcome, _) = done(none.connect(0, &mut inline));
        assert!(matches!(
            outcome,
            ConnectOutcome::Refused { ref reason, .. } if reason == "no key store on this system"
        ));
        drop(scratch);
    }
}
