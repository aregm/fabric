//! Agent sessions (5.5) and the contract view of an agent.

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::owner::{
    Agent, AgentClient, AgentEnrollment, Change, GrantTerm, Session,
};
use fabric_desktop_contracts::pairing_code;
use fabric_desktop_contracts::scalar::{Id, PairingCode, PositiveCount};
use fabric_storage::{
    AgentView, EnrollmentRow, EnrollmentState, Mutation, ReadTx, SessionEndReason, SessionRow,
    StoreFault, WriteTx,
};

use crate::service::reducer::{Event, next};
use crate::service::requests::{calendars_of, move_request};
use crate::service::{
    Activity, Cx, LiveSession, SessionChange, grants, invariant, plain, timestamp,
};

/// Raises the agent's revision by one and emits its notice (5.4); returns the notice's sequence.
pub(crate) fn raise_agent(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    agent_id: &Id,
) -> Result<PositiveCount, StoreFault> {
    let mut agent = tx
        .read()
        .agent(agent_id)?
        .ok_or(invariant("the agent exists"))?;
    agent.revision += 1;
    tx.apply(Mutation::AgentPut { agent })?;
    let view =
        agent_view(&tx.read(), cx.activity, agent_id)?.ok_or(invariant("the agent exists"))?;
    tx.notify(Change::Agent(view))
}

/// Starts a session of the agent in this run, ending its live session first (`Replaced`), and
/// raises the agent revision once with one agent notice (5.4, 5.5). Returns the new session.
#[cfg_attr(
    not(debug_assertions),
    allow(
        dead_code,
        reason = "a release core starts a session only at a proved handshake, which it does not make"
    )
)]
pub(crate) fn start_session(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    agent_id: &Id,
) -> Result<LiveSession, StoreFault> {
    if let Some(old) = tx.read().live_session(agent_id)? {
        end_session(tx, cx, &old.session_id, SessionEndReason::Replaced)?;
    }
    let session = LiveSession {
        session_id: crate::ids::new_id("session"),
        started_at_ms: cx.now_ms,
        last_active_ms: cx.now_ms,
    };
    tx.apply(Mutation::SessionStarted {
        session: SessionRow {
            session_id: session.session_id.clone(),
            agent_id: agent_id.clone(),
            run_id: cx.run_id,
            started_at_ms: session.started_at_ms,
            ended: None,
        },
    })?;
    raise_agent(tx, cx, agent_id)?;
    cx.after.sessions.push(SessionChange::Started {
        agent_id: agent_id.clone(),
        session: session.clone(),
    });
    Ok(session)
}

/// Ends the session and its grants (grant notices) and queues `SessionChange::Ended`. For every reason except
/// `Replaced` it also raises the agent revision and emits the agent notice; for `Replaced` the connect's
/// `SessionStarted` in the same commit does both, once (5.4).
pub(crate) fn end_session(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    session_id: &Id,
    reason: SessionEndReason,
) -> Result<Vec<PositiveCount>, StoreFault> {
    let session = tx
        .read()
        .session(session_id)?
        .ok_or(invariant("only a known session ends"))?;
    if session.ended.is_some() {
        return Err(invariant("only a live session ends"));
    }
    tx.apply(Mutation::SessionEnded {
        session_id: session_id.clone(),
        at_ms: cx.now_ms,
        reason,
    })?;
    let bound: Vec<Id> = tx
        .read()
        .grants_of_agent(&session.agent_id)?
        .into_iter()
        .filter(|g| {
            g.ended.is_none()
                && matches!(&g.term, GrantTerm::Session { session_id: bound } if bound == session_id)
        })
        .map(|g| g.grant_id)
        .collect();
    let mut sequences = Vec::with_capacity(bound.len() + 1);
    for grant_id in bound {
        if let Some((_, sequence)) =
            grants::end_grant(tx, cx, &grant_id, reason.grant_end_reason())?
        {
            sequences.push(sequence);
        }
    }
    if reason != SessionEndReason::Replaced {
        sequences.push(raise_agent(tx, cx, &session.agent_id)?);
    }
    cx.after.sessions.push(SessionChange::Ended {
        agent_id: session.agent_id,
    });
    Ok(sequences)
}

/// True when the agent has an enrollment that is not approved: pending or removed. A seeded
/// agent has no enrollment and is never matched. This is the store's own rule for the guards
/// that refuse a session, a request, a grant and a release to such an agent.
#[must_use]
pub(crate) fn not_approved(enrollment: Option<&EnrollmentRow>) -> bool {
    enrollment.is_some_and(|e| e.state != EnrollmentState::Approved)
}

