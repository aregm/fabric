//! The agent socket: the checks before connecting, the first connect, and the connection with
//! the handshake (W06 4.2, 4.4, 14.2). Unix only.

use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use fabric_desktop_contracts::error::{AgentError, AgentFault, UnsupportedSchemaVersion};
use fabric_desktop_contracts::scalar::{Count, Id, PairingCode, PositiveCount};
use fabric_desktop_contracts::{MAX_FRAME_BYTES, SCHEMA_VERSION};

use super::frames::{Line, LineReader};
use super::handshake::{self, HelloAnswer, ProveAnswer};
use super::key::AgentKey;
use crate::bridge::ConnectOutcome;
use crate::mcp::render::{BridgeFault, bridge_error};

pub use super::path::{INSTALLED_DATA_DIR, SOCKET_NAME, SocketError, installed_socket_path};

/// Connecting and the handshake together (W06 2.5).
pub const CONNECT_LIMIT: Duration = Duration::from_secs(5);

fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Makes the socket's directory the working directory, checks it and the socket in it, and
/// connects by the relative name (W06 4.2).
pub fn check_and_connect(path: &Path) -> Result<UnixStream, SocketError> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or(SocketError::NoName)?;
    let name = path.file_name().ok_or(SocketError::NoName)?;
    std::env::set_current_dir(dir).map_err(|_| SocketError::DirectoryMissing)?;
    let here = fs::symlink_metadata(".").map_err(|_| SocketError::DirectoryMissing)?;
    if !here.file_type().is_dir() {
        return Err(SocketError::NotDirectory);
    }
    if here.mode() & 0o7777 != 0o700 {
        return Err(SocketError::DirectoryMode);
    }
    if here.uid() != euid() {
        return Err(SocketError::DirectoryOwner);
    }
    let socket = fs::symlink_metadata(name).map_err(|_| SocketError::SocketMissing)?;
    if !socket.file_type().is_socket() {
        return Err(SocketError::NotSocket);
    }
    if socket.mode() & 0o7777 != 0o600 {
        return Err(SocketError::SocketMode);
    }
    if socket.uid() != euid() {
        return Err(SocketError::SocketOwner);
    }
    UnixStream::connect(name).map_err(|_| SocketError::Refused)
}

/// One write to the broker, a whole frame (W06 2.5).
pub const WRITE_LIMIT: Duration = Duration::from_secs(5);

/// How long one read waits while no deadline is set (W06 14.10, B16). On macOS a read that
/// waits can miss the end of the stream; it then wakes after this long at the latest, and the
/// next read gives the end.
pub const IDLE_READ_SLICE: Duration = Duration::from_secs(1);

/// The socket's read side, with an optional deadline. While the deadline is set, every read
/// gets only the time that is left of it, so a peer that sends a byte now and then cannot
/// stretch the limit; once it has passed, a read fails with `TimedOut`. With no deadline a
/// read waits as long as it takes, in slices of [`IDLE_READ_SLICE`], so no read ever waits
/// without a timeout armed (W06 14.10, B16). When the timeout cannot be set because the peer
/// has closed, a read still gives what the peer wrote and then the end (W06 14.9).
pub struct TimedReader {
    stream: UnixStream,
    deadline: Option<Instant>,
    slice: Duration,
}

impl TimedReader {
    #[must_use]
    pub fn new(stream: UnixStream, deadline: Option<Instant>) -> TimedReader {
        TimedReader {
            stream,
            deadline,
            slice: IDLE_READ_SLICE,
        }
    }

    /// Another slice for the reads without a deadline, so that a test need not wait a second.
    #[cfg(test)]
    fn with_slice(mut self, slice: Duration) -> TimedReader {
        self.slice = slice;
        self
    }

    /// Removes the deadline: reads then wait as long as it takes, in slices (W06 14.10, B16).
    pub fn clear_deadline(&mut self) {
        self.deadline = None;
    }

