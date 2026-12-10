//! Owner commands, each inside the transaction `dedup` opens: decisions, pauses, revocations,
//! disconnecting Google and the owner's resolution of an outcome (design 6.1, D.7.5).
//!
//! A command returns its result, or a refusal that rolls its transaction back. Its notices come
//! from the transaction; `commit_sequence` is the sequence of the command's last notice (5.4).

use fabric_desktop_contracts::common::OwnerResolutionReason;
use fabric_desktop_contracts::error::{Conflict, OwnerFault};
use fabric_desktop_contracts::owner::{
    AccountState, Approval, Approved, Change, DecideRequestParams, DecideRequestResult, Denied,
    DisconnectGoogleParams, DisconnectGoogleResult, GrantEndReason, LifecycleStatus,
    PauseAgentParams, PauseAgentResult, PauseTarget, RequestDecision, Resolution,
    ResolveOutcomeParams, ResolveOutcomeResult, RevokeGrantParams, RevokeGrantResult,
};
use fabric_desktop_contracts::scalar::{Count, Id, List, PositiveCount};
use fabric_desktop_contracts::{Decision, RequestState, approval_digest};
use fabric_storage::{
    Counter, Mutation, ProviderAccountRow, PurgeCause, RevocationState, StoreFault, TxError,
    WriteTx,
};

use super::frames::invalid_params;
use super::views::{OWNER_STATE_BUDGET_BYTES, owner_state_bytes, resolution_reason_of};
use crate::broker::Job;
use crate::ports::UnlinkOrder;
use crate::service::durations;
use crate::service::grants::{create_grant, end_grant, end_grants_of_account};
use crate::service::lists::put_provider_account;
use crate::service::purge::purge_held;
use crate::service::reconcile::owner_takes_reads_of_account;
use crate::service::reducer::{Event, next};
use crate::service::relied::set_relied;
use crate::service::requests::{decided, move_request, record_of};
use crate::service::sessions::{
    agent_not_approved, agent_view, not_approved, revision_of, stale_pending_of_account,
};
use crate::service::{Cx, OwnerRefusal, epochs, invariant, timestamp};

/// A refusal of the command; its transaction rolls back.
pub(crate) fn refused<T>(fault: OwnerFault, message: &str) -> Result<T, TxError<OwnerRefusal>> {
    Err(TxError::Refused(OwnerRefusal {
        fault,
        message: message.to_owned(),
    }))
}

/// `not_found` for the record a command names.
pub(crate) fn not_found<T>(what: &str) -> Result<T, TxError<OwnerRefusal>> {
    refused(
        OwnerFault::NotFound,
        &format!("The broker has no {what} with this id."),
    )
}

/// `conflict` with the record's current revision (5.3 step 6).
pub(crate) fn conflict<T>(current_revision: u64, what: &str) -> Result<T, TxError<OwnerRefusal>> {
    conflict_because(
        current_revision,
        &format!("The {what} changed since it was shown, so look at it again before changing it."),
    )
}

/// `conflict` with the record's current revision and a message of its own.
pub(crate) fn conflict_because<T>(
    current_revision: u64,
    message: &str,
) -> Result<T, TxError<OwnerRefusal>> {
    let current_revision =
        Count::new(current_revision).map_err(|_| invariant("a revision is a safe integer"))?;
    refused(OwnerFault::Conflict(Conflict { current_revision }), message)
}

/// The answer to a pause of an agent that is pending or removed (C.3.5).
pub(crate) const NOT_APPROVED_MESSAGE: &str = "This agent is not approved.";

/// The answer to a command that would grow the owner's records past their budget: the records
/// are kept within `OWNER_STATE_BUDGET_BYTES` (720 KiB), so that a snapshot fits one frame of
/// 1,048,576 bytes (R8-83). The agents and the accounts count toward the budget, but the owner
/// can only shorten or delete the other records.
pub(crate) const BUDGET_MESSAGE: &str = "Fabric Calendar has no room for this: your groups, \
     profiles, permissions, agents and accounts together must fit in a fixed space, and this \
     would pass it. Delete or shorten a group, or take back a permission, and try again. \
     Removing an agent or disconnecting an account frees no room.";

/// Refuses a command whose changes so far grew the owner's records (`before` bytes) past
/// their budget, so that a snapshot stays within the frame bound (README section 1).
pub(crate) fn within_budget(
    tx: &WriteTx<'_>,
    before: usize,
    pointer: &str,
) -> Result<(), TxError<OwnerRefusal>> {
    let after = owner_state_bytes(&tx.read())?;
    if after > before && after > OWNER_STATE_BUDGET_BYTES {
        return refused(invalid_params(pointer), BUDGET_MESSAGE);
    }
    Ok(())
}

