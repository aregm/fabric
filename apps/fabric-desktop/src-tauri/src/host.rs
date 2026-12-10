//! The host's state: one broker child at most, the connection state, and the webview's channel.
//!
//! Nothing here is Tauri, so it is tested without a window. The host relays and nothing more:
//! it never builds a frame, never answers for the broker and never looks at what a request
//! asks for. It holds no Google credential and no database: it tells the broker where its
//! store lives and where its key comes from ([`BrokerStore`]), and the broker opens it. It also
//! tells it where Isabelle and the rule theory are ([`BrokerProver`]): the installed layout, or
//! in a debug build the developer's three paths; the broker checks them and runs the prover. A
//! debug host also passes on the two Google names it was given ([`BrokerGoogle`]), as given; the
//! broker reads them.

#[cfg(debug_assertions)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use fabric_desktop_contracts::owner::OwnerResponse;
use fabric_desktop_contracts::{Entry, Frame, decode};
use fabric_desktop_relay::{
    BROKER_APP_RESOURCES_DIR as APP_RESOURCES_DIR, BROKER_APP_SUPPORT_DIR as APP_SUPPORT_DIR,
    BROKER_DATA_DIR as DATA_DIR, BROKER_GOOGLE_CLIENT_FILE as GOOGLE_CLIENT_FILE,
    BROKER_GOOGLE_LOOPBACK_PORT as GOOGLE_LOOPBACK_PORT, BROKER_ISABELLE_HOME as ISABELLE_HOME,
    BROKER_ISABELLE_USER_HOME as ISABELLE_USER_HOME, BROKER_KEY_SOURCE as KEY_SOURCE,
    BROKER_RULES_DIR as RULES_DIR, BROKER_SYNTHETIC_AGENT as SYNTHETIC_AGENT, BrokerConfig,
    ENVIRONMENT_ALLOWLIST, Event, InstanceError, InstanceLock, QUIT_DRAIN, Session,
    is_broker_variable, same_name as is_variable,
};

use crate::bridge::{DisconnectReason, HostMessage, HostState, SendRefusal};

/// Where the host's messages go: the channel of the attached webview.
pub type Sink = Box<dyn Fn(HostMessage) + Send + Sync>;

/// Writes one line per event to stderr when the environment variable `FABRIC_DESKTOP_TRACE` is
/// `1`. A line holds methods, ids, sequences and sizes, never the content of a frame.
#[derive(Clone, Copy)]
pub struct Trace {
    enabled: bool,
    started: Instant,
}

impl Trace {
    #[must_use]
    pub fn from_environment() -> Trace {
        Trace::new(std::env::var_os("FABRIC_DESKTOP_TRACE").is_some_and(|value| value == "1"))
    }

    #[must_use]
    pub fn new(enabled: bool) -> Trace {
        Trace {
            enabled,
            started: Instant::now(),
        }
    }

    fn line(&self, text: impl FnOnce() -> String) {
        if self.enabled {
            eprintln!(
                "fabric-desktop +{:04}ms {}",
                self.started.elapsed().as_millis(),
                text()
            );
        }
    }
}

/// Where the broker's store key comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerKeySource {
    /// The generic password in the login Keychain under the product's names: the product.
    Keychain,
    /// The generic password in the login Keychain under the debug names: debug builds given a
    /// scratch directory and no test key. Only the host sends it; it refuses it in its own
    /// environment.
    #[cfg(debug_assertions)]
    KeychainDebug,
    /// The public test key: debug builds started from a terminal with a scratch directory. A
    /// release host never sends it.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    Test,
}

impl BrokerKeySource {
    fn as_str(self) -> &'static str {
        match self {
            BrokerKeySource::Keychain => "keychain",
            #[cfg(debug_assertions)]
            BrokerKeySource::KeychainDebug => "keychain-debug",
            BrokerKeySource::Test => "test",
        }
    }
}

/// Where the broker's rule prover finds Isabelle and the rule theory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrokerProver {
    /// The developer mode: three absolute paths, all or none. Only a debug host passes them,
    /// with any store; the broker checks them before it starts and refuses a wrong one (exit 78).
    Developer {
        /// The Isabelle distribution's root (`FABRIC_BROKER_ISABELLE_HOME`).
        isabelle_home: PathBuf,
        /// Isabelle's per-user directory (`FABRIC_BROKER_ISABELLE_USER_HOME`).
        isabelle_user_home: PathBuf,
        /// The directory with `Fabric_Broker/` (`FABRIC_BROKER_RULES_DIR`).
        rules_dir: PathBuf,
    },
    /// The installed layout: every host that does not pass the developer's paths. The broker
    /// looks for `Isabelle2025-2` in the support folder and runs no prover if it is not there.
    Installed {
        /// The application's resources folder, which holds `isabelle/Fabric_Broker/`
        /// (`FABRIC_BROKER_APP_RESOURCES_DIR`): Tauri's resource folder, `Contents/Resources`
        /// in a bundle.
        resources_dir: PathBuf,
        /// The host's own folder, which holds `instance.lock` and `broker/`
        /// (`FABRIC_BROKER_APP_SUPPORT_DIR`).
        support_dir: PathBuf,
    },
}

/// The store settings the host gives the broker (design 10.6), and where its prover is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerStore {
    /// The broker's data directory: `broker` under the host's directory.
    pub data_dir: PathBuf,
    /// Where the store key comes from.
    pub key_source: BrokerKeySource,
    /// True when the broker runs its synthetic agent (debug builds, test key only).
    pub synthetic_agent: bool,
    /// Where Isabelle and the rule theory are. The host always sets it; `None` (only in tests)
    /// passes none of the prover's variables.
    pub prover: Option<BrokerProver>,
    /// The Google names to pass on: empty in a release build, which ignores them.
    pub google: BrokerGoogle,
}

/// The two Google names a debug host passes on to the broker, each exactly as it was given. The
/// host does not look at the values; every rule about them is the broker's (ED2, CO10, R8-70),
/// but for ED2's case of the three prover paths and the need of a scratch directory
/// ([`BrokerStore::from_environment`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrokerGoogle {
    /// The value of `FABRIC_BROKER_GOOGLE_CLIENT_FILE`.
    pub client_file: Option<OsString>,
    /// The value of `FABRIC_BROKER_GOOGLE_LOOPBACK_PORT`.
    pub loopback_port: Option<OsString>,
}

impl BrokerGoogle {
    /// The first Google name that is set, in the order of [`GOOGLE_NAMES`].
    fn first_set(&self) -> Option<&'static str> {
        GOOGLE_NAMES
            .into_iter()
            .zip([&self.client_file, &self.loopback_port])
            .find_map(|(name, value)| value.as_ref().map(|_| name))
    }
}

/// The two Google names, in the order of [`BrokerGoogle`]'s fields.
const GOOGLE_NAMES: [&str; 2] = [GOOGLE_CLIENT_FILE, GOOGLE_LOOPBACK_PORT];

/// The variable that moves the host's directory, and with it the lock and the store, in a
/// debug build.
pub const DESKTOP_DATA_DIR: &str = "FABRIC_DESKTOP_DATA_DIR";
/// The broker's directory under the host's.
const BROKER_DIRECTORY: &str = "broker";