    /// One read that waits at most `limit`: the timeout is armed, then the socket is read. When
    /// the timeout cannot be armed (`EINVAL`), the read is made without waiting (W06 14.9, B15).
    fn read_within(&mut self, buf: &mut [u8], limit: Duration) -> io::Result<usize> {
        match self.stream.set_read_timeout(Some(limit)) {
            Ok(()) => self.stream.read(buf),
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => self.read_without_waiting(buf, e),
            Err(e) => Err(e),
        }
    }

    /// One read that does not wait, for a socket on which the timeout could not be armed
    /// (W06 14.9, B15). macOS refuses the read and the write timeout (`EINVAL`) once the peer
    /// has closed, and what the peer wrote before it closed is still there: this read gives
    /// those bytes and then the end. A read that would have to wait gets the error of arming,
    /// so no read waits without a timeout armed. The mode is the socket's, shared with the
    /// writer's handle, which another thread may use once the handshake is over. The option was
    /// seen refused in two states: the peer has closed, or the bridge itself has shut down both
    /// halves (W06 14.10). In both a write fails whatever the mode. If the mode cannot be set
    /// back, the read fails, what it read is lost, and the caller drops the connection.
    fn read_without_waiting(&mut self, buf: &mut [u8], cause: io::Error) -> io::Result<usize> {
        self.stream.set_nonblocking(true)?;
        let read = self.stream.read(buf);
        self.stream.set_nonblocking(false)?;
        match read {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(cause),
            read => read,
        }
    }
}

impl Read for TimedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(deadline) = self.deadline else {
            // No deadline: wait in slices, and read again when one has passed (W06 14.10, B16).
            loop {
                match self.read_within(buf, self.slice) {
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) => {}
                    read => return read,
                }
            }
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.read_within(buf, left)
    }
}

