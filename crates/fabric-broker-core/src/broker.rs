//! The broker facade the process shell calls (design 10.4): start, one input at a time, due
//! work, quit, the close of the store; the unavailable mode while the store cannot be opened,
//! its reopen, and the halt after a failed write.

use fabric_desktop_contracts::agent::EventView;
use fabric_desktop_contracts::owner::AgentChannelProblem;
#[cfg(debug_assertions)]
use fabric_desktop_contracts::owner::{Account, Destination};
#[cfg(debug_assertions)]
use fabric_desktop_contracts::scalar::{Id, Label};
use fabric_desktop_contracts::{Frame, Limits};
use fabric_storage::{OpenError, Store, StoreFault};

use crate::owner::OwnerChannel;
use crate::ports::*;
use crate::service::core::{Core, CoreOpenError};

/// The broker's name in `hello`.
pub const BROKER_NAME: &str = "fabric-broker";
/// A proof without a result after this long is undecided.
pub const PROOF_WATCHDOG_MS: u64 = 35_000;
/// Re-proofs per purpose over a request's life.
pub const MAX_REPROOFS: u32 = 3;
/// The bound of a provider call: an order's `deadline_ms` is the sending commit's time plus
/// this, and the shell bounds a provider call by its stamp plus this.
pub const PROVIDER_CALL_MS: u64 = 30_000;
/// How long past its `deadline_ms` the core waits for an order's answer before its watchdog
/// ends the order.
pub const ORDER_WATCHDOG_MARGIN_MS: u64 = 5_000;
/// The most bytes an observed event's before-view may take in canonical form. An observe
/// answer whose view passes it, or whose whole evidence passes the store's
/// `MAX_EVIDENCE_BYTES`, is not stored, and the owner is shown no view larger than it.
pub const MAX_BEFORE_VIEW_BYTES: usize = 393_216;
/// The most bytes the before-view and the after-view of one request's details may take
/// together in canonical form (448 KiB). When the two pass it, the details send no after-view
/// and keep the before-view; each view alone is still bounded by `MAX_BEFORE_VIEW_BYTES`. So an
/// event of up to 224 KiB can show both views, and the largest details answer, with every value
/// from outside the broker at its longest canonical form, fits one frame.
pub const MAX_DETAIL_VIEWS_BYTES: usize = 458_752;
/// An event Fabric created whose create reached `applied` or `reconciled` less than this long
/// ago may still be missing from the provider's answers: an observe that finds it absent is
/// tried again as for a transient failure before the request ends.
pub const FRESH_CREATE_ABSENT_MS: i64 = 300_000;
/// How long after a change's outcome became unknown its first reconcile read waits: the commit
/// that leaves the outcome unknown, and recovery, make the request due this long after their
/// time.
pub const RECONCILE_FIRST_READ_DELAY_MS: i64 = 10_000;
/// The least time between the first reconcile read-back that does not find the change as
/// approved and the read that may conclude the change is absent.
pub const RECONCILE_SECOND_READ_MS: i64 = 60_000;
/// The most bytes a read's result may take in canonical form. A read answer past it does not
/// fit its order: nothing is stored and the read fails.
pub const MAX_READ_RESULT_BYTES: usize = 786_432;
/// How long a read's held result is kept: the storing commit sets its purge time to the
/// commit's time plus this.
pub const HELD_RESULT_LIFETIME_MS: i64 = 86_400_000;
/// How far the storing check of a read widens an all-day event's span on each side before it
/// tests the overlap with the read's window (14 hours, the widest UTC offset). The widened span
/// exists only inside that check.
pub const ZONE_SLACK_MS: i64 = 50_400_000;
/// How often the unavailable mode may try to open the store again.
pub const REOPEN_INTERVAL_MS: u64 = 5_000;
/// A session with no call for this long ends.
pub const SESSION_IDLE_MS: i64 = 1_800_000;
/// How long the answer to a call that inserted a request is held for the request to settle:
/// past it the answer leaves with the request's status of that moment.
pub const AGENT_ANSWER_HOLD_MS: i64 = 20_000;
/// The most answers held on one connection; past it a call is answered at once.
pub const MAX_HELD_PER_CONNECTION: usize = 16;
/// The window of one `busy` audit row per agent.
pub const BUSY_AUDIT_WINDOW_MS: i64 = 60_000;
/// How long a connection has for its handshake: a challenge's deadline is its hello's time plus
/// this, on the core clock.
pub const HANDSHAKE_MS: i64 = 5_000;
/// The most connections in a handshake at once: the core refuses one more hello `too_many`.
pub const MAX_HANDSHAKES: usize = 8;
/// The bytes of the nonce of a challenge.
pub const NONCE_BYTES: usize = 32;
/// The window of one `handshake_failed` audit row per cause and known agent id.
pub const HANDSHAKE_AUDIT_WINDOW_MS: i64 = 60_000;
/// The least time between two keys a waiting agent proves: a new key proved sooner after the
/// current one is refused `key_change_too_soon`.
pub const KEY_CHANGE_INTERVAL_MS: i64 = 60_000;
/// The most keys a waiting agent may prove after its first: past it a new key is refused
/// `too_many_keys`, and the owner removes the agent and adds it again.
pub const MAX_KEY_CHANGES: u64 = 20;
/// The most sessions one agent may start through the handshake within
/// `SESSION_START_WINDOW_MS`: one more is answered `busy`.
pub const SESSIONS_PER_AGENT_WINDOW: usize = 6;
/// The window over which an agent's session starts are counted.
pub const SESSION_START_WINDOW_MS: i64 = 60_000;

