//! The stored provider account as the core reads it (phase 2 design D.3, D.8.7; rulings R8-7,
//! R8-8, R8-11 and R8-12): the snapshot's `provider_accounts`, the calendar target of a Google
//! account's calendar, and what a run that is not a Google run does with such an account.
//!
//! The broker never writes a provider account. Every Google account here is written to the
//! store by hand, in one write that holds its record, its provider account and one provider
//! calendar for each calendar of the record, so that the store's checks I22 and I23 hold.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::CalendarTarget;
use fabric_broker_core::{Attachments, ProviderKind};
use fabric_desktop_contracts::common::CalendarRef;
use fabric_desktop_contracts::scalar::IanaZone;
use fabric_storage::{
    ConnectProblem, ListProblem, Mutation, ProviderAccountRow, ProviderCalendarRow,
    RevocationState, StoreFault,
};
use serde_json::{Value, json};

/// The Google account of these tests.
const GOOGLE: &str = "acct-g";
/// Its primary calendar.
const G_PRIMARY: &str = "cal-g-primary";
/// Its second calendar.
const G_TEAM: &str = "cal-g-team";

/// One calendar of a hand-written Google account.
struct GoogleCalendar {
    calendar_id: &'static str,
    google_id: &'static str,
    zone: &'static str,
    primary: bool,
    listed: bool,
}

/// The two calendars of `GOOGLE`: its primary one in Berlin, and a team calendar in New York.
fn google_calendars(team_listed: bool) -> [GoogleCalendar; 2] {
    [
        GoogleCalendar {
            calendar_id: G_PRIMARY,
            google_id: "primary-owner@example.com",
            zone: "Europe/Berlin",
            primary: true,
            listed: true,
        },
        GoogleCalendar {
            calendar_id: G_TEAM,
            google_id: "team-calendar@group.calendar.google.com",
            zone: "America/New_York",
            primary: false,
            listed: team_listed,
        },
    ]
}

/// Attachments with Google as the provider and a ready Isabelle prover.
fn google() -> Attachments {
    Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle()
    }
}

/// A connected provider account of `account_id` at revision 1, with a subject, its token named
/// and nothing else set.
fn provider_account(account_id: &str) -> ProviderAccountRow {
    ProviderAccountRow {
        account_id: id(account_id),
        revision: 1,
        provider: "google".to_owned(),
        subject: Some(format!("subject-{account_id}")),
        granted_scopes: Vec::new(),
        token_ref: Some(format!("refresh-token-v1.{account_id}")),
        connect_generation: 1,
        state_before_connect: None,
        connected_at_ms: None,
        refresh_token_ends_at_ms: None,
        calendars_listed_at_ms: None,
        last_connect_problem: None,
        auth_lost: None,
        revocation: None,
        last_list_problem: None,
        missing_scope: None,
    }
}

/// Writes a connected Google account `account_id` with `calendars` to the stopped broker's
/// store: its record (every calendar selected, access `owner`), its provider account and one
/// provider calendar at revision 1 for each calendar, in one write. The broker never makes this
/// write; a test that calls it says so.
fn google_account(h: &mut Harness, account_id: &str, calendars: &[GoogleCalendar]) {
    let ids: Vec<&str> = calendars.iter().map(|c| c.calendar_id).collect();
    let mut record = serde_json::to_value(account(account_id, &ids)).expect("an account");
    record["email"] = json!(format!("{account_id}@example.com"));
    let at = i64::try_from(h.now).expect("a time fits i64");
    let mut mutations = vec![
        Mutation::AccountPut {
            account: common::record(&record),
        },
        Mutation::ProviderAccountPut {
            row: provider_account(account_id),
        },
    ];
    for calendar in calendars {
        mutations.push(Mutation::ProviderCalendarPut {
            row: ProviderCalendarRow {
                account_id: id(account_id),
                calendar_id: id(calendar.calendar_id),
                provider_calendar_id: calendar.google_id.to_owned(),
                revision: 1,
                access_role: "owner".to_owned(),
                is_primary: calendar.primary,
                time_zone: IanaZone::new(calendar.zone).expect("a zone"),
                listed: calendar.listed,
                first_seen_ms: at,
                last_seen_ms: at,
            },
        });
    }
    h.write(mutations);
}

/// A run with `attachments`, the seeded agent and practice account, and the Google account
/// `GOOGLE` written by hand; the agent is connected on connection 1.
fn with_google_account(label: &str, attachments: Attachments, team_listed: bool) -> Harness {
    let mut h = Harness::new(label, attachments);
    h.setup();
    let _ = h.quit();
    google_account(&mut h, GOOGLE, &google_calendars(team_listed));
    h.advance(1_000);
    let _ = h.start();
    let _ = h.connect(1, AGENT);
    h
}

