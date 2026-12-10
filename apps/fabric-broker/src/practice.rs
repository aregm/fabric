//! The practice calendar of a debug build: an in-memory calendar on the practice account that
//! carries out an authorized request, so a person can see one go the whole way without a Google
//! account.
//!
//! It exists only in a debug build whose configuration `Config::practice` accepts; the test key
//! is one of its conditions, and the scratch data directory is the host's and the harness's
//! rule, not the broker's. The shell seeds the practice account ([`seed`]) once the store is
//! open: `synthetic-account` with one calendar named [`PRACTICE_CALENDAR_NAME`], and no agent.
//! The calendar changes only on a dispatch order. It answers the provider's orders: a dispatch
//! or a read, which rests on a consumed authorization, and an observe, a reconcile or a list,
//! which rests on a system proof; it checks the proof of each. Its state lives in memory and is
//! never written to a file. No event title reaches stderr or its `Debug` form.
//!
//! "PW" numbers, such as PW 4.3, refer to
//! `docs/plans/calendar-desktop-prover-wiring-design.md`.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use fabric_broker_core::ports::{
    AttemptDone, AttemptReport, CalendarTarget, DispatchOrder, ListAnswer, ListDone, ListOrder,
    ListedCalendarEntry, Notification, ObserveAnswer, ObserveDone, ObserveOrder, ObservedEvent,
    OrderProof, Provider, ReadAnswer, ReadBack, ReadDone, ReadFailure, ReadOrder, ReadSpan,
    ReconcileDone, ReconcileOrder, ReturnedEvent, SystemAction, system_action_digest,
};
use fabric_broker_core::{Seed, format_timestamp};
use fabric_desktop_contracts::agent::{
    Action, AttendeeList, BusyInterval, CalendarAvailabilityArguments, CalendarReadArguments,
    EventSpan, EventView, ResponseTarget, ToolResult,
};
use fabric_desktop_contracts::common::{
    CalendarRef, EventField, EventRef, EventTime, FailureCode, SendUpdates, Window,
};
use fabric_desktop_contracts::owner::Account;
use fabric_desktop_contracts::scalar::{
    AnyList, Email, EventDescription, EventLocation, EventTitle, Explanation, IanaZone, Id, Label,
    OffsetDateTime, ProviderRef, ReadTitle, Timestamp,
};
use fabric_desktop_contracts::{canonical, decode_record};
use serde_json::json;

use crate::synthetic::{ACCOUNT_ID, CALENDAR_ID};

/// The id of the seeded event that Fabric did not create.
pub const FOREIGN_EVENT_ID: &str = "practice-foreign-1";
/// The title of the seeded event that Fabric did not create.
pub const FOREIGN_TITLE: &str = "Practice: dentist (not made by Fabric)";
/// The name of the practice calendar in a list of the practice account's calendars.
pub const PRACTICE_CALENDAR_NAME: &str = "Practice calendar (test build)";

/// The practice account's address: the organizer of every practice event.
const PRACTICE_OWNER: &str = "synthetic@example.invalid";

/// The practice account: `synthetic-account` at revision 1, connected, with the address
/// `PRACTICE_OWNER` and one calendar `synthetic-calendar` named [`PRACTICE_CALENDAR_NAME`],
/// which the account owns, selected for agents and not the Agent Drafts calendar.
#[must_use]
pub fn account() -> Account {
    let record = json!({
        "account_id": ACCOUNT_ID,
        "revision": 1,
        "state": "connected",
        "email": PRACTICE_OWNER,
        "calendars": [{
            "calendar_id": CALENDAR_ID,
            "name": PRACTICE_CALENDAR_NAME,
            "access": "owner",
            "selected": true,
            "agent_drafts": false
        }]
    });
    decode_record(canonical(&record).as_bytes())
        .expect("the practice values make a valid contract record")
}

