//! The provider port of the broker core (phase 2 design D.2): [`GoogleProvider`] carries out
//! the core's orders with [`Google`] and maps each answer onto the port.
//!
//! This module and the link are the only parts of the crate that name the broker core, and
//! they name only its `ports` module (design 2.1; the lead's ruling on X21; `tests/fitness.rs`).
//! The system action's digest is the port's own function, never rebuilt here (R4-7).
//!
//! Every method runs three checks in order before anything is sent; the first that fails
//! answers, and nothing is sent to Google (phase 2 design E.1.4 rows C1 to C3, D.4, R4-28):
//!
//! | # | Check | Answer when it fails |
//! |---|---|---|
//! | C1 | `Instant::now() < until` | dispatch `Transient { retry_after_ms: None }`; the others `Failed(Transient { retry_after_ms: None })` |
//! | C2 | the order holds together | dispatch `Rejected { provider_rejected }`; the others `Failed(Rejected { provider_rejected })` |
//! | C3 | every target's `provider_calendar_id` is a calendar id (5.3) | as C2 |
//!
//! A refused dispatch explains itself with [`Sentence::OrderProof`] when its proof does not
//! hold (its kind, its request, its digest, not consumed), and with
//! [`Sentence::OrderMismatch`] for every other condition of C2 and for C3.
//!
//! After the checks the adapter is called with [`Deadline::Until`] of the order's `until`, so
//! every request is bounded by what is left of it when it is sent (phase 2 design B.13). A read
//! asks its flag after the checks, before its first request, and answers `Stopped` when it is
//! false (R4-27). `finished_at_ms` is the transport's clock when the method returns.
//!
//! `view` is the one method without an order. It sends nothing, so it has no bound and no
//! proof, and runs only C3 on its target.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use fabric_broker_core::ports::{
    self, AccountSignal, AccountSignalKind, AttemptDone, AttemptReport, DispatchOrder, ListAnswer,
    ListDone, ListOrder, ListedCalendarEntry, ObserveAnswer, ObserveDone, ObserveOrder, OrderProof,
    Provider, ReadDone, ReadOrder, ReadSpan, ReconcileDone, ReconcileOrder, ReturnedEvent,
    SystemAction, system_action_digest,
};
use fabric_desktop_contracts::agent::{Action, EventView};
use fabric_desktop_contracts::common::{CalendarRef, FailureCode};
use fabric_desktop_contracts::scalar::{Id, ProviderRef};

use crate::calendar::{
    CalendarListing, CalendarTarget, ChangeOrder, EventsQuery, Google, Observed, ObservedEvent,
    Span,
};
use crate::http::ids::{CalendarId, ReservedEventId};
use crate::http::{Deadline, Transport};
use crate::link::LinkParts;
use crate::oauth::GoogleAccess;
use crate::outcome::{ChangeOutcome, Notification, ReadFailure, Sentence, SideResult};
use crate::reconcile::{Effect, ReadBack};
use crate::tokens::{AccessTokens, AuthLostCause, TokenStore};
use crate::translate::{access_text, returned_view};

/// The Google Calendar provider of the broker core (phase 2 design D.2). Runs on the provider
/// worker.
pub struct GoogleProvider {
    google: Google,
    /// The transport the adapter sends with; its clock gives `finished_at_ms`.
    transport: Arc<Transport>,
}

/// Prints nothing of the tokens or the endpoints.
impl fmt::Debug for GoogleProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleProvider").finish_non_exhaustive()
    }
}

/// Why an order is refused before anything is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refused {
    /// C1: `until` has passed.
    Late,
    /// C2: the proof does not hold.
    Unproven,
    /// C2's other conditions, and C3.
    Mismatch,
}

impl Refused {
    /// The answer of a refused dispatch.
    fn attempt(self) -> AttemptReport {
        let sentence = match self {
            Refused::Late => {
                return AttemptReport::Transient {
                    retry_after_ms: None,
                };
            }
            Refused::Unproven => Sentence::OrderProof,
            Refused::Mismatch => Sentence::OrderMismatch,
        };
        AttemptReport::Rejected {
            code: FailureCode::ProviderRejected,
            explanation: sentence.explanation(),
        }
    }

