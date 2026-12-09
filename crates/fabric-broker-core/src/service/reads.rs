//! An agent's read (B.3.3, B.3.4): the read order its handoff commit hands out
//! (`request.dispatch`), the check of a read's answer against its order, the commit that stores
//! the answer as a held result or retries the read (`request.read`), and the end of a read
//! attempt that no answer finished.
//!
//! A read changes nothing at the provider, so a read attempt that ends without a held result
//! never leaves the outcome unknown: it retries under `retry_due` counted over the request's
//! read attempts, or fails once the budget is spent (BD8).

use std::collections::btree_map;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::agent::{Action, EventView, ToolResult};
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::common::{CalendarRef, EventField, FailureCode};
use fabric_desktop_contracts::owner::{Failure, LifecycleStatus};
use fabric_desktop_contracts::scalar::{Date, Explanation, Id, Timestamp};
use fabric_storage::{
    Actor, AuthorizationState, HeldResultRow, Mutation, ReadAttemptRow, ReadOutcome, ReadTx,
    ReleaseKind, RequestRecord, StoreFault, WriteTx,
};

use crate::broker::{
    Attachments, HELD_RESULT_LIFETIME_MS, Job, MAX_READ_RESULT_BYTES, PROVIDER_CALL_MS,
    RetryPolicy, ZONE_SLACK_MS,
};
use crate::ports::{OrderProof, ReadAnswer, ReadDone, ReadFailure, ReadOrder, ReadSpan};
use crate::service::core::{Core, OrderKind};
use crate::service::epochs::{fence_holds, fence_now};
use crate::service::observe::{created_by, evidence_digest, offset_millis};
use crate::service::pipeline::{
    advance, grant_valid_now, no_retry_when_removed, order_overdue, order_watchdog_ms, retry_due,
};
use crate::service::provider::resolve_target;
use crate::service::reducer::Event;
use crate::service::requests::{calendars_of, record_of};
use crate::service::{Cx, invariant};

/// The explanation of a read the provider refused.
const REFUSED: &str = "The calendar refused this read. Nothing was kept.";
/// The explanation of a read whose answer does not fit its order.
const MISFIT: &str = "The calendar's answer did not fit this read, so nothing was kept.";
/// The explanation of a read whose retry budget is spent.
const BUDGET_SPENT: &str = "This read could not finish within its retry budget. Nothing was kept.";

/// Why a read's answer does not fit its order (B.3.4 step 2.1). Each names the first clause
/// the answer broke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Misfit {
    /// (a) The result's kind is not the one the tool reads.
    Kind,
    /// (b) A result names a calendar that is not one of the order's targets.
    Calendar,
    /// (b) The result's canonical bytes pass `MAX_READ_RESULT_BYTES`.
    TooLarge,
    /// (c) An event shows a member that the action's fields do not name.
    Field,
    /// (d) A busy interval does not lie inside the window.
    Busy,
    /// (d) The spans are not one for each event (none for availability).
    SpanCount,
    /// (d) A span does not name an interval: a timed end before its start, an all-day end
    /// date not after its start date, or a date that does not exist.
    Span,
    /// (d) An event does not overlap the window.
    Outside,
    /// (d) An event's time is granted and differs from its span.
    Time,
}

/// The instant `date` starts in UTC; `None` for a date that does not exist.
fn day_start_ms(date: &Date) -> Option<i64> {
    Timestamp::new(format!("{}T00:00:00.000Z", date.as_str()))
        .ok()?
        .unix_millis()
}

/// The interval a span tests against the window, half-open: a timed span exactly, an all-day
/// span widened by `ZONE_SLACK_MS` on each side. `None` when the span names no interval.
fn span_interval(span: &ReadSpan) -> Option<(i64, i64)> {
    match span {
        ReadSpan::Timed { start_ms, end_ms } => {
            (start_ms <= end_ms).then_some((*start_ms, *end_ms))
        }
        ReadSpan::AllDay {
            start_date,
            end_date,
        } => {
            let start = day_start_ms(start_date)?;
            let end = day_start_ms(end_date)?;
            (start < end).then_some((
                start.checked_sub(ZONE_SLACK_MS)?,
                end.checked_add(ZONE_SLACK_MS)?,
            ))
        }
    }
}

/// True when the view's time is the span: a timed view's two instants are the span's, an
/// all-day view's dates are the span's.
fn time_is_span(view: &EventView, span: &ReadSpan) -> bool {
    use fabric_desktop_contracts::agent::EventSpan;
    match (&view.time, span) {
        (Some(EventSpan::Timed { start, end }), ReadSpan::Timed { start_ms, end_ms }) => {
            offset_millis(&start.date_time) == Some(*start_ms)
                && offset_millis(&end.date_time) == Some(*end_ms)
        }
        (
            Some(EventSpan::AllDay {
                start_date,
                end_date,
            }),
            ReadSpan::AllDay {
                start_date: span_start,
                end_date: span_end,
            },
        ) => start_date == span_start && end_date == span_end,
        _ => false,
    }
}

/// True when every member the view shows is one the fields name (B.3.4 step 2.1 (c)): `time`
/// names the time and the occurrence. The view is taken apart member by member, so a member
/// added to the contract's event view does not build here until a field grants it.
fn shows_only(view: &EventView, fields: &[EventField]) -> bool {
    let EventView {
        event_id: _,
        revision: _,
        calendar_id: _,
        fabric_created: _,
        occurrence,
        time,
        title,
        location,
        description,
        attendees,
        organizer,
        own_response,
    } = view;
    let shown = [
        (time.is_some(), EventField::Time),
        (occurrence.is_some(), EventField::Time),
        (title.is_some(), EventField::Title),
        (location.is_some(), EventField::Location),
        (description.is_some(), EventField::Description),
        (attendees.is_some(), EventField::Attendees),
        (organizer.is_some(), EventField::Organizer),
        (own_response.is_some(), EventField::OwnResponse),
    ];
    shown
        .into_iter()
        .all(|(present, field)| !present || fields.contains(&field))
}

