//! The records the store keeps, as the rest of the broker reads and writes them.

use std::fmt;

use fabric_desktop_contracts::common::{CalendarRef, ToolName};
use fabric_desktop_contracts::owner::{
    AccountState, AgentClient, Approval, ApprovalCard, Attempt, Authorization, Destination,
    ProofOutcome, ProofReport, Request, Ruling, Scope,
};
use fabric_desktop_contracts::scalar::{Digest, IanaZone, Id, Label, ProviderRef, PublicKey};

use crate::key::KeyKind;
use crate::mutation::SessionEndReason;

/// Which prover produced a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProverKind {
    /// The Isabelle rule prover.
    Isabelle,
    /// The synthetic classifier of debug builds; it never permits.
    Synthetic,
}

impl ProverKind {
    /// Every kind, in declaration order.
    pub const ALL: [ProverKind; 2] = [ProverKind::Isabelle, ProverKind::Synthetic];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ProverKind::Isabelle => "isabelle",
            ProverKind::Synthetic => "synthetic",
        }
    }

    /// The kind a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<ProverKind> {
        ProverKind::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// The broker's cause of a move to `undecided`, stored on that move (`Mutation::RequestMoved`).
///
/// Its texts are stored in the ledger, so a text, once released, is never renamed or reused. The
/// core maps each cause to the contract's `undecided_reason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UndecidedCause {
    /// The prover was starting.
    ProverStarting,
    /// The prover was down, stopping or lost, or the job could not be handed to it.
    ProverNotRunning,
    /// The run has no prover that can decide: none attached, or a kind that is not Isabelle.
    NoProver,
    /// The proof's deadline passed before a decision.
    DeadlinePassed,
    /// The check reached the time limit the prover gave it.
    CheckLimitReached,
    /// A check ran and did not decide.
    CheckNotDecided,
    /// The prover's report could not be used: another theory, unbound, not fit or outside the facts.
    ReportUnusable,
    /// A block or a need for approval came without a ruling.
    NoRuling,
    /// A fresh permit named no authorizing grant.
    NoGrant,
    /// The request's re-proofs for classification are spent.
    ReproofsSpent,
    /// The prover refused the job before any check, for a reason that is not its state or time.
    JobRefused,
    /// The proof permitted, but no provider is attached.
    NoProvider,
    /// The proof permitted, but the agent is paused.
    AgentPaused,
    /// The proof permitted a tool that changes no calendar.
    ReadTool,
    /// The proof asked for approval, but the request has no scope.
    NoScope,
    /// The result had no report and stated no cause.
    NotStated,
    /// An observe failed and the table of the observation says undecided.
    ObservationFailed,
    /// An observe answer was past the bound of the view before or of the evidence.
    ObservationTooLarge,
    /// The release commit found no held result or no event.
    ResultNotHeld,
    /// The answer with the result would pass the frame bound.
    ResultTooLarge,
    /// A release permit had no authorizing grant for a read or a list, or named a grant for a change.
    ReleaseNotAuthorizable,
}

impl UndecidedCause {
    /// Every cause, in declaration order.
    pub const ALL: [UndecidedCause; 21] = [
        UndecidedCause::ProverStarting,
        UndecidedCause::ProverNotRunning,
        UndecidedCause::NoProver,
        UndecidedCause::DeadlinePassed,
        UndecidedCause::CheckLimitReached,
        UndecidedCause::CheckNotDecided,
        UndecidedCause::ReportUnusable,
        UndecidedCause::NoRuling,
        UndecidedCause::NoGrant,
        UndecidedCause::ReproofsSpent,
        UndecidedCause::JobRefused,
        UndecidedCause::NoProvider,
        UndecidedCause::AgentPaused,
        UndecidedCause::ReadTool,
        UndecidedCause::NoScope,
        UndecidedCause::NotStated,
        UndecidedCause::ObservationFailed,
        UndecidedCause::ObservationTooLarge,
        UndecidedCause::ResultNotHeld,
        UndecidedCause::ResultTooLarge,
        UndecidedCause::ReleaseNotAuthorizable,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            UndecidedCause::ProverStarting => "prover_starting",
            UndecidedCause::ProverNotRunning => "prover_not_running",
            UndecidedCause::NoProver => "no_prover",
            UndecidedCause::DeadlinePassed => "deadline_passed",
            UndecidedCause::CheckLimitReached => "check_limit_reached",
            UndecidedCause::CheckNotDecided => "check_not_decided",
            UndecidedCause::ReportUnusable => "report_unusable",
            UndecidedCause::NoRuling => "no_ruling",
            UndecidedCause::NoGrant => "no_grant",
            UndecidedCause::ReproofsSpent => "reproofs_spent",
            UndecidedCause::JobRefused => "job_refused",
            UndecidedCause::NoProvider => "no_provider",
            UndecidedCause::AgentPaused => "agent_paused",
            UndecidedCause::ReadTool => "read_tool",
            UndecidedCause::NoScope => "no_scope",
            UndecidedCause::NotStated => "not_stated",
            UndecidedCause::ObservationFailed => "observation_failed",
            UndecidedCause::ObservationTooLarge => "observation_too_large",
            UndecidedCause::ResultNotHeld => "result_not_held",
            UndecidedCause::ResultTooLarge => "result_too_large",
            UndecidedCause::ReleaseNotAuthorizable => "release_not_authorizable",
        }
    }

    /// The cause a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<UndecidedCause> {
        UndecidedCause::ALL
            .into_iter()
            .find(|cause| cause.name() == text)
    }
}

/// Decodes a stored cause tolerantly: an unknown text, another JSON type or `null` is no cause, so
/// a row a newer build wrote still decodes and replays. Writing stays strict: only the enum is put in.
pub(crate) fn tolerant_cause<'de, D>(deserializer: D) -> Result<Option<UndecidedCause>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = <Option<serde_json::Value> as serde::Deserialize>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(text)) => UndecidedCause::of_name(&text),
        _ => None,
    })
}

/// The versions a proof's facts depended on. Equality is the whole check.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fence {
    /// `pause_epoch` when the facts were read.
    pub pause_epoch: u64,
    /// `revocation_epoch` when the facts were read.
    pub revocation_epoch: u64,
    /// The observed revision of the event the action names, if any.
    pub event_revision: Option<String>,
}

/// The `meta` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    /// The store's id.
    pub store_id: String,
    /// The kind of key the store was created with.
    pub key_kind: KeyKind,
    /// The schema version.
    pub schema_version: u32,
    /// The sequence of the last owner notice.
    pub notice_sequence: u64,
    /// The ledger's last row.
    pub ledger_head_seq: u64,
    /// The envelope hash of the ledger's last row.
    pub ledger_head_hash: String,
}

/// The two epochs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counters {
    /// `pause_epoch`.
    pub pause_epoch: u64,
    /// `revocation_epoch`.
    pub revocation_epoch: u64,
}

/// Durable agent record. Activity (last call, last active) is not here: it lives in the core's memory (D35).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentRow {
    /// The agent.
    pub agent_id: Id,
    /// The record's revision.
    pub revision: u64,
    /// The name the agent was enrolled under.
    pub registered_name: Label,
    /// Where data approved for the agent goes.
    pub destination: Destination,
    /// True while the owner has paused the agent.
    pub paused: bool,
    /// When the agent was enrolled.
    pub enrolled_at_ms: i64,
}

/// One session of an agent.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionRow {
    /// The session.
    pub session_id: Id,
    /// Its agent.
    pub agent_id: Id,
    /// The run it started in.
    pub run_id: i64,
    /// When it started.
    pub started_at_ms: i64,
    /// When and why it ended; `None` while live.
    pub ended: Option<(i64, SessionEndReason)>,
}

/// The parts of a request fixed at its creation, and its current contract view.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RequestRow {
    /// The contract request.
    pub request: Request,
    /// The proposed action.
    pub action: fabric_desktop_contracts::agent::Action,
    /// The scope the agent asked for, if any.
    pub scope: Option<Scope>,
    /// The session the request came in.
    pub session_id: Option<Id>,
    /// The agent's call that created the request.
    pub call_id: Id,
}

/// Re-proofs per purpose over the request's life; never reset (D16).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Reproofs {
    /// Re-proofs for classification.
    pub classification: u32,
    /// Re-proofs for a fresh permit.
    pub fresh_permit: u32,
}