    /// The failure of a refused order of a read kind.
    fn read(self) -> ports::ReadFailure {
        match self {
            Refused::Late => ports::ReadFailure::Transient {
                retry_after_ms: None,
            },
            Refused::Unproven | Refused::Mismatch => ports::ReadFailure::Rejected {
                code: FailureCode::ProviderRejected,
            },
        }
    }
}

/// C1: the order may start only before `until`.
fn in_time(until: Instant) -> Result<(), Refused> {
    if Instant::now() < until {
        Ok(())
    } else {
        Err(Refused::Late)
    }
}

/// C2 for an agent's proof: an authorization, consumed, for this request and this action.
fn agent_proof(proof: &OrderProof, request_id: &Id, action: &Action) -> Result<(), Refused> {
    match proof {
        OrderProof::Agent(authorization)
            if authorization.request_id == *request_id
                && authorization.action_digest == action.digest()
                && authorization.consumed_at.is_some() =>
        {
            Ok(())
        }
        _ => Err(Refused::Unproven),
    }
}

/// C2 for a system proof: one whose digest is the port's digest of `action`.
fn system_proof(proof: &OrderProof, action: &SystemAction) -> Result<(), Refused> {
    match proof {
        OrderProof::System { action_digest, .. }
            if *action_digest == system_action_digest(action) =>
        {
            Ok(())
        }
        _ => Err(Refused::Unproven),
    }
}

/// C2 for an effect: a changing tool whose account and calendar are the target's.
fn effect_fits(effect: &Effect, target: &CalendarRef) -> Result<(), Refused> {
    match effect.calendar() {
        Some((account, calendar))
            if effect.tool().is_some()
                && *account == target.account_id
                && *calendar == target.calendar_id =>
        {
            Ok(())
        }
        _ => Err(Refused::Mismatch),
    }
}

/// C2 for a read: the calendars of the targets are exactly the action's account with each of
/// its calendar ids, no more and no fewer. Gives the action's account.
fn read_fits(order: &ReadOrder) -> Result<&Id, Refused> {
    let (account_id, calendar_ids) = match &order.action {
        Action::CalendarAvailability(a) => (&a.account_id, &a.calendar_ids),
        Action::CalendarRead(a) => (&a.account_id, &a.calendar_ids),
        _ => return Err(Refused::Mismatch),
    };
    let named = |calendar: &CalendarRef| {
        calendar.account_id == *account_id && calendar_ids.contains(&calendar.calendar_id)
    };
    let every_target_named = order.targets.iter().all(|t| named(&t.calendar));
    let every_calendar_targeted = calendar_ids
        .iter()
        .all(|id| order.targets.iter().any(|t| t.calendar.calendar_id == *id));
    if every_target_named && every_calendar_targeted {
        Ok(account_id)
    } else {
        Err(Refused::Mismatch)
    }
}

/// C3: the port's target as the adapter's, its Google id checked (5.3).
fn target(target: &ports::CalendarTarget) -> Result<CalendarTarget, Refused> {
    Ok(CalendarTarget {
        calendar: target.calendar.clone(),
        provider_id: CalendarId::new(&target.provider_calendar_id)
            .map_err(|_| Refused::Mismatch)?,
        time_zone: target.time_zone.clone(),
        primary: target.is_primary,
    })
}

const fn notification(value: Notification) -> ports::Notification {
    match value {
        Notification::Sent => ports::Notification::Sent,
        Notification::NotRequested => ports::Notification::NotRequested,
        Notification::Unknown => ports::Notification::Unknown,
    }
}

const fn cause(value: AuthLostCause) -> ports::AuthLostCause {
    match value {
        AuthLostCause::GrantEnded => ports::AuthLostCause::GrantEnded,
        AuthLostCause::ClientRejected => ports::AuthLostCause::ClientRejected,
    }
}

