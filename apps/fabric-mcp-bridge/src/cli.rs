//! The command line (W06 2.2).
//!
//! ```text
//! fabric-mcp-bridge --enrollment <id> [--socket <path> [--key-dir <dir>]]
//! fabric-mcp-bridge code --enrollment <id> [--socket <path> | --key-dir <dir>]
//! fabric-mcp-bridge config --client <claude-desktop|claude-code|codex> --enrollment <id>
//!                   [--socket <path> [--key-dir <dir>]]
//! fabric-mcp-bridge --version
//! ```
//!
//! `--socket` and `--key-dir` exist only in debug builds (A23, W06 14.1 B6). Serving and
//! `config` take no flag, `--socket` alone, or both; `code` takes no flag or one of them.
//! `--key-dir` with the installed socket's path is refused: a key in a file must not reach an
//! installed broker. Whether this is a debug build and the installed socket's path are
//! parameters of [`parse`], so every form is tested in one run. A wrong command line is exit
//! 64 before anything is read from stdin.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use fabric_desktop_contracts::scalar::Id;

use crate::config_text::Client;

/// The exit code for a wrong command line (`EX_USAGE`).
pub const EXIT_USAGE: u8 = 64;

/// The debug seams of serving and `config`: the socket, and the key directory only with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seams {
    pub socket: PathBuf,
    pub key_dir: Option<PathBuf>,
}

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Serve MCP on stdin and stdout.
    Serve {
        enrollment: Id,
        seams: Option<Seams>,
    },
    /// Print the pairing code: from the key file of `key_dir`, or, without it, from the
    /// Keychain after a connect to `socket` or the installed socket (W06 14.1 B12). At most
    /// one of the two is given.
    Code {
        enrollment: Id,
        socket: Option<PathBuf>,
        key_dir: Option<PathBuf>,
    },
    /// Print the configuration text.
    Config {
        client: Client,
        enrollment: Id,
        seams: Option<Seams>,
    },
    /// Print the version.
    Version,
}

/// Why the command line is wrong. The messages are fixed and never repeat an argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliError {
    NotUtf8,
    Unknown,
    Repeated,
    MissingValue,
    MissingEnrollment,
    BadEnrollment,
    MissingClient,
    BadClient,
    DebugOnly,
    NotAbsolute,
    KeyDirAlone,
    CodeBoth,
    KeyDirInstalled,
}

impl CliError {
    /// Every wrong command line is exit 64.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        EXIT_USAGE
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            CliError::NotUtf8 => "an argument is not UTF-8",
            CliError::Unknown => "an argument is not known",
            CliError::Repeated => "an option is given twice",
            CliError::MissingValue => "an option has no value",
            CliError::MissingEnrollment => "--enrollment is missing",
            CliError::BadEnrollment => "the enrollment id is not an id",
            CliError::MissingClient => "--client is missing",
            CliError::BadClient => "--client is not claude-desktop, claude-code or codex",
            CliError::DebugOnly => "--socket and --key-dir exist only in debug builds",
            CliError::NotAbsolute => "--socket and --key-dir take absolute paths",
            CliError::KeyDirAlone => "--key-dir needs --socket",
            CliError::CodeBoth => "code takes --socket or --key-dir, not both",
            CliError::KeyDirInstalled => "--key-dir cannot go with the installed socket",
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for CliError {}

/// The one-line usage, for stderr after an error.
pub const USAGE: &str = "usage: fabric-mcp-bridge --enrollment <id> | code --enrollment <id> | config --client <claude-desktop|claude-code|codex> --enrollment <id> | --version";

#[derive(Default)]
struct Options {
    enrollment: Option<String>,
    socket: Option<String>,
    key_dir: Option<String>,
    client: Option<String>,
}

/// Parses the arguments after the program's name. `installed_socket` is the installed
/// socket's path, when `HOME` gives one.
pub fn parse<I>(
    args: I,
    debug_build: bool,
    installed_socket: Option<&Path>,
) -> Result<Command, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|a| a.into_string().map_err(|_| CliError::NotUtf8))
        .collect::<Result<_, _>>()?;
    let (mode, rest) = match args.first().map(String::as_str) {
        Some("--version") => {
            return if args.len() == 1 {
                Ok(Command::Version)
            } else {
                Err(CliError::Unknown)
            };
        }
        Some("code") => ("code", &args[1..]),
        Some("config") => ("config", &args[1..]),
        _ => ("serve", &args[..]),
    };
    let options = read_options(rest, mode == "config")?;
    if !debug_build && (options.socket.is_some() || options.key_dir.is_some()) {
        return Err(CliError::DebugOnly);
    }
    let enrollment = options
        .enrollment
        .ok_or(CliError::MissingEnrollment)
        .and_then(|e| Id::new(e).map_err(|_| CliError::BadEnrollment))?;
    let socket = options.socket.map(absolute).transpose()?;
    let key_dir = options.key_dir.map(absolute).transpose()?;
    match mode {
        "code" => {
            if socket.is_some() && key_dir.is_some() {
                return Err(CliError::CodeBoth);
            }
            Ok(Command::Code {
                enrollment,
                socket,
                key_dir,
            })
        }
        "config" => {
            let client = options
                .client
                .ok_or(CliError::MissingClient)
                .and_then(|c| Client::from_name(&c).ok_or(CliError::BadClient))?;
            Ok(Command::Config {
                client,
                enrollment,
                seams: seams(socket, key_dir, installed_socket)?,
            })
        }
        _ => Ok(Command::Serve {
            enrollment,
            seams: seams(socket, key_dir, installed_socket)?,
        }),
    }
}

