//! The broker's configuration, checked before any process starts.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Every variable of the broker starts with this. The broker (`fabric-broker`'s `config`)
/// refuses any other name under it.
pub const BROKER_VARIABLE_PREFIX: &str = "FABRIC_BROKER_";
/// The absolute path of the broker's data directory.
pub const BROKER_DATA_DIR: &str = "FABRIC_BROKER_DATA_DIR";
/// Where the broker's store key comes from: `keychain` or `test`.
pub const BROKER_KEY_SOURCE: &str = "FABRIC_BROKER_KEY_SOURCE";
/// `1` starts the broker's synthetic agent (a debug test run only).
pub const BROKER_SYNTHETIC_AGENT: &str = "FABRIC_BROKER_SYNTHETIC_AGENT";
// The three Isabelle names are defined by the broker in `apps/fabric-broker/src/config.rs`
// (`ISABELLE_HOME`, `ISABELLE_USER_HOME`, `RULES_DIR`). The relay does not depend on the broker
// crate, so it repeats them; the relay's tests pin the text.
/// The root of the Isabelle distribution the broker's rule prover runs (`<it>/bin/isabelle`).
pub const BROKER_ISABELLE_HOME: &str = "FABRIC_BROKER_ISABELLE_HOME";
/// Isabelle's per-user directory (`USER_HOME`): its settings, heaps and server registry.
pub const BROKER_ISABELLE_USER_HOME: &str = "FABRIC_BROKER_ISABELLE_USER_HOME";
/// The directory that holds the rule theory: `Fabric_Broker/` with its `ROOT` and `Fabric_Broker.thy`.
pub const BROKER_RULES_DIR: &str = "FABRIC_BROKER_RULES_DIR";
// The two names of the installed layout are defined by the broker in the same file
// (`APP_RESOURCES_DIR`, `APP_SUPPORT_DIR`) and repeated here for the same reason.
/// The application's resources folder (`Contents/Resources` in a bundle), which holds the rule
/// theory in `isabelle/Fabric_Broker/`.
pub const BROKER_APP_RESOURCES_DIR: &str = "FABRIC_BROKER_APP_RESOURCES_DIR";
/// The application's own folder for this user, where the broker looks for `Isabelle2025-2` and
/// Isabelle's user home.
pub const BROKER_APP_SUPPORT_DIR: &str = "FABRIC_BROKER_APP_SUPPORT_DIR";
// The two Google names are defined by the broker in the same file (`GOOGLE_CLIENT_FILE`,
// `GOOGLE_LOOPBACK_PORT`) and repeated here for the same reason.
/// The absolute path of Google's client file: set, it asks the broker for a run with Google.
pub const BROKER_GOOGLE_CLIENT_FILE: &str = "FABRIC_BROKER_GOOGLE_CLIENT_FILE";
/// The loopback port of the fake Google server. Only a debug broker reads it, with any key
/// source, and it refuses it without the test key.
pub const BROKER_GOOGLE_LOOPBACK_PORT: &str = "FABRIC_BROKER_GOOGLE_LOOPBACK_PORT";

