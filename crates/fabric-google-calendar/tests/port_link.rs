//! The account link of the broker core's port against the fake (phase 2 design D.2, D.8.1,
//! D.8.3; DD18): the two handles, the registry of the core's names, the quit mark, the unlink's
//! order of steps and the forget.
//!
//! Every wait for another thread is on a condition with a bound (`wait_for_address`); nothing
//! sleeps to make time pass.

// The loopback endpoints, `ManualClock` and `RecordingBrowser` exist only in debug builds (PD2).
#![cfg(debug_assertions)]

mod oauth_common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use fabric_broker_core::ports::{
    AccountLink, ConnectOrder, ConnectOutcome, ConnectProblem, ConnectResult, RevokeOutcome,
};
use fabric_desktop_contracts::scalar::{Email, Id};
use fabric_google_calendar::oauth::RecordingBrowser;
use fabric_google_calendar::{
    Clock, GoogleLink, LinkParts, ManualClock, MemoryTokenStore, QuitMark, Secret, SharedClock,
    TokenStore, TokenStoreError, token_ref,
};
use fabric_google_fake::{Decision, Fault, FaultAction};
use oauth_common::*;

/// A bound on every wait for the sign-in thread: far longer than any step needs.
const BOUND: Duration = Duration::from_secs(20);

/// The link's parts over the rig's transport, client, clock, cache and `store`.
fn parts<S>(rig: &Rig, store: S) -> LinkParts<S> {
    let clock: SharedClock = Arc::new(rig.clock.clone());
    LinkParts {
        transport: Arc::clone(&rig.transport),
        client: Arc::clone(&rig.client),
        clock,
        store,
        cache: rig.cache.clone(),
    }
}

/// The two handles over the rig's counting store, with a recording browser the test keeps.
fn handles(
    rig: &Rig,
) -> (
    GoogleLink<CountingStore>,
    GoogleLink<CountingStore>,
    RecordingBrowser,
) {
    let browser = RecordingBrowser::new();
    let (sign_in, unlink) =
        GoogleLink::handles(parts(rig, rig.store.clone()), Box::new(browser.clone()));
    (sign_in, unlink, browser)
}

/// A sign-in of a new account `n` at `generation`.
fn new_account(n: u32, generation: u64) -> ConnectOrder {
    ConnectOrder {
        account_id: account(n),
        generation,
        subject: None,
        known_subjects: Vec::new(),
    }
}

fn superseded(order: &ConnectOrder) -> ConnectOutcome {
    ConnectOutcome {
        account_id: order.account_id.clone(),
        generation: order.generation,
        result: ConnectResult::Cancelled(ConnectProblem::Superseded),
    }
}

/// Runs `connect` on the sign-in handle on another thread while the fake's browser plays
/// `decision` on the address the handle opened.
fn sign_in_with(
    rig: &Rig,
    link: &mut GoogleLink<CountingStore>,
    browser: &RecordingBrowser,
    order: &ConnectOrder,
    decision: Decision,
) -> ConnectOutcome {
    std::thread::scope(|scope| {
        let connect = scope.spawn(|| link.connect(order));
        let address = browser
            .wait_for_address(BOUND)
            .expect("the browser was given the address");
        rig.fake
            .browser()
            .visit(address.expose(), decision)
            .expect("the browser reached the fake");
        connect.join().expect("the sign-in thread ends")
    })
}

#[test]
fn a_connect_of_a_new_account_is_connected_with_the_five_scopes_and_the_token_reference() {
    let rig = Rig::new();
    let (mut sign_in, _unlink, browser) = handles(&rig);
    let order = new_account(1, 1);
    let outcome = sign_in_with(&rig, &mut sign_in, &browser, &order, Decision::allow());
    assert_eq!(outcome.account_id, account(1));
    assert_eq!(outcome.generation, 1);
    let ConnectResult::Connected {
        subject,
        email,
        scopes,
        refresh_token_ends_at_ms,
        token_ref: reference,
    } = outcome.result
    else {
        panic!("connected, not {:?}", outcome.result);
    };
    assert_eq!(subject, SUB_A);
    assert_eq!(email, Email::new("ann@example.com").expect("an email"));
    assert_eq!(
        scopes,
        vec![
            "openid",
            "email",
            "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
            "https://www.googleapis.com/auth/calendar.freebusy",
            "https://www.googleapis.com/auth/calendar.events",
        ]
    );
    assert_eq!(refresh_token_ends_at_ms, None);
    assert_eq!(reference, token_ref(&account(1)));
    assert_eq!(
        reference,
        "refresh-token-v1.account-00000000000000000000000000000001"
    );
    let stored = rig.store.token(&account(1)).expect("the token is stored");
    assert!(rig.fake.with_state(|s| s.refresh_token_valid(&stored)));
    rig.check_log();
}