/// A request with everything the store keeps beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestRecord {
    /// The request.
    pub row: RequestRow,
    /// Its approval card, if one was opened.
    pub card: Option<ApprovalCard>,
    /// When the card expires.
    pub card_expires_at_ms: Option<i64>,
    /// The owner's decision, if any.
    pub approval: Option<Approval>,
    /// The grants the request relies on (D36).
    pub relied_grant_ids: Vec<Id>,
    /// The re-proof counts.
    pub reproofs: Reproofs,
    /// When the pipeline next looks at it.
    pub due_at_ms: Option<i64>,
}

/// `prover` is set by the core from `Attachments`, never by the prover (D13).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProofRecord {
    /// The contract report.
    pub report: ProofReport,
    /// The prover that produced it.
    pub prover: ProverKind,
    /// The ruling, for block and need_approval.
    pub ruling: Option<Ruling>,
    /// The grants the prover proved authorize the action.
    pub authorizing_grants: Vec<Id>,
    /// Why no decision was reached; stored only in the encrypted store.
    pub undecided_reason: Option<String>,
    /// The versions the proof's facts depended on.
    pub fence: Fence,
    /// The theory text of the check; stored only in the encrypted store.
    pub check_theory_text: Option<String>,
}

/// Where an authorization is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizationState {
    /// Issued and not yet used.
    Issued,
    /// Consumed by a dispatch intent.
    Consumed,
    /// Voided before use.
    Voided,
}

/// `authorization.grant_id` is `grant_ids[0]`; the store keeps the whole list (L7(c)).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AuthorizationRecord {
    /// The contract authorization.
    pub authorization: Authorization,
    /// Every grant it relies on.
    pub grant_ids: Vec<Id>,
    /// The attempt it authorizes.
    pub attempt: u32,
    /// The run that issued it.
    pub run_id: i64,
    /// The versions its proof depended on.
    pub fence: Fence,
    /// Where it is in its life.
    pub state: AuthorizationState,
}

/// The one change a request makes in Google, reserved before its first attempt.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EffectRow {
    /// The effect.
    pub effect_id: Id,
    /// Its request.
    pub request_id: Id,
    /// The tool of the request's action.
    pub tool: ToolName,
    /// The account it changes.
    pub account_id: Id,
    /// The calendar it changes.
    pub calendar_id: Id,
    /// The digest of the action.
    pub action_digest: Digest,
    /// The stable event id of a create, persisted before the first call; `None` for every other tool.
    pub provider_event_id: Option<String>,
    /// When it was reserved.
    pub created_at_ms: i64,
    /// Attempts handed to the provider so far.
    pub attempts_started: u32,
    /// When the first attempt started.
    pub first_attempt_at_ms: Option<i64>,
}

/// An effect handed to Google and not yet seen applied, with the event it targets: `effect.provider_event_id` for
/// a create (always set for a create, an `apply` guard), otherwise the request action's target, `EventRef.event_id`
/// (update, invitation, delete, a response to one event) or `OccurrenceRef.instance_id` (a response to one occurrence).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenEffect {
    /// The effect.
    pub effect: EffectRow,
    /// The event it targets.
    pub event_id: String,
}

/// One attempt of an effect.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AttemptRow {
    /// The effect.
    pub effect_id: Id,
    /// The authorization the attempt consumed.
    pub authorization_id: Id,
    /// The contract attempt.
    pub attempt: Attempt,
}

/// An owner command's stored answer, returned again for a repeat of the same command.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommandRow {
    /// The command.
    pub command_id: Id,
    /// The method.
    pub method: String,
    /// The command digest.
    pub digest: Digest,
    /// The response frame line, without its newline.
    pub answer: String,
}

// The types below are new with store version 2. Each is the store's own: no row type names a core type, and an
// enum the contract also has is kept apart from it, so a stored text stays when the wire renames a value (X21).
// Their encodings are fixed from the merge (R6); an `Option` member is written as `null`.

/// The kind of an action the broker takes itself (`system_proofs.action_kind`). The store's own copy of the
/// contract's enum of the same name: a stored text is never renamed with the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemActionKind {
    /// Observe an event of a calendar (theory `System_refresh`).
    Refresh,
    /// Read an event of a calendar back (theory `System_reconcile`).
    Reconcile,
    /// List the calendars of an account.
    ListCalendars,
}

impl SystemActionKind {
    /// Every kind, in declaration order.
    pub const ALL: [SystemActionKind; 3] = [
        SystemActionKind::Refresh,
        SystemActionKind::Reconcile,
        SystemActionKind::ListCalendars,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SystemActionKind::Refresh => "refresh",
            SystemActionKind::Reconcile => "reconcile",
            SystemActionKind::ListCalendars => "list_calendars",
        }
    }

    /// The kind a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<SystemActionKind> {
        SystemActionKind::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// An action the broker takes itself, stored in `SystemProofRecord.action`, tagged by `kind`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SystemAction {
    /// Observe an event of the calendar.
    Refresh {
        /// The calendar.
        calendar: CalendarRef,
    },
    /// Read an event of the calendar back.
    Reconcile {
        /// The calendar.
        calendar: CalendarRef,
        /// The event.
        event_id: ProviderRef,
    },
    /// List the calendars of an account; not issued before the list of calendars merges (TH1).
    ListCalendars {
        /// The account.
        account_id: Id,
    },
}

impl SystemAction {
    /// The kind of the action, as `system_proofs.action_kind` stores it.
    #[must_use]
    pub const fn kind(&self) -> SystemActionKind {
        match self {
            SystemAction::Refresh { .. } => SystemActionKind::Refresh,
            SystemAction::Reconcile { .. } => SystemActionKind::Reconcile,
            SystemAction::ListCalendars { .. } => SystemActionKind::ListCalendars,
        }
    }
}

/// The broker's observation of the event an action names, stored in `observations.facts`. The core re-exports
/// this type.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObservedEvent {
    /// The event's calendar.
    pub calendar: CalendarRef,
    /// The event.
    pub event_id: String,
    /// The observed revision.
    pub revision: String,
    /// True when Fabric created the event.
    pub fabric_created: bool,
    /// True for a recurring event.
    pub recurring: bool,
    /// True for an event of the default type.
    pub default_type: bool,
    /// True for a timed (not all-day) event.
    pub timed: bool,
    /// The owner is an attendee, not the organizer.
    pub invitation: bool,
    /// The other people's addresses as written.
    pub attendees: Vec<String>,
    /// The original start of an occurrence.
    pub occurrence_start_ms: Option<i64>,
}

/// Prints the flags and counts; never an id, an address or a revision. Its purpose is to hide the event's facts
/// (ruling R-22): ids and revisions are not content, so the rows that carry them (`ObservationRow`, the
/// mutations, `SystemAction`) derive `Debug` under G-7, as `EffectRow` does.
impl fmt::Debug for ObservedEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObservedEvent")
            .field("fabric_created", &self.fabric_created)
            .field("recurring", &self.recurring)
            .field("default_type", &self.default_type)
            .field("timed", &self.timed)
            .field("invitation", &self.invitation)
            .field("attendees", &self.attendees.len())
            .field("occurrence", &self.occurrence_start_ms.is_some())
            .finish_non_exhaustive()
    }
}

/// Whether Google was asked to notify the attendees of a change (`effects.notification`). The store's own copy
/// of the contract's enum of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notification {
    /// The change asked Google to notify the attendees.
    Sent,
    /// The change asked for no notice.
    NotRequested,
    /// The answer did not say.
    Unknown,
}

impl Notification {
    /// Every value, in declaration order.
    pub const ALL: [Notification; 3] = [
        Notification::Sent,
        Notification::NotRequested,
        Notification::Unknown,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Notification::Sent => "sent",
            Notification::NotRequested => "not_requested",
            Notification::Unknown => "unknown",
        }
    }

    /// The value a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<Notification> {
        Notification::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// Why the latest sign-in to an account failed; a fixed label, never Google's text. A member of the provider
/// account's record (`ProviderAccountRow::last_connect_problem`). The store's own copy of the contract's enum of
/// the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectProblem {
    /// The sign-in took too long.
    TimedOut,
    /// A newer sign-in replaced it.
    Superseded,
    /// The browser could not be opened.
    BrowserNotOpened,
    /// Google answered with an error.
    GoogleError,
    /// Google rejected the client.
    ClientRejected,
    /// The network failed.
    Network,
    /// The identity in the answer could not be checked.
    IdentityCheckFailed,
    /// Google granted scopes that were not asked for.
    UnexpectedScope,
    /// Google gave no refresh token.
    NoRefreshToken,
    /// The token could not be stored.
    TokenStore,
    /// The signed-in identity is already another account; set only by the core.
    AlreadyAnAccount,
}

