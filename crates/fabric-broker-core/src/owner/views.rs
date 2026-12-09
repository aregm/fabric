//! The read-only views: `get_snapshot`, `get_request_details` and `get_proof` (design 6.1).
//! `hello` is in `frames`, since it needs no store.
//!
//! Each view is one read of the store. A full-detail read is answered only after its audit row
//! committed (PLAN 11 para 5).

use fabric_desktop_contracts::agent::EventView;
use fabric_desktop_contracts::common::{OwnerResolutionReason, ToolName, UndecidedReason};
use fabric_desktop_contracts::error::OwnerFault;
use fabric_desktop_contracts::owner::{
    self, GetProofParams, GetRequestDetailsParams, OwnerMethod, OwnerResult, PrivateDetails,
    ProviderAccount, Redaction, RequestDetails, Revocation, Snapshot, SystemActionKind,
    SystemProofReport,
};
use fabric_desktop_contracts::scalar::{Count, Id, Label, List};
use fabric_desktop_contracts::{Frame, RequestState, canonical};
use fabric_storage::{
    Actor, AuditEntry, ConnectProblem, ListProblem, Notification, ObservationPurpose, ProverKind,
    ProviderAccountRow, ReadTx, ResolutionCause, RevocationState, StoreFault, SystemAction,
    SystemProofRow, UndecidedCause,
};
use serde_json::{Value, json};

use super::frames::{refuse, result_frame};
use crate::broker::{MAX_BEFORE_VIEW_BYTES, MAX_DETAIL_VIEWS_BYTES};
use crate::service::core::Core;
use crate::service::lists::ACCOUNT_RESERVE_BYTES;
use crate::service::results::release_record;
use crate::service::sessions::{agent_of, widest_agent};
use crate::service::{Activity, invariant, timestamp};

/// The most proof ids a request's details list.
const MAX_PROOF_IDS: usize = 200;
/// The most attempts a request's details list.
const MAX_ATTEMPTS: usize = 20;
/// The most system proofs a request's details list: the newest ones. The schema allows 200;
/// fewer are sent so that the largest answer fits one frame.
pub(crate) const MAX_DETAIL_SYSTEM_PROOFS: usize = 20;
/// The most releases a request's details list: the newest ones (`more_releases` tells whether
/// older ones exist). The schema allows 200; fewer are sent so that the largest answer fits one
/// frame.
pub(crate) const MAX_DETAIL_RELEASES: usize = 20;
/// The audit kind of a full-detail read.
pub(crate) const FULL_DETAILS_AUDIT: &str = "request_details_full";
/// The most bytes the owner's own records may take in a snapshot, in canonical form: the
/// recipient sets, the profiles, the live grants, the agents, each agent at its widest form,
/// and `ACCOUNT_RESERVE_BYTES` for each account that has a provider account (README section 1,
/// plan 9.1, D.11, R8-9). One recipient set of the schema's maximum (2000 addresses of 320
/// bytes and 50 domains of 253) fits beside the practice account, which has no provider account
/// and counts nothing; what is left of the 1,048,576-byte frame bound holds the open requests
/// (at most 100), the practice account, the health and the preferences. The profiles notice is
/// part of it.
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
    for view in r.agent_views()? {
        agents.push(agent_of(r, activity, view)?);
    }
    let mut provider_accounts = Vec::new();
    for row in r.provider_accounts()? {
        provider_accounts.push(provider_account_view(&row)?);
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
        // One entry for each stored provider account, in account id order (R8-12).
        provider_accounts: any_list(provider_accounts)?,
        agents: any_list(agents)?,
        recipient_sets: any_list(r.recipient_sets()?)?,
        preferences: r.preferences()?,
        requests: any_list(requests)?,
        grants: any_list(r.live_grants()?)?,
    })
}

/// The page's view of a stored provider account (D.8.7, R8-12). The problems are the stored
/// ones; a stored `None` revocation is `not_requested`. A stored `missing_scope` that is not a
/// label is an invariant fault.
pub(crate) fn provider_account_view(
    row: &ProviderAccountRow,
) -> Result<ProviderAccount, StoreFault> {
    let missing_scope = row
        .missing_scope
        .as_ref()
        .map(|scope| Label::new(scope.as_str()))
        .transpose()
        .map_err(|_| invariant("a provider account's missing scope is a label"))?;
    Ok(ProviderAccount {
        account_id: row.account_id.clone(),
        last_connect_problem: row.last_connect_problem.map(connect_problem),
        last_list_problem: row.last_list_problem.map(list_problem),
        missing_scope,
        refresh_token_ends_at: row.refresh_token_ends_at_ms.map(timestamp),
        revocation: revocation(row.revocation),
    })
}

