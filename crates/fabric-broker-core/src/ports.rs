//! What the prover, the provider and the agent adapter exchange with the core. The W04
//! design's 10.3 designs the prover's side and the agent adapter; the phase 2 design's D.2
//! designs the provider port and the account link.
//!
//! The W03 wiring implements [`Prover`], CD-W05 implements [`Provider`], and the process shell
//! runs both on worker threads.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

#[cfg(debug_assertions)]
use fabric_desktop_contracts::agent::AgentRequest;
use fabric_desktop_contracts::agent::{Action, EventView, ToolResult};
use fabric_desktop_contracts::common::{CalendarRef, EventRef, FailureCode};
use fabric_desktop_contracts::digest::sha256_hex;
use fabric_desktop_contracts::owner::{
    AgentClient, Authorization, Grant, ProfileRows, ProofOutcome, ProofPurpose, ProofReport,
    ProverHealth, ProverProblem, RecipientSet, Ruling,
};
use fabric_desktop_contracts::scalar::{
    ConfigurationText, Date, Digest, Email, Explanation, IanaZone, Id, Label, ProviderRef,
};
use fabric_desktop_contracts::{Frame, RequestState, canonical};
pub use fabric_storage::{
    AuthLostCause, ConnectProblem, Fence, Notification, ObservedEvent, ProverKind, SystemAction,
    SystemActionKind, UndecidedCause,
};

/// Fixed at start; the core takes the kind of every result from here (D13).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProverIdentity {
    /// The kind of prover.
    pub kind: ProverKind,
    /// Its status at start, which the owner sees as health.
    pub health: ProverStatus,
}

/// The prover's status: its health and, while it is unavailable, the problem when known. A
/// problem together with `Starting` or `Ready` cannot be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProverStatus {
    /// The prover is starting.
    Starting,
    /// The prover is ready.
    Ready,
    /// The prover is unavailable; `None` when the cause is not known.
    Unavailable(Option<ProverProblem>),
}

impl ProverStatus {
    /// The contract's `prover` health.
    #[must_use]
    pub const fn health(self) -> ProverHealth {
        match self {
            ProverStatus::Starting => ProverHealth::Starting,
            ProverStatus::Ready => ProverHealth::Ready,
            ProverStatus::Unavailable(_) => ProverHealth::Unavailable,
        }
    }

    /// The contract's `prover_problem`: `Some` only while unavailable with a known cause.
    #[must_use]
    pub const fn problem(self) -> Option<ProverProblem> {
        match self {
            ProverStatus::Unavailable(problem) => problem,
            ProverStatus::Starting | ProverStatus::Ready => None,
        }
    }
}

/// Why a prover's result decides nothing: what it states with no report, or with an undecided
/// verdict. The core stores its own cause for each (`UndecidedCause`), and ignores this for a
/// prover whose kind is not Isabelle: the kind decides then. A synthetic run stores the same cause
/// as an Isabelle run on the paths outside the verdict (spent re-proofs, a result outside the
/// facts, an unbound report, the watchdog).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProverCause {
    /// The prover was starting.
    Starting,
    /// The prover was down, stopping or lost, or the job could not be handed to it.
    NotRunning,
    /// The job's deadline passed before the check, or by the time it returned.
    DeadlinePassed,
    /// The check reached the time limit the prover gave it.
    CheckLimitReached,
    /// A check ran and did not decide, or the gate failed.
    CheckNotDecided,
    /// The prover's report could not be used: another theory, unbound or not fit.
    ReportUnusable,
    /// The prover refused the job before any check, for a reason that is not its state or time.
    JobRefused,
}

/// What is proved: an agent's action, or the release of the result of one (B.5.2). A system
/// proof proves a `SystemAction` in its own job (`SystemProofJob`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProofAction {
    /// An agent's proposed action.
    Agent(Action),
    /// The release to the agent of the result of its earlier request, whose action this is: a
    /// read's held result or a change's outcome. Never a `fabric_request_result` or a
    /// `fabric_calendar_list` (B.5.1).
    Disclose(Action),
}

/// Who acts in a proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactActor {
    /// The agent.
    Agent(Id),
    /// The broker itself.
    System,
}

/// The agent's live session of this run; `last_active_ms` from memory (D35).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionFact {
    /// The session.
    pub session_id: Id,
    /// The agent's last activity in it.
    pub last_active_ms: i64,
}

/// A selected calendar of a connected account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarFact {
    /// The calendar.
    pub calendar: CalendarRef,
    /// True when the owner may write to it.
    pub writable: bool,
    /// True for the Agent Drafts calendar.
    pub agent_drafts: bool,
}

/// One grant of the agent. `ended`: ended, or failing the validity predicate (5.5) at `now_ms`. `used`: for a
/// one-request grant, its origin used it (B.7.2): a change was applied or reconciled, a read's result was
/// released, or a list completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantFact {
    /// The grant.
    pub grant: Grant,
    /// True when a one-request grant was used.
    pub used: bool,
    /// True when ended or no longer valid.
    pub ended: bool,
}

/// From `ReadTx::open_effects`: `calendar` from the effect's account and calendar; `provider_event_id` is
/// `OpenEffect.event_id` (a create's reserved id, or the action's target event for every other tool).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEffect {
    /// The calendar the effect changes.
    pub calendar: CalendarRef,
    /// The event it targets.
    pub provider_event_id: String,
}