/// The adapter's result for the account as the port's signal for `account`.
fn signal(account: &Id, side: Option<SideResult>) -> Option<AccountSignal> {
    side.map(|side| AccountSignal {
        account_id: account.clone(),
        kind: match side {
            SideResult::AuthLost(lost) => AccountSignalKind::AuthLost(cause(lost)),
            SideResult::AccessChanged => AccountSignalKind::AccessChanged,
        },
    })
}

/// A failed read as the port's failure, and its result for the account. The explanation is
/// dropped. `Stopped`, which only an events read gives, is Transient here: the read maps it
/// before.
fn failed(failure: ReadFailure) -> (ports::ReadFailure, Option<SideResult>) {
    match failure {
        ReadFailure::Transient { retry_after_ms } => {
            (ports::ReadFailure::Transient { retry_after_ms }, None)
        }
        ReadFailure::Rejected { code, side, .. } => (ports::ReadFailure::Rejected { code }, side),
        ReadFailure::Stopped => (
            ports::ReadFailure::Transient {
                retry_after_ms: None,
            },
            None,
        ),
    }
}

/// The observation member by member, ids, the revision and the addresses as their text.
fn observed(observation: ObservedEvent) -> ports::ObservedEvent {
    ports::ObservedEvent {
        calendar: observation.calendar,
        event_id: observation.event_id.as_str().to_owned(),
        revision: observation.revision.as_str().to_owned(),
        fabric_created: observation.fabric_created,
        recurring: observation.recurring,
        default_type: observation.default_type,
        timed: observation.timed,
        invitation: observation.invitation,
        attendees: observation
            .attendees
            .iter()
            .map(|address| address.as_str().to_owned())
            .collect(),
        occurrence_start_ms: observation.occurrence_start_ms,
    }
}

fn span(span: Span) -> ReadSpan {
    match span {
        Span::Timed { start_ms, end_ms } => ReadSpan::Timed { start_ms, end_ms },
        Span::AllDay {
            start_date,
            end_date,
        } => ReadSpan::AllDay {
            start_date,
            end_date,
        },
    }
}

/// The adapter's change outcome as the port's report. `returned` moves into the report.
fn attempt_report(outcome: ChangeOutcome) -> AttemptReport {
    match outcome {
        ChangeOutcome::Applied {
            event,
            confirmed,
            differs,
            notification: told,
            returned,
        } => AttemptReport::Applied {
            event,
            confirmed,
            notification: notification(told),
            returned: returned.map(|raw| ReturnedEvent {
                raw,
                differs: differs.iter().map(|member| member.label()).collect(),
            }),
        },
        ChangeOutcome::Transient { retry_after_ms } => AttemptReport::Transient { retry_after_ms },
        ChangeOutcome::Rejected { code, explanation } => {
            AttemptReport::Rejected { code, explanation }
        }
        ChangeOutcome::NoAnswer => AttemptReport::NoAnswer,
    }
}

impl GoogleProvider {
    /// Over any source of access tokens (the tests use fixed tokens). `transport` is the one
    /// the adapter sends with; its clock gives `finished_at_ms`.
    #[must_use]
    pub fn new(transport: Arc<Transport>, tokens: Box<dyn AccessTokens>) -> GoogleProvider {
        GoogleProvider {
            google: Google::new(Arc::clone(&transport), tokens),
            transport,
        }
    }