/// The contract's connect problem of a stored one.
fn connect_problem(problem: ConnectProblem) -> owner::ConnectProblem {
    match problem {
        ConnectProblem::TimedOut => owner::ConnectProblem::TimedOut,
        ConnectProblem::Superseded => owner::ConnectProblem::Superseded,
        ConnectProblem::BrowserNotOpened => owner::ConnectProblem::BrowserNotOpened,
        ConnectProblem::GoogleError => owner::ConnectProblem::GoogleError,
        ConnectProblem::ClientRejected => owner::ConnectProblem::ClientRejected,
        ConnectProblem::Network => owner::ConnectProblem::Network,
        ConnectProblem::IdentityCheckFailed => owner::ConnectProblem::IdentityCheckFailed,
        ConnectProblem::UnexpectedScope => owner::ConnectProblem::UnexpectedScope,
        ConnectProblem::NoRefreshToken => owner::ConnectProblem::NoRefreshToken,
        ConnectProblem::TokenStore => owner::ConnectProblem::TokenStore,
        ConnectProblem::AlreadyAnAccount => owner::ConnectProblem::AlreadyAnAccount,
    }
}

/// The contract's list problem of a stored one.
fn list_problem(problem: ListProblem) -> owner::ListProblem {
    match problem {
        ListProblem::TooManyCalendars => owner::ListProblem::TooManyCalendars,
        ListProblem::TooLarge => owner::ListProblem::TooLarge,
        ListProblem::Rejected => owner::ListProblem::Rejected,
        ListProblem::Unreachable => owner::ListProblem::Unreachable,
    }
}

/// The contract's revocation of a stored one. A row that stores none is `not_requested`.
fn revocation(state: Option<RevocationState>) -> Revocation {
    match state {
        None | Some(RevocationState::NotRequested) => Revocation::NotRequested,
        Some(RevocationState::Pending) => Revocation::Pending,
        Some(RevocationState::Revoked) => Revocation::Revoked,
        Some(RevocationState::NotConfirmed) => Revocation::NotConfirmed,
    }
}

/// The bytes the owner's own records take in a snapshot (see [`OWNER_STATE_BUDGET_BYTES`]).
/// Each agent counts at its widest form ([`widest_agent`]), since its record grows without an
/// owner command. Each account that has a provider account counts at `ACCOUNT_RESERVE_BYTES`,
/// the bound of its record and its provider account entry, a disconnected one and one that never
/// connected too (D.11, R8-9); an account with none, the practice account, counts nothing.
pub(crate) fn owner_state_bytes(r: &ReadTx<'_>) -> Result<usize, StoreFault> {
    let mut agents = 0;
    for view in r.agent_views()? {
        agents += encoded_len(&widest_agent(&view)?)?;
    }
    let accounts = r.provider_accounts()?.len() * ACCOUNT_RESERVE_BYTES;
    Ok(encoded_len(&r.recipient_sets()?)?
        + encoded_len(&r.profiles()?)?
        + encoded_len(&r.live_grants()?)?
        + agents
        + accounts)
}