fn read_options(args: &[String], with_client: bool) -> Result<Options, CliError> {
    let mut options = Options::default();
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        let slot = match flag.as_str() {
            "--enrollment" => &mut options.enrollment,
            "--socket" => &mut options.socket,
            "--key-dir" => &mut options.key_dir,
            "--client" if with_client => &mut options.client,
            _ => return Err(CliError::Unknown),
        };
        if slot.is_some() {
            return Err(CliError::Repeated);
        }
        *slot = Some(iter.next().ok_or(CliError::MissingValue)?.clone());
    }
    Ok(options)
}

fn absolute(path: String) -> Result<PathBuf, CliError> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(CliError::NotAbsolute)
    }
}

fn seams(
    socket: Option<PathBuf>,
    key_dir: Option<PathBuf>,
    installed_socket: Option<&Path>,
) -> Result<Option<Seams>, CliError> {
    match (socket, key_dir) {
        (Some(socket), Some(_)) if Some(socket.as_path()) == installed_socket => {
            Err(CliError::KeyDirInstalled)
        }
        (Some(socket), key_dir) => Ok(Some(Seams { socket, key_dir })),
        (None, None) => Ok(None),
        (None, Some(_)) => Err(CliError::KeyDirAlone),
    }
}

/// Whether a command with `--key-dir` names the installed socket after links and `..` are
/// resolved (W06 14.1 B6): the check after [`parse`], which compares the paths as written
/// only. It reads the file system, so it runs where serving and `config` start, before stdin
/// is read. A match is the same wrong command line, [`CliError::KeyDirInstalled`].
#[must_use]
pub fn key_dir_reaches_installed(command: &Command, installed_socket: Option<&Path>) -> bool {
    let seams = match command {
        Command::Serve { seams, .. } | Command::Config { seams, .. } => seams.as_ref(),
        Command::Code { .. } | Command::Version => None,
    };
    match (seams, installed_socket) {
        (
            Some(Seams {
                socket,
                key_dir: Some(_),
            }),
            Some(installed),
        ) => same_socket(socket, installed),
        _ => false,
    }
}