    /// Over the same token store and access cache as the account link (phase 2 design D.2,
    /// D.8.3): the port asks for one token store and access-token cache, and an unlink must
    /// reach the provider's cached token. The access tokens are [`GoogleAccess`] over `parts`.
    #[must_use]
    pub fn over<S: TokenStore + Clone + 'static>(parts: &LinkParts<S>) -> GoogleProvider {
        let access = GoogleAccess::new(
            Arc::clone(&parts.transport),
            Arc::clone(&parts.client),
            parts.store.clone(),
            parts.cache.clone(),
            Arc::clone(&parts.clock),
        );
        GoogleProvider::new(Arc::clone(&parts.transport), Box::new(access))
    }

    /// [`Provider::read`] with the order's flag read through `still_allowed` once after rows C1
    /// to C3, before the first request of either tool, and again before each page of an events
    /// read (R4-27): `read` passes `order.still_allowed`; a test may answer true, then false.
    pub fn read_while(
        &mut self,
        order: &ReadOrder,
        until: Instant,
        still_allowed: &dyn Fn() -> bool,
    ) -> ReadDone {
        let (answer, account_signal) = match self.read_answer(order, until, still_allowed) {
            Ok(answer) => answer,
            Err(refused) => (ports::ReadAnswer::Failed(refused.read()), None),
        };
        ReadDone {
            order_id: order.order_id,
            answer,
            finished_at_ms: self.transport.now_ms(),
            account_signal,
        }
    }

    fn attempt(
        &mut self,
        order: &DispatchOrder,
        until: Instant,
    ) -> Result<(AttemptReport, Option<AccountSignal>), Refused> {
        in_time(until)?;
        agent_proof(&order.proof, &order.request_id, &order.action)?;
        let change = ChangeOrder::new(
            order.action.clone(),
            order.provider_event_id.clone(),
            order.attempt,
        );
        effect_fits(&change.effect, &order.target.calendar)?;
        if matches!(order.action, Action::ProposeCreate(_))
            && !order
                .provider_event_id
                .as_deref()
                .is_some_and(|id| ReservedEventId::new(id).is_ok())
        {
            return Err(Refused::Mismatch);
        }
        let target = target(&order.target)?;
        let account = &order.target.calendar.account_id;
        let report = self
            .google
            .change(account, &target, &change, Deadline::Until(until));
        Ok((attempt_report(report.outcome), signal(account, report.side)))
    }

    fn observe_answer(
        &mut self,
        order: &ObserveOrder,
        until: Instant,
    ) -> Result<(ObserveAnswer, Option<AccountSignal>), Refused> {
        in_time(until)?;
        system_proof(
            &order.proof,
            &SystemAction::Refresh {
                calendar: order.target.calendar.clone(),
            },
        )?;
        let target = target(&order.target)?;
        let account = &order.target.calendar.account_id;
        let answer = match self.google.observe(
            account,
            &target,
            order.event_id.as_str(),
            order.fabric_created,
            Deadline::Until(until),
        ) {
            Ok(Observed::Found {
                observation,
                before,
                evidence,
            }) => (
                ObserveAnswer::Found {
                    event: observed(observation),
                    before: *before,
                    evidence,
                },
                None,
            ),
            Ok(Observed::Absent) => (ObserveAnswer::Absent, None),
            Err(failure) => {
                let (failure, side) = failed(failure);
                (ObserveAnswer::Failed(failure), signal(account, side))
            }
        };
        Ok(answer)
    }

    fn read_answer(
        &mut self,
        order: &ReadOrder,
        until: Instant,
        still_allowed: &dyn Fn() -> bool,
    ) -> Result<(ports::ReadAnswer, Option<AccountSignal>), Refused> {
        in_time(until)?;
        agent_proof(&order.proof, &order.request_id, &order.action)?;
        let account = read_fits(order)?;
        let targets = order
            .targets
            .iter()
            .map(target)
            .collect::<Result<Vec<_>, _>>()?;
        // The flag is asked once before the first request of either tool, so a read stopped
        // before it began sends nothing, not even a token refresh (R4-27); an events read asks
        // it again before each page.
        if !still_allowed() {
            return Ok((ports::ReadAnswer::Stopped, None));
        }
        let deadline = Deadline::Until(until);
        let read = match &order.action {
            Action::CalendarAvailability(a) => self
                .google
                .free_busy(account, &targets, &a.window, deadline)
                .map(|result| ports::ReadAnswer::Done {
                    result,
                    spans: Vec::new(),
                }),
            Action::CalendarRead(a) => {
                // The events Fabric created in the targets, by the broker's calendar id; a pair
                // of another calendar or with an id that is no provider reference is left out.
                let fabric_created = order
                    .fabric_created
                    .iter()
                    .filter(|(calendar, _)| targets.iter().any(|t| t.calendar == *calendar))
                    .filter_map(|(calendar, id)| {
                        ProviderRef::new(id.as_str())
                            .ok()
                            .map(|id| (calendar.calendar_id.clone(), id))
                    })
                    .collect();
                let query = EventsQuery {
                    targets,
                    window: a.window.clone(),
                    fields: a.fields.to_vec(),
                    fabric_created,
                };
                self.google
                    .read_events(account, &query, deadline, still_allowed)
                    .map(|read| ports::ReadAnswer::Done {
                        result: read.result,
                        spans: read.spans.into_iter().map(span).collect(),
                    })
            }
            // `read_fits` let only the two read tools through.
            _ => return Err(Refused::Mismatch),
        };
        let answer = match read {
            Ok(answer) => (answer, None),
            Err(ReadFailure::Stopped) => (ports::ReadAnswer::Stopped, None),
            Err(failure) => {
                let (failure, side) = failed(failure);
                (ports::ReadAnswer::Failed(failure), signal(account, side))
            }
        };
        Ok(answer)
    }

    fn read_back(
        &mut self,
        order: &ReconcileOrder,
        until: Instant,
    ) -> Result<(ports::ReadBack, Option<AccountSignal>), Refused> {
        in_time(until)?;
        system_proof(
            &order.proof,
            &SystemAction::Reconcile {
                calendar: order.target.calendar.clone(),
                event_id: order.event_id.clone(),
            },
        )?;
        // For a create the order's event is the reserved id, bound by the proof's digest only.
        let reserved = matches!(order.action, Action::ProposeCreate(_))
            .then(|| order.event_id.as_str().to_owned());
        let effect = Effect::new(order.action.clone(), reserved);
        effect_fits(&effect, &order.target.calendar)?;
        // The event read is the order's: the text only; an id of the wrong form is answered by
        // `reconcile_read` (5.3).
        if let Some(event) = effect.event_reference()
            && event.as_str() != order.event_id.as_str()
        {
            return Err(Refused::Mismatch);
        }
        let target = target(&order.target)?;
        let account = &order.target.calendar.account_id;
        let answer =
            match self
                .google
                .reconcile_read(account, &target, &effect, Deadline::Until(until))
            {
                Ok(ReadBack::Found {
                    revision,
                    matches,
                    evidence,
                }) => (
                    ports::ReadBack::Found {
                        revision: revision.as_str().to_owned(),
                        matches_approved: matches,
                        evidence,
                    },
                    None,
                ),
                Ok(ReadBack::Cancelled) => (ports::ReadBack::Cancelled, None),
                Ok(ReadBack::NotFound) => (ports::ReadBack::NotFound, None),
                Err(failure) => {
                    let (failure, side) = failed(failure);
                    (ports::ReadBack::Failed(failure), signal(account, side))
                }
            };
        Ok(answer)
    }

    fn list_answer(
        &mut self,
        order: &ListOrder,
        until: Instant,
    ) -> Result<(ListAnswer, Option<AccountSignal>), Refused> {
        in_time(until)?;
        system_proof(
            &order.proof,
            &SystemAction::ListCalendars {
                account_id: order.account_id.clone(),
            },
        )?;
        let account = &order.account_id;
        let answer = match self.google.list_calendars(account, Deadline::Until(until)) {
            Ok(CalendarListing::Listed(entries)) => (
                ListAnswer::Listed(
                    entries
                        .into_iter()
                        .map(|entry| ListedCalendarEntry {
                            provider_calendar_id: entry.provider_id.as_str().to_owned(),
                            name: entry.name,
                            access_role: access_text(entry.access).to_owned(),
                            is_primary: entry.primary,
                            time_zone: entry.time_zone,
                        })
                        .collect(),
                ),
                None,
            ),
            Ok(CalendarListing::TooMany) => (ListAnswer::TooMany, None),
            Err(failure) => {
                let (failure, side) = failed(failure);
                (ListAnswer::Failed(failure), signal(account, side))
            }
        };
        Ok(answer)
    }
}

