//! The agent channel's listener (C.9), compiled for unix only: the socket `run/agent.sock`
//! under the data directory and its checks at bind, the thread that accepts connections, and
//! one reader and one writer thread for each connection.
//!
//! Every stream is checked before any of its bytes are read. The accept thread compares the
//! peer's user id with this process's effective user id, never reading the peer's process id
//! (R6-33), and keeps at most [`MAX_AGENT_CONNECTIONS`] connections open and at most
//! [`MAX_HANDSHAKES`] in a handshake. A reader gives its connection [`HANDSHAKE_MS`] in all from
//! the accept until the connection is proven, and never waits in one read longer than
//! [`READ_POLL_MS`]. A writer gives each frame [`AGENT_WRITE_TIMEOUT_MS`] in all, and holds a
//! bounded queue. Every stream the listener ends is shut down write half first, then in both
//! directions. A peer that waits in a blocking read with no timeout sees the end once the last
//! descriptor of the stream is closed: each thread of the listener lets go of the stream when
//! its own work ends, and the caller drops the connection's [`AgentWriter`] at its closing.
//!
//! The listener tells its caller what happens through [`AgentEvent`]s, sent on a channel the
//! caller passes, and through the counts in [`Counters`]. Only the caller lowers the counts of
//! open connections and of connections in a handshake (CD17), except that the accept thread
//! undoes its own increment when it cannot start a reader. Nothing it learns of a connection is
//! written to the error output (R6-65): the output gets one fixed line when the bind has a
//! problem, one when the bridge's key directory cannot be used, one line each time the accept
//! loop starts or stops failing, and one, once for the process, when the write deadline's
//! watcher cannot be started (R6-82).

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, Metadata, Permissions};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fabric_broker_core::ports::{ConnectionId, HandshakeFailure};
use fabric_broker_core::{HANDSHAKE_MS, MAX_HANDSHAKES, MAX_HELD_PER_CONNECTION};
use fabric_desktop_contracts::common::MAX_FRAME_BYTES;
use fabric_desktop_contracts::owner::AgentChannelProblem;

use crate::reader::{Line, LineReader};
use crate::shell::agent_socket;

/// The most agent connections open at once (OP9).
pub const MAX_AGENT_CONNECTIONS: usize = 32;

/// The first connection id the listener gives. The ids below it belong to the built-in agent of
/// a debug build, which keeps `ConnectionId(1)` (CD24).
pub const FIRST_LISTENER_CONNECTION: u64 = 1 << 32;

/// How long the accept thread sleeps after an accept error, such as too many open files.
pub const ACCEPT_RETRY_MS: u64 = 100;

/// The longest socket path in bytes that the system binds: one less than the size of
/// `sun_path`, which is 108 bytes on Linux.
#[cfg(target_os = "linux")]
pub const SUN_PATH_MAX: usize = 107;

/// The longest socket path in bytes that the system binds: one less than the size of
/// `sun_path`, which is 104 bytes on macOS and the BSDs.
#[cfg(not(target_os = "linux"))]
pub const SUN_PATH_MAX: usize = 103;

/// The most frames a connection's writer queue holds: the answers a connection may have held
/// and what its handshake needs. Its channel holds one more, so a close always fits.
pub const WRITER_QUEUE_FRAMES: usize = MAX_HELD_PER_CONNECTION + 16;

/// The most bytes a connection's writer queue holds.
pub const WRITER_QUEUE_BYTES: usize = 4 * MAX_FRAME_BYTES;

/// The longest a reader waits in one read, in milliseconds. On macOS a read that waits with no
/// timeout can miss the end of a stream whose peer shut down both directions and kept its
/// descriptor, and wait for ever; a read that ends at this timeout reads again and finds the end.
pub const READ_POLL_MS: u64 = 1_000;

/// How long a writer has to write one frame, in all. Once its connection is closed, the frames
/// still queued get this time in all.
pub const AGENT_WRITE_TIMEOUT_MS: u64 = 5_000;

/// Where the listener writes its few lines for the person: the line, without a line feed.
pub type ErrorOutput = Arc<dyn Fn(&str) + Send + Sync>;

/// The process's standard error output, each line under the broker's name.
#[must_use]
pub fn standard_error() -> ErrorOutput {
    Arc::new(|line: &str| eprintln!("fabric-broker: {line}"))
}

/// What the listener's threads tell the caller. About one connection, in this order: one
/// opening, then lines and oversized lines, then one closing. Every connection that was
/// accepted gets its opening and its closing, also when its reader panics. About the listener:
/// the end of the accept thread, at most once.
#[derive(Debug)]
pub enum AgentEvent {
    /// The connection was accepted. `writer` is `None` when its writer thread could not be
    /// started; the closing then follows at once.
    Opened {
        /// The connection.
        connection: ConnectionId,
        /// The connection's writer.
        writer: Option<AgentWriter>,
    },
    /// One line, without its line feed, of at most `MAX_FRAME_BYTES`.
    Line {
        /// The connection.
        connection: ConnectionId,
        /// The line's bytes.
        line: Vec<u8>,
    },
    /// A line longer than `MAX_FRAME_BYTES`; the rest of it was skipped.
    Oversized {
        /// The connection.
        connection: ConnectionId,
    },
    /// The connection ended: the peer closed it, its handshake deadline passed, its writer shut
    /// it down, or reading failed. The stream is shut down write half first, then in both
    /// directions. The caller drops the connection's [`AgentWriter`] at this event; once its
    /// writer thread and its reader thread end, the listener holds no descriptor of the stream.
    Closed {
        /// The connection.
        connection: ConnectionId,
    },
    /// The accept thread ended, which only a panic makes it do: nothing is accepted from now
    /// on, and [`AgentListener::accept_ended`] holds. It is sent without waiting, so it is
    /// missing when the caller's channel was full. It wakes a caller that waits with nothing
    /// due; a caller that must not miss the end also looks at
    /// [`AgentListener::accept_ended`] before it waits.
    AcceptEnded,
}

/// A problem that keeps the socket from being bound, with the path it concerns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindProblem {
    /// Which of the six problems.
    pub problem: AgentChannelProblem,
    /// The path whose check failed.
    pub path: PathBuf,
}

impl BindProblem {
    /// The one fixed line that says the agent channel is not listening, and names the
    /// problem, its check and its path.
    #[must_use]
    pub fn line(&self) -> String {
        format!("the agent channel is not listening {}", self.detail())
    }

    /// The problem's name, its check and its path: `(name): check: path`.
    fn detail(&self) -> String {
        format!(
            "({}): {}: {}",
            problem_name(self.problem),
            problem_text(self.problem),
            self.path.display()
        )
    }
}

/// The problem's name in `health.agent_channel_problem`.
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

/// What the check that failed found.
fn problem_text(problem: AgentChannelProblem) -> &'static str {
    match problem {
        AgentChannelProblem::PathTooLong => "the socket's path is longer than the system binds",
        AgentChannelProblem::RunDirUnsafe => {
            "the directory is a link or not a directory, or its mode is not 0700"
        }
        AgentChannelProblem::RunDirOwner => "the directory belongs to another user",
        AgentChannelProblem::StaleNotSocket => {
            "the file at the socket's path is not a socket of this user, so it was left"
        }
        AgentChannelProblem::SocketMode => "the bound socket is not a 0600 socket of this user",
        AgentChannelProblem::BindFailed => "the socket could not be made, bound or served",
    }
}

/// Whether a socket path of this length can be bound.
#[must_use]
pub fn path_fits(path: &Path) -> bool {
    path.as_os_str().as_bytes().len() <= SUN_PATH_MAX
}

/// The user id of the peer of `stream`, read with `getpeereid`. The peer's process id is never
/// read (R6-33).
///
/// # Errors
///
/// The system's error when the id cannot be read.
#[cfg(target_os = "macos")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    nix::unistd::getpeereid(stream)
        .map(|(uid, _)| uid.as_raw())
        .map_err(io::Error::from)
}

/// The user id of the peer of `stream`, read from `SO_PEERCRED`. Of the credentials only the
/// user id is used (R6-33).
///
/// # Errors
///
/// The system's error when the id cannot be read.
#[cfg(target_os = "linux")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::PeerCredentials)
        .map(|credentials| credentials.uid())
        .map_err(io::Error::from)
}

/// The user id of the peer of `stream`: this code reads no user id on this system, so every
/// peer is refused as a peer of another user. Only macOS and Linux read it (R6-79).
///
/// # Errors
///
/// Always.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let _ = stream;
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "the peer's user id cannot be read on this system",
    ))
}

/// This process's effective user id.
#[must_use]
pub fn own_euid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// The counts the listener keeps for its caller.
///
/// The accept thread raises the open connections and the connections in a handshake for each
/// connection it accepts; the caller lowers them ([`Counters::left_handshake`],
/// [`Counters::closed`]). The refusals are counted by the accept thread and the readers and
/// taken by the caller ([`Counters::take_refusals`]).
#[derive(Debug, Default)]
pub struct Counters {
    open: AtomicUsize,
    in_handshake: AtomicUsize,
    peer_user: AtomicU64,
    too_many: AtomicU64,
    timed_out: AtomicU64,
}

impl Counters {
    /// The connections open.
    #[must_use]
    pub fn open(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }

    /// The connections in a handshake.
    #[must_use]
    pub fn in_handshake(&self) -> usize {
        self.in_handshake.load(Ordering::SeqCst)
    }

    /// A connection left its handshake. The caller calls it once for a connection, and never
    /// for one it already counted as closed in a handshake.
    pub fn left_handshake(&self) {
        lower(&self.in_handshake);
    }

    /// A connection closed; `in_handshake` says whether it was still in its handshake. The
    /// caller calls it once for a connection, at its closing.
    pub fn closed(&self, in_handshake: bool) {
        lower(&self.open);
        if in_handshake {
            lower(&self.in_handshake);
        }
    }

    /// The refusals counted since the last call, by cause, each at most `u32::MAX`, and only
    /// the causes with a count; the counts start again from zero.
    #[must_use]
    pub fn take_refusals(&self) -> Vec<(HandshakeFailure, u32)> {
        [
            (HandshakeFailure::PeerUser, &self.peer_user),
            (HandshakeFailure::TooMany, &self.too_many),
            (HandshakeFailure::TimedOut, &self.timed_out),
        ]
        .into_iter()
        .filter_map(|(cause, count)| {
            let count = count.swap(0, Ordering::SeqCst);
            (count > 0).then(|| (cause, u32::try_from(count).unwrap_or(u32::MAX)))
        })
        .collect()
    }

    /// Counts one refusal at accept: a peer of another user, or one connection too many.
    fn refused(&self, cause: HandshakeFailure) {
        let count = if cause == HandshakeFailure::PeerUser {
            &self.peer_user
        } else {
            &self.too_many
        };
        count.fetch_add(1, Ordering::SeqCst);
    }

    /// A connection was accepted: it is open and in its handshake.
    fn entered(&self) {
        self.open.fetch_add(1, Ordering::SeqCst);
        self.in_handshake.fetch_add(1, Ordering::SeqCst);
    }
}

/// Lowers a count by one; a count at zero stays at zero.
fn lower(count: &AtomicUsize) {
    let _ = count.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
}

/// Whether the accept thread takes a stream (C.9.2), in this order: the peer's user id must be
/// read and equal `euid`, otherwise the peer counts as another user's; then the open
/// connections and the connections in a handshake must each be below their cap.
///
/// # Errors
///
/// The cause the refusal is counted under: `PeerUser` or `TooMany`.
pub fn admission(
    peer: &io::Result<u32>,
    euid: u32,
    open: usize,
    in_handshake: usize,
) -> Result<(), HandshakeFailure> {
    if !matches!(peer, Ok(uid) if *uid == euid) {
        return Err(HandshakeFailure::PeerUser);
    }
    if open >= MAX_AGENT_CONNECTIONS || in_handshake >= MAX_HANDSHAKES {
        return Err(HandshakeFailure::TooMany);
    }
    Ok(())
}

/// How long a connection has from its accept until it is proven.
fn handshake_time() -> Duration {
    Duration::from_millis(u64::try_from(HANDSHAKE_MS).unwrap_or(0))
}

/// How long a writer has for one frame.
fn write_time() -> Duration {
    Duration::from_millis(AGENT_WRITE_TIMEOUT_MS)
}

/// The longest a reader waits in one read.
fn poll_time() -> Duration {
    Duration::from_millis(READ_POLL_MS)
}

/// Ends a stream: shuts down its write half, then both directions, and ignores the errors, as a
/// stream whose peer has gone gives them. The shutdown ends a write of this process that waits,
/// and a peer that reads with a timeout or without waiting finds the end at its next read. The
/// order of the halves does not make a peer that already waits in a blocking read with no
/// timeout see the end: on macOS such a peer can miss it while a descriptor of the stream stays
/// open. The close of the last descriptor gives that peer the end.
fn end_stream(stream: &UnixStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.shutdown(Shutdown::Both);
}

/// `instant` plus `time`, or `instant` itself when that cannot be told: a deadline that has
/// passed.
fn after(instant: Instant, time: Duration) -> Instant {
    instant.checked_add(time).unwrap_or(instant)
}

