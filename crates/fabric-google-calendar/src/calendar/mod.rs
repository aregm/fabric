//! The Calendar operations (design section 6, and the read of section 7).
//!
//! [`Google`] is made from a shared [`Transport`] and the [`AccessTokens`] through which every
//! call gets the token of its own account. Its only clock is the transport's (6.10). Its
//! operations:
//!
//! - [`Google::list_calendars`] (6.2), every page, at most 250 calendars and 20 pages; past
//!   either it is [`CalendarListing::TooMany`] (W5-17).
//! - [`Google::free_busy`] (6.3).
//! - [`Google::read_events`] (6.4): every page of every calendar in one order, asking
//!   `still_allowed` before each page (PD35), with one [`Span`] per event beside the result
//!   (18.7 point 4).
//! - [`Google::observe`] (6.5).
//! - [`Google::change`] (6.6 to 6.8): at most one changing request per order (PD13).
//! - [`Google::reconcile_read`] (section 7).
//!
//! Rules every operation keeps: no request names `primary` (PD22); every calendar is named by
//! the id a calendar list returned, through a [`CalendarTarget`] (PO1); every call uses the
//! token of the account it was given and only it (6.1); a 401 drops the cached token and is
//! Transient (3.8); ids and revisions are checked before any request (5.3, PD32). Nothing an
//! operation returns carries Google's text other than event content in a read result or a
//! before-image.

mod change;
mod events;
mod freebusy;
mod list;

pub use list::MAX_LIST_PAGES;

use std::fmt;
use std::sync::Arc;

use fabric_desktop_contracts::agent::{Action, EventView, ToolResult};
use fabric_desktop_contracts::common::{
    CalendarAccess, CalendarRef, EventField, FailureCode, Window,
};
use fabric_desktop_contracts::scalar::{Date, Email, IanaZone, Id, Label, ProviderRef};
use serde_json::Value;

use crate::http::ids::CalendarId;
use crate::http::{Answer, Deadline, Exchange, Request, Transport};
use crate::outcome::{
    ReadFailure, ReadKind, ReadRefusal, Refusal, Sentence, read_access_failure, read_refusal,
};
use crate::reconcile::{Effect, EffectIds};
use crate::secret::Secret;
use crate::tokens::AccessTokens;

/// One calendar as an order names it (PO1): the broker's reference, Google's id from the
/// calendar list, the calendar's zone, and whether it is the account's primary calendar. The
/// core resolves it under the account the action names (section 8).
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarTarget {
    /// The broker's account and calendar ids.
    pub calendar: CalendarRef,
    /// Google's calendar id, from a calendar list (5.3).
    pub provider_id: CalendarId,
    /// The calendar's zone; every events read names it (PD33).
    pub time_zone: IanaZone,
    /// Whether this is the account's primary calendar (6.1, PD31).
    pub primary: bool,
}

/// Prints whether the calendar is primary; never an id or an address (PD27).
impl fmt::Debug for CalendarTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarTarget")
            .field("primary", &self.primary)
            .finish_non_exhaustive()
    }
}

/// One usable entry of an account's calendar list (6.2).
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarListEntry {
    /// Google's calendar id.
    pub provider_id: CalendarId,
    /// `summaryOverride`, else `summary`, cut to 200 characters; "(no name)" when empty.
    pub name: Label,
    /// Whether it is the account's primary calendar.
    pub primary: bool,
    /// The calendar's zone.
    pub time_zone: IanaZone,
    /// The contract's access (6.2, PD26).
    pub access: CalendarAccess,
}

impl CalendarListEntry {
    /// Whether the account may change events there through Fabric: `owner` or `writer` (6.2,
    /// PD26).
    #[must_use]
    pub fn writable(&self) -> bool {
        matches!(self.access, CalendarAccess::Owner | CalendarAccess::Writer)
    }
}

/// Prints the access and the flags; never the id or the name.
impl fmt::Debug for CalendarListEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarListEntry")
            .field("access", &self.access)
            .field("primary", &self.primary)
            .finish_non_exhaustive()
    }
}

