//! Applying a [`crate::Mutation`] to the projection: the only SQL that writes projection tables,
//! with the guards of design 9.1 (A).
//!
//! The same function applies a mutation inside a write and again during replay, so every guard
//! reads only the database it writes: never the clock, never memory.

use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::common::{CalendarRef, ToolName};
use fabric_desktop_contracts::lifecycle::RequestState;
use fabric_desktop_contracts::owner::{
    BuiltInProfile, GrantEnd, GrantEndReason, GrantOrigin, GrantTerm, ProofOutcome, ProofPurpose,
};
use fabric_desktop_contracts::scalar::{Id, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::mutation::Mutation;
use crate::read::{GrantTable, ReadTx, from_text, name_of, to_text};
use crate::rows::{
    AuthorizationState, EnrollmentRow, EnrollmentState, ObservationOutcome, ObservationPurpose,
    ProverKind, ReadAttemptRecord, ReadOutcome, ReleaseKind, ReleaseRow, Reproofs, ResolutionCause,
};
use crate::tx::{StoreFault, invariant, meta_value, set_meta, sql_fault};

/// Applies one mutation to the projection after checking its guards.
pub(crate) fn apply(connection: &Connection, mutation: &Mutation) -> Result<(), StoreFault> {
    let read = ReadTx::new(connection);
    match mutation {
        Mutation::StoreCreated {
            store_id,
            key_kind,
            created_at_ms,
        } => {
            if meta_value(connection, "store_id")?.is_some() {
                return Err(invariant("the store was already created"));
            }
            set_meta(connection, "store_id", store_id)?;
            set_meta(connection, "key_kind", key_kind.as_str())?;
            set_meta(connection, "created_at_ms", &created_at_ms.to_string())
        }
        Mutation::SchemaMigrated { from, to } => {
            if from >= to || user_version(connection)? != *to {
                return Err(invariant("a migration does not match the schema version"));
            }
            Ok(())
        }
        Mutation::RunStarted { run_id, at_ms } => {
            if read.last_run()?.is_some_and(|last| *run_id <= last) || *run_id < 1 {
                return Err(invariant("run ids rise"));
            }
            write(
                connection,
                "insert run",
                "INSERT INTO runs (run_id, started_at_ms) VALUES (?1, ?2)",
                params![run_id, at_ms],
            )
        }
        Mutation::RunEnded {
            run_id,
            at_ms,
            clean,
        } => {
            if read.current_run()? != Some(*run_id) {
                return Err(invariant("only the current run ends"));
            }
            write(
                connection,
                "end run",
                "UPDATE runs SET ended_at_ms = ?2, clean = ?3 WHERE run_id = ?1",
                params![run_id, at_ms, i64::from(*clean)],
            )
        }
        Mutation::CounterRaised { counter, to } => {
            let name = name_of(counter);
            let old: i64 = connection
                .query_row(
                    "SELECT value FROM counters WHERE name = ?1",
                    [&name],
                    |row| row.get(0),
                )
                .map_err(|e| sql_fault("read counter", &e))?;
            let to = signed(*to)?;
            if to < old {
                return Err(invariant("a counter never decreases"));
            }
            write(
                connection,
                "raise counter",
                "UPDATE counters SET value = ?2 WHERE name = ?1",
                params![name, to],
            )
        }
        Mutation::AgentPut { agent } => {
            let old = read.agent(&agent.agent_id)?.map(|a| a.revision);
            next_revision(old, agent.revision, "an agent's revision rises by one")?;
            // G7: an enrolled agent's row is made only by its approval and never changes once it
            // is removed. A seeded agent has no enrollment.
            if read.schema_at_least(2)?
                && let Some(enrollment) = read.enrollment(&agent.agent_id)?
            {
                if old.is_none()
                    && (enrollment.state != EnrollmentState::Pending
                        || enrollment.public_key.is_none())
                {
                    return Err(invariant(
                        "a new agent of an enrollment needs it pending with a key",
                    ));
                }
                if old.is_some() && enrollment.state == EnrollmentState::Removed {
                    return Err(invariant("a removed agent never changes"));
                }
            }
            write(
                connection,
                "put agent",
                "INSERT INTO agents (agent_id, revision, paused, record, enrolled_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (agent_id) DO UPDATE SET \
                 revision = excluded.revision, paused = excluded.paused, \
                 record = excluded.record, enrolled_at_ms = excluded.enrolled_at_ms",
                params![
                    agent.agent_id.as_str(),
                    signed(agent.revision)?,
                    i64::from(agent.paused),
                    to_text(agent),
                    agent.enrolled_at_ms
                ],
            )
        }
        Mutation::SessionStarted { session } => {
            if session.ended.is_some() {
                return Err(invariant("a session starts live"));
            }
            if read.current_run()? != Some(session.run_id) {
                return Err(invariant("a session starts in the current run"));
            }
            if read.agent(&session.agent_id)?.is_none() {
                return Err(invariant("a session belongs to a known agent"));
            }
            // G5.
            if not_approved(&read, &session.agent_id)? {
                return Err(invariant("a session belongs to an approved agent"));
            }
            write(
                connection,
                "start session",
                "INSERT INTO sessions (session_id, agent_id, run_id, started_at_ms) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    session.session_id.as_str(),
                    session.agent_id.as_str(),
                    session.run_id,
                    session.started_at_ms
                ],
            )
        }
        Mutation::SessionEnded {
            session_id,
            at_ms,
            reason,
        } => {
            match read.session(session_id)? {
                Some(session) if session.ended.is_none() => {}
                _ => return Err(invariant("only a live session ends")),
            }
            write(
                connection,
                "end session",
                "UPDATE sessions SET ended_at_ms = ?2, end_reason = ?3 WHERE session_id = ?1",
                params![session_id.as_str(), at_ms, name_of(reason)],
            )
        }
        Mutation::ProfileVersionAdded { profile, at_ms } => {
            let latest: Option<i64> = connection
                .query_row(
                    "SELECT max(version) FROM profile_versions WHERE profile_id = ?1",
                    [profile.profile_id.as_str()],
                    |row| row.get(0),
                )
                .map_err(|e| sql_fault("read profiles", &e))?;
            let expected = latest.unwrap_or(0) + 1;
            if signed(profile.version.get())? != expected {
                return Err(invariant("a profile's version rises by one"));
            }
            if BuiltInProfile::ALL
                .iter()
                .any(|b| b.profile_id() == profile.profile_id.as_str())
            {
                return Err(invariant("a custom profile never takes a built-in id"));
            }
            write(
                connection,
                "add profile version",
                "INSERT INTO profile_versions (profile_id, version, record, created_at_ms) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    profile.profile_id.as_str(),
                    expected,
                    to_text(profile),
                    at_ms
                ],
            )
        }
        Mutation::ProfileStateSet {
            active_profile_id,
            active_version,
            revision,
        } => {
            let old: i64 = connection
                .query_row(
                    "SELECT revision FROM profile_state WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| sql_fault("read profile state", &e))?;
            if signed(*revision)? != old + 1 {
                return Err(invariant("the profiles revision rises by one"));
            }
            let exists = if BuiltInProfile::ALL
                .iter()
                .any(|b| b.profile_id() == active_profile_id.as_str())
            {
                *active_version == 1
            } else {
                connection
                    .query_row(
                        "SELECT 1 FROM profile_versions WHERE profile_id = ?1 AND version = ?2",
                        params![active_profile_id.as_str(), signed(*active_version)?],
                        |_| Ok(()),
                    )
                    .optional()
                    .map_err(|e| sql_fault("read profiles", &e))?
                    .is_some()
            };
            if !exists {
                return Err(invariant("the active profile exists"));
            }
            write(
                connection,
                "set profile state",
                "UPDATE profile_state SET active_profile_id = ?1, active_version = ?2, \
                 revision = ?3 WHERE id = 1",
                params![
                    active_profile_id.as_str(),
                    signed(*active_version)?,
                    signed(*revision)?
                ],
            )
        }
        Mutation::PreferencesPut { preferences } => {
            let old = read.preferences()?.revision.get();
            if preferences.revision.get() != old + 1 {
                return Err(invariant("the preferences revision rises by one"));
            }
            write(
                connection,
                "put preferences",
                "UPDATE preferences SET revision = ?1, settings = ?2 WHERE id = 1",
                params![
                    signed(preferences.revision.get())?,
                    to_text(&preferences.settings)
                ],
            )
        }
        Mutation::RecipientSetVersionAdded { set, at_ms } => {
            let id = set.recipient_set_id.as_str();
            let old: Option<(i64, Option<i64>)> = connection
                .query_row(
                    "SELECT revision, deleted_at_ms FROM recipient_sets WHERE recipient_set_id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| sql_fault("read recipient sets", &e))?;
            let revision = signed(set.revision.get())?;
            match old {
                None if revision == 1 => write(
                    connection,
                    "add recipient set",
                    "INSERT INTO recipient_sets (recipient_set_id, revision) VALUES (?1, ?2)",
                    params![id, revision],
                )?,
                Some((old, None)) if revision == old + 1 => write(
                    connection,
                    "change recipient set",
                    "UPDATE recipient_sets SET revision = ?2 WHERE recipient_set_id = ?1",
                    params![id, revision],
                )?,
                Some((_, Some(_))) => {
                    return Err(invariant("a deleted recipient set stays deleted"));
                }
                _ => return Err(invariant("a recipient set's revision rises by one")),
            }
            write(
                connection,
                "add recipient set version",
                "INSERT INTO recipient_set_versions (recipient_set_id, revision, record, created_at_ms) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, revision, to_text(set), at_ms],
            )
        }
        Mutation::RecipientSetDeleted {
            recipient_set_id,
            at_ms,
        } => {
            let deleted: Option<Option<i64>> = connection
                .query_row(
                    "SELECT deleted_at_ms FROM recipient_sets WHERE recipient_set_id = ?1",
                    [recipient_set_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| sql_fault("read recipient sets", &e))?;
            if deleted != Some(None) {
                return Err(invariant("only a current recipient set is deleted"));
            }
            write(
                connection,
                "delete recipient set",
                "UPDATE recipient_sets SET deleted_at_ms = ?2 WHERE recipient_set_id = ?1",
                params![recipient_set_id.as_str(), at_ms],
            )
        }
        Mutation::AccountPut { account } => {
            let old = read.account(&account.account_id)?.map(|a| a.revision.get());
            next_revision(
                old,
                account.revision.get(),
                "an account's revision rises by one",
            )?;
            write(
                connection,
                "put account",
                "INSERT INTO accounts (account_id, revision, state, record) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (account_id) DO UPDATE SET revision = excluded.revision, \
                 state = excluded.state, record = excluded.record",
                params![
                    account.account_id.as_str(),
                    signed(account.revision.get())?,
                    name_of(&account.state),
                    to_text(account)
                ],
            )
        }
        Mutation::RequestInserted { row, due_at_ms } => {
            let request = &row.request;
            let state = request.status.state();
            if state != RequestState::INITIAL || request.revision.get() != 1 {
                return Err(invariant("a request starts received at revision 1"));
            }
            if row.action.tool() != request.tool {
                return Err(invariant("a request's tool is its action's"));
            }
            // G8.
            if not_approved(&read, &request.agent_id)? {
                return Err(invariant("a request belongs to an approved agent"));
            }
            write(
                connection,
                "insert request",
                "INSERT INTO requests (request_id, agent_id, call_id, session_id, account_id, \
                 state, terminal, revision, received_at_ms, record, action, scope, due_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    request.request_id.as_str(),
                    request.agent_id.as_str(),
                    row.call_id.as_str(),
                    row.session_id.as_ref().map(Id::as_str),
                    request.account_id.as_ref().map(Id::as_str),
                    state.as_str(),
                    i64::from(state.is_terminal()),
                    1_i64,
                    millis(&request.received_at)?,
                    to_text(request),
                    to_text(&row.action),
                    row.scope.as_ref().map(to_text),
                    due_at_ms
                ],
            )
        }
        Mutation::RequestMoved {
            request_id,
            revision,
            status,
            at_ms,
            due_at_ms,
            // The cause lives in the ledger only; `WriteTx::apply` checks it, replay does not.
            undecided_cause: _,
        } => {
            let mut request = known_request(&read, request_id)?.row.request;
            let from = request.status.state();
            let to = status.state();
            if !from.can_transition_to(to) {
                return Err(invariant("a request moves only along the lifecycle"));
            }
            if *revision != request.revision.get() + 1 {
                return Err(invariant("a request's revision rises by one"));
            }
            request.revision = fabric_desktop_contracts::scalar::PositiveCount::new(*revision)
                .map_err(|_| invariant("a request's revision rises by one"))?;
            request.status = status.clone();
            request.updated_at = timestamp(*at_ms)?;
            write(
                connection,
                "move request",
                "UPDATE requests SET state = ?2, terminal = ?3, revision = ?4, record = ?5, \
                 due_at_ms = ?6 WHERE request_id = ?1",
                params![
                    request_id.as_str(),
                    to.as_str(),
                    i64::from(to.is_terminal()),
                    signed(*revision)?,
                    to_text(&request),
                    due_at_ms
                ],
            )
        }
        Mutation::RequestScheduled {
            request_id,
            due_at_ms,
            reproofs,
        } => {
            let old = known_request(&read, request_id)?.reproofs;
            if !never_lower(old, *reproofs) {
                return Err(invariant("re-proof counts never decrease"));
            }
            write(
                connection,
                "schedule request",
                "UPDATE requests SET due_at_ms = ?2, reproofs_classification = ?3, \
                 reproofs_fresh_permit = ?4 WHERE request_id = ?1",
                params![
                    request_id.as_str(),
                    due_at_ms,
                    i64::from(reproofs.classification),
                    i64::from(reproofs.fresh_permit)
                ],
            )
        }
        Mutation::CardOpened {
            request_id,
            card,
            opened_at_ms,
        } => {
            let record = known_request(&read, request_id)?;
            if record.row.request.status.state().is_terminal() {
                return Err(invariant("a card opens only for an open request"));
            }
            let expires = card
                .expires_at
                .unix_millis()
                .ok_or(invariant("a card expires at a real instant"))?;
            if expires <= *opened_at_ms {
                return Err(invariant("a card expires after it opens"));
            }
            write(
                connection,
                "open card",
                "UPDATE requests SET card = ?2, card_expires_at_ms = ?3 WHERE request_id = ?1",
                params![request_id.as_str(), to_text(card), expires],
            )
        }
        Mutation::ApprovalRecorded {
            request_id,
            approval,
        } => {
            let record = known_request(&read, request_id)?;
            if record.row.request.status.state() != RequestState::PendingApproval {
                return Err(invariant("only a pending request is decided"));
            }
            write(
                connection,
                "record approval",
                "UPDATE requests SET approval = ?2 WHERE request_id = ?1",
                params![request_id.as_str(), to_text(approval)],
            )
        }
        Mutation::ReliedGrantSet {
            request_id,
            grant_ids,
        } => {
            // The one check of D36's rule; the core's grant check (5.7) decides the request
            // state before it, so reaching this refusal is a broken rule.
            let agent = known_request(&read, request_id)?.row.request.agent_id;
            grants_of(
                &read,
                &agent,
                grant_ids,
                "a relied grant belongs to the request's agent",
            )?;
            write(
                connection,
                "set relied grants",
                "UPDATE requests SET relied_grant_ids = ?2 WHERE request_id = ?1",
                params![request_id.as_str(), to_text(grant_ids)],
            )
        }
        Mutation::ProofRecorded { proof, at_ms } => {
            let report = &proof.report;
            known_request(&read, &report.request_id)?;
            write(
                connection,
                "record proof",
                "INSERT INTO proof_reports (proof_id, request_id, purpose, prover_kind, record, \
                 recorded_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    report.proof_id.as_str(),
                    report.request_id.as_str(),
                    name_of(&report.purpose),
                    name_of(&proof.prover),
                    to_text(proof),
                    at_ms
                ],
            )
        }
        Mutation::GrantInserted { grant } => {
            if grant.revision.get() != 1 || grant.ended.is_some() {
                return Err(invariant("a grant starts live at revision 1"));
            }
            let Some(origin_request_id) = grant.origin.request_id() else {
                return Err(invariant(
                    "a grant made by an enrollment approval is stored only by EnrollmentGrantInserted",
                ));
            };
            let origin = known_request(&read, origin_request_id)?;
            if origin.row.request.agent_id != grant.agent_id {
                return Err(invariant("a grant belongs to its origin request's agent"));
            }
            // G4.
            if not_approved(&read, &grant.agent_id)? {
                return Err(invariant("a grant belongs to an approved agent"));
            }
            if read.schema_at_least(2)?
                && exists(
                    connection,
                    "read enrollment grants",
                    "SELECT 1 FROM enrollment_grants WHERE grant_id = ?1",
                    [grant.grant_id.as_str()],
                )?
            {
                return Err(invariant("a grant id is in one grant table"));
            }
            let (kind, action_digest, session_id) = match &grant.term {
                GrantTerm::OneRequest { action_digest } => {
                    ("one_request", Some(action_digest.as_str()), None)
                }
                GrantTerm::Session { session_id } => ("session", None, Some(session_id.as_str())),
                GrantTerm::UntilRevoked => ("until_revoked", None, None),
            };
            write(
                connection,
                "insert grant",
                "INSERT INTO grants (grant_id, agent_id, revision, term_kind, action_digest, \
                 session_id, origin_request_id, record) VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7)",
                params![
                    grant.grant_id.as_str(),
                    grant.agent_id.as_str(),
                    kind,
                    action_digest,
                    session_id,
                    origin_request_id.as_str(),
                    to_text(grant)
                ],
            )
        }
        Mutation::GrantEnded {
            grant_id,
            revision,
            end,
        } => {
            let (mut grant, table) = read
                .grant_in(grant_id)?
                .ok_or(invariant("only a known grant ends"))?;
            if grant.ended.is_some() {
                return Err(invariant("an ended grant never changes"));
            }
            if *revision != grant.revision.get() + 1 {
                return Err(invariant("a grant's revision rises by one"));
            }
            grant.revision = fabric_desktop_contracts::scalar::PositiveCount::new(*revision)
                .map_err(|_| invariant("a grant's revision rises by one"))?;
            grant.ended = Some(GrantEnd {
                at: end.at.clone(),
                reason: end.reason,
            });
            // G3: an enrollment grant ends only by the owner's revocation or the agent's removal.
            let (op, sql) = match table {
                GrantTable::Grants => (
                    "end grant",
                    "UPDATE grants SET revision = ?2, record = ?3, ended_at_ms = ?4, \
                     end_reason = ?5 WHERE grant_id = ?1",
                ),
                GrantTable::EnrollmentGrants => {
                    if !matches!(
                        end.reason,
                        GrantEndReason::RevokedByOwner | GrantEndReason::AgentRemoved
                    ) {
                        return Err(invariant(
                            "an enrollment grant ends only by revocation or removal",
                        ));
                    }
                    (
                        "end enrollment grant",
                        "UPDATE enrollment_grants SET revision = ?2, record = ?3, \
                         ended_at_ms = ?4, end_reason = ?5 WHERE grant_id = ?1",
                    )
                }
            };
            write(
                connection,
                op,
                sql,
                params![
                    grant_id.as_str(),
                    signed(*revision)?,
                    to_text(&grant),
                    millis(&end.at)?,
                    name_of(&end.reason)
                ],
            )
        }
        Mutation::AuthorizationIssued { record } => {
            let authorization = &record.authorization;
            if record.state != AuthorizationState::Issued || authorization.consumed_at.is_some() {
                return Err(invariant("an authorization is issued unused"));
            }
            if read.current_run()? != Some(record.run_id) {
                return Err(invariant("an authorization is issued in the current run"));
            }
            if record.grant_ids.first() != Some(&authorization.grant_id) {
                return Err(invariant("an authorization names its first grant"));
            }
            if !authorization.expiry_matches_lifetime() {
                return Err(invariant("an authorization lives 60 s"));
            }
            let request = known_request(&read, &authorization.request_id)?;
            if request.row.request.agent_id != authorization.agent_id {
                return Err(invariant("an authorization is for its request's agent"));
            }
            grants_of(
                &read,
                &authorization.agent_id,
                &record.grant_ids,
                "an authorization rests on grants of its agent",
            )?;
            write(
                connection,
                "issue authorization",
                "INSERT INTO authorizations (authorization_id, request_id, attempt, run_id, record, \
                 fence, grant_ids, issued_at_ms, expires_at_ms, state) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'issued')",
                params![
                    authorization.authorization_id.as_str(),
                    authorization.request_id.as_str(),
                    i64::from(record.attempt),
                    record.run_id,
                    to_text(authorization),
                    to_text(&record.fence),
                    to_text(&record.grant_ids),
                    millis(&authorization.issued_at)?,
                    millis(&authorization.expires_at)?
                ],
            )
        }
        Mutation::AuthorizationConsumed {
            authorization_id,
            at_ms,
        } => {
            let (mut record, expires_at_ms) = authorization_of(connection, authorization_id)?;
            match record.state {
                AuthorizationState::Issued => {}
                AuthorizationState::Consumed => {
                    return Err(invariant("an authorization is consumed once"));
                }
                AuthorizationState::Voided => {
                    return Err(invariant("a voided authorization is never consumed"));
                }
            }
            if *at_ms >= expires_at_ms {
                return Err(invariant("an expired authorization is never consumed"));
            }
            if read.current_run()? != Some(record.run_id) {
                return Err(invariant(
                    "an authorization of another run is never consumed",
                ));
            }
            record.authorization.consumed_at = Some(timestamp(*at_ms)?);
            write(
                connection,
                "consume authorization",
                "UPDATE authorizations SET state = 'consumed', consumed_at_ms = ?2, record = ?3 \
                 WHERE authorization_id = ?1",
                params![
                    authorization_id.as_str(),
                    at_ms,
                    to_text(&record.authorization)
                ],
            )
        }
        Mutation::AuthorizationVoided {
            authorization_id,
            at_ms,
            reason,
        } => {
            let (record, _) = authorization_of(connection, authorization_id)?;
            if record.state != AuthorizationState::Issued {
                return Err(invariant("only an unused authorization is voided"));
            }
            write(
                connection,
                "void authorization",
                "UPDATE authorizations SET state = 'voided', voided_at_ms = ?2, void_reason = ?3 \
                 WHERE authorization_id = ?1",
                params![authorization_id.as_str(), at_ms, name_of(reason)],
            )
        }
        Mutation::EffectReserved { effect } => {
            let request = known_request(&read, &effect.request_id)?;
            if request.row.action.tool() != effect.tool {
                return Err(invariant("an effect's tool is its request's"));
            }
            // G9.
            if read.schema_at_least(2)?
                && matches!(
                    effect.tool,
                    ToolName::CalendarList
                        | ToolName::CalendarAvailability
                        | ToolName::CalendarRead
                        | ToolName::RequestResult
                )
            {
                return Err(invariant("only a change reserves an effect"));
            }
            let create = effect.tool == ToolName::ProposeCreate;
            if create != effect.provider_event_id.is_some() {
                return Err(invariant("only a create reserves its event id, always"));
            }
            if effect.attempts_started != 0 || effect.first_attempt_at_ms.is_some() {
                return Err(invariant("an effect is reserved before its first attempt"));
            }
            write(
                connection,
                "reserve effect",
                "INSERT INTO effects (effect_id, request_id, tool, account_id, calendar_id, \
                 action_digest, provider_event_id, created_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    effect.effect_id.as_str(),
                    effect.request_id.as_str(),
                    effect.tool.as_str(),
                    effect.account_id.as_str(),
                    effect.calendar_id.as_str(),
                    effect.action_digest.as_str(),
                    effect.provider_event_id,
                    effect.created_at_ms
                ],
            )
        }
        Mutation::DispatchIntent { attempt } => {
            let effect = read
                .effect(&attempt.effect_id)?
                .ok_or(invariant("an attempt belongs to a reserved effect"))?;
            let (authorization, _) = authorization_of(connection, &attempt.authorization_id)?;
            if authorization.state != AuthorizationState::Consumed {
                return Err(invariant(
                    "an attempt follows the consumption of its authorization",
                ));
            }
            if authorization.authorization.request_id != effect.request_id {
                return Err(invariant("an attempt's authorization is for its request"));
            }
            let number = attempt.attempt.number.get();
            if number != u64::from(effect.attempts_started) + 1 {
                return Err(invariant("attempts are numbered from one, in order"));
            }
            if attempt.attempt.finished_at.is_some() || attempt.attempt.outcome.is_some() {
                return Err(invariant("an attempt starts unfinished"));
            }
            let started = millis(&attempt.attempt.started_at)?;
            write(
                connection,
                "insert attempt",
                "INSERT INTO attempts (effect_id, number, authorization_id, record) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    attempt.effect_id.as_str(),
                    signed(number)?,
                    attempt.authorization_id.as_str(),
                    to_text(&attempt.attempt)
                ],
            )?;
            write(
                connection,
                "start attempt",
                "UPDATE effects SET attempts_started = attempts_started + 1, \
                 first_attempt_at_ms = coalesce(first_attempt_at_ms, ?2) WHERE effect_id = ?1",
                params![attempt.effect_id.as_str(), started],
            )
        }
        Mutation::AttemptFinished {
            effect_id,
            number,
            finished_at_ms,
            outcome,
        } => {
            let record: Option<String> = connection
                .query_row(
                    "SELECT record FROM attempts WHERE effect_id = ?1 AND number = ?2",
                    params![effect_id.as_str(), i64::from(*number)],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| sql_fault("read attempts", &e))?;
            let record = record.ok_or(invariant("only a started attempt finishes"))?;
            let mut attempt: fabric_desktop_contracts::owner::Attempt =
                from_text(&record, "attempts", "record")?;
            if attempt.finished_at.is_some() || attempt.outcome.is_some() {
                return Err(invariant("an attempt finishes once"));
            }
            attempt.finished_at = Some(timestamp(*finished_at_ms)?);
            attempt.outcome = Some(*outcome);
            write(
                connection,
                "finish attempt",
                "UPDATE attempts SET record = ?3 WHERE effect_id = ?1 AND number = ?2",
                params![effect_id.as_str(), i64::from(*number), to_text(&attempt)],
            )
        }
        Mutation::CommandAnswered { row } => write(
            connection,
            "answer command",
            "INSERT INTO commands (command_id, method, digest, answer) VALUES (?1, ?2, ?3, ?4)",
            params![
                row.command_id.as_str(),
                row.method,
                row.digest.as_str(),
                row.answer
            ],
        ),
        Mutation::EnrollmentPut { enrollment } => {
            since_version_2(&read)?;
            let old = read.enrollment(&enrollment.enrollment_id)?;
            enrollment_moves(&read, old.as_ref(), enrollment)?;
            // A removed enrollment keeps its key, so a removed agent's key is never taken again.
            // The unique index is the second line.
            if let Some(key) = &enrollment.public_key
                && exists(
                    connection,
                    "read enrollments",
                    "SELECT 1 FROM enrollments WHERE public_key = ?1 AND enrollment_id <> ?2",
                    [key.as_str(), enrollment.enrollment_id.as_str()],
                )?
            {
                return Err(invariant("an agent key belongs to one enrollment"));
            }
            write(
                connection,
                "put enrollment",
                "INSERT INTO enrollments (enrollment_id, revision, state, public_key, record, \
                 added_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (enrollment_id) DO \
                 UPDATE SET revision = excluded.revision, state = excluded.state, \
                 public_key = excluded.public_key, record = excluded.record, \
                 added_at_ms = excluded.added_at_ms",
                params![
                    enrollment.enrollment_id.as_str(),
                    signed(enrollment.revision)?,
                    enrollment.state.name(),
                    enrollment.public_key.as_ref().map(|key| key.as_str()),
                    to_text(enrollment),
                    enrollment.added_at_ms
                ],
            )
        }
        Mutation::EnrollmentGrantInserted { grant } => {
            since_version_2(&read)?;
            if grant.revision.get() != 1 || grant.ended.is_some() {
                return Err(invariant("a grant starts live at revision 1"));
            }
            match &grant.origin {
                GrantOrigin::Enrollment { enrollment_id } if *enrollment_id == grant.agent_id => {}
                _ => {
                    return Err(invariant(
                        "an enrollment grant's origin is its agent's enrollment",
                    ));
                }
            }
            let scope = &grant.scope;
            if grant.tools[..] != [ToolName::CalendarList]
                || !scope.calendars.is_empty()
                || scope.window.is_some()
                || scope.fields.is_some()
                || scope.recipients.is_some()
                || scope.send_updates.is_some()
                || grant.term != GrantTerm::UntilRevoked
                || !grant.purpose.as_str().is_empty()
            {
                return Err(invariant(
                    "an enrollment grant gives the calendar list until revoked",
                ));
            }
            if read.agent(&grant.agent_id)?.is_none() {
                return Err(invariant("an enrollment grant belongs to a known agent"));
            }
            if not_approved(&read, &grant.agent_id)? {
                return Err(invariant("a grant belongs to an approved agent"));
            }
            // The unique index is the second line.
            if exists(
                connection,
                "read enrollment grants",
                "SELECT 1 FROM enrollment_grants WHERE agent_id = ?1",
                [grant.agent_id.as_str()],
            )? {
                return Err(invariant("an agent has one enrollment grant, ever"));
            }
            if exists(
                connection,
                "read grants",
                "SELECT 1 FROM grants WHERE grant_id = ?1",
                [grant.grant_id.as_str()],
            )? {
                return Err(invariant("a grant id is in one grant table"));
            }
            write(
                connection,
                "insert enrollment grant",
                "INSERT INTO enrollment_grants (grant_id, agent_id, revision, record) \
                 VALUES (?1, ?2, 1, ?3)",
                params![
                    grant.grant_id.as_str(),
                    grant.agent_id.as_str(),
                    to_text(grant)
                ],
            )
        }
        Mutation::ResultReleased { release } => {
            since_version_2(&read)?;
            release_guards(connection, &read, release)?;
            write(
                connection,
                "insert release",
                "INSERT INTO releases (release_id, request_id, subject_request_id, agent_id, kind, \
                 proof_id, grant_ids, held_result_id, result_digest, released_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    release.release_id.as_str(),
                    release.request_id.as_str(),
                    release.subject_request_id.as_str(),
                    release.agent_id.as_str(),
                    release.kind.name(),
                    release.proof_id.as_str(),
                    to_text(&release.grant_ids),
                    release.held_result_id.as_ref().map(Id::as_str),
                    release.result_digest.as_ref().map(|digest| digest.as_str()),
                    release.released_at_ms
                ],
            )
        }
        Mutation::HeldResultStored { held } => {
            since_version_2(&read)?;
            let request = known_request(&read, &held.request_id)?;
            let (kind, account_id) = match &request.row.action {
                Action::CalendarAvailability(a) => (ReleaseKind::Availability, &a.account_id),
                Action::CalendarRead(a) => (ReleaseKind::Events, &a.account_id),
                _ => {
                    return Err(invariant(
                        "only an availability or read request holds a result",
                    ));
                }
            };
            if request.row.request.agent_id != held.agent_id {
                return Err(invariant("a held result belongs to its request's agent"));
            }
            if request.row.request.status.state() != RequestState::Dispatching {
                return Err(invariant(
                    "a result is held only while its read is dispatching",
                ));
            }
            let attempt = match read.read_attempts(&held.request_id)?.pop() {
                Some(ReadAttemptRecord {
                    row,
                    finished: Some((_, ReadOutcome::Held)),
                }) => row,
                _ => {
                    return Err(invariant(
                        "a result is held after its last read attempt finished held",
                    ));
                }
            };
            // AD8: a read is never held under stale authority.
            let (authorization, _) = authorization_of(connection, &attempt.authorization_id)?;
            if authorization.state != AuthorizationState::Consumed {
                return Err(invariant("a held read's authorization is consumed"));
            }
            if !current_epochs(&read, &authorization.fence)? {
                return Err(invariant("a result is held only under the current epochs"));
            }
            if read.held_result_of(&held.request_id)?.is_some() {
                return Err(invariant("a request holds one result"));
            }
            if held.kind != kind {
                return Err(invariant("a held result's kind is its tool's"));
            }
            if held.account_id != *account_id {
                return Err(invariant("a held result's account is its request's"));
            }
            if held.purge_due_at_ms <= held.stored_at_ms {
                return Err(invariant("a held result is purged after it is stored"));
            }
            write(
                connection,
                "insert held result",
                "INSERT INTO held_results (held_result_id, request_id, agent_id, account_id, kind, \
                 bytes, stored_at_ms, purge_due_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    held.held_result_id.as_str(),
                    held.request_id.as_str(),
                    held.agent_id.as_str(),
                    held.account_id.as_str(),
                    held.kind.name(),
                    signed(held.bytes)?,
                    held.stored_at_ms,
                    held.purge_due_at_ms
                ],
            )
        }
        Mutation::HeldResultPurged {
            held_result_id,
            at_ms,
            cause,
        } => {
            since_version_2(&read)?;
            let held = read
                .held_result(held_result_id)?
                .ok_or(invariant("only a known held result is purged"))?;
            if held.purged.is_some() {
                return Err(invariant("a held result is purged once"));
            }
            write(
                connection,
                "purge held result",
                "UPDATE held_results SET purged_at_ms = ?2, purge_cause = ?3 \
                 WHERE held_result_id = ?1",
                params![held_result_id.as_str(), at_ms, cause.name()],
            )?;
            // AD5: the content goes with the purge. Replay and a backup copy have no row.
            write(
                connection,
                "delete held payload",
                "DELETE FROM held_result_payloads WHERE held_result_id = ?1",
                [held_result_id.as_str()],
            )
        }
        Mutation::ReadIntent { attempt } => {
            since_version_2(&read)?;
            let request = known_request(&read, &attempt.request_id)?;
            if !matches!(
                request.row.request.tool,
                ToolName::CalendarAvailability | ToolName::CalendarRead
            ) {
                return Err(invariant(
                    "a read attempt belongs to an availability or read request",
                ));
            }
            if request.row.request.status.state() != RequestState::Queued {
                return Err(invariant("a read attempt starts from queued"));
            }
            let (authorization, _) = authorization_of(connection, &attempt.authorization_id)?;
            if authorization.authorization.request_id != attempt.request_id {
                return Err(invariant(
                    "a read attempt's authorization is for its request",
                ));
            }
            if authorization.state != AuthorizationState::Consumed {
                return Err(invariant(
                    "a read attempt follows the consumption of its authorization",
                ));
            }
            let authorization_id = attempt.authorization_id.as_str();
            if exists(
                connection,
                "read attempts",
                "SELECT 1 FROM attempts WHERE authorization_id = ?1",
                [authorization_id],
            )? || exists(
                connection,
                "read read attempts",
                "SELECT 1 FROM read_attempts WHERE authorization_id = ?1",
                [authorization_id],
            )? {
                return Err(invariant("an authorization serves one attempt"));
            }
            let expected = match read.read_attempts(&attempt.request_id)?.pop() {
                None => Some(1),
                Some(last) => {
                    if last.finished.is_none() {
                        return Err(invariant(
                            "a read attempt starts after the last one finished",
                        ));
                    }
                    last.row.number.checked_add(1)
                }
            };
            if expected != Some(attempt.number) {
                return Err(invariant("read attempts are numbered from one, in order"));
            }
            write(
                connection,
                "insert read attempt",
                "INSERT INTO read_attempts (request_id, number, authorization_id, started_at_ms) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    attempt.request_id.as_str(),
                    i64::from(attempt.number),
                    authorization_id,
                    attempt.started_at_ms
                ],
            )
        }
        Mutation::ReadFinished {
            request_id,
            number,
            finished_at_ms,
            outcome,
        } => {
            since_version_2(&read)?;
            let attempt = read
                .read_attempts(request_id)?
                .into_iter()
                .find(|attempt| attempt.row.number == *number)
                .ok_or(invariant("only a started read attempt finishes"))?;
            if attempt.finished.is_some() {
                return Err(invariant("a read attempt finishes once"));
            }
            if *finished_at_ms < attempt.row.started_at_ms {
                return Err(invariant("a read attempt finishes after it starts"));
            }
            write(
                connection,
                "finish read attempt",
                "UPDATE read_attempts SET finished_at_ms = ?3, outcome = ?4 \
                 WHERE request_id = ?1 AND number = ?2",
                params![
                    request_id.as_str(),
                    i64::from(*number),
                    finished_at_ms,
                    outcome.name()
                ],
            )
        }
        Mutation::EffectEventRecorded {
            effect_id,
            event,
            notification,
            evidence_id,
            at_ms: _,
        } => {
            since_version_2(&read)?;
            let effect = read
                .effect(effect_id)?
                .ok_or(invariant("an effect event belongs to a reserved effect"))?;
            let request = known_request(&read, &effect.request_id)?;
            let dispatching = match request.row.request.status.state() {
                RequestState::Dispatching => true,
                RequestState::Reconciling => false,
                _ => {
                    return Err(invariant(
                        "an effect event is recorded while its request is dispatching or reconciling",
                    ));
                }
            };
            match (effect.tool, event) {
                (ToolName::ProposeDelete, Some(_)) => {
                    return Err(invariant("a delete records no event"));
                }
                (ToolName::ProposeDelete, None) => {}
                (_, None) => {
                    if !dispatching {
                        return Err(invariant(
                            "a reconcile answer records the event of its change",
                        ));
                    }
                }
                (_, Some(event)) => {
                    let target = crate::read::target_event_id(&effect, &request.row.action);
                    if target.as_deref() != Some(event.event_id.as_str()) {
                        return Err(invariant("an effect event is the event its change targets"));
                    }
                }
            }
            let event_id = event.as_ref().map(|e| e.event_id.as_str());
            let revision = event.as_ref().map(|e| e.revision.as_str());
            if dispatching {
                write(
                    connection,
                    "record effect event",
                    "UPDATE effects SET event_id_after = ?2, revision_after = ?3, \
                     notification = ?4, evidence_id_after = ?5 WHERE effect_id = ?1",
                    params![
                        effect_id.as_str(),
                        event_id,
                        revision,
                        notification.name(),
                        evidence_id.as_ref().map(Id::as_str)
                    ],
                )
            } else {
                // Ruling Q-5: a reconcile answer names no evidence and leaves the attempt's.
                if evidence_id.is_some() {
                    return Err(invariant("evidence is named only by an attempt's answer"));
                }
                write(
                    connection,
                    "record effect event",
                    "UPDATE effects SET event_id_after = ?2, revision_after = ?3, \
                     notification = ?4 WHERE effect_id = ?1",
                    params![effect_id.as_str(), event_id, revision, notification.name()],
                )
            }
        }
        Mutation::SystemProofRecorded { proof } => {
            since_version_2(&read)?;
            if let Some(request_id) = &proof.serves_request_id {
                known_request(&read, request_id)?;
            }
            if proof.action_kind != proof.record.action.kind() {
                return Err(invariant("a system proof's kind is its action's"));
            }
            write(
                connection,
                "record system proof",
                "INSERT INTO system_proofs (proof_id, action_kind, account_id, serves_request_id, \
                 action_digest, prover_kind, record, recorded_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    proof.proof_id.as_str(),
                    proof.action_kind.name(),
                    proof.account_id.as_str(),
                    proof.serves_request_id.as_ref().map(Id::as_str),
                    proof.action_digest.as_str(),
                    name_of(&proof.prover_kind),
                    to_text(&proof.record),
                    proof.recorded_at_ms
                ],
            )
        }
        Mutation::ResolutionCauseRecorded { effect_id, cause } => {
            since_version_2(&read)?;
            let effect = read
                .effect(effect_id)?
                .ok_or(invariant("a resolution cause belongs to a reserved effect"))?;
            let request = known_request(&read, &effect.request_id)?;
            if request.row.request.status.state() != RequestState::NeedsOwnerResolution {
                return Err(invariant(
                    "a resolution cause is recorded in needs_owner_resolution",
                ));
            }
            if read.resolution_cause(&effect.request_id)?.is_some() {
                return Err(invariant("a resolution cause is recorded once"));
            }
            let fits = match cause {
                ResolutionCause::CreatedFoundDiffers | ResolutionCause::CreatedFoundCancelled => {
                    effect.tool == ToolName::ProposeCreate
                }
                ResolutionCause::FoundChanged | ResolutionCause::FoundGone => matches!(
                    effect.tool,
                    ToolName::ProposeUpdate
                        | ToolName::ProposeInvitation
                        | ToolName::ProposeResponse
                ),
                ResolutionCause::AttemptDiffers => effect.tool != ToolName::ProposeDelete,
                ResolutionCause::ReadsFailed | ResolutionCause::AccountDisconnected => true,
            };
            if !fits {
                return Err(invariant("a resolution cause fits its change's tool"));
            }
            write(
                connection,
                "record resolution cause",
                "UPDATE effects SET resolution_cause = ?2 WHERE effect_id = ?1",
                params![effect_id.as_str(), cause.name()],
            )
        }
        Mutation::ObservationRecorded { observation } => {
            since_version_2(&read)?;
            known_request(&read, &observation.request_id)?;
            // Proof ids alone repeat: the row must serve this request.
            if !exists(
                connection,
                "read system proofs",
                "SELECT 1 FROM system_proofs WHERE proof_id = ?1 AND serves_request_id = ?2 \
                 AND prover_kind = 'isabelle' AND json_extract(record, '$.outcome') = 'permit'",
                [
                    observation.proof_id.as_str(),
                    observation.request_id.as_str(),
                ],
            )? {
                return Err(invariant(
                    "an observation rests on a permit of the Isabelle prover for its request",
                ));
            }
            let found = observation.outcome == ObservationOutcome::Found;
            if observation.revision.is_some() != found {
                return Err(invariant(
                    "an observation has a revision exactly when it found the event",
                ));
            }
            if observation.facts.is_some()
                && !(found && observation.purpose == ObservationPurpose::Observe)
            {
                return Err(invariant("only an observe that found the event has facts"));
            }
            if observation.matches_approved.is_some()
                && !(found && observation.purpose == ObservationPurpose::Reconcile)
            {
                return Err(invariant(
                    "only a reconcile that found the event says whether it matches",
                ));
            }
            write(
                connection,
                "insert observation",
                "INSERT INTO observations (observation_id, request_id, purpose, proof_id, \
                 account_id, calendar_id, event_id, outcome, revision, facts, matches_approved, \
                 evidence_id, observed_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    observation.observation_id.as_str(),
                    observation.request_id.as_str(),
                    observation.purpose.name(),
                    observation.proof_id.as_str(),
                    observation.account_id.as_str(),
                    observation.calendar_id.as_str(),
                    observation.event_id,
                    observation.outcome.name(),
                    observation.revision,
                    observation.facts.as_ref().map(to_text),
                    observation.matches_approved.map(i64::from),
                    observation.evidence_id.as_ref().map(Id::as_str),
                    observation.observed_at_ms
                ],
            )
        }
        Mutation::ProviderAccountPut { row } => {
            since_version_3(&read)?;
            // Checked before the insert, so the refusal is this rule and not the foreign key.
            if !exists(
                connection,
                "read accounts",
                "SELECT 1 FROM accounts WHERE account_id = ?1",
                [row.account_id.as_str()],
            )? {
                return Err(invariant("a provider account belongs to an account"));
            }
            let old = read.provider_account(&row.account_id)?;
            next_revision(
                old.as_ref().map(|o| o.revision),
                row.revision,
                "a provider account's revision rises by one",
            )?;
            if let Some(subject) = old.as_ref().and_then(|o| o.subject.as_ref())
                && row.subject.as_ref() != Some(subject)
            {
                return Err(invariant("a provider account's subject never changes"));
            }
            // The refusal names the rule only, never the refused text.
            if row
                .token_ref
                .as_deref()
                .is_some_and(|token_ref| !is_token_ref_of(token_ref, &row.account_id))
            {
                return Err(invariant("a token reference is the token's fixed name"));
            }
            // A subject another account holds is refused by the unique index (D.8.2: the core checks first).
            write(
                connection,
                "put provider account",
                "INSERT INTO provider_accounts (account_id, revision, subject, record) \
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT (account_id) DO UPDATE SET \
                 revision = excluded.revision, subject = excluded.subject, record = excluded.record",
                params![
                    row.account_id.as_str(),
                    signed(row.revision)?,
                    row.subject,
                    to_text(row)
                ],
            )
        }
        Mutation::ProviderCalendarPut { row } => {
            since_version_3(&read)?;
            if read.provider_account(&row.account_id)?.is_none() {
                return Err(invariant(
                    "a provider calendar belongs to a provider account",
                ));
            }
            let old = read.provider_calendar(&CalendarRef {
                account_id: row.account_id.clone(),
                calendar_id: row.calendar_id.clone(),
            })?;
            next_revision(
                old.as_ref().map(|o| o.revision),
                row.revision,
                "a provider calendar's revision rises by one",
            )?;
            if old
                .as_ref()
                .is_some_and(|o| o.provider_calendar_id != row.provider_calendar_id)
            {
                return Err(invariant("a provider calendar keeps Google's id"));
            }
            // A second calendar id for one Google id in one account is refused by the unique index.
            write(
                connection,
                "put provider calendar",
                "INSERT INTO provider_calendars (account_id, calendar_id, provider_calendar_id, \
                 revision, record) VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (account_id, calendar_id) DO UPDATE SET \
                 provider_calendar_id = excluded.provider_calendar_id, \
                 revision = excluded.revision, record = excluded.record",
                params![
                    row.account_id.as_str(),
                    row.calendar_id.as_str(),
                    row.provider_calendar_id,
                    signed(row.revision)?,
                    to_text(row)
                ],
            )
        }
    }
}