/// The shape check of a read's answer (B.3.4 step 2.1), over the request's action, the
/// calendars of the order's targets, the result and the spans. On success, the result's
/// canonical text, which is what the broker holds; otherwise the first clause it broke.
///
/// (a) The result's kind is the tool's: `availability` for `fabric_calendar_availability`,
/// `events` for `fabric_calendar_read`. (b) Every calendar it names is a target, and its
/// canonical bytes are at most `MAX_READ_RESULT_BYTES`. (c) An event shows a member only when
/// the action's fields name it. (d) A busy interval lies inside the window; there is one span
/// for each event, in order, and none for availability; every event's span overlaps the window,
/// half-open, a timed span exactly and an all-day span widened by `ZONE_SLACK_MS` on each side;
/// when the action grants `time`, an event's time is its span. A recurring occurrence is
/// checked by its own span, never by its original start.
pub(crate) fn shape(
    action: &Action,
    targets: &[Id],
    result: &ToolResult,
    spans: &[ReadSpan],
) -> Result<String, Misfit> {
    let (window, fields) = match (action, result) {
        (Action::CalendarAvailability(a), ToolResult::Availability { .. }) => (&a.window, None),
        (Action::CalendarRead(a), ToolResult::Events { .. }) => (&a.window, Some(&a.fields[..])),
        _ => return Err(Misfit::Kind),
    };
    let named = |calendar_id: &Id| targets.contains(calendar_id);
    let calendars_fit = match result {
        ToolResult::Availability { busy, .. } => busy.iter().all(|b| named(&b.calendar_id)),
        ToolResult::Events { events, .. } => events.iter().all(|e| named(&e.calendar_id)),
        ToolResult::Calendars { .. } | ToolResult::Effect { .. } => false,
    };
    if !calendars_fit {
        return Err(Misfit::Calendar);
    }
    let content = serde_json::to_value(result)
        .map(|value| canonical(&value))
        .map_err(|_| Misfit::Kind)?;
    if content.len() > MAX_READ_RESULT_BYTES {
        return Err(Misfit::TooLarge);
    }
    let (Some(window_start), Some(window_end)) =
        (window.start.unix_millis(), window.end.unix_millis())
    else {
        return Err(Misfit::Outside);
    };
    match result {
        ToolResult::Availability { busy, .. } => {
            if !spans.is_empty() {
                return Err(Misfit::SpanCount);
            }
            let inside = busy
                .iter()
                .all(|b| match (b.start.unix_millis(), b.end.unix_millis()) {
                    (Some(start), Some(end)) => start >= window_start && end <= window_end,
                    _ => false,
                });
            if !inside {
                return Err(Misfit::Busy);
            }
        }
        ToolResult::Events { events, .. } => {
            let fields = fields.unwrap_or(&[]);
            if !events.iter().all(|view| shows_only(view, fields)) {
                return Err(Misfit::Field);
            }
            if spans.len() != events.len() {
                return Err(Misfit::SpanCount);
            }
            let time = fields.contains(&EventField::Time);
            for (view, span) in events.iter().zip(spans) {
                let (start, end) = span_interval(span).ok_or(Misfit::Span)?;
                if !(start < window_end && end > window_start) {
                    return Err(Misfit::Outside);
                }
                if time && !time_is_span(view, span) {
                    return Err(Misfit::Time);
                }
            }
        }
        ToolResult::Calendars { .. } | ToolResult::Effect { .. } => return Err(Misfit::Kind),
    }
    Ok(content)
}

/// The status of a read that failed for good with `code`.
fn failed(code: FailureCode, explanation: &str) -> Result<LifecycleStatus, StoreFault> {
    Ok(LifecycleStatus::TerminalFailure {
        failure: Failure {
            code,
            explanation: Explanation::new(explanation)
                .map_err(|_| invariant("a failure has an explanation"))?,
        },
    })
}

/// The status of a read whose retry budget is spent (BD8).
pub(crate) fn budget_spent() -> Result<LifecycleStatus, StoreFault> {
    failed(FailureCode::RetryBudgetExhausted, BUDGET_SPENT)
}

/// Finishes the request's last read attempt with `outcome` at the commit's time; returns the
/// number of the request's read attempts and when the first started, which `retry_due` counts
/// over. The last attempt must be unfinished: a `dispatching` read with no attempt, or with a
/// finished one, is a broken rule (R5-152), so the store never refuses the finish.
pub(crate) fn finish_read(
    tx: &mut WriteTx<'_>,
    cx: &Cx<'_>,
    request_id: &Id,
    outcome: ReadOutcome,
) -> Result<(u32, i64), StoreFault> {
    let attempts = tx.read().read_attempts(request_id)?;
    let last = attempts
        .last()
        .ok_or(invariant("a dispatching read has its attempt"))?;
    if last.finished.is_some() {
        return Err(invariant("a dispatching read's last attempt is unfinished"));
    }
    if cx.now_ms < last.row.started_at_ms {
        return Err(invariant("a read attempt finishes after it starts"));
    }
    let number = last.row.number;
    let first_ms = attempts
        .first()
        .map_or(last.row.started_at_ms, |a| a.row.started_at_ms);
    let count = u32::try_from(attempts.len()).map_err(|_| invariant("read attempts are few"))?;
    tx.apply(Mutation::ReadFinished {
        request_id: request_id.clone(),
        number,
        finished_at_ms: cx.now_ms,
        outcome,
    })?;
    Ok((count, first_ms))
}

