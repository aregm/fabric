//! The provider of the broker core's port against the fake (phase 2 design D.2, D.4, E.1.4
//! rows C1 to C3, R4-17, R4-27, R4-28): the three checks before anything is sent, one good path
//! per method with its mapping member by member, and the account signals.
//!
//! Every order that reaches the fake carries a proof that passes C2; every refused order is
//! checked to have sent nothing, so every request the fake logs belongs to an order whose proof
//! held (D.4).

// The loopback endpoints and `ManualClock` exist only in debug builds (PD2).
#![cfg(debug_assertions)]

mod calendar_common;
mod oauth_common;

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use calendar_common::{
    Person, World, ZONE, create, create_with, delete, event_ref, put, reserved, timed, window,
};
use fabric_broker_core::ports::{
    self, AccountSignal, AccountSignalKind, AttemptReport, DispatchOrder, ListAnswer, ListOrder,
    ObserveAnswer, ObserveOrder, OrderProof, Provider, ReadAnswer, ReadOrder, ReadSpan,
    ReconcileOrder, SystemAction, system_action_digest,
};
use fabric_desktop_contracts::agent::{
    Action, CalendarAvailabilityArguments, CalendarReadArguments, ToolResult,
};
use fabric_desktop_contracts::common::{
    CalendarIds, CalendarRef, EventField, EventFields, FailureCode, SendUpdates,
};
use fabric_desktop_contracts::decode_record;
use fabric_desktop_contracts::owner::Authorization;
use fabric_desktop_contracts::scalar::{IanaZone, Id, ProviderRef, Task};
use fabric_google_calendar::calendar::CalendarTarget;
use fabric_google_calendar::http::Transport;
use fabric_google_calendar::time::parse_rfc3339_ms;
use fabric_google_calendar::{Clock, Endpoints, GoogleProvider};
use fabric_google_fake::{CalendarEntry, Fault, FaultAction};
use serde_json::json;

/// A bound in time (R4-17).
fn in_time() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn id(text: &str) -> Id {
    Id::new(text).expect("a valid test id")
}

/// The provider over the world's fake, clock and tokens.
fn provider(world: &World) -> GoogleProvider {
    let transport = Transport::new(
        Endpoints::loopback(world.fake.port()),
        Arc::new(world.clock.clone()),
    )
    .expect("a loopback transport");
    GoogleProvider::new(Arc::new(transport), Box::new(world.tokens.clone()))
}

/// The adapter's target as the core resolves it for the port.
fn port_target(target: &CalendarTarget) -> ports::CalendarTarget {
    ports::CalendarTarget {
        calendar: target.calendar.clone(),
        provider_calendar_id: target.provider_id.as_str().to_owned(),
        time_zone: target.time_zone.clone(),
        is_primary: target.primary,
    }
}

