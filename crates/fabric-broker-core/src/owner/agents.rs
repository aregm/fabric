//! The owner's agent commands, each inside the transaction `dedup` opens (C.3): `add_agent`
//! and `approve_agent`.
//!
//! An agent the owner adds waits for its key and the owner's approval: its record is an
//! enrollment alone, pending, at revision 1, with no key. Where its data goes follows from the
//! kind of client the owner named, by the contract's table `data/agent-clients.json` (CD3). The
//! agent proves a key in the handshake, and the owner approves it by the pairing code of that
//! key: the approval gives it its agents row and the calendar list until revoked.

use fabric_desktop_contracts::owner::{
    AddAgentParams, AddAgentResult, AgentClient, ApproveAgentParams, ApproveAgentResult, Change,
    Destination, GrantOrigin,
};
use fabric_desktop_contracts::pairing_code;
use fabric_desktop_contracts::scalar::Label;
use fabric_storage::{AgentRow, EnrollmentRow, EnrollmentState, Mutation, TxError, WriteTx};

use super::commands::{conflict, conflict_because, not_found, refused, within_budget};
use super::frames::invalid_params;
use super::views::{OWNER_STATE_BUDGET_BYTES, owner_state_bytes};
use crate::service::grants::create_enrollment_grant;
use crate::service::sessions::{agent_view, revision_of};
use crate::service::{Cx, OwnerRefusal, invariant};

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