/// Broker records for one proof, read in one transaction plus the core's activity (THEORY section 1; L6).
/// Nothing from an agent or a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedFacts {
    /// Who acts.
    pub actor: FactActor,
    /// True while the agent is paused.
    pub paused: bool,
    /// The core clock's `now`.
    pub now_ms: i64,
    /// The agent's live session of this run.
    pub session: Option<SessionFact>,
    /// The profile in force.
    pub profile: ProfileRows,
    /// Every connected account (L6 and 11.3 W2: not filtered to the accounts the action names).
    pub connected: Vec<Id>,
    /// Every selected calendar of those accounts.
    pub calendars: Vec<CalendarFact>,
    /// The owner's warning calendars.
    pub warning_calendars: Vec<CalendarRef>,
    /// The agent's live grants (one_request only for its origin request, and for a release of that
    /// origin's held result) + every relied grant, even ended.
    pub grants: Vec<GrantFact>,
    /// The sets those grants name.
    pub recipient_sets: Vec<RecipientSet>,
    /// The observation of the named event.
    pub event: Option<ObservedEvent>,
    /// Empty for classification; for a fresh permit the request's stored relied list (D36, L7).
    pub relied: Vec<Id>,
    /// For a release (`ProofAction::Disclose`): the result it names is held for the agent now
    /// (B.5.3, BD10). False for every other proof.
    pub result_held: bool,
    /// `ReadTx::open_effects`.
    pub pending_effects: Vec<PendingEffect>,
    /// `pause_epoch`.
    pub pause_epoch: u64,
    /// `revocation_epoch`.
    pub revocation_epoch: u64,
}

/// One proof for a worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofJob {
    /// The job, unique in the run.
    pub job_id: u64,
    /// The request.
    pub request_id: Id,
    /// Why the proof runs.
    pub purpose: ProofPurpose,
    /// What is proved.
    pub action: ProofAction,
    /// The digest of the action, in contract form "sha256:<64 hex>"; the W03 adapter strips the
    /// prefix.
    pub action_digest: Digest,
    /// The facts.
    pub facts: TrustedFacts,
    /// The versions the facts depend on.
    pub fence: Fence,
    /// When the job started.
    pub started_at_ms: u64,
    /// Started + 35_000.
    pub deadline_ms: u64,
}

/// A prover never errs: every failure of the prover itself is a ProofDone without a permit. No result can fault the
/// store: one whose `authorizing_grants` names an id outside `job.facts.grants` is refused and the request goes
/// `undecided` (5.7 grant check, D17).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofDone {
    /// The job.
    pub job_id: u64,
    /// The request.
    pub request_id: Id,
    /// Why the proof ran.
    pub purpose: ProofPurpose,
    /// None when no check ran -> undecided.
    pub report: Option<ProofReport>,
    /// Required for block and need_approval.
    pub ruling: Option<Ruling>,
    /// The agent's grants the prover proved authorize the action (W03 `Check.authorizing_grants`), in its order.
    /// Each must be among `job.facts.grants`; otherwise the core refuses the result (5.7).
    pub authorizing_grants: Vec<Id>,
    /// Stored only in the encrypted store.
    pub undecided_reason: Option<String>,
    /// Stored only in the encrypted store.
    pub check_theory_text: Option<String>,
    /// Why nothing was decided: required with no report and with an undecided verdict, `None`
    /// otherwise. The core stores `not_stated` for a result with no report and no cause.
    pub cause: Option<ProverCause>,
}

/// One proof of an action the broker takes itself, for a worker. Its facts name the actor
/// `System`, no session, no grant and no event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemProofJob {
    /// The job, unique in the run among agent and system jobs.
    pub job_id: u64,
    /// What is proved.
    pub action: SystemAction,
    /// [`system_action_digest`] of `action`.
    pub action_digest: Digest,
    /// The facts.
    pub facts: TrustedFacts,
    /// The versions the facts depend on.
    pub fence: Fence,
    /// The request the proof serves, if any.
    pub serves: Option<Id>,
    /// The state of `serves` when the job started; `None` with no request.
    pub expects: Option<RequestState>,
    /// When the job started.
    pub started_at_ms: u64,
    /// Started + 35_000.
    pub deadline_ms: u64,
}

/// A prover's result for a system job. It has a report exactly when `proof_id` is `Some`. A
/// result with no report has `proof_id: None`, `outcome: Undecided` and `action_digest: None`,
/// and nothing is recorded for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemProofDone {
    /// The job.
    pub job_id: u64,
    /// The proof; `None` when no check ran or its report could not be used.
    pub proof_id: Option<Id>,
    /// The outcome; `Undecided` with no report.
    pub outcome: ProofOutcome,
    /// The action digest the check bound; `None` with no report.
    pub action_digest: Option<Digest>,
    /// The rule that failed, if any.
    pub failing_rule: Option<String>,
    /// Why nothing was decided. Stored only in the encrypted store.
    pub undecided_reason: Option<String>,
    /// The theory text of the check. Stored only in the encrypted store.
    pub check_theory_text: Option<String>,
    /// Why nothing was decided: required with no report and with an undecided verdict, `None`
    /// otherwise. The core stores `not_stated` for a result with no report and no cause.
    pub cause: Option<ProverCause>,
}

