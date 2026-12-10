//! The broker's configuration, read from its environment before anything starts (design 3.3,
//! lesson DEF-2 of the demo).
//!
//! The host starts the broker with no arguments and an environment cleared of everything but,
//! on Unix, the relay's fixed `PATH`, then adds the data directory and the key source, in a
//! synthetic test run the synthetic agent, and where a rule prover runs either the three Isabelle
//! paths of the developer mode or the two folders of the installed layout; a debug host also
//! passes on the client file and the loopback port of the fake Google server when it was given
//! them, and a release host never does. The broker reads the variables below (ten in a debug
//! build, nine in a release build, which has no loopback port),
//! refuses any other name that starts with `FABRIC_BROKER_` (a misspelt name is an error, not a
//! silent default), and ignores every variable outside that prefix. A refusal is one stderr line
//! naming the variable and the reason, and exit code 78; it never prints the value of a variable
//! other than a path.
//!
//! The three Isabelle paths are set all together or not at all. Each is checked here with no more
//! than a look at the file system; whether Isabelle starts, and whether the rule theory is the one
//! the broker was built with, the prover finds out after the store is open.
//!
//! The installed layout (plan Q09) is the two folders [`APP_RESOURCES_DIR`] and
//! [`APP_SUPPORT_DIR`], both or none, and never with any of the three Isabelle paths. The broker
//! looks once, here, whether Isabelle2025-2 is installed in the support folder. When it is not,
//! or another version is there, the run has no rule prover and is not refused: main writes one
//! stderr line that says why ([`Installation::line`]).
//!
//! Bare numbers here, such as (3.3) or (D27), cite the CD-W04 design
//! (`docs/plans/calendar-desktop-w04-design.md`); "PW" numbers, such as the test ids PW c40 to
//! PW c43, cite the prover wiring's design (`docs/plans/calendar-desktop-prover-wiring-design.md`).

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::PathBuf;

use fabric_broker_policy::IsabelleInstallation;
use fabric_broker_policy::gate::{
    INSTALLED_ISABELLE_DIR, INSTALLED_RULES_DIR, INSTALLED_USER_HOME_DIR, ISABELLE_VERSION,
    isabelle_installation,
};

/// The exit code when stdin or stdout fails (`EX_IOERR`); moved here from main.
pub const EXIT_IO: u8 = 74;
/// The exit code after a failed write to the store: the run is over (`EX_TEMPFAIL`). Main also
/// returns it when a worker of a run with Google cannot be started, before the store opens
/// (R8-84).
pub const EXIT_HALT: u8 = 75;
/// The exit code for a refused configuration (`EX_CONFIG`).
pub const EXIT_CONFIG: u8 = 78;
/// Every variable of the broker starts with this.
pub const VARIABLE_PREFIX: &str = "FABRIC_BROKER_";
/// The absolute path of the data directory.
pub const DATA_DIR: &str = "FABRIC_BROKER_DATA_DIR";
/// Where the store key comes from: `keychain` (macOS), `keychain-debug` (macOS, debug builds:
/// the Keychain under the debug names, which the debug host sends for a scratch directory) or
/// `test` (debug builds).
pub const KEY_SOURCE: &str = "FABRIC_BROKER_KEY_SOURCE";
/// `1` starts the synthetic agent (debug builds, test key only).
pub const SYNTHETIC_AGENT: &str = "FABRIC_BROKER_SYNTHETIC_AGENT";
/// The Isabelle distribution root; `<it>/bin/isabelle` is run.
pub const ISABELLE_HOME: &str = "FABRIC_BROKER_ISABELLE_HOME";
/// Isabelle's per-user directory (`USER_HOME`): settings, heaps, server registry.
pub const ISABELLE_USER_HOME: &str = "FABRIC_BROKER_ISABELLE_USER_HOME";
/// The directory with `Fabric_Broker/`, which holds the session's `ROOT` and `Fabric_Broker.thy`.
pub const RULES_DIR: &str = "FABRIC_BROKER_RULES_DIR";
/// The installed layout: the application's resources folder, which holds
/// `isabelle/Fabric_Broker/`.
pub const APP_RESOURCES_DIR: &str = "FABRIC_BROKER_APP_RESOURCES_DIR";
/// The installed layout: the application's own folder for this user, where Isabelle is looked for
/// in `Isabelle2025-2` and Isabelle's user home is `isabelle-user-home`.
pub const APP_SUPPORT_DIR: &str = "FABRIC_BROKER_APP_SUPPORT_DIR";
/// The absolute path of Google's client file: set, it asks for a run with Google (CO10). Every
/// build reads it; whether the file can be read is checked when the adapter is built.
pub const GOOGLE_CLIENT_FILE: &str = "FABRIC_BROKER_GOOGLE_CLIENT_FILE";
/// The loopback port of the fake Google server, from 1 to 65535: debug builds, with the test key
/// and the client file only (CO10, R8-70). A release build does not have this name.
#[cfg(debug_assertions)]
pub const GOOGLE_LOOPBACK_PORT: &str = "FABRIC_BROKER_GOOGLE_LOOPBACK_PORT";

/// Where the store key comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// The generic password in the login Keychain, under the product's names.
    #[cfg(target_os = "macos")]
    Keychain,
    /// The generic password in the login Keychain, under the debug names
    /// (`shell::store_key_names`). Debug builds on macOS only; it is the Keychain in every rule.
    #[cfg(all(target_os = "macos", debug_assertions))]
    KeychainDebug,
    /// The public test key. Debug builds only.
    #[cfg(debug_assertions)]
    Test,
}

/// Where Isabelle and the rule theory are: all three variables, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsabelleSettings {
    /// The value of [`ISABELLE_HOME`], absolute.
    pub isabelle_home: PathBuf,
    /// The value of [`ISABELLE_USER_HOME`], absolute.
    pub user_home: PathBuf,
    /// The value of [`RULES_DIR`], absolute.
    pub rules_dir: PathBuf,
}

/// Where Google is for a run with Google: the client file and, in a debug build, the fake's port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoogleSettings {
    /// The value of [`GOOGLE_CLIENT_FILE`], absolute. Not read here.
    pub client_file: PathBuf,
    /// The value of [`GOOGLE_LOOPBACK_PORT`]: the run talks to the fake Google server on this
    /// port of the loopback address. It is `Some` only with the test key.
    #[cfg(debug_assertions)]
    pub loopback_port: Option<u16>,
}

/// What the broker found of the installed layout, once, before its plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installation {
    /// [`APP_RESOURCES_DIR`] and [`APP_SUPPORT_DIR`] are not set: the developer mode, or no
    /// rule prover.
    NotAsked,
    /// Isabelle2025-2 is in the support folder. [`Config::isabelle`] holds the installed
    /// layout's three paths.
    Found {
        /// The value of [`APP_RESOURCES_DIR`], absolute.
        resources_dir: PathBuf,
        /// The value of [`APP_SUPPORT_DIR`], absolute.
        support_dir: PathBuf,
    },
    /// No Isabelle in `isabelle_home`, or its files could not be read (`unreadable` then holds
    /// the error). The run has no rule prover.
    Missing {
        /// `<support>/Isabelle2025-2`.
        isabelle_home: PathBuf,
        /// The error reading the two files, when there was one.
        unreadable: Option<String>,
    },
    /// Another Isabelle is in `isabelle_home`. It is never started; the run has no rule prover.
    OtherVersion {
        /// `<support>/Isabelle2025-2`.
        isabelle_home: PathBuf,
        /// The name the distribution gives itself, empty when it gives none.
        name: String,
    },
}

impl Installation {
    /// The one stderr line of a run whose installed Isabelle is missing or another version;
    /// `None` otherwise. Main writes it once, before the plan.
    ///
    /// The contract on main has no reason for this: the owner sees `not_configured`, as for any
    /// run without a rule prover. A follow-up sends `not_installed` for `Missing` and
    /// `OtherVersion` once contract schema version 3 is merged.
    #[must_use]
    pub fn line(&self) -> Option<String> {
        match self {
            Installation::NotAsked | Installation::Found { .. } => None,
            Installation::Missing {
                isabelle_home,
                unreadable: None,
            } => Some(format!(
                "fabric-broker: {ISABELLE_VERSION} is not installed: {:?} holds no file bin/isabelle; the rule prover does not run in this run",
                isabelle_home.display()
            )),
            Installation::Missing {
                isabelle_home,
                unreadable: Some(error),
            } => Some(format!(
                "fabric-broker: {ISABELLE_VERSION} is taken as not installed: {:?} could not be read ({}); the rule prover does not run in this run",
                isabelle_home.display(),
                error.replace(['\n', '\r'], " ")
            )),
            Installation::OtherVersion {
                isabelle_home,
                name,
            } => Some(format!(
                "fabric-broker: {ISABELLE_VERSION} is not installed: {:?} holds {name:?}, another version, which is not started; the rule prover does not run in this run",
                isabelle_home.display()
            )),
        }
    }
}

/// A checked configuration.
#[derive(Clone, Debug)]
pub struct Config {
    /// The data directory, absolute; the store creates it when it is missing.
    pub data_dir: PathBuf,
    /// The source of the store key.
    pub key_source: KeySource,
    /// True when the synthetic agent runs (debug builds, test key only).
    pub synthetic_agent: bool,
    /// `Some` when the three Isabelle variables are set (all or none), or when the installed
    /// layout's two are set and Isabelle2025-2 is installed there.
    pub isabelle: Option<IsabelleSettings>,
    /// What was found of the installed layout.
    pub installation: Installation,
    /// `Some` when [`GOOGLE_CLIENT_FILE`] is set: a run with Google. `None` when neither Google
    /// name is set.
    pub google: Option<GoogleSettings>,
}

