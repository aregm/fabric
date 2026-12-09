//! The `fabric-mcp-bridge` executable: the arguments, the threads and the loop (W06 2.3).
//!
//! A wrong command line is exit 64 before stdin is read. Serving, a thread reads stdin as
//! bounded lines, a thread per connection reads the broker's frames, and one loop owns the
//! `Bridge` and does all writing. End of input is exit 0; a panic prints one fixed line and is
//! exit 70 (W06 2.4). stdout carries only JSON-RPC lines; stderr only fixed words, ids, tool
//! names, state names, error codes and status numbers (A25). The key store is opened on a
//! thread of its own, and only after a connect showed a listener (W06 14.1 B9, B11).

use std::collections::VecDeque;
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use fabric_desktop_contracts::scalar::Id;
use fabric_mcp_bridge::bridge::{Bridge, Effect, Event};
use fabric_mcp_bridge::broker::frames::{Line, LineReader};
use fabric_mcp_bridge::broker::path::installed_socket_path;
use fabric_mcp_bridge::cli::{self, Command, Seams};
use fabric_mcp_bridge::config_text::{self, DebugPaths, PathRule};
use fabric_mcp_bridge::{NAME, VERSION};

/// The longest line accepted from the client (W06 2.5).
const MAX_CLIENT_LINE: usize = 2 * 1024 * 1024;
/// The exit code after a panic (`EX_SOFTWARE`).
const EXIT_PANIC: i32 = 70;
/// The exit code of `code` and `config` when they cannot answer.
const EXIT_FAILED: u8 = 1;

/// What the threads send the loop.
enum Input {
    Client(Line),
    ClientFailed,
    #[cfg(unix)]
    Broker {
        generation: u64,
        line: Option<Line>,
    },
    /// The result of a read of the key (W06 14.2 step 4).
    #[cfg(unix)]
    Key(
        Result<
            Box<fabric_mcp_bridge::broker::key::AgentKey>,
            fabric_mcp_bridge::broker::key::KeyError,
        >,
    ),
}

/// The bound of the loop's input channel: a reader thread waits rather than queue without
/// limit.
const QUEUED_INPUTS: usize = 16;

/// Writes `text` to stdout; a closed stdout is exit 1, never a panic.
fn print_out(text: &str) -> ExitCode {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(EXIT_FAILED),
    }
}

fn log(text: &str) {
    let _ = writeln!(io::stderr(), "{NAME}: {text}");
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|_| {
        let _ = writeln!(io::stderr(), "{NAME}: internal fault");
        std::process::exit(EXIT_PANIC);
    }));
    let installed = installed_socket_path(std::env::var_os("HOME").as_deref()).ok();
    let command = match cli::parse(
        std::env::args_os().skip(1),
        cfg!(debug_assertions),
        installed.as_deref(),
    ) {
        Ok(command) => command,
        Err(error) => {
            log(error.as_str());
            let _ = writeln!(io::stderr(), "{}", cli::USAGE);
            return ExitCode::from(error.exit_code());
        }
    };
    // The installed-socket check of B6 again, after links and `..` are resolved.
    if cli::key_dir_reaches_installed(&command, installed.as_deref()) {
        let error = cli::CliError::KeyDirInstalled;
        log(error.as_str());
        let _ = writeln!(io::stderr(), "{}", cli::USAGE);
        return ExitCode::from(error.exit_code());
    }
    match command {
        Command::Version => print_out(&format!("{NAME} {VERSION}\n")),
        Command::Code {
            enrollment,
            socket,
            key_dir,
        } => print_code(&enrollment, socket, key_dir),
        Command::Config {
            client,
            enrollment,
            seams,
        } => print_config(client, &enrollment, seams.as_ref()),
        Command::Serve { enrollment, seams } => serve(enrollment, seams),
    }
}