/// Runs on a worker thread owned by the composition.
pub trait Prover: Send {
    /// Fixed at start.
    fn identity(&self) -> ProverIdentity;
    /// Proves one job.
    fn prove(&mut self, job: &ProofJob) -> ProofDone;
    /// Proves one system job.
    fn prove_system(&mut self, job: &SystemProofJob) -> SystemProofDone;
}

/// One attempt for the provider worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchOrder {
    /// The order, unique in the run; the answer carries it back.
    pub order_id: u64,
    /// The request.
    pub request_id: Id,
    /// The effect.
    pub effect_id: Id,
    /// The attempt's number.
    pub attempt: u32,
    /// The agent's authorization, consumed in the committed dispatch-intent transaction.
    pub proof: OrderProof,
    /// The action to carry out.
    pub action: Action,
    /// The calendar it changes, as the provider must name it.
    pub target: CalendarTarget,
    /// Stable id for creates, persisted before the first call.
    pub provider_event_id: Option<String>,
    /// The sending commit's core time plus `PROVIDER_CALL_MS`, for the record.
    pub deadline_ms: u64,
}

/// What one attempt found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttemptReport {
    /// Google applied the change.
    Applied {
        /// The event changed, if known.
        event: Option<EventRef>,
        /// True when the event equals the approval after only the provider's named
        /// normalisations; for a delete, when a read after it found the event gone.
        confirmed: bool,
        /// Whether the change asked Google to notify the attendees.
        notification: Notification,
        /// The event as Google returned it, for a fitting answer that is not confirmed.
        returned: Option<ReturnedEvent>,
    },
    /// A failure that may pass.
    Transient {
        /// Google's hint for the next attempt.
        retry_after_ms: Option<u64>,
    },
    /// Google refused the change.
    Rejected {
        /// The failure.
        code: FailureCode,
        /// Its explanation.
        explanation: Explanation,
    },
    /// No answer before the deadline: the outcome is unknown.
    NoAnswer,
}

/// The result of one attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptDone {
    /// The order this answers.
    pub order_id: u64,
    /// The request.
    pub request_id: Id,
    /// The effect.
    pub effect_id: Id,
    /// The attempt's number.
    pub attempt: u32,
    /// What it found.
    pub report: AttemptReport,
    /// When it finished.
    pub finished_at_ms: u64,
    /// What the call learned about the account, if anything.
    pub account_signal: Option<AccountSignal>,
}

/// CD-W05 implements it. Runs on a worker thread.
///
/// `until` is the shell's monotonic stamp of the job plus `PROVIDER_CALL_MS` (B.13, X23): the
/// worker starts no order past it and bounds every HTTP call by `until - Instant::now()`.
pub trait Provider: Send {
    /// Carries out one attempt.
    fn dispatch(&mut self, order: &DispatchOrder, until: Instant) -> AttemptDone;
    /// Reads one event before a change.
    fn observe(&mut self, order: &ObserveOrder, until: Instant) -> ObserveDone;
    /// Reads every page of the calendars a read action names.
    fn read(&mut self, order: &ReadOrder, until: Instant) -> ReadDone;
    /// Reads one changed event back.
    fn reconcile(&mut self, order: &ReconcileOrder, until: Instant) -> ReconcileDone;
    /// Lists the calendars of one account.
    fn list(&mut self, order: &ListOrder, until: Instant) -> ListDone;
    /// The owner's view of an event the provider returned: `raw` is the event as received from
    /// the calendar `target`. `None` when the provider builds no view, which is the default.
    fn view(&mut self, target: &CalendarTarget, raw: &[u8]) -> Option<EventView> {
        let _ = (target, raw);
        None
    }
}

/// One calendar as the provider must name it. The core resolves it from the store.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarTarget {
    /// The broker's account and calendar ids.
    pub calendar: CalendarRef,
    /// Google's id of the calendar, from the store's list of the account's calendars; never from an action.
    pub provider_calendar_id: String,
    /// The calendar's time zone.
    pub time_zone: IanaZone,
    /// True for the account's primary calendar.
    pub is_primary: bool,
}

/// Prints the broker's ids, the zone and the primary flag; never Google's id of the calendar, which for a
/// primary calendar is an address.
impl fmt::Debug for CalendarTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarTarget")
            .field("calendar", &self.calendar)
            .field("time_zone", &self.time_zone)
            .field("is_primary", &self.is_primary)
            .finish_non_exhaustive()
    }
}

/// The proof that permits an order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrderProof {
    /// An agent's authorization, consumed in the commit that sent the order.
    Agent(Authorization),
    /// An accepted system proof, filed in `system_proofs`.
    System {
        /// The proof.
        proof_id: Id,
        /// The digest of the system action it proved ([`system_action_digest`]).
        action_digest: Digest,
    },
}

/// Observe one event for the provider worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserveOrder {
    /// The order, unique in the run; the answer carries it back.
    pub order_id: u64,
    /// The request.
    pub request_id: Id,
    /// The calendar of the event.
    pub target: CalendarTarget,
    /// The event.
    pub event_id: ProviderRef,
    /// True when Fabric created the event.
    pub fabric_created: bool,
    /// The proof that permits the order.
    pub proof: OrderProof,
    /// When the order must have its answer.
    pub deadline_ms: u64,
}

