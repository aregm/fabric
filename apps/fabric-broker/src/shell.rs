//! The process shell's routing, shared by the executable and the live tests: it writes the
//! core's frames to stdout, hands proof jobs to the prover and provider orders to the provider,
//! and feeds their results back to the core as inputs.
//!
//! `main.rs` keeps the argument and configuration refusals, `Broker::start`, the channel, the
//! stdin reader thread, the loop over [`next_event`] and the exit codes.
//!
//! The workers:
//! - the Isabelle prover ([`crate::prover::IsabelleProver`]), spawned only once the store is
//!   open and its lock is held, so a second broker on the same data
//!   directory never touches the first one's prover directory or server;
//! - in a debug build, the synthetic classifier of a synthetic run without Isabelle, on a worker
//!   thread of its own;
//! - in a practice run (debug builds), the practice calendar's provider, on a worker thread of its
//!   own;
//! - in a run with Google, the Google provider's worker in the same provider slot, and the
//!   account link's sign-in worker and unlink worker, one thread each (R8-73), all over the one
//!   adapter; main builds the adapter and starts the three workers before the store opens
//!   ([`crate::google`], [`GoogleWorkers`], R8-84).
//!
//! Every worker sends its results on the main loop's bounded channel. The main thread never sends
//! on that channel itself (it is its only receiver, so a full channel would never drain): the
//! status and the results that the shell itself learns wait in the shell until the next
//! [`Shell::turn`].
//!
//! The configuration text of an agent names the bridge that sits beside the broker's own
//! executable ([`configuration_texts`]); a debug build adds the debug paths of its key source
//! (`debug_paths`).
//!
//! On unix, when its plan names a listener ([`ListenerPlan`]), the shell binds the agent
//! channel's socket at the first route that sees the store ready (C.9.1, R6-47) and keeps one
//! entry for each of its connections from the opening to the closing (R6-63). The listener's
//! threads send their events on the same channel as the workers. The shell queues the core's
//! agent frames to each connection's writer, lifts the reader's deadline of a connection the
//! core bound, closes the connections the core closes, and feeds each disconnect once.
//!
//! "PW" numbers, such as PW 2.2 or the test ids PW sh01 to PW sh11, refer to
//! `docs/plans/calendar-desktop-prover-wiring-design.md`; bare numbers, such as (D34),
//! cite the CD-W04 design (`docs/plans/calendar-desktop-w04-design.md`).

#[cfg(unix)]
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fabric_broker_core::ProviderKind;
use fabric_broker_core::ports::ConfigurationTexts;
#[cfg(debug_assertions)]
use fabric_broker_core::ports::Prover;
use fabric_broker_core::ports::{
    AccountLink, AttemptDone, AttemptReport, ConnectOrder, ConnectOutcome, DispatchOrder, FlowName,
    ListDone, ListOrder, ObserveDone, ObserveOrder, ProofDone, ProofJob, ProverStatus, Provider,
    ReadBack, ReadDone, ReadOrder, ReconcileDone, ReconcileOrder, RevokeOutcome, SystemProofDone,
    SystemProofJob, UnlinkOrder,
};
#[cfg(unix)]
use fabric_broker_core::ports::{AgentInput, AgentReply, ConnectionId};
use fabric_broker_core::{Attachments, Broker, Input, Job, Opener, Output, PROVIDER_CALL_MS};
use fabric_desktop_contracts::agent::EventView;
use fabric_desktop_contracts::common::ToolName;
#[cfg(unix)]
use fabric_desktop_contracts::owner::AgentChannelProblem;
use fabric_desktop_contracts::owner::{AgentClient, ProofPurpose, ProverHealth, ProverProblem};
use fabric_desktop_contracts::scalar::{ConfigurationText, Id};
use fabric_mcp_bridge::config_text::{Client, DebugPaths, PathRule, config_text};
// A release build off macOS has no key source, so `opener` uses none of these.
#[cfg(any(debug_assertions, target_os = "macos"))]
use fabric_storage::{OpenOptions, Store};

#[cfg(any(target_os = "macos", debug_assertions))]
use crate::config::KeySource;
use crate::config::{Config, EXIT_HALT, EXIT_IO};
use crate::google::Google;
#[cfg(unix)]
use crate::listener::{AgentEvent, AgentListener, AgentWriter};
use crate::prover::{IsabelleProver, ProverEvent, ProverJob, ProverOptions, QUIT_BOUND, map};

/// How many events may wait for the main loop. The reader and the workers block beyond this, so
/// a fast host cannot make the broker hold more than a few frames in memory.
pub const QUEUED_EVENTS: usize = 4;

/// How long the main loop sleeps at most while a job is out with the Isabelle worker, so that a
/// worker that ended without a word (a panic sends no event) is noticed within that time and its
/// jobs are answered then (PW 2.2).
pub const LOSS_LOOK_MS: u64 = 250;

/// How long a stop waits in all for the agent channel's writers to write what they hold
/// (CD19).
pub const QUIT_WRITE_BOUND_MS: u64 = 500;

/// How long a stop waits at most for the answer of the quit's `Supersede`, counted inside the
/// stop's one deadline (D.8.1, DD18; R8-75 as R8-82 changed it).
pub const QUIT_SUPERSEDE_WAIT_MS: u64 = 250;

/// How often a stop looks whether the writers ended.
#[cfg(unix)]
const WRITER_LOOK_MS: u64 = 5;

/// The raw wall clock in Unix milliseconds. The core keeps its own time from it, which never
/// goes back (design 5.1, D34).
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// What the reader thread and the workers pass to the main loop.
pub enum Event {
    /// One owner line, without its newline.
    Line(Vec<u8>),
    /// An owner line longer than the frame limit.
    Oversized,
    /// The input ended; the main loop stops.
    End,
    /// Reading failed; the main loop stops with an error.
    Failed(std::io::Error),
    /// The prover's result for one job, boxed so lines do not carry its size.
    Proof(Box<ProofDone>),
    /// The prover's result for one system job, boxed as `Proof`.
    SystemProof(Box<SystemProofDone>),
    /// The prover's status changed.
    Health(ProverStatus),
    /// The provider's result for one attempt, with its view of the event it returned when it
    /// built one.
    Attempt(Box<AttemptDone>, Option<Box<EventView>>),
    /// The provider's answer to one observe order.
    Observed(Box<ObserveDone>),
    /// The provider's answer to one read order.
    Read(Box<ReadDone>),
    /// The provider's answer to one reconcile order, with its view of the event it found when
    /// it built one.
    Reconciled(Box<ReconcileDone>, Option<Box<EventView>>),
    /// The provider's answer to one list order.
    Listed(Box<ListDone>),
    /// The sign-in worker's outcome of one sign-in.
    Connected(Box<ConnectOutcome>),
    /// The unlink worker's answer to one supersede: whether it ended a sign-in that was running.
    Superseded(Box<FlowName>, bool),
    /// The unlink worker's answer to one unlink: its id, the account, and the revocation
    /// attempt's outcome when the unlink asked for one.
    Unlinked(u64, Box<Id>, Option<RevokeOutcome>),
    /// What the agent channel's listener tells about one of its connections.
    #[cfg(unix)]
    Agent(AgentEvent),
}

#[cfg(unix)]
impl From<AgentEvent> for Event {
    /// A plain wrap that cannot panic: the listener's reader converts its last events with it
    /// while it unwinds.
    fn from(event: AgentEvent) -> Event {
        Event::Agent(event)
    }
}

/// The prover the shell attaches (the table of `Plan::of`).
pub enum ProverChoice {
    /// No prover: a call that would create a request is refused `prover_unavailable`, and a
    /// request left open by an earlier run ends `undecided` at once.
    None,
    /// The synthetic classifier of a synthetic run without Isabelle.
    #[cfg(debug_assertions)]
    Classifier,
    /// The Isabelle prover, started once the store is open. Boxed: its paths make it far larger
    /// than the other variants, and on Windows large enough for clippy to refuse the enum.
    Isabelle(Box<crate::prover::ProverOptions>),
}

/// Everything the shell attaches.
pub struct Plan {
    /// The prover.
    pub prover: ProverChoice,
    /// `<data_dir>/prover`. Once the store is open and its lock held, the shell removes it in
    /// every configuration, so a check theory a killed broker left goes even when this run
    /// has no prover.
    pub work_dir: std::path::PathBuf,
    /// The practice calendar of a practice run.
    #[cfg(debug_assertions)]
    pub practice: Option<crate::practice::PracticeCalendar>,
    /// The synthetic agent of a synthetic run.
    #[cfg(debug_assertions)]
    pub agent: Option<crate::synthetic::SyntheticAgent>,
    /// The agent channel's listener (R6-56). `None` binds nothing; `Plan::of` gives the plan of
    /// [`listener_plan`], so the executable listens on unix, in a debug and a release build.
    pub listener: Option<ListenerPlan>,
}

/// Where the agent channel's listener binds (C.9.1). Only a unix build has a listener; on
/// other systems the shell binds nothing.
pub struct ListenerPlan {
    /// The data directory: the socket is `run/agent.sock` under it.
    pub data_dir: PathBuf,
    /// The bridge's key directory, made private at the bind when it is absent: a debug build
    /// with the test key names it (C.9.1 step 5).
    pub key_dir: Option<PathBuf>,
}

/// Where the executable's listener binds (R6-56, C.9.1): on unix, in every build, the data
/// directory of `config`, with the bridge's key directory when the build is a debug build with
/// the test key, the directory its configuration text names (`debug_paths`). `None` on other
/// systems, which have no listener.
#[must_use]
pub fn listener_plan(config: &Config) -> Option<ListenerPlan> {
    #[cfg(unix)]
    {
        #[cfg(debug_assertions)]
        let key_dir = match config.key_source {
            KeySource::Test => Some(config.data_dir.join(BRIDGE_KEY_DIR)),
            #[cfg(target_os = "macos")]
            KeySource::Keychain | KeySource::KeychainDebug => None,
        };
        #[cfg(not(debug_assertions))]
        let key_dir = None;
        Some(ListenerPlan {
            data_dir: config.data_dir.clone(),
            key_dir,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = config;
        None
    }
}

impl Plan {
    /// The plan of a configuration (the table below); the practice calendar with
    /// `Faults::default()`; the listener of [`listener_plan`]. Main's only way to make one.
    ///
    /// | Configuration | Prover | Provider | Script |
    /// |---|---|---|---|
    /// | 1: no Isabelle, no synthetic agent | none | none | none |
    /// | 2: no Isabelle, the test key and the synthetic agent (debug) | the synthetic classifier | none | the synthetic agent |
    /// | 3: Isabelle, a Keychain key source | Isabelle | none | none |
    /// | 4: Isabelle and the test key (debug): practice | Isabelle | the practice calendar | none |
    /// | 5: Isabelle, the test key and the synthetic agent (debug): practice | Isabelle | the practice calendar | the synthetic agent on the practice calendar |
    ///
    /// Isabelle is the three paths or an installed Isabelle that was found. A run is a practice
    /// run when [`Config::practice`] says so; its build label ends ` practice` ([`build_label`]).
    #[must_use]
    pub fn of(config: &Config, now_ms: u64) -> Plan {
        let prover = match &config.isabelle {
            Some(isabelle) => ProverChoice::Isabelle(Box::new(ProverOptions::with_installation(
                isabelle,
                &config.installation,
                &config.data_dir,
            ))),
            // An installed Isabelle that is missing or another version leaves `isabelle` empty:
            // a run without a rule prover, so the owner sees `not_configured`. Once contract
            // schema version 3 is merged, a follow-up sends `not_installed` for those two cases of
            // `config.installation` here.
            #[cfg(debug_assertions)]
            None if config.synthetic_agent => ProverChoice::Classifier,
            None => ProverChoice::None,
        };
        #[cfg(debug_assertions)]
        {
            use crate::practice::{Faults, PracticeCalendar};
            use crate::synthetic::SyntheticAgent;
            let practice = config
                .practice()
                .then(|| PracticeCalendar::new(now_ms, Faults::default()));
            let isabelle = matches!(prover, ProverChoice::Isabelle(_));
            let agent = config.synthetic_agent.then(|| match &practice {
                Some(calendar) => SyntheticAgent::practice(calendar.clone(), isabelle),
                None => SyntheticAgent::new(),
            });
            Plan {
                prover,
                work_dir: config.data_dir.join("prover"),
                practice,
                agent,
                listener: listener_plan(config),
            }
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = now_ms;
            Plan {
                prover,
                work_dir: config.data_dir.join("prover"),
                listener: listener_plan(config),
            }
        }
    }

    /// The prover's identity and the provider's kind: the practice provider in a debug practice
    /// run, none otherwise.
    #[must_use]
    pub fn attachments(&self) -> Attachments {
        let prover = match &self.prover {
            ProverChoice::None => None,
            #[cfg(debug_assertions)]
            ProverChoice::Classifier => Some(crate::synthetic::SyntheticClassifier.identity()),
            ProverChoice::Isabelle(_) => Some(IsabelleProver::identity()),
        };
        #[cfg(debug_assertions)]
        let provider = self.practice.is_some().then_some(ProviderKind::Practice);
        #[cfg(not(debug_assertions))]
        let provider = None;
        Attachments { prover, provider }
    }

    /// [`Plan::attachments`] for a run with `google`: the provider is `ProviderKind::Google`
    /// exactly when `google` holds the Google workers, already running, which
    /// [`Shell::with_google`] then takes, so a run never attaches Google without them (R8-68,
    /// R8-84). A run with Google has no practice calendar (`Config::practice`).
    #[must_use]
    pub fn attachments_with(&self, google: Option<&GoogleWorkers>) -> Attachments {
        let mut attachments = self.attachments();
        if google.is_some() {
            attachments.provider = Some(ProviderKind::Google);
        }
        attachments
    }
}

/// The Keychain service of the store's key with the key source `keychain-debug`; the account is
/// the product's.
#[cfg(all(target_os = "macos", debug_assertions))]
pub const STORE_DEBUG_SERVICE: &str = "ai.paracels.fabric.calendar.store.debug";

/// The Keychain service and account of the store's key for each Keychain value of the key
/// source: the product's names for `keychain`, the debug service and the product's account for
/// `keychain-debug`; `None` for the test key. Nothing is opened or read here.
#[cfg(target_os = "macos")]
#[must_use]
pub fn store_key_names(key_source: KeySource) -> Option<(&'static str, &'static str)> {
    use fabric_storage::KeychainKey;
    match key_source {
        KeySource::Keychain => Some((KeychainKey::SERVICE, KeychainKey::ACCOUNT)),
        #[cfg(debug_assertions)]
        KeySource::KeychainDebug => Some((STORE_DEBUG_SERVICE, KeychainKey::ACCOUNT)),
        #[cfg(debug_assertions)]
        KeySource::Test => None,
    }
}

/// The bridge's executable, which sits beside the broker's own (C.10).
pub const BRIDGE_EXECUTABLE: &str = "fabric-mcp-bridge";

/// The directory under the data directory that holds the bridge's key files: a debug build
/// with the test key names it in the configuration text (C.9.1 step 5, I.13 LK3).
#[cfg(debug_assertions)]
pub const BRIDGE_KEY_DIR: &str = "bridge-keys";

/// The agent socket under the data directory (C.9.1 step 1), in every build: the listener binds
/// it, and a debug build's configuration text names it.
#[must_use]
pub fn agent_socket(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("agent.sock")
}

/// The configuration texts of this broker (C.10), made once at start: each names the bridge
/// beside the broker's own executable ([`bridge_beside`]); with no bridge there every answer
/// is null.
#[must_use]
pub fn configuration_texts(config: &Config) -> ConfigurationTexts {
    let bridge = std::env::current_exe()
        .ok()
        .and_then(|exe| bridge_beside(&exe));
    texts_for(bridge, config)
}

/// The bridge beside the executable `exe`: the file `fabric-mcp-bridge` in its directory, or
/// `None` when there is no such file.
#[must_use]
pub fn bridge_beside(exe: &Path) -> Option<PathBuf> {
    let bridge = exe.parent()?.join(BRIDGE_EXECUTABLE);
    bridge.is_file().then_some(bridge)
}

/// The configuration texts for the bridge at `bridge` and the build of this broker: a release
/// build names no debug path and gives a text only for a bridge under `/Applications`, because
/// the broker's environment has no home directory, so a bridge under `~/Applications` gets
/// null (C.10); a debug build names any absolute path and the debug paths of `config`'s key
/// source (`debug_paths`). Every answer is null when there is no bridge, or when a path is not
/// text. A text is made for one id and the agent's stored client at each call (P2-35).
#[must_use]
pub fn texts_for(bridge: Option<PathBuf>, config: &Config) -> ConfigurationTexts {
    let Some(bridge) = bridge.and_then(|path| path.into_os_string().into_string().ok()) else {
        return Box::new(|_, _| None);
    };
    #[cfg(debug_assertions)]
    let (rule, extras) = match debug_paths(config) {
        Some(paths) => (
            PathRule {
                debug_build: true,
                home: None,
            },
            Some(paths),
        ),
        None => return Box::new(|_, _| None),
    };
    #[cfg(not(debug_assertions))]
    let (rule, extras) = {
        // A release build has no debug path, whatever the configuration.
        let _ = config;
        (
            PathRule {
                debug_build: false,
                home: None,
            },
            None,
        )
    };
    Box::new(move |id, client| {
        configuration_text(client_of(client), &bridge, id, extras.as_ref(), &rule)
    })
}

/// The bridge's name for the contract's kind of client.
#[must_use]
pub const fn client_of(client: AgentClient) -> Client {
    match client {
        AgentClient::ClaudeDesktop => Client::ClaudeDesktop,
        AgentClient::ClaudeCode => Client::ClaudeCode,
        AgentClient::CodexDesktop => Client::Codex,
    }
}

/// One configuration text from the bridge's own function, or `None` when that function
/// refuses or the text would not fit the contract's bound ([`fitting`]).
#[must_use]
pub fn configuration_text(
    client: Client,
    bridge: &str,
    id: &Id,
    extras: Option<&DebugPaths>,
    rule: &PathRule,
) -> Option<ConfigurationText> {
    config_text(client, bridge, id, extras, rule)
        .ok()
        .and_then(fitting)
}

/// The text as the contract's configuration text, or `None` when it is longer than the
/// contract's bound of 8,192 characters (ruling R6-21), so the owner's answer always fits the
/// contract.
#[must_use]
pub fn fitting(text: String) -> Option<ConfigurationText> {
    ConfigurationText::new(text).ok()
}

/// The debug paths of a debug build's configuration text, a function of the key source alone
/// (C.10; I.13 LK2, LK3): with the test key the agent socket and the bridge's key directory,
/// both under the data directory; with a Keychain value the socket alone, so the bridge keeps
/// the agent's key in its own debug Keychain service. `None` when a path is not text, which no
/// configuration text can carry.
#[cfg(debug_assertions)]
#[must_use]
pub fn debug_paths(config: &Config) -> Option<DebugPaths> {
    let socket = agent_socket(&config.data_dir)
        .into_os_string()
        .into_string()
        .ok()?;
    let key_dir = match config.key_source {
        KeySource::Test => Some(
            config
                .data_dir
                .join(BRIDGE_KEY_DIR)
                .into_os_string()
                .into_string()
                .ok()?,
        ),
        #[cfg(target_os = "macos")]
        KeySource::Keychain | KeySource::KeychainDebug => None,
    };
    Some(DebugPaths { socket, key_dir })
}

/// Opens the store of `config` with its key; called at start and for every reopen attempt.
/// The key follows [`store_key_names`] alone: names give the Keychain key under those names, and
/// no names give the test key, which only a debug build has. Moved from main.
#[must_use]
pub fn opener(config: &Config) -> Opener {
    #[cfg(target_os = "macos")]
    if let Some((service, account)) = store_key_names(config.key_source) {
        let data_dir = config.data_dir.clone();
        return Box::new(move |now_ms| {
            Store::open(OpenOptions {
                data_dir: data_dir.clone(),
                key: Box::new(fabric_storage::KeychainKey::with_names(service, account)),
                now_ms,
            })
        });
    }
    unnamed_opener(config)
}

/// The opener of a key source without Keychain names: the public test key.
#[cfg(debug_assertions)]
fn unnamed_opener(config: &Config) -> Opener {
    let data_dir = config.data_dir.clone();
    Box::new(move |now_ms| {
        Store::open(OpenOptions {
            data_dir: data_dir.clone(),
            key: Box::new(fabric_storage::TestKey),
            now_ms,
        })
    })
}

/// A release build has no key source without Keychain names, so this opener is never built; if
/// it were, it would refuse the store as a configuration error and open nothing.
#[cfg(not(debug_assertions))]
fn unnamed_opener(_config: &Config) -> Opener {
    Box::new(|_| {
        Err(fabric_storage::OpenError::Config {
            check: "key source without a key",
            path: None,
        })
    })
}

/// The build named in `hello`, after `CD-W04`: ` synthetic` when the synthetic agent runs, then
/// ` practice` in a practice run (debug builds), so ` synthetic practice` with both and
/// ` practice` for a practice run without the synthetic agent.
#[must_use]
pub fn build_label(config: &Config) -> String {
    let synthetic = if config.synthetic_agent {
        " synthetic"
    } else {
        ""
    };
    #[cfg(debug_assertions)]
    let practice = if config.practice() { " practice" } else { "" };
    #[cfg(not(debug_assertions))]
    let practice = "";
    format!("{} CD-W04{synthetic}{practice}", env!("CARGO_PKG_VERSION"))
}

/// Waits for the next event, or until `due`; `None` when the wait ended at `due`. With no due
/// time it waits for the next event; a channel with no sender left reads as the end of input.
pub fn next_event(events: &Receiver<Event>, due: Option<u64>) -> Option<Event> {
    let Some(due) = due else {
        return Some(events.recv().unwrap_or(Event::End));
    };
    let now = now_ms();
    if due <= now {
        return None;
    }
    match events.recv_timeout(Duration::from_millis(due - now)) {
        Ok(event) => Some(event),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => Some(Event::End),
    }
}

/// The input of a reader or worker event. Main matches `End` and `Failed` first (exit 0 after
/// `quit`, exit 74 with the error on stderr); for those two this returns `None`. An event of the
/// agent channel needs the shell's entry of its connection ([`Shell::input`]); here it gives
/// `None`. A free function, because `Shell<W>` would leave `W` uninferred at a call that names
/// no shell.
#[must_use]
pub fn input_of(event: Event) -> Option<Input> {
    match event {
        Event::Line(bytes) => Some(Input::OwnerLine(bytes)),
        Event::Oversized => Some(Input::OwnerOversized),
        Event::Proof(done) => Some(Input::ProofDone(*done)),
        Event::SystemProof(done) => Some(Input::SystemProofDone(*done)),
        Event::Health(status) => Some(Input::ProverHealth(status)),
        Event::Attempt(done, view) => Some(Input::Attempt(*done, view.map(|v| *v))),
        Event::Observed(done) => Some(Input::Observed(*done)),
        Event::Read(done) => Some(Input::ReadDone(*done)),
        Event::Reconciled(done, view) => Some(Input::Reconciled(*done, view.map(|v| *v))),
        Event::Listed(done) => Some(Input::Listed(*done)),
        Event::Connected(outcome) => Some(Input::Connected(*outcome)),
        Event::Superseded(flow, ended) => Some(Input::Superseded { flow: *flow, ended }),
        Event::Unlinked(unlink_id, account_id, outcome) => Some(Input::Unlinked {
            unlink_id,
            account_id: *account_id,
            outcome,
        }),
        Event::End | Event::Failed(_) => None,
        #[cfg(unix)]
        Event::Agent(_) => None,
    }
}

/// Where the shell's proof jobs go.
enum ProverSlot {
    /// No prover is attached; the core never makes a proof job then.
    None,
    /// The synthetic classifier's worker.
    #[cfg(debug_assertions)]
    Classifier(Sender<ProverJob>),
    /// The Isabelle prover, waiting for the store to open; boxed as in `ProverChoice`.
    Waiting(Box<ProverOptions>),
    /// The Isabelle worker.
    Isabelle(IsabelleProver),
}

/// A job handed to the Isabelle worker whose result has not passed through `turn`, with its
/// kind.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Handed {
    /// An agent's proof: its id, request and purpose.
    Agent(u64, Id, ProofPurpose),
    /// A system proof: its id.
    System(u64),
}

/// Where a connection of the agent channel is (R6-63).
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// From the accept until the core binds it.
    Handshake,
    /// The core bound it: it carries a session.
    Bound,
}

/// The shell's entry for one connection of the agent channel, from its opening to its closing
/// (R6-63).
#[cfg(unix)]
#[derive(Debug)]
struct AgentConnection {
    /// Whether it is still in its handshake.
    phase: Phase,
    /// Its writer: the queue, the thread a stop waits for, and the flags its reader reads.
    /// `None` when the writer could not be started; the closing then follows at once.
    writer: Option<AgentWriter>,
    /// Whether a line or an oversized line of it reached the core.
    told: bool,
    /// Whether the shell acted on its close: its later lines never reach the core.
    closing: bool,
    /// Whether its disconnect was fed.
    disconnect_fed: bool,
}

/// Frames to stdout, jobs to the workers, results back as inputs.
pub struct Shell<W: Write> {
    /// Where frames go.
    stdout: W,
    /// The main loop's channel, for the workers' results.
    events: SyncSender<Event>,
    /// The prover, or the options to start it with.
    prover: ProverSlot,
    /// The prover's work directory, until the first `route` with the store open removes it.
    stale_work_dir: Option<std::path::PathBuf>,
    /// The provider worker's jobs; `None` when no provider is attached.
    provider: Option<Sender<ProviderJob>>,
    /// The account link's workers; `None` in a run without Google.
    link: Option<LinkWorkers>,
    /// Set by [`Shell::quit`] just before the core's quit: a `Supersede` that `route` hands to
    /// the unlink worker from then on is the quit's.
    quitting: bool,
    /// The answer of the quit's `Supersede`, on a channel of its own from the unlink worker;
    /// `Some` once this quit routed one to that worker. [`Shell::stop`] waits for it.
    quit_supersede: Option<Receiver<()>>,
    /// The synthetic agent.
    #[cfg(debug_assertions)]
    agent: Option<crate::synthetic::SyntheticAgent>,
    /// Whether this is a practice run: the plan held the practice calendar, which is exactly
    /// when the provider attached is the practice provider.
    #[cfg(debug_assertions)]
    practice: bool,
    /// Whether the practice account's seed was committed in this process; false until a seed
    /// on a ready store settled with no halt.
    #[cfg(debug_assertions)]
    practice_seeded: bool,
    /// The status the shell itself must feed: a lost worker or an overrun; drained by `turn`.
    pending_health: Option<ProverStatus>,
    /// The results the shell itself must feed, in order: the answer to each job it could not
    /// hand over, and to each job a lost worker held; drained by `turn`.
    pending_results: Vec<ProofDone>,
    /// The same for system jobs: each is answered with no report; drained by `turn` after
    /// `pending_results`.
    pending_system_results: Vec<SystemProofDone>,
    /// Each job handed to the Isabelle worker whose result has not passed through `turn`;
    /// answered at once if the worker is lost (PW 2.2).
    handed: Vec<Handed>,
    /// Set at the first sign that the Isabelle worker is lost, so `failed` is fed once.
    prover_lost: bool,
    /// The raw wall clock time of the last turn's start, from which the next look for a lost
    /// worker is due while a job is out (PW 2.2).
    last_turn_ms: u64,
    /// The stderr line of each job dropped by `route`, in order: a provider order with no
    /// provider attached, and a job of the account link in a shell with no link workers.
    #[cfg(all(test, debug_assertions))]
    dropped: Vec<&'static str>,
    /// Where the listener binds, until the first route that sees the store ready takes it.
    #[cfg(unix)]
    listener_plan: Option<ListenerPlan>,
    /// The agent channel's listener, once bound.
    #[cfg(unix)]
    listener: Option<AgentListener>,
    /// One entry for each connection of the listener, from its opening to its closing.
    #[cfg(unix)]
    connections: HashMap<ConnectionId, AgentConnection>,
    /// The connections the shell closed whose disconnect is still to be fed, in order.
    #[cfg(unix)]
    closed: Vec<ConnectionId>,
    /// The listener's state the shell must feed: the bind's result, or the end of the accept
    /// thread; drained by `turn`.
    #[cfg(unix)]
    pending_channel: Option<Result<(), AgentChannelProblem>>,
    /// Set once the end of the accept thread is known, so it is fed once.
    #[cfg(unix)]
    accept_ended: bool,
    /// Each disconnect the shell gave for a connection of the listener, in order.
    #[cfg(all(test, unix, debug_assertions))]
    disconnects: Vec<ConnectionId>,
}

impl<W: Write> Shell<W> {
    /// [`Shell::with_google`] with no Google: a run without Google.
    #[must_use]
    pub fn new(stdout: W, plan: Plan, events: SyncSender<Event>) -> Shell<W> {
        Shell::with_google(stdout, plan, None, events)
    }

    /// Starts the classifier worker now, and the practice provider's worker in a practice run;
    /// with `google` it takes the Google workers, which run already, as its provider worker and
    /// its link workers. The Isabelle worker waits for the open store. `google` holds the
    /// workers whose presence [`Plan::attachments_with`] told the core.
    #[must_use]
    pub fn with_google(
        stdout: W,
        plan: Plan,
        google: Option<GoogleWorkers>,
        events: SyncSender<Event>,
    ) -> Shell<W> {
        let prover = match plan.prover {
            ProverChoice::None => ProverSlot::None,
            #[cfg(debug_assertions)]
            ProverChoice::Classifier => ProverSlot::Classifier(spawn_classifier(
                Box::new(crate::synthetic::SyntheticClassifier),
                events.clone(),
            )),
            ProverChoice::Isabelle(options) => ProverSlot::Waiting(options),
        };
        let (provider, link) = match google {
            Some(GoogleWorkers { provider, link }) => (Some(provider), Some(link)),
            #[cfg(debug_assertions)]
            None => (
                plan.practice
                    .as_ref()
                    .map(|calendar| spawn_provider(Box::new(calendar.provider()), events.clone())),
                None,
            ),
            #[cfg(not(debug_assertions))]
            None => (None, None),
        };
        #[cfg(debug_assertions)]
        let practice = plan.practice.is_some();
        Shell {
            stdout,
            events,
            prover,
            stale_work_dir: Some(plan.work_dir),
            provider,
            link,
            quitting: false,
            quit_supersede: None,
            #[cfg(debug_assertions)]
            agent: plan.agent,
            #[cfg(debug_assertions)]
            practice,
            #[cfg(debug_assertions)]
            practice_seeded: false,
            pending_health: None,
            pending_results: Vec::new(),
            pending_system_results: Vec::new(),
            handed: Vec::new(),
            prover_lost: false,
            last_turn_ms: 0,
            #[cfg(all(test, debug_assertions))]
            dropped: Vec::new(),
            #[cfg(unix)]
            listener_plan: plan.listener,
            #[cfg(unix)]
            listener: None,
            #[cfg(unix)]
            connections: HashMap::new(),
            #[cfg(unix)]
            closed: Vec::new(),
            #[cfg(unix)]
            pending_channel: None,
            #[cfg(unix)]
            accept_ended: false,
            #[cfg(all(test, unix, debug_assertions))]
            disconnects: Vec::new(),
        }
    }

    /// Writes stderr lines and frames, then routes the jobs. `Err` is the exit code (74 or 75).
    /// On unix it also hands the agent channel's frames, bound connections and closes to their
    /// writers; the disconnects of the connections it closed are fed by [`Shell::settle`].
    pub fn emit(&mut self, broker: &Broker, output: Output) -> Result<(), ExitCode> {
        for line in &output.stderr {
            eprintln!("fabric-broker: {line}");
        }
        for frame in output.owner {
            let written = self
                .stdout
                .write_all(frame.to_line().as_bytes())
                .and_then(|()| self.stdout.flush());
            if let Err(e) = written {
                eprintln!("fabric-broker: writing stdout failed, so the host is gone: {e}");
                return Err(ExitCode::from(EXIT_IO));
            }
        }
        if let Some(fault) = output.halt {
            eprintln!("fabric-broker: a write to the store failed, so this run is over: {fault}");
            return Err(ExitCode::from(EXIT_HALT));
        }
        #[cfg(unix)]
        self.deliver(output.agent, output.bound, output.close);
        self.route(broker, output.jobs);
        Ok(())
    }

