//! The practice calendar of a debug build: an in-memory calendar on the
//! synthetic account that carries out an authorized request, so a person can see one go the
//! whole way without a Google account.
//!
//! It exists only in a debug build with the synthetic agent and a configured Isabelle
//! (`Config::practice` checks these three). The synthetic agent needs the test key, which the
//! configuration checks; the scratch data directory is the host's and the harness's rule, not
//! the broker's. It acts only on a dispatch order,
//! which the core makes only after a consumed authorization resting on an accepted Isabelle
//! permit. Its state lives in memory and is never written to a file. No event title reaches
//! stderr or its `Debug` form.
//!
//! "PW" numbers, such as PW 4.3, refer to
//! `docs/plans/calendar-desktop-prover-wiring-design.md`.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use fabric_broker_core::format_timestamp;
use fabric_broker_core::ports::{
    AttemptDone, AttemptReport, CalendarTarget, DispatchOrder, Notification, ObservedEvent,
    OrderProof, Provider, ReturnedEvent,
};
use fabric_desktop_contracts::agent::{self, Action};
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::common::{
    CalendarRef, EventRef, EventTime, FailureCode, SendUpdates,
};
use fabric_desktop_contracts::scalar::{
    EventDescription, EventLocation, EventTitle, Explanation, IanaZone, Id, OffsetDateTime,
    ProviderRef, Timestamp,
};
use serde_json::json;

use crate::synthetic::{ACCOUNT_ID, CALENDAR_ID};

/// The id of the seeded event that Fabric did not create.
pub const FOREIGN_EVENT_ID: &str = "practice-foreign-1";
/// The title of the seeded event that Fabric did not create.
pub const FOREIGN_TITLE: &str = "Practice: dentist (not made by Fabric)";

/// The rejection of an order whose parts disagree.
const NOT_TOGETHER: &str = "the order does not hold together";
/// The rejection of another calendar.
const ONLY_SYNTHETIC: &str = "the practice calendar has only the synthetic calendar";
/// The rejection of a tool other than create, update and delete.
const ONLY_CHANGES: &str = "the practice calendar carries out create, update and delete only";
/// The rejection of a create whose reserved id is taken.
const ID_TAKEN: &str = "an event with this id exists";
/// The rejection of an update or delete of an event that is not there.
const NO_SUCH_EVENT: &str = "no such event";
/// The rejection of an update or delete written against another revision.
const CHANGED: &str = "the event changed";
/// The rejection of an update or delete that asks the provider to notify someone.
const NOTIFIES_NOBODY: &str =
    "the practice calendar notifies nobody; propose with send_updates none";
/// The rejection of an update whose start would not be before its end.
const START_NOT_BEFORE_END: &str = "the new start is not before the end";
/// The label of a returned event that the fault `applied_differs` reports as different.
const PRACTICE_FAULT: &str = "practice_fault";

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;

/// Faults the practice calendar injects, for in-process tests only; the shell always passes the
/// default, which injects none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Faults {
    /// How many of the next applied changes are kept but answered with no answer.
    pub lose_answers: u32,
    /// How many of the next dispatches that pass rows 5 and 5a fail with a transient failure
    /// and change nothing.
    pub transient: u32,
    /// How many of the next dispatches that reach row 6a change nothing and are answered with
    /// no answer.
    pub unknown_not_applied: u32,
    /// How many of the next applied creates and updates are kept but answered as not
    /// confirmed, with the event returned as different.
    pub applied_differs: u32,
}

/// One event of the practice calendar, as tests see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PracticeEvent {
    /// The event's id.
    pub event_id: String,
    /// Its revision, a decimal string.
    pub revision: String,
    /// True when Fabric created it.
    pub fabric_created: bool,
    /// The request that created it, if Fabric did.
    pub request_id: Option<Id>,
    /// True once deleted.
    pub deleted: bool,
}

/// One stored event. Title, times, description and location are the contract values as
/// received; times are parsed only to compare them.
#[derive(Clone)]
struct Stored {
    event_id: String,
    revision: u64,
    title: EventTitle,
    start: EventTime,
    end: EventTime,
    description: Option<EventDescription>,
    location: Option<EventLocation>,
    fabric_created: bool,
    request_id: Option<Id>,
    deleted: bool,
}

impl Stored {
    fn view(&self) -> PracticeEvent {
        PracticeEvent {
            event_id: self.event_id.clone(),
            revision: self.revision.to_string(),
            fabric_created: self.fabric_created,
            request_id: self.request_id.clone(),
            deleted: self.deleted,
        }
    }

    /// The reference an applied answer names; `None` only for an id that is not a provider
    /// reference, which the checks before a change rule out.
    fn reference(&self) -> Option<EventRef> {
        Some(EventRef {
            event_id: ProviderRef::new(self.event_id.as_str()).ok()?,
            revision: ProviderRef::new(self.revision.to_string()).ok()?,
        })
    }

    /// The event's canonical JSON: the contract's canonical form of an object with exactly the
    /// members `event_id`, `revision` (a string), `title`, `start`, `end`, `description` and
    /// `location`, the last two a string or null.
    fn canonical(&self) -> String {
        let time =
            |t: &EventTime| json!({"date_time": t.date_time.as_str(), "zone": t.zone.as_str()});
        canonical(&json!({
            "event_id": self.event_id,
            "revision": self.revision.to_string(),
            "title": self.title.as_str(),
            "start": time(&self.start),
            "end": time(&self.end),
            "description": self.description.as_ref().map(|d| d.as_str()),
            "location": self.location.as_ref().map(|l| l.as_str()),
        }))
    }
}

/// The practice calendar's state: the events in insertion order, the faults still to inject,
/// and the counters.
#[derive(Default)]
struct State {
    events: Vec<Stored>,
    faults: Faults,
    /// Calls of `dispatch`.
    dispatches: u32,
    /// Calls of every method of the provider, `dispatch` included.
    calls: u32,
}

impl std::fmt::Debug for State {
    /// Counts only: no title, no time.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("events", &self.events.len())
            .field("faults", &self.faults)
            .field("dispatches", &self.dispatches)
            .field("calls", &self.calls)
            .finish()
    }
}

impl State {
    fn find(&self, event_id: &str) -> Option<&Stored> {
        self.events.iter().find(|e| e.event_id == event_id)
    }

    fn find_mut(&mut self, event_id: &str) -> Option<&mut Stored> {
        self.events.iter_mut().find(|e| e.event_id == event_id)
    }
}

/// The practice calendar: shared state behind a mutex, cloned into the provider worker, the
/// shell's observation hook and the synthetic agent. `Debug` because `SyntheticAgent` derives
/// it and holds one.
#[derive(Clone, Debug)]
pub struct PracticeCalendar {
    /// The events, the faults and the counters.
    state: Arc<Mutex<State>>,
}