/// Read the calendars an action names for the provider worker.
#[derive(Clone, Debug)]
pub struct ReadOrder {
    /// The order, unique in the run; the answer carries it back.
    pub order_id: u64,
    /// The request.
    pub request_id: Id,
    /// The calendars to read.
    pub targets: Vec<CalendarTarget>,
    /// The read action.
    pub action: Action,
    /// The events Fabric created, by calendar and event id.
    pub fabric_created: Vec<(CalendarRef, String)>,
    /// The proof that permits the order.
    pub proof: OrderProof,
    /// False once the read is no longer allowed; the provider reads it before each page.
    pub still_allowed: Arc<AtomicBool>,
    /// When the order must have its answer.
    pub deadline_ms: u64,
}

/// Read one changed event back for the provider worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconcileOrder {
    /// The order, unique in the run; the answer carries it back.
    pub order_id: u64,
    /// The request.
    pub request_id: Id,
    /// The effect.
    pub effect_id: Id,
    /// The calendar of the event.
    pub target: CalendarTarget,
    /// The event; a create's reserved id.
    pub event_id: ProviderRef,
    /// The approved action.
    pub action: Action,
    /// The revision the approval was written against, if any.
    pub approved_revision: Option<String>,
    /// The proof that permits the order.
    pub proof: OrderProof,
    /// When the order must have its answer.
    pub deadline_ms: u64,
}

/// List the calendars of one account for the provider worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListOrder {
    /// The order, unique in the run; the answer carries it back.
    pub order_id: u64,
    /// The account.
    pub account_id: Id,
    /// The proof that permits the order.
    pub proof: OrderProof,
    /// When the order must have its answer.
    pub deadline_ms: u64,
}

/// The event Google returned with a fitting `Applied` that is not confirmed. `raw` is the event as received;
/// `differs` holds the fixed labels of the members that differed, never content.
#[derive(Clone, PartialEq, Eq)]
pub struct ReturnedEvent {
    /// The event as received.
    pub raw: Vec<u8>,
    /// The fixed labels of the members that differed.
    pub differs: Vec<&'static str>,
}

/// Prints the length of the event and the labels; never the event.
impl fmt::Debug for ReturnedEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReturnedEvent")
            .field("raw_bytes", &self.raw.len())
            .field("differs", &self.differs)
            .finish()
    }
}

/// Why a read of the provider failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadFailure {
    /// A failure that may pass.
    Transient {
        /// Google's hint for the next attempt.
        retry_after_ms: Option<u64>,
    },
    /// Google refused the read.
    Rejected {
        /// The failure.
        code: FailureCode,
    },
}

/// What an observation found.
#[allow(
    clippy::large_enum_variant,
    reason = "one answer at a time on the main thread"
)]
#[derive(Clone, PartialEq, Eq)]
pub enum ObserveAnswer {
    /// The event exists.
    Found {
        /// The facts of the event.
        event: ObservedEvent,
        /// The event as the agent would see it before the change.
        before: EventView,
        /// The event as received.
        evidence: Vec<u8>,
    },
    /// The event is gone or cancelled.
    Absent,
    /// The read failed.
    Failed(ReadFailure),
}

/// Prints the facts' flags and counts and the length of the evidence; never the event.
impl fmt::Debug for ObserveAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ObserveAnswer::Found {
                event, evidence, ..
            } => f
                .debug_struct("Found")
                .field("event", event)
                .field("evidence_bytes", &evidence.len())
                .finish_non_exhaustive(),
            ObserveAnswer::Absent => f.write_str("Absent"),
            ObserveAnswer::Failed(failure) => f.debug_tuple("Failed").field(failure).finish(),
        }
    }
}

/// The answer to an [`ObserveOrder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserveDone {
    /// The order.
    pub order_id: u64,
    /// What it found.
    pub answer: ObserveAnswer,
    /// When it finished.
    pub finished_at_ms: u64,
    /// What the call learned about the account, if anything.
    pub account_signal: Option<AccountSignal>,
}

/// The span of one event of a read: Google's start and end as given, for the core's check only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadSpan {
    /// A timed event.
    Timed {
        /// The start.
        start_ms: i64,
        /// The end.
        end_ms: i64,
    },
    /// An all-day event; the end date is exclusive.
    AllDay {
        /// The first day.
        start_date: Date,
        /// The day after the last.
        end_date: Date,
    },
}

/// What a read found.
#[derive(Clone, PartialEq, Eq)]
pub enum ReadAnswer {
    /// Every page of every calendar arrived.
    Done {
        /// The result for the agent.
        result: ToolResult,
        /// One span per event of an events result, in order; empty for availability.
        spans: Vec<ReadSpan>,
    },
    /// The read was no longer allowed before a page.
    Stopped,
    /// The read failed.
    Failed(ReadFailure),
}

/// Prints the kind of the result and the number of spans; never the result.
impl fmt::Debug for ReadAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadAnswer::Done { result, spans } => {
                let kind = match result {
                    ToolResult::Calendars { .. } => "calendars",
                    ToolResult::Availability { .. } => "availability",
                    ToolResult::Events { .. } => "events",
                    ToolResult::Effect { .. } => "effect",
                };
                f.debug_struct("Done")
                    .field("result", &kind)
                    .field("spans", &spans.len())
                    .finish()
            }
            ReadAnswer::Stopped => f.write_str("Stopped"),
            ReadAnswer::Failed(failure) => f.debug_tuple("Failed").field(failure).finish(),
        }
    }
}

/// The answer to a [`ReadOrder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadDone {
    /// The order.
    pub order_id: u64,
    /// What it found.
    pub answer: ReadAnswer,
    /// When it finished.
    pub finished_at_ms: u64,
    /// What the call learned about the account, if anything.
    pub account_signal: Option<AccountSignal>,
}