    /// [`Shell::emit`], then the disconnect of each connection the shell closed in it, each
    /// fed to `broker` at `now_ms` with its output emitted the same way, until none is left
    /// (C.9.6). `Err` is the exit code (74 or 75).
    pub fn settle(
        &mut self,
        broker: &mut Broker,
        output: Output,
        now_ms: u64,
    ) -> Result<(), ExitCode> {
        self.emit(broker, output)?;
        #[cfg(unix)]
        while !self.closed.is_empty() {
            let connection = self.closed.remove(0);
            let Some(input) = self.closed_disconnect(broker, connection) else {
                continue;
            };
            let mut output = broker.handle(input, now_ms);
            self.agent_replies(&mut output, now_ms);
            self.emit(broker, output)?;
        }
        #[cfg(not(unix))]
        let _ = now_ms;
        Ok(())
    }

    /// The input of a reader or worker event: on unix an event of the agent channel through
    /// its connection's entry (`Shell::agent_input`), any other as [`input_of`] maps it.
    pub fn input(&mut self, broker: &Broker, event: Event) -> Option<Input> {
        #[cfg(unix)]
        if let Event::Agent(event) = event {
            return self.agent_input(broker, event);
        }
        #[cfg(not(unix))]
        let _ = broker;
        input_of(event)
    }

    /// The input of one event of the agent channel, through its connection's entry (R6-63).
    /// The opening makes the entry and gives no input. A line or an oversized line gives its
    /// input only while its connection has an entry, the shell has not acted on its close and
    /// the store is ready; otherwise it is dropped. The closing removes the entry, lowers the
    /// listener's counts once, and gives the disconnect when the core was told of the
    /// connection and its disconnect was not fed before. The end of the accept thread gives no
    /// input: it makes `bind_failed` pending once, and the turn that is then due at once feeds
    /// it at its start (R6-80).
    #[cfg(unix)]
    pub fn agent_input(&mut self, broker: &Broker, event: AgentEvent) -> Option<Input> {
        let ready = broker.store_ready();
        match event {
            AgentEvent::Opened { connection, writer } => {
                let closing = writer.is_none();
                self.connections.insert(
                    connection,
                    AgentConnection {
                        phase: Phase::Handshake,
                        writer,
                        told: false,
                        closing,
                        disconnect_fed: false,
                    },
                );
                None
            }
            AgentEvent::Line { connection, line } => {
                self.tell(ready, connection)?;
                Some(Input::Agent(AgentInput::Line { connection, line }))
            }
            AgentEvent::Oversized { connection } => {
                self.tell(ready, connection)?;
                Some(Input::Agent(AgentInput::Oversized { connection }))
            }
            AgentEvent::AcceptEnded => {
                self.accept_end();
                None
            }
            AgentEvent::Closed { connection } => {
                let entry = self.connections.remove(&connection)?;
                if let Some(listener) = &self.listener {
                    listener.counters().closed(entry.phase == Phase::Handshake);
                }
                if !(ready && entry.told && !entry.disconnect_fed) {
                    return None;
                }
                #[cfg(all(test, debug_assertions))]
                self.disconnects.push(connection);
                Some(Input::Agent(AgentInput::Disconnect { connection }))
            }
        }
    }

    /// Marks that the core is told of `connection` when its line may reach the core: it has an
    /// entry, the shell has not acted on its close, and the store is ready.
    #[cfg(unix)]
    fn tell(&mut self, ready: bool, connection: ConnectionId) -> Option<()> {
        let entry = self
            .connections
            .get_mut(&connection)
            .filter(|entry| ready && !entry.closing)?;
        entry.told = true;
        Some(())
    }

    /// `input` as it may reach the core once the steps before it in its turn are done: a line
    /// or an oversized line whose connection has no entry, or whose close the shell acted on in
    /// those steps, becomes a tick, so nothing of a connection reaches the core after its
    /// disconnect (R6-63).
    #[cfg(unix)]
    fn still_open(&self, input: Input) -> Input {
        let connection = match &input {
            Input::Agent(
                AgentInput::Line { connection, .. } | AgentInput::Oversized { connection },
            ) => *connection,
            _ => return input,
        };
        if self
            .connections
            .get(&connection)
            .is_some_and(|entry| !entry.closing)
        {
            input
        } else {
            Input::Tick
        }
    }

    /// The disconnect of a connection the shell closed, once: only when the core was told of
    /// it, its disconnect was not fed, and the store is ready.
    #[cfg(unix)]
    fn closed_disconnect(&mut self, broker: &Broker, connection: ConnectionId) -> Option<Input> {
        let entry = self
            .connections
            .get_mut(&connection)
            .filter(|entry| entry.told && !entry.disconnect_fed && broker.store_ready())?;
        entry.disconnect_fed = true;
        #[cfg(all(test, debug_assertions))]
        self.disconnects.push(connection);
        Some(Input::Agent(AgentInput::Disconnect { connection }))
    }

    /// The agent channel's part of one step's output, after the test for a halt (C.9.6), in
    /// this order. Each frame goes to its connection's writer; a frame the writer does not
    /// take shuts the connection down. Each bound connection leaves its handshake once, and its
    /// reader's deadline is lifted. Each connection the core closes gets its writer's close,
    /// after the frames queued before it. A connection the shell shuts down or closes waits
    /// for its disconnect in `closed`. A frame or a close for a connection with no entry, or
    /// whose close the shell already acted on, is dropped; the built-in agent's connection has
    /// none.
    #[cfg(unix)]
    fn deliver(
        &mut self,
        replies: Vec<AgentReply>,
        bound: Vec<ConnectionId>,
        close: Vec<ConnectionId>,
    ) {
        for reply in replies {
            let Some(entry) = self.connections.get_mut(&reply.connection) else {
                continue;
            };
            if entry.closing {
                continue;
            }
            let Some(writer) = &mut entry.writer else {
                continue;
            };
            if writer.send(reply.frame.to_line()).is_err() {
                writer.shutdown();
                entry.closing = true;
                self.closed.push(reply.connection);
            }
        }
        for connection in bound {
            let Some(entry) = self.connections.get_mut(&connection) else {
                continue;
            };
            if entry.phase == Phase::Handshake {
                entry.phase = Phase::Bound;
                if let Some(listener) = &self.listener {
                    listener.counters().left_handshake();
                }
                if let Some(writer) = &entry.writer {
                    writer.prove();
                }
            }
        }
        for connection in close {
            let Some(entry) = self.connections.get_mut(&connection) else {
                continue;
            };
            if entry.closing {
                continue;
            }
            entry.closing = true;
            if let Some(writer) = &mut entry.writer {
                writer.close();
            }
            self.closed.push(connection);
        }
    }

    /// The listener's state, then its refusals, each fed to `broker` at `now_ms` with its
    /// output settled. The state is fed when the bind's result is pending, or once when the
    /// accept thread ended (`bind_failed`, R6-59). The refusals counted since the last feed
    /// are fed as `Refused`, one input per cause (R6-64), and only while the store is ready.
    #[cfg(unix)]
    fn feed_channel(&mut self, broker: &mut Broker, now_ms: u64) -> Result<(), ExitCode> {
        self.accept_end();
        if let Some(state) = self.pending_channel.take() {
            let mut output = broker.handle(Input::AgentChannel(state), now_ms);
            self.agent_replies(&mut output, now_ms);
            self.settle(broker, output, now_ms)?;
        }
        self.feed_refusals(broker, now_ms)
    }

    /// Makes `bind_failed` the listener's pending state, once, when its accept thread ended
    /// (R6-59, R6-80). The pending state makes the next turn due at once, and that turn's start
    /// feeds it.
    #[cfg(unix)]
    fn accept_end(&mut self) {
        if self.accept_end_unfed() {
            self.accept_ended = true;
            self.pending_channel = Some(Err(AgentChannelProblem::BindFailed));
        }
    }

    /// Whether a listener exists whose accept thread ended and whose end the shell has not
    /// taken. While it holds, the next turn is due at once (R6-89), whether or not the
    /// accept thread's event arrived.
    #[cfg(unix)]
    fn accept_end_unfed(&self) -> bool {
        !self.accept_ended
            && self
                .listener
                .as_ref()
                .is_some_and(AgentListener::accept_ended)
    }

    /// The refusals the listener counted since the last feed, as one `Refused` for each cause
    /// with a count, only while the store is ready (R6-64).
    #[cfg(unix)]
    fn feed_refusals(&mut self, broker: &mut Broker, now_ms: u64) -> Result<(), ExitCode> {
        if !broker.store_ready() {
            return Ok(());
        }
        let refusals = self
            .listener
            .as_ref()
            .map(|listener| listener.counters().take_refusals())
            .unwrap_or_default();
        for (cause, count) in refusals {
            let mut output =
                broker.handle(Input::Agent(AgentInput::Refused { cause, count }), now_ms);
            self.agent_replies(&mut output, now_ms);
            self.settle(broker, output, now_ms)?;
        }
        Ok(())
    }

    /// Binds the agent channel's listener when the plan names one, once: at the first call
    /// that sees the store ready, never before (R6-47). Its result is fed at the next turn.
    #[cfg(unix)]
    fn bind(&mut self, broker: &Broker) {
        if !broker.store_ready() {
            return;
        }
        let Some(plan) = self.listener_plan.take() else {
            return;
        };
        let bound = crate::listener::listen(
            &plan.data_dir,
            plan.key_dir.as_deref(),
            self.events.clone(),
            &crate::listener::standard_error(),
        );
        self.pending_channel = Some(match bound {
            Ok(listener) => {
                self.listener = Some(listener);
                Ok(())
            }
            Err(problem) => Err(problem),
        });
    }

    /// Once `broker.store_ready()`: removes what a killed broker left in the prover's work
    /// directory, then starts the Isabelle worker. Hands `Prove` and `ProveSystem` jobs to the
    /// prover as they are, and the provider's orders (`Dispatch`, `Observe`, `Read`,
    /// `Reconcile`, `List`) to the provider, each stamped here with `Instant::now()`: the
    /// provider starts no order past the stamp plus `PROVIDER_CALL_MS`. The account link's jobs
    /// go to their workers in the order of `jobs` (R8-44, R8-73): `Connect` and `Forget` to the
    /// sign-in worker, `Supersede` and `Unlink` to the unlink worker. A `Supersede` routed
    /// while the quit is under way is the quit's: it goes with a channel of its own for its
    /// answer, which the stop waits for (R8-75 as R8-82 changed it). A shell with no link
    /// workers prints each one's fixed line and drops it, with no input for the core (R8-53,
    /// R8-74); so does a link worker whose thread ended, which a quit of a run whose workers are
    /// alive never meets, since the shell holds each queue until the stop, which takes the shell
    /// (R8-85). Then binds the agent channel's listener once, when the plan names one.
    pub fn route(&mut self, broker: &Broker, jobs: Vec<Job>) {
        if broker.store_ready()
            && let Some(work_dir) = self.stale_work_dir.take()
            && crate::prover::remove_work_dir(&work_dir).is_err()
        {
            eprintln!(
                "fabric-broker: the prover's work directory left by an earlier run could not be removed"
            );
        }
        if broker.store_ready()
            && matches!(self.prover, ProverSlot::Waiting(_))
            && let ProverSlot::Waiting(options) =
                std::mem::replace(&mut self.prover, ProverSlot::None)
        {
            self.prover = ProverSlot::Isabelle(spawn_isabelle(*options, self.events.clone()));
        }
        #[cfg(unix)]
        self.bind(broker);
        for job in jobs {
            let order = match ProviderOrder::of(job) {
                Ok(order) => order,
                Err(NotAnOrder::Prover(ProverJob::Agent(job))) => {
                    self.prove(*job);
                    continue;
                }
                Err(NotAnOrder::Prover(ProverJob::System(job))) => {
                    self.prove_system(*job);
                    continue;
                }
                Err(NotAnOrder::Link(job)) => {
                    match (&self.link, job) {
                        // The shell holds each worker's queue until the stop, which takes the
                        // shell, so a send fails only when the worker's thread ended during the
                        // run, and never at a quit of a run whose workers are alive. Such a job
                        // is dropped with the worker's line; the run goes on (R8-85).
                        (Some(link), LinkJob::SignIn(job)) => {
                            if link.sign_in.send(job).is_err() {
                                let line = SIGN_IN_STOPPED;
                                eprintln!("{line}");
                                #[cfg(all(test, debug_assertions))]
                                self.dropped.push(line);
                            }
                        }
                        (Some(link), LinkJob::Unlink(job)) => {
                            let job = match job {
                                UnlinkJob::Supersede(flow, None) if self.quitting => {
                                    let (answer, answered) = mpsc::channel();
                                    self.quit_supersede = Some(answered);
                                    UnlinkJob::Supersede(flow, Some(answer))
                                }
                                job => job,
                            };
                            if link.unlink.send(job).is_err() {
                                let line = UNLINK_STOPPED;
                                eprintln!("{line}");
                                #[cfg(all(test, debug_assertions))]
                                self.dropped.push(line);
                            }
                        }
                        // Nothing answers it, and no input is made up for the core (R8-53).
                        (None, job) => {
                            let line = job.unattached();
                            eprintln!("{line}");
                            #[cfg(all(test, debug_assertions))]
                            self.dropped.push(line);
                        }
                    }
                    continue;
                }
            };
            let until = Instant::now() + Duration::from_millis(PROVIDER_CALL_MS);
            match &self.provider {
                // The worker lives as long as the shell; a send fails only after it
                // panicked. The core's watchdog then ends the order's request (D.5).
                Some(provider) => {
                    let _ = provider.send(ProviderJob { order, until });
                }
                // The core's watchdog ends the request of an order dropped here (D.5).
                None => {
                    let line = order.unattached();
                    eprintln!("{line}");
                    #[cfg(all(test, debug_assertions))]
                    self.dropped.push(line);
                }
            }
        }
    }

    /// Hands one proof job to the prover. A job it cannot hand over is answered at once with
    /// `NOT_RUNNING`, so the request ends `undecided` in the next turn, not by its watchdog: when
    /// the Isabelle worker is lost, the classifier's channel is closed, or no prover runs
    /// (PW 2.2). Only the Isabelle worker's loss changes the status. The job goes as the core
    /// made it: its facts are the core's alone.
    fn prove(&mut self, job: ProofJob) {
        let (job_id, request_id, purpose) = (job.job_id, job.request_id.clone(), job.purpose);
        let mut lost = false;
        let handed = match &self.prover {
            // The worker lives as long as the shell; a send fails only after it panicked.
            #[cfg(debug_assertions)]
            ProverSlot::Classifier(classifier) => {
                classifier.send(ProverJob::Agent(Box::new(job))).is_ok()
            }
            ProverSlot::Isabelle(_) if self.prover_lost => false,
            ProverSlot::Isabelle(prover) => {
                if prover.prove(job) {
                    self.handed
                        .push(Handed::Agent(job_id, request_id.clone(), purpose));
                    true
                } else {
                    lost = true;
                    false
                }
            }
            ProverSlot::None | ProverSlot::Waiting(_) => {
                eprintln!(
                    "fabric-broker: a proof job came with no prover running; it ends undecided"
                );
                false
            }
        };
        if lost {
            self.lose();
        }
        if !handed {
            self.pending_results
                .push(map::answer(job_id, &request_id, purpose, map::NOT_RUNNING));
        }
    }

    /// Hands one system job to the prover. A job it cannot hand over is answered at once with a
    /// result with no report (`NOT_RUNNING`), in the same cases as [`Shell::prove`].
    fn prove_system(&mut self, job: SystemProofJob) {
        let job_id = job.job_id;
        let mut lost = false;
        let handed = match &self.prover {
            // The worker lives as long as the shell; a send fails only after it panicked.
            #[cfg(debug_assertions)]
            ProverSlot::Classifier(classifier) => {
                classifier.send(ProverJob::System(Box::new(job))).is_ok()
            }
            ProverSlot::Isabelle(_) if self.prover_lost => false,
            ProverSlot::Isabelle(prover) => {
                if prover.prove_system(job) {
                    self.handed.push(Handed::System(job_id));
                    true
                } else {
                    lost = true;
                    false
                }
            }
            ProverSlot::None | ProverSlot::Waiting(_) => {
                eprintln!(
                    "fabric-broker: a system proof job came with no prover running; it has no report"
                );
                false
            }
        };
        if lost {
            self.lose();
        }
        if !handed {
            self.pending_system_results
                .push(map::system_answer(job_id, map::NOT_RUNNING));
        }
    }

    /// Asks the Isabelle worker whether it is lost, then runs the overrun poll. Once the worker is
    /// lost the poll still runs, so its latch is set and the prover's due time clears, but its
    /// status is dropped and cannot replace `failed` (PW 2.2).
    fn watch_prover(&mut self, now_ms: u64) {
        let (lost, polled) = match &self.prover {
            ProverSlot::Isabelle(prover) => (prover.lost(), prover.poll(now_ms)),
            _ => (false, None),
        };
        if lost {
            self.lose();
        }
        if let Some(status) = polled
            && !self.prover_lost
        {
            self.pending_health = Some(status);
        }
    }

    /// At the first sign that the Isabelle worker is lost (a failed send, or
    /// [`IsabelleProver::lost`]), once: the status to feed becomes `failed`, and every job handed
    /// to the worker without a result is answered with `NOT_RUNNING` (PW 2.2).
    fn lose(&mut self) {
        if self.prover_lost {
            return;
        }
        self.prover_lost = true;
        self.pending_health = Some(ProverStatus::Unavailable(Some(ProverProblem::Failed)));
        for handed in self.handed.drain(..) {
            match handed {
                Handed::Agent(job_id, request_id, purpose) => self
                    .pending_results
                    .push(map::answer(job_id, &request_id, purpose, map::NOT_RUNNING)),
                Handed::System(job_id) => self
                    .pending_system_results
                    .push(map::system_answer(job_id, map::NOT_RUNNING)),
            }
        }
    }

    /// The start of a turn. A worker's result in hand leaves `handed` first, so a loss noticed in
    /// this turn never supersedes it with `NOT_RUNNING`; then `watch_prover` (PW 2.2).
    fn notice(&mut self, input: &Input, now_ms: u64) {
        self.last_turn_ms = now_ms;
        match input {
            Input::ProofDone(done) => self.handed.retain(|handed| match handed {
                Handed::Agent(job_id, request_id, purpose) => {
                    (*job_id, request_id, *purpose) != (done.job_id, &done.request_id, done.purpose)
                }
                Handed::System(_) => true,
            }),
            Input::SystemProofDone(done) => self
                .handed
                .retain(|handed| *handed != Handed::System(done.job_id)),
            _ => {}
        }
        self.watch_prover(now_ms);
    }

    /// One turn: `notice`; on unix the listener's pending state and its refusals; then
    /// `pending_health` if any (to the broker and the agent); each pending result; in a debug
    /// build the practice account's seed (`seed_practice`); the input (health also to the
    /// agent), the agent's replies; the practice account's seed again; the agent's tick. On
    /// unix an agent line whose connection those earlier steps closed is fed as a tick instead.
    /// Each step's output is settled ([`Shell::settle`]).
    ///
    /// The first seed comes after the listener's state, so on a start whose store is open the
    /// listener's health notice stays the run's first notice. The second comes after an owner
    /// frame that reopened the store and before the synthetic agent's tick, so the practice
    /// account is seeded with its own calendar name before the synthetic agent's seed, which
    /// then finds the account.
    ///
    /// Once the worker is lost, a status still queued from it is dropped and fed as a tick, so it
    /// cannot replace `failed` (PW 2.2).
    pub fn turn(&mut self, broker: &mut Broker, input: Input, now_ms: u64) -> Result<(), ExitCode> {
        self.notice(&input, now_ms);
        #[cfg(unix)]
        self.feed_channel(broker, now_ms)?;
        if let Some(status) = self.pending_health.take() {
            self.agent_health(status.health());
            let mut output = broker.handle(Input::ProverHealth(status), now_ms);
            self.agent_replies(&mut output, now_ms);
            self.settle(broker, output, now_ms)?;
        }
        for done in std::mem::take(&mut self.pending_results) {
            let mut output = broker.handle(Input::ProofDone(done), now_ms);
            self.agent_replies(&mut output, now_ms);
            self.settle(broker, output, now_ms)?;
        }
        for done in std::mem::take(&mut self.pending_system_results) {
            let mut output = broker.handle(Input::SystemProofDone(done), now_ms);
            self.agent_replies(&mut output, now_ms);
            self.settle(broker, output, now_ms)?;
        }
        #[cfg(debug_assertions)]
        self.seed_practice(broker, now_ms)?;
        let input = match input {
            Input::ProverHealth(_) if self.prover_lost => Input::Tick,
            input => input,
        };
        #[cfg(unix)]
        let input = self.still_open(input);
        if let Input::ProverHealth(status) = &input {
            self.agent_health(status.health());
        }
        let mut output = broker.handle(input, now_ms);
        self.agent_replies(&mut output, now_ms);
        self.settle(broker, output, now_ms)?;
        #[cfg(debug_assertions)]
        self.seed_practice(broker, now_ms)?;
        let output = self.agent_tick(broker, now_ms);
        self.settle(broker, output, now_ms)
    }

    /// In a practice run, the practice account's seed ([`crate::practice::seed`]) once in this
    /// process: when the account is not seeded here and the store is ready, `broker.seed` at
    /// `now_ms`, its output given to the agent and settled. `practice_seeded` is set only after
    /// that settle, which fails on a halt, so a seed that halted is never counted. A store
    /// that is unavailable is seeded in the turn whose owner frame reopens it. The core skips an
    /// account that exists, so a store seeded by an earlier run gets nothing written.
    #[cfg(debug_assertions)]
    fn seed_practice(&mut self, broker: &mut Broker, now_ms: u64) -> Result<(), ExitCode> {
        if !self.practice || self.practice_seeded || !broker.store_ready() {
            return Ok(());
        }
        let mut output = broker.seed(&crate::practice::seed(), now_ms);
        self.agent_replies(&mut output, now_ms);
        self.settle(broker, output, now_ms)?;
        self.practice_seeded = true;
        Ok(())
    }

    /// On unix the listener's refusals once more (R6-64); then, in a run with Google, the link's
    /// quit mark, so a `Connect` still queued on the sign-in worker starts no flow (D.8.1); then
    /// `broker.quit`, the agent's last replies, settled: the held answers go to their writers
    /// before their connections' closes (B.8.4), and the quit's `Supersede`, when the core
    /// hands one out, is routed after the frames (R8-75 as R8-82 changed it).
    pub fn quit(&mut self, broker: &mut Broker, now_ms: u64) -> Result<(), ExitCode> {
        #[cfg(unix)]
        self.feed_refusals(broker, now_ms)?;
        if let Some(link) = &self.link {
            link.quit.set();
        }
        self.quitting = true;
        let mut output = broker.quit(now_ms);
        self.agent_replies(&mut output, now_ms);
        self.settle(broker, output, now_ms)
    }

    /// `Some(0)` while a status, a result or the listener's state is pending, or while the
    /// listener's accept thread has ended and the shell has not fed that end (R6-89); else the
    /// earliest of the broker's, the agent's and the prover's due times, and, while a job is
    /// out with an Isabelle worker not known to be lost, the last turn's time plus
    /// [`LOSS_LOOK_MS`] (PW 2.2). All are raw wall clock times, as [`next_event`] reads them.
    #[must_use]
    pub fn next_due_ms(&self, broker: &Broker) -> Option<u64> {
        #[cfg(unix)]
        if self.pending_channel.is_some() || self.accept_end_unfed() {
            return Some(0);
        }
        if self.pending_health.is_some()
            || !self.pending_results.is_empty()
            || !self.pending_system_results.is_empty()
        {
            return Some(0);
        }
        let (prover, look) = match &self.prover {
            ProverSlot::Isabelle(prover) => (
                prover.next_due_ms(),
                (!self.prover_lost && !self.handed.is_empty())
                    .then(|| self.last_turn_ms.saturating_add(LOSS_LOOK_MS)),
            ),
            _ => (None, None),
        };
        [broker.next_due_ms(), self.agent_due_ms(), prover, look]
            .into_iter()
            .flatten()
            .min()
    }

    /// The frames written so far, for tests that write to a `Vec<u8>`.
    pub fn stdout_mut(&mut self) -> &mut W {
        &mut self.stdout
    }

    /// The stop, on a quit and after a fault alike (R6-61). In a run with Google it first sets
    /// the link's quit mark, on every path, so a `Connect` still queued on the sign-in worker
    /// opens no browser; that sends nothing and waits for nothing. On unix the agent channel
    /// ends next, within [`QUIT_WRITE_BOUND_MS`] from the start of the stop
    /// (`end_agent_channel`), while the events still queued wait; between the writers' closes
    /// and the wait for the writers it waits for the answer of the quit's `Supersede`, only
    /// when this quit routed one (`await_quit_supersede`). Off unix that wait is all there is
    /// of this part. The connections' entries are dropped then, so the broker's last
    /// descriptors of the agents' streams are closed before the Isabelle worker's stop begins
    /// (R6-84). Then the Isabelle worker stops within `QUIT_BOUND`, draining `events`
    /// meanwhile, so a worker blocked on the full channel can read its stop. False when the
    /// worker did not acknowledge in time; its work directory is then removed by this thread.
    /// True when no Isabelle worker runs. The other workers' queues close with the shell, and
    /// each worker ends after the jobs it holds. A sign-in that waits in its listener does not
    /// end so: on a quit, the quit's `Supersede` ends it, and the mark answers each `Connect`
    /// queued behind it without a flow. Whatever still runs when `main` returns ends with the
    /// process. `main` closes the store after.
    pub fn stop(self, events: &Receiver<Event>) -> bool {
        self.stop_waited(events).0
    }

    /// The stop ([`Shell::stop`]), and how its wait for the quit's `Supersede` ended.
    fn stop_waited(self, events: &Receiver<Event>) -> (bool, SupersedeWait) {
        if let Some(link) = &self.link {
            link.quit.set();
        }
        #[cfg(unix)]
        let deadline = after_ms(Instant::now(), QUIT_WRITE_BOUND_MS);
        let Shell {
            prover,
            events: sender,
            provider,
            quit_supersede,
            #[cfg(unix)]
            listener,
            #[cfg(unix)]
            connections,
            ..
        } = self;
        #[cfg(unix)]
        let mut waited = SupersedeWait::NoneRouted;
        #[cfg(unix)]
        let _ = end_agent_channel(listener.as_ref(), connections, deadline, || {
            waited = await_quit_supersede(quit_supersede.as_ref(), Some(deadline));
        });
        #[cfg(not(unix))]
        let waited = await_quit_supersede(quit_supersede.as_ref(), None);
        drop(provider);
        drop(sender);
        let stopped = match prover {
            ProverSlot::Isabelle(prover) => {
                let mut drain = || while events.try_recv().is_ok() {};
                prover.stop(QUIT_BOUND, &mut drain)
            }
            _ => true,
        };
        (stopped, waited)
    }

    /// Tells the synthetic agent the prover's health.
    fn agent_health(&mut self, health: ProverHealth) {
        #[cfg(debug_assertions)]
        if let Some(agent) = &mut self.agent {
            agent.set_prover_health(health);
        }
        #[cfg(not(debug_assertions))]
        let _ = health;
    }

    /// Hands the synthetic agent its replies at `now_ms`, the turn's time.
    fn agent_replies(&mut self, output: &mut Output, now_ms: u64) {
        #[cfg(debug_assertions)]
        if let Some(agent) = &mut self.agent {
            agent.take_replies(output, now_ms);
        }
        #[cfg(not(debug_assertions))]
        let _ = (output, now_ms);
    }

    /// The synthetic agent's due work.
    fn agent_tick(&mut self, broker: &mut Broker, now_ms: u64) -> Output {
        #[cfg(debug_assertions)]
        if let Some(agent) = &mut self.agent {
            return agent.tick(broker, now_ms);
        }
        let _ = (broker, now_ms);
        Output::default()
    }

    /// When the synthetic agent has something to do next.
    fn agent_due_ms(&self) -> Option<u64> {
        #[cfg(debug_assertions)]
        if let Some(agent) = &self.agent {
            return agent.next_due_ms();
        }
        None
    }
}

/// `instant` plus `ms` milliseconds, or `instant` itself when that cannot be told.
fn after_ms(instant: Instant, ms: u64) -> Instant {
    instant
        .checked_add(Duration::from_millis(ms))
        .unwrap_or(instant)
}

/// The stop's wait for the answer of the quit's `Supersede` (D.8.1; R8-75 as R8-82 changed
/// it). It returns how the wait ended. `NoneRouted` at once when `answer` is `None`: this quit
/// routed no `Supersede` to the unlink worker, as on a fault's path or in a run without Google.
/// Else it waits until the answer comes, the unlink worker is gone, or the earlier of
/// [`QUIT_SUPERSEDE_WAIT_MS`] from now and `deadline` passes: the stop's one deadline on unix,
/// none off unix, where the cap alone bounds it. It never waits for an `Unlink` in flight. A
/// worker that is blocked on a send to the main loop's channel when the quit comes, or busy
/// with a job ahead of the quit's (an `Unlink` with a revocation), takes the quit's job only
/// after; the wait then ends at its cap. That is accepted.
fn await_quit_supersede(answer: Option<&Receiver<()>>, deadline: Option<Instant>) -> SupersedeWait {
    let Some(answer) = answer else {
        return SupersedeWait::NoneRouted;
    };
    let cap = after_ms(Instant::now(), QUIT_SUPERSEDE_WAIT_MS);
    let until = deadline.map_or(cap, |deadline| deadline.min(cap));
    match answer.recv_timeout(until.saturating_duration_since(Instant::now())) {
        Ok(()) => SupersedeWait::Answered,
        Err(RecvTimeoutError::Disconnected) => SupersedeWait::Dropped,
        Err(RecvTimeoutError::Timeout) => SupersedeWait::Ended,
    }
}

/// How the stop's wait for the answer of the quit's `Supersede` ended
/// ([`await_quit_supersede`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SupersedeWait {
    /// This quit routed no `Supersede`: nothing was waited for.
    NoneRouted,
    /// The answer came.
    Answered,
    /// The job was dropped without an answer: its channel is disconnected.
    Dropped,
    /// The earlier of the cap and the deadline passed with no answer.
    Ended,
}

/// Ends the agent channel at a stop (R6-61, R6-72), in these steps, no wait past `deadline`,
/// which the stop takes once when it begins. Whether every writer ended before the deadline.
///
/// 1. the accept thread refuses every new stream, with no count;
/// 2. every writer is sent its close, after the frames it holds, and its sender is dropped;
///    from here every close is sent;
/// 3. `between` runs: the stop's wait for the quit's `Supersede` (`await_quit_supersede`);
/// 4. the writers are awaited, together, until `deadline`;
/// 5. the writers still running are shut down;
/// 6. the socket file is removed if it is still this user's socket.
///
/// The entries stay, with their writers, until the caller drops them; the stop drops them at
/// once after these steps, before the rule checker's stop ([`end_agent_channel`]).
#[cfg(unix)]
fn stop_agent_channel(
    listener: Option<&AgentListener>,
    connections: &mut HashMap<ConnectionId, AgentConnection>,
    deadline: Instant,
    between: impl FnOnce(),
) -> bool {
    if let Some(listener) = listener {
        listener.stop_accepting();
    }
    close_writers(connections);
    between();
    let ended = await_writers(connections, deadline);
    shut_down_writers(connections);
    if let Some(listener) = listener {
        let _ = listener.remove_socket();
    }
    ended
}

/// The agent channel's steps at a stop ([`stop_agent_channel`]), and then the drop of every
/// connection's entry, with its writer's descriptor of the stream (R6-78 (c), R6-84): once
/// the listener's reader and writer threads have let go too, a peer that waits in a read sees
/// the end, without waiting for the rule checker's stop. `between` runs between the writers'
/// closes and the wait for them. Whether every writer ended before `deadline`.
#[cfg(unix)]
fn end_agent_channel(
    listener: Option<&AgentListener>,
    mut connections: HashMap<ConnectionId, AgentConnection>,
    deadline: Instant,
    between: impl FnOnce(),
) -> bool {
    let ended = stop_agent_channel(listener, &mut connections, deadline, between);
    drop(connections);
    ended
}

/// Sends every writer its close, which drops its sender. A writer already closed or shut down
/// is left as it is.
#[cfg(unix)]
fn close_writers(connections: &mut HashMap<ConnectionId, AgentConnection>) {
    for entry in connections.values_mut() {
        entry.closing = true;
        if let Some(writer) = &mut entry.writer {
            writer.close();
        }
    }
}