impl BrokerStore {
    /// From the host's own environment. Release builds: root = `app_data_dir`, Keychain, no synthetic agent, the
    /// installed layout, all six names and the two Google names ignored. Debug builds: root =
    /// `FABRIC_DESKTOP_DATA_DIR` if set, which must not be `app_data_dir` or lie inside it ([`scratch_refusal`]);
    /// with it, no key source or `keychain` sends
    /// `keychain-debug` and `test` sends `test`; without it the key source is `keychain`. `FABRIC_BROKER_KEY_SOURCE=test`
    /// and `FABRIC_BROKER_SYNTHETIC_AGENT=1` are honoured only with `FABRIC_DESKTOP_DATA_DIR` set, and the synthetic
    /// agent only with the test key; `keychain-debug` in the host's own environment is refused; the three prover
    /// paths are passed when all three are set and absolute, with any store, and the installed layout when none is
    /// set; the two Google names are passed on as given, and only with `FABRIC_DESKTOP_DATA_DIR`, so a run with
    /// Google never keeps Google's tokens under the product's Keychain names; with the test key and the three
    /// prover paths a Google name is refused (ED2), after every other refusal; otherwise `Err(detail)`. The
    /// refusals come in this order: those of the store's variables, those of the prover's, then a Google name
    /// without `FABRIC_DESKTOP_DATA_DIR`, then ED2. `resources_dir` is the
    /// application's resources folder, `None` when Tauri could not resolve it. Returns the root (the lock
    /// directory) and the store settings (`data_dir = root/broker`).
    pub fn from_environment(
        app_data_dir: &Path,
        resources_dir: Option<&Path>,
        vars: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> (PathBuf, Result<BrokerStore, String>) {
        let mut desktop = None;
        let mut key = None;
        let mut synthetic = None;
        let mut prover = [None, None, None];
        let mut google = BrokerGoogle::default();
        for (name, value) in vars {
            if is_variable(&name, DESKTOP_DATA_DIR) {
                desktop = Some(value);
            } else if is_variable(&name, KEY_SOURCE) {
                key = Some(value);
            } else if is_variable(&name, SYNTHETIC_AGENT) {
                synthetic = Some(value);
            } else if let Some(index) = PROVER_NAMES.iter().position(|n| is_variable(&name, n)) {
                prover[index] = Some(value);
            } else if is_variable(&name, GOOGLE_CLIENT_FILE) {
                google.client_file = Some(value);
            } else if is_variable(&name, GOOGLE_LOOPBACK_PORT) {
                google.loopback_port = Some(value);
            }
        }
        let release = cfg!(not(debug_assertions));
        let scratch = desktop.is_some();
        let (root, store) = BrokerStore::store_from(app_data_dir, desktop, key, synthetic, release);
        let prover = BrokerProver::prover_from(prover, release, &root, resources_dir);
        let store = store.and_then(|store| {
            BrokerStore {
                prover: prover?,
                ..store
            }
            .with_google(google, scratch, release)
        });
        (root, store)
    }

    /// This store with the Google names `google`, once the store and the prover are known.
    /// `scratch` is true when `FABRIC_DESKTOP_DATA_DIR` was set, and `release` true in a release
    /// build, which ignores the names and passes none (E.1.2's release row, W05 CO10). A debug
    /// build passes both names as given, or refuses: a Google name without a scratch directory,
    /// and then a Google name with the test key and the three prover paths (ED2; the broker
    /// refuses the test key with an installed Isabelle and Google itself, exit 78).
    fn with_google(
        self,
        google: BrokerGoogle,
        scratch: bool,
        release: bool,
    ) -> Result<BrokerStore, String> {
        let Some(name) = google.first_set().filter(|_| !release) else {
            return Ok(self);
        };
        if !scratch {
            return Err(format!(
                "{name} is set without {DESKTOP_DATA_DIR}; a debug build passes a Google name only with a scratch directory, so Google's tokens never go under the product's Keychain names; nothing was started"
            ));
        }
        if self.key_source == BrokerKeySource::Test
            && matches!(self.prover, Some(BrokerProver::Developer { .. }))
        {
            return Err(format!(
                "{name} is set with {KEY_SOURCE}=test and the three rule prover paths: the test key and the rule prover make a practice run, which has no Google provider; nothing was started"
            ));
        }
        Ok(BrokerStore { google, ..self })
    }

    /// The rule of [`BrokerStore::from_environment`] once the variables are found; `release` is
    /// true in a release build, which ignores all three. A release build has no other rule.
    fn store_from(
        app_data_dir: &Path,
        desktop: Option<OsString>,
        key: Option<OsString>,
        synthetic: Option<OsString>,
        release: bool,
    ) -> (PathBuf, Result<BrokerStore, String>) {
        #[cfg(debug_assertions)]
        if !release {
            return BrokerStore::debug_store_from(app_data_dir, desktop, key, synthetic);
        }
        let _ = (desktop, key, synthetic, release);
        (
            app_data_dir.to_path_buf(),
            Ok(BrokerStore::under(
                app_data_dir,
                BrokerKeySource::Keychain,
                false,
            )),
        )
    }

    /// The rule of a debug build.
    #[cfg(debug_assertions)]
    fn debug_store_from(
        app_data_dir: &Path,
        desktop: Option<OsString>,
        key: Option<OsString>,
        synthetic: Option<OsString>,
    ) -> (PathBuf, Result<BrokerStore, String>) {
        let root = match desktop {
            None => None,
            Some(value) => {
                let root = PathBuf::from(value);
                if !root.is_absolute() {
                    return (
                        app_data_dir.to_path_buf(),
                        Err(format!(
                            "{DESKTOP_DATA_DIR} is {:?}, which is not an absolute path; nothing was started",
                            root.display()
                        )),
                    );
                }
                if let Some(detail) = scratch_refusal(app_data_dir, &root) {
                    return (app_data_dir.to_path_buf(), Err(detail));
                }
                // The store's own entry too, so a link there into the application's directory
                // is refused.
                if let Some(detail) = entry_refusal(app_data_dir, &root.join(BROKER_DIRECTORY)) {
                    return (app_data_dir.to_path_buf(), Err(detail));
                }
                Some(root)
            }
        };
        let key_source = match key.as_deref().map(OsStr::to_str) {
            // A scratch directory keeps the Keychain under the debug names, so a scratch run
            // never reads or makes the product's item.
            None | Some(Some("keychain")) if root.is_some() => BrokerKeySource::KeychainDebug,
            None | Some(Some("keychain")) => BrokerKeySource::Keychain,
            Some(Some("test")) => BrokerKeySource::Test,
            Some(Some("keychain-debug")) => {
                return (
                    app_data_dir.to_path_buf(),
                    Err(format!(
                        "{KEY_SOURCE} is keychain-debug, which only the host sends, for a scratch directory; leave it unset or use keychain or test; nothing was started"
                    )),
                );
            }
            Some(_) => {
                return (
                    app_data_dir.to_path_buf(),
                    Err(format!(
                        "{KEY_SOURCE} must be keychain or test; nothing was started"
                    )),
                );
            }
        };
        let synthetic_agent = match synthetic.as_deref().map(OsStr::to_str) {
            None => false,
            Some(Some("1")) => true,
            Some(_) => {
                return (
                    app_data_dir.to_path_buf(),
                    Err(format!(
                        "{SYNTHETIC_AGENT} must be 1 or absent; nothing was started"
                    )),
                );
            }
        };
        let Some(root) = root else {
            if key_source == BrokerKeySource::Test || synthetic_agent {
                return (
                    app_data_dir.to_path_buf(),
                    Err(format!(
                        "the test key and the synthetic agent need {DESKTOP_DATA_DIR}, a scratch directory, so they never touch the real store; nothing was started"
                    )),
                );
            }
            return (
                app_data_dir.to_path_buf(),
                Ok(BrokerStore::under(app_data_dir, key_source, false)),
            );
        };
        if synthetic_agent && key_source != BrokerKeySource::Test {
            return (
                root,
                Err(format!(
                    "the synthetic agent needs {KEY_SOURCE}=test; nothing was started"
                )),
            );
        }
        let store = BrokerStore::under(&root, key_source, synthetic_agent);
        (root, Ok(store))
    }

    fn under(root: &Path, key_source: BrokerKeySource, synthetic_agent: bool) -> BrokerStore {
        BrokerStore {
            data_dir: root.join(BROKER_DIRECTORY),
            key_source,
            synthetic_agent,
            prover: None,
            google: BrokerGoogle::default(),
        }
    }

    /// The broker's variables: data dir, key source, the synthetic pair only when `synthetic_agent` is true, then
    /// the three developer paths or the two folders of the installed layout, as `prover` says, then each Google
    /// name that `google` holds, with its value as given.
    #[must_use]
    pub fn variables(&self) -> Vec<(OsString, OsString)> {
        let mut variables = vec![
            (
                OsString::from(DATA_DIR),
                self.data_dir.clone().into_os_string(),
            ),
            (
                OsString::from(KEY_SOURCE),
                OsString::from(self.key_source.as_str()),
            ),
        ];
        if self.synthetic_agent {
            variables.push((OsString::from(SYNTHETIC_AGENT), OsString::from("1")));
        }
        match &self.prover {
            None => {}
            Some(BrokerProver::Developer {
                isabelle_home,
                isabelle_user_home,
                rules_dir,
            }) => {
                for (name, path) in
                    PROVER_NAMES
                        .into_iter()
                        .zip([isabelle_home, isabelle_user_home, rules_dir])
                {
                    variables.push((OsString::from(name), path.clone().into_os_string()));
                }
            }
            Some(BrokerProver::Installed {
                resources_dir,
                support_dir,
            }) => {
                for (name, path) in [
                    (APP_RESOURCES_DIR, resources_dir),
                    (APP_SUPPORT_DIR, support_dir),
                ] {
                    variables.push((OsString::from(name), path.clone().into_os_string()));
                }
            }
        }
        for (name, value) in GOOGLE_NAMES
            .into_iter()
            .zip([&self.google.client_file, &self.google.loopback_port])
        {
            if let Some(value) = value {
                variables.push((OsString::from(name), value.clone()));
            }
        }
        variables
    }
}

/// The refusal of a debug host's scratch directory `scratch` (absolute) that is the application's
/// data directory or lies inside it, whatever the key source: otherwise the test key or the debug
/// Keychain names could be used on the product's store. A path with a `..` component is refused.
/// Both paths are compared as given and as resolved ([`resolved`]), each against each, component
/// by component on lower-cased text, as the file system of a Mac ignores letter case. A path that
/// cannot be resolved is refused. The scratch directory is also refused when one of its existing
/// ancestors, as given or as resolved, is the same directory as the application's, or as the
/// nearest existing ancestor of it with the remaining components equal
/// ([`lies_within_by_identity`]): this sees a path through a firmlink, which resolving does not
/// translate, a symbolic link to such a path, and two spellings of an existing name that differ
/// only in their Unicode normalization. It is refused too when its path, as given or as
/// resolved, holds an application data directory of Fabric Calendar under any home
/// ([`holds_application_tail`]), as the application's directory follows the home the process was
/// started with. Nothing is created.
#[cfg(debug_assertions)]
fn scratch_refusal(app_data_dir: &Path, scratch: &Path) -> Option<String> {
    path_refusal(
        app_data_dir,
        scratch,
        &format!("{DESKTOP_DATA_DIR} is {:?}", scratch.display()),
    )
}

/// The refusal of the store's entry `entry` under a scratch directory that [`scratch_refusal`]
/// accepted, by the same rule: a symbolic link there into the application's directory is
/// refused. Nothing is created.
#[cfg(debug_assertions)]
fn entry_refusal(app_data_dir: &Path, entry: &Path) -> Option<String> {
    path_refusal(
        app_data_dir,
        entry,
        &format!(
            "the store's entry of {DESKTOP_DATA_DIR} is {:?}",
            entry.display()
        ),
    )
}

/// The rule of [`scratch_refusal`] for `path`; `named` begins each refusal text.
#[cfg(debug_assertions)]
fn path_refusal(app_data_dir: &Path, path: &Path, named: &str) -> Option<String> {
    use std::path::Component;
    if path.components().any(|c| c == Component::ParentDir) {
        return Some(format!(
            "{named}, which has a \"..\" component; a scratch directory is named without one; nothing was started"
        ));
    }
    let unresolved = |cause: &Path, error: std::io::Error| {
        format!(
            "{named}, and {:?} could not be resolved ({error}), so the host cannot tell whether it lies inside the application's data directory; nothing was started",
            cause.display()
        )
    };
    let path_resolved = match resolved(path) {
        Ok(resolved) => resolved,
        Err(error) => return Some(unresolved(path, error)),
    };
    let app_resolved = match resolved(app_data_dir) {
        Ok(resolved) => resolved,
        Err(error) => return Some(unresolved(app_data_dir, error)),
    };
    let inside_by_text = [path, path_resolved.as_path()].iter().any(|inner| {
        [app_data_dir, app_resolved.as_path()]
            .iter()
            .any(|outer| lies_within(inner, outer))
    });
    let mut inside = inside_by_text;
    for given in [path, path_resolved.as_path()] {
        if inside {
            break;
        }
        inside = match lies_within_by_identity(given, app_data_dir) {
            Ok(inside) => inside,
            Err((cause, error)) => return Some(unresolved(&cause, error)),
        };
    }
    if inside {
        return Some(format!(
            "{named}, which is the application's data directory {:?} or lies inside it; a scratch directory must lie elsewhere; nothing was started",
            app_data_dir.display()
        ));
    }
    let identifier = app_data_dir.file_name()?;
    [path, path_resolved.as_path()]
        .iter()
        .any(|given| holds_application_tail(given, identifier))
        .then(|| {
            format!(
                "{named}, which is an application data directory of Fabric Calendar (Library/Application Support/{}) or lies inside it; a scratch directory must lie elsewhere; nothing was started",
                identifier.to_string_lossy()
            )
        })
}

/// True when `path` holds, next to each other and in this order, the components `Library`,
/// `Application Support` and `identifier`, on lower-cased text: an application data directory
/// of the application under any home, or a path inside one. The identifier is the last component
/// of the application's data directory, where Tauri puts the application's identifier.
#[cfg(debug_assertions)]
fn holds_application_tail(path: &Path, identifier: &OsStr) -> bool {
    let tail = [
        "library".to_owned(),
        "application support".to_owned(),
        identifier.to_string_lossy().to_lowercase(),
    ];
    let components: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    components.windows(tail.len()).any(|window| window == tail)
}

/// True when an existing ancestor of `scratch` (itself included) is the same directory as the
/// nearest existing ancestor of `app_data_dir`, by device and inode, and the components of
/// `scratch` below that ancestor begin with those of `app_data_dir` below its own, on lower-cased
/// text. This sees a directory named through another path that [`resolved`] does not translate,
/// such as the Data volume's firmlinks under `/System/Volumes/Data`. Only metadata is read;
/// nothing is created. A path whose metadata cannot be read is `Err((path, error))`.
#[cfg(debug_assertions)]
fn lies_within_by_identity(
    scratch: &Path,
    app_data_dir: &Path,
) -> Result<bool, (PathBuf, std::io::Error)> {
    use std::os::unix::fs::MetadataExt as _;
    let identity = |path: &Path| {
        std::fs::metadata(path)
            .map(|metadata| (metadata.dev(), metadata.ino()))
            .map_err(|error| (path.to_path_buf(), error))
    };
    let lower = |path: &Path| -> Vec<String> {
        path.components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let (app_anchor, app_rest) = nearest_existing(app_data_dir)?;
    let app_identity = identity(&app_anchor)?;
    let app_rest = lower(&app_rest);
    let (scratch_anchor, _) = nearest_existing(scratch)?;
    for ancestor in scratch_anchor.ancestors() {
        if identity(ancestor)? == app_identity {
            let rest = scratch.strip_prefix(ancestor).unwrap_or(Path::new(""));
            let rest = lower(rest);
            if rest.len() >= app_rest.len() && rest[..app_rest.len()] == app_rest[..] {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The nearest ancestor of `path` (itself included) that exists, without following a link at
/// that ancestor, and the components of `path` below it.
#[cfg(debug_assertions)]
fn nearest_existing(path: &Path) -> Result<(PathBuf, PathBuf), (PathBuf, std::io::Error)> {
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let rest = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
                return Ok((ancestor.to_path_buf(), rest.to_path_buf()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err((ancestor.to_path_buf(), error)),
        }
    }
    Err((
        path.to_path_buf(),
        std::io::Error::new(std::io::ErrorKind::NotFound, "no part of the path exists"),
    ))
}

/// `path` with every symbolic link resolved: its nearest existing ancestor resolved, then the
/// components below it as given. Nothing is created. An ancestor that exists but cannot be
/// resolved (a link to nothing, or no permission to look) is an error.
#[cfg(debug_assertions)]
fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    let (ancestor, rest) = nearest_existing(path).map_err(|(_, error)| error)?;
    let base = std::fs::canonicalize(ancestor)?;
    Ok(if rest.as_os_str().is_empty() {
        base
    } else {
        base.join(rest)
    })
}

/// True when `inner` is `outer` or lies inside it, comparing components on lower-cased text.
#[cfg(debug_assertions)]
fn lies_within(inner: &Path, outer: &Path) -> bool {
    let lower = |path: &Path| -> Vec<String> {
        path.components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let inner = lower(inner);
    let outer = lower(outer);
    inner.len() >= outer.len() && inner[..outer.len()] == outer[..]
}

/// The configuration error of a host that cannot resolve its resources folder: without it the
/// broker would not find the rule theory, so nothing is started.
const NO_RESOURCES: &str = "the application's resources folder, which holds the rule theory, could not be found; nothing was started";

/// The developer's three prover variables, in the order of [`BrokerProver::Developer`]'s fields.
const PROVER_NAMES: [&str; 3] = [ISABELLE_HOME, ISABELLE_USER_HOME, RULES_DIR];

impl BrokerProver {
    /// The rule for the three prover variables once they are found, in the order of
    /// [`PROVER_NAMES`]. A release build ignores them and passes the installed layout. A debug
    /// build passes the developer's paths when all three are set and absolute, and the installed
    /// layout when none is set; one or two set, or a path that is not absolute, is `Err(detail)`.
    /// The installed layout is `resources_dir` and `root`, the host's own folder; it is
    /// `Err(detail)` when `resources_dir` is `None` or not absolute. Whether the paths hold
    /// Isabelle and the rule theory is the broker's check, not the host's.
    fn prover_from(
        values: [Option<OsString>; 3],
        release: bool,
        root: &Path,
        resources_dir: Option<&Path>,
    ) -> Result<Option<BrokerProver>, String> {
        if release || values.iter().all(Option::is_none) {
            return match resources_dir {
                Some(resources_dir) if resources_dir.is_absolute() => {
                    Ok(Some(BrokerProver::Installed {
                        resources_dir: resources_dir.to_path_buf(),
                        support_dir: root.to_path_buf(),
                    }))
                }
                _ => Err(NO_RESOURCES.to_owned()),
            };
        }
        let [Some(home), Some(user_home), Some(rules)] = values else {
            return Err(format!(
                "the rule prover needs {ISABELLE_HOME}, {ISABELLE_USER_HOME} and {RULES_DIR} together, or none; nothing was started"
            ));
        };
        let absolute = |name: &str, value: OsString| {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                Ok(path)
            } else {
                Err(format!(
                    "{name} is {:?}, which is not an absolute path; nothing was started",
                    path.display()
                ))
            }
        };
        Ok(Some(BrokerProver::Developer {
            isabelle_home: absolute(ISABELLE_HOME, home)?,
            isabelle_user_home: absolute(ISABELLE_USER_HOME, user_home)?,
            rules_dir: absolute(RULES_DIR, rules)?,
        }))
    }
}

/// The host's environment without any `FABRIC_BROKER_*` name, then the store's variables.
fn broker_environment(store: &BrokerStore) -> Vec<(OsString, OsString)> {
    environment_from(std::env::vars_os(), store)
}

/// [`broker_environment`] for the given inherited variables.
fn environment_from(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    store: &BrokerStore,
) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = inherited
        .into_iter()
        .filter(|(name, _)| !is_broker_variable(name))
        .collect();
    environment.extend(store.variables());
    environment
}

struct Inner {
    /// Counts broker starts: 0 before any, 1 for the first.
    run: u64,
    state: HostState,
    session: Option<Arc<Session>>,
    sink: Option<Sink>,
    /// Held for the life of the process once acquired.
    lock: Option<InstanceLock>,
    broker: PathBuf,
    /// The store settings, kept for `restart`.
    store: Option<BrokerStore>,
}

impl Inner {
    /// Records the state and tells the webview, in that order, under the host's lock, so the
    /// webview sees states and frames in the order they happened.
    fn set_state(&mut self, state: HostState, trace: Trace, extra: &str) {
        trace.line(|| format!("state run={} {}{extra}", self.run, describe_state(&state)));
        self.state = state;
        self.tell(HostMessage::State {
            run: self.run,
            state: self.state.clone(),
        });
    }

    fn tell(&self, message: HostMessage) {
        if let Some(sink) = &self.sink {
            sink(message);
        }
    }
}

/// The host. It is shared between the Tauri commands and the relay's reader thread.
#[derive(Clone)]
pub struct Host {
    inner: Arc<Mutex<Inner>>,
    trace: Trace,
}

impl Host {
    #[must_use]
    pub fn new(trace: Trace) -> Host {
        Host {
            inner: Arc::new(Mutex::new(Inner {
                run: 0,
                state: HostState::ConfigurationError {
                    detail: "the application has not started the broker yet".to_owned(),
                },
                session: None,
                sink: None,
                lock: None,
                broker: PathBuf::new(),
                store: None,
            })),
            trace,
        }
    }

    /// Takes the single-instance lock in `lock_directory` and, if this is the only instance,
    /// starts the broker at `broker` with the store settings. A second instance ends in the
    /// `conflict` state and starts nothing. Refused store settings (`Err(detail)`) end in the
    /// `configuration_error` state: nothing is locked or started.
    pub fn start(&self, lock_directory: &Path, broker: &Path, store: Result<BrokerStore, String>) {
        let mut inner = self.lock();
        inner.broker = broker.to_path_buf();
        match store {
            Ok(store) => inner.store = Some(store),
            Err(detail) => {
                inner.set_state(HostState::ConfigurationError { detail }, self.trace, "");
                return;
            }
        }
        match InstanceLock::acquire(lock_directory) {
            Ok(lock) => inner.lock = Some(lock),
            Err(InstanceError::Held) => {
                let detail =
                    "Fabric Calendar is already running. This window started no broker.".to_owned();
                inner.set_state(HostState::Conflict { detail }, self.trace, "");
                return;
            }
            Err(error) => {
                // Without the lock the host cannot know it is the only instance, so it does
                // not start a broker.
                let detail = format!("the single-instance lock could not be taken: {error}");
                inner.set_state(HostState::ConfigurationError { detail }, self.trace, "");
                return;
            }
        }
        self.start_broker(&mut inner);
    }

    /// Checks the configuration and then starts one broker child. The check comes first and
    /// starts nothing (lesson DEF-2 of the demo). The broker's environment is the host's
    /// without any inherited `FABRIC_BROKER_*` name, then the store's variables, filtered by
    /// the allowlist.
    fn start_broker(&self, inner: &mut Inner) {
        let Some(store) = inner.store.clone() else {
            let detail = "the broker's store settings are missing".to_owned();
            inner.set_state(HostState::ConfigurationError { detail }, self.trace, "");
            return;
        };
        let environment = broker_environment(&store);
        let config = match BrokerConfig::check(&inner.broker, ENVIRONMENT_ALLOWLIST, environment) {
            Ok(config) => config,
            Err(error) => {
                let detail = error.to_string();
                inner.set_state(HostState::ConfigurationError { detail }, self.trace, "");
                return;
            }
        };
        inner.run += 1;
        let run = inner.run;
        let host = self.clone();
        match Session::start(&config, move |event| host.relay(run, event)) {
            Ok(session) => {
                let extra = format!(
                    " pid={} broker={:?} key={}{}{}",
                    session.pid(),
                    config.program().display().to_string(),
                    store.key_source.as_str(),
                    if store.synthetic_agent {
                        " synthetic"
                    } else {
                        ""
                    },
                    match store.prover {
                        Some(BrokerProver::Developer { .. }) => " prover",
                        Some(BrokerProver::Installed { .. }) => " installed",
                        None => "",
                    }
                );
                inner.session = Some(Arc::new(session));
                inner.set_state(HostState::Connected, self.trace, &extra);
            }
            Err(error) => {
                let state = HostState::Disconnected {
                    reason: DisconnectReason::StartFailed,
                    detail: format!("the broker could not be started: {error}"),
                };
                inner.set_state(state, self.trace, "");
            }
        }
    }

    /// Called on the relay's reader thread for every event of the session of `run`.
    fn relay(&self, run: u64, event: Event) {
        let mut inner = self.lock();
        if inner.run != run {
            return;
        }
        match event {
            Event::Frame(frame) => {
                self.trace.line(|| describe_frame(&frame));
                inner.tell(HostMessage::Frame {
                    run,
                    frame: frame.to_value(),
                });
            }
            Event::Ended(ending) => {
                inner.session = None;
                inner.set_state(HostState::ended(&ending), self.trace, "");
            }
        }
    }

    /// `owner_attach`: the webview gives its channel and gets the current state at once.
    pub fn attach(&self, sink: Sink) {
        let mut inner = self.lock();
        self.trace.line(|| "attached".to_owned());
        inner.sink = Some(sink);
        inner.tell(HostMessage::State {
            run: inner.run,
            state: inner.state.clone(),
        });
    }

    /// `owner_send`: validates one owner request frame and writes it to the broker.
    pub fn send(&self, frame: &[u8]) -> Result<(), SendRefusal> {
        // The write happens outside the host's lock: a broker that is slow to read must not
        // keep the reader thread from delivering what the broker already wrote.
        let session = self.lock().session.clone();
        let Some(session) = session else {
            self.trace.line(|| "refused not_connected".to_owned());
            return Err(SendRefusal::NotConnected);
        };
        match session.send(frame) {
            Ok(()) => {
                self.trace.line(|| describe_request(frame));
                Ok(())
            }
            Err(error) => {
                let refusal = SendRefusal::from(error);
                self.trace.line(|| match &refusal {
                    SendRefusal::Refused { layer, code, .. } => {
                        format!("refused layer={layer} code={code}")
                    }
                    SendRefusal::NotConnected => "refused not_connected".to_owned(),
                    SendRefusal::Io { detail } => format!("refused io detail={detail:?}"),
                });
                Err(refusal)
            }
        }
    }

    /// `broker_restart`: the owner starts the broker again. Allowed only while disconnected.
    pub fn restart(&self) -> Result<(), String> {
        let mut inner = self.lock();
        if !matches!(inner.state, HostState::Disconnected { .. }) {
            return Err("The broker can be restarted only while it is disconnected.".to_owned());
        }
        self.start_broker(&mut inner);
        Ok(())
    }

    /// Quit: closes the broker's input, waits up to `QUIT_DRAIN` for it to end and kills it if
    /// it has not.
    pub fn quit(&self) {
        let session = self.lock().session.clone();
        if let Some(session) = session {
            self.trace.line(|| "quit: stopping the broker".to_owned());
            session.stop(QUIT_DRAIN);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn describe_state(state: &HostState) -> String {
    match state {
        HostState::Connected => "connected".to_owned(),
        HostState::Disconnected { reason, detail } => {
            format!("disconnected reason={} detail={detail:?}", reason.as_str())
        }
        HostState::Conflict { detail } => format!("conflict detail={detail:?}"),
        HostState::ConfigurationError { detail } => {
            format!("configuration_error detail={detail:?}")
        }
    }
}

/// The trace line of a request the host wrote to the broker. The frame decoded a moment ago
/// in `Session::send`, so it decodes here.
fn describe_request(bytes: &[u8]) -> String {
    match decode(Entry::OwnerRequest, bytes) {
        Ok(Frame::OwnerRequest(request)) => format!(
            "-> {} id={} bytes={}",
            request.call.method().as_str(),
            request.id.as_str(),
            bytes.len()
        ),
        _ => format!("-> ? bytes={}", bytes.len()),
    }
}

fn describe_frame(frame: &Frame) -> String {
    let bytes = frame.to_line().len() - 1;
    match frame {
        Frame::OwnerResponse(OwnerResponse::Result { id, result }) => format!(
            "<- response {} id={} result bytes={bytes}",
            result.method().as_str(),
            id.as_str()
        ),
        Frame::OwnerResponse(OwnerResponse::Error { id, method, error }) => format!(
            "<- response {} id={} error={} bytes={bytes}",
            method.as_ref().map_or("-", |m| m.as_str()),
            id.as_ref().map_or("-", |i| i.as_str()),
            error.code().as_str()
        ),
        Frame::OwnerNotice(notice) => format!(
            "<- notice sequence={} change={} bytes={bytes}",
            notice.sequence.get(),
            notice.change.kind()
        ),
        // The relay hands over owner responses and owner notices only.
        _ => format!("<- ? bytes={bytes}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    /// The broker that `scripts/verify-desktop.sh` and `scripts/build-desktop.sh` stage for the
    /// bundle. The tests that need a real broker use it.
    const STAGED_BROKER: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/binaries/fabric-broker-aarch64-apple-darwin"
    );

    const HELLO: &[u8] = br#"{"protocol":"fabric-desktop/1","id":"hello-1","method":"hello","params":{"client":{"name":"host test","build":"0"},"schema_version":3}}"#;
    const SNAPSHOT: &[u8] =
        br#"{"protocol":"fabric-desktop/1","id":"snap-1","method":"get_snapshot","params":{}}"#;

    fn directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "fabric-desktop-host-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        directory
    }

    /// The store of a test: `broker` under the test's directory, with the public test key.
    /// No host test gives the broker the Keychain.
    fn test_store(directory: &Path) -> Result<BrokerStore, String> {
        Ok(BrokerStore {
            data_dir: directory.join("broker"),
            key_source: BrokerKeySource::Test,
            synthetic_agent: false,
            prover: None,
            google: BrokerGoogle::default(),
        })
    }

    /// The resources folder the tests hand the host, as Tauri's `resource_dir()` would. Nothing
    /// is created: the host does not look at it.
    const RESOURCES: &str = "/Applications/Fabric Calendar.app/Contents/Resources";

    /// The installed layout of a host whose own folder is `support`.
    fn installed(support: &Path) -> Option<BrokerProver> {
        Some(BrokerProver::Installed {
            resources_dir: PathBuf::from(RESOURCES),
            support_dir: support.to_path_buf(),
        })
    }

    fn vars(list: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        list.iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    fn attached(host: &Host) -> Receiver<HostMessage> {
        let (sender, receiver) = channel();
        let sender = Mutex::new(sender);
        host.attach(Box::new(move |message| {
            let _ = sender
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .send(message);
        }));
        receiver
    }

    fn next(receiver: &Receiver<HostMessage>) -> HostMessage {
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the host sent a message in time")
    }

    fn state_of(message: HostMessage) -> (u64, HostState) {
        match message {
            HostMessage::State { run, state } => (run, state),
            other => panic!("expected a state, got {other:?}"),
        }
    }

    #[test]
    fn a_missing_broker_is_a_configuration_error_and_nothing_starts() {
        let host = Host::new(Trace::new(false));
        let lock_directory = directory("missing");
        host.start(
            &lock_directory,
            Path::new("/nonexistent/fabric-broker"),
            test_store(&lock_directory),
        );
        let receiver = attached(&host);
        let (run, state) = state_of(next(&receiver));
        assert_eq!(run, 0, "no broker start was counted");
        assert!(matches!(state, HostState::ConfigurationError { .. }));
        assert_eq!(host.send(HELLO), Err(SendRefusal::NotConnected));
        assert!(
            host.restart().is_err(),
            "a configuration error has no restart"
        );
    }

    #[test]
    fn a_second_instance_is_a_conflict_and_starts_no_broker() {
        let lock_directory = directory("conflict");
        let first = InstanceLock::acquire(&lock_directory).expect("the first lock");
        let host = Host::new(Trace::new(false));
        host.start(
            &lock_directory,
            Path::new(STAGED_BROKER),
            test_store(&lock_directory),
        );
        let receiver = attached(&host);
        let (run, state) = state_of(next(&receiver));
        assert_eq!(run, 0);
        assert!(matches!(state, HostState::Conflict { .. }));
        assert_eq!(host.send(HELLO), Err(SendRefusal::NotConnected));
        assert!(host.restart().is_err(), "a conflict has no restart");
        drop(first);
    }

    #[test]
    fn a_relative_broker_path_is_refused_before_anything_starts() {
        let host = Host::new(Trace::new(false));
        let lock_directory = directory("relative");
        host.start(
            &lock_directory,
            Path::new("fabric-broker"),
            test_store(&lock_directory),
        );
        let (run, state) = state_of(next(&attached(&host)));
        assert_eq!(run, 0);
        assert!(matches!(state, HostState::ConfigurationError { .. }));
    }

    #[test]
    fn round_trip_death_and_restart_with_the_real_broker() {
        if !Path::new(STAGED_BROKER).is_file() {
            panic!(
                "the staged broker is missing at {STAGED_BROKER}; run sh scripts/verify-desktop.sh, which stages it"
            );
        }
        let host = Host::new(Trace::new(false));
        let lock_directory = directory("round-trip");
        let store = test_store(&lock_directory);
        let data_dir = store.clone().unwrap().data_dir;
        host.start(&lock_directory, Path::new(STAGED_BROKER), store);
        let receiver = attached(&host);
        assert_eq!(state_of(next(&receiver)), (1, HostState::Connected));

        // A frame the contract refuses is not written, and the host says why.
        assert!(matches!(
            host.send(b"{}"),
            Err(SendRefusal::Refused {
                layer: "protocol",
                ..
            })
        ));
        assert!(host.restart().is_err(), "a running broker is not restarted");

        // Echo: the broker's answer comes back as a frame of run 1.
        host.send(HELLO).expect("hello is a valid frame");
        match next(&receiver) {
            HostMessage::Frame { run, frame } => {
                assert_eq!(run, 1);
                assert_eq!(frame["id"], "hello-1");
                assert_eq!(frame["method"], "hello");
                assert_eq!(frame["result"]["schema_version"], 3);
            }
            other => panic!("expected the hello answer, got {other:?}"),
        }
        // The broker opened its store in the test's directory, not anywhere else.
        host.send(SNAPSHOT).expect("get_snapshot is a valid frame");
        match next(&receiver) {
            HostMessage::Frame { run, frame } => {
                assert_eq!(run, 1);
                assert_eq!(frame["result"]["health"]["store"], "ready");
            }
            other => panic!("expected the snapshot, got {other:?}"),
        }
        assert!(data_dir.join("broker.db").is_file());

        // The broker dies: the host says so and starts nothing by itself.
        let pid = host.lock().session.as_ref().expect("a session").pid();
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .expect("kill ran");
        assert!(killed.success());
        let (run, state) = state_of(next(&receiver));
        assert_eq!(run, 1);
        assert!(
            matches!(
                state,
                HostState::Disconnected {
                    reason: DisconnectReason::Exited,
                    ..
                }
            ),
            "{state:?}"
        );
        assert_eq!(host.send(HELLO), Err(SendRefusal::NotConnected));
        assert!(
            receiver.recv_timeout(Duration::from_millis(500)).is_err(),
            "nothing restarts without the owner"
        );

        // The owner restarts: a new run on the same store, and the round trip works again.
        host.restart()
            .expect("a disconnected broker can be restarted");
        assert_eq!(state_of(next(&receiver)), (2, HostState::Connected));
        host.send(HELLO).expect("hello is a valid frame");
        assert!(matches!(next(&receiver), HostMessage::Frame { run: 2, .. }));
        host.send(SNAPSHOT).expect("get_snapshot is a valid frame");
        match next(&receiver) {
            HostMessage::Frame { run, frame } => {
                assert_eq!(run, 2);
                assert_eq!(frame["result"]["health"]["store"], "ready");
            }
            other => panic!("expected the snapshot, got {other:?}"),
        }

        // Quit: the broker stops when its input closes.
        host.quit();
        let (run, state) = state_of(next(&receiver));
        assert_eq!(run, 2);
        assert_eq!(
            state,
            HostState::Disconnected {
                reason: DisconnectReason::Stopped,
                detail: "the broker stopped when asked".to_owned()
            }
        );
    }

    #[test]
    fn a_refused_store_setting_is_a_configuration_error_and_nothing_starts() {
        let host = Host::new(Trace::new(false));
        let lock_directory = directory("refused-store");
        host.start(
            &lock_directory,
            Path::new(STAGED_BROKER),
            Err("the test key needs a scratch directory".to_owned()),
        );
        let receiver = attached(&host);
        let (run, state) = state_of(next(&receiver));
        assert_eq!(run, 0, "no broker start was counted");
        assert_eq!(
            state,
            HostState::ConfigurationError {
                detail: "the test key needs a scratch directory".to_owned()
            }
        );
        assert!(!lock_directory.exists(), "nothing was locked");
        assert_eq!(host.send(HELLO), Err(SendRefusal::NotConnected));
        assert!(host.restart().is_err());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_takes_the_test_key_only_with_a_scratch_directory() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let scratch = std::env::temp_dir().join("fabric-scratch");
        let scratch_text = scratch.to_string_lossy().into_owned();

        let resources = Some(Path::new(RESOURCES));

        // Nothing set: the product's store under the application's directory, the Keychain, and
        // the installed layout in the application's directory.
        let (root, store) = BrokerStore::from_environment(app, resources, vars(&[("HOME", "/h")]));
        assert_eq!(root, app);
        assert_eq!(
            store,
            Ok(BrokerStore {
                data_dir: app.join("broker"),
                key_source: BrokerKeySource::Keychain,
                synthetic_agent: false,
                prover: installed(app),
                google: BrokerGoogle::default(),
            })
        );

        // The synthetic run of the README: the scratch directory is also where the broker
        // looks for Isabelle, so no test touches the real folder.
        let (root, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[
                (DESKTOP_DATA_DIR, &scratch_text),
                (KEY_SOURCE, "test"),
                (SYNTHETIC_AGENT, "1"),
            ]),
        );
        assert_eq!(root, scratch);
        let store = store.unwrap();
        assert_eq!(store.data_dir, scratch.join("broker"));
        assert_eq!(store.key_source, BrokerKeySource::Test);
        assert!(store.synthetic_agent);
        assert_eq!(store.prover, installed(&scratch));
        assert_eq!(
            store.variables(),
            vec![
                (
                    OsString::from(DATA_DIR),
                    scratch.join("broker").into_os_string()
                ),
                (OsString::from(KEY_SOURCE), OsString::from("test")),
                (OsString::from(SYNTHETIC_AGENT), OsString::from("1")),
                (OsString::from(APP_RESOURCES_DIR), OsString::from(RESOURCES)),
                (
                    OsString::from(APP_SUPPORT_DIR),
                    scratch.clone().into_os_string()
                ),
            ]
        );

        // The two folders in the host's own environment are not read: the host computes them.
        let (_, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[
                (DESKTOP_DATA_DIR, &scratch_text),
                (APP_RESOURCES_DIR, "/inherited/resources"),
                (APP_SUPPORT_DIR, "/inherited/support"),
            ]),
        );
        assert_eq!(store.unwrap().prover, installed(&scratch));

        // Refused: the test key or the synthetic agent on the real store, the synthetic agent
        // with the Keychain, unknown values, a relative scratch directory.
        for refused in [
            vars(&[(KEY_SOURCE, "test")]),
            vars(&[(SYNTHETIC_AGENT, "1")]),
            vars(&[(KEY_SOURCE, "test"), (SYNTHETIC_AGENT, "1")]),
            vars(&[(DESKTOP_DATA_DIR, &scratch_text), (SYNTHETIC_AGENT, "1")]),
            vars(&[(DESKTOP_DATA_DIR, &scratch_text), (KEY_SOURCE, "file")]),
            vars(&[(DESKTOP_DATA_DIR, &scratch_text), (SYNTHETIC_AGENT, "yes")]),
            vars(&[(DESKTOP_DATA_DIR, "relative"), (KEY_SOURCE, "test")]),
        ] {
            let (_, store) = BrokerStore::from_environment(app, resources, refused.clone());
            assert!(store.is_err(), "{refused:?} was accepted: {store:?}");
        }

        // A scratch directory alone moves the store and keeps the Keychain under the debug
        // names (e21).
        let (root, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[(DESKTOP_DATA_DIR, &scratch_text)]),
        );
        assert_eq!(root, scratch);
        assert_eq!(store.unwrap().key_source, BrokerKeySource::KeychainDebug);
    }

    /// e21: the key source a debug host sends, and its refusal of `keychain-debug` in its own
    /// environment. Only values are computed; nothing is created or started.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_sends_keychain_debug_for_a_scratch_directory() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let scratch = std::env::temp_dir().join("fabric-scratch");
        let scratch_text = scratch.to_string_lossy().into_owned();
        let resources = Some(Path::new(RESOURCES));
        let key_of = |list: &[(&str, &str)]| {
            let (_, store) = BrokerStore::from_environment(app, resources, vars(list));
            store.map(|store| store.key_source)
        };
        let sent = |list: &[(&str, &str)]| {
            let (_, store) = BrokerStore::from_environment(app, resources, vars(list));
            store
                .unwrap()
                .variables()
                .into_iter()
                .find(|(name, _)| name.as_os_str() == KEY_SOURCE)
                .map(|(_, value)| value)
        };
        for list in [
            vec![(DESKTOP_DATA_DIR, scratch_text.as_str())],
            vec![
                (DESKTOP_DATA_DIR, scratch_text.as_str()),
                (KEY_SOURCE, "keychain"),
            ],
        ] {
            assert_eq!(
                key_of(&list),
                Ok(BrokerKeySource::KeychainDebug),
                "{list:?}"
            );
            assert_eq!(
                sent(&list),
                Some(OsString::from("keychain-debug")),
                "{list:?}"
            );
        }
        let test = [
            (DESKTOP_DATA_DIR, scratch_text.as_str()),
            (KEY_SOURCE, "test"),
        ];
        assert_eq!(key_of(&test), Ok(BrokerKeySource::Test));
        assert_eq!(sent(&test), Some(OsString::from("test")));
        for list in [vec![], vec![(KEY_SOURCE, "keychain")]] {
            assert_eq!(key_of(&list), Ok(BrokerKeySource::Keychain), "{list:?}");
            assert_eq!(sent(&list), Some(OsString::from("keychain")), "{list:?}");
        }
        let refusal = "FABRIC_BROKER_KEY_SOURCE is keychain-debug, which only the host sends, for a scratch directory; leave it unset or use keychain or test; nothing was started";
        for list in [
            vec![(KEY_SOURCE, "keychain-debug")],
            vec![
                (DESKTOP_DATA_DIR, scratch_text.as_str()),
                (KEY_SOURCE, "keychain-debug"),
            ],
        ] {
            let (root, store) = BrokerStore::from_environment(app, resources, vars(&list));
            assert_eq!(root, app, "{list:?}");
            assert_eq!(store, Err(refusal.to_owned()), "{list:?}");
        }
    }

    /// A fresh directory under the system's temporary directory, removed on drop, for the tests
    /// of the scratch refusal. Its path is as `temp_dir` gives it, which on macOS lies under a
    /// link (`/var` is `/private/var`).
    #[cfg(debug_assertions)]
    struct Scratch(PathBuf);

    #[cfg(debug_assertions)]
    impl Scratch {
        fn new(label: &str) -> Scratch {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "fabric-desktop-scratch-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Scratch(path)
        }
    }

    #[cfg(debug_assertions)]
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The store a debug host computes for a scratch directory `scratch` (and no key source),
    /// with `app` as the application's data directory.
    #[cfg(debug_assertions)]
    fn debug_store(app: &Path, scratch: &Path) -> (PathBuf, Result<BrokerStore, String>) {
        BrokerStore::from_environment(
            app,
            Some(Path::new(RESOURCES)),
            vec![(
                OsString::from(DESKTOP_DATA_DIR),
                scratch.as_os_str().to_owned(),
            )],
        )
    }

    /// e21 (LK10): a scratch directory that is the application's data directory or lies inside
    /// it is refused with any key source, and nothing is created. A temporary directory stands
    /// for the application's.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_refuses_the_application_directory_as_a_scratch_directory() {
        let base = Scratch::new("refusal");
        let app = base.0.join("Application Support").join("app");
        std::fs::create_dir_all(&app).unwrap();
        let inside = |detail: &str| {
            detail.contains("is the application's data directory")
                && detail.contains("nothing was started")
        };

        // Equal, inside, inside and not made, another letter case.
        let upper = PathBuf::from(app.to_string_lossy().to_uppercase());
        for scratch in [
            app.clone(),
            app.join("scratch"),
            app.join("not").join("made"),
            upper.clone(),
            upper.join("Scratch"),
        ] {
            let (root, store) = debug_store(&app, &scratch);
            assert_eq!(root, app, "{scratch:?}");
            let detail = store.unwrap_err();
            assert!(inside(&detail), "{scratch:?}: {detail}");
        }
        assert!(!app.join("not").exists(), "nothing was created");

        // With every key source, each with and without the synthetic agent. The refusal comes
        // before the refusal of keychain-debug in the host's own environment.
        let inner = app.join("s").to_string_lossy().into_owned();
        for key in [None, Some("keychain"), Some("keychain-debug"), Some("test")] {
            for synthetic in [false, true] {
                let mut list = vec![(DESKTOP_DATA_DIR, inner.as_str())];
                if let Some(key) = key {
                    list.push((KEY_SOURCE, key));
                }
                if synthetic {
                    list.push((SYNTHETIC_AGENT, "1"));
                }
                let (_, store) =
                    BrokerStore::from_environment(&app, Some(Path::new(RESOURCES)), vars(&list));
                assert!(inside(&store.unwrap_err()), "{list:?}");
            }
        }

        // Through a symbolic link to the application's directory, and to a directory inside it.
        let link = base.0.join("link");
        std::os::unix::fs::symlink(&app, &link).unwrap();
        for scratch in [link.clone(), link.join("scratch")] {
            let detail = debug_store(&app, &scratch).1.unwrap_err();
            assert!(inside(&detail), "{scratch:?}: {detail}");
        }

        // The application's directory given through a link, the scratch directory by its
        // resolved path.
        let resolved_app = std::fs::canonicalize(&app).unwrap();
        let detail = debug_store(&link, &resolved_app.join("scratch"))
            .1
            .unwrap_err();
        assert!(inside(&detail), "{detail}");

        // The application's directory named through the Data volume's firmlink, which resolving
        // does not translate: the temporary directory resolves to /private/var/..., and the same
        // directory is /System/Volumes/Data/private/var/....
        let data_volume = Path::new("/System/Volumes/Data");
        let through_firmlink = |path: &Path| data_volume.join(path.strip_prefix("/").unwrap());
        assert!(
            through_firmlink(&resolved_app).exists(),
            "the Data volume's path exists"
        );
        for scratch in [
            through_firmlink(&resolved_app),
            through_firmlink(&resolved_app).join("scratch"),
            through_firmlink(&resolved_app).join("not").join("made"),
        ] {
            let detail = debug_store(&app, &scratch).1.unwrap_err();
            assert!(inside(&detail), "{scratch:?}: {detail}");
        }
        // The application's directory not made, and the scratch directory inside it by the
        // firmlink path of its existing parent.
        let unmade = resolved_app.join("unmade-app");
        let detail = debug_store(&unmade, &through_firmlink(&unmade).join("scratch"))
            .1
            .unwrap_err();
        assert!(inside(&detail), "{detail}");
        assert!(!unmade.exists(), "nothing was created");
        // A symbolic link elsewhere to the firmlink path of a directory inside the application's:
        // the link resolves to the firmlink path, which the text comparison does not match.
        let sub = app.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let elsewhere = base.0.join("elsewhere-link");
        std::fs::create_dir(&elsewhere).unwrap();
        let firmlink_link = elsewhere.join("link");
        std::os::unix::fs::symlink(through_firmlink(&resolved_app).join("sub"), &firmlink_link)
            .unwrap();
        for scratch in [firmlink_link.clone(), firmlink_link.join("new")] {
            let detail = debug_store(&app, &scratch).1.unwrap_err();
            assert!(inside(&detail), "{scratch:?}: {detail}");
        }
        assert!(!sub.join("new").exists(), "nothing was created");

        // A ".." component, wherever it leads.
        for scratch in [
            app.join("..").join("app"),
            base.0.join("elsewhere").join("..").join("other"),
        ] {
            let detail = debug_store(&app, &scratch).1.unwrap_err();
            assert!(detail.contains("\"..\" component"), "{scratch:?}: {detail}");
        }

        // A path that cannot be resolved: a link to nothing, and a directory the host may not
        // look into.
        let dangling = base.0.join("dangling");
        std::os::unix::fs::symlink(base.0.join("no-such-target"), &dangling).unwrap();
        let detail = debug_store(&app, &dangling.join("scratch")).1.unwrap_err();
        assert!(detail.contains("could not be resolved"), "{detail}");
        let closed = base.0.join("closed");
        std::fs::create_dir(&closed).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
            let result = debug_store(&app, &closed.join("inner").join("scratch")).1;
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
            let detail = result.unwrap_err();
            assert!(detail.contains("could not be resolved"), "{detail}");
        }

        // Two spellings of an existing name that differ only in Unicode normalization, in both
        // directions. The refusal is asserted only where the volume of the temporary directory
        // treats the two spellings as one name (APFS does): elsewhere they name two
        // directories, and the scratch path is not inside the application's.
        let nfc = "caf\u{e9}";
        let nfd = "cafe\u{301}";
        for (made, other) in [(nfc, nfd), (nfd, nfc)] {
            let spelled = Scratch::new("normalization");
            let app = spelled.0.join(made);
            std::fs::create_dir(&app).unwrap();
            if spelled.0.join(other).exists() {
                for scratch in [spelled.0.join(other), spelled.0.join(other).join("x")] {
                    let detail = debug_store(&app, &scratch).1.unwrap_err();
                    assert!(inside(&detail), "{scratch:?}: {detail}");
                }
            }
            // The recorded gap: an application directory that does not exist, and a scratch
            // path under it in the other spelling, are not seen as one.
            let gap = spelled.0.join("gap");
            let (_, store) = debug_store(&gap.join(made), &gap.join(other).join("x"));
            assert_eq!(
                store.map(|store| store.key_source),
                Ok(BrokerKeySource::KeychainDebug),
                "{made:?} {other:?}"
            );
            assert!(!gap.exists(), "nothing was created");
        }

        // An unrelated temporary directory, existing or not, is accepted, as is a sibling whose
        // name only starts with the application directory's name.
        let other = Scratch::new("unrelated");
        for scratch in [
            other.0.clone(),
            other.0.join("not-made"),
            base.0.join("Application Support").join("app-other"),
            through_firmlink(&std::fs::canonicalize(&base.0).unwrap())
                .join("Application Support")
                .join("app-other"),
        ] {
            let (root, store) = debug_store(&app, &scratch);
            assert_eq!(root, scratch);
            assert_eq!(
                store.map(|store| store.key_source),
                Ok(BrokerKeySource::KeychainDebug),
                "{scratch:?}"
            );
        }
        assert!(!other.0.join("not-made").exists(), "nothing was created");
    }

    /// The application's identifier, as Tauri puts it last in the application's data directory.
    #[cfg(debug_assertions)]
    const IDENTIFIER: &str = "ai.paracels.fabric.calendar";

    /// e21 (LK10): a scratch directory that holds `Library`, `Application Support` and the
    /// application's identifier next to each other is refused under any home, though the
    /// application's directory passed in lies under another home; a path with only two of the
    /// three, or with them apart, is accepted. Letter case does not matter. Nothing is created.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_refuses_an_application_data_directory_under_any_home() {
        let base = Scratch::new("any-home");
        let support = |home: &Path| home.join("Library").join("Application Support");
        let app = support(&base.0.join("home-a")).join(IDENTIFIER);
        let fake = support(&base.0.join("home-b")).join(IDENTIFIER);
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&fake).unwrap();
        let link = base.0.join("link-to-fake");
        std::os::unix::fs::symlink(&fake, &link).unwrap();
        let other_home = |tail: &str| {
            detail_of(&app, &base.0.join(tail))
                .contains("an application data directory of Fabric Calendar")
        };
        for scratch in [
            fake.clone(),
            fake.join("scratch"),
            fake.join("not").join("made"),
            link.clone(),
            link.join("scratch"),
            PathBuf::from(fake.to_string_lossy().to_uppercase()),
        ] {
            let detail = detail_of(&app, &scratch);
            assert!(
                detail.contains("an application data directory of Fabric Calendar")
                    && detail.contains("nothing was started"),
                "{scratch:?}: {detail}"
            );
        }
        assert!(other_home(
            "Users/other/Library/Application Support/ai.paracels.fabric.calendar"
        ));
        assert!(other_home(
            "users/OTHER/LIBRARY/application support/AI.Paracels.Fabric.Calendar/x"
        ));
        assert!(!base.0.join("Users").exists() && !base.0.join("users").exists());
        assert!(!fake.join("not").exists(), "nothing was created");

        let home_b = base.0.join("home-b");
        for scratch in [
            home_b.join("Library").join(IDENTIFIER),
            home_b.join("Application Support").join(IDENTIFIER),
            support(&home_b),
            home_b
                .join("Library")
                .join("x")
                .join("Application Support")
                .join(IDENTIFIER),
            home_b
                .join("Library")
                .join("Application Support")
                .join("x")
                .join(IDENTIFIER),
            support(&home_b).join(format!("{IDENTIFIER}.other")),
        ] {
            let (root, store) = debug_store(&app, &scratch);
            assert_eq!(root, scratch);
            assert_eq!(
                store.map(|store| store.key_source),
                Ok(BrokerKeySource::KeychainDebug),
                "{scratch:?}"
            );
        }
    }