/// The answer to a duration longer than the card proposes (contract fixture
/// `accept-owner-response-error-invalid-params.json`).
pub(crate) const DURATION_NOT_OFFERED: &str = "The duration is not one the broker offers.";

/// The revision a record has after one more change.
pub(crate) fn next_revision(revision: u64) -> Result<PositiveCount, StoreFault> {
    PositiveCount::new(revision + 1).map_err(|_| invariant("a revision is a safe integer"))
}

/// `decide_request` (6.1; D22): approve with a grant the pump then proves afresh, or deny. An
/// approval for longer than the card's proposed duration is refused at
/// `/params/duration/kind`.
pub(crate) fn decide_request(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    command_id: &Id,
    p: &DecideRequestParams,
) -> Result<DecideRequestResult, TxError<OwnerRefusal>> {
    let Some(record) = tx.read().request(&p.request_id)? else {
        return not_found("request");
    };
    let request = &record.row.request;
    let state = request.status.state();
    // An agent that is not approved gets no grant (C.3.5): its request is stale to the owner.
    if state != RequestState::PendingApproval
        || request.revision.get() != p.expected_revision.get()
        || request.request_digest != p.request_digest
        || agent_not_approved(&tx.read(), &request.agent_id)?
    {
        return refused(
            OwnerFault::StaleRequest,
            "The request is not the one that was shown, so review it again before deciding.",
        );
    }
    let request_digest = request.request_digest.clone();
    let decided_at = timestamp(cx.now_ms);
    let (approval, sequence) = match &p.decision {
        RequestDecision::Approve {
            selected: Some(_), ..
        } => {
            return refused(
                invalid_params("/params/selected"),
                "This build does not narrow a scope, so selected must be null.",
            );
        }
        RequestDecision::Approve {
            selected: None,
            duration,
        } => {
            let card = record
                .card
                .as_ref()
                .ok_or(invariant("a pending request has a card"))?;
            // The stored card's proposed duration is the longest the owner may choose; it is
            // compared, never computed again (D22, D40). It comes after the check of selected
            // and before the grant, whose session check keeps its pointer.
            if durations::longer(duration.kind, card.proposed_duration.kind) {
                return refused(
                    invalid_params("/params/duration/kind"),
                    DURATION_NOT_OFFERED,
                );
            }
            let scope = card.scope.clone();
            let approval_digest = approval_digest(
                &p.request_id,
                &request_digest,
                &Decision::Approve {
                    scope: scope.clone(),
                    duration: *duration,
                },
            );
            let before = owner_state_bytes(&tx.read())?;
            let (grant, _) = create_grant(tx, cx, &record, &scope, *duration, &approval_digest)?;
            within_budget(tx, before, "/params/decision")?;
            let approval = Approval::Approve(Approved {
                command_id: command_id.clone(),
                decided_at,
                approval_digest,
                scope,
                duration: *duration,
                // The scope is approved as asked, so the effective digest is the request's.
                effective_request_digest: request_digest,
                grant_id: grant.grant_id.clone(),
            });
            tx.apply(Mutation::ApprovalRecorded {
                request_id: p.request_id.clone(),
                approval: approval.clone(),
            })?;
            set_relied(tx, &p.request_id, vec![grant.grant_id])?;
            let to = decided(state, true).ok_or(invariant("a pending request is approved"))?;
            // Due now: the pump of this step starts the fresh proof.
            let due = cx.now_ms;
            let sequence = move_request(tx, cx, &p.request_id, to, Some(due))?;
            (approval, sequence)
        }
        RequestDecision::Deny => {
            let approval = Approval::Deny(Denied {
                command_id: command_id.clone(),
                decided_at,
                approval_digest: approval_digest(&p.request_id, &request_digest, &Decision::Deny),
            });
            tx.apply(Mutation::ApprovalRecorded {
                request_id: p.request_id.clone(),
                approval: approval.clone(),
            })?;
            let to = decided(state, false).ok_or(invariant("a pending request is denied"))?;
            let sequence = move_request(tx, cx, &p.request_id, to, None)?;
            (approval, sequence)
        }
    };
    Ok(DecideRequestResult {
        commit_sequence: sequence,
        request: record_of(tx, &p.request_id)?.row.request,
        approval,
    })
}

