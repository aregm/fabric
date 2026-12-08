//! Request moves: one lifecycle step, its revision and its owner notice.

use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::common::{Addresses, CalendarRef, ToolName};
use fabric_desktop_contracts::owner::{
    Change, GrantEndReason, GrantTerm, LifecycleStatus, RecipientRule, Scope,
};
use fabric_desktop_contracts::scalar::{Digest, Id, List, PositiveCount, Task};
use fabric_desktop_contracts::{Domain, RequestState};
use fabric_storage::{Mutation, RequestRecord, StoreFault, UndecidedCause, WriteTx};

use crate::service::reducer::{Event, next};
use crate::service::{Cx, grants, invariant};

/// The request `request_id` as this transaction sees it.
pub(crate) fn record_of(tx: &WriteTx<'_>, request_id: &Id) -> Result<RequestRecord, StoreFault> {
    tx.read()
        .request(request_id)?
        .ok_or(invariant("the request exists"))
}

/// Moves the request to `to`, which is never `undecided`; returns the request notice's sequence.
/// A move to `undecided` goes through `pipeline::undecide`, which states its cause.
pub(crate) fn move_request(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    to: LifecycleStatus,
    due_at_ms: Option<i64>,
) -> Result<PositiveCount, StoreFault> {
    move_request_with(tx, cx, request_id, to, due_at_ms, None)
}

/// Moves the request to `to` with the cause of a move to `undecided`; returns the request
/// notice's sequence. A move to `undecided` names its cause and no other move does; the cause
/// is stored on the move, in the same commit (5.7).
///
/// A move to a terminal state clears the request's due time and, in the same commit, ends every
/// live one-request grant whose origin is the request with `consumed` (D18); the grant notices
/// come before the request notice. A read's move to `reconciled` with an unpurged held result in
/// this transaction ends none: its grant stays live until the release or the purge of that
/// result, or an owner action that ends grants (AM-D18, B.7.1). A read that reaches `reconciled`
/// with no such result ends it as any other move.
pub(crate) fn move_request_with(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    to: LifecycleStatus,
    due_at_ms: Option<i64>,
    cause: Option<UndecidedCause>,
) -> Result<PositiveCount, StoreFault> {
    let record = record_of(tx, request_id)?;
    let from = record.row.request.status.state();
    let target = to.state();
    if !from.can_transition_to(target) {
        return Err(invariant("a request moves only along the lifecycle"));
    }
    match (target == RequestState::Undecided, cause.is_some()) {
        (true, false) => return Err(invariant("a move to undecided names its cause")),
        (false, true) => return Err(invariant("only a move to undecided names its cause")),
        _ => {}
    }
    let terminal = target.is_terminal();
    let keeps_grant = target == RequestState::Reconciled
        && holds_result(record.row.request.tool)
        && tx
            .read()
            .held_result_of(request_id)?
            .is_some_and(|held| held.purged.is_none());
    if terminal && !keeps_grant {
        let origin_grants: Vec<Id> = tx
            .read()
            .grants_of_agent(&record.row.request.agent_id)?
            .into_iter()
            .filter(|g| {
                g.ended.is_none()
                    && matches!(g.term, GrantTerm::OneRequest { .. })
                    && g.origin.request_id() == Some(request_id)
            })
            .map(|g| g.grant_id)
            .collect();
        for grant_id in origin_grants {
            let _ = grants::end_grant(tx, cx, &grant_id, GrantEndReason::Consumed)?;
        }
    }
    tx.apply(Mutation::RequestMoved {
        request_id: request_id.clone(),
        revision: record.row.request.revision.get() + 1,
        status: to,
        at_ms: cx.now_ms,
        due_at_ms: if terminal { None } else { due_at_ms },
        undecided_cause: cause,
    })?;
    let request = record_of(tx, request_id)?.row.request;
    tx.notify(Change::Request(request))
}

/// The status an owner's decision moves a request in `from` to: `approved` or `denied` from
/// `pending_approval` (5.7), or `None` from any other state. For `decide_request`.
#[must_use]
pub(crate) fn decided(from: RequestState, approve: bool) -> Option<LifecycleStatus> {
    next(from, Event::Decide { approve }).and_then(|to| to.plain().map(LifecycleStatus::Plain))
}