/// `code` (W06 5.3, 14.1 B12). With `--key-dir` it reads the key file and uses no socket.
/// Without it, it first connects to the socket and closes that connection without a frame;
/// when nothing listens it prints one line to stderr and no code. Only then is the Keychain
/// store opened.
#[cfg(unix)]
fn print_code(
    enrollment: &Id,
    socket: Option<std::path::PathBuf>,
    key_dir: Option<std::path::PathBuf>,
) -> ExitCode {
    use fabric_mcp_bridge::broker::key::file::FileKeyStore;
    use fabric_mcp_bridge::broker::socket::first_connect;
    let result = match key_dir {
        Some(dir) => FileKeyStore::new(dir).load_or_create(enrollment),
        None => {
            let path = match socket
                .ok_or(())
                .or_else(|()| installed_socket_path(std::env::var_os("HOME").as_deref()))
            {
                Ok(path) => path,
                Err(e) => {
                    log(&format!("Fabric Calendar is not running: {}", e.as_str()));
                    return ExitCode::from(EXIT_FAILED);
                }
            };
            let listening = match first_connect(&path) {
                Ok(listening) => listening,
                Err(e) => {
                    log(&format!("Fabric Calendar is not running: {}", e.as_str()));
                    return ExitCode::from(EXIT_FAILED);
                }
            };
            keychain_key(enrollment, listening)
        }
    };
    match result {
        Ok(key) => print_out(&format!("{}\n", key.pairing_code().as_str())),
        Err(e) => {
            log(&e.describe());
            ExitCode::from(EXIT_FAILED)
        }
    }
}