/// Writes `bytes` whole before `deadline`, re-arming the write timeout with the time left
/// before every write. A timeout, an error or a peer that takes nothing fails the write; the
/// caller then drops the connection, as a frame may be half written (W06 2.5).
pub fn write_before(stream: &mut UnixStream, bytes: &[u8], deadline: Instant) -> io::Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_write_timeout(Some(left))?;
        match stream.write(&bytes[written..]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => written += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// An approved connection: the reader, with whatever it has buffered, and the writer.
pub struct Connection {
    pub reader: LineReader<BufReader<TimedReader>>,
    pub writer: UnixStream,
}

/// Something of this user listened at the socket's path when the bridge connected (W06 14.1
/// B9). Only [`first_connect`] makes one; it cannot be copied, and opening a key store uses it
/// up.
#[derive(Debug)]
pub struct Listening {
    _private: (),
}

/// The first connect of 14.2 step 4: the checks of 4.2 and a connect, and the connection is
/// closed again without a frame.
pub fn first_connect(path: &Path) -> Result<Listening, SocketError> {
    let stream = check_and_connect(path)?;
    let _ = stream.shutdown(std::net::Shutdown::Both);
    drop(stream);
    Ok(Listening { _private: () })
}

fn not_running_with(code: &PairingCode, reason: &str) -> ConnectOutcome {
    ConnectOutcome::Refused {
        error: bridge_error(
            AgentFault::BrokerNotRunning,
            "Fabric Calendar is not running.",
        ),
        pairing_code: Some(code.clone()),
        reason: reason.to_owned(),
    }
}

fn fault(fault: BridgeFault, code: &PairingCode, reason: &str) -> ConnectOutcome {
    ConnectOutcome::Fault {
        fault,
        pairing_code: Some(code.clone()),
        reason: reason.to_owned(),
    }
}

fn refused(error: AgentError, code: &PairingCode, reason: &str) -> ConnectOutcome {
    ConnectOutcome::Refused {
        error,
        pairing_code: Some(code.clone()),
        reason: reason.to_owned(),
    }
}

/// How the handshake failed on the wire.
enum Wire {
    OutOfTime,
    Closed,
    Malformed,
}

/// A frame id of `prefix`, `-` and 32 hexadecimal digits, or `None` when the random source
/// fails.
fn frame_id(prefix: &str) -> Option<Id> {
    let random = crate::random_128()?;
    Id::new(format!("{prefix}-{}", crate::hex(&random))).ok()
}

/// The handshake connect of 14.2 step 5: the checks of 4.2 and the connect again,
/// `agent_hello` and `agent_prove`, all within [`CONNECT_LIMIT`] (W06 4.4, 14.1 B2). A release
/// build refuses `practice: true` (B3).
#[must_use]
pub fn handshake(
    path: &Path,
    enrollment: &Id,
    key: &AgentKey,
    debug_build: bool,
) -> (ConnectOutcome, Option<Connection>) {
    let deadline = Instant::now() + CONNECT_LIMIT;
    let code = key.pairing_code();
    // `connect` itself has no time limit. On Linux a listener with a full backlog can
    // block it; the product runs on macOS, where a full backlog refuses at once.
    let stream = match check_and_connect(path) {
        Ok(stream) => stream,
        Err(e) => return (not_running_with(&code, e.as_str()), None),
    };
    let Ok(mut writer) = stream.try_clone() else {
        return (
            not_running_with(&code, "the socket could not be shared"),
            None,
        );
    };
    let mut reader = LineReader::new(
        BufReader::new(TimedReader::new(stream, Some(deadline))),
        MAX_FRAME_BYTES,
    );
    let wire = |w: Wire, code: &PairingCode| match w {
        Wire::OutOfTime => not_running_with(code, "the handshake ran out of time"),
        Wire::Closed => not_running_with(code, "the connection closed during the handshake"),
        Wire::Malformed => fault(BridgeFault::HandshakeAnswer, code, handshake::MALFORMED),
    };
    let random_failed =
        |code: &PairingCode| fault(BridgeFault::RandomSource, code, "the random source failed");

    let Some(hello_id) = frame_id("hello") else {
        return (random_failed(&code), None);
    };
    let answer = exchange(
        &mut writer,
        &mut reader,
        &handshake::hello_line(&hello_id, enrollment, key),
        deadline,
    );
    let nonce = match answer.map(|bytes| handshake::read_hello_answer(&bytes, &hello_id)) {
        Err(w) => return (wire(w, &code), None),
        Ok(HelloAnswer::Malformed) => return (wire(Wire::Malformed, &code), None),
        Ok(HelloAnswer::SchemaVersion(received)) => {
            return (schema_version_error(received, &code), None);
        }
        Ok(HelloAnswer::Error(error)) => {
            return (refused(error, &code, "the broker refused the hello"), None);
        }
        Ok(HelloAnswer::Nonce(nonce)) => nonce,
    };

    let Some(prove_id) = frame_id("prove") else {
        return (random_failed(&code), None);
    };
    let signature = handshake::signature(key, enrollment, &nonce);
    let answer = exchange(
        &mut writer,
        &mut reader,
        &handshake::prove_line(&prove_id, signature),
        deadline,
    );
    match answer.map(|bytes| handshake::read_prove_answer(&bytes, &prove_id, debug_build)) {
        Err(w) => (wire(w, &code), None),
        Ok(ProveAnswer::Malformed) => (wire(Wire::Malformed, &code), None),
        Ok(ProveAnswer::Error(error)) => {
            (refused(error, &code, "the broker refused the proof"), None)
        }
        Ok(ProveAnswer::Pending { practice }) => {
            // The bridge closes the connection itself; the broker closes it too (B2).
            let _ = writer.shutdown(std::net::Shutdown::Both);
            (
                ConnectOutcome::Pending {
                    pairing_code: code,
                    practice,
                },
                None,
            )
        }
        Ok(ProveAnswer::Approved { practice }) => {
            reader.get_mut().get_mut().clear_deadline();
            (
                ConnectOutcome::Approved {
                    pairing_code: code,
                    practice,
                },
                Some(Connection { reader, writer }),
            )
        }
    }
}

fn schema_version_error(received: u64, code: &PairingCode) -> ConnectOutcome {
    match Count::new(received) {
        Ok(received_count) => refused(
            bridge_error(
                AgentFault::UnsupportedSchemaVersion(UnsupportedSchemaVersion {
                    received: received_count,
                    supported: PositiveCount::of(SCHEMA_VERSION),
                }),
                "The broker speaks another schema version.",
            ),
            code,
            "the broker's schema version differs",
        ),
        Err(_) => fault(BridgeFault::HandshakeAnswer, code, handshake::MALFORMED),
    }
}

/// Writes one handshake line and reads one answer line, both before the one `deadline`.
fn exchange(
    writer: &mut UnixStream,
    reader: &mut LineReader<BufReader<TimedReader>>,
    line: &str,
    deadline: Instant,
) -> Result<Vec<u8>, Wire> {
    let io_error = |e: io::Error| match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => Wire::OutOfTime,
        _ => Wire::Closed,
    };
    write_before(writer, line.as_bytes(), deadline).map_err(io_error)?;
    match reader.next_line().map_err(io_error)? {
        Line::Line(bytes) => Ok(bytes),
        Line::TooLong => Err(Wire::Malformed),
        Line::End => Err(Wire::Closed),
    }
}

