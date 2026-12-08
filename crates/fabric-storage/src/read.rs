//! One consistent read of the store: one `ReadTx` is one view.

use fabric_desktop_contracts::agent::{Action, ResponseTarget};
use fabric_desktop_contracts::common::{CalendarRef, EventRef};
use fabric_desktop_contracts::owner::{
    Account, BuiltInProfile, CustomProfile, Grant, Preferences, PreferencesSettings, Profile,
    ProfileRows, Profiles, RecipientSet,
};
use fabric_desktop_contracts::scalar::{Count, Digest, Id, List, ProviderRef, PublicKey};
use rusqlite::OptionalExtension as _;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::key::KeyKind;
use crate::mutation::SessionEndReason;
use crate::rows::{
    AgentRow, AgentView, AttemptRow, AuthorizationRecord, AuthorizationState, CommandRow, Counters,
    EffectRow, EnrollmentRow, Fence, HeldResultRecord, HeldResultRow, Meta, Notification,
    ObservationOutcome, ObservationPurpose, ObservationRow, OpenEffect, ProofRecord, ProverKind,
    ProviderAccountRow, ProviderCalendarRow, PurgeCause, ReadAttemptRecord, ReadAttemptRow,
    ReadOutcome, ReleaseKind, ReleaseRow, Reproofs, RequestRecord, RequestRow, ResolutionCause,
    SessionRow, SystemActionKind, SystemProofRow, UndecidedCause,
};
use crate::tx::{StoreFault, invariant, meta_count, meta_value, sql_fault};

/// The table that holds a grant (G1, G3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GrantTable {
    /// `grants`: a grant made by the owner's approval of a request.
    Grants,
    /// `enrollment_grants`: the list grant of an approved or seeded agent (store version 2).
    EnrollmentGrants,
}

/// A read inside a transaction: [`crate::Store::read`] or [`crate::WriteTx::read`].
pub struct ReadTx<'a> {
    connection: &'a rusqlite::Connection,
}

/// The canonical JSON text of a stored value.
pub(crate) fn to_text<T: Serialize + ?Sized>(value: &T) -> String {
    fabric_desktop_contracts::encode(value)
}

/// A stored JSON value. The serde error is never formatted (D37).
pub(crate) fn from_text<T: DeserializeOwned>(
    text: &str,
    table: &'static str,
    column: &'static str,
) -> Result<T, StoreFault> {
    serde_json::from_str(text).map_err(|_| StoreFault::Decode { table, column })
}

/// The snake_case name serde gives a unit variant (a state, a reason, a kind).
pub(crate) fn name_of<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        _ => String::new(),
    }
}

/// A stored id.
fn id_of(text: String, table: &'static str, column: &'static str) -> Result<Id, StoreFault> {
    Id::new(text).map_err(|_| StoreFault::Decode { table, column })
}

/// A stored count, never negative.
fn count_of(value: i64, table: &'static str, column: &'static str) -> Result<u64, StoreFault> {
    u64::try_from(value).map_err(|_| StoreFault::Decode { table, column })
}

/// A stored digest.
fn digest_of(
    text: String,
    table: &'static str,
    column: &'static str,
) -> Result<Digest, StoreFault> {
    Digest::new(text).map_err(|_| StoreFault::Decode { table, column })
}

/// A stored enum text this build knows.
fn known<T>(value: Option<T>, table: &'static str, column: &'static str) -> Result<T, StoreFault> {
    value.ok_or(StoreFault::Decode { table, column })
}

/// The digest text of content, `sha256:` and 64 lowercase hex, as the contract writes a digest.
pub(crate) fn content_digest(content: &[u8]) -> String {
    use sha2::Digest as _;
    format!(
        "sha256:{}",
        fabric_desktop_contracts::digest::hex(&sha2::Sha256::digest(content))
    )
}

/// A stored provider reference.
fn provider_ref_of(
    text: String,
    table: &'static str,
    column: &'static str,
) -> Result<ProviderRef, StoreFault> {
    ProviderRef::new(text).map_err(|_| StoreFault::Decode { table, column })
}

/// The event an effect targets: `provider_event_id` for a create, otherwise the action's target,
/// `EventRef.event_id` (update, invitation, delete, a response to one event) or
/// `OccurrenceRef.instance_id` (a response to one occurrence). `None` for an action that changes
/// no event.
pub(crate) fn target_event_id(effect: &EffectRow, action: &Action) -> Option<String> {
    let event_id = match (&effect.provider_event_id, action) {
        (Some(id), _) => id.clone(),
        (None, Action::ProposeUpdate(a)) => a.event.event_id.as_str().to_owned(),
        (None, Action::ProposeInvitation(a)) => a.event.event_id.as_str().to_owned(),
        (None, Action::ProposeDelete(a)) => a.event.event_id.as_str().to_owned(),
        (None, Action::ProposeResponse(a)) => match &a.target {
            ResponseTarget::Event(event) => event.event_id.as_str().to_owned(),
            ResponseTarget::Occurrence(occurrence) => occurrence.instance_id.as_str().to_owned(),
        },
        (None, _) => return None,
    };
    Some(event_id)
}

/// A stored small count, never negative.
fn small_count_of(
    value: i64,
    table: &'static str,
    column: &'static str,
) -> Result<u32, StoreFault> {
    u32::try_from(value).map_err(|_| StoreFault::Decode { table, column })
}

const REQUEST_COLUMNS: &str = "record, action, scope, session_id, call_id, card, \
     card_expires_at_ms, approval, relied_grant_ids, reproofs_classification, \
     reproofs_fresh_permit, due_at_ms";

/// The columns of one `requests` row, before decoding.
struct RawRequest {
    record: String,
    action: String,
    scope: Option<String>,
    session_id: Option<String>,
    call_id: String,
    card: Option<String>,
    card_expires_at_ms: Option<i64>,
    approval: Option<String>,
    relied: String,
    reproofs_classification: i64,
    reproofs_fresh_permit: i64,
    due_at_ms: Option<i64>,
}

impl RawRequest {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRequest> {
        Ok(RawRequest {
            record: row.get(0)?,
            action: row.get(1)?,
            scope: row.get(2)?,
            session_id: row.get(3)?,
            call_id: row.get(4)?,
            card: row.get(5)?,
            card_expires_at_ms: row.get(6)?,
            approval: row.get(7)?,
            relied: row.get(8)?,
            reproofs_classification: row.get(9)?,
            reproofs_fresh_permit: row.get(10)?,
            due_at_ms: row.get(11)?,
        })
    }

    fn decode(self) -> Result<RequestRecord, StoreFault> {
        const T: &str = "requests";
        Ok(RequestRecord {
            row: RequestRow {
                request: from_text(&self.record, T, "record")?,
                action: from_text::<Action>(&self.action, T, "action")?,
                scope: self.scope.map(|s| from_text(&s, T, "scope")).transpose()?,
                session_id: self
                    .session_id
                    .map(|s| id_of(s, T, "session_id"))
                    .transpose()?,
                call_id: id_of(self.call_id, T, "call_id")?,
            },
            card: self.card.map(|s| from_text(&s, T, "card")).transpose()?,
            card_expires_at_ms: self.card_expires_at_ms,
            approval: self
                .approval
                .map(|s| from_text(&s, T, "approval"))
                .transpose()?,
            relied_grant_ids: from_text(&self.relied, T, "relied_grant_ids")?,
            reproofs: Reproofs {
                classification: small_count_of(
                    self.reproofs_classification,
                    T,
                    "reproofs_classification",
                )?,
                fresh_permit: small_count_of(
                    self.reproofs_fresh_permit,
                    T,
                    "reproofs_fresh_permit",
                )?,
            },
            due_at_ms: self.due_at_ms,
        })
    }
}

const SESSION_COLUMNS: &str =
    "session_id, agent_id, run_id, started_at_ms, ended_at_ms, end_reason";

type RawSession = (String, String, i64, i64, Option<i64>, Option<String>);

fn raw_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawSession> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

fn decode_session(raw: RawSession) -> Result<SessionRow, StoreFault> {
    const T: &str = "sessions";
    let (session_id, agent_id, run_id, started_at_ms, ended_at_ms, end_reason) = raw;
    let ended = match (ended_at_ms, end_reason) {
        (None, None) => None,
        (Some(at), Some(reason)) => Some((
            at,
            from_text::<SessionEndReason>(&format!("\"{reason}\""), T, "end_reason")?,
        )),
        _ => {
            return Err(StoreFault::Decode {
                table: T,
                column: "end_reason",
            });
        }
    };
    Ok(SessionRow {
        session_id: id_of(session_id, T, "session_id")?,
        agent_id: id_of(agent_id, T, "agent_id")?,
        run_id,
        started_at_ms,
        ended,
    })
}

const AUTHORIZATION_COLUMNS: &str = "record, grant_ids, attempt, run_id, fence, state";

type RawAuthorization = (String, String, i64, i64, String, String);