impl Config {
    /// True when this run uses the practice calendar: a debug build, the test key and a
    /// configured Isabelle, either the three paths or an installed Isabelle that was found, and
    /// no Google. The synthetic agent is not needed: an agent program the owner approved acts on
    /// the practice calendar too. A Keychain value is never practice, a run with Google never is
    /// (ED2 refuses the test key and the rule prover with Google), and a release build never is.
    #[must_use]
    pub fn practice(&self) -> bool {
        cfg!(debug_assertions)
            && self.key_source_is_test()
            && self.isabelle.is_some()
            && self.google.is_none()
    }

    /// True when the key source is the public test key, which only a debug build has.
    fn key_source_is_test(&self) -> bool {
        is_test_key(self.key_source)
    }
}

/// True when `key_source` is the public test key, which only a debug build has.
fn is_test_key(key_source: KeySource) -> bool {
    #[cfg(debug_assertions)]
    {
        matches!(key_source, KeySource::Test)
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = key_source;
        false
    }
}

/// One refusal: the variable and the reason, as one stderr line.
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// True when `name` starts with [`VARIABLE_PREFIX`]. Windows compares names without regard to
/// case, as Windows itself does.
#[must_use]
pub fn is_broker_variable(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    let prefix = VARIABLE_PREFIX.as_bytes();
    bytes.len() >= prefix.len()
        && if cfg!(windows) {
            bytes[..prefix.len()].eq_ignore_ascii_case(prefix)
        } else {
            &bytes[..prefix.len()] == prefix
        }
}

/// Whether `name` is the variable `wanted`, by the platform's rule.
fn is(name: &OsStr, wanted: &str) -> bool {
    if cfg!(windows) {
        name.as_encoded_bytes()
            .eq_ignore_ascii_case(wanted.as_bytes())
    } else {
        name == OsStr::new(wanted)
    }
}

fn refuse(variable: &str, reason: &str) -> ConfigError {
    ConfigError(format!("fabric-broker: {variable} {reason}"))
}

/// Reads the names of the module's doc (3.3, CO10); refuses any other `FABRIC_BROKER_*` name,
/// the synthetic agent without the test key, one or two of the Isabelle paths without the
/// others, one of the two installed folders without the other, and either of those with any of
/// the three Isabelle paths; ignores every variable outside the prefix. Once the rule prover is
/// known it checks the Google names in the order of [`google_from`].
///
/// The data directory must be absolute and, when something exists at the path, a directory.
/// Whether a missing directory can be created, and the mode of an existing one, are checked by
/// the store when it opens, before any frame (exit 78 too). The Isabelle paths must be absolute
/// and lead to what Isabelle and the rule theory need. The two installed folders must be
/// absolute; whether Isabelle is installed is read here ([`Installation`]) and is never a
/// refusal.
///
/// # Errors
///
/// A [`ConfigError`] naming the first variable refused.
pub fn config_from(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<Config, ConfigError> {
    let mut data_dir = None;
    let mut key_source = None;
    let mut synthetic = None;
    let mut isabelle_home = None;
    let mut user_home = None;
    let mut rules_dir = None;
    let mut resources_dir = None;
    let mut support_dir = None;
    let mut client_file = None;
    #[cfg(debug_assertions)]
    let mut loopback_port = None;
    for (name, value) in vars {
        if !is_broker_variable(&name) {
            continue;
        }
        #[cfg(debug_assertions)]
        if is(&name, GOOGLE_LOOPBACK_PORT) {
            loopback_port = Some(value);
            continue;
        }
        if is(&name, DATA_DIR) {
            data_dir = Some(value);
        } else if is(&name, KEY_SOURCE) {
            key_source = Some(value);
        } else if is(&name, SYNTHETIC_AGENT) {
            synthetic = Some(value);
        } else if is(&name, ISABELLE_HOME) {
            isabelle_home = Some(value);
        } else if is(&name, ISABELLE_USER_HOME) {
            user_home = Some(value);
        } else if is(&name, RULES_DIR) {
            rules_dir = Some(value);
        } else if is(&name, APP_RESOURCES_DIR) {
            resources_dir = Some(value);
        } else if is(&name, APP_SUPPORT_DIR) {
            support_dir = Some(value);
        } else if is(&name, GOOGLE_CLIENT_FILE) {
            client_file = Some(value);
        } else {
            return Err(not_a_variable(&name));
        }
    }
    let data_dir = data_dir_from(data_dir)?;
    let key_source = key_source_from(key_source)?;
    let synthetic_agent = synthetic_from(synthetic, key_source)?;
    let developer = [
        (ISABELLE_HOME, isabelle_home.is_some()),
        (ISABELLE_USER_HOME, user_home.is_some()),
        (RULES_DIR, rules_dir.is_some()),
    ];
    let folders = [
        (APP_RESOURCES_DIR, resources_dir.is_some()),
        (APP_SUPPORT_DIR, support_dir.is_some()),
    ];
    if let (Some((app, _)), Some((path, _))) = (
        folders.iter().find(|(_, set)| *set),
        developer.iter().find(|(_, set)| *set),
    ) {
        return Err(refuse(
            app,
            &format!(
                "is set with {path}; the rule prover takes the installed layout or the three Isabelle paths, not both"
            ),
        ));
    }
    let (isabelle, installation) = match installed_from(resources_dir, support_dir)? {
        Some((resources_dir, support_dir)) => installed(resources_dir, support_dir),
        None => (
            isabelle_from(isabelle_home, user_home, rules_dir)?,
            Installation::NotAsked,
        ),
    };
    let test_key = is_test_key(key_source);
    #[cfg(debug_assertions)]
    let google = google_from(client_file, loopback_port, test_key, isabelle.is_some())?;
    #[cfg(not(debug_assertions))]
    let google = google_from(client_file, test_key, isabelle.is_some())?;
    Ok(Config {
        data_dir,
        key_source,
        synthetic_agent,
        isabelle,
        installation,
        google,
    })
}

/// The refusal of a `FABRIC_BROKER_*` name the broker does not read, with the list of those it
/// reads. A release build has no loopback port, so its list does not name it.
fn not_a_variable(name: &OsStr) -> ConfigError {
    #[cfg(debug_assertions)]
    let last = format!("{APP_SUPPORT_DIR}, {GOOGLE_CLIENT_FILE} and {GOOGLE_LOOPBACK_PORT}");
    #[cfg(not(debug_assertions))]
    let last = format!("{APP_SUPPORT_DIR} and {GOOGLE_CLIENT_FILE}");
    ConfigError(format!(
        "fabric-broker: {} is not a variable of the broker; it reads only {DATA_DIR}, {KEY_SOURCE}, {SYNTHETIC_AGENT}, {ISABELLE_HOME}, {ISABELLE_USER_HOME}, {RULES_DIR}, {APP_RESOURCES_DIR}, {last}",
        name.to_string_lossy()
    ))
}

/// The Google settings from the two names, checked once the key source and the rule prover are
/// known. Each refusal names its variable and never prints a value. They come in one fixed
/// order, so a configuration that two of them refuse gets the first one's line:
///
/// 1. ED2: a Google name with the test key and a rule prover (either layout). That is a practice
///    run, which has no Google provider.
/// 2. The loopback port without the test key (CO10).
/// 3. The loopback port without the client file.
/// 4. The client file without the loopback port, with the test key: no run with the test key
///    reaches Google (R8-70).
///
/// Then the values: a client file that is not an absolute path, and a port that is not a number
/// from 1 to 65535. They come last because each of the four above asks to set or remove a name,
/// which a corrected value would not cure; a value is worth correcting only once its names are
/// right. A client file that cannot be read or is malformed is not checked here: it is refused
/// when the adapter is built. A Keychain key source with the client file is accepted with or
/// without a rule prover (row 7 of E.1.2, and the run R8-82 rules on), and so is the
/// test key with the client file and the port and no rule prover (row 8).
///
/// # Errors
///
/// A [`ConfigError`] naming the variable refused.
fn google_from(
    client_file: Option<OsString>,
    #[cfg(debug_assertions)] loopback_port: Option<OsString>,
    test_key: bool,
    rule_prover: bool,
) -> Result<Option<GoogleSettings>, ConfigError> {
    #[cfg(debug_assertions)]
    let named = if client_file.is_some() {
        Some(GOOGLE_CLIENT_FILE)
    } else {
        loopback_port.as_ref().map(|_| GOOGLE_LOOPBACK_PORT)
    };
    #[cfg(not(debug_assertions))]
    let named = client_file.as_ref().map(|_| GOOGLE_CLIENT_FILE);
    if let Some(variable) = named
        && test_key
        && rule_prover
    {
        return Err(refuse(
            variable,
            &format!(
                "is set together with {KEY_SOURCE}=test and the rule prover; that is a practice run, which has no Google provider"
            ),
        ));
    }
    #[cfg(debug_assertions)]
    if loopback_port.is_some() {
        if !test_key {
            return Err(refuse(
                GOOGLE_LOOPBACK_PORT,
                &format!(
                    "is set, which needs {KEY_SOURCE}=test: only a run with the test key talks to the fake Google server"
                ),
            ));
        }
        if client_file.is_none() {
            return Err(refuse(
                GOOGLE_LOOPBACK_PORT,
                &format!("is set without {GOOGLE_CLIENT_FILE}, which a run with Google needs"),
            ));
        }
    } else if test_key && client_file.is_some() {
        return Err(refuse(
            GOOGLE_CLIENT_FILE,
            &format!(
                "is set with {KEY_SOURCE}=test and without {GOOGLE_LOOPBACK_PORT}: a run with the test key never reaches Google, only the fake Google server"
            ),
        ));
    }
    let Some(client_file) = client_file else {
        return Ok(None);
    };
    let client_file = PathBuf::from(client_file);
    if !client_file.is_absolute() {
        return Err(refuse(
            GOOGLE_CLIENT_FILE,
            "is not an absolute path; it must name Google's client file by one",
        ));
    }
    #[cfg(debug_assertions)]
    let loopback_port = match loopback_port {
        None => None,
        Some(value) => match value.to_str().and_then(|text| text.parse::<u16>().ok()) {
            Some(port) if port != 0 => Some(port),
            _ => {
                return Err(refuse(
                    GOOGLE_LOOPBACK_PORT,
                    "is not a port number from 1 to 65535",
                ));
            }
        },
    };
    Ok(Some(GoogleSettings {
        client_file,
        #[cfg(debug_assertions)]
        loopback_port,
    }))
}

/// The refusal of one of the two installed folders without the other.
const APP_NOT_TOGETHER: &str = "fabric-broker: the installed rule prover needs FABRIC_BROKER_APP_RESOURCES_DIR and FABRIC_BROKER_APP_SUPPORT_DIR together, or none";

/// The two installed folders: none, or both, each absolute. Nothing on disk is looked at here.
///
/// # Errors
///
/// A [`ConfigError`] naming the folder refused, or both when only one is set.
fn installed_from(
    resources_dir: Option<OsString>,
    support_dir: Option<OsString>,
) -> Result<Option<(PathBuf, PathBuf)>, ConfigError> {
    match (resources_dir, support_dir) {
        (None, None) => Ok(None),
        (Some(resources), Some(support)) => Ok(Some((
            absolute(APP_RESOURCES_DIR, resources)?,
            absolute(APP_SUPPORT_DIR, support)?,
        ))),
        _ => Err(ConfigError(APP_NOT_TOGETHER.to_owned())),
    }
}

/// Looks once whether Isabelle2025-2 is installed in `support_dir`, reading two files and
/// running nothing. When it is, the three paths are those of the installed layout
/// (`GateConfig::for_installation`): Isabelle's user home need not exist, since the gate creates
/// it, and the rule files are not looked at, since the prover's theory pin reads them. When it is
/// not, or another version is there, or its files cannot be read, the run has no rule prover.
fn installed(
    resources_dir: PathBuf,
    support_dir: PathBuf,
) -> (Option<IsabelleSettings>, Installation) {
    let isabelle_home = support_dir.join(INSTALLED_ISABELLE_DIR);
    match isabelle_installation(&isabelle_home) {
        Ok(IsabelleInstallation::Found) => (
            Some(IsabelleSettings {
                isabelle_home,
                user_home: support_dir.join(INSTALLED_USER_HOME_DIR),
                rules_dir: resources_dir.join(INSTALLED_RULES_DIR),
            }),
            Installation::Found {
                resources_dir,
                support_dir,
            },
        ),
        Ok(IsabelleInstallation::Missing) => (
            None,
            Installation::Missing {
                isabelle_home,
                unreadable: None,
            },
        ),
        Ok(IsabelleInstallation::OtherVersion(name)) => (
            None,
            Installation::OtherVersion {
                isabelle_home,
                name,
            },
        ),
        Err(error) => (
            None,
            Installation::Missing {
                isabelle_home,
                unreadable: Some(error.to_string()),
            },
        ),
    }
}

/// The refusal of one or two Isabelle paths without the others.
const NOT_TOGETHER: &str = "fabric-broker: the rule prover needs FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME and FABRIC_BROKER_RULES_DIR together, or none";

/// The Isabelle paths: none, or all three, each checked.
///
/// - [`ISABELLE_HOME`] must be absolute and hold `bin/isabelle`, a file (followed through a
///   symbolic link, as the `.app` layout needs) that, on Unix, may be executed.
/// - [`ISABELLE_USER_HOME`] must be absolute and an existing directory; the broker never creates
///   it.
/// - [`RULES_DIR`] must be absolute and hold the files `Fabric_Broker/ROOT` and
///   `Fabric_Broker/Fabric_Broker.thy`.
///
/// Nothing heavier than a look at the file's metadata runs here.
///
/// # Errors
///
/// A [`ConfigError`] naming the first variable refused, or all three when only some are set.
fn isabelle_from(
    isabelle_home: Option<OsString>,
    user_home: Option<OsString>,
    rules_dir: Option<OsString>,
) -> Result<Option<IsabelleSettings>, ConfigError> {
    let (isabelle_home, user_home, rules_dir) = match (isabelle_home, user_home, rules_dir) {
        (None, None, None) => return Ok(None),
        (Some(home), Some(user), Some(rules)) => (home, user, rules),
        _ => return Err(ConfigError(NOT_TOGETHER.to_owned())),
    };
    let isabelle_home = absolute(ISABELLE_HOME, isabelle_home)?;
    let program = isabelle_home.join("bin").join("isabelle");
    match std::fs::metadata(&program) {
        Ok(metadata) if metadata.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                if metadata.permissions().mode() & 0o111 == 0 {
                    return Err(refuse(
                        ISABELLE_HOME,
                        &format!(
                            "is {:?}, whose bin/isabelle may not be executed",
                            isabelle_home.display()
                        ),
                    ));
                }
            }
        }
        _ => {
            return Err(refuse(
                ISABELLE_HOME,
                &format!(
                    "is {:?}, which holds no file bin/isabelle",
                    isabelle_home.display()
                ),
            ));
        }
    }
    let user_home = absolute(ISABELLE_USER_HOME, user_home)?;
    if !std::fs::metadata(&user_home).is_ok_and(|m| m.is_dir()) {
        return Err(refuse(
            ISABELLE_USER_HOME,
            &format!(
                "is {:?}, which is not an existing directory; the broker does not create it",
                user_home.display()
            ),
        ));
    }
    let rules_dir = absolute(RULES_DIR, rules_dir)?;
    for file in ["Fabric_Broker/ROOT", "Fabric_Broker/Fabric_Broker.thy"] {
        if !std::fs::metadata(rules_dir.join(file)).is_ok_and(|m| m.is_file()) {
            return Err(refuse(
                RULES_DIR,
                &format!("is {:?}, which holds no file {file}", rules_dir.display()),
            ));
        }
    }
    Ok(Some(IsabelleSettings {
        isabelle_home,
        user_home,
        rules_dir,
    }))
}