/// `pause_agent` (6.1, 5.6, C.3.5): every targeted agent's revision rises by one with a
/// notice, even when its pause does not change; a pause raises `pause_epoch` once. The
/// revision checked is the contract's sum of the agent's two rows. One agent that is pending or
/// removed gets `conflict`; all agents are the approved and the seeded ones, never a pending or
/// removed one, whose agents row a pause must not change.
pub(crate) fn pause_agent(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &PauseAgentParams,
) -> Result<PauseAgentResult, TxError<OwnerRefusal>> {
    let targets = match &p.target {
        PauseTarget::Agent {
            agent_id,
            expected_revision,
        } => {
            let Some(view) = tx.read().agent_view(agent_id)? else {
                return not_found("agent");
            };
            let revision = revision_of(&view);
            if revision != expected_revision.get() {
                return conflict(revision, "agent");
            }
            if not_approved(view.enrollment.as_ref()) {
                return conflict_because(revision, NOT_APPROVED_MESSAGE);
            }
            vec![
                view.agent
                    .ok_or(invariant("an approved agent has its row"))?,
            ]
        }
        PauseTarget::AllAgents => {
            let agents: Vec<_> = tx
                .read()
                .agent_views()?
                .into_iter()
                .filter(|view| !not_approved(view.enrollment.as_ref()))
                .filter_map(|view| view.agent)
                .collect();
            if agents.is_empty() {
                // CCR-3: a command that changes nothing has no commit sequence.
                return refused(OwnerFault::NotFound, "The broker has no agent to pause.");
            }
            agents
        }
    };
    if p.paused {
        epochs::raise(tx, Counter::PauseEpoch)?;
    }
    let mut views = Vec::with_capacity(targets.len());
    let mut last = None;
    for mut agent in targets {
        let agent_id = agent.agent_id.clone();
        agent.paused = p.paused;
        agent.revision += 1;
        tx.apply(Mutation::AgentPut { agent })?;
        let view =
            agent_view(&tx.read(), cx.activity, &agent_id)?.ok_or(invariant("the agent exists"))?;
        last = Some(tx.notify(Change::Agent(view.clone()))?);
        views.push(view);
    }
    Ok(PauseAgentResult {
        commit_sequence: last.ok_or(invariant("a pause names an agent"))?,
        agents: List::new(views).map_err(|_| invariant("any list of agents"))?,
    })
}

/// `revoke_grant` (6.1): the grant ends `revoked_by_owner` in this commit; an ended grant or
/// another revision is `conflict` (CCR-6).
pub(crate) fn revoke_grant(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &RevokeGrantParams,
) -> Result<RevokeGrantResult, TxError<OwnerRefusal>> {
    let Some(grant) = tx.read().grant(&p.grant_id)? else {
        return not_found("grant");
    };
    if grant.ended.is_some() || grant.revision.get() != p.expected_revision.get() {
        return conflict(grant.revision.get(), "grant");
    }
    let (grant, sequence) = end_grant(tx, cx, &p.grant_id, GrantEndReason::RevokedByOwner)?
        .ok_or(invariant("a live grant ends"))?;
    Ok(RevokeGrantResult {
        commit_sequence: sequence,
        grant,
    })
}

/// The revocation a disconnect stores over `stored`, when the command asks to revoke (`asked`)
/// or not. A disconnect never undoes a revocation: `pending` when it asks and none was asked
/// before (null or `not_requested`); `not_requested` when it does not ask and the stored one is
/// null; otherwise the stored one stays. A `pending` stays `pending`, and `revoked` and
/// `not_confirmed` stay: the token is gone and nothing can be asked of Google again.
fn revocation_after(stored: Option<RevocationState>, asked: bool) -> RevocationState {
    match (stored, asked) {
        (None | Some(RevocationState::NotRequested), true) => RevocationState::Pending,
        (None, false) => RevocationState::NotRequested,
        (Some(stored), _) => stored,
    }
}

