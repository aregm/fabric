//! The read-only views: `get_snapshot`, `get_request_details` and `get_proof` (design 6.1).
//! `hello` is in `frames`, since it needs no store.
//!
//! Each view is one read of the store. A full-detail read is answered only after its audit row
//! committed (PLAN 11 para 5).

use fabric_desktop_contracts::agent::EventView;
use fabric_desktop_contracts::common::UndecidedReason;
use fabric_desktop_contracts::error::OwnerFault;
use fabric_desktop_contracts::owner::{
    self, GetProofParams, GetRequestDetailsParams, OwnerMethod, OwnerResult, PrivateDetails,
    Redaction, RequestDetails, Snapshot, SystemActionKind, SystemProofReport,
};
use fabric_desktop_contracts::scalar::{Count, Id, List};
use fabric_desktop_contracts::{Frame, RequestState, canonical};
use fabric_storage::{
    Actor, AuditEntry, ProverKind, ReadTx, StoreFault, SystemAction, SystemProofRow, UndecidedCause,
};
use serde_json::{Value, json};

use super::frames::{refuse, result_frame};
use crate::broker::MAX_BEFORE_VIEW_BYTES;
use crate::service::core::Core;
use crate::service::sessions::agent_view;
use crate::service::{Activity, invariant, timestamp};

/// The most proof ids a request's details list.
const MAX_PROOF_IDS: usize = 200;
/// The most attempts a request's details list.
const MAX_ATTEMPTS: usize = 20;
/// The most system proofs a request's details list: the newest ones. The schema allows 200;
/// fewer are sent so that the largest answer fits one frame.
pub(crate) const MAX_DETAIL_SYSTEM_PROOFS: usize = 20;
/// The audit kind of a full-detail read.
pub(crate) const FULL_DETAILS_AUDIT: &str = "request_details_full";
/// The most bytes the owner's own records may take in a snapshot, in canonical form: the
/// recipient sets, the profiles and the live grants (README section 1, plan 9.1). One recipient
/// set of the schema's maximum (2000 addresses of 320 bytes and 50 domains of 253) fits; what is
/// left of the 1,048,576-byte frame bound holds the open requests (at most 100), the agents,
/// the accounts, the health and the preferences. The profiles notice is part of it.
pub(crate) const OWNER_STATE_BUDGET_BYTES: usize = 720 * 1024;

/// `get_snapshot`: the whole state the page shows, in one read.
pub(crate) fn snapshot(core: &Core, frame_id: Id) -> Result<Frame, StoreFault> {
    let health = core.health();
    let activity = core.activity();
    let snapshot = core.read(|r| read_snapshot(r, activity, health))?;
    Ok(result_frame(frame_id, OwnerResult::GetSnapshot(snapshot)))
}

/// The snapshot as one read sees it.
fn read_snapshot(
    r: &ReadTx<'_>,
    activity: &Activity,
    health: fabric_desktop_contracts::owner::Health,
) -> Result<Snapshot, StoreFault> {
    let mut agents = Vec::new();
    for row in r.agents()? {
        agents.push(agent_view(r, activity, &row.agent_id)?.ok_or(invariant("the agent exists"))?);
    }
    let requests = r
        .open_requests()?
        .into_iter()
        .map(|record| record.row.request)
        .collect();
    Ok(Snapshot {
        cursor: Count::new(r.meta()?.notice_sequence)
            .map_err(|_| invariant("a notice sequence is a safe integer"))?,
        health,
        profiles: r.profiles()?,
        accounts: any_list(r.accounts()?)?,
        // The broker keeps nothing of an account's connection beyond its state.
        provider_accounts: any_list(Vec::new())?,
        agents: any_list(agents)?,
        recipient_sets: any_list(r.recipient_sets()?)?,
        preferences: r.preferences()?,
        requests: any_list(requests)?,
        grants: any_list(r.live_grants()?)?,
    })
}

