//! The owner's agent commands, each inside the transaction `dedup` opens (C.3): `add_agent`,
//! `approve_agent` and `remove_agent`; and the query `get_agent_configuration`, which writes
//! nothing.
//!
//! An agent the owner adds waits for its key and the owner's approval: its record is an
//! enrollment alone, pending, at revision 1, with no key. Where its data goes follows from the
//! kind of client the owner named, by the contract's table `data/agent-clients.json` (CD3). The
//! agent proves a key in the handshake, and the owner approves it by the pairing code of that
//! key: the approval gives it its agents row and the calendar list until revoked. A removal
//! ends everything the agent holds in one commit and keeps its record, removed, for good.

use fabric_desktop_contracts::Frame;
use fabric_desktop_contracts::error::OwnerFault;
use fabric_desktop_contracts::owner::{
    AddAgentParams, AddAgentResult, AgentClient, ApproveAgentParams, ApproveAgentResult, Change,
    Destination, GetAgentConfigurationParams, GetAgentConfigurationResult, GrantEndReason,
    GrantOrigin, OwnerMethod, OwnerResult, RemoveAgentParams, RemoveAgentResult,
};
use fabric_desktop_contracts::pairing_code;
use fabric_desktop_contracts::scalar::{Id, Label, List};
use fabric_storage::{
    AgentRow, Counter, EnrollmentRow, EnrollmentState, Mutation, PurgeCause, SessionEndReason,
    StoreFault, TxError, VoidReason, WriteTx,
};

use super::commands::{conflict, conflict_because, not_found, refused, within_budget};
use super::frames::{invalid_params, refuse, result_frame};
use super::views::{OWNER_STATE_BUDGET_BYTES, owner_state_bytes};
use crate::ports::ConfigurationTexts;
use crate::service::core::Core;
use crate::service::grants::{create_enrollment_grant, end_grant};
use crate::service::pipeline::cancel_for_removal;
use crate::service::purge::purge_held;
use crate::service::reducer::{Event, next};
use crate::service::sessions::{agent_view, end_session, revision_of};
use crate::service::{Cx, OwnerRefusal, epochs, invariant};

/// The answer to an `add_agent` that would take the agents' records past the owner's budget
/// (C.3.1 step 4).
pub(crate) const AGENTS_BUDGET_MESSAGE: &str = "Fabric Calendar holds too many agents to show \
     them in one snapshot; this build cannot add another.";

/// The answer to an `approve_agent` of an agent that is approved, removed or seeded (C.3.2
/// check 3).
pub(crate) const NOT_WAITING_MESSAGE: &str = "This agent is not waiting for approval.";

/// The answer to an `approve_agent` of an agent that has proved no key (C.3.2 check 4).
pub(crate) const NO_KEY_MESSAGE: &str =
    "This agent has not shown a pairing code: it shows one when it first connects.";

/// The answer to an `approve_agent` whose pairing code is not the code of the agent's key
/// (C.3.2 check 4).
pub(crate) const WRONG_CODE_MESSAGE: &str =
    "The pairing code is not the one this agent shows, so it was not approved.";

/// The answer to a `remove_agent` of a seeded agent (C.3.3, CD6; ruling R6-18).
pub(crate) const SEEDED_MESSAGE: &str =
    "This agent is built into this test build and cannot be removed.";

/// The answer to a `remove_agent` of an agent that was removed already (C.3.3).
pub(crate) const REMOVED_ALREADY_MESSAGE: &str = "This agent was removed already.";

/// The answer to `get_agent_configuration` for an id that names no pending or approved agent
/// (C.3.4).
const NO_AGENT_MESSAGE: &str = "The broker has no agent with this id.";

/// The processor of each kind of client: the core's copy of the contract's table
/// `data/agent-clients.json` (C.3.1 step 2). Every kind of client is cloud hosted.
#[must_use]
pub(crate) fn processor_of(client: AgentClient) -> &'static str {
    match client {
        AgentClient::ClaudeDesktop | AgentClient::ClaudeCode => "Anthropic",
        AgentClient::CodexDesktop => "OpenAI",
    }
}

/// Where data approved for an agent of `client` goes.
fn destination_of(client: AgentClient) -> Result<Destination, fabric_storage::StoreFault> {
    Ok(Destination::Cloud {
        processor: Label::new(processor_of(client))
            .map_err(|_| invariant("a processor's name is a label"))?,
    })
}