/// The answer to a calendar list (6.2; W5-17).
#[derive(Clone, PartialEq, Eq)]
pub enum CalendarListing {
    /// Every usable entry of the account's list; no two name one Google calendar id (6.2, RK27).
    Listed(Vec<CalendarListEntry>),
    /// More than 250 calendars or more than 20 pages: no entry is given, since a cut list
    /// would look like lost calendars (PD23, 18.6, CO7).
    TooMany,
}

/// Prints the case and the number of entries; never an id or a name (PD27).
impl fmt::Debug for CalendarListing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CalendarListing::Listed(entries) => {
                f.debug_tuple("Listed").field(&entries.len()).finish()
            }
            CalendarListing::TooMany => f.write_str("TooMany"),
        }
    }
}

/// What a read order asks for (6.4, PO3): the calendars, the window, the granted fields and the
/// events Fabric created in those calendars, as pairs of the broker's calendar id and Google's
/// event id (PD19).
#[derive(Clone)]
pub struct EventsQuery {
    /// The calendars, in the order the result lists them.
    pub targets: Vec<CalendarTarget>,
    /// The half-open window.
    pub window: Window,
    /// The granted fields.
    pub fields: Vec<EventField>,
    /// The events Fabric created: (broker calendar id, event id).
    pub fabric_created: std::collections::BTreeSet<(Id, ProviderRef)>,
}

/// Prints counts only.
impl fmt::Debug for EventsQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventsQuery")
            .field("targets", &self.targets.len())
            .field("fields", &self.fields)
            .field("fabric_created", &self.fabric_created.len())
            .finish_non_exhaustive()
    }
}

/// Where one event of a read lies (6.4; 18.7 point 4), so that the core can check the window
/// itself. Built from the occurrence's own `start` and `end`, never from
/// `originalStartTime`, with no widening and no zone arithmetic. It is given beside the read's
/// result whatever fields were granted; the result itself shows a time only with `time`
/// (PD24).
#[derive(Clone, PartialEq, Eq)]
pub enum Span {
    /// Google's `dateTime` of `start` and `end`, as UTC milliseconds.
    Timed {
        /// The start.
        start_ms: i64,
        /// The end.
        end_ms: i64,
    },
    /// Google's `date` of `start` and `end` exactly; the end is exclusive, as Google has it.
    AllDay {
        /// The first day.
        start_date: Date,
        /// The day after the last.
        end_date: Date,
    },
}

/// Prints the kind only; never a time.
impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Span::Timed { .. } => f.write_str("Timed"),
            Span::AllDay { .. } => f.write_str("AllDay"),
        }
    }
}

/// The answer to a read order (6.4): the contract's result and, beside it, one [`Span`] per
/// event in the result's order (18.7 point 4).
#[derive(Clone, PartialEq)]
pub struct EventsRead {
    /// The result for the agent, with the granted fields only (PD24).
    pub result: ToolResult,
    /// One span per event of `result`, in its order.
    pub spans: Vec<Span>,
}

/// Prints counts only.
impl fmt::Debug for EventsRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let events = match &self.result {
            ToolResult::Events { events, .. } => events.len(),
            _ => 0,
        };
        f.debug_struct("EventsRead")
            .field("events", &events)
            .field("spans", &self.spans.len())
            .finish()
    }
}

/// The observation of one event (6.5). It mirrors `ObservedEvent` of the broker core's port, to
/// which the provider maps it member by member (phase 2 design D.2).
#[derive(Clone, PartialEq, Eq)]
pub struct ObservedEvent {
    /// The event's calendar (the broker's reference).
    pub calendar: CalendarRef,
    /// Google's `id`, verbatim.
    pub event_id: ProviderRef,
    /// Google's `etag`, verbatim.
    pub revision: ProviderRef,
    /// Whether Fabric created it (the store's record, PD19), as the order said.
    pub fabric_created: bool,
    /// `recurrence` or `recurringEventId` present.
    pub recurring: bool,
    /// `eventType` absent or `default`.
    pub default_type: bool,
    /// `start.dateTime` present.
    pub timed: bool,
    /// An own entry exists (6.1) and `organizer.self` is not true.
    pub invitation: bool,
    /// Every attendee address except the own entry's, as written, the domain in lower case.
    pub attendees: Vec<Email>,
    /// `originalStartTime.dateTime` of an occurrence, as UTC milliseconds; absent for an
    /// occurrence of an all-day series.
    pub occurrence_start_ms: Option<i64>,
}