/// A read or a write that waited its time and moved nothing.
fn waited(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

/// The error of a deadline that has passed.
fn deadline_passed() -> io::Error {
    io::Error::new(ErrorKind::TimedOut, "the deadline passed")
}

/// The system's code for an invalid argument: setting a socket's timeout gives it once the peer
/// has closed (R6-36).
const EINVAL: i32 = nix::errno::Errno::EINVAL as i32;

/// A socket that was bound and passed every check, with no thread accepting on it.
#[derive(Debug)]
pub struct BoundSocket {
    listener: UnixListener,
    path: PathBuf,
}

impl BoundSocket {
    /// The socket's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Binds the agent socket under `data_dir` (C.9.1 steps 1 to 4, R6-25, R6-66):
///
/// 1. The path's length must fit the system's limit.
/// 2. `run/` is created with mode 0700 when absent and checked again after it is made, and
///    removed again when that check fails. An existing `run/` must be a directory, not a link,
///    with mode 0700 under the mask 07777 and owned by `euid`.
/// 3. A socket owned by `euid` at the path was left by an earlier run and is removed; anything
///    else there is left as it is.
/// 4. The socket is bound, its mode set to 0600, and it is checked again: a socket of `euid`
///    with mode 0600 under the mask 07777. Then `run/` must still be the directory checked in
///    step 2, with the same device and inode, and still pass its check.
///
/// No mode is widened and no link is followed: a link at `run/` or at the socket's path fails
/// its check.
///
/// # Errors
///
/// The first check that fails, as one of the six problems, with the path it concerns.
pub fn bind(data_dir: &Path, euid: u32) -> Result<BoundSocket, BindProblem> {
    let path = agent_socket(data_dir);
    let problem = |problem, at: &Path| BindProblem {
        problem,
        path: at.to_path_buf(),
    };
    if !path_fits(&path) {
        return Err(problem(AgentChannelProblem::PathTooLong, &path));
    }
    let Some(run) = path.parent() else {
        return Err(problem(AgentChannelProblem::BindFailed, &path));
    };
    let first = private_dir(run, euid)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_socket() && meta.uid() == euid => {
            fs::remove_file(&path).map_err(|_| problem(AgentChannelProblem::BindFailed, &path))?;
        }
        Ok(_) => return Err(problem(AgentChannelProblem::StaleNotSocket, &path)),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(problem(AgentChannelProblem::BindFailed, &path)),
    }
    let listener =
        UnixListener::bind(&path).map_err(|_| problem(AgentChannelProblem::BindFailed, &path))?;
    // The mode is set by path, which would follow a link, so the file is looked at first.
    if !matches!(fs::symlink_metadata(&path), Ok(meta) if own_socket(&meta, euid)) {
        return Err(problem(AgentChannelProblem::SocketMode, &path));
    }
    if fs::set_permissions(&path, Permissions::from_mode(0o600)).is_err() {
        remove_own_socket(&path, euid);
        return Err(problem(AgentChannelProblem::BindFailed, &path));
    }
    let checked = fs::symlink_metadata(&path).is_ok_and(|meta| {
        socket_is_private(meta.file_type().is_socket(), meta.mode(), meta.uid(), euid)
    });
    if !checked {
        remove_own_socket(&path, euid);
        return Err(problem(AgentChannelProblem::SocketMode, &path));
    }
    // The bind and the checks above reach the socket through `run/` by its path. `run/` is
    // looked at again: when it is no longer the directory checked first, the socket is not
    // used, and its file is left, since the path no longer names it.
    if !still_the_dir(run, &first, euid) {
        return Err(problem(AgentChannelProblem::RunDirUnsafe, run));
    }
    Ok(BoundSocket { listener, path })
}

/// Whether `dir`, read again without following a link, is still the directory `first` was
/// read from, by its device and inode, and still passes its check (C.9.1 step 4, R6-73).
fn still_the_dir(dir: &Path, first: &Metadata, euid: u32) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|now| {
        now.dev() == first.dev() && now.ino() == first.ino() && dir_problem(&now, euid).is_none()
    })
}

/// Makes `dir` with mode 0700 when it is absent, or checks it when it is there (C.9.1 steps 2
/// and 5). A directory this call made and then found wrong is removed again, if it is empty;
/// no mode is changed (R6-66). Returns the directory's metadata, read without following a link.
///
/// # Errors
///
/// `RunDirUnsafe`, `RunDirOwner`, or `BindFailed` when the directory cannot be made or read.
pub fn private_dir(dir: &Path, euid: u32) -> Result<Metadata, BindProblem> {
    checked_dir(dir, euid).map_err(|fault| BindProblem {
        problem: fault.problem(),
        path: dir.to_path_buf(),
    })
}

/// What is wrong with a directory that must be private to this process's user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirFault {
    /// It could not be made or read.
    Unreadable,
    /// It is a link or not a directory.
    NotADirectory,
    /// Its mode is not 0700 under the mask 07777.
    Mode,
    /// It belongs to another user.
    Owner,
}

impl DirFault {
    /// The problem of the agent channel's run directory that this fault is.
    fn problem(self) -> AgentChannelProblem {
        match self {
            DirFault::Unreadable => AgentChannelProblem::BindFailed,
            DirFault::NotADirectory | DirFault::Mode => AgentChannelProblem::RunDirUnsafe,
            DirFault::Owner => AgentChannelProblem::RunDirOwner,
        }
    }

    /// What is wrong, as the line about the bridge's key directory says it.
    fn key_dir_text(self) -> &'static str {
        match self {
            DirFault::Unreadable => "the directory could not be made or read",
            DirFault::NotADirectory => "it is a link or not a directory",
            DirFault::Mode => "its mode is not 0700",
            DirFault::Owner => "it belongs to another user",
        }
    }
}

/// [`private_dir`], with what is wrong told by its fault.
fn checked_dir(dir: &Path, euid: u32) -> Result<Metadata, DirFault> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => match dir_fault(&meta, euid) {
            None => Ok(meta),
            Some(fault) => Err(fault),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if DirBuilder::new().mode(0o700).create(dir).is_err() {
                return Err(DirFault::Unreadable);
            }
            let checked = match fs::symlink_metadata(dir) {
                Ok(meta) => dir_fault(&meta, euid).map_or(Ok(meta), Err),
                Err(_) => Err(DirFault::Unreadable),
            };
            checked.inspect_err(|_| {
                let _ = fs::remove_dir(dir);
            })
        }
        Err(_) => Err(DirFault::Unreadable),
    }
}

/// What is wrong with a directory that must be private to `euid`, read without following a
/// link.
fn dir_problem(meta: &Metadata, euid: u32) -> Option<AgentChannelProblem> {
    dir_fault(meta, euid).map(DirFault::problem)
}

/// [`dir_problem`], told by its fault.
fn dir_fault(meta: &Metadata, euid: u32) -> Option<DirFault> {
    private_dir_fault(meta.file_type().is_dir(), meta.mode(), meta.uid(), euid)
}

/// What is wrong with a directory entry that must be a directory of `euid` with mode 0700
/// under the mask 07777: `RunDirUnsafe` for anything but such a directory's type and mode, then
/// `RunDirOwner` for another owner.
#[must_use]
pub fn private_dir_problem(
    is_dir: bool,
    mode: u32,
    uid: u32,
    euid: u32,
) -> Option<AgentChannelProblem> {
    private_dir_fault(is_dir, mode, uid, euid).map(DirFault::problem)
}

/// [`private_dir_problem`], told by its fault: the type first, then the mode, then the owner.
fn private_dir_fault(is_dir: bool, mode: u32, uid: u32, euid: u32) -> Option<DirFault> {
    if !is_dir {
        Some(DirFault::NotADirectory)
    } else if mode & 0o7777 != 0o700 {
        Some(DirFault::Mode)
    } else if uid != euid {
        Some(DirFault::Owner)
    } else {
        None
    }
}

/// The one line that says the bridge's key directory `dir` cannot be used and why. It is
/// written only once the listener has started, so it always ends by saying the agent channel
/// listens.
fn key_dir_line(fault: DirFault, dir: &Path) -> String {
    format!(
        "the bridge's key directory cannot be used: {}: {}; the agent channel listens",
        fault.key_dir_text(),
        dir.display()
    )
}

/// Whether a directory entry is a socket of `euid` with mode 0600 under the mask 07777.
#[must_use]
pub fn socket_is_private(is_socket: bool, mode: u32, uid: u32, euid: u32) -> bool {
    is_socket && mode & 0o7777 == 0o600 && uid == euid
}

/// Whether an entry, read without following a link, is a socket owned by `euid`.
fn own_socket(meta: &Metadata, euid: u32) -> bool {
    meta.file_type().is_socket() && meta.uid() == euid
}

/// Removes the entry at `path` when it is a socket owned by `euid`; anything else is left.
/// Whether it removed one.
fn remove_own_socket(path: &Path, euid: u32) -> bool {
    matches!(fs::symlink_metadata(path), Ok(meta) if own_socket(&meta, euid))
        && fs::remove_file(path).is_ok()
}

/// Binds the agent socket under `data_dir` for this process's user, starts the accept thread
/// (C.9.1), and then, once the listener has started, checks the bridge's key directory
/// `key_dir` when one is given. A problem that keeps the listener from starting is one line on
/// `errors`, and the key directory is then not looked at. A problem with the key directory is
/// one line on `errors` with its own text (R6-81); the listener still listens.
///
/// # Errors
///
/// The problem that keeps the listener from starting.
pub fn listen<E>(
    data_dir: &Path,
    key_dir: Option<&Path>,
    events: SyncSender<E>,
    errors: &ErrorOutput,
) -> Result<AgentListener, AgentChannelProblem>
where
    E: From<AgentEvent> + Send + 'static,
{
    let euid = own_euid();
    let listener = bind(data_dir, euid)
        .and_then(|bound| start(bound, euid, events, Arc::clone(errors)))
        .map_err(|problem| {
            errors(&problem.line());
            problem.problem
        })?;
    if let Some(dir) = key_dir
        && let Err(fault) = checked_dir(dir, euid)
    {
        errors(&key_dir_line(fault, dir));
    }
    Ok(listener)
}

/// Starts the accept thread on a bound socket (C.9.1 step 6). A peer is taken only when its
/// user id is `euid`.
///
/// # Errors
///
/// `BindFailed` when the thread cannot be started; the socket file is then removed.
pub fn start<E>(
    bound: BoundSocket,
    euid: u32,
    events: SyncSender<E>,
    errors: ErrorOutput,
) -> Result<AgentListener, BindProblem>
where
    E: From<AgentEvent> + Send + 'static,
{
    let BoundSocket { listener, path } = bound;
    let shared = Arc::new(Shared::new(euid));
    let accepting = Arc::clone(&shared);
    let spawned = thread::Builder::new()
        .name("agent-accept".to_owned())
        .spawn(move || accept_loop(&listener, &accepting, &events, &errors));
    if spawned.is_err() {
        remove_own_socket(&path, euid);
        return Err(BindProblem {
            problem: AgentChannelProblem::BindFailed,
            path,
        });
    }
    Ok(AgentListener { shared, path })
}

/// What the accept thread, the readers and the caller share.
#[derive(Debug)]
struct Shared {
    euid: u32,
    counters: Counters,
    next: AtomicU64,
    stopping: AtomicBool,
    accept_ended: AtomicBool,
}

impl Shared {
    fn new(euid: u32) -> Self {
        Shared {
            euid,
            counters: Counters::default(),
            next: AtomicU64::new(FIRST_LISTENER_CONNECTION),
            stopping: AtomicBool::new(false),
            accept_ended: AtomicBool::new(false),
        }
    }
}

/// A listener whose accept thread runs. The thread waits in `accept` for the life of the
/// process; [`AgentListener::stop_accepting`] makes it refuse every later stream.
#[derive(Debug)]
pub struct AgentListener {
    shared: Arc<Shared>,
    path: PathBuf,
}

impl AgentListener {
    /// The socket's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The listener's counts.
    #[must_use]
    pub fn counters(&self) -> &Counters {
        &self.shared.counters
    }

    /// From now on every stream accepted is shut down and dropped, with no count and no event.
    pub fn stop_accepting(&self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
    }

    /// Whether the accept thread ended; it ends only by a panic, and then nothing is accepted.
    #[must_use]
    pub fn accept_ended(&self) -> bool {
        self.shared.accept_ended.load(Ordering::SeqCst)
    }

    /// Removes the socket file when it is still a socket of this user. Whether it removed it.
    pub fn remove_socket(&self) -> bool {
        remove_own_socket(&self.path, self.shared.euid)
    }
}

/// Raises the accept thread's end when it leaves its loop, which only a panic does, and then
/// tells the caller with one [`AgentEvent::AcceptEnded`] (R6-80). The event is sent with
/// `try_send`, so the thread never waits on the channel (CD17), and it is lost when the
/// channel is full. The raised end is what the caller relies on: it looks at
/// [`AgentListener::accept_ended`] before it waits (R6-89).
pub(crate) struct AcceptEnded<'a, E: From<AgentEvent>> {
    shared: &'a Shared,
    events: &'a SyncSender<E>,
}

#[cfg(all(test, debug_assertions))]
impl<'a, E: From<AgentEvent>> AcceptEnded<'a, E> {
    /// The guard the accept thread of `listener` holds, sending on `events`.
    pub(crate) fn of(listener: &'a AgentListener, events: &'a SyncSender<E>) -> Self {
        AcceptEnded {
            shared: &listener.shared,
            events,
        }
    }
}

impl<E: From<AgentEvent>> Drop for AcceptEnded<'_, E> {
    fn drop(&mut self) {
        self.shared.accept_ended.store(true, Ordering::SeqCst);
        let _ = self.events.try_send(E::from(AgentEvent::AcceptEnded));
    }
}

/// Ends a refused stream ([`end_stream`]) before it is dropped, so a peer that reads with a
/// timeout or without waiting reads the end even when the descriptor leaked into a child process
/// (R6-60). The accept thread then drops its only descriptor of the stream, which gives the end
/// to a peer already waiting in a blocking read, unless that descriptor leaked.
fn refuse(stream: &UnixStream) {
    end_stream(stream);
}

/// The accept thread (C.9.2). For each stream, in this order: refused with no count while the
/// listener stops; refused and counted unless [`admission`] takes it; otherwise counted as
/// open and in a handshake, given the next id, and handed to a new reader with its deadline,
/// taken here at the accept.
fn accept_loop<E>(
    listener: &UnixListener,
    shared: &Arc<Shared>,
    events: &SyncSender<E>,
    errors: &ErrorOutput,
) where
    E: From<AgentEvent> + Send + 'static,
{
    let _ended = AcceptEnded { shared, events };
    let mut failing = false;
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => {
                note_accept(&mut failing, None, errors);
                Arc::new(stream)
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                note_accept(&mut failing, Some(&e), errors);
                thread::sleep(Duration::from_millis(ACCEPT_RETRY_MS));
                continue;
            }
        };
        let deadline = after(Instant::now(), handshake_time());
        if shared.stopping.load(Ordering::SeqCst) {
            refuse(&stream);
            continue;
        }
        let counters = &shared.counters;
        if let Err(cause) = admission(
            &peer_uid(&stream),
            shared.euid,
            counters.open(),
            counters.in_handshake(),
        ) {
            refuse(&stream);
            counters.refused(cause);
            continue;
        }
        counters.entered();
        let connection = ConnectionId(shared.next.fetch_add(1, Ordering::SeqCst));
        let reader = Reader {
            stream: Arc::clone(&stream),
            connection,
            deadline,
            events: events.clone(),
            shared: Arc::clone(shared),
        };
        let spawned = thread::Builder::new()
            .name("agent-reader".to_owned())
            .spawn(move || reader.run());
        reader_started(&spawned, counters, &stream);
    }
}