/// `add_agent` (C.3.1): a new id, the destination of the client, a new pending enrollment with
/// no key, and its notice. The id is fresh from 128 random bits, so an agent, an enrollment, a
/// grant or a live session under it is a fault of the store, not a refusal; the store's own
/// guards on a new enrollment (no agents row with its id, no live grant and no live session of
/// an agent that is not approved) are read first, so its write is never refused. A command
/// that would take the agents' records past the owner's budget is refused at
/// `/params/registered_name`.
pub(crate) fn add_agent(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &AddAgentParams,
) -> Result<AddAgentResult, TxError<OwnerRefusal>> {
    let enrollment_id = crate::ids::new_id("agent");
    {
        let r = tx.read();
        if r.agent_view(&enrollment_id)?.is_some()
            || !r.grants_of_agent(&enrollment_id)?.is_empty()
            || r.live_session(&enrollment_id)?.is_some()
        {
            return Err(TxError::Fault(invariant("a new agent's id is unused")));
        }
    }
    let destination = destination_of(p.client)?;
    let before = owner_state_bytes(&tx.read())?;
    tx.apply(Mutation::EnrollmentPut {
        enrollment: EnrollmentRow {
            enrollment_id: enrollment_id.clone(),
            revision: 1,
            registered_name: p.registered_name.clone(),
            destination,
            client: p.client,
            state: EnrollmentState::Pending,
            public_key: None,
            added_at_ms: cx.now_ms,
            key_proven_at_ms: None,
            approved_at_ms: None,
            removed_at_ms: None,
        },
    })?;
    let after = owner_state_bytes(&tx.read())?;
    if after > before && after > OWNER_STATE_BUDGET_BYTES {
        return refused(
            invalid_params("/params/registered_name"),
            AGENTS_BUDGET_MESSAGE,
        );
    }
    let agent = agent_view(&tx.read(), cx.activity, &enrollment_id)?
        .ok_or(invariant("an added agent has its record"))?;
    let commit_sequence = tx.notify(Change::Agent(agent.clone()))?;
    Ok(AddAgentResult {
        commit_sequence,
        agent,
    })
}

/// `approve_agent` (C.3.2), refusals first one wins (CD4): no agent with the id `not_found`;
/// another revision than the agent's (CD2) `conflict`; an agent that is not waiting (approved,
/// removed or seeded) `conflict` with its own message; no key, or a pairing code that is not
/// the code of the key, `invalid_params` at `/params/pairing_code`; a grant past the owner's
/// budget `invalid_params` at `/params`.
///
/// Then one write in the order the store forces (A.4.8): the agents row, which the store
/// makes only for a waiting enrollment with a key; the enrollment approved with the same key,
/// which needs that row; the agent notice; then the calendar list until revoked and its notice,
/// which needs the approval. Every guard of the four is read first in this transaction: no
/// agents row, and no list grant the agent ever had. The result carries the approved agent
/// and the grant; its sequence is the grant notice's.
pub(crate) fn approve_agent(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &ApproveAgentParams,
) -> Result<ApproveAgentResult, TxError<OwnerRefusal>> {
    let agent_id = &p.agent_id;
    let Some(view) = tx.read().agent_view(agent_id)? else {
        return not_found("agent");
    };
    let revision = revision_of(&view);
    if revision != p.expected_revision.get() {
        return conflict(revision, "agent");
    }
    let Some(enrollment) = view
        .enrollment
        .filter(|e| e.state == EnrollmentState::Pending)
    else {
        return conflict_because(revision, NOT_WAITING_MESSAGE);
    };
    let Some(key) = enrollment.public_key.clone() else {
        return refused(invalid_params("/params/pairing_code"), NO_KEY_MESSAGE);
    };
    if pairing_code(&key) != p.pairing_code {
        return refused(invalid_params("/params/pairing_code"), WRONG_CODE_MESSAGE);
    }
    {
        let r = tx.read();
        let listed = r
            .grants_of_agent(agent_id)?
            .iter()
            .any(|g| matches!(g.origin, GrantOrigin::Enrollment { .. }));
        if view.agent.is_some() || r.agent(agent_id)?.is_some() || listed {
            return Err(TxError::Fault(invariant(
                "a waiting agent has no agents row and never had the list grant",
            )));
        }
    }
    let before = owner_state_bytes(&tx.read())?;
    tx.apply(Mutation::AgentPut {
        agent: AgentRow {
            agent_id: agent_id.clone(),
            revision: 1,
            registered_name: enrollment.registered_name.clone(),
            destination: enrollment.destination.clone(),
            paused: false,
            enrolled_at_ms: cx.now_ms,
        },
    })?;
    let next = enrollment
        .revision
        .checked_add(1)
        .ok_or(invariant("a revision is a safe integer"))?;
    tx.apply(Mutation::EnrollmentPut {
        enrollment: EnrollmentRow {
            revision: next,
            state: EnrollmentState::Approved,
            approved_at_ms: Some(cx.now_ms),
            ..enrollment
        },
    })?;
    let agent =
        agent_view(&tx.read(), cx.activity, agent_id)?.ok_or(invariant("an approved agent"))?;
    tx.notify(Change::Agent(agent.clone()))?;
    let (grant, commit_sequence) = create_enrollment_grant(tx, cx, agent_id)?;
    within_budget(tx, before, "/params")?;
    Ok(ApproveAgentResult {
        commit_sequence,
        agent,
        grant,
    })
}