impl ConnectProblem {
    /// Every problem, in declaration order.
    pub const ALL: [ConnectProblem; 11] = [
        ConnectProblem::TimedOut,
        ConnectProblem::Superseded,
        ConnectProblem::BrowserNotOpened,
        ConnectProblem::GoogleError,
        ConnectProblem::ClientRejected,
        ConnectProblem::Network,
        ConnectProblem::IdentityCheckFailed,
        ConnectProblem::UnexpectedScope,
        ConnectProblem::NoRefreshToken,
        ConnectProblem::TokenStore,
        ConnectProblem::AlreadyAnAccount,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ConnectProblem::TimedOut => "timed_out",
            ConnectProblem::Superseded => "superseded",
            ConnectProblem::BrowserNotOpened => "browser_not_opened",
            ConnectProblem::GoogleError => "google_error",
            ConnectProblem::ClientRejected => "client_rejected",
            ConnectProblem::Network => "network",
            ConnectProblem::IdentityCheckFailed => "identity_check_failed",
            ConnectProblem::UnexpectedScope => "unexpected_scope",
            ConnectProblem::NoRefreshToken => "no_refresh_token",
            ConnectProblem::TokenStore => "token_store",
            ConnectProblem::AlreadyAnAccount => "already_an_account",
        }
    }

    /// The problem a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<ConnectProblem> {
        ConnectProblem::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// Why an account lost its authorization. A member of the provider account's record
/// (`ProviderAccountRow::auth_lost`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthLostCause {
    /// The grant at Google ended.
    GrantEnded,
    /// Google rejected the client.
    ClientRejected,
}

impl AuthLostCause {
    /// Every cause, in declaration order.
    pub const ALL: [AuthLostCause; 2] = [AuthLostCause::GrantEnded, AuthLostCause::ClientRejected];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            AuthLostCause::GrantEnded => "grant_ended",
            AuthLostCause::ClientRejected => "client_rejected",
        }
    }

    /// The cause a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<AuthLostCause> {
        AuthLostCause::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// Why the latest calendar list of an account failed; a fixed label, never Google's text. A member of the
/// provider account's record (`ProviderAccountRow::last_list_problem`). The store's own copy of the contract's
/// enum of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListProblem {
    /// The account has more calendars than the broker takes.
    TooManyCalendars,
    /// The answer was past its bound.
    TooLarge,
    /// Google rejected the call.
    Rejected,
    /// Google could not be reached.
    Unreachable,
}

impl ListProblem {
    /// Every problem, in declaration order.
    pub const ALL: [ListProblem; 4] = [
        ListProblem::TooManyCalendars,
        ListProblem::TooLarge,
        ListProblem::Rejected,
        ListProblem::Unreachable,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ListProblem::TooManyCalendars => "too_many_calendars",
            ListProblem::TooLarge => "too_large",
            ListProblem::Rejected => "rejected",
            ListProblem::Unreachable => "unreachable",
        }
    }

    /// The problem a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<ListProblem> {
        ListProblem::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// Where an enrollment is in its life (`enrollments.state`). Nothing leaves `Removed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentState {
    /// Added by the owner and not yet approved.
    Pending,
    /// Approved by the owner.
    Approved,
    /// Removed by the owner.
    Removed,
}

impl EnrollmentState {
    /// Every state, in declaration order.
    pub const ALL: [EnrollmentState; 3] = [
        EnrollmentState::Pending,
        EnrollmentState::Approved,
        EnrollmentState::Removed,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            EnrollmentState::Pending => "pending",
            EnrollmentState::Approved => "approved",
            EnrollmentState::Removed => "removed",
        }
    }

    /// The state a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<EnrollmentState> {
        EnrollmentState::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// An agent the owner added, stored in `enrollments.record`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EnrollmentRow {
    /// The enrollment; the agent's id once approved.
    pub enrollment_id: Id,
    /// The record's revision.
    pub revision: u64,
    /// The name the owner gave.
    pub registered_name: Label,
    /// Where data approved for the agent goes.
    pub destination: Destination,
    /// The kind of client the owner named; display only.
    pub client: AgentClient,
    /// Where the enrollment is in its life.
    pub state: EnrollmentState,
    /// The agent's key, once it presented one.
    pub public_key: Option<PublicKey>,
    /// When the owner added it.
    pub added_at_ms: i64,
    /// When the key was proven.
    pub key_proven_at_ms: Option<i64>,
    /// When the owner approved it.
    pub approved_at_ms: Option<i64>,
    /// When the owner removed it.
    pub removed_at_ms: Option<i64>,
}

/// Both rows of one agent: an enrollment, an agents row, or both. A seeded agent has no enrollment.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentView {
    /// The enrollment, if the agent has one.
    pub enrollment: Option<EnrollmentRow>,
    /// The agents row, if the agent has one.
    pub agent: Option<AgentRow>,
}

/// Why a request needs the owner's resolution (`effects.resolution_cause`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionCause {
    /// The attempt's answer differs from the approved change.
    AttemptDiffers,
    /// The created event was found with other content.
    CreatedFoundDiffers,
    /// The created event was found cancelled.
    CreatedFoundCancelled,
    /// The event was found changed in another way.
    FoundChanged,
    /// The event was found gone.
    FoundGone,
    /// The reads back failed.
    ReadsFailed,
    /// The account was disconnected.
    AccountDisconnected,
}

impl ResolutionCause {
    /// Every cause, in declaration order.
    pub const ALL: [ResolutionCause; 7] = [
        ResolutionCause::AttemptDiffers,
        ResolutionCause::CreatedFoundDiffers,
        ResolutionCause::CreatedFoundCancelled,
        ResolutionCause::FoundChanged,
        ResolutionCause::FoundGone,
        ResolutionCause::ReadsFailed,
        ResolutionCause::AccountDisconnected,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ResolutionCause::AttemptDiffers => "attempt_differs",
            ResolutionCause::CreatedFoundDiffers => "created_found_differs",
            ResolutionCause::CreatedFoundCancelled => "created_found_cancelled",
            ResolutionCause::FoundChanged => "found_changed",
            ResolutionCause::FoundGone => "found_gone",
            ResolutionCause::ReadsFailed => "reads_failed",
            ResolutionCause::AccountDisconnected => "account_disconnected",
        }
    }

    /// The cause a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<ResolutionCause> {
        ResolutionCause::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// The kind of a released result (`releases.kind`, `held_results.kind`): the contract's four result kinds. The
/// store's own copy of the contract's enum of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseKind {
    /// A list of calendars.
    Calendars,
    /// The availability of calendars.
    Availability,
    /// Events read.
    Events,
    /// The outcome of a change.
    Effect,
}

impl ReleaseKind {
    /// Every kind, in declaration order.
    pub const ALL: [ReleaseKind; 4] = [
        ReleaseKind::Calendars,
        ReleaseKind::Availability,
        ReleaseKind::Events,
        ReleaseKind::Effect,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ReleaseKind::Calendars => "calendars",
            ReleaseKind::Availability => "availability",
            ReleaseKind::Events => "events",
            ReleaseKind::Effect => "effect",
        }
    }

    /// The kind a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<ReleaseKind> {
        ReleaseKind::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// The record of one result released to its agent (P6).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReleaseRow {
    /// The release.
    pub release_id: Id,
    /// The releasing request.
    pub request_id: Id,
    /// The request whose result is released.
    pub subject_request_id: Id,
    /// The agent of both requests.
    pub agent_id: Id,
    /// The kind of result.
    pub kind: ReleaseKind,
    /// The fresh permit of the releasing request.
    pub proof_id: Id,
    /// The grants that authorize the release; empty for an effect.
    pub grant_ids: Vec<Id>,
    /// The held result released, for availability and events.
    pub held_result_id: Option<Id>,
    /// The digest of the result, for calendars and an effect.
    pub result_digest: Option<Digest>,
    /// When it was released.
    pub released_at_ms: i64,
}