/// True for a tool whose request holds its result for a later release: an availability or an
/// event read (B.7.1). A list releases its result at once and a change holds none.
#[must_use]
pub(crate) fn holds_result(tool: ToolName) -> bool {
    matches!(
        tool,
        ToolName::CalendarAvailability | ToolName::CalendarRead
    )
}

/// The account and calendars an action names; `None` for the list tool and a result request,
/// which name none.
#[must_use]
pub(crate) fn calendars_of(action: &Action) -> Option<(Id, Vec<Id>)> {
    match action {
        Action::CalendarList(_) | Action::RequestResult(_) => None,
        Action::CalendarAvailability(a) => Some((a.account_id.clone(), a.calendar_ids.to_vec())),
        Action::CalendarRead(a) => Some((a.account_id.clone(), a.calendar_ids.to_vec())),
        Action::ProposeCreate(a) => Some((a.account_id.clone(), vec![a.calendar_id.clone()])),
        Action::ProposeUpdate(a) => Some((a.account_id.clone(), vec![a.calendar_id.clone()])),
        Action::ProposeInvitation(a) => Some((a.account_id.clone(), vec![a.calendar_id.clone()])),
        Action::ProposeResponse(a) => Some((a.account_id.clone(), vec![a.calendar_id.clone()])),
        Action::ProposeDelete(a) => Some((a.account_id.clone(), vec![a.calendar_id.clone()])),
    }
}

/// The agent's words for the action; `None` for the list tool and a result request.
#[must_use]
pub(crate) fn task_of(action: &Action) -> Option<Task> {
    match action {
        Action::CalendarList(_) | Action::RequestResult(_) => None,
        Action::CalendarAvailability(a) => Some(a.task.clone()),
        Action::CalendarRead(a) => Some(a.task.clone()),
        Action::ProposeCreate(a) => Some(a.task.clone()),
        Action::ProposeUpdate(a) => Some(a.task.clone()),
        Action::ProposeInvitation(a) => Some(a.task.clone()),
        Action::ProposeResponse(a) => Some(a.task.clone()),
        Action::ProposeDelete(a) => Some(a.task.clone()),
    }
}

/// The scope an action needs: its calendars and, where they apply, its window, fields,
/// recipients and who is notified. A list's scope names no calendar (CD21). `None` for a result
/// request, which can never be put to the owner on a card.
#[must_use]
pub(crate) fn scope_of(action: &Action) -> Option<Scope> {
    if let Action::CalendarList(_) = action {
        return grants::list_scope().ok();
    }
    let (account_id, calendar_ids) = calendars_of(action)?;
    let calendars = List::new(
        calendar_ids
            .into_iter()
            .map(|calendar_id| CalendarRef {
                account_id: account_id.clone(),
                calendar_id,
            })
            .collect(),
    )
    .ok()?;
    let mut scope = Scope {
        calendars,
        window: None,
        fields: None,
        recipients: None,
        send_updates: None,
    };
    match action {
        Action::CalendarAvailability(a) => scope.window = Some(a.window.clone()),
        Action::CalendarRead(a) => {
            scope.window = Some(a.window.clone());
            scope.fields = Some(a.fields.clone());
        }
        Action::ProposeUpdate(a) => scope.send_updates = Some(a.send_updates),
        Action::ProposeInvitation(a) => {
            scope.recipients = Addresses::new(a.attendees.to_vec())
                .ok()
                .map(RecipientRule::Exact);
            scope.send_updates = Some(a.send_updates);
        }
        Action::ProposeResponse(a) => scope.send_updates = Some(a.send_updates),
        Action::ProposeDelete(a) => scope.send_updates = Some(a.send_updates),
        Action::CalendarList(_) | Action::RequestResult(_) | Action::ProposeCreate(_) => {}
    }
    Some(scope)
}

/// The request digest over the agent, the action and the scope it needs; a `null` scope for a
/// request with none (a result request, or a list stored before its scope named no calendar).
#[must_use]
pub(crate) fn request_digest_of(agent_id: &Id, action: &Action, scope: Option<&Scope>) -> Digest {
    match scope {
        Some(scope) => fabric_desktop_contracts::request_digest(agent_id, action, scope),
        None => fabric_desktop_contracts::digest(
            Domain::Request,
            &serde_json::json!({"agent_id": agent_id, "action": action, "scope": null}),
        ),
    }
}