/// The names of the host's environment variables that the broker child receives. Every other
/// variable of the host is left out.
///
/// The three variables the broker reads (CD-W04): `FABRIC_BROKER_DATA_DIR`, the absolute path
/// of its data directory (with no `HOME` the broker could not find one); `FABRIC_BROKER_KEY_SOURCE`,
/// where its store key comes from; and `FABRIC_BROKER_SYNTHETIC_AGENT`, which only a debug test
/// run sets. The host sets these itself (the synthetic agent only in a test run) and drops any it
/// inherited. Then the three that say where the rule prover is: `FABRIC_BROKER_ISABELLE_HOME`,
/// `FABRIC_BROKER_ISABELLE_USER_HOME` and `FABRIC_BROKER_RULES_DIR`, absolute paths, all or none.
/// Only a debug host passes them, and only when all three are set: the developer mode. Every
/// other host passes the two of the installed layout instead: `FABRIC_BROKER_APP_RESOURCES_DIR`,
/// the application's resources folder, which holds the rule theory, and
/// `FABRIC_BROKER_APP_SUPPORT_DIR`, the host's own folder, where the broker looks for Isabelle
/// (installed there by `scripts/install-isabelle.sh`). The host computes both, never takes them
/// from its own environment, and drops any it inherited. The broker never looks for Isabelle
/// anywhere else, so without these five it runs no prover. Then the two Google names:
/// `FABRIC_BROKER_GOOGLE_CLIENT_FILE`, the path of Google's client file, and
/// `FABRIC_BROKER_GOOGLE_LOOPBACK_PORT`, the port of the fake Google server. Only a debug host
/// passes them, as it was given them; the broker decides whether they make a run. The port is
/// in the list of a debug build only: a release broker does not know that name and would refuse
/// to start. On Windows also `SystemRoot`, without which a process can fail to start. A later
/// work package that needs another variable adds its name here with the reason.
#[cfg(windows)]
pub const ENVIRONMENT_ALLOWLIST: &[&str] = &[
    "SystemRoot",
    BROKER_DATA_DIR,
    BROKER_KEY_SOURCE,
    BROKER_SYNTHETIC_AGENT,
    BROKER_ISABELLE_HOME,
    BROKER_ISABELLE_USER_HOME,
    BROKER_RULES_DIR,
    BROKER_APP_RESOURCES_DIR,
    BROKER_APP_SUPPORT_DIR,
    BROKER_GOOGLE_CLIENT_FILE,
    #[cfg(debug_assertions)]
    BROKER_GOOGLE_LOOPBACK_PORT,
];

/// The names of the host's environment variables that the broker child receives. Every other
/// variable of the host is left out.
///
/// The three variables the broker reads (CD-W04): `FABRIC_BROKER_DATA_DIR`, the absolute path
/// of its data directory (with no `HOME` the broker could not find one); `FABRIC_BROKER_KEY_SOURCE`,
/// where its store key comes from; and `FABRIC_BROKER_SYNTHETIC_AGENT`, which only a debug test
/// run sets. The host sets these itself (the synthetic agent only in a test run) and drops any it
/// inherited. Then the three that say where the rule prover is: `FABRIC_BROKER_ISABELLE_HOME`,
/// `FABRIC_BROKER_ISABELLE_USER_HOME` and `FABRIC_BROKER_RULES_DIR`, absolute paths, all or none.
/// Only a debug host passes them, and only when all three are set: the developer mode. Every
/// other host passes the two of the installed layout instead: `FABRIC_BROKER_APP_RESOURCES_DIR`,
/// the application's resources folder, which holds the rule theory, and
/// `FABRIC_BROKER_APP_SUPPORT_DIR`, the host's own folder, where the broker looks for Isabelle
/// (installed there by `scripts/install-isabelle.sh`). The host computes both, never takes them
/// from its own environment, and drops any it inherited. The broker never looks for Isabelle
/// anywhere else, so without these five it runs no prover. Then the two Google names:
/// `FABRIC_BROKER_GOOGLE_CLIENT_FILE`, the path of Google's client file, and
/// `FABRIC_BROKER_GOOGLE_LOOPBACK_PORT`, the port of the fake Google server. Only a debug host
/// passes them, as it was given them; the broker decides whether they make a run. The port is
/// in the list of a debug build only: a release broker does not know that name and would refuse
/// to start. A later work package that needs another variable adds its name here with the
/// reason.
#[cfg(not(windows))]
pub const ENVIRONMENT_ALLOWLIST: &[&str] = &[
    BROKER_DATA_DIR,
    BROKER_KEY_SOURCE,
    BROKER_SYNTHETIC_AGENT,
    BROKER_ISABELLE_HOME,
    BROKER_ISABELLE_USER_HOME,
    BROKER_RULES_DIR,
    BROKER_APP_RESOURCES_DIR,
    BROKER_APP_SUPPORT_DIR,
    BROKER_GOOGLE_CLIENT_FILE,
    #[cfg(debug_assertions)]
    BROKER_GOOGLE_LOOPBACK_PORT,
];