/// A read's answer the broker holds until its release or purge.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HeldResultRow {
    /// The held result.
    pub held_result_id: Id,
    /// The read request.
    pub request_id: Id,
    /// Its agent.
    pub agent_id: Id,
    /// The account read.
    pub account_id: Id,
    /// The kind of result.
    pub kind: ReleaseKind,
    /// The size of its content.
    pub bytes: u64,
    /// When it was stored.
    pub stored_at_ms: i64,
    /// When it is purged at the latest.
    pub purge_due_at_ms: i64,
}

/// Why a held result was purged (`held_results.purge_cause`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PurgeCause {
    /// It was released to its agent.
    Released,
    /// Its lifetime passed.
    Expired,
    /// Its account was disconnected.
    AccountDisconnected,
    /// Its agent was removed.
    AgentRemoved,
}

impl PurgeCause {
    /// Every cause, in declaration order.
    pub const ALL: [PurgeCause; 4] = [
        PurgeCause::Released,
        PurgeCause::Expired,
        PurgeCause::AccountDisconnected,
        PurgeCause::AgentRemoved,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            PurgeCause::Released => "released",
            PurgeCause::Expired => "expired",
            PurgeCause::AccountDisconnected => "account_disconnected",
            PurgeCause::AgentRemoved => "agent_removed",
        }
    }

    /// The cause a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<PurgeCause> {
        PurgeCause::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// A held result and, once purged, when and why.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HeldResultRecord {
    /// The held result.
    pub row: HeldResultRow,
    /// When and why it was purged; `None` while held.
    pub purged: Option<(i64, PurgeCause)>,
}

/// One attempt of a read.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReadAttemptRow {
    /// The read request.
    pub request_id: Id,
    /// The attempt's number, from 1.
    pub number: u32,
    /// The authorization the attempt consumed.
    pub authorization_id: Id,
    /// When it started.
    pub started_at_ms: i64,
}

/// How a read attempt ended (`read_attempts.outcome`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadOutcome {
    /// The answer was stored as a held result.
    Held,
    /// The provider stopped the read.
    Stopped,
    /// The check before storing failed.
    Stale,
    /// A failure worth a retry.
    Transient,
    /// The provider rejected the read.
    Rejected,
    /// No answer came before the order's watchdog.
    NoAnswerInTime,
}

impl ReadOutcome {
    /// Every outcome, in declaration order.
    pub const ALL: [ReadOutcome; 6] = [
        ReadOutcome::Held,
        ReadOutcome::Stopped,
        ReadOutcome::Stale,
        ReadOutcome::Transient,
        ReadOutcome::Rejected,
        ReadOutcome::NoAnswerInTime,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ReadOutcome::Held => "held",
            ReadOutcome::Stopped => "stopped",
            ReadOutcome::Stale => "stale",
            ReadOutcome::Transient => "transient",
            ReadOutcome::Rejected => "rejected",
            ReadOutcome::NoAnswerInTime => "no_answer_in_time",
        }
    }

    /// The outcome a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<ReadOutcome> {
        ReadOutcome::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// A read attempt and, once finished, when and how.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReadAttemptRecord {
    /// The attempt.
    pub row: ReadAttemptRow,
    /// When and how it finished; `None` while running.
    pub finished: Option<(i64, ReadOutcome)>,
}

/// A proof of an action the broker takes itself.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SystemProofRow {
    /// The proof.
    pub proof_id: Id,
    /// The kind of the action; equal to `record.action`'s.
    pub action_kind: SystemActionKind,
    /// The account the action reads.
    pub account_id: Id,
    /// The request the action serves, if any.
    pub serves_request_id: Option<Id>,
    /// The digest of the action.
    pub action_digest: Digest,
    /// The prover that produced it, set by the core.
    pub prover_kind: ProverKind,
    /// The rest of the proof.
    pub record: SystemProofRecord,
    /// When it was recorded.
    pub recorded_at_ms: i64,
}

/// The record of a system proof, stored in `system_proofs.record`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SystemProofRecord {
    /// The action.
    pub action: SystemAction,
    /// The outcome.
    pub outcome: ProofOutcome,
    /// The rule that failed, if any.
    pub failing_rule: Option<String>,
    /// The versions the proof's facts depended on.
    pub fence: Fence,
    /// Why no decision was reached; stored only in the encrypted store.
    pub undecided_reason: Option<String>,
    /// The theory text of the check; stored only in the encrypted store.
    pub check_theory_text: Option<String>,
}

/// Why an event was observed (`observations.purpose`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationPurpose {
    /// The observation before a proof.
    Observe,
    /// The read back of a reconciliation.
    Reconcile,
}

impl ObservationPurpose {
    /// Every purpose, in declaration order.
    pub const ALL: [ObservationPurpose; 2] =
        [ObservationPurpose::Observe, ObservationPurpose::Reconcile];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ObservationPurpose::Observe => "observe",
            ObservationPurpose::Reconcile => "reconcile",
        }
    }

    /// The purpose a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<ObservationPurpose> {
        ObservationPurpose::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// What an observation found (`observations.outcome`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationOutcome {
    /// The event was found.
    Found,
    /// The event was found cancelled.
    Cancelled,
    /// No event was found.
    Absent,
}

impl ObservationOutcome {
    /// Every outcome, in declaration order.
    pub const ALL: [ObservationOutcome; 3] = [
        ObservationOutcome::Found,
        ObservationOutcome::Cancelled,
        ObservationOutcome::Absent,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ObservationOutcome::Found => "found",
            ObservationOutcome::Cancelled => "cancelled",
            ObservationOutcome::Absent => "absent",
        }
    }

    /// The outcome a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<ObservationOutcome> {
        ObservationOutcome::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// One observation of an event for a request.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ObservationRow {
    /// The observation.
    pub observation_id: Id,
    /// The request.
    pub request_id: Id,
    /// Why the event was observed.
    pub purpose: ObservationPurpose,
    /// The system proof that permitted the read.
    pub proof_id: Id,
    /// The account.
    pub account_id: Id,
    /// The calendar.
    pub calendar_id: Id,
    /// The event.
    pub event_id: String,
    /// What was found.
    pub outcome: ObservationOutcome,
    /// The observed revision; set exactly when found.
    pub revision: Option<String>,
    /// The facts, for an observe that found the event.
    pub facts: Option<ObservedEvent>,
    /// Whether the event matches the approved change, for a reconcile that found it.
    pub matches_approved: Option<bool>,
    /// The evidence row, if any.
    pub evidence_id: Option<Id>,
    /// When it was observed.
    pub observed_at_ms: i64,
}

// The types below are new with store version 3: the Google side of an account. Like the types of version 2
// they are the store's own, except `state_before_connect`, which holds the contract's `AccountState` as the
// account record does. Both rows write their own `Debug`.

/// Whether Google confirmed a revocation of an account's connection. A member of the provider account's record
/// (`ProviderAccountRow::revocation`). The store's own copy of the contract's `Revocation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevocationState {
    /// No revocation was asked for.
    NotRequested,
    /// A revocation was asked for and has no answer yet.
    Pending,
    /// Google confirmed the revocation.
    Revoked,
    /// Google did not confirm the revocation.
    NotConfirmed,
}

impl RevocationState {
    /// Every state, in declaration order.
    pub const ALL: [RevocationState; 4] = [
        RevocationState::NotRequested,
        RevocationState::Pending,
        RevocationState::Revoked,
        RevocationState::NotConfirmed,
    ];

    /// The stored text, the same as serde's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            RevocationState::NotRequested => "not_requested",
            RevocationState::Pending => "pending",
            RevocationState::Revoked => "revoked",
            RevocationState::NotConfirmed => "not_confirmed",
        }
    }

    /// The state a stored text names; `None` for a text this build does not know.
    #[must_use]
    pub fn of_name(text: &str) -> Option<RevocationState> {
        RevocationState::ALL
            .into_iter()
            .find(|value| value.name() == text)
    }
}