impl PracticeCalendar {
    /// Seeds the foreign event seven days after `now_ms` at 09:00 UTC.
    #[must_use]
    pub fn new(now_ms: u64, faults: Faults) -> PracticeCalendar {
        let start_ms = (now_ms / DAY_MS + 7) * DAY_MS + 9 * HOUR_MS;
        let foreign = Stored {
            event_id: FOREIGN_EVENT_ID.to_owned(),
            revision: 1,
            title: EventTitle::new(FOREIGN_TITLE).expect("a valid practice title"),
            start: utc_time(start_ms),
            end: utc_time(start_ms + HOUR_MS),
            description: None,
            location: None,
            fabric_created: false,
            request_id: None,
            deleted: false,
        };
        PracticeCalendar {
            state: Arc::new(Mutex::new(State {
                events: vec![foreign],
                faults,
                ..State::default()
            })),
        }
    }

    /// The provider that carries out dispatch orders on this calendar.
    #[must_use]
    pub fn provider(&self) -> PracticeProvider {
        PracticeProvider {
            calendar: self.clone(),
        }
    }

    /// The observed event of an update or delete of a live practice event; `None` otherwise.
    #[must_use]
    pub fn observation(&self, action: &agent::Action) -> Option<ObservedEvent> {
        let (account_id, calendar_id, event) = match action {
            Action::ProposeUpdate(a) => (&a.account_id, &a.calendar_id, &a.event),
            Action::ProposeDelete(a) => (&a.account_id, &a.calendar_id, &a.event),
            _ => return None,
        };
        if !is_synthetic(account_id, calendar_id) {
            return None;
        }
        let state = self.lock()?;
        let stored = state.find(event.event_id.as_str())?;
        if stored.deleted {
            return None;
        }
        Some(ObservedEvent {
            calendar: CalendarRef {
                account_id: account_id.clone(),
                calendar_id: calendar_id.clone(),
            },
            event_id: stored.event_id.clone(),
            revision: stored.revision.to_string(),
            fabric_created: stored.fabric_created,
            recurring: false,
            default_type: true,
            timed: true,
            invitation: false,
            attendees: Vec::new(),
            occurrence_start_ms: None,
        })
    }

    /// The event with `event_id`, deleted or not.
    #[must_use]
    pub fn event(&self, event_id: &str) -> Option<PracticeEvent> {
        self.lock()?.find(event_id).map(Stored::view)
    }

    /// The event the request `request_id` created.
    #[must_use]
    pub fn event_of_request(&self, request_id: &Id) -> Option<PracticeEvent> {
        self.lock()?
            .events
            .iter()
            .find(|e| e.request_id.as_ref() == Some(request_id))
            .map(Stored::view)
    }

    /// Calls of `dispatch` so far, for tests that assert zero dispatches.
    #[must_use]
    pub fn dispatches(&self) -> u32 {
        self.lock().map_or(0, |state| state.dispatches)
    }

    /// Calls of every method of the provider so far, `dispatch` included.
    #[must_use]
    pub fn calls(&self) -> u32 {
        self.lock().map_or(0, |state| state.calls)
    }

    /// The state, or `None` when a holder panicked.
    fn lock(&self) -> Option<MutexGuard<'_, State>> {
        self.state.lock().ok()
    }

    /// The report of one order started before `until`; the rows below are the rows of the
    /// design's table (E.1.4, PW 4.3). `deadline_ms` is not read: the bound is `until`.
    fn carry_out(&self, order: &DispatchOrder, until: Instant) -> AttemptReport {
        let Some(mut state) = self.lock() else {
            return AttemptReport::NoAnswer;
        };
        state.dispatches = state.dispatches.saturating_add(1);
        state.calls = state.calls.saturating_add(1);
        // Row C1: nothing is started past `until`.
        if Instant::now() >= until {
            return AttemptReport::Transient {
                retry_after_ms: None,
            };
        }
        // Row C2.
        if !holds_together(order) {
            return rejected(FailureCode::ProviderRejected, NOT_TOGETHER);
        }
        // Row C3.
        if !is_practice_target(&order.target) {
            return rejected(FailureCode::ProviderRejected, ONLY_SYNTHETIC);
        }
        // Row 5.
        if !matches!(
            order.action,
            Action::ProposeCreate(_) | Action::ProposeUpdate(_) | Action::ProposeDelete(_)
        ) {
            return rejected(FailureCode::ProviderRejected, ONLY_CHANGES);
        }
        // Row 5a: the practice calendar notifies nobody.
        if !notifies_nobody(&order.action) {
            return rejected(FailureCode::ProviderRejected, NOTIFIES_NOBODY);
        }
        // Row 6.
        if state.faults.transient > 0 {
            state.faults.transient -= 1;
            return AttemptReport::Transient {
                retry_after_ms: None,
            };
        }
        // Row 6a.
        if state.faults.unknown_not_applied > 0 {
            state.faults.unknown_not_applied -= 1;
            return AttemptReport::NoAnswer;
        }
        // Row 7.
        let stored = match change(&mut state, order) {
            Ok(stored) => stored,
            Err(report) => return report,
        };
        let is_delete = matches!(order.action, Action::ProposeDelete(_));
        let event = if is_delete {
            None
        } else {
            // The checks before a change make every reference valid. The change is made, so a
            // reference that does not build leaves the outcome unknown to the caller.
            let Some(reference) = stored.reference() else {
                return AttemptReport::NoAnswer;
            };
            Some(reference)
        };
        // Row 8.
        if state.faults.lose_answers > 0 {
            state.faults.lose_answers -= 1;
            return AttemptReport::NoAnswer;
        }
        // Row 8a: a create or an update only.
        if !is_delete && state.faults.applied_differs > 0 {
            state.faults.applied_differs -= 1;
            return AttemptReport::Applied {
                event,
                confirmed: false,
                notification: Notification::NotRequested,
                returned: Some(ReturnedEvent {
                    raw: stored.canonical().into_bytes(),
                    differs: vec![PRACTICE_FAULT],
                }),
            };
        }
        // Row 9: a delete names no event.
        applied(event)
    }
}

/// True unless the action is an update or a delete that asks the provider to notify someone.
fn notifies_nobody(action: &Action) -> bool {
    match action {
        Action::ProposeUpdate(a) => a.send_updates == SendUpdates::None,
        Action::ProposeDelete(a) => a.send_updates == SendUpdates::None,
        _ => true,
    }
}