fn raw_authorization(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawAuthorization> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

fn decode_authorization(raw: RawAuthorization) -> Result<AuthorizationRecord, StoreFault> {
    const T: &str = "authorizations";
    let (record, grant_ids, attempt, run_id, fence, state) = raw;
    Ok(AuthorizationRecord {
        authorization: from_text(&record, T, "record")?,
        grant_ids: from_text(&grant_ids, T, "grant_ids")?,
        attempt: small_count_of(attempt, T, "attempt")?,
        run_id,
        fence: from_text::<Fence>(&fence, T, "fence")?,
        state: from_text::<AuthorizationState>(&format!("\"{state}\""), T, "state")?,
    })
}

const EFFECT_COLUMNS: &str = "effect_id, request_id, tool, account_id, calendar_id, \
     action_digest, provider_event_id, created_at_ms, attempts_started, first_attempt_at_ms";

/// The columns of one `effects` row, before decoding.
struct RawEffect {
    effect_id: String,
    request_id: String,
    tool: String,
    account_id: String,
    calendar_id: String,
    action_digest: String,
    provider_event_id: Option<String>,
    created_at_ms: i64,
    attempts_started: i64,
    first_attempt_at_ms: Option<i64>,
}

impl RawEffect {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawEffect> {
        Ok(RawEffect {
            effect_id: row.get(0)?,
            request_id: row.get(1)?,
            tool: row.get(2)?,
            account_id: row.get(3)?,
            calendar_id: row.get(4)?,
            action_digest: row.get(5)?,
            provider_event_id: row.get(6)?,
            created_at_ms: row.get(7)?,
            attempts_started: row.get(8)?,
            first_attempt_at_ms: row.get(9)?,
        })
    }

    fn decode(self) -> Result<EffectRow, StoreFault> {
        const T: &str = "effects";
        Ok(EffectRow {
            effect_id: id_of(self.effect_id, T, "effect_id")?,
            request_id: id_of(self.request_id, T, "request_id")?,
            tool: from_text(&format!("\"{}\"", self.tool), T, "tool")?,
            account_id: id_of(self.account_id, T, "account_id")?,
            calendar_id: id_of(self.calendar_id, T, "calendar_id")?,
            action_digest: fabric_desktop_contracts::scalar::Digest::new(self.action_digest)
                .map_err(|_| StoreFault::Decode {
                    table: T,
                    column: "action_digest",
                })?,
            provider_event_id: self.provider_event_id,
            created_at_ms: self.created_at_ms,
            attempts_started: small_count_of(self.attempts_started, T, "attempts_started")?,
            first_attempt_at_ms: self.first_attempt_at_ms,
        })
    }
}

const HELD_RESULT_COLUMNS: &str = "held_result_id, request_id, agent_id, account_id, kind, bytes, \
     stored_at_ms, purge_due_at_ms, purged_at_ms, purge_cause";

/// A `held_results` row as SQLite returns it.
struct RawHeldResult {
    held_result_id: String,
    request_id: String,
    agent_id: String,
    account_id: String,
    kind: String,
    bytes: i64,
    stored_at_ms: i64,
    purge_due_at_ms: i64,
    purged_at_ms: Option<i64>,
    purge_cause: Option<String>,
}

impl RawHeldResult {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawHeldResult> {
        Ok(RawHeldResult {
            held_result_id: row.get(0)?,
            request_id: row.get(1)?,
            agent_id: row.get(2)?,
            account_id: row.get(3)?,
            kind: row.get(4)?,
            bytes: row.get(5)?,
            stored_at_ms: row.get(6)?,
            purge_due_at_ms: row.get(7)?,
            purged_at_ms: row.get(8)?,
            purge_cause: row.get(9)?,
        })
    }

    fn decode(self) -> Result<HeldResultRecord, StoreFault> {
        const T: &str = "held_results";
        let purged = match (self.purged_at_ms, self.purge_cause) {
            (None, None) => None,
            (Some(at_ms), Some(cause)) => {
                Some((at_ms, known(PurgeCause::of_name(&cause), T, "purge_cause")?))
            }
            _ => {
                return Err(StoreFault::Decode {
                    table: T,
                    column: "purge_cause",
                });
            }
        };
        Ok(HeldResultRecord {
            row: HeldResultRow {
                held_result_id: id_of(self.held_result_id, T, "held_result_id")?,
                request_id: id_of(self.request_id, T, "request_id")?,
                agent_id: id_of(self.agent_id, T, "agent_id")?,
                account_id: id_of(self.account_id, T, "account_id")?,
                kind: known(ReleaseKind::of_name(&self.kind), T, "kind")?,
                bytes: count_of(self.bytes, T, "bytes")?,
                stored_at_ms: self.stored_at_ms,
                purge_due_at_ms: self.purge_due_at_ms,
            },
            purged,
        })
    }
}

const RELEASE_COLUMNS: &str = "release_id, request_id, subject_request_id, agent_id, kind, proof_id, \
     grant_ids, held_result_id, result_digest, released_at_ms";

/// A `releases` row as SQLite returns it.
struct RawRelease {
    release_id: String,
    request_id: String,
    subject_request_id: String,
    agent_id: String,
    kind: String,
    proof_id: String,
    grant_ids: String,
    held_result_id: Option<String>,
    result_digest: Option<String>,
    released_at_ms: i64,
}

impl RawRelease {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRelease> {
        Ok(RawRelease {
            release_id: row.get(0)?,
            request_id: row.get(1)?,
            subject_request_id: row.get(2)?,
            agent_id: row.get(3)?,
            kind: row.get(4)?,
            proof_id: row.get(5)?,
            grant_ids: row.get(6)?,
            held_result_id: row.get(7)?,
            result_digest: row.get(8)?,
            released_at_ms: row.get(9)?,
        })
    }

    fn decode(self) -> Result<ReleaseRow, StoreFault> {
        const T: &str = "releases";
        Ok(ReleaseRow {
            release_id: id_of(self.release_id, T, "release_id")?,
            request_id: id_of(self.request_id, T, "request_id")?,
            subject_request_id: id_of(self.subject_request_id, T, "subject_request_id")?,
            agent_id: id_of(self.agent_id, T, "agent_id")?,
            kind: known(ReleaseKind::of_name(&self.kind), T, "kind")?,
            proof_id: id_of(self.proof_id, T, "proof_id")?,
            grant_ids: from_text(&self.grant_ids, T, "grant_ids")?,
            held_result_id: self
                .held_result_id
                .map(|id| id_of(id, T, "held_result_id"))
                .transpose()?,
            result_digest: self
                .result_digest
                .map(|digest| digest_of(digest, T, "result_digest"))
                .transpose()?,
            released_at_ms: self.released_at_ms,
        })
    }
}

const SYSTEM_PROOF_COLUMNS: &str = "proof_id, action_kind, account_id, serves_request_id, \
     action_digest, prover_kind, record, recorded_at_ms";

/// A `system_proofs` row as SQLite returns it.
struct RawSystemProof {
    proof_id: String,
    action_kind: String,
    account_id: String,
    serves_request_id: Option<String>,
    action_digest: String,
    prover_kind: String,
    record: String,
    recorded_at_ms: i64,
}

impl RawSystemProof {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawSystemProof> {
        Ok(RawSystemProof {
            proof_id: row.get(0)?,
            action_kind: row.get(1)?,
            account_id: row.get(2)?,
            serves_request_id: row.get(3)?,
            action_digest: row.get(4)?,
            prover_kind: row.get(5)?,
            record: row.get(6)?,
            recorded_at_ms: row.get(7)?,
        })
    }

    fn decode(self) -> Result<SystemProofRow, StoreFault> {
        const T: &str = "system_proofs";
        Ok(SystemProofRow {
            proof_id: id_of(self.proof_id, T, "proof_id")?,
            action_kind: known(
                SystemActionKind::of_name(&self.action_kind),
                T,
                "action_kind",
            )?,
            account_id: id_of(self.account_id, T, "account_id")?,
            serves_request_id: self
                .serves_request_id
                .map(|id| id_of(id, T, "serves_request_id"))
                .transpose()?,
            action_digest: digest_of(self.action_digest, T, "action_digest")?,
            prover_kind: from_text(&format!("\"{}\"", self.prover_kind), T, "prover_kind")?,
            record: from_text(&self.record, T, "record")?,
            recorded_at_ms: self.recorded_at_ms,
        })
    }
}

const OBSERVATION_COLUMNS: &str = "observation_id, request_id, purpose, proof_id, account_id, \
     calendar_id, event_id, outcome, revision, facts, matches_approved, evidence_id, observed_at_ms";

/// An `observations` row as SQLite returns it.
struct RawObservation {
    observation_id: String,
    request_id: String,
    purpose: String,
    proof_id: String,
    account_id: String,
    calendar_id: String,
    event_id: String,
    outcome: String,
    revision: Option<String>,
    facts: Option<String>,
    matches_approved: Option<i64>,
    evidence_id: Option<String>,
    observed_at_ms: i64,
}

impl RawObservation {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawObservation> {
        Ok(RawObservation {
            observation_id: row.get(0)?,
            request_id: row.get(1)?,
            purpose: row.get(2)?,
            proof_id: row.get(3)?,
            account_id: row.get(4)?,
            calendar_id: row.get(5)?,
            event_id: row.get(6)?,
            outcome: row.get(7)?,
            revision: row.get(8)?,
            facts: row.get(9)?,
            matches_approved: row.get(10)?,
            evidence_id: row.get(11)?,
            observed_at_ms: row.get(12)?,
        })
    }

    fn decode(self) -> Result<ObservationRow, StoreFault> {
        const T: &str = "observations";
        let matches_approved = match self.matches_approved {
            None => None,
            Some(0) => Some(false),
            Some(1) => Some(true),
            Some(_) => {
                return Err(StoreFault::Decode {
                    table: T,
                    column: "matches_approved",
                });
            }
        };
        Ok(ObservationRow {
            observation_id: id_of(self.observation_id, T, "observation_id")?,
            request_id: id_of(self.request_id, T, "request_id")?,
            purpose: known(ObservationPurpose::of_name(&self.purpose), T, "purpose")?,
            proof_id: id_of(self.proof_id, T, "proof_id")?,
            account_id: id_of(self.account_id, T, "account_id")?,
            calendar_id: id_of(self.calendar_id, T, "calendar_id")?,
            event_id: self.event_id,
            outcome: known(ObservationOutcome::of_name(&self.outcome), T, "outcome")?,
            revision: self.revision,
            facts: self
                .facts
                .map(|facts| from_text(&facts, T, "facts"))
                .transpose()?,
            matches_approved,
            evidence_id: self
                .evidence_id
                .map(|id| id_of(id, T, "evidence_id"))
                .transpose()?,
            observed_at_ms: self.observed_at_ms,
        })
    }
}

impl<'a> ReadTx<'a> {
    /// A read on a connection that is inside a transaction.
    pub(crate) fn new(connection: &'a rusqlite::Connection) -> ReadTx<'a> {
        ReadTx { connection }
    }

    /// Whether the schema is at `version` or later. It reads `PRAGMA user_version` at each call and
    /// never keeps it, because replay raises `user_version` between two mutations of one
    /// connection. The gate of G1 to G9.
    pub(crate) fn schema_at_least(&self, version: u32) -> Result<bool, StoreFault> {
        Ok(crate::apply::user_version(self.connection)? >= version)
    }

    /// All rows of a query, each mapped.
    fn all<T, P: rusqlite::Params>(
        &self,
        op: &'static str,
        sql: &str,
        params: P,
        map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>, StoreFault> {
        let mut statement = self
            .connection
            .prepare_cached(sql)
            .map_err(|e| sql_fault(op, &e))?;
        let rows = statement
            .query_map(params, map)
            .map_err(|e| sql_fault(op, &e))?;
        rows.collect::<rusqlite::Result<Vec<T>>>()
            .map_err(|e| sql_fault(op, &e))
    }

    /// The one row of a query, if any.
    fn one<T, P: rusqlite::Params>(
        &self,
        op: &'static str,
        sql: &str,
        params: P,
        map: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<T>, StoreFault> {
        let mut statement = self
            .connection
            .prepare_cached(sql)
            .map_err(|e| sql_fault(op, &e))?;
        statement
            .query_row(params, map)
            .optional()
            .map_err(|e| sql_fault(op, &e))
    }

    /// The `meta` table.
    pub fn meta(&self) -> Result<Meta, StoreFault> {
        let text = |key: &'static str| -> Result<String, StoreFault> {
            meta_value(self.connection, key)?.ok_or(StoreFault::Decode {
                table: "meta",
                column: key,
            })
        };
        let key_kind = match text("key_kind")?.as_str() {
            "keychain" => KeyKind::Keychain,
            "test" => KeyKind::Test,
            _ => {
                return Err(StoreFault::Decode {
                    table: "meta",
                    column: "key_kind",
                });
            }
        };
        let schema_version = u32::try_from(meta_count(self.connection, "schema_version")?)
            .map_err(|_| StoreFault::Decode {
                table: "meta",
                column: "schema_version",
            })?;
        Ok(Meta {
            store_id: text("store_id")?,
            key_kind,
            schema_version,
            notice_sequence: meta_count(self.connection, "notice_sequence")?,
            ledger_head_seq: meta_count(self.connection, "ledger_head_seq")?,
            ledger_head_hash: meta_value(self.connection, "ledger_head_hash")?
                .unwrap_or_else(|| crate::ledger::GENESIS_HASH.to_owned()),
        })
    }

    /// The two epochs.
    pub fn counters(&self) -> Result<Counters, StoreFault> {
        let value = |name: &'static str| -> Result<u64, StoreFault> {
            let value = self
                .one(
                    "read counters",
                    "SELECT value FROM counters WHERE name = ?1",
                    [name],
                    |row| row.get::<_, i64>(0),
                )?
                .ok_or(StoreFault::Decode {
                    table: "counters",
                    column: name,
                })?;
            count_of(value, "counters", "value")
        };
        Ok(Counters {
            pause_epoch: value("pause_epoch")?,
            revocation_epoch: value("revocation_epoch")?,
        })
    }

    /// The run started and not ended, if any.
    pub fn current_run(&self) -> Result<Option<i64>, StoreFault> {
        let last = self.one(
            "read runs",
            "SELECT run_id, ended_at_ms FROM runs ORDER BY run_id DESC LIMIT 1",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
        )?;
        Ok(match last {
            Some((run_id, None)) => Some(run_id),
            _ => None,
        })
    }

    /// The largest run id ever started, if any.
    pub(crate) fn last_run(&self) -> Result<Option<i64>, StoreFault> {
        Ok(self
            .one("read runs", "SELECT max(run_id) FROM runs", [], |row| {
                row.get::<_, Option<i64>>(0)
            })?
            .flatten())
    }

    /// The `committed_at_ms` of the ledger's last row.
    pub fn last_committed_ms(&self) -> Result<Option<i64>, StoreFault> {
        self.one(
            "read ledger",
            "SELECT committed_at_ms FROM ledger ORDER BY seq DESC LIMIT 1",
            [],
            |row| row.get::<_, i64>(0),
        )
    }

    /// The cause stated on the request's last committed move to `undecided`, read from the ledger
    /// rows correlated to the request (the index `ledger_correlation`); SQLite parses each row's
    /// payload and returns one text. A move this transaction has not committed yet is not seen. An
    /// unknown text, another JSON type, or no member is `None`, never a fault.
    ///
    /// # Errors
    ///
    /// A fault of the store, such as a payload that is not JSON.
    pub fn undecided_cause_of(
        &self,
        request_id: &Id,
    ) -> Result<Option<UndecidedCause>, StoreFault> {
        Ok(self
            .one(
                "read ledger",
                "SELECT CASE WHEN json_type(m.value, '$.undecided_cause') = 'text' \
                 THEN json_extract(m.value, '$.undecided_cause') END \
                 FROM ledger AS l, json_each(l.payload, '$.mutations') AS m \
                 WHERE l.correlation_id = ?1 \
                 AND json_extract(m.value, '$.op') = 'request_moved' \
                 AND json_extract(m.value, '$.request_id') = ?1 \
                 AND json_extract(m.value, '$.status.state') = 'undecided' \
                 ORDER BY l.seq DESC, m.key DESC LIMIT 1",
                [request_id.as_str()],
                |row| row.get::<_, Option<String>>(0),
            )?
            .flatten()
            .and_then(|text| UndecidedCause::of_name(&text)))
    }

    /// Built-ins + latest custom versions.
    pub fn profiles(&self) -> Result<Profiles, StoreFault> {
        let (active_profile_id, _, revision) = self.profile_state()?;
        let mut items: Vec<Profile> = BuiltInProfile::ALL
            .into_iter()
            .map(Profile::BuiltIn)
            .collect();
        let custom = self.all(
            "read profiles",
            "SELECT v.record FROM profile_versions v \
             WHERE v.version = (SELECT max(w.version) FROM profile_versions w \
                                WHERE w.profile_id = v.profile_id) \
             ORDER BY (SELECT min(w.created_at_ms) FROM profile_versions w \
                       WHERE w.profile_id = v.profile_id), v.profile_id",
            [],
            |row| row.get::<_, String>(0),
        )?;
        for record in custom {
            items.push(Profile::Custom(from_text(
                &record,
                "profile_versions",
                "record",
            )?));
        }
        Ok(Profiles {
            revision: Count::new(revision).map_err(|_| StoreFault::Decode {
                table: "profile_state",
                column: "revision",
            })?,
            active_profile_id,
            items: List::new(items).map_err(|_| StoreFault::Decode {
                table: "profile_versions",
                column: "record",
            })?,
        })
    }

    /// The `profile_state` row: active id, version and the profiles revision.
    fn profile_state(&self) -> Result<(Id, u64, u64), StoreFault> {
        const T: &str = "profile_state";
        let (id, version, revision) = self
            .one(
                "read profile state",
                "SELECT active_profile_id, active_version, revision FROM profile_state WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )?
            .ok_or(StoreFault::Decode {
                table: T,
                column: "id",
            })?;
        Ok((
            id_of(id, T, "active_profile_id")?,
            count_of(version, T, "active_version")?,
            count_of(revision, T, "revision")?,
        ))
    }

    /// The active profile's id, version and rows.
    pub fn active_profile(&self) -> Result<(Id, u64, ProfileRows), StoreFault> {
        let (id, version, _) = self.profile_state()?;
        if let Some(built_in) = BuiltInProfile::ALL
            .into_iter()
            .find(|b| b.profile_id() == id.as_str())
        {
            return Ok((id, version, built_in.rows()));
        }
        let record = self
            .one(
                "read profiles",
                "SELECT record FROM profile_versions WHERE profile_id = ?1 AND version = ?2",
                rusqlite::params![id.as_str(), i64::try_from(version).unwrap_or(i64::MAX)],
                |row| row.get::<_, String>(0),
            )?
            .ok_or(invariant("the active profile does not exist"))?;
        let profile: CustomProfile = from_text(&record, "profile_versions", "record")?;
        Ok((id, version, profile.rows))
    }

    /// Latest version.
    pub fn custom_profile(&self, profile_id: &Id) -> Result<Option<CustomProfile>, StoreFault> {
        self.one(
            "read profiles",
            "SELECT record FROM profile_versions WHERE profile_id = ?1 \
             ORDER BY version DESC LIMIT 1",
            [profile_id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "profile_versions", "record"))
        .transpose()
    }

    /// The owner's preferences.
    pub fn preferences(&self) -> Result<Preferences, StoreFault> {
        const T: &str = "preferences";
        let (revision, settings) = self
            .one(
                "read preferences",
                "SELECT revision, settings FROM preferences WHERE id = 1",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )?
            .ok_or(StoreFault::Decode {
                table: T,
                column: "id",
            })?;
        Ok(Preferences {
            revision: Count::new(count_of(revision, T, "revision")?).map_err(|_| {
                StoreFault::Decode {
                    table: T,
                    column: "revision",
                }
            })?,
            settings: from_text::<PreferencesSettings>(&settings, T, "settings")?,
        })
    }

    /// Current, not deleted.
    pub fn recipient_sets(&self) -> Result<Vec<RecipientSet>, StoreFault> {
        self.all(
            "read recipient sets",
            "SELECT v.record FROM recipient_sets s JOIN recipient_set_versions v \
             ON v.recipient_set_id = s.recipient_set_id AND v.revision = s.revision \
             WHERE s.deleted_at_ms IS NULL ORDER BY s.recipient_set_id",
            [],
            |row| row.get::<_, String>(0),
        )?
        .iter()
        .map(|record| from_text(record, "recipient_set_versions", "record"))
        .collect()
    }

    /// The current version of one recipient set, unless deleted.
    pub fn recipient_set(&self, id: &Id) -> Result<Option<RecipientSet>, StoreFault> {
        self.one(
            "read recipient sets",
            "SELECT v.record FROM recipient_sets s JOIN recipient_set_versions v \
             ON v.recipient_set_id = s.recipient_set_id AND v.revision = s.revision \
             WHERE s.recipient_set_id = ?1 AND s.deleted_at_ms IS NULL",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "recipient_set_versions", "record"))
        .transpose()
    }

    /// Every account.
    pub fn accounts(&self) -> Result<Vec<Account>, StoreFault> {
        self.all(
            "read accounts",
            "SELECT record FROM accounts ORDER BY account_id",
            [],
            |row| row.get::<_, String>(0),
        )?
        .iter()
        .map(|record| from_text(record, "accounts", "record"))
        .collect()
    }

    /// One account.
    pub fn account(&self, id: &Id) -> Result<Option<Account>, StoreFault> {
        self.one(
            "read accounts",
            "SELECT record FROM accounts WHERE account_id = ?1",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "accounts", "record"))
        .transpose()
    }

    /// Every agent.
    pub fn agents(&self) -> Result<Vec<AgentRow>, StoreFault> {
        self.all(
            "read agents",
            "SELECT record FROM agents ORDER BY enrolled_at_ms, agent_id",
            [],
            |row| row.get::<_, String>(0),
        )?
        .iter()
        .map(|record| from_text(record, "agents", "record"))
        .collect()
    }

    /// One agent.
    pub fn agent(&self, id: &Id) -> Result<Option<AgentRow>, StoreFault> {
        self.one(
            "read agents",
            "SELECT record FROM agents WHERE agent_id = ?1",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "agents", "record"))
        .transpose()
    }

    /// One enrollment (store version 2).
    pub fn enrollment(&self, id: &Id) -> Result<Option<EnrollmentRow>, StoreFault> {
        self.one(
            "read enrollments",
            "SELECT record FROM enrollments WHERE enrollment_id = ?1",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "enrollments", "record"))
        .transpose()
    }

    /// The enrollment that holds `key`, removed ones included (store version 2).
    pub fn enrollment_by_key(&self, key: &PublicKey) -> Result<Option<EnrollmentRow>, StoreFault> {
        self.one(
            "read enrollments",
            "SELECT record FROM enrollments WHERE public_key = ?1",
            [key.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "enrollments", "record"))
        .transpose()
    }

    /// Every agent: pending, approved and removed enrollments with their agents rows, and seeded
    /// agents, which have no enrollment. Ordered by the time the agent was added (`enrolled_at_ms`
    /// for a seeded agent), then by id (store version 2).
    pub fn agent_views(&self) -> Result<Vec<AgentView>, StoreFault> {
        self.all(
            "read agent views",
            "SELECT e.added_at_ms, e.enrollment_id, e.record, a.record FROM enrollments e \
             LEFT JOIN agents a ON a.agent_id = e.enrollment_id \
             UNION ALL SELECT a.enrolled_at_ms, a.agent_id, NULL, a.record FROM agents a \
             WHERE NOT EXISTS (SELECT 1 FROM enrollments e WHERE e.enrollment_id = a.agent_id) \
             ORDER BY 1, 2",
            [],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )?
        .into_iter()
        .map(|(enrollment, agent)| agent_view_of(enrollment, agent))
        .collect()
    }

    /// Both rows of one agent; `None` when it has neither (store version 2).
    pub fn agent_view(&self, id: &Id) -> Result<Option<AgentView>, StoreFault> {
        let enrollment = self.enrollment(id)?;
        let agent = self.agent(id)?;
        if enrollment.is_none() && agent.is_none() {
            return Ok(None);
        }
        Ok(Some(AgentView { enrollment, agent }))
    }

    /// The Google side of one account; `None` for an account that is not a Google account (store version 3).
    pub fn provider_account(&self, id: &Id) -> Result<Option<ProviderAccountRow>, StoreFault> {
        self.one(
            "read provider accounts",
            "SELECT record FROM provider_accounts WHERE account_id = ?1",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "provider_accounts", "record"))
        .transpose()
    }

    /// The Google side of every Google account, in account id order (store version 3).
    pub fn provider_accounts(&self) -> Result<Vec<ProviderAccountRow>, StoreFault> {
        self.all(
            "read provider accounts",
            "SELECT record FROM provider_accounts ORDER BY account_id",
            [],
            |row| row.get::<_, String>(0),
        )?
        .iter()
        .map(|record| from_text(record, "provider_accounts", "record"))
        .collect()
    }

    /// The Google account whose subject is `subject`, if any (store version 3).
    pub fn provider_account_by_subject(
        &self,
        subject: &str,
    ) -> Result<Option<ProviderAccountRow>, StoreFault> {
        self.one(
            "read provider accounts",
            "SELECT record FROM provider_accounts WHERE subject = ?1",
            [subject],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "provider_accounts", "record"))
        .transpose()
    }

    /// Every calendar of a Google account, listed or not, in calendar id order (store version 3).
    pub fn provider_calendars(
        &self,
        account_id: &Id,
    ) -> Result<Vec<ProviderCalendarRow>, StoreFault> {
        self.all(
            "read provider calendars",
            "SELECT record FROM provider_calendars WHERE account_id = ?1 ORDER BY calendar_id",
            [account_id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .iter()
        .map(|record| from_text(record, "provider_calendars", "record"))
        .collect()
    }

    /// One calendar of a Google account by its key, whatever `listed` says (store version 3).
    pub fn provider_calendar(
        &self,
        calendar: &CalendarRef,
    ) -> Result<Option<ProviderCalendarRow>, StoreFault> {
        self.one(
            "read provider calendars",
            "SELECT record FROM provider_calendars WHERE account_id = ?1 AND calendar_id = ?2",
            [calendar.account_id.as_str(), calendar.calendar_id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "provider_calendars", "record"))
        .transpose()
    }

    /// One session, live or ended.
    pub fn session(&self, id: &Id) -> Result<Option<SessionRow>, StoreFault> {
        self.one(
            "read sessions",
            &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE session_id = ?1"),
            [id.as_str()],
            raw_session,
        )?
        .map(decode_session)
        .transpose()
    }

    /// The agent's session that has not ended, if any.
    pub fn live_session(&self, agent_id: &Id) -> Result<Option<SessionRow>, StoreFault> {
        self.one(
            "read sessions",
            &format!(
                "SELECT {SESSION_COLUMNS} FROM sessions \
                 WHERE agent_id = ?1 AND ended_at_ms IS NULL"
            ),
            [agent_id.as_str()],
            raw_session,
        )?
        .map(decode_session)
        .transpose()
    }

    /// Every session that has not ended.
    pub fn live_sessions(&self) -> Result<Vec<SessionRow>, StoreFault> {
        self.all(
            "read sessions",
            &format!(
                "SELECT {SESSION_COLUMNS} FROM sessions WHERE ended_at_ms IS NULL \
                 ORDER BY started_at_ms, session_id"
            ),
            [],
            raw_session,
        )?
        .into_iter()
        .map(decode_session)
        .collect()
    }

    /// One request.
    pub fn request(&self, id: &Id) -> Result<Option<RequestRecord>, StoreFault> {
        self.one(
            "read requests",
            &format!("SELECT {REQUEST_COLUMNS} FROM requests WHERE request_id = ?1"),
            [id.as_str()],
            RawRequest::from_row,
        )?
        .map(RawRequest::decode)
        .transpose()
    }

    /// The request an agent's call created, if any.
    pub fn request_by_call(
        &self,
        agent_id: &Id,
        call_id: &Id,
    ) -> Result<Option<RequestRecord>, StoreFault> {
        self.one(
            "read requests",
            &format!("SELECT {REQUEST_COLUMNS} FROM requests WHERE agent_id = ?1 AND call_id = ?2"),
            [agent_id.as_str(), call_id.as_str()],
            RawRequest::from_row,
        )?
        .map(RawRequest::decode)
        .transpose()
    }

    /// Every request not in a terminal state.
    pub fn open_requests(&self) -> Result<Vec<RequestRecord>, StoreFault> {
        self.all(
            "read requests",
            &format!(
                "SELECT {REQUEST_COLUMNS} FROM requests WHERE terminal = 0 \
                 ORDER BY received_at_ms, request_id"
            ),
            [],
            RawRequest::from_row,
        )?
        .into_iter()
        .map(RawRequest::decode)
        .collect()
    }

    /// Requests due at or before `until_ms`, earliest first, at most `limit`.
    pub fn due_requests(
        &self,
        until_ms: i64,
        limit: usize,
    ) -> Result<Vec<RequestRecord>, StoreFault> {
        self.all(
            "read requests",
            &format!(
                "SELECT {REQUEST_COLUMNS} FROM requests \
                 WHERE due_at_ms IS NOT NULL AND due_at_ms <= ?1 \
                 ORDER BY due_at_ms, received_at_ms, request_id LIMIT ?2"
            ),
            rusqlite::params![until_ms, i64::try_from(limit).unwrap_or(i64::MAX)],
            RawRequest::from_row,
        )?
        .into_iter()
        .map(RawRequest::decode)
        .collect()
    }

    /// Open requests, of one agent or of all.
    pub fn count_open(&self, agent_id: Option<&Id>) -> Result<u64, StoreFault> {
        let count = match agent_id {
            Some(agent_id) => self.one(
                "count requests",
                "SELECT count(*) FROM requests WHERE terminal = 0 AND agent_id = ?1",
                [agent_id.as_str()],
                |row| row.get::<_, i64>(0),
            )?,
            None => self.one(
                "count requests",
                "SELECT count(*) FROM requests WHERE terminal = 0",
                [],
                |row| row.get::<_, i64>(0),
            )?,
        };
        count_of(count.unwrap_or(0), "requests", "terminal")
    }

    /// Open approval cards of one agent.
    pub fn count_cards(&self, agent_id: &Id) -> Result<u64, StoreFault> {
        let count = self.one(
            "count requests",
            "SELECT count(*) FROM requests WHERE state = 'pending_approval' AND agent_id = ?1",
            [agent_id.as_str()],
            |row| row.get::<_, i64>(0),
        )?;
        count_of(count.unwrap_or(0), "requests", "state")
    }

    /// Ascending.
    pub fn received_since(&self, agent_id: &Id, since_ms: i64) -> Result<Vec<i64>, StoreFault> {
        self.all(
            "read requests",
            "SELECT received_at_ms FROM requests WHERE agent_id = ?1 AND received_at_ms >= ?2 \
             ORDER BY received_at_ms",
            rusqlite::params![agent_id.as_str(), since_ms],
            |row| row.get::<_, i64>(0),
        )
    }

    /// One grant, of either table at store version 2 (G1).
    pub fn grant(&self, id: &Id) -> Result<Option<Grant>, StoreFault> {
        Ok(self.grant_in(id)?.map(|(grant, _)| grant))
    }

    /// One grant and the table that holds it. At store version 2 a grant that `grants` does not
    /// hold is looked up in `enrollment_grants` (G1); I24 keeps an id out of one of them.
    pub(crate) fn grant_in(&self, id: &Id) -> Result<Option<(Grant, GrantTable)>, StoreFault> {
        let record = self.one(
            "read grants",
            "SELECT record FROM grants WHERE grant_id = ?1",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )?;
        if let Some(record) = record {
            return Ok(Some((
                from_text(&record, "grants", "record")?,
                GrantTable::Grants,
            )));
        }
        if !self.schema_at_least(2)? {
            return Ok(None);
        }
        self.one(
            "read enrollment grants",
            "SELECT record FROM enrollment_grants WHERE grant_id = ?1",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| {
            Ok((
                from_text(&record, "enrollment_grants", "record")?,
                GrantTable::EnrollmentGrants,
            ))
        })
        .transpose()
    }

    /// The agent that owns a grant, if the grant exists; of either table at store version 2 (G2).
    pub(crate) fn grant_agent(&self, id: &Id) -> Result<Option<String>, StoreFault> {
        let agent = self.one(
            "read grants",
            "SELECT agent_id FROM grants WHERE grant_id = ?1",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )?;
        if agent.is_some() || !self.schema_at_least(2)? {
            return Ok(agent);
        }
        self.one(
            "read enrollment grants",
            "SELECT agent_id FROM enrollment_grants WHERE grant_id = ?1",
            [id.as_str()],
            |row| row.get::<_, String>(0),
        )
    }

    /// Every grant not ended: `grants` in insertion order, then at store version 2
    /// `enrollment_grants` in insertion order (G6).
    pub fn live_grants(&self) -> Result<Vec<Grant>, StoreFault> {
        self.grants_where(
            "SELECT record FROM grants WHERE ended_at_ms IS NULL ORDER BY rowid",
            "SELECT record FROM enrollment_grants WHERE ended_at_ms IS NULL ORDER BY rowid",
            rusqlite::params![],
        )
    }

    /// Live and ended: `grants` in insertion order, then at store version 2 `enrollment_grants`
    /// in insertion order (G6).
    pub fn grants_of_agent(&self, agent_id: &Id) -> Result<Vec<Grant>, StoreFault> {
        self.grants_where(
            "SELECT record FROM grants WHERE agent_id = ?1 ORDER BY rowid",
            "SELECT record FROM enrollment_grants WHERE agent_id = ?1 ORDER BY rowid",
            [agent_id.as_str()],
        )
    }

    /// The grants a query of `grants` finds, followed at store version 2 by those the same query
    /// of `enrollment_grants` finds.
    fn grants_where<P: rusqlite::Params + Copy>(
        &self,
        of_grants: &str,
        of_enrollment_grants: &str,
        params: P,
    ) -> Result<Vec<Grant>, StoreFault> {
        let mut grants = self
            .all("read grants", of_grants, params, |row| {
                row.get::<_, String>(0)
            })?
            .iter()
            .map(|record| from_text(record, "grants", "record"))
            .collect::<Result<Vec<Grant>, StoreFault>>()?;
        if self.schema_at_least(2)? {
            for record in self.all(
                "read enrollment grants",
                of_enrollment_grants,
                params,
                |row| row.get::<_, String>(0),
            )? {
                grants.push(from_text(&record, "enrollment_grants", "record")?);
            }
        }
        Ok(grants)
    }

    /// Newest row, any kind.
    pub fn proof(&self, proof_id: &Id) -> Result<Option<ProofRecord>, StoreFault> {
        self.one(
            "read proofs",
            "SELECT record FROM proof_reports WHERE proof_id = ?1 ORDER BY proof_row DESC LIMIT 1",
            [proof_id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "proof_reports", "record"))
        .transpose()
    }

    /// Distinct ids of the request's reports of that kind, newest first, at most `limit`.
    pub fn proof_ids_of(
        &self,
        request_id: &Id,
        kind: ProverKind,
        limit: usize,
    ) -> Result<Vec<Id>, StoreFault> {
        self.all(
            "read proofs",
            "SELECT proof_id FROM proof_reports WHERE request_id = ?1 AND prover_kind = ?2 \
             GROUP BY proof_id ORDER BY max(proof_row) DESC LIMIT ?3",
            rusqlite::params![
                request_id.as_str(),
                name_of(&kind),
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            |row| row.get::<_, String>(0),
        )?
        .into_iter()
        .map(|id| id_of(id, "proof_reports", "proof_id"))
        .collect()
    }

    /// One authorization.
    pub fn authorization(&self, id: &Id) -> Result<Option<AuthorizationRecord>, StoreFault> {
        self.one(
            "read authorizations",
            &format!(
                "SELECT {AUTHORIZATION_COLUMNS} FROM authorizations WHERE authorization_id = ?1"
            ),
            [id.as_str()],
            raw_authorization,
        )?
        .map(decode_authorization)
        .transpose()
    }

    /// The request's newest authorization.
    pub fn latest_authorization_of(
        &self,
        request_id: &Id,
    ) -> Result<Option<AuthorizationRecord>, StoreFault> {
        self.one(
            "read authorizations",
            &format!(
                "SELECT {AUTHORIZATION_COLUMNS} FROM authorizations WHERE request_id = ?1 \
                 ORDER BY issued_at_ms DESC, rowid DESC LIMIT 1"
            ),
            [request_id.as_str()],
            raw_authorization,
        )?
        .map(decode_authorization)
        .transpose()
    }

    /// Every authorization issued and neither consumed nor voided.
    pub fn issued_authorizations(&self) -> Result<Vec<AuthorizationRecord>, StoreFault> {
        self.all(
            "read authorizations",
            &format!(
                "SELECT {AUTHORIZATION_COLUMNS} FROM authorizations WHERE state = 'issued' \
                 ORDER BY issued_at_ms, rowid"
            ),
            [],
            raw_authorization,
        )?
        .into_iter()
        .map(decode_authorization)
        .collect()
    }

    /// The request's effect, if reserved.
    pub fn effect_of(&self, request_id: &Id) -> Result<Option<EffectRow>, StoreFault> {
        self.one(
            "read effects",
            &format!("SELECT {EFFECT_COLUMNS} FROM effects WHERE request_id = ?1"),
            [request_id.as_str()],
            RawEffect::from_row,
        )?
        .map(RawEffect::decode)
        .transpose()
    }

    /// One effect.
    pub(crate) fn effect(&self, effect_id: &Id) -> Result<Option<EffectRow>, StoreFault> {
        self.one(
            "read effects",
            &format!("SELECT {EFFECT_COLUMNS} FROM effects WHERE effect_id = ?1"),
            [effect_id.as_str()],
            RawEffect::from_row,
        )?
        .map(RawEffect::decode)
        .transpose()
    }

    /// Effects whose request is `dispatching`, `outcome_unknown` or `reconciling`, each with its target event
    /// (`TrustedFacts.pending_effects`).
    pub fn open_effects(&self) -> Result<Vec<OpenEffect>, StoreFault> {
        let columns = EFFECT_COLUMNS
            .split(", ")
            .map(|c| format!("e.{c}"))
            .collect::<Vec<_>>()
            .join(", ");
        let rows = self.all(
            "read effects",
            &format!(
                "SELECT {columns}, r.action FROM effects e JOIN requests r \
                 ON r.request_id = e.request_id \
                 WHERE r.state IN ('dispatching', 'outcome_unknown', 'reconciling') \
                 ORDER BY e.created_at_ms, e.effect_id"
            ),
            [],
            |row| Ok((RawEffect::from_row(row)?, row.get::<_, String>(10)?)),
        )?;
        let mut effects = Vec::with_capacity(rows.len());
        for (raw, action) in rows {
            let effect = raw.decode()?;
            let action: Action = from_text(&action, "requests", "action")?;
            let event_id = target_event_id(&effect, &action)
                .ok_or(invariant("an open effect names no event"))?;
            effects.push(OpenEffect { effect, event_id });
        }
        Ok(effects)
    }

    /// The event an effect recorded and whether its attendees were notified; `None` before any
    /// `EffectEventRecorded`, when `notification` is NULL (store version 2). It reads its own
    /// columns, never `EFFECT_COLUMNS` (R3).
    pub fn effect_event(
        &self,
        effect_id: &Id,
    ) -> Result<Option<(Option<EventRef>, Notification)>, StoreFault> {
        const T: &str = "effects";
        let Some((event_id, revision, notification)) = self.one(
            "read effects",
            "SELECT event_id_after, revision_after, notification FROM effects \
             WHERE effect_id = ?1",
            [effect_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )?
        else {
            return Ok(None);
        };
        let Some(notification) = notification else {
            return Ok(None);
        };
        let notification = known(Notification::of_name(&notification), T, "notification")?;
        let event = match (event_id, revision) {
            (None, None) => None,
            (Some(event_id), Some(revision)) => Some(EventRef {
                event_id: provider_ref_of(event_id, T, "event_id_after")?,
                revision: provider_ref_of(revision, T, "revision_after")?,
            }),
            _ => {
                return Err(StoreFault::Decode {
                    table: T,
                    column: "revision_after",
                });
            }
        };
        Ok(Some((event, notification)))
    }

    /// The evidence row a V23 attempt of the effect named (`effects.evidence_id_after`, B.14);
    /// `None` when the effect has no row or none (store version 2).
    pub fn effect_evidence(&self, effect_id: &Id) -> Result<Option<Id>, StoreFault> {
        self.one(
            "read effects",
            "SELECT evidence_id_after FROM effects WHERE effect_id = ?1",
            [effect_id.as_str()],
            |row| row.get::<_, Option<String>>(0),
        )?
        .flatten()
        .map(|id| id_of(id, "effects", "evidence_id_after"))
        .transpose()
    }

    /// Why the request's change needs the owner's resolution (`effects.resolution_cause`, D.7.6);
    /// `None` when it has no effect or no cause (store version 2).
    pub fn resolution_cause(&self, request_id: &Id) -> Result<Option<ResolutionCause>, StoreFault> {
        self.one(
            "read effects",
            "SELECT resolution_cause FROM effects WHERE request_id = ?1",
            [request_id.as_str()],
            |row| row.get::<_, Option<String>>(0),
        )?
        .flatten()
        .map(|cause| {
            known(
                ResolutionCause::of_name(&cause),
                "effects",
                "resolution_cause",
            )
        })
        .transpose()
    }

    /// The request whose create reserved `event_id` in the calendar, if any. It reads version 1
    /// columns only (index `effects_provider_event`).
    pub fn created_event(
        &self,
        calendar: &CalendarRef,
        event_id: &str,
    ) -> Result<Option<Id>, StoreFault> {
        self.one(
            "read effects",
            "SELECT request_id FROM effects WHERE account_id = ?1 AND calendar_id = ?2 \
             AND provider_event_id = ?3",
            rusqlite::params![
                calendar.account_id.as_str(),
                calendar.calendar_id.as_str(),
                event_id
            ],
            |row| row.get::<_, String>(0),
        )?
        .map(|id| id_of(id, "effects", "request_id"))
        .transpose()
    }

    /// Every event id reserved in the calendar with its request, in event id order. It reads
    /// version 1 columns only.
    pub fn created_events(&self, calendar: &CalendarRef) -> Result<Vec<(String, Id)>, StoreFault> {
        self.all(
            "read effects",
            "SELECT provider_event_id, request_id FROM effects WHERE account_id = ?1 \
             AND calendar_id = ?2 AND provider_event_id IS NOT NULL ORDER BY provider_event_id",
            [calendar.account_id.as_str(), calendar.calendar_id.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .into_iter()
        .map(|(event_id, request_id)| Ok((event_id, id_of(request_id, "effects", "request_id")?)))
        .collect()
    }

    /// The effect's attempts, in order.
    pub fn attempts(&self, effect_id: &Id) -> Result<Vec<AttemptRow>, StoreFault> {
        const T: &str = "attempts";
        self.all(
            "read attempts",
            "SELECT effect_id, authorization_id, record FROM attempts WHERE effect_id = ?1 \
             ORDER BY number",
            [effect_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?
        .into_iter()
        .map(|(effect_id, authorization_id, record)| {
            Ok(AttemptRow {
                effect_id: id_of(effect_id, T, "effect_id")?,
                authorization_id: id_of(authorization_id, T, "authorization_id")?,
                attempt: from_text(&record, T, "record")?,
            })
        })
        .collect()
    }

    /// The stored answer of one owner command.
    pub fn command(&self, command_id: &Id) -> Result<Option<CommandRow>, StoreFault> {
        const T: &str = "commands";
        self.one(
            "read commands",
            "SELECT command_id, method, digest, answer FROM commands WHERE command_id = ?1",
            [command_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?
        .map(|(command_id, method, digest, answer)| {
            Ok(CommandRow {
                command_id: id_of(command_id, T, "command_id")?,
                method,
                digest: fabric_desktop_contracts::scalar::Digest::new(digest).map_err(|_| {
                    StoreFault::Decode {
                        table: T,
                        column: "digest",
                    }
                })?,
                answer,
            })
        })
        .transpose()
    }

    /// The newest `proof_reports` row of a request, any kind.
    pub(crate) fn latest_proof_of(
        &self,
        request_id: &Id,
    ) -> Result<Option<ProofRecord>, StoreFault> {
        self.one(
            "read proofs",
            "SELECT record FROM proof_reports WHERE request_id = ?1 \
             ORDER BY proof_row DESC LIMIT 1",
            [request_id.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|record| from_text(&record, "proof_reports", "record"))
        .transpose()
    }

    /// The release a request made, by the releasing request's id (store version 2).
    pub fn release_of(&self, request_id: &Id) -> Result<Option<ReleaseRow>, StoreFault> {
        self.one(
            "read releases",
            &format!("SELECT {RELEASE_COLUMNS} FROM releases WHERE request_id = ?1"),
            [request_id.as_str()],
            RawRelease::from_row,
        )?
        .map(RawRelease::decode)
        .transpose()
    }

    /// The newest `limit` releases of a request's result, newest first (store version 2).
    pub fn releases_of_subject(
        &self,
        subject_request_id: &Id,
        limit: usize,
    ) -> Result<Vec<ReleaseRow>, StoreFault> {
        self.all(
            "read releases",
            &format!(
                "SELECT {RELEASE_COLUMNS} FROM releases WHERE subject_request_id = ?1 \
                 ORDER BY released_at_ms DESC, rowid DESC LIMIT ?2"
            ),
            rusqlite::params![
                subject_request_id.as_str(),
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            RawRelease::from_row,
        )?
        .into_iter()
        .map(RawRelease::decode)
        .collect()
    }

    /// The held result of a read request, purged or not (store version 2).
    pub fn held_result_of(&self, request_id: &Id) -> Result<Option<HeldResultRecord>, StoreFault> {
        self.one(
            "read held results",
            &format!("SELECT {HELD_RESULT_COLUMNS} FROM held_results WHERE request_id = ?1"),
            [request_id.as_str()],
            RawHeldResult::from_row,
        )?
        .map(RawHeldResult::decode)
        .transpose()
    }

    /// One held result, by its id.
    pub(crate) fn held_result(
        &self,
        held_result_id: &Id,
    ) -> Result<Option<HeldResultRecord>, StoreFault> {
        self.one(
            "read held results",
            &format!("SELECT {HELD_RESULT_COLUMNS} FROM held_results WHERE held_result_id = ?1"),
            [held_result_id.as_str()],
            RawHeldResult::from_row,
        )?
        .map(RawHeldResult::decode)
        .transpose()
    }

    /// The unpurged held results that match `filter`, in the order they were stored.
    fn unpurged<P: rusqlite::Params>(
        &self,
        filter: &str,
        params: P,
    ) -> Result<Vec<HeldResultRow>, StoreFault> {
        self.all(
            "read held results",
            &format!(
                "SELECT {HELD_RESULT_COLUMNS} FROM held_results WHERE purged_at_ms IS NULL \
                 AND {filter} ORDER BY stored_at_ms, held_result_id"
            ),
            params,
            RawHeldResult::from_row,
        )?
        .into_iter()
        .map(|raw| raw.decode().map(|record| record.row))
        .collect()
    }

    /// The unpurged held results of an account, in the order they were stored (store version 2).
    pub fn unpurged_held_results_of_account(
        &self,
        account_id: &Id,
    ) -> Result<Vec<HeldResultRow>, StoreFault> {
        self.unpurged("account_id = ?1", [account_id.as_str()])
    }

    /// The unpurged held results of an agent, in the order they were stored (store version 2).
    pub fn unpurged_held_results_of_agent(
        &self,
        agent_id: &Id,
    ) -> Result<Vec<HeldResultRow>, StoreFault> {
        self.unpurged("agent_id = ?1", [agent_id.as_str()])
    }

    /// The earliest `purge_due_at_ms` of an unpurged held result (store version 2).
    pub fn next_purge_due_ms(&self) -> Result<Option<i64>, StoreFault> {
        Ok(self
            .one(
                "read held results",
                "SELECT min(purge_due_at_ms) FROM held_results WHERE purged_at_ms IS NULL",
                [],
                |row| row.get::<_, Option<i64>>(0),
            )?
            .flatten())
    }

    /// The unpurged held results due at `now_ms`, earliest first (store version 2).
    pub fn due_purges(&self, now_ms: i64) -> Result<Vec<HeldResultRow>, StoreFault> {
        self.all(
            "read held results",
            &format!(
                "SELECT {HELD_RESULT_COLUMNS} FROM held_results WHERE purged_at_ms IS NULL \
                 AND purge_due_at_ms <= ?1 ORDER BY purge_due_at_ms, held_result_id"
            ),
            [now_ms],
            RawHeldResult::from_row,
        )?
        .into_iter()
        .map(|raw| raw.decode().map(|record| record.row))
        .collect()
    }

    /// The content of a held result, or `None` when it has none or its digest does not match
    /// (fail closed; store version 2).
    pub fn held_payload(&self, held_result_id: &Id) -> Result<Option<Vec<u8>>, StoreFault> {
        Ok(self
            .one(
                "read held payloads",
                "SELECT digest, content FROM held_result_payloads WHERE held_result_id = ?1",
                [held_result_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )?
            .and_then(|(digest, content)| (content_digest(&content) == digest).then_some(content)))
    }

    /// The content of an evidence row, or `None` when there is none or its digest does not match
    /// (fail closed; store version 2).
    pub fn evidence(&self, evidence_id: &Id) -> Result<Option<Vec<u8>>, StoreFault> {
        Ok(self
            .one(
                "read evidence",
                "SELECT digest, content FROM observation_evidence WHERE evidence_id = ?1",
                [evidence_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )?
            .and_then(|(digest, content)| (content_digest(&content) == digest).then_some(content)))
    }

    /// The stored digest of an evidence row, for the dedupe of D.6.2, or `None` when there is no
    /// row or its content does not match the digest (fail closed, as [`ReadTx::evidence`]; ruling
    /// R-19; store version 2).
    pub fn evidence_digest(&self, evidence_id: &Id) -> Result<Option<Digest>, StoreFault> {
        self.one(
            "read evidence",
            "SELECT digest, content FROM observation_evidence WHERE evidence_id = ?1",
            [evidence_id.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?
        .filter(|(digest, content)| content_digest(content) == *digest)
        .map(|(digest, _)| digest_of(digest, "observation_evidence", "digest"))
        .transpose()
    }

    /// The newest `limit` system proofs serving a request, newest first (store version 2).
    pub fn system_proofs_of(
        &self,
        request_id: &Id,
        limit: usize,
    ) -> Result<Vec<SystemProofRow>, StoreFault> {
        self.all(
            "read system proofs",
            &format!(
                "SELECT {SYSTEM_PROOF_COLUMNS} FROM system_proofs WHERE serves_request_id = ?1 \
                 ORDER BY system_proof_row DESC LIMIT ?2"
            ),
            rusqlite::params![
                request_id.as_str(),
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            RawSystemProof::from_row,
        )?
        .into_iter()
        .map(RawSystemProof::decode)
        .collect()
    }

    /// A request's observations, oldest first; rows of one time in the order they were written
    /// (`rowid`, ruling R-18; store version 2).
    pub fn observations_of(&self, request_id: &Id) -> Result<Vec<ObservationRow>, StoreFault> {
        self.all(
            "read observations",
            &format!(
                "SELECT {OBSERVATION_COLUMNS} FROM observations WHERE request_id = ?1 \
                 ORDER BY observed_at_ms, rowid"
            ),
            [request_id.as_str()],
            RawObservation::from_row,
        )?
        .into_iter()
        .map(RawObservation::decode)
        .collect()
    }

    /// A request's latest observation with purpose `observe` and outcome `found`, the one the
    /// fence reads (B.12); reconcile rows never count. Of rows of one time, the one written last
    /// (`rowid`, ruling R-18; store version 2).
    pub fn latest_observation(
        &self,
        request_id: &Id,
    ) -> Result<Option<ObservationRow>, StoreFault> {
        self.one(
            "read observations",
            &format!(
                "SELECT {OBSERVATION_COLUMNS} FROM observations WHERE request_id = ?1 \
                 AND purpose = 'observe' AND outcome = 'found' \
                 ORDER BY observed_at_ms DESC, rowid DESC LIMIT 1"
            ),
            [request_id.as_str()],
            RawObservation::from_row,
        )?
        .map(RawObservation::decode)
        .transpose()
    }

    /// The latest observation with outcome `found` of an event of the calendar, of any request
    /// and any purpose, for the evidence dedupe of D.6.2. Of rows of one time, the one written last
    /// (`rowid`, ruling R-18; store version 2).
    pub fn latest_found_observation_of_event(
        &self,
        calendar: &CalendarRef,
        event_id: &str,
    ) -> Result<Option<ObservationRow>, StoreFault> {
        self.one(
            "read observations",
            &format!(
                "SELECT {OBSERVATION_COLUMNS} FROM observations WHERE account_id = ?1 \
                 AND calendar_id = ?2 AND event_id = ?3 AND outcome = 'found' \
                 ORDER BY observed_at_ms DESC, rowid DESC LIMIT 1"
            ),
            rusqlite::params![
                calendar.account_id.as_str(),
                calendar.calendar_id.as_str(),
                event_id
            ],
            RawObservation::from_row,
        )?
        .map(RawObservation::decode)
        .transpose()
    }

    /// A read request's attempts, in order (store version 2).
    pub fn read_attempts(&self, request_id: &Id) -> Result<Vec<ReadAttemptRecord>, StoreFault> {
        const T: &str = "read_attempts";
        self.all(
            "read read attempts",
            "SELECT request_id, number, authorization_id, started_at_ms, finished_at_ms, outcome \
             FROM read_attempts WHERE request_id = ?1 ORDER BY number",
            [request_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )?
        .into_iter()
        .map(
            |(request_id, number, authorization_id, started_at_ms, finished_at_ms, outcome)| {
                let finished = match (finished_at_ms, outcome) {
                    (None, None) => None,
                    (Some(at_ms), Some(outcome)) => {
                        Some((at_ms, known(ReadOutcome::of_name(&outcome), T, "outcome")?))
                    }
                    _ => {
                        return Err(StoreFault::Decode {
                            table: T,
                            column: "outcome",
                        });
                    }
                };
                Ok(ReadAttemptRecord {
                    row: ReadAttemptRow {
                        request_id: id_of(request_id, T, "request_id")?,
                        number: small_count_of(number, T, "number")?,
                        authorization_id: id_of(authorization_id, T, "authorization_id")?,
                        started_at_ms,
                    },
                    finished,
                })
            },
        )
        .collect()
    }

    /// Earliest `requests.due_at_ms`. Session idle deadlines and audit windows are the core's (memory).
    pub fn next_due_ms(&self) -> Result<Option<i64>, StoreFault> {
        Ok(self
            .one(
                "read requests",
                "SELECT min(due_at_ms) FROM requests",
                [],
                |row| row.get::<_, Option<i64>>(0),
            )?
            .flatten())
    }
}

/// An agent view of the two records an `agent_views` row holds.
fn agent_view_of(
    enrollment: Option<String>,
    agent: Option<String>,
) -> Result<AgentView, StoreFault> {
    Ok(AgentView {
        enrollment: enrollment
            .map(|record| from_text(&record, "enrollments", "record"))
            .transpose()?,
        agent: agent
            .map(|record| from_text(&record, "agents", "record"))
            .transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mutation::Mutation;
    use crate::testing::{self, T0, TempDir, id};

    /// The readers of version 1 read exactly the version 1 columns of `effects`; the columns of version 2 have
    /// their own readers (R3).
    #[test]
    fn effect_columns_stay_version_1() {
        assert_eq!(
            EFFECT_COLUMNS,
            "effect_id, request_id, tool, account_id, calendar_id, action_digest, provider_event_id, \
             created_at_ms, attempts_started, first_attempt_at_ms"
        );
    }

    /// The gate of G1 to G9 reads the schema version of the store it is on.
    #[test]
    fn schema_at_least_reads_the_store_s_version() {
        let dir = TempDir::new();
        let store = testing::store(&dir);
        assert!(store.read(|r| r.schema_at_least(3)).unwrap());
        assert!(!store.read(|r| r.schema_at_least(4)).unwrap());
        drop(store);
        let older = TempDir::new();
        let store = crate::Store::open_with_migrations(
            testing::options(&older, T0),
            &crate::MIGRATIONS[..1],
        )
        .expect("a version 1 store opens");
        assert!(store.read(|r| r.schema_at_least(1)).unwrap());
        assert!(!store.read(|r| r.schema_at_least(2)).unwrap());
    }

    /// An enrollment of `enrollment_id` added at `added_at_ms`, pending with no key.
    fn enrollment_row(enrollment_id: &str, added_at_ms: i64) -> EnrollmentRow {
        testing::from(serde_json::json!({
            "enrollment_id": enrollment_id,
            "revision": 1,
            "registered_name": "New agent",
            "destination": { "kind": "cloud", "processor": "Anthropic" },
            "client": "claude_code",
            "state": "pending",
            "public_key": null,
            "added_at_ms": added_at_ms,
            "key_proven_at_ms": null,
            "approved_at_ms": null,
            "removed_at_ms": null,
        }))
    }

    /// 0.5.2 and C.2.1: every agent, enrolled or seeded, by the time it was added, then by id.
    #[test]
    fn agent_views_hold_every_agent_in_the_order_it_was_added() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let early = enrollment_row("agent-0", T0 - 5);
        let tied = enrollment_row("agent-3", T0);
        // Added before the seeded agents and approved after them: only its added time sorts it here.
        let added = enrollment_row("agent-9", T0 - 2);
        let key = PublicKey::new(format!("ed25519:{}", "a".repeat(64))).unwrap();
        let proved = EnrollmentRow {
            revision: 2,
            public_key: Some(key.clone()),
            key_proven_at_ms: Some(T0 + 2),
            ..added.clone()
        };
        let approved = EnrollmentRow {
            revision: 3,
            state: crate::rows::EnrollmentState::Approved,
            approved_at_ms: Some(T0 + 3),
            ..proved.clone()
        };
        // A removed enrollment stays in the list.
        let gone = EnrollmentRow {
            revision: 2,
            state: crate::rows::EnrollmentState::Removed,
            removed_at_ms: Some(T0 + 4),
            ..early.clone()
        };
        let mut agent = testing::agent("agent-9", 1);
        agent.enrolled_at_ms = T0 + 3;
        let put = |row: &EnrollmentRow| Mutation::EnrollmentPut {
            enrollment: row.clone(),
        };
        testing::apply_all(
            &mut store,
            T0,
            vec![
                put(&early),
                put(&tied),
                put(&added),
                put(&proved),
                Mutation::AgentPut {
                    agent: agent.clone(),
                },
                put(&approved),
                put(&gone),
            ],
        )
        .unwrap();
        let views = store.read(|r| r.agent_views()).unwrap();
        assert_eq!(views[0].enrollment.as_ref(), Some(&gone));
        let order: Vec<(&str, bool, bool)> = views
            .iter()
            .map(|view| {
                let id = view.enrollment.as_ref().map_or_else(
                    || view.agent.as_ref().unwrap().agent_id.as_str(),
                    |e| e.enrollment_id.as_str(),
                );
                (id, view.enrollment.is_some(), view.agent.is_some())
            })
            .collect();
        assert_eq!(
            order,
            vec![
                ("agent-0", true, false),
                ("agent-9", true, true),
                ("agent-1", false, true),
                ("agent-2", false, true),
                ("agent-3", true, false),
            ]
        );
        let view = store.read(|r| r.agent_view(&id("agent-9"))).unwrap();
        assert_eq!(
            view,
            Some(AgentView {
                enrollment: Some(approved.clone()),
                agent: Some(agent),
            })
        );
        let seeded = store
            .read(|r| r.agent_view(&id("agent-1")))
            .unwrap()
            .unwrap();
        assert_eq!(seeded.enrollment, None);
        assert_eq!(store.read(|r| r.agent_view(&id("agent-5"))).unwrap(), None);
        assert_eq!(
            store.read(|r| r.enrollment(&id("agent-3"))).unwrap(),
            Some(tied)
        );
        assert_eq!(
            store.read(|r| r.enrollment_by_key(&key)).unwrap(),
            Some(approved)
        );
        let other = PublicKey::new(format!("ed25519:{}", "b".repeat(64))).unwrap();
        assert_eq!(store.read(|r| r.enrollment_by_key(&other)).unwrap(), None);
    }

    /// A new provider account of `account_id`, with `subject`.
    fn provider_account_row(account_id: &str, subject: Option<&str>) -> ProviderAccountRow {
        testing::from(serde_json::json!({
            "account_id": account_id,
            "revision": 1,
            "provider": "google",
            "subject": subject,
            "granted_scopes": [],
            "token_ref": null,
            "connect_generation": 1,
            "state_before_connect": null,
            "connected_at_ms": null,
            "refresh_token_ends_at_ms": null,
            "calendars_listed_at_ms": null,
            "last_connect_problem": null,
            "auth_lost": null,
            "revocation": null,
            "last_list_problem": null,
            "missing_scope": null,
        }))
    }

    /// A calendar `calendar_id` of `account_id` at revision 1, Google's id `google_id`.
    fn provider_calendar_row(
        account_id: &str,
        calendar_id: &str,
        google_id: &str,
        listed: bool,
    ) -> ProviderCalendarRow {
        testing::from(serde_json::json!({
            "account_id": account_id,
            "calendar_id": calendar_id,
            "provider_calendar_id": google_id,
            "revision": 1,
            "access_role": "reader",
            "is_primary": false,
            "time_zone": "Europe/Berlin",
            "listed": listed,
            "first_seen_ms": T0,
            "last_seen_ms": T0,
        }))
    }

    /// Each reader of store version 3 on a new store finds nothing.
    #[test]
    fn the_provider_readers_find_nothing_on_a_new_store() {
        let dir = TempDir::new();
        let store = testing::store(&dir);
        let calendar = CalendarRef {
            account_id: id("account-1"),
            calendar_id: id("cal-1"),
        };
        store
            .read(|r| {
                assert_eq!(r.provider_account(&id("account-1"))?, None);
                assert!(r.provider_accounts()?.is_empty());
                assert_eq!(r.provider_account_by_subject("sub-1")?, None);
                assert!(r.provider_calendars(&id("account-1"))?.is_empty());
                assert_eq!(r.provider_calendar(&calendar)?, None);
                Ok(())
            })
            .unwrap();
    }

    /// Ruling R7-16: the provider accounts in account id order, one by its subject, the calendars of one
    /// account, listed or not, in calendar id order, and one calendar by its key.
    #[test]
    fn the_provider_readers_follow_their_keys_and_orders() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let account = |account_id: &str| Mutation::AccountPut {
            account: testing::from(serde_json::json!({
                "account_id": account_id,
                "revision": 1,
                "state": "awaiting_consent",
                "email": null,
                "calendars": [],
            })),
        };
        let second = provider_account_row("account-b", Some("sub-b"));
        let first = provider_account_row("account-a", None);
        let cal_z = provider_calendar_row("account-a", "cal-z", "g-z", true);
        let cal_m = provider_calendar_row("account-a", "cal-m", "g-m", false);
        let cal_a = provider_calendar_row("account-a", "cal-a", "g-a", true);
        let other = provider_calendar_row("account-b", "cal-b", "g-a", true);
        let put = |row: &ProviderCalendarRow| Mutation::ProviderCalendarPut { row: row.clone() };
        testing::apply_all(
            &mut store,
            T0,
            vec![
                account("account-b"),
                account("account-a"),
                Mutation::ProviderAccountPut {
                    row: second.clone(),
                },
                Mutation::ProviderAccountPut { row: first.clone() },
                put(&cal_z),
                put(&cal_m),
                put(&cal_a),
                put(&other),
            ],
        )
        .unwrap();
        store
            .read(|r| {
                assert_eq!(r.provider_accounts()?, vec![first.clone(), second.clone()]);
                assert_eq!(r.provider_account(&id("account-a"))?, Some(first.clone()));
                assert_eq!(r.provider_account(&id("account-1"))?, None);
                assert_eq!(
                    r.provider_account_by_subject("sub-b")?,
                    Some(second.clone())
                );
                assert_eq!(r.provider_account_by_subject("sub-x")?, None);
                assert_eq!(
                    r.provider_calendars(&id("account-a"))?,
                    vec![cal_a.clone(), cal_m.clone(), cal_z.clone()]
                );
                assert_eq!(r.provider_calendars(&id("account-b"))?, vec![other.clone()]);
                let key = |account_id: &str, calendar_id: &str| CalendarRef {
                    account_id: id(account_id),
                    calendar_id: id(calendar_id),
                };
                assert_eq!(
                    r.provider_calendar(&key("account-a", "cal-m"))?,
                    Some(cal_m.clone())
                );
                assert_eq!(r.provider_calendar(&key("account-a", "cal-b"))?, None);
                assert_eq!(r.provider_calendar(&key("account-b", "cal-a"))?, None);
                Ok(())
            })
            .unwrap();
        store.verify_replay().unwrap();
    }

    #[test]
    fn next_due_is_the_earliest_due_request() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        assert_eq!(store.read(|r| r.next_due_ms()).unwrap(), Some(T0));
        let schedule = |request: &str, due| Mutation::RequestScheduled {
            request_id: id(request),
            due_at_ms: due,
            reproofs: Reproofs::default(),
        };
        testing::apply_all(
            &mut store,
            T0,
            vec![
                schedule("request-1", Some(T0 + 500)),
                schedule("request-2", Some(T0 + 200)),
            ],
        )
        .unwrap();
        assert_eq!(store.read(|r| r.next_due_ms()).unwrap(), Some(T0 + 200));
        let due = store.read(|r| r.due_requests(T0 + 500, 10)).unwrap();
        let ids: Vec<&str> = due
            .iter()
            .map(|d| d.row.request.request_id.as_str())
            .collect();
        assert_eq!(ids, vec!["request-2", "request-1"]);
        assert_eq!(
            store.read(|r| r.due_requests(T0 + 499, 10)).unwrap().len(),
            1
        );
        assert_eq!(
            store.read(|r| r.due_requests(T0 + 500, 1)).unwrap().len(),
            1
        );
        testing::apply_all(
            &mut store,
            T0,
            vec![schedule("request-1", None), schedule("request-2", None)],
        )
        .unwrap();
        assert_eq!(store.read(|r| r.next_due_ms()).unwrap(), None);
    }

    #[test]
    fn proof_ids_are_distinct_newest_first_and_of_one_kind() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let record = |proof: &str, prover: &str| Mutation::ProofRecorded {
            proof: testing::proof(proof, "request-1", prover),
            at_ms: T0,
        };
        testing::apply_all(
            &mut store,
            T0,
            vec![
                record("proof-a", "isabelle"),
                record("proof-b", "isabelle"),
                record("proof-a", "isabelle"),
                record("proof-s", "synthetic"),
            ],
        )
        .unwrap();
        let ids = |kind, limit| {
            store
                .read(|r| r.proof_ids_of(&id("request-1"), kind, limit))
                .unwrap()
                .into_iter()
                .map(|i| i.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(ProverKind::Isabelle, 200), vec!["proof-a", "proof-b"]);
        assert_eq!(ids(ProverKind::Isabelle, 1), vec!["proof-a"]);
        assert_eq!(ids(ProverKind::Synthetic, 200), vec!["proof-s"]);
        let newest = store.read(|r| r.proof(&id("proof-s"))).unwrap().unwrap();
        assert_eq!(newest.prover, ProverKind::Synthetic);
        assert!(store.read(|r| r.proof(&id("proof-x"))).unwrap().is_none());
    }

    #[test]
    fn an_open_effect_names_the_event_it_targets() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let delete = "fabric_calendar_propose_delete";
        let respond = "fabric_calendar_propose_response";
        let mut mutations = vec![
            Mutation::RequestInserted {
                row: testing::request("request-3", "agent-1", delete),
                due_at_ms: None,
            },
            Mutation::RequestInserted {
                row: testing::request("request-4", "agent-1", respond),
                due_at_ms: None,
            },
            Mutation::EffectReserved {
                effect: testing::effect("effect-1", "request-1", "fabric_calendar_propose_create"),
            },
            Mutation::EffectReserved {
                effect: testing::effect("effect-3", "request-3", delete),
            },
            Mutation::EffectReserved {
                effect: testing::effect("effect-4", "request-4", respond),
            },
        ];
        for request in ["request-1", "request-3", "request-4"] {
            for (revision, state) in [
                (2, "validating"),
                (3, "proving_classification"),
                (4, "allowed"),
                (5, "proving_fresh_permit"),
                (6, "queued"),
                (7, "dispatching"),
            ] {
                mutations.push(Mutation::RequestMoved {
                    request_id: id(request),
                    revision,
                    status: testing::status(state),
                    at_ms: T0,
                    due_at_ms: None,
                    undecided_cause: None,
                });
            }
        }
        testing::apply_all(&mut store, T0, mutations).unwrap();
        let mut targets: Vec<(String, String)> = store
            .read(|r| r.open_effects())
            .unwrap()
            .into_iter()
            .map(|o| (o.effect.effect_id.as_str().to_owned(), o.event_id))
            .collect();
        targets.sort();
        assert_eq!(
            targets,
            vec![
                ("effect-1".to_owned(), "fabriccreated0001".to_owned()),
                ("effect-3".to_owned(), "event-7".to_owned()),
                ("effect-4".to_owned(), "event-7_20261120".to_owned()),
            ]
        );
    }

    #[test]
    fn counts_and_lookups_follow_the_requests() {
        let dir = TempDir::new();
        let store = testing::world(&dir);
        store
            .read(|r| {
                assert_eq!(r.count_open(None)?, 2);
                assert_eq!(r.count_open(Some(&id("agent-1")))?, 1);
                assert_eq!(r.count_cards(&id("agent-1"))?, 0);
                assert_eq!(r.received_since(&id("agent-1"), T0)?, vec![T0]);
                assert!(r.received_since(&id("agent-1"), T0 + 1)?.is_empty());
                let by_call = r.request_by_call(&id("agent-1"), &id("call-request-1"))?;
                assert_eq!(
                    by_call.map(|c| c.row.request.request_id),
                    Some(id("request-1"))
                );
                assert_eq!(r.open_requests()?.len(), 2);
                assert_eq!(r.grants_of_agent(&id("agent-2"))?.len(), 1);
                assert_eq!(r.current_run()?, Some(1));
                assert_eq!(r.last_committed_ms()?, Some(T0));
                assert_eq!(r.counters()?.pause_epoch, 0);
                assert_eq!(r.preferences()?.revision.get(), 0);
                assert_eq!(r.accounts()?.len(), 1);
                assert!(r.issued_authorizations()?.is_empty());
                assert!(r.command(&id("command-1"))?.is_none());
                Ok(())
            })
            .unwrap();
    }

    /// s22. Section 4: the reader gives the cause of the request's own move to undecided in a row
    /// correlated to it, never another request's move in such a row, nothing for a move in a row
    /// of another correlation, nothing without a fault
    /// for an unknown text or a number, and nothing before the move's write commits.
    /// A cause on a move to another state is never read.
    #[test]
    fn the_reader_finds_the_cause_of_the_undecided_move() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let create = "fabric_calendar_propose_create";
        let moved = |request: &str, revision, state, cause| Mutation::RequestMoved {
            request_id: id(request),
            revision,
            status: testing::status(state),
            at_ms: T0,
            due_at_ms: None,
            undecided_cause: cause,
        };
        let mut setup = vec![moved("request-1", 2, "validating", None)];
        for request in [
            "request-3",
            "request-4",
            "request-5",
            "request-7",
            "request-8",
        ] {
            setup.push(Mutation::RequestInserted {
                row: testing::request(request, "agent-1", create),
                due_at_ms: None,
            });
        }
        for request in [
            "request-2",
            "request-3",
            "request-4",
            "request-5",
            "request-7",
            "request-8",
        ] {
            setup.push(moved(request, 2, "validating", None));
            setup.push(moved(request, 3, "proving_classification", None));
        }
        testing::apply_all(&mut store, T0, setup).unwrap();
        let payload = crate::ledger::payload_text(&[
            Mutation::ProofRecorded {
                proof: testing::proof("proof-1", "request-1", "isabelle"),
                at_ms: T0,
            },
            moved("request-1", 3, "proving_classification", None),
            moved(
                "request-2",
                4,
                "undecided",
                Some(UndecidedCause::CheckNotDecided),
            ),
            moved(
                "request-1",
                4,
                "undecided",
                Some(UndecidedCause::DeadlinePassed),
            ),
        ])
        .unwrap();
        testing::forge_row(&store, Some("request-1"), &payload);
        // A move to another state with a cause, for a request never moved to undecided.
        let elsewhere = crate::ledger::payload_text(&[moved(
            "request-8",
            4,
            "allowed",
            Some(UndecidedCause::CheckNotDecided),
        )])
        .unwrap();
        testing::forge_row(&store, Some("request-8"), &elsewhere);
        // A row correlated to a request with no move of its own in it.
        let other = crate::ledger::payload_text(&[moved(
            "request-7",
            4,
            "undecided",
            Some(UndecidedCause::CheckNotDecided),
        )])
        .unwrap();
        testing::forge_row(&store, Some("request-6"), &other);
        let odd = |request: &str, value: &str| {
            crate::ledger::payload_text(&[moved(
                request,
                4,
                "undecided",
                Some(UndecidedCause::DeadlinePassed),
            )])
            .unwrap()
            .replace(r#""deadline_passed""#, value)
        };
        testing::forge_row(
            &store,
            Some("request-3"),
            &odd("request-3", r#""a_cause_of_a_newer_build""#),
        );
        testing::forge_row(&store, Some("request-4"), &odd("request-4", "7"));
        let cause = |store: &crate::Store, request: &str| {
            store.read(|r| r.undecided_cause_of(&id(request))).unwrap()
        };
        assert_eq!(
            cause(&store, "request-1"),
            Some(UndecidedCause::DeadlinePassed)
        );
        assert_eq!(cause(&store, "request-2"), None);
        assert_eq!(cause(&store, "request-3"), None);
        assert_eq!(cause(&store, "request-4"), None);
        assert_eq!(cause(&store, "request-5"), None);
        assert_eq!(cause(&store, "request-6"), None, "another request's move");
        assert_eq!(cause(&store, "request-7"), None);
        assert_eq!(cause(&store, "request-8"), None, "a move to another state");
        store
            .write(testing::meta_of("request.advance", T0, "request-5"), |tx| {
                tx.apply(moved(
                    "request-5",
                    4,
                    "undecided",
                    Some(UndecidedCause::NoGrant),
                ))?;
                assert_eq!(tx.read().undecided_cause_of(&id("request-5"))?, None);
                Ok::<_, crate::TxError<()>>(())
            })
            .unwrap();
        assert_eq!(cause(&store, "request-5"), Some(UndecidedCause::NoGrant));
        store.verify_chain().unwrap();
        store.verify_replay().unwrap();
    }
}