/// What reading a changed event back found.
#[derive(Clone, PartialEq, Eq)]
pub enum ReadBack {
    /// The event exists.
    Found {
        /// Its revision.
        revision: String,
        /// True when it matches the approved action.
        matches_approved: bool,
        /// The event as received.
        evidence: Vec<u8>,
    },
    /// The event is cancelled; it carries no revision.
    Cancelled,
    /// The event does not exist.
    NotFound,
    /// The read failed.
    Failed(ReadFailure),
}

/// Prints the match and the length of the evidence; never the revision or the event.
impl fmt::Debug for ReadBack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadBack::Found {
                matches_approved,
                evidence,
                ..
            } => f
                .debug_struct("Found")
                .field("matches_approved", matches_approved)
                .field("evidence_bytes", &evidence.len())
                .finish_non_exhaustive(),
            ReadBack::Cancelled => f.write_str("Cancelled"),
            ReadBack::NotFound => f.write_str("NotFound"),
            ReadBack::Failed(failure) => f.debug_tuple("Failed").field(failure).finish(),
        }
    }
}

/// The answer to a [`ReconcileOrder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconcileDone {
    /// The order.
    pub order_id: u64,
    /// What it found.
    pub read_back: ReadBack,
    /// When it finished.
    pub finished_at_ms: u64,
    /// What the call learned about the account, if anything.
    pub account_signal: Option<AccountSignal>,
}

/// One calendar of an account's list.
#[derive(Clone, PartialEq, Eq)]
pub struct ListedCalendarEntry {
    /// Google's id of the calendar.
    pub provider_calendar_id: String,
    /// The calendar's name.
    pub name: Label,
    /// The owner's access, the contract's `CalendarAccess` in its snake_case text.
    pub access_role: String,
    /// True for the account's primary calendar.
    pub is_primary: bool,
    /// The calendar's time zone.
    pub time_zone: IanaZone,
}

/// Prints the access, the primary flag and the zone; never the name or Google's id of the calendar.
impl fmt::Debug for ListedCalendarEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListedCalendarEntry")
            .field("access_role", &self.access_role)
            .field("is_primary", &self.is_primary)
            .field("time_zone", &self.time_zone)
            .finish_non_exhaustive()
    }
}

/// What a list of calendars found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListAnswer {
    /// Every entry of every page.
    Listed(Vec<ListedCalendarEntry>),
    /// Past the bounds of a list, as a whole, with no content.
    TooMany,
    /// The list failed.
    Failed(ReadFailure),
}

/// The answer to a [`ListOrder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListDone {
    /// The order.
    pub order_id: u64,
    /// The account.
    pub account_id: Id,
    /// What it found.
    pub answer: ListAnswer,
    /// When it finished.
    pub finished_at_ms: u64,
    /// What the call learned about the account, if anything.
    pub account_signal: Option<AccountSignal>,
}

/// What a provider call learned about an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountSignal {
    /// The account.
    pub account_id: Id,
    /// What it learned.
    pub kind: AccountSignalKind,
}

/// The kind of an [`AccountSignal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountSignalKind {
    /// The account lost its authorization.
    AuthLost(AuthLostCause),
    /// Google refused access for another reason.
    AccessChanged,
}

/// One sign-in for the sign-in worker.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectOrder {
    /// The account.
    pub account_id: Id,
    /// The account's connect generation when the sign-in was sent.
    pub generation: u64,
    /// The identity the account is already linked to, for a reconnect.
    pub subject: Option<String>,
    /// The identities of the other accounts.
    pub known_subjects: Vec<String>,
}

/// Prints the account, the generation and counts; never a subject.
impl fmt::Debug for ConnectOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectOrder")
            .field("account_id", &self.account_id)
            .field("generation", &self.generation)
            .field("subject", &self.subject.is_some())
            .field("known_subjects", &self.known_subjects.len())
            .finish()
    }
}

/// The answer to a [`ConnectOrder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectOutcome {
    /// The account.
    pub account_id: Id,
    /// The generation of the order.
    pub generation: u64,
    /// How the sign-in ended.
    pub result: ConnectResult,
}

/// A sign-in named by the core's numbers: the account and that account's `connect_generation`
/// when its `Connect` was sent.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FlowName {
    /// The account.
    pub account_id: Id,
    /// The account's connect generation when the sign-in was sent.
    pub generation: u64,
}

/// One job on the unlink worker, in this order on one thread: when `supersede` is set,
/// supersede every `Connect` of the account at that generation or older (running or queued);
/// drop the cached access token; when `revoke`, the one revocation attempt with the token still
/// in the store; then forget (DD18). `unlink_id` is unique in the run, and the answer carries it
/// back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnlinkOrder {
    /// The id of this unlink in the run, echoed by its answer.
    pub unlink_id: u64,
    /// The account.
    pub account_id: Id,
    /// Whether the one revocation attempt is made.
    pub revoke: bool,
    /// The generation at or below which every `Connect` of the account is superseded first.
    pub supersede: Option<u64>,
}

