//! The calendar list (6.2) and two accounts side by side (6.1): g18, g19.

// The loopback endpoints and `ManualClock` exist only in debug builds (PD2).
#![cfg(debug_assertions)]

mod calendar_common;

use calendar_common::{CLIENT, World, ZONE};
use fabric_desktop_contracts::common::{CalendarAccess, FailureCode};
use fabric_google_calendar::outcome::ReadFailure;
use fabric_google_calendar::{CalendarListEntry, CalendarListing};
use fabric_google_fake::{CalendarEntry, Fault, FaultAction, Match};
use serde_json::{Value, json};

/// The entries of a listing that is not past the bound.
fn listed(listing: CalendarListing) -> Vec<CalendarListEntry> {
    match listing {
        CalendarListing::Listed(entries) => entries,
        CalendarListing::TooMany => panic!("listed, not too many"),
    }
}

/// g18: pages (the fake fills each with two entries, fewer than asked), the roles of 6.2,
/// names, hidden entries listed, an unknown role, an unusable id and the id `primary` left out
/// (PD22).
#[test]
fn the_calendar_list_reads_every_page_maps_the_roles_lists_hidden_entries_and_leaves_out_the_unusable()
 {
    let (mut world, alice) = World::with_alice();
    world.fake.add_calendar(
        &alice.subject,
        CalendarEntry::new("writer@example.com", "writer")
            .summary(Some("Team"))
            .time_zone(ZONE),
    );
    for (id, role) in [
        ("wwpa@example.com", "writerWithoutPrivateAccess"),
        ("reader@example.com", "reader"),
        ("fb@example.com", "freeBusyReader"),
        ("odd-role@example.com", "none"),
        ("..", "owner"),
        ("a/b@example.com", "owner"),
        ("primary", "owner"),
    ] {
        world
            .fake
            .add_calendar(&alice.subject, CalendarEntry::new(id, role).time_zone(ZONE));
    }
    world.fake.add_calendar(
        &alice.subject,
        CalendarEntry::new("hidden@example.com", "reader")
            .hidden()
            .summary_override("Mine"),
    );
    world.fake.add_calendar(
        &alice.subject,
        CalendarEntry::new("noname@example.com", "reader").summary(None),
    );
    world.fake.add_calendar(
        &alice.subject,
        CalendarEntry::new("long@example.com", "reader").summary(Some(&"\u{e9}".repeat(300))),
    );
    // Google may fill a page with fewer entries than asked (6.2): twelve entries, six pages.
    world
        .fake
        .with_state(|s| s.set_calendar_list_page_size(Some(2)));
    let deadline = world.deadline();
    let list = listed(
        world
            .as_account(&alice, |g| g.list_calendars(&alice.id, deadline))
            .expect("a list"),
    );

    let requests = world.fake.log();
    assert_eq!(requests.len(), 6, "six pages");
    for request in requests.entries() {
        assert_eq!(request.query_value("maxResults"), Some("250"));
        assert_eq!(request.query_value("minAccessRole"), Some("freeBusyReader"));
        assert_eq!(request.query_value("showHidden"), Some("true"));
        assert_eq!(request.query_value("showDeleted"), None);
    }
    assert_eq!(requests.entries()[0].query_value("pageToken"), None);
    assert!(
        requests.entries()[1..]
            .iter()
            .all(|r| r.query_value("pageToken").is_some())
    );

    let ids: Vec<&str> = list.iter().map(|e| e.provider_id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "alice@example.com",
            "writer@example.com",
            "wwpa@example.com",
            "reader@example.com",
            "fb@example.com",
            "hidden@example.com",
            "noname@example.com",
            "long@example.com",
        ]
    );
    let access: Vec<CalendarAccess> = list.iter().map(|e| e.access).collect();
    assert_eq!(
        access,
        [
            CalendarAccess::Owner,
            CalendarAccess::Writer,
            // W5-18: the fifth role, read only under OD27.
            CalendarAccess::WriterWithoutPrivateAccess,
            CalendarAccess::Reader,
            CalendarAccess::FreeBusyReader,
            CalendarAccess::Reader,
            CalendarAccess::Reader,
            CalendarAccess::Reader,
        ]
    );
    let writable: Vec<bool> = list.iter().map(|e| e.writable()).collect();
    assert_eq!(
        writable,
        [true, true, false, false, false, false, false, false]
    );
    assert!(list[0].primary && list.iter().skip(1).all(|e| !e.primary));
    assert_eq!(list[0].time_zone.as_str(), ZONE);
    assert_eq!(list[1].name.as_str(), "Team");
    assert_eq!(list[5].name.as_str(), "Mine");
    assert_eq!(list[6].name.as_str(), "(no name)");
    assert_eq!(list[7].name.as_str(), "\u{e9}".repeat(200));
    world.check_log();
}