/// BD8 after a read attempt that held nothing: `dispatching -> retry_wait` at `retry_due`
/// counted over the request's read attempts, or `terminal_failure`
/// (`retry_budget_exhausted`) once the budget is spent. A read of an agent that is not
/// approved moves on from `retry_wait` to `cancelled` in the same commit (X22).
fn retry_or_fail(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    (attempts, first_ms): (u32, i64),
    hint: Option<u64>,
    policy: &RetryPolicy,
) -> Result<(), StoreFault> {
    match retry_due(policy, attempts, first_ms, hint, cx.now_ms) {
        Some(due) => {
            advance(tx, cx, request_id, Event::ReadRetry, None, Some(due))?;
            no_retry_when_removed(tx, cx, request_id)
        }
        None => advance(tx, cx, request_id, Event::Fail, Some(budget_spent()?), None),
    }
}

/// The read branch of the handoff commit `request.dispatch` (B.3.3, D.3, D.4), once the
/// authorization `authorization_id` was consumed: the read intent with the next number, the move
/// to `dispatching`, due at the order's watchdog, then `Job::Read`, handed out after commit. The
/// order names the targets of the action's calendars in its order, the events Fabric created
/// in them (DD12), the consumed authorization as its proof, a flag set to true and its
/// deadline, the commit's time plus `PROVIDER_CALL_MS`. The request's last read attempt must be
/// finished: a queued read with one still open is a broken rule, so the store never refuses
/// the intent.
pub(crate) fn dispatch_read(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    record: &RequestRecord,
    authorization_id: &Id,
    attachments: &Attachments,
) -> Result<(), StoreFault> {
    let request_id = &record.row.request.request_id;
    let attempts = tx.read().read_attempts(request_id)?;
    if attempts.last().is_some_and(|a| a.finished.is_none()) {
        return Err(invariant("a queued read's last attempt is finished"));
    }
    let number = u32::try_from(attempts.len())
        .ok()
        .and_then(|n| n.checked_add(1))
        .ok_or(invariant("read attempts are few"))?;
    tx.apply(Mutation::ReadIntent {
        attempt: ReadAttemptRow {
            request_id: request_id.clone(),
            number,
            authorization_id: authorization_id.clone(),
            started_at_ms: cx.now_ms,
        },
    })?;
    let deadline_ms = u64::try_from(cx.now_ms).unwrap_or(0) + PROVIDER_CALL_MS;
    let due = order_watchdog_ms(deadline_ms)?;
    advance(tx, cx, request_id, Event::Dispatch, None, Some(due))?;
    let consumed = tx
        .read()
        .authorization(authorization_id)?
        .ok_or(invariant("a consumed authorization stays"))?;
    let (account_id, calendar_ids) =
        calendars_of(&record.row.action).ok_or(invariant("a read names its calendars"))?;
    let mut targets = Vec::with_capacity(calendar_ids.len());
    let mut fabric_created = Vec::new();
    for calendar_id in calendar_ids {
        let calendar = CalendarRef {
            account_id: account_id.clone(),
            calendar_id,
        };
        targets.push(resolve_target(&tx.read(), &calendar, attachments)?);
        for (event_id, origin) in tx.read().created_events(&calendar)? {
            if created_by(&tx.read(), &origin)? {
                fabric_created.push((calendar.clone(), event_id));
            }
        }
    }
    cx.after.order(
        Job::Read(ReadOrder {
            order_id: 0,
            request_id: request_id.clone(),
            targets,
            action: record.row.action.clone(),
            fabric_created,
            proof: OrderProof::Agent(consumed.authorization),
            still_allowed: Arc::new(AtomicBool::new(true)),
            deadline_ms,
        }),
        RequestState::Dispatching,
    );
    Ok(())
}

/// The authority check of the storing commit (B.3.4 step 2.2, V6): the fence of the
/// authorization the last attempt consumed equals the fence now, every grant it rests on is
/// valid now and the agent is not paused.
fn authority_holds(
    r: &ReadTx<'_>,
    cx: &Cx<'_>,
    record: &RequestRecord,
    authorization_id: &Id,
) -> Result<bool, StoreFault> {
    let authorization = r
        .authorization(authorization_id)?
        .ok_or(invariant("a read attempt's authorization exists"))?;
    if authorization.state != AuthorizationState::Consumed {
        return Err(invariant("a dispatching read's authorization is consumed"));
    }
    if !fence_holds(&authorization.fence, &fence_now(r.counters()?, None)) {
        return Ok(false);
    }
    for grant_id in &authorization.grant_ids {
        if !grant_valid_now(r, cx.activity, cx.now_ms, grant_id)? {
            return Ok(false);
        }
    }
    let paused = r
        .agent(&record.row.request.agent_id)?
        .is_none_or(|a| a.paused);
    Ok(!paused)
}