/// The length of a value's canonical form.
pub(crate) fn encoded_len<T: serde::Serialize>(value: &T) -> Result<usize, StoreFault> {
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
/// latest authorization, attempts, system proofs, the event its change recorded with the
/// attendees' notification, and why it waits for the owner. `full` adds the action and the
/// views of the event after its audit row commits.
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
    let effect = r.effect_of(&p.request_id)?;
    let attempts = match &effect {
        Some(effect) => r
            .attempts(&effect.effect_id)?
            .into_iter()
            .take(MAX_ATTEMPTS)
            .map(|a| a.attempt)
            .collect(),
        None => Vec::new(),
    };
    // The event the change recorded and whether its attendees were notified: both null for a
    // request with no effect or nothing recorded; the event is null for a delete and for an
    // answer that named none.
    let (provider_event, notification) = match &effect {
        Some(effect) => match r.effect_event(&effect.effect_id)? {
            Some((event, notification)) => (event, Some(notification_of(notification))),
            None => (None, None),
        },
        None => (None, None),
    };
    // Null unless the request waits for the owner or was resolved by the owner (D.7.6): the
    // reason is the stored cause's, derived from nothing else.
    let cause = if shows_resolution_reason(record.row.request.status.state()) {
        r.resolution_cause(&p.request_id)?
    } else {
        None
    };
    let owner_resolution_reason = cause.map(resolution_reason_of);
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
    // A result request shows its own release; every other request the releases of its result,
    // a list's own release among them. One more than the limit is read here too.
    let (releases, more_releases) = if record.row.request.tool == ToolName::RequestResult {
        (r.release_of(&p.request_id)?.into_iter().collect(), false)
    } else {
        let mut releases = r.releases_of_subject(&p.request_id, MAX_DETAIL_RELEASES + 1)?;
        let more = releases.len() > MAX_DETAIL_RELEASES;
        releases.truncate(MAX_DETAIL_RELEASES);
        (releases, more)
    };
    let releases = releases
        .into_iter()
        .map(release_record)
        .collect::<Result<Vec<_>, _>>()?;
    // The views are read only for a full answer, the only one that carries them.
    let (before, after) = match p.redaction {
        Redaction::Full => {
            let before = before_view(r, &p.request_id)?;
            let after = match (cause, &effect) {
                (Some(cause), Some(effect)) => {
                    after_view(r, &p.request_id, &effect.effect_id, cause)?
                }
                _ => None,
            };
            match (before, after) {
                // Together past their bound, the after-view is left out and the before-view
                // stays.
                (Some((before, b)), Some((_, a))) if b + a > MAX_DETAIL_VIEWS_BYTES => {
                    (Some(before), None)
                }
                (before, after) => (before.map(|(v, _)| v), after.map(|(v, _)| v)),
            }
        }
        Redaction::Redacted => (None, None),
    };
    Ok(Some(RequestDetails {
        request: record.row.request,
        redaction: p.redaction,
        private: Some(PrivateDetails {
            action: record.row.action,
            before,
            after,
            // The broker checks no warning (CD-W09).
            warnings: List::new(Vec::new()).map_err(|_| invariant("no warnings"))?,
        }),
        card: record.card,
        approval,
        proof_ids: List::new(proof_ids).map_err(|_| invariant("distinct proof ids"))?,
        authorization,
        attempts: List::new(attempts).map_err(|_| invariant("at most 20 attempts"))?,
        provider_event,
        undecided_reason,
        owner_resolution_reason,
        notification,
        system_proofs: List::new(system_proofs)
            .map_err(|_| invariant("at most 200 system proofs"))?,
        more_system_proofs,
        releases: List::new(releases).map_err(|_| invariant("at most 200 releases"))?,
        more_releases,
    }))
}

/// The before-image of the request's event, with its size in canonical form: the member
/// `before` of the evidence of its latest observe that found the event. `None` when there is
/// none, or when the view passes `MAX_BEFORE_VIEW_BYTES` in canonical form.
fn before_view(r: &ReadTx<'_>, request_id: &Id) -> Result<Option<(EventView, usize)>, StoreFault> {
    let Some(evidence_id) = r
        .latest_observation(request_id)?
        .and_then(|o| o.evidence_id)
    else {
        return Ok(None);
    };
    view_in(r, &evidence_id, "before")
}

/// What the provider holds of a change that applied otherwise than approved, with its size in
/// canonical form: the member `after` of the V23 attempt's evidence (`attempt_differs`) or of
/// the latest reconcile row's evidence (`created_found_differs`). `None` for every other cause,
/// and when there is no such evidence or view, or the view passes `MAX_BEFORE_VIEW_BYTES`.
fn after_view(
    r: &ReadTx<'_>,
    request_id: &Id,
    effect_id: &Id,
    cause: ResolutionCause,
) -> Result<Option<(EventView, usize)>, StoreFault> {
    let evidence_id = match cause {
        ResolutionCause::AttemptDiffers => r.effect_evidence(effect_id)?,
        ResolutionCause::CreatedFoundDiffers => r
            .observations_of(request_id)?
            .into_iter()
            .rev()
            .find(|o| o.purpose == ObservationPurpose::Reconcile)
            .and_then(|o| o.evidence_id),
        ResolutionCause::CreatedFoundCancelled
        | ResolutionCause::FoundChanged
        | ResolutionCause::FoundGone
        | ResolutionCause::ReadsFailed
        | ResolutionCause::AccountDisconnected => None,
    };
    match evidence_id {
        Some(evidence_id) => view_in(r, &evidence_id, "after"),
        None => Ok(None),
    }
}