/// Makes the change of a create, update or delete and gives the event as it is after it, or
/// the rejection.
fn change(state: &mut State, order: &DispatchOrder) -> Result<Stored, AttemptReport> {
    let stored = match &order.action {
        Action::ProposeCreate(a) => {
            // `holds_together` checked that a create carries a valid reserved id.
            let Some(event_id) = order.provider_event_id.as_deref() else {
                return Err(rejected(FailureCode::ProviderRejected, NOT_TOGETHER));
            };
            if state.find(event_id).is_some() {
                return Err(rejected(FailureCode::ProviderRejected, ID_TAKEN));
            }
            state.events.push(Stored {
                event_id: event_id.to_owned(),
                revision: 1,
                title: a.event.title.clone(),
                start: a.event.start.clone(),
                end: a.event.end.clone(),
                description: a.event.description.clone(),
                location: a.event.location.clone(),
                fabric_created: true,
                request_id: Some(order.request_id.clone()),
                deleted: false,
            });
            state.events.last().cloned()
        }
        Action::ProposeUpdate(a) => {
            let stored = live(state, &a.event)?;
            // A start or an end the update leaves out is the event's own.
            let start = a.changes.start.as_ref().unwrap_or(&stored.start);
            let end = a.changes.end.as_ref().unwrap_or(&stored.end);
            if !matches!((time_ms(start), time_ms(end)), (Some(s), Some(e)) if s < e) {
                return Err(rejected(
                    FailureCode::InvalidArguments,
                    START_NOT_BEFORE_END,
                ));
            }
            if let Some(title) = &a.changes.title {
                stored.title = title.clone();
            }
            if let Some(start) = &a.changes.start {
                stored.start = start.clone();
            }
            if let Some(end) = &a.changes.end {
                stored.end = end.clone();
            }
            if let Some(description) = &a.changes.description {
                stored.description = Some(description.clone());
            }
            if let Some(location) = &a.changes.location {
                stored.location = Some(location.clone());
            }
            stored.revision += 1;
            Some(stored.clone())
        }
        Action::ProposeDelete(a) => {
            let stored = live(state, &a.event)?;
            stored.deleted = true;
            stored.revision += 1;
            Some(stored.clone())
        }
        _ => None,
    };
    stored.ok_or_else(|| rejected(FailureCode::ProviderRejected, ONLY_CHANGES))
}

/// UTC milliseconds of a stored event time, `YYYY-MM-DDTHH:MM:SS±HH:MM`; `None` when the time
/// does not parse, such as a day that its month does not have.
fn time_ms(time: &EventTime) -> Option<i64> {
    let text = time.date_time.as_str();
    let local = Timestamp::new(format!("{}.000Z", text.get(..19)?)).ok()?;
    let offset = text.get(19..)?;
    let sign = match offset.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hours: i64 = offset.get(1..3)?.parse().ok()?;
    let minutes: i64 = offset.get(4..6)?.parse().ok()?;
    Some(local.unix_millis()? - sign * (hours * 60 + minutes) * 60_000)
}

/// The live event an update or delete names, at the revision it was written against.
fn live<'s>(state: &'s mut State, event: &EventRef) -> Result<&'s mut Stored, AttemptReport> {
    let Some(stored) = state
        .find_mut(event.event_id.as_str())
        .filter(|s| !s.deleted)
    else {
        return Err(rejected(FailureCode::RevisionConflict, NO_SUCH_EVENT));
    };
    if stored.revision.to_string() != event.revision.as_str() {
        return Err(rejected(FailureCode::RevisionConflict, CHANGED));
    }
    Ok(stored)
}

/// Whether the order holds together: its proof is an agent's authorization, consumed, that
/// names this request and this action; the order's target names the action's calendar; and a
/// create carries a reserved id that is a provider reference.
fn holds_together(order: &DispatchOrder) -> bool {
    let OrderProof::Agent(authorization) = &order.proof else {
        return false;
    };
    if authorization.request_id != order.request_id
        || authorization.action_digest != order.action.digest()
        || authorization.consumed_at.is_none()
    {
        return false;
    }
    let target = match &order.action {
        Action::ProposeCreate(a) => Some((&a.account_id, &a.calendar_id)),
        Action::ProposeUpdate(a) => Some((&a.account_id, &a.calendar_id)),
        Action::ProposeInvitation(a) => Some((&a.account_id, &a.calendar_id)),
        Action::ProposeResponse(a) => Some((&a.account_id, &a.calendar_id)),
        Action::ProposeDelete(a) => Some((&a.account_id, &a.calendar_id)),
        _ => None,
    };
    if target.is_some_and(|(account, calendar)| {
        *account != order.target.calendar.account_id
            || *calendar != order.target.calendar.calendar_id
    }) {
        return false;
    }
    match &order.action {
        Action::ProposeCreate(_) => order
            .provider_event_id
            .as_deref()
            .is_some_and(ProviderRef::is_valid),
        _ => true,
    }
}

/// True for the synthetic account's one calendar.
fn is_synthetic(account_id: &Id, calendar_id: &Id) -> bool {
    account_id.as_str() == ACCOUNT_ID && calendar_id.as_str() == CALENDAR_ID
}

/// True for the practice calendar's one target: the synthetic account's one calendar, which
/// the provider names by the same id.
fn is_practice_target(target: &CalendarTarget) -> bool {
    is_synthetic(&target.calendar.account_id, &target.calendar.calendar_id)
        && target.provider_calendar_id == CALENDAR_ID
}

/// An applied answer: confirmed, with no notice asked and no event returned.
fn applied(event: Option<EventRef>) -> AttemptReport {
    AttemptReport::Applied {
        event,
        confirmed: true,
        notification: Notification::NotRequested,
        returned: None,
    }
}

fn rejected(code: FailureCode, text: &'static str) -> AttemptReport {
    AttemptReport::Rejected {
        code,
        explanation: Explanation::new(text).expect("a valid fixed explanation"),
    }
}

/// An event time at `ms` in UTC: `YYYY-MM-DDTHH:MM:SS+00:00`, zone `Etc/UTC`.
fn utc_time(ms: u64) -> EventTime {
    let text = format_timestamp(ms);
    EventTime {
        date_time: OffsetDateTime::new(format!("{}+00:00", &text.as_str()[..19]))
            .expect("a valid practice time"),
        zone: IanaZone::new("Etc/UTC").expect("a valid zone"),
    }
}

/// The provider of the practice calendar; runs on the provider worker.
pub struct PracticeProvider {
    /// The calendar it changes.
    calendar: PracticeCalendar,
}

impl Provider for PracticeProvider {
    /// The first check of the order that fails decides; every call counts.
    fn dispatch(&mut self, order: &DispatchOrder, until: Instant) -> AttemptDone {
        let report = self.calendar.carry_out(order, until);
        AttemptDone {
            order_id: order.order_id,
            request_id: order.request_id.clone(),
            effect_id: order.effect_id.clone(),
            attempt: order.attempt,
            report,
            finished_at_ms: crate::shell::now_ms(),
            account_signal: None,
        }
    }
}