/// Prints the flags and counts; never an id, an address or a revision.
impl fmt::Debug for ObservedEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObservedEvent")
            .field("fabric_created", &self.fabric_created)
            .field("recurring", &self.recurring)
            .field("default_type", &self.default_type)
            .field("timed", &self.timed)
            .field("invitation", &self.invitation)
            .field("attendees", &self.attendees.len())
            .field("occurrence", &self.occurrence_start_ms.is_some())
            .finish_non_exhaustive()
    }
}

/// The answer to an observe order (6.5, PO2).
#[derive(Clone, PartialEq, Eq)]
pub enum Observed {
    /// The event, and a view with every content field for the owner's card only.
    Found {
        /// The observation.
        observation: ObservedEvent,
        /// The before-image (`private.before`), boxed: it is large beside `Absent`.
        before: Box<EventView>,
        /// The body of the GET exactly as received, uncut, under the large read bound: the
        /// raw event as evidence (18.7 point 3; W5-13).
        evidence: Vec<u8>,
    },
    /// 404, 410, or `status: cancelled`.
    Absent,
}

/// Prints the case, the observation's flags and the length of the evidence; never content.
impl fmt::Debug for Observed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Observed::Found {
                observation,
                evidence,
                ..
            } => f
                .debug_struct("Found")
                .field("observation", observation)
                .field("evidence_bytes", &evidence.len())
                .finish_non_exhaustive(),
            Observed::Absent => f.write_str("Absent"),
        }
    }
}

/// One changing order (6.6 to 6.8, PD13): the approved effect and the attempt number. A retry
/// is a new order from the core with the next attempt number (PLAN 5).
#[derive(Clone, PartialEq, Eq)]
pub struct ChangeOrder {
    /// The approved action and, for a create, the reserved id.
    pub effect: Effect,
    /// 1 for the first attempt. The adapter does not act on it; it is carried for the record.
    pub attempt: u32,
}

impl ChangeOrder {
    /// An order for `action`, with the reserved id of a create.
    #[must_use]
    pub fn new(action: Action, reserved_id: Option<String>, attempt: u32) -> ChangeOrder {
        ChangeOrder {
            effect: Effect::new(action, reserved_id),
            attempt,
        }
    }
}

/// Prints the effect's tool and the attempt.
impl fmt::Debug for ChangeOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChangeOrder")
            .field("effect", &self.effect)
            .field("attempt", &self.attempt)
            .finish()
    }
}

/// The Google Calendar adapter's Calendar half (section 6).
pub struct Google {
    transport: Arc<Transport>,
    tokens: Box<dyn AccessTokens>,
}

/// Prints nothing of the tokens or the endpoints.
impl fmt::Debug for Google {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Google").finish_non_exhaustive()
    }
}

/// A 2xx answer of a read, as JSON; or the refusal of an event read that means "absent".
pub(crate) enum ReadAnswer {
    /// The JSON body of a 2xx answer.
    Body(Value),
    /// 404 or 410 on an event.
    Absent,
}

impl Google {
    /// The adapter over `transport`, getting each account's access token from `tokens`. The
    /// transport's clock gives `observed_at` and the deadline rule of 6.10, so the rule and the
    /// transport's own timing of a request never disagree.
    #[must_use]
    pub fn new(transport: Arc<Transport>, tokens: Box<dyn AccessTokens>) -> Google {
        Google { transport, tokens }
    }

    fn now_ms(&self) -> u64 {
        self.transport.now_ms()
    }

    /// The account's access token for a read.
    pub(crate) fn read_token(
        &mut self,
        account: &Id,
        deadline: Deadline,
    ) -> Result<Secret, ReadFailure> {
        self.tokens
            .access_token(account, deadline)
            .map_err(read_access_failure)
    }