#[test]
fn a_supersede_that_comes_first_stops_the_connect_of_its_generation_and_older() {
    let rig = Rig::new();
    let (mut sign_in, mut unlink, browser) = handles(&rig);
    assert!(!unlink.supersede(&account(1), 3), "no flow was running");
    for generation in [3, 2] {
        let order = new_account(1, generation);
        assert_eq!(sign_in.connect(&order), superseded(&order));
    }
    assert!(
        browser.take_address().is_none(),
        "the browser was not asked"
    );
    assert!(rig.fake.log().is_empty(), "nothing was sent");
    // A newer generation starts.
    let order = new_account(1, 4);
    let outcome = sign_in_with(&rig, &mut sign_in, &browser, &order, Decision::allow());
    assert!(
        matches!(outcome.result, ConnectResult::Connected { .. }),
        "{outcome:?}"
    );
    rig.check_log();
}

#[test]
fn a_supersede_while_the_flow_waits_ends_it_and_nothing_is_stored() {
    let rig = Rig::new();
    let (mut sign_in, mut unlink, browser) = handles(&rig);
    let order = new_account(1, 5);
    let outcome = std::thread::scope(|scope| {
        let connect = scope.spawn(|| sign_in.connect(&order));
        let _address = browser
            .wait_for_address(BOUND)
            .expect("the browser was given the address");
        assert!(unlink.supersede(&account(1), 5), "the running flow ended");
        connect.join().expect("the sign-in thread ends")
    });
    assert_eq!(outcome, superseded(&order));
    assert_eq!(rig.store.token(&account(1)), None);
    assert_eq!(rig.store.writes(), 0);
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_none());
    assert!(rig.fake.log().token_requests().is_empty());
    // The flow is gone from the registry: a second supersede finds nothing.
    assert!(!unlink.supersede(&account(1), 5));
    rig.check_log();
}

#[test]
fn a_supersede_of_an_older_generation_or_another_account_leaves_the_flow_running() {
    let rig = Rig::new();
    let (mut sign_in, mut unlink, browser) = handles(&rig);
    let order = new_account(1, 5);
    let outcome = std::thread::scope(|scope| {
        let connect = scope.spawn(|| sign_in.connect(&order));
        let address = browser
            .wait_for_address(BOUND)
            .expect("the browser was given the address");
        assert!(!unlink.supersede(&account(1), 4), "an older generation");
        assert!(!unlink.supersede(&account(2), 9), "another account");
        rig.fake
            .browser()
            .visit(address.expose(), Decision::allow())
            .expect("the browser reached the fake");
        connect.join().expect("the sign-in thread ends")
    });
    assert!(
        matches!(outcome.result, ConnectResult::Connected { .. }),
        "{outcome:?}"
    );
    assert!(rig.store.token(&account(1)).is_some());
    // Ended and written: a supersede now finds nothing running.
    assert!(!unlink.supersede(&account(1), 5));
    assert!(rig.store.token(&account(1)).is_some());
    rig.check_log();
}

#[test]
fn after_the_quit_mark_a_connect_answers_superseded_without_starting() {
    let rig = Rig::new();
    let (mut sign_in, unlink, browser) = handles(&rig);
    // The mark is shared: either handle gives it.
    unlink.quit_mark().set();
    let order = new_account(1, 1);
    assert_eq!(sign_in.connect(&order), superseded(&order));
    assert!(browser.take_address().is_none());
    assert!(rig.fake.log().is_empty());
}