impl Provider for GoogleProvider {
    /// Rows C1 to C3, then the one change of [`Google::change`].
    fn dispatch(&mut self, order: &DispatchOrder, until: Instant) -> AttemptDone {
        let (report, account_signal) = self
            .attempt(order, until)
            .unwrap_or_else(|refused| (refused.attempt(), None));
        AttemptDone {
            order_id: order.order_id,
            request_id: order.request_id.clone(),
            effect_id: order.effect_id.clone(),
            attempt: order.attempt,
            report,
            finished_at_ms: self.transport.now_ms(),
            account_signal,
        }
    }

    /// Rows C1 to C3, then [`Google::observe`].
    fn observe(&mut self, order: &ObserveOrder, until: Instant) -> ObserveDone {
        let (answer, account_signal) = self
            .observe_answer(order, until)
            .unwrap_or_else(|refused| (ObserveAnswer::Failed(refused.read()), None));
        ObserveDone {
            order_id: order.order_id,
            answer,
            finished_at_ms: self.transport.now_ms(),
            account_signal,
        }
    }

    /// Rows C1 to C3, the order's flag, then [`Google::free_busy`] or [`Google::read_events`],
    /// asking the flag again before each page.
    fn read(&mut self, order: &ReadOrder, until: Instant) -> ReadDone {
        let flag = Arc::clone(&order.still_allowed);
        self.read_while(order, until, &move || flag.load(Ordering::SeqCst))
    }