/// g18: more than 250 calendars in all is `TooMany`, with no entry (W5-17); exactly 250 are
/// listed.
#[test]
fn a_calendar_list_past_250_calendars_is_too_many_and_250_is_listed() {
    let (mut world, alice) = World::with_alice();
    for n in 1..250 {
        world.fake.add_calendar(
            &alice.subject,
            CalendarEntry::new(&format!("c{n}@group.example.com"), "reader"),
        );
    }
    let deadline = world.deadline();
    let list = listed(
        world
            .as_account(&alice, |g| g.list_calendars(&alice.id, deadline))
            .expect("250 are listed"),
    );
    assert_eq!(list.len(), 250);
    world.fake.add_calendar(
        &alice.subject,
        CalendarEntry::new("c250@group.example.com", "reader"),
    );
    let listing = world.as_account(&alice, |g| g.list_calendars(&alice.id, deadline));
    assert_eq!(listing, Ok(CalendarListing::TooMany), "251 are too many");
    world.check_log();
}

/// 6.2, 18.6: a listing that needs more than 20 pages is `TooMany` as a whole, as a list past
/// 250 calendars is, and returns no entry (W5-17); 20 pages are listed. The 21st page is never
/// asked for.
#[test]
fn a_calendar_list_of_20_pages_is_listed_and_one_of_21_pages_is_too_many() {
    use fabric_google_calendar::calendar::MAX_LIST_PAGES;
    assert_eq!(MAX_LIST_PAGES, 20);
    let (mut world, alice) = World::with_alice();
    for n in 1..20 {
        world.fake.add_calendar(
            &alice.subject,
            CalendarEntry::new(&format!("c{n}@group.example.com"), "reader"),
        );
    }
    // One entry a page: twenty calendars, twenty pages.
    world
        .fake
        .with_state(|s| s.set_calendar_list_page_size(Some(1)));
    let deadline = world.deadline();
    let list = listed(
        world
            .as_account(&alice, |g| g.list_calendars(&alice.id, deadline))
            .expect("20 pages are listed"),
    );
    assert_eq!(list.len(), 20);
    assert_eq!(world.fake.log().len(), 20);
    world.fake.add_calendar(
        &alice.subject,
        CalendarEntry::new("c20@group.example.com", "reader"),
    );
    let before = world.fake.log().len();
    let listing = world.as_account(&alice, |g| g.list_calendars(&alice.id, deadline));
    assert_eq!(
        listing,
        Ok(CalendarListing::TooMany),
        "21 pages are too many"
    );
    assert_eq!(
        world.fake.log().len() - before,
        20,
        "no 21st page is asked for"
    );
    world.check_log();
}

/// g19: each call carries its own account's token; A's token on a calendar only B has is
/// refused by the fake as Google would (404, a calendar unknown to A).
#[test]
fn two_accounts_each_use_their_own_token_and_one_cannot_reach_the_others_calendar() {
    let (mut world, alice) = World::with_alice();
    let bob = world.person("bob");
    let bobs = world.calendar(
        &bob,
        CalendarEntry::new("bob-team@group.example.com", "owner").time_zone(ZONE),
    );
    let deadline = world.deadline();
    let a = listed(
        world
            .as_account(&alice, |g| g.list_calendars(&alice.id, deadline))
            .expect("a list"),
    );
    let b = listed(
        world
            .as_account(&bob, |g| g.list_calendars(&bob.id, deadline))
            .expect("a list"),
    );
    assert_eq!(a.len(), 1);
    assert_eq!(b.len(), 2);
    let window = calendar_common::window();
    world
        .as_account(&bob, |g| {
            g.free_busy(&bob.id, std::slice::from_ref(&bobs), &window, deadline)
        })
        .expect("bob reads his calendar");

    // Alice's token on Bob's calendar: an order that names Bob's calendar under Alice's account
    // is refused before any request (the target belongs to Bob) ...
    let before = world.fake.log().len();
    let refused = world.as_account(&alice, |g| {
        g.free_busy(&alice.id, std::slice::from_ref(&bobs), &window, deadline)
    });
    assert!(matches!(
        refused,
        Err(ReadFailure::Rejected {
            code: FailureCode::InvalidArguments,
            ..
        })
    ));
    assert_eq!(world.fake.log().len(), before);
    // ... and a target that claims Alice's account for Bob's Google calendar reaches the fake
    // with Alice's token, which the fake refuses as Google would.
    let mut forged = bobs.clone();
    forged.calendar.account_id = alice.id.clone();
    let query = calendar_common::query(
        std::slice::from_ref(&forged),
        &[fabric_desktop_contracts::common::EventField::Time],
    );
    let refused = world.as_account(&alice, |g| {
        g.read_events(&alice.id, &query, deadline, &|| true)
    });
    let Err(ReadFailure::Rejected { code, .. }) = refused else {
        panic!("rejected");
    };
    assert_eq!(code, FailureCode::ProviderRejected);
    let last = world.fake.log().last().cloned().expect("a request");
    assert_eq!(last.answered, Some(404));
    assert_eq!(last.token_account.as_deref(), Some(alice.subject.as_str()));
    assert_ne!(world.tokens.token(&alice.id), world.tokens.token(&bob.id));
    let _ = CLIENT;
    world.check_log();
}