/// The commit of a read's answer (B.3.4 steps 2 to 4), for a request in `dispatching` whose
/// order was in flight. A fitting answer under authority that still holds is stored: the
/// attempt finished `held`, the held result and its content, then `applied` and `reconciled`.
/// An answer that does not fit, and a refusal, end the read `terminal_failure`; a failed
/// authority check, `Stopped` and a transient failure go through BD8.
fn store_read(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    request_id: &Id,
    targets: &[Id],
    answer: ReadAnswer,
    policy: &RetryPolicy,
) -> Result<(), StoreFault> {
    match answer {
        ReadAnswer::Done { result, spans } => {
            let record = record_of(tx, request_id)?;
            let (account_id, _) =
                calendars_of(&record.row.action).ok_or(invariant("a read names its calendars"))?;
            let Ok(content) = shape(&record.row.action, targets, &result, &spans) else {
                finish_read(tx, cx, request_id, ReadOutcome::Rejected)?;
                return advance(
                    tx,
                    cx,
                    request_id,
                    Event::Fail,
                    Some(failed(FailureCode::ProviderRejected, MISFIT)?),
                    None,
                );
            };
            let authorization_id = tx
                .read()
                .read_attempts(request_id)?
                .last()
                .map(|a| a.row.authorization_id.clone())
                .ok_or(invariant("a dispatching read has its attempt"))?;
            if !authority_holds(&tx.read(), cx, &record, &authorization_id)? {
                let counted = finish_read(tx, cx, request_id, ReadOutcome::Stale)?;
                return retry_or_fail(tx, cx, request_id, counted, None, policy);
            }
            let kind = match result {
                ToolResult::Availability { .. } => ReleaseKind::Availability,
                ToolResult::Events { .. } => ReleaseKind::Events,
                ToolResult::Calendars { .. } | ToolResult::Effect { .. } => {
                    return Err(invariant("a fitting read result is read content"));
                }
            };
            if tx.read().held_result_of(request_id)?.is_some() {
                return Err(invariant("a read holds one result"));
            }
            finish_read(tx, cx, request_id, ReadOutcome::Held)?;
            let held_result_id = crate::ids::new_id("held");
            tx.apply(Mutation::HeldResultStored {
                held: HeldResultRow {
                    held_result_id: held_result_id.clone(),
                    request_id: request_id.clone(),
                    agent_id: record.row.request.agent_id.clone(),
                    account_id,
                    kind,
                    bytes: u64::try_from(content.len())
                        .map_err(|_| invariant("a result's size fits"))?,
                    stored_at_ms: cx.now_ms,
                    purge_due_at_ms: cx
                        .now_ms
                        .checked_add(HELD_RESULT_LIFETIME_MS)
                        .ok_or(invariant("a purge time fits"))?,
                },
            })?;
            tx.put_held_payload(
                &held_result_id,
                &evidence_digest(&content)?,
                content.as_bytes(),
            )?;
            advance(tx, cx, request_id, Event::ReadStored, None, None)?;
            advance(tx, cx, request_id, Event::ReadStored, None, None)
        }
        ReadAnswer::Stopped => {
            let counted = finish_read(tx, cx, request_id, ReadOutcome::Stopped)?;
            retry_or_fail(tx, cx, request_id, counted, None, policy)
        }
        ReadAnswer::Failed(ReadFailure::Transient { retry_after_ms }) => {
            let counted = finish_read(tx, cx, request_id, ReadOutcome::Transient)?;
            retry_or_fail(tx, cx, request_id, counted, retry_after_ms, policy)
        }
        ReadAnswer::Failed(ReadFailure::Rejected { code }) => {
            finish_read(tx, cx, request_id, ReadOutcome::Rejected)?;
            advance(
                tx,
                cx,
                request_id,
                Event::Fail,
                Some(failed(code, REFUSED)?),
                None,
            )
        }
    }
}

impl Core {
    /// A provider's answer to a read order (B.3.4), one `request.read` commit. The answer is
    /// matched by its order id among the read orders in flight, and the matched order leaves
    /// them; an answer that matches none, or whose request is no longer in the state the order
    /// expects, is ignored and writes nothing. The account signal is not read, and the
    /// provider's own times are not used: the attempt finishes at the core's time.
    pub(crate) fn read_done(&mut self, done: ReadDone) -> Result<(), StoreFault> {
        let order = match self.orders.entry(done.order_id) {
            btree_map::Entry::Occupied(entry) if entry.get().kind == OrderKind::Read => {
                entry.remove()
            }
            _ => return Ok(()),
        };
        let request_id = order.request_id;
        let expects = order.expects;
        let targets = order.read_targets;
        let current = self.store.read(|r| {
            Ok(r.request(&request_id)?
                .is_some_and(|q| q.row.request.status.state() == expects))
        })?;
        if !current {
            return Ok(());
        }
        let policy = self.settings.retry;
        let meta = self.meta("request.read", Actor::broker(), Some(&request_id), None);
        self.commit(meta, |tx, cx| {
            store_read(tx, cx, &request_id, &targets, done.answer, &policy)
        })
    }