/// The accept loop's error state after one accept (R6-65): `error` is the accept's error, or
/// `None` when it took a stream. One line on `errors` when accepting starts to fail, and one
/// when it works again; nothing while the state stays.
fn note_accept(failing: &mut bool, error: Option<&io::Error>, errors: &ErrorOutput) {
    match error {
        None if *failing => {
            *failing = false;
            errors("the agent channel accepts connections again");
        }
        Some(e) if !*failing => {
            *failing = true;
            errors(&format!(
                "the agent channel could not accept a connection, and tries again every \
                 {ACCEPT_RETRY_MS} ms: {e}"
            ));
        }
        _ => {}
    }
}

/// After the accept thread tried to start a reader for `stream`: when the thread could not be
/// started, the accept thread undoes its own increment of the counts and refuses the stream
/// (R6-59).
fn reader_started<T>(spawned: &io::Result<T>, counters: &Counters, stream: &UnixStream) {
    if spawned.is_err() {
        counters.closed(true);
        refuse(stream);
    }
}

/// Whether a connection was proven, and whether the caller closes it. Its reader counts a
/// timeout only when neither is set (R6-64), and sends no line once the caller closes it
/// (R6-83).
#[derive(Debug, Default)]
struct Flags {
    proven: AtomicBool,
    closing: AtomicBool,
}

impl Flags {
    fn proven(&self) -> bool {
        self.proven.load(Ordering::SeqCst)
    }

    fn counts_timeout(&self) -> bool {
        !self.proven() && !self.closing.load(Ordering::SeqCst)
    }
}

/// One connection's reader thread (C.9.4).
struct Reader<E: From<AgentEvent>> {
    stream: Arc<UnixStream>,
    connection: ConnectionId,
    deadline: Instant,
    events: SyncSender<E>,
    shared: Arc<Shared>,
}

impl<E: From<AgentEvent>> Reader<E> {
    /// Starts the writer, announces the connection, and sends each line until the connection
    /// ends. Once the caller closes the connection, the lines and oversized lines still read
    /// are not sent (R6-83): the reader goes on reading to the end, so the writer's queued
    /// frames still leave, and the closing is announced as before. Its end is announced by
    /// [`Announce`], also when this panics, and only once every other holder of the stream this
    /// thread has is dropped (R6-90): [`Reader::read`] takes the reader by value, so the
    /// reader's own holder and the timed reader's are dropped when it returns or unwinds,
    /// before the guard, which this frame holds, is dropped.
    fn run(self) {
        let mut announce = Announce {
            connection: self.connection,
            events: self.events.clone(),
            stream: Some(Arc::clone(&self.stream)),
            opened: false,
        };
        self.read(&mut announce.opened);
    }

    /// The work of [`Reader::run`] up to the end of the connection. `opened` is set before the
    /// opening is sent.
    fn read(self, opened: &mut bool) {
        let flags = Arc::new(Flags::default());
        let writer = AgentWriter::start(Arc::clone(&self.stream), Arc::clone(&flags));
        let has_writer = writer.is_some();
        let opening = E::from(AgentEvent::Opened {
            connection: self.connection,
            writer,
        });
        *opened = true;
        if self.events.send(opening).is_err() || !has_writer {
            return;
        }
        let deadline = Deadline {
            stream: Arc::clone(&self.stream),
            deadline: self.deadline,
            flags: Arc::clone(&flags),
        };
        let mut lines = LineReader::new(BufReader::new(deadline), MAX_FRAME_BYTES);
        loop {
            let event = match lines.next_line() {
                Ok(Line::Frame(line)) => AgentEvent::Line {
                    connection: self.connection,
                    line,
                },
                Ok(Line::Oversized) => AgentEvent::Oversized {
                    connection: self.connection,
                },
                Ok(Line::End | Line::Unterminated(_)) => return,
                Err(e) => {
                    if waited(&e) && flags.counts_timeout() {
                        self.shared
                            .counters
                            .timed_out
                            .fetch_add(1, Ordering::SeqCst);
                    }
                    return;
                }
            };
            if flags.closing.load(Ordering::SeqCst) {
                continue;
            }
            if self.events.send(E::from(event)).is_err() {
                return;
            }
        }
    }
}

/// Announces a reader's end when it is dropped, on a return or in a panic, in this order: it
/// ends the stream ([`end_stream`]) and drops its holder of it, the last one the reader's
/// thread has, so the reader never holds the stream while it waits for room on the channel
/// (R6-90); then it announces the opening if it was not, and then the closing. The caller's
/// conversion from [`AgentEvent`] must not panic: a panic in it here, during a panic, would
/// abort the process.
struct Announce<E: From<AgentEvent>> {
    connection: ConnectionId,
    events: SyncSender<E>,
    stream: Option<Arc<UnixStream>>,
    opened: bool,
}

impl<E: From<AgentEvent>> Drop for Announce<E> {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            end_stream(&stream);
        }
        if !self.opened {
            let _ = self.events.send(E::from(AgentEvent::Opened {
                connection: self.connection,
                writer: None,
            }));
        }
        let _ = self.events.send(E::from(AgentEvent::Closed {
            connection: self.connection,
        }));
    }
}

/// A connection's stream as its reader reads it (C.9.4, R6-58, R6-75): until the connection is
/// proven, every read ends by the deadline taken at the accept, a total for all reads. Once
/// proven, no deadline applies. In both phases no read waits longer than [`READ_POLL_MS`].
///
/// A deadline that has passed is a timeout at once and is never armed. Before the proof each
/// read waits the smaller of what is left of the deadline and the poll; after the proof, the
/// poll. A read that waited its time ("would block" or "timed out") reads again: before the
/// proof it first looks at the deadline, which alone gives the timeout. When setting the
/// timeout fails with "invalid argument", which the system gives once the peer has closed, the
/// stream is read once without waiting, so what the peer wrote before it closed is still read
/// and an open peer is never read with no timeout. If that read would wait, it is a timeout
/// before the proof; after it, the reader sleeps one poll and reads again.
struct Deadline {
    stream: Arc<UnixStream>,
    deadline: Instant,
    flags: Arc<Flags>,
}