/// How a transient provider failure is retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Retries after the first attempt.
    pub max_retries: u32,
    /// The wait before each retry.
    pub backoff_ms: [u64; 3],
    /// The whole time a request may spend retrying.
    pub budget_ms: u64,
}

impl RetryPolicy {
    /// The plan's policy: three retries after 2, 4 and 8 seconds, within two minutes.
    pub const PLAN: RetryPolicy = RetryPolicy {
        max_retries: 3,
        backoff_ms: [2_000, 4_000, 8_000],
        budget_ms: 120_000,
    };
}

/// The broker's fixed settings.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The build named in `hello`.
    pub build: String,
    /// The request limits.
    pub limits: Limits,
    /// The retry policy.
    pub retry: RetryPolicy,
}

impl Settings {
    /// `Limits::CD_G0`, `RetryPolicy::PLAN`.
    #[must_use]
    pub fn cd_w04(build: String) -> Settings {
        Settings {
            build,
            limits: Limits::CD_G0,
            retry: RetryPolicy::PLAN,
        }
    }
}

/// Fixed at start (D13).
#[derive(Clone, Debug)]
pub struct Attachments {
    /// The prover, if one runs.
    pub prover: Option<ProverIdentity>,
    /// The provider worker's kind, if one runs.
    pub provider: Option<ProviderKind>,
}

impl Attachments {
    /// Whether a run with these attachments serves the practice calendar: the practice provider
    /// is attached (ruling R6-16). The agent's proof answer reads it.
    #[cfg(debug_assertions)]
    pub(crate) fn practice(&self) -> bool {
        self.provider == Some(ProviderKind::Practice)
    }

    /// A release build has no practice provider, so its runs never serve the practice calendar
    /// (ruling R6-16).
    #[cfg(not(debug_assertions))]
    pub(crate) fn practice(&self) -> bool {
        false
    }

    /// The capability `hello` lists for these attachments: `practice_calendar` with the practice
    /// provider, `google_calendar` with Google, none without a provider (README section 7,
    /// rulings R6-16, R8-85). The provider is one value, so the two names never appear together.
    pub(crate) fn capability(&self) -> Option<&'static str> {
        match self.provider {
            #[cfg(debug_assertions)]
            Some(ProviderKind::Practice) => {
                Some(fabric_desktop_contracts::owner::CAPABILITY_PRACTICE_CALENDAR)
            }
            Some(ProviderKind::Google) => {
                Some(fabric_desktop_contracts::owner::CAPABILITY_GOOGLE_CALENDAR)
            }
            None => None,
        }
    }
}

/// The kind of provider a run attaches (ED8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    /// The practice provider of the debug builds: it serves the practice account only.
    #[cfg(debug_assertions)]
    Practice,
    /// Google: it serves an account with a provider account.
    Google,
}