/// What the unit tests of the socket, the dialer and the Keychain share: a listener in a
/// scratch directory, and the lock that keeps the tests that change the working directory
/// apart.
#[cfg(test)]
pub(crate) mod tests_support {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::{Mutex, MutexGuard};

    use super::{Listening, SOCKET_NAME, first_connect};

    /// The tests that change the working directory run one at a time.
    static CWD: Mutex<()> = Mutex::new(());

    /// Holds the working directory for one test.
    pub(crate) fn cwd_lock() -> MutexGuard<'static, ()> {
        CWD.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A scratch directory with `run/` (0700) and a listener at `run/agent.sock` (0600).
    pub(crate) struct Scratch {
        pub root: PathBuf,
        pub socket: PathBuf,
        pub listener: Option<UnixListener>,
    }

    impl Scratch {
        pub(crate) fn new(tag: &str) -> Scratch {
            let root = std::env::temp_dir().join(format!(
                "fmb-{tag}-{}",
                crate::hex(&crate::random_128().unwrap()[..4])
            ));
            let run = root.join("run");
            std::fs::create_dir_all(&run).unwrap();
            std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
            let socket = run.join(SOCKET_NAME);
            let listener = UnixListener::bind(&socket).unwrap();
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
            Scratch {
                root,
                socket,
                listener: Some(listener),
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            self.listener = None;
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A `Listening` from a real connect to a listener in a scratch directory, for the owner's
    /// test k06.
    #[cfg_attr(
        not(target_os = "macos"),
        allow(dead_code, reason = "only the macOS Keychain test uses it")
    )]
    pub(crate) fn listening_in_scratch(tag: &str) -> Listening {
        let _guard = cwd_lock();
        let scratch = Scratch::new(tag);
        first_connect(&scratch.socket).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    // The connect-and-handshake limit is one total: a peer that sends a byte now and then
    // does not stretch it (W06 2.5).
    #[test]
    fn handshake_read_deadline_is_total() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let drip = std::thread::spawn(move || {
            let mut theirs = theirs;
            for _ in 0..20 {
                if theirs.write_all(b"x").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let start = Instant::now();
        let deadline = start + Duration::from_millis(200);
        let mut reader = LineReader::new(
            BufReader::new(TimedReader::new(ours, Some(deadline))),
            MAX_FRAME_BYTES,
        );
        let error = reader.next_line().unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ));
        assert!(start.elapsed() < Duration::from_millis(800));
        drop(reader);
        drip.join().unwrap();
    }

    // macOS refuses the timeout (EINVAL) once the peer has closed; the reader must still give
    // what the peer wrote and then the end (W06 14.9, B15).
    #[test]
    fn s03_a_frame_before_a_close_is_read() {
        let start = Instant::now();
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(b"{\"id\":\"1\"}\n").unwrap();
        drop(theirs);
        let mut reader = LineReader::new(
            BufReader::new(TimedReader::new(ours, Some(Instant::now() + CONNECT_LIMIT))),
            MAX_FRAME_BYTES,
        );
        assert_eq!(
            reader.next_line().unwrap(),
            Line::Line(b"{\"id\":\"1\"}".to_vec())
        );
        assert_eq!(reader.next_line().unwrap(), Line::End);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    // A peer that closes without writing is the end, not an error (W06 14.9, B15).
    #[test]
    fn s04_a_close_with_no_frame_is_the_end() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        let mut timed = TimedReader::new(ours, Some(Instant::now() + CONNECT_LIMIT));
        let mut buf = [0u8; 16];
        assert_eq!(Read::read(&mut timed, &mut buf).unwrap(), 0);
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        let mut reader = LineReader::new(
            BufReader::new(TimedReader::new(ours, Some(Instant::now() + CONNECT_LIMIT))),
            MAX_FRAME_BYTES,
        );
        assert_eq!(reader.next_line().unwrap(), Line::End);
    }

    // s05 (W06 14.10, B16): once the deadline is cleared a read still has a timeout armed, so a read that misses the end of the stream wakes again.
    #[test]
    fn s05_a_read_without_a_deadline_has_a_timeout_armed() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let probe = ours.try_clone().unwrap();
        theirs.write_all(b"{\"id\":\"1\"}\n").unwrap();
        let mut timed = TimedReader::new(ours, Some(Instant::now() + CONNECT_LIMIT));
        timed.clear_deadline();
        let mut reader = LineReader::new(BufReader::new(timed), 1024);
        assert_eq!(
            reader.next_line().unwrap(),
            Line::Line(b"{\"id\":\"1\"}".to_vec())
        );
        assert_eq!(probe.read_timeout().unwrap(), Some(IDLE_READ_SLICE));
    }