/// The path of `variable`, which must be absolute.
fn absolute(variable: &str, value: OsString) -> Result<PathBuf, ConfigError> {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(refuse(
            variable,
            &format!("is {:?}, which is not an absolute path", path.display()),
        ))
    }
}

fn data_dir_from(value: Option<OsString>) -> Result<PathBuf, ConfigError> {
    let Some(value) = value else {
        return Err(refuse(
            DATA_DIR,
            "is not set; it must name the broker's data directory by an absolute path",
        ));
    };
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(refuse(
            DATA_DIR,
            &format!("is {:?}, which is not an absolute path", path.display()),
        ));
    }
    match std::fs::metadata(&path) {
        Ok(metadata) if !metadata.is_dir() => Err(refuse(
            DATA_DIR,
            &format!("is {:?}, which is not a directory", path.display()),
        )),
        _ => Ok(path),
    }
}

fn key_source_from(value: Option<OsString>) -> Result<KeySource, ConfigError> {
    let Some(value) = value else {
        return Err(refuse(
            KEY_SOURCE,
            "is not set; it must be keychain (macOS), keychain-debug (macOS, debug builds) or test (debug builds)",
        ));
    };
    if value == "keychain" {
        #[cfg(target_os = "macos")]
        return Ok(KeySource::Keychain);
        #[cfg(not(target_os = "macos"))]
        return Err(refuse(
            KEY_SOURCE,
            "is keychain, which exists only on macOS; this platform has the test key in debug builds only",
        ));
    }
    if value == "keychain-debug" {
        #[cfg(all(target_os = "macos", debug_assertions))]
        return Ok(KeySource::KeychainDebug);
        #[cfg(all(target_os = "macos", not(debug_assertions)))]
        return Err(refuse(
            KEY_SOURCE,
            "is keychain-debug, which a release build refuses; it opens stores with the product's Keychain item only",
        ));
        #[cfg(not(target_os = "macos"))]
        return Err(refuse(
            KEY_SOURCE,
            "is keychain-debug, which exists only on macOS; this platform has the test key in debug builds only",
        ));
    }
    if value == "test" {
        #[cfg(debug_assertions)]
        return Ok(KeySource::Test);
        #[cfg(not(debug_assertions))]
        return Err(refuse(
            KEY_SOURCE,
            "is test, which a release build refuses; it opens stores with the Keychain only",
        ));
    }
    Err(refuse(
        KEY_SOURCE,
        "has a value the broker does not know; it must be keychain (macOS), keychain-debug (macOS, debug builds) or test (debug builds)",
    ))
}

fn synthetic_from(value: Option<OsString>, key_source: KeySource) -> Result<bool, ConfigError> {
    let Some(value) = value else {
        return Ok(false);
    };
    if value != "1" {
        return Err(refuse(
            SYNTHETIC_AGENT,
            "has a value the broker does not know; it must be 1 or absent",
        ));
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = key_source;
        Err(refuse(
            SYNTHETIC_AGENT,
            "is set, which a release build refuses; it has no synthetic agent",
        ))
    }
    #[cfg(debug_assertions)]
    match key_source {
        KeySource::Test => Ok(true),
        #[cfg(target_os = "macos")]
        KeySource::Keychain => Err(synthetic_in_the_keychain()),
        #[cfg(target_os = "macos")]
        KeySource::KeychainDebug => Err(synthetic_in_the_keychain()),
    }
}