/// Opens the store; called by `Core::open` at start and for every reopen attempt.
pub type Opener = Box<dyn FnMut(i64) -> Result<Store, OpenError> + Send>;

/// An agent the seed creates: an agents row and no enrollment, approved by construction (V13).
#[cfg(debug_assertions)]
#[derive(Clone, Debug)]
pub struct SeedAgent {
    /// The agent.
    pub agent_id: Id,
    /// Its registered name.
    pub registered_name: Label,
    /// Where data approved for it goes.
    pub destination: Destination,
}

/// Records created if absent, for the synthetic agent and the tests. Debug builds only (D11,
/// D26).
#[cfg(debug_assertions)]
#[derive(Clone, Debug, Default)]
pub struct Seed {
    /// Agents to create, each as an agents row with no enrollment; an id that has an
    /// enrollment is skipped. Each counts as approved and gets the calendar list until revoked,
    /// once ever (V13, V22).
    pub agents: Vec<SeedAgent>,
    /// Accounts to add.
    pub accounts: Vec<Account>,
}

/// One input to the broker.
#[allow(
    clippy::large_enum_variant,
    reason = "one input at a time on the main thread"
)]
pub enum Input {
    /// One owner line, without its newline.
    OwnerLine(Vec<u8>),
    /// An owner line longer than the frame limit.
    OwnerOversized,
    /// Something from the agent adapter.
    Agent(AgentInput),
    /// A prover worker's result.
    ProofDone(ProofDone),
    /// A prover worker's result for a system job.
    SystemProofDone(SystemProofDone),
    /// A provider worker's result, with the provider's view of the event it returned when the
    /// answer is `Applied` with a returned event that is not confirmed.
    Attempt(AttemptDone, Option<EventView>),
    /// The prover's status changed: its health, or only the problem while unavailable.
    ProverHealth(ProverStatus),
    /// The state of the agent channel's listener: `Ok` while it listens, or the problem that
    /// keeps it from listening.
    AgentChannel(Result<(), AgentChannelProblem>),
    /// Due work only.
    Tick,
    /// A provider worker's answer to an observe order.
    Observed(ObserveDone),
    /// A provider worker's answer to a read order.
    ReadDone(ReadDone),
    /// A provider worker's answer to a reconcile order, with the provider's view of the event
    /// it found for a create whose content differs from the approval.
    Reconciled(ReconcileDone, Option<EventView>),
    /// A provider worker's answer to a list order.
    Listed(ListDone),
    /// The sign-in worker's outcome of a sign-in.
    Connected(ConnectOutcome),
    /// The unlink worker's answer to a supersede: `ended` is true when it ended a sign-in that
    /// was running.
    Superseded {
        /// The sign-in the supersede named.
        flow: FlowName,
        /// Whether it ended a running sign-in.
        ended: bool,
    },
    /// The unlink worker's answer to an unlink: `outcome` is the revocation attempt's, `None`
    /// when none was asked.
    Unlinked {
        /// The id of the unlink, as its order carried it.
        unlink_id: u64,
        /// The account.
        account_id: fabric_desktop_contracts::scalar::Id,
        /// How the revocation attempt ended.
        outcome: Option<RevokeOutcome>,
    },
}

/// Work for a worker thread.
#[allow(clippy::large_enum_variant, reason = "jobs are few and moved once")]
pub enum Job {
    /// A proof for the prover worker.
    Prove(ProofJob),
    /// A system proof for the prover worker.
    ProveSystem(SystemProofJob),
    /// An attempt for the provider worker.
    Dispatch(DispatchOrder),
    /// An observation of one event for the provider worker.
    Observe(ObserveOrder),
    /// A read of the calendars an action names for the provider worker.
    Read(ReadOrder),
    /// A read back of one changed event for the provider worker.
    Reconcile(ReconcileOrder),
    /// A list of one account's calendars for the provider worker.
    List(ListOrder),
    /// A sign-in for the sign-in worker.
    Connect(ConnectOrder),
    /// The end of a sign-in, for the unlink worker.
    Supersede(FlowName),
    /// Forgets the account's stored token, for the sign-in worker.
    Forget(fabric_desktop_contracts::scalar::Id),
    /// The unlink of an account, for the unlink worker.
    Unlink(UnlinkOrder),
}