/// Whether two socket paths name the same socket: their directories both exist and are the
/// same after links and `..` are resolved, and their file names are equal.
#[must_use]
pub fn same_socket(given: &Path, installed: &Path) -> bool {
    let resolved = |p: &Path| p.parent().and_then(|d| std::fs::canonicalize(d).ok());
    match (resolved(given), resolved(installed)) {
        (Some(a), Some(b)) => a == b && given.file_name() == installed.file_name(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // a01 (more): --key-dir with a socket that reaches the installed socket's directory
    // through `..` or a symbolic link is refused; another directory passes; a directory that
    // does not exist passes (the parser's check alone applies).
    #[cfg(unix)]
    #[test]
    fn a01_installed_socket_resolved() {
        let root = std::env::temp_dir().join(format!(
            "fmb-a01r-{}",
            crate::hex(&crate::random_128().unwrap()[..4])
        ));
        let run = root.join("home/broker/run");
        let other = root.join("other/run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(root.join("home"), root.join("link")).unwrap();
        let installed = run.join("agent.sock");
        let dotted = root.join("home/broker/run/../run/agent.sock");
        let linked = root.join("link/broker/run/agent.sock");
        assert!(same_socket(&dotted, &installed));
        assert!(same_socket(&linked, &installed));
        assert!(!same_socket(&other.join("agent.sock"), &installed));
        assert!(!same_socket(&run.join("other.sock"), &installed));
        assert!(!same_socket(&root.join("missing/agent.sock"), &installed));
        let serve = |socket: PathBuf, key_dir: Option<PathBuf>| Command::Serve {
            enrollment: Id::new("agent-1").unwrap(),
            seams: Some(Seams { socket, key_dir }),
        };
        let k = Some(root.join("keys"));
        assert!(key_dir_reaches_installed(
            &serve(linked.clone(), k.clone()),
            Some(&installed)
        ));
        assert!(key_dir_reaches_installed(
            &Command::Config {
                client: Client::Codex,
                enrollment: Id::new("agent-1").unwrap(),
                seams: Some(Seams {
                    socket: dotted.clone(),
                    key_dir: k.clone()
                }),
            },
            Some(&installed)
        ));
        // Without --key-dir, another directory, or no installed path: no match.
        assert!(!key_dir_reaches_installed(
            &serve(linked.clone(), None),
            Some(&installed)
        ));
        assert!(!key_dir_reaches_installed(
            &serve(other.join("agent.sock"), k.clone()),
            Some(&installed)
        ));
        assert!(!key_dir_reaches_installed(&serve(linked, k), None));
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn args(line: &[&str]) -> Vec<OsString> {
        line.iter().map(OsString::from).collect()
    }

    fn abs(p: &str) -> String {
        // An absolute path on every system.
        std::env::temp_dir().join(p).to_string_lossy().into_owned()
    }

    // a01: a wrong command line is exit 64; a release build refuses --socket and --key-dir;
    // the ids .., a/b, .hidden and the empty one are refused before any file is touched.
    // Phase 2 (W06 14.5): serving and config with --socket alone are accepted in a debug
    // build; --key-dir alone is refused; code takes its three forms and refuses both flags
    // together; --key-dir with the installed socket's path is refused; a release build
    // refuses every form with a flag.
    #[test]
    fn a01_command_line() {
        let s = abs("s/agent.sock");
        let k = abs("k");
        let installed = abs(
            "home/Library/Application Support/ai.paracels.fabric.calendar/broker/run/agent.sock",
        );
        let parse =
            |line: &[&str], debug: bool| parse(args(line), debug, Some(Path::new(&installed)));
        let agent = || Id::new("agent-1").unwrap();
        for debug in [true, false] {
            let wrong: Vec<Vec<&str>> = vec![
                vec![],
                vec!["--enrollment"],
                vec!["--enrollment", "-bad"],
                vec!["--enrollment", "a", "--enrollment", "b"],
                vec!["--enrollment", "a", "--verbose"],
                vec!["--enrollment", "a", "extra"],
                vec!["--version", "--enrollment", "a"],
                vec!["code"],
                vec!["code", "--enrollment", "a", "--client", "codex"],
                vec!["config", "--enrollment", "a"],
                vec!["config", "--client", "vim", "--enrollment", "a"],
                vec!["--enrollment", "a", "--client", "codex"],
                vec![
                    "--enrollment",
                    "a",
                    "--socket",
                    "relative/agent.sock",
                    "--key-dir",
                    &k,
                ],
                vec!["--enrollment", "a", "--socket", "relative/agent.sock"],
                vec!["--enrollment", "a", "--key-dir", &k],
                vec![
                    "config",
                    "--client",
                    "codex",
                    "--enrollment",
                    "a",
                    "--key-dir",
                    &k,
                ],
                vec!["code", "--enrollment", "a", "--socket", &s, "--key-dir", &k],
                vec!["--enrollment", "a", "--socket", &installed, "--key-dir", &k],
                vec![
                    "config",
                    "--client",
                    "codex",
                    "--enrollment",
                    "a",
                    "--socket",
                    &installed,
                    "--key-dir",
                    &k,
                ],
            ];
            for line in wrong {
                let e = parse(&line, debug).unwrap_err();
                assert_eq!(e.exit_code(), 64, "{line:?} {debug}");
            }
            assert_eq!(parse(&["--version"], debug), Ok(Command::Version));
            assert_eq!(
                parse(&["--enrollment", "agent-1"], debug),
                Ok(Command::Serve {
                    enrollment: agent(),
                    seams: None
                })
            );
            assert_eq!(
                parse(&["code", "--enrollment", "agent-1"], debug),
                Ok(Command::Code {
                    enrollment: agent(),
                    socket: None,
                    key_dir: None
                })
            );
            assert_eq!(
                parse(
                    &["config", "--client", "codex", "--enrollment", "agent-1"],
                    debug
                ),
                Ok(Command::Config {
                    client: Client::Codex,
                    enrollment: agent(),
                    seams: None
                })
            );
        }
        // The reasons, in a debug build.
        assert_eq!(
            parse(&["--enrollment", "a", "--key-dir", &k], true),
            Err(CliError::KeyDirAlone)
        );
        assert_eq!(
            parse(
                &["code", "--enrollment", "a", "--socket", &s, "--key-dir", &k],
                true
            ),
            Err(CliError::CodeBoth)
        );
        assert_eq!(
            parse(
                &["--enrollment", "a", "--socket", &installed, "--key-dir", &k],
                true
            ),
            Err(CliError::KeyDirInstalled)
        );

        // Serving: --socket alone, and both.
        let socket_alone = ["--enrollment", "agent-1", "--socket", &s];
        assert_eq!(
            parse(&socket_alone, true),
            Ok(Command::Serve {
                enrollment: agent(),
                seams: Some(Seams {
                    socket: PathBuf::from(&s),
                    key_dir: None
                })
            })
        );
        // The installed socket's path alone is accepted (a debug broker with the Keychain).
        assert!(parse(&["--enrollment", "agent-1", "--socket", &installed], true).is_ok());
        let with_seams = ["--enrollment", "agent-1", "--socket", &s, "--key-dir", &k];
        assert_eq!(
            parse(&with_seams, true),
            Ok(Command::Serve {
                enrollment: agent(),
                seams: Some(Seams {
                    socket: PathBuf::from(&s),
                    key_dir: Some(PathBuf::from(&k))
                })
            })
        );
        // code: --socket alone, --key-dir alone.
        assert_eq!(
            parse(&["code", "--enrollment", "agent-1", "--socket", &s], true),
            Ok(Command::Code {
                enrollment: agent(),
                socket: Some(PathBuf::from(&s)),
                key_dir: None
            })
        );
        let code = ["code", "--enrollment", "agent-1", "--key-dir", &k];
        assert_eq!(
            parse(&code, true),
            Ok(Command::Code {
                enrollment: agent(),
                socket: None,
                key_dir: Some(PathBuf::from(&k))
            })
        );
        // config: --socket alone, and both.
        let config_socket = [
            "config",
            "--client",
            "claude-code",
            "--enrollment",
            "agent-1",
            "--socket",
            &s,
        ];
        assert_eq!(
            parse(&config_socket, true),
            Ok(Command::Config {
                client: Client::ClaudeCode,
                enrollment: agent(),
                seams: Some(Seams {
                    socket: PathBuf::from(&s),
                    key_dir: None
                })
            })
        );
        let config = [
            "config",
            "--client",
            "claude-code",
            "--enrollment",
            "agent-1",
            "--socket",
            &s,
            "--key-dir",
            &k,
        ];
        assert!(parse(&config, true).is_ok());
        // A release build refuses every form with a flag.
        for line in [
            &socket_alone[..],
            &with_seams[..],
            &["code", "--enrollment", "agent-1", "--socket", &s][..],
            &code[..],
            &config_socket[..],
            &config[..],
            &["--enrollment", "a", "--key-dir", &k][..],
        ] {
            assert_eq!(parse(line, false), Err(CliError::DebugOnly), "{line:?}");
        }
        // Without HOME there is no installed path, and nothing to compare with.
        assert!(super::parse(args(&with_seams), true, None).is_ok());
        // Ids that are not contract ids are a wrong command line in every form, before any
        // file is touched: parsing reads no file, and the key directory named is not made.
        let untouched = abs(&format!(
            "fmb-a01-{}/keys",
            crate::hex(&crate::random_128().unwrap()[..4])
        ));
        for bad in ["..", "a/b", ".hidden", ""] {
            let forms: [Vec<&str>; 3] = [
                vec!["--enrollment", bad],
                vec!["code", "--enrollment", bad, "--key-dir", &untouched],
                vec!["config", "--client", "codex", "--enrollment", bad],
            ];
            for form in forms {
                let e = parse(&form, true).unwrap_err();
                assert_eq!(e, CliError::BadEnrollment, "{form:?}");
                assert_eq!(e.exit_code(), 64);
            }
        }
        assert!(!std::path::Path::new(&untouched).exists());
        // The messages never repeat an argument.
        assert!(!CliError::BadEnrollment.as_str().contains("-bad"));
    }
}