/// The snapshot's `provider_accounts`.
fn provider_accounts(h: &mut Harness) -> Vec<Value> {
    h.snapshot()["provider_accounts"]
        .as_array()
        .expect("provider_accounts")
        .clone()
}

/// The target of `calendar_id` of `account_id` with Google's id, zone and primary flag.
fn target(
    account_id: &str,
    calendar_id: &str,
    google_id: &str,
    zone: &str,
    primary: bool,
) -> CalendarTarget {
    CalendarTarget {
        calendar: CalendarRef {
            account_id: id(account_id),
            calendar_id: id(calendar_id),
        },
        provider_calendar_id: google_id.to_owned(),
        time_zone: IanaZone::new(zone).expect("a zone"),
        is_primary: primary,
    }
}

/// R8-12: a store with no provider account sends an empty `provider_accounts`, as before; the
/// seeded practice account has none.
#[test]
fn a_snapshot_without_provider_accounts_sends_none() {
    let mut h = Harness::new("ga-empty", isabelle());
    h.setup();
    assert_eq!(provider_accounts(&mut h), Vec::<Value>::new());
    h.verify();
}

/// R8-12, D.8.7: one entry for each stored provider account, in account id order, with each
/// member mapped: a stored `None` revocation and a stored `not_requested` are both
/// `not_requested`, the other three stored revocations map one to one, and the problems, the
/// end of the refresh token and the missing scope are the stored ones, null or set. The Google
/// accounts and every later `ProviderAccountPut` (revision plus one) are written by hand; the
/// broker makes none of these writes.
#[test]
fn the_snapshot_sends_every_stored_provider_account_with_each_member_mapped() {
    let mut h = Harness::new("ga-snapshot", isabelle());
    h.setup();
    let _ = h.quit();
    google_account(&mut h, "acct-g2", &[]);
    google_account(&mut h, GOOGLE, &google_calendars(true));
    h.advance(1_000);
    let _ = h.start();

    let blank = |account_id: &str| {
        json!({
            "account_id": account_id,
            "last_connect_problem": null,
            "last_list_problem": null,
            "missing_scope": null,
            "refresh_token_ends_at": null,
            "revocation": "not_requested"
        })
    };
    assert_eq!(
        provider_accounts(&mut h),
        vec![blank(GOOGLE), blank("acct-g2")],
        "in account id order, a stored None revocation is not_requested"
    );

    /// One stored form of the provider account and the names the snapshot sends for it.
    struct Case {
        revocation: (RevocationState, &'static str),
        list: (ListProblem, &'static str),
        connect: Option<(ConnectProblem, &'static str)>,
    }
    let cases = [
        Case {
            revocation: (RevocationState::NotRequested, "not_requested"),
            list: (ListProblem::TooManyCalendars, "too_many_calendars"),
            connect: Some((ConnectProblem::TimedOut, "timed_out")),
        },
        Case {
            revocation: (RevocationState::Pending, "pending"),
            list: (ListProblem::TooLarge, "too_large"),
            connect: Some((ConnectProblem::AlreadyAnAccount, "already_an_account")),
        },
        Case {
            revocation: (RevocationState::Revoked, "revoked"),
            list: (ListProblem::Rejected, "rejected"),
            connect: Some((ConnectProblem::NoRefreshToken, "no_refresh_token")),
        },
        Case {
            revocation: (RevocationState::NotConfirmed, "not_confirmed"),
            list: (ListProblem::Unreachable, "unreachable"),
            connect: None,
        },
    ];
    let ends_ms: i64 = 1_800_000_000_000;
    let mut row = provider_account(GOOGLE);
    for Case {
        revocation: (revocation, revocation_name),
        list: (list, list_name),
        connect,
    } in cases
    {
        let _ = h.quit();
        row.revision += 1;
        row.revocation = Some(revocation);
        row.last_list_problem = Some(list);
        row.last_connect_problem = connect.map(|(problem, _)| problem);
        row.refresh_token_ends_at_ms = Some(ends_ms);
        row.missing_scope = Some("https://www.googleapis.com/auth/calendar.events".to_owned());
        h.write(vec![Mutation::ProviderAccountPut { row: row.clone() }]);
        h.advance(1_000);
        let _ = h.start();
        assert_eq!(
            provider_accounts(&mut h),
            vec![
                json!({
                    "account_id": GOOGLE,
                    "last_connect_problem": connect.map(|(_, name)| name),
                    "last_list_problem": list_name,
                    "missing_scope": "https://www.googleapis.com/auth/calendar.events",
                    "refresh_token_ends_at": timestamp(1_800_000_000_000),
                    "revocation": revocation_name
                }),
                blank("acct-g2"),
            ],
            "{revocation_name}"
        );
    }
    h.verify();
}

/// R8-12: a stored missing scope that is not a label (here empty) is an invariant fault, which
/// halts the broker at the snapshot. The provider account is written by hand, as the broker
/// never writes one.
#[test]
fn a_stored_missing_scope_that_is_no_label_is_an_invariant_fault() {
    let mut h = with_google_account("ga-scope", isabelle(), true);
    let _ = h.quit();
    let mut row = provider_account(GOOGLE);
    row.revision = 2;
    row.missing_scope = Some(String::new());
    h.write(vec![Mutation::ProviderAccountPut { row }]);
    let _ = h.start();
    let (_, output) = h.owner("get_snapshot", json!({}));
    assert_eq!(
        output.halt,
        Some(StoreFault::Invariant {
            what: "a provider account's missing scope is a label"
        }),
        "the snapshot halts the broker"
    );
}

/// R8-8: a practice run on a store without provider rows dispatches as before: the order on
/// the seeded practice account carries the practice target (Google's id the calendar id, the
/// zone `Etc/UTC`, primary).
#[test]
fn a_practice_run_without_provider_rows_dispatches_to_the_practice_target() {
    let mut h = Harness::new("ga-practice", isabelle());
    h.setup();
    let (_, grant, fresh) = h.approved(1, "call-1", "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    assert_eq!(
        order.target,
        target(ACCOUNT, CALENDAR, CALENDAR, "Etc/UTC", true)
    );
    h.verify();
    assert!(h.read(|r| r.provider_accounts()).is_empty());
}

/// R8-11, D.3: under Google, a change on a Google account's calendar reaches its dispatch with
/// the target of the calendar's provider row: Google's id, the zone and the primary flag, for
/// the primary calendar and for one that is not primary. The Google account is written by hand;
/// the broker never writes one.
#[test]
fn a_google_run_dispatches_to_the_stored_target_of_a_google_calendar() {
    let mut h = with_google_account("ga-target", google(), true);
    for (call_id, calendar) in google_calendars(true).iter().enumerate() {
        let call_id = format!("call-{call_id}");
        let (_, grant, fresh) =
            h.approved_on(1, &call_id, GOOGLE, calendar.calendar_id, "one_request");
        let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
        assert!(output.halt.is_none());
        let orders = dispatches(&output);
        assert_eq!(orders.len(), 1, "one dispatch for {}", calendar.calendar_id);
        assert_eq!(
            orders[0].target,
            target(
                GOOGLE,
                calendar.calendar_id,
                calendar.google_id,
                calendar.zone,
                calendar.primary
            )
        );
    }
    h.verify();
}

/// R8-11, D.3: the target is read whatever `listed` says: a calendar of the record whose provider
/// row is `listed: false` still resolves to that row. The core never leaves such a calendar in
/// the record after a list (R8-34); the store accepts it, and the Google account is written by
/// hand, as the broker never writes one.
#[test]
fn a_google_calendar_that_is_not_listed_still_resolves_to_its_row() {
    let mut h = with_google_account("ga-unlisted", google(), false);
    let (_, grant, fresh) = h.approved_on(1, "call-1", GOOGLE, G_TEAM, "one_request");
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none());
    let orders = dispatches(&output);
    assert_eq!(orders.len(), 1);
    assert_eq!(
        orders[0].target,
        target(
            GOOGLE,
            G_TEAM,
            "team-calendar@group.calendar.google.com",
            "America/New_York",
            false
        )
    );
    h.verify();
}

/// 0.5.3 and R8-11: with no provider attached, or the practice provider, a run cannot carry out
/// a change on an account that has a provider account. A fresh Permit ends `undecided` with the
/// cause `no_provider`, and no dispatch is sent. The Google account is written by hand; the
/// broker never writes one.
#[test]
fn a_run_that_is_not_a_google_run_cannot_carry_out_a_change_on_a_google_account() {
    for (label, attachments) in [
        ("ga-none", isabelle_without_provider()),
        ("ga-practice-google", isabelle()),
    ] {
        let mut h = with_google_account(label, attachments, true);
        let (request_id, grant, fresh) =
            h.approved_on(1, "call-1", GOOGLE, G_PRIMARY, "one_request");
        let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
        assert!(output.halt.is_none(), "{label}");
        assert!(dispatches(&output).is_empty(), "{label}");
        assert_eq!(h.state(&request_id), "undecided", "{label}");
        assert_eq!(
            h.stored_cause(&request_id).as_deref(),
            Some("no_provider"),
            "{label}"
        );
        h.verify();
    }
}