/// The refusal of the synthetic agent with a Keychain value of the key source.
#[cfg(all(target_os = "macos", debug_assertions))]
fn synthetic_in_the_keychain() -> ConfigError {
    refuse(
        SYNTHETIC_AGENT,
        &format!(
            "is 1, which needs {KEY_SOURCE}=test: synthetic records never go into a Keychain store"
        ),
    )
}

#[cfg(test)]
mod tests {
    //! These tests only read the variables they are given; none of them opens a store or
    //! touches the Keychain.

    use super::*;
    #[cfg(any(debug_assertions, target_os = "macos"))]
    use std::path::Path;

    fn vars(list: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        list.iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    fn absolute() -> String {
        std::env::temp_dir()
            .join("fabric-broker-config-test-no-such-dir")
            .to_string_lossy()
            .into_owned()
    }

    fn refused(list: &[(&str, &str)]) -> String {
        match config_from(vars(list)) {
            Err(ConfigError(line)) => line,
            Ok(config) => panic!("accepted: {config:?}"),
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_test_key_and_a_directory_are_a_configuration() {
        let dir = absolute();
        let config = config_from(vars(&[
            ("HOME", "/elsewhere"),
            (DATA_DIR, &dir),
            (KEY_SOURCE, "test"),
        ]))
        .unwrap();
        assert_eq!(config.data_dir, PathBuf::from(&dir));
        assert_eq!(config.key_source, KeySource::Test);
        assert!(!config.synthetic_agent);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_synthetic_agent_runs_with_the_test_key() {
        let dir = absolute();
        let config = config_from(vars(&[
            (DATA_DIR, &dir),
            (KEY_SOURCE, "test"),
            (SYNTHETIC_AGENT, "1"),
        ]))
        .unwrap();
        assert!(config.synthetic_agent);
    }

    #[test]
    fn the_synthetic_agent_is_refused_without_the_test_key() {
        let dir = absolute();
        let line = refused(&[
            (DATA_DIR, &dir),
            (KEY_SOURCE, "keychain"),
            (SYNTHETIC_AGENT, "1"),
        ]);
        if cfg!(target_os = "macos") {
            // The Keychain is a key source on macOS in both profiles, so the synthetic agent is
            // what is refused: in a debug build for want of the test key, in a release build
            // because it has none.
            assert!(line.contains(SYNTHETIC_AGENT), "{line}");
        } else {
            // Elsewhere the key source itself is refused first.
            assert!(line.contains(KEY_SOURCE), "{line}");
        }
    }

    #[test]
    fn a_missing_variable_is_named() {
        let dir = absolute();
        assert!(refused(&[(KEY_SOURCE, "test")]).contains(DATA_DIR));
        assert!(refused(&[(DATA_DIR, &dir)]).contains(KEY_SOURCE));
    }

    #[test]
    fn a_relative_data_directory_is_refused() {
        let line = refused(&[(DATA_DIR, "data"), (KEY_SOURCE, "test")]);
        assert!(
            line.contains(DATA_DIR) && line.contains("absolute"),
            "{line}"
        );
    }

    #[test]
    fn a_data_directory_that_is_a_file_is_refused() {
        let file = std::env::current_exe().unwrap();
        let line = refused(&[(DATA_DIR, &file.to_string_lossy()), (KEY_SOURCE, "test")]);
        assert!(
            line.contains(DATA_DIR) && line.contains("not a directory"),
            "{line}"
        );
    }

    #[test]
    fn an_unknown_value_is_refused_without_printing_it() {
        let dir = absolute();
        let line = refused(&[(DATA_DIR, &dir), (KEY_SOURCE, "secret-value-7f3a")]);
        assert!(line.contains(KEY_SOURCE), "{line}");
        assert!(!line.contains("secret-value-7f3a"), "{line}");
        let line = refused(&[
            (DATA_DIR, &dir),
            (KEY_SOURCE, "test"),
            (SYNTHETIC_AGENT, "secret-value-7f3a"),
        ]);
        // A release build refuses the test key before it reads the synthetic agent.
        let named = if cfg!(debug_assertions) {
            SYNTHETIC_AGENT
        } else {
            KEY_SOURCE
        };
        assert!(line.contains(named), "{line}");
        assert!(!line.contains("secret-value-7f3a"), "{line}");
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn a_release_build_refuses_the_test_key() {
        let dir = absolute();
        let line = refused(&[(DATA_DIR, &dir), (KEY_SOURCE, "test")]);
        assert!(
            line.contains(KEY_SOURCE) && line.contains("release build"),
            "{line}"
        );
    }

    #[cfg(all(target_os = "macos", not(debug_assertions)))]
    #[test]
    fn a_release_build_refuses_the_synthetic_agent() {
        // Only the variables are read; nothing here opens a store.
        let dir = absolute();
        let line = refused(&[
            (DATA_DIR, &dir),
            (KEY_SOURCE, "keychain"),
            (SYNTHETIC_AGENT, "1"),
        ]);
        assert!(
            line.contains(SYNTHETIC_AGENT) && line.contains("release build"),
            "{line}"
        );
    }

    /// A layout that passes every check of the three Isabelle paths, made of empty files: no
    /// Isabelle runs from it. Removed on drop.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    struct Layout {
        root: PathBuf,
        home: PathBuf,
        user: PathBuf,
        rules: PathBuf,
    }

    #[cfg(any(debug_assertions, target_os = "macos"))]
    impl Layout {
        fn new(label: &str) -> Layout {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "fabric-broker-config-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let home = root.join("isabelle");
            let user = root.join("user");
            let rules = root.join("rules");
            std::fs::create_dir_all(home.join("bin")).unwrap();
            std::fs::create_dir_all(&user).unwrap();
            std::fs::create_dir_all(rules.join("Fabric_Broker")).unwrap();
            let program = home.join("bin").join("isabelle");
            std::fs::write(&program, b"#!/bin/sh\nexit 1\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            for file in ["Fabric_Broker/ROOT", "Fabric_Broker/Fabric_Broker.thy"] {
                std::fs::write(rules.join(file), b"").unwrap();
            }
            Layout {
                root,
                home,
                user,
                rules,
            }
        }

        fn text(path: &Path) -> String {
            path.to_string_lossy().into_owned()
        }

        /// The three variables with this layout's paths.
        fn variables(&self) -> Vec<(&'static str, String)> {
            vec![
                (ISABELLE_HOME, Layout::text(&self.home)),
                (ISABELLE_USER_HOME, Layout::text(&self.user)),
                (RULES_DIR, Layout::text(&self.rules)),
            ]
        }
    }

    #[cfg(any(debug_assertions, target_os = "macos"))]
    impl Drop for Layout {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The key source this build accepts in a configuration that must pass.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    fn accepted_key() -> &'static str {
        if cfg!(debug_assertions) {
            "test"
        } else {
            "keychain"
        }
    }

    /// The data directory and the key source, then `extra`.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    fn with_base<'a>(dir: &'a str, extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let mut list = vec![(DATA_DIR, dir), (KEY_SOURCE, accepted_key())];
        list.extend_from_slice(extra);
        list
    }

    /// PW c40: the three Isabelle variables are read together or not at all.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn isabelle_variables_are_all_or_none() {
        let dir = absolute();
        let layout = Layout::new("all-or-none");
        assert!(!layout.rules.join("ROOTS").exists());
        let all = layout.variables();
        let none = config_from(vars(&with_base(&dir, &[]))).unwrap();
        assert_eq!(none.isabelle, None);
        let pairs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let config = config_from(vars(&with_base(&dir, &pairs))).unwrap();
        assert_eq!(
            config.isabelle,
            Some(IsabelleSettings {
                isabelle_home: layout.home.clone(),
                user_home: layout.user.clone(),
                rules_dir: layout.rules.clone(),
            })
        );
        for kept in [
            vec![0],
            vec![1],
            vec![2],
            vec![0, 1],
            vec![0, 2],
            vec![1, 2],
        ] {
            let some: Vec<(&str, &str)> = kept.iter().map(|&i| pairs[i]).collect();
            let line = refused(&with_base(&dir, &some));
            assert_eq!(line, NOT_TOGETHER, "{kept:?}");
            for name in [ISABELLE_HOME, ISABELLE_USER_HOME, RULES_DIR] {
                assert!(line.contains(name), "{line}");
            }
        }
    }

    /// PW c41: each Isabelle path is checked before anything starts, and the refusal names its
    /// variable and path.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn each_isabelle_path_is_checked_before_anything_starts() {
        let dir = absolute();
        let layout = Layout::new("paths");
        let home = Layout::text(&layout.home);
        let user = Layout::text(&layout.user);
        let rules = Layout::text(&layout.rules);
        let missing = Layout::text(&layout.root.join("missing"));
        let file = Layout::text(&layout.rules.join("Fabric_Broker").join("ROOT"));
        let cases: Vec<(&str, [&str; 3], &str)> = vec![
            (
                "a relative home",
                ["isabelle", &user, &rules],
                ISABELLE_HOME,
            ),
            (
                "a home with no bin/isabelle",
                [&user, &user, &rules],
                ISABELLE_HOME,
            ),
            ("a missing home", [&missing, &user, &rules], ISABELLE_HOME),
            (
                "a relative user home",
                [&home, "user", &rules],
                ISABELLE_USER_HOME,
            ),
            (
                "a missing user home",
                [&home, &missing, &rules],
                ISABELLE_USER_HOME,
            ),
            (
                "a user home that is a file",
                [&home, &file, &rules],
                ISABELLE_USER_HOME,
            ),
            ("relative rules", [&home, &user, "rules"], RULES_DIR),
            ("missing rules", [&home, &user, &missing], RULES_DIR),
        ];
        for (case, [h, u, r], named) in cases {
            let line = refused(&with_base(
                &dir,
                &[(ISABELLE_HOME, h), (ISABELLE_USER_HOME, u), (RULES_DIR, r)],
            ));
            assert!(
                line.starts_with(&format!("fabric-broker: {named} is ")),
                "{case}: {line}"
            );
            assert!(!line.contains('\n'), "{case}: {line}");
        }
        for file in ["Fabric_Broker/ROOT", "Fabric_Broker/Fabric_Broker.thy"] {
            let layout = Layout::new("rules-file");
            std::fs::remove_file(layout.rules.join(file)).unwrap();
            let all = layout.variables();
            let pairs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let line = refused(&with_base(&dir, &pairs));
            assert!(line.contains(RULES_DIR) && line.contains(file), "{line}");
            assert!(
                line.contains(&format!("{:?}", layout.rules.display())),
                "{line}"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let layout = Layout::new("not-executable");
            std::fs::set_permissions(
                layout.home.join("bin").join("isabelle"),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
            let all = layout.variables();
            let pairs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let line = refused(&with_base(&dir, &pairs));
            assert!(
                line.contains(ISABELLE_HOME) && line.contains("may not be executed"),
                "{line}"
            );
        }
    }

    /// e01 (replaces PW c42): the practice calendar runs in a debug build with the test key and a
    /// configured Isabelle, the three paths or an installed Isabelle that was found, with and
    /// without the synthetic agent; never without Isabelle. On macOS a Keychain value with
    /// Isabelle is not practice.
    #[cfg(debug_assertions)]
    #[test]
    fn practice_is_debug_test_key_and_isabelle() {
        let dir = absolute();
        let layout = Layout::new("practice");
        let all = layout.variables();
        let pairs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let alone = config_from(vars(&with_base(&dir, &pairs))).unwrap();
        assert_eq!(alone.key_source, KeySource::Test);
        assert!(!alone.synthetic_agent);
        assert!(alone.practice(), "the test key and Isabelle alone");
        let mut both = pairs.clone();
        both.push((SYNTHETIC_AGENT, "1"));
        assert!(
            config_from(vars(&with_base(&dir, &both)))
                .unwrap()
                .practice(),
            "the test key, Isabelle and the synthetic agent"
        );
        let synthetic_only = [(SYNTHETIC_AGENT, "1")];
        assert!(
            !config_from(vars(&with_base(&dir, &synthetic_only)))
                .unwrap()
                .practice(),
            "the synthetic agent without Isabelle"
        );
        assert!(
            !config_from(vars(&with_base(&dir, &[]))).unwrap().practice(),
            "the test key alone"
        );
        // R6-112: an installed Isabelle that was found counts as configured.
        let installed = Installed::new("e01");
        installed.install(Some(ISABELLE_VERSION));
        let found = installed.config(false);
        assert!(found.isabelle.is_some() && !found.synthetic_agent);
        assert!(found.practice(), "an installed Isabelle that was found");
        #[cfg(target_os = "macos")]
        for source in ["keychain", "keychain-debug"] {
            let mut list: Vec<(&str, &str)> = vec![(DATA_DIR, &dir), (KEY_SOURCE, source)];
            list.extend_from_slice(&pairs);
            let config = config_from(vars(&list)).unwrap();
            assert!(config.isabelle.is_some(), "{source}");
            assert!(!config.practice(), "{source} with Isabelle");
        }
    }

    /// e02 (PW c42r): a release build never runs the practice calendar, whatever its configuration
    /// holds. Only a value is built here; nothing opens a store.
    #[cfg(all(not(debug_assertions), target_os = "macos"))]
    #[test]
    fn practice_is_never_on_in_release() {
        let layout = Layout::new("release");
        let config = Config {
            data_dir: PathBuf::from(absolute()),
            key_source: KeySource::Keychain,
            synthetic_agent: true,
            isabelle: Some(IsabelleSettings {
                isabelle_home: layout.home.clone(),
                user_home: layout.user.clone(),
                rules_dir: layout.rules.clone(),
            }),
            installation: Installation::NotAsked,
            google: None,
        };
        assert!(!config.practice());
    }

    /// PW c43: the refusal of an unknown name lists every name the broker reads (D27, CO10): the
    /// eight of the store, the synthetic agent and the rule prover, the client file, and in a
    /// debug build the loopback port.
    #[test]
    fn the_refusal_lists_every_name_the_broker_reads() {
        let dir = absolute();
        let line = refused(&[(DATA_DIR, &dir), ("FABRIC_BROKER_ISABELLE", "x")]);
        for name in [
            DATA_DIR,
            KEY_SOURCE,
            SYNTHETIC_AGENT,
            ISABELLE_HOME,
            ISABELLE_USER_HOME,
            RULES_DIR,
            APP_RESOURCES_DIR,
            APP_SUPPORT_DIR,
            GOOGLE_CLIENT_FILE,
            #[cfg(debug_assertions)]
            GOOGLE_LOOPBACK_PORT,
        ] {
            assert!(line.contains(name), "{name}: {line}");
        }
    }

    #[test]
    fn the_variable_names_are_those_the_host_and_the_relay_spell() {
        // The relay's allowlist and the host spell these names too (fabric-desktop-relay); the
        // relay's test `allowlist_names_the_broker_variables` pins the same literals.
        assert_eq!(VARIABLE_PREFIX, "FABRIC_BROKER_");
        assert_eq!(DATA_DIR, "FABRIC_BROKER_DATA_DIR");
        assert_eq!(KEY_SOURCE, "FABRIC_BROKER_KEY_SOURCE");
        assert_eq!(SYNTHETIC_AGENT, "FABRIC_BROKER_SYNTHETIC_AGENT");
        assert_eq!(ISABELLE_HOME, "FABRIC_BROKER_ISABELLE_HOME");
        assert_eq!(ISABELLE_USER_HOME, "FABRIC_BROKER_ISABELLE_USER_HOME");
        assert_eq!(RULES_DIR, "FABRIC_BROKER_RULES_DIR");
        assert_eq!(APP_RESOURCES_DIR, "FABRIC_BROKER_APP_RESOURCES_DIR");
        assert_eq!(APP_SUPPORT_DIR, "FABRIC_BROKER_APP_SUPPORT_DIR");
    }

    /// A stand-in for the installed layout: a support folder, empty until [`Installed::install`]
    /// puts a stand-in Isabelle in it, and a resources folder that does not exist. No Isabelle
    /// runs from it. Removed on drop.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    struct Installed {
        root: PathBuf,
        resources: PathBuf,
        support: PathBuf,
    }

    #[cfg(any(debug_assertions, target_os = "macos"))]
    impl Installed {
        fn new(label: &str) -> Installed {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "fabric-broker-installed-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let support = root.join("support");
            std::fs::create_dir_all(&support).unwrap();
            Installed {
                resources: root.join("resources"),
                support,
                root,
            }
        }

        /// `<support>/Isabelle2025-2` with a `bin/isabelle` and, when `identifier` is given, an
        /// `etc/ISABELLE_IDENTIFIER` holding it. No user home is made.
        fn install(&self, identifier: Option<&str>) -> PathBuf {
            let home = self.support.join(INSTALLED_ISABELLE_DIR);
            std::fs::create_dir_all(home.join("bin")).unwrap();
            std::fs::create_dir_all(home.join("etc")).unwrap();
            std::fs::write(home.join("bin").join("isabelle"), b"#!/bin/sh\nexit 1\n").unwrap();
            if let Some(identifier) = identifier {
                std::fs::write(home.join("etc").join("ISABELLE_IDENTIFIER"), identifier).unwrap();
            }
            home
        }

        /// The two variables with this layout's folders.
        fn variables(&self) -> Vec<(&'static str, String)> {
            vec![
                (APP_RESOURCES_DIR, Layout::text(&self.resources)),
                (APP_SUPPORT_DIR, Layout::text(&self.support)),
            ]
        }

        fn config(&self, synthetic: bool) -> Config {
            let all = self.variables();
            let mut pairs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (*k, v.as_str())).collect();
            if synthetic {
                pairs.push((SYNTHETIC_AGENT, "1"));
            }
            config_from(vars(&with_base(&absolute(), &pairs))).unwrap()
        }
    }

    #[cfg(any(debug_assertions, target_os = "macos"))]
    impl Drop for Installed {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// PW I1: the two installed folders are read together or not at all.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn installed_folders_are_both_or_none() {
        let dir = absolute();
        let installed = Installed::new("both-or-none");
        let none = config_from(vars(&with_base(&dir, &[]))).unwrap();
        assert_eq!(none.installation, Installation::NotAsked);
        let all = installed.variables();
        for (name, value) in &all {
            let line = refused(&with_base(&dir, &[(*name, value.as_str())]));
            assert_eq!(line, APP_NOT_TOGETHER, "{name}");
            assert!(
                line.contains(APP_RESOURCES_DIR) && line.contains(APP_SUPPORT_DIR),
                "{line}"
            );
        }
        let pairs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (*k, v.as_str())).collect();
        assert!(config_from(vars(&with_base(&dir, &pairs))).is_ok());
    }