/// The view held in the member `member` of the evidence row `evidence_id`, with its size in
/// canonical form. `None` when the row, the member or the view is missing, when the view does
/// not decode, or when it passes `MAX_BEFORE_VIEW_BYTES`.
fn view_in(
    r: &ReadTx<'_>,
    evidence_id: &Id,
    member: &str,
) -> Result<Option<(EventView, usize)>, StoreFault> {
    let Some(content) = r.evidence(evidence_id)? else {
        return Ok(None);
    };
    let Some(view) = serde_json::from_slice::<Value>(&content)
        .ok()
        .and_then(|mut evidence| evidence.get_mut(member).map(Value::take))
        .filter(|view| !view.is_null())
    else {
        return Ok(None);
    };
    let bytes = canonical(&view).len();
    if bytes > MAX_BEFORE_VIEW_BYTES {
        return Ok(None);
    }
    Ok(serde_json::from_value(view).ok().map(|view| (view, bytes)))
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

/// The contract's `owner_resolution_reason` of a stored cause (D.7.6, P2-31). Exhaustive and
/// total: a new cause must be given its value here.
#[must_use]
pub(crate) const fn resolution_reason_of(cause: ResolutionCause) -> OwnerResolutionReason {
    match cause {
        ResolutionCause::AttemptDiffers | ResolutionCause::CreatedFoundDiffers => {
            OwnerResolutionReason::AppliedDiffers
        }
        ResolutionCause::CreatedFoundCancelled | ResolutionCause::FoundGone => {
            OwnerResolutionReason::EventGone
        }
        ResolutionCause::FoundChanged => OwnerResolutionReason::EventChanged,
        ResolutionCause::ReadsFailed => OwnerResolutionReason::ReadsFailed,
        ResolutionCause::AccountDisconnected => OwnerResolutionReason::AccountDisconnected,
    }
}

/// Whether the details show the stored resolution cause of a request in `state` (D.7.6): only
/// while it waits for the owner and once the owner resolved it.
#[must_use]
const fn shows_resolution_reason(state: RequestState) -> bool {
    matches!(
        state,
        RequestState::NeedsOwnerResolution
            | RequestState::ResolvedAsApplied
            | RequestState::ResolvedAsAbsent
    )
}

/// The contract's `notification` of the store's value. Exhaustive and total.
#[must_use]
const fn notification_of(notification: Notification) -> owner::Notification {
    match notification {
        Notification::Sent => owner::Notification::Sent,
        Notification::NotRequested => owner::Notification::NotRequested,
        Notification::Unknown => owner::Notification::Unknown,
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

    /// R8-12: every stored connect problem, list problem and revocation maps to the contract
    /// value of the same text, and a row that stores no revocation is `not_requested`.
    #[test]
    fn each_stored_provider_value_maps_to_the_contract_value_of_its_text() {
        for stored in ConnectProblem::ALL {
            assert_eq!(
                serde_json::to_value(connect_problem(stored)).unwrap(),
                serde_json::to_value(stored).unwrap()
            );
        }
        for stored in ListProblem::ALL {
            assert_eq!(
                serde_json::to_value(list_problem(stored)).unwrap(),
                serde_json::to_value(stored).unwrap()
            );
        }
        for stored in RevocationState::ALL {
            assert_eq!(
                serde_json::to_value(revocation(Some(stored))).unwrap(),
                serde_json::to_value(stored).unwrap()
            );
        }
        assert_eq!(revocation(None), Revocation::NotRequested);
    }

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

    /// D.7.6: every stored resolution cause maps to its contract value, one row per cause, and
    /// every value of the contract is reached.
    #[test]
    fn each_resolution_cause_reads_its_contract_value() {
        use OwnerResolutionReason as R;
        use ResolutionCause as C;
        let table = [
            (C::AttemptDiffers, R::AppliedDiffers),
            (C::CreatedFoundDiffers, R::AppliedDiffers),
            (C::CreatedFoundCancelled, R::EventGone),
            (C::FoundChanged, R::EventChanged),
            (C::FoundGone, R::EventGone),
            (C::ReadsFailed, R::ReadsFailed),
            (C::AccountDisconnected, R::AccountDisconnected),
        ];
        assert_eq!(table.len(), C::ALL.len());
        for cause in C::ALL {
            assert!(table.iter().any(|(c, _)| *c == cause), "{cause:?}");
        }
        for (cause, reason) in table {
            assert_eq!(resolution_reason_of(cause), reason, "{cause:?}");
        }
        for reason in R::ALL {
            assert!(table.iter().any(|(_, r)| *r == reason), "{reason:?}");
        }
    }

    /// D.7.6: the resolution reason is shown in `needs_owner_resolution`, `resolved_as_applied`
    /// and `resolved_as_absent`, and in no other state.
    #[test]
    fn the_resolution_reason_is_shown_only_in_the_three_states() {
        let shown = [
            RequestState::NeedsOwnerResolution,
            RequestState::ResolvedAsApplied,
            RequestState::ResolvedAsAbsent,
        ];
        for state in RequestState::ALL {
            assert_eq!(
                shows_resolution_reason(state),
                shown.contains(&state),
                "{state:?}"
            );
        }
    }

    /// Every stored notification maps to the contract value of the same name.
    #[test]
    fn each_notification_reads_its_contract_value() {
        for notification in Notification::ALL {
            assert_eq!(
                serde_json::to_value(notification_of(notification)).expect("a value"),
                serde_json::to_value(notification).expect("a value"),
            );
        }
    }
}