/// A clock over the rig's test clock that sets the quit mark it was armed with each time it is
/// read. The flow's start reads the link's clock once, after the sign-in's first check of the
/// mark and before the flow opens its browser: so an armed clock sets the mark in that window.
struct MarkingClock {
    inner: ManualClock,
    mark: Mutex<Option<QuitMark>>,
}

impl MarkingClock {
    /// From now on every read sets `mark`.
    fn arm(&self, mark: QuitMark) {
        *self.mark.lock().expect("unpoisoned") = Some(mark);
    }
}

impl Clock for MarkingClock {
    fn now_ms(&self) -> u64 {
        if let Some(mark) = self.mark.lock().expect("unpoisoned").as_ref() {
            mark.set();
        }
        self.inner.now_ms()
    }
}

/// The two handles as `handles` gives them, but the link's clock is a `MarkingClock`, not
/// armed yet, which the test keeps. The rig's transport keeps its own clock.
fn marking_handles(
    rig: &Rig,
) -> (
    GoogleLink<CountingStore>,
    GoogleLink<CountingStore>,
    RecordingBrowser,
    Arc<MarkingClock>,
) {
    let marking = Arc::new(MarkingClock {
        inner: rig.clock.clone(),
        mark: Mutex::new(None),
    });
    let clock: SharedClock = marking.clone();
    let link_parts = LinkParts {
        clock,
        ..parts(rig, rig.store.clone())
    };
    let browser = RecordingBrowser::new();
    let (sign_in, unlink) = GoogleLink::handles(link_parts, Box::new(browser.clone()));
    (sign_in, unlink, browser, marking)
}

/// Runs `connect` of `order` on the sign-in handle on another thread while the clock sets the
/// quit mark, and gives its outcome. Fails at once, after ending the flow through `unlink`,
/// when the browser was given an address.
fn connect_while_quitting(
    sign_in: &mut GoogleLink<CountingStore>,
    unlink: &mut GoogleLink<CountingStore>,
    browser: &RecordingBrowser,
    order: &ConnectOrder,
) -> ConnectOutcome {
    std::thread::scope(|scope| {
        let connect = scope.spawn(|| sign_in.connect(order));
        let mut opened = false;
        wait_until(BOUND, || {
            opened = opened || browser.take_address().is_some();
            opened || connect.is_finished()
        });
        if opened {
            // The rule is missing: end the flow so that the thread ends, then fail.
            let _ = unlink.supersede(&order.account_id, order.generation);
            let _ = connect.join();
            panic!("the browser was opened after the quit mark was set");
        }
        connect.join().expect("the sign-in thread ends")
    })
}

/// A quit mark set after a new account's flow started, before it opened its browser, ends the
/// flow `Cancelled(Superseded)`: no browser, no request, no write (D.8.1, R8-85).
#[test]
fn a_quit_mark_set_after_the_flow_started_ends_it_superseded_and_opens_no_browser() {
    let rig = Rig::new();
    let (mut sign_in, mut unlink, browser, clock) = marking_handles(&rig);
    clock.arm(sign_in.quit_mark());
    let order = new_account(1, 1);
    let outcome = connect_while_quitting(&mut sign_in, &mut unlink, &browser, &order);
    assert_eq!(outcome, superseded(&order));
    assert!(
        browser.take_address().is_none(),
        "the browser was not asked"
    );
    assert!(rig.fake.log().is_empty(), "nothing was sent");
    assert_eq!(rig.store.writes(), 0);
}