/// `remove_agent` (C.3.3), refusals first one wins: no agent with the id `not_found`; a seeded
/// agent `invalid_params` at `/params/agent_id` (CD6); another revision than the agent's (CD2)
/// `conflict`; an agent removed already `conflict` with its own message.
///
/// Then one write in the order the store forces (A.4.8):
///
/// 1. the live session ends `agent_removed` with its session grants, and the agent's raise
///    writes its agents row while the enrollment is still not removed;
/// 2. every other live grant of the agent ends `agent_removed`, the list grant included;
/// 3. every issued authorization of the agent is voided `agent_removed`, then every open
///    request of the agent in a state the reducer event `AgentRemoved` leaves is cancelled by
///    it, with its work in memory ended after the commit; a request handed to the provider
///    runs on, and never retries (X22);
/// 4. every unpurged held result of the agent is purged `agent_removed`, which ends no grant:
///    step 2 ended them all;
/// 5. `revocation_epoch` rises once when no grant ended in steps 1 and 2;
/// 6. the enrollment is removed with its key;
/// 7. the agent notice with the removed record, the last notice.
///
/// Every guard the store checks is read first: the agent's live grants and session at the
/// start, and none of either left before the enrollment is removed, which the store checks
/// when the write commits. A pending agent has no session, grant, request or held result, so
/// its removal writes steps 5 to 7 only. The result lists every live grant of the agent read
/// before the first step. The removed agent's connection closes after the commit, with its
/// held answers dropped, because its session ended.
pub(crate) fn remove_agent(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &RemoveAgentParams,
) -> Result<RemoveAgentResult, TxError<OwnerRefusal>> {
    let agent_id = &p.agent_id;
    let Some(view) = tx.read().agent_view(agent_id)? else {
        return not_found("agent");
    };
    let Some(enrollment) = view.enrollment.clone() else {
        return refused(invalid_params("/params/agent_id"), SEEDED_MESSAGE);
    };
    let revision = revision_of(&view);
    if revision != p.expected_revision.get() {
        return conflict(revision, "agent");
    }
    if enrollment.state == EnrollmentState::Removed {
        return conflict_because(revision, REMOVED_ALREADY_MESSAGE);
    }
    let (live_grants, session) = {
        let r = tx.read();
        let live: Vec<Id> = r
            .grants_of_agent(agent_id)?
            .into_iter()
            .filter(|g| g.ended.is_none())
            .map(|g| g.grant_id)
            .collect();
        (live, r.live_session(agent_id)?)
    };
    let pending = enrollment.state == EnrollmentState::Pending;
    if pending && (!live_grants.is_empty() || session.is_some()) {
        return Err(TxError::Fault(invariant(
            "a pending agent has no live grant and no live session",
        )));
    }
    if session.is_some() && view.agent.is_none() {
        return Err(TxError::Fault(invariant(
            "an agent with a session has its row",
        )));
    }
    end_everything_of(
        tx,
        cx,
        agent_id,
        session.map(|s| s.session_id),
        &live_grants,
    )?;
    if live_grants.is_empty() {
        epochs::raise(tx, Counter::RevocationEpoch)?;
    }
    {
        let r = tx.read();
        let left = r
            .grants_of_agent(agent_id)?
            .iter()
            .any(|g| g.ended.is_none());
        if left || r.live_session(agent_id)?.is_some() {
            return Err(TxError::Fault(invariant(
                "a removal leaves no live grant and no live session",
            )));
        }
    }
    let next_revision = enrollment
        .revision
        .checked_add(1)
        .ok_or(invariant("a revision is a safe integer"))?;
    tx.apply(Mutation::EnrollmentPut {
        enrollment: EnrollmentRow {
            revision: next_revision,
            state: EnrollmentState::Removed,
            removed_at_ms: Some(cx.now_ms),
            ..enrollment
        },
    })?;
    let agent =
        agent_view(&tx.read(), cx.activity, agent_id)?.ok_or(invariant("a removed agent"))?;
    let commit_sequence = tx.notify(Change::Agent(agent.clone()))?;
    Ok(RemoveAgentResult {
        commit_sequence,
        agent,
        ended_grant_ids: List::new(live_grants)
            .map_err(|_| invariant("ended grant ids are distinct"))?,
    })
}