/// The bytes the owner's own records take in a snapshot (see [`OWNER_STATE_BUDGET_BYTES`]).
pub(crate) fn owner_state_bytes(r: &ReadTx<'_>) -> Result<usize, StoreFault> {
    Ok(encoded_len(&r.recipient_sets()?)?
        + encoded_len(&r.profiles()?)?
        + encoded_len(&r.live_grants()?)?)
}

/// The length of a value's canonical form.
fn encoded_len<T: serde::Serialize>(value: &T) -> Result<usize, StoreFault> {
    serde_json::to_value(value)
        .map(|value| canonical(&value).len())
        .map_err(|_| invariant("a record serializes"))
}

/// A list with no bounds.
fn any_list<T: serde::Serialize>(
    items: Vec<T>,
) -> Result<List<T, 0, { usize::MAX }, false>, StoreFault> {
    List::new(items).map_err(|_| invariant("any list"))
}

/// `get_request_details`: the request, its card, approval, Isabelle proof ids (newest first),
/// latest authorization and attempts. `full` adds the action after its audit row commits.
pub(crate) fn details(
    core: &mut Core,
    frame_id: Id,
    p: &GetRequestDetailsParams,
) -> Result<Frame, StoreFault> {
    let found = core.read(|r| read_details(r, p))?;
    let Some(mut details) = found else {
        return Ok(refuse(
            &frame_id,
            OwnerMethod::GetRequestDetails,
            OwnerFault::NotFound,
            "The broker has no request with this id.",
        ));
    };
    if p.redaction == Redaction::Full {
        core.write_audit(vec![AuditEntry {
            kind: FULL_DETAILS_AUDIT,
            actor: Actor::owner(),
            request_id: Some(p.request_id.clone()),
            detail: json!({"frame_id": frame_id}),
        }])?;
    } else {
        details.private = None;
    }
    Ok(result_frame(
        frame_id,
        OwnerResult::GetRequestDetails(details),
    ))
}

/// The details of a request as one read sees them, with its private part; `None` when unknown.
fn read_details(
    r: &ReadTx<'_>,
    p: &GetRequestDetailsParams,
) -> Result<Option<RequestDetails>, StoreFault> {
    let Some(record) = r.request(&p.request_id)? else {
        return Ok(None);
    };
    let proof_ids = r.proof_ids_of(&p.request_id, ProverKind::Isabelle, MAX_PROOF_IDS)?;
    let authorization = r
        .latest_authorization_of(&p.request_id)?
        .map(|a| a.authorization);
    let attempts = match r.effect_of(&p.request_id)? {
        Some(effect) => r
            .attempts(&effect.effect_id)?
            .into_iter()
            .take(MAX_ATTEMPTS)
            .map(|a| a.attempt)
            .collect(),
        None => Vec::new(),
    };
    // Null unless the request is undecided (README.md section 7): a stored cause is read only
    // then, so a cause on a move the request left is never shown.
    let undecided_reason = if record.row.request.status.state() == RequestState::Undecided {
        r.undecided_cause_of(&p.request_id)?.and_then(reason_of)
    } else {
        None
    };
    // Null while the request waits for a decision, and once it expired waiting (6.1, c39): a
    // request asked again after an approval keeps that earlier approval in the store, and the
    // page would read it as the decision on the card now shown. Every other state shows the
    // stored approval, a stale request included: the contract gives a stale request no meaning
    // of waiting, so it shows the last approval the owner gave, if any. Nothing written changes.
    let approval = match record.row.request.status.state() {
        RequestState::PendingApproval | RequestState::Expired => None,
        _ => record.approval,
    };
    // One more than the limit is read, to learn whether older ones were left out.
    let mut system_proofs = r.system_proofs_of(&p.request_id, MAX_DETAIL_SYSTEM_PROOFS + 1)?;
    let more_system_proofs = system_proofs.len() > MAX_DETAIL_SYSTEM_PROOFS;
    system_proofs.truncate(MAX_DETAIL_SYSTEM_PROOFS);
    let system_proofs = system_proofs.into_iter().map(system_proof_report).collect();
    // The before-image is read only for a full answer, the only one that carries it.
    let before = match p.redaction {
        Redaction::Full => before_view(r, &p.request_id)?,
        Redaction::Redacted => None,
    };
    Ok(Some(RequestDetails {
        request: record.row.request,
        redaction: p.redaction,
        private: Some(PrivateDetails {
            action: record.row.action,
            before,
            // The details do not read the attempt's evidence.
            after: None,
            // The broker checks no warning (CD-W09).
            warnings: List::new(Vec::new()).map_err(|_| invariant("no warnings"))?,
        }),
        card: record.card,
        approval,
        proof_ids: List::new(proof_ids).map_err(|_| invariant("distinct proof ids"))?,
        authorization,
        attempts: List::new(attempts).map_err(|_| invariant("at most 20 attempts"))?,
        provider_event: None,
        undecided_reason,
        // The details do not read the stored resolution cause.
        owner_resolution_reason: None,
        // The details do not read the stored notification; no release exists.
        notification: None,
        system_proofs: List::new(system_proofs)
            .map_err(|_| invariant("at most 200 system proofs"))?,
        more_system_proofs,
        releases: List::new(Vec::new()).map_err(|_| invariant("no releases"))?,
        more_releases: false,
    }))
}