/// The shell's seed of a practice run: the practice account and no agent. The core skips an
/// account that exists, so a second seed writes nothing.
#[must_use]
pub fn seed() -> Seed {
    Seed {
        agents: Vec::new(),
        accounts: vec![account()],
    }
}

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

    /// The event whose canonical JSON is exactly `raw` ([`Stored::canonical`]), live and not
    /// created by Fabric as far as the text says; `None` when `raw` is not that text.
    fn from_canonical(raw: &[u8]) -> Option<Stored> {
        let value: serde_json::Value = serde_json::from_slice(raw).ok()?;
        let text = |name: &str| value.get(name)?.as_str();
        let time = |name: &str| serde_json::from_value::<EventTime>(value.get(name)?.clone()).ok();
        let optional = |name: &str| match value.get(name)? {
            serde_json::Value::Null => Some(None),
            serde_json::Value::String(text) => Some(Some(text.clone())),
            _ => None,
        };
        let stored = Stored {
            event_id: text("event_id")?.to_owned(),
            revision: text("revision")?.parse().ok()?,
            title: EventTitle::new(text("title")?).ok()?,
            start: time("start")?,
            end: time("end")?,
            description: optional("description")?
                .map(EventDescription::new)
                .transpose()
                .ok()?,
            location: optional("location")?
                .map(EventLocation::new)
                .transpose()
                .ok()?,
            fabric_created: false,
            request_id: None,
            deleted: false,
        };
        (stored.canonical().as_bytes() == raw).then_some(stored)
    }

    /// The observed event on `calendar`: its current revision and its own `fabric_created`; a
    /// practice event is timed, single, of the default type, no invitation, with no attendees.
    fn observed(&self, calendar: CalendarRef) -> ObservedEvent {
        ObservedEvent {
            calendar,
            event_id: self.event_id.clone(),
            revision: self.revision.to_string(),
            fabric_created: self.fabric_created,
            recurring: false,
            default_type: true,
            timed: true,
            invitation: false,
            attendees: Vec::new(),
            occurrence_start_ms: None,
        }
    }

    /// The start and the end in UTC milliseconds; `None` when either does not parse or the
    /// start is not before the end, so a read leaves the event out (R4-40).
    fn span_ms(&self) -> Option<(i64, i64)> {
        let (start, end) = (time_ms(&self.start)?, time_ms(&self.end)?);
        (start < end).then_some((start, end))
    }

    /// The event's span when the event is live, its times parse with the start before the
    /// end, and it overlaps `[start_ms, end_ms)`; `None` otherwise.
    fn span_in(&self, start_ms: i64, end_ms: i64) -> Option<(i64, i64)> {
        if self.deleted {
            return None;
        }
        self.span_ms().filter(|&(s, e)| s < end_ms && e > start_ms)
    }

    /// The event before a change: its ids, its own `fabric_created`, its title, start and end,
    /// and every other member null. `None` only for an id that is not a provider reference.
    fn before(&self, calendar_id: &Id) -> Option<EventView> {
        let reference = self.reference()?;
        Some(EventView {
            event_id: reference.event_id,
            revision: reference.revision,
            calendar_id: calendar_id.clone(),
            fabric_created: self.fabric_created,
            occurrence: None,
            time: Some(EventSpan::Timed {
                start: self.start.clone(),
                end: self.end.clone(),
            }),
            title: Some(ReadTitle::new(self.title.as_str()).ok()?),
            location: None,
            description: None,
            attendees: None,
            organizer: None,
            own_response: None,
        })
    }

    /// The event as a read with `fields` discloses it, in the form the Google adapter gives an
    /// event of the same content: a single event with no attendees and the owner as
    /// organizer; a granted text the event does not have is empty, and every member not
    /// granted is null. Times are the stored ones, with no zone conversion.
    fn read_view(
        &self,
        calendar_id: &Id,
        fields: &[EventField],
        fabric_created: bool,
    ) -> Option<EventView> {
        let reference = self.reference()?;
        let granted = |field: EventField| fields.contains(&field);
        Some(EventView {
            event_id: reference.event_id,
            revision: reference.revision,
            calendar_id: calendar_id.clone(),
            fabric_created,
            occurrence: None,
            time: granted(EventField::Time).then(|| EventSpan::Timed {
                start: self.start.clone(),
                end: self.end.clone(),
            }),
            title: if granted(EventField::Title) {
                Some(ReadTitle::new(self.title.as_str()).ok()?)
            } else {
                None
            },
            location: if granted(EventField::Location) {
                Some(match &self.location {
                    Some(location) => location.clone(),
                    None => EventLocation::new("").ok()?,
                })
            } else {
                None
            },
            description: if granted(EventField::Description) {
                Some(match &self.description {
                    Some(description) => description.clone(),
                    None => EventDescription::new("").ok()?,
                })
            } else {
                None
            },
            attendees: if granted(EventField::Attendees) {
                Some(AttendeeList::new(Vec::new()).ok()?)
            } else {
                None
            },
            organizer: if granted(EventField::Organizer) {
                Some(Email::new(PRACTICE_OWNER).ok()?)
            } else {
                None
            },
            // The owner has no attendee entry of its own on a practice event.
            own_response: None,
        })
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

/// The practice calendar: shared state behind a mutex, cloned into the provider worker and the
/// synthetic agent. `Debug` because `SyntheticAgent` derives it and holds one.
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

    /// The provider that answers the orders of the provider port on this calendar.
    #[must_use]
    pub fn provider(&self) -> PracticeProvider {
        PracticeProvider {
            calendar: self.clone(),
        }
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

    /// The state with one more call counted; `None` when a holder panicked, which counts
    /// nothing.
    fn begin(&self) -> Option<MutexGuard<'_, State>> {
        let mut state = self.lock()?;
        state.calls = state.calls.saturating_add(1);
        Some(state)
    }

    /// The answer to one observe order (E.1.4): rows C1 to C3, then the named event.
    fn observe_answer(&self, order: &ObserveOrder, until: Instant) -> ObserveAnswer {
        let Some(state) = self.begin() else {
            return ObserveAnswer::Failed(transient_read());
        };
        // Row C1.
        if Instant::now() >= until {
            return ObserveAnswer::Failed(transient_read());
        }
        // Row C2.
        let refresh = SystemAction::Refresh {
            calendar: order.target.calendar.clone(),
        };
        if !system_proof_holds(&order.proof, &refresh) {
            return ObserveAnswer::Failed(refused_read());
        }
        // Row C3.
        if !is_practice_target(&order.target) {
            return ObserveAnswer::Failed(refused_read());
        }
        let Some(stored) = state
            .find(order.event_id.as_str())
            .filter(|stored| !stored.deleted)
        else {
            return ObserveAnswer::Absent;
        };
        let Some(before) = stored.before(&order.target.calendar.calendar_id) else {
            return ObserveAnswer::Failed(refused_read());
        };
        ObserveAnswer::Found {
            event: stored.observed(order.target.calendar.clone()),
            before,
            evidence: stored.canonical().into_bytes(),
        }
    }

    /// The answer to one read order (E.1.4): rows C1 to C3, then one page, with
    /// `still_allowed` asked before the page and again after the result is built.
    fn read_answer(
        &self,
        order: &ReadOrder,
        until: Instant,
        still_allowed: &dyn Fn() -> bool,
    ) -> ReadAnswer {
        let Some(state) = self.begin() else {
            return ReadAnswer::Failed(transient_read());
        };
        // Row C1.
        if Instant::now() >= until {
            return ReadAnswer::Failed(transient_read());
        }
        // Row C2: the agent's proof, and targets that are the calendars the action names.
        if !agent_proof_holds(&order.proof, &order.request_id, &order.action)
            || !targets_agree(order)
        {
            return ReadAnswer::Failed(refused_read());
        }
        // Row C3.
        if !order.targets.iter().all(is_practice_target) {
            return ReadAnswer::Failed(refused_read());
        }
        if !still_allowed() {
            return ReadAnswer::Stopped;
        }
        let built = match &order.action {
            Action::CalendarAvailability(a) => availability(&state, a),
            Action::CalendarRead(a) => events(&state, a, &order.fabric_created),
            _ => Err(refused_read()),
        };
        let (result, spans) = match built {
            Ok(page) => page,
            Err(failure) => return ReadAnswer::Failed(failure),
        };
        if !still_allowed() {
            return ReadAnswer::Stopped;
        }
        ReadAnswer::Done { result, spans }
    }

    /// The answer to one reconcile order (E.1.4): rows C1 to C3; then the order's event must be
    /// its action's (R5-75): the event a change names, or, for a create, an event that create
    /// made or none; then the named event.
    fn read_back(&self, order: &ReconcileOrder, until: Instant) -> ReadBack {
        let Some(state) = self.begin() else {
            return ReadBack::Failed(transient_read());
        };
        // Row C1.
        if Instant::now() >= until {
            return ReadBack::Failed(transient_read());
        }
        // Row C2.
        let reconcile = SystemAction::Reconcile {
            calendar: order.target.calendar.clone(),
            event_id: order.event_id.clone(),
        };
        if !system_proof_holds(&order.proof, &reconcile) {
            return ReadBack::Failed(refused_read());
        }
        // Row C3.
        if !is_practice_target(&order.target) {
            return ReadBack::Failed(refused_read());
        }
        let found = state.find(order.event_id.as_str());
        // The order's event is the one its action changes: the event a change names, or the
        // event its create made (R5-75).
        let own = match &order.action {
            Action::ProposeCreate(_) => {
                found.is_none_or(|stored| stored.request_id.as_ref() == Some(&order.request_id))
            }
            action => action_event_id(action) == Some(&order.event_id),
        };
        if !own {
            return ReadBack::Failed(refused_read());
        }
        match found {
            None => ReadBack::NotFound,
            Some(stored) if stored.deleted => ReadBack::Cancelled,
            Some(stored) => ReadBack::Found {
                revision: stored.revision.to_string(),
                matches_approved: matches_approved(&order.action, stored),
                evidence: stored.canonical().into_bytes(),
            },
        }
    }

    /// The answer to one list order (E.1.4): rows C1 and C2, then the practice calendar for
    /// the synthetic account only.
    fn list_answer(&self, order: &ListOrder, until: Instant) -> ListAnswer {
        let Some(_state) = self.begin() else {
            return ListAnswer::Failed(transient_read());
        };
        // Row C1.
        if Instant::now() >= until {
            return ListAnswer::Failed(transient_read());
        }
        // Row C2.
        let list = SystemAction::ListCalendars {
            account_id: order.account_id.clone(),
        };
        if !system_proof_holds(&order.proof, &list) {
            return ListAnswer::Failed(refused_read());
        }
        if order.account_id.as_str() != ACCOUNT_ID {
            return ListAnswer::Failed(refused_read());
        }
        let entry = (|| {
            Some(ListedCalendarEntry {
                provider_calendar_id: CALENDAR_ID.to_owned(),
                name: Label::new(PRACTICE_CALENDAR_NAME).ok()?,
                access_role: "owner".to_owned(),
                is_primary: true,
                time_zone: IanaZone::new("Etc/UTC").ok()?,
            })
        })();
        match entry {
            Some(entry) => ListAnswer::Listed(vec![entry]),
            None => ListAnswer::Failed(refused_read()),
        }
    }
}

/// A read that may pass: nothing was read.
fn transient_read() -> ReadFailure {
    ReadFailure::Transient {
        retry_after_ms: None,
    }
}

/// The refusal of a read order that does not hold together or names another calendar.
fn refused_read() -> ReadFailure {
    ReadFailure::Rejected {
        code: FailureCode::ProviderRejected,
    }
}

/// True for an agent's authorization, consumed, that names `request_id` and `action`.
fn agent_proof_holds(proof: &OrderProof, request_id: &Id, action: &Action) -> bool {
    let OrderProof::Agent(authorization) = proof else {
        return false;
    };
    authorization.request_id == *request_id
        && authorization.action_digest == action.digest()
        && authorization.consumed_at.is_some()
}

/// True for a system proof of exactly `action`.
fn system_proof_holds(proof: &OrderProof, action: &SystemAction) -> bool {
    matches!(proof, OrderProof::System { action_digest, .. }
        if *action_digest == system_action_digest(action))
}

/// True when the calendars of the order's targets are the calendars its read action names:
/// the action's account with each of its calendar ids, no more and no fewer.
fn targets_agree(order: &ReadOrder) -> bool {
    let (account_id, calendar_ids) = match &order.action {
        Action::CalendarAvailability(a) => (&a.account_id, &a.calendar_ids),
        Action::CalendarRead(a) => (&a.account_id, &a.calendar_ids),
        _ => return false,
    };
    let named = |calendar: &CalendarRef| {
        calendar.account_id == *account_id && calendar_ids.contains(&calendar.calendar_id)
    };
    order.targets.iter().all(|target| named(&target.calendar))
        && calendar_ids.iter().all(|calendar_id| {
            order
                .targets
                .iter()
                .any(|target| target.calendar.calendar_id == *calendar_id)
        })
}

/// The window in UTC milliseconds; `None` when a bound does not parse, the window is empty
/// or it starts before 1970.
fn window_ms(window: &Window) -> Option<(i64, i64)> {
    let start = window.start.unix_millis()?;
    let end = window.end.unix_millis()?;
    (0 <= start && start < end).then_some((start, end))
}