/// [`not_approved`] for the agent `agent_id`, read in `r`.
pub(crate) fn agent_not_approved(r: &ReadTx<'_>, agent_id: &Id) -> Result<bool, StoreFault> {
    Ok(not_approved(r.enrollment(agent_id)?.as_ref()))
}

/// True for a seeded agent: an agents row and no enrollment (debug builds only make one).
#[cfg(debug_assertions)]
#[must_use]
pub(crate) fn seeded(view: &AgentView) -> bool {
    view.enrollment.is_none() && view.agent.is_some()
}

/// The contract revision of an agent: the enrollment's revision plus the agents row's, a
/// missing row counting 0, so it never falls across the approval.
#[must_use]
pub(crate) fn revision_of(view: &AgentView) -> u64 {
    view.enrollment.as_ref().map_or(0, |e| e.revision)
        + view.agent.as_ref().map_or(0, |a| a.revision)
}

/// The contract `Agent` of the agent `agent_id`, built from its two rows by [`agent_of`];
/// `None` when it has neither.
pub(crate) fn agent_view(
    r: &ReadTx<'_>,
    activity: &Activity,
    agent_id: &Id,
) -> Result<Option<Agent>, StoreFault> {
    r.agent_view(agent_id)?
        .map(|view| agent_of(r, activity, view))
        .transpose()
}

/// The contract `Agent` of one agent's rows, joined with its live session and the activity of
/// `activity`.
///
/// A pending agent has only its enrollment, a seeded agent only its agents row, and an approved
/// or removed agent both. The revision is [`revision_of`]. The name, the destination, the
/// client and the times come from the enrollment when there is one; a seeded agent has no
/// client and its enrollment time stands for when it was added and approved. The pairing code
/// is the code of the stored key, and the key is all the store keeps of it.
///
/// The session is the store's live session of the agent, so a view built inside a transaction
/// shows the session that transaction started or ended. Its `last_active_at` comes from memory
/// when the activity knows that session, and is its start otherwise (D35).
///
/// `session.last_active_at` and `last_tool_call_at` are live fields outside the cursor: a call
/// or a poll changes them in memory only, with no commit and no notice (D35), so two
/// snapshots at one cursor may differ in them and a subscriber sees them only in its next
/// snapshot. This departs from README section 7 ("the state at a cursor") and is recorded as
/// CCR-17 for the contract owner.
pub(crate) fn agent_of(
    r: &ReadTx<'_>,
    activity: &Activity,
    view: AgentView,
) -> Result<Agent, StoreFault> {
    let revision = PositiveCount::new(revision_of(&view))
        .map_err(|_| invariant("an agent revision is positive"))?;
    let (agent_id, registered_name, destination) = match (&view.enrollment, &view.agent) {
        (Some(e), _) => (
            e.enrollment_id.clone(),
            e.registered_name.clone(),
            e.destination.clone(),
        ),
        (None, Some(a)) => (
            a.agent_id.clone(),
            a.registered_name.clone(),
            a.destination.clone(),
        ),
        (None, None) => return Err(invariant("an agent has a row")),
    };
    let session = r.live_session(&agent_id)?.map(|live| {
        let last_active_ms = activity
            .sessions
            .get(&agent_id)
            .filter(|known| known.session_id == live.session_id)
            .map_or(live.started_at_ms, |known| known.last_active_ms);
        Session {
            session_id: live.session_id,
            started_at: timestamp(live.started_at_ms),
            last_active_at: timestamp(last_active_ms),
        }
    });
    let paused = view.agent.as_ref().is_some_and(|a| a.paused);
    let last_tool_call_at = activity
        .last_tool_call_ms
        .get(&agent_id)
        .map(|ms| timestamp(*ms));
    let agent = match (view.enrollment, view.agent) {
        (Some(e), _) => Agent {
            agent_id,
            revision,
            registered_name,
            destination,
            client: Some(e.client),
            enrollment: match e.state {
                EnrollmentState::Pending => AgentEnrollment::Pending,
                EnrollmentState::Approved => AgentEnrollment::Approved,
                EnrollmentState::Removed => AgentEnrollment::Removed,
            },
            pairing_code: e.public_key.as_ref().map(pairing_code),
            added_at: Some(timestamp(e.added_at_ms)),
            key_proven_at: e.key_proven_at_ms.map(timestamp),
            approved_at: e.approved_at_ms.map(timestamp),
            removed_at: e.removed_at_ms.map(timestamp),
            paused,
            session,
            last_tool_call_at,
        },
        (None, Some(a)) => {
            let enrolled_at = timestamp(a.enrolled_at_ms);
            Agent {
                agent_id,
                revision,
                registered_name,
                destination,
                client: None,
                enrollment: AgentEnrollment::Approved,
                pairing_code: None,
                added_at: Some(enrolled_at.clone()),
                key_proven_at: None,
                approved_at: Some(enrolled_at),
                removed_at: None,
                paused,
                session,
                last_tool_call_at,
            }
        }
        (None, None) => return Err(invariant("an agent has a row")),
    };
    Ok(agent)
}