/// How a sign-in ended.
#[derive(Clone, PartialEq, Eq)]
pub enum ConnectResult {
    /// The checks passed and the token is stored.
    Connected {
        /// The signed-in identity.
        subject: String,
        /// The account's address.
        email: Email,
        /// The scopes granted.
        scopes: Vec<String>,
        /// When the refresh token ends, if Google said.
        refresh_token_ends_at_ms: Option<i64>,
        /// The name of the stored token.
        token_ref: String,
    },
    /// The owner refused consent.
    ConsentDenied,
    /// The owner granted only some scopes.
    PartialGrant {
        /// The fixed labels of the scopes missing.
        missing: Vec<String>,
    },
    /// The signed-in identity is not the account's.
    AccountMismatch,
    /// The sign-in ended for another reason; never `AlreadyAnAccount`, which only the core sets.
    Cancelled(ConnectProblem),
}

/// Prints kinds, labels and counts; never a subject, an address or a token reference.
impl fmt::Debug for ConnectResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectResult::Connected {
                scopes,
                refresh_token_ends_at_ms,
                ..
            } => f
                .debug_struct("Connected")
                .field("scopes", &scopes.len())
                .field("refresh_token_ends", &refresh_token_ends_at_ms.is_some())
                .finish_non_exhaustive(),
            ConnectResult::ConsentDenied => f.write_str("ConsentDenied"),
            ConnectResult::PartialGrant { missing } => f
                .debug_struct("PartialGrant")
                .field("missing", missing)
                .finish(),
            ConnectResult::AccountMismatch => f.write_str("AccountMismatch"),
            ConnectResult::Cancelled(problem) => f.debug_tuple("Cancelled").field(problem).finish(),
        }
    }
}

/// How one revocation attempt ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevokeOutcome {
    /// Google revoked the token.
    Revoked,
    /// Google did not confirm the revocation, or no token was stored.
    NotConfirmed,
}

/// The account link: sign-in on one worker, unlink on another. Each worker has its own value over the one
/// token store and access-token cache.
pub trait AccountLink: Send {
    /// Sign-in handle. Answers Cancelled(Superseded) without starting when a supersede already named this
    /// account at this generation or a later one, or when the shell is quitting.
    fn connect(&mut self, order: &ConnectOrder) -> ConnectOutcome;
    /// Unlink handle only. Marks every Connect of `account_id` at `generation` or older as superseded, and ends
    /// the one running now when it is among them, under the adapter's lock of the token write: it may wait while
    /// that flow writes the token store (W05 RK23). true: that flow ends Cancelled(Superseded) and never writes
    /// the store or the cache. false: no such flow was running, or it had already ended, written or not.
    fn supersede(&mut self, account_id: &Id, generation: u64) -> bool;
    /// One job, in this order on one thread (DD18): drop the cached access token; when `revoke`, the one
    /// revocation attempt with the token still in the store (30 s at most, W05 3.9); then forget. None when
    /// `revoke` is false.
    fn unlink(&mut self, account_id: &Id, revoke: bool) -> Option<RevokeOutcome>;
    /// Forgets the account's stored token and cached access token.
    fn forget(&mut self, account_id: &Id);
}

/// The line that starts the bytes a system action's digest hashes.
const SYSTEM_ACTION_DOMAIN: &str = "fabric-broker-system-action-v1\n";

/// The digest of an action the broker takes itself, which a system proof binds and a provider worker checks:
/// `"sha256:"` and the lowercase hex of SHA-256 over `fabric-broker-system-action-v1\n` followed by the
/// canonical JSON `{"account_id", "calendar_id" | null, "event_id" | null, "system"}`. It is the broker's own
/// form, not a domain of the contract.
#[must_use]
pub fn system_action_digest(action: &SystemAction) -> Digest {
    let (account_id, calendar_id, event_id) = match action {
        SystemAction::Refresh { calendar } => {
            (&calendar.account_id, Some(&calendar.calendar_id), None)
        }
        SystemAction::Reconcile { calendar, event_id } => (
            &calendar.account_id,
            Some(&calendar.calendar_id),
            Some(event_id),
        ),
        SystemAction::ListCalendars { account_id } => (account_id, None, None),
    };
    let value = serde_json::json!({
        "system": action.kind().name(),
        "account_id": account_id.as_str(),
        "calendar_id": calendar_id.map(Id::as_str),
        "event_id": event_id.map(ProviderRef::as_str),
    });
    let hex = sha256_hex(&format!("{SYSTEM_ACTION_DOMAIN}{}", canonical(&value)));
    Digest::new(format!("sha256:{hex}")).expect("a SHA-256 in lowercase hex is a digest")
}

/// The configuration text of an agent (C.10): the text that starts the bridge for the agent's
/// id in its kind of client, or `None` when the broker cannot name an installed bridge or the
/// text would not fit the contract's bound. The process shell makes it once at start and
/// `Broker::start` keeps it; the owner's `get_agent_configuration` calls it.
pub type ConfigurationTexts = Box<dyn Fn(&Id, AgentClient) -> Option<ConfigurationText> + Send>;

/// One agent connection of the adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConnectionId(pub u64);