/// Whether a fence's epochs equal the counters now (AD8).
fn current_epochs(read: &ReadTx<'_>, fence: &crate::rows::Fence) -> Result<bool, StoreFault> {
    let counters = read.counters()?;
    Ok(fence.pause_epoch == counters.pause_epoch
        && fence.revocation_epoch == counters.revocation_epoch)
}

/// The guards of `ResultReleased` (A.4.3).
fn release_guards(
    connection: &Connection,
    read: &ReadTx<'_>,
    release: &ReleaseRow,
) -> Result<(), StoreFault> {
    let releasing = known_request(read, &release.request_id)?;
    if releasing.row.request.agent_id != release.agent_id {
        return Err(invariant("a release belongs to its request's agent"));
    }
    if releasing.row.request.status.state() != RequestState::ProvingFreshPermit {
        return Err(invariant("a result is released from proving_fresh_permit"));
    }
    if read.release_of(&release.request_id)?.is_some() {
        return Err(invariant("a request releases once"));
    }
    let subject = read
        .request(&release.subject_request_id)?
        .ok_or(invariant("a release names a known subject"))?;
    if subject.row.request.agent_id != release.agent_id {
        return Err(invariant("a release's subject belongs to its agent"));
    }
    if not_approved(read, &release.agent_id)? {
        return Err(invariant("a release goes to an approved agent"));
    }
    // Proof ids alone repeat: the proof is the newest row of the releasing request.
    let proof = read
        .latest_proof_of(&release.request_id)?
        .filter(|proof| proof.report.proof_id == release.proof_id)
        .ok_or(invariant("a release names its request's newest proof"))?;
    if proof.report.purpose != ProofPurpose::FreshPermit
        || proof.report.outcome != ProofOutcome::Permit
        || proof.prover != ProverKind::Isabelle
    {
        return Err(invariant(
            "a release rests on a fresh permit of the Isabelle prover",
        ));
    }
    if proof.authorizing_grants != release.grant_ids {
        return Err(invariant("a release's grants are its proof's"));
    }
    // AD8: a result is never released under stale authority.
    if !current_epochs(read, &proof.fence)? {
        return Err(invariant(
            "a result is released only under the current epochs",
        ));
    }
    grants_of(
        read,
        &release.agent_id,
        &release.grant_ids,
        "a released grant belongs to the agent",
    )?;
    if release.grant_ids.is_empty() != (release.kind == ReleaseKind::Effect) {
        return Err(invariant("only an effect is released without grants"));
    }
    match (release.kind, &releasing.row.action) {
        (ReleaseKind::Calendars, Action::CalendarList(_)) => {
            if release.subject_request_id != release.request_id {
                return Err(invariant("a calendar list releases its own result"));
            }
        }
        (ReleaseKind::Calendars, _) | (_, Action::CalendarList(_)) => {
            return Err(invariant(
                "a calendar list releases calendars, and only it does",
            ));
        }
        (_, Action::RequestResult(arguments)) => {
            if arguments.request_id != release.subject_request_id {
                return Err(invariant("a result request releases the result it names"));
            }
        }
        _ => {
            return Err(invariant(
                "a result is released by a calendar list or a result request",
            ));
        }
    }
    let subject_tool = subject.row.request.tool;
    match release.kind {
        ReleaseKind::Calendars => {}
        ReleaseKind::Availability | ReleaseKind::Events => {
            let tool = if release.kind == ReleaseKind::Availability {
                ToolName::CalendarAvailability
            } else {
                ToolName::CalendarRead
            };
            if subject_tool != tool {
                return Err(invariant("a held kind is its subject's tool's"));
            }
            let held = read.held_result_of(&release.subject_request_id)?;
            let named = held.is_some_and(|held| {
                held.row.kind == release.kind
                    && held.purged.is_none()
                    && release.held_result_id.as_ref() == Some(&held.row.held_result_id)
            });
            if !named {
                return Err(invariant(
                    "a release names the unpurged held result of its subject",
                ));
            }
        }
        ReleaseKind::Effect => {
            if !matches!(
                subject_tool,
                ToolName::ProposeCreate
                    | ToolName::ProposeUpdate
                    | ToolName::ProposeInvitation
                    | ToolName::ProposeResponse
                    | ToolName::ProposeDelete
            ) {
                return Err(invariant("an effect is released for a change"));
            }
            if !matches!(
                subject.row.request.status.state(),
                RequestState::Applied | RequestState::Reconciled
            ) {
                return Err(invariant("an effect is released once applied"));
            }
            if !exists(
                connection,
                "read effects",
                "SELECT 1 FROM effects WHERE request_id = ?1 AND notification IS NOT NULL",
                [release.subject_request_id.as_str()],
            )? {
                return Err(invariant(
                    "an effect is released once its event is recorded",
                ));
            }
        }
    }
    let held_kind = matches!(
        release.kind,
        ReleaseKind::Availability | ReleaseKind::Events
    );
    if release.held_result_id.is_some() != held_kind {
        return Err(invariant(
            "a release names a held result exactly for availability and events",
        ));
    }
    if release.result_digest.is_some() == held_kind {
        return Err(invariant(
            "a release names a result digest exactly for calendars and an effect",
        ));
    }
    Ok(())
}

/// Refuses a mutation of store version 2 on an older store, so it never reaches a missing table.
fn since_version_2(read: &ReadTx<'_>) -> Result<(), StoreFault> {
    if read.schema_at_least(2)? {
        Ok(())
    } else {
        Err(invariant("this change needs store version 2"))
    }
}