/// The before-image of the request's event: the member `before` of the evidence of its latest
/// observe that found the event. `None` when there is none, or when the view passes
/// `MAX_BEFORE_VIEW_BYTES` in canonical form.
fn before_view(r: &ReadTx<'_>, request_id: &Id) -> Result<Option<EventView>, StoreFault> {
    let Some(evidence_id) = r
        .latest_observation(request_id)?
        .and_then(|o| o.evidence_id)
    else {
        return Ok(None);
    };
    let Some(content) = r.evidence(&evidence_id)? else {
        return Ok(None);
    };
    let Some(view) = serde_json::from_slice::<Value>(&content)
        .ok()
        .and_then(|mut evidence| evidence.get_mut("before").map(Value::take))
        .filter(|view| !view.is_null())
    else {
        return Ok(None);
    };
    if canonical(&view).len() > MAX_BEFORE_VIEW_BYTES {
        return Ok(None);
    }
    Ok(serde_json::from_value(view).ok())
}

/// The contract's report of a stored system proof (0.5.2): the stored action, an enum tagged by
/// its kind, as the contract's `{kind, account_id, calendar_id, event_id}`.
fn system_proof_report(row: SystemProofRow) -> SystemProofReport {
    let action = match row.record.action {
        SystemAction::Refresh { calendar } => owner::SystemAction {
            kind: SystemActionKind::Refresh,
            account_id: calendar.account_id,
            calendar_id: Some(calendar.calendar_id),
            event_id: None,
        },
        SystemAction::Reconcile { calendar, event_id } => owner::SystemAction {
            kind: SystemActionKind::Reconcile,
            account_id: calendar.account_id,
            calendar_id: Some(calendar.calendar_id),
            event_id: Some(event_id),
        },
        SystemAction::ListCalendars { account_id } => owner::SystemAction {
            kind: SystemActionKind::ListCalendars,
            account_id,
            calendar_id: None,
            event_id: None,
        },
    };
    SystemProofReport {
        proof_id: row.proof_id,
        action,
        outcome: row.record.outcome,
        prover_kind: match row.prover_kind {
            ProverKind::Isabelle => owner::ProverKind::Isabelle,
            ProverKind::Synthetic => owner::ProverKind::Synthetic,
        },
        recorded_at: timestamp(row.recorded_at_ms),
    }
}