    /// Rows C1 to C3, then [`Google::reconcile_read`].
    fn reconcile(&mut self, order: &ReconcileOrder, until: Instant) -> ReconcileDone {
        let (read_back, account_signal) = self
            .read_back(order, until)
            .unwrap_or_else(|refused| (ports::ReadBack::Failed(refused.read()), None));
        ReconcileDone {
            order_id: order.order_id,
            read_back,
            finished_at_ms: self.transport.now_ms(),
            account_signal,
        }
    }

    /// Rows C1 and C2 (a list has no target), then [`Google::list_calendars`].
    fn list(&mut self, order: &ListOrder, until: Instant) -> ListDone {
        let (answer, account_signal) = self
            .list_answer(order, until)
            .unwrap_or_else(|refused| (ListAnswer::Failed(refused.read()), None));
        ListDone {
            order_id: order.order_id,
            account_id: order.account_id.clone(),
            answer,
            finished_at_ms: self.transport.now_ms(),
            account_signal,
        }
    }

    /// The owner's view of an event Google returned (R5-55): row C3 on the target, then
    /// `returned_view`. It has no order, so no bound and no proof; it sends nothing. `None`
    /// when the target's calendar id is not one, or when the bytes give no view.
    fn view(&mut self, calendar: &ports::CalendarTarget, raw: &[u8]) -> Option<EventView> {
        returned_view(raw, &target(calendar).ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The provider is sent to the provider worker.
    #[test]
    fn the_provider_is_send() {
        fn send<T: Send>() {}
        send::<GoogleProvider>();
    }

    /// PD27: the refusals' sentences are fixed and distinct.
    #[test]
    fn a_refused_dispatch_names_the_proof_or_the_order() {
        let text = |refused: Refused| match refused.attempt() {
            AttemptReport::Rejected { code, explanation } => {
                assert_eq!(code, FailureCode::ProviderRejected);
                explanation.as_str().to_owned()
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(
            text(Refused::Unproven),
            "The order does not match its proof."
        );
        assert_eq!(
            text(Refused::Mismatch),
            "The order does not fit its calendar."
        );
        assert_eq!(
            Refused::Late.attempt(),
            AttemptReport::Transient {
                retry_after_ms: None
            }
        );
    }
}