/// What the agent adapter hands to the core. A release build has no input that starts a
/// session without the handshake: `Connect` and `Call` exist only in a debug build.
#[allow(
    clippy::large_enum_variant,
    reason = "one input at a time on the main thread"
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentInput {
    /// One raw line of a connection, without its line feed, at most `MAX_FRAME_BYTES`.
    Line {
        /// The connection.
        connection: ConnectionId,
        /// The line's bytes.
        line: Vec<u8>,
    },
    /// A line longer than `MAX_FRAME_BYTES` on a connection.
    Oversized {
        /// The connection.
        connection: ConnectionId,
    },
    /// Refusals the adapter made before any frame of theirs reached the core: `too_many`,
    /// `timed_out` and `peer_user`, with how many of each it made.
    Refused {
        /// Why the adapter refused.
        cause: HandshakeFailure,
        /// How many connections it refused for that cause.
        count: u32,
    },
    /// The connection closed.
    Disconnect {
        /// The connection.
        connection: ConnectionId,
    },
    /// A session for a seeded agent, with no handshake: the synthetic agent and the tests only.
    #[cfg(debug_assertions)]
    Connect {
        /// The connection.
        connection: ConnectionId,
        /// The agent.
        agent_id: Id,
    },
    /// One decoded agent frame of the synthetic agent and the tests: a proposal, a status call
    /// (`fabric_request_status`), a result request (`fabric_request_result`) or a cancel
    /// (`agent_cancel`).
    #[cfg(debug_assertions)]
    Call {
        /// The connection.
        connection: ConnectionId,
        /// The frame.
        request: AgentRequest,
    },
}

/// Why a handshake failed: the `cause` of a `handshake_failed` audit row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HandshakeFailure {
    /// A frame other than `agent_hello` first, or a frame that does not decode before the
    /// handshake ended `approved`.
    FrameBeforeHello,
    /// A line over the frame bound before the handshake ended `approved`.
    Oversized,
    /// An `agent_hello` with another schema version.
    UnsupportedSchema,
    /// Too many connections in a handshake, or open.
    TooMany,
    /// No `agent_prove` in time.
    TimedOut,
    /// The peer runs as another user.
    PeerUser,
    /// The signature does not verify.
    BadSignature,
    /// No agent has the id.
    UnknownId,
    /// The agent was removed.
    Removed,
    /// An approved agent proved another key.
    WrongKey,
    /// Another enrollment holds the key.
    KeyInUse,
    /// A waiting agent changed its key too soon after the last change.
    KeyChangeTooSoon,
    /// A waiting agent changed its key too often.
    TooManyKeys,
    /// An agent started too many sessions in a minute.
    TooManySessions,
}

impl HandshakeFailure {
    /// Every cause, in the order of the design's list.
    pub const ALL: [HandshakeFailure; 14] = [
        HandshakeFailure::FrameBeforeHello,
        HandshakeFailure::Oversized,
        HandshakeFailure::UnsupportedSchema,
        HandshakeFailure::TooMany,
        HandshakeFailure::TimedOut,
        HandshakeFailure::PeerUser,
        HandshakeFailure::BadSignature,
        HandshakeFailure::UnknownId,
        HandshakeFailure::Removed,
        HandshakeFailure::WrongKey,
        HandshakeFailure::KeyInUse,
        HandshakeFailure::KeyChangeTooSoon,
        HandshakeFailure::TooManyKeys,
        HandshakeFailure::TooManySessions,
    ];

    /// The cause as the audit writes it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            HandshakeFailure::FrameBeforeHello => "frame_before_hello",
            HandshakeFailure::Oversized => "oversized",
            HandshakeFailure::UnsupportedSchema => "unsupported_schema",
            HandshakeFailure::TooMany => "too_many",
            HandshakeFailure::TimedOut => "timed_out",
            HandshakeFailure::PeerUser => "peer_user",
            HandshakeFailure::BadSignature => "bad_signature",
            HandshakeFailure::UnknownId => "unknown_id",
            HandshakeFailure::Removed => "removed",
            HandshakeFailure::WrongKey => "wrong_key",
            HandshakeFailure::KeyInUse => "key_in_use",
            HandshakeFailure::KeyChangeTooSoon => "key_change_too_soon",
            HandshakeFailure::TooManyKeys => "too_many_keys",
            HandshakeFailure::TooManySessions => "too_many_sessions",
        }
    }
}