/// The agent of `view` at its widest form, for the owner's records budget: the record can
/// grow without an owner command (a key proof adds the pairing code and its time, a session
/// adds its members, every session start and end raises the revision), so the budget counts
/// what it can grow to. The id, the name and the destination are the stored ones; every
/// optional member is present at its widest value: the longest client, a pairing code, every
/// time, a session, the longest enrollment state, a revision of the largest safe integer, and
/// `paused` false, which is longer than true.
pub(crate) fn widest_agent(view: &AgentView) -> Result<Agent, StoreFault> {
    let (agent_id, registered_name, destination, at_ms) = match (&view.enrollment, &view.agent) {
        (Some(e), _) => (
            e.enrollment_id.clone(),
            e.registered_name.clone(),
            e.destination.clone(),
            e.added_at_ms,
        ),
        (None, Some(a)) => (
            a.agent_id.clone(),
            a.registered_name.clone(),
            a.destination.clone(),
            a.enrolled_at_ms,
        ),
        (None, None) => return Err(invariant("an agent has a row")),
    };
    let at = timestamp(at_ms);
    let invalid = |_| invariant("the widest agent is valid");
    Ok(Agent {
        agent_id,
        revision: PositiveCount::new(WIDEST_REVISION).map_err(invalid)?,
        registered_name,
        destination,
        client: Some(AgentClient::ClaudeDesktop),
        enrollment: AgentEnrollment::Approved,
        pairing_code: Some(PairingCode::new("FFFF-FFFF-FFFF").map_err(invalid)?),
        added_at: Some(at.clone()),
        key_proven_at: Some(at.clone()),
        approved_at: Some(at.clone()),
        removed_at: Some(at.clone()),
        paused: false,
        session: Some(Session {
            session_id: Id::new(format!("session-{}", "f".repeat(32))).map_err(invalid)?,
            started_at: at.clone(),
            last_active_at: at.clone(),
        }),
        last_tool_call_at: Some(at),
    })
}

/// The largest revision a contract record carries: 2^53 - 1.
const WIDEST_REVISION: u64 = (1 << 53) - 1;

/// Makes the account's pending requests stale.
pub(crate) fn stale_pending_of_account(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    account_id: &Id,
) -> Result<Vec<PositiveCount>, StoreFault> {
    let pending: Vec<Id> = tx
        .read()
        .open_requests()?
        .into_iter()
        .filter(|r| {
            r.row.request.status.state() == RequestState::PendingApproval
                && r.row.request.account_id.as_ref() == Some(account_id)
        })
        .map(|r| r.row.request.request_id)
        .collect();
    let mut sequences = Vec::with_capacity(pending.len());
    let stale = next(RequestState::PendingApproval, Event::AccountGone)
        .ok_or(invariant("a pending request goes stale"))?;
    for request_id in pending {
        sequences.push(move_request(tx, cx, &request_id, plain(stale)?, None)?);
    }
    Ok(sequences)
}