    /// Sends one read with the account's token and classifies its answer as 6.10 for a read.
    /// A 2xx whose body is not readable JSON is no usable answer: Transient.
    pub(crate) fn send_read(
        &mut self,
        account: &Id,
        token: &Secret,
        request: Request,
        deadline: Deadline,
        kind: ReadKind,
    ) -> Result<ReadAnswer, ReadFailure> {
        self.send_read_keeping(account, token, request, deadline, kind, false)
            .map(|(answer, _)| answer)
    }

    /// [`Google::send_read`], and with `keep_raw` a copy of the body of a 2xx answer exactly
    /// as received (W5-13). Only the single-event reads that give evidence keep it: a list page
    /// may be 4 MiB and is never copied.
    pub(crate) fn send_read_keeping(
        &mut self,
        account: &Id,
        token: &Secret,
        request: Request,
        deadline: Deadline,
        kind: ReadKind,
        keep_raw: bool,
    ) -> Result<(ReadAnswer, Option<Vec<u8>>), ReadFailure> {
        let Ok(request) = request.bearer(token) else {
            return Err(ReadFailure::transient());
        };
        let answer = match self.transport.send(request, deadline) {
            Exchange::NothingSent(_) | Exchange::SentUnanswered(_) => {
                return Err(ReadFailure::transient());
            }
            Exchange::Answer(answer) => answer,
        };
        let read = self.read_answer(account, &answer, kind)?;
        let raw = (keep_raw && matches!(read, ReadAnswer::Body(_))).then(|| answer.body().to_vec());
        Ok((read, raw))
    }

    fn read_answer(
        &mut self,
        account: &Id,
        answer: &Answer,
        kind: ReadKind,
    ) -> Result<ReadAnswer, ReadFailure> {
        if answer.is_success() {
            return answer
                .json()
                .map(ReadAnswer::Body)
                .map_err(|_| ReadFailure::transient());
        }
        if answer.status() == 401 {
            self.tokens.drop_cached(account);
        }
        match read_refusal(kind, Refusal::of(answer)) {
            ReadRefusal::Absent => Ok(ReadAnswer::Absent),
            ReadRefusal::Failed(failure) => Err(failure),
        }
    }
}

/// The one check of an order that names an effect, shared by [`Google::change`] and
/// [`Google::reconcile_read`], before any request: the effect must name `account` and the
/// target's calendar, the target must belong to `account` (otherwise the order-mismatch
/// sentence), and its ids must pass 5.3 ([`Effect::checked_ids`]).
pub(crate) fn check_effect(
    account: &Id,
    target: &CalendarTarget,
    effect: &Effect,
) -> Result<EffectIds, Sentence> {
    let Some((effect_account, effect_calendar)) = effect.calendar() else {
        return Err(Sentence::OrderMismatch);
    };
    if effect_account != account
        || &target.calendar.account_id != account
        || effect_calendar != &target.calendar.calendar_id
    {
        return Err(Sentence::OrderMismatch);
    }
    effect.checked_ids()
}

/// Checks that every target belongs to `account`; otherwise the order is refused before any
/// request.
pub(crate) fn check_targets(account: &Id, targets: &[&CalendarTarget]) -> Result<(), ReadFailure> {
    if targets.iter().all(|t| &t.calendar.account_id == account) {
        Ok(())
    } else {
        Err(ReadFailure::rejected(
            FailureCode::InvalidArguments,
            Sentence::OrderMismatch,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PD27: a listing prints its case and the number of entries only.
    #[test]
    fn debug_of_a_listing_prints_no_id_or_name() {
        let entry = CalendarListEntry {
            provider_id: CalendarId::new("secret@example.com").expect("valid"),
            name: Label::new("Secret team").expect("valid"),
            primary: true,
            time_zone: IanaZone::new("Europe/Berlin").expect("valid"),
            access: CalendarAccess::Owner,
        };
        let text = format!("{:?}", CalendarListing::Listed(vec![entry]));
        assert_eq!(text, "Listed(1)");
        assert_eq!(format!("{:?}", CalendarListing::TooMany), "TooMany");
    }
}
