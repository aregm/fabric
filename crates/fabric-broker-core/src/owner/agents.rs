//! The owner's agent commands, each inside the transaction `dedup` opens (C.3): `add_agent`.
//!
//! An agent the owner adds waits for its key and the owner's approval: its record is an
//! enrollment alone, pending, at revision 1, with no key. Where its data goes follows from the
//! kind of client the owner named, by the contract's table `data/agent-clients.json` (CD3).

use fabric_desktop_contracts::owner::{
    AddAgentParams, AddAgentResult, AgentClient, Change, Destination,
};
use fabric_desktop_contracts::scalar::Label;
use fabric_storage::{EnrollmentRow, EnrollmentState, Mutation, TxError, WriteTx};

use super::commands::refused;
use super::frames::invalid_params;
use super::views::{OWNER_STATE_BUDGET_BYTES, owner_state_bytes};
use crate::service::sessions::agent_view;
use crate::service::{Cx, OwnerRefusal, invariant};

/// The answer to an `add_agent` that would take the agents' records past the owner's budget
/// (C.3.1 step 4).
pub(crate) const AGENTS_BUDGET_MESSAGE: &str = "Fabric Calendar holds too many agents to show \
     them in one snapshot; this build cannot add another.";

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