/// Makes stale every pending request that names one of `calendar_ids` of the account. Each
/// request moves once, however many of them it names.
pub(crate) fn stale_pending_of_calendars(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    account_id: &Id,
    calendar_ids: &[Id],
) -> Result<Vec<PositiveCount>, StoreFault> {
    if calendar_ids.is_empty() {
        return Ok(Vec::new());
    }
    let pending: Vec<Id> = tx
        .read()
        .open_requests()?
        .into_iter()
        .filter(|r| {
            r.row.request.status.state() == RequestState::PendingApproval
                && calendars_of(&r.row.action).is_some_and(|(account, calendars)| {
                    &account == account_id && calendars.iter().any(|c| calendar_ids.contains(c))
                })
        })
        .map(|r| r.row.request.request_id)
        .collect();
    let mut sequences = Vec::with_capacity(pending.len());
    let stale = next(RequestState::PendingApproval, Event::AccountGone)
        .ok_or(invariant("a pending request goes stale"))?;
    for request_id in pending {
        sequences.push(move_request(tx, cx, &request_id, plain(stale)?, None)?);
    }
    Ok(sequences)
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::canonical;
    use fabric_desktop_contracts::owner::Destination;
    use fabric_desktop_contracts::scalar::{Label, PublicKey};
    use fabric_storage::AgentRow;

    use super::*;

    fn id(text: &str) -> Id {
        Id::new(text).unwrap()
    }

    fn enrollment(state: EnrollmentState) -> EnrollmentRow {
        EnrollmentRow {
            enrollment_id: id("agent-widest"),
            revision: 3,
            registered_name: Label::new("Assistant").unwrap(),
            destination: Destination::Cloud {
                processor: Label::new("Anthropic").unwrap(),
            },
            client: AgentClient::ClaudeCode,
            state,
            public_key: Some(PublicKey::new(format!("ed25519:{}", "a".repeat(64))).unwrap()),
            added_at_ms: 1_795_000_000_000,
            key_proven_at_ms: Some(1_795_000_001_000),
            approved_at_ms: None,
            removed_at_ms: None,
        }
    }

    fn row() -> AgentRow {
        AgentRow {
            agent_id: id("agent-widest"),
            revision: 2,
            registered_name: Label::new("Assistant").unwrap(),
            destination: Destination::Cloud {
                processor: Label::new("Anthropic").unwrap(),
            },
            paused: true,
            enrolled_at_ms: 1_795_000_002_000,
        }
    }

    fn len(agent: &Agent) -> usize {
        canonical(&serde_json::to_value(agent).unwrap()).len()
    }

    /// R6-19: the widest form of an agent has every optional member present, and no value any
    /// member can take makes the record longer: not another client, enrollment state, pause,
    /// revision, pairing code, time or session id. It is the same for the four kinds of agent
    /// with the same id, name and destination.
    #[test]
    fn the_widest_agent_bounds_every_form_of_its_record() {
        let views = [
            AgentView {
                enrollment: Some(enrollment(EnrollmentState::Pending)),
                agent: None,
            },
            AgentView {
                enrollment: Some(enrollment(EnrollmentState::Approved)),
                agent: Some(row()),
            },
            AgentView {
                enrollment: Some(enrollment(EnrollmentState::Removed)),
                agent: Some(row()),
            },
            AgentView {
                enrollment: None,
                agent: Some(row()),
            },
        ];
        let widest: Vec<Agent> = views.iter().map(|v| widest_agent(v).unwrap()).collect();
        let bound = len(&widest[0]);
        for agent in &widest {
            assert_eq!(len(agent), bound, "{agent:?}");
            assert!(agent.client.is_some() && agent.pairing_code.is_some());
            assert!(agent.added_at.is_some() && agent.key_proven_at.is_some());
            assert!(agent.approved_at.is_some() && agent.removed_at.is_some());
            assert!(agent.session.is_some() && agent.last_tool_call_at.is_some());
        }
        let base = widest[0].clone();
        let mut forms = Vec::new();
        for client in [
            None,
            Some(AgentClient::ClaudeDesktop),
            Some(AgentClient::ClaudeCode),
            Some(AgentClient::CodexDesktop),
        ] {
            for enrollment in [
                AgentEnrollment::Pending,
                AgentEnrollment::Approved,
                AgentEnrollment::Removed,
            ] {
                for paused in [false, true] {
                    forms.push(Agent {
                        client,
                        enrollment,
                        paused,
                        ..base.clone()
                    });
                }
            }
        }
        let latest = crate::format_timestamp(crate::MAX_TIMESTAMP_MS);
        forms.push(Agent {
            revision: PositiveCount::new(1).unwrap(),
            pairing_code: Some(pairing_code(
                &PublicKey::new(format!("ed25519:{}", "b".repeat(64))).unwrap(),
            )),
            session: Some(Session {
                session_id: crate::ids::new_id("session"),
                started_at: latest.clone(),
                last_active_at: latest.clone(),
            }),
            last_tool_call_at: Some(latest),
            ..base.clone()
        });
        for form in &forms {
            assert!(len(form) <= bound, "{form:?}");
        }
    }
}