/// `disconnect_google` (6.1, D.8.3): the account's live grants end `account_disconnected`, its
/// pending requests go stale, its changes in doubt wait for the owner with the cause
/// `account_disconnected` and their work in memory ends after the commit, its held results are
/// purged `account_disconnected` (a grant that purge ends is one of the ended grants), then the
/// account is disconnected; the account notice is the last.
///
/// An account that has a provider account (R8-43): before the account, its provider account is
/// put with revision and `connect_generation` plus one, the revocation of `revocation_after`,
/// and the list problem, the missing scope, the token's name and end, the state before a
/// sign-in and the scopes cleared, with its notice. After the commit its calendar list ends,
/// and `Unlink` leaves with the generation before this commit to supersede, and with the
/// revocation attempt exactly when the stored revocation is `pending` after the commit, so an
/// unlink behind an unanswered one makes the attempt again (D.8.3 step 5). The practice account
/// has no provider account: nothing is revoked or unlinked for it.
pub(crate) fn disconnect_google(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &DisconnectGoogleParams,
) -> Result<DisconnectGoogleResult, TxError<OwnerRefusal>> {
    let Some(mut account) = tx.read().account(&p.account_id)? else {
        return not_found("account");
    };
    if account.revision.get() != p.expected_revision.get() {
        return conflict(account.revision.get(), "account");
    }
    let mut ended = end_grants_of_account(tx, cx, &p.account_id)?;
    let _ = stale_pending_of_account(tx, cx, &p.account_id)?;
    owner_takes_reads_of_account(tx, cx, &p.account_id)?;
    for row in tx.read().unpurged_held_results_of_account(&p.account_id)? {
        ended.extend(purge_held(tx, cx, &row, PurgeCause::AccountDisconnected)?);
    }
    if ended.is_empty() {
        // The account's state changes, so the revocation epoch rises even with no grant ended.
        epochs::raise(tx, Counter::RevocationEpoch)?;
    }
    let provider = tx.read().provider_account(&p.account_id)?;
    let mut revoke = false;
    if let Some(stored) = &provider {
        let revocation = revocation_after(stored.revocation, p.revoke_provider_token);
        revoke = revocation == RevocationState::Pending;
        let after = ProviderAccountRow {
            revision: stored.revision + 1,
            revocation: Some(revocation),
            connect_generation: stored.connect_generation + 1,
            last_list_problem: None,
            missing_scope: None,
            token_ref: None,
            // The token's end goes with the token's name (R8-54).
            refresh_token_ends_at_ms: None,
            state_before_connect: None,
            granted_scopes: Vec::new(),
            ..stored.clone()
        };
        put_provider_account(tx, Some(stored), after)?;
    }
    account.state = AccountState::Disconnected;
    account.revision = next_revision(account.revision.get())?;
    tx.apply(Mutation::AccountPut {
        account: account.clone(),
    })?;
    let sequence = tx.notify(Change::Account(account.clone()))?;
    if let Some(stored) = provider {
        cx.after.drop_list(p.account_id.clone());
        cx.after.job(Job::Unlink(UnlinkOrder {
            unlink_id: 0,
            account_id: p.account_id.clone(),
            revoke,
            supersede: Some(stored.connect_generation),
        }));
    }
    Ok(DisconnectGoogleResult {
        commit_sequence: sequence,
        account,
        ended_grant_ids: List::new(ended.into_iter().map(|(id, _)| id).collect())
            .map_err(|_| invariant("ended grant ids are distinct"))?,
    })
}

/// The answer to `resolve_outcome` stating `absent` for a change the provider made otherwise
/// than approved (D.7.5 check 3, P2-34).
pub(crate) const APPLIED_DIFFERS_MESSAGE: &str = "Google made this change, with other content \
     than approved, so it can only be resolved as applied.";

/// `resolve_outcome` (D.7.5): the owner's statement about a request in
/// `needs_owner_resolution`. One move by `Resolved` to `resolved_as_applied` or
/// `resolved_as_absent`; the terminal move ends the request's one-request grants `consumed`,
/// their notices before the request notice, which is the result's `commit_sequence`. Nothing
/// is sent to the provider. `absent` is refused for a change whose reason is `applied_differs`.
pub(crate) fn resolve_outcome(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &ResolveOutcomeParams,
) -> Result<ResolveOutcomeResult, TxError<OwnerRefusal>> {
    let Some(record) = tx.read().request(&p.request_id)? else {
        return not_found("request");
    };
    let request = &record.row.request;
    let state = request.status.state();
    if state != RequestState::NeedsOwnerResolution
        || request.revision.get() != p.expected_revision.get()
    {
        return refused(
            OwnerFault::StaleRequest,
            "The request is not the one that was shown, so review it again before resolving it.",
        );
    }
    let cause = tx.read().resolution_cause(&p.request_id)?.ok_or(invariant(
        "a request that waits for the owner has its cause",
    ))?;
    if p.resolution == Resolution::Absent
        && resolution_reason_of(cause) == OwnerResolutionReason::AppliedDiffers
    {
        return refused(
            invalid_params("/params/resolution"),
            APPLIED_DIFFERS_MESSAGE,
        );
    }
    let to = next(state, Event::Resolved(p.resolution))
        .and_then(|to| to.plain().map(LifecycleStatus::Plain))
        .ok_or(invariant("a request that waits for the owner is resolved"))?;
    let sequence = move_request(tx, cx, &p.request_id, to, None)?;
    Ok(ResolveOutcomeResult {
        commit_sequence: sequence,
        request: record_of(tx, &p.request_id)?.row.request,
    })
}