/// The refusal of a read whose window does not parse, is empty or starts before 1970.
fn invalid_window() -> ReadFailure {
    ReadFailure::Rejected {
        code: FailureCode::InvalidArguments,
    }
}

/// The time at `ms` as a timestamp. A cut bound always formats: it is an event's start or
/// end that lies after the window's start, and `window_ms` refuses a window that starts
/// before 1970, so `ms` is never negative.
fn timestamp(ms: i64) -> Timestamp {
    format_timestamp(ms.unsigned_abs())
}

/// One page of availability: one busy interval per live event that overlaps the window, cut
/// to the window, for each calendar the action names.
fn availability(
    state: &State,
    a: &CalendarAvailabilityArguments,
) -> Result<(ToolResult, Vec<ReadSpan>), ReadFailure> {
    let (start_ms, end_ms) = window_ms(&a.window).ok_or_else(invalid_window)?;
    let mut busy = Vec::new();
    for calendar_id in a.calendar_ids.iter() {
        for (s, e) in state
            .events
            .iter()
            .filter_map(|e| e.span_in(start_ms, end_ms))
        {
            let start = if s > start_ms {
                timestamp(s)
            } else {
                a.window.start.clone()
            };
            let end = if e < end_ms {
                timestamp(e)
            } else {
                a.window.end.clone()
            };
            busy.push(BusyInterval {
                calendar_id: calendar_id.clone(),
                start,
                end,
            });
        }
    }
    let result = ToolResult::Availability {
        observed_at: format_timestamp(crate::shell::now_ms()),
        busy: AnyList::new(busy).map_err(|_| refused_read())?,
    };
    Ok((result, Vec::new()))
}

/// One page of events: one view per live event that overlaps the window, for each calendar
/// the action names, with its span. `fabric_created` is true exactly for the pairs the order
/// lists.
fn events(
    state: &State,
    a: &CalendarReadArguments,
    fabric_created: &[(CalendarRef, String)],
) -> Result<(ToolResult, Vec<ReadSpan>), ReadFailure> {
    let (start_ms, end_ms) = window_ms(&a.window).ok_or_else(invalid_window)?;
    let mut views = Vec::new();
    let mut spans = Vec::new();
    for calendar_id in a.calendar_ids.iter() {
        let calendar = CalendarRef {
            account_id: a.account_id.clone(),
            calendar_id: calendar_id.clone(),
        };
        for (stored, (s, e)) in state
            .events
            .iter()
            .filter_map(|e| Some((e, e.span_in(start_ms, end_ms)?)))
        {
            let created = fabric_created
                .iter()
                .any(|(c, event_id)| *c == calendar && *event_id == stored.event_id);
            let view = stored
                .read_view(calendar_id, &a.fields, created)
                .ok_or_else(refused_read)?;
            views.push(view);
            spans.push(ReadSpan::Timed {
                start_ms: s,
                end_ms: e,
            });
        }
    }
    let result = ToolResult::Events {
        observed_at: format_timestamp(crate::shell::now_ms()),
        events: AnyList::new(views).map_err(|_| refused_read())?,
    };
    Ok((result, spans))
}

/// The event a change names: the event of an update, an invitation or a delete, the event or
/// the occurrence's instance of a response; `None` for an action that names none.
fn action_event_id(action: &Action) -> Option<&ProviderRef> {
    match action {
        Action::ProposeUpdate(a) => Some(&a.event.event_id),
        Action::ProposeInvitation(a) => Some(&a.event.event_id),
        Action::ProposeDelete(a) => Some(&a.event.event_id),
        Action::ProposeResponse(a) => Some(match &a.target {
            ResponseTarget::Event(e) => &e.event_id,
            ResponseTarget::Occurrence(o) => &o.instance_id,
        }),
        _ => None,
    }
}