/// A quit mark set after a reconnect started, before it opened its browser, ends it
/// `Cancelled(Superseded)` and the account keeps its stored and cached tokens: a stop does not
/// cost a connected account its sign-in (D.8.1, R8-85).
#[test]
fn a_quit_mark_set_after_a_reconnect_started_keeps_the_accounts_token() {
    let rig = Rig::new();
    let (mut sign_in, mut unlink, browser, clock) = marking_handles(&rig);
    let first = sign_in_with(
        &rig,
        &mut sign_in,
        &browser,
        &new_account(1, 1),
        Decision::allow(),
    );
    let ConnectResult::Connected { subject, .. } = first.result else {
        panic!("connected, not {:?}", first.result);
    };
    let stored = rig.store.token(&account(1)).expect("the token is stored");
    let deletes = rig.store.deletes();
    let cached = rig
        .cache
        .get_valid(&account(1), rig.clock.now_ms(), 0)
        .expect("the access token is cached");

    clock.arm(sign_in.quit_mark());
    let order = ConnectOrder {
        account_id: account(1),
        generation: 2,
        subject: Some(subject),
        known_subjects: Vec::new(),
    };
    let outcome = connect_while_quitting(&mut sign_in, &mut unlink, &browser, &order);
    assert_eq!(outcome, superseded(&order));
    assert_eq!(rig.store.token(&account(1)), Some(stored));
    assert_eq!(rig.store.deletes(), deletes);
    let still = rig
        .cache
        .get_valid(&account(1), rig.clock.now_ms(), 0)
        .expect("the access token is still cached");
    assert_eq!(still.expose(), cached.expose());
    assert!(
        browser.take_address().is_none(),
        "the browser was not asked again"
    );
}

#[test]
fn the_unlink_handle_has_no_browser_and_starts_no_sign_in() {
    let rig = Rig::new();
    let (_sign_in, mut unlink, browser) = handles(&rig);
    let order = new_account(1, 1);
    assert_eq!(
        unlink.connect(&order).result,
        ConnectResult::Cancelled(ConnectProblem::BrowserNotOpened)
    );
    assert!(browser.take_address().is_none());
    assert!(rig.fake.log().is_empty());
}

#[test]
fn an_unlink_with_revocation_revokes_the_stored_token_then_forgets() {
    let rig = Rig::new();
    rig.connect(1, Decision::allow());
    let (_sign_in, mut unlink, _browser) = handles(&rig);
    let stored = rig.store.token(&account(1)).expect("stored");
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_some());
    assert_eq!(
        unlink.unlink(&account(1), true),
        Some(RevokeOutcome::Revoked)
    );
    let revocations = rig.fake.log().revocations();
    assert_eq!(revocations.len(), 1, "one attempt");
    assert_eq!(
        revocations
            .last()
            .expect("a revocation")
            .form_value("token"),
        Some(stored.as_str())
    );
    assert!(!rig.fake.with_state(|s| s.refresh_token_valid(&stored)));
    assert_eq!(rig.store.token(&account(1)), None);
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_none());
    rig.check_log();
}

#[test]
fn an_unlink_whose_revocation_is_refused_is_not_confirmed_and_still_forgets() {
    let rig = Rig::new();
    rig.connect(1, Decision::allow());
    let (_sign_in, mut unlink, _browser) = handles(&rig);
    rig.fake.arm(Fault::on(
        "POST",
        "/revoke",
        FaultAction::error(503, "backendError"),
    ));
    assert_eq!(
        unlink.unlink(&account(1), true),
        Some(RevokeOutcome::NotConfirmed)
    );
    assert_eq!(rig.fake.log().revocations().len(), 1);
    assert_eq!(rig.store.token(&account(1)), None);
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_none());
    rig.check_log();
}

/// The unlink's own bound on its one revocation attempt, 30 s (W05 3.9). This test waits 30
/// real seconds on purpose: the bound is on the monotonic clock, which no test clock moves, and
/// the lead asked for the adapter's own test of this bound. The fake holds the answer back 33 s,
/// safely past the cut; dropping the fake wakes the held answer, so the test ends soon after the
/// cut.
#[test]
fn an_unlink_whose_revocation_never_answers_is_cut_after_30_s_and_still_forgets() {
    let rig = Rig::new();
    rig.connect(1, Decision::allow());
    let (_sign_in, mut unlink, _browser) = handles(&rig);
    rig.fake.arm(Fault::on(
        "POST",
        "/revoke",
        FaultAction::Delay(Duration::from_secs(33)),
    ));
    let started = std::time::Instant::now();
    let outcome = unlink.unlink(&account(1), true);
    let took = started.elapsed();
    assert_eq!(outcome, Some(RevokeOutcome::NotConfirmed));
    assert!(
        took >= Duration::from_secs(29) && took <= Duration::from_secs(45),
        "cut after 30 s, took {took:?}"
    );
    assert_eq!(rig.store.token(&account(1)), None);
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_none());
    assert_eq!(rig.fake.log().revocations().len(), 1, "one attempt");
    rig.check_log();
}