#[cfg(target_os = "macos")]
fn keychain_key(
    enrollment: &Id,
    listening: fabric_mcp_bridge::broker::socket::Listening,
) -> Result<Box<fabric_mcp_bridge::broker::key::AgentKey>, fabric_mcp_bridge::broker::key::KeyError>
{
    use fabric_mcp_bridge::broker::keychain::{service, system::KeychainStore};
    KeychainStore::new(listening, service(cfg!(debug_assertions))).load_or_create(enrollment)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn keychain_key(
    _enrollment: &Id,
    listening: fabric_mcp_bridge::broker::socket::Listening,
) -> Result<Box<fabric_mcp_bridge::broker::key::AgentKey>, fabric_mcp_bridge::broker::key::KeyError>
{
    let _used = listening;
    Err(fabric_mcp_bridge::broker::key::KeyError::NoStore)
}

#[cfg(not(unix))]
fn print_code(
    _enrollment: &Id,
    _socket: Option<std::path::PathBuf>,
    _key_dir: Option<std::path::PathBuf>,
) -> ExitCode {
    log("no key store on this system");
    ExitCode::from(EXIT_FAILED)
}

fn print_config(client: config_text::Client, enrollment: &Id, seams: Option<&Seams>) -> ExitCode {
    let Some(bridge_path) = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
    else {
        log("the bridge's own path cannot be read as UTF-8");
        return ExitCode::from(EXIT_FAILED);
    };
    let extras = match seams {
        None => None,
        Some(s) => {
            let key_dir = s.key_dir.as_ref().map(|k| k.to_str());
            match (s.socket.to_str(), key_dir) {
                (Some(socket), None | Some(Some(_))) => Some(DebugPaths {
                    socket: socket.to_owned(),
                    key_dir: key_dir.flatten().map(str::to_owned),
                }),
                _ => {
                    log("--socket or --key-dir is not UTF-8");
                    return ExitCode::from(EXIT_FAILED);
                }
            }
        }
    };
    let rule = PathRule {
        debug_build: cfg!(debug_assertions),
        home: std::env::var("HOME").ok(),
    };
    match config_text::config_text(client, &bridge_path, enrollment, extras.as_ref(), &rule) {
        Ok(text) => print_out(&text),
        Err(e) => {
            log(e.as_str());
            ExitCode::from(EXIT_FAILED)
        }
    }
}

fn spawn_stdin(events: SyncSender<Input>) {
    thread::spawn(move || {
        let mut reader = LineReader::new(io::stdin().lock(), MAX_CLIENT_LINE);
        loop {
            let input = match reader.next_line() {
                Ok(line) => Input::Client(line),
                Err(_) => Input::ClientFailed,
            };
            let last = matches!(input, Input::Client(Line::End) | Input::ClientFailed);
            if events.send(input).is_err() || last {
                return;
            }
        }
    });
}

fn millis(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The connection to the broker, as the loop holds it.
#[cfg(unix)]
mod net {
    use std::io::BufReader;
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::mpsc::SyncSender;
    use std::thread;
    use std::time::Instant;

    use fabric_desktop_contracts::scalar::Id;
    use fabric_mcp_bridge::bridge::{ConnectOutcome, Event};
    use fabric_mcp_bridge::broker::dialer::{
        Dial, Dialer, KeySource, NotStarted, ReadJob, StartRead,
    };
    use fabric_mcp_bridge::broker::frames::{Line, LineReader};
    use fabric_mcp_bridge::broker::key::{AgentKey, KeyError};
    use fabric_mcp_bridge::broker::path::installed_socket_path;
    use fabric_mcp_bridge::broker::socket::{TimedReader, WRITE_LIMIT, write_before};
    use fabric_mcp_bridge::cli::Seams;

    use super::Input;

    pub struct Net {
        dialer: Dialer,
        writer: Option<UnixStream>,
        generation: u64,
        current: Option<u64>,
    }

    /// The key store of this system without `--key-dir` (W06 14.1 B7).
    fn system_keys() -> KeySource {
        #[cfg(target_os = "macos")]
        {
            KeySource::Keychain {
                service: fabric_mcp_bridge::broker::keychain::service(cfg!(debug_assertions)),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            KeySource::None
        }
    }

    /// Runs a read of the key on a thread of its own and hands its result to the loop
    /// (W06 14.1 B11).
    struct OnThread {
        events: SyncSender<Input>,
    }

    impl StartRead for OnThread {
        fn start(&mut self, job: ReadJob) -> Result<(), NotStarted> {
            let events = self.events.clone();
            thread::Builder::new()
                .name("key".to_owned())
                .spawn(move || {
                    let _ = events.send(Input::Key(job.run()));
                })
                .map(|_| ())
                .map_err(|_| NotStarted)
        }
    }

    impl Net {
        pub fn new(enrollment: Id, seams: Option<Seams>) -> Net {
            let (socket, keys) = match seams {
                Some(Seams {
                    socket,
                    key_dir: Some(dir),
                }) => (Ok(socket), KeySource::Dir(dir)),
                Some(Seams {
                    socket,
                    key_dir: None,
                }) => (Ok(socket), system_keys()),
                None => (
                    installed_socket_path(std::env::var_os("HOME").as_deref()),
                    system_keys(),
                ),
            };
            Net {
                dialer: Dialer::new(enrollment, socket, Arc::new(keys), cfg!(debug_assertions)),
                writer: None,
                generation: 0,
                current: None,
            }
        }

        /// The next step of W06 14.2; `None` when a read of the key was started or runs.
        pub fn connect(
            &mut self,
            events: &SyncSender<Input>,
            now_ms: u64,
        ) -> Option<ConnectOutcome> {
            self.close();
            let mut start = OnThread {
                events: events.clone(),
            };
            match self.dialer.connect(now_ms, &mut start) {
                Dial::Later => None,
                Dial::Done(outcome, connection) => {
                    if let Some(connection) = connection {
                        self.generation += 1;
                        let generation = self.generation;
                        self.current = Some(generation);
                        self.writer = Some(connection.writer);
                        spawn_reader(connection.reader, generation, events.clone());
                    }
                    Some(outcome)
                }
            }
        }

        /// The result of a read of the key, as the bridge's event.
        pub fn key_read(&mut self, result: Result<Box<AgentKey>, KeyError>, now_ms: u64) -> Event {
            match self.dialer.key_read(result, now_ms) {
                None => Event::KeyCame,
                Some(outcome) => Event::Connected(outcome),
            }
        }

        /// Writes a whole frame line within [`WRITE_LIMIT`]; false when it did not finish or
        /// the connection is gone, and the connection is then closed (W06 2.5).
        pub fn send(&mut self, line: &str) -> bool {
            let deadline = Instant::now() + WRITE_LIMIT;
            let sent = self
                .writer
                .as_mut()
                .is_some_and(|w| write_before(w, line.as_bytes(), deadline).is_ok());
            if !sent {
                self.close();
            }
            sent
        }

        /// Ends the connection. The reader thread still holds its handle, so the descriptor
        /// closes only when that thread ends: when its read has returned, within about a
        /// second (W06 14.10, B16), and it has handed what it read to the loop. A broker that
        /// waits in a read can miss this shutdown; no close was seen missed.
        pub fn close(&mut self) {
            if let Some(writer) = self.writer.take() {
                let _ = writer.shutdown(Shutdown::Both);
            }
            self.current = None;
        }

        pub fn is_current(&self, generation: u64) -> bool {
            self.current == Some(generation)
        }
    }

    fn spawn_reader(
        mut reader: LineReader<BufReader<TimedReader>>,
        generation: u64,
        events: SyncSender<Input>,
    ) {
        thread::spawn(move || {
            loop {
                let line = reader.next_line().ok();
                let last = !matches!(line, Some(Line::Line(_)));
                let line = match line {
                    Some(Line::End) => None,
                    other => other,
                };
                if events.send(Input::Broker { generation, line }).is_err() || last {
                    return;
                }
            }
        });
    }
}

#[cfg(not(unix))]
mod net {
    use std::sync::mpsc::SyncSender;

    use fabric_desktop_contracts::scalar::Id;
    use fabric_mcp_bridge::bridge::{ConnectOutcome, not_running};
    use fabric_mcp_bridge::cli::Seams;

    use super::Input;

    pub struct Net;

    impl Net {
        pub fn new(_enrollment: Id, _seams: Option<Seams>) -> Net {
            Net
        }

        pub fn connect(
            &mut self,
            _events: &SyncSender<Input>,
            _now_ms: u64,
        ) -> Option<ConnectOutcome> {
            Some(not_running("not supported on this system"))
        }

        pub fn send(&mut self, _line: &str) -> bool {
            false
        }

        pub fn close(&mut self) {}
    }
}

fn serve(enrollment: Id, seams: Option<Seams>) -> ExitCode {
    let (sender, inputs) = mpsc::sync_channel(QUEUED_INPUTS);
    spawn_stdin(sender.clone());
    let mut net = net::Net::new(enrollment, seams);
    let start = Instant::now();
    let mut bridge = Bridge::new(Box::new(fabric_mcp_bridge::random_128));
    let mut stdout = io::stdout().lock();
    loop {
        let now = millis(start);
        let received = match bridge.next_deadline() {
            Some(due) if due <= now => Err(RecvTimeoutError::Timeout),
            Some(due) => inputs.recv_timeout(Duration::from_millis(due - now)),
            None => inputs.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let event = match received {
            Err(RecvTimeoutError::Timeout) => Event::Tick,
            Err(RecvTimeoutError::Disconnected) => return ExitCode::SUCCESS,
            Ok(Input::Client(Line::Line(bytes))) => Event::McpLine(bytes),
            Ok(Input::Client(Line::TooLong)) => Event::McpLineTooLong,
            // End of input, or stdin can no longer be read: the client is gone (W06 2.3).
            Ok(Input::Client(Line::End) | Input::ClientFailed) => return ExitCode::SUCCESS,
            #[cfg(unix)]
            // The time after the receive, which can block for minutes: a refusal is
            // remembered for 60 s from when it came (W06 14.1 B10).
            Ok(Input::Key(result)) => net.key_read(result, millis(start)),
            #[cfg(unix)]
            Ok(Input::Broker { generation, line }) => {
                if !net.is_current(generation) {
                    continue;
                }
                match line {
                    Some(Line::Line(bytes)) => Event::BrokerFrame(bytes),
                    Some(Line::TooLong) => Event::BrokerFrameTooLong,
                    Some(Line::End) | None => {
                        net.close();
                        Event::BrokerClosed
                    }
                }
            }
        };
        let mut queue = VecDeque::from([event]);
        while let Some(event) = queue.pop_front() {
            for effect in bridge.handle(event, millis(start)) {
                match effect {
                    Effect::Stdout(line) => {
                        let written = writeln!(stdout, "{line}").and_then(|()| stdout.flush());
                        if written.is_err() {
                            // stdout is closed: the client is gone.
                            return ExitCode::SUCCESS;
                        }
                    }
                    Effect::SendFrame(line) => {
                        if !net.send(&line) {
                            queue.push_back(Event::BrokerWriteFailed);
                        }
                    }
                    Effect::Connect => {
                        if let Some(outcome) = net.connect(&sender, millis(start)) {
                            queue.push_back(Event::Connected(outcome));
                        }
                    }
                    Effect::Close => net.close(),
                    Effect::Log(line) => {
                        let _ = writeln!(io::stderr(), "{line}");
                    }
                }
            }
        }
    }
}