/// What one call to the broker produced.
#[derive(Default)]
pub struct Output {
    /// Frames for the owner channel, in order.
    pub owner: Vec<Frame>,
    /// Frames for agent connections.
    pub agent: Vec<AgentReply>,
    /// Agent connections to close.
    pub close: Vec<ConnectionId>,
    /// The connections whose handshake this call ended `approved`: each now carries a session.
    pub bound: Vec<ConnectionId>,
    /// Empty when `halt` is set: a halted step's jobs are dropped (D7).
    pub jobs: Vec<Job>,
    /// Fixed-text lines for stderr (the clock line of 5.1).
    pub stderr: Vec<String>,
    /// Set after a failed write: main writes `owner`, prints the fault, exits 75.
    pub halt: Option<StoreFault>,
}

/// Why the broker could not start.
#[derive(Debug)]
pub enum StartError {
    /// Exit 78.
    Config(OpenError),
    /// Exit 75.
    Halt(StoreFault),
}

impl std::fmt::Display for StartError {
    /// Fixed text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::Config(error) => write!(f, "the broker cannot start: {error}"),
            StartError::Halt(fault) => {
                write!(f, "the broker stopped while recovering its store: {fault}")
            }
        }
    }
}

/// The core when the store is open, or the reason it is not.
#[allow(
    clippy::large_enum_variant,
    reason = "one state per broker, replaced only on reopen"
)]
enum State {
    Ready(Core),
    Unavailable {
        reason: fabric_storage::Unavailable,
        last_attempt_ms: u64,
    },
}

/// The broker.
pub struct Broker {
    state: State,
    owner: OwnerChannel,
    opener: Opener,
    settings: Settings,
    /// The attachments the next `Core::open` starts from; while the store is unavailable, the
    /// prover's health is the latest status told (R5-93).
    attachments: Attachments,
    /// The configuration texts of agents, for `get_agent_configuration` (C.10).
    texts: ConfigurationTexts,
    /// The fault of a failed write: the run is over (D7); every later call answers it again.
    halted: Option<StoreFault>,
    /// True after `quit`: no input is taken and no job begins.
    stopped: bool,
}

/// Moves what the core's steps produced into `out`; the notices go through the owner channel,
/// which rings them and writes them while subscribed.
fn drain(core: &mut Core, owner: &mut OwnerChannel, out: &mut Output) {
    let outbox = core.take_outbox();
    out.owner.extend(owner.publish(outbox.notices));
    out.agent.extend(outbox.agent);
    out.close.extend(outbox.close);
    out.bound.extend(outbox.bound);
    out.jobs.extend(outbox.jobs);
    out.stderr.extend(outbox.stderr);
}

/// True when the line is an owner request that needs the store: every method but `hello`. A
/// line that does not decode is refused without the store.
fn needs_store(line: &[u8]) -> bool {
    matches!(
        fabric_desktop_contracts::decode(fabric_desktop_contracts::Entry::OwnerRequest, line),
        Ok(Frame::OwnerRequest(request))
            if request.call.method() != fabric_desktop_contracts::owner::OwnerMethod::Hello
    )
}