/// Steps 1 to 4 of a removal (C.3.3): the session `session_id` and its grants, every other
/// grant of `live_grants`, the agent's issued authorizations and open requests the provider
/// has not been handed, and its held results.
fn end_everything_of(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    agent_id: &Id,
    session_id: Option<Id>,
    live_grants: &[Id],
) -> Result<(), StoreFault> {
    if let Some(session_id) = session_id {
        let _ = end_session(tx, cx, &session_id, SessionEndReason::AgentRemoved)?;
    }
    for grant_id in live_grants {
        let _ = end_grant(tx, cx, grant_id, GrantEndReason::AgentRemoved)?;
    }
    let issued: Vec<Id> = tx
        .read()
        .issued_authorizations()?
        .into_iter()
        .filter(|a| &a.authorization.agent_id == agent_id)
        .map(|a| a.authorization.authorization_id)
        .collect();
    for authorization_id in issued {
        tx.apply(Mutation::AuthorizationVoided {
            authorization_id,
            at_ms: cx.now_ms,
            reason: VoidReason::AgentRemoved,
        })?;
    }
    let cancelled: Vec<Id> = tx
        .read()
        .open_requests()?
        .into_iter()
        .filter(|q| {
            &q.row.request.agent_id == agent_id
                && next(q.row.request.status.state(), Event::AgentRemoved).is_some()
        })
        .map(|q| q.row.request.request_id)
        .collect();
    for request_id in cancelled {
        cancel_for_removal(tx, cx, &request_id)?;
    }
    for row in tx.read().unpurged_held_results_of_agent(agent_id)? {
        let _ = purge_held(tx, cx, &row, PurgeCause::AgentRemoved)?;
    }
    Ok(())
}

/// `get_agent_configuration` (C.3.4), a query: the one text of `texts` for a pending or
/// approved agent and its stored client, or null when the broker cannot name a bridge;
/// `not_found` for an id that names nothing, a removed agent or a seeded agent, whose id is
/// never accepted at the handshake. No row is written.
///
/// # Errors
///
/// A fault of the store's read.
pub(crate) fn configuration(
    core: &mut Core,
    texts: &ConfigurationTexts,
    frame_id: Id,
    p: &GetAgentConfigurationParams,
) -> Result<Frame, StoreFault> {
    let client = core.read(|r| {
        Ok(r.enrollment(&p.agent_id)?
            .filter(|e| e.state != EnrollmentState::Removed)
            .map(|e| e.client))
    })?;
    let Some(client) = client else {
        return Ok(refuse(
            &frame_id,
            OwnerMethod::GetAgentConfiguration,
            OwnerFault::NotFound,
            NO_AGENT_MESSAGE,
        ));
    };
    Ok(result_frame(
        frame_id,
        OwnerResult::GetAgentConfiguration(GetAgentConfigurationResult {
            configuration: texts(&p.agent_id, client),
        }),
    ))
}