    // s06 (W06 14.10, B16): a peer that is silent for several slices, writes half a line, is silent again and writes the rest; the read gives the whole line, and a slice that passes is never an error.
    #[test]
    fn s06_a_read_without_a_deadline_waits_across_slices() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let start = Instant::now();
        let peer = std::thread::spawn(move || {
            let mut theirs = theirs;
            std::thread::sleep(Duration::from_millis(200));
            theirs.write_all(b"{\"id\":").unwrap();
            std::thread::sleep(Duration::from_millis(200));
            theirs.write_all(b"\"1\"}\n").unwrap();
            std::thread::sleep(Duration::from_millis(100));
            drop(theirs);
        });
        let mut reader = LineReader::new(
            BufReader::new(TimedReader::new(ours, None).with_slice(Duration::from_millis(50))),
            1024,
        );
        assert_eq!(
            reader.next_line().unwrap(),
            Line::Line(b"{\"id\":\"1\"}".to_vec())
        );
        assert!(start.elapsed() >= Duration::from_millis(400));
        assert_eq!(reader.next_line().unwrap(), Line::End);
        assert!(start.elapsed() < Duration::from_secs(5));
        peer.join().unwrap();
    }

    // s07 (W06 14.10): a shutdown of both halves from our side, as the loop makes it when it drops a connection, ends our own waiting read; the peer, which reads with a timeout and reads again, reads the end.
    #[test]
    fn s07_ending_our_side_ends_a_waiting_read() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let writer = ours.try_clone().unwrap();
        let reading = std::thread::spawn(move || {
            let mut reader = LineReader::new(BufReader::new(TimedReader::new(ours, None)), 1024);
            reader.next_line()
        });
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        let _ = writer.shutdown(std::net::Shutdown::Both);
        assert_eq!(reading.join().unwrap().unwrap(), Line::End);
        assert!(start.elapsed() < Duration::from_secs(4));
        let _ = theirs.set_read_timeout(Some(Duration::from_millis(200)));
        let mut buf = [0u8; 16];
        let begun = Instant::now();
        let read = loop {
            match theirs.read(&mut buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) && begun.elapsed() < Duration::from_secs(5) => {}
                read => break read,
            }
        };
        assert_eq!(read.ok(), Some(0));
    }

    // s08 (W06 14.10, B16; 14.9, B15): a peer writes one line and closes; a reader without a deadline gives the line and then the end, although no timeout can be armed on that socket.
    #[test]
    fn s08_a_close_is_read_without_a_deadline() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(b"{\"id\":\"1\"}\n").unwrap();
        drop(theirs);
        let start = Instant::now();
        let mut reader = LineReader::new(BufReader::new(TimedReader::new(ours, None)), 1024);
        assert_eq!(
            reader.next_line().unwrap(),
            Line::Line(b"{\"id\":\"1\"}".to_vec())
        );
        assert_eq!(reader.next_line().unwrap(), Line::End);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    // One write to the broker is bounded: a peer that does not read fails it in time.
    #[test]
    fn write_is_bounded() {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        let start = Instant::now();
        let big = vec![b'x'; 8 * 1024 * 1024];
        let result = write_before(&mut ours, &big, start + Duration::from_millis(200));
        assert!(result.is_err());
        assert!(start.elapsed() < Duration::from_millis(1500));
        drop(theirs);
        let mut ok_pair = UnixStream::pair().unwrap();
        assert!(write_before(&mut ok_pair.0, b"line\n", Instant::now() + WRITE_LIMIT).is_ok());
        let mut got = [0u8; 5];
        ok_pair.1.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"line\n");
    }

    // s02: a directory not 0700, a socket not 0600, a link in place of the socket and a plain
    // file in its place are refused.
    #[test]
    fn s02_checks() {
        let _guard = tests_support::cwd_lock();
        let before = std::env::current_dir().ok();
        let root = std::env::temp_dir().join(format!(
            "fmb-s02-{}",
            crate::hex(&crate::random_128().unwrap()[..4])
        ));
        let run = root.join("run");
        fs::create_dir_all(&run).unwrap();
        let mode =
            |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        mode(&run, 0o700);
        // Bind by the relative name, as the broker is asked to (LR-B2).
        std::env::set_current_dir(&run).unwrap();
        let listener = UnixListener::bind(SOCKET_NAME).unwrap();
        let socket = run.join(SOCKET_NAME);
        mode(&socket, 0o600);

        assert!(check_and_connect(&socket).is_ok());
        assert_eq!(
            std::env::current_dir().unwrap().canonicalize().unwrap(),
            run.canonicalize().unwrap()
        );

        mode(&run, 0o755);
        assert_eq!(
            check_and_connect(&socket).err(),
            Some(SocketError::DirectoryMode)
        );
        mode(&run, 0o700);

        mode(&socket, 0o666);
        assert_eq!(
            check_and_connect(&socket).err(),
            Some(SocketError::SocketMode)
        );
        mode(&socket, 0o600);

        // A link in place of the socket, pointing at a real socket elsewhere.
        let elsewhere = root.join("real.sock");
        fs::rename(&socket, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &socket).unwrap();
        assert_eq!(
            check_and_connect(&socket).err(),
            Some(SocketError::NotSocket)
        );
        fs::remove_file(&socket).unwrap();

        fs::write(&socket, b"").unwrap();
        mode(&socket, 0o600);
        assert_eq!(
            check_and_connect(&socket).err(),
            Some(SocketError::NotSocket)
        );
        fs::remove_file(&socket).unwrap();

        assert_eq!(
            check_and_connect(&socket).err(),
            Some(SocketError::SocketMissing)
        );
        assert_eq!(
            check_and_connect(&root.join("nowhere").join(SOCKET_NAME)).err(),
            Some(SocketError::DirectoryMissing)
        );

        drop(listener);
        if let Some(before) = before {
            let _ = std::env::set_current_dir(before);
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