/// Orders for the unit tests of this module and of the synthetic agent.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use fabric_desktop_contracts::decode_record;
    use fabric_desktop_contracts::owner::Authorization;
    use serde_json::json;

    /// The reserved id of every create these orders carry: 26 base32hex digits.
    pub(crate) const RESERVED: &str = "0123456789abcdefghijklmnop";

    pub(crate) fn id(text: &str) -> Id {
        Id::new(text).expect("a valid test id")
    }

    pub(crate) fn authorization(request: &str, action: &Action, consumed: bool) -> Authorization {
        let bytes = serde_json::to_vec(&json!({
            "profile": "fabric-broker-authorization/1",
            "authorization_id": "authorization-1",
            "request_id": request,
            "agent_id": "synthetic-agent",
            "action_digest": action.digest(),
            "proof_id": "proof-1",
            "grant_id": "grant-1",
            "issued_at": "2026-11-20T10:00:00.000Z",
            "expires_at": "2026-11-20T10:01:00.000Z",
            "lifetime_seconds": 60,
            "consumed_at": consumed.then_some("2026-11-20T10:00:01.000Z")
        }))
        .expect("a JSON value serializes");
        decode_record(&bytes).expect("a valid test authorization")
    }

    /// The practice calendar's target, as the core resolves it.
    pub(crate) fn target() -> CalendarTarget {
        CalendarTarget {
            calendar: CalendarRef {
                account_id: id(ACCOUNT_ID),
                calendar_id: id(CALENDAR_ID),
            },
            provider_calendar_id: CALENDAR_ID.to_owned(),
            time_zone: IanaZone::new("Etc/UTC").expect("a valid zone"),
            is_primary: true,
        }
    }

    /// A consistent order for `action` from request `request`, effect `effect`.
    pub(crate) fn order(request: &str, effect: &str, action: Action) -> DispatchOrder {
        let provider_event_id =
            matches!(action, Action::ProposeCreate(_)).then(|| RESERVED.to_owned());
        DispatchOrder {
            order_id: 1,
            request_id: id(request),
            effect_id: id(effect),
            attempt: 1,
            proof: OrderProof::Agent(authorization(request, &action, true)),
            action,
            target: target(),
            provider_event_id,
            deadline_ms: u64::MAX,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{RESERVED, authorization, id, order};
    use super::*;
    use serde_json::{Value, json};
    use std::time::Duration;

    const NOW_MS: u64 = 1_795_190_400_123;

    fn action(tool: &str, arguments: Value) -> Action {
        serde_json::from_value(json!({"tool": tool, "arguments": arguments}))
            .expect("a valid test action")
    }

    fn time(text: &str) -> Value {
        json!({"date_time": text, "zone": "Etc/UTC"})
    }

    fn create_on(account: &str, calendar: &str) -> Action {
        action(
            "fabric_calendar_propose_create",
            json!({
                "account_id": account,
                "calendar_id": calendar,
                "event": {
                    "title": "Practice test block",
                    "start": time("2026-11-27T16:00:00+00:00"),
                    "end": time("2026-11-27T17:00:00+00:00"),
                    "description": null,
                    "location": null
                },
                "task": "test"
            }),
        )
    }

    fn create() -> Action {
        create_on(ACCOUNT_ID, CALENDAR_ID)
    }

    fn update(event_id: &str, revision: &str) -> Action {
        update_with(
            event_id,
            revision,
            json!({
                "title": null,
                "start": time("2026-11-27T16:30:00+00:00"),
                "end": time("2026-11-27T17:30:00+00:00"),
                "description": null,
                "location": null
            }),
            "none",
        )
    }

    fn update_with(event_id: &str, revision: &str, changes: Value, send_updates: &str) -> Action {
        action(
            "fabric_calendar_propose_update",
            json!({
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {"event_id": event_id, "revision": revision},
                "changes": changes,
                "send_updates": send_updates,
                "task": "test"
            }),
        )
    }

    fn delete(event_id: &str, revision: &str) -> Action {
        delete_with(event_id, revision, "none")
    }

    fn delete_with(event_id: &str, revision: &str, send_updates: &str) -> Action {
        action(
            "fabric_calendar_propose_delete",
            json!({
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {"event_id": event_id, "revision": revision},
                "send_updates": send_updates,
                "task": "test"
            }),
        )
    }

    fn calendar() -> PracticeCalendar {
        PracticeCalendar::new(NOW_MS, Faults::default())
    }

    fn with_faults(faults: Faults) -> PracticeCalendar {
        PracticeCalendar::new(NOW_MS, faults)
    }

    fn applied(event_id: &str, revision: &str) -> AttemptReport {
        AttemptReport::Applied {
            event: Some(EventRef {
                event_id: ProviderRef::new(event_id).expect("a valid reference"),
                revision: ProviderRef::new(revision).expect("a valid reference"),
            }),
            confirmed: true,
            notification: Notification::NotRequested,
            returned: None,
        }
    }

    /// The answer of an applied delete: confirmed, and no event.
    fn deleted() -> AttemptReport {
        AttemptReport::Applied {
            event: None,
            confirmed: true,
            notification: Notification::NotRequested,
            returned: None,
        }
    }

    /// The stored event's canonical JSON.
    fn canonical_of(calendar: &PracticeCalendar, event_id: &str) -> String {
        calendar
            .lock()
            .expect("not poisoned")
            .find(event_id)
            .expect("there")
            .canonical()
    }

    /// A bound in time: a minute from now.
    fn in_time() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    fn rejection(code: FailureCode, text: &str) -> AttemptReport {
        AttemptReport::Rejected {
            code,
            explanation: Explanation::new(text).expect("a valid explanation"),
        }
    }

    fn dispatch(calendar: &PracticeCalendar, order: &DispatchOrder) -> AttemptReport {
        calendar.provider().dispatch(order, in_time()).report
    }

    /// A calendar holding the event of request `request-a`, created by effect `effect-a`.
    fn with_created() -> PracticeCalendar {
        let calendar = calendar();
        let report = dispatch(&calendar, &order("request-a", "effect-a", create()));
        assert_eq!(report, applied(RESERVED, "1"));
        calendar
    }

    #[test]
    fn the_seed_holds_one_foreign_event_a_week_ahead_at_nine_utc() {
        let calendar = calendar();
        let foreign = calendar.event(FOREIGN_EVENT_ID).expect("seeded");
        assert_eq!(foreign.revision, "1");
        assert!(!foreign.fabric_created);
        assert_eq!(foreign.request_id, None);
        assert!(!foreign.deleted);
        let state = calendar.lock().expect("not poisoned");
        assert_eq!(state.events.len(), 1);
        assert_eq!(
            state.events[0].start.date_time.as_str(),
            "2026-11-27T09:00:00+00:00"
        );
        assert_eq!(
            state.events[0].end.date_time.as_str(),
            "2026-11-27T10:00:00+00:00"
        );
        assert_eq!(state.events[0].title.as_str(), FOREIGN_TITLE);
    }

    #[test]
    fn the_debug_form_names_no_title() {
        let text = format!("{:?}", with_created());
        assert!(!text.contains(FOREIGN_TITLE), "{text}");
        assert!(!text.contains("Practice test block"), "{text}");
        assert!(!text.contains("2026-11-27"), "{text}");
    }

    #[test]
    fn create_uses_the_reserved_id_at_revision_1() {
        let calendar = with_created();
        let event = calendar.event(RESERVED).expect("created");
        assert_eq!(
            event,
            PracticeEvent {
                event_id: RESERVED.to_owned(),
                revision: "1".to_owned(),
                fabric_created: true,
                request_id: Some(id("request-a")),
                deleted: false,
            }
        );
        assert_eq!(calendar.event_of_request(&id("request-a")), Some(event));
        assert_eq!(calendar.event_of_request(&id("request-b")), None);
        // A second create with the same reserved id under another effect is refused.
        let report = dispatch(&calendar, &order("request-b", "effect-b", create()));
        assert_eq!(report, rejection(FailureCode::ProviderRejected, ID_TAKEN));
        assert_eq!(calendar.dispatches(), 2);
    }

    /// E.1.4, D.12: no row answers a resend of an applied effect by itself; it meets row 7 and
    /// is refused, as at Google, and changes nothing.
    #[test]
    fn a_resend_of_an_applied_effect_is_refused_by_row_7() {
        let calendar = with_created();
        let mut retry = order("request-a", "effect-a", create());
        retry.attempt = 2;
        let done = calendar.provider().dispatch(&retry, in_time());
        assert_eq!(done.attempt, 2);
        assert_eq!(
            done.report,
            rejection(FailureCode::ProviderRejected, ID_TAKEN)
        );
        assert_eq!(calendar.lock().expect("not poisoned").events.len(), 2);

        let update = order("request-c", "effect-c", update(RESERVED, "1"));
        assert_eq!(dispatch(&calendar, &update), applied(RESERVED, "2"));
        assert_eq!(
            dispatch(&calendar, &update),
            rejection(FailureCode::RevisionConflict, CHANGED)
        );
        assert_eq!(calendar.event(RESERVED).expect("there").revision, "2");
        assert_eq!(calendar.dispatches(), 4);
    }

    #[test]
    fn update_needs_the_current_revision() {
        let calendar = with_created();
        let stale = order("request-c", "effect-c", update(RESERVED, "2"));
        assert_eq!(
            dispatch(&calendar, &stale),
            rejection(FailureCode::RevisionConflict, CHANGED)
        );
        assert_eq!(calendar.event(RESERVED).expect("there").revision, "1");

        let missing = order("request-d", "effect-d", update("no-such-event", "1"));
        assert_eq!(
            dispatch(&calendar, &missing),
            rejection(FailureCode::RevisionConflict, NO_SUCH_EVENT)
        );

        let current = order("request-e", "effect-e", update(RESERVED, "1"));
        assert_eq!(dispatch(&calendar, &current), applied(RESERVED, "2"));
        let state = calendar.lock().expect("not poisoned");
        let stored = state.find(RESERVED).expect("there");
        assert_eq!(stored.start.date_time.as_str(), "2026-11-27T16:30:00+00:00");
        assert_eq!(stored.end.date_time.as_str(), "2026-11-27T17:30:00+00:00");
        assert_eq!(stored.title.as_str(), "Practice test block");
    }

    #[test]
    fn delete_leaves_a_tombstone() {
        let calendar = with_created();
        let first = order("request-d", "effect-d", delete(RESERVED, "1"));
        assert_eq!(dispatch(&calendar, &first), deleted());
        let event = calendar.event(RESERVED).expect("kept as a tombstone");
        assert!(event.deleted);
        assert_eq!(event.revision, "2");
        assert_eq!(calendar.event_of_request(&id("request-a")), Some(event));

        let again = order("request-e", "effect-e", delete(RESERVED, "2"));
        assert_eq!(
            dispatch(&calendar, &again),
            rejection(FailureCode::RevisionConflict, NO_SUCH_EVENT)
        );
        let update = order("request-f", "effect-f", update(RESERVED, "2"));
        assert_eq!(
            dispatch(&calendar, &update),
            rejection(FailureCode::RevisionConflict, NO_SUCH_EVENT)
        );
        // The tombstone keeps its id taken.
        let create = order("request-g", "effect-g", create());
        assert_eq!(
            dispatch(&calendar, &create),
            rejection(FailureCode::ProviderRejected, ID_TAKEN)
        );
    }

    #[test]
    fn other_calendars_and_other_tools_are_rejected() {
        let calendar = calendar();
        let mut other = order("request-a", "effect-a", create_on(ACCOUNT_ID, "other"));
        other.target.calendar.calendar_id = id("other");
        assert_eq!(
            dispatch(&calendar, &other),
            rejection(FailureCode::ProviderRejected, ONLY_SYNTHETIC)
        );
        let mut account = order("request-b", "effect-b", create_on("other", CALENDAR_ID));
        account.target.calendar.account_id = id("other");
        assert_eq!(
            dispatch(&calendar, &account),
            rejection(FailureCode::ProviderRejected, ONLY_SYNTHETIC)
        );
        // Row C3 reads Google's id of the calendar too.
        let mut provider_id = order("request-b", "effect-b", create());
        provider_id.target.provider_calendar_id = "other".to_owned();
        assert_eq!(
            dispatch(&calendar, &provider_id),
            rejection(FailureCode::ProviderRejected, ONLY_SYNTHETIC)
        );

        let invitation = action(
            "fabric_calendar_propose_invitation",
            json!({
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {"event_id": FOREIGN_EVENT_ID, "revision": "1"},
                "attendees": ["someone@example.com"],
                "send_updates": "none",
                "task": "test"
            }),
        );
        let list = action("fabric_calendar_list", json!({}));
        for tool in [invitation, list] {
            assert_eq!(
                dispatch(&calendar, &order("request-c", "effect-c", tool)),
                rejection(FailureCode::ProviderRejected, ONLY_CHANGES)
            );
        }
        assert_eq!(calendar.lock().expect("not poisoned").events.len(), 1);
        assert_eq!(
            calendar.event(FOREIGN_EVENT_ID).expect("there").revision,
            "1"
        );
    }

    #[test]
    fn an_order_that_does_not_hold_together_is_rejected() {
        let calendar = calendar();
        let not_together = rejection(FailureCode::ProviderRejected, NOT_TOGETHER);

        let mut unconsumed = order("request-a", "effect-a", create());
        unconsumed.proof = OrderProof::Agent(authorization("request-a", &create(), false));
        let mut other_request = order("request-a", "effect-a", create());
        other_request.proof = OrderProof::Agent(authorization("request-b", &create(), true));
        let mut other_action = order("request-a", "effect-a", create());
        other_action.proof = OrderProof::Agent(authorization(
            "request-a",
            &delete(FOREIGN_EVENT_ID, "1"),
            true,
        ));
        let mut other_calendar = order("request-a", "effect-a", create());
        other_calendar.target.calendar.calendar_id = id("other");
        // A system proof does not permit a dispatch.
        let mut system = order("request-a", "effect-a", create());
        system.proof = OrderProof::System {
            proof_id: id("proof-1"),
            action_digest: create().digest(),
        };
        let mut no_reserved_id = order("request-a", "effect-a", create());
        no_reserved_id.provider_event_id = None;
        let mut bad_reserved_id = order("request-a", "effect-a", create());
        bad_reserved_id.provider_event_id = Some("has space".to_owned());

        for order in [
            unconsumed,
            other_request,
            other_action,
            other_calendar,
            system,
            no_reserved_id,
            bad_reserved_id,
        ] {
            assert_eq!(dispatch(&calendar, &order), not_together);
        }
        assert_eq!(calendar.lock().expect("not poisoned").events.len(), 1);
        assert_eq!(calendar.dispatches(), 7);
    }

    /// o02, row C1: the bound is `until`, never `deadline_ms`. A passed `until` answers
    /// `Transient` and changes nothing although `deadline_ms` is far ahead; an `until` in time
    /// carries the order out although `deadline_ms` has passed.
    #[test]
    fn past_until_is_transient_and_no_change_whatever_the_deadline() {
        let calendar = calendar();
        let transient = AttemptReport::Transient {
            retry_after_ms: None,
        };
        let late = order("request-a", "effect-a", create());
        assert_eq!(late.deadline_ms, u64::MAX);
        let done = calendar.provider().dispatch(&late, Instant::now());
        assert_eq!(done.report, transient);
        assert_eq!(calendar.event(RESERVED), None);
        assert_eq!(calendar.dispatches(), 1);

        let late_delete = order("request-b", "effect-b", delete(FOREIGN_EVENT_ID, "1"));
        let done = calendar.provider().dispatch(&late_delete, Instant::now());
        assert_eq!(done.report, transient);
        let foreign = calendar.event(FOREIGN_EVENT_ID).expect("there");
        assert!(!foreign.deleted);
        assert_eq!(foreign.revision, "1");

        let mut past_deadline = order("request-c", "effect-c", create());
        past_deadline.deadline_ms = 0;
        assert_eq!(dispatch(&calendar, &past_deadline), applied(RESERVED, "1"));
        assert_eq!(calendar.dispatches(), 3);
    }

    /// The answer carries the order's id and the attempt back, and no account signal.
    #[test]
    fn the_answer_copies_the_order_id_and_carries_no_account_signal() {
        let calendar = calendar();
        let mut create = order("request-a", "effect-a", create());
        create.order_id = 7;
        let done = calendar.provider().dispatch(&create, in_time());
        assert_eq!(done.order_id, 7);
        assert_eq!(done.request_id, id("request-a"));
        assert_eq!(done.effect_id, id("effect-a"));
        assert_eq!(done.attempt, 1);
        assert_eq!(done.report, applied(RESERVED, "1"));
        assert_eq!(done.account_signal, None);
    }

    #[test]
    fn a_lost_answer_applies_and_answers_no_answer() {
        let calendar = with_faults(Faults {
            lose_answers: 1,
            ..Faults::default()
        });
        let create = order("request-a", "effect-a", create());
        assert_eq!(dispatch(&calendar, &create), AttemptReport::NoAnswer);
        assert_eq!(calendar.event(RESERVED).expect("applied").revision, "1");
        // The fault is spent, and a resend meets row 7: the effect is not applied twice.
        assert_eq!(
            dispatch(&calendar, &create),
            rejection(FailureCode::ProviderRejected, ID_TAKEN)
        );
        assert_eq!(calendar.lock().expect("not poisoned").events.len(), 2);
    }

    #[test]
    fn transient_changes_nothing() {
        let calendar = with_faults(Faults {
            transient: 2,
            ..Faults::default()
        });
        let delete = order("request-a", "effect-a", delete(FOREIGN_EVENT_ID, "1"));
        for _ in 0..2 {
            assert_eq!(
                dispatch(&calendar, &delete),
                AttemptReport::Transient {
                    retry_after_ms: None
                }
            );
            let foreign = calendar.event(FOREIGN_EVENT_ID).expect("there");
            assert!(!foreign.deleted);
            assert_eq!(foreign.revision, "1");
        }
        assert_eq!(dispatch(&calendar, &delete), deleted());
        assert_eq!(calendar.dispatches(), 3);
    }

    #[test]
    fn the_observation_names_live_update_and_delete_targets_only() {
        let calendar = with_created();
        let observed = calendar
            .observation(&update(RESERVED, "1"))
            .expect("a live practice event");
        assert_eq!(
            observed,
            ObservedEvent {
                calendar: CalendarRef {
                    account_id: id(ACCOUNT_ID),
                    calendar_id: id(CALENDAR_ID),
                },
                event_id: RESERVED.to_owned(),
                revision: "1".to_owned(),
                fabric_created: true,
                recurring: false,
                default_type: true,
                timed: true,
                invitation: false,
                attendees: Vec::new(),
                occurrence_start_ms: None,
            }
        );
        // The observation names the current revision, whatever the action was written against.
        let foreign = calendar
            .observation(&delete(FOREIGN_EVENT_ID, "7"))
            .expect("the foreign event");
        assert_eq!(foreign.revision, "1");
        assert!(!foreign.fabric_created);

        assert_eq!(calendar.observation(&create()), None);
        assert_eq!(calendar.observation(&update("no-such-event", "1")), None);
        let mut other = update(RESERVED, "1");
        if let Action::ProposeUpdate(a) = &mut other {
            a.calendar_id = id("other");
        }
        assert_eq!(calendar.observation(&other), None);

        let delete_order = order("request-d", "effect-d", delete(RESERVED, "1"));
        assert_eq!(dispatch(&calendar, &delete_order), deleted());
        assert_eq!(calendar.observation(&delete(RESERVED, "2")), None);
        assert_eq!(calendar.observation(&update(RESERVED, "2")), None);
    }

    #[test]
    fn a_poisoned_calendar_answers_nothing_and_observes_nothing() {
        let calendar = with_created();
        let held = calendar.clone();
        let _ = std::thread::spawn(move || {
            let _guard = held.state.lock();
            panic!("poison the practice state");
        })
        .join();
        assert_eq!(
            dispatch(
                &calendar,
                &order("request-c", "effect-c", update(RESERVED, "1"))
            ),
            AttemptReport::NoAnswer
        );
        assert_eq!(calendar.observation(&update(RESERVED, "1")), None);
        assert_eq!(calendar.event(RESERVED), None);
        assert_eq!(calendar.dispatches(), 0);
        assert_eq!(calendar.calls(), 0);
    }

    /// The answer of row 8a: the change kept, not confirmed, the event returned as different.
    fn differs(calendar: &PracticeCalendar, event_id: &str, revision: &str) -> AttemptReport {
        AttemptReport::Applied {
            event: Some(EventRef {
                event_id: ProviderRef::new(event_id).expect("a valid reference"),
                revision: ProviderRef::new(revision).expect("a valid reference"),
            }),
            confirmed: false,
            notification: Notification::NotRequested,
            returned: Some(ReturnedEvent {
                raw: canonical_of(calendar, event_id).into_bytes(),
                differs: vec![PRACTICE_FAULT],
            }),
        }
    }

    /// An update of `event_id` at `revision` that sets only the members `changes` names.
    fn update_of(event_id: &str, revision: &str, changes: Value) -> Action {
        let mut all = json!({
            "title": null,
            "start": null,
            "end": null,
            "description": null,
            "location": null
        });
        for (name, value) in changes.as_object().expect("an object") {
            all[name] = value.clone();
        }
        update_with(event_id, revision, all, "none")
    }

    /// e12 (E.1.4, D.12): dispatch rows 5 to 9 answer in their order. Rows 5 and 5a refuse
    /// before any fault is spent; row 6 comes before row 6a and neither changes anything; row 7
    /// refuses before rows 8 and 8a; row 8 comes before row 8a; a resend of an applied effect
    /// is refused by row 7; a delete is answered with no event, confirmed.
    #[test]
    fn e12_the_dispatch_rows_answer_in_their_order() {
        let calendar = with_faults(Faults {
            lose_answers: 1,
            transient: 1,
            unknown_not_applied: 1,
            applied_differs: 1,
        });
        // Row 5.
        let invitation = action(
            "fabric_calendar_propose_invitation",
            json!({
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {"event_id": FOREIGN_EVENT_ID, "revision": "1"},
                "attendees": ["someone@example.com"],
                "send_updates": "none",
                "task": "test"
            }),
        );
        assert_eq!(
            dispatch(&calendar, &order("request-i", "effect-i", invitation)),
            rejection(FailureCode::ProviderRejected, ONLY_CHANGES)
        );
        // Row 5a.
        let notifying = order(
            "request-n",
            "effect-n",
            delete_with(FOREIGN_EVENT_ID, "1", "all"),
        );
        assert_eq!(
            dispatch(&calendar, &notifying),
            rejection(FailureCode::ProviderRejected, NOTIFIES_NOBODY)
        );
        // Row 6, then row 6a: nothing changes.
        let create = order("request-a", "effect-a", create());
        assert_eq!(
            dispatch(&calendar, &create),
            AttemptReport::Transient {
                retry_after_ms: None
            }
        );
        assert_eq!(calendar.event(RESERVED), None);
        assert_eq!(dispatch(&calendar, &create), AttemptReport::NoAnswer);
        assert_eq!(calendar.event(RESERVED), None);
        // Row 7 refuses before rows 8 and 8a spend a fault.
        let stale = order("request-s", "effect-s", update(FOREIGN_EVENT_ID, "2"));
        assert_eq!(
            dispatch(&calendar, &stale),
            rejection(FailureCode::RevisionConflict, CHANGED)
        );
        // Row 8 before row 8a: the change is kept and not answered.
        assert_eq!(dispatch(&calendar, &create), AttemptReport::NoAnswer);
        assert_eq!(calendar.event(RESERVED).expect("kept").revision, "1");
        // A resend meets row 7.
        assert_eq!(
            dispatch(&calendar, &create),
            rejection(FailureCode::ProviderRejected, ID_TAKEN)
        );
        // Row 8a.
        let moved = order("request-u", "effect-u", update(RESERVED, "1"));
        assert_eq!(
            dispatch(&calendar, &moved),
            differs(&calendar, RESERVED, "2")
        );
        // Row 9: a delete names no event.
        let delete = order("request-d", "effect-d", delete(RESERVED, "2"));
        assert_eq!(dispatch(&calendar, &delete), deleted());
        assert!(calendar.event(RESERVED).expect("a tombstone").deleted);
        let foreign = order("request-f", "effect-f", update(FOREIGN_EVENT_ID, "1"));
        assert_eq!(
            dispatch(&calendar, &foreign),
            applied(FOREIGN_EVENT_ID, "2")
        );

        assert_eq!(
            calendar.lock().expect("not poisoned").faults,
            Faults::default()
        );
        assert_eq!(calendar.dispatches(), 10);
        assert_eq!(calendar.calls(), 10);
    }

    /// Row 5a: an update or a delete that asks to notify anyone is refused and changes nothing.
    #[test]
    fn row_5a_an_update_or_delete_that_notifies_is_refused() {
        let calendar = with_created();
        let refused = rejection(FailureCode::ProviderRejected, NOTIFIES_NOBODY);
        for send_updates in ["all", "external_only"] {
            let changes = json!({
                "title": "Moved",
                "start": null,
                "end": null,
                "description": null,
                "location": null
            });
            let update = update_with(RESERVED, "1", changes, send_updates);
            assert_eq!(
                dispatch(&calendar, &order("request-b", "effect-b", update)),
                refused
            );
            let delete = delete_with(FOREIGN_EVENT_ID, "1", send_updates);
            assert_eq!(
                dispatch(&calendar, &order("request-c", "effect-c", delete)),
                refused
            );
        }
        assert_eq!(calendar.event(RESERVED).expect("there").revision, "1");
        let foreign = calendar.event(FOREIGN_EVENT_ID).expect("there");
        assert!(!foreign.deleted);
        assert_eq!(foreign.revision, "1");
        assert_eq!(calendar.dispatches(), 5);
    }

    /// Row 6a: the fault `unknown_not_applied` answers no answer and changes nothing, once per
    /// count.
    #[test]
    fn row_6a_unknown_not_applied_answers_no_answer_and_changes_nothing() {
        let calendar = with_faults(Faults {
            unknown_not_applied: 2,
            ..Faults::default()
        });
        let create = order("request-a", "effect-a", create());
        assert_eq!(dispatch(&calendar, &create), AttemptReport::NoAnswer);
        assert_eq!(calendar.event(RESERVED), None);
        let delete = order("request-b", "effect-b", delete(FOREIGN_EVENT_ID, "1"));
        assert_eq!(dispatch(&calendar, &delete), AttemptReport::NoAnswer);
        let foreign = calendar.event(FOREIGN_EVENT_ID).expect("there");
        assert!(!foreign.deleted);
        assert_eq!(foreign.revision, "1");
        // The faults are spent.
        assert_eq!(dispatch(&calendar, &create), applied(RESERVED, "1"));
        assert_eq!(dispatch(&calendar, &delete), deleted());
    }

    /// Row 7: a missing event and a stale revision are revision conflicts; an update whose
    /// start would not be before its end, with a member it leaves out taken from the event, is
    /// invalid, and so is one whose time does not parse (R4-26). None changes anything.
    #[test]
    fn row_7_refuses_a_missing_event_a_stale_revision_and_a_start_not_before_the_end() {
        let calendar = with_created();
        let no_such_event = rejection(FailureCode::RevisionConflict, NO_SUCH_EVENT);
        let changed = rejection(FailureCode::RevisionConflict, CHANGED);
        let not_before = rejection(FailureCode::InvalidArguments, START_NOT_BEFORE_END);
        let cases = [
            (update("no-such-event", "1"), no_such_event.clone()),
            (delete("no-such-event", "1"), no_such_event),
            (update(RESERVED, "2"), changed.clone()),
            (delete(RESERVED, "2"), changed),
            // The start equals the end.
            (
                update_of(
                    RESERVED,
                    "1",
                    json!({
                        "start": time("2026-11-27T17:00:00+00:00"),
                        "end": time("2026-11-27T17:00:00+00:00")
                    }),
                ),
                not_before.clone(),
            ),
            // A start after the event's own end.
            (
                update_of(
                    RESERVED,
                    "1",
                    json!({"start": time("2026-11-27T18:00:00+00:00")}),
                ),
                not_before.clone(),
            ),
            // An end before the event's own start.
            (
                update_of(
                    RESERVED,
                    "1",
                    json!({"end": time("2026-11-27T15:00:00+00:00")}),
                ),
                not_before.clone(),
            ),
            // A day its month does not have.
            (
                update_of(
                    RESERVED,
                    "1",
                    json!({"start": time("2026-02-30T10:00:00+00:00")}),
                ),
                not_before,
            ),
        ];
        let before = canonical_of(&calendar, RESERVED);
        for (index, (action, answer)) in cases.into_iter().enumerate() {
            let effect = format!("effect-{index}");
            let sent = order("request-b", &effect, action);
            assert_eq!(dispatch(&calendar, &sent), answer, "case {index}");
            assert_eq!(canonical_of(&calendar, RESERVED), before, "case {index}");
        }
        // Times are compared in UTC: 11:30 at -05:00 is after the start at 16:00 UTC.
        let later = update_of(
            RESERVED,
            "1",
            json!({"end": {"date_time": "2026-11-27T11:30:00-05:00", "zone": "America/New_York"}}),
        );
        assert_eq!(
            dispatch(&calendar, &order("request-c", "effect-c", later)),
            applied(RESERVED, "2")
        );
    }

    /// Row 8a: the fault `applied_differs` keeps a create's and an update's change and answers
    /// not confirmed, returning the event's canonical JSON with the practice label.
    #[test]
    fn row_8a_applied_differs_keeps_a_create_and_an_update() {
        let calendar = with_faults(Faults {
            applied_differs: 2,
            ..Faults::default()
        });
        let create = order("request-a", "effect-a", create());
        assert_eq!(
            dispatch(&calendar, &create),
            differs(&calendar, RESERVED, "1")
        );
        assert_eq!(calendar.event(RESERVED).expect("kept").revision, "1");
        let moved = order("request-b", "effect-b", update(RESERVED, "1"));
        assert_eq!(
            dispatch(&calendar, &moved),
            differs(&calendar, RESERVED, "2")
        );
        assert!(canonical_of(&calendar, RESERVED).contains("2026-11-27T16:30:00+00:00"));
        // The fault is spent.
        let again = order("request-c", "effect-c", update(RESERVED, "2"));
        assert_eq!(dispatch(&calendar, &again), applied(RESERVED, "3"));
    }

    /// Row 8a is never for a delete: the delete is answered by row 9 and the fault waits for the
    /// next create or update.
    #[test]
    fn row_8a_is_never_for_a_delete() {
        let calendar = with_faults(Faults {
            applied_differs: 1,
            ..Faults::default()
        });
        let delete = order("request-a", "effect-a", delete(FOREIGN_EVENT_ID, "1"));
        assert_eq!(dispatch(&calendar, &delete), deleted());
        assert!(
            calendar
                .event(FOREIGN_EVENT_ID)
                .expect("a tombstone")
                .deleted
        );
        let create = order("request-b", "effect-b", create());
        assert_eq!(
            dispatch(&calendar, &create),
            differs(&calendar, RESERVED, "1")
        );
    }

    /// Row 9: a delete is answered applied with no event, confirmed, no notice asked and no
    /// event returned, and the answer carries the order back.
    #[test]
    fn row_9_a_delete_answers_no_event() {
        let calendar = calendar();
        let delete = order("request-a", "effect-a", delete(FOREIGN_EVENT_ID, "1"));
        let done = calendar.provider().dispatch(&delete, in_time());
        assert_eq!(done.effect_id, id("effect-a"));
        assert_eq!(
            done.report,
            AttemptReport::Applied {
                event: None,
                confirmed: true,
                notification: Notification::NotRequested,
                returned: None,
            }
        );
        let foreign = calendar.event(FOREIGN_EVENT_ID).expect("a tombstone");
        assert!(foreign.deleted);
        assert_eq!(foreign.revision, "2");
    }

    /// R4-21: the canonical JSON of the seeded foreign event, byte for byte.
    #[test]
    fn the_canonical_json_of_the_seeded_foreign_event_is_fixed() {
        assert_eq!(
            canonical_of(&calendar(), FOREIGN_EVENT_ID),
            concat!(
                r#"{"description":null,"#,
                r#""end":{"date_time":"2026-11-27T10:00:00+00:00","zone":"Etc/UTC"},"#,
                r#""event_id":"practice-foreign-1","location":null,"revision":"1","#,
                r#""start":{"date_time":"2026-11-27T09:00:00+00:00","zone":"Etc/UTC"},"#,
                r#""title":"Practice: dentist (not made by Fabric)"}"#
            )
        );
    }

    /// R4-22: the practice calendar keeps a create's description and location and an update's
    /// changes to them; a member the update leaves out stays as it was.
    #[test]
    fn description_and_location_are_kept() {
        let calendar = calendar();
        let create = action(
            "fabric_calendar_propose_create",
            json!({
                "account_id": ACCOUNT_ID,
                "calendar_id": CALENDAR_ID,
                "event": {
                    "title": "Practice test block",
                    "start": time("2026-11-27T16:00:00+00:00"),
                    "end": time("2026-11-27T17:00:00+00:00"),
                    "description": "Bring the forms",
                    "location": "Room 4"
                },
                "task": "test"
            }),
        );
        let sent = order("request-a", "effect-a", create);
        assert_eq!(dispatch(&calendar, &sent), applied(RESERVED, "1"));
        assert_eq!(
            canonical_of(&calendar, RESERVED),
            concat!(
                r#"{"description":"Bring the forms","#,
                r#""end":{"date_time":"2026-11-27T17:00:00+00:00","zone":"Etc/UTC"},"#,
                r#""event_id":"0123456789abcdefghijklmnop","location":"Room 4","revision":"1","#,
                r#""start":{"date_time":"2026-11-27T16:00:00+00:00","zone":"Etc/UTC"},"#,
                r#""title":"Practice test block"}"#
            )
        );

        let moved = update_of(RESERVED, "1", json!({"location": "Room 5"}));
        let sent = order("request-b", "effect-b", moved);
        assert_eq!(dispatch(&calendar, &sent), applied(RESERVED, "2"));
        let updated: Value =
            serde_json::from_str(&canonical_of(&calendar, RESERVED)).expect("JSON");
        assert_eq!(updated["description"], "Bring the forms");
        assert_eq!(updated["location"], "Room 5");
        assert_eq!(updated["title"], "Practice test block");
    }

    /// R4-20: `dispatches()` and `calls()` count every call of `dispatch`, a refused one and
    /// one past its bound included.
    #[test]
    fn every_dispatch_counts_one_dispatch_and_one_call() {
        let calendar = calendar();
        let create = order("request-a", "effect-a", create());
        calendar.provider().dispatch(&create, Instant::now());
        let notifying = order(
            "request-b",
            "effect-b",
            delete_with(FOREIGN_EVENT_ID, "1", "all"),
        );
        dispatch(&calendar, &notifying);
        dispatch(&calendar, &create);
        assert_eq!(calendar.dispatches(), 3);
        assert_eq!(calendar.calls(), 3);
    }
}