/// Waits until every writer has ended or `deadline` passed. Whether every writer ended.
#[cfg(unix)]
fn await_writers(connections: &HashMap<ConnectionId, AgentConnection>, deadline: Instant) -> bool {
    loop {
        if connections
            .values()
            .all(|entry| entry.writer.as_ref().is_none_or(AgentWriter::is_finished))
        {
            return true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        thread::sleep(left.min(Duration::from_millis(WRITER_LOOK_MS)));
    }
}

/// Shuts down the connection of every writer that has not ended; what it still holds is not
/// written.
#[cfg(unix)]
fn shut_down_writers(connections: &mut HashMap<ConnectionId, AgentConnection>) {
    for entry in connections.values_mut() {
        if let Some(writer) = &mut entry.writer
            && !writer.is_finished()
        {
            writer.shutdown();
        }
    }
}

/// Spawns the Isabelle worker, whose events go to the main loop's channel.
fn spawn_isabelle(options: ProverOptions, events: SyncSender<Event>) -> IsabelleProver {
    IsabelleProver::spawn(
        options,
        Box::new(move |event| {
            let event = match event {
                ProverEvent::Done(done) => Event::Proof(done),
                ProverEvent::SystemDone(done) => Event::SystemProof(done),
                ProverEvent::Health(status) => Event::Health(status),
            };
            events.send(event).is_ok()
        }),
    )
}

/// Runs the synthetic classifier on its own thread. Jobs go to it over an unbounded channel, so
/// the main loop never waits for the worker; the worker may wait on the bounded result channel
/// until the main loop drains it, which cannot deadlock.
#[cfg(debug_assertions)]
fn spawn_classifier(mut prover: Box<dyn Prover>, events: SyncSender<Event>) -> Sender<ProverJob> {
    let (jobs, received) = mpsc::channel::<ProverJob>();
    thread::spawn(move || {
        for job in received {
            let event = match job {
                ProverJob::Agent(job) => Event::Proof(Box::new(prover.prove(&job))),
                ProverJob::System(job) => Event::SystemProof(Box::new(prover.prove_system(&job))),
            };
            if events.send(event).is_err() {
                return;
            }
        }
    });
    jobs
}

/// One order for the provider worker: a job of the core that the provider carries out.
enum ProviderOrder {
    /// An attempt.
    Dispatch(DispatchOrder),
    /// An observation of one event.
    Observe(ObserveOrder),
    /// A read of the calendars an action names.
    Read(ReadOrder),
    /// A read back of one changed event.
    Reconcile(ReconcileOrder),
    /// A list of one account's calendars.
    List(ListOrder),
}

/// A job of the core that is not the provider's order.
enum NotAnOrder {
    /// A proof job or a system proof job, for the prover.
    Prover(ProverJob),
    /// A job of the account link, for its workers.
    Link(LinkJob),
}

/// A job of the account link (R8-73).
enum LinkJob {
    /// For the sign-in worker.
    SignIn(SignInJob),
    /// For the unlink worker.
    Unlink(UnlinkJob),
}

impl LinkJob {
    /// The fixed stderr line for this kind of job when the shell has no link workers (R8-53).
    fn unattached(&self) -> &'static str {
        match self {
            LinkJob::SignIn(SignInJob::Connect(_)) => {
                "fabric-broker: a sign-in came with no account link attached; it is not carried out"
            }
            LinkJob::Unlink(UnlinkJob::Supersede(..)) => {
                "fabric-broker: a supersede came with no account link attached; it is not carried out"
            }
            LinkJob::SignIn(SignInJob::Forget(_)) => {
                "fabric-broker: a forget came with no account link attached; it is not carried out"
            }
            LinkJob::Unlink(UnlinkJob::Unlink(_)) => {
                "fabric-broker: an unlink came with no account link attached; it is not carried out"
            }
        }
    }
}

/// One job of the sign-in worker.
enum SignInJob {
    /// A sign-in, answered by its outcome.
    Connect(ConnectOrder),
    /// A forget of the account's tokens, which has no answer.
    Forget(Id),
}

/// One job of the unlink worker.
enum UnlinkJob {
    /// A supersede of one sign-in, answered `Superseded` on the main loop's channel; the
    /// quit's carries the sender of a channel of its own, and is answered only there.
    Supersede(FlowName, Option<Sender<()>>),
    /// An unlink, answered `Unlinked`.
    Unlink(UnlinkOrder),
}

impl ProviderOrder {
    /// The provider's order `job` carries; a proof job or a system proof job comes back as a
    /// job for the prover, and a job of the account link as a job for its workers.
    fn of(job: Job) -> Result<ProviderOrder, NotAnOrder> {
        match job {
            Job::Prove(job) => Err(NotAnOrder::Prover(ProverJob::Agent(Box::new(job)))),
            Job::ProveSystem(job) => Err(NotAnOrder::Prover(ProverJob::System(Box::new(job)))),
            Job::Dispatch(order) => Ok(ProviderOrder::Dispatch(order)),
            Job::Observe(order) => Ok(ProviderOrder::Observe(order)),
            Job::Read(order) => Ok(ProviderOrder::Read(order)),
            Job::Reconcile(order) => Ok(ProviderOrder::Reconcile(order)),
            Job::List(order) => Ok(ProviderOrder::List(order)),
            Job::Connect(order) => {
                Err(NotAnOrder::Link(LinkJob::SignIn(SignInJob::Connect(order))))
            }
            Job::Supersede(flow) => Err(NotAnOrder::Link(LinkJob::Unlink(UnlinkJob::Supersede(
                flow, None,
            )))),
            Job::Forget(account_id) => Err(NotAnOrder::Link(LinkJob::SignIn(SignInJob::Forget(
                account_id,
            )))),
            Job::Unlink(order) => Err(NotAnOrder::Link(LinkJob::Unlink(UnlinkJob::Unlink(order)))),
        }
    }

    /// The fixed stderr line for this kind of order when no provider is attached.
    fn unattached(&self) -> &'static str {
        match self {
            ProviderOrder::Dispatch(_) => {
                "fabric-broker: a dispatch came with no provider attached; it is not carried out"
            }
            ProviderOrder::Observe(_) => {
                "fabric-broker: an observe order came with no provider attached; it is not carried out"
            }
            ProviderOrder::Read(_) => {
                "fabric-broker: a read order came with no provider attached; it is not carried out"
            }
            ProviderOrder::Reconcile(_) => {
                "fabric-broker: a reconcile order came with no provider attached; it is not carried out"
            }
            ProviderOrder::List(_) => {
                "fabric-broker: a list order came with no provider attached; it is not carried out"
            }
        }
    }
}

/// One order for the provider worker, with the bound `route` stamped on it.
struct ProviderJob {
    /// The order.
    order: ProviderOrder,
    /// The stamp `route` took when the order left `Output.jobs`, plus `PROVIDER_CALL_MS`.
    until: Instant,
}

/// Runs `provider` on its own thread, the same way: jobs over an unbounded channel, results
/// on the main loop's bounded one. The practice provider's worker, so debug builds only.
#[cfg(debug_assertions)]
fn spawn_provider(provider: Box<dyn Provider>, events: SyncSender<Event>) -> Sender<ProviderJob> {
    let (jobs, received) = mpsc::channel::<ProviderJob>();
    thread::spawn(move || provide(provider, &received, &events));
    jobs
}

/// The provider worker's loop: each job carried out in its order, its answer sent on the main
/// loop's channel; it returns when the queue closes or the main loop is gone.
fn provide(
    mut provider: Box<dyn Provider>,
    received: &Receiver<ProviderJob>,
    events: &SyncSender<Event>,
) {
    for job in received {
        if events
            .send(carry_out(provider.as_mut(), &job.order, job.until))
            .is_err()
        {
            return;
        }
    }
}

/// The provider worker's work for one job: the answer of the provider's method for the kind of
/// `order` under `until`, as the main loop's event. Right after the answer, the provider builds
/// its view of the event in two cases only: an `Applied` that is not confirmed and returned an
/// event, and a `Found` that does not match the approval of a create (R5-55). A confirmed
/// `Applied` ignores a stray returned event, so it asks for no view (R5-53).
fn carry_out(provider: &mut dyn Provider, order: &ProviderOrder, until: Instant) -> Event {
    match order {
        ProviderOrder::Dispatch(order) => {
            let done = provider.dispatch(order, until);
            let view = match &done.report {
                AttemptReport::Applied {
                    confirmed: false,
                    returned: Some(returned),
                    ..
                } => provider.view(&order.target, &returned.raw).map(Box::new),
                _ => None,
            };
            Event::Attempt(Box::new(done), view)
        }
        ProviderOrder::Observe(order) => Event::Observed(Box::new(provider.observe(order, until))),
        ProviderOrder::Read(order) => Event::Read(Box::new(provider.read(order, until))),
        ProviderOrder::Reconcile(order) => {
            let done = provider.reconcile(order, until);
            let view = match &done.read_back {
                ReadBack::Found {
                    matches_approved: false,
                    evidence,
                    ..
                } if order.action.tool() == ToolName::ProposeCreate => {
                    provider.view(&order.target, evidence).map(Box::new)
                }
                _ => None,
            };
            Event::Reconciled(Box::new(done), view)
        }
        ProviderOrder::List(order) => Event::Listed(Box::new(provider.list(order, until))),
    }
}

/// The three workers of a run with Google, running (R8-73, R8-84): the provider worker over the
/// Google provider, the sign-in worker and the unlink worker. Main starts them before the store
/// opens, and [`Plan::attachments_with`] attaches Google only with them; the shell then takes
/// them ([`Shell::with_google`]). Each ends when its queue closes, after the job it is on.
pub struct GoogleWorkers {
    /// The provider worker's queue.
    provider: Sender<ProviderJob>,
    /// The account link's workers.
    link: LinkWorkers,
}

impl GoogleWorkers {
    /// Starts the three workers over `google`, whose answers go on `events`, each on a thread
    /// of its own made by `thread::Builder`.
    ///
    /// # Errors
    ///
    /// The stderr line of the first worker whose thread could not be started. The workers
    /// started before it end then, since their queues close; main refuses the start (R8-84).
    pub fn start(
        google: Google,
        events: &SyncSender<Event>,
    ) -> Result<GoogleWorkers, &'static str> {
        let Google {
            provider,
            sign_in,
            unlink,
            quit,
        } = google;
        let provider = start_provider(Box::new(provider), events.clone()).map_err(|_| {
            "fabric-broker: the Google provider's worker could not be started, so this run does not start"
        })?;
        let sign_in = start_sign_in(Box::new(sign_in), events.clone()).map_err(|_| {
            "fabric-broker: the sign-in worker could not be started, so this run does not start"
        })?;
        let unlink = start_unlink(Box::new(unlink), events.clone()).map_err(
            |_| "fabric-broker: the unlink worker could not be started, so this run does not start",
        )?;
        Ok(GoogleWorkers {
            provider,
            link: LinkWorkers {
                sign_in,
                unlink,
                quit,
            },
        })
    }
}

/// The stderr line of a job the sign-in worker cannot take, its thread having ended during the
/// run: the job is not carried out (R8-85).
const SIGN_IN_STOPPED: &str =
    "fabric-broker: the sign-in worker has stopped; a job sent to it is not carried out";

/// The stderr line of a job the unlink worker cannot take, its thread having ended during the
/// run: the job is not carried out (R8-85).
const UNLINK_STOPPED: &str =
    "fabric-broker: the unlink worker has stopped; a job sent to it is not carried out";

/// The account link's workers of a run with Google (R8-73).
struct LinkWorkers {
    /// The sign-in worker's queue.
    sign_in: Sender<SignInJob>,
    /// The unlink worker's queue.
    unlink: Sender<UnlinkJob>,
    /// The link's quit mark, taken before the sign-in handle moved to its thread (R8-72);
    /// [`Shell::quit`] and [`Shell::stop`] set it.
    quit: fabric_google_calendar::QuitMark,
}

/// Starts the provider worker over `provider` on a thread of its own made by `thread::Builder`,
/// running [`provide`]; `Err` when the thread cannot be started.
fn start_provider(
    provider: Box<dyn Provider>,
    events: SyncSender<Event>,
) -> std::io::Result<Sender<ProviderJob>> {
    let (jobs, received) = mpsc::channel::<ProviderJob>();
    thread::Builder::new()
        .name("fabric-provider".to_owned())
        .spawn(move || provide(provider, &received, &events))?;
    Ok(jobs)
}

/// Starts the sign-in handle `link` on one thread with one queue (R8-44, R8-73): it takes each
/// job in the order `route` sent it and runs it to its end; the outcome of a `Connect` goes on
/// the main loop's channel with a blocking send before the next job is taken, and the channel
/// and the main loop keep that order into the core. A `Forget` has no answer. `Err` when the
/// thread cannot be started.
fn start_sign_in(
    mut link: Box<dyn AccountLink>,
    events: SyncSender<Event>,
) -> std::io::Result<Sender<SignInJob>> {
    let (jobs, received) = mpsc::channel::<SignInJob>();
    thread::Builder::new()
        .name("fabric-sign-in".to_owned())
        .spawn(move || {
            for job in received {
                match job {
                    SignInJob::Connect(order) => {
                        let outcome = link.connect(&order);
                        if events.send(Event::Connected(Box::new(outcome))).is_err() {
                            return;
                        }
                    }
                    SignInJob::Forget(account_id) => link.forget(&account_id),
                }
            }
        })?;
    Ok(jobs)
}

/// Starts the unlink handle `link` on one thread (R8-73). A `Supersede` supersedes its sign-in
/// and is answered `Superseded`; the quit's is answered only on its own channel, to the stop,
/// never on the main loop's (R8-75 as R8-82 changed it). An `Unlink` supersedes first when the
/// order names a generation, then unlinks with the order's `revoke`, and is answered
/// `Unlinked` with the order's id and account, and the revocation's outcome only when the order
/// asked for one; the supersede inside it has no answer of its own. Every answer on the main
/// loop's channel is a blocking send, so an `Unlinked` is never dropped. `Err` when the thread
/// cannot be started.
fn start_unlink(
    mut link: Box<dyn AccountLink>,
    events: SyncSender<Event>,
) -> std::io::Result<Sender<UnlinkJob>> {
    let (jobs, received) = mpsc::channel::<UnlinkJob>();
    thread::Builder::new()
        .name("fabric-unlink".to_owned())
        .spawn(move || {
            for job in received {
                let event = match job {
                    UnlinkJob::Supersede(flow, quit) => {
                        let ended = link.supersede(&flow.account_id, flow.generation);
                        if let Some(answer) = quit {
                            // The stop may have stopped waiting; the core is stopped.
                            let _ = answer.send(());
                            continue;
                        }
                        Event::Superseded(Box::new(flow), ended)
                    }
                    UnlinkJob::Unlink(order) => {
                        if let Some(generation) = order.supersede {
                            let _ = link.supersede(&order.account_id, generation);
                        }
                        let outcome = link
                            .unlink(&order.account_id, order.revoke)
                            .filter(|_| order.revoke);
                        Event::Unlinked(order.unlink_id, Box::new(order.account_id), outcome)
                    }
                };
                if events.send(event).is_err() {
                    return;
                }
            }
        })?;
    Ok(jobs)
}

#[cfg(test)]
mod tests {
    //! The shell without Isabelle: no test here starts a gate that could prove. The stores these
    //! tests open use the test key in a temporary directory; none touches the Keychain.

    use super::*;
    use crate::config::IsabelleSettings;
    #[cfg(debug_assertions)]
    use fabric_broker_core::ports::ProverKind;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    /// A fresh directory under the system's temporary directory, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> TempDir {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "fabric-broker-shell-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn data(&self) -> PathBuf {
            self.0.join("data")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Isabelle paths under `root` that hold nothing: a worker started with them fails at once.
    fn nowhere(root: &Path) -> IsabelleSettings {
        IsabelleSettings {
            isabelle_home: root.join("no-isabelle"),
            user_home: root.join("no-user-home"),
            rules_dir: root.join("no-rules"),
        }
    }