/// The `PATH` the broker child gets on Unix, a fixed value that never comes from the host.
///
/// The broker runs no program by name itself, but the rule prover's Isabelle is a set of shell
/// scripts that call system tools by name (`sysctl` in `/usr/sbin` among them); without a `PATH`
/// their shell falls back to one without `/usr/sbin` and Isabelle's session start fails. The
/// host's own `PATH` is never passed: it could name the owner's directories.
#[cfg(unix)]
const CHILD_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// The broker executable that ships beside the host executable: `fabric-broker` (with `.exe` on
/// Windows) in the host's directory.
#[must_use]
pub fn broker_beside(host_executable: &Path) -> PathBuf {
    let name = format!("fabric-broker{}", std::env::consts::EXE_SUFFIX);
    match host_executable.parent() {
        Some(directory) => directory.join(name),
        None => PathBuf::from(name),
    }
}

/// Why a broker configuration was refused. Each carries the path that was checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// The path is relative; the broker is always started by an absolute path.
    NotAbsolute(PathBuf),
    /// Nothing can be read at the path (it does not exist, or its metadata cannot be read).
    Missing(PathBuf),
    /// The path names a directory or something else that is not a file.
    NotAFile(PathBuf),
    /// The file has no execute permission bit (Unix only).
    NotExecutable(PathBuf),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::NotAbsolute(p) => {
                write!(f, "the broker path {} is not absolute", p.display())
            }
            ConfigError::Missing(p) => write!(f, "there is no broker at {}", p.display()),
            ConfigError::NotAFile(p) => write!(f, "the broker path {} is not a file", p.display()),
            ConfigError::NotExecutable(p) => {
                write!(f, "the broker at {} is not executable", p.display())
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// A checked broker configuration: an absolute path to an executable file and the environment
/// the child receives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerConfig {
    program: PathBuf,
    environment: Vec<(OsString, OsString)>,
}