/// An agent's authorization for `action` in request `request`, consumed or not.
fn authorization(request: &str, action: &Action, consumed: bool) -> Authorization {
    let bytes = serde_json::to_vec(&json!({
        "profile": "fabric-broker-authorization/1",
        "authorization_id": "authorization-1",
        "request_id": request,
        "agent_id": "agent-1",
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

fn agent_proof(request: &str, action: &Action) -> OrderProof {
    OrderProof::Agent(authorization(request, action, true))
}

fn system_proof(action: &SystemAction) -> OrderProof {
    OrderProof::System {
        proof_id: id("system-proof-1"),
        action_digest: system_action_digest(action),
    }
}

/// A dispatch order whose proof holds.
fn dispatch_order(
    target: &CalendarTarget,
    action: Action,
    reserved: Option<String>,
) -> DispatchOrder {
    DispatchOrder {
        order_id: 7,
        request_id: id("request-1"),
        effect_id: id("effect-1"),
        attempt: 2,
        proof: agent_proof("request-1", &action),
        action,
        target: port_target(target),
        provider_event_id: reserved,
        deadline_ms: 0,
    }
}

fn observe_order(target: &CalendarTarget, event_id: &str) -> ObserveOrder {
    ObserveOrder {
        order_id: 8,
        request_id: id("request-1"),
        target: port_target(target),
        event_id: ProviderRef::new(event_id).expect("an event id"),
        fabric_created: false,
        proof: system_proof(&SystemAction::Refresh {
            calendar: target.calendar.clone(),
        }),
        deadline_ms: 0,
    }
}

fn availability(targets: &[&CalendarTarget]) -> Action {
    Action::CalendarAvailability(CalendarAvailabilityArguments {
        account_id: targets[0].calendar.account_id.clone(),
        calendar_ids: CalendarIds::new(
            targets
                .iter()
                .map(|t| t.calendar.calendar_id.clone())
                .collect(),
        )
        .expect("calendar ids"),
        window: window(),
        task: Task::new("a test").expect("a task"),
    })
}

fn events_read(targets: &[&CalendarTarget], fields: &[EventField]) -> Action {
    Action::CalendarRead(CalendarReadArguments {
        account_id: targets[0].calendar.account_id.clone(),
        calendar_ids: CalendarIds::new(
            targets
                .iter()
                .map(|t| t.calendar.calendar_id.clone())
                .collect(),
        )
        .expect("calendar ids"),
        window: window(),
        fields: EventFields::new(fields.to_vec()).expect("fields"),
        task: Task::new("a test").expect("a task"),
    })
}

/// A read order for `action` over `targets`, its proof holding.
fn read_order(targets: &[&CalendarTarget], action: Action) -> ReadOrder {
    ReadOrder {
        order_id: 9,
        request_id: id("request-1"),
        targets: targets.iter().map(|t| port_target(t)).collect(),
        proof: agent_proof("request-1", &action),
        action,
        fabric_created: Vec::new(),
        still_allowed: Arc::new(AtomicBool::new(true)),
        deadline_ms: 0,
    }
}

fn reconcile_order(target: &CalendarTarget, event_id: &str, action: Action) -> ReconcileOrder {
    let event_id = ProviderRef::new(event_id).expect("an event id");
    ReconcileOrder {
        order_id: 10,
        request_id: id("request-1"),
        effect_id: id("effect-1"),
        target: port_target(target),
        proof: system_proof(&SystemAction::Reconcile {
            calendar: target.calendar.clone(),
            event_id: event_id.clone(),
        }),
        event_id,
        action,
        approved_revision: None,
        deadline_ms: 0,
    }
}

fn list_order(account: &Id) -> ListOrder {
    ListOrder {
        order_id: 11,
        account_id: account.clone(),
        proof: system_proof(&SystemAction::ListCalendars {
            account_id: account.clone(),
        }),
        deadline_ms: 0,
    }
}

fn refused(explanation: &str) -> AttemptReport {
    AttemptReport::Rejected {
        code: FailureCode::ProviderRejected,
        explanation: fabric_desktop_contracts::scalar::Explanation::new(explanation)
            .expect("an explanation"),
    }
}

/// The core's bound on a view in canonical form (its `MAX_BEFORE_VIEW_BYTES`). Written out,
/// because the adapter names the core only through `ports`, and the bound is not there.
const CORE_MAX_VIEW_BYTES: usize = 393_216;

/// The size of a view in canonical form.
fn canonical_len(view: &fabric_desktop_contracts::agent::EventView) -> usize {
    fabric_desktop_contracts::canonical(&serde_json::to_value(view).expect("a view serializes"))
        .len()
}

const PROOF: &str = "The order does not match its proof.";
const MISMATCH: &str = "The order does not fit its calendar.";

fn read_refused() -> ports::ReadFailure {
    ports::ReadFailure::Rejected {
        code: FailureCode::ProviderRejected,
    }
}

fn read_late() -> ports::ReadFailure {
    ports::ReadFailure::Transient {
        retry_after_ms: None,
    }
}

/// A world with alice, a meeting on her primary calendar to which she is invited, and the
/// meeting's id and etag.
fn with_meeting() -> (World, Person, String, String) {
    let (world, alice) = World::with_alice();
    let (event_id, etag) = put(
        &world,
        &alice.primary,
        json!({
            "id": "meeting1", "summary": "Board",
            "start": {"dateTime": "2026-11-20T09:00:00+01:00", "timeZone": ZONE},
            "end": {"dateTime": "2026-11-20T10:00:00+01:00", "timeZone": ZONE},
            "organizer": {"email": "carol@example.com"},
            "attendees": [
                {"email": "alice@example.com", "self": true, "responseStatus": "needsAction"},
                {"email": "carol@example.com", "organizer": true, "responseStatus": "accepted"},
            ],
        }),
    );
    (world, alice, event_id, etag)
}

/// The body of the last answer the fake sent.
fn last_answer_body(world: &World) -> Vec<u8> {
    world
        .fake
        .log()
        .last()
        .and_then(|request| request.answer_body.clone())
        .expect("an answer")
}

/// C1 for each of the five methods: a bound already reached answers as the table and sends
/// nothing, whatever the order's `deadline_ms` says (R4-17).
#[test]
fn c1_a_passed_bound_starts_no_order() {
    let (world, alice, event_id, etag) = with_meeting();
    let mut provider = provider(&world);
    let p = &alice.primary;

    let mut order = dispatch_order(p, create(p), Some(reserved(1)));
    order.deadline_ms = u64::MAX;
    let done = provider.dispatch(&order, Instant::now());
    assert_eq!(
        done.report,
        AttemptReport::Transient {
            retry_after_ms: None
        }
    );
    assert_eq!(done.account_signal, None);

    let done = provider.observe(&observe_order(p, &event_id), Instant::now());
    assert_eq!(done.answer, ObserveAnswer::Failed(read_late()));

    let done = provider.read(&read_order(&[p], availability(&[p])), Instant::now());
    assert_eq!(done.answer, ReadAnswer::Failed(read_late()));

    let action = delete(p, event_ref(&event_id, &etag), SendUpdates::None);
    let done = provider.reconcile(&reconcile_order(p, &event_id, action), Instant::now());
    assert_eq!(done.read_back, ports::ReadBack::Failed(read_late()));

    let done = provider.list(&list_order(&alice.id), Instant::now());
    assert_eq!(done.answer, ListAnswer::Failed(read_late()));

    assert!(world.fake.log().is_empty(), "nothing was sent");
}

/// C1 answers first: for each of the five methods, an order that is late and whose proof does
/// not hold answers as C1, not as C2, and nothing is sent (phase 2 design E.1.4).
#[test]
fn c1_answers_before_c2_for_a_late_order_whose_proof_does_not_hold() {
    let (world, alice, event_id, etag) = with_meeting();
    let mut provider = provider(&world);
    let p = &alice.primary;
    let refresh = system_proof(&SystemAction::Refresh {
        calendar: p.calendar.clone(),
    });

    let mut order = dispatch_order(p, create(p), Some(reserved(1)));
    order.proof = refresh.clone();
    let done = provider.dispatch(&order, Instant::now());
    assert_eq!(
        done.report,
        AttemptReport::Transient {
            retry_after_ms: None
        }
    );
    assert_eq!(done.account_signal, None);

    let mut order = observe_order(p, &event_id);
    order.proof = agent_proof("request-1", &create(p));
    let done = provider.observe(&order, Instant::now());
    assert_eq!(done.answer, ObserveAnswer::Failed(read_late()));

    let mut order = read_order(&[p], availability(&[p]));
    order.proof = refresh;
    let done = provider.read(&order, Instant::now());
    assert_eq!(done.answer, ReadAnswer::Failed(read_late()));

    let action = delete(p, event_ref(&event_id, &etag), SendUpdates::None);
    let mut order = reconcile_order(p, &event_id, action.clone());
    order.proof = agent_proof("request-1", &action);
    let done = provider.reconcile(&order, Instant::now());
    assert_eq!(done.read_back, ports::ReadBack::Failed(read_late()));

    let mut order = list_order(&alice.id);
    order.proof = agent_proof("request-1", &create(p));
    let done = provider.list(&order, Instant::now());
    assert_eq!(done.answer, ListAnswer::Failed(read_late()));

    assert!(world.fake.log().is_empty(), "nothing was sent");
}

/// C2 for a dispatch: each condition answers Rejected `provider_rejected` with its sentence,
/// and nothing is sent.
#[test]
fn c2_a_dispatch_that_does_not_hold_together_is_refused() {
    let (mut world, alice) = World::with_alice();
    let other = world.calendar(
        &alice,
        CalendarEntry::new("team@group.calendar.google.com", "owner").time_zone(ZONE),
    );
    let mut provider = provider(&world);
    let p = &alice.primary;
    let action = create(p);
    let good = dispatch_order(p, action.clone(), Some(reserved(1)));

    let mut cases: Vec<(&str, DispatchOrder, &str)> = Vec::new();
    let mut order = good.clone();
    order.proof = system_proof(&SystemAction::Refresh {
        calendar: p.calendar.clone(),
    });
    cases.push(("a proof of the other kind", order, PROOF));
    let mut order = good.clone();
    order.proof = agent_proof("request-1", &create_with(p, "Other", None, None));
    cases.push(("a digest of another action", order, PROOF));
    let mut order = good.clone();
    order.proof = OrderProof::Agent(authorization("request-1", &action, false));
    cases.push(("an authorization not consumed", order, PROOF));
    let mut order = good.clone();
    order.proof = agent_proof("request-2", &action);
    cases.push(("an authorization of another request", order, PROOF));
    let mut order = good.clone();
    order.target = port_target(&other);
    cases.push(("an action for another calendar", order, MISMATCH));
    let mut order = good.clone();
    order.provider_event_id = None;
    cases.push(("a create with no reserved id", order, MISMATCH));
    let mut order = good.clone();
    order.provider_event_id = Some("not-a-reserved-id".to_owned());
    cases.push(("a create whose reserved id fails 5.3", order, MISMATCH));
    let list = Action::CalendarList(fabric_desktop_contracts::agent::CalendarListArguments {});
    let mut order = good.clone();
    order.proof = agent_proof("request-1", &list);
    order.action = list;
    cases.push(("an action that changes nothing", order, MISMATCH));

    for (label, order, sentence) in cases {
        let done = provider.dispatch(&order, in_time());
        assert_eq!(done.report, refused(sentence), "{label}");
        assert_eq!(done.account_signal, None, "{label}");
    }
    assert!(world.fake.log().is_empty(), "nothing was sent");
}

/// C2 for a read: the proof, the tool, and the targets against the calendars the action names.
#[test]
fn c2_a_read_that_does_not_hold_together_is_refused() {
    let (mut world, alice) = World::with_alice();
    let other = world.calendar(
        &alice,
        CalendarEntry::new("team@group.calendar.google.com", "owner").time_zone(ZONE),
    );
    let mut provider = provider(&world);
    let p = &alice.primary;
    let action = availability(&[p]);
    let good = read_order(&[p], action.clone());

    let mut cases: Vec<(&str, ReadOrder)> = Vec::new();
    let mut order = good.clone();
    order.proof = system_proof(&SystemAction::Refresh {
        calendar: p.calendar.clone(),
    });
    cases.push(("a proof of the other kind", order));
    let mut order = good.clone();
    order.proof = agent_proof("request-1", &events_read(&[p], &[EventField::Time]));
    cases.push(("a digest of another action", order));
    let mut order = good.clone();
    order.proof = OrderProof::Agent(authorization("request-1", &action, false));
    cases.push(("an authorization not consumed", order));
    let mut order = good.clone();
    let change = create(p);
    order.proof = agent_proof("request-1", &change);
    order.action = change;
    cases.push(("an action that is not a read tool", order));
    let mut order = good.clone();
    order.targets.push(port_target(&other));
    cases.push(("a target the action does not name", order));
    let both = availability(&[p, &other]);
    let mut order = read_order(&[p], both);
    order.targets = vec![port_target(p)];
    cases.push(("a named calendar with no target", order));

    for (label, order) in cases {
        let done = provider.read(&order, in_time());
        assert_eq!(done.answer, ReadAnswer::Failed(read_refused()), "{label}");
        assert_eq!(done.account_signal, None, "{label}");
    }
    assert!(world.fake.log().is_empty(), "nothing was sent");
}

/// C2 for an observe, a reconcile and a list: a proof of the other kind, a digest of another
/// system action, and for a reconcile an event that is not the action's.
#[test]
fn c2_a_system_order_whose_proof_does_not_hold_is_refused() {
    let (mut world, alice, event_id, etag) = with_meeting();
    let other = world.calendar(
        &alice,
        CalendarEntry::new("team@group.calendar.google.com", "owner").time_zone(ZONE),
    );
    let mut provider = provider(&world);
    let p = &alice.primary;

    let good = observe_order(p, &event_id);
    let mut order = good.clone();
    order.proof = agent_proof("request-1", &create(p));
    let mut wrong_digest = good.clone();
    wrong_digest.proof = system_proof(&SystemAction::Refresh {
        calendar: other.calendar.clone(),
    });
    for (label, order) in [
        ("a proof of the other kind", order),
        ("a digest of another action", wrong_digest),
    ] {
        let done = provider.observe(&order, in_time());
        assert_eq!(
            done.answer,
            ObserveAnswer::Failed(read_refused()),
            "{label}"
        );
    }

    let action = delete(p, event_ref(&event_id, &etag), SendUpdates::None);
    let good = reconcile_order(p, &event_id, action.clone());
    let mut kind = good.clone();
    kind.proof = agent_proof("request-1", &action);
    let mut digest = good.clone();
    digest.proof = system_proof(&SystemAction::Reconcile {
        calendar: p.calendar.clone(),
        event_id: ProviderRef::new("another1").expect("an id"),
    });
    // The proof holds for the order's event, which is not the event the action names.
    let not_the_actions = reconcile_order(p, "another1", action.clone());
    let other_calendar = reconcile_order(&other, &event_id, action);
    for (label, order) in [
        ("a proof of the other kind", kind),
        ("a digest of another action", digest),
        ("an event that is not the action's", not_the_actions),
        ("an action for another calendar", other_calendar),
    ] {
        let done = provider.reconcile(&order, in_time());
        assert_eq!(
            done.read_back,
            ports::ReadBack::Failed(read_refused()),
            "{label}"
        );
    }

    let good = list_order(&alice.id);
    let mut kind = good.clone();
    kind.proof = agent_proof("request-1", &create(p));
    let mut digest = good.clone();
    digest.proof = system_proof(&SystemAction::ListCalendars {
        account_id: id("account-other"),
    });
    for (label, order) in [
        ("a proof of the other kind", kind),
        ("a digest of another action", digest),
    ] {
        let done = provider.list(&order, in_time());
        assert_eq!(done.answer, ListAnswer::Failed(read_refused()), "{label}");
    }
    assert!(world.fake.log().is_empty(), "nothing was sent");
}

/// C3: a target whose Google id fails 5.3 is refused as the order's mismatch, nothing sent.
#[test]
fn c3_a_target_whose_calendar_id_holds_a_slash_is_refused() {
    let (world, alice, event_id, etag) = with_meeting();
    let mut provider = provider(&world);
    let p = &alice.primary;
    let slashed = |target: &CalendarTarget| {
        let mut target = port_target(target);
        target.provider_calendar_id = "a/b@example.com".to_owned();
        target
    };

    let mut order = dispatch_order(p, create(p), Some(reserved(1)));
    order.target = slashed(p);
    assert_eq!(
        provider.dispatch(&order, in_time()).report,
        refused(MISMATCH)
    );

    let mut order = observe_order(p, &event_id);
    order.target = slashed(p);
    assert_eq!(
        provider.observe(&order, in_time()).answer,
        ObserveAnswer::Failed(read_refused())
    );

    let mut order = read_order(&[p], availability(&[p]));
    order.targets = vec![slashed(p)];
    assert_eq!(
        provider.read(&order, in_time()).answer,
        ReadAnswer::Failed(read_refused())
    );

    let action = delete(p, event_ref(&event_id, &etag), SendUpdates::None);
    let mut order = reconcile_order(p, &event_id, action);
    order.target = slashed(p);
    assert_eq!(
        provider.reconcile(&order, in_time()).read_back,
        ports::ReadBack::Failed(read_refused())
    );
    assert!(world.fake.log().is_empty(), "nothing was sent");
}

/// A confirmed create: every member of the answer, copied from the order or mapped from the
/// adapter's outcome.
#[test]
fn a_confirmed_create_maps_member_by_member() {
    let (mut world, alice) = World::with_alice();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    let event_id = reserved(3);
    let order = dispatch_order(&p, create(&p), Some(event_id.clone()));
    let done = world.as_account_on(&alice, || provider.dispatch(&order, in_time()));
    let etag = world
        .fake
        .with_state(|s| s.etag(p.provider_id.as_str(), &event_id))
        .expect("created");
    assert_eq!(done.order_id, 7);
    assert_eq!(done.request_id, id("request-1"));
    assert_eq!(done.effect_id, id("effect-1"));
    assert_eq!(done.attempt, 2);
    assert_eq!(
        done.report,
        AttemptReport::Applied {
            event: Some(event_ref(&event_id, &etag)),
            confirmed: true,
            notification: ports::Notification::NotRequested,
            returned: None,
        }
    );
    assert_eq!(done.finished_at_ms, world.clock.now_ms());
    assert_eq!(done.account_signal, None);
    assert_eq!(world.fake.log().calendar_changes().len(), 1);
    world.check_log();
}

/// A create answered with its description trimmed (FAKE's fault): applied, not confirmed,
/// `returned` holds the exact bytes the fake sent and the label `description` (W5-12, W5-16).
#[test]
fn a_create_answered_in_another_form_carries_the_returned_event() {
    let (mut world, alice) = World::with_alice();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    world.fake.arm(Fault::on(
        "POST",
        "/calendar/v3/calendars/",
        FaultAction::RewriteDescriptionTrimmed,
    ));
    let event_id = reserved(4);
    let action = create_with(&p, "Planning", Some("Agenda  "), Some("Room 1"));
    let order = dispatch_order(&p, action, Some(event_id.clone()));
    let done = world.as_account_on(&alice, || provider.dispatch(&order, in_time()));
    let sent = last_answer_body(&world);
    let AttemptReport::Applied {
        event,
        confirmed,
        notification,
        returned,
    } = done.report
    else {
        panic!("applied, not {:?}", done.report);
    };
    assert_eq!(
        event.map(|e| e.event_id.as_str().to_owned()),
        Some(event_id)
    );
    assert!(!confirmed);
    assert_eq!(notification, ports::Notification::NotRequested);
    let returned = returned.expect("the returned event");
    assert_eq!(returned.raw, sent);
    assert_eq!(returned.differs, vec!["description"]);
    world.check_log();
}

/// The view of a create answered in another form (R5-55): the returned event with every field,
/// its id the order's reserved id and its revision the report's, within the core's bound; the
/// call sends nothing.
#[test]
fn the_view_of_a_create_returned_in_another_form_is_one_the_core_keeps() {
    let (mut world, alice) = World::with_alice();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    world.fake.arm(Fault::on(
        "POST",
        "/calendar/v3/calendars/",
        FaultAction::RewriteDescriptionTrimmed,
    ));
    let event_id = reserved(4);
    let action = create_with(&p, "Planning", Some("Agenda  "), Some("Room 1"));
    let order = dispatch_order(&p, action, Some(event_id.clone()));
    let done = world.as_account_on(&alice, || provider.dispatch(&order, in_time()));
    let AttemptReport::Applied {
        event, returned, ..
    } = done.report
    else {
        panic!("applied, not {:?}", done.report);
    };
    let event = event.expect("the event");
    let returned = returned.expect("the returned event");

    let sent = world.fake.log().len();
    let view = provider.view(&order.target, &returned.raw).expect("a view");
    assert_eq!(world.fake.log().len(), sent, "the view sent nothing");
    assert_eq!(view.event_id.as_str(), event_id);
    assert_eq!(view.revision, event.revision);
    assert_eq!(view.calendar_id, p.calendar.calendar_id);
    assert!(!view.fabric_created);
    assert_eq!(view.title.as_ref().map(|t| t.as_str()), Some("Planning"));
    assert_eq!(view.location.as_ref().map(|l| l.as_str()), Some("Room 1"));
    assert_eq!(
        view.description.as_ref().map(|d| d.as_str()),
        Some("Agenda"),
        "the returned description, not the approved one"
    );
    assert!(view.time.is_some());
    assert!(canonical_len(&view) <= CORE_MAX_VIEW_BYTES);
    world.check_log();
}

/// A delete: applied with no event, confirmed by the read after it, no returned event.
#[test]
fn a_delete_maps_member_by_member() {
    let (mut world, alice, event_id, etag) = with_meeting();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    let order = dispatch_order(
        &p,
        delete(&p, event_ref(&event_id, &etag), SendUpdates::All),
        None,
    );
    let done = world.as_account_on(&alice, || provider.dispatch(&order, in_time()));
    assert_eq!(
        done.report,
        AttemptReport::Applied {
            event: None,
            confirmed: true,
            notification: ports::Notification::Sent,
            returned: None,
        }
    );
    assert_eq!(done.account_signal, None);
    assert_eq!(world.fake.log().calendar_changes().len(), 1);
    world.check_log();
}

/// An observe: the facts member by member, the before-image and the body of the GET as
/// evidence (W5-13).
#[test]
fn an_observe_maps_the_facts_the_before_image_and_the_evidence() {
    let (mut world, alice, event_id, etag) = with_meeting();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    let mut order = observe_order(&p, &event_id);
    order.fabric_created = true;
    let done = world.as_account_on(&alice, || provider.observe(&order, in_time()));
    let sent = last_answer_body(&world);
    let ObserveAnswer::Found {
        event,
        before,
        evidence,
    } = done.answer
    else {
        panic!("found, not {:?}", done.answer);
    };
    assert_eq!(
        event,
        ports::ObservedEvent {
            calendar: p.calendar.clone(),
            event_id: event_id.clone(),
            revision: etag.clone(),
            fabric_created: true,
            recurring: false,
            default_type: true,
            timed: true,
            invitation: true,
            attendees: vec!["carol@example.com".to_owned()],
            occurrence_start_ms: None,
        }
    );
    assert_eq!(before.event_id.as_str(), event_id);
    assert_eq!(before.revision.as_str(), etag);
    assert_eq!(before.title.as_ref().map(|t| t.as_str()), Some("Board"));
    assert_eq!(evidence, sent);
    assert_eq!(done.order_id, 8);
    assert_eq!(done.finished_at_ms, world.clock.now_ms());
    assert_eq!(done.account_signal, None);

    // A deleted event is absent.
    world.fake.with_state(|s| {
        s.remove_event(p.provider_id.as_str(), &event_id);
    });
    let done = world.as_account_on(&alice, || provider.observe(&order, in_time()));
    assert_eq!(done.answer, ObserveAnswer::Absent);
    world.check_log();
}

/// The view of an observe's evidence is its before-image: the view is built by the code of the
/// before-image (6.5).
#[test]
fn the_view_of_an_observes_evidence_is_its_before_image() {
    let (mut world, alice, event_id, _etag) = with_meeting();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    let order = observe_order(&p, &event_id);
    assert!(!order.fabric_created);
    let done = world.as_account_on(&alice, || provider.observe(&order, in_time()));
    let ObserveAnswer::Found {
        before, evidence, ..
    } = done.answer
    else {
        panic!("found, not {:?}", done.answer);
    };
    let sent = world.fake.log().len();
    assert_eq!(provider.view(&order.target, &evidence), Some(before));
    assert_eq!(world.fake.log().len(), sent, "the view sent nothing");
    world.check_log();
}

/// Bytes that are no event, or a target whose calendar id fails 5.3 (C3), give no view, and
/// nothing is sent.
#[test]
fn bytes_that_are_no_event_or_a_target_that_is_no_calendar_have_no_view() {
    let (mut world, alice, event_id, _etag) = with_meeting();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    let order = observe_order(&p, &event_id);
    let done = world.as_account_on(&alice, || provider.observe(&order, in_time()));
    let ObserveAnswer::Found { evidence, .. } = done.answer else {
        panic!("found, not {:?}", done.answer);
    };
    let sent = world.fake.log().len();
    let good = port_target(&p);
    assert!(provider.view(&good, &evidence).is_some(), "the good case");
    assert_eq!(provider.view(&good, b"not json"), None);
    assert_eq!(provider.view(&good, b"[]"), None);
    let mut slashed = port_target(&p);
    slashed.provider_calendar_id = "a/b@example.com".to_owned();
    assert_eq!(provider.view(&slashed, &evidence), None);
    assert_eq!(world.fake.log().len(), sent, "nothing was sent");
    world.check_log();
}

/// An availability read: the busy times and no spans.
#[test]
fn an_availability_read_is_done_with_no_spans() {
    let (mut world, alice) = World::with_alice();
    put(&world, &alice.primary, timed("busy1", "Busy", 9, 10));
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    let order = read_order(&[&p], availability(&[&p]));
    let done = world.as_account_on(&alice, || provider.read(&order, in_time()));
    let ReadAnswer::Done { result, spans } = done.answer else {
        panic!("done, not {:?}", done.answer);
    };
    let ToolResult::Availability { busy, .. } = result else {
        panic!("an availability result");
    };
    assert_eq!(busy.len(), 1);
    assert_eq!(busy[0].calendar_id, p.calendar.calendar_id);
    assert!(spans.is_empty());
    assert_eq!(done.order_id, 9);
    assert_eq!(done.finished_at_ms, world.clock.now_ms());

    // Not allowed before the request: stopped, nothing sent.
    let before = world.fake.log().len();
    let order = read_order(&[&p], availability(&[&p]));
    order
        .still_allowed
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let done = world.as_account_on(&alice, || provider.read(&order, in_time()));
    assert_eq!(done.answer, ReadAnswer::Stopped);
    assert_eq!(world.fake.log().len(), before);
    world.check_log();
}

/// An events read: one span per event in the result's order, the events Fabric created marked
/// from the order's pairs, and a stop between pages through the inner function (R4-27).
#[test]
fn an_events_read_gives_one_span_per_event_and_stops_between_pages() {
    let (mut world, alice) = World::with_alice();
    put(&world, &alice.primary, timed("early1", "Early", 9, 10));
    put(&world, &alice.primary, timed("late1", "Late", 11, 12));
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    let mut order = read_order(&[&p], events_read(&[&p], &[EventField::Title]));
    order.fabric_created = vec![
        (p.calendar.clone(), "late1".to_owned()),
        (
            CalendarRef {
                account_id: p.calendar.account_id.clone(),
                calendar_id: id("cal-elsewhere"),
            },
            "early1".to_owned(),
        ),
    ];
    let done = world.as_account_on(&alice, || provider.read(&order, in_time()));
    let ReadAnswer::Done { result, spans } = done.answer else {
        panic!("done, not {:?}", done.answer);
    };
    let ToolResult::Events { events, .. } = result else {
        panic!("an events result");
    };
    let ids: Vec<(&str, bool)> = events
        .iter()
        .map(|view| (view.event_id.as_str(), view.fabric_created))
        .collect();
    assert_eq!(ids, [("early1", false), ("late1", true)]);
    let ms = |text: &str| parse_rfc3339_ms(text).expect("a time");
    assert_eq!(
        spans,
        vec![
            ReadSpan::Timed {
                start_ms: ms("2026-11-20T09:00:00+01:00"),
                end_ms: ms("2026-11-20T10:00:00+01:00"),
            },
            ReadSpan::Timed {
                start_ms: ms("2026-11-20T11:00:00+01:00"),
                end_ms: ms("2026-11-20T12:00:00+01:00"),
            },
        ]
    );

    // Two pages: allowed at the start of the read and before the first page, not before the
    // second.
    for n in 0..300 {
        put(
            &world,
            &p,
            json!({"id": format!("day{n:04}"), "start": {"date": "2026-11-20"}, "end": {"date": "2026-11-21"}}),
        );
    }
    let before = world.fake.log().len();
    let asked = Cell::new(0);
    let allowed = || {
        asked.set(asked.get() + 1);
        asked.get() <= 2
    };
    let done = world.as_account_on(&alice, || provider.read_while(&order, in_time(), &allowed));
    assert_eq!(done.answer, ReadAnswer::Stopped);
    assert_eq!(done.account_signal, None);
    assert_eq!(
        asked.get(),
        3,
        "at the start, before page one, before page two"
    );
    assert_eq!(
        world.fake.log().len(),
        before + 1,
        "no request after the stop"
    );
    world.check_log();
}

/// A reconcile after a lost answer: the create was applied, and the read back finds it as
/// approved, with the body of its GET as evidence.
#[test]
fn a_reconcile_after_a_lost_answer_finds_the_create() {
    let (mut world, alice) = World::with_alice();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    world.fake.arm(Fault::on(
        "POST",
        "/calendar/v3/calendars/",
        FaultAction::ApplyThenClose,
    ));
    let event_id = reserved(5);
    let action = create(&p);
    let order = dispatch_order(&p, action.clone(), Some(event_id.clone()));
    let done = world.as_account_on(&alice, || provider.dispatch(&order, in_time()));
    assert_eq!(done.report, AttemptReport::NoAnswer);

    let order = reconcile_order(&p, &event_id, action);
    let done = world.as_account_on(&alice, || provider.reconcile(&order, in_time()));
    let etag = world
        .fake
        .with_state(|s| s.etag(p.provider_id.as_str(), &event_id))
        .expect("created");
    assert_eq!(
        done.read_back,
        ports::ReadBack::Found {
            revision: etag,
            matches_approved: true,
            evidence: last_answer_body(&world),
        }
    );
    assert_eq!(done.order_id, 10);
    assert_eq!(done.finished_at_ms, world.clock.now_ms());
    assert_eq!(done.account_signal, None);
    assert_eq!(
        world.fake.log().calendar_changes().len(),
        1,
        "never sent again"
    );
    world.check_log();
}

/// The view of a create read back with other content (R5-55): the event as someone else left
/// it, its id the order's reserved id and its revision the read-back's, within the core's
/// bound; the call sends nothing.
#[test]
fn the_view_of_a_create_read_back_with_other_content_is_one_the_core_keeps() {
    let (mut world, alice) = World::with_alice();
    let mut provider = provider(&world);
    let p = alice.primary.clone();
    world.fake.arm(Fault::on(
        "POST",
        "/calendar/v3/calendars/",
        FaultAction::ApplyThenClose,
    ));
    let event_id = reserved(5);
    let action = create(&p);
    let order = dispatch_order(&p, action.clone(), Some(event_id.clone()));
    let done = world.as_account_on(&alice, || provider.dispatch(&order, in_time()));
    assert_eq!(done.report, AttemptReport::NoAnswer);

    let changed = world
        .fake
        .with_state(|s| {
            s.change_event(
                p.provider_id.as_str(),
                &event_id,
                json!({"summary": "Another title"}),
            )
        })
        .expect("changed");
    let order = reconcile_order(&p, &event_id, action);
    let done = world.as_account_on(&alice, || provider.reconcile(&order, in_time()));
    let ports::ReadBack::Found {
        revision,
        matches_approved: false,
        evidence,
    } = done.read_back
    else {
        panic!("found and not as approved, not {:?}", done.read_back);
    };
    assert_eq!(revision, changed);

    let sent = world.fake.log().len();
    let view = provider.view(&order.target, &evidence).expect("a view");
    assert_eq!(world.fake.log().len(), sent, "the view sent nothing");
    assert_eq!(view.event_id.as_str(), order.event_id.as_str());
    assert_eq!(view.event_id.as_str(), event_id);
    assert_eq!(view.revision.as_str(), revision);
    assert_eq!(
        view.title.as_ref().map(|t| t.as_str()),
        Some("Another title")
    );
    assert!(canonical_len(&view) <= CORE_MAX_VIEW_BYTES);
    world.check_log();
}

/// A list: every entry with its access as the contract's text, the five roles among them.
#[test]
fn a_list_gives_each_role_as_text() {
    let (mut world, alice) = World::with_alice();
    for (calendar, role) in [
        ("writer@example.com", "writer"),
        ("wwpa@example.com", "writerWithoutPrivateAccess"),
        ("reader@example.com", "reader"),
        ("fb@example.com", "freeBusyReader"),
    ] {
        world.fake.add_calendar(
            &alice.subject,
            CalendarEntry::new(calendar, role)
                .summary(Some("Shared"))
                .time_zone(ZONE),
        );
    }
    let mut provider = provider(&world);
    let order = list_order(&alice.id);
    let done = world.as_account_on(&alice, || provider.list(&order, in_time()));
    let ListAnswer::Listed(entries) = done.answer else {
        panic!("listed, not {:?}", done.answer);
    };
    let rows: Vec<(&str, &str, bool)> = entries
        .iter()
        .map(|e| {
            (
                e.provider_calendar_id.as_str(),
                e.access_role.as_str(),
                e.is_primary,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("alice@example.com", "owner", true),
            ("writer@example.com", "writer", false),
            ("wwpa@example.com", "writer_without_private_access", false),
            ("reader@example.com", "reader", false),
            ("fb@example.com", "free_busy_reader", false),
        ]
    );
    assert_eq!(entries[1].name.as_str(), "Shared");
    assert_eq!(entries[1].time_zone, IanaZone::new(ZONE).expect("a zone"));
    assert_eq!(done.order_id, 11);
    assert_eq!(done.account_id, alice.id);
    assert_eq!(done.finished_at_ms, world.clock.now_ms());
    assert_eq!(done.account_signal, None);
    world.check_log();
}

/// A list of 251 calendars is too many, with no entry (W5-17).
#[test]
fn a_list_of_251_calendars_is_too_many() {
    let (mut world, alice) = World::with_alice();
    for n in 1..=250 {
        world.fake.add_calendar(
            &alice.subject,
            CalendarEntry::new(&format!("c{n}@group.example.com"), "reader"),
        );
    }
    let mut provider = provider(&world);
    let order = list_order(&alice.id);
    let done = world.as_account_on(&alice, || provider.list(&order, in_time()));
    assert_eq!(done.answer, ListAnswer::TooMany);
    world.check_log();
}

/// g18 (6.2, RK27): a listing that names one Google calendar id twice is answered with the
/// port's transient read failure and lists nothing.
#[test]
fn a_list_that_names_one_calendar_id_twice_fails_and_lists_nothing() {
    let (mut world, alice) = World::with_alice();
    let item = json!({
        "id": "team@group.example.com",
        "summary": "Shared",
        "timeZone": ZONE,
        "accessRole": "reader",
    });
    world.fake.arm(Fault::on(
        "GET",
        "/calendar/v3/users/me/calendarList",
        FaultAction::Json(200, json!({"items": [item.clone(), item]})),
    ));
    let mut provider = provider(&world);
    let order = list_order(&alice.id);
    let done = world.as_account_on(&alice, || provider.list(&order, in_time()));
    assert_eq!(done.answer, ListAnswer::Failed(read_late()));
    assert_eq!(done.account_signal, None);
    world.check_log();
}

/// A refresh answered `invalid_grant`: the answer's code is `account_authentication_required`
/// and the signal `AuthLost(GrantEnded)` for the call's account; no Calendar request is sent.
#[test]
fn a_refresh_answered_invalid_grant_signals_auth_lost() {
    use oauth_common::{Rig, account};
    let rig = Rig::new();
    rig.connect(1, fabric_google_fake::Decision::allow());
    rig.cache.drop_account(&account(1));
    rig.fake
        .arm(Fault::token(FaultAction::invalid_grant()).grant_type("refresh_token"));
    let mut provider = GoogleProvider::new(Arc::clone(&rig.transport), Box::new(rig.access()));
    let target = CalendarTarget {
        calendar: CalendarRef {
            account_id: account(1),
            calendar_id: id("cal-1"),
        },
        provider_id: fabric_google_calendar::CalendarId::new("ann@example.com").expect("an id"),
        time_zone: IanaZone::new(ZONE).expect("a zone"),
        primary: true,
    };
    let order = dispatch_order(&target, create(&target), Some(reserved(6)));
    let done = provider.dispatch(&order, in_time());
    let AttemptReport::Rejected { code, .. } = done.report else {
        panic!("rejected, not {:?}", done.report);
    };
    assert_eq!(code, FailureCode::AccountAuthenticationRequired);
    assert_eq!(
        done.account_signal,
        Some(AccountSignal {
            account_id: account(1),
            kind: AccountSignalKind::AuthLost(ports::AuthLostCause::GrantEnded),
        })
    );
    // The account is forgotten: a list answers the same without asking Google again.
    let done = provider.list(&list_order(&account(1)), in_time());
    assert_eq!(
        done.answer,
        ListAnswer::Failed(ports::ReadFailure::Rejected {
            code: FailureCode::AccountAuthenticationRequired
        })
    );
    assert_eq!(
        done.account_signal.map(|s| s.kind),
        Some(AccountSignalKind::AuthLost(
            ports::AuthLostCause::GrantEnded
        ))
    );
    assert!(rig.fake.log().calendar().is_empty(), "no Calendar request");
    assert_eq!(rig.token_requests("refresh_token"), 1);
}

/// A Calendar call answered 403 `insufficientPermissions`, a read or a change, is answered
/// `account_authentication_required` with the signal `AuthLost(GrantEnded)` and deletes
/// nothing: the stored refresh token and the cached access token stay, the next call asks Google
/// for no new token, and an unlink can still revoke the token (W05 6.10, RK29).
#[test]
fn a_403_for_a_missing_permission_signals_auth_lost_and_keeps_both_tokens() {
    use fabric_broker_core::ports::{AccountLink, RevokeOutcome};
    use fabric_google_calendar::oauth::RecordingBrowser;
    use fabric_google_calendar::{GoogleLink, LinkParts, SharedClock};
    use oauth_common::{Rig, account};
    let rig = Rig::new();
    rig.connect(1, fabric_google_fake::Decision::allow());
    let stored = rig.store.token(&account(1)).expect("stored at sign-in");
    let cached = rig
        .cache
        .get_valid(&account(1), rig.clock.now_ms(), 0)
        .expect("cached at sign-in");
    let deletes = rig.store.deletes();
    let clock: SharedClock = Arc::new(rig.clock.clone());
    let parts = LinkParts {
        transport: Arc::clone(&rig.transport),
        client: Arc::clone(&rig.client),
        clock,
        store: rig.store.clone(),
        cache: rig.cache.clone(),
    };
    let mut provider = GoogleProvider::over(&parts);
    let (_sign_in, mut unlink) = GoogleLink::handles(parts, Box::new(RecordingBrowser::new()));
    let signal = Some(AccountSignal {
        account_id: account(1),
        kind: AccountSignalKind::AuthLost(ports::AuthLostCause::GrantEnded),
    });

    // A read.
    rig.fake.arm(Fault::on(
        "GET",
        "/calendar/v3/users/me/calendarList",
        FaultAction::error(403, "insufficientPermissions"),
    ));
    let done = provider.list(&list_order(&account(1)), in_time());
    assert_eq!(
        done.answer,
        ListAnswer::Failed(ports::ReadFailure::Rejected {
            code: FailureCode::AccountAuthenticationRequired
        })
    );
    assert_eq!(done.account_signal, signal);

    // A change.
    let target = CalendarTarget {
        calendar: CalendarRef {
            account_id: account(1),
            calendar_id: id("cal-1"),
        },
        provider_id: fabric_google_calendar::CalendarId::new("ann@example.com").expect("an id"),
        time_zone: IanaZone::new(ZONE).expect("a zone"),
        primary: true,
    };
    rig.fake.arm(Fault::on(
        "POST",
        "/calendar/v3/calendars/",
        FaultAction::error(403, "insufficientPermissions"),
    ));
    let order = dispatch_order(&target, create(&target), Some(reserved(9)));
    let done = provider.dispatch(&order, in_time());
    let AttemptReport::Rejected { code, .. } = done.report else {
        panic!("rejected, not {:?}", done.report);
    };
    assert_eq!(code, FailureCode::AccountAuthenticationRequired);
    assert_eq!(done.account_signal, signal);

    // Nothing was deleted.
    assert_eq!(
        rig.store.token(&account(1)).as_deref(),
        Some(stored.as_str()),
        "the refresh token stays"
    );
    assert_eq!(rig.store.deletes(), deletes, "no delete");
    let kept = rig
        .cache
        .get_valid(&account(1), rig.clock.now_ms(), 0)
        .expect("the access token stays");
    assert_eq!(kept.expose(), cached.expose());
    assert_eq!(rig.token_requests("refresh_token"), 0, "no refresh");

    // The next call uses the kept token.
    let done = provider.list(&list_order(&account(1)), in_time());
    assert!(
        matches!(done.answer, ListAnswer::Listed(_)),
        "{:?}",
        done.answer
    );
    assert_eq!(done.account_signal, None);
    assert_eq!(rig.token_requests("refresh_token"), 0, "still no refresh");

    // A disconnect can still revoke.
    assert_eq!(
        unlink.unlink(&account(1), true),
        Some(RevokeOutcome::Revoked)
    );
    assert_eq!(rig.store.token(&account(1)), None);
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_none());
}

/// A read whose flag is false when it starts answers `Stopped` and sends nothing, not even the
/// refresh of an access token the cache does not hold (R4-27), for both read tools.
#[test]
fn a_read_whose_flag_is_false_at_the_start_sends_nothing_not_even_a_refresh() {
    use oauth_common::{Rig, account};
    let rig = Rig::new();
    rig.connect(1, fabric_google_fake::Decision::allow());
    // Not a forget: the next call would refresh.
    rig.cache.drop_token(&account(1));
    let mut provider = GoogleProvider::new(Arc::clone(&rig.transport), Box::new(rig.access()));
    let target = CalendarTarget {
        calendar: CalendarRef {
            account_id: account(1),
            calendar_id: id("cal-1"),
        },
        provider_id: fabric_google_calendar::CalendarId::new("ann@example.com").expect("an id"),
        time_zone: IanaZone::new(ZONE).expect("a zone"),
        primary: true,
    };
    let before = rig.fake.log().len();
    for action in [
        events_read(&[&target], &[EventField::Title]),
        availability(&[&target]),
    ] {
        let mut order = read_order(&[&target], action);
        order.still_allowed = Arc::new(AtomicBool::new(false));
        let done = provider.read(&order, in_time());
        assert_eq!(done.answer, ReadAnswer::Stopped);
        assert_eq!(done.account_signal, None);
    }
    assert_eq!(rig.fake.log().len(), before, "the fake logged nothing");
    assert_eq!(rig.token_requests("refresh_token"), 0, "no refresh");
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_none());
}

/// The provider and the link share the token store and the access cache (phase 2 design
/// D.8.3, last paragraph): after an unlink with no revocation, a dispatch of the account answers
/// `account_authentication_required` with the signal `AuthLost(GrantEnded)`, and no Calendar
/// request is sent.
#[test]
fn after_an_unlink_the_provider_over_the_same_parts_sends_nothing() {
    use fabric_broker_core::ports::AccountLink;
    use fabric_google_calendar::oauth::RecordingBrowser;
    use fabric_google_calendar::{GoogleLink, LinkParts, SharedClock};
    use oauth_common::{Rig, account};
    let rig = Rig::new();
    rig.connect(1, fabric_google_fake::Decision::allow());
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_some());
    let clock: SharedClock = Arc::new(rig.clock.clone());
    let parts = LinkParts {
        transport: Arc::clone(&rig.transport),
        client: Arc::clone(&rig.client),
        clock,
        store: rig.store.clone(),
        cache: rig.cache.clone(),
    };
    let mut provider = GoogleProvider::over(&parts);
    let (_sign_in, mut unlink) = GoogleLink::handles(parts, Box::new(RecordingBrowser::new()));
    assert_eq!(unlink.unlink(&account(1), false), None);
    let target = CalendarTarget {
        calendar: CalendarRef {
            account_id: account(1),
            calendar_id: id("cal-1"),
        },
        provider_id: fabric_google_calendar::CalendarId::new("ann@example.com").expect("an id"),
        time_zone: IanaZone::new(ZONE).expect("a zone"),
        primary: true,
    };
    let order = dispatch_order(&target, create(&target), Some(reserved(8)));
    let done = provider.dispatch(&order, in_time());
    let AttemptReport::Rejected { code, .. } = done.report else {
        panic!("rejected, not {:?}", done.report);
    };
    assert_eq!(code, FailureCode::AccountAuthenticationRequired);
    assert_eq!(
        done.account_signal,
        Some(AccountSignal {
            account_id: account(1),
            kind: AccountSignalKind::AuthLost(ports::AuthLostCause::GrantEnded),
        })
    );
    assert!(rig.fake.log().calendar().is_empty(), "no Calendar request");
    assert_eq!(rig.token_requests("refresh_token"), 0, "no refresh either");
}

/// A 403 that is not `insufficientPermissions` signals `AccessChanged` beside the refusal.
#[test]
fn a_403_of_another_reason_signals_access_changed() {
    let (mut world, alice) = World::with_alice();
    let mut provider = provider(&world);
    world.fake.arm(Fault::on(
        "GET",
        "/calendar/v3/users/me/calendarList",
        FaultAction::error(403, "forbidden"),
    ));
    let order = list_order(&alice.id);
    let done = world.as_account_on(&alice, || provider.list(&order, in_time()));
    assert_eq!(done.answer, ListAnswer::Failed(read_refused()));
    assert_eq!(
        done.account_signal,
        Some(AccountSignal {
            account_id: alice.id.clone(),
            kind: AccountSignalKind::AccessChanged,
        })
    );

    let p = alice.primary.clone();
    world.fake.arm(Fault::on(
        "POST",
        "/calendar/v3/calendars/",
        FaultAction::error(403, "forbidden"),
    ));
    let order = dispatch_order(&p, create(&p), Some(reserved(7)));
    let done = world.as_account_on(&alice, || provider.dispatch(&order, in_time()));
    assert!(
        matches!(
            done.report,
            AttemptReport::Rejected {
                code: FailureCode::ProviderRejected,
                ..
            }
        ),
        "{:?}",
        done.report
    );
    assert_eq!(
        done.account_signal.map(|s| s.kind),
        Some(AccountSignalKind::AccessChanged)
    );
    world.check_log();
}

/// The provider is `Send`, and its `Debug` prints nothing of the endpoints.
#[test]
fn the_provider_is_send_and_prints_nothing() {
    fn send<T: Send>() {}
    send::<GoogleProvider>();
    let (world, _) = World::with_alice();
    let text = format!("{:?}", provider(&world));
    assert_eq!(text, "GoogleProvider { .. }");
    assert!(!text.contains(&world.fake.port().to_string()));
}