impl Deadline {
    /// One read with the stream set not to wait, then set back.
    fn read_without_waiting(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_nonblocking(true)?;
        let read = (&*self.stream).read(buf);
        self.stream.set_nonblocking(false)?;
        read
    }
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let proven = self.flags.proven();
            let wait = if proven {
                poll_time()
            } else {
                let left = self.deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(deadline_passed());
                }
                left.min(poll_time())
            };
            match self.stream.set_read_timeout(Some(wait)) {
                Ok(()) => match (&*self.stream).read(buf) {
                    Err(e) if waited(&e) => {}
                    read => return read,
                },
                Err(e) if e.raw_os_error() == Some(EINVAL) => {
                    match self.read_without_waiting(buf) {
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            if !proven {
                                return Err(deadline_passed());
                            }
                            thread::sleep(wait);
                        }
                        read => return read,
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// What a writer thread is given.
#[derive(Debug)]
enum WriterMsg {
    /// One frame, its line feed included.
    Frame(String),
    /// Shut the connection down once the frames before it are written.
    Close,
}

/// What a writer queue holds, and when its connection was closed.
#[derive(Debug, Default)]
struct Queue {
    frames: AtomicUsize,
    bytes: AtomicUsize,
    closed_at: OnceLock<Instant>,
}

/// A frame the writer did not take: its queue is full by frames or by bytes, or its connection
/// is closed or its writer gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotQueued;

/// The handle of one connection's writer thread (C.9.6, R6-62). Only `try_send` and `shutdown`
/// reach the peer from the caller's side, so the caller never waits on a peer.
///
/// The queue holds at most [`WRITER_QUEUE_FRAMES`] frames and [`WRITER_QUEUE_BYTES`] bytes,
/// and one close beyond them. The thread writes each frame within [`AGENT_WRITE_TIMEOUT_MS`] in
/// all; once the connection is closed, the frames still queued get that time in all. Then, or
/// when a write fails, as it does once the peer has closed, it shuts the stream down write half
/// first, then in both directions, and ends. Dropping the handle closes the connection as
/// [`AgentWriter::close`] does.
#[derive(Debug)]
pub struct AgentWriter {
    sender: Option<SyncSender<WriterMsg>>,
    queue: Arc<Queue>,
    stream: Arc<UnixStream>,
    flags: Arc<Flags>,
    thread: JoinHandle<()>,
}

impl AgentWriter {
    /// Starts the writer thread on `stream`. `None` when the thread cannot be started.
    fn start(stream: Arc<UnixStream>, flags: Arc<Flags>) -> Option<AgentWriter> {
        let (sender, receiver) = writer_channel();
        let queue = Arc::new(Queue::default());
        let thread = thread::Builder::new()
            .name("agent-writer".to_owned())
            .spawn({
                let stream = Arc::clone(&stream);
                let queue = Arc::clone(&queue);
                move || write_frames(&stream, &receiver, &queue)
            })
            .ok()?;
        Some(AgentWriter {
            sender: Some(sender),
            queue,
            stream,
            flags,
            thread,
        })
    }

    /// Queues one frame, its line feed included.
    ///
    /// # Errors
    ///
    /// [`NotQueued`] when the queue is full by frames or by bytes, or the connection is closed
    /// or its writer gone. The caller then shuts the connection down.
    pub fn send(&self, line: String) -> Result<(), NotQueued> {
        let Some(sender) = &self.sender else {
            return Err(NotQueued);
        };
        let len = line.len();
        let bytes = self.queue.bytes.load(Ordering::SeqCst);
        if self.queue.frames.load(Ordering::SeqCst) >= WRITER_QUEUE_FRAMES
            || bytes.saturating_add(len) > WRITER_QUEUE_BYTES
        {
            return Err(NotQueued);
        }
        self.queue.frames.fetch_add(1, Ordering::SeqCst);
        self.queue.bytes.fetch_add(len, Ordering::SeqCst);
        if sender.try_send(WriterMsg::Frame(line)).is_err() {
            lower(&self.queue.frames);
            self.queue.bytes.fetch_sub(len, Ordering::SeqCst);
            return Err(NotQueued);
        }
        Ok(())
    }

    /// The connection is proven: its reader has no deadline from now on, and still waits at
    /// most [`READ_POLL_MS`] in one read.
    pub fn prove(&self) {
        self.flags.proven.store(true, Ordering::SeqCst);
    }

    /// Whether the connection was proven.
    #[must_use]
    pub fn is_proven(&self) -> bool {
        self.flags.proven()
    }

    /// Closes the connection once the frames queued before are written, within the writer's
    /// time from now. A second call does nothing. The reader counts no timeout from now on.
    pub fn close(&mut self) {
        self.flags.closing.store(true, Ordering::SeqCst);
        let _ = self.queue.closed_at.set(Instant::now());
        if let Some(sender) = self.sender.take()
            && sender.try_send(WriterMsg::Close).is_err()
        {
            end_stream(&self.stream);
        }
    }

    /// Ends the connection now, write half first, then both directions; what is queued is not
    /// written. The reader counts no timeout from now on.
    pub fn shutdown(&mut self) {
        self.flags.closing.store(true, Ordering::SeqCst);
        self.sender = None;
        end_stream(&self.stream);
    }

    /// Whether frames can still be queued: neither [`AgentWriter::close`] nor
    /// [`AgentWriter::shutdown`] was called.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.sender.is_some()
    }

    /// Whether the writer thread ended.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }
}

impl Drop for AgentWriter {
    /// Closes the connection as [`AgentWriter::close`] does, unless it was closed or shut down.
    fn drop(&mut self) {
        if self.sender.is_some() {
            self.close();
        }
    }
}

/// A writer's channel: the frames its queue holds, and one close beyond them.
fn writer_channel() -> (SyncSender<WriterMsg>, Receiver<WriterMsg>) {
    mpsc::sync_channel(WRITER_QUEUE_FRAMES + 1)
}

/// The writer thread: writes each frame within its deadline, then shuts the stream down once
/// it is told to close, a write fails, or the caller dropped its handle.
fn write_frames(stream: &Arc<UnixStream>, receiver: &Receiver<WriterMsg>, queue: &Queue) {
    let time = write_time();
    while let Ok(WriterMsg::Frame(line)) = receiver.recv() {
        let mut deadline = after(Instant::now(), time);
        if let Some(closed) = queue.closed_at.get() {
            deadline = deadline.min(after(*closed, time));
        }
        let written = write_before(stream, line.as_bytes(), deadline);
        lower(&queue.frames);
        queue.bytes.fetch_sub(line.len(), Ordering::SeqCst);
        if written.is_err() {
            break;
        }
    }
    end_stream(stream);
}

/// Writes all of `bytes` before `deadline`: the write deadline watcher shuts the stream down
/// when the deadline passes, which ends a write that still waits. A socket's own write timeout
/// would be no bound here: the system starts it again each time the peer reads a little, so a
/// peer that reads slowly could keep a frame, and its connection, without end. A deadline that
/// has passed ends the frame before anything is written.
fn write_before(stream: &Arc<UnixStream>, bytes: &[u8], deadline: Instant) -> io::Result<()> {
    if deadline <= Instant::now() {
        return Err(deadline_passed());
    }
    let watched = write_deadlines()
        .ok_or_else(|| io::Error::other("the write deadline watcher could not be started"))?
        .watch(stream, deadline);
    let written = (&**stream).write_all(bytes);
    drop(watched);
    written
}

/// The line the error output gets the first time the write deadline watcher cannot be started.
const WATCHER_FAILED: &str = "the agent channel's write deadline watcher could not be started, \
                              so no frame is written to an agent until a later frame starts it";

/// The process's write deadline watcher, once its thread started, and whether a failed start
/// was written to the error output.
#[derive(Debug)]
struct WatcherSlot {
    watcher: Option<Arc<WriteDeadlines>>,
    reported: bool,
}

/// The one thread that shuts down every stream whose frame is still being written at its
/// deadline, started at the first frame that needs it (R6-82). `None` when it cannot be
/// started; then no frame is written, and the next frame tries again.
fn write_deadlines() -> Option<Arc<WriteDeadlines>> {
    static WATCHER: Mutex<WatcherSlot> = Mutex::new(WatcherSlot {
        watcher: None,
        reported: false,
    });
    watcher_in(&WATCHER, spawn_watcher, |line| standard_error()(line))
}

/// Starts the thread of `watcher`.
fn spawn_watcher(watcher: Arc<WriteDeadlines>) -> io::Result<()> {
    thread::Builder::new()
        .name("agent-write-deadlines".to_owned())
        .spawn(move || watcher.run())
        .map(|_| ())
}

/// The watcher kept in `slot`, or, when there is none, a new one whose thread `spawn` starts,
/// all under the slot's lock, so at most one watcher runs. A watcher is kept only when its
/// thread started. The first start that fails writes [`WATCHER_FAILED`] on `errors`, once for
/// the slot: that is decided under the lock, and the line is written after the lock is
/// released, so a slow error output holds no other writer (R6-91).
fn watcher_in(
    slot: &Mutex<WatcherSlot>,
    spawn: impl FnOnce(Arc<WriteDeadlines>) -> io::Result<()>,
    errors: impl FnOnce(&str),
) -> Option<Arc<WriteDeadlines>> {
    let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(watcher) = &slot.watcher {
        return Some(Arc::clone(watcher));
    }
    let watcher = Arc::new(WriteDeadlines::default());
    if spawn(Arc::clone(&watcher)).is_err() {
        let report = !slot.reported;
        slot.reported = true;
        drop(slot);
        if report {
            errors(WATCHER_FAILED);
        }
        return None;
    }
    slot.watcher = Some(Arc::clone(&watcher));
    Some(watcher)
}

/// The streams whose frames are being written, each with its deadline.
#[derive(Debug, Default)]
struct WriteDeadlines {
    watched: Mutex<Watched>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct Watched {
    next: u64,
    streams: BTreeMap<u64, (Instant, Arc<UnixStream>)>,
}

impl WriteDeadlines {
    fn lock(&self) -> MutexGuard<'_, Watched> {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Watches `stream` until the returned guard is dropped.
    fn watch(self: Arc<Self>, stream: &Arc<UnixStream>, deadline: Instant) -> WatchedWrite {
        let mut watched = self.lock();
        let id = watched.next;
        watched.next = watched.next.wrapping_add(1);
        watched.streams.insert(id, (deadline, Arc::clone(stream)));
        drop(watched);
        self.changed.notify_one();
        WatchedWrite {
            deadlines: self,
            id,
        }
    }

    /// Shuts down each stream at its deadline, for the life of the process.
    fn run(&self) {
        let mut watched = self.lock();
        loop {
            let now = Instant::now();
            let due: Vec<u64> = watched
                .streams
                .iter()
                .filter(|(_, (deadline, _))| *deadline <= now)
                .map(|(id, _)| *id)
                .collect();
            for id in due {
                if let Some((_, stream)) = watched.streams.remove(&id) {
                    end_stream(&stream);
                }
            }
            let next = watched
                .streams
                .values()
                .map(|(deadline, _)| *deadline)
                .min();
            watched = match next {
                Some(deadline) => {
                    let wait = deadline.saturating_duration_since(Instant::now());
                    self.changed
                        .wait_timeout(watched, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .changed
                    .wait(watched)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

/// A frame being written: dropping it ends the watch. It holds the watcher it removes its entry
/// from.
struct WatchedWrite {
    deadlines: Arc<WriteDeadlines>,
    id: u64,
}

impl Drop for WatchedWrite {
    fn drop(&mut self) {
        self.deadlines.lock().streams.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::mpsc::RecvTimeoutError;

    /// The design's bound for a deadline: the deadline plus one second (bt07).
    fn watchdog(time: Duration) -> Duration {
        time + Duration::from_secs(1)
    }

    /// A short scratch data directory with mode 0700 under the system's temporary directory,
    /// removed when dropped. Its socket path is asserted to fit.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Scratch {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "fbl-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .expect("a scratch directory");
            let socket = agent_socket(&dir);
            assert!(
                path_fits(&socket),
                "the scratch socket path {} is {} bytes, over {SUN_PATH_MAX}",
                socket.display(),
                socket.as_os_str().len()
            );
            Scratch(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn run(&self) -> PathBuf {
            self.0.join("run")
        }

        fn socket(&self) -> PathBuf {
            agent_socket(&self.0)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// An error output that keeps its lines.
    fn captured() -> (ErrorOutput, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&lines);
        let output: ErrorOutput = Arc::new(move |line: &str| {
            kept.lock().expect("the lines").push(line.to_owned());
        });
        (output, lines)
    }

    fn lines_of(lines: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        lines.lock().expect("the lines").clone()
    }

    fn mode_of(path: &Path) -> u32 {
        fs::symlink_metadata(path).expect("metadata").mode() & 0o7777
    }

    fn make_dir(path: &Path, mode: u32) {
        DirBuilder::new()
            .mode(0o700)
            .create(path)
            .expect("a directory");
        fs::set_permissions(path, Permissions::from_mode(mode)).expect("its mode");
        assert_eq!(mode_of(path), mode, "the system kept the mode {mode:o}");
    }

    /// A listener on a fresh scratch directory, its events and its error output.
    fn listening(
        scratch: &Scratch,
    ) -> (AgentListener, Receiver<AgentEvent>, Arc<Mutex<Vec<String>>>) {
        let (sender, events) = mpsc::sync_channel(64);
        let (output, lines) = captured();
        let listener = listen(scratch.path(), None, sender, &output).expect("listening");
        (listener, events, lines)
    }

    fn refusal_of(scratch: &Scratch, key_dir: Option<&Path>) -> (AgentChannelProblem, Vec<String>) {
        let (sender, _events) = mpsc::sync_channel::<AgentEvent>(4);
        let (output, lines) = captured();
        let problem = listen(scratch.path(), key_dir, sender, &output).expect_err("a problem");
        (problem, lines_of(&lines))
    }

    fn next(events: &Receiver<AgentEvent>, within: Duration) -> AgentEvent {
        events.recv_timeout(within).expect("an event in time")
    }

    /// The next event, which must open a connection with a writer.
    fn opened(events: &Receiver<AgentEvent>) -> (ConnectionId, AgentWriter) {
        match next(events, watchdog(handshake_time())) {
            AgentEvent::Opened {
                connection,
                writer: Some(writer),
            } => (connection, writer),
            other => panic!("expected an opening with a writer, got {other:?}"),
        }
    }

    fn closed(events: &Receiver<AgentEvent>, within: Duration) -> ConnectionId {
        match next(events, within) {
            AgentEvent::Closed { connection } => connection,
            other => panic!("expected a closing, got {other:?}"),
        }
    }

    fn connect(listener: &AgentListener) -> UnixStream {
        UnixStream::connect(listener.path()).expect("a connection")
    }

    /// Ends a test client: shut down first, so a descriptor that leaked into a child process
    /// of another test cannot keep the end from the listener.
    fn hang_up(stream: UnixStream) {
        let _ = stream.shutdown(Shutdown::Both);
    }

    /// Reads until the end, within the watchdog; the bytes read. Each read waits at most a short
    /// timeout and then reads again (R6-85): a read that waits wakes as soon as data arrives, so
    /// a large frame crosses the pair at once even on a loaded machine, and on macOS a read that
    /// misses the end its peer's shutdown gives costs only that timeout (R6-75). The timeout
    /// cannot be set on a stream whose peer has shut it down already; such a stream is read
    /// without waiting, which gives what is left and then the end, with a pause of 1 ms after
    /// each read that found nothing.
    fn read_to_end_within(stream: &mut UnixStream, within: Duration) -> Vec<u8> {
        let short = Duration::from_millis(10);
        let waits_not = stream.set_read_timeout(Some(short)).is_err();
        if waits_not {
            stream
                .set_nonblocking(true)
                .expect("a stream that does not wait");
        }
        let deadline = Instant::now() + within;
        let mut bytes = Vec::new();
        let mut buf = [0_u8; 65_536];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => return bytes,
                Ok(n) => bytes.extend_from_slice(&buf[..n]),
                Err(e) if waited(&e) => {
                    assert!(Instant::now() < deadline, "no end within {within:?}");
                    if waits_not {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => panic!("the end in time: {e}"),
            }
        }
    }

    /// Waits until `done` holds, within the watchdog.
    fn wait_until(within: Duration, what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < within, "{what} within {within:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    // --- The bind ---

    #[test]
    fn the_length_check_takes_the_limit_and_refuses_one_byte_more() {
        let at_limit = PathBuf::from(format!("/{}", "a".repeat(SUN_PATH_MAX - 1)));
        assert_eq!(at_limit.as_os_str().len(), SUN_PATH_MAX);
        assert!(path_fits(&at_limit));
        let over = PathBuf::from(format!("/{}", "a".repeat(SUN_PATH_MAX)));
        assert!(!path_fits(&over));
    }

    #[test]
    fn a_path_too_long_is_refused_before_anything_is_made() {
        let scratch = Scratch::new();
        let len = scratch.path().as_os_str().len();
        // data_dir/name/run/agent.sock is one byte over the limit.
        let name = "d".repeat(SUN_PATH_MAX + 1 - len - "/".len() - "/run/agent.sock".len());
        let data = scratch.path().join(name);
        make_dir(&data, 0o700);
        assert_eq!(agent_socket(&data).as_os_str().len(), SUN_PATH_MAX + 1);
        let (sender, _events) = mpsc::sync_channel::<AgentEvent>(4);
        let (output, lines) = captured();
        let problem = listen(&data, None, sender, &output).expect_err("too long");
        assert_eq!(problem, AgentChannelProblem::PathTooLong);
        assert!(!data.join("run").exists(), "nothing is made");
        let lines = lines_of(&lines);
        assert_eq!(lines.len(), 1, "one line: {lines:?}");
        assert!(lines[0].contains("path_too_long"), "{lines:?}");
    }

    #[test]
    fn a_run_directory_with_a_group_or_other_bit_is_refused_and_left() {
        for mode in [0o750, 0o705, 0o710, 0o701, 0o777] {
            let scratch = Scratch::new();
            make_dir(&scratch.run(), mode);
            let (problem, lines) = refusal_of(&scratch, None);
            assert_eq!(problem, AgentChannelProblem::RunDirUnsafe, "mode {mode:o}");
            assert_eq!(mode_of(&scratch.run()), mode, "the mode is not changed");
            assert!(!scratch.socket().exists());
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains("run_dir_unsafe"), "{lines:?}");
        }
    }

    #[test]
    fn a_run_directory_with_the_setgid_or_sticky_bit_is_refused_and_left() {
        for mode in [0o2700, 0o1700] {
            let scratch = Scratch::new();
            make_dir(&scratch.run(), mode);
            let (problem, _) = refusal_of(&scratch, None);
            assert_eq!(problem, AgentChannelProblem::RunDirUnsafe, "mode {mode:o}");
            assert_eq!(mode_of(&scratch.run()), mode, "the mode is not changed");
            assert!(!scratch.socket().exists());
        }
    }

    #[test]
    fn a_link_at_the_run_directory_is_refused_and_not_followed() {
        let scratch = Scratch::new();
        let elsewhere = scratch.path().join("elsewhere");
        make_dir(&elsewhere, 0o700);
        symlink(&elsewhere, scratch.run()).expect("a link");
        let (problem, _) = refusal_of(&scratch, None);
        assert_eq!(problem, AgentChannelProblem::RunDirUnsafe);
        assert!(
            fs::symlink_metadata(scratch.run())
                .expect("the link")
                .file_type()
                .is_symlink()
        );
        assert!(
            !elsewhere.join("agent.sock").exists(),
            "nothing is bound there"
        );
        assert_eq!(mode_of(&elsewhere), 0o700);
    }

    #[test]
    fn a_run_directory_of_another_user_is_refused() {
        // Another user's directory needs root to make, so the check is given another user id
        // than the directory's owner.
        let scratch = Scratch::new();
        make_dir(&scratch.run(), 0o700);
        let problem = bind(scratch.path(), own_euid().wrapping_add(1)).expect_err("refused");
        assert_eq!(problem.problem, AgentChannelProblem::RunDirOwner);
        assert_eq!(problem.path, scratch.run());
        assert!(scratch.run().is_dir(), "an existing directory stays");
    }

    #[test]
    fn a_run_directory_this_run_made_and_found_wrong_is_removed_again() {
        // The check after the directory is made is given another user id, the one wrong state
        // a test can reach without root or another umask.
        let scratch = Scratch::new();
        let problem = bind(scratch.path(), own_euid().wrapping_add(1)).expect_err("refused");
        assert_eq!(problem.problem, AgentChannelProblem::RunDirOwner);
        assert!(!scratch.run().exists(), "the directory made is removed");
    }

    #[test]
    fn a_run_directory_that_cannot_be_made_is_a_bind_failure() {
        let scratch = Scratch::new();
        let missing = scratch.path().join("missing");
        let problem = bind(&missing, own_euid()).expect_err("refused");
        assert_eq!(problem.problem, AgentChannelProblem::BindFailed);
        assert!(!missing.exists());
    }

    #[test]
    fn a_regular_file_at_the_socket_path_is_left_in_place() {
        let scratch = Scratch::new();
        make_dir(&scratch.run(), 0o700);
        fs::write(scratch.socket(), b"keep").expect("a file");
        let (problem, lines) = refusal_of(&scratch, None);
        assert_eq!(problem, AgentChannelProblem::StaleNotSocket);
        assert_eq!(fs::read(scratch.socket()).expect("the file"), b"keep");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("stale_not_socket"), "{lines:?}");
    }

    #[test]
    fn a_link_at_the_socket_path_is_left_in_place() {
        let scratch = Scratch::new();
        make_dir(&scratch.run(), 0o700);
        let target = scratch.path().join("target");
        fs::write(&target, b"keep").expect("a file");
        fs::set_permissions(&target, Permissions::from_mode(0o400)).expect("its mode");
        symlink(&target, scratch.socket()).expect("a link");
        let (problem, _) = refusal_of(&scratch, None);
        assert_eq!(problem, AgentChannelProblem::StaleNotSocket);
        assert!(
            fs::symlink_metadata(scratch.socket())
                .expect("the link")
                .file_type()
                .is_symlink()
        );
        assert_eq!(mode_of(&target), 0o400, "the target's mode is not changed");
    }

    #[test]
    fn a_stale_socket_of_this_user_is_removed_and_bound_again() {
        let scratch = Scratch::new();
        make_dir(&scratch.run(), 0o700);
        drop(UnixListener::bind(scratch.socket()).expect("a stale socket"));
        assert!(
            fs::symlink_metadata(scratch.socket())
                .expect("the stale socket")
                .file_type()
                .is_socket()
        );
        let (listener, events, lines) = listening(&scratch);
        let client = connect(&listener);
        let (connection, _writer) = opened(&events);
        assert_eq!(connection, ConnectionId(FIRST_LISTENER_CONNECTION));
        hang_up(client);
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn after_a_bind_the_directory_and_the_socket_have_the_designs_modes() {
        let scratch = Scratch::new();
        let (listener, _events, lines) = listening(&scratch);
        let run = fs::symlink_metadata(scratch.run()).expect("run");
        assert!(run.file_type().is_dir());
        assert_eq!(run.mode() & 0o7777, 0o700);
        assert_eq!(run.uid(), own_euid());
        let socket = fs::symlink_metadata(scratch.socket()).expect("the socket");
        assert!(socket.file_type().is_socket());
        assert_eq!(socket.mode() & 0o7777, 0o600);
        assert_eq!(socket.uid(), own_euid());
        assert_eq!(listener.path(), scratch.socket());
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn the_checks_of_a_directory_and_of_a_socket() {
        let me = 501;
        assert_eq!(private_dir_problem(true, 0o40700, me, me), None);
        assert_eq!(
            private_dir_problem(false, 0o700, me, me),
            Some(AgentChannelProblem::RunDirUnsafe)
        );
        for mode in [0o755, 0o770, 0o701, 0o1700, 0o2700, 0o4700, 0o600] {
            assert_eq!(
                private_dir_problem(true, mode, me, me),
                Some(AgentChannelProblem::RunDirUnsafe),
                "mode {mode:o}"
            );
        }
        assert_eq!(
            private_dir_problem(true, 0o700, me + 1, me),
            Some(AgentChannelProblem::RunDirOwner)
        );
        assert!(socket_is_private(true, 0o140_600, me, me));
        assert!(!socket_is_private(false, 0o600, me, me));
        assert!(!socket_is_private(true, 0o644, me, me));
        assert!(!socket_is_private(true, 0o1600, me, me));
        assert!(!socket_is_private(true, 0o600, me + 1, me));
    }

    #[test]
    fn each_problem_is_named_as_health_names_it() {
        for problem in [
            AgentChannelProblem::PathTooLong,
            AgentChannelProblem::RunDirUnsafe,
            AgentChannelProblem::RunDirOwner,
            AgentChannelProblem::StaleNotSocket,
            AgentChannelProblem::SocketMode,
            AgentChannelProblem::BindFailed,
        ] {
            let health = serde_json::to_value(problem).expect("a name");
            assert_eq!(Some(problem_name(problem)), health.as_str(), "{problem:?}");
        }
    }

    #[test]
    fn the_key_directory_is_made_private_when_absent() {
        let scratch = Scratch::new();
        let keys = scratch.path().join("bridge-keys");
        let (sender, _events) = mpsc::sync_channel::<AgentEvent>(4);
        let (output, lines) = captured();
        let _listener = listen(scratch.path(), Some(&keys), sender, &output).expect("listening");
        let meta = fs::symlink_metadata(&keys).expect("the key directory");
        assert!(meta.file_type().is_dir());
        assert_eq!(meta.mode() & 0o7777, 0o700);
        assert!(lines_of(&lines).is_empty());
    }

    /// e20, its second half (R6-109, ED13): a listener bound with the plan of a debug build's
    /// `keychain-debug` configuration leaves `run/` and the socket in the data directory and no
    /// `bridge-keys`, so no key file lies beside a Keychain store. The test key's plan, bound
    /// the same way, makes `bridge-keys`. No store is opened and no Keychain is touched.
    #[cfg(all(target_os = "macos", debug_assertions))]
    #[test]
    fn a_listener_with_the_keychain_plan_makes_no_key_directory() {
        use crate::config::{Config, Installation, KeySource};
        use crate::shell::{BRIDGE_KEY_DIR, listener_plan};

        // The key directory of the plan, and whether `bridge-keys` exists after the bind.
        let bind = |key_source: KeySource| {
            let scratch = Scratch::new();
            let config = Config {
                data_dir: scratch.path().to_path_buf(),
                key_source,
                synthetic_agent: false,
                isabelle: None,
                installation: Installation::NotAsked,
                google: None,
            };
            let plan = listener_plan(&config).expect("a listener on unix");
            assert_eq!(plan.data_dir, scratch.path());
            let (sender, _events) = mpsc::sync_channel::<AgentEvent>(4);
            let (output, lines) = captured();
            let listener = listen(&plan.data_dir, plan.key_dir.as_deref(), sender, &output)
                .expect("listening");
            assert!(lines_of(&lines).is_empty(), "{:?}", lines_of(&lines));
            let run = fs::symlink_metadata(scratch.run()).expect("run/");
            assert!(run.is_dir(), "{key_source:?}");
            let socket = fs::symlink_metadata(scratch.socket()).expect("the socket");
            assert!(socket.file_type().is_socket(), "{key_source:?}");
            let keys = fs::symlink_metadata(scratch.path().join(BRIDGE_KEY_DIR)).is_ok();
            drop(listener);
            (plan.key_dir, keys)
        };

        let (key_dir, keys) = bind(KeySource::KeychainDebug);
        assert_eq!(key_dir, None);
        assert!(!keys, "bridge-keys beside a Keychain store");
        let (key_dir, keys) = bind(KeySource::Test);
        assert!(key_dir.is_some());
        assert!(keys, "the test key's plan makes bridge-keys");
    }

    #[test]
    fn a_key_directory_that_fails_its_check_is_one_line_and_the_listener_starts() {
        let scratch = Scratch::new();
        let keys = scratch.path().join("bridge-keys");
        make_dir(&keys, 0o755);
        let (sender, events) = mpsc::sync_channel::<AgentEvent>(4);
        let (output, lines) = captured();
        let listener = listen(scratch.path(), Some(&keys), sender, &output).expect("listening");
        assert_eq!(mode_of(&keys), 0o755, "the mode is not changed");
        let lines = lines_of(&lines);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("its mode is not 0700"), "{lines:?}");
        assert!(
            lines[0].ends_with("; the agent channel listens"),
            "{lines:?}"
        );
        assert!(!lines[0].contains("not listening"), "{lines:?}");
        assert!(!lines[0].contains("socket"), "{lines:?}");
        let client = connect(&listener);
        let _opened = opened(&events);
        hang_up(client);
    }

    /// R6-81: when the listener cannot start, the key directory is not looked at: the one line
    /// is the bind's, and an absent key directory is not made. The test reaches a failed bind;
    /// a failed start of the accept thread cannot be made here, and `listen` returns on it
    /// before the key directory's check, as reading it shows.
    #[test]
    fn a_listener_that_cannot_start_writes_no_line_about_the_key_directory() {
        let scratch = Scratch::new();
        make_dir(&scratch.run(), 0o755);
        let keys = scratch.path().join("bridge-keys");
        let (problem, lines) = refusal_of(&scratch, Some(&keys));
        assert_eq!(problem, AgentChannelProblem::RunDirUnsafe);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("run_dir_unsafe"), "{lines:?}");
        assert!(!lines[0].contains("key directory"), "{lines:?}");
        assert!(
            fs::symlink_metadata(&keys).is_err(),
            "the key directory is not made"
        );
    }

    /// R6-81: a key directory that cannot be made, and a link at the key directory's path,
    /// each give one line with its own text; the link is not followed and stays.
    #[test]
    fn a_key_directory_that_cannot_be_made_or_is_a_link_is_named_by_its_own_text() {
        let scratch = Scratch::new();
        let absent = scratch.path().join("absent").join("bridge-keys");
        let (sender, _events) = mpsc::sync_channel::<AgentEvent>(4);
        let (output, lines) = captured();
        let _listener = listen(scratch.path(), Some(&absent), sender, &output).expect("listening");
        assert_eq!(
            lines_of(&lines),
            [format!(
                "the bridge's key directory cannot be used: the directory could not be made or \
                 read: {}; the agent channel listens",
                absent.display()
            )]
        );

        let scratch = Scratch::new();
        let target = scratch.path().join("target");
        make_dir(&target, 0o700);
        let link = scratch.path().join("bridge-keys");
        symlink(&target, &link).expect("a link");
        let (sender, _events) = mpsc::sync_channel::<AgentEvent>(4);
        let (output, lines) = captured();
        let _listener = listen(scratch.path(), Some(&link), sender, &output).expect("listening");
        assert_eq!(
            lines_of(&lines),
            [format!(
                "the bridge's key directory cannot be used: it is a link or not a directory: \
                 {}; the agent channel listens",
                link.display()
            )]
        );
        assert!(
            fs::symlink_metadata(&link)
                .expect("the link")
                .file_type()
                .is_symlink()
        );
    }

    /// R6-81: each fault of the key directory has its own text, none names the socket, and
    /// each line ends by saying the agent channel listens.
    #[test]
    fn each_fault_of_the_key_directory_has_its_own_text() {
        let faults = [
            DirFault::Unreadable,
            DirFault::NotADirectory,
            DirFault::Mode,
            DirFault::Owner,
        ];
        let texts: std::collections::BTreeSet<&str> =
            faults.iter().map(|f| f.key_dir_text()).collect();
        assert_eq!(texts.len(), faults.len());
        for fault in faults {
            let line = key_dir_line(fault, Path::new("/k"));
            assert!(line.contains(fault.key_dir_text()), "{line}");
            assert!(line.ends_with(": /k; the agent channel listens"), "{line}");
            assert!(!line.contains("socket"), "{line}");
            assert!(!line.contains(problem_name(fault.problem())), "{line}");
        }
        assert_eq!(
            private_dir_fault(false, 0o700, 1, 1),
            Some(DirFault::NotADirectory)
        );
        assert_eq!(private_dir_fault(true, 0o755, 1, 1), Some(DirFault::Mode));
        assert_eq!(private_dir_fault(true, 0o700, 2, 1), Some(DirFault::Owner));
        assert_eq!(private_dir_fault(true, 0o700, 1, 1), None);
    }

    #[test]
    fn the_socket_is_removed_only_while_it_is_a_socket_of_this_user() {
        let scratch = Scratch::new();
        let (listener, _events, _lines) = listening(&scratch);
        assert!(listener.remove_socket());
        assert!(!scratch.socket().exists());
        fs::write(scratch.socket(), b"keep").expect("a file");
        assert!(!listener.remove_socket());
        assert_eq!(fs::read(scratch.socket()).expect("the file"), b"keep");
    }

    // --- The peer's user id and the accept ---

    #[test]
    fn bt16_the_peer_of_a_socket_pair_is_this_process_user() {
        let (one, other) = UnixStream::pair().expect("a pair");
        assert_eq!(peer_uid(&one).expect("the peer's user id"), own_euid());
        assert_eq!(peer_uid(&other).expect("the peer's user id"), own_euid());
    }

    #[test]
    fn admission_checks_the_user_first_then_the_caps() {
        let me = own_euid();
        let unreadable = Err(io::Error::from(ErrorKind::NotConnected));
        assert_eq!(admission(&Ok(me), me, 0, 0), Ok(()));
        assert_eq!(
            admission(&Ok(me), me, MAX_AGENT_CONNECTIONS - 1, MAX_HANDSHAKES - 1),
            Ok(())
        );
        assert_eq!(
            admission(&Ok(me.wrapping_add(1)), me, 0, 0),
            Err(HandshakeFailure::PeerUser)
        );
        assert_eq!(
            admission(&unreadable, me, 0, 0),
            Err(HandshakeFailure::PeerUser)
        );
        assert_eq!(
            admission(&Ok(me.wrapping_add(1)), me, MAX_AGENT_CONNECTIONS, 0),
            Err(HandshakeFailure::PeerUser),
            "the user is checked before the caps"
        );
        assert_eq!(
            admission(&Ok(me), me, MAX_AGENT_CONNECTIONS, 0),
            Err(HandshakeFailure::TooMany)
        );
        assert_eq!(
            admission(&Ok(me), me, 0, MAX_HANDSHAKES),
            Err(HandshakeFailure::TooMany)
        );
    }

    #[test]
    fn a_peer_of_another_user_is_refused_counted_and_never_announced() {
        // Another user's peer needs root, so the accept thread is started with another user id
        // than this process's: every real peer then differs (the seam is `start`'s `euid`).
        let scratch = Scratch::new();
        let bound = bind(scratch.path(), own_euid()).expect("bound");
        let (sender, events) = mpsc::sync_channel::<AgentEvent>(4);
        let (output, lines) = captured();
        let listener = start(bound, own_euid().wrapping_add(1), sender, output).expect("listening");
        let mut client = connect(&listener);
        assert!(read_to_end_within(&mut client, watchdog(handshake_time())).is_empty());
        wait_until(watchdog(handshake_time()), "the refusal is counted", || {
            listener.shared.counters.peer_user.load(Ordering::SeqCst) == 1
        });
        assert_eq!(
            listener.counters().take_refusals(),
            [(HandshakeFailure::PeerUser, 1)]
        );
        assert_eq!(listener.counters().open(), 0);
        assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn the_ninth_connection_in_a_handshake_is_refused_and_a_freed_place_is_reused() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        let mut clients = Vec::new();
        let mut writers = Vec::new();
        for n in 0..MAX_HANDSHAKES {
            clients.push(connect(&listener));
            let (connection, writer) = opened(&events);
            assert_eq!(
                connection,
                ConnectionId(FIRST_LISTENER_CONNECTION + u64::try_from(n).expect("small"))
            );
            // No deadline may end a place while the test runs.
            writer.prove();
            writers.push((connection, writer));
        }
        assert_eq!(listener.counters().in_handshake(), MAX_HANDSHAKES);
        let mut ninth = connect(&listener);
        assert!(read_to_end_within(&mut ninth, watchdog(handshake_time())).is_empty());
        wait_until(watchdog(handshake_time()), "the refusal is counted", || {
            listener.shared.counters.too_many.load(Ordering::SeqCst) == 1
        });
        assert_eq!(listener.counters().open(), MAX_HANDSHAKES);
        assert_eq!(
            listener.counters().take_refusals(),
            [(HandshakeFailure::TooMany, 1)]
        );
        // One place is freed the way the caller frees it: at the closing.
        hang_up(clients.remove(0));
        assert_eq!(closed(&events, watchdog(handshake_time())), writers[0].0);
        listener.counters().closed(true);
        let again = connect(&listener);
        let (connection, _writer) = opened(&events);
        assert_eq!(
            connection,
            // A refused stream takes no id.
            ConnectionId(FIRST_LISTENER_CONNECTION + u64::try_from(MAX_HANDSHAKES).expect("small"))
        );
        assert_eq!(listener.counters().in_handshake(), MAX_HANDSHAKES);
        assert!(listener.counters().take_refusals().is_empty());
        hang_up(again);
        for client in clients {
            hang_up(client);
        }
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn a_stopping_listener_refuses_with_no_count_and_no_event() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        listener.stop_accepting();
        let mut client = connect(&listener);
        assert!(read_to_end_within(&mut client, watchdog(handshake_time())).is_empty());
        assert!(listener.counters().take_refusals().is_empty());
        assert_eq!(listener.counters().open(), 0);
        assert!(matches!(
            events.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Timeout)
        ));
        assert!(lines_of(&lines).is_empty());
    }

    // --- The reader and its deadline ---

    #[test]
    fn a_silent_peer_is_closed_at_the_deadline() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        let start = Instant::now();
        let mut client = connect(&listener);
        let (connection, _writer) = opened(&events);
        assert_eq!(closed(&events, watchdog(handshake_time())), connection);
        let elapsed = start.elapsed();
        assert!(elapsed >= handshake_time(), "closed after {elapsed:?}");
        assert!(
            elapsed <= watchdog(handshake_time()),
            "closed after {elapsed:?}"
        );
        assert!(read_to_end_within(&mut client, Duration::from_secs(1)).is_empty());
        assert_eq!(
            listener.counters().take_refusals(),
            [(HandshakeFailure::TimedOut, 1)]
        );
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn a_peer_that_drips_a_byte_a_second_is_closed_at_the_same_total() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        let start = Instant::now();
        let client = connect(&listener);
        let (connection, _writer) = opened(&events);
        let dripping = client.try_clone().expect("a clone");
        let drip = thread::spawn(move || {
            let mut dripping = dripping;
            for _ in 0..10 {
                if dripping.write_all(b"x").is_err() {
                    return;
                }
                thread::sleep(Duration::from_secs(1));
            }
        });
        assert_eq!(closed(&events, watchdog(handshake_time())), connection);
        let elapsed = start.elapsed();
        assert!(elapsed >= handshake_time(), "closed after {elapsed:?}");
        assert!(
            elapsed <= watchdog(handshake_time()),
            "closed after {elapsed:?}"
        );
        assert_eq!(
            listener.counters().take_refusals(),
            [(HandshakeFailure::TimedOut, 1)]
        );
        hang_up(client);
        drip.join().expect("the drip ends");
        assert!(lines_of(&lines).is_empty());
    }

    /// Runs a reader on one end of a pair, in this thread, until it ends.
    fn read_pair(ours: UnixStream, deadline: Instant) -> (Vec<AgentEvent>, Arc<Shared>) {
        let shared = Arc::new(Shared::new(own_euid()));
        let (sender, events) = mpsc::sync_channel(16);
        Reader {
            stream: Arc::new(ours),
            connection: ConnectionId(FIRST_LISTENER_CONNECTION),
            deadline,
            events: sender,
            shared: Arc::clone(&shared),
        }
        .run();
        (events.try_iter().collect(), shared)
    }

    #[test]
    fn a_line_written_before_the_peer_closed_is_still_read() {
        let (ours, mut theirs) = UnixStream::pair().expect("a pair");
        theirs.write_all(b"{\"a\":1}\n").expect("a line");
        drop(theirs);
        let (events, shared) = read_pair(ours, after(Instant::now(), handshake_time()));
        assert_eq!(events.len(), 3, "{events:?}");
        assert!(matches!(
            &events[0],
            AgentEvent::Opened {
                writer: Some(_),
                ..
            }
        ));
        assert!(
            matches!(&events[1], AgentEvent::Line { line, .. } if line == b"{\"a\":1}"),
            "{events:?}"
        );
        assert!(matches!(&events[2], AgentEvent::Closed { .. }));
        assert!(shared.counters.take_refusals().is_empty());
    }

    #[test]
    fn a_deadline_that_passed_is_a_timeout_at_once() {
        let (ours, mut theirs) = UnixStream::pair().expect("a pair");
        theirs.write_all(b"{}\n").expect("a line");
        let start = Instant::now();
        let (events, shared) = read_pair(ours, Instant::now());
        assert!(start.elapsed() < handshake_time());
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(matches!(&events[0], AgentEvent::Opened { .. }));
        assert!(matches!(&events[1], AgentEvent::Closed { .. }));
        assert_eq!(
            shared.counters.take_refusals(),
            [(HandshakeFailure::TimedOut, 1)]
        );
        drop(theirs);
    }

    #[test]
    fn a_peer_that_closes_at_once_ends_quietly() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        let start = Instant::now();
        hang_up(connect(&listener));
        let (connection, _writer) = opened(&events);
        assert_eq!(closed(&events, watchdog(handshake_time())), connection);
        assert!(start.elapsed() < handshake_time(), "not at the deadline");
        assert!(listener.counters().take_refusals().is_empty());
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn a_proven_connection_has_no_deadline() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        let mut client = connect(&listener);
        let (connection, writer) = opened(&events);
        writer.prove();
        assert!(writer.is_proven());
        assert!(matches!(
            events.recv_timeout(watchdog(handshake_time())),
            Err(RecvTimeoutError::Timeout)
        ));
        client.write_all(b"{}\n").expect("a line");
        assert!(matches!(
            next(&events, watchdog(handshake_time())),
            AgentEvent::Line { connection: c, line } if c == connection && line == b"{}"
        ));
        hang_up(client);
        assert_eq!(closed(&events, watchdog(handshake_time())), connection);
        assert!(listener.counters().take_refusals().is_empty());
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn a_closing_connection_counts_no_timeout() {
        let flags = Flags::default();
        assert!(flags.counts_timeout());
        flags.closing.store(true, Ordering::SeqCst);
        assert!(!flags.counts_timeout());
        let flags = Flags::default();
        flags.proven.store(true, Ordering::SeqCst);
        assert!(!flags.counts_timeout());
    }

    /// The caller's close is reached by setting the closing flag alone, which the broker never
    /// does: `close` and `shutdown` set it and also end the stream, which ends the reader
    /// before its deadline. With the flag alone the reader reaches its deadline while the
    /// connection is being closed.
    #[test]
    fn a_reader_at_its_deadline_while_its_connection_closes_counts_nothing() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        let start = Instant::now();
        let client = connect(&listener);
        let (connection, writer) = opened(&events);
        writer.flags.closing.store(true, Ordering::SeqCst);
        assert_eq!(closed(&events, watchdog(handshake_time())), connection);
        let elapsed = start.elapsed();
        assert!(elapsed >= handshake_time(), "closed after {elapsed:?}");
        assert!(listener.counters().take_refusals().is_empty());
        hang_up(client);
        drop(writer);
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn an_oversized_line_is_reported_and_the_next_line_read() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        let client = connect(&listener);
        let (connection, _writer) = opened(&events);
        let mut writing = client.try_clone().expect("a clone");
        let write = thread::spawn(move || {
            let mut big = vec![b'a'; MAX_FRAME_BYTES + 1];
            big.push(b'\n');
            writing.write_all(&big).expect("the oversized line");
            writing.write_all(b"{}\n").expect("a line");
        });
        assert!(matches!(
            next(&events, watchdog(handshake_time())),
            AgentEvent::Oversized { connection: c } if c == connection
        ));
        assert!(matches!(
            next(&events, watchdog(handshake_time())),
            AgentEvent::Line { connection: c, line } if c == connection && line == b"{}"
        ));
        write.join().expect("written");
        hang_up(client);
        assert_eq!(closed(&events, watchdog(handshake_time())), connection);
        assert!(listener.counters().take_refusals().is_empty());
        assert!(lines_of(&lines).is_empty());
    }

    /// An event type whose conversion panics on a line: the reader then panics while it reads.
    #[derive(Debug)]
    struct PanicsOnALine(AgentEvent);

    impl From<AgentEvent> for PanicsOnALine {
        fn from(event: AgentEvent) -> Self {
            assert!(
                !matches!(event, AgentEvent::Line { .. }),
                "this test's reader panics at its first line"
            );
            PanicsOnALine(event)
        }
    }

    #[test]
    fn a_reader_that_panics_still_announces_its_end_and_the_counts_return_to_zero() {
        let scratch = Scratch::new();
        let (sender, events) = mpsc::sync_channel::<PanicsOnALine>(8);
        let (output, lines) = captured();
        let listener = listen(scratch.path(), None, sender, &output).expect("listening");
        let mut client = connect(&listener);
        let within = watchdog(handshake_time());
        let PanicsOnALine(AgentEvent::Opened {
            connection,
            writer: Some(_writer),
        }) = events.recv_timeout(within).expect("the opening")
        else {
            panic!("expected an opening with a writer");
        };
        assert_eq!(listener.counters().open(), 1);
        assert_eq!(listener.counters().in_handshake(), 1);
        client.write_all(b"{}\n").expect("a line");
        let PanicsOnALine(AgentEvent::Closed { connection: ended }) =
            events.recv_timeout(within).expect("the closing")
        else {
            panic!("expected the closing");
        };
        assert_eq!(ended, connection);
        assert!(
            read_to_end_within(&mut client, within).is_empty(),
            "shut down"
        );
        // The caller lowers the counts at the closing.
        listener.counters().closed(true);
        assert_eq!(listener.counters().open(), 0);
        assert_eq!(listener.counters().in_handshake(), 0);
        assert!(listener.counters().take_refusals().is_empty());
        assert!(lines_of(&lines).is_empty());
    }

    #[test]
    fn nothing_is_written_to_the_error_output_for_a_malformed_peer() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        let client = connect(&listener);
        let (connection, _writer) = opened(&events);
        let mut writing = client.try_clone().expect("a clone");
        let write = thread::spawn(move || {
            writing
                .write_all(b"\x00\xffnot json\n{\"unterminated\"")
                .expect("bytes");
            let mut big = vec![b'b'; MAX_FRAME_BYTES + 2];
            big.push(b'\n');
            writing.write_all(&big).expect("an oversized line");
            writing.write_all(b"\xff\xfe").expect("an unterminated end");
            let _ = writing.shutdown(Shutdown::Write);
        });
        loop {
            match next(&events, watchdog(handshake_time())) {
                AgentEvent::Closed { connection: c } => {
                    assert_eq!(c, connection);
                    break;
                }
                AgentEvent::Line { .. } | AgentEvent::Oversized { .. } => {}
                AgentEvent::Opened { .. } => panic!("a second opening"),
                AgentEvent::AcceptEnded => panic!("the accept thread ended"),
            }
        }
        write.join().expect("written");
        hang_up(client);
        assert!(lines_of(&lines).is_empty(), "{:?}", lines_of(&lines));
    }

    /// A reader on one end of a pair, run in a thread of its own: its events, its counts and
    /// its stream, which the test shares.
    struct Spawned {
        events: Receiver<AgentEvent>,
        shared: Arc<Shared>,
        stream: Arc<UnixStream>,
        thread: JoinHandle<()>,
    }

    impl Spawned {
        fn start(ours: UnixStream, deadline: Instant) -> Spawned {
            let shared = Arc::new(Shared::new(own_euid()));
            let stream = Arc::new(ours);
            let (sender, events) = mpsc::sync_channel(16);
            let reader = Reader {
                stream: Arc::clone(&stream),
                connection: ConnectionId(FIRST_LISTENER_CONNECTION),
                deadline,
                events: sender,
                shared: Arc::clone(&shared),
            };
            let thread = thread::Builder::new()
                .name("test-reader".to_owned())
                .spawn(move || reader.run())
                .expect("a reader thread");
            Spawned {
                events,
                shared,
                stream,
                thread,
            }
        }

        /// The stream's own read timeout, as the reader last set it.
        fn read_timeout(&self) -> Option<Duration> {
            self.stream.read_timeout().expect("the read timeout")
        }

        /// Waits for the next event, which must be the line `line`.
        fn line(&self, line: &[u8]) {
            match next(&self.events, watchdog(handshake_time())) {
                AgentEvent::Line { line: read, .. } => assert_eq!(read, line),
                other => panic!("expected a line, got {other:?}"),
            }
        }
    }

    #[test]
    fn every_read_waits_at_most_the_poll_before_and_after_the_proof() {
        let (ours, mut theirs) = UnixStream::pair().expect("a pair");
        let began = Instant::now();
        let deadline = after(began, handshake_time());
        let spawned = Spawned::start(ours, deadline);
        let (_connection, writer) = opened(&spawned.events);
        theirs.write_all(b"{\"n\":0}\n").expect("a line");
        spawned.line(b"{\"n\":0}");
        let before = spawned.read_timeout().expect("a timeout before the proof");
        assert!(
            before <= poll_time().min(deadline.duration_since(began)),
            "{before:?} before the proof"
        );
        writer.prove();
        // The read that returns this line may have begun before the proof; the next one began
        // after it.
        theirs.write_all(b"{\"n\":1}\n").expect("a line");
        spawned.line(b"{\"n\":1}");
        theirs.write_all(b"{\"n\":2}\n").expect("a line");
        spawned.line(b"{\"n\":2}");
        let proven = spawned.read_timeout().expect("a timeout after the proof");
        assert!(proven <= poll_time(), "{proven:?} after the proof");
        hang_up(theirs);
        assert!(matches!(
            next(&spawned.events, watchdog(poll_time())),
            AgentEvent::Closed { .. }
        ));
        spawned.thread.join().expect("the reader ends");
        assert!(spawned.shared.counters.take_refusals().is_empty());
        drop(writer);
    }

    #[test]
    fn a_deadline_shorter_than_the_poll_bounds_the_read_and_is_counted_once() {
        let (ours, mut theirs) = UnixStream::pair().expect("a pair");
        let time = poll_time() / 4;
        let began = Instant::now();
        let spawned = Spawned::start(ours, after(began, time));
        let (connection, writer) = opened(&spawned.events);
        theirs.write_all(b"{}\n").expect("a line");
        spawned.line(b"{}");
        let left = spawned.read_timeout().expect("a timeout before the proof");
        assert!(left <= time, "{left:?} with {time:?} in all");
        assert_eq!(closed(&spawned.events, watchdog(time)), connection);
        let elapsed = began.elapsed();
        assert!(elapsed >= time, "closed after {elapsed:?}");
        spawned.thread.join().expect("the reader ends");
        assert_eq!(
            spawned.shared.counters.take_refusals(),
            [(HandshakeFailure::TimedOut, 1)]
        );
        drop(writer);
        drop(theirs);
    }

    /// A stress run of the end that a waiting read can miss on macOS: in each round the peer of
    /// a proven connection writes a frame, shuts its socket down in both directions and keeps
    /// its descriptor. The reader's closing must come within two polls. It prints how many
    /// rounds took longer than 100 ms: those are the ends a read missed and the poll caught.
    #[test]
    #[ignore = "a stress run; run it by name"]
    fn a_peer_that_shuts_down_both_directions_and_keeps_its_descriptor_is_closed_in_time() {
        const ROUNDS: u32 = 30_000;
        let within = 2 * poll_time();
        let mut late = 0_u32;
        let mut longest = Duration::ZERO;
        for _ in 0..ROUNDS {
            let (ours, mut theirs) = UnixStream::pair().expect("a pair");
            let spawned = Spawned::start(ours, after(Instant::now(), handshake_time()));
            let (connection, writer) = opened(&spawned.events);
            writer.prove();
            theirs.write_all(b"{}\n").expect("a frame");
            let _ = theirs.shutdown(Shutdown::Both);
            let shut = Instant::now();
            assert!(matches!(
                next(&spawned.events, within),
                AgentEvent::Line { .. }
            ));
            assert_eq!(closed(&spawned.events, within), connection);
            let took = shut.elapsed();
            assert!(took <= within, "closed {took:?} after the shutdown");
            longest = longest.max(took);
            if took > Duration::from_millis(100) {
                late += 1;
            }
            spawned.thread.join().expect("the reader ends");
            drop(writer);
            drop(theirs);
        }
        println!(
            "{late} of {ROUNDS} rounds needed longer than 100 ms to close; the longest took \
             {longest:?}"
        );
    }

    // --- The writer ---

    /// A writer on one end of a pair, and the other end.
    fn writer_pair() -> (AgentWriter, UnixStream) {
        let (ours, theirs) = UnixStream::pair().expect("a pair");
        let writer = AgentWriter::start(Arc::new(ours), Arc::new(Flags::default()))
            .expect("a writer thread");
        (writer, theirs)
    }

    /// One frame of `MAX_FRAME_BYTES` with its line feed, larger than any socket buffer.
    fn big_frame() -> String {
        let mut line = "a".repeat(MAX_FRAME_BYTES - 1);
        line.push('\n');
        line
    }

    fn wait_finished(writer: &AgentWriter, within: Duration) {
        wait_until(within, "the writer ends", || writer.is_finished());
    }

    #[test]
    fn frames_leave_in_order_and_a_close_lets_the_queued_frames_out_first() {
        let (mut writer, mut theirs) = writer_pair();
        for n in 0..5 {
            writer.send(format!("{{\"n\":{n}}}\n")).expect("queued");
        }
        writer.close();
        assert!(!writer.is_open());
        assert_eq!(writer.send("{}\n".to_owned()), Err(NotQueued));
        let read = read_to_end_within(&mut theirs, watchdog(write_time()));
        assert_eq!(
            String::from_utf8(read).expect("text"),
            "{\"n\":0}\n{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n{\"n\":4}\n"
        );
        wait_finished(&writer, watchdog(write_time()));
    }

    #[test]
    fn a_full_queue_refuses_a_frame_and_still_takes_the_close() {
        let (mut writer, mut theirs) = writer_pair();
        // The first frame fills the socket and waits, unread, inside the writer.
        writer.send(big_frame()).expect("queued");
        for _ in 1..WRITER_QUEUE_FRAMES {
            writer.send("{}\n".to_owned()).expect("queued");
        }
        assert_eq!(writer.send("{}\n".to_owned()), Err(NotQueued));
        writer.close();
        // Only a queued close lets every frame out; a shutdown in its place would cut them.
        let read = read_to_end_within(&mut theirs, watchdog(write_time()));
        let mut expected = big_frame();
        expected.push_str(&"{}\n".repeat(WRITER_QUEUE_FRAMES - 1));
        assert_eq!(read.len(), expected.len());
        assert!(read == expected.as_bytes(), "the frames in order");
        wait_finished(&writer, watchdog(write_time()));
    }

    #[test]
    fn a_writer_channel_holds_a_full_queue_and_one_close() {
        let (sender, _receiver) = writer_channel();
        for _ in 0..WRITER_QUEUE_FRAMES {
            sender
                .try_send(WriterMsg::Frame("{}\n".to_owned()))
                .expect("a frame fits");
        }
        sender.try_send(WriterMsg::Close).expect("the close fits");
        assert!(sender.try_send(WriterMsg::Close).is_err(), "no more fits");
    }

    #[test]
    fn dropping_a_writer_closes_its_connection() {
        let (writer, mut theirs) = writer_pair();
        let flags = Arc::clone(&writer.flags);
        let queue = Arc::clone(&writer.queue);
        for n in 0..3 {
            writer.send(format!("{{\"n\":{n}}}\n")).expect("queued");
        }
        drop(writer);
        assert!(!flags.counts_timeout(), "the reader counts no timeout");
        assert!(
            queue.closed_at.get().is_some(),
            "the queued frames share one time"
        );
        let read = read_to_end_within(&mut theirs, watchdog(write_time()));
        assert_eq!(
            String::from_utf8(read).expect("text"),
            "{\"n\":0}\n{\"n\":1}\n{\"n\":2}\n"
        );
    }

    #[test]
    fn a_queue_full_by_bytes_refuses_a_frame() {
        let (mut writer, theirs) = writer_pair();
        for _ in 0..WRITER_QUEUE_BYTES / MAX_FRAME_BYTES {
            writer.send(big_frame()).expect("queued");
        }
        assert_eq!(writer.send("{}\n".to_owned()), Err(NotQueued));
        writer.shutdown();
        wait_finished(&writer, watchdog(write_time()));
        drop(theirs);
    }

    #[test]
    fn a_peer_that_never_reads_is_closed_at_the_write_deadline() {
        let (mut writer, mut theirs) = writer_pair();
        let start = Instant::now();
        writer.send(big_frame()).expect("queued");
        writer.send("{}\n".to_owned()).expect("queued");
        writer.close();
        wait_finished(&writer, watchdog(write_time()));
        let elapsed = start.elapsed();
        assert!(elapsed >= write_time(), "ended after {elapsed:?}");
        let read = read_to_end_within(&mut theirs, watchdog(write_time()));
        assert!(read.len() < MAX_FRAME_BYTES, "the frame was cut off");
    }

    /// Once the assertions are made, the slow peer reads what is left without its sleeps
    /// (R6-85): on Linux the pair holds about 200 KiB, which would take the slow peer about
    /// 40 s.
    #[test]
    fn a_peer_that_reads_slowly_is_closed_at_the_deadline_of_the_frame() {
        let (writer, theirs) = writer_pair();
        // A read that misses the end still returns at its timeout, so the join below ends.
        theirs
            .set_read_timeout(Some(watchdog(write_time())))
            .expect("a timeout");
        let done = Arc::new(AtomicBool::new(false));
        let slow = thread::spawn({
            let done = Arc::clone(&done);
            move || {
                let mut theirs = theirs;
                let mut buf = [0; 1024];
                loop {
                    match theirs.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(_) if !done.load(Ordering::SeqCst) => {
                            thread::sleep(Duration::from_millis(200));
                        }
                        Ok(_) => {}
                    }
                }
            }
        });
        let start = Instant::now();
        writer.send(big_frame()).expect("queued");
        wait_finished(&writer, watchdog(write_time()));
        let elapsed = start.elapsed();
        assert!(elapsed >= write_time(), "ended after {elapsed:?}");
        done.store(true, Ordering::SeqCst);
        slow.join().expect("the reader ends");
    }

    #[test]
    fn a_writer_whose_peer_closed_ends() {
        let (writer, theirs) = writer_pair();
        drop(theirs);
        writer.send("{}\n".to_owned()).expect("queued");
        wait_finished(&writer, watchdog(write_time()));
    }

    // --- The end of a stream, as a peer that waits in a read sees it ---
    //
    // In each test below a peer waits in a blocking read with no timeout from before anything
    // is written. The listener ends the stream one of its ways, the test does what the shell
    // does at the closing, and the peer must then read the end. On macOS a shutdown alone can
    // leave such a peer waiting while a descriptor of the stream stays open; the end arrives
    // once the listener has let go of the stream and its last descriptor is closed.

    /// How many times each way of ending a stream is tried.
    const END_ROUNDS: usize = 20;

    /// A peer that reads its stream to the end with blocking reads and no timeout, in a thread
    /// of its own.
    struct WaitingPeer(Receiver<io::Result<Vec<u8>>>);

    impl WaitingPeer {
        fn start(stream: UnixStream) -> WaitingPeer {
            assert_eq!(
                stream.read_timeout().expect("the read timeout"),
                None,
                "the peer waits with no timeout"
            );
            let (done, ended) = mpsc::channel();
            thread::Builder::new()
                .name("test-peer".to_owned())
                .spawn(move || {
                    let mut stream = stream;
                    let mut bytes = Vec::new();
                    let read = stream.read_to_end(&mut bytes).map(|_| bytes);
                    let _ = done.send(read);
                })
                .expect("a peer thread");
            WaitingPeer(ended)
        }

        /// The bytes read once the peer saw the end, within `within`. A peer that missed the end
        /// is never woken and its thread is left behind: the test fails through the channel's
        /// timeout and never joins it.
        fn end_within(&self, within: Duration) -> Vec<u8> {
            match self.0.recv_timeout(within) {
                Ok(read) => read.expect("the end, not an error"),
                Err(_) => panic!("the peer waited in its read for {within:?} and saw no end"),
            }
        }
    }

    /// An ended stream is ended at once for its peer and for itself: the peer reads the end
    /// without waiting, and a write on the ended stream fails. Both orders of the shutdown give
    /// this, so it does not show the order.
    #[test]
    fn an_ended_stream_reads_the_end_at_once_and_takes_no_write() {
        let (ours, mut theirs) = UnixStream::pair().expect("a pair");
        end_stream(&ours);
        theirs.set_nonblocking(true).expect("no waiting");
        let mut buf = [0; 16];
        assert_eq!(theirs.read(&mut buf).expect("the end"), 0);
        assert!(
            (&ours).write_all(b"{}\n").is_err(),
            "an ended stream takes no write"
        );
    }

    /// Gives a peer just started the time to wait in its read.
    fn let_the_peer_wait() {
        thread::sleep(Duration::from_millis(5));
    }

    /// A refused stream: the accept thread ends it and drops its only descriptor, so the end
    /// arrives with nothing more from the test. The refusal can come before the peer begins
    /// its read; then the peer reads the end at once.
    #[test]
    fn a_waiting_peer_sees_the_end_once_the_listener_lets_go_of_a_refused_stream() {
        let scratch = Scratch::new();
        let (listener, events, lines) = listening(&scratch);
        listener.stop_accepting();
        for _ in 0..END_ROUNDS {
            let peer = WaitingPeer::start(connect(&listener));
            assert!(peer.end_within(watchdog(handshake_time())).is_empty());
        }
        assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(lines_of(&lines).is_empty());
    }

    /// A close lets the queued frames out and the writer thread ends the stream and lets go of
    /// it. As the shell does at the closing, the test waits for the writer thread to end and
    /// drops the writer, whose descriptor is then the last: the peer reads the frames and the
    /// end.
    #[test]
    fn a_waiting_peer_sees_the_end_once_the_listener_lets_go_after_a_close() {
        for _ in 0..END_ROUNDS {
            let (mut writer, theirs) = writer_pair();
            let peer = WaitingPeer::start(theirs);
            let_the_peer_wait();
            for n in 0..3 {
                writer.send(format!("{{\"n\":{n}}}\n")).expect("queued");
            }
            writer.close();
            wait_finished(&writer, watchdog(write_time()));
            assert_eq!(Arc::strong_count(&writer.stream), 1, "the thread let go");
            drop(writer);
            assert_eq!(
                String::from_utf8(peer.end_within(watchdog(write_time()))).expect("text"),
                "{\"n\":0}\n{\"n\":1}\n{\"n\":2}\n"
            );
        }
    }

    /// A writer's shutdown ends the stream with no frame, and its thread ends and lets go of
    /// it. As the shell does at the closing, the test waits for the thread and drops the
    /// writer: the peer reads the end.
    #[test]
    fn a_waiting_peer_sees_the_end_once_the_listener_lets_go_after_a_shutdown() {
        for _ in 0..END_ROUNDS {
            let (mut writer, theirs) = writer_pair();
            let peer = WaitingPeer::start(theirs);
            let_the_peer_wait();
            writer.shutdown();
            wait_finished(&writer, watchdog(write_time()));
            assert_eq!(Arc::strong_count(&writer.stream), 1, "the thread let go");
            drop(writer);
            assert!(peer.end_within(watchdog(write_time())).is_empty());
        }
    }

    /// The write deadline's watcher ends a stream whose deadline passes and lets go of it.
    /// Here no frame is being written, so the peer waits in its read when the watcher ends the
    /// stream. The test's own descriptor stands for those of the writer thread and the writer,
    /// which the closing lets go of: once the watcher has let go, the test drops it, and the
    /// peer reads the end.
    #[test]
    fn a_waiting_peer_sees_the_end_once_the_listener_lets_go_after_the_write_deadline() {
        let deadlines = write_deadlines().expect("the watcher");
        for _ in 0..END_ROUNDS {
            let (ours, theirs) = UnixStream::pair().expect("a pair");
            let ours = Arc::new(ours);
            let peer = WaitingPeer::start(theirs);
            let_the_peer_wait();
            let watched = Arc::clone(&deadlines)
                .watch(&ours, after(Instant::now(), Duration::from_millis(10)));
            wait_until(watchdog(write_time()), "the watcher lets go", || {
                Arc::strong_count(&ours) == 1
            });
            assert!((&*ours).write_all(b"{}\n").is_err(), "the watcher ended it");
            drop(watched);
            drop(ours);
            assert!(peer.end_within(watchdog(write_time())).is_empty());
        }
    }

    /// The reader's end at its deadline: the reader ends the stream, lets go of it and
    /// announces the closing. As the shell does at the closing, the test drops the
    /// connection's writer, taken from the opening, and its own descriptor; the writer thread
    /// then ends and lets go, and the peer reads the end.
    #[test]
    fn a_waiting_peer_sees_the_end_once_the_listener_lets_go_after_the_reader_ends() {
        for _ in 0..END_ROUNDS {
            let (ours, theirs) = UnixStream::pair().expect("a pair");
            let peer = WaitingPeer::start(theirs);
            let_the_peer_wait();
            let spawned = Spawned::start(ours, after(Instant::now(), Duration::from_millis(10)));
            let (connection, writer) = opened(&spawned.events);
            assert_eq!(
                closed(&spawned.events, watchdog(handshake_time())),
                connection
            );
            spawned.thread.join().expect("the reader ends");
            assert_eq!(
                spawned.shared.counters.take_refusals(),
                [(HandshakeFailure::TimedOut, 1)]
            );
            drop(spawned.stream);
            drop(writer);
            assert!(peer.end_within(watchdog(write_time())).is_empty());
        }
    }

    /// R6-90: a reader whose closing nobody takes lets go of the stream before it waits to
    /// send it. The reader's channel has one place; the test takes the opening, with the
    /// connection's writer, and fills that place, and nobody takes an event after that. The
    /// writer's shutdown ends the stream the listener's way; as the shell does at the closing,
    /// the test waits for the writer thread to end and drops the writer. The reader then
    /// reads the end and waits to send its closing, holding no descriptor of the stream: the
    /// stream is closed and the peer reads the end while the reader still waits.
    #[test]
    fn a_waiting_peer_sees_the_end_while_the_reader_waits_to_announce_its_closing() {
        for _ in 0..END_ROUNDS {
            let (ours, theirs) = UnixStream::pair().expect("a pair");
            let peer = WaitingPeer::start(theirs);
            let_the_peer_wait();
            let stream = Arc::new(ours);
            let held = Arc::downgrade(&stream);
            let (sender, events) = mpsc::sync_channel(1);
            let filler = sender.clone();
            let reader = Reader {
                stream,
                connection: ConnectionId(FIRST_LISTENER_CONNECTION),
                deadline: after(Instant::now(), handshake_time()),
                events: sender,
                shared: Arc::new(Shared::new(own_euid())),
            };
            let thread = thread::Builder::new()
                .name("test-reader".to_owned())
                .spawn(move || reader.run())
                .expect("a reader thread");
            let (connection, mut writer) = opened(&events);
            filler
                .try_send(AgentEvent::Oversized { connection })
                .expect("the channel's one place");

            writer.shutdown();
            wait_finished(&writer, watchdog(write_time()));
            drop(writer);
            assert!(peer.end_within(watchdog(handshake_time())).is_empty());
            wait_until(watchdog(write_time()), "the stream is closed", || {
                held.strong_count() == 0
            });
            assert!(!thread.is_finished(), "the reader still waits to send");

            assert!(matches!(
                next(&events, watchdog(write_time())),
                AgentEvent::Oversized { .. }
            ));
            assert_eq!(closed(&events, watchdog(write_time())), connection);
            thread.join().expect("the reader ends");
        }
    }

    // --- The review's seams (R6-80, R6-82, R6-83, R6-86) ---

    /// R6-80: the accept thread's guard raises the end and then sends one event, never
    /// waiting on the channel: with a free place the event arrives; with a full channel the
    /// guard still returns at once, and the end is raised.
    #[test]
    fn the_accept_thread_s_guard_raises_its_end_and_sends_one_event_without_waiting() {
        let shared = Shared::new(own_euid());
        let (sender, events) = mpsc::sync_channel::<AgentEvent>(1);
        drop(AcceptEnded {
            shared: &shared,
            events: &sender,
        });
        assert!(shared.accept_ended.load(Ordering::SeqCst));
        assert!(matches!(events.try_recv(), Ok(AgentEvent::AcceptEnded)));
        assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));

        let shared = Shared::new(own_euid());
        sender
            .try_send(AgentEvent::Oversized {
                connection: ConnectionId(FIRST_LISTENER_CONNECTION),
            })
            .expect("the channel's one place");
        let began = Instant::now();
        drop(AcceptEnded {
            shared: &shared,
            events: &sender,
        });
        assert!(began.elapsed() < Duration::from_secs(1), "the guard waited");
        assert!(shared.accept_ended.load(Ordering::SeqCst));
        assert!(matches!(
            events.try_recv(),
            Ok(AgentEvent::Oversized { .. })
        ));
        assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }

    /// R6-82: two frames use one watcher: the process's watcher is started once and kept.
    #[test]
    fn two_frames_use_one_watcher() {
        let first = write_deadlines().expect("the watcher");
        let second = write_deadlines().expect("the watcher");
        assert!(Arc::ptr_eq(&first, &second));
    }

    /// R6-82: a watched write's entry is removed when its guard is dropped, also after the
    /// caller let go of its own handle of the watcher.
    #[test]
    fn a_watched_write_s_entry_is_removed_when_the_write_ends() {
        let watcher = Arc::new(WriteDeadlines::default());
        let (ours, _theirs) = UnixStream::pair().expect("a pair");
        let ours = Arc::new(ours);
        let watched = Arc::clone(&watcher).watch(&ours, after(Instant::now(), write_time()));
        let id = watched.id;
        assert!(watcher.lock().streams.contains_key(&id));
        assert_eq!(Arc::strong_count(&ours), 2, "the entry holds the stream");
        let kept = Arc::downgrade(&watcher);
        drop(watcher);
        drop(watched);
        let watcher = kept.upgrade();
        assert!(
            watcher.is_none(),
            "the guard held the watcher, and let go of it"
        );
        assert_eq!(Arc::strong_count(&ours), 1, "the entry was removed");
    }

    /// R6-82: a watcher whose thread did not start is not kept: the next frame tries again.
    /// The first failure writes one fixed line; later failures write none. Once a start
    /// succeeds, that watcher is kept and no start is tried again. The starts are the test's:
    /// none makes a thread fail.
    #[test]
    fn a_watcher_that_did_not_start_is_tried_again_and_its_failure_is_one_line() {
        let slot = Mutex::new(WatcherSlot {
            watcher: None,
            reported: false,
        });
        let lines = Mutex::new(Vec::new());
        let note = |line: &str| lines.lock().expect("the lines").push(line.to_owned());
        let fail = |_: Arc<WriteDeadlines>| Err(io::Error::other("no thread"));
        assert!(watcher_in(&slot, fail, note).is_none());
        assert!(watcher_in(&slot, fail, note).is_none());
        assert_eq!(*lines.lock().expect("the lines"), [WATCHER_FAILED]);
        let started = watcher_in(&slot, |_| Ok(()), note).expect("a watcher");
        let kept = watcher_in(&slot, |_| panic!("no second start"), note).expect("the watcher");
        assert!(Arc::ptr_eq(&started, &kept));
        assert_eq!(lines.lock().expect("the lines").len(), 1);
    }

    /// R6-91: the line of a watcher that did not start is written after the slot's lock is
    /// released, so a slow error output holds no other writer.
    #[test]
    fn a_watcher_s_failure_line_is_written_outside_the_slot_s_lock() {
        let slot = Mutex::new(WatcherSlot {
            watcher: None,
            reported: false,
        });
        let free = AtomicBool::new(false);
        let note = |_: &str| free.store(slot.try_lock().is_ok(), Ordering::SeqCst);
        assert!(watcher_in(&slot, |_| Err(io::Error::other("no thread")), note).is_none());
        assert!(
            free.load(Ordering::SeqCst),
            "the lock was held while the line was written"
        );
    }

    /// R6-83: once the caller closes a connection, the lines its reader still reads are not
    /// sent; the closing is announced as before. The peer's lines are all buffered before the
    /// reader starts, so its first read takes them at once, and at the close the reader holds
    /// far more lines than its channel's places.
    #[test]
    fn a_closing_connection_s_further_lines_give_no_line_event_before_its_closing() {
        const LINES: usize = 1_500;
        let (ours, mut theirs) = UnixStream::pair().expect("a pair");
        theirs
            .write_all("{}\n".repeat(LINES).as_bytes())
            .expect("the lines");
        let spawned = Spawned::start(ours, after(Instant::now(), handshake_time()));
        let (connection, mut writer) = opened(&spawned.events);
        spawned.line(b"{}");
        writer.close();
        // At most the lines in the channel and the one the reader is sending as the close
        // comes.
        let mut after_close = 0;
        loop {
            match next(&spawned.events, watchdog(write_time())) {
                AgentEvent::Line { .. } => after_close += 1,
                AgentEvent::Closed { connection: c } => {
                    assert_eq!(c, connection);
                    break;
                }
                other => panic!("expected a line or the closing, got {other:?}"),
            }
        }
        assert!(after_close <= 16 + 1, "{after_close} lines after the close");
        spawned.thread.join().expect("the reader ends");
        assert!(spawned.shared.counters.take_refusals().is_empty());
        drop(writer);
        drop(theirs);
    }

    /// R6-86, R6-73: the second look at the run directory: the same directory passes; a
    /// directory swapped in at its path, with the right mode, does not; nor does a missing one.
    #[test]
    fn the_second_look_finds_a_run_directory_swapped_between_the_looks() {
        let scratch = Scratch::new();
        let euid = own_euid();
        let first = private_dir(&scratch.run(), euid).expect("run/");
        assert!(still_the_dir(&scratch.run(), &first, euid));
        fs::rename(scratch.run(), scratch.path().join("moved")).expect("moved away");
        assert!(!still_the_dir(&scratch.run(), &first, euid));
        make_dir(&scratch.run(), 0o700);
        assert!(!still_the_dir(&scratch.run(), &first, euid));
    }

    /// R6-86, R6-65: the accept loop writes one line when accepting starts to fail and one when
    /// it works again, and nothing while its state stays.
    #[test]
    fn the_accept_loop_writes_a_line_only_when_its_error_state_changes() {
        let (output, lines) = captured();
        let mut failing = false;
        let error = io::Error::from_raw_os_error(nix::errno::Errno::EMFILE as i32);
        note_accept(&mut failing, None, &output);
        assert!(lines_of(&lines).is_empty());
        note_accept(&mut failing, Some(&error), &output);
        note_accept(&mut failing, Some(&error), &output);
        assert!(failing);
        note_accept(&mut failing, None, &output);
        note_accept(&mut failing, None, &output);
        assert!(!failing);
        note_accept(&mut failing, Some(&error), &output);
        let lines = lines_of(&lines);
        assert_eq!(lines.len(), 3, "{lines:?}");
        let failed = format!(
            "the agent channel could not accept a connection, and tries again every \
             {ACCEPT_RETRY_MS} ms: {error}"
        );
        assert_eq!(lines[0], failed);
        assert_eq!(lines[1], "the agent channel accepts connections again");
        assert_eq!(lines[2], failed);
    }

    /// R6-86, R6-59: when a reader's thread cannot be started, the accept thread lowers the
    /// counts it raised and the peer reads the end while the stream is still held; when it
    /// started, nothing changes and the stream stays open.
    #[test]
    fn a_reader_that_cannot_be_started_undoes_the_counts_and_refuses_the_stream() {
        let counters = Counters::default();
        counters.entered();
        counters.entered();
        let (ours, mut theirs) = UnixStream::pair().expect("a pair");
        reader_started(&Ok(()), &counters, &ours);
        assert_eq!((counters.open(), counters.in_handshake()), (2, 2));
        theirs
            .set_nonblocking(true)
            .expect("a stream that does not wait");
        let mut byte = [0_u8; 1];
        let still_open = theirs.read(&mut byte).expect_err("no data and no end");
        assert_eq!(
            still_open.kind(),
            ErrorKind::WouldBlock,
            "the stream stays open"
        );
        theirs.set_nonblocking(false).expect("a stream that waits");
        let failed: io::Result<()> = Err(io::Error::other("no thread"));
        reader_started(&failed, &counters, &ours);
        assert_eq!((counters.open(), counters.in_handshake()), (1, 1));
        assert!(
            read_to_end_within(&mut theirs, Duration::from_secs(1)).is_empty(),
            "the end arrives while the stream is still held"
        );
        drop(ours);
        assert!(counters.take_refusals().is_empty());
    }
}