/// Refuses a mutation of store version 3 on an older store, so it never reaches a missing table.
fn since_version_3(read: &ReadTx<'_>) -> Result<(), StoreFault> {
    if read.schema_at_least(3)? {
        Ok(())
    } else {
        Err(invariant("this change needs store version 3"))
    }
}

/// The fixed name of an account's refresh token in the token store.
const TOKEN_REF_PREFIX: &str = "refresh-token-v1.";

/// Whether a token reference is `refresh-token-v1.` followed by the account id.
fn is_token_ref_of(token_ref: &str, account_id: &Id) -> bool {
    token_ref
        .strip_prefix(TOKEN_REF_PREFIX)
        .is_some_and(|rest| rest == account_id.as_str())
}

/// Whether, at store version 2, the agent has an enrollment that is not approved (G4, G5, G8).
/// A seeded agent has none.
fn not_approved(read: &ReadTx<'_>, agent_id: &Id) -> Result<bool, StoreFault> {
    if !read.schema_at_least(2)? {
        return Ok(false);
    }
    Ok(read
        .enrollment(agent_id)?
        .is_some_and(|enrollment| enrollment.state != EnrollmentState::Approved))
}

/// The guards of `EnrollmentPut` on the stored row, if any, and the new one.
fn enrollment_moves(
    read: &ReadTx<'_>,
    old: Option<&EnrollmentRow>,
    new: &EnrollmentRow,
) -> Result<(), StoreFault> {
    let Some(old) = old else {
        if new.state != EnrollmentState::Pending
            || new.revision != 1
            || new.public_key.is_some()
            || new.key_proven_at_ms.is_some()
            || new.approved_at_ms.is_some()
            || new.removed_at_ms.is_some()
        {
            return Err(invariant(
                "an enrollment starts pending at revision 1 with no key",
            ));
        }
        if read.agent(&new.enrollment_id)?.is_some() {
            return Err(invariant("an enrollment never takes a known agent's id"));
        }
        return Ok(());
    };
    if new.revision != old.revision + 1 {
        return Err(invariant("an enrollment's revision rises by one"));
    }
    if new.registered_name != old.registered_name
        || new.client != old.client
        || new.destination != old.destination
        || new.added_at_ms != old.added_at_ms
    {
        return Err(invariant(
            "an enrollment's name, client, destination and added time never change",
        ));
    }
    // R-1: the approval time is set in the move pending to approved and kept by every other
    // move. A pending row has none (a new row starts without it and no other move sets it), so
    // this also keeps a set approval time unchanged.
    let approval = old.state == EnrollmentState::Pending && new.state == EnrollmentState::Approved;
    if !approval && new.approved_at_ms != old.approved_at_ms {
        return Err(invariant("an approval time is set exactly at the approval"));
    }
    if new.removed_at_ms.is_some() != (new.state == EnrollmentState::Removed) {
        return Err(invariant("a removal time is set exactly at the removal"));
    }
    // R-2: a key is replaced while pending, never taken away.
    if old.public_key.is_some() && new.public_key.is_none() {
        return Err(invariant("a key is replaced, never taken away"));
    }
    let same_key = new.public_key == old.public_key;
    let new_key =
        old.state == EnrollmentState::Pending && new.state == EnrollmentState::Pending && !same_key;
    if new_key {
        if new.key_proven_at_ms.is_none() {
            return Err(invariant("a new key has its proof time"));
        }
    } else if new.key_proven_at_ms != old.key_proven_at_ms {
        return Err(invariant("a proof time changes only with the key"));
    }
    match (old.state, new.state) {
        (EnrollmentState::Pending, EnrollmentState::Pending) => Ok(()),
        (EnrollmentState::Pending, EnrollmentState::Approved) => {
            if new.public_key.is_none() || !same_key {
                return Err(invariant("an approval keeps the proven key"));
            }
            if new.approved_at_ms.is_none() {
                return Err(invariant("an approval has its time"));
            }
            if read.agent(&new.enrollment_id)?.is_none() {
                return Err(invariant("an approved enrollment has its agent"));
            }
            Ok(())
        }
        (EnrollmentState::Pending | EnrollmentState::Approved, EnrollmentState::Removed) => {
            if !same_key {
                return Err(invariant("a removal keeps the key"));
            }
            Ok(())
        }
        _ => Err(invariant(
            "an enrollment moves from pending to approved or removed, and from approved to removed",
        )),
    }
}

/// Whether a query finds a row.
fn exists<P: rusqlite::Params>(
    connection: &Connection,
    op: &'static str,
    sql: &str,
    params: P,
) -> Result<bool, StoreFault> {
    let mut statement = connection
        .prepare_cached(sql)
        .map_err(|e| sql_fault(op, &e))?;
    statement.exists(params).map_err(|e| sql_fault(op, &e))
}

/// Runs one projection write.
fn write<P: rusqlite::Params>(
    connection: &Connection,
    op: &'static str,
    sql: &str,
    params: P,
) -> Result<(), StoreFault> {
    let mut statement = connection
        .prepare_cached(sql)
        .map_err(|e| sql_fault(op, &e))?;
    statement.execute(params).map_err(|e| sql_fault(op, &e))?;
    Ok(())
}

/// The schema version of the database.
pub(crate) fn user_version(connection: &Connection) -> Result<u32, StoreFault> {
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| sql_fault("read user_version", &e))?;
    u32::try_from(version).map_err(|_| invariant("the schema version is a small count"))
}

/// A count as SQLite stores it.
fn signed(value: u64) -> Result<i64, StoreFault> {
    i64::try_from(value).map_err(|_| invariant("a count fits in 63 bits"))
}

/// A new record starts at revision 1; a changed one rises by one.
fn next_revision(old: Option<u64>, new: u64, what: &'static str) -> Result<(), StoreFault> {
    if new == old.unwrap_or(0) + 1 {
        Ok(())
    } else {
        Err(invariant(what))
    }
}

/// Whether each re-proof count stayed or rose.
fn never_lower(old: Reproofs, new: Reproofs) -> bool {
    new.classification >= old.classification && new.fresh_permit >= old.fresh_permit
}

/// The Unix milliseconds of a contract timestamp.
fn millis(timestamp: &Timestamp) -> Result<i64, StoreFault> {
    timestamp
        .unix_millis()
        .ok_or(invariant("a timestamp names a real instant"))
}

/// The contract timestamp of Unix milliseconds.
fn timestamp(ms: i64) -> Result<Timestamp, StoreFault> {
    let ms = u64::try_from(ms).map_err(|_| invariant("a time is after 1970"))?;
    if ms > crate::time::MAX_TIMESTAMP_MS {
        return Err(invariant("a time is before the year 10000"));
    }
    Ok(crate::time::format_timestamp(ms))
}

/// A request that must exist.
fn known_request(
    read: &ReadTx<'_>,
    request_id: &Id,
) -> Result<crate::rows::RequestRecord, StoreFault> {
    read.request(request_id)?
        .ok_or(invariant("the request exists"))
}

/// Checks that every id names a grant of `agent_id`.
fn grants_of(
    read: &ReadTx<'_>,
    agent_id: &Id,
    grant_ids: &[Id],
    what: &'static str,
) -> Result<(), StoreFault> {
    for grant_id in grant_ids {
        if read.grant_agent(grant_id)?.as_deref() != Some(agent_id.as_str()) {
            return Err(invariant(what));
        }
    }
    Ok(())
}