/// The list request of the fake.
const LIST_PATH: &str = "/calendar/v3/users/me/calendarList";

/// A usable item of a scripted list page.
fn list_item(id: &str, role: &str) -> Value {
    json!({
        "kind": "calendar#calendarListEntry",
        "id": id,
        "summary": "Shared",
        "timeZone": ZONE,
        "accessRole": role,
    })
}

/// g18 (6.2, RK27): one page whose items name one id twice fails as a whole, whether both items
/// are usable or the second would be left out (an unknown role); nothing is kept from the
/// failed call, so the next listing of the same account is `Listed`.
#[test]
fn a_calendar_list_page_that_names_one_id_twice_fails_as_a_whole() {
    let (mut world, alice) = World::with_alice();
    let deadline = world.deadline();
    for second_role in ["reader", "none"] {
        world.fake.arm(Fault::on(
            "GET",
            LIST_PATH,
            FaultAction::Json(
                200,
                json!({"kind": "calendar#calendarList", "items": [
                    list_item("team@group.example.com", "owner"),
                    list_item("team@group.example.com", second_role),
                ]}),
            ),
        ));
        let listing = world.as_account(&alice, |g| g.list_calendars(&alice.id, deadline));
        assert_eq!(listing, Err(ReadFailure::transient()), "{second_role}");

        let list = listed(
            world
                .as_account(&alice, |g| g.list_calendars(&alice.id, deadline))
                .expect("a list"),
        );
        let ids: Vec<&str> = list.iter().map(|e| e.provider_id.as_str()).collect();
        assert_eq!(ids, ["alice@example.com"], "{second_role}");
    }
    world.check_log();
}

/// g18 (6.2, RK27): the fake's own paging, one entry a page, while the list changes: the
/// second page gives the entry of the first page again. The listing fails as a whole and the
/// third page is not asked for.
#[test]
fn a_calendar_list_that_names_one_id_again_on_a_later_page_fails_and_reads_no_further_page() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    let (mut world, alice) = World::with_alice();
    for id in ["b@group.example.com", "c@group.example.com"] {
        world.fake.add_calendar(
            &alice.subject,
            CalendarEntry::new(id, "reader").time_zone(ZONE),
        );
    }
    world
        .fake
        .with_state(|s| s.set_calendar_list_page_size(Some(1)));
    // The list is [alice, b, c]. Before the second page it becomes [b, alice, c], so the
    // second page (offset 1) gives alice again.
    let fired = Arc::new(AtomicU32::new(0));
    let subject = alice.subject.clone();
    let first = alice.email.clone();
    let hook = {
        let fired = Arc::clone(&fired);
        FaultAction::before(move |state| {
            if fired.fetch_add(1, Ordering::SeqCst) + 1 != 2 {
                return;
            }
            for id in [first.as_str(), "c@group.example.com"] {
                let entry = state
                    .calendar_entry(&subject, id)
                    .cloned()
                    .expect("an entry");
                state.remove_calendar(&subject, id);
                state.add_calendar(&subject, entry);
            }
        })
    };
    world
        .fake
        .arm(Fault::matching(Match::new("GET", LIST_PATH), hook).times(3));
    let deadline = world.deadline();
    let listing = world.as_account(&alice, |g| g.list_calendars(&alice.id, deadline));
    assert_eq!(listing, Err(ReadFailure::transient()));
    assert_eq!(fired.load(Ordering::SeqCst), 2);
    let requests = world.fake.log();
    let lists: Vec<_> = requests
        .entries()
        .iter()
        .filter(|r| r.path.starts_with(LIST_PATH))
        .collect();
    assert_eq!(lists.len(), 2, "two list requests, no third page");
    world.check_log();
}

/// g18 (6.2, RK27): the same calendar id in the listings of two accounts is not a repeat: each
/// listing is `Listed` and holds it.
#[test]
fn two_accounts_that_list_one_calendar_id_each_list_it() {
    let (mut world, alice) = World::with_alice();
    let bob = world.person("bob");
    for person in [&alice, &bob] {
        world.fake.add_calendar(
            &person.subject,
            CalendarEntry::new("team@group.example.com", "reader").time_zone(ZONE),
        );
    }
    let deadline = world.deadline();
    for person in [&alice, &bob] {
        let list = listed(
            world
                .as_account(person, |g| g.list_calendars(&person.id, deadline))
                .expect("a list"),
        );
        assert!(
            list.iter()
                .any(|e| e.provider_id.as_str() == "team@group.example.com")
        );
    }
    world.check_log();
}