/// A frame for one agent connection: `Frame::AgentResponse`.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentReply {
    /// The connection.
    pub connection: ConnectionId,
    /// The frame.
    pub frame: Frame,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> Id {
        Id::new(text).expect("an id")
    }

    fn calendar() -> CalendarRef {
        CalendarRef {
            account_id: id("account-1"),
            calendar_id: id("calendar-1"),
        }
    }

    /// R4-7: the digest of one system action of each kind is pinned. For `Refresh`, the bytes hashed are
    /// `fabric-broker-system-action-v1\n{"account_id":"account-1","calendar_id":"calendar-1","event_id":null,"system":"refresh"}`
    /// (one newline after `v1`, none at the end), which `printf '...' | shasum -a 256` checks.
    #[test]
    fn system_action_digest_is_pinned_for_each_kind() {
        let table = [
            (
                SystemAction::Refresh {
                    calendar: calendar(),
                },
                "sha256:cc5953f244bb1cafd946a35b3523426449a389b871974c0ba734188e2da022c1",
            ),
            (
                SystemAction::Reconcile {
                    calendar: calendar(),
                    event_id: ProviderRef::new("event-1").expect("a provider ref"),
                },
                "sha256:36c569134eb35908f2f43cd9beb1ee483903945c3ed2000a3d534cfa12d3a965",
            ),
            (
                SystemAction::ListCalendars {
                    account_id: id("account-1"),
                },
                "sha256:c7bccbf12c8a9bc746e4f0f2518b497b5f6cc180a6c5565718cfa272367692c9",
            ),
        ];
        for (action, digest) in table {
            assert_eq!(system_action_digest(&action).as_str(), digest, "{action:?}");
        }
    }

    /// The numbers a derived `Debug` prints for these bytes, without the brackets.
    fn byte_numbers(bytes: &[u8]) -> String {
        format!("{:?}", bytes.to_vec())
            .trim_matches(|c| c == '[' || c == ']')
            .to_owned()
    }

    /// R4-5: each hand-written `Debug` prints no content it was given.
    #[test]
    fn hand_written_debug_prints_no_content() {
        let address = "owner@example.com";
        let event_ref = EventRef {
            event_id: ProviderRef::new("event-secret").expect("a provider ref"),
            revision: ProviderRef::new("revision-secret").expect("a provider ref"),
        };
        let target = CalendarTarget {
            calendar: calendar(),
            provider_calendar_id: address.to_owned(),
            time_zone: IanaZone::new("Etc/UTC").expect("a zone"),
            is_primary: true,
        };
        let observed = ObservedEvent {
            calendar: calendar(),
            event_id: "event-secret".to_owned(),
            revision: "revision-secret".to_owned(),
            fabric_created: false,
            recurring: false,
            default_type: true,
            timed: true,
            invitation: false,
            attendees: vec!["guest-secret@example.com".to_owned()],
            occurrence_start_ms: None,
        };
        let before = EventView {
            event_id: event_ref.event_id.clone(),
            revision: event_ref.revision.clone(),
            calendar_id: id("calendar-1"),
            fabric_created: false,
            occurrence: None,
            time: None,
            title: None,
            location: None,
            description: None,
            attendees: None,
            organizer: Some(Email::new(address).expect("an email")),
            own_response: None,
        };
        // A derived `Debug` prints bytes as decimal numbers, so each byte member is also
        // checked against that rendering.
        let raw_numbers = byte_numbers(b"raw-secret");
        let evidence_numbers = byte_numbers(b"evidence-secret");
        let cases: Vec<(String, Vec<&str>)> = vec![
            (format!("{target:?}"), vec![address]),
            (
                format!(
                    "{:?}",
                    ReturnedEvent {
                        raw: b"raw-secret".to_vec(),
                        differs: vec!["title"],
                    }
                ),
                vec!["raw-secret", &raw_numbers],
            ),
            (
                format!(
                    "{:?}",
                    ObserveAnswer::Found {
                        event: observed,
                        before,
                        evidence: b"evidence-secret".to_vec(),
                    }
                ),
                vec![
                    "event-secret",
                    "revision-secret",
                    "guest-secret",
                    address,
                    "evidence-secret",
                    &evidence_numbers,
                ],
            ),
            (
                format!(
                    "{:?}",
                    ReadAnswer::Done {
                        result: ToolResult::Effect {
                            event: Some(event_ref),
                        },
                        spans: Vec::new(),
                    }
                ),
                vec!["event-secret", "revision-secret"],
            ),
            (
                format!(
                    "{:?}",
                    ReadBack::Found {
                        revision: "revision-secret".to_owned(),
                        matches_approved: true,
                        evidence: b"evidence-secret".to_vec(),
                    }
                ),
                vec!["revision-secret", "evidence-secret", &evidence_numbers],
            ),
            (
                format!(
                    "{:?}",
                    ListedCalendarEntry {
                        provider_calendar_id: address.to_owned(),
                        name: Label::new("Name secret").expect("a label"),
                        access_role: "owner".to_owned(),
                        is_primary: true,
                        time_zone: IanaZone::new("Etc/UTC").expect("a zone"),
                    }
                ),
                vec![address, "Name secret"],
            ),
            (
                format!(
                    "{:?}",
                    ConnectOrder {
                        account_id: id("account-1"),
                        generation: 2,
                        subject: Some("subject-secret".to_owned()),
                        known_subjects: vec!["subject-other-secret".to_owned()],
                    }
                ),
                vec!["subject-secret", "subject-other-secret"],
            ),
            (
                format!(
                    "{:?}",
                    ConnectResult::Connected {
                        subject: "subject-secret".to_owned(),
                        email: Email::new(address).expect("an email"),
                        scopes: vec!["scope-secret".to_owned()],
                        refresh_token_ends_at_ms: Some(1_234_567),
                        token_ref: "token-ref-secret".to_owned(),
                    }
                ),
                vec![
                    "subject-secret",
                    address,
                    "scope-secret",
                    "1234567",
                    "token-ref-secret",
                ],
            ),
        ];
        for (text, contents) in cases {
            for content in contents {
                assert!(!text.contains(content), "{text} prints {content}");
            }
        }
    }

    /// c32. 10.3: only an unavailable status names a problem, and each status maps to its health.
    #[test]
    fn prover_status_has_no_cause_unless_unavailable() {
        let table = [
            (ProverStatus::Starting, ProverHealth::Starting, None),
            (ProverStatus::Ready, ProverHealth::Ready, None),
            (
                ProverStatus::Unavailable(None),
                ProverHealth::Unavailable,
                None,
            ),
            (
                ProverStatus::Unavailable(Some(ProverProblem::WrongRules)),
                ProverHealth::Unavailable,
                Some(ProverProblem::WrongRules),
            ),
        ];
        for (status, health, problem) in table {
            assert_eq!(status.health(), health, "{status:?}");
            assert_eq!(status.problem(), problem, "{status:?}");
        }
    }
}