    /// The refusal text of a debug host's scratch directory that is refused.
    #[cfg(debug_assertions)]
    fn detail_of(app: &Path, scratch: &Path) -> String {
        debug_store(app, scratch).1.unwrap_err()
    }

    /// The tail of an application data directory, on pure paths: in order and next to each
    /// other, in any letter case.
    #[cfg(debug_assertions)]
    #[test]
    fn the_tail_of_an_application_data_directory_is_found_on_text() {
        let identifier = OsStr::new(IDENTIFIER);
        for path in [
            "/Users/u/Library/Application Support/ai.paracels.fabric.calendar",
            "/Users/u/Library/Application Support/ai.paracels.fabric.calendar/broker",
            "/USERS/U/library/APPLICATION SUPPORT/Ai.Paracels.Fabric.Calendar",
            "/Volumes/Other/Users/u/Library/Application Support/ai.paracels.fabric.calendar/x",
        ] {
            assert!(
                holds_application_tail(Path::new(path), identifier),
                "{path}"
            );
        }
        for path in [
            "/Users/u/Library/ai.paracels.fabric.calendar",
            "/Users/u/Application Support/ai.paracels.fabric.calendar",
            "/Users/u/Library/Application Support",
            "/Users/u/Library/x/Application Support/ai.paracels.fabric.calendar",
            "/Users/u/Library/Application Support/x/ai.paracels.fabric.calendar",
            "/Users/u/Application Support/Library/ai.paracels.fabric.calendar",
            "/Users/u/Library/Application Support/ai.paracels.fabric.calendar.other",
        ] {
            assert!(
                !holds_application_tail(Path::new(path), identifier),
                "{path}"
            );
        }
    }