impl BrokerConfig {
    /// Everything that can be checked before a process starts (lesson DEF-2 of the demo).
    ///
    /// Refuses a relative path, a path where nothing can be read, a path that is not a file,
    /// and on Unix a file with no execute bit. Keeps the variables of `host_environment` whose
    /// names are in `allowlist`. Starts nothing.
    pub fn check(
        program: &Path,
        allowlist: &[&str],
        host_environment: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Result<BrokerConfig, ConfigError> {
        check_program(program)?;
        Ok(BrokerConfig {
            program: program.to_path_buf(),
            environment: filter_environment(allowlist, host_environment),
        })
    }

    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The variables the child receives, in the order of the allowlist.
    #[must_use]
    pub fn environment(&self) -> &[(OsString, OsString)] {
        &self.environment
    }

    /// `env_clear`, then exactly `environment`, and on Unix the fixed `PATH`
    /// `/usr/bin:/bin:/usr/sbin:/sbin` (never the host's); stdin and stdout piped; stderr
    /// inherited; no arguments.
    #[must_use]
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .envs(self.environment.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        #[cfg(unix)]
        command.env("PATH", CHILD_PATH);
        command
    }
}

fn check_program(program: &Path) -> Result<(), ConfigError> {
    if !program.is_absolute() {
        return Err(ConfigError::NotAbsolute(program.to_path_buf()));
    }
    // `metadata` follows symbolic links: what counts is the file that would be executed.
    let metadata =
        std::fs::metadata(program).map_err(|_| ConfigError::Missing(program.to_path_buf()))?;
    if !metadata.is_file() {
        return Err(ConfigError::NotAFile(program.to_path_buf()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(ConfigError::NotExecutable(program.to_path_buf()));
        }
    }
    Ok(())
}

/// Whether two names, as bytes, are the same by the platform's rule: Windows compares names
/// without regard to case, as Windows itself does.
fn same_bytes(variable: &[u8], name: &[u8]) -> bool {
    if cfg!(windows) {
        variable.eq_ignore_ascii_case(name)
    } else {
        variable == name
    }
}

/// Whether an environment variable's name is `name`, by the platform's rule (Windows compares
/// names without regard to case, as Windows itself does).
#[must_use]
pub fn same_name(variable: &OsStr, name: &str) -> bool {
    same_bytes(variable.as_encoded_bytes(), name.as_bytes())
}

/// Whether an environment variable's name starts with [`BROKER_VARIABLE_PREFIX`], by the rule
/// of [`same_name`].
#[must_use]
pub fn is_broker_variable(variable: &OsStr) -> bool {
    variable
        .as_encoded_bytes()
        .get(..BROKER_VARIABLE_PREFIX.len())
        .is_some_and(|start| same_bytes(start, BROKER_VARIABLE_PREFIX.as_bytes()))
}

/// The variables of `host_environment` whose names are in `allowlist`, in the order of the
/// allowlist. When the host lists a name twice, the last value counts, as it would in a process
/// environment that was set twice.
fn filter_environment(
    allowlist: &[&str],
    host_environment: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut found: Vec<Option<(OsString, OsString)>> = vec![None; allowlist.len()];
    for (variable, value) in host_environment {
        if let Some(index) = allowlist.iter().position(|n| same_name(&variable, n)) {
            found[index] = Some((variable, value));
        }
    }
    found.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(list: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        list.iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    #[test]
    fn allowlist_names_the_broker_variables() {
        let broker = [
            "FABRIC_BROKER_DATA_DIR",
            "FABRIC_BROKER_KEY_SOURCE",
            "FABRIC_BROKER_SYNTHETIC_AGENT",
            "FABRIC_BROKER_ISABELLE_HOME",
            "FABRIC_BROKER_ISABELLE_USER_HOME",
            "FABRIC_BROKER_RULES_DIR",
            "FABRIC_BROKER_APP_RESOURCES_DIR",
            "FABRIC_BROKER_APP_SUPPORT_DIR",
            "FABRIC_BROKER_GOOGLE_CLIENT_FILE",
            #[cfg(debug_assertions)]
            "FABRIC_BROKER_GOOGLE_LOOPBACK_PORT",
        ];
        if cfg!(windows) {
            assert_eq!(ENVIRONMENT_ALLOWLIST[0], "SystemRoot");
            assert_eq!(&ENVIRONMENT_ALLOWLIST[1..], &broker);
        } else {
            assert_eq!(ENVIRONMENT_ALLOWLIST, &broker);
        }
        // The loopback port only in a debug build: a release broker does not know the name.
        assert_eq!(
            ENVIRONMENT_ALLOWLIST.contains(&BROKER_GOOGLE_LOOPBACK_PORT),
            cfg!(debug_assertions)
        );
        // Nothing that would let the broker find the owner's home or a key elsewhere, and none
        // of Isabelle's own names: the broker learns where Isabelle is only from its five.
        for name in [
            "HOME",
            "USERPROFILE",
            "TMPDIR",
            "PATH",
            "FABRIC_BROKER_UNDER_TEST",
            "ISABELLE_HOME",
            "USER_HOME",
        ] {
            assert!(!ENVIRONMENT_ALLOWLIST.contains(&name), "{name}");
        }
    }

    #[test]
    fn broker_variables_are_named_by_the_prefix() {
        assert_eq!(BROKER_VARIABLE_PREFIX, "FABRIC_BROKER_");
        for name in [
            BROKER_DATA_DIR,
            BROKER_KEY_SOURCE,
            BROKER_SYNTHETIC_AGENT,
            BROKER_ISABELLE_HOME,
            BROKER_ISABELLE_USER_HOME,
            BROKER_RULES_DIR,
            BROKER_APP_RESOURCES_DIR,
            BROKER_APP_SUPPORT_DIR,
            BROKER_GOOGLE_CLIENT_FILE,
            BROKER_GOOGLE_LOOPBACK_PORT,
        ] {
            assert!(is_broker_variable(OsStr::new(name)), "{name}");
            assert!(same_name(OsStr::new(name), name), "{name}");
        }
        assert!(is_broker_variable(OsStr::new("FABRIC_BROKER_UNDER_TEST")));
        assert!(!is_broker_variable(OsStr::new("FABRIC_BROKER")));
        assert!(!is_broker_variable(OsStr::new("FABRIC_DESKTOP_DATA_DIR")));
        assert_eq!(
            is_broker_variable(OsStr::new("fabric_broker_data_dir")),
            cfg!(windows)
        );
        assert_eq!(
            same_name(OsStr::new("fabric_broker_data_dir"), BROKER_DATA_DIR),
            cfg!(windows)
        );
    }

    #[test]
    fn filter_keeps_only_allowlisted_names_in_allowlist_order() {
        let host = pairs(&[("HOME", "/h"), ("B", "2"), ("SECRET", "s"), ("A", "1")]);
        let kept = filter_environment(&["A", "B", "MISSING"], host);
        assert_eq!(kept, pairs(&[("A", "1"), ("B", "2")]));
    }

    #[test]
    fn filter_with_empty_allowlist_keeps_nothing() {
        let host = pairs(&[("PATH", "/bin"), ("HOME", "/h")]);
        assert!(filter_environment(&[], host).is_empty());
    }

    #[test]
    fn filter_takes_the_last_value_of_a_repeated_name() {
        let host = pairs(&[("A", "1"), ("A", "2")]);
        assert_eq!(filter_environment(&["A"], host), pairs(&[("A", "2")]));
    }

    #[test]
    fn filter_compares_names_by_the_platform_rule() {
        let host = pairs(&[("systemroot", "C:\\Windows")]);
        let kept = filter_environment(&["SystemRoot"], host);
        if cfg!(windows) {
            assert_eq!(kept.len(), 1);
        } else {
            assert!(kept.is_empty());
        }
    }

    #[test]
    fn broker_beside_names_the_file_in_the_host_directory() {
        let host = Path::new("/Applications/Fabric.app/Contents/MacOS/fabric-desktop");
        let expected = format!(
            "/Applications/Fabric.app/Contents/MacOS/fabric-broker{}",
            std::env::consts::EXE_SUFFIX
        );
        assert_eq!(broker_beside(host), PathBuf::from(expected));
    }

    #[test]
    fn broker_beside_keeps_spaces() {
        let host = Path::new("/a dir/with space/host");
        assert_eq!(
            broker_beside(host).parent(),
            Some(Path::new("/a dir/with space"))
        );
    }

    #[test]
    fn check_refuses_a_relative_path() {
        let path = Path::new("fabric-broker");
        assert_eq!(
            BrokerConfig::check(path, &[], Vec::new()),
            Err(ConfigError::NotAbsolute(path.to_path_buf()))
        );
    }

    #[test]
    fn check_refuses_a_missing_path() {
        let path = std::env::temp_dir().join("fabric-desktop-relay-no-such-file-6b1f");
        assert_eq!(
            BrokerConfig::check(&path, &[], Vec::new()),
            Err(ConfigError::Missing(path))
        );
    }

    #[test]
    fn check_refuses_a_directory() {
        let path = std::env::temp_dir();
        assert_eq!(
            BrokerConfig::check(&path, &[], Vec::new()),
            Err(ConfigError::NotAFile(path))
        );
    }

    #[test]
    fn check_accepts_the_running_executable() {
        let path = std::env::current_exe().unwrap();
        let config = BrokerConfig::check(&path, &["A"], pairs(&[("A", "1"), ("B", "2")])).unwrap();
        assert_eq!(config.program(), path);
        assert_eq!(config.environment(), pairs(&[("A", "1")]).as_slice());
        let command = config.command();
        assert_eq!(command.get_program(), path.as_os_str());
        assert_eq!(command.get_args().count(), 0);
    }

    #[test]
    fn the_child_gets_a_fixed_path_on_unix_and_never_the_hosts() {
        let path = std::env::current_exe().unwrap();
        let host = pairs(&[("PATH", "/owner/bin:/usr/bin"), ("A", "1")]);
        let config = BrokerConfig::check(&path, &["A"], host).unwrap();
        let command = config.command();
        let envs: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
        let paths: Vec<Option<&OsStr>> = envs
            .iter()
            .filter(|(name, _)| same_name(name, "PATH"))
            .map(|(_, value)| *value)
            .collect();
        if cfg!(unix) {
            assert_eq!(
                paths,
                vec![Some(OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin"))]
            );
        } else {
            assert!(paths.is_empty(), "{paths:?}");
        }
        let mut names: Vec<&OsStr> = envs.iter().map(|(name, _)| *name).collect();
        names.sort();
        let mut expected = vec![OsStr::new("A")];
        if cfg!(unix) {
            expected.push(OsStr::new("PATH"));
        }
        assert_eq!(names, expected);
    }

    #[test]
    fn errors_name_the_path() {
        let text = ConfigError::NotExecutable(PathBuf::from("/x/y")).to_string();
        assert_eq!(text, "the broker at /x/y is not executable");
    }
}