/// True when the event is what the approved action asked for (R5-75): for a create, its title,
/// start, end, description and location are the create's; for an update, each of them that the
/// update sets is the event's. An absent description or location equals an empty one. For any
/// other action, false.
fn matches_approved(action: &Action, stored: &Stored) -> bool {
    // An absent description or location is empty.
    let description = stored.description.as_ref().map_or("", |d| d.as_str());
    let location = stored.location.as_ref().map_or("", |l| l.as_str());
    match action {
        Action::ProposeCreate(a) => {
            a.event.title == stored.title
                && a.event.start == stored.start
                && a.event.end == stored.end
                && a.event.description.as_ref().map_or("", |d| d.as_str()) == description
                && a.event.location.as_ref().map_or("", |l| l.as_str()) == location
        }
        Action::ProposeUpdate(a) => {
            a.changes.title.as_ref().is_none_or(|t| *t == stored.title)
                && a.changes.start.as_ref().is_none_or(|t| *t == stored.start)
                && a.changes.end.as_ref().is_none_or(|t| *t == stored.end)
                && a.changes
                    .description
                    .as_ref()
                    .is_none_or(|d| d.as_str() == description)
                && a.changes
                    .location
                    .as_ref()
                    .is_none_or(|l| l.as_str() == location)
        }
        _ => false,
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
    if !agent_proof_holds(&order.proof, &order.request_id, &order.action) {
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

    /// Rows C1 to C3, then the named event; every call counts.
    fn observe(&mut self, order: &ObserveOrder, until: Instant) -> ObserveDone {
        let answer = self.calendar.observe_answer(order, until);
        ObserveDone {
            order_id: order.order_id,
            answer,
            finished_at_ms: crate::shell::now_ms(),
            account_signal: None,
        }
    }

    /// Rows C1 to C3, then one page, asking the order's flag before it and after it.
    fn read(&mut self, order: &ReadOrder, until: Instant) -> ReadDone {
        let still_allowed = || order.still_allowed.load(Ordering::SeqCst);
        let answer = self.calendar.read_answer(order, until, &still_allowed);
        ReadDone {
            order_id: order.order_id,
            answer,
            finished_at_ms: crate::shell::now_ms(),
            account_signal: None,
        }
    }

    /// Rows C1 to C3, the order's own event, then the named event read back.
    fn reconcile(&mut self, order: &ReconcileOrder, until: Instant) -> ReconcileDone {
        let read_back = self.calendar.read_back(order, until);
        ReconcileDone {
            order_id: order.order_id,
            read_back,
            finished_at_ms: crate::shell::now_ms(),
            account_signal: None,
        }
    }

    /// The event of the canonical text `raw` on `target`'s calendar, built by the code of the
    /// before-view: its ids, its title, start and end, and every other member null. Its
    /// `fabric_created` is false, as the text does not say; the core sets its own value. `None`
    /// when `raw` is not the canonical text of a practice event.
    fn view(&mut self, target: &CalendarTarget, raw: &[u8]) -> Option<EventView> {
        Stored::from_canonical(raw)?.before(&target.calendar.calendar_id)
    }

    /// Rows C1 and C2, then the practice calendar for the synthetic account.
    fn list(&mut self, order: &ListOrder, until: Instant) -> ListDone {
        let answer = self.calendar.list_answer(order, until);
        ListDone {
            order_id: order.order_id,
            account_id: order.account_id.clone(),
            answer,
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
    use super::testing::{RESERVED, authorization, id, order, target};
    use super::*;
    use serde_json::{Value, json};
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;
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

    /// The counters `(dispatches, calls)` as they are, read past a poisoned lock, where the
    /// accessors answer 0 whatever the counters hold.
    fn raw_counters(calendar: &PracticeCalendar) -> (u32, u32) {
        let state = calendar
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.dispatches, state.calls)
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
    fn a_poisoned_calendar_answers_nothing() {
        let calendar = with_created();
        assert_eq!(raw_counters(&calendar), (1, 1));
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
        assert_eq!(calendar.event(RESERVED), None);
        // The poisoned call counted nothing.
        assert_eq!(raw_counters(&calendar), (1, 1));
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

    /// R5-55 and R5-79: the answer of the fault `applied_differs` to a create, pinned to the
    /// byte, and the provider's view of the event it returned: its ids, its title, start and end
    /// on the target's calendar, `fabric_created` false and every other member null; it is the
    /// stored event's before-view but for `fabric_created`, which the core sets. A text that is
    /// not exactly a practice event's canonical JSON has no view.
    #[test]
    fn the_practice_view_of_a_returned_event_holds_its_title_and_times() {
        let calendar = with_faults(Faults {
            applied_differs: 1,
            ..Faults::default()
        });
        let mut provider = calendar.provider();
        let raw = concat!(
            r#"{"description":null,"#,
            r#""end":{"date_time":"2026-11-27T17:00:00+00:00","zone":"Etc/UTC"},"#,
            r#""event_id":"0123456789abcdefghijklmnop","location":null,"revision":"1","#,
            r#""start":{"date_time":"2026-11-27T16:00:00+00:00","zone":"Etc/UTC"},"#,
            r#""title":"Practice test block"}"#
        );
        let done = provider.dispatch(&order("request-a", "effect-a", create()), in_time());
        assert_eq!(
            done.report,
            AttemptReport::Applied {
                event: Some(EventRef {
                    event_id: ProviderRef::new(RESERVED).expect("a valid reference"),
                    revision: ProviderRef::new("1").expect("a valid reference"),
                }),
                confirmed: false,
                notification: Notification::NotRequested,
                returned: Some(ReturnedEvent {
                    raw: raw.as_bytes().to_vec(),
                    differs: vec!["practice_fault"],
                }),
            }
        );
        let utc = |text: &str| EventTime {
            date_time: OffsetDateTime::new(text).expect("a valid time"),
            zone: IanaZone::new("Etc/UTC").expect("a valid zone"),
        };
        let expected = EventView {
            event_id: ProviderRef::new(RESERVED).expect("a valid reference"),
            revision: ProviderRef::new("1").expect("a valid reference"),
            calendar_id: id(CALENDAR_ID),
            fabric_created: false,
            occurrence: None,
            time: Some(EventSpan::Timed {
                start: utc("2026-11-27T16:00:00+00:00"),
                end: utc("2026-11-27T17:00:00+00:00"),
            }),
            title: Some(ReadTitle::new("Practice test block").expect("a valid title")),
            location: None,
            description: None,
            attendees: None,
            organizer: None,
            own_response: None,
        };
        let view = provider.view(&target(), raw.as_bytes());
        assert_eq!(view.as_ref(), Some(&expected));
        let stored = calendar
            .lock()
            .expect("not poisoned")
            .find(RESERVED)
            .expect("kept")
            .before(&id(CALENDAR_ID))
            .expect("a before-view");
        assert_eq!(
            Some(EventView {
                fabric_created: false,
                ..stored
            }),
            view
        );
        let spaced = raw.replace(',', ", ");
        let padded = raw.replace(r#""revision":"1""#, r#""revision":"01""#);
        for other in [
            &b"{}"[..],
            b"not json",
            spaced.as_bytes(),
            padded.as_bytes(),
        ] {
            assert_eq!(provider.view(&target(), other), None);
        }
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
    // ---- e11: observe, read, reconcile and list (E.1.4, E.1.12) ---------------------------

    /// A failed read that may pass.
    fn transient() -> ReadFailure {
        ReadFailure::Transient {
            retry_after_ms: None,
        }
    }

    /// The refusal of rows C2 and C3 for a read kind.
    fn refused() -> ReadFailure {
        ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }
    }

    /// The practice calendar's reference.
    fn practice() -> CalendarRef {
        target().calendar
    }

    /// A system proof of `action`.
    fn system(action: &SystemAction) -> OrderProof {
        OrderProof::System {
            proof_id: id("proof-1"),
            action_digest: system_action_digest(action),
        }
    }

    fn reference(text: &str) -> ProviderRef {
        ProviderRef::new(text).expect("a valid reference")
    }

    fn event_time(text: &str) -> EventTime {
        EventTime {
            date_time: OffsetDateTime::new(text).expect("a valid time"),
            zone: IanaZone::new("Etc/UTC").expect("a valid zone"),
        }
    }

    /// UTC milliseconds of a contract timestamp.
    fn ms(text: &str) -> i64 {
        Timestamp::new(text)
            .expect("a valid timestamp")
            .unix_millis()
            .expect("a day of its month")
    }

    fn stamp(text: &str) -> Timestamp {
        Timestamp::new(text).expect("a valid timestamp")
    }

    /// A consistent observe order for `event_id` on the practice calendar.
    fn observe_order(event_id: &str) -> ObserveOrder {
        ObserveOrder {
            order_id: 3,
            request_id: id("request-o"),
            target: target(),
            event_id: reference(event_id),
            fabric_created: false,
            proof: system(&SystemAction::Refresh {
                calendar: practice(),
            }),
            deadline_ms: u64::MAX,
        }
    }

    /// A consistent read order for `action` on the practice calendar, still allowed.
    fn read_order(action: Action) -> ReadOrder {
        ReadOrder {
            order_id: 4,
            request_id: id("request-r"),
            targets: vec![target()],
            proof: OrderProof::Agent(authorization("request-r", &action, true)),
            action,
            fabric_created: Vec::new(),
            still_allowed: Arc::new(AtomicBool::new(true)),
            deadline_ms: u64::MAX,
        }
    }

    /// A consistent reconcile order for `event_id` under the approved `action`, of the request
    /// whose create `with_created` makes.
    fn reconcile_order(event_id: &str, action: Action) -> ReconcileOrder {
        ReconcileOrder {
            order_id: 5,
            request_id: id("request-a"),
            effect_id: id("effect-c"),
            target: target(),
            event_id: reference(event_id),
            action,
            approved_revision: None,
            proof: system(&SystemAction::Reconcile {
                calendar: practice(),
                event_id: reference(event_id),
            }),
            deadline_ms: u64::MAX,
        }
    }

    /// A consistent list order for `account`.
    fn list_order(account: &str) -> ListOrder {
        ListOrder {
            order_id: 6,
            account_id: id(account),
            proof: system(&SystemAction::ListCalendars {
                account_id: id(account),
            }),
            deadline_ms: u64::MAX,
        }
    }

    fn availability_on(calendar_ids: Value, start: &str, end: &str) -> Action {
        action(
            "fabric_calendar_availability",
            json!({
                "account_id": ACCOUNT_ID,
                "calendar_ids": calendar_ids,
                "window": {"start": start, "end": end},
                "task": "test"
            }),
        )
    }

    fn availability(start: &str, end: &str) -> Action {
        availability_on(json!([CALENDAR_ID]), start, end)
    }

    fn read_of(fields: Value, start: &str, end: &str) -> Action {
        action(
            "fabric_calendar_read",
            json!({
                "account_id": ACCOUNT_ID,
                "calendar_ids": [CALENDAR_ID],
                "window": {"start": start, "end": end},
                "fields": fields,
                "task": "test"
            }),
        )
    }

    fn observe(calendar: &PracticeCalendar, order: &ObserveOrder) -> ObserveAnswer {
        calendar.provider().observe(order, in_time()).answer
    }

    fn read(calendar: &PracticeCalendar, order: &ReadOrder) -> ReadAnswer {
        calendar.provider().read(order, in_time()).answer
    }

    fn reconcile(calendar: &PracticeCalendar, order: &ReconcileOrder) -> ReadBack {
        calendar.provider().reconcile(order, in_time()).read_back
    }

    fn list(calendar: &PracticeCalendar, order: &ListOrder) -> ListAnswer {
        calendar.provider().list(order, in_time()).answer
    }

    /// The result and spans of a read that is done.
    fn done(answer: ReadAnswer) -> (ToolResult, Vec<ReadSpan>) {
        match answer {
            ReadAnswer::Done { result, spans } => (result, spans),
            other => panic!("a done read, not {other:?}"),
        }
    }

    /// The busy intervals of an availability result.
    fn busy_of(result: ToolResult) -> Vec<BusyInterval> {
        match result {
            ToolResult::Availability { busy, .. } => busy.into_vec(),
            other => panic!("availability, not {other:?}"),
        }
    }

    /// The views of an events result.
    fn views_of(result: ToolResult) -> Vec<EventView> {
        match result {
            ToolResult::Events { events, .. } => events.into_vec(),
            other => panic!("events, not {other:?}"),
        }
    }

    /// e11, observe: C1, C2 (a proof of the wrong kind, a system digest of another action or
    /// another calendar), C3 (another calendar, another Google id) each answer before the
    /// event is read; a live event is found with the provider's own flag; a missing or deleted
    /// one is absent.
    #[test]
    fn e11_observe_answers_its_rows_and_finds_a_live_event() {
        let calendar = calendar();
        let mut found = observe_order(FOREIGN_EVENT_ID);
        // The order's flag is not trusted: the provider reports its own.
        found.fabric_created = true;
        let done = calendar.provider().observe(&found, in_time());
        assert_eq!(done.order_id, 3);
        assert_eq!(done.account_signal, None);
        assert_eq!(
            done.answer,
            ObserveAnswer::Found {
                event: ObservedEvent {
                    calendar: practice(),
                    event_id: FOREIGN_EVENT_ID.to_owned(),
                    revision: "1".to_owned(),
                    fabric_created: false,
                    recurring: false,
                    default_type: true,
                    timed: true,
                    invitation: false,
                    attendees: Vec::new(),
                    occurrence_start_ms: None,
                },
                before: EventView {
                    event_id: reference(FOREIGN_EVENT_ID),
                    revision: reference("1"),
                    calendar_id: id(CALENDAR_ID),
                    fabric_created: false,
                    occurrence: None,
                    time: Some(EventSpan::Timed {
                        start: event_time("2026-11-27T09:00:00+00:00"),
                        end: event_time("2026-11-27T10:00:00+00:00"),
                    }),
                    title: Some(ReadTitle::new(FOREIGN_TITLE).expect("a valid title")),
                    location: None,
                    description: None,
                    attendees: None,
                    organizer: None,
                    own_response: None,
                },
                evidence: canonical_of(&calendar, FOREIGN_EVENT_ID).into_bytes(),
            }
        );

        // C1.
        let late = calendar.provider().observe(&found, Instant::now());
        assert_eq!(late.answer, ObserveAnswer::Failed(transient()));
        // C2.
        let mut agent = observe_order(FOREIGN_EVENT_ID);
        agent.proof = OrderProof::Agent(authorization("request-o", &create(), true));
        let mut other_action = observe_order(FOREIGN_EVENT_ID);
        other_action.proof = system(&SystemAction::Reconcile {
            calendar: practice(),
            event_id: reference(FOREIGN_EVENT_ID),
        });
        let mut other_calendar_proof = observe_order(FOREIGN_EVENT_ID);
        other_calendar_proof.proof = system(&SystemAction::Refresh {
            calendar: CalendarRef {
                account_id: id(ACCOUNT_ID),
                calendar_id: id("other"),
            },
        });
        // C3: a proof that matches its target, on another calendar.
        let mut other_calendar = observe_order(FOREIGN_EVENT_ID);
        other_calendar.target.calendar.calendar_id = id("other");
        other_calendar.proof = system(&SystemAction::Refresh {
            calendar: other_calendar.target.calendar.clone(),
        });
        let mut other_google_id = observe_order(FOREIGN_EVENT_ID);
        other_google_id.target.provider_calendar_id = "other".to_owned();
        for refused_order in [
            agent,
            other_action,
            other_calendar_proof,
            other_calendar,
            other_google_id,
        ] {
            assert_eq!(
                observe(&calendar, &refused_order),
                ObserveAnswer::Failed(refused())
            );
        }

        // Absent: no such event, and a deleted one.
        assert_eq!(
            observe(&calendar, &observe_order("no-such-event")),
            ObserveAnswer::Absent
        );
        let delete = order("request-d", "effect-d", delete(FOREIGN_EVENT_ID, "1"));
        assert_eq!(dispatch(&calendar, &delete), deleted());
        assert_eq!(
            observe(&calendar, &observe_order(FOREIGN_EVENT_ID)),
            ObserveAnswer::Absent
        );
        assert_eq!(calendar.calls(), 10);
        assert_eq!(calendar.dispatches(), 1);
    }

    /// e11, observe: an event Fabric created is found with its own flag set.
    #[test]
    fn e11_observe_reports_its_own_fabric_created() {
        let calendar = with_created();
        let ObserveAnswer::Found { event, before, .. } =
            observe(&calendar, &observe_order(RESERVED))
        else {
            panic!("found");
        };
        assert!(event.fabric_created);
        assert!(before.fabric_created);
        assert_eq!(event.revision, "1");
    }

    /// e11, read: C1, C2 (a proof of the wrong kind, an unconsumed authorization, one for
    /// another action, targets that are not the calendars the action names) and C3 each
    /// answer before the page.
    #[test]
    fn e11_read_answers_its_rows() {
        let calendar = calendar();
        let window = ("2026-11-27T00:00:00.000Z", "2026-11-28T00:00:00.000Z");
        let action = availability(window.0, window.1);

        // C1.
        let late = calendar
            .provider()
            .read(&read_order(action.clone()), Instant::now());
        assert_eq!(late.order_id, 4);
        assert_eq!(late.answer, ReadAnswer::Failed(transient()));

        // C2: the proof.
        let mut system_proof = read_order(action.clone());
        system_proof.proof = system(&SystemAction::Refresh {
            calendar: practice(),
        });
        let mut unconsumed = read_order(action.clone());
        unconsumed.proof = OrderProof::Agent(authorization("request-r", &action, false));
        let mut other_action = read_order(action.clone());
        other_action.proof = OrderProof::Agent(authorization(
            "request-r",
            &read_of(json!(["title"]), window.0, window.1),
            true,
        ));
        // C2: the targets do not match the action.
        let mut no_targets = read_order(action.clone());
        no_targets.targets = Vec::new();
        let mut extra_target = read_order(action.clone());
        let mut other = target();
        other.calendar.calendar_id = id("other");
        extra_target.targets.push(other.clone());
        let two = availability_on(json!([CALENDAR_ID, "other"]), window.0, window.1);
        let missing_target = read_order(two.clone());
        let mut other_account = read_order(action.clone());
        other_account.targets[0].calendar.account_id = id("other");
        // Not a read action.
        let not_a_read = read_order(create());
        // C3: the targets match the action, and one is not the practice calendar.
        let mut both = read_order(two);
        both.targets.push(other);
        let mut other_google_id = read_order(action.clone());
        other_google_id.targets[0].provider_calendar_id = "other".to_owned();
        for refused_order in [
            system_proof,
            unconsumed,
            other_action,
            no_targets,
            extra_target,
            missing_target,
            other_account,
            not_a_read,
            both,
            other_google_id,
        ] {
            assert_eq!(
                read(&calendar, &refused_order),
                ReadAnswer::Failed(refused()),
                "{refused_order:?}"
            );
        }
        assert_eq!(calendar.calls(), 11);
        assert_eq!(calendar.dispatches(), 0);

        // A window with a day its month lacks, an empty window, or one that starts before 1970
        // is refused as invalid.
        let invalid = ReadAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::InvalidArguments,
        });
        for (start, end) in [
            ("2026-02-30T00:00:00.000Z", "2026-03-02T00:00:00.000Z"),
            ("2026-11-27T09:00:00.000Z", "2026-11-27T09:00:00.000Z"),
            ("1969-12-31T23:00:00.000Z", "1970-01-01T01:00:00.000Z"),
        ] {
            for action in [
                availability(start, end),
                read_of(json!(["title"]), start, end),
            ] {
                assert_eq!(
                    read(&calendar, &read_order(action)),
                    invalid,
                    "{start} to {end}"
                );
            }
        }
    }

    /// e11, read: `still_allowed` false before the page stops it; false after the result is
    /// built stops it too (through the inner function, which asks twice).
    #[test]
    fn e11_read_stops_before_and_after_the_page() {
        let calendar = calendar();
        let order = read_order(availability(
            "2026-11-27T00:00:00.000Z",
            "2026-11-28T00:00:00.000Z",
        ));
        order.still_allowed.store(false, Ordering::SeqCst);
        assert_eq!(read(&calendar, &order), ReadAnswer::Stopped);

        let asked = Cell::new(0);
        let first_only = || {
            asked.set(asked.get() + 1);
            asked.get() == 1
        };
        assert_eq!(
            calendar.read_answer(&order, in_time(), &first_only),
            ReadAnswer::Stopped
        );
        assert_eq!(asked.get(), 2);

        let always = || true;
        assert!(matches!(
            calendar.read_answer(&order, in_time(), &always),
            ReadAnswer::Done { .. }
        ));
        assert_eq!(calendar.calls(), 3);
    }

    /// e11, read: availability has one interval per live overlapping event, cut to the
    /// window; an event outside the window and a deleted one are left out; no spans.
    #[test]
    fn e11_read_availability_is_cut_to_the_window() {
        let calendar = with_created();
        // The foreign event is 09:00 to 10:00, the created one 16:00 to 17:00.
        let (result, spans) = done(read(
            &calendar,
            &read_order(availability(
                "2026-11-27T09:30:00.000Z",
                "2026-11-27T16:30:00.000Z",
            )),
        ));
        assert_eq!(spans, Vec::new());
        assert_eq!(
            busy_of(result),
            vec![
                BusyInterval {
                    calendar_id: id(CALENDAR_ID),
                    start: stamp("2026-11-27T09:30:00.000Z"),
                    end: stamp("2026-11-27T10:00:00.000Z"),
                },
                BusyInterval {
                    calendar_id: id(CALENDAR_ID),
                    start: stamp("2026-11-27T16:00:00.000Z"),
                    end: stamp("2026-11-27T16:30:00.000Z"),
                },
            ]
        );

        // A window between the two events, and one that ends where an event starts.
        for (start, end) in [
            ("2026-11-27T10:00:00.000Z", "2026-11-27T16:00:00.000Z"),
            ("2026-11-27T08:00:00.000Z", "2026-11-27T09:00:00.000Z"),
        ] {
            let (result, _) = done(read(&calendar, &read_order(availability(start, end))));
            assert_eq!(busy_of(result), Vec::new(), "{start} to {end}");
        }

        // A deleted event is left out.
        let delete = order("request-d", "effect-d", delete(FOREIGN_EVENT_ID, "1"));
        assert_eq!(dispatch(&calendar, &delete), deleted());
        let (result, _) = done(read(
            &calendar,
            &read_order(availability(
                "2026-11-27T00:00:00.000Z",
                "2026-11-28T00:00:00.000Z",
            )),
        ));
        let busy = busy_of(result);
        assert_eq!(busy.len(), 1);
        assert_eq!(busy[0].start, stamp("2026-11-27T16:00:00.000Z"));
        assert_eq!(busy[0].end, stamp("2026-11-27T17:00:00.000Z"));

        // A live event whose time does not parse is left out (R4-26).
        calendar
            .lock()
            .expect("not poisoned")
            .events
            .iter_mut()
            .find(|e| e.event_id == RESERVED)
            .expect("the created event")
            .start = event_time("2026-11-31T16:00:00+00:00");
        let (result, _) = done(read(
            &calendar,
            &read_order(availability(
                "2026-11-27T00:00:00.000Z",
                "2026-11-28T00:00:00.000Z",
            )),
        ));
        assert_eq!(busy_of(result), Vec::new());
    }

    /// e11, read: events hold only the fields the action names, `fabric_created` comes from
    /// the order's list, each has a timed span, and an event outside the window or whose time
    /// does not parse is left out.
    #[test]
    fn e11_read_events_hold_only_the_named_fields() {
        let calendar = with_created();
        let day = ("2026-11-27T00:00:00.000Z", "2026-11-28T00:00:00.000Z");
        let mut order = read_order(read_of(json!(["title"]), day.0, day.1));
        order.fabric_created = vec![(practice(), RESERVED.to_owned())];
        let (result, spans) = done(read(&calendar, &order));
        assert_eq!(
            spans,
            vec![
                ReadSpan::Timed {
                    start_ms: ms("2026-11-27T09:00:00.000Z"),
                    end_ms: ms("2026-11-27T10:00:00.000Z"),
                },
                ReadSpan::Timed {
                    start_ms: ms("2026-11-27T16:00:00.000Z"),
                    end_ms: ms("2026-11-27T17:00:00.000Z"),
                },
            ]
        );
        let title_only = |event_id: &str, title: &str, fabric_created: bool| EventView {
            event_id: reference(event_id),
            revision: reference("1"),
            calendar_id: id(CALENDAR_ID),
            fabric_created,
            occurrence: None,
            time: None,
            title: Some(ReadTitle::new(title).expect("a valid title")),
            location: None,
            description: None,
            attendees: None,
            organizer: None,
            own_response: None,
        };
        assert_eq!(
            views_of(result),
            vec![
                title_only(FOREIGN_EVENT_ID, FOREIGN_TITLE, false),
                title_only(RESERVED, "Practice test block", true),
            ]
        );

        // The provider's own flag is not used: an empty list makes every event not Fabric's.
        let order = read_order(read_of(json!(["title"]), day.0, day.1));
        let (result, _) = done(read(&calendar, &order));
        assert!(views_of(result).iter().all(|view| !view.fabric_created));

        // Every field: a text the event does not have is empty, no attendees, the owner as
        // organizer, no own response, the stored times.
        let every = json!([
            "time",
            "title",
            "location",
            "description",
            "attendees",
            "organizer",
            "own_response"
        ]);
        let order = read_order(read_of(
            every,
            "2026-11-27T16:30:00.000Z",
            "2026-11-27T18:00:00.000Z",
        ));
        let (result, spans) = done(read(&calendar, &order));
        assert_eq!(spans.len(), 1);
        assert_eq!(
            views_of(result),
            vec![EventView {
                event_id: reference(RESERVED),
                revision: reference("1"),
                calendar_id: id(CALENDAR_ID),
                fabric_created: false,
                occurrence: None,
                time: Some(EventSpan::Timed {
                    start: event_time("2026-11-27T16:00:00+00:00"),
                    end: event_time("2026-11-27T17:00:00+00:00"),
                }),
                title: Some(ReadTitle::new("Practice test block").expect("a valid title")),
                location: Some(EventLocation::new("").expect("a valid place")),
                description: Some(EventDescription::new("").expect("a valid description")),
                attendees: Some(AttendeeList::new(Vec::new()).expect("an empty list")),
                organizer: Some(Email::new(PRACTICE_OWNER).expect("a valid address")),
                own_response: None,
            }]
        );

        // A time that does not parse leaves the event out (R4-26).
        calendar.lock().expect("not poisoned").events[0].start =
            event_time("2026-11-31T09:00:00+00:00");
        let order = read_order(read_of(json!(["title"]), day.0, day.1));
        let (result, spans) = done(read(&calendar, &order));
        assert_eq!(spans.len(), 1);
        let views = views_of(result);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].event_id, reference(RESERVED));
    }

    /// e11, reconcile: C1, C2 (a proof of the wrong kind, a system digest of another action
    /// or another event) and C3 answer first; then `matches_approved` for a create, for an
    /// update that sets one member and for a delete found live, with description and location
    /// compared (R5-75); `Cancelled`; `NotFound`.
    #[test]
    fn e11_reconcile_answers_its_rows_and_reads_the_event_back() {
        let calendar = with_created();
        let done = calendar
            .provider()
            .reconcile(&reconcile_order(RESERVED, create()), in_time());
        assert_eq!(done.order_id, 5);
        assert_eq!(done.account_signal, None);
        assert_eq!(
            done.read_back,
            ReadBack::Found {
                revision: "1".to_owned(),
                matches_approved: true,
                evidence: canonical_of(&calendar, RESERVED).into_bytes(),
            }
        );

        // C1.
        let late = calendar
            .provider()
            .reconcile(&reconcile_order(RESERVED, create()), Instant::now());
        assert_eq!(late.read_back, ReadBack::Failed(transient()));
        // C2.
        let mut agent = reconcile_order(RESERVED, create());
        agent.proof = OrderProof::Agent(authorization("request-c", &create(), true));
        let mut refresh = reconcile_order(RESERVED, create());
        refresh.proof = system(&SystemAction::Refresh {
            calendar: practice(),
        });
        let mut other_event = reconcile_order(RESERVED, create());
        other_event.proof = system(&SystemAction::Reconcile {
            calendar: practice(),
            event_id: reference(FOREIGN_EVENT_ID),
        });
        // C3.
        let mut other_calendar = reconcile_order(RESERVED, create());
        other_calendar.target.calendar.calendar_id = id("other");
        other_calendar.proof = system(&SystemAction::Reconcile {
            calendar: other_calendar.target.calendar.clone(),
            event_id: reference(RESERVED),
        });
        let mut other_google_id = reconcile_order(RESERVED, create());
        other_google_id.target.provider_calendar_id = "other".to_owned();
        for refused_order in [agent, refresh, other_event, other_calendar, other_google_id] {
            assert_eq!(
                reconcile(&calendar, &refused_order),
                ReadBack::Failed(refused())
            );
        }

        // Description and location are compared too (R5-75): a create with the stored title,
        // start and end but another description or location does not match; an empty text
        // equals the absent one stored.
        let create_matches = |description: &str, location: &str| {
            let mut described = create();
            if let Action::ProposeCreate(a) = &mut described {
                a.event.description =
                    Some(EventDescription::new(description).expect("a valid description"));
                a.event.location = Some(EventLocation::new(location).expect("a valid place"));
            }
            match reconcile(&calendar, &reconcile_order(RESERVED, described)) {
                ReadBack::Found {
                    matches_approved, ..
                } => matches_approved,
                other => panic!("found, not {other:?}"),
            }
        };
        assert!(!create_matches("Another description", ""));
        assert!(!create_matches("", "Another place"));
        assert!(create_matches("", ""));

        // An update that sets the title only: the times it leaves out are not compared.
        let retitle = update_of(RESERVED, "1", json!({"title": "Moved"}));
        let sent = order("request-u", "effect-u", retitle.clone());
        assert_eq!(dispatch(&calendar, &sent), applied(RESERVED, "2"));
        let matched =
            |action: Action| match reconcile(&calendar, &reconcile_order(RESERVED, action)) {
                ReadBack::Found {
                    revision,
                    matches_approved,
                    ..
                } => {
                    assert_eq!(revision, "2");
                    matches_approved
                }
                other => panic!("found, not {other:?}"),
            };
        assert!(matched(retitle));
        assert!(!matched(update_of(
            RESERVED,
            "1",
            json!({"title": "Other"})
        )));
        assert!(!matched(update_of(
            RESERVED,
            "1",
            json!({"start": time("2026-11-27T15:00:00+00:00")})
        )));
        // An update that sets the description or the location compares that text: another
        // text does not match, and an empty one equals the absent one stored (R5-75).
        assert!(!matched(update_of(
            RESERVED,
            "1",
            json!({"description": "Not what is stored"})
        )));
        assert!(!matched(update_of(
            RESERVED,
            "1",
            json!({"location": "Not what is stored"})
        )));
        assert!(matched(update_of(
            RESERVED,
            "1",
            json!({"description": "", "location": ""})
        )));
        // The create no longer matches: its title changed.
        assert!(!matched(create()));
        // A delete found live does not match.
        assert!(!matched(delete(RESERVED, "2")));

        // Cancelled after a delete; NotFound when no event has the id.
        let delete = order("request-d", "effect-d", delete(RESERVED, "2"));
        assert_eq!(dispatch(&calendar, &delete), deleted());
        assert_eq!(
            reconcile(&calendar, &reconcile_order(RESERVED, create())),
            ReadBack::Cancelled
        );
        assert_eq!(
            reconcile(&calendar, &reconcile_order("no-such-event", create())),
            ReadBack::NotFound
        );
    }

    /// R5-75: an update that set a description and a location matches only those texts, for
    /// the update and for a create with the same title and times; a create or an update that
    /// leaves them empty no longer matches.
    #[test]
    fn e11_reconcile_compares_a_stored_description_and_location() {
        let calendar = with_created();
        let notes = update_of(
            RESERVED,
            "1",
            json!({"description": "Agenda", "location": "Room 4"}),
        );
        let sent = order("request-u", "effect-u", notes.clone());
        assert_eq!(dispatch(&calendar, &sent), applied(RESERVED, "2"));
        let matched =
            |action: Action| match reconcile(&calendar, &reconcile_order(RESERVED, action)) {
                ReadBack::Found {
                    matches_approved, ..
                } => matches_approved,
                other => panic!("found, not {other:?}"),
            };
        assert!(matched(notes));
        assert!(!matched(update_of(
            RESERVED,
            "1",
            json!({"description": "", "location": "Room 4"})
        )));
        assert!(!matched(create()));
        let mut described = create();
        if let Action::ProposeCreate(a) = &mut described {
            a.event.description = Some(EventDescription::new("Agenda").expect("a description"));
            a.event.location = Some(EventLocation::new("Room 4").expect("a place"));
        }
        assert!(matched(described));
    }

    /// R5-75: a reconcile order is checked after the target. For a change that names an event,
    /// the order's event must be the action's; for a create, the stored event must be the one
    /// the order's request created, and an id no event has is `NotFound`. A mismatch is a
    /// refusal.
    #[test]
    fn e11_reconcile_refuses_an_order_whose_event_is_not_its_actions() {
        let calendar = with_created();
        let foreign_update = update_of(FOREIGN_EVENT_ID, "1", json!({"title": "Moved"}));
        assert_eq!(
            reconcile(
                &calendar,
                &reconcile_order(RESERVED, foreign_update.clone())
            ),
            ReadBack::Failed(refused())
        );
        assert!(matches!(
            reconcile(
                &calendar,
                &reconcile_order(FOREIGN_EVENT_ID, foreign_update)
            ),
            ReadBack::Found { .. }
        ));
        assert_eq!(
            reconcile(
                &calendar,
                &reconcile_order(FOREIGN_EVENT_ID, delete(RESERVED, "1"))
            ),
            ReadBack::Failed(refused())
        );

        let mut another_request = reconcile_order(RESERVED, create());
        another_request.request_id = id("request-b");
        assert_eq!(
            reconcile(&calendar, &another_request),
            ReadBack::Failed(refused())
        );
        assert_eq!(
            reconcile(&calendar, &reconcile_order(FOREIGN_EVENT_ID, create())),
            ReadBack::Failed(refused())
        );
        assert_eq!(
            reconcile(&calendar, &reconcile_order("no-such-event", create())),
            ReadBack::NotFound
        );
        assert!(matches!(
            reconcile(&calendar, &reconcile_order(RESERVED, create())),
            ReadBack::Found {
                matches_approved: true,
                ..
            }
        ));
    }

    /// e11, list: the practice account's one calendar; another account is refused; C1 and C2
    /// answer first.
    #[test]
    fn e11_list_names_the_practice_calendar_for_the_practice_account_only() {
        let calendar = calendar();
        let done = calendar.provider().list(&list_order(ACCOUNT_ID), in_time());
        assert_eq!(done.order_id, 6);
        assert_eq!(done.account_id, id(ACCOUNT_ID));
        assert_eq!(done.account_signal, None);
        assert_eq!(
            done.answer,
            ListAnswer::Listed(vec![ListedCalendarEntry {
                provider_calendar_id: CALENDAR_ID.to_owned(),
                name: Label::new("Practice calendar (test build)").expect("a valid label"),
                access_role: "owner".to_owned(),
                is_primary: true,
                time_zone: IanaZone::new("Etc/UTC").expect("a valid zone"),
            }])
        );

        let other = calendar.provider().list(&list_order("other"), in_time());
        assert_eq!(other.account_id, id("other"));
        assert_eq!(other.answer, ListAnswer::Failed(refused()));

        // C1.
        let late = calendar
            .provider()
            .list(&list_order(ACCOUNT_ID), Instant::now());
        assert_eq!(late.answer, ListAnswer::Failed(transient()));
        // C2.
        let mut agent = list_order(ACCOUNT_ID);
        agent.proof = OrderProof::Agent(authorization("request-l", &create(), true));
        let mut refresh = list_order(ACCOUNT_ID);
        refresh.proof = system(&SystemAction::Refresh {
            calendar: practice(),
        });
        let mut other_account = list_order(ACCOUNT_ID);
        other_account.proof = system(&SystemAction::ListCalendars {
            account_id: id("other"),
        });
        for refused_order in [agent, refresh, other_account] {
            assert_eq!(
                list(&calendar, &refused_order),
                ListAnswer::Failed(refused())
            );
        }
        assert_eq!(calendar.calls(), 6);
    }

    /// e11, R4-19: with a poisoned lock, observe, read, reconcile and list answer a failed
    /// read that may pass, and nothing is counted.
    #[test]
    fn e11_a_poisoned_lock_fails_every_read_kind_as_transient() {
        let calendar = with_created();
        assert_eq!(raw_counters(&calendar), (1, 1));
        let held = calendar.clone();
        let _ = std::thread::spawn(move || {
            let _guard = held.state.lock();
            panic!("poison the practice state");
        })
        .join();
        assert_eq!(
            observe(&calendar, &observe_order(RESERVED)),
            ObserveAnswer::Failed(transient())
        );
        let order = read_order(availability(
            "2026-11-27T00:00:00.000Z",
            "2026-11-28T00:00:00.000Z",
        ));
        assert_eq!(read(&calendar, &order), ReadAnswer::Failed(transient()));
        assert_eq!(
            reconcile(&calendar, &reconcile_order(RESERVED, create())),
            ReadBack::Failed(transient())
        );
        assert_eq!(
            list(&calendar, &list_order(ACCOUNT_ID)),
            ListAnswer::Failed(transient())
        );
        // The poisoned calls counted nothing.
        assert_eq!(raw_counters(&calendar), (1, 1));
    }

    /// A copy of the seeded foreign event under `event_id`, from `start` to `end`.
    fn stored_at(calendar: &PracticeCalendar, event_id: &str, start: EventTime, end: EventTime) {
        let mut state = calendar.lock().expect("not poisoned");
        let mut stored = state.find(FOREIGN_EVENT_ID).expect("seeded").clone();
        stored.event_id = event_id.to_owned();
        stored.start = start;
        stored.end = end;
        state.events.push(stored);
    }

    /// The ids of the views of an events result.
    fn ids_of(result: ToolResult) -> Vec<ProviderRef> {
        views_of(result).into_iter().map(|v| v.event_id).collect()
    }

    /// R4-40: an event whose start is not before its end (after it, or equal) is left out of
    /// availability and of events, also inside the window.
    #[test]
    fn e11_read_leaves_out_an_event_whose_start_is_not_before_its_end() {
        let calendar = calendar();
        stored_at(
            &calendar,
            "backwards",
            event_time("2026-11-27T12:00:00+00:00"),
            event_time("2026-11-27T11:00:00+00:00"),
        );
        stored_at(
            &calendar,
            "instant",
            event_time("2026-11-27T13:00:00+00:00"),
            event_time("2026-11-27T13:00:00+00:00"),
        );
        let day = ("2026-11-27T00:00:00.000Z", "2026-11-28T00:00:00.000Z");
        let (result, _) = done(read(&calendar, &read_order(availability(day.0, day.1))));
        assert_eq!(
            busy_of(result),
            vec![BusyInterval {
                calendar_id: id(CALENDAR_ID),
                start: stamp("2026-11-27T09:00:00.000Z"),
                end: stamp("2026-11-27T10:00:00.000Z"),
            }]
        );
        let (result, spans) = done(read(
            &calendar,
            &read_order(read_of(json!(["title"]), day.0, day.1)),
        ));
        assert_eq!(ids_of(result), vec![reference(FOREIGN_EVENT_ID)]);
        assert_eq!(spans.len(), 1);
    }

    /// R4-40: a window that starts before 1970 is refused for availability and for events, and
    /// nothing is read, also an event inside it.
    #[test]
    fn e11_a_window_before_1970_is_refused_and_nothing_is_read() {
        let calendar = calendar();
        stored_at(
            &calendar,
            "early",
            event_time("1969-12-31T23:30:00+00:00"),
            event_time("1970-01-01T00:30:00+00:00"),
        );
        let invalid = ReadAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::InvalidArguments,
        });
        let (start, end) = ("1969-12-31T23:00:00.000Z", "1970-01-01T01:00:00.000Z");
        for action in [
            availability(start, end),
            read_of(json!(["title", "time"]), start, end),
        ] {
            assert_eq!(read(&calendar, &read_order(action)), invalid);
        }
        // The same event is read in a window that starts at 1970.
        let (result, _) = done(read(
            &calendar,
            &read_order(read_of(
                json!(["title"]),
                "1970-01-01T00:00:00.000Z",
                "1970-01-01T01:00:00.000Z",
            )),
        ));
        assert_eq!(ids_of(result), vec![reference("early")]);
    }

    /// R4-23: a read returns an event's times as stored, zone included, with no conversion;
    /// `fabric_created` needs the pair's calendar as well as its event id.
    #[test]
    fn e11_read_keeps_the_stored_zone_and_matches_fabric_created_by_calendar() {
        let calendar = with_created();
        let new_york = |text: &str| EventTime {
            date_time: OffsetDateTime::new(text).expect("a valid time"),
            zone: IanaZone::new("America/New_York").expect("a valid zone"),
        };
        // 16:30Z to 17:30Z.
        stored_at(
            &calendar,
            "in-new-york",
            new_york("2026-11-27T11:30:00-05:00"),
            new_york("2026-11-27T12:30:00-05:00"),
        );
        let day = ("2026-11-27T00:00:00.000Z", "2026-11-28T00:00:00.000Z");
        let (result, _) = done(read(
            &calendar,
            &read_order(read_of(json!(["time"]), day.0, day.1)),
        ));
        let view = views_of(result)
            .into_iter()
            .find(|v| v.event_id == reference("in-new-york"))
            .expect("the event in New York");
        assert_eq!(
            view.time,
            Some(EventSpan::Timed {
                start: new_york("2026-11-27T11:30:00-05:00"),
                end: new_york("2026-11-27T12:30:00-05:00"),
            })
        );

        // The created event's id under another calendar does not make it Fabric's.
        let mut order = read_order(read_of(json!(["title"]), day.0, day.1));
        order.fabric_created = vec![(
            CalendarRef {
                account_id: id(ACCOUNT_ID),
                calendar_id: id("other"),
            },
            RESERVED.to_owned(),
        )];
        let (result, _) = done(read(&calendar, &order));
        let created = views_of(result)
            .into_iter()
            .find(|v| v.event_id == reference(RESERVED))
            .expect("the created event");
        assert!(!created.fabric_created);
    }

    /// R4-26: a create is accepted as received; a start on a day its month lacks is applied
    /// and kept as text, and so is an end before the start.
    #[test]
    fn a_create_whose_times_do_not_hold_is_applied_as_received() {
        for (start, end) in [
            ("2026-02-30T10:00:00+00:00", "2026-03-01T11:00:00+00:00"),
            ("2026-11-27T17:00:00+00:00", "2026-11-27T16:00:00+00:00"),
        ] {
            let calendar = calendar();
            let mut action = create();
            if let Action::ProposeCreate(a) = &mut action {
                a.event.start = event_time(start);
                a.event.end = event_time(end);
            }
            assert_eq!(
                dispatch(&calendar, &order("request-a", "effect-a", action)),
                applied(RESERVED, "1"),
                "{start} to {end}"
            );
            let state = calendar.lock().expect("not poisoned");
            let stored = state.find(RESERVED).expect("created");
            assert_eq!(stored.start.date_time.as_str(), start);
            assert_eq!(stored.end.date_time.as_str(), end);
        }
    }

    /// The private time parser: offsets with minutes of both signs, a day change, a leap day,
    /// a day its month lacks, a time before 1970. Expected values are plain arithmetic.
    #[test]
    fn time_ms_parses_offsets_leap_days_and_times_before_1970() {
        const HOUR: i64 = 3_600_000;
        const MINUTE: i64 = 60_000;
        const DAY: i64 = 24 * HOUR;
        // Days from 1970-01-01: 56 years of 365 days and 14 leap days (1972 to 2024) to
        // 2026-01-01, then 304 days of January to October and 26 more.
        let nov_27_2026 = (56 * 365 + 14 + 304 + 26) * DAY;
        assert_eq!(nov_27_2026, 20_784 * DAY);
        // 2025-12-31 is the day before 2026-01-01, 56 * 365 + 14 days after 1970-01-01.
        let dec_31_2025 = (56 * 365 + 14 - 1) * DAY;
        // 2028-01-01 is 58 * 365 + 14 days after 1970-01-01 (the leap days of 1972 to 2024);
        // February 29 is 31 + 28 days later.
        let feb_29_2028 = (58 * 365 + 14 + 31 + 28) * DAY;
        let at = |text: &str| time_ms(&event_time(text));
        assert_eq!(
            at("2026-11-27T10:00:00+05:30"),
            Some(nov_27_2026 + 4 * HOUR + 30 * MINUTE)
        );
        assert_eq!(
            at("2026-11-27T10:00:00-09:30"),
            Some(nov_27_2026 + 19 * HOUR + 30 * MINUTE)
        );
        assert_eq!(
            at("2026-01-01T00:30:00+01:00"),
            Some(dec_31_2025 + 23 * HOUR + 30 * MINUTE)
        );
        assert_eq!(at("2028-02-29T00:00:00+00:00"), Some(feb_29_2028));
        assert_eq!(at("2026-02-29T00:00:00+00:00"), None);
        assert_eq!(at("1969-12-31T23:00:00+00:00"), Some(-3_600_000));
    }

    /// e11, R4-20: `calls()` counts one call of each method, a refused one and one past its
    /// bound included; `dispatches()` counts the dispatches only.
    #[test]
    fn e11_calls_counts_each_method() {
        let calendar = calendar();
        dispatch(&calendar, &order("request-a", "effect-a", create()));
        assert_eq!(calendar.calls(), 1);
        observe(&calendar, &observe_order(FOREIGN_EVENT_ID));
        assert_eq!(calendar.calls(), 2);
        let order = read_order(availability(
            "2026-11-27T00:00:00.000Z",
            "2026-11-28T00:00:00.000Z",
        ));
        read(&calendar, &order);
        assert_eq!(calendar.calls(), 3);
        reconcile(&calendar, &reconcile_order(RESERVED, create()));
        assert_eq!(calendar.calls(), 4);
        list(&calendar, &list_order(ACCOUNT_ID));
        assert_eq!(calendar.calls(), 5);
        // A refused order and one past its bound count too.
        list(&calendar, &list_order("other"));
        calendar
            .provider()
            .observe(&observe_order(FOREIGN_EVENT_ID), Instant::now());
        assert_eq!(calendar.calls(), 7);
        assert_eq!(calendar.dispatches(), 1);
    }
}