/// An authorization with its expiry in milliseconds.
fn authorization_of(
    connection: &Connection,
    authorization_id: &Id,
) -> Result<(crate::rows::AuthorizationRecord, i64), StoreFault> {
    let read = ReadTx::new(connection);
    let record = read
        .authorization(authorization_id)?
        .ok_or(invariant("the authorization exists"))?;
    let expires = millis(&record.authorization.expires_at)?;
    Ok((record, expires))
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::owner::{GrantEndReason, LifecycleStatus};

    use fabric_desktop_contracts::scalar::Digest;

    use super::*;
    use crate::mutation::{Counter, SessionEndReason, VoidReason};
    use fabric_desktop_contracts::common::{CalendarRef, EventRef};

    use crate::rows::{
        EffectRow, HeldResultRow, Notification, ObservationRow, ObservedEvent, ProviderAccountRow,
        ProviderCalendarRow, PurgeCause, ReadAttemptRow, RequestRow, SessionRow, SystemAction,
        SystemActionKind, SystemProofRecord, SystemProofRow,
    };
    use crate::testing::{self, T0, TempDir, id, refused_with};
    use crate::tx::Committed;
    use crate::{Store, TxError};

    const CREATE: &str = "fabric_calendar_propose_create";

    fn apply(store: &mut Store, mutations: Vec<Mutation>) -> Result<(), &'static str> {
        match testing::apply_all(store, T0, mutations) {
            Ok(_) => Ok(()),
            result => Err(refused_with(result)),
        }
    }

    fn moved(request: &str, revision: u64, state: &str) -> Mutation {
        Mutation::RequestMoved {
            request_id: id(request),
            revision,
            status: testing::status(state),
            at_ms: T0,
            due_at_ms: Some(T0),
            undecided_cause: None,
        }
    }

    fn ended(grant: &str, revision: u64) -> Mutation {
        Mutation::GrantEnded {
            grant_id: id(grant),
            revision,
            end: GrantEnd {
                at: testing::ts(T0),
                reason: GrantEndReason::RevokedByOwner,
            },
        }
    }

    #[test]
    fn a_request_moves_only_along_the_lifecycle() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        assert_eq!(
            apply(&mut store, vec![moved("request-1", 2, "queued")]),
            Err("a request moves only along the lifecycle")
        );
        apply(&mut store, vec![moved("request-1", 2, "validating")]).unwrap();
        let record = store
            .read(|r| r.request(&id("request-1")))
            .unwrap()
            .unwrap();
        assert_eq!(record.row.request.status, testing::status("validating"));
        assert_eq!(record.row.request.revision.get(), 2);
        store.verify_replay().unwrap();
    }

    #[test]
    fn a_revision_never_skips() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        assert_eq!(
            apply(&mut store, vec![moved("request-1", 3, "validating")]),
            Err("a request's revision rises by one")
        );
        assert_eq!(
            apply(&mut store, vec![ended("grant-1", 3)]),
            Err("a grant's revision rises by one")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::AgentPut {
                    agent: testing::agent("agent-1", 3)
                }]
            ),
            Err("an agent's revision rises by one")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::AccountPut {
                    account: testing::account("account-2", 2)
                }]
            ),
            Err("an account's revision rises by one")
        );
    }

    #[test]
    fn an_ended_grant_never_changes() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        apply(&mut store, vec![ended("grant-1", 2)]).unwrap();
        assert_eq!(
            apply(&mut store, vec![ended("grant-1", 3)]),
            Err("an ended grant never changes")
        );
        let grant = store.read(|r| r.grant(&id("grant-1"))).unwrap().unwrap();
        assert_eq!(grant.revision.get(), 2);
        assert!(store.read(|r| r.live_grants()).unwrap().len() == 1);
    }

    /// The world with `request-1` queued under an authorization issued at `T0` in run 1.
    fn queued(dir: &TempDir) -> Store {
        let mut store = testing::world(dir);
        apply(
            &mut store,
            vec![
                Mutation::AuthorizationIssued {
                    record: testing::authorization(
                        "auth-1",
                        "request-1",
                        "agent-1",
                        "grant-1",
                        1,
                        T0,
                    ),
                },
                Mutation::EffectReserved {
                    effect: testing::effect("effect-1", "request-1", CREATE),
                },
            ],
        )
        .unwrap();
        store
    }

    fn consumed(at_ms: i64) -> Mutation {
        Mutation::AuthorizationConsumed {
            authorization_id: id("auth-1"),
            at_ms,
        }
    }

    #[test]
    fn an_authorization_is_consumed_once() {
        let dir = TempDir::new();
        let mut store = queued(&dir);
        apply(&mut store, vec![consumed(T0 + 1)]).unwrap();
        assert_eq!(
            apply(&mut store, vec![consumed(T0 + 2)]),
            Err("an authorization is consumed once")
        );
        let record = store
            .read(|r| r.authorization(&id("auth-1")))
            .unwrap()
            .unwrap();
        assert_eq!(record.state, AuthorizationState::Consumed);
        assert_eq!(record.authorization.consumed_at, Some(testing::ts(T0 + 1)));
        store.verify_replay().unwrap();
    }

    #[test]
    fn an_expired_authorization_is_never_consumed() {
        let dir = TempDir::new();
        let mut store = queued(&dir);
        assert_eq!(
            apply(&mut store, vec![consumed(T0 + 60_000)]),
            Err("an expired authorization is never consumed")
        );
        apply(&mut store, vec![consumed(T0 + 59_999)]).unwrap();
    }

    #[test]
    fn an_authorization_of_another_run_is_never_consumed() {
        let dir = TempDir::new();
        let mut store = queued(&dir);
        apply(
            &mut store,
            vec![Mutation::RunStarted {
                run_id: 2,
                at_ms: T0,
            }],
        )
        .unwrap();
        assert_eq!(
            apply(&mut store, vec![consumed(T0 + 1)]),
            Err("an authorization of another run is never consumed")
        );
    }

    #[test]
    fn a_voided_authorization_is_never_consumed_or_voided_again() {
        let dir = TempDir::new();
        let mut store = queued(&dir);
        let void = || Mutation::AuthorizationVoided {
            authorization_id: id("auth-1"),
            at_ms: T0,
            reason: VoidReason::FenceChanged,
        };
        apply(&mut store, vec![void()]).unwrap();
        assert_eq!(
            apply(&mut store, vec![consumed(T0 + 1)]),
            Err("a voided authorization is never consumed")
        );
        assert_eq!(
            apply(&mut store, vec![void()]),
            Err("only an unused authorization is voided")
        );
    }

    #[test]
    fn an_authorization_is_issued_in_the_current_run_on_its_agents_grants() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let issue = |record| Mutation::AuthorizationIssued { record };
        assert_eq!(
            apply(
                &mut store,
                vec![issue(testing::authorization(
                    "auth-1",
                    "request-1",
                    "agent-1",
                    "grant-1",
                    2,
                    T0
                ))]
            ),
            Err("an authorization is issued in the current run")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![issue(testing::authorization(
                    "auth-1",
                    "request-1",
                    "agent-1",
                    "grant-2",
                    1,
                    T0
                ))]
            ),
            Err("an authorization rests on grants of its agent")
        );
        let mut two = testing::authorization("auth-1", "request-1", "agent-1", "grant-1", 1, T0);
        two.grant_ids = vec![id("grant-2"), id("grant-1")];
        assert_eq!(
            apply(&mut store, vec![issue(two)]),
            Err("an authorization names its first grant")
        );
    }

    #[test]
    fn a_dispatch_intent_needs_the_consumption_of_its_authorization() {
        let dir = TempDir::new();
        let mut store = queued(&dir);
        let intent = |number| Mutation::DispatchIntent {
            attempt: testing::attempt("effect-1", "auth-1", number, T0 + 1),
        };
        assert_eq!(
            apply(&mut store, vec![intent(1)]),
            Err("an attempt follows the consumption of its authorization")
        );
        assert_eq!(
            apply(&mut store, vec![consumed(T0 + 1), intent(2)]),
            Err("attempts are numbered from one, in order")
        );
        apply(&mut store, vec![consumed(T0 + 1), intent(1)]).unwrap();
        let effect = store
            .read(|r| r.effect_of(&id("request-1")))
            .unwrap()
            .unwrap();
        assert_eq!(
            (effect.attempts_started, effect.first_attempt_at_ms),
            (1, Some(T0 + 1))
        );
        apply(
            &mut store,
            vec![Mutation::AttemptFinished {
                effect_id: id("effect-1"),
                number: 1,
                finished_at_ms: T0 + 2,
                outcome: fabric_desktop_contracts::owner::AttemptOutcome::Applied,
            }],
        )
        .unwrap();
        let attempts = store.read(|r| r.attempts(&id("effect-1"))).unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].attempt.finished_at, Some(testing::ts(T0 + 2)));
        store.verify_replay().unwrap();
    }

    #[test]
    fn a_counter_never_decreases() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let raise = |to| Mutation::CounterRaised {
            counter: Counter::RevocationEpoch,
            to,
        };
        apply(&mut store, vec![raise(2)]).unwrap();
        assert_eq!(
            apply(&mut store, vec![raise(1)]),
            Err("a counter never decreases")
        );
        assert_eq!(store.read(|r| r.counters()).unwrap().revocation_epoch, 2);
    }

    #[test]
    fn a_relied_grant_belongs_to_the_requests_agent() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let relied = |grant: &str| Mutation::ReliedGrantSet {
            request_id: id("request-1"),
            grant_ids: vec![id(grant)],
        };
        assert_eq!(
            apply(&mut store, vec![relied("grant-2")]),
            Err("a relied grant belongs to the request's agent")
        );
        assert_eq!(
            apply(&mut store, vec![relied("grant-unknown")]),
            Err("a relied grant belongs to the request's agent")
        );
        apply(&mut store, vec![relied("grant-1")]).unwrap();
        let record = store
            .read(|r| r.request(&id("request-1")))
            .unwrap()
            .unwrap();
        assert_eq!(record.relied_grant_ids, vec![id("grant-1")]);
    }

    fn reserve(effect: EffectRow) -> Mutation {
        Mutation::EffectReserved { effect }
    }

    #[test]
    fn only_a_create_reserves_its_event_id_and_always() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let mut create = testing::effect("effect-1", "request-1", CREATE);
        create.provider_event_id = None;
        assert_eq!(
            apply(&mut store, vec![reserve(create)]),
            Err("only a create reserves its event id, always")
        );
        let delete = "fabric_calendar_propose_delete";
        apply(
            &mut store,
            vec![Mutation::RequestInserted {
                row: testing::request("request-3", "agent-1", delete),
                due_at_ms: None,
            }],
        )
        .unwrap();
        let mut with_id = testing::effect("effect-3", "request-3", delete);
        with_id.provider_event_id = Some("fabriccreated0003".to_owned());
        assert_eq!(
            apply(&mut store, vec![reserve(with_id)]),
            Err("only a create reserves its event id, always")
        );
        apply(
            &mut store,
            vec![
                reserve(testing::effect("effect-1", "request-1", CREATE)),
                reserve(testing::effect("effect-3", "request-3", delete)),
            ],
        )
        .unwrap();
    }

    #[test]
    fn a_profile_version_never_touches_the_profiles_revision() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let profile = |version: u64| -> fabric_desktop_contracts::owner::CustomProfile {
            testing::from(serde_json::json!({
                "profile_id": "custom-0011223344556677",
                "name": "Mine",
                "version": version,
                "rows": fabric_desktop_contracts::owner::ProfileRows::CAREFUL,
            }))
        };
        apply(
            &mut store,
            vec![Mutation::ProfileVersionAdded {
                profile: profile(1),
                at_ms: T0,
            }],
        )
        .unwrap();
        let profiles = store.read(|r| r.profiles()).unwrap();
        assert_eq!(profiles.revision.get(), 0);
        assert_eq!(profiles.items.len(), 3);
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::ProfileVersionAdded {
                    profile: profile(3),
                    at_ms: T0,
                }]
            ),
            Err("a profile's version rises by one")
        );
        let set = |revision| Mutation::ProfileStateSet {
            active_profile_id: id("custom-0011223344556677"),
            active_version: 1,
            revision,
        };
        assert_eq!(
            apply(&mut store, vec![set(2)]),
            Err("the profiles revision rises by one")
        );
        apply(&mut store, vec![set(1)]).unwrap();
        let (active, version, rows) = store.read(|r| r.active_profile()).unwrap();
        assert_eq!(
            (active.as_str(), version, rows),
            (
                "custom-0011223344556677",
                1,
                fabric_desktop_contracts::owner::ProfileRows::CAREFUL
            )
        );
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::ProfileStateSet {
                    active_profile_id: id("custom-unknown"),
                    active_version: 1,
                    revision: 2,
                }]
            ),
            Err("the active profile exists")
        );
    }

    #[test]
    fn a_session_starts_live_in_the_current_run_and_ends_once() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let session = |run_id| SessionRow {
            session_id: id("session-1"),
            agent_id: id("agent-1"),
            run_id,
            started_at_ms: T0,
            ended: None,
        };
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::SessionStarted {
                    session: session(2)
                }]
            ),
            Err("a session starts in the current run")
        );
        apply(
            &mut store,
            vec![Mutation::SessionStarted {
                session: session(1),
            }],
        )
        .unwrap();
        let end = || Mutation::SessionEnded {
            session_id: id("session-1"),
            at_ms: T0,
            reason: SessionEndReason::Replaced,
        };
        apply(&mut store, vec![end()]).unwrap();
        assert_eq!(
            apply(&mut store, vec![end()]),
            Err("only a live session ends")
        );
        let row = store
            .read(|r| r.session(&id("session-1")))
            .unwrap()
            .unwrap();
        assert_eq!(row.ended, Some((T0, SessionEndReason::Replaced)));
    }

    #[test]
    fn re_proof_counts_never_decrease() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let schedule = |classification, fresh_permit| Mutation::RequestScheduled {
            request_id: id("request-1"),
            due_at_ms: None,
            reproofs: crate::rows::Reproofs {
                classification,
                fresh_permit,
            },
        };
        apply(&mut store, vec![schedule(1, 2)]).unwrap();
        assert_eq!(
            apply(&mut store, vec![schedule(0, 2)]),
            Err("re-proof counts never decrease")
        );
    }

    #[test]
    fn a_pending_request_carries_its_card_and_its_decision() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let pending: LifecycleStatus = testing::from(serde_json::json!({
            "state": "pending_approval",
            "approval_expires_at": testing::ts(T0 + 86_400_000),
        }));
        let card: fabric_desktop_contracts::owner::ApprovalCard =
            testing::from(serde_json::json!({
                "scope": {
                    "calendars": [{ "account_id": "account-1", "calendar_id": "calendar-1" }],
                    "window": null, "fields": null, "recipients": null, "send_updates": null,
                },
                "proposed_duration": { "kind": "one_request" },
                "insufficiency": { "rule": "needs_approval", "explanation": "Ask.",
                                   "proof_id": "proof-1" },
                "expires_at": testing::ts(T0 + 86_400_000),
            }));
        let approval: fabric_desktop_contracts::owner::Approval =
            testing::from(serde_json::json!({
                "decision": "deny",
                "command_id": "command-1",
                "decided_at": testing::ts(T0),
                "approval_digest": testing::digest('f'),
                "scope": null, "duration": null, "effective_request_digest": null,
                "grant_id": null,
            }));
        let record = |approval| Mutation::ApprovalRecorded {
            request_id: id("request-1"),
            approval,
        };
        assert_eq!(
            apply(&mut store, vec![record(approval.clone())]),
            Err("only a pending request is decided")
        );
        let to_pending = Mutation::RequestMoved {
            request_id: id("request-1"),
            revision: 4,
            status: pending,
            at_ms: T0,
            due_at_ms: Some(T0 + 86_400_000),
            undecided_cause: None,
        };
        let path = || {
            vec![
                moved("request-1", 2, "validating"),
                moved("request-1", 3, "proving_classification"),
            ]
        };
        let mut without_card = path();
        without_card.push(to_pending.clone());
        assert!(matches!(
            testing::apply_all(&mut store, T0, without_card),
            Err(TxError::Fault(crate::StoreFault::Sql { .. }))
        ));
        let mut with_card = path();
        with_card.push(Mutation::CardOpened {
            request_id: id("request-1"),
            card,
            opened_at_ms: T0,
        });
        with_card.push(to_pending);
        with_card.push(record(approval.clone()));
        apply(&mut store, with_card).unwrap();
        let request = store
            .read(|r| r.request(&id("request-1")))
            .unwrap()
            .unwrap();
        assert_eq!(request.card_expires_at_ms, Some(T0 + 86_400_000));
        assert_eq!(request.approval, Some(approval));
        assert_eq!(store.read(|r| r.count_cards(&id("agent-1"))).unwrap(), 1);
        store.verify_replay().unwrap();
    }

    #[test]
    fn a_grant_belongs_to_its_origin_requests_agent() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::GrantInserted {
                    grant: testing::grant("grant-3", "agent-1", "request-2"),
                }]
            ),
            Err("a grant belongs to its origin request's agent")
        );
    }

    #[test]
    fn recipient_sets_rise_by_one_and_stay_deleted() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let set = |revision: u64| -> fabric_desktop_contracts::owner::RecipientSet {
            testing::from(serde_json::json!({
                "recipient_set_id": "set-1",
                "revision": revision,
                "source": { "kind": "local" },
                "definition": { "name": "Team", "members": [], "domains": ["example.com"] },
            }))
        };
        let add = |revision| Mutation::RecipientSetVersionAdded {
            set: set(revision),
            at_ms: T0,
        };
        apply(&mut store, vec![add(1), add(2)]).unwrap();
        assert_eq!(
            apply(&mut store, vec![add(4)]),
            Err("a recipient set's revision rises by one")
        );
        assert_eq!(
            store.read(|r| r.recipient_set(&id("set-1"))).unwrap(),
            Some(set(2))
        );
        let delete = || Mutation::RecipientSetDeleted {
            recipient_set_id: id("set-1"),
            at_ms: T0,
        };
        apply(&mut store, vec![delete()]).unwrap();
        assert_eq!(
            apply(&mut store, vec![delete()]),
            Err("only a current recipient set is deleted")
        );
        assert_eq!(
            apply(&mut store, vec![add(3)]),
            Err("a deleted recipient set stays deleted")
        );
        assert!(store.read(|r| r.recipient_sets()).unwrap().is_empty());
        store.verify_replay().unwrap();
    }

    /// A new enrollment of `enrollment_id`: pending, revision 1, no key.
    fn pending(enrollment_id: &str) -> EnrollmentRow {
        EnrollmentRow {
            enrollment_id: id(enrollment_id),
            revision: 1,
            registered_name: fabric_desktop_contracts::scalar::Label::new("New agent").unwrap(),
            destination: testing::from(serde_json::json!({
                "kind": "cloud", "processor": "Anthropic"
            })),
            client: fabric_desktop_contracts::owner::AgentClient::ClaudeCode,
            state: EnrollmentState::Pending,
            public_key: None,
            added_at_ms: T0,
            key_proven_at_ms: None,
            approved_at_ms: None,
            removed_at_ms: None,
        }
    }

    fn key(fill: char) -> fabric_desktop_contracts::scalar::PublicKey {
        fabric_desktop_contracts::scalar::PublicKey::new(format!(
            "ed25519:{}",
            fill.to_string().repeat(64)
        ))
        .unwrap()
    }

    /// The next revision of `row`, pending with the key `fill` proved at `T0 + 1`.
    fn proved(row: &EnrollmentRow, fill: char) -> EnrollmentRow {
        EnrollmentRow {
            revision: row.revision + 1,
            public_key: Some(key(fill)),
            key_proven_at_ms: Some(T0 + 1),
            ..row.clone()
        }
    }

    /// The next revision of `row`, approved at `T0 + 2`.
    fn approved(row: &EnrollmentRow) -> EnrollmentRow {
        EnrollmentRow {
            revision: row.revision + 1,
            state: EnrollmentState::Approved,
            approved_at_ms: Some(T0 + 2),
            ..row.clone()
        }
    }

    /// The next revision of `row`, removed at `T0 + 3`.
    fn removed(row: &EnrollmentRow) -> EnrollmentRow {
        EnrollmentRow {
            revision: row.revision + 1,
            state: EnrollmentState::Removed,
            removed_at_ms: Some(T0 + 3),
            ..row.clone()
        }
    }

    fn put(row: &EnrollmentRow) -> Mutation {
        Mutation::EnrollmentPut {
            enrollment: row.clone(),
        }
    }

    /// The list grant `grant_id` of `agent_id`, whose origin names `origin`.
    fn list_grant(
        grant_id: &str,
        agent_id: &str,
        origin: &str,
    ) -> fabric_desktop_contracts::owner::Grant {
        testing::from(serde_json::json!({
            "grant_id": grant_id,
            "revision": 1,
            "agent_id": agent_id,
            "purpose": "",
            "tools": ["fabric_calendar_list"],
            "scope": {
                "calendars": [], "window": null, "fields": null, "recipients": null,
                "send_updates": null,
            },
            "term": { "kind": "until_revoked", "expires_at": null },
            "origin": { "enrollment_id": origin },
            "policy": { "profile_id": "careful", "version": 1 },
            "revocation_epoch": 0,
            "created_at": testing::ts(T0),
            "ended": null,
        }))
    }

    fn list(grant: fabric_desktop_contracts::owner::Grant) -> Mutation {
        Mutation::EnrollmentGrantInserted { grant }
    }

    /// A.4.3: the name, client, destination and added time of an enrollment never change.
    #[test]
    fn an_enrollment_put_that_changes_the_client_is_refused() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let added = pending("agent-9");
        apply(&mut store, vec![put(&added)]).unwrap();
        let mut next = proved(&added, 'a');
        next.client = fabric_desktop_contracts::owner::AgentClient::ClaudeDesktop;
        assert_eq!(
            apply(&mut store, vec![put(&next)]),
            Err("an enrollment's name, client, destination and added time never change")
        );
        let mut next = proved(&added, 'a');
        next.added_at_ms = T0 + 5;
        assert_eq!(
            apply(&mut store, vec![put(&next)]),
            Err("an enrollment's name, client, destination and added time never change")
        );
        let mut next = proved(&added, 'a');
        next.registered_name = fabric_desktop_contracts::scalar::Label::new("Renamed").unwrap();
        assert_eq!(
            apply(&mut store, vec![put(&next)]),
            Err("an enrollment's name, client, destination and added time never change")
        );
        let mut next = proved(&added, 'a');
        next.destination =
            testing::from(serde_json::json!({ "kind": "cloud", "processor": "Other" }));
        assert_ne!(next.destination, added.destination);
        assert_eq!(
            apply(&mut store, vec![put(&next)]),
            Err("an enrollment's name, client, destination and added time never change")
        );
        apply(&mut store, vec![put(&proved(&added, 'a'))]).unwrap();
        store.verify_replay().unwrap();
    }

    /// A.4.3: an enrollment starts pending, moves to approved or removed, and leaves removed never.
    #[test]
    fn an_enrollment_moves_from_pending_to_approved_or_removed() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let added = pending("agent-9");
        for (row, what) in [
            (
                EnrollmentRow {
                    revision: 2,
                    ..added.clone()
                },
                "an enrollment starts pending at revision 1 with no key",
            ),
            (
                EnrollmentRow {
                    public_key: Some(key('a')),
                    ..added.clone()
                },
                "an enrollment starts pending at revision 1 with no key",
            ),
            (
                approved(&added),
                "an enrollment starts pending at revision 1 with no key",
            ),
            (
                EnrollmentRow {
                    key_proven_at_ms: Some(T0 + 1),
                    ..added.clone()
                },
                "an enrollment starts pending at revision 1 with no key",
            ),
            (
                EnrollmentRow {
                    approved_at_ms: Some(T0 + 2),
                    ..added.clone()
                },
                "an enrollment starts pending at revision 1 with no key",
            ),
            (
                EnrollmentRow {
                    removed_at_ms: Some(T0 + 3),
                    ..added.clone()
                },
                "an enrollment starts pending at revision 1 with no key",
            ),
            (
                pending("agent-1"),
                "an enrollment never takes a known agent's id",
            ),
        ] {
            assert_eq!(apply(&mut store, vec![put(&row)]), Err(what));
        }
        apply(&mut store, vec![put(&added)]).unwrap();
        let mut skipped = proved(&added, 'a');
        skipped.revision = 3;
        assert_eq!(
            apply(&mut store, vec![put(&skipped)]),
            Err("an enrollment's revision rises by one")
        );
        let mut unproved = proved(&added, 'a');
        unproved.key_proven_at_ms = None;
        assert_eq!(
            apply(&mut store, vec![put(&unproved)]),
            Err("a new key has its proof time")
        );
        assert_eq!(
            apply(&mut store, vec![put(&approved(&added))]),
            Err("an approval keeps the proven key")
        );
        let with_key = proved(&added, 'a');
        apply(&mut store, vec![put(&with_key)]).unwrap();
        let mut same_key = proved(&with_key, 'a');
        same_key.key_proven_at_ms = Some(T0 + 9);
        assert_eq!(
            apply(&mut store, vec![put(&same_key)]),
            Err("a proof time changes only with the key")
        );
        let mut untimed = approved(&with_key);
        untimed.approved_at_ms = None;
        assert_eq!(
            apply(&mut store, vec![put(&untimed)]),
            Err("an approval has its time")
        );
        let mut swapped = approved(&with_key);
        swapped.public_key = Some(key('b'));
        assert_eq!(
            apply(&mut store, vec![put(&swapped)]),
            Err("an approval keeps the proven key")
        );

        // Another enrollment never takes the key; its removal while pending is a move.
        let other = pending("agent-8");
        apply(&mut store, vec![put(&other)]).unwrap();
        assert_eq!(
            apply(&mut store, vec![put(&proved(&other, 'a'))]),
            Err("an agent key belongs to one enrollment")
        );
        let mut no_time = removed(&other);
        no_time.removed_at_ms = None;
        assert_eq!(
            apply(&mut store, vec![put(&no_time)]),
            Err("a removal time is set exactly at the removal")
        );
        let early_time = EnrollmentRow {
            revision: other.revision + 1,
            removed_at_ms: Some(T0 + 3),
            ..other.clone()
        };
        assert_eq!(
            apply(&mut store, vec![put(&early_time)]),
            Err("a removal time is set exactly at the removal")
        );
        let gone = removed(&other);
        apply(&mut store, vec![put(&gone)]).unwrap();
        let back = EnrollmentRow {
            revision: gone.revision + 1,
            state: EnrollmentState::Pending,
            removed_at_ms: None,
            ..gone.clone()
        };
        assert_eq!(
            apply(&mut store, vec![put(&back)]),
            Err(
                "an enrollment moves from pending to approved or removed, and from approved to removed"
            )
        );

        // The approval needs the agents row of the same id.
        let approval = approved(&with_key);
        assert_eq!(
            apply(&mut store, vec![put(&approval)]),
            Err("an approved enrollment has its agent")
        );
        apply(
            &mut store,
            vec![
                Mutation::AgentPut {
                    agent: testing::agent("agent-9", 1),
                },
                put(&approval),
            ],
        )
        .unwrap();
        let again = EnrollmentRow {
            revision: approval.revision + 1,
            ..approval.clone()
        };
        assert_eq!(
            apply(&mut store, vec![put(&again)]),
            Err(
                "an enrollment moves from pending to approved or removed, and from approved to removed"
            )
        );
        let mut moved_time = removed(&approval);
        moved_time.approved_at_ms = Some(T0 + 7);
        assert_eq!(
            apply(&mut store, vec![put(&moved_time)]),
            Err("an approval time is set exactly at the approval")
        );
        let mut new_key = removed(&approval);
        new_key.public_key = Some(key('b'));
        assert_eq!(
            apply(&mut store, vec![put(&new_key)]),
            Err("a removal keeps the key")
        );
        apply(&mut store, vec![put(&removed(&approval))]).unwrap();

        // A removed agent's key is never accepted again.
        let late = pending("agent-7");
        apply(&mut store, vec![put(&late)]).unwrap();
        assert_eq!(
            apply(&mut store, vec![put(&proved(&late, 'a'))]),
            Err("an agent key belongs to one enrollment")
        );
        apply(&mut store, vec![put(&proved(&late, 'c'))]).unwrap();
        store.verify_replay().unwrap();
    }

    /// R-1: the approval time is set in the move pending to approved and kept by every other move.
    #[test]
    fn an_approval_time_is_set_exactly_at_the_approval() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let added = pending("agent-9");
        let with_key = proved(&added, 'a');
        apply(&mut store, vec![put(&added), put(&with_key)]).unwrap();
        let early = EnrollmentRow {
            revision: with_key.revision + 1,
            approved_at_ms: Some(T0 + 2),
            ..with_key.clone()
        };
        assert_eq!(
            apply(&mut store, vec![put(&early)]),
            Err("an approval time is set exactly at the approval")
        );
        let mut removed_early = removed(&with_key);
        removed_early.approved_at_ms = Some(T0 + 2);
        assert_eq!(
            apply(&mut store, vec![put(&removed_early)]),
            Err("an approval time is set exactly at the approval")
        );
        let approval = approved(&with_key);
        apply(
            &mut store,
            vec![
                Mutation::AgentPut {
                    agent: testing::agent("agent-9", 1),
                },
                put(&approval),
            ],
        )
        .unwrap();
        for time in [Some(T0 + 7), None] {
            let mut moved = removed(&approval);
            moved.approved_at_ms = time;
            assert_eq!(
                apply(&mut store, vec![put(&moved)]),
                Err("an approval time is set exactly at the approval")
            );
        }
        apply(&mut store, vec![put(&removed(&approval))]).unwrap();
        assert_eq!(
            store
                .read(|r| r.enrollment(&id("agent-9")))
                .unwrap()
                .and_then(|row| row.approved_at_ms),
            Some(T0 + 2)
        );
        store.verify_replay().unwrap();
    }

    /// R-2: a key is replaced while pending, never taken away.
    #[test]
    fn a_key_is_replaced_never_taken_away() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let added = pending("agent-9");
        let with_key = proved(&added, 'a');
        apply(&mut store, vec![put(&added), put(&with_key)]).unwrap();
        for proof in [with_key.key_proven_at_ms, None, Some(T0 + 5)] {
            let dropped = EnrollmentRow {
                revision: with_key.revision + 1,
                public_key: None,
                key_proven_at_ms: proof,
                ..with_key.clone()
            };
            assert_eq!(
                apply(&mut store, vec![put(&dropped)]),
                Err("a key is replaced, never taken away")
            );
        }
        let mut removed_without = removed(&with_key);
        removed_without.public_key = None;
        assert_eq!(
            apply(&mut store, vec![put(&removed_without)]),
            Err("a key is replaced, never taken away")
        );
        let mut replaced = proved(&with_key, 'b');
        replaced.key_proven_at_ms = Some(T0 + 4);
        apply(&mut store, vec![put(&replaced)]).unwrap();
        assert_eq!(
            store
                .read(|r| r.enrollment(&id("agent-9")))
                .unwrap()
                .and_then(|row| row.public_key),
            Some(key('b'))
        );
        store.verify_replay().unwrap();
    }

    /// G4: a grant made by an enrollment approval never enters `grants`.
    #[test]
    fn a_grant_with_an_enrollment_origin_is_refused() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::GrantInserted {
                    grant: list_grant("grant-9", "agent-1", "agent-1"),
                }]
            ),
            Err("a grant made by an enrollment approval is stored only by EnrollmentGrantInserted")
        );
    }

    /// A.4.3: the list grant of an approved or seeded agent, its shape, and one per agent.
    #[test]
    fn an_enrollment_grant_gives_the_calendar_list_once() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let mut later = list_grant("grant-9", "agent-1", "agent-1");
        later.revision = fabric_desktop_contracts::scalar::PositiveCount::new(2).unwrap();
        let mut create = list_grant("grant-9", "agent-1", "agent-1");
        create.tools = testing::from(serde_json::json!(["fabric_calendar_propose_create"]));
        let mut purpose = list_grant("grant-9", "agent-1", "agent-1");
        purpose.purpose = fabric_desktop_contracts::scalar::Text::new("plan").unwrap();
        let mut calendars = list_grant("grant-9", "agent-1", "agent-1");
        calendars.scope = testing::grant("grant-9", "agent-1", "request-1").scope;
        let mut session = list_grant("grant-9", "agent-1", "agent-1");
        session.term = testing::from(serde_json::json!({
            "kind": "session", "session_id": "session-1"
        }));
        let mut ended = list_grant("grant-9", "agent-1", "agent-1");
        ended.ended = Some(testing::from(serde_json::json!({
            "at": testing::ts(T0), "reason": "revoked_by_owner"
        })));
        for (grant, what) in [
            (later, "a grant starts live at revision 1"),
            (ended, "a grant starts live at revision 1"),
            (
                list_grant("grant-9", "agent-1", "agent-2"),
                "an enrollment grant's origin is its agent's enrollment",
            ),
            (
                testing::grant("grant-9", "agent-1", "request-1"),
                "an enrollment grant's origin is its agent's enrollment",
            ),
            (
                create,
                "an enrollment grant gives the calendar list until revoked",
            ),
            (
                purpose,
                "an enrollment grant gives the calendar list until revoked",
            ),
            (
                calendars,
                "an enrollment grant gives the calendar list until revoked",
            ),
            (
                session,
                "an enrollment grant gives the calendar list until revoked",
            ),
            (
                list_grant("grant-9", "agent-5", "agent-5"),
                "an enrollment grant belongs to a known agent",
            ),
            (
                list_grant("grant-2", "agent-1", "agent-1"),
                "a grant id is in one grant table",
            ),
        ] {
            assert_eq!(apply(&mut store, vec![list(grant)]), Err(what));
        }
        // A seeded agent, with no enrollment, gets it once.
        apply(
            &mut store,
            vec![list(list_grant("grant-9", "agent-1", "agent-1"))],
        )
        .unwrap();
        assert_eq!(
            apply(
                &mut store,
                vec![list(list_grant("grant-8", "agent-1", "agent-1"))]
            ),
            Err("an agent has one enrollment grant, ever")
        );
        // An enrolled agent gets it after its approval, in the same commit.
        let added = pending("agent-9");
        let with_key = proved(&added, 'a');
        apply(&mut store, vec![put(&added), put(&with_key)]).unwrap();
        let agent = Mutation::AgentPut {
            agent: testing::agent("agent-9", 1),
        };
        assert_eq!(
            apply(
                &mut store,
                vec![
                    agent.clone(),
                    list(list_grant("grant-7", "agent-9", "agent-9")),
                ]
            ),
            Err("a grant belongs to an approved agent")
        );
        apply(
            &mut store,
            vec![
                agent,
                put(&approved(&with_key)),
                list(list_grant("grant-7", "agent-9", "agent-9")),
            ],
        )
        .unwrap();
        assert_eq!(
            store
                .read(|r| r.grant(&id("grant-7")))
                .unwrap()
                .map(|grant| grant.agent_id),
            Some(id("agent-9"))
        );
        store.verify_replay().unwrap();
    }

    /// The new changes need store version 2; on an older store they never reach a missing table.
    #[test]
    fn a_change_of_version_2_is_refused_on_a_version_1_store() {
        let dir = TempDir::new();
        let mut store =
            Store::open_with_migrations(testing::options(&dir, T0), &crate::MIGRATIONS[..1])
                .unwrap();
        apply(
            &mut store,
            vec![Mutation::AgentPut {
                agent: testing::agent("agent-1", 1),
            }],
        )
        .unwrap();
        for mutation in [
            put(&pending("agent-9")),
            list(list_grant("grant-9", "agent-1", "agent-1")),
            Mutation::ResultReleased {
                release: events_release(),
            },
            Mutation::HeldResultStored { held: held_row() },
            Mutation::HeldResultPurged {
                held_result_id: id("held-1"),
                at_ms: T0,
                cause: PurgeCause::Expired,
            },
            read_attempt(1, "auth-r1"),
            read_finished(1, T0, ReadOutcome::Held),
            effect_event("effect-1", None, Notification::Sent, None),
            Mutation::SystemProofRecorded {
                proof: system_proof_row(
                    "proof-s1",
                    None,
                    ProofOutcome::Permit,
                    ProverKind::Isabelle,
                ),
            },
            cause("effect-1", ResolutionCause::ReadsFailed),
            observed(observation(
                "obs-1",
                "request-1",
                "proof-s1",
                ObservationPurpose::Observe,
                T0,
            )),
        ] {
            assert_eq!(
                apply(&mut store, vec![mutation]),
                Err("this change needs store version 2")
            );
        }
    }

    /// An account record of `account_id` at `revision` in `state`, with no calendars.
    fn account_in(account_id: &str, revision: u64, state: &str) -> Mutation {
        Mutation::AccountPut {
            account: testing::from(serde_json::json!({
                "account_id": account_id,
                "revision": revision,
                "state": state,
                "email": null,
                "calendars": [],
            })),
        }
    }

    /// A new provider account of `account_id` at `revision`: no subject, no token named.
    fn provider_account(account_id: &str, revision: u64) -> ProviderAccountRow {
        ProviderAccountRow {
            account_id: id(account_id),
            revision,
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

    /// A listed calendar `calendar_id` of `account_id` at `revision`, Google's id `google_id`.
    fn provider_calendar(
        account_id: &str,
        calendar_id: &str,
        google_id: &str,
        revision: u64,
    ) -> ProviderCalendarRow {
        ProviderCalendarRow {
            account_id: id(account_id),
            calendar_id: id(calendar_id),
            provider_calendar_id: google_id.to_owned(),
            revision,
            access_role: "owner".to_owned(),
            is_primary: false,
            time_zone: fabric_desktop_contracts::scalar::IanaZone::new("Europe/Berlin").unwrap(),
            listed: true,
            first_seen_ms: T0,
            last_seen_ms: T0,
        }
    }

    fn account_put(row: &ProviderAccountRow) -> Mutation {
        Mutation::ProviderAccountPut { row: row.clone() }
    }

    fn calendar_put(row: &ProviderCalendarRow) -> Mutation {
        Mutation::ProviderCalendarPut { row: row.clone() }
    }

    /// The test world with two more accounts, `account-g1` and `account-g2`, awaiting consent with no
    /// calendars: a Google account in that state needs neither a subject nor a calendar row.
    fn google_world(dir: &TempDir) -> Store {
        let mut store = testing::world(dir);
        apply(
            &mut store,
            vec![
                account_in("account-g1", 1, "awaiting_consent"),
                account_in("account-g2", 1, "awaiting_consent"),
            ],
        )
        .unwrap();
        store
    }

    fn head(store: &Store) -> u64 {
        store.read(|r| r.meta()).unwrap().ledger_head_seq
    }

    /// One write that applies `refused`, which must fail with a fault that is not a guard's, then
    /// `next` in the same write, which must fail with the same fault, and ends with that fault.
    fn poisoned_by(
        store: &mut Store,
        refused: Mutation,
        next: impl FnOnce() -> Mutation,
    ) -> Result<Committed<()>, TxError<()>> {
        store.write(testing::meta("request.advance", T0), |tx| {
            let fault = tx.apply(refused).unwrap_err();
            assert!(!matches!(fault, StoreFault::Invariant { .. }), "{fault}");
            assert_eq!(tx.apply(next()), Err(fault.clone()));
            Err(fault.into())
        })
    }

    /// The changes of version 3 need store version 3; on an older store they never reach a missing table,
    /// and the write commits nothing.
    #[test]
    fn a_change_of_version_3_is_refused_on_a_version_2_store() {
        let dir = TempDir::new();
        let mut store =
            Store::open_with_migrations(testing::options(&dir, T0), &crate::MIGRATIONS[..2])
                .unwrap();
        apply(
            &mut store,
            vec![account_in("account-g1", 1, "awaiting_consent")],
        )
        .unwrap();
        let before = head(&store);
        for mutation in [
            account_put(&provider_account("account-g1", 1)),
            calendar_put(&provider_calendar("account-g1", "cal-1", "g-1", 1)),
        ] {
            assert_eq!(
                apply(&mut store, vec![mutation]),
                Err("this change needs store version 3")
            );
        }
        assert_eq!(head(&store), before);
    }

    /// A.5, ruling R7-11: a provider account belongs to an account, its revision rises by one, its subject
    /// once set never changes and is never taken away, and its token reference is the token's fixed name.
    #[test]
    fn a_provider_account_put_follows_its_guards() {
        let dir = TempDir::new();
        let mut store = google_world(&dir);
        let before = head(&store);
        assert_eq!(
            apply(
                &mut store,
                vec![account_put(&provider_account("account-x", 1))]
            ),
            Err("a provider account belongs to an account")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![account_put(&provider_account("account-g1", 2))]
            ),
            Err("a provider account's revision rises by one")
        );
        assert_eq!(head(&store), before);
        let first = provider_account("account-g1", 1);
        apply(&mut store, vec![account_put(&first)]).unwrap();
        assert_eq!(
            store
                .read(|r| r.provider_account(&id("account-g1")))
                .unwrap(),
            Some(first.clone())
        );
        let before = head(&store);
        assert_eq!(
            apply(&mut store, vec![account_put(&first)]),
            Err("a provider account's revision rises by one")
        );
        assert_eq!(head(&store), before);
        // A subject set on a later put, null before, commits.
        let with_subject = ProviderAccountRow {
            revision: 2,
            subject: Some("sub-1".to_owned()),
            ..first.clone()
        };
        apply(&mut store, vec![account_put(&with_subject)]).unwrap();
        let before = head(&store);
        for subject in [Some("sub-2".to_owned()), None] {
            let changed = ProviderAccountRow {
                revision: 3,
                subject,
                ..with_subject.clone()
            };
            assert_eq!(
                apply(&mut store, vec![account_put(&changed)]),
                Err("a provider account's subject never changes")
            );
        }
        for token_ref in [
            "refresh-token-v1.account-g2",
            "refresh-token-v1.",
            "refresh-token-v2.account-g1",
            "refresh-token-v1.account-g1.MARKER",
            "MARKER-TOKEN-TEXT",
        ] {
            let named = ProviderAccountRow {
                revision: 3,
                token_ref: Some(token_ref.to_owned()),
                ..with_subject.clone()
            };
            let what = apply(&mut store, vec![account_put(&named)]).unwrap_err();
            assert_eq!(what, "a token reference is the token's fixed name");
            assert!(!what.contains("MARKER"), "{what}");
        }
        assert_eq!(head(&store), before);
        let named = ProviderAccountRow {
            revision: 3,
            token_ref: Some("refresh-token-v1.account-g1".to_owned()),
            ..with_subject.clone()
        };
        apply(&mut store, vec![account_put(&named)]).unwrap();
        assert_eq!(
            store
                .read(|r| r.provider_account(&id("account-g1")))
                .unwrap(),
            Some(named)
        );
        store.verify_replay().unwrap();
    }

    /// Ruling R7-11 and G-2: no guard stands before the unique index on `subject`, so a subject that another
    /// provider account holds is refused by the index, as an SQL fault (a unique constraint, extended code
    /// 2067), and the write commits nothing. The fault poisons the write: a later `apply` in the same write,
    /// of a put that alone would commit, fails with the same fault.
    #[test]
    fn a_subject_another_provider_account_holds_is_refused_by_the_index() {
        let dir = TempDir::new();
        let mut store = google_world(&dir);
        let held = ProviderAccountRow {
            subject: Some("sub-1".to_owned()),
            ..provider_account("account-g1", 1)
        };
        apply(&mut store, vec![account_put(&held)]).unwrap();
        let before = head(&store);
        let other = ProviderAccountRow {
            subject: Some("sub-1".to_owned()),
            ..provider_account("account-g2", 1)
        };
        let result = poisoned_by(&mut store, account_put(&other), || {
            account_put(&provider_account("account-g2", 1))
        });
        assert!(
            matches!(
                result,
                Err(TxError::Fault(StoreFault::Sql {
                    op: "put provider account",
                    code: 2067
                }))
            ),
            "{result:?}"
        );
        assert_eq!(head(&store), before);
        assert_eq!(
            store
                .read(|r| r.provider_account(&id("account-g2")))
                .unwrap(),
            None
        );
        // Without a subject the second account commits.
        apply(
            &mut store,
            vec![account_put(&provider_account("account-g2", 1))],
        )
        .unwrap();
        store.verify_replay().unwrap();
    }

    /// A.5, ruling R7-12: a provider calendar belongs to a provider account, its revision rises by one and it
    /// keeps Google's id. One Google id names one calendar of an account (the unique index), and may name a
    /// calendar of each of two accounts. The index's fault poisons the write: a later `apply` in the same
    /// write, of a put that alone would commit, fails with the same fault.
    #[test]
    fn a_provider_calendar_put_follows_its_guards() {
        let dir = TempDir::new();
        let mut store = google_world(&dir);
        let first = provider_calendar("account-g1", "cal-a", "g-a", 1);
        let before = head(&store);
        assert_eq!(
            apply(&mut store, vec![calendar_put(&first)]),
            Err("a provider calendar belongs to a provider account")
        );
        assert_eq!(head(&store), before);
        apply(
            &mut store,
            vec![
                account_put(&provider_account("account-g1", 1)),
                account_put(&provider_account("account-g2", 1)),
            ],
        )
        .unwrap();
        let before = head(&store);
        assert_eq!(
            apply(
                &mut store,
                vec![calendar_put(&provider_calendar(
                    "account-g1",
                    "cal-a",
                    "g-a",
                    2
                ))]
            ),
            Err("a provider calendar's revision rises by one")
        );
        assert_eq!(head(&store), before);
        apply(&mut store, vec![calendar_put(&first)]).unwrap();
        let unlisted = ProviderCalendarRow {
            revision: 2,
            listed: false,
            last_seen_ms: T0 + 1,
            ..first.clone()
        };
        apply(&mut store, vec![calendar_put(&unlisted)]).unwrap();
        let calendar = CalendarRef {
            account_id: id("account-g1"),
            calendar_id: id("cal-a"),
        };
        assert_eq!(
            store.read(|r| r.provider_calendar(&calendar)).unwrap(),
            Some(unlisted.clone())
        );
        let before = head(&store);
        assert_eq!(
            apply(&mut store, vec![calendar_put(&unlisted)]),
            Err("a provider calendar's revision rises by one")
        );
        let moved = ProviderCalendarRow {
            revision: 3,
            provider_calendar_id: "g-b".to_owned(),
            ..unlisted.clone()
        };
        assert_eq!(
            apply(&mut store, vec![calendar_put(&moved)]),
            Err("a provider calendar keeps Google's id")
        );
        assert_eq!(head(&store), before);
        let twin = provider_calendar("account-g1", "cal-b", "g-a", 1);
        let result = poisoned_by(&mut store, calendar_put(&twin), || {
            calendar_put(&provider_calendar("account-g1", "cal-c", "g-c", 1))
        });
        assert!(
            matches!(
                result,
                Err(TxError::Fault(StoreFault::Sql {
                    op: "put provider calendar",
                    code: 2067
                }))
            ),
            "{result:?}"
        );
        assert_eq!(head(&store), before);
        let elsewhere = provider_calendar("account-g2", "cal-a", "g-a", 1);
        apply(&mut store, vec![calendar_put(&elsewhere)]).unwrap();
        assert_eq!(
            store
                .read(|r| r.provider_calendars(&id("account-g2")))
                .unwrap(),
            vec![elsewhere]
        );
        store.verify_replay().unwrap();
    }

    const READ: &str = "fabric_calendar_read";

    /// A new request of `agent-1` with `tool` and its `arguments`, received at `T0`.
    fn request_of(request_id: &str, tool: &str, arguments: serde_json::Value) -> RequestRow {
        let account = arguments.get("account_id").cloned();
        testing::from(serde_json::json!({
            "request": {
                "request_id": request_id,
                "revision": 1,
                "agent_id": "agent-1",
                "tool": tool,
                "account_id": account,
                "received_at": testing::ts(T0),
                "updated_at": testing::ts(T0),
                "request_digest": testing::digest('a'),
                "status": { "state": "received" },
            },
            "action": { "tool": tool, "arguments": arguments },
            "scope": null,
            "session_id": null,
            "call_id": format!("call-{request_id}"),
        }))
    }

    /// A read of the events of `calendar-1` of `account-1`.
    fn read_request(request_id: &str) -> RequestRow {
        request_of(
            request_id,
            READ,
            serde_json::json!({
                "account_id": "account-1",
                "calendar_ids": ["calendar-1"],
                "window": { "start": testing::ts(T0), "end": testing::ts(T0 + 86_400_000) },
                "fields": ["time", "title"],
                "task": "see the week",
            }),
        )
    }

    /// The moves of a new request through `allowed` to `proving_fresh_permit` (revision 5).
    fn to_fresh_permit(request: &str) -> Vec<Mutation> {
        [
            (2, "validating"),
            (3, "proving_classification"),
            (4, "allowed"),
            (5, "proving_fresh_permit"),
        ]
        .into_iter()
        .map(|(revision, state)| moved(request, revision, state))
        .collect()
    }

    fn read_attempt(number: u32, authorization: &str) -> Mutation {
        Mutation::ReadIntent {
            attempt: ReadAttemptRow {
                request_id: id("read-1"),
                number,
                authorization_id: id(authorization),
                started_at_ms: T0,
            },
        }
    }

    fn read_finished(number: u32, finished_at_ms: i64, outcome: ReadOutcome) -> Mutation {
        Mutation::ReadFinished {
            request_id: id("read-1"),
            number,
            finished_at_ms,
            outcome,
        }
    }

    /// The world with `read-1` of `agent-1` queued under `auth-r1`, issued at `T0` in run 1.
    fn queued_read(dir: &TempDir) -> Store {
        let mut store = testing::world(dir);
        let mut mutations = vec![Mutation::RequestInserted {
            row: read_request("read-1"),
            due_at_ms: None,
        }];
        mutations.extend(to_fresh_permit("read-1"));
        mutations.push(moved("read-1", 6, "queued"));
        mutations.push(Mutation::AuthorizationIssued {
            record: testing::authorization("auth-r1", "read-1", "agent-1", "grant-1", 1, T0),
        });
        apply(&mut store, mutations).unwrap();
        store
    }

    fn consumed_read() -> Mutation {
        Mutation::AuthorizationConsumed {
            authorization_id: id("auth-r1"),
            at_ms: T0,
        }
    }

    /// The world with `read-1` dispatching its first attempt.
    fn dispatching_read(dir: &TempDir) -> Store {
        let mut store = queued_read(dir);
        apply(
            &mut store,
            vec![
                consumed_read(),
                read_attempt(1, "auth-r1"),
                moved("read-1", 7, "dispatching"),
            ],
        )
        .unwrap();
        store
    }

    fn held_row() -> HeldResultRow {
        HeldResultRow {
            held_result_id: id("held-1"),
            request_id: id("read-1"),
            agent_id: id("agent-1"),
            account_id: id("account-1"),
            kind: ReleaseKind::Events,
            bytes: 13,
            stored_at_ms: T0,
            purge_due_at_ms: T0 + 86_400_000,
        }
    }

    const CONTENT: &[u8] = b"{\"events\":[]}";

    fn content_digest() -> Digest {
        Digest::new(crate::read::content_digest(CONTENT)).unwrap()
    }

    /// The `request.read` write of a held read: the attempt finished held, the held result, its
    /// payload, the move to `applied` (A.4.8).
    fn store_read(store: &mut Store, held: HeldResultRow) -> Result<Committed<()>, TxError<()>> {
        store.write(testing::meta_of("request.read", T0, "read-1"), |tx| {
            tx.apply(read_finished(1, T0, ReadOutcome::Held))?;
            let held_result_id = held.held_result_id.clone();
            tx.apply(Mutation::HeldResultStored { held })?;
            tx.put_held_payload(&held_result_id, &content_digest(), CONTENT)?;
            tx.apply(moved("read-1", 8, "applied"))?;
            Ok(())
        })
    }

    /// A.8.2 and A.4.3: the stored guard of `HeldResultStored`.
    #[test]
    fn a_stored_read_commits_and_a_stale_one_is_refused() {
        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        store_read(&mut store, held_row()).unwrap();
        let held = store
            .read(|r| r.held_result_of(&id("read-1")))
            .unwrap()
            .unwrap();
        assert_eq!((held.row, held.purged), (held_row(), None));
        assert_eq!(
            store.read(|r| r.held_payload(&id("held-1"))).unwrap(),
            Some(CONTENT.to_vec())
        );
        let attempts = store.read(|r| r.read_attempts(&id("read-1"))).unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].finished, Some((T0, ReadOutcome::Held)));
        store.verify_replay().unwrap();

        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        assert_eq!(
            apply(
                &mut store,
                vec![
                    read_finished(1, T0, ReadOutcome::Stale),
                    Mutation::HeldResultStored { held: held_row() },
                ]
            ),
            Err("a result is held after its last read attempt finished held")
        );
        assert!(
            store
                .read(|r| r.held_result_of(&id("read-1")))
                .unwrap()
                .is_none()
        );
    }

    /// A.4.3: a held result fits its read: kind, account, purge time and the epochs of its
    /// authorization (AD8).
    #[test]
    fn a_held_result_fits_its_read() {
        let hold = |change: fn(&mut HeldResultRow), before: Vec<Mutation>| {
            let dir = TempDir::new();
            let mut store = dispatching_read(&dir);
            let mut held = held_row();
            change(&mut held);
            let mut mutations = before;
            mutations.push(read_finished(1, T0, ReadOutcome::Held));
            mutations.push(Mutation::HeldResultStored { held });
            apply(&mut store, mutations)
        };
        assert_eq!(
            hold(|h| h.kind = ReleaseKind::Availability, vec![]),
            Err("a held result's kind is its tool's")
        );
        assert_eq!(
            hold(|h| h.account_id = id("account-2"), vec![]),
            Err("a held result's account is its request's")
        );
        assert_eq!(
            hold(|h| h.purge_due_at_ms = h.stored_at_ms, vec![]),
            Err("a held result is purged after it is stored")
        );
        assert_eq!(
            hold(|h| h.agent_id = id("agent-2"), vec![]),
            Err("a held result belongs to its request's agent")
        );
        assert_eq!(
            hold(
                |_| {},
                vec![Mutation::CounterRaised {
                    counter: Counter::PauseEpoch,
                    to: 1,
                }]
            ),
            Err("a result is held only under the current epochs")
        );
        assert_eq!(
            hold(|h| h.request_id = id("request-1"), vec![]),
            Err("only an availability or read request holds a result")
        );
    }

    /// A.4.3: a read attempt starts from `queued` under the request's consumed authorization, once,
    /// numbered in order, and finishes once, not before it starts.
    #[test]
    fn a_read_attempt_follows_its_consumed_authorization_in_order() {
        let dir = TempDir::new();
        let mut store = queued_read(&dir);
        assert_eq!(
            apply(&mut store, vec![read_attempt(1, "auth-r1")]),
            Err("a read attempt follows the consumption of its authorization")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![consumed_read(), read_attempt(2, "auth-r1")]
            ),
            Err("read attempts are numbered from one, in order")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::ReadIntent {
                    attempt: ReadAttemptRow {
                        request_id: id("request-1"),
                        number: 1,
                        authorization_id: id("auth-r1"),
                        started_at_ms: T0,
                    },
                }]
            ),
            Err("a read attempt belongs to an availability or read request")
        );
        apply(
            &mut store,
            vec![
                consumed_read(),
                read_attempt(1, "auth-r1"),
                moved("read-1", 7, "dispatching"),
            ],
        )
        .unwrap();
        assert_eq!(
            apply(
                &mut store,
                vec![read_finished(2, T0, ReadOutcome::Transient)]
            ),
            Err("only a started read attempt finishes")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![read_finished(1, T0 - 1, ReadOutcome::Transient)]
            ),
            Err("a read attempt finishes after it starts")
        );
        apply(
            &mut store,
            vec![read_finished(1, T0 + 5, ReadOutcome::Transient)],
        )
        .unwrap();
        assert_eq!(
            apply(
                &mut store,
                vec![read_finished(1, T0 + 6, ReadOutcome::Held)]
            ),
            Err("a read attempt finishes once")
        );
        assert_eq!(
            store.read(|r| r.read_attempts(&id("read-1"))).unwrap()[0].finished,
            Some((T0 + 5, ReadOutcome::Transient))
        );
        assert_eq!(
            apply(&mut store, vec![read_attempt(2, "auth-r1")]),
            Err("a read attempt starts from queued")
        );
        // Back to queued for a retry: the consumed authorization of attempt 1 serves no other.
        apply(
            &mut store,
            vec![
                moved("read-1", 8, "retry_wait"),
                moved("read-1", 9, "proving_fresh_permit"),
                moved("read-1", 10, "queued"),
            ],
        )
        .unwrap();
        assert_eq!(
            apply(&mut store, vec![read_attempt(2, "auth-r1")]),
            Err("an authorization serves one attempt")
        );
        store.verify_replay().unwrap();
    }

    /// A.4.3: a read attempt's authorization is for its own request.
    #[test]
    fn a_read_attempt_takes_the_authorization_of_its_request() {
        let dir = TempDir::new();
        let mut store = queued_read(&dir);
        let mut mutations = vec![Mutation::RequestInserted {
            row: read_request("read-2"),
            due_at_ms: None,
        }];
        mutations.extend(to_fresh_permit("read-2"));
        mutations.push(moved("read-2", 6, "queued"));
        mutations.push(Mutation::AuthorizationIssued {
            record: testing::authorization("auth-r2", "read-2", "agent-1", "grant-1", 1, T0),
        });
        mutations.push(Mutation::AuthorizationConsumed {
            authorization_id: id("auth-r2"),
            at_ms: T0,
        });
        apply(&mut store, mutations).unwrap();
        assert_eq!(
            apply(&mut store, vec![read_attempt(1, "auth-r2")]),
            Err("a read attempt's authorization is for its request")
        );
    }

    /// AD5: the purge deletes the content in the same apply, once; the store then checkpoints.
    #[test]
    fn a_held_result_is_purged_once_with_its_content() {
        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        store_read(&mut store, held_row()).unwrap();
        let purge = |held: &str| Mutation::HeldResultPurged {
            held_result_id: id(held),
            at_ms: T0 + 1,
            cause: PurgeCause::Expired,
        };
        assert_eq!(
            store.read(|r| r.due_purges(T0 + 86_400_000)).unwrap(),
            vec![held_row()]
        );
        assert_eq!(
            store.read(|r| r.next_purge_due_ms()).unwrap(),
            Some(T0 + 86_400_000)
        );
        // Ruling R-26 (review F14): the account's unpurged held results, by the account only.
        assert_eq!(
            store
                .read(|r| r.unpurged_held_results_of_account(&id("account-1")))
                .unwrap(),
            vec![held_row()]
        );
        for other in ["account-2", "agent-1"] {
            assert!(
                store
                    .read(|r| r.unpurged_held_results_of_account(&id(other)))
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            store
                .read(|r| r.unpurged_held_results_of_agent(&id("agent-1")))
                .unwrap(),
            vec![held_row()]
        );
        assert_eq!(
            apply(&mut store, vec![purge("held-9")]),
            Err("only a known held result is purged")
        );
        apply(&mut store, vec![purge("held-1")]).unwrap();
        assert_eq!(store.read(|r| r.held_payload(&id("held-1"))).unwrap(), None);
        let payloads: i64 = store
            .connection()
            .query_row("SELECT count(*) FROM held_result_payloads", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(payloads, 0);
        let held = store
            .read(|r| r.held_result_of(&id("read-1")))
            .unwrap()
            .unwrap();
        assert_eq!(held.purged, Some((T0 + 1, PurgeCause::Expired)));
        assert!(store.read(|r| r.due_purges(i64::MAX)).unwrap().is_empty());
        assert_eq!(store.read(|r| r.next_purge_due_ms()).unwrap(), None);
        assert!(
            store
                .read(|r| r.unpurged_held_results_of_agent(&id("agent-1")))
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .read(|r| r.unpurged_held_results_of_account(&id("account-1")))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            apply(&mut store, vec![purge("held-1")]),
            Err("a held result is purged once")
        );
        store.verify_replay().unwrap();
        // Ruling S-4: the purge leaves a checkpoint owed, and the one close runs truncates the WAL.
        assert!(store.purged_since_checkpoint());
        let wal = dir.data().join(format!("{}-wal", crate::DATABASE_FILE));
        assert!(std::fs::metadata(&wal).unwrap().len() > 0);
        store.checkpoint_after_purge().unwrap();
        assert!(!store.purged_since_checkpoint());
        assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
        assert_eq!(store.checkpoint(), Ok(true));
        store.close().unwrap();
    }

    /// Ruling S-4: after a purge, `Store::close` itself checkpoints, with no checkpoint before
    /// it. A second connection stays open, so SQLite's own checkpoint at the last close does not
    /// run, and only the store's checkpoint can empty the WAL.
    #[test]
    fn the_close_after_a_purge_empties_the_wal() {
        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        store_read(&mut store, held_row()).unwrap();
        apply(
            &mut store,
            vec![Mutation::HeldResultPurged {
                held_result_id: id("held-1"),
                at_ms: T0 + 1,
                cause: PurgeCause::Expired,
            }],
        )
        .unwrap();
        assert!(store.purged_since_checkpoint());
        let wal = dir.data().join(format!("{}-wal", crate::DATABASE_FILE));
        assert!(std::fs::metadata(&wal).unwrap().len() > 0);
        let database = dir.data().join(crate::DATABASE_FILE);
        let other = crate::store::connect(&database, rusqlite::OpenFlags::default())
            .ok()
            .unwrap();
        assert!(
            crate::store::key_connection(
                &other,
                &crate::key::StoreKey::from_bytes(crate::key::TEST_KEY),
            )
            .is_ok()
        );
        let tables: i64 = other
            .query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))
            .unwrap();
        assert!(tables > 0);
        store.close().unwrap();
        assert!(std::fs::metadata(&wal).map_or(true, |metadata| metadata.len() == 0));
        drop(other);
    }

    /// Ruling R-26 (review F12, S-4): a checkpoint that a reader keeps busy answers `Ok(false)`
    /// and keeps the flag, so the close tries again; the close ignores a busy answer.
    #[test]
    fn a_busy_checkpoint_answers_false_and_keeps_the_flag() {
        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        store_read(&mut store, held_row()).unwrap();
        apply(
            &mut store,
            vec![Mutation::HeldResultPurged {
                held_result_id: id("held-1"),
                at_ms: T0 + 1,
                cause: PurgeCause::Expired,
            }],
        )
        .unwrap();
        assert!(store.purged_since_checkpoint());
        // A reader of another connection holds its snapshot, so the WAL cannot be truncated.
        let database = dir.data().join(crate::DATABASE_FILE);
        let reader = crate::store::connect(&database, rusqlite::OpenFlags::default())
            .ok()
            .unwrap();
        assert!(
            crate::store::key_connection(
                &reader,
                &crate::key::StoreKey::from_bytes(crate::key::TEST_KEY),
            )
            .is_ok()
        );
        reader.execute_batch("BEGIN").unwrap();
        let tables: i64 = reader
            .query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))
            .unwrap();
        assert!(tables > 0);
        assert_eq!(store.checkpoint(), Ok(false));
        assert!(store.purged_since_checkpoint());
        store.checkpoint_after_purge().unwrap();
        assert!(store.purged_since_checkpoint());
        store.close().unwrap();
        reader.execute_batch("COMMIT").unwrap();
        drop(reader);
        let mut store = Store::open(testing::options(&dir, T0)).unwrap();
        assert_eq!(store.checkpoint(), Ok(true));
        store.close().unwrap();
    }

    /// A.4.4: a held result whose payload was not written commits nothing, also when the
    /// closure goes on after a refused put; the reader fails closed on a changed payload.
    #[test]
    fn the_commit_check_refuses_a_held_result_without_its_payload() {
        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        let head = store.read(|r| r.meta()).unwrap().ledger_head_seq;
        let without = store.write(testing::meta_of("request.read", T0, "read-1"), |tx| {
            tx.apply(read_finished(1, T0, ReadOutcome::Held))?;
            tx.apply(Mutation::HeldResultStored { held: held_row() })?;
            Ok::<_, TxError<()>>(())
        });
        assert_eq!(
            refused_with(without),
            "a held result commits with its payload"
        );
        let refused_put = store.write(testing::meta_of("request.read", T0, "read-1"), |tx| {
            assert_eq!(
                tx.put_held_payload(&id("held-1"), &content_digest(), CONTENT),
                Err(invariant(
                    "a held payload follows its HeldResultStored in the same write"
                ))
            );
            tx.apply(read_finished(1, T0, ReadOutcome::Held))?;
            tx.apply(Mutation::HeldResultStored { held: held_row() })?;
            assert_eq!(
                tx.put_held_payload(&id("held-1"), &testing::digest('f'), CONTENT),
                Err(invariant("a held payload matches its digest"))
            );
            Ok::<_, TxError<()>>(())
        });
        assert_eq!(
            refused_with(refused_put),
            "a held result commits with its payload"
        );
        assert_eq!(store.read(|r| r.meta()).unwrap().ledger_head_seq, head);
        assert!(
            store
                .read(|r| r.held_result_of(&id("read-1")))
                .unwrap()
                .is_none()
        );

        store_read(&mut store, held_row()).unwrap();
        store
            .connection()
            .execute(
                "UPDATE held_result_payloads SET content = ?1",
                [b"changed".to_vec()],
            )
            .unwrap();
        assert_eq!(store.read(|r| r.held_payload(&id("held-1"))).unwrap(), None);
    }

    /// A result request of `agent-1` naming `subject`.
    fn result_request(request_id: &str, subject: &str) -> RequestRow {
        request_of(
            request_id,
            "fabric_request_result",
            serde_json::json!({ "request_id": subject }),
        )
    }

    /// The fresh permit of `request_id` on `grants`, by the Isabelle prover.
    fn fresh_permit(proof_id: &str, request_id: &str, grants: &[&str]) -> Mutation {
        let mut proof = testing::proof(proof_id, request_id, "isabelle");
        proof.report.purpose = ProofPurpose::FreshPermit;
        proof.authorizing_grants = grants.iter().map(|g| id(g)).collect();
        Mutation::ProofRecorded { proof, at_ms: T0 }
    }

    fn events_release() -> ReleaseRow {
        ReleaseRow {
            release_id: id("release-1"),
            request_id: id("result-1"),
            subject_request_id: id("read-1"),
            agent_id: id("agent-1"),
            kind: ReleaseKind::Events,
            proof_id: id("proof-r"),
            grant_ids: vec![id("grant-1")],
            held_result_id: Some(id("held-1")),
            result_digest: None,
            released_at_ms: T0,
        }
    }

    /// The world with `read-1` held and reconciled, and `result-1` naming it in
    /// `proving_fresh_permit`.
    fn releasing(dir: &TempDir) -> Store {
        let mut store = dispatching_read(dir);
        store_read(&mut store, held_row()).unwrap();
        let mut mutations = vec![
            moved("read-1", 9, "reconciled"),
            Mutation::RequestInserted {
                row: result_request("result-1", "read-1"),
                due_at_ms: None,
            },
        ];
        mutations.extend(to_fresh_permit("result-1"));
        apply(&mut store, mutations).unwrap();
        store
    }

    /// A.4.3: a release rests on the releasing request's newest fresh permit, under the current
    /// epochs, and names what it releases as its kind requires.
    #[test]
    fn a_release_rests_on_its_fresh_permit_and_names_its_result() {
        let release = |change: fn(&mut ReleaseRow), proof: Mutation| {
            let dir = TempDir::new();
            let mut store = releasing(&dir);
            let mut row = events_release();
            change(&mut row);
            apply(
                &mut store,
                vec![proof, Mutation::ResultReleased { release: row }],
            )
        };
        let permit = || fresh_permit("proof-r", "result-1", &["grant-1"]);
        assert_eq!(
            release(|r| r.proof_id = id("proof-x"), permit()),
            Err("a release names its request's newest proof")
        );
        assert_eq!(
            release(|r| r.grant_ids = vec![id("grant-2")], permit()),
            Err("a release's grants are its proof's")
        );
        assert_eq!(
            release(
                |r| r.grant_ids = vec![id("grant-2")],
                fresh_permit("proof-r", "result-1", &["grant-2"])
            ),
            Err("a released grant belongs to the agent")
        );
        assert_eq!(
            release(
                |_| {},
                Mutation::ProofRecorded {
                    proof: testing::proof("proof-r", "result-1", "isabelle"),
                    at_ms: T0,
                }
            ),
            Err("a release rests on a fresh permit of the Isabelle prover")
        );
        assert_eq!(
            release(|r| r.kind = ReleaseKind::Availability, permit()),
            Err("a held kind is its subject's tool's")
        );
        assert_eq!(
            release(|r| r.held_result_id = Some(id("held-9")), permit()),
            Err("a release names the unpurged held result of its subject")
        );
        assert_eq!(
            release(|r| r.result_digest = Some(testing::digest('d')), permit()),
            Err("a release names a result digest exactly for calendars and an effect")
        );
        assert_eq!(
            release(|r| r.subject_request_id = id("request-1"), permit()),
            Err("a result request releases the result it names")
        );
        assert_eq!(
            release(|r| r.kind = ReleaseKind::Calendars, permit()),
            Err("a calendar list releases calendars, and only it does")
        );
        assert_eq!(
            release(|r| r.agent_id = id("agent-2"), permit()),
            Err("a release belongs to its request's agent")
        );
        assert_eq!(
            release(|r| r.subject_request_id = id("request-2"), permit()),
            Err("a release's subject belongs to its agent")
        );
        assert_eq!(
            release(
                |r| r.grant_ids = Vec::new(),
                fresh_permit("proof-r", "result-1", &[])
            ),
            Err("only an effect is released without grants")
        );
        assert_eq!(
            release(
                |r| {
                    r.kind = ReleaseKind::Effect;
                    r.held_result_id = None;
                },
                permit()
            ),
            Err("only an effect is released without grants")
        );

        // The proof is the newest proof row of the releasing request, not any row with its id.
        let dir = TempDir::new();
        let mut store = releasing(&dir);
        assert_eq!(
            apply(
                &mut store,
                vec![
                    permit(),
                    fresh_permit("proof-s", "result-1", &["grant-1"]),
                    Mutation::ResultReleased {
                        release: events_release()
                    },
                ]
            ),
            Err("a release names its request's newest proof")
        );
        // A second release of the same request, before it moves on, is refused.
        assert_eq!(
            apply(
                &mut store,
                vec![
                    permit(),
                    Mutation::ResultReleased {
                        release: events_release()
                    },
                    Mutation::ResultReleased {
                        release: ReleaseRow {
                            release_id: id("release-9"),
                            ..events_release()
                        }
                    },
                ]
            ),
            Err("a request releases once")
        );

        // The release of `request.release` (A.4.8): proof, release, purge, end, completion.
        let dir = TempDir::new();
        let mut store = releasing(&dir);
        let raised = Mutation::CounterRaised {
            counter: Counter::RevocationEpoch,
            to: 1,
        };
        assert_eq!(
            apply(
                &mut store,
                vec![
                    permit(),
                    raised.clone(),
                    Mutation::ResultReleased {
                        release: events_release()
                    },
                ]
            ),
            Err("a result is released only under the current epochs")
        );
        apply(
            &mut store,
            vec![
                permit(),
                Mutation::ResultReleased {
                    release: events_release(),
                },
                Mutation::HeldResultPurged {
                    held_result_id: id("held-1"),
                    at_ms: T0,
                    cause: PurgeCause::Released,
                },
                ended("grant-1", 2),
                raised,
                moved("result-1", 6, "completed"),
            ],
        )
        .unwrap();
        assert_eq!(
            store.read(|r| r.release_of(&id("result-1"))).unwrap(),
            Some(events_release())
        );
        assert_eq!(
            store
                .read(|r| r.releases_of_subject(&id("read-1"), 10))
                .unwrap(),
            vec![events_release()]
        );
        assert_eq!(store.read(|r| r.held_payload(&id("held-1"))).unwrap(), None);
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::ResultReleased {
                    release: events_release()
                }]
            ),
            Err("a result is released from proving_fresh_permit")
        );
        store.verify_replay().unwrap();
    }

    /// Ruling R-26 (review F14): `releases_of_subject` lists the newest releases first by
    /// `released_at_ms`, then the one written last, and stops at `limit`.
    #[test]
    fn the_releases_of_a_subject_are_newest_first_up_to_the_limit() {
        let dir = TempDir::new();
        let mut store = releasing(&dir);
        // result-1 is written first with the newest time; result-2 and result-3 share a time.
        let mut rows = Vec::new();
        for (n, released_at_ms) in [(1, T0 + 2), (2, T0 + 1), (3, T0 + 1)] {
            let request = format!("result-{n}");
            let proof = format!("proof-r{n}");
            let mut mutations = Vec::new();
            if n > 1 {
                mutations.push(Mutation::RequestInserted {
                    row: result_request(&request, "read-1"),
                    due_at_ms: None,
                });
                mutations.extend(to_fresh_permit(&request));
            }
            let row = ReleaseRow {
                release_id: id(&format!("release-{n}")),
                request_id: id(&request),
                proof_id: id(&proof),
                released_at_ms,
                ..events_release()
            };
            mutations.push(fresh_permit(&proof, &request, &["grant-1"]));
            mutations.push(Mutation::ResultReleased {
                release: row.clone(),
            });
            mutations.push(moved(&request, 6, "completed"));
            apply(&mut store, mutations).unwrap();
            rows.push(row);
        }
        let [first, second, third] = <[ReleaseRow; 3]>::try_from(rows).unwrap();
        assert_eq!(
            store
                .read(|r| r.releases_of_subject(&id("read-1"), 10))
                .unwrap(),
            vec![first.clone(), third.clone(), second]
        );
        assert_eq!(
            store
                .read(|r| r.releases_of_subject(&id("read-1"), 2))
                .unwrap(),
            vec![first, third]
        );
        assert!(
            store
                .read(|r| r.releases_of_subject(&id("read-1"), 0))
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .read(|r| r.releases_of_subject(&id("request-1"), 10))
                .unwrap()
                .is_empty()
        );
        store.verify_replay().unwrap();
    }

    /// A.4.3: a release goes only to an agent whose enrollment is approved.
    #[test]
    fn a_release_goes_to_an_approved_agent() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let enrolled = proved(&pending("agent-9"), 'a');
        let mut row = result_request("result-9", "result-9");
        row.request.agent_id = id("agent-9");
        let mut mutations = vec![
            put(&pending("agent-9")),
            put(&enrolled),
            Mutation::AgentPut {
                agent: testing::agent("agent-9", 1),
            },
            put(&approved(&enrolled)),
            Mutation::RequestInserted {
                row,
                due_at_ms: None,
            },
        ];
        mutations.extend(to_fresh_permit("result-9"));
        mutations.push(put(&removed(&approved(&enrolled))));
        apply(&mut store, mutations).unwrap();
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::ResultReleased {
                    release: ReleaseRow {
                        request_id: id("result-9"),
                        subject_request_id: id("result-9"),
                        agent_id: id("agent-9"),
                        ..events_release()
                    }
                }]
            ),
            Err("a release goes to an approved agent")
        );
    }

    /// A.4.3: a calendar list releases its own result with a digest; an effect is released only
    /// for an applied change.
    #[test]
    fn a_list_releases_itself_and_an_effect_needs_an_applied_change() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let mut mutations = vec![Mutation::RequestInserted {
            row: request_of("list-1", "fabric_calendar_list", serde_json::json!({})),
            due_at_ms: None,
        }];
        mutations.extend(to_fresh_permit("list-1"));
        mutations.push(Mutation::RequestInserted {
            row: result_request("result-2", "request-1"),
            due_at_ms: None,
        });
        mutations.extend(to_fresh_permit("result-2"));
        apply(&mut store, mutations).unwrap();
        let list = ReleaseRow {
            release_id: id("release-2"),
            request_id: id("list-1"),
            subject_request_id: id("list-1"),
            kind: ReleaseKind::Calendars,
            proof_id: id("proof-l"),
            held_result_id: None,
            result_digest: Some(testing::digest('d')),
            ..events_release()
        };
        apply(
            &mut store,
            vec![
                fresh_permit("proof-l", "list-1", &["grant-1"]),
                Mutation::ResultReleased { release: list },
                moved("list-1", 6, "completed"),
            ],
        )
        .unwrap();
        let effect = ReleaseRow {
            release_id: id("release-3"),
            request_id: id("result-2"),
            subject_request_id: id("request-1"),
            kind: ReleaseKind::Effect,
            proof_id: id("proof-e"),
            grant_ids: Vec::new(),
            held_result_id: None,
            result_digest: Some(testing::digest('d')),
            ..events_release()
        };
        assert_eq!(
            apply(
                &mut store,
                vec![
                    fresh_permit("proof-e", "result-2", &[]),
                    Mutation::ResultReleased { release: effect },
                ]
            ),
            Err("an effect is released once applied")
        );
        store.verify_replay().unwrap();
    }

    /// A.4.3 and ruling R-7: the refusals of the release guards that the tests above do not
    /// reach: an unknown subject, a releasing request that is neither a list nor a result request,
    /// an effect of a read, a held result named by a list's release, and a purged held result.
    #[test]
    fn a_release_names_a_known_subject_and_what_its_kind_needs() {
        let permit = || fresh_permit("proof-r", "result-1", &["grant-1"]);
        let release = |row: ReleaseRow, before: Vec<Mutation>| {
            let dir = TempDir::new();
            let mut store = releasing(&dir);
            let mut mutations = before;
            mutations.push(Mutation::ResultReleased { release: row });
            apply(&mut store, mutations)
        };
        assert_eq!(
            release(
                ReleaseRow {
                    subject_request_id: id("read-9"),
                    ..events_release()
                },
                vec![permit()]
            ),
            Err("a release names a known subject")
        );
        assert_eq!(
            release(
                ReleaseRow {
                    kind: ReleaseKind::Effect,
                    grant_ids: Vec::new(),
                    held_result_id: None,
                    result_digest: Some(testing::digest('d')),
                    ..events_release()
                },
                vec![fresh_permit("proof-r", "result-1", &[])]
            ),
            Err("an effect is released for a change")
        );
        // The held result of the subject is purged before the release.
        assert_eq!(
            release(
                events_release(),
                vec![
                    Mutation::HeldResultPurged {
                        held_result_id: id("held-1"),
                        at_ms: T0,
                        cause: PurgeCause::Expired,
                    },
                    permit(),
                ]
            ),
            Err("a release names the unpurged held result of its subject")
        );
        // A read request in proving_fresh_permit releases nothing.
        let mut before = vec![Mutation::RequestInserted {
            row: read_request("read-2"),
            due_at_ms: None,
        }];
        before.extend(to_fresh_permit("read-2"));
        before.push(fresh_permit("proof-x", "read-2", &["grant-1"]));
        assert_eq!(
            release(
                ReleaseRow {
                    request_id: id("read-2"),
                    proof_id: id("proof-x"),
                    ..events_release()
                },
                before
            ),
            Err("a result is released by a calendar list or a result request")
        );
        // A list's release that names a held result.
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let mut mutations = vec![Mutation::RequestInserted {
            row: request_of("list-1", "fabric_calendar_list", serde_json::json!({})),
            due_at_ms: None,
        }];
        mutations.extend(to_fresh_permit("list-1"));
        apply(&mut store, mutations).unwrap();
        assert_eq!(
            apply(
                &mut store,
                vec![
                    fresh_permit("proof-l", "list-1", &["grant-1"]),
                    Mutation::ResultReleased {
                        release: ReleaseRow {
                            release_id: id("release-2"),
                            request_id: id("list-1"),
                            subject_request_id: id("list-1"),
                            kind: ReleaseKind::Calendars,
                            proof_id: id("proof-l"),
                            held_result_id: Some(id("held-1")),
                            result_digest: Some(testing::digest('d')),
                            ..events_release()
                        },
                    },
                ]
            ),
            Err("a release names a held result exactly for availability and events")
        );
    }

    /// A.4.3 and ruling R-7: a result is held only while its read is dispatching, once, under
    /// the consumed authorization of its last attempt; a read attempt starts only after the
    /// last one finished.
    #[test]
    fn a_held_result_needs_its_dispatching_read_and_a_finished_attempt() {
        let dir = TempDir::new();
        let mut store = queued_read(&dir);
        assert_eq!(
            apply(
                &mut store,
                vec![Mutation::HeldResultStored { held: held_row() }]
            ),
            Err("a result is held only while its read is dispatching")
        );

        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        assert_eq!(
            apply(
                &mut store,
                vec![
                    read_finished(1, T0, ReadOutcome::Held),
                    Mutation::HeldResultStored { held: held_row() },
                    Mutation::HeldResultStored {
                        held: HeldResultRow {
                            held_result_id: id("held-2"),
                            ..held_row()
                        },
                    },
                ]
            ),
            Err("a request holds one result")
        );
        // No apply makes a consumed authorization unused again (AuthorizationConsumed and
        // AuthorizationVoided both start from issued, and a read attempt needs it consumed), so
        // the column is set back by hand to reach the guard.
        store
            .connection()
            .execute(
                "UPDATE authorizations SET state = 'issued', consumed_at_ms = NULL \
                 WHERE authorization_id = 'auth-r1'",
                [],
            )
            .unwrap();
        assert_eq!(
            apply(
                &mut store,
                vec![
                    read_finished(1, T0, ReadOutcome::Held),
                    Mutation::HeldResultStored { held: held_row() },
                ]
            ),
            Err("a held read's authorization is consumed")
        );

        // Back to queued with attempt 1 unfinished: attempt 2 does not start.
        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        apply(
            &mut store,
            vec![
                moved("read-1", 8, "retry_wait"),
                moved("read-1", 9, "proving_fresh_permit"),
                moved("read-1", 10, "queued"),
                Mutation::AuthorizationIssued {
                    record: crate::rows::AuthorizationRecord {
                        attempt: 2,
                        ..testing::authorization("auth-r2", "read-1", "agent-1", "grant-1", 1, T0)
                    },
                },
                Mutation::AuthorizationConsumed {
                    authorization_id: id("auth-r2"),
                    at_ms: T0,
                },
            ],
        )
        .unwrap();
        assert_eq!(
            apply(&mut store, vec![read_attempt(2, "auth-r2")]),
            Err("a read attempt starts after the last one finished")
        );
        apply(
            &mut store,
            vec![
                read_finished(1, T0, ReadOutcome::Transient),
                read_attempt(2, "auth-r2"),
            ],
        )
        .unwrap();
        store.verify_replay().unwrap();
    }

    const DELETE: &str = "fabric_calendar_propose_delete";
    const RESPONSE: &str = "fabric_calendar_propose_response";

    /// The moves of a new request through `queued` to `dispatching` (revision 7).
    fn to_dispatching(request: &str) -> Vec<Mutation> {
        let mut moves = to_fresh_permit(request);
        moves.push(moved(request, 6, "queued"));
        moves.push(moved(request, 7, "dispatching"));
        moves
    }

    /// The world with three changes of `agent-1` dispatching, each with its effect: `request-1`
    /// a create (`effect-1`), `request-3` a delete of `event-7` (`effect-3`) and `request-4` a
    /// response to one occurrence of it (`effect-4`).
    fn dispatching_changes(dir: &TempDir) -> Store {
        let mut store = testing::world(dir);
        let mut mutations = Vec::new();
        for (request, tool) in [("request-3", DELETE), ("request-4", RESPONSE)] {
            mutations.push(Mutation::RequestInserted {
                row: testing::request(request, "agent-1", tool),
                due_at_ms: None,
            });
        }
        for (effect, request, tool) in [
            ("effect-1", "request-1", CREATE),
            ("effect-3", "request-3", DELETE),
            ("effect-4", "request-4", RESPONSE),
        ] {
            mutations.extend(to_dispatching(request));
            mutations.push(reserve(testing::effect(effect, request, tool)));
        }
        apply(&mut store, mutations).unwrap();
        store
    }

    const UPDATE: &str = "fabric_calendar_propose_update";
    const INVITATION: &str = "fabric_calendar_propose_invitation";

    /// A new request of `agent-1` for `tool`. An update targets `event-5` and an invitation
    /// `event-6`; the other tools take the action of [`testing::action`].
    fn change_request(request: &str, tool: &str) -> RequestRow {
        let target =
            |event_id: &str| serde_json::json!({ "event_id": event_id, "revision": "rev-1" });
        let arguments = match tool {
            UPDATE => serde_json::json!({
                "account_id": "account-1",
                "calendar_id": "calendar-1",
                "event": target("event-5"),
                "changes": { "title": "Renamed", "start": null, "end": null,
                             "description": null, "location": null },
                "send_updates": "none",
                "task": "rename the review",
            }),
            INVITATION => serde_json::json!({
                "account_id": "account-1",
                "calendar_id": "calendar-1",
                "event": target("event-6"),
                "attendees": ["ann@example.com"],
                "send_updates": "none",
                "task": "invite ann",
            }),
            other => return testing::request(request, "agent-1", other),
        };
        let mut row = serde_json::to_value(testing::request(request, "agent-1", DELETE)).unwrap();
        row["request"]["tool"] = serde_json::json!(tool);
        row["action"] = serde_json::json!({ "tool": tool, "arguments": arguments });
        testing::from(row)
    }

    /// Brings each `(effect, request, tool)` to `dispatching` with its effect reserved; a create
    /// reserves `fabriccreated` followed by the effect's number.
    fn dispatch(store: &mut Store, changes: &[(&str, &str, &str)]) {
        let mut mutations = Vec::new();
        for &(effect, request, tool) in changes {
            mutations.push(Mutation::RequestInserted {
                row: change_request(request, tool),
                due_at_ms: None,
            });
            mutations.extend(to_dispatching(request));
            let number = effect.trim_start_matches("effect-");
            mutations.push(reserve(EffectRow {
                provider_event_id: (tool == CREATE).then(|| format!("fabriccreated{number:0>4}")),
                ..testing::effect(effect, request, tool)
            }));
        }
        apply(store, mutations).unwrap();
    }

    fn event_ref(event_id: &str, revision: &str) -> EventRef {
        testing::from(serde_json::json!({ "event_id": event_id, "revision": revision }))
    }

    fn effect_event(
        effect: &str,
        event: Option<(&str, &str)>,
        notification: Notification,
        evidence: Option<&str>,
    ) -> Mutation {
        Mutation::EffectEventRecorded {
            effect_id: id(effect),
            event: event.map(|(event_id, revision)| event_ref(event_id, revision)),
            notification,
            evidence_id: evidence.map(id),
            at_ms: T0,
        }
    }

    const EVIDENCE: &[u8] = b"{\"before\":null,\"raw\":\"{}\"}";

    fn evidence_digest() -> Digest {
        Digest::new(crate::read::content_digest(EVIDENCE)).unwrap()
    }

    /// One write of `mutations`, then `put_evidence` of [`EVIDENCE`] under `evidence` when given.
    fn with_evidence(
        store: &mut Store,
        evidence: Option<&str>,
        mutations: Vec<Mutation>,
    ) -> Result<(), &'static str> {
        let result = store.write(testing::meta("request.attempt", T0), |tx| {
            for mutation in mutations {
                tx.apply(mutation)?;
            }
            if let Some(evidence_id) = evidence {
                tx.put_evidence(&id(evidence_id), &evidence_digest(), EVIDENCE)?;
            }
            Ok::<_, TxError<()>>(())
        });
        match result {
            Ok(_) => Ok(()),
            result => Err(refused_with(result)),
        }
    }

    fn calendar() -> CalendarRef {
        testing::from(serde_json::json!({ "account_id": "account-1", "calendar_id": "calendar-1" }))
    }

    fn system_proof_row(
        proof_id: &str,
        request: Option<&str>,
        outcome: ProofOutcome,
        prover: ProverKind,
    ) -> SystemProofRow {
        SystemProofRow {
            proof_id: id(proof_id),
            action_kind: SystemActionKind::Refresh,
            account_id: id("account-1"),
            serves_request_id: request.map(id),
            action_digest: testing::digest('c'),
            prover_kind: prover,
            record: SystemProofRecord {
                action: SystemAction::Refresh {
                    calendar: calendar(),
                },
                outcome,
                failing_rule: None,
                fence: testing::fence(),
                undecided_reason: None,
                check_theory_text: None,
            },
            recorded_at_ms: T0,
        }
    }

    fn system_proof(proof_id: &str, request: &str) -> Mutation {
        Mutation::SystemProofRecorded {
            proof: system_proof_row(
                proof_id,
                Some(request),
                ProofOutcome::Permit,
                ProverKind::Isabelle,
            ),
        }
    }

    /// A found observation of `event-7` at `rev-1` for `request`, permitted by `proof`.
    fn observation(
        observation_id: &str,
        request: &str,
        proof: &str,
        purpose: ObservationPurpose,
        observed_at_ms: i64,
    ) -> ObservationRow {
        ObservationRow {
            observation_id: id(observation_id),
            request_id: id(request),
            purpose,
            proof_id: id(proof),
            account_id: id("account-1"),
            calendar_id: id("calendar-1"),
            event_id: "event-7".to_owned(),
            outcome: ObservationOutcome::Found,
            revision: Some("rev-1".to_owned()),
            facts: None,
            matches_approved: None,
            evidence_id: None,
            observed_at_ms,
        }
    }

    fn observed(observation: ObservationRow) -> Mutation {
        Mutation::ObservationRecorded { observation }
    }

    fn facts() -> ObservedEvent {
        ObservedEvent {
            calendar: calendar(),
            event_id: "event-7".to_owned(),
            revision: "rev-1".to_owned(),
            fabric_created: false,
            recurring: true,
            default_type: true,
            timed: true,
            invitation: true,
            attendees: vec!["ann@example.com".to_owned()],
            occurrence_start_ms: Some(T0),
        }
    }

    /// A.4.3: an effect event is recorded while the request is dispatching or reconciling, names
    /// the event its change targets, none for a delete, and evidence only for an attempt's
    /// answer. A reconcile answer leaves the attempt's evidence (ruling Q-5).
    #[test]
    fn an_effect_event_is_the_event_its_change_targets() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(
            &mut store,
            vec![reserve(EffectRow {
                provider_event_id: Some("fabriccreated0002".to_owned()),
                ..testing::effect("effect-2", "request-2", CREATE)
            })],
        )
        .unwrap();
        let sent = Notification::Sent;
        assert_eq!(
            apply(&mut store, vec![effect_event("effect-9", None, sent, None)]),
            Err("an effect event belongs to a reserved effect")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![effect_event(
                    "effect-2",
                    Some(("fabriccreated0002", "rev-1")),
                    sent,
                    None
                )]
            ),
            Err("an effect event is recorded while its request is dispatching or reconciling")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![effect_event(
                    "effect-1",
                    Some(("event-7", "rev-1")),
                    sent,
                    None
                )]
            ),
            Err("an effect event is the event its change targets")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![effect_event(
                    "effect-4",
                    Some(("event-7", "rev-2")),
                    sent,
                    None
                )]
            ),
            Err("an effect event is the event its change targets")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![effect_event(
                    "effect-3",
                    Some(("event-7", "rev-2")),
                    sent,
                    None
                )]
            ),
            Err("a delete records no event")
        );
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-1"))).unwrap(),
            None
        );
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-9"))).unwrap(),
            None
        );
        apply(
            &mut store,
            vec![
                effect_event(
                    "effect-4",
                    Some(("event-7_20261120", "rev-2")),
                    Notification::NotRequested,
                    None,
                ),
                effect_event("effect-3", None, sent, None),
            ],
        )
        .unwrap();
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-4"))).unwrap(),
            Some((
                Some(event_ref("event-7_20261120", "rev-2")),
                Notification::NotRequested
            ))
        );
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-3"))).unwrap(),
            Some((None, sent))
        );
        // The update and invitation arms of the target; an answer that names no event; a later
        // answer of the attempt without evidence clears the earlier evidence.
        dispatch(
            &mut store,
            &[
                ("effect-5", "request-5", UPDATE),
                ("effect-6", "request-6", INVITATION),
            ],
        );
        for (effect, wrong) in [
            ("effect-5", "event-6"),
            ("effect-5", "event-7"),
            ("effect-6", "event-5"),
            ("effect-6", "event-7"),
        ] {
            assert_eq!(
                apply(
                    &mut store,
                    vec![effect_event(effect, Some((wrong, "rev-2")), sent, None)]
                ),
                Err("an effect event is the event its change targets"),
                "{effect} {wrong}"
            );
        }
        with_evidence(
            &mut store,
            Some("evidence-2"),
            vec![
                effect_event(
                    "effect-5",
                    Some(("event-5", "rev-2")),
                    sent,
                    Some("evidence-2"),
                ),
                effect_event("effect-6", None, Notification::Unknown, None),
            ],
        )
        .unwrap();
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-5"))).unwrap(),
            Some((Some(event_ref("event-5", "rev-2")), sent))
        );
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-6"))).unwrap(),
            Some((None, Notification::Unknown))
        );
        assert_eq!(
            store.read(|r| r.effect_evidence(&id("effect-5"))).unwrap(),
            Some(id("evidence-2"))
        );
        apply(
            &mut store,
            vec![
                effect_event("effect-5", Some(("event-5", "rev-3")), sent, None),
                effect_event("effect-6", Some(("event-6", "rev-2")), sent, None),
            ],
        )
        .unwrap();
        assert_eq!(
            store.read(|r| r.effect_evidence(&id("effect-5"))).unwrap(),
            None
        );
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-6"))).unwrap(),
            Some((Some(event_ref("event-6", "rev-2")), sent))
        );
        // V23: an attempt's answer that named no event keeps its evidence.
        with_evidence(
            &mut store,
            Some("evidence-1"),
            vec![effect_event(
                "effect-1",
                None,
                Notification::Unknown,
                Some("evidence-1"),
            )],
        )
        .unwrap();
        assert_eq!(
            store.read(|r| r.effect_evidence(&id("effect-1"))).unwrap(),
            Some(id("evidence-1"))
        );
        assert_eq!(
            store.read(|r| r.evidence(&id("evidence-1"))).unwrap(),
            Some(EVIDENCE.to_vec())
        );
        apply(
            &mut store,
            vec![
                moved("request-1", 8, "outcome_unknown"),
                moved("request-1", 9, "reconciling"),
            ],
        )
        .unwrap();
        assert_eq!(
            apply(&mut store, vec![effect_event("effect-1", None, sent, None)]),
            Err("a reconcile answer records the event of its change")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![effect_event(
                    "effect-1",
                    Some(("fabriccreated0001", "rev-3")),
                    sent,
                    Some("evidence-1")
                )]
            ),
            Err("evidence is named only by an attempt's answer")
        );
        apply(
            &mut store,
            vec![effect_event(
                "effect-1",
                Some(("fabriccreated0001", "rev-3")),
                sent,
                None,
            )],
        )
        .unwrap();
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-1"))).unwrap(),
            Some((Some(event_ref("fabriccreated0001", "rev-3")), sent))
        );
        assert_eq!(
            store.read(|r| r.effect_evidence(&id("effect-1"))).unwrap(),
            Some(id("evidence-1"))
        );
        assert_eq!(
            store.read(|r| r.effect_evidence(&id("effect-3"))).unwrap(),
            None
        );
        // A reconcile answer of a delete records no event either.
        apply(
            &mut store,
            vec![
                moved("request-3", 8, "outcome_unknown"),
                moved("request-3", 9, "reconciling"),
            ],
        )
        .unwrap();
        assert_eq!(
            apply(
                &mut store,
                vec![effect_event(
                    "effect-3",
                    Some(("event-7", "rev-2")),
                    sent,
                    None
                )]
            ),
            Err("a delete records no event")
        );
        apply(
            &mut store,
            vec![effect_event(
                "effect-3",
                None,
                Notification::NotRequested,
                None,
            )],
        )
        .unwrap();
        assert_eq!(
            store.read(|r| r.effect_event(&id("effect-3"))).unwrap(),
            Some((None, Notification::NotRequested))
        );
        store.verify_replay().unwrap();
    }

    /// The readers of the ids a create reserved read version 1 columns only.
    #[test]
    fn a_reserved_event_id_names_its_create() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(
            &mut store,
            vec![reserve(EffectRow {
                provider_event_id: Some("fabriccreated0000".to_owned()),
                ..testing::effect("effect-2", "request-2", CREATE)
            })],
        )
        .unwrap();
        assert_eq!(
            store
                .read(|r| r.created_event(&calendar(), "fabriccreated0001"))
                .unwrap(),
            Some(id("request-1"))
        );
        assert_eq!(
            store
                .read(|r| r.created_event(&calendar(), "event-7"))
                .unwrap(),
            None
        );
        assert_eq!(
            store.read(|r| r.created_events(&calendar())).unwrap(),
            vec![
                ("fabriccreated0000".to_owned(), id("request-2")),
                ("fabriccreated0001".to_owned(), id("request-1")),
            ]
        );
        let other: CalendarRef = testing::from(
            serde_json::json!({ "account_id": "account-1", "calendar_id": "calendar-2" }),
        );
        assert!(store.read(|r| r.created_events(&other)).unwrap().is_empty());
        // The id is reserved in calendar-1 of account-1 only.
        let other_account: CalendarRef = testing::from(
            serde_json::json!({ "account_id": "account-2", "calendar_id": "calendar-1" }),
        );
        for elsewhere in [&other, &other_account] {
            assert_eq!(
                store
                    .read(|r| r.created_event(elsewhere, "fabriccreated0001"))
                    .unwrap(),
                None
            );
        }
        assert!(
            store
                .read(|r| r.created_events(&other_account))
                .unwrap()
                .is_empty()
        );
    }

    /// A.4.4: evidence commits only with a change that names it, a named evidence row must
    /// exist, possibly from an earlier write (the dedupe of D.6.2), and a refused put leaves its
    /// change without its row, so nothing commits.
    #[test]
    fn the_commit_check_refuses_evidence_that_is_missing_or_not_named() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(&mut store, vec![system_proof("proof-s1", "request-3")]).unwrap();
        let head = store.read(|r| r.meta()).unwrap().ledger_head_seq;
        let named = |evidence: &str| {
            observed(ObservationRow {
                evidence_id: Some(id(evidence)),
                ..observation(
                    "obs-1",
                    "request-3",
                    "proof-s1",
                    ObservationPurpose::Observe,
                    T0,
                )
            })
        };
        assert_eq!(
            with_evidence(&mut store, None, vec![named("evidence-1")]),
            Err("named evidence commits with its row")
        );
        assert_eq!(
            with_evidence(
                &mut store,
                None,
                vec![effect_event(
                    "effect-3",
                    None,
                    Notification::Sent,
                    Some("evidence-1")
                )]
            ),
            Err("named evidence commits with its row")
        );
        assert_eq!(
            with_evidence(&mut store, Some("evidence-1"), vec![]),
            Err("evidence is put only with the change that names it")
        );
        assert_eq!(
            with_evidence(
                &mut store,
                Some("evidence-1"),
                vec![observed(observation(
                    "obs-1",
                    "request-3",
                    "proof-s1",
                    ObservationPurpose::Observe,
                    T0
                ))]
            ),
            Err("evidence is put only with the change that names it")
        );
        let refused_put = store.write(testing::meta("provider.observation", T0), |tx| {
            assert_eq!(
                tx.put_evidence(&id("evidence-1"), &testing::digest('f'), EVIDENCE),
                Err(invariant("evidence matches its digest"))
            );
            let large = vec![b' '; crate::MAX_EVIDENCE_BYTES + 1];
            let large_digest = Digest::new(crate::read::content_digest(&large)).unwrap();
            assert_eq!(
                tx.put_evidence(&id("evidence-1"), &large_digest, &large),
                Err(invariant("evidence is at most MAX_EVIDENCE_BYTES"))
            );
            tx.apply(named("evidence-1"))?;
            Ok::<_, TxError<()>>(())
        });
        assert_eq!(
            refused_with(refused_put),
            "named evidence commits with its row"
        );
        assert_eq!(store.read(|r| r.meta()).unwrap().ledger_head_seq, head);
        assert!(
            store
                .read(|r| r.observations_of(&id("request-3")))
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.read(|r| r.evidence(&id("evidence-1"))).unwrap(), None);

        with_evidence(&mut store, Some("evidence-1"), vec![named("evidence-1")]).unwrap();
        assert_eq!(
            store
                .read(|r| r.evidence_digest(&id("evidence-1")))
                .unwrap(),
            Some(evidence_digest())
        );
        // The dedupe of D.6.2: a later observation of the same event and revision names the row.
        let latest = store
            .read(|r| r.latest_found_observation_of_event(&calendar(), "event-7"))
            .unwrap()
            .unwrap();
        assert_eq!(latest.evidence_id, Some(id("evidence-1")));
        apply(&mut store, vec![system_proof("proof-s2", "request-4")]).unwrap();
        apply(
            &mut store,
            vec![observed(ObservationRow {
                evidence_id: Some(id("evidence-1")),
                ..observation(
                    "obs-2",
                    "request-4",
                    "proof-s2",
                    ObservationPurpose::Reconcile,
                    T0 + 1,
                )
            })],
        )
        .unwrap();
        assert_eq!(
            store
                .read(|r| r.latest_found_observation_of_event(&calendar(), "event-7"))
                .unwrap()
                .map(|o| o.observation_id),
            Some(id("obs-2"))
        );
        // A later row that found nothing, and a later found row of another calendar, are not the
        // latest found observation of the event.
        let other_calendar = ObservationRow {
            calendar_id: id("calendar-2"),
            ..observation(
                "obs-4",
                "request-4",
                "proof-s2",
                ObservationPurpose::Reconcile,
                T0 + 3,
            )
        };
        apply(
            &mut store,
            vec![
                observed(ObservationRow {
                    outcome: ObservationOutcome::Absent,
                    revision: None,
                    ..observation(
                        "obs-3",
                        "request-4",
                        "proof-s2",
                        ObservationPurpose::Reconcile,
                        T0 + 2,
                    )
                }),
                observed(other_calendar.clone()),
            ],
        )
        .unwrap();
        assert_eq!(
            store
                .read(|r| r.latest_found_observation_of_event(&calendar(), "event-7"))
                .unwrap()
                .map(|o| o.observation_id),
            Some(id("obs-2"))
        );
        let calendar_2: CalendarRef = testing::from(
            serde_json::json!({ "account_id": "account-1", "calendar_id": "calendar-2" }),
        );
        assert_eq!(
            store
                .read(|r| r.latest_found_observation_of_event(&calendar_2, "event-7"))
                .unwrap(),
            Some(other_calendar)
        );
        store
            .connection()
            .execute(
                "UPDATE observation_evidence SET content = ?1",
                [b"changed".to_vec()],
            )
            .unwrap();
        assert_eq!(store.read(|r| r.evidence(&id("evidence-1"))).unwrap(), None);
    }

    /// Ruling R-18: of observations at one `observed_at_ms`, the row written last is the latest,
    /// whatever their ids. `observations` is a rowid table, and replay applies the ledger's rows
    /// in order, so the rowid order is the order of the writes, also after a replay or a reopen.
    #[test]
    fn observations_of_one_time_are_read_in_the_order_written() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(&mut store, vec![system_proof("proof-s1", "request-3")]).unwrap();
        let at = |observation_id: &str, revision: &str| ObservationRow {
            revision: Some(revision.to_owned()),
            ..observation(
                observation_id,
                "request-3",
                "proof-s1",
                ObservationPurpose::Observe,
                T0,
            )
        };
        // Written first with the larger id, then with the smaller one, in two writes.
        let first = at("obs-ffff", "rev-a");
        let last = at("obs-0000", "rev-b");
        apply(&mut store, vec![observed(first.clone())]).unwrap();
        apply(&mut store, vec![observed(last.clone())]).unwrap();
        let read = |store: &Store| {
            store
                .read(|r| {
                    Ok((
                        r.latest_observation(&id("request-3"))?,
                        r.observations_of(&id("request-3"))?,
                        r.latest_found_observation_of_event(&calendar(), "event-7")?,
                    ))
                })
                .unwrap()
        };
        let expected = (
            Some(last.clone()),
            vec![first.clone(), last.clone()],
            Some(last.clone()),
        );
        assert_eq!(read(&store), expected);
        store.verify_replay().unwrap();
        store.close().unwrap();
        let store = Store::open(testing::options(&dir, T0)).unwrap();
        assert_eq!(read(&store), expected);

        // The same within one write, and for the event reader across requests.
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(
            &mut store,
            vec![
                system_proof("proof-s1", "request-3"),
                system_proof("proof-s2", "request-4"),
            ],
        )
        .unwrap();
        let of_request_4 = ObservationRow {
            revision: Some("rev-c".to_owned()),
            ..observation(
                "obs-0001",
                "request-4",
                "proof-s2",
                ObservationPurpose::Reconcile,
                T0,
            )
        };
        apply(
            &mut store,
            vec![observed(first.clone()), observed(of_request_4.clone())],
        )
        .unwrap();
        assert_eq!(
            store
                .read(|r| r.latest_found_observation_of_event(&calendar(), "event-7"))
                .unwrap(),
            Some(of_request_4)
        );
        apply(&mut store, vec![observed(last.clone())]).unwrap();
        assert_eq!(read(&store), expected);
        store.verify_replay().unwrap();
    }

    /// Ruling R-19: `evidence_digest` reads a row whose content no longer matches its digest as
    /// absent, as `evidence` does.
    #[test]
    fn a_mismatched_evidence_row_has_no_digest() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(&mut store, vec![system_proof("proof-s1", "request-3")]).unwrap();
        let named = observed(ObservationRow {
            evidence_id: Some(id("evidence-1")),
            ..observation(
                "obs-1",
                "request-3",
                "proof-s1",
                ObservationPurpose::Observe,
                T0,
            )
        });
        with_evidence(&mut store, Some("evidence-1"), vec![named]).unwrap();
        assert_eq!(
            store
                .read(|r| r.evidence_digest(&id("evidence-1")))
                .unwrap(),
            Some(evidence_digest())
        );
        store
            .connection()
            .execute(
                "UPDATE observation_evidence SET content = ?1 WHERE evidence_id = 'evidence-1'",
                [b"changed".to_vec()],
            )
            .unwrap();
        assert_eq!(
            store
                .read(|r| r.evidence_digest(&id("evidence-1")))
                .unwrap(),
            None
        );
        assert_eq!(store.read(|r| r.evidence(&id("evidence-1"))).unwrap(), None);
        assert_eq!(
            store
                .read(|r| r.evidence_digest(&id("evidence-9")))
                .unwrap(),
            None
        );
    }

    /// Ruling R-26 (review F12): evidence of exactly `MAX_EVIDENCE_BYTES` is put and read back;
    /// one byte more is refused (`the_commit_check_refuses_evidence_that_is_missing_or_not_named`).
    #[test]
    fn evidence_of_exactly_the_bound_is_put() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(&mut store, vec![system_proof("proof-s1", "request-3")]).unwrap();
        let content = vec![b' '; crate::MAX_EVIDENCE_BYTES];
        let digest = Digest::new(crate::read::content_digest(&content)).unwrap();
        store
            .write(testing::meta("provider.observation", T0), |tx| {
                tx.put_evidence(&id("evidence-max"), &digest, &content)?;
                tx.apply(observed(ObservationRow {
                    evidence_id: Some(id("evidence-max")),
                    ..observation(
                        "obs-1",
                        "request-3",
                        "proof-s1",
                        ObservationPurpose::Observe,
                        T0,
                    )
                }))?;
                Ok::<_, TxError<()>>(())
            })
            .unwrap();
        assert_eq!(
            store.read(|r| r.evidence(&id("evidence-max"))).unwrap(),
            Some(content)
        );
        assert_eq!(
            store
                .read(|r| r.evidence_digest(&id("evidence-max")))
                .unwrap(),
            Some(digest)
        );
    }

    /// Ruling R-26 (review F12): a second put of one id fails as a fault of the store, which ends
    /// the write, and nothing commits.
    #[test]
    fn a_second_put_of_one_id_commits_nothing() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(&mut store, vec![system_proof("proof-s1", "request-3")]).unwrap();
        let head = store.read(|r| r.meta()).unwrap().ledger_head_seq;
        let named = |observation_id: &str| {
            observed(ObservationRow {
                evidence_id: Some(id("evidence-1")),
                ..observation(
                    observation_id,
                    "request-3",
                    "proof-s1",
                    ObservationPurpose::Observe,
                    T0,
                )
            })
        };
        let twice = store.write(testing::meta("provider.observation", T0), |tx| {
            tx.put_evidence(&id("evidence-1"), &evidence_digest(), EVIDENCE)?;
            tx.apply(named("obs-1"))?;
            let again = tx.put_evidence(&id("evidence-1"), &evidence_digest(), EVIDENCE);
            assert!(matches!(again, Err(StoreFault::Sql { .. })), "{again:?}");
            assert!(tx.apply(named("obs-2")).is_err());
            Ok::<_, TxError<()>>(())
        });
        assert!(
            matches!(twice, Err(TxError::Fault(StoreFault::Sql { .. }))),
            "{twice:?}"
        );
        assert_eq!(store.read(|r| r.meta()).unwrap().ledger_head_seq, head);
        assert_eq!(store.read(|r| r.evidence(&id("evidence-1"))).unwrap(), None);

        // The same for a held payload.
        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        let head = store.read(|r| r.meta()).unwrap().ledger_head_seq;
        let twice = store.write(testing::meta_of("request.read", T0, "read-1"), |tx| {
            tx.apply(read_finished(1, T0, ReadOutcome::Held))?;
            tx.apply(Mutation::HeldResultStored { held: held_row() })?;
            tx.put_held_payload(&id("held-1"), &content_digest(), CONTENT)?;
            let again = tx.put_held_payload(&id("held-1"), &content_digest(), CONTENT);
            assert!(matches!(again, Err(StoreFault::Sql { .. })), "{again:?}");
            Ok::<_, TxError<()>>(())
        });
        assert!(
            matches!(twice, Err(TxError::Fault(StoreFault::Sql { .. }))),
            "{twice:?}"
        );
        assert_eq!(store.read(|r| r.meta()).unwrap().ledger_head_seq, head);
        assert!(
            store
                .read(|r| r.held_result_of(&id("read-1")))
                .unwrap()
                .is_none()
        );
    }

    /// A.4.3: a system proof serves a known request and its kind is its action's; an
    /// observation rests on an Isabelle permit serving its request, and its revision, facts and
    /// match fit its purpose and outcome (ruling Q-4).
    #[test]
    fn an_observation_rests_on_a_system_permit_of_its_request() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        let proof = |change: fn(&mut SystemProofRow)| {
            let mut row = system_proof_row(
                "proof-s1",
                Some("request-3"),
                ProofOutcome::Permit,
                ProverKind::Isabelle,
            );
            change(&mut row);
            Mutation::SystemProofRecorded { proof: row }
        };
        assert_eq!(
            apply(
                &mut store,
                vec![proof(|p| p.serves_request_id = Some(id("request-9")))]
            ),
            Err("the request exists")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![proof(|p| p.action_kind = SystemActionKind::Reconcile)]
            ),
            Err("a system proof's kind is its action's")
        );
        apply(
            &mut store,
            vec![
                proof(|p| p.serves_request_id = None),
                proof(|_| {}),
                proof(|p| p.proof_id = id("proof-s2")),
                Mutation::SystemProofRecorded {
                    proof: system_proof_row(
                        "proof-s3",
                        Some("request-3"),
                        ProofOutcome::Undecided,
                        ProverKind::Isabelle,
                    ),
                },
                Mutation::SystemProofRecorded {
                    proof: system_proof_row(
                        "proof-s4",
                        Some("request-3"),
                        ProofOutcome::Permit,
                        ProverKind::Synthetic,
                    ),
                },
                system_proof("proof-s5", "request-4"),
            ],
        )
        .unwrap();
        let newest: Vec<Id> = store
            .read(|r| r.system_proofs_of(&id("request-3"), 2))
            .unwrap()
            .into_iter()
            .map(|p| p.proof_id)
            .collect();
        assert_eq!(newest, vec![id("proof-s4"), id("proof-s3")]);
        assert_eq!(
            store
                .read(|r| r.system_proofs_of(&id("request-3"), 10))
                .unwrap()
                .len(),
            4
        );

        let observe = |change: fn(&mut ObservationRow)| {
            let mut row = observation(
                "obs-1",
                "request-3",
                "proof-s1",
                ObservationPurpose::Observe,
                T0,
            );
            change(&mut row);
            observed(row)
        };
        let rests = "an observation rests on a permit of the Isabelle prover for its request";
        assert_eq!(
            apply(
                &mut store,
                vec![observe(|o| o.request_id = id("request-9"))]
            ),
            Err("the request exists")
        );
        for proof_id in ["proof-s3", "proof-s4", "proof-s5", "proof-s9"] {
            let row = observation(
                "obs-1",
                "request-3",
                proof_id,
                ObservationPurpose::Observe,
                T0,
            );
            assert_eq!(
                apply(&mut store, vec![observed(row)]),
                Err(rests),
                "{proof_id}"
            );
        }
        assert_eq!(
            apply(&mut store, vec![observe(|o| o.revision = None)]),
            Err("an observation has a revision exactly when it found the event")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![observe(|o| o.outcome = ObservationOutcome::Cancelled)]
            ),
            Err("an observation has a revision exactly when it found the event")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![observe(|o| {
                    o.purpose = ObservationPurpose::Reconcile;
                    o.facts = Some(facts());
                })]
            ),
            Err("only an observe that found the event has facts")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![observe(|o| o.matches_approved = Some(true))]
            ),
            Err("only a reconcile that found the event says whether it matches")
        );
        // Facts and a match need an event found, not only the purpose.
        assert_eq!(
            apply(
                &mut store,
                vec![observe(|o| {
                    o.outcome = ObservationOutcome::Absent;
                    o.revision = None;
                    o.facts = Some(facts());
                })]
            ),
            Err("only an observe that found the event has facts")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![observe(|o| {
                    o.purpose = ObservationPurpose::Reconcile;
                    o.proof_id = id("proof-s2");
                    o.outcome = ObservationOutcome::Cancelled;
                    o.revision = None;
                    o.matches_approved = Some(true);
                })]
            ),
            Err("only a reconcile that found the event says whether it matches")
        );
        let first = ObservationRow {
            facts: Some(facts()),
            ..observation(
                "obs-1",
                "request-3",
                "proof-s1",
                ObservationPurpose::Observe,
                T0,
            )
        };
        let reconciled = ObservationRow {
            matches_approved: Some(false),
            ..observation(
                "obs-2",
                "request-3",
                "proof-s2",
                ObservationPurpose::Reconcile,
                T0 + 2,
            )
        };
        let absent = ObservationRow {
            outcome: ObservationOutcome::Absent,
            revision: None,
            ..observation(
                "obs-3",
                "request-3",
                "proof-s1",
                ObservationPurpose::Observe,
                T0 + 3,
            )
        };
        // Applied out of time order: the reader orders by the observation time, not the rowid.
        apply(
            &mut store,
            vec![
                observed(absent.clone()),
                observed(first.clone()),
                observed(reconciled.clone()),
            ],
        )
        .unwrap();
        assert_eq!(
            store.read(|r| r.observations_of(&id("request-3"))).unwrap(),
            vec![first.clone(), reconciled, absent]
        );
        // Reconcile rows and rows that found nothing never feed the fence (B.12).
        assert_eq!(
            store
                .read(|r| r.latest_observation(&id("request-3")))
                .unwrap(),
            Some(first)
        );
        assert_eq!(
            store
                .read(|r| r.latest_observation(&id("request-4")))
                .unwrap(),
            None
        );
        store.verify_replay().unwrap();
    }

    fn cause(effect: &str, cause: ResolutionCause) -> Mutation {
        Mutation::ResolutionCauseRecorded {
            effect_id: id(effect),
            cause,
        }
    }

    /// D.7.6 and A.4.3: a resolution cause is written once, in `needs_owner_resolution`, and fits
    /// the tool of the change.
    #[test]
    fn a_resolution_cause_is_recorded_once_and_fits_its_change() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        let fits = "a resolution cause fits its change's tool";
        assert_eq!(
            apply(
                &mut store,
                vec![cause("effect-9", ResolutionCause::ReadsFailed)]
            ),
            Err("a resolution cause belongs to a reserved effect")
        );
        assert_eq!(
            apply(
                &mut store,
                vec![cause("effect-1", ResolutionCause::AttemptDiffers)]
            ),
            Err("a resolution cause is recorded in needs_owner_resolution")
        );
        assert_eq!(
            store
                .read(|r| r.resolution_cause(&id("request-1")))
                .unwrap(),
            None
        );
        // The move and its cause commit together (R-16 (d)), so each refused cause is tried in a
        // write that also holds its request's move.
        let moves_of = |effect: &str| match effect {
            "effect-1" => vec![moved("request-1", 8, "needs_owner_resolution")],
            "effect-4" => vec![moved("request-4", 8, "needs_owner_resolution")],
            _ => vec![
                moved("request-3", 8, "outcome_unknown"),
                moved("request-3", 9, "reconciling"),
                moved("request-3", 10, "needs_owner_resolution"),
            ],
        };
        for (effect, refused) in [
            ("effect-1", ResolutionCause::FoundChanged),
            ("effect-1", ResolutionCause::FoundGone),
            ("effect-4", ResolutionCause::CreatedFoundDiffers),
            ("effect-4", ResolutionCause::CreatedFoundCancelled),
            ("effect-3", ResolutionCause::AttemptDiffers),
            ("effect-3", ResolutionCause::CreatedFoundDiffers),
            ("effect-3", ResolutionCause::FoundGone),
        ] {
            let mut mutations = moves_of(effect);
            mutations.push(cause(effect, refused));
            assert_eq!(
                apply(&mut store, mutations),
                Err(fits),
                "{effect} {refused:?}"
            );
        }
        let mut mutations = Vec::new();
        for (effect, accepted) in [
            ("effect-1", ResolutionCause::CreatedFoundCancelled),
            ("effect-4", ResolutionCause::FoundGone),
            ("effect-3", ResolutionCause::ReadsFailed),
        ] {
            mutations.extend(moves_of(effect));
            mutations.push(cause(effect, accepted));
        }
        apply(&mut store, mutations).unwrap();
        assert_eq!(
            apply(
                &mut store,
                vec![cause("effect-1", ResolutionCause::AttemptDiffers)]
            ),
            Err("a resolution cause is recorded once")
        );
        // The causes every change may take, and an attempt that differs for each tool but a
        // delete. The column is written once, so each case has its own request.
        let accepted = [
            (
                "effect-11",
                "request-11",
                DELETE,
                ResolutionCause::AccountDisconnected,
            ),
            (
                "effect-12",
                "request-12",
                CREATE,
                ResolutionCause::AccountDisconnected,
            ),
            (
                "effect-13",
                "request-13",
                UPDATE,
                ResolutionCause::ReadsFailed,
            ),
            (
                "effect-14",
                "request-14",
                CREATE,
                ResolutionCause::AttemptDiffers,
            ),
            (
                "effect-15",
                "request-15",
                UPDATE,
                ResolutionCause::AttemptDiffers,
            ),
            (
                "effect-16",
                "request-16",
                INVITATION,
                ResolutionCause::AttemptDiffers,
            ),
            (
                "effect-17",
                "request-17",
                RESPONSE,
                ResolutionCause::AttemptDiffers,
            ),
        ];
        let changes: Vec<_> = accepted
            .iter()
            .map(|&(effect, request, tool, _)| (effect, request, tool))
            .collect();
        dispatch(&mut store, &changes);
        for &(effect, request, tool, accepted) in &accepted {
            apply(
                &mut store,
                vec![
                    moved(request, 8, "needs_owner_resolution"),
                    cause(effect, accepted),
                ],
            )
            .unwrap_or_else(|refused| panic!("{tool} {accepted:?}: {refused}"));
            assert_eq!(
                store.read(|r| r.resolution_cause(&id(request))).unwrap(),
                Some(accepted)
            );
        }
        assert_eq!(
            store
                .read(|r| r.resolution_cause(&id("request-1")))
                .unwrap(),
            Some(ResolutionCause::CreatedFoundCancelled)
        );
        assert_eq!(
            store
                .read(|r| r.resolution_cause(&id("request-3")))
                .unwrap(),
            Some(ResolutionCause::ReadsFailed)
        );
        store.verify_replay().unwrap();
    }

    /// A.4.3: an effect is released to its agent once its event is recorded and it is applied.
    #[test]
    fn an_effect_is_released_once_its_event_is_recorded() {
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        let mut mutations = vec![
            effect_event(
                "effect-1",
                Some(("fabriccreated0001", "rev-1")),
                Notification::Sent,
                None,
            ),
            moved("request-1", 8, "applied"),
            moved("request-3", 8, "applied"),
            Mutation::RequestInserted {
                row: result_request("result-1", "request-1"),
                due_at_ms: None,
            },
            Mutation::RequestInserted {
                row: result_request("result-3", "request-3"),
                due_at_ms: None,
            },
        ];
        mutations.extend(to_fresh_permit("result-1"));
        mutations.extend(to_fresh_permit("result-3"));
        apply(&mut store, mutations).unwrap();
        let effect = |request: &str, subject: &str| ReleaseRow {
            release_id: id(&format!("release-{request}")),
            request_id: id(request),
            subject_request_id: id(subject),
            kind: ReleaseKind::Effect,
            proof_id: id("proof-e"),
            grant_ids: Vec::new(),
            held_result_id: None,
            result_digest: Some(testing::digest('d')),
            ..events_release()
        };
        assert_eq!(
            apply(
                &mut store,
                vec![
                    fresh_permit("proof-e", "result-3", &[]),
                    Mutation::ResultReleased {
                        release: effect("result-3", "request-3"),
                    },
                ]
            ),
            Err("an effect is released once its event is recorded")
        );
        apply(
            &mut store,
            vec![
                fresh_permit("proof-e", "result-1", &[]),
                Mutation::ResultReleased {
                    release: effect("result-1", "request-1"),
                },
                moved("result-1", 6, "completed"),
            ],
        )
        .unwrap();
        assert_eq!(
            store
                .read(|r| r.release_of(&id("result-1")))
                .unwrap()
                .map(|r| r.kind),
            Some(ReleaseKind::Effect)
        );
        store.verify_replay().unwrap();
    }

    // The two tests below write the projection beside `apply`, as a tampering process would;
    // that SQL lives here because only this module may hold projection writes (s16).

    #[test]
    fn replay_rebuilds_the_projection_and_finds_a_change_made_beside_it() {
        let dir = TempDir::new();
        let store = testing::world(&dir);
        store.verify_replay().unwrap();
        store
            .connection()
            .execute(
                "UPDATE counters SET value = 5 WHERE name = 'pause_epoch'",
                [],
            )
            .unwrap();
        assert_eq!(
            store.verify_replay(),
            Err(crate::StoreFault::Chain {
                seq: 4,
                what: "replay differs in counters"
            })
        );
    }

    #[test]
    fn a_corrupted_column_is_a_decode_fault_without_its_content() {
        let dir = TempDir::new();
        let store = testing::world(&dir);
        let marker = "FABRIC-W04-PLAINTEXT-MARKER-unit";
        store
            .connection()
            .execute(
                "UPDATE agents SET record = ?1 WHERE agent_id = 'agent-1'",
                [format!("{{\"agent_id\":\"{marker}\"")],
            )
            .unwrap();
        let fault = store.read(|r| r.agent(&id("agent-1"))).unwrap_err();
        assert_eq!(
            fault,
            crate::StoreFault::Decode {
                table: "agents",
                column: "record"
            }
        );
        assert!(!fault.to_string().contains(marker));
        assert!(!format!("{fault:?}").contains(marker));
    }

    /// Each reader of store version 3 fails with the decode fault of its table and `record` on a
    /// record that lacks a member. The store never writes such a record: the test reaches the state
    /// by changing the rows with SQL after valid puts. It lives here, not beside the readers, because
    /// only this module may write a projection table with SQL (`tests/fitness.rs`).
    #[test]
    fn the_provider_readers_fail_on_a_record_that_does_not_decode() {
        let dir = TempDir::new();
        let mut store = google_world(&dir);
        apply(
            &mut store,
            vec![
                account_put(&ProviderAccountRow {
                    subject: Some("sub-1".to_owned()),
                    ..provider_account("account-g1", 1)
                }),
                calendar_put(&provider_calendar("account-g1", "cal-a", "g-a", 1)),
            ],
        )
        .unwrap();
        store
            .connection()
            .execute_batch(
                "UPDATE provider_accounts SET record = json_remove(record, '$.provider');
                 UPDATE provider_calendars SET record = json_remove(record, '$.access_role');",
            )
            .unwrap();
        let accounts = StoreFault::Decode {
            table: "provider_accounts",
            column: "record",
        };
        let calendars = StoreFault::Decode {
            table: "provider_calendars",
            column: "record",
        };
        let calendar = CalendarRef {
            account_id: id("account-g1"),
            calendar_id: id("cal-a"),
        };
        assert_eq!(
            store.read(|r| r.provider_account(&id("account-g1"))),
            Err(accounts.clone())
        );
        assert_eq!(store.read(|r| r.provider_accounts()), Err(accounts.clone()));
        assert_eq!(
            store.read(|r| r.provider_account_by_subject("sub-1")),
            Err(accounts)
        );
        assert_eq!(
            store.read(|r| r.provider_calendars(&id("account-g1"))),
            Err(calendars.clone())
        );
        assert_eq!(
            store.read(|r| r.provider_calendar(&calendar)),
            Err(calendars)
        );
    }

    // Ruling R-16: the checks of `tx::check_commit` that keep the end of a write within the open
    // invariants of version 2. Each refused write leaves the ledger head where it was, and the store
    // closes and opens again with no fault; each order of A.4.8 still commits.

    /// The write `write` makes is refused with `what` at the commit, the ledger head does not move,
    /// and the store closes and opens again (its open invariants hold).
    fn refused_at_commit(
        dir: &TempDir,
        mut store: Store,
        write: impl FnOnce(&mut Store) -> Result<Committed<()>, TxError<()>>,
        what: &str,
    ) {
        let head = store.read(|r| r.meta()).unwrap().ledger_head_seq;
        assert_eq!(refused_with(write(&mut store)), what);
        assert_eq!(store.read(|r| r.meta()).unwrap().ledger_head_seq, head);
        store.verify_replay().unwrap();
        reopens(dir, store);
    }

    /// The store closes and opens again with no fault.
    fn reopens(dir: &TempDir, store: Store) {
        store.close().unwrap();
        Store::open(testing::options(dir, T0))
            .expect("the store opens again")
            .close()
            .unwrap();
    }

    /// One write of `mutations` at `T0`.
    fn write_of(
        mutations: Vec<Mutation>,
    ) -> impl FnOnce(&mut Store) -> Result<Committed<()>, TxError<()>> {
        move |store| testing::apply_all(store, T0, mutations)
    }

    const NO_LIVE_GRANT: &str = "an agent that is not approved keeps no live grant";
    const NO_LIVE_SESSION: &str = "an agent that is not approved keeps no live session";

    /// The world with `agent-9` added, its key proved and approved in the order of A.4.8
    /// (`owner.add_agent`, `agent.prove_key`, `owner.approve_agent`: `AgentPut`, then
    /// `EnrollmentPut` approved, then the enrollment grant `grant-9`, in one write), with a
    /// one-request grant `grant-8` on its request `request-9` and a live session `session-9`.
    /// Returns the approved enrollment row.
    fn enrolled_agent_9(store: &mut Store) -> EnrollmentRow {
        let added = pending("agent-9");
        apply(store, vec![put(&added)]).unwrap();
        let with_key = proved(&added, 'a');
        apply(store, vec![put(&with_key)]).unwrap();
        let approval = approved(&with_key);
        apply(
            store,
            vec![
                Mutation::AgentPut {
                    agent: testing::agent("agent-9", 1),
                },
                put(&approval),
                list(list_grant("grant-9", "agent-9", "agent-9")),
            ],
        )
        .unwrap();
        let mut row = testing::request("request-9", "agent-9", CREATE);
        row.request.agent_id = id("agent-9");
        apply(
            store,
            vec![
                Mutation::RequestInserted {
                    row,
                    due_at_ms: None,
                },
                Mutation::GrantInserted {
                    grant: testing::grant("grant-8", "agent-9", "request-9"),
                },
                Mutation::SessionStarted {
                    session: SessionRow {
                        session_id: id("session-9"),
                        agent_id: id("agent-9"),
                        run_id: 1,
                        started_at_ms: T0,
                        ended: None,
                    },
                },
            ],
        )
        .unwrap();
        approval
    }

    /// The end of `grant` by the agent's removal.
    fn removed_grant(grant: &str) -> Mutation {
        Mutation::GrantEnded {
            grant_id: id(grant),
            revision: 2,
            end: GrantEnd {
                at: testing::ts(T0),
                reason: GrantEndReason::AgentRemoved,
            },
        }
    }

    fn session_9_ended() -> Mutation {
        Mutation::SessionEnded {
            session_id: id("session-9"),
            at_ms: T0,
            reason: SessionEndReason::AgentRemoved,
        }
    }

    /// R-16 (a), I10 and I11 (review F1): a removal that leaves a live grant (of either table) or a
    /// live session of the agent is refused at the commit; the removal of `owner.remove_agent`
    /// (A.4.8), with the session end and the grant ends before the `EnrollmentPut` removed in one
    /// write, commits.
    #[test]
    fn a_removal_commits_with_the_ends_of_the_agents_grants_and_session() {
        for (mutations, what) in [
            (Vec::new(), NO_LIVE_GRANT),
            (vec![removed_grant("grant-9")], NO_LIVE_GRANT),
            (vec![removed_grant("grant-8")], NO_LIVE_GRANT),
            (
                vec![removed_grant("grant-8"), removed_grant("grant-9")],
                NO_LIVE_SESSION,
            ),
            (
                vec![session_9_ended(), removed_grant("grant-8")],
                NO_LIVE_GRANT,
            ),
        ] {
            let dir = TempDir::new();
            let mut store = testing::world(&dir);
            let approval = enrolled_agent_9(&mut store);
            let mut mutations = mutations;
            mutations.push(put(&removed(&approval)));
            refused_at_commit(&dir, store, write_of(mutations), what);
        }
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        let approval = enrolled_agent_9(&mut store);
        apply(
            &mut store,
            vec![
                session_9_ended(),
                removed_grant("grant-8"),
                removed_grant("grant-9"),
                put(&removed(&approval)),
            ],
        )
        .unwrap();
        store.verify_replay().unwrap();
        reopens(&dir, store);
    }

    /// R-16 (b), I8 (review F2, both forms): an enrolled agent's `AgentPut` without the approval in
    /// the same write is refused at the commit, alone or with a removal of the pending
    /// enrollment; the approval of `owner.approve_agent` (A.4.8) commits.
    #[test]
    fn an_enrolled_agents_row_commits_with_its_approval() {
        let what = "an enrolled agent's row commits with its approval";
        let agent_9 = || Mutation::AgentPut {
            agent: testing::agent("agent-9", 1),
        };
        let with_key = proved(&pending("agent-9"), 'a');
        for mutations in [vec![agent_9()], vec![agent_9(), put(&removed(&with_key))]] {
            let dir = TempDir::new();
            let mut store = testing::world(&dir);
            apply(&mut store, vec![put(&pending("agent-9"))]).unwrap();
            apply(&mut store, vec![put(&with_key)]).unwrap();
            refused_at_commit(&dir, store, write_of(mutations), what);
        }
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        enrolled_agent_9(&mut store);
        store.verify_replay().unwrap();
        reopens(&dir, store);
    }

    /// R-16 (c), I15 (review F3, both directions): a release without its request's move to
    /// `completed`, and a move to `completed` without a release, are refused at the commit; the
    /// release of `request.release` (A.4.8), with `ResultReleased` and the move to `completed` in
    /// one write, commits.
    #[test]
    fn a_release_and_its_requests_completion_commit_together() {
        let what = "a release and its request's completion commit together";
        let permit = || fresh_permit("proof-r", "result-1", &["grant-1"]);
        let release = || Mutation::ResultReleased {
            release: events_release(),
        };
        for mutations in [
            vec![permit(), release()],
            vec![permit(), moved("result-1", 6, "completed")],
        ] {
            let dir = TempDir::new();
            let store = releasing(&dir);
            refused_at_commit(&dir, store, write_of(mutations), what);
        }
        let dir = TempDir::new();
        let mut store = releasing(&dir);
        apply(
            &mut store,
            vec![
                permit(),
                release(),
                Mutation::HeldResultPurged {
                    held_result_id: id("held-1"),
                    at_ms: T0,
                    cause: PurgeCause::Released,
                },
                moved("result-1", 6, "completed"),
            ],
        )
        .unwrap();
        store.verify_replay().unwrap();
        reopens(&dir, store);
    }

    /// R-16 (d), I28 (review F4): a move to `needs_owner_resolution` without its
    /// `ResolutionCauseRecorded`, of a change with an effect or of a read with none, is refused
    /// at the commit; the move with its cause in one write (A.4.8, D.7.6) commits.
    #[test]
    fn an_owners_resolution_commits_with_its_cause() {
        let what = "an owner's resolution commits with its cause";
        let dir = TempDir::new();
        let store = dispatching_changes(&dir);
        refused_at_commit(
            &dir,
            store,
            write_of(vec![moved("request-1", 8, "needs_owner_resolution")]),
            what,
        );
        let dir = TempDir::new();
        let store = dispatching_read(&dir);
        refused_at_commit(
            &dir,
            store,
            write_of(vec![moved("read-1", 8, "needs_owner_resolution")]),
            what,
        );
        let dir = TempDir::new();
        let mut store = dispatching_changes(&dir);
        apply(
            &mut store,
            vec![
                moved("request-1", 8, "needs_owner_resolution"),
                cause("effect-1", ResolutionCause::CreatedFoundCancelled),
            ],
        )
        .unwrap();
        store.verify_replay().unwrap();
        reopens(&dir, store);
    }

    /// R-16 (e), I18 (reviews F5, F7, F10): a held result stored and purged in one write fails
    /// in every order. Stored, purged, then its payload put leaves a payload of a purged result;
    /// stored, payload put, then purged leaves a stored result without its payload. The
    /// `request.read` write of A.4.8 (`HeldResultStored` with its payload) commits.
    #[test]
    fn a_purged_result_keeps_no_payload() {
        let purge = || Mutation::HeldResultPurged {
            held_result_id: id("held-1"),
            at_ms: T0,
            cause: PurgeCause::Released,
        };
        for (put_first, what) in [
            (false, "a purged result keeps no payload"),
            (true, "a held result commits with its payload"),
        ] {
            let dir = TempDir::new();
            let store = dispatching_read(&dir);
            refused_at_commit(
                &dir,
                store,
                |store| {
                    store.write(testing::meta_of("request.read", T0, "read-1"), |tx| {
                        tx.apply(read_finished(1, T0, ReadOutcome::Held))?;
                        tx.apply(Mutation::HeldResultStored { held: held_row() })?;
                        if put_first {
                            tx.put_held_payload(&id("held-1"), &content_digest(), CONTENT)?;
                            tx.apply(purge())?;
                        } else {
                            tx.apply(purge())?;
                            tx.put_held_payload(&id("held-1"), &content_digest(), CONTENT)?;
                        }
                        Ok(())
                    })
                },
                what,
            );
        }
        let dir = TempDir::new();
        let mut store = dispatching_read(&dir);
        store_read(&mut store, held_row()).unwrap();
        store.verify_replay().unwrap();
        reopens(&dir, store);
    }

    // Ruling R7-13: checks (f) and (g) of `tx::check_commit` keep the end of a write within I22 and
    // I23 from store version 3. The writes of D.8.1, D.8.2 and D.9.2 commit in each order the guards
    // allow.

    const CALENDARS_WITH_ROWS: &str =
        "a Google account's calendars commit with their provider rows";
    const CONNECTED_WITH_SUBJECT: &str = "a connected Google account commits with its subject";

    /// An account record of `account_id` at `revision` in `state` that names `calendars`.
    fn account_with(account_id: &str, revision: u64, state: &str, calendars: &[&str]) -> Mutation {
        let calendars: Vec<serde_json::Value> = calendars
            .iter()
            .map(|calendar_id| {
                serde_json::json!({
                    "calendar_id": calendar_id,
                    "name": "Team",
                    "access": "owner",
                    "selected": false,
                    "agent_drafts": false,
                })
            })
            .collect();
        Mutation::AccountPut {
            account: testing::from(serde_json::json!({
                "account_id": account_id,
                "revision": revision,
                "state": state,
                "email": null,
                "calendars": calendars,
            })),
        }
    }

    /// One write of `mutations` at `T0` under `operation_type`.
    fn google_write(
        store: &mut Store,
        operation_type: &'static str,
        mutations: Vec<Mutation>,
    ) -> Result<(), &'static str> {
        let result = store.write(testing::meta(operation_type, T0), |tx| {
            for mutation in mutations {
                tx.apply(mutation)?;
            }
            Ok(())
        });
        match result {
            Ok(_) => Ok(()),
            result => Err(refused_with(result)),
        }
    }

    /// The provider account of `account-g1` once signed in, at `revision`: its subject and token named.
    fn signed_in(revision: u64) -> ProviderAccountRow {
        ProviderAccountRow {
            revision,
            subject: Some("sub-1".to_owned()),
            token_ref: Some("refresh-token-v1.account-g1".to_owned()),
            connected_at_ms: Some(T0),
            ..provider_account("account-g1", 1)
        }
    }

    /// The test world with `account-g1` made by `owner.connect_google` (D.8.1: `AccountPut` awaiting
    /// consent with no calendars, then `ProviderAccountPut` with no subject, in one write).
    fn new_google_account(dir: &TempDir) -> Store {
        let mut store = testing::world(dir);
        google_write(
            &mut store,
            "owner.connect_google",
            vec![
                account_in("account-g1", 1, "awaiting_consent"),
                account_put(&provider_account("account-g1", 1)),
            ],
        )
        .unwrap();
        store
    }

    /// `new_google_account` signed in by `provider.connect` (D.8.2), the account put first or last.
    fn connected_google_account(dir: &TempDir, account_first: bool) -> Store {
        let mut store = new_google_account(dir);
        let mut mutations = vec![
            account_put(&signed_in(2)),
            account_in("account-g1", 2, "connected"),
        ];
        if account_first {
            mutations.reverse();
        }
        google_write(&mut store, "provider.connect", mutations).unwrap();
        store
    }

    /// R7-13 (f), I22: an `AccountPut` that adds a calendar to a Google account's record with no
    /// provider calendar row in the write or the store, and a first `ProviderAccountPut` of an account
    /// whose record already names a calendar, are refused at the commit.
    #[test]
    fn a_google_accounts_calendars_commit_with_their_provider_rows() {
        let dir = TempDir::new();
        let store = connected_google_account(&dir, false);
        refused_at_commit(
            &dir,
            store,
            write_of(vec![account_with("account-g1", 3, "connected", &["cal-a"])]),
            CALENDARS_WITH_ROWS,
        );
        // A calendar whose row the store holds passes; another calendar beside it does not.
        let dir = TempDir::new();
        let mut store = connected_google_account(&dir, false);
        apply(
            &mut store,
            vec![calendar_put(&provider_calendar(
                "account-g1",
                "cal-a",
                "g-a",
                1,
            ))],
        )
        .unwrap();
        refused_at_commit(
            &dir,
            store,
            write_of(vec![account_with(
                "account-g1",
                3,
                "connected",
                &["cal-a", "cal-b"],
            )]),
            CALENDARS_WITH_ROWS,
        );
        // The world's account, made to name a calendar, then a first provider account of it.
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        apply(
            &mut store,
            vec![account_with("account-1", 2, "connected", &["calendar-1"])],
        )
        .unwrap();
        let first = ProviderAccountRow {
            subject: Some("sub-1".to_owned()),
            ..provider_account("account-1", 1)
        };
        refused_at_commit(
            &dir,
            store,
            write_of(vec![account_put(&first)]),
            CALENDARS_WITH_ROWS,
        );
    }

    /// R7-13 (g), I23: an `AccountPut` to `connected` of a Google account whose subject is null, and a
    /// `ProviderAccountPut` with a null subject of an account that is `connected`, are refused at the
    /// commit.
    #[test]
    fn a_connected_google_account_commits_with_its_subject() {
        let dir = TempDir::new();
        let store = new_google_account(&dir);
        refused_at_commit(
            &dir,
            store,
            write_of(vec![account_in("account-g1", 2, "connected")]),
            CONNECTED_WITH_SUBJECT,
        );
        // The world's account is connected and names no calendar.
        let dir = TempDir::new();
        let store = testing::world(&dir);
        refused_at_commit(
            &dir,
            store,
            write_of(vec![account_put(&provider_account("account-1", 1))]),
            CONNECTED_WITH_SUBJECT,
        );
    }

    /// D.8.1, D.8.2 and D.9.2 under R7-13: a new Google account (account put first; a provider account
    /// put first is refused by its own guard, since its account does not exist yet), its first sign-in
    /// in both orders, a calendar list with the account put first and last, and a list that loses a
    /// calendar in both orders each commit in one write. The store then verifies its replay and opens
    /// again.
    #[test]
    fn the_writes_of_a_google_account_commit_in_each_order() {
        for account_first in [true, false] {
            let dir = TempDir::new();
            let mut store = connected_google_account(&dir, account_first);
            assert_eq!(
                store
                    .read(|r| r.provider_account(&id("account-g1")))
                    .unwrap(),
                Some(signed_in(2))
            );
            let listed = ProviderAccountRow {
                calendars_listed_at_ms: Some(T0),
                ..signed_in(3)
            };
            let mut list = vec![
                calendar_put(&provider_calendar("account-g1", "cal-a", "g-a", 1)),
                calendar_put(&provider_calendar("account-g1", "cal-b", "g-b", 1)),
                account_put(&listed),
            ];
            let record = account_with("account-g1", 3, "connected", &["cal-a", "cal-b"]);
            if account_first {
                list.insert(0, record);
            } else {
                list.push(record);
            }
            google_write(&mut store, "provider.calendars", list).unwrap();
            let unlisted = ProviderCalendarRow {
                revision: 2,
                listed: false,
                ..provider_calendar("account-g1", "cal-b", "g-b", 1)
            };
            let mut loss = vec![
                calendar_put(&unlisted),
                account_with("account-g1", 4, "connected", &["cal-a"]),
            ];
            if account_first {
                loss.reverse();
            }
            google_write(&mut store, "provider.calendars", loss).unwrap();
            assert_eq!(
                store
                    .read(|r| r.provider_calendars(&id("account-g1")))
                    .unwrap()
                    .len(),
                2
            );
            // The key columns follow the record through every put: the sign-in sets a subject that
            // was null, and later puts raise both tables' revisions. Readers decode `record` only,
            // so a column an upsert left behind would show here alone.
            for (table, differ) in [
                (
                    "provider_accounts",
                    "SELECT count(*) FROM provider_accounts WHERE \
                     account_id IS NOT json_extract(record, '$.account_id') \
                     OR revision IS NOT json_extract(record, '$.revision') \
                     OR subject IS NOT json_extract(record, '$.subject')",
                ),
                (
                    "provider_calendars",
                    "SELECT count(*) FROM provider_calendars WHERE \
                     account_id IS NOT json_extract(record, '$.account_id') \
                     OR calendar_id IS NOT json_extract(record, '$.calendar_id') \
                     OR provider_calendar_id IS NOT json_extract(record, '$.provider_calendar_id') \
                     OR revision IS NOT json_extract(record, '$.revision')",
                ),
            ] {
                let rows: i64 = store
                    .connection()
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert!(rows > 0, "{table} is empty");
                let differing: i64 = store
                    .connection()
                    .query_row(differ, [], |row| row.get(0))
                    .unwrap();
                assert_eq!(
                    differing, 0,
                    "{table}: a key column differs from its record"
                );
            }
            store.verify_replay().unwrap();
            reopens(&dir, store);
        }
    }

    /// R7-13: an account with no provider account (the practice account's shape), connected and
    /// naming calendars, commits on a version 3 store, as an account does on a version 2 store, where
    /// (f) and (g) do not run and their tables do not exist.
    #[test]
    fn an_account_without_a_provider_account_commits_its_calendars() {
        let dir = TempDir::new();
        let mut store = testing::world(&dir);
        apply(
            &mut store,
            vec![account_with("account-1", 2, "connected", &["calendar-1"])],
        )
        .unwrap();
        store.verify_replay().unwrap();
        reopens(&dir, store);
        let dir = TempDir::new();
        let mut store =
            Store::open_with_migrations(testing::options(&dir, T0), &crate::MIGRATIONS[..2])
                .unwrap();
        apply(
            &mut store,
            vec![
                account_with("account-g1", 1, "connected", &["cal-a"]),
                account_with("account-g1", 2, "connected", &["cal-a", "cal-b"]),
            ],
        )
        .unwrap();
        store.verify_replay().unwrap();
        store.close().unwrap();
        Store::open_with_migrations(testing::options(&dir, T0), &crate::MIGRATIONS[..2])
            .expect("the version 2 store opens again")
            .close()
            .unwrap();
    }
}