    /// A due read in `dispatching` (B.13, D.5): while its order waits within its watchdog the
    /// request is due again at the watchdog. An order past its watchdog leaves the orders in
    /// flight, so a late answer is ignored by its order id; that read, and a read due with no
    /// order in flight, finish their attempt `no_answer_in_time` and go through BD8, in one
    /// `request.read` commit (R5-154).
    pub(in crate::service) fn step_read(
        &mut self,
        record: &RequestRecord,
    ) -> Result<(), StoreFault> {
        let request_id = record.row.request.request_id.clone();
        let now = u64::try_from(self.now).unwrap_or(0);
        let order = self
            .orders
            .iter()
            .find(|(_, o)| o.kind == OrderKind::Read && o.request_id == request_id)
            .map(|(order_id, o)| (*order_id, o.deadline_ms));
        match order {
            Some((_, deadline)) if !order_overdue(deadline, now) => {
                let due = order_watchdog_ms(deadline)?;
                let reproofs = record.reproofs;
                let meta = self.meta("request.advance", Actor::broker(), Some(&request_id), None);
                self.commit(meta, |tx, _| {
                    tx.apply(Mutation::RequestScheduled {
                        request_id: request_id.clone(),
                        due_at_ms: Some(due),
                        reproofs,
                    })
                })
            }
            order => {
                if let Some((order_id, _)) = order {
                    self.orders.remove(&order_id);
                }
                let policy = self.settings.retry;
                let meta = self.meta("request.read", Actor::broker(), Some(&request_id), None);
                self.commit(meta, |tx, cx| {
                    let counted = finish_read(tx, cx, &request_id, ReadOutcome::NoAnswerInTime)?;
                    retry_or_fail(tx, cx, &request_id, counted, None, &policy)
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::agent::{CalendarAvailabilityArguments, CalendarReadArguments};
    use serde_json::{Value, json};

    use super::*;

    /// The window of every test but the zone cases: 2026-11-20, the whole UTC day.
    const START: &str = "2026-11-20T00:00:00.000Z";
    const END: &str = "2026-11-21T00:00:00.000Z";
    /// 2026-11-20T00:00:00Z and 2026-11-21T00:00:00Z.
    const START_MS: i64 = 1_795_132_800_000;
    const END_MS: i64 = 1_795_219_200_000;
    const HOUR: i64 = 3_600_000;

    fn record<T: serde::de::DeserializeOwned>(value: &Value) -> T {
        fabric_desktop_contracts::decode_record(serde_json::to_string(value).unwrap().as_bytes())
            .unwrap()
    }

    fn id(text: &str) -> Id {
        Id::new(text).unwrap()
    }

    fn targets() -> Vec<Id> {
        vec![id("cal-1"), id("cal-2")]
    }

    fn availability() -> Action {
        Action::CalendarAvailability(record::<CalendarAvailabilityArguments>(&json!({
            "account_id": "acct-1", "calendar_ids": ["cal-1", "cal-2"],
            "window": {"start": START, "end": END}, "task": "Find a free hour."
        })))
    }

    fn read(fields: &[&str]) -> Action {
        read_in(fields, START, END)
    }

    /// A read of `fields` over the window from `start` to `end`.
    fn read_in(fields: &[&str], start: &str, end: &str) -> Action {
        Action::CalendarRead(record::<CalendarReadArguments>(&json!({
            "account_id": "acct-1", "calendar_ids": ["cal-1", "cal-2"],
            "window": {"start": start, "end": end}, "fields": fields,
            "task": "Read the day."
        })))
    }

    fn busy(intervals: &[(&str, &str, &str)]) -> ToolResult {
        let busy: Vec<Value> = intervals
            .iter()
            .map(|(calendar, start, end)| json!({"calendar_id": calendar, "start": start, "end": end}))
            .collect();
        record(&json!({"kind": "availability", "observed_at": START, "busy": busy}))
    }

    /// A bare event on `calendar`: every content member null.
    fn bare(calendar: &str) -> Value {
        json!({"event_id": "event-1", "revision": "r1", "calendar_id": calendar,
               "fabric_created": false, "occurrence": null, "time": null, "title": null,
               "location": null, "description": null, "attendees": null, "organizer": null,
               "own_response": null})
    }

    /// `bare` with `member` set to `value`.
    fn with(mut event: Value, member: &str, value: Value) -> Value {
        event[member] = value;
        event
    }

    fn events(events: Vec<Value>) -> ToolResult {
        record(&json!({"kind": "events", "observed_at": START, "events": events}))
    }

    fn timed(start: &str, end: &str) -> Value {
        json!({"kind": "timed", "start": {"date_time": start, "zone": "Etc/UTC"},
               "end": {"date_time": end, "zone": "Etc/UTC"}})
    }

    fn all_day(start: &str, end: &str) -> Value {
        json!({"kind": "all_day", "start_date": start, "end_date": end})
    }

    fn date(text: &str) -> Date {
        Date::new(text).unwrap()
    }

    fn day(start: &str, end: &str) -> ReadSpan {
        ReadSpan::AllDay {
            start_date: date(start),
            end_date: date(end),
        }
    }

    fn span(start_ms: i64, end_ms: i64) -> ReadSpan {
        ReadSpan::Timed { start_ms, end_ms }
    }

    /// One bare event on cal-1 with `span`, under a read of `fields`.
    fn one(fields: &[&str], span: ReadSpan) -> Result<String, Misfit> {
        shape(
            &read(fields),
            &targets(),
            &events(vec![bare("cal-1")]),
            &[span],
        )
    }

    /// 0.6: the bounds and the lifetime a read uses.
    #[test]
    fn the_read_constants_are_the_designs() {
        assert_eq!(MAX_READ_RESULT_BYTES, 786_432);
        assert_eq!(HELD_RESULT_LIFETIME_MS, 86_400_000);
        assert_eq!(ZONE_SLACK_MS, 14 * HOUR);
        assert_eq!(day_start_ms(&date("2026-11-20")), Some(START_MS));
        assert_eq!(day_start_ms(&date("2026-11-21")), Some(END_MS));
        assert_eq!(day_start_ms(&date("2026-02-30")), None);
    }

    /// B.3.4 step 2.1: a fitting answer passes, and the text it returns is the result's
    /// canonical form.
    #[test]
    fn a_fitting_answer_passes_with_its_canonical_text() {
        let result = busy(&[("cal-1", START, END)]);
        let content = shape(&availability(), &targets(), &result, &[]).unwrap();
        assert_eq!(content, canonical(&serde_json::to_value(&result).unwrap()));
        let result = events(vec![]);
        assert!(shape(&read(&["title"]), &targets(), &result, &[]).is_ok());
    }

    /// (a): the result's kind is the tool's, both ways, and a list or an effect never fits.
    #[test]
    fn the_kind_is_the_tools() {
        assert_eq!(
            shape(&availability(), &targets(), &events(vec![]), &[]),
            Err(Misfit::Kind)
        );
        assert_eq!(
            shape(&read(&["time"]), &targets(), &busy(&[]), &[]),
            Err(Misfit::Kind)
        );
        let effect: ToolResult = record(&json!({"kind": "effect", "event": null}));
        assert_eq!(
            shape(&read(&["time"]), &targets(), &effect, &[]),
            Err(Misfit::Kind)
        );
        let calendars: ToolResult = record(&json!({"kind": "calendars", "accounts": []}));
        assert_eq!(
            shape(&availability(), &targets(), &calendars, &[]),
            Err(Misfit::Kind)
        );
    }

    /// (b): every calendar the result names is a target.
    #[test]
    fn a_calendar_outside_the_targets_does_not_fit() {
        let result = busy(&[("cal-1", START, END), ("cal-3", START, END)]);
        assert_eq!(
            shape(&availability(), &targets(), &result, &[]),
            Err(Misfit::Calendar)
        );
        let result = events(vec![bare("cal-2"), bare("cal-3")]);
        let spans = [span(START_MS, END_MS), span(START_MS, END_MS)];
        assert_eq!(
            shape(&read(&["title"]), &targets(), &result, &spans),
            Err(Misfit::Calendar)
        );
    }

    /// (b): a result of exactly `MAX_READ_RESULT_BYTES` canonical bytes fits; one byte more
    /// does not.
    #[test]
    fn a_result_past_the_bound_does_not_fit() {
        // A description holds at most 8192 characters: the bytes are spread over 97 events.
        const EVENTS: usize = 97;
        const DESCRIPTION: usize = 8192;
        let sized = |extra: usize| {
            let mut left = extra;
            let views = (0..EVENTS)
                .map(|_| {
                    let take = left.min(DESCRIPTION);
                    left -= take;
                    with(bare("cal-1"), "description", json!("d".repeat(take)))
                })
                .collect();
            assert_eq!(left, 0, "the events hold the bytes");
            events(views)
        };
        let base = canonical(&serde_json::to_value(sized(0)).unwrap()).len();
        let action = read(&["description"]);
        let spans = vec![span(START_MS, END_MS); EVENTS];
        let at_bound = sized(MAX_READ_RESULT_BYTES - base);
        let content = shape(&action, &targets(), &at_bound, &spans).unwrap();
        assert_eq!(content.len(), MAX_READ_RESULT_BYTES);
        let past = sized(MAX_READ_RESULT_BYTES - base + 1);
        assert_eq!(
            shape(&action, &targets(), &past, &spans),
            Err(Misfit::TooLarge)
        );
    }

    /// (c): a member is shown only when the fields name it; `time` names the time and the
    /// occurrence. The content members are read from a fully filled view as it serializes, less
    /// the four members every view has, so a member added to the contract fails this test.
    #[test]
    fn a_member_the_fields_do_not_name_does_not_fit() {
        let members = [
            ("title", json!("Lunch"), "title"),
            ("location", json!("Cafe"), "location"),
            ("description", json!("Notes"), "description"),
            (
                "attendees",
                json!([{"email": "a@example.com", "response": "accepted"}]),
                "attendees",
            ),
            ("organizer", json!("o@example.com"), "organizer"),
            ("own_response", json!("accepted"), "own_response"),
            (
                "time",
                timed("2026-11-20T10:00:00+00:00", "2026-11-20T11:00:00+00:00"),
                "time",
            ),
            (
                "occurrence",
                json!({"instance_id": "event-1_20261120", "original_start_time":
                       {"date_time": "2026-11-20T10:00:00+00:00", "zone": "Etc/UTC"}}),
                "time",
            ),
        ];
        let filled = members
            .iter()
            .fold(bare("cal-1"), |event, (member, value, _)| {
                with(event, member, value.clone())
            });
        let filled = serde_json::to_value(record::<EventView>(&filled)).unwrap();
        let always = ["event_id", "revision", "calendar_id", "fabric_created"];
        let content: std::collections::BTreeSet<&str> = filled
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .filter(|key| !always.contains(key))
            .collect();
        let table: std::collections::BTreeSet<&str> =
            members.iter().map(|(member, _, _)| *member).collect();
        assert_eq!(content, table, "the table names every content member");
        let span = || span(START_MS + 10 * HOUR, START_MS + 11 * HOUR);
        for (member, value, field) in members {
            let event = with(bare("cal-1"), member, value.clone());
            let other = if field == "title" {
                "location"
            } else {
                "title"
            };
            let result = events(vec![event.clone()]);
            assert_eq!(
                shape(&read(&[other]), &targets(), &result, &[span()]),
                Err(Misfit::Field),
                "{member} shown without {field}"
            );
            // A granted time is shown: an occurrence comes with its time.
            let event = if member == "occurrence" {
                with(
                    event,
                    "time",
                    timed("2026-11-20T10:00:00+00:00", "2026-11-20T11:00:00+00:00"),
                )
            } else {
                event
            };
            let result = events(vec![event]);
            assert!(
                shape(&read(&[field]), &targets(), &result, &[span()]).is_ok(),
                "{member} shown with {field}"
            );
        }
    }

    /// (d): a busy interval lies inside the window, its ends included.
    #[test]
    fn a_busy_interval_outside_the_window_does_not_fit() {
        let fits = |start: &str, end: &str| {
            shape(
                &availability(),
                &targets(),
                &busy(&[("cal-1", start, end)]),
                &[],
            )
        };
        assert!(fits(START, END).is_ok());
        assert!(fits("2026-11-20T09:00:00.000Z", "2026-11-20T10:00:00.000Z").is_ok());
        assert_eq!(
            fits("2026-11-19T23:59:59.999Z", "2026-11-20T10:00:00.000Z"),
            Err(Misfit::Busy)
        );
        assert_eq!(
            fits("2026-11-20T23:00:00.000Z", "2026-11-21T00:00:00.001Z"),
            Err(Misfit::Busy)
        );
    }

    /// (d): an event overlaps the window, half-open: a span that ends at the window's start, or
    /// starts at its end, does not.
    #[test]
    fn an_event_that_does_not_overlap_does_not_fit() {
        assert!(one(&["title"], span(START_MS - HOUR, START_MS + 1)).is_ok());
        assert!(one(&["title"], span(END_MS - 1, END_MS + HOUR)).is_ok());
        assert!(one(&["title"], span(START_MS - HOUR, END_MS + HOUR)).is_ok());
        assert_eq!(
            one(&["title"], span(START_MS - HOUR, START_MS)),
            Err(Misfit::Outside)
        );
        assert_eq!(
            one(&["title"], span(END_MS, END_MS + HOUR)),
            Err(Misfit::Outside)
        );
    }

    /// (d): one span for each event, and none for availability.
    #[test]
    fn the_spans_are_one_for_each_event() {
        let result = events(vec![bare("cal-1"), bare("cal-2")]);
        let one_span = [span(START_MS, END_MS)];
        assert_eq!(
            shape(&read(&["title"]), &targets(), &result, &one_span),
            Err(Misfit::SpanCount)
        );
        let three = vec![span(START_MS, END_MS); 3];
        assert_eq!(
            shape(&read(&["title"]), &targets(), &result, &three),
            Err(Misfit::SpanCount)
        );
        assert_eq!(
            shape(&availability(), &targets(), &busy(&[]), &one_span),
            Err(Misfit::SpanCount)
        );
    }

    /// (d): a timed span is checked exactly: an end before its start names no interval, and an
    /// empty span at an instant inside the window overlaps it.
    #[test]
    fn a_timed_span_is_checked_exactly() {
        assert_eq!(
            one(&["title"], span(START_MS + 2 * HOUR, START_MS + HOUR)),
            Err(Misfit::Span)
        );
        assert!(one(&["title"], span(START_MS + HOUR, START_MS + HOUR)).is_ok());
        assert_eq!(
            one(&["title"], span(START_MS - 1, START_MS - 1)),
            Err(Misfit::Outside)
        );
    }

    /// (d): an all-day span is widened by `ZONE_SLACK_MS` on each side: the day just before and
    /// the day just after the window pass, two days away fail, and a span that is no day or
    /// names a date that does not exist fails.
    #[test]
    fn an_all_day_span_is_checked_with_the_zone_slack() {
        assert!(one(&["title"], day("2026-11-20", "2026-11-21")).is_ok());
        assert!(one(&["title"], day("2026-11-19", "2026-11-20")).is_ok());
        assert!(one(&["title"], day("2026-11-21", "2026-11-22")).is_ok());
        assert_eq!(
            one(&["title"], day("2026-11-18", "2026-11-19")),
            Err(Misfit::Outside)
        );
        assert_eq!(
            one(&["title"], day("2026-11-22", "2026-11-23")),
            Err(Misfit::Outside)
        );
        assert_eq!(
            one(&["title"], day("2026-11-20", "2026-11-20")),
            Err(Misfit::Span)
        );
        assert_eq!(
            one(&["title"], day("2026-02-30", "2026-03-01")),
            Err(Misfit::Span)
        );
    }

    /// The widest zones, UTC+14 (Pacific/Kiritimati) and UTC-11 (Pacific/Pago_Pago). The
    /// adapter gives an all-day event's dates in its calendar's zone, and the check reads no
    /// zone, so a window that is a local day in one of them must admit the calendar days of the
    /// other that overlap it. A timed span over the same date's UTC day misses such a window:
    /// only the slack lets the all-day event pass.
    #[test]
    fn an_all_day_span_fits_a_window_in_the_widest_zones() {
        let in_window = |start: &str, end: &str, span: ReadSpan| {
            shape(
                &read_in(&["title"], start, end),
                &targets(),
                &events(vec![bare("cal-1")]),
                &[span],
            )
        };
        let ms = |text: &str| Timestamp::new(text).unwrap().unix_millis().unwrap();

        // The 20th in UTC+14: [2026-11-19T10:00Z, 2026-11-20T10:00Z). A UTC-11 calendar's 18th
        // runs [2026-11-18T11:00Z, 2026-11-19T11:00Z) and overlaps it by an hour.
        let (start, end) = ("2026-11-19T10:00:00.000Z", "2026-11-20T10:00:00.000Z");
        assert!(in_window(start, end, day("2026-11-18", "2026-11-19")).is_ok());
        assert_eq!(
            in_window(
                start,
                end,
                span(
                    ms("2026-11-18T00:00:00.000Z"),
                    ms("2026-11-19T00:00:00.000Z")
                )
            ),
            Err(Misfit::Outside)
        );
        // A UTC+14 calendar's 20th is the window itself.
        assert!(in_window(start, end, day("2026-11-20", "2026-11-21")).is_ok());
        // The 17th and the 21st overlap it in no zone.
        assert_eq!(
            in_window(start, end, day("2026-11-17", "2026-11-18")),
            Err(Misfit::Outside)
        );
        assert_eq!(
            in_window(start, end, day("2026-11-21", "2026-11-22")),
            Err(Misfit::Outside)
        );

        // The 20th in UTC-11: [2026-11-20T11:00Z, 2026-11-21T11:00Z). A UTC+14 calendar's 22nd
        // runs [2026-11-21T10:00Z, 2026-11-22T10:00Z) and overlaps it by an hour.
        let (start, end) = ("2026-11-20T11:00:00.000Z", "2026-11-21T11:00:00.000Z");
        assert!(in_window(start, end, day("2026-11-22", "2026-11-23")).is_ok());
        assert_eq!(
            in_window(
                start,
                end,
                span(
                    ms("2026-11-22T00:00:00.000Z"),
                    ms("2026-11-23T00:00:00.000Z")
                )
            ),
            Err(Misfit::Outside)
        );
        // A UTC-11 calendar's 20th is the window itself.
        assert!(in_window(start, end, day("2026-11-20", "2026-11-21")).is_ok());
        // The 18th and the 23rd overlap it in no zone.
        assert_eq!(
            in_window(start, end, day("2026-11-18", "2026-11-19")),
            Err(Misfit::Outside)
        );
        assert_eq!(
            in_window(start, end, day("2026-11-23", "2026-11-24")),
            Err(Misfit::Outside)
        );

        // The widened bounds are exact at both ends: 14 h before a day's first instant in UTC
        // and 14 h after its last.
        assert_eq!(
            span_interval(&day("2026-11-19", "2026-11-20")),
            Some((START_MS - 24 * HOUR - 14 * HOUR, START_MS + 14 * HOUR))
        );
        assert_eq!(
            span_interval(&day("2026-11-21", "2026-11-22")),
            Some((END_MS - 14 * HOUR, END_MS + 24 * HOUR + 14 * HOUR))
        );
    }

    /// (d): when the action grants `time`, an event's time is its span: a timed view's
    /// instants, with any offset, equal the span's; an all-day view's dates equal the span's;
    /// a view of the other kind, or with no time, does not fit.
    #[test]
    fn a_views_time_is_its_span_when_time_is_granted() {
        let at = |time: Value, span: ReadSpan| {
            let result = events(vec![with(bare("cal-1"), "time", time)]);
            shape(&read(&["time"]), &targets(), &result, &[span])
        };
        let ten = START_MS + 10 * HOUR;
        let eleven = START_MS + 11 * HOUR;
        assert!(
            at(
                timed("2026-11-20T10:00:00+00:00", "2026-11-20T11:00:00+00:00"),
                span(ten, eleven)
            )
            .is_ok()
        );
        assert!(
            at(
                timed("2026-11-20T12:00:00+02:00", "2026-11-20T13:00:00+02:00"),
                span(ten, eleven)
            )
            .is_ok()
        );
        assert_eq!(
            at(
                timed("2026-11-20T10:00:00+00:00", "2026-11-20T11:30:00+00:00"),
                span(ten, eleven)
            ),
            Err(Misfit::Time)
        );
        assert!(
            at(
                all_day("2026-11-20", "2026-11-21"),
                day("2026-11-20", "2026-11-21")
            )
            .is_ok()
        );
        assert_eq!(
            at(
                all_day("2026-11-20", "2026-11-22"),
                day("2026-11-20", "2026-11-21")
            ),
            Err(Misfit::Time)
        );
        assert_eq!(
            at(all_day("2026-11-20", "2026-11-21"), span(ten, eleven)),
            Err(Misfit::Time)
        );
        let result = events(vec![bare("cal-1")]);
        assert_eq!(
            shape(&read(&["time"]), &targets(), &result, &[span(ten, eleven)]),
            Err(Misfit::Time)
        );
        // Without `time` the span alone is checked.
        assert!(one(&["title"], span(ten, eleven)).is_ok());
    }

    /// (d): a recurring occurrence is checked by its own start and end, never by its original
    /// start: an occurrence moved into the window from outside fits, one moved out of it does
    /// not.
    #[test]
    fn a_recurring_occurrence_is_checked_by_its_own_start_and_end() {
        let occurrence = |original: &str, start: &str, end: &str| {
            let event = with(
                with(
                    bare("cal-1"),
                    "occurrence",
                    json!({"instance_id": "event-1_x", "original_start_time":
                           {"date_time": original, "zone": "Etc/UTC"}}),
                ),
                "time",
                timed(start, end),
            );
            events(vec![event])
        };
        let action = read(&["time"]);
        let moved_in = occurrence(
            "2026-11-25T10:00:00+00:00",
            "2026-11-20T10:00:00+00:00",
            "2026-11-20T11:00:00+00:00",
        );
        let inside = [span(START_MS + 10 * HOUR, START_MS + 11 * HOUR)];
        assert!(shape(&action, &targets(), &moved_in, &inside).is_ok());
        let moved_out = occurrence(
            "2026-11-20T10:00:00+00:00",
            "2026-11-25T10:00:00+00:00",
            "2026-11-25T11:00:00+00:00",
        );
        let outside = [span(
            START_MS + 5 * 24 * HOUR + 10 * HOUR,
            START_MS + 5 * 24 * HOUR + 11 * HOUR,
        )];
        assert_eq!(
            shape(&action, &targets(), &moved_out, &outside),
            Err(Misfit::Outside)
        );
    }
}