    /// e21 (LK10): the store's entry under a scratch directory that is a link to the application's
    /// directory is refused, and nothing is created; a plain directory there is accepted.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_refuses_a_store_entry_that_links_into_the_application_directory() {
        let base = Scratch::new("entry");
        let app = base.0.join("app");
        let scratch = base.0.join("scratch");
        std::fs::create_dir(&app).unwrap();
        std::fs::create_dir(&scratch).unwrap();
        std::os::unix::fs::symlink(&app, scratch.join(BROKER_DIRECTORY)).unwrap();
        let detail = detail_of(&app, &scratch);
        assert!(
            detail.starts_with("the store's entry of FABRIC_DESKTOP_DATA_DIR")
                && detail.contains("is the application's data directory")
                && detail.contains("nothing was started"),
            "{detail}"
        );
        let entries = |path: &Path| std::fs::read_dir(path).unwrap().count();
        assert_eq!(entries(&app), 0, "nothing was created");
        assert_eq!(entries(&scratch), 1, "nothing was created");

        let plain = base.0.join("plain");
        std::fs::create_dir_all(plain.join(BROKER_DIRECTORY)).unwrap();
        let (root, store) = debug_store(&app, &plain);
        assert_eq!(root, plain);
        assert_eq!(
            store.map(|store| store.key_source),
            Ok(BrokerKeySource::KeychainDebug)
        );
    }

    /// The text comparison alone, on pure paths: no file is looked at.
    #[cfg(debug_assertions)]
    #[test]
    fn the_text_comparison_is_by_component_in_any_letter_case() {
        let within = |inner: &str, outer: &str| lies_within(Path::new(inner), Path::new(outer));
        assert!(within(
            "/A/Application Support/App/x",
            "/a/application support/app"
        ));
        assert!(within("/a/b/app", "/a/b/app"));
        assert!(within("/a/b/APP", "/a/b/app"));
        assert!(!within("/a/b/app-other", "/a/b/app"));
        assert!(!within("/a/b/app-other/x", "/a/b/app"));
        assert!(!within("/a/b", "/a/b/app"));
        assert!(!within("/c/b/app", "/a/b/app"));
    }

    /// The resolution alone: a missing tail under a link resolves to the link's target joined
    /// with the tail, and nothing is created.
    #[cfg(debug_assertions)]
    #[test]
    fn a_missing_tail_resolves_through_its_nearest_existing_ancestor() {
        let base = Scratch::new("resolution");
        let target = base.0.join("target");
        std::fs::create_dir(&target).unwrap();
        let link = base.0.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let tail = Path::new("missing").join("tail");
        assert_eq!(
            resolved(&link.join(&tail)).unwrap(),
            std::fs::canonicalize(&target).unwrap().join(&tail)
        );
        assert_eq!(
            resolved(&link).unwrap(),
            std::fs::canonicalize(&target).unwrap()
        );
        assert!(!target.join("missing").exists(), "nothing was created");
    }

    /// e21: the refusal is the host's configuration error: nothing is locked or started.
    #[cfg(debug_assertions)]
    #[test]
    fn a_refused_scratch_directory_locks_and_starts_nothing() {
        let base = Scratch::new("refused-start");
        let app = base.0.join("app");
        let (root, store) = debug_store(&app, &app.join("scratch"));
        let detail = store.clone().unwrap_err();
        let host = Host::new(Trace::new(false));
        host.start(&root, Path::new(STAGED_BROKER), store);
        let (run, state) = state_of(next(&attached(&host)));
        assert_eq!(run, 0, "no broker start was counted");
        assert_eq!(state, HostState::ConfigurationError { detail });
        assert!(!app.exists(), "nothing was locked or created");
    }

    #[test]
    fn a_release_host_ignores_all_three() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let product = Ok(BrokerStore {
            data_dir: app.join("broker"),
            key_source: BrokerKeySource::Keychain,
            synthetic_agent: false,
            prover: None,
            google: BrokerGoogle::default(),
        });
        let scratch = std::env::temp_dir().join("fabric-scratch").into_os_string();
        let some = |text: &str| Some(OsString::from(text));
        for (desktop, key, synthetic) in [
            // The synthetic run of the README, which a debug build honours.
            (Some(scratch.clone()), some("test"), some("1")),
            // Values a debug build refuses.
            (Some(scratch.clone()), some("file"), some("yes")),
            (some("relative"), some("test"), None),
            (None, some("test"), some("1")),
            (None, None, None),
            // A scratch directory alone or with the Keychain, which a debug build sends as
            // keychain-debug; keychain-debug itself, which a debug build refuses; and the
            // application's own directory and a ".." component, which a debug build refuses.
            (Some(scratch.clone()), None, None),
            (Some(scratch.clone()), some("keychain"), None),
            (Some(scratch.clone()), some("keychain-debug"), None),
            (None, some("keychain-debug"), None),
            (Some(app.as_os_str().to_owned()), None, None),
            (Some(app.join("..").into_os_string()), some("test"), None),
        ] {
            let case = format!("{desktop:?} {key:?} {synthetic:?}");
            let (root, store) = BrokerStore::store_from(app, desktop, key, synthetic, true);
            assert_eq!(root, app, "{case}");
            assert_eq!(store, product, "{case}");
        }
    }

    /// Three absolute prover paths under the temporary directory, as text, in the order of
    /// [`PROVER_NAMES`]. Nothing is created: the host does not look at them.
    fn prover_paths() -> [String; 3] {
        let base = std::env::temp_dir().join("fabric-prover-paths");
        ["Isabelle2025-2", "home", "isabelle"]
            .map(|leaf| base.join(leaf).to_string_lossy().into_owned())
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_passes_the_prover_paths_only_all_three_and_absolute() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let scratch = std::env::temp_dir().join("fabric-scratch");
        let scratch_text = scratch.to_string_lossy().into_owned();
        let [home, user_home, rules] = prover_paths();
        let expected = BrokerProver::Developer {
            isabelle_home: PathBuf::from(&home),
            isabelle_user_home: PathBuf::from(&user_home),
            rules_dir: PathBuf::from(&rules),
        };
        let resources = Some(Path::new(RESOURCES));

        // The practice run of the README: the synthetic run and the three paths. The developer
        // mode passes neither folder of the installed layout.
        let (root, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[
                (DESKTOP_DATA_DIR, &scratch_text),
                (KEY_SOURCE, "test"),
                (SYNTHETIC_AGENT, "1"),
                (ISABELLE_HOME, &home),
                (ISABELLE_USER_HOME, &user_home),
                (RULES_DIR, &rules),
            ]),
        );
        assert_eq!(root, scratch);
        let store = store.unwrap();
        assert_eq!(store.prover.as_ref(), Some(&expected));
        assert_eq!(
            store.variables(),
            vec![
                (
                    OsString::from(DATA_DIR),
                    scratch.join("broker").into_os_string()
                ),
                (OsString::from(KEY_SOURCE), OsString::from("test")),
                (OsString::from(SYNTHETIC_AGENT), OsString::from("1")),
                (OsString::from(ISABELLE_HOME), OsString::from(&home)),
                (
                    OsString::from(ISABELLE_USER_HOME),
                    OsString::from(&user_home)
                ),
                (OsString::from(RULES_DIR), OsString::from(&rules)),
            ]
        );

        // With any store: the product's store and the Keychain keep the paths too. The developer
        // mode needs no resources folder.
        let (root, store) = BrokerStore::from_environment(
            app,
            None,
            vars(&[
                (ISABELLE_HOME, &home),
                (ISABELLE_USER_HOME, &user_home),
                (RULES_DIR, &rules),
            ]),
        );
        assert_eq!(root, app);
        let store = store.unwrap();
        assert_eq!(store.key_source, BrokerKeySource::Keychain);
        assert!(!store.synthetic_agent);
        assert_eq!(store.prover, Some(expected));

        // None of the three: the installed layout in the host's folder, and none of the three.
        let (_, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[(DESKTOP_DATA_DIR, &scratch_text), (KEY_SOURCE, "test")]),
        );
        let store = store.unwrap();
        assert_eq!(store.prover, installed(&scratch));
        assert!(
            store
                .variables()
                .iter()
                .all(|(name, _)| !PROVER_NAMES.iter().any(|n| is_variable(name, n)))
        );

        // Refused: one or two of the three, a relative or empty path, and a refused store that
        // has all three.
        for refused in [
            vars(&[(ISABELLE_HOME, &home)]),
            vars(&[(ISABELLE_USER_HOME, &user_home), (RULES_DIR, &rules)]),
            vars(&[(ISABELLE_HOME, &home), (RULES_DIR, &rules)]),
            vars(&[
                (ISABELLE_HOME, ".tooling/isabelle/Isabelle2025-2"),
                (ISABELLE_USER_HOME, &user_home),
                (RULES_DIR, &rules),
            ]),
            vars(&[
                (ISABELLE_HOME, &home),
                (ISABELLE_USER_HOME, &user_home),
                (RULES_DIR, ""),
            ]),
            vars(&[
                (KEY_SOURCE, "test"),
                (ISABELLE_HOME, &home),
                (ISABELLE_USER_HOME, &user_home),
                (RULES_DIR, &rules),
            ]),
        ] {
            let (_, store) = BrokerStore::from_environment(app, resources, refused.clone());
            assert!(store.is_err(), "{refused:?} was accepted: {store:?}");
        }
        let (_, partial) =
            BrokerStore::from_environment(app, resources, vars(&[(RULES_DIR, &rules)]));
        assert_eq!(
            partial,
            Err(
                "the rule prover needs FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME and FABRIC_BROKER_RULES_DIR together, or none; nothing was started"
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_release_host_ignores_the_prover_variables() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let resources = Some(Path::new(RESOURCES));
        let [home, user_home, rules] = prover_paths();
        let some = |text: &str| Some(OsString::from(text));
        for values in [
            // All three, which a debug build passes.
            [some(&home), some(&user_home), some(&rules)],
            // Values a debug build refuses.
            [some(&home), None, None],
            [some("relative"), some(&user_home), some(&rules)],
            [None, None, None],
        ] {
            let case = format!("{values:?}");
            // The installed layout, never the developer's paths.
            assert_eq!(
                BrokerProver::prover_from(values.clone(), true, app, resources),
                Ok(installed(app)),
                "{case}"
            );
            // Without its resources folder a release host starts nothing, whatever is set.
            assert_eq!(
                BrokerProver::prover_from(values, true, app, None),
                Err(NO_RESOURCES.to_owned()),
                "{case}"
            );
        }
    }

    #[test]
    fn a_host_without_its_resources_folder_passes_no_installed_layout() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let [home, user_home, rules] = prover_paths();
        let some = |text: &str| Some(OsString::from(text));
        // A debug host with none of the three needs the resources folder: not resolved, or not
        // an absolute path, is the configuration error.
        for resources in [None, Some(Path::new("Contents/Resources"))] {
            assert_eq!(
                BrokerProver::prover_from([None, None, None], false, app, resources),
                Err(NO_RESOURCES.to_owned()),
                "{resources:?}"
            );
        }
        // The developer mode does not use it.
        assert_eq!(
            BrokerProver::prover_from(
                [some(&home), some(&user_home), some(&rules)],
                false,
                app,
                None
            ),
            Ok(Some(BrokerProver::Developer {
                isabelle_home: PathBuf::from(&home),
                isabelle_user_home: PathBuf::from(&user_home),
                rules_dir: PathBuf::from(&rules),
            }))
        );
        // The host turns the error into its configuration error and starts nothing.
        let host = Host::new(Trace::new(false));
        let lock_directory = directory("no-resources");
        host.start(
            &lock_directory,
            Path::new(STAGED_BROKER),
            Err(NO_RESOURCES.to_owned()),
        );
        let (run, state) = state_of(next(&attached(&host)));
        assert_eq!(run, 0);
        assert_eq!(
            state,
            HostState::ConfigurationError {
                detail: NO_RESOURCES.to_owned()
            }
        );
        assert!(!lock_directory.exists(), "nothing was locked");
    }

    #[test]
    fn every_broker_variable_the_host_sets_passes_the_relay_allowlist() {
        let mut store = BrokerStore {
            data_dir: PathBuf::from("/scratch/broker"),
            key_source: BrokerKeySource::Test,
            synthetic_agent: true,
            prover: None,
            google: BrokerGoogle::default(),
        };
        assert_eq!(store.variables().len(), 3);
        store.prover = Some(BrokerProver::Developer {
            isabelle_home: PathBuf::from("/isabelle/Isabelle2025-2"),
            isabelle_user_home: PathBuf::from("/isabelle/home"),
            rules_dir: PathBuf::from("/rules"),
        });
        let developer = store.variables();
        assert_eq!(developer.len(), 6);
        store.prover = installed(Path::new("/support"));
        let installed = store.variables();
        assert_eq!(installed.len(), 5);
        for (name, _) in developer.iter().chain(&installed) {
            assert!(is_broker_variable(name), "{name:?}");
            assert!(
                ENVIRONMENT_ALLOWLIST
                    .iter()
                    .any(|allowed| is_variable(name, allowed)),
                "{name:?} would not reach the broker"
            );
        }
    }

    #[test]
    fn the_broker_environment_drops_inherited_broker_variables() {
        let store = BrokerStore {
            data_dir: PathBuf::from("/scratch/broker"),
            key_source: BrokerKeySource::Test,
            synthetic_agent: false,
            prover: None,
            google: BrokerGoogle::default(),
        };
        let environment = broker_environment(&store);
        let broker: Vec<String> = environment
            .iter()
            .map(|(name, _)| name)
            .filter(|name| is_broker_variable(name))
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(broker, [DATA_DIR, KEY_SOURCE]);
        // The installed layout's two folders are the host's own values, never inherited ones:
        // each name appears once, with the value the host computed.
        let store = BrokerStore {
            prover: installed(Path::new("/scratch")),
            ..store
        };
        let inherited = vars(&[
            ("HOME", "/h"),
            (APP_RESOURCES_DIR, "/inherited/resources"),
            (APP_SUPPORT_DIR, "/inherited/support"),
            (DATA_DIR, "/inherited/broker"),
        ]);
        let environment = environment_from(inherited, &store);
        assert!(environment.contains(&(OsString::from("HOME"), OsString::from("/h"))));
        let broker: Vec<(String, String)> = environment
            .iter()
            .filter(|(name, _)| is_broker_variable(name))
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            broker,
            [
                (DATA_DIR, "/scratch/broker"),
                (KEY_SOURCE, "test"),
                (APP_RESOURCES_DIR, RESOURCES),
                (APP_SUPPORT_DIR, "/scratch"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
        );
        assert!(is_broker_variable(OsStr::new("FABRIC_BROKER_UNDER_TEST")));
        assert!(!is_broker_variable(OsStr::new("FABRIC_DESKTOP_DATA_DIR")));
    }

    /// A value the host passes on and never looks at.
    const SECRET: &str = "secret-value-7f3a";

    /// Google names and their values, as text.
    type GoogleVariables = Vec<(String, String)>;

    /// The Google names among `store`'s variables, as text.
    fn google_variables(store: &BrokerStore) -> GoogleVariables {
        store
            .variables()
            .into_iter()
            .filter(|(name, _)| GOOGLE_NAMES.iter().any(|n| is_variable(name, n)))
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect()
    }

    /// R8-79: a debug host with a scratch directory passes both Google names exactly as given,
    /// whatever their values and whatever the key source and the prover; the broker decides. The
    /// names reach the broker: the environment keeps them and the relay's allowlist holds them.
    /// Only values are computed; nothing is created or started.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_passes_the_google_names_as_given() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let scratch = std::env::temp_dir().join("fabric-scratch");
        let scratch_text = scratch.to_string_lossy().into_owned();
        let resources = Some(Path::new(RESOURCES));
        let [home, user_home, rules] = prover_paths();
        let relative = format!("{SECRET}/client.json");
        let both = [
            (GOOGLE_CLIENT_FILE, relative.as_str()),
            (GOOGLE_LOOPBACK_PORT, SECRET),
        ];
        let developer = [
            (ISABELLE_HOME, home.as_str()),
            (ISABELLE_USER_HOME, user_home.as_str()),
            (RULES_DIR, rules.as_str()),
        ];
        let expected_both = vec![
            (GOOGLE_CLIENT_FILE.to_owned(), relative.clone()),
            (GOOGLE_LOOPBACK_PORT.to_owned(), SECRET.to_owned()),
        ];
        let cases: Vec<(Vec<(&str, &str)>, GoogleVariables)> = vec![
            // The test key on the fake, with the installed layout: row 8 as the broker sees it.
            (
                vec![(KEY_SOURCE, "test")].into_iter().chain(both).collect(),
                expected_both.clone(),
            ),
            // The debug Keychain with both names, which the broker refuses for the port.
            (both.to_vec(), expected_both.clone()),
            // The debug Keychain with the three prover paths and the client file alone.
            (
                developer
                    .into_iter()
                    .chain([(GOOGLE_CLIENT_FILE, relative.as_str())])
                    .collect(),
                vec![(GOOGLE_CLIENT_FILE.to_owned(), relative.clone())],
            ),
            // The test key and the port alone, which the broker refuses.
            (
                vec![(KEY_SOURCE, "test"), (GOOGLE_LOOPBACK_PORT, SECRET)],
                vec![(GOOGLE_LOOPBACK_PORT.to_owned(), SECRET.to_owned())],
            ),
            // Both names set to the empty string: passed as given, as a value that is not empty
            // is; the broker decides.
            (
                vec![
                    (KEY_SOURCE, "test"),
                    (GOOGLE_CLIENT_FILE, ""),
                    (GOOGLE_LOOPBACK_PORT, ""),
                ],
                vec![
                    (GOOGLE_CLIENT_FILE.to_owned(), String::new()),
                    (GOOGLE_LOOPBACK_PORT.to_owned(), String::new()),
                ],
            ),
            // No Google name: none is passed.
            (vec![(KEY_SOURCE, "test")], vec![]),
        ];
        for (list, expected) in cases {
            let mut list = list;
            list.push((DESKTOP_DATA_DIR, &scratch_text));
            let (root, store) = BrokerStore::from_environment(app, resources, vars(&list));
            assert_eq!(root, scratch, "{list:?}");
            let store = store.unwrap_or_else(|detail| panic!("{list:?}: {detail}"));
            assert_eq!(google_variables(&store), expected, "{list:?}");
            let environment = environment_from(vars(&[("HOME", "/h")]), &store);
            for (name, value) in &expected {
                assert!(
                    environment.contains(&(OsString::from(name), OsString::from(value))),
                    "{name}"
                );
                assert!(
                    ENVIRONMENT_ALLOWLIST
                        .iter()
                        .any(|allowed| is_variable(OsStr::new(name), allowed)),
                    "{name} would not reach the broker"
                );
            }
        }
        // An inherited Google name is never passed on its own: only the host's reading of it.
        let store = BrokerStore {
            data_dir: scratch.join("broker"),
            key_source: BrokerKeySource::Test,
            synthetic_agent: false,
            prover: None,
            google: BrokerGoogle::default(),
        };
        let environment = environment_from(vars(&both), &store);
        assert!(
            environment
                .iter()
                .all(|(name, _)| !GOOGLE_NAMES.iter().any(|n| is_variable(name, n))),
            "{environment:?}"
        );
    }

    /// R8-79: a debug host passes a Google name only with a scratch directory; without one it
    /// refuses to start, naming the variable (the client file first) and printing no value. The
    /// refusals of the store's and the prover's variables come first. Only values are computed;
    /// nothing is created or started.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_passes_a_google_name_only_with_a_scratch_directory() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let resources = Some(Path::new(RESOURCES));
        let file = std::env::temp_dir()
            .join(SECRET)
            .join("client.json")
            .to_string_lossy()
            .into_owned();
        let without = |name: &str| {
            format!(
                "{name} is set without FABRIC_DESKTOP_DATA_DIR; a debug build passes a Google name only with a scratch directory, so Google's tokens never go under the product's Keychain names; nothing was started"
            )
        };
        for (list, named) in [
            (
                vec![(GOOGLE_CLIENT_FILE, file.as_str())],
                GOOGLE_CLIENT_FILE,
            ),
            (vec![(GOOGLE_LOOPBACK_PORT, SECRET)], GOOGLE_LOOPBACK_PORT),
            // A name set to the empty string is set: refused as a value that is not empty is.
            (vec![(GOOGLE_CLIENT_FILE, "")], GOOGLE_CLIENT_FILE),
            (
                vec![
                    (GOOGLE_LOOPBACK_PORT, SECRET),
                    (GOOGLE_CLIENT_FILE, file.as_str()),
                ],
                GOOGLE_CLIENT_FILE,
            ),
            (
                vec![
                    (KEY_SOURCE, "keychain"),
                    (GOOGLE_CLIENT_FILE, file.as_str()),
                ],
                GOOGLE_CLIENT_FILE,
            ),
        ] {
            let (root, store) = BrokerStore::from_environment(app, resources, vars(&list));
            assert_eq!(root, app, "{list:?}");
            let detail = store.unwrap_err();
            assert_eq!(detail, without(named), "{list:?}");
            assert!(!detail.contains(SECRET), "{detail}");
        }
        // The order: the test key without a scratch directory, keychain-debug in the host's own
        // environment, and one prover path alone each keep their own text.
        let (_, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[(KEY_SOURCE, "test"), (GOOGLE_CLIENT_FILE, &file)]),
        );
        assert_eq!(
            store,
            Err("the test key and the synthetic agent need FABRIC_DESKTOP_DATA_DIR, a scratch directory, so they never touch the real store; nothing was started".to_owned())
        );
        let (_, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[(KEY_SOURCE, "keychain-debug"), (GOOGLE_CLIENT_FILE, &file)]),
        );
        assert!(
            store
                .unwrap_err()
                .starts_with("FABRIC_BROKER_KEY_SOURCE is keychain-debug")
        );
        let [home, _, _] = prover_paths();
        let (_, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[(ISABELLE_HOME, &home), (GOOGLE_CLIENT_FILE, &file)]),
        );
        assert!(store.unwrap_err().starts_with("the rule prover needs"));
    }

    /// e04 and E.1.2's host row (ED2): a debug host refuses the test key with the three prover
    /// paths and a Google name, naming it (the client file first), as its configuration error.
    /// The test key with the installed layout is the broker's to refuse, and a Keychain key
    /// source with the three paths is passed on. Only values are computed; nothing is created
    /// or started.
    #[cfg(debug_assertions)]
    #[test]
    fn a_debug_host_refuses_the_test_key_the_prover_paths_and_google() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let scratch = std::env::temp_dir().join("fabric-scratch");
        let scratch_text = scratch.to_string_lossy().into_owned();
        let resources = Some(Path::new(RESOURCES));
        let [home, user_home, rules] = prover_paths();
        let base = [
            (DESKTOP_DATA_DIR, scratch_text.as_str()),
            (ISABELLE_HOME, home.as_str()),
            (ISABELLE_USER_HOME, user_home.as_str()),
            (RULES_DIR, rules.as_str()),
        ];
        let practice = |name: &str| {
            format!(
                "{name} is set with FABRIC_BROKER_KEY_SOURCE=test and the three rule prover paths: the test key and the rule prover make a practice run, which has no Google provider; nothing was started"
            )
        };
        for (google, named) in [
            (vec![(GOOGLE_CLIENT_FILE, SECRET)], GOOGLE_CLIENT_FILE),
            (vec![(GOOGLE_LOOPBACK_PORT, SECRET)], GOOGLE_LOOPBACK_PORT),
            (
                vec![(GOOGLE_CLIENT_FILE, SECRET), (GOOGLE_LOOPBACK_PORT, "4711")],
                GOOGLE_CLIENT_FILE,
            ),
        ] {
            for synthetic in [false, true] {
                let mut list: Vec<(&str, &str)> = base.to_vec();
                list.push((KEY_SOURCE, "test"));
                list.extend(google.iter().copied());
                if synthetic {
                    list.push((SYNTHETIC_AGENT, "1"));
                }
                let (root, store) = BrokerStore::from_environment(app, resources, vars(&list));
                assert_eq!(root, scratch, "{list:?}");
                let detail = store.unwrap_err();
                assert_eq!(detail, practice(named), "{list:?}");
                assert!(!detail.contains(SECRET), "{detail}");
            }
        }
        // The debug Keychain with the three paths and Google is passed on.
        let mut list: Vec<(&str, &str)> = base.to_vec();
        list.push((GOOGLE_CLIENT_FILE, SECRET));
        let (_, store) = BrokerStore::from_environment(app, resources, vars(&list));
        let store = store.unwrap();
        assert_eq!(store.key_source, BrokerKeySource::KeychainDebug);
        assert_eq!(
            google_variables(&store),
            vec![(GOOGLE_CLIENT_FILE.to_owned(), SECRET.to_owned())]
        );
        // The test key with the installed layout is passed on: the broker refuses it if it
        // finds Isabelle installed there (exit 78).
        let (_, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[
                (DESKTOP_DATA_DIR, &scratch_text),
                (KEY_SOURCE, "test"),
                (GOOGLE_CLIENT_FILE, SECRET),
            ]),
        );
        let store = store.unwrap();
        assert_eq!(store.prover, installed(&scratch));
        assert_eq!(google_variables(&store).len(), 1);
        // One prover path alone keeps the prover's text before ED2.
        let (_, store) = BrokerStore::from_environment(
            app,
            resources,
            vars(&[
                (DESKTOP_DATA_DIR, &scratch_text),
                (KEY_SOURCE, "test"),
                (RULES_DIR, &rules),
                (GOOGLE_CLIENT_FILE, SECRET),
            ]),
        );
        assert!(store.unwrap_err().starts_with("the rule prover needs"));
    }

    /// E.1.2's release row and W05 CO10: a release host passes no Google name, with or without
    /// a scratch directory, whatever the values. Only values are computed.
    #[test]
    fn a_release_host_passes_no_google_name() {
        let app = Path::new("/Users/someone/Library/Application Support/app");
        let google = BrokerGoogle {
            client_file: Some(OsString::from(SECRET)),
            loopback_port: Some(OsString::from("4711")),
        };
        let product = BrokerStore {
            prover: installed(app),
            ..BrokerStore::under(app, BrokerKeySource::Keychain, false)
        };
        for scratch in [false, true] {
            let store = product
                .clone()
                .with_google(google.clone(), scratch, true)
                .unwrap();
            assert_eq!(store, product, "{scratch}");
            assert!(google_variables(&store).is_empty());
        }
        #[cfg(not(debug_assertions))]
        {
            let scratch = std::env::temp_dir()
                .join("fabric-scratch")
                .to_string_lossy()
                .into_owned();
            let (root, store) = BrokerStore::from_environment(
                app,
                Some(Path::new(RESOURCES)),
                vars(&[
                    (DESKTOP_DATA_DIR, &scratch),
                    (KEY_SOURCE, "test"),
                    (GOOGLE_CLIENT_FILE, SECRET),
                    (GOOGLE_LOOPBACK_PORT, "4711"),
                ]),
            );
            assert_eq!(root, app);
            assert_eq!(store, Ok(product));
        }
    }

    /// The host spells the Google names as the broker does, and the relay's allowlist holds them,
    /// the loopback port in a debug build only.
    #[test]
    fn the_google_names_pass_the_relay_allowlist() {
        assert_eq!(
            GOOGLE_NAMES,
            [
                "FABRIC_BROKER_GOOGLE_CLIENT_FILE",
                "FABRIC_BROKER_GOOGLE_LOOPBACK_PORT"
            ]
        );
        for name in GOOGLE_NAMES {
            assert!(is_broker_variable(OsStr::new(name)), "{name}");
        }
        // The relay passes the loopback port in a debug build only; a release host passes no
        // Google name at all.
        assert!(ENVIRONMENT_ALLOWLIST.contains(&GOOGLE_CLIENT_FILE));
        assert_eq!(
            ENVIRONMENT_ALLOWLIST.contains(&GOOGLE_LOOPBACK_PORT),
            cfg!(debug_assertions)
        );
    }

    #[test]
    fn a_new_channel_gets_the_current_state_at_once() {
        let host = Host::new(Trace::new(false));
        let lock_directory = directory("attach");
        host.start(
            &lock_directory,
            Path::new("/nonexistent/fabric-broker"),
            test_store(&lock_directory),
        );
        let first = attached(&host);
        let second = attached(&host);
        assert_eq!(state_of(next(&first)), state_of(next(&second)));
    }

    #[test]
    fn frames_are_described_without_their_content() {
        let line = br#"{"change":{"kind":"snapshot_required"},"protocol":"fabric-desktop/1","sequence":3}"#;
        let frame = decode(Entry::OwnerNotice, line).expect("a valid notice");
        assert_eq!(
            describe_frame(&frame),
            format!(
                "<- notice sequence=3 change=snapshot_required bytes={}",
                line.len()
            )
        );
        assert_eq!(
            describe_request(HELLO),
            format!("-> hello id=hello-1 bytes={}", HELLO.len())
        );
    }
}