/// One input against a ready core: due work, the input, due work again, then the held answers
/// that settled or whose hold passed (5.1, B.8.3).
fn step_ready(
    core: &mut Core,
    owner: &mut OwnerChannel,
    texts: &ConfigurationTexts,
    input: Input,
    raw_now_ms: u64,
    out: &mut Output,
) -> Result<(), StoreFault> {
    let now = core.now_ms(raw_now_ms);
    core.pump()?;
    drain(core, owner, out);
    match input {
        Input::OwnerLine(line) => {
            let (frames, fault) = owner.answer(core, texts, &line, now);
            drain(core, owner, out);
            out.owner.extend(frames);
            if let Some(fault) = fault {
                return Err(fault);
            }
        }
        Input::OwnerOversized => out.owner.push(owner.oversized()),
        Input::Agent(input) => core.agent(input)?,
        Input::ProofDone(done) => core.proof_done(done)?,
        Input::Attempt(done, view) => {
            let signal = core.note_signal(
                done.account_signal.as_ref(),
                done.order_id,
                crate::service::link::Answered::Dispatch,
            );
            core.attempt_done(done, view)?;
            core.account_signal(signal)?;
        }
        Input::ProverHealth(status) => core.set_prover_health(status)?,
        Input::AgentChannel(state) => core.set_agent_channel(state)?,
        Input::SystemProofDone(done) => core.system_proof_done(done)?,
        Input::Observed(done) => {
            let signal = core.note_signal(
                done.account_signal.as_ref(),
                done.order_id,
                crate::service::link::Answered::Observe,
            );
            core.observed(done)?;
            core.account_signal(signal)?;
        }
        Input::Reconciled(done, view) => {
            let signal = core.note_signal(
                done.account_signal.as_ref(),
                done.order_id,
                crate::service::link::Answered::Reconcile,
            );
            core.reconciled(done, view)?;
            core.account_signal(signal)?;
        }
        Input::ReadDone(done) => {
            let signal = core.note_signal(
                done.account_signal.as_ref(),
                done.order_id,
                crate::service::link::Answered::Read,
            );
            core.read_done(done)?;
            core.account_signal(signal)?;
        }
        Input::Listed(done) => {
            let signal = core.note_signal(
                done.account_signal.as_ref(),
                done.order_id,
                crate::service::link::Answered::List,
            );
            core.listed(done)?;
            core.account_signal(signal)?;
        }
        // A tick brings no input: the pumps before and after it do the due work.
        Input::Tick => {}
        Input::Connected(outcome) => core.connected(outcome)?,
        // The core does nothing with this input: a superseded sign-in ends through its own
        // outcome or its watchdog.
        Input::Superseded { .. } => {}
        Input::Unlinked {
            unlink_id,
            account_id,
            outcome,
        } => core.unlinked(unlink_id, &account_id, outcome)?,
    }
    drain(core, owner, out);
    core.pump()?;
    core.wake_held()?;
    drain(core, owner, out);
    Ok(())
}

impl Broker {
    /// `Core::open` (store, clock, recovery 5.8, first pump); the unavailable mode on `OpenError::Unavailable`.
    /// `texts` gives the configuration text of an agent (C.10); the broker keeps it for its life.
    ///
    /// # Errors
    ///
    /// [`StartError::Config`] for a configuration failure of the store; [`StartError::Halt`]
    /// when the recovery transaction fails.
    pub fn start(
        mut opener: Opener,
        settings: Settings,
        attachments: Attachments,
        texts: ConfigurationTexts,
        now_ms: u64,
    ) -> Result<(Broker, Output), StartError> {
        let mut owner = OwnerChannel::new(settings.build.clone(), attachments.capability());
        let mut out = Output::default();
        let state = match Core::open(&mut opener, settings.clone(), attachments.clone(), now_ms) {
            Ok((core, opened)) => {
                owner.begin_run(opened.notice_sequence, opened.notices);
                out.jobs = opened.jobs;
                State::Ready(core)
            }
            Err(CoreOpenError::Open(OpenError::Unavailable(reason))) => State::Unavailable {
                reason,
                last_attempt_ms: now_ms,
            },
            Err(CoreOpenError::Open(error)) => return Err(StartError::Config(error)),
            Err(CoreOpenError::Halt(fault)) => return Err(StartError::Halt(fault)),
        };
        Ok((
            Broker {
                state,
                owner,
                opener,
                settings,
                attachments,
                texts,
                halted: None,
                stopped: false,
            },
            out,
        ))
    }

    /// Due work, the input, due work again, then the held answers that settled or whose hold
    /// passed. In the unavailable mode an owner frame that needs the store may first try
    /// `Core::open` again (3.4 table).
    pub fn handle(&mut self, input: Input, now_ms: u64) -> Output {
        let mut out = Output::default();
        if let Some(fault) = &self.halted {
            out.halt = Some(fault.clone());
            return out;
        }
        if self.stopped {
            return out;
        }
        let result = match self.state {
            State::Ready(_) => self.handle_ready(input, now_ms, &mut out),
            State::Unavailable { .. } => self.handle_unavailable(input, now_ms, &mut out),
        };
        if let Err(fault) = result {
            self.halt(fault, &mut out);
        }
        out.owner = self.owner.fit_frames(std::mem::take(&mut out.owner));
        out
    }