#[test]
fn an_unlink_with_no_stored_token_is_not_confirmed_and_sends_nothing() {
    let rig = Rig::new();
    let (_sign_in, mut unlink, _browser) = handles(&rig);
    assert_eq!(
        unlink.unlink(&account(2), true),
        Some(RevokeOutcome::NotConfirmed)
    );
    assert!(rig.fake.log().is_empty());
}

/// A token store that records the order of its calls, over a shared memory store.
#[derive(Clone, Default)]
struct Recording {
    inner: MemoryTokenStore,
    calls: Arc<Mutex<Vec<&'static str>>>,
}

impl Recording {
    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().expect("unpoisoned").clone()
    }

    fn record(&self, call: &'static str) {
        self.calls.lock().expect("unpoisoned").push(call);
    }
}

impl TokenStore for Recording {
    fn read(&self, account: &Id) -> Result<Option<Secret>, TokenStoreError> {
        self.record("read");
        self.inner.read(account)
    }
    fn write(&mut self, account: &Id, token: &Secret) -> Result<(), TokenStoreError> {
        self.record("write");
        self.inner.write(account, token)
    }
    fn delete(&mut self, account: &Id) -> Result<(), TokenStoreError> {
        self.record("delete");
        self.inner.delete(account)
    }
}

#[test]
fn an_unlink_reads_the_token_for_the_revocation_before_it_deletes_it() {
    let rig = Rig::new();
    let store = Recording::default();
    let mut inner = store.inner.clone();
    inner
        .write(&account(1), &Secret::from("1//unknown-to-the-fake"))
        .expect("write");
    let (_sign_in, mut unlink) = GoogleLink::handles(
        parts(&rig, store.clone()),
        Box::new(RecordingBrowser::new()),
    );
    assert!(unlink.unlink(&account(1), true).is_some());
    assert_eq!(store.calls(), vec!["read", "delete"]);
    assert_eq!(rig.fake.log().revocations().len(), 1);
    assert!(store.inner.is_empty());
}

#[test]
fn an_unlink_without_revocation_only_forgets_and_a_forget_twice_is_fine() {
    let rig = Rig::new();
    rig.connect(1, Decision::allow());
    let (_sign_in, mut unlink, _browser) = handles(&rig);
    let before = rig.fake.log().len();
    assert_eq!(unlink.unlink(&account(1), false), None);
    assert_eq!(rig.fake.log().len(), before, "nothing was sent");
    assert_eq!(rig.store.token(&account(1)), None);
    assert!(rig.cache.get_valid(&account(1), 0, 0).is_none());

    rig.connect(2, Decision::allow());
    assert!(rig.store.token(&account(2)).is_some());
    unlink.forget(&account(2));
    unlink.forget(&account(2));
    assert_eq!(rig.store.token(&account(2)), None);
    assert!(rig.cache.get_valid(&account(2), 0, 0).is_none());
    rig.check_log();
}

#[test]
fn the_handles_are_send_and_print_nothing_secret() {
    fn send<T: Send>() {}
    send::<GoogleLink<MemoryTokenStore>>();
    send::<GoogleLink<CountingStore>>();
    let rig = Rig::new();
    rig.connect(1, Decision::allow());
    let link_parts = parts(&rig, rig.store.clone());
    let parts_text = format!("{link_parts:?}");
    let (sign_in, unlink) = GoogleLink::handles(link_parts, Box::new(RecordingBrowser::new()));
    let text = format!("{parts_text} {sign_in:?} {unlink:?}");
    assert_eq!(
        text,
        "LinkParts { cache: AccessCache(1 accounts), .. } \
         GoogleLink { sign_in: true, quitting: false, .. } \
         GoogleLink { sign_in: false, quitting: false, .. }"
    );
    let stored = rig.store.token(&account(1)).expect("stored");
    for secret in [stored.as_str(), SUB_A, "ann@", "account-", CLIENT_SECRET] {
        assert!(!text.contains(secret), "{text}");
    }
}