/// The contract's `undecided_reason` of a stored cause: `None` (null) for a proof that decided
/// but was not acted on, which the contract has no value for, and for a cause not stated.
/// Exhaustive: a new cause must be given its value here.
#[must_use]
pub(crate) const fn reason_of(cause: UndecidedCause) -> Option<UndecidedReason> {
    match cause {
        UndecidedCause::ProverStarting
        | UndecidedCause::ProverNotRunning
        | UndecidedCause::NoProver => Some(UndecidedReason::ProverUnavailable),
        UndecidedCause::DeadlinePassed | UndecidedCause::CheckLimitReached => {
            Some(UndecidedReason::OutOfTime)
        }
        UndecidedCause::CheckNotDecided
        | UndecidedCause::ReportUnusable
        | UndecidedCause::NoRuling
        | UndecidedCause::NoGrant
        | UndecidedCause::ReproofsSpent
        | UndecidedCause::JobRefused
        | UndecidedCause::ObservationTooLarge
        | UndecidedCause::ResultNotHeld
        | UndecidedCause::ResultTooLarge
        | UndecidedCause::ReleaseNotAuthorizable => Some(UndecidedReason::Failed),
        UndecidedCause::ObservationFailed => Some(UndecidedReason::ProviderUnreachable),
        UndecidedCause::NoProvider
        | UndecidedCause::AgentPaused
        | UndecidedCause::ReadTool
        | UndecidedCause::NoScope
        | UndecidedCause::NotStated => None,
    }
}

/// `get_proof`: the newest report with the id; `not_found` for none and for a synthetic report,
/// which is no live Isabelle check (CCR-10).
pub(crate) fn proof(core: &Core, frame_id: Id, p: &GetProofParams) -> Result<Frame, StoreFault> {
    let found = core.read(|r| r.proof(&p.proof_id))?;
    Ok(match found {
        Some(record) if record.prover == ProverKind::Isabelle => {
            result_frame(frame_id, OwnerResult::GetProof(record.report))
        }
        _ => refuse(
            &frame_id,
            OwnerMethod::GetProof,
            OwnerFault::NotFound,
            "The broker has no Isabelle proof report with this id.",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// c35. 5.7: every stored cause maps to its contract value, one row per cause.
    #[test]
    fn each_cause_reads_its_contract_value() {
        use UndecidedCause as C;
        use UndecidedReason as R;
        let table = [
            (C::ProverStarting, Some(R::ProverUnavailable)),
            (C::ProverNotRunning, Some(R::ProverUnavailable)),
            (C::NoProver, Some(R::ProverUnavailable)),
            (C::DeadlinePassed, Some(R::OutOfTime)),
            (C::CheckLimitReached, Some(R::OutOfTime)),
            (C::CheckNotDecided, Some(R::Failed)),
            (C::ReportUnusable, Some(R::Failed)),
            (C::NoRuling, Some(R::Failed)),
            (C::NoGrant, Some(R::Failed)),
            (C::ReproofsSpent, Some(R::Failed)),
            (C::JobRefused, Some(R::Failed)),
            (C::NoProvider, None),
            (C::AgentPaused, None),
            (C::ReadTool, None),
            (C::NoScope, None),
            (C::NotStated, None),
            (C::ObservationFailed, Some(R::ProviderUnreachable)),
            (C::ObservationTooLarge, Some(R::Failed)),
            (C::ResultNotHeld, Some(R::Failed)),
            (C::ResultTooLarge, Some(R::Failed)),
            (C::ReleaseNotAuthorizable, Some(R::Failed)),
        ];
        assert_eq!(table.len(), C::ALL.len());
        for cause in C::ALL {
            assert!(table.iter().any(|(c, _)| *c == cause), "{cause:?}");
        }
        for (cause, reason) in table {
            assert!(C::ALL.contains(&cause), "{cause:?}");
            assert_eq!(reason_of(cause), reason, "{cause:?}");
        }
    }
}
