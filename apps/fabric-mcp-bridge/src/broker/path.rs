//! The socket's path (W06 4.1), and why there is no connection. No platform code: the
//! command line checks `--key-dir` against the installed path on every system (W06 14.1 B6).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The installed broker's data directory under `HOME` (W06 4.1; W04 D28).
pub const INSTALLED_DATA_DIR: &str =
    "Library/Application Support/ai.paracels.fabric.calendar/broker";
/// The socket's name in the data directory's `run` directory.
pub const SOCKET_NAME: &str = "agent.sock";

/// Why there is no connection. Each names the check that failed, in fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketError {
    NoHome,
    NoName,
    DirectoryMissing,
    NotDirectory,
    DirectoryMode,
    DirectoryOwner,
    SocketMissing,
    NotSocket,
    SocketMode,
    SocketOwner,
    Refused,
}

impl SocketError {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            SocketError::NoHome => "HOME is not set to an absolute path",
            SocketError::NoName => "the socket path has no directory or name",
            SocketError::DirectoryMissing => "the socket's directory cannot be entered",
            SocketError::NotDirectory => "the socket's directory is not a directory",
            SocketError::DirectoryMode => "the socket's directory's mode is not 0700",
            SocketError::DirectoryOwner => "the socket's directory belongs to another user",
            SocketError::SocketMissing => "there is no socket",
            SocketError::NotSocket => "agent.sock is not a socket",
            SocketError::SocketMode => "the socket's mode is not 0600",
            SocketError::SocketOwner => "the socket belongs to another user",
            SocketError::Refused => "the connection was refused",
        }
    }
}

/// The installed socket, `$HOME/<INSTALLED_DATA_DIR>/run/agent.sock`.
pub fn installed_socket_path(home: Option<&OsStr>) -> Result<PathBuf, SocketError> {
    let home = home
        .map(Path::new)
        .filter(|h| h.is_absolute())
        .ok_or(SocketError::NoHome)?;
    Ok(home.join(INSTALLED_DATA_DIR).join("run").join(SOCKET_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    // s01: the path from HOME; no HOME is a refusal. A home such as `/Users/someone` is an
    // absolute path only on a Unix system, so that check runs there; this module is compiled
    // on every system since phase 2, and the refusals hold on each.
    #[test]
    fn s01_installed_path() {
        #[cfg(unix)]
        assert_eq!(
            installed_socket_path(Some(OsStr::new("/Users/someone"))),
            Ok(PathBuf::from(
                "/Users/someone/Library/Application Support/ai.paracels.fabric.calendar/broker/run/agent.sock"
            ))
        );
        assert_eq!(installed_socket_path(None), Err(SocketError::NoHome));
        assert_eq!(
            installed_socket_path(Some(OsStr::new(""))),
            Err(SocketError::NoHome)
        );
        assert_eq!(
            installed_socket_path(Some(OsStr::new("relative"))),
            Err(SocketError::NoHome)
        );
    }
}