    /// One input against the ready core.
    fn handle_ready(
        &mut self,
        input: Input,
        now_ms: u64,
        out: &mut Output,
    ) -> Result<(), StoreFault> {
        let Broker {
            state,
            owner,
            texts,
            ..
        } = self;
        let State::Ready(core) = state else {
            return Ok(());
        };
        let result = step_ready(core, owner, texts, input, now_ms, out);
        if result.is_err() {
            drain(core, owner, out);
        }
        result
    }

    /// One input while the store cannot be used (3.4, D8, D9): `hello` answers, every other
    /// method `store_unavailable`; an owner frame that needs the store first tries to reopen it
    /// when the reason may pass and 5 s went by since the last attempt. A reopen runs the whole
    /// `Core::open`, recovery and first pump included, before the frame is answered. No listener
    /// exists while the store cannot be used (CD15), and a ready store never becomes
    /// unavailable again, so no agent input reaches this state from a real connection. Its arms
    /// for an agent are a fallback: a line or an oversized line closes its connection with no
    /// answer; a count of refusals and a disconnect are dropped. The listener's state is
    /// dropped too.
    fn handle_unavailable(
        &mut self,
        input: Input,
        now_ms: u64,
        out: &mut Output,
    ) -> Result<(), StoreFault> {
        let State::Unavailable {
            reason,
            last_attempt_ms,
        } = &mut self.state
        else {
            return Ok(());
        };
        match input {
            Input::OwnerLine(line) => {
                let due = now_ms.saturating_sub(*last_attempt_ms) >= REOPEN_INTERVAL_MS;
                if needs_store(&line) && reason.retry_may_help() && due {
                    *last_attempt_ms = now_ms;
                    match Core::open(
                        &mut self.opener,
                        self.settings.clone(),
                        self.attachments.clone(),
                        now_ms,
                    ) {
                        Ok((core, opened)) => {
                            self.owner.begin_run(opened.notice_sequence, opened.notices);
                            out.jobs.extend(opened.jobs);
                            self.state = State::Ready(core);
                            return self.handle_ready(Input::OwnerLine(line), now_ms, out);
                        }
                        Err(CoreOpenError::Open(OpenError::Unavailable(next))) => *reason = next,
                        // A refusal of the configuration can first appear at a reopen when the
                        // start stopped before those checks, the key statement among them. That
                        // refusal is not shown: the earlier reason stays in hand, and the next
                        // ask that needs the store and is due opens again.
                        Err(CoreOpenError::Open(OpenError::Config { .. })) => {}
                        Err(CoreOpenError::Halt(fault)) => return Err(fault),
                    }
                }
                let State::Unavailable { reason, .. } = &self.state else {
                    return Ok(());
                };
                out.owner
                    .extend(self.owner.answer_unavailable(reason, &line));
            }
            Input::OwnerOversized => out.owner.push(self.owner.oversized()),
            // A connection is closed with no answer: no frame of it reaches a core.
            Input::Agent(
                AgentInput::Line { connection, .. } | AgentInput::Oversized { connection },
            ) => out.close.push(connection),
            #[cfg(debug_assertions)]
            Input::Agent(AgentInput::Connect { connection, .. }) => out.close.push(connection),
            #[cfg(debug_assertions)]
            Input::Agent(AgentInput::Call {
                connection,
                request,
            }) => out.agent.push(crate::service::agent::error_reply(
                connection,
                request.id,
                request.call.method(),
                fabric_desktop_contracts::error::AgentFault::Internal,
                "The broker's store is unavailable; nothing was recorded.",
            )),
            Input::Agent(AgentInput::Disconnect { .. } | AgentInput::Refused { .. })
            | Input::ProofDone(_)
            | Input::SystemProofDone(_)
            | Input::Attempt(..)
            | Input::Observed(_)
            | Input::ReadDone(_)
            | Input::Reconciled(..)
            | Input::Listed(_)
            | Input::Tick => {}
            // No listener exists while the store cannot be used (CD15): a reopened core starts
            // from an unknown state and takes the next one the shell feeds.
            Input::AgentChannel(_) => {}
            // Kept for the next `Core::open` (R5-93): the reopened core starts from the latest
            // status, so the reconcile gate and R5-67 never read a stale one. The core must not
            // depend on the shell starting the Isabelle worker only once the store is open.
            Input::ProverHealth(status) => {
                if let Some(prover) = self.attachments.prover.as_mut() {
                    prover.health = status;
                }
            }
            // No sign-in or unlink runs while the store cannot be used: their answers are
            // dropped.
            Input::Connected(_) | Input::Superseded { .. } | Input::Unlinked { .. } => {}
        }
        Ok(())
    }