    /// The key source of a configuration this build can hold.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    fn key() -> KeySource {
        #[cfg(debug_assertions)]
        return KeySource::Test;
        #[cfg(not(debug_assertions))]
        return KeySource::Keychain;
    }

    #[cfg(any(debug_assertions, target_os = "macos"))]
    fn config(
        data_dir: &Path,
        synthetic_agent: bool,
        isabelle: Option<IsabelleSettings>,
    ) -> Config {
        Config {
            data_dir: data_dir.to_path_buf(),
            key_source: key(),
            synthetic_agent,
            isabelle,
            installation: crate::config::Installation::NotAsked,
            google: None,
        }
    }

    /// e05 (rewrites PW sh01): each configuration attaches what the table of `Plan::of` says,
    /// rows 1 to 5 of E.1.2: the prover, the provider, the script and the build label. Row 4
    /// (the test key and Isabelle, no synthetic agent) attaches the practice calendar and no
    /// script; rows 4 and 5 differ in their labels. Row 3 needs a Keychain key source, which
    /// only macOS has. Only plans are built here; no store is opened and no worker starts.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn the_plan_of_each_configuration_is_the_table_of_plan_of() {
        let dir = TempDir::new("plan");
        let isabelle = Some(nowhere(&dir.0));
        let version = env!("CARGO_PKG_VERSION");

        // Row 1.
        let bare = config(&dir.data(), false, None);
        let plan = Plan::of(&bare, 0);
        assert!(matches!(plan.prover, ProverChoice::None));
        let attachments = plan.attachments();
        assert_eq!(attachments.prover, None);
        assert_eq!(attachments.provider, None);
        assert_eq!(build_label(&bare), format!("{version} CD-W04"));

        // Row 3: in a release build `config` has the Keychain; in a debug build both Keychain
        // values are given by hand.
        #[cfg(target_os = "macos")]
        {
            #[cfg(debug_assertions)]
            let sources = [KeySource::Keychain, KeySource::KeychainDebug];
            #[cfg(not(debug_assertions))]
            let sources = [KeySource::Keychain];
            for source in sources {
                let proved = Config {
                    key_source: source,
                    ..config(&dir.data(), false, isabelle.clone())
                };
                let plan = Plan::of(&proved, 0);
                match &plan.prover {
                    ProverChoice::Isabelle(options) => {
                        assert_eq!(options.gate.work_dir, dir.data().join("prover"));
                        assert_eq!(options.restart_waits, crate::prover::RESTART_WAITS.to_vec());
                    }
                    _ => panic!("not Isabelle with {source:?}"),
                }
                #[cfg(debug_assertions)]
                assert!(
                    plan.practice.is_none() && plan.agent.is_none(),
                    "{source:?}"
                );
                let attachments = plan.attachments();
                assert_eq!(attachments.prover, Some(IsabelleProver::identity()));
                assert_eq!(IsabelleProver::identity().health, ProverStatus::Starting);
                assert_eq!(attachments.provider, None, "{source:?}");
                assert_eq!(build_label(&proved), format!("{version} CD-W04"));
            }
        }

        #[cfg(debug_assertions)]
        {
            // Row 2.
            let synthetic = config(&dir.data(), true, None);
            let plan = Plan::of(&synthetic, 0);
            assert!(matches!(plan.prover, ProverChoice::Classifier));
            assert!(plan.practice.is_none());
            assert!(plan.agent.is_some());
            let attachments = plan.attachments();
            let prover = attachments.prover.expect("the classifier");
            assert_eq!(
                (prover.kind, prover.health),
                (
                    ProverKind::Synthetic,
                    ProverStatus::Unavailable(Some(ProverProblem::NotConfigured))
                )
            );
            assert_eq!(attachments.provider, None);
            assert_eq!(
                build_label(&synthetic),
                format!("{version} CD-W04 synthetic")
            );

            // Row 4: the test key and Isabelle, no synthetic agent.
            let practice = config(&dir.data(), false, isabelle.clone());
            assert_eq!(practice.key_source, KeySource::Test);
            let plan = Plan::of(&practice, 0);
            match &plan.prover {
                ProverChoice::Isabelle(options) => {
                    assert_eq!(options.gate.work_dir, dir.data().join("prover"));
                    assert_eq!(options.restart_waits, crate::prover::RESTART_WAITS.to_vec());
                }
                _ => panic!("not Isabelle"),
            }
            assert!(plan.practice.is_some());
            assert!(plan.agent.is_none(), "row 4 has no script");
            let attachments = plan.attachments();
            assert_eq!(attachments.prover, Some(IsabelleProver::identity()));
            assert_eq!(attachments.provider, Some(ProviderKind::Practice));
            assert_eq!(build_label(&practice), format!("{version} CD-W04 practice"));

            // Row 5: the same with the synthetic agent.
            let both = config(&dir.data(), true, isabelle);
            let plan = Plan::of(&both, 0);
            assert!(matches!(plan.prover, ProverChoice::Isabelle(_)));
            assert!(plan.practice.is_some());
            assert!(plan.agent.is_some());
            let attachments = plan.attachments();
            assert_eq!(attachments.prover, Some(IsabelleProver::identity()));
            assert_eq!(attachments.provider, Some(ProviderKind::Practice));
            assert_eq!(
                build_label(&both),
                format!("{version} CD-W04 synthetic practice")
            );
        }
        assert!(!dir.data().exists(), "a plan made the data directory");
    }

    /// e03 and e02's guards in this crate (R6-110): in a release build on macOS a configuration
    /// with the Keychain, the synthetic agent and Isabelle, which the rules never build, has a
    /// build label with no `practice` and attaches no provider. Its prover is matched over every
    /// kind a release build has, and its plan is rebuilt by a literal with no practice member:
    /// both stop compiling when a debug-only kind or member reaches a release build. Only a
    /// plan is built; nothing opens a store.
    #[cfg(all(not(debug_assertions), target_os = "macos"))]
    #[test]
    fn a_release_label_never_says_practice() {
        let dir = TempDir::new("release-label");
        let by_hand = Config {
            key_source: KeySource::Keychain,
            ..config(&dir.data(), true, Some(nowhere(&dir.0)))
        };
        let label = build_label(&by_hand);
        assert!(!label.contains("practice"), "{label}");
        let plan = Plan::of(&by_hand, 0);
        assert_eq!(plan.attachments().provider, None);
        let Plan {
            prover,
            work_dir,
            listener,
        } = plan;
        match &prover {
            ProverChoice::None => panic!("Isabelle is configured"),
            ProverChoice::Isabelle(_) => {}
        }
        let rebuilt = Plan {
            prover,
            work_dir,
            listener,
        };
        assert_eq!(rebuilt.attachments().provider, None);
        assert!(!dir.data().exists(), "a plan made the data directory");
    }

    /// R6-56, C.9.1: the executable's plan names the listener on unix, in a debug and in a
    /// release build: the data directory, and the bridge's key directory only in a debug build
    /// with the test key. Only plans are built here; nothing binds. A release build on Linux
    /// has no key source, so no configuration can be made there: its plan is checked by
    /// reading `listener_plan` and by CI's release lint, not by this test.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn the_plan_names_the_listener_on_unix_in_every_build() {
        let dir = TempDir::new("listener-plan");
        let plan = Plan::of(&config(&dir.data(), false, None), 0);
        #[cfg(unix)]
        {
            let listener = plan.listener.expect("a listener on unix");
            assert_eq!(listener.data_dir, dir.data());
            let key_dir = cfg!(debug_assertions).then(|| dir.data().join("bridge-keys"));
            assert_eq!(listener.key_dir, key_dir);
        }
        #[cfg(not(unix))]
        assert!(plan.listener.is_none());
        #[cfg(all(target_os = "macos", debug_assertions))]
        {
            let mut keychain = config(&dir.data(), false, None);
            keychain.key_source = KeySource::KeychainDebug;
            let listener = Plan::of(&keychain, 0).listener.expect("a listener");
            assert_eq!(listener.data_dir, dir.data());
            assert_eq!(listener.key_dir, None);
        }
        assert!(!dir.data().exists(), "a plan made the data directory");
    }

    /// The plan of `config` with no listener: the tests that use it are not about the agent
    /// channel, so they bind nothing on any system (R6-56).
    #[cfg(debug_assertions)]
    fn plan_of(config: &Config, now_ms: u64) -> Plan {
        Plan {
            listener: None,
            ..Plan::of(config, now_ms)
        }
    }

    /// A broker on `config`'s store, started now.
    #[cfg(debug_assertions)]
    fn start(config: &Config, plan: &Plan) -> (Broker, Output) {
        Broker::start(
            opener(config),
            fabric_broker_core::Settings::cd_w04(build_label(config)),
            plan.attachments(),
            Box::new(|_, _| None),
            now_ms(),
        )
        .unwrap_or_else(|e| panic!("the broker starts: {e}"))
    }

    /// PW sh02: while another holder keeps the store, the broker runs in the unavailable mode and
    /// the Isabelle worker never starts, so it never touches `<data_dir>/prover`. Its
    /// configuration, the test key and Isabelle without the synthetic agent, is a practice run
    /// (row 4 of E.1.2) whose store is held, so nothing is seeded.
    #[cfg(debug_assertions)]
    #[test]
    fn the_isabelle_worker_does_not_start_while_the_store_is_in_use() {
        let dir = TempDir::new("in-use");
        let config = config(&dir.data(), false, Some(nowhere(&dir.0)));
        let held = (opener(&config))(0).expect("the test holds the store");
        let plan = plan_of(&config, now_ms());
        let (mut broker, started) = start(&config, &plan);
        assert!(!broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.emit(&broker, started).unwrap();
        shell.turn(&mut broker, Input::Tick, now_ms()).unwrap();
        thread::sleep(Duration::from_millis(200));
        assert!(matches!(shell.prover, ProverSlot::Waiting(_)));
        assert!(!dir.data().join("prover").exists());
        assert!(shell.stop(&events));
        assert!(!dir.data().join("prover").exists());
        drop(held);
    }

    /// PW sh05: a check theory a killed broker left in `<data_dir>/prover` is
    /// removed once the store is open, also in a run with no prover; while another holder keeps
    /// the store, it is left alone.
    #[cfg(debug_assertions)]
    #[test]
    fn a_left_check_theory_goes_once_the_store_is_open_in_every_configuration() {
        let dir = TempDir::new("left-check");
        let config = config(&dir.data(), false, None);
        let plant = || {
            let work_dir = dir.data().join("prover");
            std::fs::create_dir_all(&work_dir).unwrap();
            let left = work_dir.join("Check_000001.thy");
            std::fs::write(&left, "left by a killed broker").unwrap();
            left
        };
        drop((opener(&config))(0).expect("the store is created"));
        let left = plant();

        let held = (opener(&config))(0).expect("the test holds the store");
        let plan = plan_of(&config, now_ms());
        assert!(matches!(plan.prover, ProverChoice::None));
        let (broker, started) = start(&config, &plan);
        assert!(!broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.emit(&broker, started).unwrap();
        assert!(
            left.exists(),
            "removed while another holder keeps the store"
        );
        assert!(shell.stop(&events));
        drop(broker);
        drop(held);

        let plan = plan_of(&config, now_ms());
        let (broker, started) = start(&config, &plan);
        assert!(broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.emit(&broker, started).unwrap();
        assert!(
            !dir.data().join("prover").exists(),
            "the left check theory stays"
        );
        assert!(shell.stop(&events));
    }

    /// One owner frame through `turn`; its response's result.
    #[cfg(debug_assertions)]
    fn owner(
        shell: &mut Shell<Vec<u8>>,
        broker: &mut Broker,
        id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> serde_json::Value {
        owner_at(shell, broker, id, method, params, now_ms())
    }

    /// One owner frame through `turn` at `now_ms`; its response's result.
    #[cfg(debug_assertions)]
    fn owner_at(
        shell: &mut Shell<Vec<u8>>,
        broker: &mut Broker,
        id: &str,
        method: &str,
        params: serde_json::Value,
        now_ms: u64,
    ) -> serde_json::Value {
        let line = fabric_desktop_contracts::canonical(&serde_json::json!({
            "protocol": "fabric-desktop/1", "id": id, "method": method, "params": params
        }));
        shell
            .turn(broker, Input::OwnerLine(line.into_bytes()), now_ms)
            .unwrap();
        let response = shell
            .stdout_mut()
            .split(|b| *b == b'\n')
            .filter_map(|l| serde_json::from_slice::<serde_json::Value>(l).ok())
            .find(|v| v["id"] == serde_json::json!(id))
            .unwrap_or_else(|| panic!("no response to {method}"));
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    /// The refusal the broker sends a call that would create a request while the rule checker
    /// is not ready (B.10).
    #[cfg(debug_assertions)]
    const NOT_READY: &str = "The rule checker is not ready. Nothing was recorded. Try again later.";

    /// The synthetic agent's `last_tool_call_at` in a snapshot.
    #[cfg(debug_assertions)]
    fn last_call_of_the_agent(snapshot: &serde_json::Value) -> serde_json::Value {
        snapshot["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|a| a["agent_id"] == crate::synthetic::AGENT_ID)
            .map_or(serde_json::Value::Null, |a| a["last_tool_call_at"].clone())
    }

    /// After the synthetic agent called while the rule checker is not ready: the shell wrote no
    /// request notice, and one more call that would create a request, sent on the agent's
    /// connection, is answered at once with `prover_unavailable`, B.10's sentence and no detail,
    /// and makes no proof job. Once the shell stopped, the caller checks the store.
    #[cfg(debug_assertions)]
    fn the_call_is_refused_and_nothing_is_recorded(
        shell: &mut Shell<Vec<u8>>,
        broker: &mut Broker,
        call_id: &str,
    ) {
        let requests = shell
            .stdout_mut()
            .split(|b| *b == b'\n')
            .filter_map(|l| serde_json::from_slice::<serde_json::Value>(l).ok())
            .filter(|v| v["change"]["kind"] == "request")
            .count();
        assert_eq!(requests, 0, "a request notice was written");
        let line = serde_json::to_vec(&serde_json::json!({
            "protocol": "fabric-desktop/1", "id": call_id,
            "method": "fabric_calendar_list", "params": {}
        }))
        .unwrap();
        let Ok(fabric_desktop_contracts::Frame::AgentRequest(request)) =
            fabric_desktop_contracts::decode(fabric_desktop_contracts::Entry::AgentRequest, &line)
        else {
            panic!("not an agent request");
        };
        let output = broker.handle(
            Input::Agent(fabric_broker_core::ports::AgentInput::Call {
                connection: crate::synthetic::SyntheticAgent::CONNECTION,
                request,
            }),
            now_ms(),
        );
        assert!(output.jobs.is_empty() && output.halt.is_none());
        assert_eq!(output.agent.len(), 1, "{:?}", output.agent);
        let reply = output.agent[0].frame.to_value();
        assert_eq!(
            reply["error"],
            serde_json::json!({"code": "prover_unavailable", "message": NOT_READY,
                "retryable": true, "recovery": "retry_later", "correlation_id": null,
                "detail": null}),
            "{reply}"
        );
    }

    /// After the shell stopped: the store holds the synthetic agent and no request of it.
    #[cfg(debug_assertions)]
    fn no_request_is_stored(config: &Config) {
        let now = i64::try_from(now_ms()).unwrap();
        let store = (opener(config))(now).expect("the store opens");
        let agent = fabric_desktop_contracts::scalar::Id::new(crate::synthetic::AGENT_ID).unwrap();
        let (row, received) = store
            .read(|r| Ok((r.agent(&agent)?, r.received_since(&agent, 0)?)))
            .unwrap();
        assert!(row.is_some(), "the synthetic agent was not seeded");
        assert_eq!(received, Vec::<i64>::new(), "a request was stored");
    }

    /// PW sh06, B.10: while the Isabelle prover is down, the synthetic agent's proposal through
    /// the shell is refused `prover_unavailable` and nothing is recorded: no request notice, no
    /// proof job, no request in the store. The agent here is the synthetic agent without the
    /// practice script, which proposes whatever the prover's health; the practice script waits
    /// for `ready`, so a process test cannot show this. A request already open when the prover
    /// goes down ends `undecided`: the core's tests and sh08 show that path.
    #[cfg(debug_assertions)]
    #[test]
    fn a_call_while_the_isabelle_prover_is_down_is_refused_and_records_nothing() {
        let dir = TempDir::new("down");
        // The repository's rules, so the pin passes and the start fails (PW I8: missing rules would
        // be `wrong_rules`).
        let config = config(&dir.data(), true, Some(pinned(&dir.0)));
        let mut options = ProverOptions::new(&pinned(&dir.0), &config.data_dir);
        // No wait after the first failure: down for the rest of the run.
        options.restart_waits = Vec::new();
        let plan = Plan {
            prover: ProverChoice::Isabelle(Box::new(options)),
            work_dir: config.data_dir.join("prover"),
            practice: None,
            agent: Some(crate::synthetic::SyntheticAgent::new()),
            listener: None,
        };
        let (mut broker, started) = start(&config, &plan);
        assert!(broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.emit(&broker, started).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut n = 0;
        let mut ask = |shell: &mut Shell<Vec<u8>>, broker: &mut Broker, method, params| {
            n += 1;
            owner(shell, broker, &format!("sh06-{n}"), method, params)
        };
        let pump = |shell: &mut Shell<Vec<u8>>, broker: &mut Broker| {
            assert!(
                Instant::now() < deadline,
                "the run did not get there in time"
            );
            let cap = now_ms() + 50;
            let due = shell.next_due_ms(broker).map_or(cap, |due| due.min(cap));
            let input = match next_event(&events, Some(due)) {
                None => Input::Tick,
                Some(event) => input_of(event).expect("no end of input here"),
            };
            shell.turn(broker, input, now_ms()).unwrap();
        };
        loop {
            let snapshot = ask(
                &mut shell,
                &mut broker,
                "get_snapshot",
                serde_json::json!({}),
            );
            if snapshot["health"]["prover"] == "unavailable" {
                let cursor = snapshot["cursor"].clone();
                ask(
                    &mut shell,
                    &mut broker,
                    "subscribe",
                    serde_json::json!({"cursor": cursor}),
                );
                break;
            }
            pump(&mut shell, &mut broker);
        }
        loop {
            let snapshot = ask(
                &mut shell,
                &mut broker,
                "get_snapshot",
                serde_json::json!({}),
            );
            if !last_call_of_the_agent(&snapshot).is_null() {
                assert_eq!(snapshot["requests"], serde_json::json!([]), "{snapshot}");
                assert_eq!(snapshot["health"]["prover"], "unavailable", "{snapshot}");
                // No wait is left, so the worker will not try again.
                assert_eq!(snapshot["health"]["prover_problem"], "failed", "{snapshot}");
                break;
            }
            pump(&mut shell, &mut broker);
        }
        the_call_is_refused_and_nothing_is_recorded(&mut shell, &mut broker, "sh06-call");
        assert!(matches!(shell.prover, ProverSlot::Isabelle(_)));
        assert!(shell.stop(&events));
        drop(broker);
        no_request_is_stored(&config);
    }

    /// PW sh03: a shell with no Isabelle worker, or one still waiting for the store, stops at once.
    #[test]
    fn stop_without_an_isabelle_worker_returns_at_once() {
        let dir = TempDir::new("stop");
        let isabelle = nowhere(&dir.0);
        let plans = [
            ProverChoice::None,
            ProverChoice::Isabelle(Box::new(ProverOptions::new(&isabelle, &dir.data()))),
        ];
        for prover in plans {
            let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
            let plan = Plan {
                prover,
                work_dir: dir.data().join("prover"),
                #[cfg(debug_assertions)]
                practice: None,
                #[cfg(debug_assertions)]
                agent: None,
                listener: None,
            };
            let shell = Shell::new(Vec::new(), plan, sender);
            let began = Instant::now();
            assert!(shell.stop(&events));
            assert!(began.elapsed() < Duration::from_millis(100));
        }
        assert!(!dir.data().exists());
    }

    /// The Isabelle paths of [`nowhere`], but with the repository's rules, so the pin passes and
    /// a worker reaches its starter.
    #[cfg(debug_assertions)]
    fn pinned(root: &Path) -> IsabelleSettings {
        IsabelleSettings {
            rules_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../isabelle"),
            ..nowhere(root)
        }
    }

    /// A gate whose check waits until the clock is past `deadline` and then panics, so the
    /// worker thread ends with its check still marked running and no result sent. It never
    /// proves. The test sets `deadline` once its worker is ready, so no setup time counts.
    #[cfg(debug_assertions)]
    struct PanickingGate {
        deadline: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    #[cfg(debug_assertions)]
    impl crate::prover::Gate for PanickingGate {
        fn check_within(
            &mut self,
            _: &fabric_broker_policy::Context,
            _: &fabric_broker_policy::Action,
            _: Duration,
        ) -> Result<fabric_broker_policy::Check, fabric_broker_policy::PolicyError> {
            while now_ms() <= self.deadline.load(std::sync::atomic::Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            panic!("the test gate's check panics");
        }

        fn is_broken(&self) -> bool {
            false
        }

        fn stop_within(&mut self, _: Duration) -> Result<(), fabric_broker_policy::PolicyError> {
            Ok(())
        }

        fn theory_sha256(&self) -> &str {
            crate::prover::built_theory_sha256()
        }
    }

    /// A proof job of the map tests with its own id and deadline; the core knows no such job, so
    /// it ignores its result.
    #[cfg(debug_assertions)]
    fn job_with(job_id: u64, deadline_ms: u64) -> ProofJob {
        let mut job = crate::prover::map::tests::job_of(crate::prover::map::tests::create());
        job.job_id = job_id;
        job.deadline_ms = deadline_ms;
        job
    }

    /// PW sh04 (PW 2.2): an Isabelle worker lost inside a check, past that check's deadline. Its
    /// loss is noticed once, at the start of a turn: the status to feed becomes `failed`, the job
    /// whose result is that turn's input leaves the handed jobs first, and the other jobs handed to
    /// it without a result are answered with `NOT_RUNNING`. One turn feeds them, answers the owner
    /// line it was given, and leaves no due time in the past, because the overrun poll still runs;
    /// its status, and a `ready` the worker queued before its loss, do not replace `failed`. Later
    /// jobs are answered at once, and a second loss sets nothing.
    #[cfg(debug_assertions)]
    #[test]
    fn a_lost_worker_feeds_unavailable_once() {
        use fabric_broker_core::ports::ProverCause;
        use std::sync::atomic::{AtomicU64, Ordering};

        let dir = TempDir::new("lost");
        let config = config(&dir.data(), false, Some(pinned(&dir.0)));
        let shared_deadline = std::sync::Arc::new(AtomicU64::new(0));
        let gate_deadline = std::sync::Arc::clone(&shared_deadline);
        let mut options = ProverOptions::new(&pinned(&dir.0), &config.data_dir);
        options.restart_waits = Vec::new();
        options.starter = std::sync::Arc::new(
            move |_: &fabric_broker_policy::GateConfig, _: &fabric_broker_policy::KillHandle| {
                Ok(Box::new(PanickingGate {
                    deadline: std::sync::Arc::clone(&gate_deadline),
                }) as Box<dyn crate::prover::Gate>)
            },
        );
        let plan = Plan {
            prover: ProverChoice::Isabelle(Box::new(options)),
            work_dir: config.data_dir.join("prover"),
            practice: None,
            agent: None,
            listener: None,
        };
        let (mut broker, started) = start(&config, &plan);
        assert!(broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.emit(&broker, started).unwrap();
        // The worker's `ready`, held back until after its loss.
        let ready = events
            .recv_timeout(Duration::from_secs(10))
            .expect("the worker's status");
        assert!(matches!(ready, Event::Health(ProverStatus::Ready)));
        // Far enough for the first job to reach its check before its deadline.
        let deadline = now_ms() + 1_000;
        shared_deadline.store(deadline, Ordering::SeqCst);
        shell.route(
            &broker,
            vec![
                Job::Prove(job_with(6, deadline)),
                Job::Prove(job_with(7, deadline)),
                Job::Prove(job_with(8, deadline)),
            ],
        );
        assert_eq!(shell.handed.len(), 3);
        assert!(shell.pending_results.is_empty());
        let wait = Instant::now() + Duration::from_secs(10);
        while !matches!(&shell.prover, ProverSlot::Isabelle(prover) if prover.lost()) {
            assert!(Instant::now() < wait, "the worker was not lost");
            thread::sleep(Duration::from_millis(20));
        }
        let ProverSlot::Isabelle(prover) = &shell.prover else {
            unreachable!("the Isabelle worker runs");
        };
        assert_eq!(prover.next_due_ms(), Some(deadline), "still marked running");

        // The turn's input is job 7's result, as if it had come before the loss.
        let seven = map::no_report(&job_with(7, deadline), map::FAILED);
        shell.notice(&Input::ProofDone(seven), now_ms());
        assert_eq!(
            shell.pending_health,
            Some(ProverStatus::Unavailable(Some(ProverProblem::Failed)))
        );
        let answered = shell
            .pending_results
            .iter()
            .map(|done| (done.job_id, done.cause, done.undecided_reason.as_deref()))
            .collect::<Vec<_>>();
        let not_running = (Some(ProverCause::NotRunning), Some(map::NOT_RUNNING.text));
        assert_eq!(
            answered,
            [
                (6, not_running.0, not_running.1),
                (8, not_running.0, not_running.1)
            ]
        );
        assert!(shell.handed.is_empty());
        assert_eq!(shell.next_due_ms(&broker), Some(0));

        let snapshot = owner(
            &mut shell,
            &mut broker,
            "sh04-1",
            "get_snapshot",
            serde_json::json!({}),
        );
        assert_eq!(snapshot["health"]["prover"], "unavailable", "{snapshot}");
        assert_eq!(snapshot["health"]["prover_problem"], "failed", "{snapshot}");
        assert!(shell.pending_health.is_none() && shell.pending_results.is_empty());
        let now = now_ms();
        assert!(
            shell.next_due_ms(&broker).is_none_or(|due| due >= now),
            "a due time in the past"
        );

        shell
            .turn(&mut broker, input_of(ready).unwrap(), now_ms())
            .unwrap();
        let snapshot = owner(
            &mut shell,
            &mut broker,
            "sh04-2",
            "get_snapshot",
            serde_json::json!({}),
        );
        assert_eq!(snapshot["health"]["prover_problem"], "failed", "{snapshot}");

        shell.route(&broker, vec![Job::Prove(job_with(9, deadline))]);
        shell.lose();
        assert_eq!(shell.pending_health, None);
        assert_eq!(
            shell.pending_results,
            [map::no_report(&job_with(9, deadline), map::NOT_RUNNING)]
        );
        assert!(shell.handed.is_empty());
        assert_eq!(shell.next_due_ms(&broker), Some(0));
        shell.turn(&mut broker, Input::Tick, now_ms()).unwrap();
        assert!(shell.pending_health.is_none() && shell.pending_results.is_empty());
        assert!(shell.prover_lost);
        // The worker is gone: nothing acknowledges the stop.
        assert!(!shell.stop(&events));
    }

    /// PW sh07 (PW 2.2), B.10, end to end: the synthetic agent proposes with an Isabelle plan
    /// whose worker is lost. The health reads `unavailable` with `failed`, the agent's proposal
    /// is refused `prover_unavailable` and nothing is recorded: no request notice, no proof job,
    /// no request in the store. The worker here has a main loop that takes no event, so its
    /// first status ends it with no stop sent. A job handed to a worker that is then lost is
    /// answered `NOT_RUNNING` with no report (sh04, `a_lost_worker_feeds_unavailable_once`).
    #[cfg(debug_assertions)]
    #[test]
    fn a_call_while_the_isabelle_worker_is_lost_is_refused_and_records_nothing() {
        let dir = TempDir::new("lost-run");
        let config = config(&dir.data(), true, Some(pinned(&dir.0)));
        let options = || {
            let mut options = ProverOptions::new(&pinned(&dir.0), &config.data_dir);
            options.restart_waits = Vec::new();
            options.starter = std::sync::Arc::new(
                |_: &fabric_broker_policy::GateConfig, _: &fabric_broker_policy::KillHandle| {
                    Err(fabric_broker_policy::PolicyError::Isabelle(
                        "no heap".to_owned(),
                    ))
                },
            );
            options
        };
        let plan = Plan {
            prover: ProverChoice::Isabelle(Box::new(options())),
            work_dir: config.data_dir.join("prover"),
            practice: None,
            agent: Some(crate::synthetic::SyntheticAgent::new()),
            listener: None,
        };
        let (mut broker, started) = start(&config, &plan);
        assert!(broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.prover = ProverSlot::Isabelle(IsabelleProver::spawn(options(), Box::new(|_| false)));
        shell.emit(&broker, started).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut n = 0;
        let mut ask = |shell: &mut Shell<Vec<u8>>, broker: &mut Broker, method, params| {
            n += 1;
            owner(shell, broker, &format!("lost-{n}"), method, params)
        };
        let snapshot = ask(
            &mut shell,
            &mut broker,
            "get_snapshot",
            serde_json::json!({}),
        );
        ask(
            &mut shell,
            &mut broker,
            "subscribe",
            serde_json::json!({"cursor": snapshot["cursor"].clone()}),
        );
        loop {
            let snapshot = ask(
                &mut shell,
                &mut broker,
                "get_snapshot",
                serde_json::json!({}),
            );
            if !last_call_of_the_agent(&snapshot).is_null()
                && snapshot["health"]["prover_problem"] == "failed"
                && shell.prover_lost
            {
                assert_eq!(snapshot["requests"], serde_json::json!([]), "{snapshot}");
                assert_eq!(snapshot["health"]["prover"], "unavailable", "{snapshot}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the run did not get there in time"
            );
            let cap = now_ms() + 50;
            let due = shell.next_due_ms(&broker).map_or(cap, |due| due.min(cap));
            let input = match next_event(&events, Some(due)) {
                None => Input::Tick,
                Some(event) => input_of(event).expect("no end of input here"),
            };
            shell.turn(&mut broker, input, now_ms()).unwrap();
        }
        the_call_is_refused_and_nothing_is_recorded(&mut shell, &mut broker, "lost-call");
        let _ = shell.stop(&events);
        drop(broker);
        no_request_is_stored(&config);
    }

    /// PW sh09 (PW 2.2): a failed `prove` send is a sign of loss on its own. With the worker
    /// ended and its loss not yet noticed, a job the shell cannot hand over sets `failed` once and
    /// answers the jobs handed earlier, then itself, with `NOT_RUNNING`.
    #[cfg(debug_assertions)]
    #[test]
    fn a_failed_prove_send_is_a_sign_of_loss() {
        use std::sync::atomic::AtomicU64;

        let dir = TempDir::new("send-lost");
        let mut options = ProverOptions::new(&pinned(&dir.0), &dir.data());
        options.restart_waits = Vec::new();
        options.starter = std::sync::Arc::new(
            |_: &fabric_broker_policy::GateConfig, _: &fabric_broker_policy::KillHandle| {
                Ok(Box::new(PanickingGate {
                    deadline: std::sync::Arc::new(AtomicU64::new(0)),
                }) as Box<dyn crate::prover::Gate>)
            },
        );
        // The main loop is gone before the worker's first event, so the worker ends at it.
        let prover = IsabelleProver::spawn(options, Box::new(|_| false));
        let wait = Instant::now() + Duration::from_secs(10);
        while !prover.lost() {
            assert!(Instant::now() < wait, "the worker did not end");
            thread::sleep(Duration::from_millis(20));
        }
        let (sender, _events) = mpsc::sync_channel(QUEUED_EVENTS);
        let plan = Plan {
            prover: ProverChoice::None,
            work_dir: dir.data().join("prover"),
            practice: None,
            agent: None,
            listener: None,
        };
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.prover = ProverSlot::Isabelle(prover);
        let earlier = [job_with(5, u64::MAX), job_with(6, u64::MAX)];
        for job in &earlier {
            shell.handed.push(Handed::Agent(
                job.job_id,
                job.request_id.clone(),
                job.purpose,
            ));
        }
        let job = job_with(9, u64::MAX);
        shell.prove(job.clone());
        assert_eq!(
            shell.pending_health,
            Some(ProverStatus::Unavailable(Some(ProverProblem::Failed)))
        );
        assert_eq!(
            shell.pending_results,
            [
                map::no_report(&earlier[0], map::NOT_RUNNING),
                map::no_report(&earlier[1], map::NOT_RUNNING),
                map::no_report(&job, map::NOT_RUNNING),
            ]
        );
        assert!(shell.prover_lost && shell.handed.is_empty());
    }

    /// PW sh10 (PW 2.2): while a job is out with an Isabelle worker not known to be lost, the next
    /// due time is no later than the last turn's time plus `LOSS_LOOK_MS`. With no job out, or once
    /// the loss is known, it is the earliest of the other due times.
    #[cfg(debug_assertions)]
    #[test]
    fn a_job_out_bounds_the_next_due_time() {
        use std::sync::atomic::AtomicU64;

        let dir = TempDir::new("look");
        let config = config(&dir.data(), false, Some(pinned(&dir.0)));
        let mut options = ProverOptions::new(&pinned(&dir.0), &config.data_dir);
        options.restart_waits = Vec::new();
        options.starter = std::sync::Arc::new(
            |_: &fabric_broker_policy::GateConfig, _: &fabric_broker_policy::KillHandle| {
                Ok(Box::new(PanickingGate {
                    deadline: std::sync::Arc::new(AtomicU64::new(0)),
                }) as Box<dyn crate::prover::Gate>)
            },
        );
        let plan = Plan {
            prover: ProverChoice::None,
            work_dir: config.data_dir.join("prover"),
            practice: None,
            agent: None,
            listener: None,
        };
        let (broker, _) = start(&config, &plan);
        let (sender, _events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        // The main loop is gone before the worker's first event, so the worker ends at it.
        shell.prover = ProverSlot::Isabelle(IsabelleProver::spawn(options, Box::new(|_| false)));
        let ProverSlot::Isabelle(prover) = &shell.prover else {
            unreachable!("the Isabelle worker runs");
        };
        let others = [broker.next_due_ms(), prover.next_due_ms()]
            .into_iter()
            .flatten()
            .min();
        let last = now_ms();
        shell.last_turn_ms = last;
        assert_eq!(shell.next_due_ms(&broker), others, "no job out");

        let job = job_with(6, u64::MAX);
        shell.handed.push(Handed::Agent(
            job.job_id,
            job.request_id.clone(),
            job.purpose,
        ));
        let look = last + LOSS_LOOK_MS;
        let due = shell.next_due_ms(&broker);
        assert!(due.is_some_and(|due| due <= look), "{due:?}");
        assert_eq!(due, Some(others.map_or(look, |other| other.min(look))));

        shell.prover_lost = true;
        assert_eq!(shell.next_due_ms(&broker), others, "the loss is known");
    }

    /// PW sh11 (PW 2.2), end to end: a worker that panics inside a check whose deadline is 30 s
    /// ahead, with no other event sent. The loop of `main.rs` wakes within `LOSS_LOOK_MS` of each
    /// turn, so within a few looks, well before the deadline, the job is answered `NOT_RUNNING`
    /// and the status is `failed`.
    #[cfg(debug_assertions)]
    #[test]
    fn a_worker_lost_with_a_job_out_is_noticed_within_a_look() {
        use fabric_broker_core::ports::ProverCause;
        use std::sync::atomic::AtomicU64;

        let dir = TempDir::new("look-run");
        let config = config(&dir.data(), false, Some(pinned(&dir.0)));
        let mut options = ProverOptions::new(&pinned(&dir.0), &config.data_dir);
        options.restart_waits = Vec::new();
        // The check panics at once.
        options.starter = std::sync::Arc::new(
            |_: &fabric_broker_policy::GateConfig, _: &fabric_broker_policy::KillHandle| {
                Ok(Box::new(PanickingGate {
                    deadline: std::sync::Arc::new(AtomicU64::new(0)),
                }) as Box<dyn crate::prover::Gate>)
            },
        );
        let plan = Plan {
            prover: ProverChoice::Isabelle(Box::new(options)),
            work_dir: config.data_dir.join("prover"),
            practice: None,
            agent: None,
            listener: None,
        };
        let (mut broker, started) = start(&config, &plan);
        assert!(broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.emit(&broker, started).unwrap();
        let ready = events
            .recv_timeout(Duration::from_secs(10))
            .expect("the worker's status");
        assert!(matches!(ready, Event::Health(ProverStatus::Ready)));
        shell
            .turn(&mut broker, input_of(ready).unwrap(), now_ms())
            .unwrap();

        let job = job_with(6, now_ms() + 30_000);
        shell.route(&broker, vec![Job::Prove(job.clone())]);
        assert_eq!(shell.handed.len(), 1);
        let began = Instant::now();
        // The test's own bound, far past a look, so a loop that would sleep longer (until the
        // check's deadline, or with no due time at all until an event that never comes) fails
        // here instead of hanging.
        let bound = now_ms() + 5_000;
        let mut looks = 0;
        let mut answered = Vec::new();
        while !shell.prover_lost {
            assert!(
                began.elapsed() < Duration::from_secs(5),
                "the loss was not noticed in time"
            );
            // As in `main.rs`, but no later than the test's bound.
            let due = shell
                .next_due_ms(&broker)
                .map_or(bound, |due| due.min(bound));
            let input = match next_event(&events, Some(due)) {
                None => Input::Tick,
                Some(_) => panic!("no event is sent here"),
            };
            looks += 1;
            let now = now_ms();
            // The results this turn feeds, seen before `turn` drains them; `turn` notices again,
            // which sets nothing a second time.
            shell.notice(&input, now);
            answered.extend(
                shell
                    .pending_results
                    .iter()
                    .map(|done| (done.job_id, done.cause)),
            );
            shell.turn(&mut broker, input, now).unwrap();
        }
        let took = began.elapsed();
        assert!(took < Duration::from_secs(5), "took {took:?}");
        assert_eq!(answered, [(job.job_id, Some(ProverCause::NotRunning))]);
        assert!(shell.handed.is_empty() && shell.pending_results.is_empty());
        let snapshot = owner(
            &mut shell,
            &mut broker,
            "sh11-1",
            "get_snapshot",
            serde_json::json!({}),
        );
        assert_eq!(snapshot["health"]["prover"], "unavailable", "{snapshot}");
        assert_eq!(snapshot["health"]["prover_problem"], "failed", "{snapshot}");
        eprintln!("sh11: noticed after {looks} looks in {took:?}");
        // The worker is gone: nothing acknowledges the stop.
        assert!(!shell.stop(&events));
    }

    /// PW sh08 (PW 2.2): a closed classifier channel, no prover, and an Isabelle prover still
    /// waiting for the store each answer a job at once with `NOT_RUNNING`, and leave the status as
    /// it is.
    #[test]
    fn a_job_no_prover_can_take_is_answered_not_running() {
        let dir = TempDir::new("no-taker");
        #[cfg_attr(
            not(debug_assertions),
            allow(unused_mut, reason = "the classifier is debug only")
        )]
        let mut slots = vec![
            ProverSlot::None,
            ProverSlot::Waiting(Box::new(ProverOptions::new(&nowhere(&dir.0), &dir.data()))),
        ];
        #[cfg(debug_assertions)]
        {
            let (jobs, received) = mpsc::channel();
            drop(received);
            slots.push(ProverSlot::Classifier(jobs));
        }
        for slot in slots {
            let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
            let plan = Plan {
                prover: ProverChoice::None,
                work_dir: dir.data().join("prover"),
                #[cfg(debug_assertions)]
                practice: None,
                #[cfg(debug_assertions)]
                agent: None,
                listener: None,
            };
            let mut shell = Shell::new(Vec::new(), plan, sender);
            shell.prover = slot;
            let job = crate::prover::map::tests::job_of(crate::prover::map::tests::create());
            shell.prove(job.clone());
            assert_eq!(
                shell.pending_results,
                [map::no_report(&job, map::NOT_RUNNING)]
            );
            assert_eq!(shell.pending_health, None);
            assert!(!shell.prover_lost && shell.handed.is_empty());
            assert!(shell.stop(&events));
        }
        assert!(!dir.data().exists());
    }

    /// R5-16: a system job that a closed classifier channel, no prover, or an Isabelle prover
    /// still waiting for the store cannot take is answered at once with a result that has no
    /// report, and the status stays as it is.
    #[test]
    fn a_system_job_no_prover_can_take_is_answered_with_no_report() {
        let dir = TempDir::new("system-no-taker");
        #[cfg_attr(
            not(debug_assertions),
            allow(unused_mut, reason = "the classifier is debug only")
        )]
        let mut slots = vec![
            ProverSlot::None,
            ProverSlot::Waiting(Box::new(ProverOptions::new(&nowhere(&dir.0), &dir.data()))),
        ];
        #[cfg(debug_assertions)]
        {
            let (jobs, received) = mpsc::channel();
            drop(received);
            slots.push(ProverSlot::Classifier(jobs));
        }
        for slot in slots {
            let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
            let plan = Plan {
                prover: ProverChoice::None,
                work_dir: dir.data().join("prover"),
                #[cfg(debug_assertions)]
                practice: None,
                #[cfg(debug_assertions)]
                agent: None,
                listener: None,
            };
            let mut shell = Shell::new(Vec::new(), plan, sender);
            shell.prover = slot;
            let job =
                crate::prover::map::tests::system_job_of(crate::prover::map::tests::refresh());
            shell.prove_system(job.clone());
            assert_eq!(
                shell.pending_system_results,
                [map::system_answer(job.job_id, map::NOT_RUNNING)]
            );
            assert_eq!(shell.pending_system_results[0].proof_id, None);
            assert_eq!(
                shell.pending_system_results[0].cause,
                Some(fabric_broker_core::ports::ProverCause::NotRunning)
            );
            assert!(shell.pending_results.is_empty());
            assert_eq!(shell.pending_health, None);
            assert!(!shell.prover_lost && shell.handed.is_empty());
            assert!(shell.stop(&events));
        }
        assert!(!dir.data().exists());
    }

    /// R5-16 (PW 2.2): a lost Isabelle worker answers the system jobs handed to it, by their
    /// kind, once. The system job whose result is the turn's input leaves the handed jobs first.
    /// A system job routed after the loss is answered at once, a second loss sets nothing, and a
    /// turn feeds each answer once; the core ignores them.
    #[cfg(debug_assertions)]
    #[test]
    fn a_lost_worker_answers_its_system_jobs_once() {
        use std::sync::atomic::AtomicU64;

        let dir = TempDir::new("system-lost");
        let config = config(&dir.data(), false, Some(pinned(&dir.0)));
        let mut options = ProverOptions::new(&pinned(&dir.0), &config.data_dir);
        options.restart_waits = Vec::new();
        options.starter = std::sync::Arc::new(
            |_: &fabric_broker_policy::GateConfig, _: &fabric_broker_policy::KillHandle| {
                Ok(Box::new(PanickingGate {
                    deadline: std::sync::Arc::new(AtomicU64::new(0)),
                }) as Box<dyn crate::prover::Gate>)
            },
        );
        let plan = Plan {
            prover: ProverChoice::None,
            work_dir: config.data_dir.join("prover"),
            practice: None,
            agent: None,
            listener: None,
        };
        let (mut broker, _) = start(&config, &plan);
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        // The main loop is gone before the worker's first event, so the worker ends at it.
        let prover = IsabelleProver::spawn(options, Box::new(|_| false));
        let wait = Instant::now() + Duration::from_secs(10);
        while !prover.lost() {
            assert!(Instant::now() < wait, "the worker did not end");
            thread::sleep(Duration::from_millis(20));
        }
        shell.prover = ProverSlot::Isabelle(prover);
        let agent = job_with(5, u64::MAX);
        shell.handed = vec![
            Handed::Agent(agent.job_id, agent.request_id.clone(), agent.purpose),
            Handed::System(6),
            Handed::System(7),
        ];

        shell.notice(
            &Input::SystemProofDone(map::system_answer(7, map::FAILED)),
            now_ms(),
        );
        assert_eq!(
            shell.pending_health,
            Some(ProverStatus::Unavailable(Some(ProverProblem::Failed)))
        );
        assert_eq!(
            shell.pending_results,
            [map::no_report(&agent, map::NOT_RUNNING)]
        );
        assert_eq!(
            shell.pending_system_results,
            [map::system_answer(6, map::NOT_RUNNING)]
        );
        assert_eq!(
            shell.pending_system_results[0].cause,
            Some(fabric_broker_core::ports::ProverCause::NotRunning)
        );
        assert!(shell.prover_lost && shell.handed.is_empty());

        let mut later =
            crate::prover::map::tests::system_job_of(crate::prover::map::tests::refresh());
        later.job_id = 9;
        shell.route(&broker, vec![Job::ProveSystem(later)]);
        shell.lose();
        assert_eq!(
            shell.pending_system_results,
            [
                map::system_answer(6, map::NOT_RUNNING),
                map::system_answer(9, map::NOT_RUNNING)
            ]
        );
        assert_eq!(shell.pending_results.len(), 1);
        assert!(shell.handed.is_empty());
        assert_eq!(shell.next_due_ms(&broker), Some(0));

        shell.turn(&mut broker, Input::Tick, now_ms()).unwrap();
        assert!(broker.store_ready());
        assert!(shell.pending_health.is_none() && shell.pending_results.is_empty());
        assert!(shell.pending_system_results.is_empty());
        let now = now_ms();
        assert!(
            shell.next_due_ms(&broker).is_none_or(|due| due >= now),
            "a due time in the past"
        );
        // The worker is gone: nothing acknowledges the stop.
        assert!(!shell.stop(&events));
    }

    /// R5-16: the synthetic classifier's worker answers a routed system job with a result that
    /// has no report, as the main loop's input.
    #[cfg(debug_assertions)]
    #[test]
    fn the_classifier_answers_a_system_job_with_no_report() {
        let dir = TempDir::new("system-classifier");
        let config = config(&dir.data(), false, None);
        let plan = Plan {
            prover: ProverChoice::Classifier,
            work_dir: config.data_dir.join("prover"),
            practice: None,
            agent: None,
            listener: None,
        };
        let (broker, _) = start(&config, &plan);
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        let job = crate::prover::map::tests::system_job_of(crate::prover::map::tests::refresh());
        shell.route(&broker, vec![Job::ProveSystem(job.clone())]);
        assert!(shell.handed.is_empty() && shell.pending_system_results.is_empty());
        let event = events
            .recv_timeout(Duration::from_secs(10))
            .expect("the classifier's result");
        let Some(Input::SystemProofDone(done)) = input_of(event) else {
            panic!("a system proof's result");
        };
        assert_eq!(done.job_id, job.job_id);
        assert_eq!(done.proof_id, None);
        assert_eq!(
            done.outcome,
            fabric_desktop_contracts::owner::ProofOutcome::Undecided
        );
        assert_eq!(done.action_digest, None);
        assert_eq!(
            done.cause,
            Some(fabric_broker_core::ports::ProverCause::JobRefused)
        );
        assert!(shell.stop(&events));
    }

    /// e13 (E.1.12, R5-29): in a practice run `Shell::prove` hands a job whose `facts.event` is
    /// `None` to the prover unchanged, also for a delete of a live practice event: the shell
    /// adds no observation of its own.
    #[cfg(debug_assertions)]
    #[test]
    fn e13_prove_passes_a_job_with_no_event_unchanged_in_a_practice_run() {
        use crate::practice::{FOREIGN_EVENT_ID, Faults, PracticeCalendar};
        use crate::synthetic::{ACCOUNT_ID, CALENDAR_ID};

        let dir = TempDir::new("e13");
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let plan = Plan {
            prover: ProverChoice::None,
            work_dir: dir.data().join("prover"),
            practice: Some(PracticeCalendar::new(now_ms(), Faults::default())),
            agent: None,
            listener: None,
        };
        let mut shell = Shell::new(Vec::new(), plan, sender);
        let (jobs, received) = mpsc::channel();
        shell.prover = ProverSlot::Classifier(jobs);
        let delete: fabric_desktop_contracts::agent::Action =
            serde_json::from_value(serde_json::json!({
                "tool": "fabric_calendar_propose_delete",
                "arguments": {
                    "account_id": ACCOUNT_ID,
                    "calendar_id": CALENDAR_ID,
                    "event": {"event_id": FOREIGN_EVENT_ID, "revision": "1"},
                    "send_updates": "none",
                    "task": "Drop it."
                }
            }))
            .expect("a delete");
        let job = crate::prover::map::tests::job_of(delete);
        assert_eq!(job.facts.event, None);
        shell.prove(job.clone());
        let Ok(ProverJob::Agent(sent)) = received.try_recv() else {
            panic!("the job did not reach the prover");
        };
        assert_eq!(*sent, job, "the shell changed the job");
        assert!(shell.pending_results.is_empty());
        assert!(shell.stop(&events));
    }

    /// A scripted Isabelle `Permit` for `job`, resting on `grant`.
    #[cfg(debug_assertions)]
    fn permit(job: &ProofJob, grant: &Id) -> ProofDone {
        let report = fabric_desktop_contracts::decode_record(
            &serde_json::to_vec(&serde_json::json!({
                "proof_id": format!("proof-{}", job.job_id),
                "request_id": job.request_id,
                "purpose": job.purpose,
                "outcome": "permit",
                "failing_rule": null,
                "rule_verdicts": [],
                "isabelle_version": "Isabelle2025",
                "theory_hash": format!("sha256:{}", "a".repeat(64)),
                "context_digest": format!("sha256:{}", "b".repeat(64)),
                "action_digest": job.action_digest,
                "started_at": fabric_broker_core::format_timestamp(job.started_at_ms),
                "elapsed_ms": 10
            }))
            .expect("a JSON value serializes"),
        )
        .expect("a proof report");
        ProofDone {
            job_id: job.job_id,
            request_id: job.request_id.clone(),
            purpose: job.purpose,
            report: Some(report),
            ruling: None,
            authorizing_grants: vec![grant.clone()],
            undecided_reason: None,
            check_theory_text: None,
            cause: None,
        }
    }

    /// e14 (E.1.12, B.4.2, BD2, R6-27): in a practice run, the practice account seeded by its own
    /// seed (`practice::seed`) and then the built-in agent's seed, a list by that agent under its
    /// list grant, proved by Isabelle, completes and its answer lists the practice calendar only,
    /// under the practice calendar's name, from the broker's records. No output holds an order
    /// for the provider. It runs on a fixed clock.
    #[cfg(debug_assertions)]
    #[test]
    fn e14_a_list_in_a_practice_run_completes_and_asks_the_provider_nothing() {
        use crate::practice::{Faults, PRACTICE_CALENDAR_NAME, PracticeCalendar};
        use crate::synthetic::{ACCOUNT_ID, AGENT_ID, CALENDAR_ID, SyntheticAgent};
        use fabric_broker_core::ports::{AgentInput, ProverIdentity};

        let dir = TempDir::new("e14");
        let config = config(&dir.data(), true, None);
        let attachments = Attachments {
            prover: Some(ProverIdentity {
                kind: ProverKind::Isabelle,
                health: ProverStatus::Ready,
            }),
            provider: Some(ProviderKind::Practice),
        };
        // One reading of the clock; each later input is one millisecond after the one before,
        // so the release lands well inside the hold whatever the machine's load.
        let t0 = now_ms();
        let (mut broker, _) = Broker::start(
            opener(&config),
            fabric_broker_core::Settings::cd_w04(build_label(&config)),
            attachments,
            Box::new(|_, _| None),
            t0,
        )
        .unwrap_or_else(|e| panic!("the broker starts: {e}"));
        let calendar = PracticeCalendar::new(t0 + 1, Faults::default());
        let mut provider = calendar.provider();
        // The practice account's own seed first, as the shell seeds it; the built-in agent's
        // seed then finds the account and adds only the agent and its list grant.
        let mut outputs = vec![broker.seed(&crate::practice::seed(), t0 + 2)];
        outputs.push(broker.seed(&SyntheticAgent::seed(), t0 + 3));
        let connection = SyntheticAgent::CONNECTION;
        outputs.push(broker.handle(
            Input::Agent(AgentInput::Connect {
                connection,
                agent_id: Id::new(AGENT_ID).expect("an id"),
            }),
            t0 + 4,
        ));
        let request: fabric_desktop_contracts::agent::AgentRequest =
            match fabric_desktop_contracts::decode(
                fabric_desktop_contracts::Entry::AgentRequest,
                br#"{"protocol":"fabric-desktop/1","id":"list-1","method":"fabric_calendar_list","params":{}}"#,
            ) {
                Ok(fabric_desktop_contracts::Frame::AgentRequest(request)) => request,
                other => panic!("not an agent request: {other:?}"),
            };
        let called = broker.handle(
            Input::Agent(AgentInput::Call {
                connection,
                request,
            }),
            t0 + 5,
        );
        let proof_jobs = |output: &Output| -> Vec<ProofJob> {
            output
                .jobs
                .iter()
                .filter_map(|j| match j {
                    Job::Prove(job) => Some(job.clone()),
                    _ => None,
                })
                .collect()
        };
        let classification = proof_jobs(&called);
        assert_eq!(classification.len(), 1);
        assert_eq!(classification[0].purpose, ProofPurpose::Classification);
        let grant = classification[0]
            .facts
            .grants
            .iter()
            .find(|g| g.grant.origin.request_id().is_none())
            .expect("the seeded agent's list grant is offered")
            .grant
            .grant_id
            .clone();
        outputs.push(called);
        let allowed = broker.handle(Input::ProofDone(permit(&classification[0], &grant)), t0 + 6);
        let fresh = proof_jobs(&allowed);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].purpose, ProofPurpose::FreshPermit);
        outputs.push(allowed);
        let released = broker.handle(Input::ProofDone(permit(&fresh[0], &grant)), t0 + 7);
        assert!(released.halt.is_none(), "{:?}", released.halt);
        let answers: Vec<serde_json::Value> = released
            .agent
            .iter()
            .filter(|r| r.connection == connection)
            .map(|r| r.frame.to_value())
            .collect();
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0]["id"], serde_json::json!("list-1"));
        assert_eq!(
            answers[0]["result"]["request"]["status"]["state"],
            serde_json::json!("completed")
        );
        assert_eq!(
            answers[0]["result"]["result"],
            serde_json::json!({
                "kind": "calendars",
                "accounts": [{
                    "account_id": ACCOUNT_ID,
                    "calendars": [{
                        "calendar_id": CALENDAR_ID,
                        "name": PRACTICE_CALENDAR_NAME,
                        "access": "owner",
                        "agent_drafts": false
                    }]
                }]
            })
        );
        outputs.push(released);
        // Every job the run handed out goes where the shell routes it: none is the provider's.
        // The panic in this loop is the check that the practice calendar is never asked: the
        // calendar is not wired to the broker, so its counters could only stay at zero.
        for output in outputs {
            for job in output.jobs {
                if let Ok(order) = ProviderOrder::of(job) {
                    let _ = carry_out(&mut provider, &order, Instant::now());
                    panic!("a list handed out an order for the provider");
                }
            }
        }
    }

    /// A scripted Isabelle `NeedApproval` for `job`, as a classification that asks the owner.
    #[cfg(debug_assertions)]
    fn need_approval(job: &ProofJob) -> ProofDone {
        let proof_id = format!("proof-{}", job.job_id);
        let report = fabric_desktop_contracts::decode_record(
            &serde_json::to_vec(&serde_json::json!({
                "proof_id": proof_id,
                "request_id": job.request_id,
                "purpose": job.purpose,
                "outcome": "need_approval",
                "failing_rule": "test_rule",
                "rule_verdicts": [],
                "isabelle_version": "Isabelle2025",
                "theory_hash": format!("sha256:{}", "a".repeat(64)),
                "context_digest": format!("sha256:{}", "b".repeat(64)),
                "action_digest": job.action_digest,
                "started_at": fabric_broker_core::format_timestamp(job.started_at_ms),
                "elapsed_ms": 10
            }))
            .expect("a JSON value serializes"),
        )
        .expect("a proof report");
        let ruling = fabric_desktop_contracts::decode_record(
            &serde_json::to_vec(&serde_json::json!({
                "rule": "test_rule",
                "explanation": "The test classification asks the owner.",
                "proof_id": proof_id
            }))
            .expect("a JSON value serializes"),
        )
        .expect("a ruling");
        ProofDone {
            job_id: job.job_id,
            request_id: job.request_id.clone(),
            purpose: job.purpose,
            report: Some(report),
            ruling: Some(ruling),
            authorizing_grants: Vec::new(),
            undecided_reason: None,
            check_theory_text: None,
            cause: None,
        }
    }

    /// The broker of e15, on a fixed clock: each input is one millisecond after the one before.
    #[cfg(debug_assertions)]
    struct Fixed {
        broker: Broker,
        now: u64,
        owner_ids: u64,
    }

    #[cfg(debug_assertions)]
    impl Fixed {
        /// One input, one millisecond after the last.
        fn handle(&mut self, input: Input) -> Output {
            self.now += 1;
            let output = self.broker.handle(input, self.now);
            assert!(output.halt.is_none(), "{:?}", output.halt);
            output
        }

        /// One owner request that must succeed; returns its result and the output of its step.
        fn owner(
            &mut self,
            method: &str,
            params: serde_json::Value,
        ) -> (serde_json::Value, Output) {
            self.owner_ids += 1;
            let id = format!("owner-{}", self.owner_ids);
            let line = serde_json::to_vec(&serde_json::json!({
                "protocol": "fabric-desktop/1",
                "id": id,
                "method": method,
                "params": params
            }))
            .expect("a JSON value serializes");
            let output = self.handle(Input::OwnerLine(line));
            let response = output
                .owner
                .iter()
                .map(fabric_desktop_contracts::Frame::to_value)
                .find(|f| f["id"] == serde_json::json!(id))
                .unwrap_or_else(|| panic!("no answer to {method}"));
            let result = response
                .get("result")
                .cloned()
                .unwrap_or_else(|| panic!("{method} was refused: {response}"));
            (result, output)
        }

        /// The redacted details of `request_id`.
        fn details(&mut self, request_id: &str) -> serde_json::Value {
            self.owner(
                "get_request_details",
                serde_json::json!({"request_id": request_id, "redaction": "redacted"}),
            )
            .0
        }

        /// One call of the built-in agent on its connection; returns the output of its step.
        fn call(&mut self, call_id: &str, method: &str, params: serde_json::Value) -> Output {
            let line = serde_json::to_vec(&serde_json::json!({
                "protocol": "fabric-desktop/1",
                "id": call_id,
                "method": method,
                "params": params
            }))
            .expect("a JSON value serializes");
            let request = match fabric_desktop_contracts::decode(
                fabric_desktop_contracts::Entry::AgentRequest,
                &line,
            ) {
                Ok(fabric_desktop_contracts::Frame::AgentRequest(request)) => request,
                other => panic!("not an agent request: {other:?}"),
            };
            self.handle(Input::Agent(fabric_broker_core::ports::AgentInput::Call {
                connection: crate::synthetic::SyntheticAgent::CONNECTION,
                request,
            }))
        }

        /// The bytes of the answer to `call_id` of `method` for `request_id` as the request is
        /// now, with the agent's status and `result`.
        fn answer_line(
            &mut self,
            call_id: &str,
            method: &str,
            request_id: &str,
            result: &serde_json::Value,
        ) -> String {
            let request = self.details(request_id)["request"].clone();
            let status = match request["status"]["state"].as_str() {
                Some("terminal_failure") => serde_json::json!({
                    "state": "terminal_failure",
                    "failure_code": request["status"]["failure"]["code"]
                }),
                Some("pending_approval") => serde_json::json!({
                    "state": "pending_approval",
                    "approval_expires_at": request["status"]["approval_expires_at"]
                }),
                _ => serde_json::json!({"state": request["status"]["state"]}),
            };
            let mut line = fabric_desktop_contracts::canonical(&serde_json::json!({
                "protocol": "fabric-desktop/1",
                "id": call_id,
                "method": method,
                "result": {
                    "request": {
                        "request_id": request_id,
                        "updated_at": request["updated_at"],
                        "status": status
                    },
                    "result": result
                }
            }));
            line.push('\n');
            line
        }
    }

    /// The lines of the agent frames in `output`, each with its connection.
    #[cfg(debug_assertions)]
    fn agent_lines(output: &Output) -> Vec<(u64, String)> {
        output
            .agent
            .iter()
            .map(|r| (r.connection.0, r.frame.to_line()))
            .collect()
    }

    /// The proof jobs in `output`.
    #[cfg(debug_assertions)]
    fn proof_jobs_of(output: &Output) -> Vec<ProofJob> {
        output
            .jobs
            .iter()
            .filter_map(|j| match j {
                Job::Prove(job) => Some(job.clone()),
                _ => None,
            })
            .collect()
    }

    /// e15 (E.1.12, E.1.4, B.4, B.5): in a practice run, an availability read of the practice
    /// calendar by the built-in agent, asked, approved for one request and proved by Isabelle
    /// (both scripted), is carried out by the practice provider and ends `reconciled`; its call
    /// and a status call carry a null result. `fabric_request_result` on it is proved on the
    /// read's grant and answered `completed` with the `Availability` result in its held answer:
    /// one busy interval, the seeded foreign event. A second `fabric_request_result` ends
    /// `terminal_failure` (`invalid_arguments`) with VC4's sentence and a null result. The
    /// frames' bytes are checked; the release's `observed_at` is taken from its frame, since
    /// the practice provider stamps it with the wall clock. The provider is asked once and
    /// dispatches nothing. It runs on a fixed clock.
    #[cfg(debug_assertions)]
    #[test]
    fn e15_an_availability_read_in_a_practice_run_is_released_once() {
        use crate::practice::{Faults, PracticeCalendar};
        use crate::synthetic::{ACCOUNT_ID, AGENT_ID, CALENDAR_ID, SyntheticAgent};
        use fabric_broker_core::ports::{AgentInput, ProverIdentity};
        use serde_json::{Value, json};

        const AVAILABILITY: &str = "fabric_calendar_availability";
        const RESULT: &str = "fabric_request_result";
        const STATUS: &str = "fabric_request_status";
        const DAY_MS: u64 = 86_400_000;
        const HOUR_MS: u64 = 3_600_000;
        let connection = SyntheticAgent::CONNECTION.0;

        let dir = TempDir::new("e15");
        let config = config(&dir.data(), true, None);
        let attachments = Attachments {
            prover: Some(ProverIdentity {
                kind: ProverKind::Isabelle,
                health: ProverStatus::Ready,
            }),
            provider: Some(ProviderKind::Practice),
        };
        // One reading of the clock; each later input is one millisecond after the one before.
        let t0 = now_ms();
        let (broker, _) = Broker::start(
            opener(&config),
            fabric_broker_core::Settings::cd_w04(build_label(&config)),
            attachments,
            Box::new(|_, _| None),
            t0,
        )
        .unwrap_or_else(|e| panic!("the broker starts: {e}"));
        let mut run = Fixed {
            broker,
            now: t0,
            owner_ids: 0,
        };
        let calendar = PracticeCalendar::new(t0, Faults::default());
        let mut provider = calendar.provider();
        run.now += 1;
        let seeded = run.broker.seed(&SyntheticAgent::seed(), run.now);
        assert!(seeded.halt.is_none(), "{:?}", seeded.halt);
        let _ = run.handle(Input::Agent(AgentInput::Connect {
            connection: SyntheticAgent::CONNECTION,
            agent_id: Id::new(AGENT_ID).expect("an id"),
        }));

        // The day of the seeded foreign event: seven days after t0, from 09:00 to 10:00 UTC.
        let day = (t0 / DAY_MS + 7) * DAY_MS;
        let stamp = |ms: u64| json!(fabric_broker_core::format_timestamp(ms));
        let params = json!({
            "account_id": ACCOUNT_ID,
            "calendar_ids": [CALENDAR_ID],
            "window": {"start": stamp(day), "end": stamp(day + DAY_MS)},
            "task": "Find a free hour."
        });

        // The read asks the owner: its call is answered with the card's state.
        let called = run.call("read-1", AVAILABILITY, params);
        let classification = proof_jobs_of(&called);
        assert_eq!(classification.len(), 1);
        assert_eq!(classification[0].purpose, ProofPurpose::Classification);
        let read = classification[0].request_id.as_str().to_owned();
        let asked = run.handle(Input::ProofDone(need_approval(&classification[0])));
        let line = run.answer_line("read-1", AVAILABILITY, &read, &Value::Null);
        assert!(line.contains("\"pending_approval\""), "{line}");
        assert_eq!(agent_lines(&asked), vec![(connection, line)]);

        // The owner approves it for one request; Isabelle permits it on the new grant.
        let request = run.details(&read)["request"].clone();
        let (approval, approved) = run.owner(
            "decide_request",
            json!({
                "request_id": read,
                "request_digest": request["request_digest"],
                "expected_revision": request["revision"],
                "decision": "approve",
                "selected": null,
                "duration": {"kind": "one_request"}
            }),
        );
        let grant = Id::new(
            approval["approval"]["grant_id"]
                .as_str()
                .expect("the approval names its grant"),
        )
        .expect("an id");
        let fresh = proof_jobs_of(&approved);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].purpose, ProofPurpose::FreshPermit);
        let permitted = run.handle(Input::ProofDone(permit(&fresh[0], &grant)));
        assert!(
            permitted.agent.is_empty(),
            "the read's call was answered twice"
        );

        // The practice provider carries out the one read order; the read ends `reconciled`.
        let mut orders = Vec::new();
        for job in permitted.jobs {
            match ProviderOrder::of(job) {
                Ok(order @ ProviderOrder::Read(_)) => orders.push(order),
                Ok(_) => panic!("an order for the provider that is not a read"),
                Err(_) => panic!("a proof started after the read's fresh permit"),
            }
        }
        assert_eq!(orders.len(), 1, "expected one read order");
        let until = Instant::now() + Duration::from_millis(PROVIDER_CALL_MS);
        let answer = input_of(carry_out(&mut provider, &orders[0], until)).expect("an input");
        assert!(matches!(answer, Input::ReadDone(_)), "not a read's answer");
        let stored = run.handle(answer);
        assert!(
            stored.agent.is_empty(),
            "the read's call was answered twice"
        );
        assert!(stored.jobs.is_empty(), "the stored read started a job");
        assert_eq!(
            run.details(&read)["request"]["status"]["state"],
            json!("reconciled")
        );
        assert_eq!((calendar.calls(), calendar.dispatches()), (1, 0));

        // A status call on the read carries `reconciled` and a null result.
        let polled = run.call("status-1", STATUS, json!({"request_id": read}));
        let line = run.answer_line("status-1", STATUS, &read, &Value::Null);
        assert!(line.contains("\"reconciled\""), "{line}");
        assert_eq!(agent_lines(&polled), vec![(connection, line)]);

        // The release: proved on the read's grant, answered `completed` with the result.
        let called = run.call("result-1", RESULT, json!({"request_id": read}));
        assert!(
            called.agent.is_empty(),
            "the result request was answered early"
        );
        let classification = proof_jobs_of(&called);
        assert_eq!(classification.len(), 1);
        assert_eq!(classification[0].purpose, ProofPurpose::Classification);
        assert!(classification[0].facts.result_held);
        assert!(
            classification[0]
                .facts
                .grants
                .iter()
                .any(|g| g.grant.grant_id == grant && !g.ended && !g.used),
            "the read's grant is not offered to its release"
        );
        let release = classification[0].request_id.as_str().to_owned();
        let allowed = run.handle(Input::ProofDone(permit(&classification[0], &grant)));
        assert!(
            allowed.agent.is_empty(),
            "the result request was answered early"
        );
        let fresh = proof_jobs_of(&allowed);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].purpose, ProofPurpose::FreshPermit);
        let released = run.handle(Input::ProofDone(permit(&fresh[0], &grant)));
        assert!(released.jobs.is_empty(), "the release started a job");
        assert_eq!(released.agent.len(), 1, "{:?}", agent_lines(&released));
        let frame = released.agent[0].frame.to_value();
        let observed_at = frame["result"]["result"]["observed_at"].clone();
        assert!(observed_at.is_string(), "{frame}");
        let result = json!({
            "kind": "availability",
            "observed_at": observed_at,
            "busy": [{
                "calendar_id": CALENDAR_ID,
                "start": stamp(day + 9 * HOUR_MS),
                "end": stamp(day + 10 * HOUR_MS)
            }]
        });
        let line = run.answer_line("result-1", RESULT, &release, &result);
        assert!(line.contains("\"completed\""), "{line}");
        assert_eq!(agent_lines(&released), vec![(connection, line)]);
        assert_eq!(
            run.details(&read)["releases"].as_array().map(Vec::len),
            Some(1)
        );

        // A second release ends `terminal_failure` at validation with VC4's sentence.
        let again = run.call("result-2", RESULT, json!({"request_id": read}));
        assert!(
            proof_jobs_of(&again).is_empty(),
            "a refused request was proved"
        );
        assert_eq!(again.agent.len(), 1, "{:?}", agent_lines(&again));
        let second = again.agent[0].frame.to_value()["result"]["request"]["request_id"]
            .as_str()
            .expect("the answer names its request")
            .to_owned();
        let line = run.answer_line("result-2", RESULT, &second, &Value::Null);
        assert!(line.contains("\"terminal_failure\""), "{line}");
        assert_eq!(agent_lines(&again), vec![(connection, line)]);
        let status = run.details(&second)["request"]["status"].clone();
        assert_eq!(status["failure"]["code"], json!("invalid_arguments"));
        assert_eq!(
            status["failure"]["explanation"],
            json!("No result is held for that request.")
        );
        assert_eq!((calendar.calls(), calendar.dispatches()), (1, 0));
    }

    /// The plan of a practice run built by hand, with no prover and no listener: the practice
    /// calendar `practice` and the synthetic agent `agent`. The seed tests build it so, since
    /// the practice account's seed asks nothing of a prover.
    #[cfg(debug_assertions)]
    fn hand_plan(
        config: &Config,
        practice: Option<crate::practice::PracticeCalendar>,
        agent: Option<crate::synthetic::SyntheticAgent>,
    ) -> Plan {
        Plan {
            prover: ProverChoice::None,
            work_dir: config.data_dir.join("prover"),
            practice,
            agent,
            listener: None,
        }
    }

    /// What a store holds of the seeds, read once the broker that held it is dropped.
    #[cfg(debug_assertions)]
    #[derive(Debug)]
    struct Stored {
        /// The ledger's last row.
        head: u64,
        /// `revocation_epoch`.
        epoch: u64,
        /// The practice account's record.
        account: Option<fabric_desktop_contracts::owner::Account>,
        /// Whether the synthetic agent has an agents row.
        agent: bool,
    }

    /// What the store of `config` holds of the seeds; the store must be free.
    #[cfg(debug_assertions)]
    fn stored(config: &Config) -> Stored {
        let now = i64::try_from(now_ms()).unwrap();
        let store = (opener(config))(now).expect("the store opens");
        let account = Id::new(crate::synthetic::ACCOUNT_ID).expect("an id");
        let agent = Id::new(crate::synthetic::AGENT_ID).expect("an id");
        store
            .read(|r| {
                Ok(Stored {
                    head: r.meta()?.ledger_head_seq,
                    epoch: r.counters()?.revocation_epoch,
                    account: r.account(&account)?,
                    agent: r.agent(&agent)?.is_some(),
                })
            })
            .expect("the store reads")
    }

    /// A run of `plan` on `config`'s store with the clock read at each step: the start settled,
    /// one tick, and, when `subscribe` holds, a snapshot and a subscribe at its cursor, each in
    /// its own turn. Then the shell stops and the broker is dropped, so the store is free.
    /// Whether the shell seeded the practice account after the tick, and at the end.
    #[cfg(debug_assertions)]
    fn seed_run(config: &Config, plan: Plan, subscribe: bool) -> (bool, bool) {
        use serde_json::json;

        let (mut broker, started) = start(config, &plan);
        assert!(broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.settle(&mut broker, started, now_ms()).unwrap();
        shell.turn(&mut broker, Input::Tick, now_ms()).unwrap();
        let after_tick = shell.practice_seeded;
        if subscribe {
            let snapshot = owner(&mut shell, &mut broker, "seed-1", "get_snapshot", json!({}));
            let cursor = snapshot["cursor"].clone();
            owner(
                &mut shell,
                &mut broker,
                "seed-2",
                "subscribe",
                json!({ "cursor": cursor }),
            );
        }
        let at_end = shell.practice_seeded;
        assert!(shell.stop(&events));
        drop(broker);
        (after_tick, at_end)
    }

    /// e06 (E.1.12, E.1.3, R6-105): a practice run with no synthetic agent, the test key and a
    /// temporary directory, and no `subscribe`: after one turn the store holds the practice
    /// account, `synthetic-account` with its one selected calendar named
    /// "Practice calendar (test build)", at revision 1, and no `synthetic-agent`. Against a
    /// control run on a fresh store without the practice calendar, the ledger has one row more
    /// (the one `broker.seed` commit) and `revocation_epoch` one raise more. A restart of both
    /// on their directories writes the seed's row again in neither: the differences stay one.
    /// The plans are built by hand (no prover), so this runs on every system.
    #[cfg(debug_assertions)]
    #[test]
    fn e06_a_practice_run_without_the_synthetic_agent_seeds_the_practice_account_once() {
        use crate::practice::{Faults, PRACTICE_CALENDAR_NAME, PracticeCalendar};

        let practice_dir = TempDir::new("e06-practice");
        let control_dir = TempDir::new("e06-control");
        let practice = config(&practice_dir.data(), false, None);
        let control = config(&control_dir.data(), false, None);
        let calendar = || Some(PracticeCalendar::new(now_ms(), Faults::default()));

        assert_eq!(
            seed_run(&practice, hand_plan(&practice, calendar(), None), false),
            (true, true)
        );
        assert_eq!(
            seed_run(&control, hand_plan(&control, None, None), false),
            (false, false)
        );
        let (first, base) = (stored(&practice), stored(&control));
        assert_eq!(first.head, base.head + 1, "{first:?} {base:?}");
        assert_eq!(first.epoch, base.epoch + 1, "{first:?} {base:?}");
        assert_eq!(base.account, None);
        let account = first.account.clone().expect("the practice account");
        assert_eq!(account, crate::practice::account());
        assert_eq!(account.revision.get(), 1);
        assert_eq!(account.calendars.len(), 1);
        assert_eq!(account.calendars[0].name.as_str(), PRACTICE_CALENDAR_NAME);
        assert!(account.calendars[0].selected);
        assert!(
            !first.agent,
            "the practice seed carried the synthetic agent"
        );

        // A restart on the same directories: the account exists, so the seed writes nothing.
        assert_eq!(
            seed_run(&practice, hand_plan(&practice, calendar(), None), false),
            (true, true)
        );
        assert_eq!(
            seed_run(&control, hand_plan(&control, None, None), false),
            (false, false)
        );
        let (again, base_again) = (stored(&practice), stored(&control));
        assert_eq!(
            again.head - first.head,
            base_again.head - base.head,
            "the restart wrote the seed again"
        );
        assert_eq!(again.epoch, first.epoch);
        assert_eq!(base_again.epoch, base.epoch);
        assert_eq!(again.account, first.account);
        assert!(!again.agent);
    }

    /// e07 (E.1.12, E.1.3, ED3, R6-98, R6-105): a practice run with the synthetic agent. The
    /// shell seeds the practice account at the first turn, and the synthetic agent's seed at the
    /// subscribe adds only its agent: the account is at revision 1 (one `AccountPut`) under the
    /// practice calendar's name, the epoch is raised once (as in a control run whose synthetic
    /// agent seeds the account itself), and the ledger has one row more than that control (the
    /// shell's seed). The same holds when the `subscribe` that starts the synthetic agent is
    /// the frame that reopens the store: the seed after that frame comes before the synthetic
    /// agent's tick.
    #[cfg(debug_assertions)]
    #[test]
    fn e07_with_the_synthetic_agent_the_practice_seed_wins_also_at_a_reopen() {
        use crate::practice::{Faults, PRACTICE_CALENDAR_NAME, PracticeCalendar};
        use crate::synthetic::SyntheticAgent;
        use fabric_broker_core::REOPEN_INTERVAL_MS;
        use serde_json::json;

        let practice_dir = TempDir::new("e07-practice");
        let control_dir = TempDir::new("e07-control");
        let bare_dir = TempDir::new("e07-bare");
        let practice = config(&practice_dir.data(), true, None);
        let control = config(&control_dir.data(), true, None);
        let bare = config(&bare_dir.data(), false, None);
        let calendar = PracticeCalendar::new(now_ms(), Faults::default());
        let plan = hand_plan(
            &practice,
            Some(calendar.clone()),
            Some(SyntheticAgent::practice(calendar, false)),
        );
        assert_eq!(seed_run(&practice, plan, true), (true, true));
        let plan = hand_plan(&control, None, Some(SyntheticAgent::new()));
        assert_eq!(seed_run(&control, plan, true), (false, false));
        assert_eq!(
            seed_run(&bare, hand_plan(&bare, None, None), true),
            (false, false)
        );
        let (seeded, base, fresh) = (stored(&practice), stored(&control), stored(&bare));
        assert!(seeded.agent && base.agent && !fresh.agent);
        assert_eq!(seeded.head, base.head + 1, "{seeded:?} {base:?}");
        assert_eq!(seeded.epoch, fresh.epoch + 1, "{seeded:?} {fresh:?}");
        assert_eq!(base.epoch, fresh.epoch + 1, "{base:?} {fresh:?}");
        assert_eq!(seeded.account, Some(crate::practice::account()));
        assert_eq!(
            base.account.expect("the control's account").calendars[0]
                .name
                .as_str(),
            "Synthetic calendar (test build)"
        );

        // The reopen: the store is held at the start, so the first turn seeds nothing; the
        // subscribe after the reopen interval reopens it, and the practice seed comes before
        // the synthetic agent's.
        let dir = TempDir::new("e07-reopen");
        let config = config(&dir.data(), true, None);
        let held = (opener(&config))(0).expect("the test holds the store");
        let (cursor, epoch) = held
            .read(|r| Ok((r.meta()?.notice_sequence, r.counters()?.revocation_epoch)))
            .expect("the held store reads");
        let calendar = PracticeCalendar::new(now_ms(), Faults::default());
        let plan = hand_plan(
            &config,
            Some(calendar.clone()),
            Some(SyntheticAgent::practice(calendar, false)),
        );
        let t0 = now_ms();
        let (mut broker, started) = start(&config, &plan);
        assert!(!broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.settle(&mut broker, started, t0).unwrap();
        shell.turn(&mut broker, Input::Tick, t0).unwrap();
        assert!(!shell.practice_seeded);
        drop(held);
        let at = t0 + REOPEN_INTERVAL_MS + 1_000;
        owner_at(
            &mut shell,
            &mut broker,
            "reopen-1",
            "subscribe",
            json!({ "cursor": cursor }),
            at,
        );
        assert!(broker.store_ready() && broker.subscribed());
        assert!(shell.practice_seeded);
        assert!(shell.stop(&events));
        drop(broker);
        let reopened = stored(&config);
        assert!(reopened.agent, "the synthetic agent was not seeded");
        assert_eq!(reopened.epoch, epoch + 1);
        let account = reopened.account.expect("the practice account");
        assert_eq!(account, crate::practice::account());
        assert_eq!(account.calendars[0].name.as_str(), PRACTICE_CALENDAR_NAME);
    }

    /// e08 (E.1.12): a practice run with no synthetic agent, row 4 of `Plan::of`, subscribed and
    /// with the prover `Ready`, turned for 10 s of injected time: the shell seeds the practice
    /// account, and nothing proposes. No request notice is written, the snapshot holds no
    /// request, and the practice calendar is asked nothing. The plan and the build label are
    /// row 4's; only the prover is replaced by hand: the plan starts no Isabelle worker, and the
    /// broker is told the Isabelle prover is `Ready`.
    #[cfg(debug_assertions)]
    #[test]
    fn e08_a_practice_run_without_the_synthetic_agent_proposes_nothing() {
        use fabric_broker_core::ports::ProverIdentity;
        use serde_json::json;

        let dir = TempDir::new("e08");
        let config = config(&dir.data(), false, Some(nowhere(&dir.0)));
        assert_eq!(
            build_label(&config),
            format!("{} CD-W04 practice", env!("CARGO_PKG_VERSION"))
        );
        let plan = Plan {
            prover: ProverChoice::None,
            ..plan_of(&config, now_ms())
        };
        assert!(plan.agent.is_none());
        let calendar = plan
            .practice
            .clone()
            .expect("row 4 has the practice calendar");
        let attachments = Attachments {
            prover: Some(ProverIdentity {
                kind: ProverKind::Isabelle,
                health: ProverStatus::Ready,
            }),
            ..plan.attachments()
        };
        assert_eq!(attachments.provider, Some(ProviderKind::Practice));
        let t0 = now_ms();
        let (mut broker, started) = Broker::start(
            opener(&config),
            fabric_broker_core::Settings::cd_w04(build_label(&config)),
            attachments,
            Box::new(|_, _| None),
            t0,
        )
        .unwrap_or_else(|e| panic!("the broker starts: {e}"));
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.settle(&mut broker, started, t0).unwrap();
        let snapshot = owner_at(
            &mut shell,
            &mut broker,
            "e08-1",
            "get_snapshot",
            json!({}),
            t0,
        );
        assert_eq!(snapshot["health"]["prover"], json!("ready"), "{snapshot}");
        let cursor = snapshot["cursor"].clone();
        owner_at(
            &mut shell,
            &mut broker,
            "e08-2",
            "subscribe",
            json!({ "cursor": cursor }),
            t0,
        );
        assert!(broker.subscribed() && shell.practice_seeded);
        for step in 1..=20 {
            shell
                .turn(&mut broker, Input::Tick, t0 + step * 500)
                .unwrap();
        }
        let snapshot = owner_at(
            &mut shell,
            &mut broker,
            "e08-3",
            "get_snapshot",
            json!({}),
            t0 + 10_000,
        );
        assert_eq!(snapshot["requests"], json!([]), "{snapshot}");
        assert_eq!(
            snapshot["accounts"].as_array().map(Vec::len),
            Some(1),
            "{snapshot}"
        );
        let requests = shell
            .stdout_mut()
            .split(|b| *b == b'\n')
            .filter_map(|l| serde_json::from_slice::<serde_json::Value>(l).ok())
            .filter(|v| v["change"]["kind"] == "request")
            .count();
        assert_eq!(requests, 0, "a request notice was written");
        assert!(shell.stop(&events));
        assert_eq!((calendar.calls(), calendar.dispatches()), (0, 0));
    }

    /// e09 (E.1.12, E.1.3, W04 D12): a practice run whose store another holder keeps at the
    /// start: the shell seeds nothing and `practice_seeded` stays false, also after a turn.
    /// Once the store is free, the owner frame after the reopen interval reopens it; that
    /// frame is answered before the seed, which comes after it in the same turn, once. Later
    /// turns seed nothing more: the account stays at revision 1 and the epoch is raised once.
    #[cfg(debug_assertions)]
    #[test]
    fn e09_a_store_unavailable_at_start_is_seeded_once_after_its_reopen() {
        use crate::practice::{Faults, PracticeCalendar};
        use fabric_broker_core::REOPEN_INTERVAL_MS;
        use serde_json::json;

        let dir = TempDir::new("e09");
        let config = config(&dir.data(), false, None);
        let held = (opener(&config))(0).expect("the test holds the store");
        let account_id = Id::new(crate::synthetic::ACCOUNT_ID).expect("an id");
        let epoch = held
            .read(|r| Ok(r.counters()?.revocation_epoch))
            .expect("the held store reads");
        let plan = hand_plan(
            &config,
            Some(PracticeCalendar::new(now_ms(), Faults::default())),
            None,
        );
        let t0 = now_ms();
        let (mut broker, started) = start(&config, &plan);
        assert!(!broker.store_ready());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.settle(&mut broker, started, t0).unwrap();
        assert!(!shell.practice_seeded);
        shell.turn(&mut broker, Input::Tick, t0 + 1).unwrap();
        assert!(!shell.practice_seeded);
        let account = held
            .read(|r| r.account(&account_id))
            .expect("the held store reads");
        assert_eq!(account, None, "seeded while the store was held");
        drop(held);

        let at = t0 + REOPEN_INTERVAL_MS + 1_000;
        let snapshot = owner_at(
            &mut shell,
            &mut broker,
            "e09-1",
            "get_snapshot",
            json!({}),
            at,
        );
        assert!(broker.store_ready());
        assert_eq!(snapshot["accounts"], json!([]), "seeded before the frame");
        assert!(shell.practice_seeded);
        let snapshot = owner_at(
            &mut shell,
            &mut broker,
            "e09-2",
            "get_snapshot",
            json!({}),
            at + 1,
        );
        assert_eq!(
            snapshot["accounts"].as_array().map(Vec::len),
            Some(1),
            "{snapshot}"
        );
        shell.turn(&mut broker, Input::Tick, at + 2).unwrap();
        assert!(shell.practice_seeded);
        assert!(shell.stop(&events));
        drop(broker);
        let seeded = stored(&config);
        assert_eq!(seeded.account, Some(crate::practice::account()));
        assert_eq!(seeded.epoch, epoch + 1);
        assert!(!seeded.agent);
    }

    /// e10 (E.1.12, R6-108): an agent enrolled by the owner's path, not the built-in agent, acts
    /// on the practice calendar, in process with the Isabelle kind and the practice provider
    /// attached and its proofs scripted. The owner adds it; it says hello and proves a fixed
    /// key with the bridge's own frames on a listener connection id and is pending; the owner
    /// approves it by its pairing code; it proves again on a second connection and its session
    /// starts, told practice both times. Its create on the practice account asks the owner, is
    /// approved for one request and permitted, is carried out by the real practice provider
    /// and ends `reconciled`; the practice calendar holds the event as Fabric's, made by that
    /// request. It runs on a fixed clock; the practice account is seeded first, as the shell
    /// seeds it. The configuration is row 4's, and so are the practice calendar, the provider's
    /// kind and the build label; only the prover's health is set by hand to `Ready`.
    #[cfg(debug_assertions)]
    #[test]
    fn e10_an_agent_the_owner_approved_creates_on_the_practice_calendar() {
        use crate::synthetic::{ACCOUNT_ID, CALENDAR_ID};
        use fabric_broker_core::ports::{AgentInput, ConnectionId, ProverIdentity};
        use fabric_mcp_bridge::broker::handshake::{
            HelloAnswer, ProveAnswer, hello_line, prove_line, read_hello_answer, read_prove_answer,
            signature,
        };
        use fabric_mcp_bridge::broker::key::AgentKey;
        use serde_json::json;

        /// The first id the listener gives a connection; on a system with no listener, the
        /// same number.
        #[cfg(unix)]
        const FIRST: u64 = crate::listener::FIRST_LISTENER_CONNECTION;
        #[cfg(not(unix))]
        const FIRST: u64 = 1 << 32;
        const CREATE: &str = "fabric_calendar_propose_create";
        const DAY_MS: u64 = 86_400_000;
        const HOUR_MS: u64 = 3_600_000;

        /// One line of `connection` as the listener hands it over, without its line feed.
        fn line(run: &mut Fixed, connection: ConnectionId, text: &str) -> Output {
            run.handle(Input::Agent(AgentInput::Line {
                connection,
                line: text.trim_end_matches('\n').as_bytes().to_vec(),
            }))
        }

        /// The one frame `output` holds for `connection`, as a line without its line feed, as
        /// the bridge reads it.
        fn answer(output: &Output, connection: ConnectionId) -> String {
            let lines: Vec<String> = output
                .agent
                .iter()
                .filter(|r| r.connection == connection)
                .map(|r| r.frame.to_line().trim_end_matches('\n').to_owned())
                .collect();
            assert_eq!(lines.len(), 1, "{lines:?}");
            lines[0].clone()
        }

        /// The handshake on `connection`: hello, then prove the key; the prove's output and
        /// what the bridge reads in its answer.
        fn handshake(
            run: &mut Fixed,
            connection: ConnectionId,
            agent: &Id,
            key: &AgentKey,
        ) -> (Output, ProveAnswer) {
            let frame = Id::new("hello-1").expect("an id");
            let said = line(run, connection, &hello_line(&frame, agent, key));
            let HelloAnswer::Nonce(nonce) =
                read_hello_answer(answer(&said, connection).as_bytes(), &frame)
            else {
                panic!("no nonce");
            };
            let frame = Id::new("prove-1").expect("an id");
            let proved = line(
                run,
                connection,
                &prove_line(&frame, signature(key, agent, &nonce)),
            );
            let read = read_prove_answer(answer(&proved, connection).as_bytes(), &frame, true);
            (proved, read)
        }

        let dir = TempDir::new("e10");
        let config = config(&dir.data(), false, Some(nowhere(&dir.0)));
        assert_eq!(
            build_label(&config),
            format!("{} CD-W04 practice", env!("CARGO_PKG_VERSION"))
        );
        let t0 = now_ms();
        let plan = plan_of(&config, t0);
        assert!(plan.agent.is_none());
        let attachments = Attachments {
            prover: Some(ProverIdentity {
                kind: ProverKind::Isabelle,
                health: ProverStatus::Ready,
            }),
            ..plan.attachments()
        };
        assert_eq!(attachments.provider, Some(ProviderKind::Practice));
        let (broker, _) = Broker::start(
            opener(&config),
            fabric_broker_core::Settings::cd_w04(build_label(&config)),
            attachments,
            Box::new(|_, _| None),
            t0,
        )
        .unwrap_or_else(|e| panic!("the broker starts: {e}"));
        let mut run = Fixed {
            broker,
            now: t0,
            owner_ids: 0,
        };
        let calendar = plan.practice.expect("row 4 has the practice calendar");
        let mut provider = calendar.provider();
        run.now += 1;
        let seeded = run.broker.seed(&crate::practice::seed(), run.now);
        assert!(seeded.halt.is_none(), "{:?}", seeded.halt);

        // The owner adds the agent; it proves its key and is pending, told practice.
        let key = AgentKey::from_seed(&[7; 32]);
        let (added, _) = run.owner(
            "add_agent",
            json!({"registered_name": "Practice test agent", "client": "claude_code"}),
        );
        let agent = Id::new(added["agent"]["agent_id"].as_str().expect("an id")).expect("an id");
        assert_ne!(agent.as_str(), crate::synthetic::AGENT_ID);
        let first = ConnectionId(FIRST);
        let (proved, read) = handshake(&mut run, first, &agent, &key);
        assert_eq!(read, ProveAnswer::Pending { practice: true });
        assert!(
            proved.close.contains(&first),
            "the core did not close the pending agent's connection"
        );
        let _ = run.handle(Input::Agent(AgentInput::Disconnect { connection: first }));

        // The owner approves it by its pairing code; on a second connection its session starts.
        let (snapshot, _) = run.owner("get_snapshot", json!({}));
        let view = snapshot["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .find(|a| a["agent_id"] == json!(agent.as_str()))
            .cloned()
            .expect("the agent in the snapshot");
        run.owner(
            "approve_agent",
            json!({"agent_id": agent.as_str(), "expected_revision": view["revision"],
                   "pairing_code": view["pairing_code"]}),
        );
        let second = ConnectionId(FIRST + 1);
        let (proved, read) = handshake(&mut run, second, &agent, &key);
        assert_eq!(read, ProveAnswer::Approved { practice: true });
        assert!(proved.bound.contains(&second), "the session did not start");

        // A create on the practice calendar, a week ahead from 11:00 to 12:00 UTC.
        let start_ms = (t0 / DAY_MS + 7) * DAY_MS + 11 * HOUR_MS;
        let at = |ms: u64| {
            let text = fabric_broker_core::format_timestamp(ms);
            json!({"date_time": format!("{}+00:00", &text.as_str()[..19]), "zone": "Etc/UTC"})
        };
        let mut call = fabric_desktop_contracts::canonical(&json!({
            "protocol": "fabric-desktop/1", "id": "create-1", "method": CREATE,
            "params": {
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {
                    "title": "Practice test block",
                    "start": at(start_ms),
                    "end": at(start_ms + HOUR_MS),
                    "description": null,
                    "location": null
                },
                "task": "Please hold an hour."
            }
        }));
        call.push('\n');
        let called = line(&mut run, second, &call);
        let classification = proof_jobs_of(&called);
        assert_eq!(classification.len(), 1, "{:?}", agent_lines(&called));
        assert_eq!(classification[0].purpose, ProofPurpose::Classification);
        let create = classification[0].request_id.as_str().to_owned();
        let asked = run.handle(Input::ProofDone(need_approval(&classification[0])));
        assert!(
            answer(&asked, second).contains("\"pending_approval\""),
            "the card's state was not the call's answer"
        );

        // The owner approves it for one request; Isabelle permits it on the new grant.
        let request = run.details(&create)["request"].clone();
        let (approval, approved) = run.owner(
            "decide_request",
            json!({
                "request_id": create,
                "request_digest": request["request_digest"],
                "expected_revision": request["revision"],
                "decision": "approve",
                "selected": null,
                "duration": {"kind": "one_request"}
            }),
        );
        let grant = Id::new(
            approval["approval"]["grant_id"]
                .as_str()
                .expect("the approval names its grant"),
        )
        .expect("an id");
        let fresh = proof_jobs_of(&approved);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].purpose, ProofPurpose::FreshPermit);
        let permitted = run.handle(Input::ProofDone(permit(&fresh[0], &grant)));

        // The practice provider carries out the one dispatch; the create ends `reconciled`.
        let mut orders = Vec::new();
        for job in permitted.jobs {
            match ProviderOrder::of(job) {
                Ok(order @ ProviderOrder::Dispatch(_)) => orders.push(order),
                Ok(_) => panic!("an order for the provider that is not a dispatch"),
                Err(_) => panic!("a proof started after the create's fresh permit"),
            }
        }
        assert_eq!(orders.len(), 1, "expected one dispatch");
        let until = Instant::now() + Duration::from_millis(PROVIDER_CALL_MS);
        let done = input_of(carry_out(&mut provider, &orders[0], until)).expect("an input");
        assert!(
            matches!(done, Input::Attempt(..)),
            "not an attempt's answer"
        );
        let _ = run.handle(done);
        assert_eq!(
            run.details(&create)["request"]["status"]["state"],
            json!("reconciled")
        );
        assert_eq!(calendar.dispatches(), 1);
        let event = calendar
            .event_of_request(&Id::new(&create).expect("an id"))
            .expect("the practice calendar holds the created event");
        assert!(event.fabric_created && !event.deleted, "{event:?}");
        assert_eq!(
            event.request_id.as_ref().map(Id::as_str),
            Some(create.as_str())
        );
    }

    /// o03 (B.13, R4-16, R4-17): `route` stamps a dispatch when it leaves `Output.jobs`, so the
    /// `until` the worker gets lies between the stamps around the call plus `PROVIDER_CALL_MS`.
    /// An order whose `until` has passed when the worker takes it is not started; one in time
    /// is carried out.
    #[cfg(debug_assertions)]
    #[test]
    fn a_dispatch_is_stamped_at_routing_and_a_passed_bound_starts_nothing() {
        use crate::practice::testing::order;
        use crate::practice::{FOREIGN_EVENT_ID, Faults, PracticeCalendar};
        use crate::synthetic::{ACCOUNT_ID, CALENDAR_ID};
        use fabric_broker_core::ports::AttemptReport;

        let dir = TempDir::new("stamp");
        let config = config(&dir.data(), false, None);
        let plan = plan_of(&config, 0);
        let (broker, _) = start(&config, &plan);
        let (sender, _events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        let (jobs, received) = mpsc::channel::<ProviderJob>();
        shell.provider = Some(jobs);

        let action = serde_json::from_value(serde_json::json!({
            "tool": "fabric_calendar_propose_delete",
            "arguments": {
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {"event_id": FOREIGN_EVENT_ID, "revision": "1"},
                "send_updates": "none",
                "task": "test"
            }
        }))
        .expect("a valid test action");
        let sent = order("request-a", "effect-a", action);
        let before = Instant::now();
        shell.route(&broker, vec![Job::Dispatch(sent.clone())]);
        let after = Instant::now();
        let job = received.try_recv().expect("the order reached the worker");
        let ProviderOrder::Dispatch(routed) = &job.order else {
            panic!("a dispatch");
        };
        assert_eq!(routed, &sent);
        let bound = Duration::from_millis(PROVIDER_CALL_MS);
        assert!(before + bound <= job.until, "stamped before routing");
        assert!(job.until <= after + bound, "stamped after routing");

        let calendar = PracticeCalendar::new(now_ms(), Faults::default());
        let mut provider = calendar.provider();
        let Event::Attempt(late, _) = carry_out(&mut provider, &job.order, Instant::now()) else {
            panic!("an attempt's answer");
        };
        assert_eq!(
            late.report,
            AttemptReport::Transient {
                retry_after_ms: None
            }
        );
        let foreign = calendar.event(FOREIGN_EVENT_ID).expect("there");
        assert!(!foreign.deleted);
        assert_eq!(foreign.revision, "1");

        let Event::Attempt(done, _) = carry_out(&mut provider, &job.order, job.until) else {
            panic!("an attempt's answer");
        };
        assert!(
            matches!(done.report, AttemptReport::Applied { .. }),
            "{:?}",
            done.report
        );
        assert!(calendar.event(FOREIGN_EVENT_ID).expect("there").deleted);
    }

    /// o03 (B.13, R4-16, R4-17): the worker thread passes each job's own `until` to the
    /// provider. A job whose `until` has passed starts nothing; the next one, in time, is
    /// carried out.
    #[cfg(debug_assertions)]
    #[test]
    fn the_provider_worker_passes_each_jobs_bound() {
        use crate::practice::testing::order;
        use crate::practice::{FOREIGN_EVENT_ID, Faults, PracticeCalendar};
        use crate::synthetic::{ACCOUNT_ID, CALENDAR_ID};
        use fabric_broker_core::ports::AttemptReport;

        let action = serde_json::from_value(serde_json::json!({
            "tool": "fabric_calendar_propose_delete",
            "arguments": {
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {"event_id": FOREIGN_EVENT_ID, "revision": "1"},
                "send_updates": "none",
                "task": "test"
            }
        }))
        .expect("a valid test action");
        let sent = order("request-a", "effect-a", action);
        let calendar = PracticeCalendar::new(now_ms(), Faults::default());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let jobs = spawn_provider(Box::new(calendar.provider()), sender);
        let wait = Duration::from_secs(60);

        jobs.send(ProviderJob {
            order: ProviderOrder::Dispatch(sent.clone()),
            until: Instant::now(),
        })
        .expect("the worker runs");
        let Ok(Event::Attempt(late, _)) = events.recv_timeout(wait) else {
            panic!("an attempt's answer");
        };
        assert_eq!(
            late.report,
            AttemptReport::Transient {
                retry_after_ms: None
            }
        );
        assert!(!calendar.event(FOREIGN_EVENT_ID).expect("there").deleted);

        jobs.send(ProviderJob {
            order: ProviderOrder::Dispatch(sent),
            until: Instant::now() + Duration::from_secs(60),
        })
        .expect("the worker runs");
        let Ok(Event::Attempt(done, _)) = events.recv_timeout(wait) else {
            panic!("an attempt's answer");
        };
        assert!(
            matches!(done.report, AttemptReport::Applied { .. }),
            "{:?}",
            done.report
        );
        assert!(calendar.event(FOREIGN_EVENT_ID).expect("there").deleted);
    }

    /// A provider that gives one fixed answer to a dispatch and one to a reconcile, and counts
    /// the views asked of it.
    #[cfg(debug_assertions)]
    struct Scripted {
        /// The answer to every dispatch.
        report: fabric_broker_core::ports::AttemptReport,
        /// The answer to every reconcile.
        read_back: ReadBack,
        /// The view it gives.
        view: EventView,
        /// The raw texts it was asked to view.
        viewed: Vec<Vec<u8>>,
    }

    #[cfg(debug_assertions)]
    impl Provider for Scripted {
        fn dispatch(&mut self, order: &DispatchOrder, _: Instant) -> AttemptDone {
            AttemptDone {
                order_id: order.order_id,
                request_id: order.request_id.clone(),
                effect_id: order.effect_id.clone(),
                attempt: order.attempt,
                report: self.report.clone(),
                finished_at_ms: 0,
                account_signal: None,
            }
        }
        fn observe(&mut self, _: &ObserveOrder, _: Instant) -> ObserveDone {
            panic!("no observe is played here")
        }
        fn read(&mut self, _: &ReadOrder, _: Instant) -> ReadDone {
            panic!("no read is played here")
        }
        fn reconcile(&mut self, order: &ReconcileOrder, _: Instant) -> ReconcileDone {
            ReconcileDone {
                order_id: order.order_id,
                read_back: self.read_back.clone(),
                finished_at_ms: 0,
                account_signal: None,
            }
        }
        fn list(&mut self, _: &ListOrder, _: Instant) -> ListDone {
            panic!("no list is played here")
        }
        fn view(
            &mut self,
            _: &fabric_broker_core::ports::CalendarTarget,
            raw: &[u8],
        ) -> Option<EventView> {
            self.viewed.push(raw.to_vec());
            Some(self.view.clone())
        }
    }

    /// R5-55: the provider worker asks the provider for its view of a returned event in two
    /// cases only, right after the answer, and hands the view on with it: an `Applied` that is
    /// not confirmed and returned an event, and a `Found` that does not match the approval of a
    /// create. A confirmed `Applied`, even with a stray returned event, an `Applied` that
    /// returned nothing, a matching `Found`, a differing `Found` of another tool and a
    /// `NotFound` ask for none.
    #[cfg(debug_assertions)]
    #[test]
    fn the_provider_is_asked_for_a_view_of_a_differing_applied_and_a_differing_create_only() {
        use crate::practice::testing::{id, order, target};
        use crate::synthetic::{ACCOUNT_ID, CALENDAR_ID};
        use fabric_broker_core::ports::{
            Notification, OrderProof, ReturnedEvent, SystemAction, system_action_digest,
        };
        use fabric_desktop_contracts::common::EventRef;
        use fabric_desktop_contracts::scalar::ProviderRef;

        let reference = |text: &str| ProviderRef::new(text).expect("a valid reference");
        let action = |tool: &str, arguments: serde_json::Value| {
            serde_json::from_value::<fabric_desktop_contracts::agent::Action>(
                serde_json::json!({"tool": tool, "arguments": arguments}),
            )
            .expect("a valid test action")
        };
        let time = |text: &str| serde_json::json!({"date_time": text, "zone": "Etc/UTC"});
        let create = action(
            "fabric_calendar_propose_create",
            serde_json::json!({
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {"title": "Block", "start": time("2026-11-27T16:00:00+00:00"),
                          "end": time("2026-11-27T17:00:00+00:00"),
                          "description": null, "location": null},
                "task": "test"
            }),
        );
        let update = action(
            "fabric_calendar_propose_update",
            serde_json::json!({
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {"event_id": "evt-1", "revision": "1"},
                "changes": {"title": "Block", "start": null, "end": null,
                            "description": null, "location": null},
                "send_updates": "none",
                "task": "test"
            }),
        );
        let reconcile = |action: &fabric_desktop_contracts::agent::Action, event: &str| {
            let system = SystemAction::Reconcile {
                calendar: target().calendar,
                event_id: reference(event),
            };
            ProviderOrder::Reconcile(ReconcileOrder {
                order_id: 2,
                request_id: id("request-c"),
                effect_id: id("effect-c"),
                target: target(),
                event_id: reference(event),
                action: action.clone(),
                approved_revision: None,
                proof: OrderProof::System {
                    proof_id: id("proof-1"),
                    action_digest: system_action_digest(&system),
                },
                deadline_ms: u64::MAX,
            })
        };
        let view = EventView {
            event_id: reference("evt-1"),
            revision: reference("2"),
            calendar_id: id(CALENDAR_ID),
            fabric_created: false,
            occurrence: None,
            time: None,
            title: None,
            location: None,
            description: None,
            attendees: None,
            organizer: None,
            own_response: None,
        };
        let applied = |confirmed: bool, returned: Option<&[u8]>| AttemptReport::Applied {
            event: Some(EventRef {
                event_id: reference("evt-1"),
                revision: reference("2"),
            }),
            confirmed,
            notification: Notification::NotRequested,
            returned: returned.map(|raw| ReturnedEvent {
                raw: raw.to_vec(),
                differs: vec!["title"],
            }),
        };
        let found = |matches_approved: bool| ReadBack::Found {
            revision: "2".to_owned(),
            matches_approved,
            evidence: b"found".to_vec(),
        };
        let dispatch = ProviderOrder::Dispatch(order("request-a", "effect-a", update.clone()));
        let cases = [
            (
                applied(false, Some(b"returned")),
                &dispatch,
                Some(b"returned".to_vec()),
            ),
            (applied(true, None), &dispatch, None),
            (applied(true, Some(b"stray")), &dispatch, None),
            (applied(false, None), &dispatch, None),
        ];
        for (index, (report, order, asked)) in cases.into_iter().enumerate() {
            let mut provider = Scripted {
                report,
                read_back: ReadBack::NotFound,
                view: view.clone(),
                viewed: Vec::new(),
            };
            let Event::Attempt(_, given) = carry_out(&mut provider, order, Instant::now()) else {
                panic!("an attempt's answer");
            };
            assert_eq!(
                provider.viewed,
                asked.iter().cloned().collect::<Vec<_>>(),
                "case {index}"
            );
            assert_eq!(
                given.map(|v| *v),
                asked.map(|_| view.clone()),
                "case {index}"
            );
        }
        let of_create = reconcile(&create, "0123456789abcdefghijklmnop");
        let of_update = reconcile(&update, "evt-1");
        let cases = [
            (found(false), &of_create, true),
            (found(true), &of_create, false),
            (found(false), &of_update, false),
            (found(true), &of_update, false),
            (ReadBack::NotFound, &of_create, false),
        ];
        for (index, (read_back, order, asked)) in cases.into_iter().enumerate() {
            let mut provider = Scripted {
                report: applied(true, None),
                read_back,
                view: view.clone(),
                viewed: Vec::new(),
            };
            let Event::Reconciled(_, given) = carry_out(&mut provider, order, Instant::now())
            else {
                panic!("a reconcile answer");
            };
            let expected: Vec<Vec<u8>> = if asked {
                vec![b"found".to_vec()]
            } else {
                Vec::new()
            };
            assert_eq!(provider.viewed, expected, "case {index}");
            assert_eq!(
                given.map(|v| *v),
                asked.then(|| view.clone()),
                "case {index}"
            );
        }
    }

    /// One order of each of the provider's five kinds, built by hand for the practice calendar,
    /// in this order: observe, read, reconcile, list, dispatch. The dispatch deletes the seeded
    /// foreign event; the others read it, so they go first. Order ids are 1 to 5.
    #[cfg(debug_assertions)]
    fn five_jobs() -> Vec<Job> {
        use crate::practice::FOREIGN_EVENT_ID;
        use crate::practice::testing::{authorization, id, order, target};
        use crate::synthetic::{ACCOUNT_ID, CALENDAR_ID};
        use fabric_broker_core::ports::{OrderProof, SystemAction, system_action_digest};
        use fabric_desktop_contracts::scalar::ProviderRef;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        let system = |action: &SystemAction| OrderProof::System {
            proof_id: id("proof-1"),
            action_digest: system_action_digest(action),
        };
        let event = ProviderRef::new(FOREIGN_EVENT_ID).expect("a valid reference");
        let delete: fabric_desktop_contracts::agent::Action =
            serde_json::from_value(serde_json::json!({
                "tool": "fabric_calendar_propose_delete",
                "arguments": {
                    "account_id": ACCOUNT_ID,
                    "calendar_id": CALENDAR_ID,
                    "event": {"event_id": FOREIGN_EVENT_ID, "revision": "1"},
                    "send_updates": "none",
                    "task": "test"
                }
            }))
            .expect("a valid test action");
        let availability: fabric_desktop_contracts::agent::Action =
            serde_json::from_value(serde_json::json!({
                "tool": "fabric_calendar_availability",
                "arguments": {
                    "account_id": ACCOUNT_ID,
                    "calendar_ids": [CALENDAR_ID],
                    "window": {
                        "start": "2026-11-27T00:00:00.000Z",
                        "end": "2026-11-28T00:00:00.000Z"
                    },
                    "task": "test"
                }
            }))
            .expect("a valid test action");
        let observe = ObserveOrder {
            order_id: 1,
            request_id: id("request-o"),
            target: target(),
            event_id: event.clone(),
            fabric_created: false,
            proof: system(&SystemAction::Refresh {
                calendar: target().calendar,
            }),
            deadline_ms: u64::MAX,
        };
        let read = ReadOrder {
            order_id: 2,
            request_id: id("request-r"),
            targets: vec![target()],
            proof: OrderProof::Agent(authorization("request-r", &availability, true)),
            action: availability,
            fabric_created: Vec::new(),
            still_allowed: Arc::new(AtomicBool::new(true)),
            deadline_ms: u64::MAX,
        };
        let reconcile = ReconcileOrder {
            order_id: 3,
            request_id: id("request-c"),
            effect_id: id("effect-c"),
            target: target(),
            event_id: event.clone(),
            action: delete.clone(),
            approved_revision: None,
            proof: system(&SystemAction::Reconcile {
                calendar: target().calendar,
                event_id: event,
            }),
            deadline_ms: u64::MAX,
        };
        let list = ListOrder {
            order_id: 4,
            account_id: id(ACCOUNT_ID),
            proof: system(&SystemAction::ListCalendars {
                account_id: id(ACCOUNT_ID),
            }),
            deadline_ms: u64::MAX,
        };
        let mut dispatch = order("request-a", "effect-a", delete);
        dispatch.order_id = 5;
        vec![
            Job::Observe(observe),
            Job::Read(read),
            Job::Reconcile(reconcile),
            Job::List(list),
            Job::Dispatch(dispatch),
        ]
    }

    /// The kind and order id of a provider order.
    #[cfg(debug_assertions)]
    fn kind_of(order: &ProviderOrder) -> (&'static str, u64) {
        match order {
            ProviderOrder::Dispatch(o) => ("dispatch", o.order_id),
            ProviderOrder::Observe(o) => ("observe", o.order_id),
            ProviderOrder::Read(o) => ("read", o.order_id),
            ProviderOrder::Reconcile(o) => ("reconcile", o.order_id),
            ProviderOrder::List(o) => ("list", o.order_id),
        }
    }

    /// The kind and order id of a provider's answer, as the core's input.
    #[cfg(debug_assertions)]
    fn kind_of_input(input: &Input) -> (&'static str, u64) {
        match input {
            Input::Attempt(done, _) => ("dispatch", done.order_id),
            Input::Observed(done) => ("observe", done.order_id),
            Input::ReadDone(done) => ("read", done.order_id),
            Input::Reconciled(done, _) => ("reconcile", done.order_id),
            Input::Listed(done) => ("list", done.order_id),
            _ => panic!("a provider's answer"),
        }
    }

    /// True when `input` is row C1's answer: nothing was started.
    #[cfg(debug_assertions)]
    fn not_started(input: &Input) -> bool {
        use fabric_broker_core::ports::{
            AttemptReport, ListAnswer, ObserveAnswer, ReadAnswer, ReadBack, ReadFailure,
        };
        let transient = ReadFailure::Transient {
            retry_after_ms: None,
        };
        match input {
            Input::Attempt(done, _) => {
                done.report
                    == AttemptReport::Transient {
                        retry_after_ms: None,
                    }
            }
            Input::Observed(done) => done.answer == ObserveAnswer::Failed(transient),
            Input::ReadDone(done) => done.answer == ReadAnswer::Failed(transient),
            Input::Reconciled(done, _) => done.read_back == ReadBack::Failed(transient),
            Input::Listed(done) => done.answer == ListAnswer::Failed(transient),
            _ => false,
        }
    }

    /// True when `input` is the answer of an order carried out in time.
    #[cfg(debug_assertions)]
    fn carried_out(input: &Input) -> bool {
        use fabric_broker_core::ports::{
            AttemptReport, ListAnswer, ObserveAnswer, ReadAnswer, ReadBack,
        };
        match input {
            Input::Attempt(done, _) => matches!(done.report, AttemptReport::Applied { .. }),
            Input::Observed(done) => matches!(done.answer, ObserveAnswer::Found { .. }),
            Input::ReadDone(done) => matches!(done.answer, ReadAnswer::Done { .. }),
            Input::Reconciled(done, _) => matches!(done.read_back, ReadBack::Found { .. }),
            Input::Listed(done) => matches!(done.answer, ListAnswer::Listed(_)),
            _ => false,
        }
    }

    /// o03 (B.13, R4-16, R4-17): `route` stamps each of the provider's five kinds when it
    /// leaves `Output.jobs`, so the `until` the worker gets lies between the stamps around the
    /// call plus `PROVIDER_CALL_MS`. An order of each kind whose `until` has passed when the
    /// worker takes it is not started: row C1's answer, and the practice calendar is unchanged.
    /// In time, each kind's answer comes back as the matching input.
    #[cfg(debug_assertions)]
    #[test]
    fn each_provider_order_is_stamped_at_routing_and_answers_as_its_input() {
        use crate::practice::{FOREIGN_EVENT_ID, Faults, PracticeCalendar};

        let dir = TempDir::new("stamp-five");
        let config = config(&dir.data(), false, None);
        let plan = plan_of(&config, 0);
        let (broker, _) = start(&config, &plan);
        let (sender, _events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        let (jobs, received) = mpsc::channel::<ProviderJob>();
        shell.provider = Some(jobs);

        let before = Instant::now();
        shell.route(&broker, five_jobs());
        let after = Instant::now();
        let routed: Vec<ProviderJob> = received.try_iter().collect();
        let kinds: Vec<(&str, u64)> = routed.iter().map(|job| kind_of(&job.order)).collect();
        assert_eq!(
            kinds,
            [
                ("observe", 1),
                ("read", 2),
                ("reconcile", 3),
                ("list", 4),
                ("dispatch", 5)
            ]
        );
        let bound = Duration::from_millis(PROVIDER_CALL_MS);
        for job in &routed {
            let kind = kind_of(&job.order);
            assert!(
                before + bound <= job.until,
                "{kind:?} stamped before routing"
            );
            assert!(job.until <= after + bound, "{kind:?} stamped after routing");
        }

        let calendar = PracticeCalendar::new(now_ms(), Faults::default());
        let mut provider = calendar.provider();
        for job in &routed {
            let input = input_of(carry_out(&mut provider, &job.order, Instant::now()))
                .expect("an answer is an input");
            assert_eq!(kind_of_input(&input), kind_of(&job.order));
            assert!(
                not_started(&input),
                "{:?} started late",
                kind_of(&job.order)
            );
        }
        let foreign = calendar.event(FOREIGN_EVENT_ID).expect("there");
        assert!(!foreign.deleted);
        assert_eq!(foreign.revision, "1");
        assert_eq!(calendar.dispatches(), 1);

        for job in &routed {
            let input = input_of(carry_out(&mut provider, &job.order, job.until))
                .expect("an answer is an input");
            assert_eq!(kind_of_input(&input), kind_of(&job.order));
            assert!(
                carried_out(&input),
                "{:?} not carried out",
                kind_of(&job.order)
            );
        }
        assert!(calendar.event(FOREIGN_EVENT_ID).expect("there").deleted);
    }

    /// R4-16: the worker thread calls the method of each of the five kinds and its answer comes
    /// back on the main loop's channel as the matching input.
    #[cfg(debug_assertions)]
    #[test]
    fn the_provider_worker_answers_each_kind_as_its_input() {
        use crate::practice::{Faults, PracticeCalendar};

        let calendar = PracticeCalendar::new(now_ms(), Faults::default());
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let jobs = spawn_provider(Box::new(calendar.provider()), sender);
        let wait = Duration::from_secs(60);
        for job in five_jobs() {
            let Ok(order) = ProviderOrder::of(job) else {
                panic!("a provider order");
            };
            let kind = kind_of(&order);
            jobs.send(ProviderJob {
                order,
                until: Instant::now() + wait,
            })
            .expect("the worker runs");
            let event = events.recv_timeout(wait).expect("an answer");
            let input = input_of(event).expect("an answer is an input");
            assert_eq!(kind_of_input(&input), kind);
            assert!(carried_out(&input), "{kind:?} not carried out");
        }
        assert_eq!(calendar.calls(), 5);
    }

    /// R4-16: with no provider attached, each of the five kinds is dropped: nothing reaches a
    /// worker or the main loop, and route prints each kind's own fixed stderr line, in order.
    #[cfg(debug_assertions)]
    #[test]
    fn with_no_provider_each_kind_is_dropped() {
        let dir = TempDir::new("no-provider");
        let config = config(&dir.data(), false, None);
        let plan = plan_of(&config, 0);
        let (broker, _) = start(&config, &plan);
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        shell.provider = None;
        shell.route(&broker, five_jobs());
        assert!(events.try_recv().is_err(), "a dropped order was answered");
        assert!(shell.pending_results.is_empty());

        // R4-44's lines, in the order `five_jobs` gives the kinds.
        assert_eq!(
            shell.dropped,
            [
                "fabric-broker: an observe order came with no provider attached; it is not carried out",
                "fabric-broker: a read order came with no provider attached; it is not carried out",
                "fabric-broker: a reconcile order came with no provider attached; it is not carried out",
                "fabric-broker: a list order came with no provider attached; it is not carried out",
                "fabric-broker: a dispatch came with no provider attached; it is not carried out",
            ]
        );
        assert!(shell.stop(&events));
    }

    /// R8-53, R8-46: no worker of this binary carries out a job of the account link. Each of
    /// `Connect`, `Supersede`, `Forget` and `Unlink` is dropped with its own fixed stderr line,
    /// in order: nothing reaches a worker or the events channel, and no input is made for the
    /// core.
    #[cfg(debug_assertions)]
    #[test]
    fn each_link_job_is_dropped_with_its_line() {
        use fabric_broker_core::ports::{ConnectOrder, FlowName, UnlinkOrder};

        let dir = TempDir::new("link-jobs");
        let config = config(&dir.data(), false, None);
        let plan = plan_of(&config, 0);
        let (broker, _) = start(&config, &plan);
        let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
        let mut shell = Shell::new(Vec::new(), plan, sender);
        let account_id =
            fabric_desktop_contracts::scalar::Id::new("acct-g").expect("an account id");
        let jobs = vec![
            Job::Connect(ConnectOrder {
                account_id: account_id.clone(),
                generation: 1,
                subject: None,
                known_subjects: Vec::new(),
            }),
            Job::Supersede(FlowName {
                account_id: account_id.clone(),
                generation: 1,
            }),
            Job::Forget(account_id.clone()),
            Job::Unlink(UnlinkOrder {
                unlink_id: 1,
                account_id,
                revoke: true,
                supersede: Some(1),
            }),
        ];
        shell.route(&broker, jobs);
        assert!(
            events.try_recv().is_err(),
            "a dropped link job was answered"
        );
        assert!(shell.pending_results.is_empty());
        assert!(shell.pending_system_results.is_empty());
        assert!(shell.handed.is_empty());
        assert_eq!(
            shell.dropped,
            [
                "fabric-broker: a sign-in came with no account link attached; it is not carried out",
                "fabric-broker: a supersede came with no account link attached; it is not carried out",
                "fabric-broker: a forget came with no account link attached; it is not carried out",
                "fabric-broker: an unlink came with no account link attached; it is not carried out",
            ]
        );
        assert!(shell.stop(&events));
    }

    /// e22: the Keychain names of the store's key for each value of the key source. The opener
    /// takes its key from these names alone, so this pins which key each key source gets: the
    /// Keychain key under the names shown, or the test key where there are none. A pure
    /// function: nothing is opened or read.
    #[cfg(target_os = "macos")]
    #[test]
    fn store_key_names_gives_the_names_of_each_keychain_value() {
        assert_eq!(
            store_key_names(KeySource::Keychain),
            Some(("ai.paracels.fabric.calendar.store", "database-key-v1"))
        );
        #[cfg(debug_assertions)]
        {
            assert_eq!(
                store_key_names(KeySource::KeychainDebug),
                Some(("ai.paracels.fabric.calendar.store.debug", "database-key-v1"))
            );
            assert_eq!(store_key_names(KeySource::Test), None);
        }
    }

    /// e22, a source scan: the broker's source never asks for the product's key by its shortcut,
    /// and builds a Keychain key in one place, the opener's. The two needles are built at run
    /// time, so this file's own text holds neither.
    #[test]
    fn the_source_builds_the_keychain_key_in_one_place() {
        fn files(dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    found.push(path);
                }
            }
        }
        let product = ["KeychainKey", "::", "product", "()"].concat();
        let with_names = ["KeychainKey", "::", "with_names"].concat();
        let mut found = Vec::new();
        files(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        assert!(found.len() > 5, "{found:?}");
        let mut product_at = Vec::new();
        let mut with_names_at = Vec::new();
        for path in &found {
            let text = std::fs::read_to_string(path).unwrap();
            for (n, line) in text.lines().enumerate() {
                if line.contains(&product) {
                    product_at.push(format!("{}:{}", path.display(), n + 1));
                }
                with_names_at.extend(
                    line.matches(&with_names)
                        .map(|_| format!("{}:{}", path.display(), n + 1)),
                );
            }
        }
        assert!(product_at.is_empty(), "{product_at:?}");
        assert_eq!(with_names_at.len(), 1, "{with_names_at:?}");
        assert!(with_names_at[0].contains("shell.rs"), "{with_names_at:?}");
    }

    /// The bridge of an installed application, as a release build names it. The bridge accepts
    /// only paths that start with `/`, so the tests that compose a text run on Unix alone.
    #[cfg(all(unix, any(debug_assertions, target_os = "macos")))]
    const INSTALLED_BRIDGE: &str =
        "/Applications/Fabric Calendar.app/Contents/MacOS/fabric-mcp-bridge";

    /// The text of `texts` for a Claude Code agent with the id `agent-text`.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    fn text_of(texts: &ConfigurationTexts, client: AgentClient) -> Option<String> {
        texts(&Id::new("agent-text").unwrap(), client).map(ConfigurationText::into_string)
    }

    /// e20 and e22 (C.10; I.13 LK2, LK3): the debug paths of the configuration text follow the
    /// key source alone. With the test key they name the agent socket and the bridge's key
    /// directory, both under the data directory; with `keychain` and `keychain-debug` the
    /// socket alone. Nothing is created.
    #[cfg(debug_assertions)]
    #[test]
    fn debug_paths_follow_the_key_source() {
        let dir = TempDir::new("debug-paths");
        let data = dir.data();
        let test_key = config(&data, false, None);
        let socket = data.join("run").join("agent.sock");
        assert_eq!(
            debug_paths(&test_key),
            Some(DebugPaths {
                socket: socket.to_str().unwrap().to_owned(),
                key_dir: Some(data.join("bridge-keys").to_str().unwrap().to_owned()),
            })
        );
        #[cfg(target_os = "macos")]
        for source in [KeySource::Keychain, KeySource::KeychainDebug] {
            let keychain = Config {
                key_source: source,
                ..config(&data, false, None)
            };
            assert_eq!(
                debug_paths(&keychain),
                Some(DebugPaths {
                    socket: socket.to_str().unwrap().to_owned(),
                    key_dir: None,
                }),
                "{source:?}"
            );
        }
        assert!(!data.exists(), "a debug path was created");
    }

    /// e22 (C.10; I.13 LK2): a debug build's text starts with the bridge's test line and
    /// carries the debug paths of its key source: with the test key `--socket` and
    /// `--key-dir`, with `keychain-debug` `--socket` alone. Each kind of client gets its own
    /// text for the agent's id.
    #[cfg(all(unix, debug_assertions))]
    #[test]
    fn a_debug_text_carries_the_debug_paths_of_its_key_source() {
        let dir = TempDir::new("debug-text");
        let data = dir.data();
        let socket = data.join("run").join("agent.sock");
        let keys = data.join("bridge-keys");
        let test_key = config(&data, false, None);
        let bridge = dir.0.join("fabric-mcp-bridge");
        let texts = texts_for(Some(bridge.clone()), &test_key);
        let text = text_of(&texts, AgentClient::ClaudeCode).expect("a text");
        assert!(
            text.starts_with(fabric_mcp_bridge::config_text::TEST_LINE),
            "{text}"
        );
        for needle in [
            "--enrollment",
            "agent-text",
            "--socket",
            socket.to_str().unwrap(),
            "--key-dir",
            keys.to_str().unwrap(),
            bridge.to_str().unwrap(),
        ] {
            assert!(text.contains(needle), "{needle}: {text}");
        }
        let texts: Vec<String> = [
            AgentClient::ClaudeDesktop,
            AgentClient::ClaudeCode,
            AgentClient::CodexDesktop,
        ]
        .into_iter()
        .map(|client| text_of(&texts, client).expect("a text"))
        .collect();
        assert!(
            texts[2].contains("[mcp_servers.fabric-calendar]"),
            "{}",
            texts[2]
        );
        assert!(texts[0] != texts[1] && texts[1] != texts[2] && texts[0] != texts[2]);

        #[cfg(target_os = "macos")]
        {
            let keychain_debug = Config {
                key_source: KeySource::KeychainDebug,
                ..config(&data, false, None)
            };
            let texts = texts_for(Some(bridge), &keychain_debug);
            let text = text_of(&texts, AgentClient::ClaudeCode).expect("a text");
            assert!(text.contains("--socket"), "{text}");
            assert!(text.contains(socket.to_str().unwrap()), "{text}");
            assert!(!text.contains("--key-dir"), "{text}");
        }
    }

    /// C.10: the bridge is the file `fabric-mcp-bridge` beside the broker's executable; with no
    /// such file, or a directory of that name, there is none, and every text is null.
    #[cfg(any(debug_assertions, target_os = "macos"))]
    #[test]
    fn with_no_bridge_beside_the_broker_every_text_is_null() {
        let dir = TempDir::new("no-bridge");
        let exe = dir.0.join("fabric-broker");
        assert_eq!(bridge_beside(&exe), None);
        std::fs::create_dir(dir.0.join("fabric-mcp-bridge")).unwrap();
        assert_eq!(bridge_beside(&exe), None);
        std::fs::remove_dir(dir.0.join("fabric-mcp-bridge")).unwrap();
        std::fs::write(dir.0.join("fabric-mcp-bridge"), b"").unwrap();
        assert_eq!(bridge_beside(&exe), Some(dir.0.join("fabric-mcp-bridge")));

        let config = config(&dir.data(), false, None);
        let texts = texts_for(None, &config);
        for client in [
            AgentClient::ClaudeDesktop,
            AgentClient::ClaudeCode,
            AgentClient::CodexDesktop,
        ] {
            assert_eq!(text_of(&texts, client), None, "{client:?}");
        }
    }

    /// Ruling R6-21: a text is given only within the contract's bound of 8,192 characters; a
    /// longer one is null, so the owner's answer always fits the contract. A bridge whose path
    /// is long enough makes the Claude Code text, which names it twice, pass the bound.
    #[cfg(all(unix, any(debug_assertions, target_os = "macos")))]
    #[test]
    fn a_text_past_the_contracts_bound_is_null() {
        assert!(fitting("a".repeat(8_192)).is_some());
        assert_eq!(fitting("a".repeat(8_193)), None);
        assert_eq!(fitting("é".repeat(8_193)), None);
        assert!(fitting("é".repeat(8_192)).is_some());

        let dir = TempDir::new("bound");
        let config = config(&dir.data(), false, None);
        let long = format!("/Applications/{}/fabric-mcp-bridge", "a".repeat(4_200));
        let texts = texts_for(Some(PathBuf::from(&long)), &config);
        assert!(text_of(&texts, AgentClient::ClaudeDesktop).is_some());
        assert_eq!(text_of(&texts, AgentClient::ClaudeCode), None);
        let texts = texts_for(Some(PathBuf::from(INSTALLED_BRIDGE)), &config);
        assert!(text_of(&texts, AgentClient::ClaudeCode).is_some());
    }

    /// C.10, C.11: a release build's text names no debug path and has no test line, and is
    /// given only for a bridge under `/Applications`, because the broker's environment has no
    /// home directory; a debug build's names the socket for the same bridge.
    #[cfg(all(unix, any(debug_assertions, target_os = "macos")))]
    #[test]
    fn a_release_text_names_no_debug_path() {
        let dir = TempDir::new("release-text");
        let config = config(&dir.data(), false, None);
        let texts = texts_for(Some(PathBuf::from(INSTALLED_BRIDGE)), &config);
        let text = text_of(&texts, AgentClient::ClaudeDesktop).expect("a text");
        assert!(text.contains(INSTALLED_BRIDGE), "{text}");
        let elsewhere = texts_for(Some(dir.0.join("fabric-mcp-bridge")), &config);
        if cfg!(debug_assertions) {
            assert!(text.contains("--socket"), "{text}");
            assert!(text_of(&elsewhere, AgentClient::ClaudeDesktop).is_some());
        } else {
            assert!(!text.contains("--socket"), "{text}");
            assert!(!text.contains("--key-dir"), "{text}");
            assert!(
                !text.contains(fabric_mcp_bridge::config_text::TEST_LINE),
                "{text}"
            );
            assert_eq!(text_of(&elsewhere, AgentClient::ClaudeDesktop), None);
        }
    }

    /// The shell with the Google adapter against the fake Google server, in process (R8-77).
    #[cfg(debug_assertions)]
    mod google_link;

    /// The agent channel through the shell (R6-47, R6-56 to R6-64, C.9.5, C.9.6, CD19). Each test
    /// sets the listener in its plan on a short scratch directory and opens the store with the
    /// test key; none touches the Keychain. A client speaks the handshake with the bridge's own
    /// frames and the key of the contract's second handshake fixture, which the core's handshake
    /// tests use too.
    #[cfg(all(unix, debug_assertions))]
    mod agent_channel {
        use super::*;
        use crate::listener::{READ_POLL_MS, SUN_PATH_MAX, path_fits};
        use crate::synthetic::SyntheticAgent;
        use fabric_broker_core::ports::HandshakeFailure;
        use fabric_broker_core::{
            AGENT_ANSWER_HOLD_MS, HANDSHAKE_AUDIT_WINDOW_MS, HANDSHAKE_MS, MAX_HANDSHAKES,
            REOPEN_INTERVAL_MS,
        };
        use fabric_desktop_contracts::Entry;
        use fabric_desktop_contracts::scalar::Nonce;
        use fabric_mcp_bridge::broker::handshake::{
            HelloAnswer, ProveAnswer, hello_line, prove_line, read_hello_answer, read_prove_answer,
            signature,
        };
        use fabric_mcp_bridge::broker::key::AgentKey;
        use serde_json::{Value, json};
        use std::io::{ErrorKind, Read};
        use std::net::Shutdown;
        use std::os::unix::fs::DirBuilderExt;
        use std::os::unix::net::UnixStream;
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// The bound of every wait in these tests.
        const WATCHDOG: Duration = Duration::from_secs(30);

        /// The seed of the contract's second handshake fixture.
        const SEED: &str = "ba4c2cafa66cd16ed5b68653cad1ba510f4cfd7a04ab89f653486aa3691c3992";

        /// The fixture's key.
        fn key() -> Box<AgentKey> {
            let bytes: Vec<u8> = (0..32)
                .map(|n| u8::from_str_radix(&SEED[2 * n..2 * n + 2], 16).expect("a hex seed"))
                .collect();
            AgentKey::from_seed(&bytes.try_into().expect("32 bytes"))
        }

        fn id(text: &str) -> Id {
            Id::new(text).expect("an id")
        }

        /// A short scratch directory with mode 0700 under the system's temporary directory,
        /// removed when dropped. The socket path of its data directory is asserted to fit.
        struct Scratch(PathBuf);

        impl Scratch {
            fn new() -> Scratch {
                static NEXT: AtomicUsize = AtomicUsize::new(0);
                let root = std::env::temp_dir().join(format!(
                    "fbs-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::SeqCst)
                ));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&root)
                    .expect("a scratch directory");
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

            fn data(&self) -> PathBuf {
                self.0.join("d")
            }

            fn socket(&self) -> PathBuf {
                agent_socket(&self.data())
            }

            fn listener(&self) -> Option<ListenerPlan> {
                Some(ListenerPlan {
                    data_dir: self.data(),
                    key_dir: None,
                })
            }
        }

        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        /// A client of the agent socket that never waits: it reads what has arrived.
        struct Client {
            stream: UnixStream,
            read: Vec<u8>,
            ended: bool,
        }

        impl Client {
            fn connect(socket: &Path) -> Client {
                let stream = UnixStream::connect(socket).expect("a connection");
                stream
                    .set_nonblocking(true)
                    .expect("a stream that does not wait");
                Client {
                    stream,
                    read: Vec::new(),
                    ended: false,
                }
            }

            fn send(&mut self, line: &str) {
                let began = Instant::now();
                let mut rest = line.as_bytes();
                while !rest.is_empty() {
                    match (&self.stream).write(rest) {
                        Ok(n) => rest = &rest[n..],
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            assert!(began.elapsed() < WATCHDOG, "the line was not sent in time");
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(e) => panic!("the line could not be sent: {e}"),
                    }
                }
            }

            /// Reads what has arrived; the end, or a failed read, ends the client.
            fn fill(&mut self) {
                let mut buf = [0u8; 65_536];
                loop {
                    match (&self.stream).read(&mut buf) {
                        Ok(0) => {
                            self.ended = true;
                            return;
                        }
                        Ok(n) => self.read.extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                        Err(e) if e.kind() == ErrorKind::Interrupted => {}
                        Err(_) => {
                            self.ended = true;
                            return;
                        }
                    }
                }
            }

            /// The next whole line that has arrived, without its line feed.
            fn line(&mut self) -> Option<Vec<u8>> {
                self.fill();
                let end = self.read.iter().position(|b| *b == b'\n')?;
                let mut line: Vec<u8> = self.read.drain(..=end).collect();
                line.pop();
                Some(line)
            }

            /// Ends the client: shut down first, so a descriptor that leaked into a child
            /// process of another test cannot keep the end from the listener.
            fn hang_up(self) {
                let _ = self.stream.shutdown(Shutdown::Both);
            }
        }

        /// A line as JSON.
        fn value(line: &[u8]) -> Value {
            serde_json::from_slice(line).expect("a JSON line")
        }

        /// An agent frame's line, with its line feed.
        fn agent_line(call_id: &str, method: &str, params: &Value) -> String {
            let mut line = fabric_desktop_contracts::canonical(&json!({
                "protocol": "fabric-desktop/1", "id": call_id, "method": method, "params": params
            }));
            line.push('\n');
            line
        }

        /// A status call for a request no one made.
        fn status_call(call_id: &str) -> String {
            agent_line(
                call_id,
                "fabric_request_status",
                &json!({"request_id": "request-1"}),
            )
        }

        /// A `propose_create` on the synthetic calendar of a one-hour block `n` hours after a
        /// week from now, so that no two proposals are the same.
        fn proposal(call_id: &str, n: u64) -> String {
            const HOUR_MS: u64 = 3_600_000;
            let start_ms = (now_ms() / HOUR_MS + 7 * 24 + n) * HOUR_MS;
            let at = |ms: u64| {
                let text = fabric_broker_core::format_timestamp(ms);
                json!({"date_time": format!("{}+00:00", &text.as_str()[..19]), "zone": "Etc/UTC"})
            };
            agent_line(
                call_id,
                "fabric_calendar_propose_create",
                &json!({
                    "account_id": crate::synthetic::ACCOUNT_ID,
                    "calendar_id": crate::synthetic::CALENDAR_ID,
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

        /// A broker, its shell and their channel, driven by the test.
        struct Run {
            shell: Shell<Vec<u8>>,
            broker: Broker,
            events: Receiver<Event>,
            /// Added to the wall clock at each turn, so a test can move the core's clock.
            offset_ms: u64,
            owner_lines: u32,
            began: Instant,
        }

        impl Run {
            /// A broker on the scratch store with `prover` attached and the plan's listener
            /// when `listen` holds.
            fn begin(scratch: &Scratch, prover: ProverChoice, listen: bool) -> Run {
                let config = config(&scratch.data(), false, None);
                let plan = Plan {
                    prover,
                    work_dir: scratch.data().join("prover"),
                    practice: None,
                    agent: None,
                    listener: if listen { scratch.listener() } else { None },
                };
                let (broker, started) = start(&config, &plan);
                Run::with(broker, started, plan)
            }

            fn with(mut broker: Broker, started: Output, plan: Plan) -> Run {
                let (sender, events) = mpsc::sync_channel(QUEUED_EVENTS);
                let mut shell = Shell::new(Vec::new(), plan, sender);
                shell.settle(&mut broker, started, now_ms()).unwrap();
                Run {
                    shell,
                    broker,
                    events,
                    offset_ms: 0,
                    owner_lines: 0,
                    began: Instant::now(),
                }
            }

            fn now(&self) -> u64 {
                now_ms() + self.offset_ms
            }

            /// One turn: on the next event, or a tick within 10 ms.
            fn pump(&mut self) {
                assert!(
                    self.began.elapsed() < WATCHDOG,
                    "the test did not finish within {WATCHDOG:?}"
                );
                let cap = now_ms() + 10;
                let due = self
                    .shell
                    .next_due_ms(&self.broker)
                    .map_or(cap, |due| due.min(cap));
                let input = match next_event(&self.events, Some(due)) {
                    None => Some(Input::Tick),
                    Some(event) => self.shell.input(&self.broker, event),
                };
                if let Some(input) = input {
                    let now = self.now();
                    self.shell.turn(&mut self.broker, input, now).unwrap();
                }
            }

            fn pump_until(&mut self, mut done: impl FnMut(&mut Run) -> bool) {
                while !done(self) {
                    self.pump();
                }
            }

            /// One owner frame through `turn`; its response's result.
            fn owner(&mut self, method: &str, params: Value) -> Value {
                self.owner_lines += 1;
                let frame_id = format!("owner-{}", self.owner_lines);
                let line = fabric_desktop_contracts::canonical(&json!({
                    "protocol": "fabric-desktop/1", "id": frame_id, "method": method,
                    "params": params
                }));
                let now = self.now();
                self.shell
                    .turn(&mut self.broker, Input::OwnerLine(line.into_bytes()), now)
                    .unwrap();
                let response = self
                    .shell
                    .stdout_mut()
                    .split(|b| *b == b'\n')
                    .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
                    .find(|v| v["id"] == json!(frame_id))
                    .unwrap_or_else(|| panic!("no response to {method}"));
                assert!(response.get("error").is_none(), "{response}");
                response["result"].clone()
            }

            fn health(&mut self) -> Value {
                self.owner("get_snapshot", json!({}))["health"].clone()
            }

            /// The listener's counts of open connections and of connections in a handshake.
            fn counts(&self) -> (usize, usize) {
                let counters = self.shell.listener.as_ref().expect("a listener").counters();
                (counters.open(), counters.in_handshake())
            }

            /// A client connected, once the shell made its connection's entry.
            fn connect(&mut self, socket: &Path) -> (Client, ConnectionId) {
                let before: Vec<ConnectionId> = self.shell.connections.keys().copied().collect();
                let client = Client::connect(socket);
                let mut made = None;
                self.pump_until(|run| {
                    made = run
                        .shell
                        .connections
                        .keys()
                        .find(|c| !before.contains(c))
                        .copied();
                    made.is_some()
                });
                (client, made.expect("an entry"))
            }

            /// The next line to `client`, the loop running meanwhile.
            fn answer(&mut self, client: &mut Client) -> Vec<u8> {
                loop {
                    if let Some(line) = client.line() {
                        return line;
                    }
                    assert!(!client.ended, "the connection ended with no answer");
                    self.pump();
                }
            }

            /// Runs the loop until `client` reads the end.
            fn await_end(&mut self, client: &mut Client) {
                loop {
                    client.fill();
                    if client.ended {
                        return;
                    }
                    self.pump();
                }
            }

            /// Runs the loop until the shell's entry of `connection` is gone.
            fn await_closing(&mut self, connection: ConnectionId) {
                self.pump_until(|run| !run.shell.connections.contains_key(&connection));
            }

            /// Ends a connection the test held in its handshake, once the shell's entry of it
            /// is gone. The core never heard from it, so no disconnect is fed.
            fn release(&mut self, (client, connection): (Client, ConnectionId)) {
                client.hang_up();
                self.await_closing(connection);
            }

            fn hello(&mut self, client: &mut Client, enrollment: &Id, key: &AgentKey) -> Nonce {
                let frame = id("hello-1");
                client.send(&hello_line(&frame, enrollment, key));
                match read_hello_answer(&self.answer(client), &frame) {
                    HelloAnswer::Nonce(nonce) => nonce,
                    other => panic!("not a nonce: {other:?}"),
                }
            }

            fn prove(
                &mut self,
                client: &mut Client,
                enrollment: &Id,
                key: &AgentKey,
            ) -> ProveAnswer {
                let nonce = self.hello(client, enrollment, key);
                let frame = id("prove-1");
                client.send(&prove_line(&frame, signature(key, enrollment, &nonce)));
                read_prove_answer(&self.answer(client), &frame, true)
            }

            /// An agent the owner added, that proved the fixture's key on a first connection,
            /// which the core closed with its disconnect fed once, and that the owner approved by
            /// its pairing code; then a second connection on which it proved the key again and
            /// was bound. The record of disconnects starts empty again.
            fn approved(&mut self, socket: &Path) -> (Client, ConnectionId) {
                let key = key();
                let added = self.owner(
                    "add_agent",
                    json!({"registered_name": "Socket agent", "client": "claude_code"}),
                );
                let agent = id(added["agent"]["agent_id"].as_str().expect("an id"));
                let (mut first, connection) = self.connect(socket);
                assert_eq!(
                    self.prove(&mut first, &agent, &key),
                    ProveAnswer::Pending { practice: false }
                );
                self.await_end(&mut first);
                self.await_closing(connection);
                first.hang_up();
                assert_eq!(self.shell.disconnects, vec![connection]);
                self.shell.disconnects.clear();
                let snapshot = self.owner("get_snapshot", json!({}));
                let view = snapshot["agents"]
                    .as_array()
                    .expect("agents")
                    .iter()
                    .find(|a| a["agent_id"] == json!(agent.as_str()))
                    .cloned()
                    .expect("the agent in the snapshot");
                self.owner(
                    "approve_agent",
                    json!({"agent_id": agent.as_str(), "expected_revision": view["revision"],
                           "pairing_code": view["pairing_code"]}),
                );
                let (mut client, connection) = self.connect(socket);
                assert_eq!(
                    self.prove(&mut client, &agent, &key),
                    ProveAnswer::Approved { practice: false }
                );
                (client, connection)
            }

            /// The synthetic account, seeded so an agent has a calendar to propose on.
            fn seed_calendar(&mut self) {
                let now = self.now();
                let output = self.broker.seed(&SyntheticAgent::seed(), now);
                self.shell.settle(&mut self.broker, output, now).unwrap();
            }

            /// Fifteen proposals on `client`, each held: the prover double keeps every job, so
            /// no request settles. Returns the double's jobs.
            fn fifteen_held(&mut self, client: &mut Client) -> Receiver<ProverJob> {
                let (jobs, held) = mpsc::channel();
                self.shell.prover = ProverSlot::Classifier(jobs);
                self.seed_calendar();
                for n in 1..=15 {
                    client.send(&proposal(&format!("call-{n}"), n));
                }
                let mut kept = Vec::new();
                self.pump_until(|_| {
                    while let Ok(job) = held.try_recv() {
                        kept.push(job);
                    }
                    kept.len() == 15
                });
                client.fill();
                assert!(client.read.is_empty(), "a call was answered at once");
                let (sender, receiver) = mpsc::channel();
                for job in kept {
                    sender.send(job).expect("kept");
                }
                drop(held);
                receiver
            }

            fn stop(self) -> bool {
                let Run { shell, events, .. } = self;
                shell.stop(&events)
            }
        }

        /// The ids of answers, in the order they came.
        fn ids_of(lines: &[Vec<u8>]) -> Vec<String> {
            lines
                .iter()
                .map(|line| value(line)["id"].as_str().expect("an id").to_owned())
                .collect()
        }

        fn calls() -> Vec<String> {
            (1..=15).map(|n| format!("call-{n}")).collect()
        }

        /// R6-47, R6-57: while another holder keeps the store, nothing binds, and an agent event
        /// gives no input. The entry made here, with no writer and not closing, is one the
        /// shell never makes: no listener exists in that state. Once the store opens on a
        /// later owner line, the bind happens in that step; that line's own answer shows the
        /// listener's state as unknown, and the next turn, due at once, feeds `listening`.
        #[test]
        fn no_agent_input_reaches_the_broker_before_the_store_is_ready() {
            let scratch = Scratch::new();
            let config = config(&scratch.data(), false, None);
            let held = (opener(&config))(0).expect("the test holds the store");
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            assert!(!run.broker.store_ready());
            run.pump();
            assert!(run.shell.listener.is_none());
            assert!(run.shell.pending_channel.is_none());
            assert!(!scratch.socket().exists());
            assert!(!scratch.data().join("run").exists());

            let connection = ConnectionId(crate::listener::FIRST_LISTENER_CONNECTION);
            run.shell.connections.insert(
                connection,
                AgentConnection {
                    phase: Phase::Handshake,
                    writer: None,
                    told: false,
                    closing: false,
                    disconnect_fed: false,
                },
            );
            let broker = &run.broker;
            let line = AgentEvent::Line {
                connection,
                line: status_call("call-1").into_bytes(),
            };
            assert!(run.shell.agent_input(broker, line).is_none());
            assert!(
                run.shell
                    .agent_input(broker, AgentEvent::Oversized { connection })
                    .is_none()
            );
            assert!(!run.shell.connections[&connection].told);
            assert!(
                run.shell
                    .agent_input(broker, AgentEvent::Closed { connection })
                    .is_none()
            );
            assert!(run.shell.connections.is_empty());
            assert!(run.shell.disconnects.is_empty());

            drop(held);
            run.offset_ms = REOPEN_INTERVAL_MS + 1_000;
            let snapshot = run.owner("get_snapshot", json!({}));
            assert!(run.broker.store_ready());
            assert_eq!(
                (
                    &snapshot["health"]["agent_channel"],
                    &snapshot["health"]["agent_channel_problem"]
                ),
                (&json!("not_listening"), &Value::Null),
                "{snapshot}"
            );
            assert!(run.shell.listener.is_some());
            assert!(scratch.socket().exists());
            assert_eq!(run.shell.pending_channel, Some(Ok(())));
            assert_eq!(run.shell.next_due_ms(&run.broker), Some(0));
            run.pump();
            assert!(run.shell.pending_channel.is_none());
            let health = run.health();
            assert_eq!(health["agent_channel"], json!("listening"), "{health}");
            assert_eq!(health["agent_channel_problem"], Value::Null, "{health}");
            assert!(run.stop());
            assert!(!scratch.socket().exists());
        }

        /// R6-56: with no listener in the plan nothing binds, nothing is pending, and health
        /// stays not listening with no problem.
        #[test]
        fn the_bind_does_not_happen_when_the_plan_has_no_listener() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, false);
            assert!(run.broker.store_ready());
            run.pump();
            assert!(run.shell.listener.is_none());
            assert!(run.shell.pending_channel.is_none());
            assert!(!scratch.data().join("run").exists());
            let health = run.health();
            assert_eq!(health["agent_channel"], json!("not_listening"), "{health}");
            assert_eq!(health["agent_channel_problem"], Value::Null, "{health}");
            assert!(run.stop());
        }

        /// R6-98, R6-57: in a practice run whose store opens at the start, the first turn feeds
        /// the listener's state, then seeds the practice account, then routes its input. The
        /// listener's health notice is the run's first notice and comes before the account's
        /// notice, and an owner frame given as the first input after the start already finds
        /// the account. The plan is built by hand, with no prover and no synthetic agent.
        #[test]
        fn a_practice_run_s_first_turn_feeds_the_listener_then_seeds_then_routes_its_input() {
            use crate::practice::{Faults, PracticeCalendar};

            let scratch = Scratch::new();
            let config = config(&scratch.data(), false, None);
            let cursor = (opener(&config))(0)
                .expect("the store opens")
                .read(|r| Ok(r.meta()?.notice_sequence))
                .expect("the store reads");
            let plan = Plan {
                prover: ProverChoice::None,
                work_dir: scratch.data().join("prover"),
                practice: Some(PracticeCalendar::new(now_ms(), Faults::default())),
                agent: None,
                listener: scratch.listener(),
            };
            let (broker, started) = start(&config, &plan);
            let mut run = Run::with(broker, started, plan);
            assert!(run.broker.store_ready());
            assert_eq!(run.shell.pending_channel, Some(Ok(())));
            assert!(!run.shell.practice_seeded);

            let snapshot = run.owner("get_snapshot", json!({}));
            assert!(run.shell.practice_seeded);
            assert_eq!(
                snapshot["health"]["agent_channel"],
                json!("listening"),
                "{snapshot}"
            );
            assert_eq!(
                snapshot["accounts"].as_array().map(Vec::len),
                Some(1),
                "the input was routed before the seed: {snapshot}"
            );

            run.shell.stdout_mut().clear();
            run.owner("subscribe", json!({ "cursor": cursor }));
            let changes: Vec<Value> = run
                .shell
                .stdout_mut()
                .split(|b| *b == b'\n')
                .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                .filter_map(|frame| frame.get("change").cloned())
                .collect();
            let account = changes
                .iter()
                .position(|c| c["kind"] == json!("account"))
                .unwrap_or_else(|| panic!("no account notice: {changes:?}"));
            assert_eq!(changes[0]["kind"], json!("health"), "{changes:?}");
            assert_eq!(
                changes[0]["health"]["agent_channel"],
                json!("listening"),
                "the listener's health notice is not the first: {changes:?}"
            );
            assert!(account > 0, "{changes:?}");
            assert!(run.stop());
        }

        /// C.9.1, R6-57: a regular file at the socket's path keeps the listener from binding;
        /// the file stays, and the problem reaches the core's health.
        #[test]
        fn the_bind_s_problem_reaches_the_core_s_health() {
            let scratch = Scratch::new();
            let run_dir = scratch.data().join("run");
            std::fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&run_dir)
                .expect("run/");
            std::fs::write(scratch.socket(), "not a socket").expect("a regular file");
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            assert!(run.shell.listener.is_none());
            assert_eq!(
                run.shell.pending_channel,
                Some(Err(AgentChannelProblem::StaleNotSocket))
            );
            run.pump();
            let health = run.health();
            assert_eq!(health["agent_channel"], json!("not_listening"), "{health}");
            assert_eq!(
                health["agent_channel_problem"],
                json!("stale_not_socket"),
                "{health}"
            );
            assert!(run.stop());
            assert_eq!(
                std::fs::read_to_string(scratch.socket()).expect("the file"),
                "not a socket"
            );
        }

        /// bt09 in the shell, C.9.5, C.9.6: an agent the owner added and approved proves its
        /// key over a real socket. The connection is bound, leaves its handshake once, and its
        /// reader's deadline is lifted: past the handshake's time from an instant after its
        /// accept, a call is still answered. When the peer closes, its disconnect is fed once and
        /// the counts return to zero.
        #[test]
        fn a_full_handshake_over_a_real_socket_binds_the_connection_and_lifts_its_deadline() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            assert_eq!(run.health()["agent_channel"], json!("listening"));
            let (mut client, connection) = run.approved(&scratch.socket());
            let accepted = Instant::now();
            let entry = &run.shell.connections[&connection];
            assert_eq!(entry.phase, Phase::Bound);
            assert!(entry.writer.as_ref().is_some_and(AgentWriter::is_proven));
            assert!(!entry.closing);
            assert_eq!(run.counts(), (1, 0));

            let handshake = Duration::from_millis(u64::try_from(HANDSHAKE_MS).unwrap());
            run.pump_until(|_| accepted.elapsed() > handshake + Duration::from_millis(500));
            client.send(&status_call("call-1"));
            let answer = value(&run.answer(&mut client));
            assert_eq!(answer["id"], json!("call-1"), "{answer}");
            assert_eq!(answer["error"]["code"], json!("not_found"), "{answer}");
            assert!(!client.ended);
            assert!(run.shell.connections.contains_key(&connection));
            assert!(run.shell.disconnects.is_empty());

            client.hang_up();
            run.await_closing(connection);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (0, 0));
            assert!(run.stop());
        }

        /// R6-63, CD13: once the shell acted on the core's close of a connection, its disconnect
        /// is fed, and a line still queued for it is dropped and never reaches the core as a new
        /// connection. The lines are given to the shell by the test: one in the instant before
        /// the connection's closing comes, and one, with a second closing, after its entry is
        /// gone; neither feeds anything or lowers a count again. A second connection stays in
        /// its handshake across the checks, so a count lowered twice would show (R6-85).
        #[test]
        fn a_line_after_a_close_the_shell_acted_on_is_dropped() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            let held = run.connect(&scratch.socket());
            let (mut client, connection) = run.connect(&scratch.socket());
            client.send("not a frame\n");
            run.pump_until(|run| {
                run.shell
                    .connections
                    .get(&connection)
                    .is_some_and(|entry| entry.closing)
            });
            let entry = &run.shell.connections[&connection];
            assert!(entry.told && entry.disconnect_fed);
            assert_eq!(run.shell.disconnects, vec![connection]);
            let line = AgentEvent::Line {
                connection,
                line: hello_line(&id("hello-1"), &id("agent-1"), &key()).into_bytes(),
            };
            assert!(run.shell.agent_input(&run.broker, line).is_none());
            assert!(
                run.shell
                    .agent_input(&run.broker, AgentEvent::Oversized { connection })
                    .is_none()
            );
            run.await_end(&mut client);
            run.await_closing(connection);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (1, 1), "the held connection stays");
            let line = AgentEvent::Line {
                connection,
                line: status_call("call-1").into_bytes(),
            };
            assert!(run.shell.agent_input(&run.broker, line).is_none());
            assert!(
                run.shell
                    .agent_input(&run.broker, AgentEvent::Closed { connection })
                    .is_none()
            );
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (1, 1), "the held connection stays");
            client.hang_up();
            run.release(held);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (0, 0));
            assert!(run.stop());
        }

        /// R6-63: a line mapped at the start of a turn never reaches the core when an earlier
        /// step of that turn closes its connection. Here the line is a proof that comes after
        /// its challenge's deadline, in a turn that feeds a pending status first, so the core
        /// closes the late challenge in that step and the shell feeds its disconnect. The proof
        /// is then dropped: it is not counted as a frame before a hello, which would open the
        /// audit window of failed handshakes. The pending status is placed by the test; the
        /// shell places the same one when its worker is lost.
        #[test]
        fn a_line_whose_connection_closes_earlier_in_its_turn_is_dropped() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            assert_eq!(run.broker.next_due_ms(), None);
            let key = key();
            let agent = id("agent-1");
            let (mut client, connection) = run.connect(&scratch.socket());
            let nonce = run.hello(&mut client, &agent, &key);
            let line = AgentEvent::Line {
                connection,
                line: prove_line(&id("prove-1"), signature(&key, &agent, &nonce)).into_bytes(),
            };
            let input = run
                .shell
                .agent_input(&run.broker, line)
                .expect("the line maps");
            run.shell.pending_health = Some(ProverStatus::Unavailable(Some(ProverProblem::Failed)));
            run.offset_ms = u64::try_from(HANDSHAKE_MS).unwrap();
            let late = run.now();
            run.shell.turn(&mut run.broker, input, late).unwrap();
            let entry = &run.shell.connections[&connection];
            assert!(entry.closing && entry.disconnect_fed);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(
                run.broker.next_due_ms(),
                None,
                "the proof reached the core after its disconnect"
            );

            run.await_end(&mut client);
            run.await_closing(connection);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (0, 0));
            client.hang_up();
            assert!(run.stop());
        }

        /// R6-63, CD18: a disconnect is fed exactly once on each way a connection ends, and the
        /// counts return to what is still open after each: the peer closes; the core closes
        /// it; its writer fills. The frames that fill the writer are the test's: the core never
        /// sends so many in one step. In each way a second connection stays in its handshake
        /// across the checks, so a count lowered twice would show (R6-85); it is then let go
        /// and the counts return to zero.
        #[test]
        fn a_disconnect_is_fed_once_on_each_way_a_connection_ends() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();

            // The peer closes, after the core was told of it.
            let held = run.connect(&scratch.socket());
            let (mut client, connection) = run.connect(&scratch.socket());
            let _ = run.hello(&mut client, &id("agent-1"), &key());
            client.hang_up();
            run.await_closing(connection);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (1, 1), "the held connection stays");
            run.release(held);
            assert_eq!(run.counts(), (0, 0));

            // The core closes it.
            run.shell.disconnects.clear();
            let held = run.connect(&scratch.socket());
            let (mut client, connection) = run.connect(&scratch.socket());
            client.send("not a frame\n");
            run.await_end(&mut client);
            run.await_closing(connection);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (1, 1), "the held connection stays");
            client.hang_up();
            run.release(held);
            assert_eq!(run.counts(), (0, 0));

            // Its writer fills: the peer reads nothing.
            run.shell.disconnects.clear();
            let (mut client, connection) = run.approved(&scratch.socket());
            client.send(&status_call("call-1"));
            let answer = run.answer(&mut client);
            let Ok(frame) = fabric_desktop_contracts::decode(Entry::AgentResponse, &answer) else {
                panic!("not an agent response");
            };
            // Connected after the answer, so its handshake's deadline is far from the checks.
            let held = run.connect(&scratch.socket());
            let replies = (0..4_096)
                .map(|_| AgentReply {
                    connection,
                    frame: frame.clone(),
                })
                .collect();
            let now = run.now();
            run.shell
                .settle(
                    &mut run.broker,
                    Output {
                        agent: replies,
                        ..Output::default()
                    },
                    now,
                )
                .unwrap();
            assert!(run.shell.connections[&connection].closing);
            assert_eq!(run.shell.disconnects, vec![connection]);
            run.await_closing(connection);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (1, 1), "the held connection stays");
            client.hang_up();
            run.release(held);
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert_eq!(run.counts(), (0, 0));
            assert!(run.stop());
        }

        /// A client the accept thread refused, once the refusal reached it. The accept thread
        /// counts a refusal just after it shuts the stream, so the count can land a moment
        /// after the client sees the end.
        fn refused_client(socket: &Path) {
            let mut refused = Client::connect(socket);
            let began = Instant::now();
            while !refused.ended {
                assert!(began.elapsed() < WATCHDOG, "the refusal in time");
                refused.fill();
                thread::sleep(Duration::from_millis(5));
            }
            refused.hang_up();
        }

        /// R6-63, R6-64, CD17: a connection refused at the accept feeds no disconnect and makes
        /// no entry, and neither does a connection the core never heard from. The refusal is
        /// fed at the start of a turn, once, and opens the core's audit window of the
        /// handshake, whose end becomes the broker's next due time. A refusal counted before
        /// the quit is fed by the quit: of the three refused before it, the first two are
        /// counted when the quit begins, so at most one is left after it, while a quit that fed
        /// nothing would leave two or three.
        #[test]
        fn refusals_at_the_accept_feed_no_disconnect_and_are_drained_once() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            assert_eq!(run.broker.next_due_ms(), None);
            let mut silent = Vec::new();
            for _ in 0..MAX_HANDSHAKES {
                silent.push(run.connect(&scratch.socket()));
            }
            assert_eq!(run.counts(), (MAX_HANDSHAKES, MAX_HANDSHAKES));

            refused_client(&scratch.socket());
            let (before, after, due) = loop {
                let before = now_ms();
                run.pump();
                let after = now_ms();
                if let Some(due) = run.broker.next_due_ms() {
                    break (before, after, due);
                }
            };
            let listener = run.shell.listener.as_ref().expect("a listener");
            assert_eq!(listener.counters().take_refusals(), Vec::new());
            let window = u64::try_from(HANDSHAKE_AUDIT_WINDOW_MS).unwrap();
            assert!(
                (before + window..=after + window).contains(&due),
                "{due} not within {before}..{after} plus the window"
            );
            assert_eq!(run.shell.connections.len(), MAX_HANDSHAKES);
            assert!(run.shell.disconnects.is_empty());

            for (client, connection) in silent {
                client.hang_up();
                run.await_closing(connection);
            }
            assert!(run.shell.disconnects.is_empty());
            assert_eq!(run.counts(), (0, 0));

            let mut silent = Vec::new();
            for _ in 0..MAX_HANDSHAKES {
                silent.push(run.connect(&scratch.socket()));
            }
            refused_client(&scratch.socket());
            // The accept thread takes one stream at a time: a refusal seen by its client means
            // the count of the one before it has landed.
            refused_client(&scratch.socket());
            refused_client(&scratch.socket());
            let now = run.now();
            run.shell.quit(&mut run.broker, now).unwrap();
            let listener = run.shell.listener.as_ref().expect("a listener");
            let left = listener.counters().take_refusals();
            assert!(
                matches!(left.as_slice(), [] | [(HandshakeFailure::TooMany, 1)]),
                "{left:?}: the quit fed the refusals counted before it"
            );
            for (client, _) in silent {
                client.hang_up();
            }
            assert!(run.stop());
        }

        /// bt14 (C.9.6, CD18, B.8.5): fifteen held answers settle in one step, here when their
        /// hold passes on the core's clock. All fifteen arrive, in the order they were held,
        /// with no turn after that step, and the connection stays open.
        #[test]
        fn bt14_fifteen_held_answers_settle_in_one_step_and_all_arrive() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::Classifier, true);
            run.pump();
            let (mut client, connection) = run.approved(&scratch.socket());
            let _jobs = run.fifteen_held(&mut client);

            run.offset_ms = u64::try_from(AGENT_ANSWER_HOLD_MS).unwrap() + 1_000;
            let now = run.now();
            run.shell.turn(&mut run.broker, Input::Tick, now).unwrap();
            let mut lines = Vec::new();
            let began = Instant::now();
            while lines.len() < 15 {
                assert!(began.elapsed() < WATCHDOG, "fifteen answers in time");
                assert!(!client.ended, "the connection ended");
                match client.line() {
                    Some(line) => lines.push(line),
                    None => thread::sleep(Duration::from_millis(5)),
                }
            }
            assert_eq!(ids_of(&lines), calls());
            for line in &lines {
                let answer = value(line);
                assert!(
                    answer["result"]["request"]["request_id"].is_string(),
                    "{answer}"
                );
            }
            let entry = &run.shell.connections[&connection];
            assert!(!entry.closing);
            assert!(entry.writer.as_ref().is_some_and(AgentWriter::is_open));

            client.send(&status_call("status-1"));
            let answer = value(&run.answer(&mut client));
            assert_eq!(answer["id"], json!("status-1"), "{answer}");
            assert!(!client.ended);
            assert!(run.shell.disconnects.is_empty());
            client.hang_up();
            assert!(run.stop());
        }

        /// bt15, first half (CD19, B.8.4): a quit with held answers. The quit answers each held
        /// call, and every answer is written before the stop's writers' phase ends: the writer
        /// ended within its bound, and the peer reads all fifteen and then the end.
        #[test]
        fn bt15_a_quit_with_held_answers_writes_each_before_the_stop_returns() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::Classifier, true);
            run.pump();
            let (mut client, _) = run.approved(&scratch.socket());
            let _jobs = run.fifteen_held(&mut client);

            // The reader polls: on macOS a blocking read can miss the end that its peer's
            // shutdown gives and wait for its whole timeout.
            let reader = client.stream.try_clone().expect("a second handle");
            reader.set_nonblocking(true).expect("a stream that polls");
            let reading = thread::spawn(move || {
                let deadline = Instant::now() + WATCHDOG;
                let mut bytes = Vec::new();
                let mut buf = [0_u8; 65_536];
                let mut reader = reader;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => return bytes,
                        Ok(n) => bytes.extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "no end in time");
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(e) if e.kind() == ErrorKind::Interrupted => {}
                        Err(e) => panic!("the end in time: {e}"),
                    }
                }
            });

            let now = run.now();
            run.shell.quit(&mut run.broker, now).unwrap();
            let deadline = after_ms(Instant::now(), QUIT_WRITE_BOUND_MS);
            let began = Instant::now();
            let ended = stop_agent_channel(
                run.shell.listener.as_ref(),
                &mut run.shell.connections,
                deadline,
                || {},
            );
            assert!(ended, "a writer did not end within its bound");
            assert!(
                began.elapsed()
                    <= Duration::from_millis(QUIT_WRITE_BOUND_MS) + Duration::from_secs(1)
            );
            assert!(!scratch.socket().exists());
            assert!(run.stop());

            let bytes = reading.join().expect("the reader");
            let lines: Vec<Vec<u8>> = bytes
                .split(|b| *b == b'\n')
                .filter(|line| !line.is_empty())
                .map(<[u8]>::to_vec)
                .collect();
            assert_eq!(ids_of(&lines), calls());
            for line in &lines {
                let answer = value(line);
                assert!(
                    answer["result"]["request"]["status"].is_object(),
                    "{answer}"
                );
                assert_eq!(answer["result"]["result"], Value::Null, "{answer}");
            }
            client.hang_up();
        }

        /// R6-61, R6-72, CD19: the stop sends every writer its close, waits for the writers
        /// together until its one deadline, shuts down the writer still writing, and removes the
        /// socket. A peer that reads gets the end; the writer of a peer that never reads holds a
        /// frame larger than the socket takes, which the test queues, and is shut down at the
        /// deadline. Every writer has ended soon after.
        #[test]
        fn the_stop_removes_the_socket_and_joins_every_writer_within_its_bound() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            let (mut reading, _) = run.connect(&scratch.socket());
            let (stuck, connection) = run.connect(&scratch.socket());
            let big = format!("{}\n", "x".repeat(1 << 20));
            run.shell.connections[&connection]
                .writer
                .as_ref()
                .expect("a writer")
                .send(big)
                .expect("queued");
            let deadline = after_ms(Instant::now(), QUIT_WRITE_BOUND_MS);
            let began = Instant::now();
            let ended = stop_agent_channel(
                run.shell.listener.as_ref(),
                &mut run.shell.connections,
                deadline,
                || {},
            );
            let took = began.elapsed();
            assert!(!ended, "the stuck writer ended");
            assert!(
                took <= Duration::from_millis(QUIT_WRITE_BOUND_MS) + Duration::from_secs(1),
                "the stop took {took:?}"
            );
            assert!(!scratch.socket().exists());
            let began = Instant::now();
            while !run
                .shell
                .connections
                .values()
                .all(|entry| entry.writer.as_ref().is_some_and(AgentWriter::is_finished))
            {
                assert!(
                    began.elapsed() < Duration::from_secs(1),
                    "the writers ended"
                );
                thread::sleep(Duration::from_millis(5));
            }
            let began = Instant::now();
            while !reading.ended {
                assert!(began.elapsed() < WATCHDOG, "the end in time");
                reading.fill();
                thread::sleep(Duration::from_millis(5));
            }
            assert!(run.stop());
            reading.hang_up();
            stuck.hang_up();
        }

        /// R6-61, R6-72, CD19: `Shell::stop` itself ends the agent channel within its bound,
        /// taken when the stop begins: with a writer whose peer never reads holding a frame
        /// larger than the socket takes, which the test queues, the stop returns within
        /// `QUIT_WRITE_BOUND_MS` and a margin, the socket is gone, and that writer's connection
        /// is shut down, so its peer reads the end soon after.
        #[test]
        fn the_shell_s_stop_ends_a_stuck_writer_within_its_bound() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            let (mut stuck, connection) = run.connect(&scratch.socket());
            let big = format!("{}\n", "x".repeat(1 << 20));
            run.shell.connections[&connection]
                .writer
                .as_ref()
                .expect("a writer")
                .send(big)
                .expect("queued");
            let began = Instant::now();
            assert!(run.stop());
            let took = began.elapsed();
            assert!(
                took <= Duration::from_millis(QUIT_WRITE_BOUND_MS) + Duration::from_secs(1),
                "the stop took {took:?}"
            );
            assert!(!scratch.socket().exists());
            let began = Instant::now();
            while !stuck.ended {
                assert!(began.elapsed() < Duration::from_secs(1), "the end in time");
                stuck.fill();
                stuck.read.clear();
                thread::sleep(Duration::from_millis(5));
            }
            stuck.hang_up();
        }

        /// R6-61: the stop removes the socket file only while it is this user's socket; a
        /// regular file at its path, put there by the test after the bind, stays.
        #[test]
        fn the_stop_leaves_a_regular_file_at_the_socket_s_path() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            assert!(run.shell.listener.is_some());
            std::fs::remove_file(scratch.socket()).expect("the socket removed");
            std::fs::write(scratch.socket(), "a file").expect("a regular file");
            assert!(run.stop());
            assert_eq!(
                std::fs::read_to_string(scratch.socket()).expect("the file"),
                "a file"
            );
        }

        /// The health notices in what the shell wrote, each the agent channel's state and its
        /// problem.
        fn channel_notices(run: &mut Run) -> Vec<(Value, Value)> {
            run.shell
                .stdout_mut()
                .split(|b| *b == b'\n')
                .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                .filter(|frame| frame["change"]["kind"] == json!("health"))
                .map(|frame| {
                    let health = &frame["change"]["health"];
                    (
                        health["agent_channel"].clone(),
                        health["agent_channel_problem"].clone(),
                    )
                })
                .collect()
        }

        /// R6-80, R6-59: the accept thread's guard, dropped as the thread ends, reaches the
        /// core's health as not listening with `bind_failed` with no owner line. Its event
        /// gives no input and makes the next turn due at once; that turn, a tick as main makes
        /// it, feeds the state at its start, once. The guard is dropped by the test; the accept
        /// thread drops it only when it panics, and its socket still accepts here.
        #[test]
        fn the_end_of_the_accept_thread_reaches_the_health_with_no_owner_line() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            let snapshot = run.owner("get_snapshot", json!({}));
            assert_eq!(snapshot["health"]["agent_channel"], json!("listening"));
            run.owner("subscribe", json!({"cursor": snapshot["cursor"].clone()}));
            run.shell.stdout_mut().clear();

            let listener = run.shell.listener.as_ref().expect("a listener");
            drop(crate::listener::AcceptEnded::of(
                listener,
                &run.shell.events,
            ));
            let event = run
                .events
                .recv_timeout(WATCHDOG)
                .expect("the guard's event");
            assert!(matches!(event, Event::Agent(AgentEvent::AcceptEnded)));
            assert!(run.shell.input(&run.broker, event).is_none());
            assert_eq!(
                run.shell.pending_channel,
                Some(Err(AgentChannelProblem::BindFailed))
            );
            let due = run.shell.next_due_ms(&run.broker);
            assert_eq!(due, Some(0));
            assert!(next_event(&run.events, due).is_none(), "the turn is due");
            let now = run.now();
            run.shell.turn(&mut run.broker, Input::Tick, now).unwrap();
            assert!(run.shell.pending_channel.is_none());
            let not_listening = (json!("not_listening"), json!("bind_failed"));
            assert_eq!(
                channel_notices(&mut run),
                std::slice::from_ref(&not_listening)
            );

            for _ in 0..3 {
                run.pump();
            }
            assert!(run.shell.pending_channel.is_none());
            assert_eq!(channel_notices(&mut run), [not_listening]);
            assert!(run.stop());
        }

        /// R6-89: the accept thread's end makes a turn due by itself, also when its event is
        /// lost. Two clients connect and hang up before any line; the test takes their four
        /// events, two openings and two closings, and queues them again, so the main channel is
        /// full when the guard is dropped and the guard's event is lost. Those events give no
        /// input (the core was never told of either connection), so none of them makes a turn;
        /// once they are taken, the next due time is zero, and the next turn, a tick as main
        /// makes it, sends the health notice with `bind_failed`, once. The guard is dropped by
        /// the test; the accept thread drops it only when it panics.
        #[test]
        fn the_end_of_the_accept_thread_makes_a_turn_due_when_its_event_is_lost() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            let snapshot = run.owner("get_snapshot", json!({}));
            assert_eq!(snapshot["health"]["agent_channel"], json!("listening"));
            run.owner("subscribe", json!({"cursor": snapshot["cursor"].clone()}));
            run.shell.stdout_mut().clear();

            for _ in 0..2 {
                Client::connect(&scratch.socket()).hang_up();
            }
            let taken: Vec<Event> = (0..QUEUED_EVENTS)
                .map(|_| run.events.recv_timeout(WATCHDOG).expect("a reader's event"))
                .collect();
            let openings = taken
                .iter()
                .filter(|e| matches!(e, Event::Agent(AgentEvent::Opened { .. })))
                .count();
            let closings = taken
                .iter()
                .filter(|e| matches!(e, Event::Agent(AgentEvent::Closed { .. })))
                .count();
            assert_eq!((openings, closings), (2, 2));
            for event in taken {
                assert!(
                    run.shell.events.try_send(event).is_ok(),
                    "a place in the channel"
                );
            }

            let listener = run.shell.listener.as_ref().expect("a listener");
            drop(crate::listener::AcceptEnded::of(
                listener,
                &run.shell.events,
            ));
            assert!(listener.accept_ended());
            for _ in 0..QUEUED_EVENTS {
                let event = run.events.try_recv().expect("a queued event");
                assert!(
                    matches!(
                        event,
                        Event::Agent(AgentEvent::Opened { .. } | AgentEvent::Closed { .. })
                    ),
                    "only openings and closings were queued"
                );
                assert!(run.shell.input(&run.broker, event).is_none(), "no input");
            }
            assert!(
                matches!(run.events.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "the guard's event was lost"
            );
            assert!(run.shell.pending_channel.is_none());
            assert_eq!(run.counts(), (0, 0));

            let due = run.shell.next_due_ms(&run.broker);
            assert_eq!(due, Some(0));
            assert!(next_event(&run.events, due).is_none(), "the turn is due");
            let now = run.now();
            run.shell.turn(&mut run.broker, Input::Tick, now).unwrap();
            let not_listening = (json!("not_listening"), json!("bind_failed"));
            assert_eq!(
                channel_notices(&mut run),
                std::slice::from_ref(&not_listening)
            );
            assert_ne!(run.shell.next_due_ms(&run.broker), Some(0));

            for _ in 0..3 {
                run.pump();
            }
            assert_eq!(channel_notices(&mut run), [not_listening]);
            assert!(run.stop());
        }

        /// R6-84, R6-78 (c): once the agent channel's steps of the stop (`end_agent_channel`)
        /// are done and the connections' entries are dropped, a peer that waits in a blocking
        /// read with no timeout from before sees the end, within the reader's poll and a
        /// margin. The test runs `end_agent_channel` by itself, before the rest of the stop;
        /// that `Shell::stop` calls it before the rule checker's stop is met by reading
        /// `Shell::stop`, not by this test.
        #[test]
        fn a_waiting_peer_sees_the_end_once_the_agent_steps_are_done_and_the_entries_dropped() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            let (client, _) = run.approved(&scratch.socket());
            let waiting = client.stream.try_clone().expect("a second handle");
            waiting.set_nonblocking(false).expect("a stream that waits");
            waiting
                .set_read_timeout(None)
                .expect("a read with no timeout");
            let (done, ended) = mpsc::channel();
            thread::spawn(move || {
                let mut waiting = waiting;
                let mut bytes = Vec::new();
                let _ = done.send(waiting.read_to_end(&mut bytes).map(|_| bytes));
            });
            thread::sleep(Duration::from_millis(5));

            let deadline = after_ms(Instant::now(), QUIT_WRITE_BOUND_MS);
            let connections = std::mem::take(&mut run.shell.connections);
            assert!(end_agent_channel(
                run.shell.listener.as_ref(),
                connections,
                deadline,
                || {}
            ));
            let within = 2 * Duration::from_millis(READ_POLL_MS) + Duration::from_secs(1);
            match ended.recv_timeout(within) {
                Ok(read) => assert!(read.expect("the end, not an error").is_empty()),
                Err(_) => panic!("the peer waited in its read for {within:?} and saw no end"),
            }
            assert!(run.stop());
            client.hang_up();
        }

        /// R6-87 (b), a residual: a proof the reader handed over in the last moments of the
        /// handshake's time, which the core handles after the reader's deadline passed. The
        /// reader has ended the stream and announced the closing; the core still takes the
        /// proof inside its own window and binds the connection; then the closing feeds the
        /// disconnect, once, which ends the session. The end state is clean: the entry is gone,
        /// the counts are back, and the agent has no session. The test holds the proof and the
        /// closing and gives them to the shell in that order, as a flood can delay them.
        #[test]
        fn a_proof_handled_after_the_reader_s_deadline_ends_in_a_clean_state() {
            let scratch = Scratch::new();
            let mut run = Run::begin(&scratch, ProverChoice::None, true);
            run.pump();
            let (client, first) = run.approved(&scratch.socket());
            client.hang_up();
            run.await_closing(first);
            run.shell.disconnects.clear();
            let snapshot = run.owner("get_snapshot", json!({}));
            let agent = id(snapshot["agents"][0]["agent_id"]
                .as_str()
                .expect("the agent"));
            let key = key();

            let (mut late, connection) = run.connect(&scratch.socket());
            let hello_at = run.now();
            let nonce = run.hello(&mut late, &agent, &key);
            let line = prove_line(&id("prove-1"), signature(&key, &agent, &nonce));
            let proof = AgentEvent::Line {
                connection,
                line: line.trim_end_matches('\n').as_bytes().to_vec(),
            };
            let closed = match run.events.recv_timeout(WATCHDOG) {
                Ok(Event::Agent(AgentEvent::Closed { connection: c })) if c == connection => {
                    Event::Agent(AgentEvent::Closed { connection: c })
                }
                Ok(_) => panic!("expected the reader's closing at its deadline"),
                Err(e) => panic!("no closing at the reader's deadline: {e}"),
            };

            let input = run
                .shell
                .agent_input(&run.broker, proof)
                .expect("the proof maps");
            run.shell
                .turn(&mut run.broker, input, hello_at + 1_000)
                .unwrap();
            assert_eq!(run.shell.connections[&connection].phase, Phase::Bound);
            assert_eq!(run.counts(), (1, 0));
            assert!(run.shell.disconnects.is_empty());
            let snapshot = run.owner("get_snapshot", json!({}));
            assert!(
                !snapshot["agents"][0]["session"].is_null(),
                "the proof opened a session: {}",
                snapshot["agents"][0]
            );

            let input = run
                .shell
                .input(&run.broker, closed)
                .expect("the disconnect");
            let now = run.now();
            run.shell.turn(&mut run.broker, input, now).unwrap();
            for _ in 0..3 {
                run.pump();
            }
            assert_eq!(run.shell.disconnects, vec![connection]);
            assert!(!run.shell.connections.contains_key(&connection));
            assert_eq!(run.counts(), (0, 0));
            let snapshot = run.owner("get_snapshot", json!({}));
            assert!(
                snapshot["agents"][0]["session"].is_null(),
                "{}",
                snapshot["agents"][0]
            );
            late.hang_up();
            assert!(run.stop());
        }
    }
}