/// The Google side of an account, stored in `provider_accounts.record`. An account with no such row is not a
/// Google account. It holds no token.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderAccountRow {
    /// The account.
    pub account_id: Id,
    /// The record's revision.
    pub revision: u64,
    /// The provider: `google`.
    pub provider: String,
    /// Google's subject of the signed-in identity; `None` until the first connected outcome. Once set it never
    /// changes.
    pub subject: Option<String>,
    /// Google's names of the scopes granted; empty before a complete grant.
    pub granted_scopes: Vec<String>,
    /// The name of the refresh token in the token store, `refresh-token-v1.` followed by the account id; never
    /// the token. `None` while no token is named.
    pub token_ref: Option<String>,
    /// The number of the account's latest sign-in; the outcome of an older one is ignored.
    pub connect_generation: u64,
    /// The account's state before the sign-in under way.
    pub state_before_connect: Option<AccountState>,
    /// When the account was last connected.
    pub connected_at_ms: Option<i64>,
    /// When the refresh token ends, if known.
    pub refresh_token_ends_at_ms: Option<i64>,
    /// When the account's calendars were last listed.
    pub calendars_listed_at_ms: Option<i64>,
    /// Why the latest sign-in failed.
    pub last_connect_problem: Option<ConnectProblem>,
    /// Why the account lost its authorization.
    pub auth_lost: Option<AuthLostCause>,
    /// Whether Google confirmed a revocation of the connection.
    pub revocation: Option<RevocationState>,
    /// Why the latest calendar list failed; `None` after a list that succeeded.
    pub last_list_problem: Option<ListProblem>,
    /// Google's name of the scope a partial grant lacked.
    pub missing_scope: Option<String>,
}

/// Prints whether a subject is set, never the subject. Every other member prints.
impl fmt::Debug for ProviderAccountRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderAccountRow")
            .field("account_id", &self.account_id)
            .field("revision", &self.revision)
            .field("provider", &self.provider)
            .field("subject_set", &self.subject.is_some())
            .field("granted_scopes", &self.granted_scopes)
            .field("token_ref", &self.token_ref)
            .field("connect_generation", &self.connect_generation)
            .field("state_before_connect", &self.state_before_connect)
            .field("connected_at_ms", &self.connected_at_ms)
            .field("refresh_token_ends_at_ms", &self.refresh_token_ends_at_ms)
            .field("calendars_listed_at_ms", &self.calendars_listed_at_ms)
            .field("last_connect_problem", &self.last_connect_problem)
            .field("auth_lost", &self.auth_lost)
            .field("revocation", &self.revocation)
            .field("last_list_problem", &self.last_list_problem)
            .field("missing_scope", &self.missing_scope)
            .finish()
    }
}

/// A calendar of a Google account, stored in `provider_calendars.record`. Its name stays in the account record.
/// Rows are never deleted; a calendar Google no longer lists is `listed: false`.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderCalendarRow {
    /// The account.
    pub account_id: Id,
    /// The calendar, as the core named it.
    pub calendar_id: Id,
    /// Google's id of the calendar; it never reaches an agent or the page. Once stored it never changes.
    pub provider_calendar_id: String,
    /// The record's revision.
    pub revision: u64,
    /// The owner's access to the calendar: the contract's `CalendarAccess` in its snake_case text.
    pub access_role: String,
    /// True for the account's primary calendar.
    pub is_primary: bool,
    /// The calendar's time zone.
    pub time_zone: IanaZone,
    /// True while Google lists the calendar.
    pub listed: bool,
    /// When a list first showed the calendar.
    pub first_seen_ms: i64,
    /// When a list last showed the calendar.
    pub last_seen_ms: i64,
}