    /// PW I1: either installed folder with any of the three Isabelle paths is refused, naming both.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn installed_folders_and_isabelle_paths_are_exclusive() {
        let dir = absolute();
        let layout = Layout::new("exclusive");
        let installed = Installed::new("exclusive");
        let paths = layout.variables();
        let folders = installed.variables();
        for (app, folder) in &folders {
            for (path, value) in &paths {
                let line = refused(&with_base(
                    &dir,
                    &[(*app, folder.as_str()), (*path, value.as_str())],
                ));
                assert!(
                    line.starts_with(&format!("fabric-broker: {app} is set with {path};")),
                    "{line}"
                );
                assert!(!line.contains('\n'), "{line}");
            }
        }
        // All five set: still refused, not a choice of one.
        let mut all: Vec<(&str, &str)> = paths.iter().map(|(k, v)| (*k, v.as_str())).collect();
        all.extend(folders.iter().map(|(k, v)| (*k, v.as_str())));
        assert!(refused(&with_base(&dir, &all)).contains("not both"));
    }

    /// PW I1: each installed folder must be an absolute path.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn a_relative_installed_folder_is_refused() {
        let dir = absolute();
        let installed = Installed::new("relative");
        let resources = Layout::text(&installed.resources);
        let support = Layout::text(&installed.support);
        for (case, r, s, named) in [
            (
                "resources",
                "Resources",
                support.as_str(),
                APP_RESOURCES_DIR,
            ),
            ("support", resources.as_str(), "support", APP_SUPPORT_DIR),
        ] {
            let line = refused(&with_base(
                &dir,
                &[(APP_RESOURCES_DIR, r), (APP_SUPPORT_DIR, s)],
            ));
            assert!(
                line.starts_with(&format!("fabric-broker: {named} is ")),
                "{case}: {line}"
            );
            assert!(line.contains("not an absolute path"), "{case}: {line}");
        }
    }

    /// PW I4, I7, I8: Isabelle2025-2 in the support folder gives the paths of
    /// `GateConfig::for_installation`; the user home need not exist and the rule files are not
    /// looked at.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn an_installed_isabelle_gives_the_installed_layout() {
        let installed = Installed::new("found");
        installed.install(Some(ISABELLE_VERSION));
        let config = installed.config(false);
        let gate = fabric_broker_policy::GateConfig::for_installation(
            &installed.resources,
            &installed.support,
            Path::new("/work"),
            "name",
        );
        assert_eq!(
            config.isabelle,
            Some(IsabelleSettings {
                isabelle_home: gate.isabelle_home,
                user_home: gate.user_home.clone(),
                rules_dir: gate.rules_dir.clone(),
            })
        );
        assert!(!gate.user_home.exists(), "the user home need not exist");
        assert!(!gate.rules_dir.exists(), "the rule files are not looked at");
        assert_eq!(
            config.installation,
            Installation::Found {
                resources_dir: installed.resources.clone(),
                support_dir: installed.support.clone(),
            }
        );
        assert_eq!(config.installation.line(), None);
        // The identifier as the distribution writes it, with no line feed, and with one.
        installed.install(Some("Isabelle2025-2\n"));
        assert!(installed.config(false).isabelle.is_some());
    }

    /// PW I4: an empty support folder is a run without a rule prover, not a refusal; the line names
    /// the folder.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn a_missing_installation_is_a_run_without_a_rule_prover() {
        let installed = Installed::new("missing");
        let config = installed.config(false);
        let home = installed.support.join(INSTALLED_ISABELLE_DIR);
        assert_eq!(config.isabelle, None);
        assert_eq!(
            config.installation,
            Installation::Missing {
                isabelle_home: home.clone(),
                unreadable: None,
            }
        );
        let line = config.installation.line().unwrap();
        assert_eq!(
            line,
            format!(
                "fabric-broker: Isabelle2025-2 is not installed: {:?} holds no file bin/isabelle; the rule prover does not run in this run",
                home.display()
            )
        );
        assert!(!config.practice());
    }

    /// PW I4, I6: another Isabelle in the folder is not installed; the line names the name found.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn another_isabelle_version_is_not_installed() {
        for (written, name) in [(Some("Isabelle2024"), "Isabelle2024"), (None, "")] {
            let installed = Installed::new("other");
            let home = installed.install(written);
            let config = installed.config(false);
            assert_eq!(config.isabelle, None, "{name}");
            assert_eq!(
                config.installation,
                Installation::OtherVersion {
                    isabelle_home: home.clone(),
                    name: name.to_owned(),
                }
            );
            let line = config.installation.line().unwrap();
            assert!(
                line.contains(&format!("holds {name:?}, another version")),
                "{line}"
            );
            assert!(line.contains(&format!("{:?}", home.display())), "{line}");
            assert!(!line.contains('\n'), "{line}");
        }
    }

    /// PW I4: an identifier that cannot be read is taken as not installed, with the error in the
    /// line.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn an_unreadable_installation_is_taken_as_missing() {
        let installed = Installed::new("unreadable");
        let home = installed.install(None);
        std::fs::create_dir(home.join("etc").join("ISABELLE_IDENTIFIER")).unwrap();
        let config = installed.config(false);
        assert_eq!(config.isabelle, None);
        let Installation::Missing {
            isabelle_home,
            unreadable: Some(_),
        } = &config.installation
        else {
            panic!("{:?}", config.installation);
        };
        assert_eq!(isabelle_home, &home);
        let line = config.installation.line().unwrap();
        assert!(line.contains("taken as not installed"), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    /// PW I4: a synthetic run whose installation is missing keeps its classifier: it is not a
    /// practice run.
    #[cfg(debug_assertions)]
    #[test]
    fn a_synthetic_run_with_a_missing_installation_is_not_practice() {
        let installed = Installed::new("synthetic");
        let config = installed.config(true);
        assert!(config.synthetic_agent);
        assert!(!config.practice());
        installed.install(Some(ISABELLE_VERSION));
        assert!(installed.config(true).practice());
    }

    #[test]
    fn an_unknown_broker_variable_is_refused() {
        let dir = absolute();
        let line = refused(&[
            (DATA_DIR, &dir),
            (KEY_SOURCE, "test"),
            ("FABRIC_BROKER_KEYSOURCE", "test"),
        ]);
        assert!(line.contains("FABRIC_BROKER_KEYSOURCE"), "{line}");
    }

    #[test]
    fn variables_outside_the_prefix_are_ignored() {
        assert!(!is_broker_variable(OsStr::new("FABRIC_DESKTOP_DATA_DIR")));
        assert!(!is_broker_variable(OsStr::new("FABRIC_BROKER")));
        assert!(is_broker_variable(OsStr::new("FABRIC_BROKER_UNDER_TEST")));
        assert_eq!(
            is_broker_variable(OsStr::new("fabric_broker_x")),
            cfg!(windows)
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_keychain_is_refused_off_macos() {
        let dir = absolute();
        let line = refused(&[(DATA_DIR, &dir), (KEY_SOURCE, "keychain")]);
        assert!(
            line.contains(KEY_SOURCE) && line.contains("macOS"),
            "{line}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_keychain_is_a_key_source_on_macos() {
        // Only the variables are read; nothing here opens a store.
        let dir = absolute();
        let config = config_from(vars(&[(DATA_DIR, &dir), (KEY_SOURCE, "keychain")])).unwrap();
        assert_eq!(config.key_source, KeySource::Keychain);
    }

    /// e22: a debug build on macOS takes the Keychain under the debug names. Only the variables
    /// are read; nothing here opens a store.
    #[cfg(all(target_os = "macos", debug_assertions))]
    #[test]
    fn keychain_debug_is_a_key_source_of_a_debug_build_on_macos() {
        let dir = absolute();
        let config =
            config_from(vars(&[(DATA_DIR, &dir), (KEY_SOURCE, "keychain-debug")])).unwrap();
        assert_eq!(config.key_source, KeySource::KeychainDebug);
        assert!(!config.synthetic_agent);
    }

    /// e22: the synthetic agent is refused with `keychain-debug` as with `keychain`.
    #[cfg(all(target_os = "macos", debug_assertions))]
    #[test]
    fn the_synthetic_agent_is_refused_with_keychain_debug() {
        let dir = absolute();
        let line = refused(&[
            (DATA_DIR, &dir),
            (KEY_SOURCE, "keychain-debug"),
            (SYNTHETIC_AGENT, "1"),
        ]);
        assert_eq!(
            line,
            "fabric-broker: FABRIC_BROKER_SYNTHETIC_AGENT is 1, which needs FABRIC_BROKER_KEY_SOURCE=test: synthetic records never go into a Keychain store"
        );
        let keychain = refused(&[
            (DATA_DIR, &dir),
            (KEY_SOURCE, "keychain"),
            (SYNTHETIC_AGENT, "1"),
        ]);
        assert_eq!(line, keychain);
    }

    /// e22: a run with `keychain-debug` is never a practice run, even with Isabelle configured.
    #[cfg(all(target_os = "macos", debug_assertions))]
    #[test]
    fn keychain_debug_is_never_practice() {
        let dir = absolute();
        let layout = Layout::new("keychain-debug");
        let all = layout.variables();
        let mut list: Vec<(&str, &str)> = vec![(DATA_DIR, &dir), (KEY_SOURCE, "keychain-debug")];
        list.extend(all.iter().map(|(k, v)| (*k, v.as_str())));
        let config = config_from(vars(&list)).unwrap();
        assert!(config.isabelle.is_some());
        assert!(!config.practice());
        list.push((SYNTHETIC_AGENT, "1"));
        assert!(refused(&list).contains(SYNTHETIC_AGENT));

        // A configuration built by hand, which the rules never build, is not practice either.
        let by_hand = Config {
            key_source: KeySource::KeychainDebug,
            synthetic_agent: true,
            ..config
        };
        assert!(by_hand.isabelle.is_some());
        assert!(!by_hand.practice());
        let keychain = Config {
            key_source: KeySource::Keychain,
            ..by_hand.clone()
        };
        assert!(!keychain.practice());
        let test = Config {
            key_source: KeySource::Test,
            ..by_hand
        };
        assert!(
            test.practice(),
            "the test key with the same fields is practice"
        );
    }

    /// e22: a release build refuses `keychain-debug` with its own line; main maps every refusal
    /// to exit 78. Only the variables are read; nothing here opens a store.
    #[cfg(all(target_os = "macos", not(debug_assertions)))]
    #[test]
    fn a_release_build_refuses_keychain_debug() {
        let dir = absolute();
        let line = refused(&[(DATA_DIR, &dir), (KEY_SOURCE, "keychain-debug")]);
        assert_eq!(
            line,
            "fabric-broker: FABRIC_BROKER_KEY_SOURCE is keychain-debug, which a release build refuses; it opens stores with the product's Keychain item only"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn keychain_debug_is_refused_off_macos() {
        let dir = absolute();
        let line = refused(&[(DATA_DIR, &dir), (KEY_SOURCE, "keychain-debug")]);
        assert!(
            line.contains(KEY_SOURCE) && line.contains("keychain-debug") && line.contains("macOS"),
            "{line}"
        );
    }

    /// A value no refusal may print: it would be recognised in a line.
    const SECRET: &str = "secret-value-7f3a";

    /// An absolute client file whose path holds [`SECRET`]. Nothing is created: the file is not
    /// read here.
    fn client_file() -> String {
        std::env::temp_dir()
            .join(SECRET)
            .join("client.json")
            .to_string_lossy()
            .into_owned()
    }

    /// The four lines of the Google refusals, in their order.
    #[cfg(debug_assertions)]
    fn practice_with_google(variable: &str) -> String {
        format!(
            "fabric-broker: {variable} is set together with FABRIC_BROKER_KEY_SOURCE=test and the rule prover; that is a practice run, which has no Google provider"
        )
    }
    #[cfg(all(target_os = "macos", debug_assertions))]
    const PORT_WITHOUT_THE_TEST_KEY: &str = "fabric-broker: FABRIC_BROKER_GOOGLE_LOOPBACK_PORT is set, which needs FABRIC_BROKER_KEY_SOURCE=test: only a run with the test key talks to the fake Google server";
    #[cfg(debug_assertions)]
    const PORT_WITHOUT_A_CLIENT_FILE: &str = "fabric-broker: FABRIC_BROKER_GOOGLE_LOOPBACK_PORT is set without FABRIC_BROKER_GOOGLE_CLIENT_FILE, which a run with Google needs";
    #[cfg(debug_assertions)]
    const TEST_KEY_WITHOUT_A_PORT: &str = "fabric-broker: FABRIC_BROKER_GOOGLE_CLIENT_FILE is set with FABRIC_BROKER_KEY_SOURCE=test and without FABRIC_BROKER_GOOGLE_LOOPBACK_PORT: a run with the test key never reaches Google, only the fake Google server";
    #[cfg(any(debug_assertions, target_os = "macos"))]
    const RELATIVE_CLIENT_FILE: &str = "fabric-broker: FABRIC_BROKER_GOOGLE_CLIENT_FILE is not an absolute path; it must name Google's client file by one";
    #[cfg(debug_assertions)]
    const NOT_A_PORT: &str =
        "fabric-broker: FABRIC_BROKER_GOOGLE_LOOPBACK_PORT is not a port number from 1 to 65535";

    /// `line` is `expected` and holds neither the client file's path nor [`SECRET`].
    #[cfg(any(debug_assertions, target_os = "macos"))]
    fn assert_refused(list: &[(&str, &str)], expected: &str) {
        let line = refused(list);
        assert_eq!(line, expected, "{list:?}");
        assert!(!line.contains(SECRET), "{line}");
        assert!(!line.contains(&client_file()), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    /// e04 (ED2): the test key, a rule prover and a Google name are refused, naming the Google
    /// variable and printing no value: with the three paths and with an installed Isabelle that
    /// was found, with the client file, the port, or both (the client file is named first).
    #[cfg(debug_assertions)]
    #[test]
    fn the_test_key_the_rule_prover_and_google_are_refused() {
        let dir = absolute();
        let file = client_file();
        let layout = Layout::new("ed2");
        let paths = layout.variables();
        let installed = Installed::new("ed2");
        installed.install(Some(ISABELLE_VERSION));
        let folders = installed.variables();
        for prover in [&paths, &folders] {
            let base: Vec<(&str, &str)> = prover.iter().map(|(k, v)| (*k, v.as_str())).collect();
            for (google, named) in [
                (
                    vec![(GOOGLE_CLIENT_FILE, file.as_str())],
                    GOOGLE_CLIENT_FILE,
                ),
                (vec![(GOOGLE_LOOPBACK_PORT, "4711")], GOOGLE_LOOPBACK_PORT),
                (
                    vec![
                        (GOOGLE_LOOPBACK_PORT, "4711"),
                        (GOOGLE_CLIENT_FILE, file.as_str()),
                    ],
                    GOOGLE_CLIENT_FILE,
                ),
            ] {
                let mut list = base.clone();
                list.extend(google);
                assert_refused(&with_base(&dir, &list), &practice_with_google(named));
                list.push((SYNTHETIC_AGENT, "1"));
                assert_refused(&with_base(&dir, &list), &practice_with_google(named));
            }
        }
    }

    /// R8-69: the loopback port without a client file, and R8-70: the client file without the
    /// loopback port under the test key, each with its own line.
    #[cfg(debug_assertions)]
    #[test]
    fn the_test_key_needs_the_client_file_and_the_port_together() {
        let dir = absolute();
        let file = client_file();
        assert_refused(
            &with_base(&dir, &[(GOOGLE_LOOPBACK_PORT, "4711")]),
            PORT_WITHOUT_A_CLIENT_FILE,
        );
        assert_refused(
            &with_base(&dir, &[(GOOGLE_CLIENT_FILE, &file)]),
            TEST_KEY_WITHOUT_A_PORT,
        );
        assert_refused(
            &with_base(&dir, &[(GOOGLE_CLIENT_FILE, &file), (SYNTHETIC_AGENT, "1")]),
            TEST_KEY_WITHOUT_A_PORT,
        );
    }

    /// R8-69: the loopback port with a Keychain key source is refused, with and without the
    /// client file. Only the variables are read; nothing here opens a store.
    #[cfg(all(target_os = "macos", debug_assertions))]
    #[test]
    fn the_loopback_port_needs_the_test_key() {
        let dir = absolute();
        let file = client_file();
        for source in ["keychain", "keychain-debug"] {
            for list in [
                vec![(DATA_DIR, dir.as_str()), (KEY_SOURCE, source)],
                vec![
                    (DATA_DIR, dir.as_str()),
                    (KEY_SOURCE, source),
                    (GOOGLE_CLIENT_FILE, file.as_str()),
                ],
            ] {
                let mut list = list;
                list.push((GOOGLE_LOOPBACK_PORT, "4711"));
                assert_refused(&list, PORT_WITHOUT_THE_TEST_KEY);
            }
        }
    }

    /// The values: a client file that is not absolute, and a port that is not a number from 1 to
    /// 65535, each refused without printing it.
    #[cfg(debug_assertions)]
    #[test]
    fn the_google_values_are_checked() {
        let dir = absolute();
        let file = client_file();
        let relative = format!("{SECRET}/client.json");
        assert_refused(
            &with_base(
                &dir,
                &[
                    (GOOGLE_CLIENT_FILE, &relative),
                    (GOOGLE_LOOPBACK_PORT, "4711"),
                ],
            ),
            RELATIVE_CLIENT_FILE,
        );
        assert_refused(
            &with_base(
                &dir,
                &[(GOOGLE_CLIENT_FILE, ""), (GOOGLE_LOOPBACK_PORT, "4711")],
            ),
            RELATIVE_CLIENT_FILE,
        );
        for port in ["0", "65536", "99999999999", "-1", "", " 4711", SECRET] {
            assert_refused(
                &with_base(
                    &dir,
                    &[(GOOGLE_CLIENT_FILE, &file), (GOOGLE_LOOPBACK_PORT, port)],
                ),
                NOT_A_PORT,
            );
        }
        // Both values wrong: the client file is named first.
        assert_refused(
            &with_base(
                &dir,
                &[
                    (GOOGLE_CLIENT_FILE, &relative),
                    (GOOGLE_LOOPBACK_PORT, SECRET),
                ],
            ),
            RELATIVE_CLIENT_FILE,
        );
        // Accepted, as recorded: a leading plus sign and a leading zero are read as 4711.
        for port in ["+4711", "04711"] {
            let config = config_from(vars(&with_base(
                &dir,
                &[(GOOGLE_CLIENT_FILE, &file), (GOOGLE_LOOPBACK_PORT, port)],
            )))
            .unwrap_or_else(|e| panic!("{port}: {e}"));
            assert_eq!(
                config.google.and_then(|google| google.loopback_port),
                Some(4711),
                "{port}"
            );
        }
    }

    /// The order of the refusals (`google_from`): a configuration that two of them refuse gets
    /// the earlier one's line. The pairs (1, 2) and (3, 4) cannot meet: (1) needs the test key
    /// and (2) its absence, (3) needs the port and (4) its absence. Every rule of a name comes
    /// before the checks of the values.
    #[cfg(debug_assertions)]
    #[test]
    fn the_google_refusals_come_in_one_order() {
        let dir = absolute();
        let file = client_file();
        let relative = format!("{SECRET}/client.json");
        let layout = Layout::new("order");
        let paths = layout.variables();
        let prover: Vec<(&str, &str)> = paths.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let with_prover = |google: &[(&'static str, &str)]| -> Vec<(String, String)> {
            let mut list: Vec<(&str, &str)> = prover.clone();
            list.extend_from_slice(google);
            with_base(&dir, &list)
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect()
        };
        let check = |owned: Vec<(String, String)>, expected: &str| {
            let list: Vec<(&str, &str)> = owned
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            assert_refused(&list, expected);
        };
        // (1) before (3): the test key, the rule prover and the port without a client file.
        check(
            with_prover(&[(GOOGLE_LOOPBACK_PORT, "4711")]),
            &practice_with_google(GOOGLE_LOOPBACK_PORT),
        );
        // (1) before (4): the test key, the rule prover and the client file without the port.
        check(
            with_prover(&[(GOOGLE_CLIENT_FILE, &file)]),
            &practice_with_google(GOOGLE_CLIENT_FILE),
        );
        // (1) before the values.
        check(
            with_prover(&[(GOOGLE_CLIENT_FILE, &relative), (GOOGLE_LOOPBACK_PORT, "0")]),
            &practice_with_google(GOOGLE_CLIENT_FILE),
        );
        // (3) before the port's value.
        assert_refused(
            &with_base(&dir, &[(GOOGLE_LOOPBACK_PORT, SECRET)]),
            PORT_WITHOUT_A_CLIENT_FILE,
        );
        // (4) before the client file's value.
        assert_refused(
            &with_base(&dir, &[(GOOGLE_CLIENT_FILE, &relative)]),
            TEST_KEY_WITHOUT_A_PORT,
        );
        // (2) before (3), and before the port's value.
        #[cfg(target_os = "macos")]
        for port in ["4711", SECRET] {
            assert_refused(
                &[
                    (DATA_DIR, &dir),
                    (KEY_SOURCE, "keychain"),
                    (GOOGLE_LOOPBACK_PORT, port),
                ],
                PORT_WITHOUT_THE_TEST_KEY,
            );
        }
        // (2) before the client file's value: a Keychain key source, the port and a relative
        // client file.
        #[cfg(target_os = "macos")]
        assert_refused(
            &[
                (DATA_DIR, &dir),
                (KEY_SOURCE, "keychain"),
                (GOOGLE_LOOPBACK_PORT, "4711"),
                (GOOGLE_CLIENT_FILE, &relative),
            ],
            PORT_WITHOUT_THE_TEST_KEY,
        );
        // The rules of the key source and the rule prover come before every Google rule.
        assert!(
            refused(&with_base(
                &dir,
                &[(ISABELLE_HOME, "isabelle"), (GOOGLE_LOOPBACK_PORT, "4711")]
            ))
            .contains("together, or none")
        );
    }

    /// Row 8 of E.1.2: the test key, the client file and the loopback port, no rule prover, with
    /// or without the synthetic agent, are accepted and are not a practice run.
    #[cfg(debug_assertions)]
    #[test]
    fn the_test_key_with_google_on_the_fake_is_accepted() {
        let dir = absolute();
        let file = client_file();
        for synthetic in [false, true] {
            let mut list = with_base(
                &dir,
                &[(GOOGLE_CLIENT_FILE, &file), (GOOGLE_LOOPBACK_PORT, "65535")],
            );
            if synthetic {
                list.push((SYNTHETIC_AGENT, "1"));
            }
            let config = config_from(vars(&list)).unwrap();
            assert_eq!(config.key_source, KeySource::Test);
            assert_eq!(config.synthetic_agent, synthetic);
            assert_eq!(config.isabelle, None);
            assert_eq!(
                config.google,
                Some(GoogleSettings {
                    client_file: PathBuf::from(&file),
                    loopback_port: Some(65535),
                })
            );
            assert!(!config.practice(), "row 8 is not a practice run");
        }
        // An installation that is missing is no rule prover: still row 8, not ED2.
        let installed = Installed::new("row-8");
        let mut list: Vec<(&str, String)> = installed.variables();
        list.push((GOOGLE_CLIENT_FILE, file.clone()));
        list.push((GOOGLE_LOOPBACK_PORT, "1".to_owned()));
        let pairs: Vec<(&str, &str)> = list.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let config = config_from(vars(&with_base(&dir, &pairs))).unwrap();
        assert_eq!(config.isabelle, None);
        assert!(config.google.is_some() && !config.practice());
    }

    /// Neither Google name: no Google settings.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn without_a_google_name_there_is_no_google() {
        let dir = absolute();
        assert_eq!(
            config_from(vars(&with_base(&dir, &[]))).unwrap().google,
            None
        );
    }

    /// A client file that is not an absolute path is refused with a Keychain key source too,
    /// without printing it. Only the variables are read; nothing here opens a store.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_relative_client_file_is_refused_with_the_keychain() {
        let dir = absolute();
        let relative = format!("{SECRET}/client.json");
        assert_refused(
            &[
                (DATA_DIR, &dir),
                (KEY_SOURCE, "keychain"),
                (GOOGLE_CLIENT_FILE, &relative),
            ],
            RELATIVE_CLIENT_FILE,
        );
    }

    /// R8-82 and row 7 of E.1.2: a Keychain key source with the client file is accepted with and
    /// without a rule prover, has no port and is never practice. Only the variables are read;
    /// parsing names the key source and opens no Keychain.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_keychain_key_source_with_google_is_accepted_with_and_without_a_rule_prover() {
        let dir = absolute();
        let file = client_file();
        let layout = Layout::new("keychain-google");
        let paths = layout.variables();
        #[cfg(debug_assertions)]
        let sources = ["keychain", "keychain-debug"];
        #[cfg(not(debug_assertions))]
        let sources = ["keychain"];
        for source in sources {
            for prover in [false, true] {
                let mut list: Vec<(&str, &str)> = vec![
                    (DATA_DIR, &dir),
                    (KEY_SOURCE, source),
                    (GOOGLE_CLIENT_FILE, &file),
                ];
                if prover {
                    list.extend(paths.iter().map(|(k, v)| (*k, v.as_str())));
                }
                let config = config_from(vars(&list)).unwrap();
                assert_eq!(config.isabelle.is_some(), prover, "{source}");
                assert_eq!(
                    config.google,
                    Some(GoogleSettings {
                        client_file: PathBuf::from(&file),
                        #[cfg(debug_assertions)]
                        loopback_port: None,
                    }),
                    "{source}"
                );
                assert!(!config.practice(), "{source}");
            }
        }
    }

    /// E.1.1's third term: a configuration with Google is never practice, even one built by hand
    /// with the test key and a rule prover, which the rules refuse (ED2).
    #[cfg(debug_assertions)]
    #[test]
    fn a_run_with_google_is_never_practice() {
        let dir = absolute();
        let layout = Layout::new("practice-google");
        let paths = layout.variables();
        let pairs: Vec<(&str, &str)> = paths.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let practice = config_from(vars(&with_base(&dir, &pairs))).unwrap();
        assert!(practice.practice());
        let by_hand = Config {
            google: Some(GoogleSettings {
                client_file: PathBuf::from(client_file()),
                loopback_port: Some(4711),
            }),
            ..practice
        };
        assert!(!by_hand.practice());
    }

    /// The Google names, as the host and the relay spell them; in a debug build the refusal of
    /// an unknown name lists both.
    #[test]
    fn the_google_names_are_those_the_host_and_the_relay_spell() {
        assert_eq!(GOOGLE_CLIENT_FILE, "FABRIC_BROKER_GOOGLE_CLIENT_FILE");
        #[cfg(debug_assertions)]
        assert_eq!(GOOGLE_LOOPBACK_PORT, "FABRIC_BROKER_GOOGLE_LOOPBACK_PORT");
        let dir = absolute();
        let line = refused(&[(DATA_DIR, &dir), ("FABRIC_BROKER_GOOGLE", "x")]);
        assert!(line.contains(GOOGLE_CLIENT_FILE), "{line}");
        assert_eq!(
            line.contains("FABRIC_BROKER_GOOGLE_LOOPBACK_PORT"),
            cfg!(debug_assertions),
            "{line}"
        );
    }

    /// CO10: a release build does not have the loopback port's name. It is refused by the line of
    /// an unknown name, whose list does not hold it, before anything else is read.
    #[cfg(not(debug_assertions))]
    #[test]
    fn a_release_build_does_not_know_the_loopback_port() {
        let dir = absolute();
        let line = refused(&[
            (DATA_DIR, &dir),
            (KEY_SOURCE, "keychain"),
            (GOOGLE_CLIENT_FILE, &client_file()),
            ("FABRIC_BROKER_GOOGLE_LOOPBACK_PORT", "4711"),
        ]);
        assert_eq!(
            line,
            "fabric-broker: FABRIC_BROKER_GOOGLE_LOOPBACK_PORT is not a variable of the broker; it reads only FABRIC_BROKER_DATA_DIR, FABRIC_BROKER_KEY_SOURCE, FABRIC_BROKER_SYNTHETIC_AGENT, FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME, FABRIC_BROKER_RULES_DIR, FABRIC_BROKER_APP_RESOURCES_DIR, FABRIC_BROKER_APP_SUPPORT_DIR and FABRIC_BROKER_GOOGLE_CLIENT_FILE"
        );
        assert!(!line.contains("4711"), "{line}");
    }

    /// In a debug build the refusal of an unknown name lists the ten names.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_build_lists_ten_names() {
        let dir = absolute();
        let line = refused(&[(DATA_DIR, &dir), ("FABRIC_BROKER_ISABELLE", "x")]);
        assert_eq!(
            line,
            "fabric-broker: FABRIC_BROKER_ISABELLE is not a variable of the broker; it reads only FABRIC_BROKER_DATA_DIR, FABRIC_BROKER_KEY_SOURCE, FABRIC_BROKER_SYNTHETIC_AGENT, FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME, FABRIC_BROKER_RULES_DIR, FABRIC_BROKER_APP_RESOURCES_DIR, FABRIC_BROKER_APP_SUPPORT_DIR, FABRIC_BROKER_GOOGLE_CLIENT_FILE and FABRIC_BROKER_GOOGLE_LOOPBACK_PORT"
        );
    }
}