    /// A failed write (5.2, D7): the step's jobs are dropped and the run is over.
    fn halt(&mut self, fault: StoreFault, out: &mut Output) {
        out.jobs.clear();
        out.halt = Some(fault.clone());
        self.halted = Some(fault);
    }

    /// Earliest of the store's due requests and held results' purge times, live sessions' idle
    /// deadlines, proof watchdogs, the `busy` and `handshake_failed` windows, the challenges'
    /// deadlines, held answers' deadlines, the list proofs' and list orders' watchdogs, the times
    /// of the wanted lists that are still ahead, and the sign-in watchdogs.
    #[must_use]
    pub fn next_due_ms(&self) -> Option<u64> {
        if self.halted.is_some() || self.stopped {
            return None;
        }
        match &self.state {
            State::Ready(core) => core.next_due_raw_ms(),
            State::Unavailable { .. } => None,
        }
    }

    /// End of stdin (5.8).
    pub fn quit(&mut self, now_ms: u64) -> Output {
        let mut out = Output::default();
        if let Some(fault) = &self.halted {
            out.halt = Some(fault.clone());
            return out;
        }
        if self.stopped {
            return out;
        }
        self.stopped = true;
        let Broker { state, owner, .. } = self;
        let State::Ready(core) = state else {
            return out;
        };
        let _ = core.now_ms(now_ms);
        let result = core.quit();
        drain(core, owner, &mut out);
        if let Err(fault) = result {
            self.halt(fault, &mut out);
        }
        out.owner = self.owner.fit_frames(std::mem::take(&mut out.owner));
        out
    }

    /// Closes the store of a ready broker (R5-160): it runs one WAL checkpoint when a purge has
    /// committed that no checkpoint followed, then closes the connection and releases the
    /// store's lock, after a quit or a halt alike. A broker whose store is unavailable closes
    /// nothing. The shell calls it once the prover's worker has stopped, so the lock covers that
    /// stop.
    ///
    /// # Errors
    ///
    /// A [`StoreFault`] when that checkpoint or the close fails; a busy checkpoint is none.
    pub fn close(self) -> Result<(), StoreFault> {
        match self.state {
            State::Ready(core) => core.close(),
            State::Unavailable { .. } => Ok(()),
        }
    }

    /// Creates the seed's records if absent. Debug builds only.
    #[cfg(debug_assertions)]
    pub fn seed(&mut self, seed: &Seed, now_ms: u64) -> Output {
        let mut out = Output::default();
        if let Some(fault) = &self.halted {
            out.halt = Some(fault.clone());
            return out;
        }
        if self.stopped {
            return out;
        }
        let Broker { state, owner, .. } = self;
        let State::Ready(core) = state else {
            return out;
        };
        let _ = core.now_ms(now_ms);
        let result = core.seed(seed).and_then(|()| {
            drain(core, owner, &mut out);
            core.pump()?;
            core.wake_held()
        });
        drain(core, owner, &mut out);
        if let Err(fault) = result {
            self.halt(fault, &mut out);
        }
        out.owner = self.owner.fit_frames(std::mem::take(&mut out.owner));
        out
    }

    /// True while the store is open.
    #[must_use]
    pub fn store_ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }

    /// True from the first successful `subscribe` answered in this process on (5.10).
    #[must_use]
    pub fn subscribed(&self) -> bool {
        self.owner.ever_subscribed()
    }
}