/// Never prints `provider_calendar_id`: Google's id of a primary calendar is the owner's address. Every other
/// member prints.
impl fmt::Debug for ProviderCalendarRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderCalendarRow")
            .field("account_id", &self.account_id)
            .field("calendar_id", &self.calendar_id)
            .field("revision", &self.revision)
            .field("access_role", &self.access_role)
            .field("is_primary", &self.is_primary)
            .field("time_zone", &self.time_zone)
            .field("listed", &self.listed)
            .field("first_seen_ms", &self.first_seen_ms)
            .field("last_seen_ms", &self.last_seen_ms)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::to_text;
    use crate::testing::{digest, id};

    /// Checks one stored enum against its table: `name`, `of_name` and serde give the same text, `ALL` holds
    /// each value once, and the table names every value.
    fn assert_stored_texts<T>(
        table: &[(T, &str)],
        all: &[T],
        name: fn(T) -> &'static str,
        of_name: fn(&str) -> Option<T>,
    ) where
        T: Copy + PartialEq + fmt::Debug + serde::Serialize,
    {
        assert_eq!(table.len(), all.len());
        for &(value, text) in table {
            assert_eq!(name(value), text);
            assert_eq!(of_name(text), Some(value));
            assert_eq!(
                serde_json::to_value(value).unwrap(),
                serde_json::json!(text)
            );
            assert!(all.contains(&value), "{value:?}");
        }
        for value in all {
            assert!(table.iter().any(|(v, _)| v == value), "{value:?}");
        }
        assert_eq!(of_name("a_value_of_a_newer_build"), None);
    }

    /// Checks that a value is stored as exactly `text` and decodes back to itself.
    fn assert_stored_json<T>(value: &T, text: &str)
    where
        T: PartialEq + fmt::Debug + serde::Serialize + serde::de::DeserializeOwned,
    {
        assert_eq!(to_text(value), text);
        assert_eq!(&serde_json::from_str::<T>(text).unwrap(), value);
    }

    fn calendar() -> CalendarRef {
        CalendarRef {
            account_id: id("account-1"),
            calendar_id: id("cal-1"),
        }
    }

    fn observed(occurrence_start_ms: Option<i64>) -> ObservedEvent {
        ObservedEvent {
            calendar: calendar(),
            event_id: "event-1".to_owned(),
            revision: "\"etag-1\"".to_owned(),
            fabric_created: true,
            recurring: false,
            default_type: true,
            timed: true,
            invitation: false,
            attendees: vec!["ann@example.com".to_owned()],
            occurrence_start_ms,
        }
    }

    #[test]
    fn every_system_action_kind_has_its_stored_text() {
        assert_stored_texts(
            &[
                (SystemActionKind::Refresh, "refresh"),
                (SystemActionKind::Reconcile, "reconcile"),
                (SystemActionKind::ListCalendars, "list_calendars"),
            ],
            &SystemActionKind::ALL,
            SystemActionKind::name,
            SystemActionKind::of_name,
        );
    }

    #[test]
    fn every_notification_has_its_stored_text() {
        assert_stored_texts(
            &[
                (Notification::Sent, "sent"),
                (Notification::NotRequested, "not_requested"),
                (Notification::Unknown, "unknown"),
            ],
            &Notification::ALL,
            Notification::name,
            Notification::of_name,
        );
    }

    #[test]
    fn every_connect_problem_has_its_stored_text() {
        assert_stored_texts(
            &[
                (ConnectProblem::TimedOut, "timed_out"),
                (ConnectProblem::Superseded, "superseded"),
                (ConnectProblem::BrowserNotOpened, "browser_not_opened"),
                (ConnectProblem::GoogleError, "google_error"),
                (ConnectProblem::ClientRejected, "client_rejected"),
                (ConnectProblem::Network, "network"),
                (ConnectProblem::IdentityCheckFailed, "identity_check_failed"),
                (ConnectProblem::UnexpectedScope, "unexpected_scope"),
                (ConnectProblem::NoRefreshToken, "no_refresh_token"),
                (ConnectProblem::TokenStore, "token_store"),
                (ConnectProblem::AlreadyAnAccount, "already_an_account"),
            ],
            &ConnectProblem::ALL,
            ConnectProblem::name,
            ConnectProblem::of_name,
        );
    }

    #[test]
    fn every_auth_lost_cause_has_its_stored_text() {
        assert_stored_texts(
            &[
                (AuthLostCause::GrantEnded, "grant_ended"),
                (AuthLostCause::ClientRejected, "client_rejected"),
            ],
            &AuthLostCause::ALL,
            AuthLostCause::name,
            AuthLostCause::of_name,
        );
    }

    #[test]
    fn every_list_problem_has_its_stored_text() {
        assert_stored_texts(
            &[
                (ListProblem::TooManyCalendars, "too_many_calendars"),
                (ListProblem::TooLarge, "too_large"),
                (ListProblem::Rejected, "rejected"),
                (ListProblem::Unreachable, "unreachable"),
            ],
            &ListProblem::ALL,
            ListProblem::name,
            ListProblem::of_name,
        );
    }

    /// Ruling R-4: the texts `proof_reports.prover_kind` and `system_proofs.prover_kind` hold.
    #[test]
    fn every_prover_kind_has_its_stored_text() {
        assert_stored_texts(
            &[
                (ProverKind::Isabelle, "isabelle"),
                (ProverKind::Synthetic, "synthetic"),
            ],
            &ProverKind::ALL,
            ProverKind::name,
            ProverKind::of_name,
        );
    }

    #[test]
    fn every_enrollment_state_has_its_stored_text() {
        assert_stored_texts(
            &[
                (EnrollmentState::Pending, "pending"),
                (EnrollmentState::Approved, "approved"),
                (EnrollmentState::Removed, "removed"),
            ],
            &EnrollmentState::ALL,
            EnrollmentState::name,
            EnrollmentState::of_name,
        );
    }

    #[test]
    fn every_resolution_cause_has_its_stored_text() {
        assert_stored_texts(
            &[
                (ResolutionCause::AttemptDiffers, "attempt_differs"),
                (
                    ResolutionCause::CreatedFoundDiffers,
                    "created_found_differs",
                ),
                (
                    ResolutionCause::CreatedFoundCancelled,
                    "created_found_cancelled",
                ),
                (ResolutionCause::FoundChanged, "found_changed"),
                (ResolutionCause::FoundGone, "found_gone"),
                (ResolutionCause::ReadsFailed, "reads_failed"),
                (ResolutionCause::AccountDisconnected, "account_disconnected"),
            ],
            &ResolutionCause::ALL,
            ResolutionCause::name,
            ResolutionCause::of_name,
        );
    }

    #[test]
    fn every_release_kind_has_its_stored_text() {
        assert_stored_texts(
            &[
                (ReleaseKind::Calendars, "calendars"),
                (ReleaseKind::Availability, "availability"),
                (ReleaseKind::Events, "events"),
                (ReleaseKind::Effect, "effect"),
            ],
            &ReleaseKind::ALL,
            ReleaseKind::name,
            ReleaseKind::of_name,
        );
    }

    #[test]
    fn every_purge_cause_has_its_stored_text() {
        assert_stored_texts(
            &[
                (PurgeCause::Released, "released"),
                (PurgeCause::Expired, "expired"),
                (PurgeCause::AccountDisconnected, "account_disconnected"),
                (PurgeCause::AgentRemoved, "agent_removed"),
            ],
            &PurgeCause::ALL,
            PurgeCause::name,
            PurgeCause::of_name,
        );
    }

    #[test]
    fn every_read_outcome_has_its_stored_text() {
        assert_stored_texts(
            &[
                (ReadOutcome::Held, "held"),
                (ReadOutcome::Stopped, "stopped"),
                (ReadOutcome::Stale, "stale"),
                (ReadOutcome::Transient, "transient"),
                (ReadOutcome::Rejected, "rejected"),
                (ReadOutcome::NoAnswerInTime, "no_answer_in_time"),
            ],
            &ReadOutcome::ALL,
            ReadOutcome::name,
            ReadOutcome::of_name,
        );
    }

    #[test]
    fn every_observation_purpose_has_its_stored_text() {
        assert_stored_texts(
            &[
                (ObservationPurpose::Observe, "observe"),
                (ObservationPurpose::Reconcile, "reconcile"),
            ],
            &ObservationPurpose::ALL,
            ObservationPurpose::name,
            ObservationPurpose::of_name,
        );
    }

    #[test]
    fn every_observation_outcome_has_its_stored_text() {
        assert_stored_texts(
            &[
                (ObservationOutcome::Found, "found"),
                (ObservationOutcome::Cancelled, "cancelled"),
                (ObservationOutcome::Absent, "absent"),
            ],
            &ObservationOutcome::ALL,
            ObservationOutcome::name,
            ObservationOutcome::of_name,
        );
    }

    /// A.4.3: the stored JSON of an observation's facts, with and without an occurrence.
    #[test]
    fn an_observed_event_keeps_its_stored_json() {
        assert_stored_json(
            &observed(None),
            r#"{"attendees":["ann@example.com"],"calendar":{"account_id":"account-1","calendar_id":"cal-1"},"default_type":true,"event_id":"event-1","fabric_created":true,"invitation":false,"occurrence_start_ms":null,"recurring":false,"revision":"\"etag-1\"","timed":true}"#,
        );
        assert_stored_json(
            &observed(Some(1_795_190_400_000)),
            r#"{"attendees":["ann@example.com"],"calendar":{"account_id":"account-1","calendar_id":"cal-1"},"default_type":true,"event_id":"event-1","fabric_created":true,"invitation":false,"occurrence_start_ms":1795190400000,"recurring":false,"revision":"\"etag-1\"","timed":true}"#,
        );
    }

    /// G-8: the debug form prints flags and counts, never an id, an address or a revision.
    #[test]
    fn an_observed_event_prints_no_content() {
        let text = format!("{:?}", observed(Some(1_795_190_400_000)));
        for content in ["event-1", "etag-1", "ann@example.com", "account-1", "cal-1"] {
            assert!(!text.contains(content), "{text}");
        }
        assert!(text.contains("attendees: 1"), "{text}");
    }

    /// A.4.3: the three stored forms of a system action, tagged by `kind`, and the kind of each.
    #[test]
    fn a_system_action_keeps_its_three_stored_forms() {
        let refresh = SystemAction::Refresh {
            calendar: calendar(),
        };
        assert_stored_json(
            &refresh,
            r#"{"calendar":{"account_id":"account-1","calendar_id":"cal-1"},"kind":"refresh"}"#,
        );
        assert_eq!(refresh.kind(), SystemActionKind::Refresh);
        let reconcile = SystemAction::Reconcile {
            calendar: calendar(),
            event_id: ProviderRef::new("event-1").unwrap(),
        };
        assert_stored_json(
            &reconcile,
            r#"{"calendar":{"account_id":"account-1","calendar_id":"cal-1"},"event_id":"event-1","kind":"reconcile"}"#,
        );
        assert_eq!(reconcile.kind(), SystemActionKind::Reconcile);
        let list = SystemAction::ListCalendars {
            account_id: id("account-1"),
        };
        assert_stored_json(
            &list,
            r#"{"account_id":"account-1","kind":"list_calendars"}"#,
        );
        assert_eq!(list.kind(), SystemActionKind::ListCalendars);
    }

    /// A pending enrollment writes its absent key and times as `null`; an approved one writes them set.
    #[test]
    fn an_enrollment_row_keeps_its_stored_json() {
        let row = EnrollmentRow {
            enrollment_id: id("agent-1"),
            revision: 1,
            registered_name: Label::new("Test agent").unwrap(),
            destination: serde_json::from_value(
                serde_json::json!({ "kind": "local", "endpoint": "in-process" }),
            )
            .unwrap(),
            client: AgentClient::ClaudeCode,
            state: EnrollmentState::Pending,
            public_key: None,
            added_at_ms: 1_795_190_400_000,
            key_proven_at_ms: None,
            approved_at_ms: None,
            removed_at_ms: None,
        };
        assert_stored_json(
            &row,
            r#"{"added_at_ms":1795190400000,"approved_at_ms":null,"client":"claude_code","destination":{"endpoint":"in-process","kind":"local"},"enrollment_id":"agent-1","key_proven_at_ms":null,"public_key":null,"registered_name":"Test agent","removed_at_ms":null,"revision":1,"state":"pending"}"#,
        );
        let approved = EnrollmentRow {
            revision: 3,
            state: EnrollmentState::Approved,
            public_key: Some(PublicKey::new(format!("ed25519:{}", "c".repeat(64))).unwrap()),
            key_proven_at_ms: Some(1_795_190_460_000),
            approved_at_ms: Some(1_795_190_520_000),
            ..row
        };
        assert_stored_json(
            &approved,
            &format!(
                r#"{{"added_at_ms":1795190400000,"approved_at_ms":1795190520000,"client":"claude_code","destination":{{"endpoint":"in-process","kind":"local"}},"enrollment_id":"agent-1","key_proven_at_ms":1795190460000,"public_key":"ed25519:{}","registered_name":"Test agent","removed_at_ms":null,"revision":3,"state":"approved"}}"#,
                "c".repeat(64)
            ),
        );
    }

    #[test]
    fn a_release_row_keeps_its_stored_json() {
        let row = ReleaseRow {
            release_id: id("release-1"),
            request_id: id("request-2"),
            subject_request_id: id("request-1"),
            agent_id: id("agent-1"),
            kind: ReleaseKind::Events,
            proof_id: id("proof-1"),
            grant_ids: vec![id("grant-1")],
            held_result_id: Some(id("held-1")),
            result_digest: None,
            released_at_ms: 1_795_190_400_000,
        };
        assert_stored_json(
            &row,
            r#"{"agent_id":"agent-1","grant_ids":["grant-1"],"held_result_id":"held-1","kind":"events","proof_id":"proof-1","release_id":"release-1","released_at_ms":1795190400000,"request_id":"request-2","result_digest":null,"subject_request_id":"request-1"}"#,
        );
        let effect = ReleaseRow {
            kind: ReleaseKind::Effect,
            grant_ids: Vec::new(),
            held_result_id: None,
            result_digest: Some(digest('a')),
            ..row
        };
        assert_stored_json(
            &effect,
            &format!(
                r#"{{"agent_id":"agent-1","grant_ids":[],"held_result_id":null,"kind":"effect","proof_id":"proof-1","release_id":"release-1","released_at_ms":1795190400000,"request_id":"request-2","result_digest":"sha256:{}","subject_request_id":"request-1"}}"#,
                "a".repeat(64)
            ),
        );
    }

    #[test]
    fn a_held_result_row_keeps_its_stored_json() {
        let row = HeldResultRow {
            held_result_id: id("held-1"),
            request_id: id("request-1"),
            agent_id: id("agent-1"),
            account_id: id("account-1"),
            kind: ReleaseKind::Availability,
            bytes: 512,
            stored_at_ms: 1_795_190_400_000,
            purge_due_at_ms: 1_795_190_700_000,
        };
        assert_stored_json(
            &row,
            r#"{"account_id":"account-1","agent_id":"agent-1","bytes":512,"held_result_id":"held-1","kind":"availability","purge_due_at_ms":1795190700000,"request_id":"request-1","stored_at_ms":1795190400000}"#,
        );
    }

    #[test]
    fn a_read_attempt_row_keeps_its_stored_json() {
        let row = ReadAttemptRow {
            request_id: id("request-1"),
            number: 1,
            authorization_id: id("authorization-1"),
            started_at_ms: 1_795_190_400_000,
        };
        assert_stored_json(
            &row,
            r#"{"authorization_id":"authorization-1","number":1,"request_id":"request-1","started_at_ms":1795190400000}"#,
        );
    }

    /// A system proof with its record, the absent members written as `null`.
    #[test]
    fn a_system_proof_row_keeps_its_stored_json() {
        let row = SystemProofRow {
            proof_id: id("proof-1"),
            action_kind: SystemActionKind::Refresh,
            account_id: id("account-1"),
            serves_request_id: None,
            action_digest: digest('b'),
            prover_kind: ProverKind::Isabelle,
            record: SystemProofRecord {
                action: SystemAction::Refresh {
                    calendar: calendar(),
                },
                outcome: ProofOutcome::Permit,
                failing_rule: None,
                fence: Fence {
                    pause_epoch: 1,
                    revocation_epoch: 2,
                    event_revision: None,
                },
                undecided_reason: None,
                check_theory_text: None,
            },
            recorded_at_ms: 1_795_190_400_000,
        };
        assert_stored_json(
            &row.record,
            r#"{"action":{"calendar":{"account_id":"account-1","calendar_id":"cal-1"},"kind":"refresh"},"check_theory_text":null,"failing_rule":null,"fence":{"event_revision":null,"pause_epoch":1,"revocation_epoch":2},"outcome":"permit","undecided_reason":null}"#,
        );
        assert_stored_json(
            &row,
            &format!(
                r#"{{"account_id":"account-1","action_digest":"sha256:{}","action_kind":"refresh","proof_id":"proof-1","prover_kind":"isabelle","record":{{"action":{{"calendar":{{"account_id":"account-1","calendar_id":"cal-1"}},"kind":"refresh"}},"check_theory_text":null,"failing_rule":null,"fence":{{"event_revision":null,"pause_epoch":1,"revocation_epoch":2}},"outcome":"permit","undecided_reason":null}},"recorded_at_ms":1795190400000,"serves_request_id":null}}"#,
                "b".repeat(64)
            ),
        );
    }

    /// An observe that found the event, with its facts, a reconcile that found none, and one that found it matching.
    #[test]
    fn an_observation_row_keeps_its_stored_json() {
        let found = ObservationRow {
            observation_id: id("obs-1"),
            request_id: id("request-1"),
            purpose: ObservationPurpose::Observe,
            proof_id: id("proof-1"),
            account_id: id("account-1"),
            calendar_id: id("cal-1"),
            event_id: "event-1".to_owned(),
            outcome: ObservationOutcome::Found,
            revision: Some("\"etag-1\"".to_owned()),
            facts: Some(observed(None)),
            matches_approved: None,
            evidence_id: Some(id("evidence-1")),
            observed_at_ms: 1_795_190_400_000,
        };
        assert_stored_json(
            &found,
            r#"{"account_id":"account-1","calendar_id":"cal-1","event_id":"event-1","evidence_id":"evidence-1","facts":{"attendees":["ann@example.com"],"calendar":{"account_id":"account-1","calendar_id":"cal-1"},"default_type":true,"event_id":"event-1","fabric_created":true,"invitation":false,"occurrence_start_ms":null,"recurring":false,"revision":"\"etag-1\"","timed":true},"matches_approved":null,"observation_id":"obs-1","observed_at_ms":1795190400000,"outcome":"found","proof_id":"proof-1","purpose":"observe","request_id":"request-1","revision":"\"etag-1\""}"#,
        );
        let absent = ObservationRow {
            observation_id: id("obs-2"),
            purpose: ObservationPurpose::Reconcile,
            outcome: ObservationOutcome::Absent,
            revision: None,
            facts: None,
            evidence_id: None,
            ..found
        };
        assert_stored_json(
            &absent,
            r#"{"account_id":"account-1","calendar_id":"cal-1","event_id":"event-1","evidence_id":null,"facts":null,"matches_approved":null,"observation_id":"obs-2","observed_at_ms":1795190400000,"outcome":"absent","proof_id":"proof-1","purpose":"reconcile","request_id":"request-1","revision":null}"#,
        );
        let matched = ObservationRow {
            observation_id: id("obs-3"),
            purpose: ObservationPurpose::Reconcile,
            outcome: ObservationOutcome::Found,
            revision: Some("\"etag-2\"".to_owned()),
            facts: None,
            matches_approved: Some(true),
            evidence_id: None,
            ..absent
        };
        assert_stored_json(
            &matched,
            r#"{"account_id":"account-1","calendar_id":"cal-1","event_id":"event-1","evidence_id":null,"facts":null,"matches_approved":true,"observation_id":"obs-3","observed_at_ms":1795190400000,"outcome":"found","proof_id":"proof-1","purpose":"reconcile","request_id":"request-1","revision":"\"etag-2\""}"#,
        );
    }

    #[test]
    fn every_revocation_state_has_its_stored_text() {
        assert_stored_texts(
            &[
                (RevocationState::NotRequested, "not_requested"),
                (RevocationState::Pending, "pending"),
                (RevocationState::Revoked, "revoked"),
                (RevocationState::NotConfirmed, "not_confirmed"),
            ],
            &RevocationState::ALL,
            RevocationState::name,
            RevocationState::of_name,
        );
    }

    /// The member names of a stored JSON object, in its order.
    fn members_of(text: &str) -> Vec<String> {
        match serde_json::from_str::<serde_json::Value>(text).unwrap() {
            serde_json::Value::Object(map) => map.keys().cloned().collect(),
            other => panic!("not an object: {other}"),
        }
    }

    /// A new provider account: no subject, no token named, every `Option` null.
    fn new_provider_account() -> ProviderAccountRow {
        ProviderAccountRow {
            account_id: id("account-1"),
            revision: 1,
            provider: "google".to_owned(),
            subject: None,
            granted_scopes: Vec::new(),
            token_ref: None,
            connect_generation: 1,
            state_before_connect: None,
            connected_at_ms: None,
            refresh_token_ends_at_ms: None,
            calendars_listed_at_ms: None,
            last_connect_problem: None,
            auth_lost: None,
            revocation: None,
            last_list_problem: None,
            missing_scope: None,
        }
    }

    const PROVIDER_ACCOUNT_NULL: &str = r#"{"account_id":"account-1","auth_lost":null,"calendars_listed_at_ms":null,"connect_generation":1,"connected_at_ms":null,"granted_scopes":[],"last_connect_problem":null,"last_list_problem":null,"missing_scope":null,"provider":"google","refresh_token_ends_at_ms":null,"revision":1,"revocation":null,"state_before_connect":null,"subject":null,"token_ref":null}"#;

    const PROVIDER_ACCOUNT_SET: &str = r#"{"account_id":"account-1","auth_lost":"grant_ended","calendars_listed_at_ms":1795190460000,"connect_generation":2,"connected_at_ms":1795190400000,"granted_scopes":["email","https://www.googleapis.com/auth/calendar.events"],"last_connect_problem":"timed_out","last_list_problem":"too_large","missing_scope":"https://www.googleapis.com/auth/calendar.events","provider":"google","refresh_token_ends_at_ms":1795795200000,"revision":3,"revocation":"pending","state_before_connect":"partial_grant","subject":"108234567890123456789","token_ref":"refresh-token-v1.account-1"}"#;

    /// Ruling R7-7, R7-22: the stored JSON of a provider account, with every `Option` null and with every one
    /// set. Its sixteen members are fixed, and none holds a token: `token_ref` is the token's name and
    /// `refresh_token_ends_at_ms` a time.
    #[test]
    fn a_provider_account_row_keeps_its_stored_json() {
        assert_stored_json(&new_provider_account(), PROVIDER_ACCOUNT_NULL);
        let set = ProviderAccountRow {
            revision: 3,
            subject: Some("108234567890123456789".to_owned()),
            granted_scopes: vec![
                "email".to_owned(),
                "https://www.googleapis.com/auth/calendar.events".to_owned(),
            ],
            token_ref: Some("refresh-token-v1.account-1".to_owned()),
            connect_generation: 2,
            state_before_connect: Some(AccountState::PartialGrant),
            connected_at_ms: Some(1_795_190_400_000),
            refresh_token_ends_at_ms: Some(1_795_795_200_000),
            calendars_listed_at_ms: Some(1_795_190_460_000),
            last_connect_problem: Some(ConnectProblem::TimedOut),
            auth_lost: Some(AuthLostCause::GrantEnded),
            revocation: Some(RevocationState::Pending),
            last_list_problem: Some(ListProblem::TooLarge),
            missing_scope: Some("https://www.googleapis.com/auth/calendar.events".to_owned()),
            ..new_provider_account()
        };
        assert_stored_json(&set, PROVIDER_ACCOUNT_SET);
        for literal in [PROVIDER_ACCOUNT_NULL, PROVIDER_ACCOUNT_SET] {
            let row: ProviderAccountRow = serde_json::from_str(literal).unwrap();
            assert_eq!(to_text(&row), literal);
            let members = members_of(literal);
            assert_eq!(
                members,
                [
                    "account_id",
                    "auth_lost",
                    "calendars_listed_at_ms",
                    "connect_generation",
                    "connected_at_ms",
                    "granted_scopes",
                    "last_connect_problem",
                    "last_list_problem",
                    "missing_scope",
                    "provider",
                    "refresh_token_ends_at_ms",
                    "revision",
                    "revocation",
                    "state_before_connect",
                    "subject",
                    "token_ref",
                ]
            );
            let tokens: Vec<&str> = members
                .iter()
                .map(String::as_str)
                .filter(|name| name.contains("token"))
                .collect();
            assert_eq!(tokens, ["refresh_token_ends_at_ms", "token_ref"]);
        }
    }

    const PROVIDER_CALENDAR: &str = r#"{"access_role":"owner","account_id":"account-1","calendar_id":"cal-1","first_seen_ms":1795190400000,"is_primary":true,"last_seen_ms":1795190460000,"listed":true,"provider_calendar_id":"owner@example.com","revision":2,"time_zone":"Europe/Berlin"}"#;

    fn provider_calendar() -> ProviderCalendarRow {
        ProviderCalendarRow {
            account_id: id("account-1"),
            calendar_id: id("cal-1"),
            provider_calendar_id: "owner@example.com".to_owned(),
            revision: 2,
            access_role: "owner".to_owned(),
            is_primary: true,
            time_zone: IanaZone::new("Europe/Berlin").unwrap(),
            listed: true,
            first_seen_ms: 1_795_190_400_000,
            last_seen_ms: 1_795_190_460_000,
        }
    }

    /// Ruling R7-8, R7-22: the stored JSON of a provider calendar and its ten members.
    #[test]
    fn a_provider_calendar_row_keeps_its_stored_json() {
        assert_stored_json(&provider_calendar(), PROVIDER_CALENDAR);
        let row: ProviderCalendarRow = serde_json::from_str(PROVIDER_CALENDAR).unwrap();
        assert_eq!(to_text(&row), PROVIDER_CALENDAR);
        assert_eq!(
            members_of(PROVIDER_CALENDAR),
            [
                "access_role",
                "account_id",
                "calendar_id",
                "first_seen_ms",
                "is_primary",
                "last_seen_ms",
                "listed",
                "provider_calendar_id",
                "revision",
                "time_zone",
            ]
        );
    }

    /// Ruling R7-10: the debug form says whether a subject is set and never prints it.
    #[test]
    fn a_provider_account_row_prints_no_subject() {
        let row = ProviderAccountRow {
            subject: Some("MARKER-SUBJECT".to_owned()),
            ..new_provider_account()
        };
        let text = format!("{row:?}");
        assert!(!text.contains("MARKER-SUBJECT"), "{text}");
        assert!(text.contains("subject_set: true"), "{text}");
        assert!(text.contains("account-1"), "{text}");
    }

    /// Ruling R7-10: the debug form never prints Google's id of a calendar.
    #[test]
    fn a_provider_calendar_row_prints_no_google_id() {
        let row = ProviderCalendarRow {
            provider_calendar_id: "MARKER-GOOGLE-ID".to_owned(),
            ..provider_calendar()
        };
        let text = format!("{row:?}");
        assert!(!text.contains("MARKER-GOOGLE-ID"), "{text}");
        assert!(text.contains("cal-1"), "{text}");
        assert!(text.contains("Europe/Berlin"), "{text}");
    }

    /// s19. 3.6: every cause keeps its stored text; serde writes the same text, and `ALL` holds each once.
    #[test]
    fn every_undecided_cause_has_its_stored_text() {
        let table = [
            (UndecidedCause::ProverStarting, "prover_starting"),
            (UndecidedCause::ProverNotRunning, "prover_not_running"),
            (UndecidedCause::NoProver, "no_prover"),
            (UndecidedCause::DeadlinePassed, "deadline_passed"),
            (UndecidedCause::CheckLimitReached, "check_limit_reached"),
            (UndecidedCause::CheckNotDecided, "check_not_decided"),
            (UndecidedCause::ReportUnusable, "report_unusable"),
            (UndecidedCause::NoRuling, "no_ruling"),
            (UndecidedCause::NoGrant, "no_grant"),
            (UndecidedCause::ReproofsSpent, "reproofs_spent"),
            (UndecidedCause::JobRefused, "job_refused"),
            (UndecidedCause::NoProvider, "no_provider"),
            (UndecidedCause::AgentPaused, "agent_paused"),
            (UndecidedCause::ReadTool, "read_tool"),
            (UndecidedCause::NoScope, "no_scope"),
            (UndecidedCause::NotStated, "not_stated"),
            (UndecidedCause::ObservationFailed, "observation_failed"),
            (UndecidedCause::ObservationTooLarge, "observation_too_large"),
            (UndecidedCause::ResultNotHeld, "result_not_held"),
            (UndecidedCause::ResultTooLarge, "result_too_large"),
            (
                UndecidedCause::ReleaseNotAuthorizable,
                "release_not_authorizable",
            ),
        ];
        assert_eq!(table.len(), UndecidedCause::ALL.len());
        for (cause, text) in table {
            assert_eq!(cause.name(), text);
            assert_eq!(UndecidedCause::of_name(text), Some(cause));
            assert_eq!(
                serde_json::to_value(cause).unwrap(),
                serde_json::json!(text)
            );
            assert!(UndecidedCause::ALL.contains(&cause));
        }
        let mut names: Vec<&str> = UndecidedCause::ALL.iter().map(|c| c.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), UndecidedCause::ALL.len());
        assert_eq!(UndecidedCause::of_name("a_cause_of_a_newer_build"), None);
    }
}
