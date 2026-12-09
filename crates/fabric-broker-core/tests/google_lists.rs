//! The calendar list of a Google account, from its cause to its commit (phase 2 design D.9.1,
//! D.9.2; rulings R8-13 to R8-23 and R8-27 to R8-34): the ask at a start, the list's system
//! proof, its order, the two watchdogs, and the `provider.calendars` commit that applies the
//! answer.
//!
//! The broker never writes a provider account. Every Google account here is written to the
//! store by hand, in one write that holds its record, its provider account and its provider
//! calendars, so that the store's checks I22 and I23 hold. After every list commit the record's
//! calendars are checked to be exactly the provider calendars that are `listed` (R8-34).

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    ListAnswer, ListDone, ListOrder, ListedCalendarEntry, OrderProof, ProverStatus, ReadFailure,
    SystemProofJob,
};
use fabric_broker_core::{
    ACCOUNT_RESERVE_BYTES, Attachments, Input, Job, MAX_CALENDARS_PER_ACCOUNT, MAX_REPROOFS,
    ORDER_WATCHDOG_MARGIN_MS, Output, PROOF_WATCHDOG_MS, PROVIDER_CALL_MS, ProviderKind,
};
use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::common::FailureCode;
use fabric_desktop_contracts::owner::{Account, GrantEndReason};
use fabric_desktop_contracts::scalar::{Digest, IanaZone};
use fabric_storage::{
    ListProblem, Mutation, ProviderAccountRow, ProviderCalendarRow, SystemAction,
};
use serde_json::{Value, json};

/// The Google account of these tests.
const GOOGLE: &str = "acct-g";
/// Its primary calendar, in the fixture.
const PRIMARY: &str = "cal-g-primary";
/// A team calendar the account writes to, in the fixture.
const TEAM: &str = "cal-g-team";
/// A calendar the account reads, in the fixture.
const SHARED: &str = "cal-g-shared";
/// Google's ids of the three.
const PRIMARY_GID: &str = "primary-owner@example.com";
const TEAM_GID: &str = "team@group.calendar.google.com";
const SHARED_GID: &str = "shared@group.calendar.google.com";

/// One calendar of a hand-written Google account: its row, and its calendar in the record when
/// `in_record`.
#[derive(Clone)]
struct Cal {
    calendar_id: &'static str,
    google_id: &'static str,
    name: &'static str,
    access: &'static str,
    primary: bool,
    zone: &'static str,
    selected: bool,
    listed: bool,
    in_record: bool,
}

/// A calendar that is listed, in the record, not selected, owned, in Berlin.
fn cal(calendar_id: &'static str, google_id: &'static str, name: &'static str) -> Cal {
    Cal {
        calendar_id,
        google_id,
        name,
        access: "owner",
        primary: false,
        zone: "Europe/Berlin",
        selected: false,
        listed: true,
        in_record: true,
    }
}

/// The fixture's three calendars: the primary one (owner), the team one (writer), the shared
/// one (reader); none selected.
fn three() -> Vec<Cal> {
    vec![
        Cal {
            primary: true,
            ..cal(PRIMARY, PRIMARY_GID, "Primary")
        },
        Cal {
            access: "writer",
            ..cal(TEAM, TEAM_GID, "Team")
        },
        Cal {
            access: "reader",
            zone: "America/New_York",
            ..cal(SHARED, SHARED_GID, "Shared")
        },
    ]
}

/// The entry that names `c` as the fixture has it.
fn entry_of(c: &Cal) -> ListedCalendarEntry {
    entry(c.google_id, c.name, c.access, c.primary, c.zone)
}

/// A list entry.
fn entry(
    google_id: &str,
    name: &str,
    access: &str,
    primary: bool,
    zone: &str,
) -> ListedCalendarEntry {
    ListedCalendarEntry {
        provider_calendar_id: google_id.to_owned(),
        name: label(name),
        access_role: access.to_owned(),
        is_primary: primary,
        time_zone: IanaZone::new(zone).expect("a zone"),
    }
}

/// The entries of the fixture's three calendars, as the fixture has them.
fn same() -> Vec<ListedCalendarEntry> {
    three().iter().map(entry_of).collect()
}

/// Attachments with Google as the provider and a ready Isabelle prover.
fn google() -> Attachments {
    Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle()
    }
}

/// A provider account of `account_id` at revision 1, with a subject and its token named.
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

/// Writes the Google account `account_id` in `state` with `calendars` to the stopped broker's
/// store: its record, its provider account and one provider calendar at revision 1 for each
/// calendar, in one write. The broker never makes this write; a test that calls it says so.
fn hand_google(h: &mut Harness, account_id: &str, state: &str, calendars: &[Cal]) {
    let record: Vec<Value> = calendars
        .iter()
        .filter(|c| c.in_record)
        .map(|c| {
            json!({"calendar_id": c.calendar_id, "name": c.name, "access": c.access,
                   "selected": c.selected, "agent_drafts": false})
        })
        .collect();
    let account: Account = record_of(&json!({
        "account_id": account_id, "revision": 1, "state": state,
        "email": format!("{account_id}@example.com"), "calendars": record
    }));
    let at = i64::try_from(h.now).expect("a time fits i64");
    let mut mutations = vec![
        Mutation::AccountPut { account },
        Mutation::ProviderAccountPut {
            row: provider_account(account_id),
        },
    ];
    for c in calendars {
        mutations.push(Mutation::ProviderCalendarPut {
            row: ProviderCalendarRow {
                account_id: id(account_id),
                calendar_id: id(c.calendar_id),
                provider_calendar_id: c.google_id.to_owned(),
                revision: 1,
                access_role: c.access.to_owned(),
                is_primary: c.primary,
                time_zone: IanaZone::new(c.zone).expect("a zone"),
                listed: c.listed,
                first_seen_ms: at,
                last_seen_ms: at,
            },
        });
    }
    h.write(mutations);
}

/// `common::record` under a name that does not clash with the account record's own.
fn record_of<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    common::record(value)
}

/// A Google run with the seeded agent and practice account, stopped, and the connected Google
/// account `GOOGLE` with `calendars` written by hand.
fn stopped_with(label: &str, calendars: &[Cal]) -> Harness {
    let mut h = Harness::new(label, google());
    h.setup();
    let _ = h.quit();
    hand_google(&mut h, GOOGLE, "connected", calendars);
    h
}

/// The list proofs in `output`: system jobs on `ListCalendars` that serve no request.
fn list_proofs(output: &Output) -> Vec<SystemProofJob> {
    system_jobs(output)
        .into_iter()
        .filter(|j| matches!(j.action, SystemAction::ListCalendars { .. }))
        .collect()
}

/// The list orders in `output`.
fn list_orders(output: &Output) -> Vec<ListOrder> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::List(order) => Some(order.clone()),
            _ => None,
        })
        .collect()
}

/// The one list proof of `output`, permitted; returns the one list order that follows.
fn permit(h: &mut Harness, output: &Output) -> ListOrder {
    let jobs = list_proofs(output);
    assert_eq!(jobs.len(), 1, "one list proof");
    let answered = h.prove_system(system_done(&jobs[0], Outcome::Permit));
    assert!(answered.halt.is_none());
    let orders = list_orders(&answered);
    assert_eq!(orders.len(), 1, "one list order");
    orders.into_iter().next().expect("an order")
}

/// The answer `answer` to `order`, for its own account.
fn answer(h: &mut Harness, order: &ListOrder, answer: ListAnswer) -> Output {
    let account_id = order.account_id.as_str().to_owned();
    answer_for(h, order.order_id, &account_id, answer)
}

/// The answer `answer` with `order_id` and `account_id`.
fn answer_for(h: &mut Harness, order_id: u64, account_id: &str, answer: ListAnswer) -> Output {
    let output = h.handle(Input::Listed(ListDone {
        order_id,
        account_id: id(account_id),
        answer,
        finished_at_ms: h.now,
        account_signal: None,
    }));
    assert!(output.halt.is_none());
    output
}

/// Starts the stopped broker, permits the list the start asks for, answers its order with
/// `list`, and stops the broker; returns the answer's output. Then checks R8-34.
fn list_cycle(h: &mut Harness, list: ListAnswer) -> Output {
    h.advance(1_000);
    let started = h.start();
    let _ = h.subscribe();
    assert!(started.halt.is_none());
    let order = permit(h, &started);
    let output = answer(h, &order, list);
    let _ = h.quit();
    assert_record_is_the_listed_rows(h);
    output
}

/// What the stopped broker's store holds of `GOOGLE`: its record, its provider account and its
/// provider calendars.
fn stored(h: &mut Harness) -> (Account, ProviderAccountRow, Vec<ProviderCalendarRow>) {
    h.read(|r| {
        Ok((
            r.account(&id(GOOGLE))?.expect("the account"),
            r.provider_account(&id(GOOGLE))?
                .expect("its provider account"),
            r.provider_calendars(&id(GOOGLE))?,
        ))
    })
}

/// R8-34: the record's calendars are exactly the provider calendars that are `listed`.
fn assert_record_is_the_listed_rows(h: &mut Harness) {
    let (account, _, rows) = stored(h);
    let mut record: Vec<String> = account
        .calendars
        .iter()
        .map(|c| c.calendar_id.as_str().to_owned())
        .collect();
    let mut listed: Vec<String> = rows
        .iter()
        .filter(|r| r.listed)
        .map(|r| r.calendar_id.as_str().to_owned())
        .collect();
    record.sort();
    listed.sort();
    assert_eq!(record, listed, "the record is the listed rows (R8-34)");
}

/// The row of Google's id `google_id`.
fn row_of<'a>(rows: &'a [ProviderCalendarRow], google_id: &str) -> &'a ProviderCalendarRow {
    rows.iter()
        .find(|r| r.provider_calendar_id == google_id)
        .unwrap_or_else(|| panic!("no row of {google_id}"))
}

/// The stored value of the revocation epoch.
fn revocation_epoch(h: &Harness) -> i64 {
    h.raw()
        .query_row(
            "SELECT value FROM counters WHERE name = 'revocation_epoch'",
            [],
            |row| row.get(0),
        )
        .expect("read the revocation epoch")
}

/// The list proofs recorded, which serve no request.
fn recorded_list_proofs(h: &Harness) -> i64 {
    h.raw()
        .query_row(
            "SELECT count(*) FROM system_proofs WHERE action_kind = 'list_calendars' \
             AND serves_request_id IS NULL",
            [],
            |row| row.get(0),
        )
        .expect("count the list proofs")
}

/// The kinds of the notices in `output`, in order.
fn kinds(output: &Output) -> Vec<String> {
    notices(output)
        .iter()
        .map(|n| n["change"]["kind"].as_str().expect("a kind").to_owned())
        .collect()
}

/// `GOOGLE`'s record in the running broker's snapshot.
fn snapshot_account(h: &mut Harness) -> Value {
    h.snapshot()["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|a| a["account_id"] == json!(GOOGLE))
        .cloned()
        .expect("the Google account")
}

/// `select_calendars` on `GOOGLE` at its current revision, in the running broker.
fn select(h: &mut Harness, selected: &[&str], drafts: Option<&str>) {
    let revision = snapshot_account(h)["revision"].clone();
    let _ = h.ok(
        "select_calendars",
        json!({"account_id": GOOGLE, "expected_revision": revision, "selected": selected,
               "agent_drafts": drafts}),
    );
}

/// `disconnect_google` on `GOOGLE` at its current revision, in the running broker.
fn disconnect(h: &mut Harness) {
    let revision = snapshot_account(h)["revision"].clone();
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": GOOGLE, "expected_revision": revision,
               "revoke_provider_token": false}),
    );
}

/// The stored list problem of `GOOGLE`.
fn problem(h: &mut Harness) -> Option<ListProblem> {
    stored(h).1.last_list_problem
}

// The ask and the start.

/// The account a list proof lists; it serves no request.
fn listed_account(job: &SystemProofJob) -> String {
    assert!(job.serves.is_none() && job.expects.is_none());
    match &job.action {
        SystemAction::ListCalendars { account_id } => account_id.as_str().to_owned(),
        _ => unreachable!(),
    }
}

/// R8-15, R8-16, R8-17, R8-49: at a start with the prover ready, each connected Google account
/// gets one list proof: a system job on `ListCalendars` of the account that serves no request.
/// One list proof is in flight at a time (R8-49): the start hands out one, and the second
/// account's leaves once the first has ended with its permit. With the prover starting, none is
/// handed out until the prover is `Ready`, and then one, and the second again once the first
/// has ended with its permit. The Google accounts are written by
/// hand; the broker never makes that write.
#[test]
fn a_start_proves_the_list_of_each_connected_google_account() {
    let mut h = stopped_with("gl-start", &three());
    hand_google(&mut h, "acct-g2", "connected", &[]);
    let output = h.start();
    let first = list_proofs(&output);
    assert_eq!(first.len(), 1, "one list proof at a time");
    let permitted = h.prove_system(system_done(&first[0], Outcome::Permit));
    assert_eq!(list_orders(&permitted).len(), 1, "the first list's order");
    let second = list_proofs(&permitted);
    assert_eq!(second.len(), 1, "the second list proof follows");
    let mut listed = vec![listed_account(&first[0]), listed_account(&second[0])];
    listed.sort();
    assert_eq!(listed, vec![GOOGLE.to_owned(), "acct-g2".to_owned()]);
    let _ = h.quit();

    h.attachments = Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle_starting()
    };
    h.advance(1_000);
    let output = h.start();
    assert!(list_proofs(&output).is_empty(), "the prover is starting");
    let output = h.tick();
    assert!(list_proofs(&output).is_empty(), "the list stays wanted");
    let output = h.handle(Input::ProverHealth(ProverStatus::Ready));
    let first = list_proofs(&output);
    assert_eq!(first.len(), 1, "the lists start once Ready, one at a time");
    let permitted = h.prove_system(system_done(&first[0], Outcome::Permit));
    assert_eq!(list_orders(&permitted).len(), 1, "the first list's order");
    let second = list_proofs(&permitted);
    assert_eq!(second.len(), 1, "the second list proof follows");
    let mut listed = vec![listed_account(&first[0]), listed_account(&second[0])];
    listed.sort();
    assert_eq!(listed, vec![GOOGLE.to_owned(), "acct-g2".to_owned()]);
    h.verify();
}

/// R8-7, R8-16: a practice run never lists, not even a Google account; a Google run never lists
/// the practice account, which has no provider account, nor a Google account that is not
/// `connected`. In that same store a connected Google account then gets exactly one list proof,
/// and the others none. The Google accounts are written by hand; the broker never makes that
/// write.
#[test]
fn only_a_connected_google_account_in_a_google_run_is_listed() {
    let mut h = Harness::new("gl-practice", isabelle());
    h.setup();
    let _ = h.quit();
    hand_google(&mut h, GOOGLE, "connected", &three());
    let output = h.start();
    assert!(
        list_proofs(&output).is_empty(),
        "a practice run lists nothing"
    );
    assert!(list_proofs(&h.tick()).is_empty());
    h.verify();

    let mut h = Harness::new("gl-only-practice", google());
    h.setup();
    let _ = h.quit();
    let output = h.start();
    assert!(list_proofs(&output).is_empty(), "the practice account");
    let _ = h.quit();
    hand_google(&mut h, GOOGLE, "disconnected", &three());
    hand_google(&mut h, "acct-g2", "reauthentication_required", &[]);
    let output = h.start();
    assert!(
        list_proofs(&output).is_empty(),
        "no connected Google account"
    );
    let _ = h.quit();
    hand_google(&mut h, "acct-g3", "connected", &[]);
    h.advance(1_000);
    let output = h.start();
    let listed: Vec<SystemAction> = list_proofs(&output).into_iter().map(|j| j.action).collect();
    assert_eq!(
        listed,
        vec![SystemAction::ListCalendars {
            account_id: id("acct-g3")
        }],
        "only the connected Google account is listed"
    );
    h.verify();
}

// The proof.

/// R8-18, R8-20: a permitted list proof is recorded, serving no request, and sends one list
/// order on the account with the proof's id and the action's digest, numbered as orders are and
/// due `PROVIDER_CALL_MS` after the commit of the permit, not after the proof's start: the clock
/// moves between the two. The Google account is written by hand; the broker never makes that
/// write.
#[test]
fn a_permitted_list_proof_is_recorded_and_sends_one_list_order() {
    let mut h = stopped_with("gl-permit", &three());
    let output = h.start();
    let jobs = list_proofs(&output);
    assert_eq!(jobs.len(), 1);
    let started_at = h.now;
    // Less than `PROOF_WATCHDOG_MS`: the proof is still in flight.
    h.advance(5_000);
    let done = system_done(&jobs[0], Outcome::Permit);
    let answered = h.prove_system(done.clone());
    assert!(answered.halt.is_none());
    let orders = list_orders(&answered);
    assert_eq!(orders.len(), 1);
    let order = &orders[0];
    assert_eq!(order.order_id, 1, "the run's first order");
    assert_eq!(order.account_id, id(GOOGLE));
    assert_eq!(
        order.proof,
        OrderProof::System {
            proof_id: done.proof_id.clone().expect("a proof"),
            action_digest: jobs[0].action_digest.clone(),
        }
    );
    assert_eq!(order.deadline_ms, h.now + PROVIDER_CALL_MS);
    assert_ne!(order.deadline_ms, started_at + PROVIDER_CALL_MS);
    assert_eq!(recorded_list_proofs(&h), 1);
    h.verify();
}

/// R8-18, R8-49: a list proof that does not permit is recorded and sends no order, sets no
/// problem, and no new proof follows on later ticks. A result with no report and a report bound
/// to another digest are not recorded and start the list again (a new proof) at once, at most
/// `MAX_REPROOFS` times; then no proof follows at once, the next due time is
/// `LIST_MIN_INTERVAL_MS` later, and at it the list starts again (R8-49: such a cause never drops
/// a list for the run); no order, no problem. The Google account is written by hand; the broker
/// never makes that write.
#[test]
fn a_list_proof_that_does_not_permit_sends_no_order_and_sets_no_problem() {
    for outcome in [Outcome::Block, Outcome::NeedApproval, Outcome::Undecided] {
        let mut h = stopped_with("gl-refused", &three());
        let output = h.start();
        let job = list_proofs(&output).remove(0);
        let answered = h.prove_system(system_done(&job, outcome));
        assert!(list_orders(&answered).is_empty());
        assert!(list_proofs(&answered).is_empty());
        h.advance(PROOF_WATCHDOG_MS + 1);
        let later = h.tick();
        assert!(list_proofs(&later).is_empty() && list_orders(&later).is_empty());
        assert_eq!(recorded_list_proofs(&h), 1);
        let _ = h.quit();
        assert_eq!(problem(&mut h), None);
        h.verify();
    }

    let other = Digest::new(format!("sha256:{}", "0".repeat(64))).expect("a digest");
    for unbound in [false, true] {
        let mut h = stopped_with("gl-no-report", &three());
        let output = h.start();
        let mut job = list_proofs(&output).remove(0);
        for round in 0..=MAX_REPROOFS {
            let done = if unbound {
                let mut done = system_done(&job, Outcome::Permit);
                done.action_digest = Some(other.clone());
                done
            } else {
                system_no_report(&job)
            };
            let answered = h.prove_system(done);
            assert!(list_orders(&answered).is_empty());
            let again = list_proofs(&answered);
            if round < MAX_REPROOFS {
                assert_eq!(again.len(), 1, "round {round}: a new proof");
                job = again.into_iter().next().expect("a proof");
            } else {
                assert!(again.is_empty(), "no new proof at once");
            }
        }
        assert!(list_proofs(&h.tick()).is_empty());
        assert_waits_the_interval(&mut h);
        assert_eq!(recorded_list_proofs(&h), 0);
        let _ = h.quit();
        assert_eq!(problem(&mut h), None);
        h.verify();
    }
}

/// R8-18, R8-49: a permit whose fence changed between the proof's start and its result starts a
/// new list proof at once, at most `MAX_REPROOFS` times; then no proof follows at once, and the
/// list starts again `LIST_MIN_INTERVAL_MS` later (R8-49: such a cause never drops a list for the
/// run); no order and no problem. The Google account is written by hand; the broker never makes
/// that write.
#[test]
fn a_changed_fence_proves_the_list_again_at_most_max_reproofs_times() {
    let mut h = stopped_with("gl-fence", &three());
    let output = h.start();
    let mut job = list_proofs(&output).remove(0);
    for round in 0..=MAX_REPROOFS {
        h.change_fence();
        let answered = h.prove_system(system_done(&job, Outcome::Permit));
        assert!(list_orders(&answered).is_empty(), "round {round}");
        let again = list_proofs(&answered);
        if round < MAX_REPROOFS {
            assert_eq!(again.len(), 1, "round {round}");
            job = again.into_iter().next().expect("a proof");
        } else {
            assert!(again.is_empty(), "no new proof at once");
        }
    }
    assert!(list_proofs(&h.tick()).is_empty());
    assert_waits_the_interval(&mut h);
    let recorded = i64::from(MAX_REPROOFS) + 1;
    assert_eq!(
        recorded_list_proofs(&h),
        recorded,
        "every permit is recorded"
    );
    let _ = h.quit();
    assert_eq!(problem(&mut h), None);
    h.verify();
}

/// R8-17: a list's start is a write that applies no mutation, so it leaves no ledger row: the
/// ledger head after the start's own commit equals the head once the list proof left, when
/// the prover became ready. The Google account is written by hand; the broker never makes that
/// write.
#[test]
fn a_list_start_writes_no_ledger_row() {
    let mut h = stopped_with("gl-no-row", &three());
    h.attachments = Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle_starting()
    };
    let started = h.start();
    assert!(list_proofs(&started).is_empty());
    let head = h.ledger_head();
    let ready = h.handle(Input::ProverHealth(ProverStatus::Ready));
    assert_eq!(list_proofs(&ready).len(), 1, "the list proof left");
    assert_eq!(h.ledger_head(), head);
    h.verify();
}

/// The least interval of a list after its new starts are used up (R8-49), in ms.
const LIST_MIN_INTERVAL_MS: u64 = 60_000;

/// R8-49: the list of `GOOGLE`, whose new starts were just used up with no proof in flight and
/// nothing else waiting, names `LIST_MIN_INTERVAL_MS` from now as the next due time; one ms
/// before it nothing starts, and at it one list proof of `GOOGLE` leaves.
fn assert_waits_the_interval(h: &mut Harness) {
    let at = h.now + LIST_MIN_INTERVAL_MS;
    assert_eq!(
        h.broker().next_due_ms(),
        Some(at),
        "the list waits the interval"
    );
    h.now = at - 1;
    assert!(list_proofs(&h.tick()).is_empty(), "not before the interval");
    h.now = at;
    let started = list_proofs(&h.tick());
    assert_eq!(started.len(), 1, "the list starts again");
    assert_eq!(listed_account(&started[0]), GOOGLE);
}

// The watchdogs.

/// R8-19, R8-49: a list proof past its deadline leaves, its late result is ignored, and the
/// list starts again with a new proof at once while the count allows; then no proof follows at
/// once, and the list starts again `LIST_MIN_INTERVAL_MS` later (R8-49: such a cause never drops
/// a list for the run). The Google account is written by hand; the broker never makes that
/// write.
#[test]
fn a_list_proof_past_its_deadline_starts_the_list_again_then_waits_the_interval() {
    let mut h = stopped_with("gl-proof-watchdog", &three());
    let output = h.start();
    let mut job = list_proofs(&output).remove(0);
    for round in 0..=MAX_REPROOFS {
        h.advance(PROOF_WATCHDOG_MS + 1);
        let ticked = h.tick();
        let late = h.prove_system(system_done(&job, Outcome::Permit));
        assert!(
            list_orders(&late).is_empty(),
            "round {round}: a late result is ignored"
        );
        assert!(list_proofs(&late).is_empty());
        let again = list_proofs(&ticked);
        if round < MAX_REPROOFS {
            assert_eq!(again.len(), 1, "round {round}");
            job = again.into_iter().next().expect("a proof");
        } else {
            assert!(again.is_empty(), "no new proof at once");
        }
    }
    assert_waits_the_interval(&mut h);
    assert_eq!(recorded_list_proofs(&h), 0);
    let _ = h.quit();
    assert_eq!(problem(&mut h), None);
    h.verify();
}

/// R8-19, R8-38: with no request due in the store, a list order's watchdog fires at its time:
/// the next due time names the watchdog before it fires and moves past it afterwards, and the
/// order ends as a transient failure, `unreachable`. The Google account is written by hand; the
/// broker never makes that write.
#[test]
fn a_list_order_past_its_watchdog_sets_unreachable() {
    let mut h = stopped_with("gl-order-watchdog", &three());
    let output = h.start();
    let _ = h.subscribe();
    let order = permit(&mut h, &output);
    let watchdog = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    assert_eq!(h.broker().next_due_ms(), Some(watchdog));
    h.now = watchdog - 1;
    let before = h.tick();
    assert!(notices_of(&before, "provider_account").is_empty());
    assert_eq!(h.broker().next_due_ms(), Some(watchdog));
    h.now = watchdog;
    let fired = h.tick();
    assert_eq!(notices_of(&fired, "provider_account").len(), 1);
    assert!(h.broker().next_due_ms().is_none_or(|due| due > watchdog));
    let late = answer(&mut h, &order, ListAnswer::Listed(same()));
    assert!(notices(&late).is_empty(), "a late answer is ignored");
    let _ = h.quit();
    assert_eq!(problem(&mut h), Some(ListProblem::Unreachable));
    assert_record_is_the_listed_rows(&mut h);
    h.verify();
}

/// R8-19, R8-21, R8-23: a `disconnect_google` while a list order is in flight, then the order's
/// watchdog: the watchdog fires (the next due time moves past it) and writes no commit, and a
/// late answer to the order with a changed list writes nothing either. The Google account is
/// written by hand; the broker never makes that write.
#[test]
fn a_list_order_of_a_disconnected_account_writes_nothing_at_its_watchdog() {
    let mut h = stopped_with("gl-disconnect-watchdog", &three());
    let output = h.start();
    let order = permit(&mut h, &output);
    disconnect(&mut h);
    let head = h.ledger_head();
    let watchdog = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    h.now = watchdog;
    let fired = h.tick();
    assert!(fired.halt.is_none());
    assert_eq!(h.ledger_head(), head, "the watchdog writes no commit");
    assert!(
        h.broker().next_due_ms().is_none_or(|due| due > watchdog),
        "the watchdog fired"
    );
    let changed = vec![
        entry(PRIMARY_GID, "Renamed", "owner", true, "Europe/Berlin"),
        entry(
            "new@group.calendar.google.com",
            "New",
            "owner",
            false,
            "Europe/Berlin",
        ),
    ];
    let _ = answer(&mut h, &order, ListAnswer::Listed(changed));
    assert_eq!(h.ledger_head(), head, "a late answer writes nothing");
    let _ = h.quit();
    assert_eq!(problem(&mut h), None);
    h.verify();
}

// The answer's match.

/// R8-21: with one list in flight for the account, an answer with an unknown order id, one with
/// another account's id, one for an account disconnected since the order, and an answer sent
/// twice change nothing. The disconnect itself puts the provider account (R8-43); the late
/// answer changes nothing after it. The Google accounts are written by hand; the broker never
/// makes that write.
#[test]
fn an_answer_that_matches_no_list_in_flight_changes_nothing() {
    let changed = vec![
        entry(PRIMARY_GID, "Renamed", "owner", true, "Europe/Berlin"),
        entry(
            "new@group.calendar.google.com",
            "New",
            "owner",
            false,
            "Europe/Berlin",
        ),
    ];

    let mut h = stopped_with("gl-unknown", &three());
    hand_google(&mut h, "acct-g2", "connected", &[]);
    let output = h.start();
    let jobs = list_proofs(&output);
    let job = jobs
        .iter()
        .find(|j| matches!(&j.action, SystemAction::ListCalendars { account_id } if account_id.as_str() == GOOGLE))
        .expect("the list proof of GOOGLE");
    let answered = h.prove_system(system_done(job, Outcome::Permit));
    let order = list_orders(&answered).remove(0);
    let head = h.ledger_head();
    let _ = answer_for(
        &mut h,
        order.order_id + 100,
        GOOGLE,
        ListAnswer::Listed(changed.clone()),
    );
    let _ = answer_for(
        &mut h,
        order.order_id,
        "acct-g2",
        ListAnswer::Listed(changed.clone()),
    );
    assert_eq!(h.ledger_head(), head, "unknown id and another account");
    // The answer for another account ended the order: the right answer now matches nothing.
    let _ = answer(&mut h, &order, ListAnswer::Listed(changed.clone()));
    assert_eq!(
        h.ledger_head(),
        head,
        "the order left with the first answer"
    );
    let _ = h.quit();
    let (account, provider, _) = stored(&mut h);
    assert_eq!(account.revision.get(), 1);
    assert_eq!(provider.revision, 1);

    // Disconnected since the order.
    let mut h = stopped_with("gl-disconnected", &three());
    let output = h.start();
    let _ = h.subscribe();
    let order = permit(&mut h, &output);
    disconnect(&mut h);
    let disconnected: ProviderAccountRow = {
        let record: String = h
            .raw()
            .query_row(
                "SELECT record FROM provider_accounts WHERE account_id = ?1",
                [GOOGLE],
                |row| row.get(0),
            )
            .expect("the provider account");
        serde_json::from_str(&record).expect("a provider account record")
    };
    let head = h.ledger_head();
    let _ = answer(&mut h, &order, ListAnswer::Listed(changed.clone()));
    assert_eq!(
        h.ledger_head(),
        head,
        "an account disconnected since the order"
    );
    let _ = h.quit();
    let (_, provider, rows) = stored(&mut h);
    assert_eq!(provider, disconnected, "as the disconnect left it");
    assert!(rows.iter().all(|r| r.revision == 1));

    // Twice.
    let mut h = stopped_with("gl-twice", &three());
    let output = h.start();
    let order = permit(&mut h, &output);
    let _ = answer(&mut h, &order, ListAnswer::Listed(changed.clone()));
    let head = h.ledger_head();
    let again = answer(&mut h, &order, ListAnswer::Listed(same()));
    assert!(notices(&again).is_empty());
    assert_eq!(h.ledger_head(), head, "the same answer again");
    let _ = h.quit();
    assert_record_is_the_listed_rows(&mut h);
    h.verify();
}

// The commit.

/// R8-29, R8-30, R8-32: the first list of an account with no calendar makes a row at revision 1
/// with a `cal-` id for each entry, listed, with the entry's role, primary flag and zone, first
/// and last seen at the commit's time, which is the provider account's `calendars_listed_at_ms`;
/// the record gets the calendars in the answer's order, none selected; the account's revision
/// rises by one, the revocation epoch once, and the account's notice is the last. The Google
/// account is written by hand; the broker never makes that write.
#[test]
fn the_first_list_makes_the_rows_and_the_record() {
    let mut h = stopped_with("gl-first", &[]);
    let epoch = revocation_epoch(&h);
    let output = list_cycle(&mut h, ListAnswer::Listed(same()));
    assert_eq!(kinds(&output).last().map(String::as_str), Some("account"));
    assert_eq!(notices_of(&output, "account").len(), 1);
    assert!(
        notices_of(&output, "provider_account").is_empty(),
        "no problem was stored"
    );
    assert_eq!(revocation_epoch(&h), epoch + 1, "raised once");
    let (account, provider, rows) = stored(&mut h);
    assert_eq!(account.revision.get(), 2);
    assert_eq!(rows.len(), 3);
    let names: Vec<&str> = account.calendars.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["Primary", "Team", "Shared"]);
    let listed_at = provider.calendars_listed_at_ms.expect("listed now");
    for (calendar, c) in account.calendars.iter().zip(three()) {
        let row = row_of(&rows, c.google_id);
        assert_eq!(row.calendar_id, calendar.calendar_id);
        assert!(calendar.calendar_id.as_str().starts_with("cal-"));
        assert_eq!(calendar.calendar_id.as_str().len(), "cal-".len() + 32);
        assert_eq!(row.revision, 1);
        assert!(row.listed);
        assert_eq!(row.access_role, c.access);
        assert_eq!(row.is_primary, c.primary);
        assert_eq!(row.time_zone.as_str(), c.zone);
        assert_eq!(row.first_seen_ms, listed_at, "first seen at the commit");
        assert_eq!(row.last_seen_ms, listed_at, "last seen at the commit");
        assert_eq!(
            serde_json::to_value(calendar.access).unwrap(),
            json!(c.access)
        );
        assert!(!calendar.selected && !calendar.agent_drafts);
    }
    assert_eq!(provider.revision, 2);
    assert!(provider.calendars_listed_at_ms.is_some());
    assert_eq!(provider.last_list_problem, None);
    h.verify();
}

/// R8-30, R8-32, CO7 d: a list that names the calendars as the record has them, or only in
/// another order, writes only the provider account: no account notice, no epoch, the record's
/// revision stays, no row is put. A renamed calendar changes the record. A changed zone or
/// primary flag alone puts the row and leaves the record. The Google account is written by
/// hand; the broker never makes that write.
#[test]
fn an_unchanged_list_writes_only_the_provider_account() {
    let mut h = stopped_with("gl-unchanged", &three());
    let epoch = revocation_epoch(&h);
    let output = list_cycle(&mut h, ListAnswer::Listed(same()));
    assert!(notices(&output).is_empty());
    let mut reordered = same();
    reordered.reverse();
    let output = list_cycle(&mut h, ListAnswer::Listed(reordered));
    assert!(notices(&output).is_empty(), "a list that only reorders");
    assert_eq!(revocation_epoch(&h), epoch);
    let (account, provider, rows) = stored(&mut h);
    assert_eq!(account.revision.get(), 1);
    assert_eq!(provider.revision, 3);
    assert!(rows.iter().all(|r| r.revision == 1), "no row is put");

    let mut moved = same();
    moved[2].time_zone = IanaZone::new("Asia/Tokyo").expect("a zone");
    moved[1].is_primary = true;
    moved[0].is_primary = false;
    let output = list_cycle(&mut h, ListAnswer::Listed(moved));
    assert!(notices(&output).is_empty());
    assert_eq!(revocation_epoch(&h), epoch);
    let (account, _, rows) = stored(&mut h);
    assert_eq!(
        account.revision.get(),
        1,
        "zone and primary are no part of the record"
    );
    assert_eq!(row_of(&rows, SHARED_GID).revision, 2);
    assert_eq!(row_of(&rows, SHARED_GID).time_zone.as_str(), "Asia/Tokyo");
    assert!(row_of(&rows, TEAM_GID).is_primary && !row_of(&rows, PRIMARY_GID).is_primary);
    assert_eq!(row_of(&rows, PRIMARY_GID).revision, 2);

    let mut renamed = same();
    renamed[1].name = label("Team, renamed");
    renamed[1].is_primary = true;
    renamed[0].is_primary = false;
    renamed[2].time_zone = IanaZone::new("Asia/Tokyo").expect("a zone");
    let output = list_cycle(&mut h, ListAnswer::Listed(renamed));
    assert_eq!(kinds(&output), vec!["account".to_owned()]);
    assert_eq!(revocation_epoch(&h), epoch + 1);
    let (account, _, rows) = stored(&mut h);
    assert_eq!(account.revision.get(), 2);
    assert_eq!(account.calendars[1].name.as_str(), "Team, renamed");
    assert!(rows.iter().all(|r| r.revision <= 2), "a rename puts no row");
    h.verify();
}

/// R8-29, R8-30: a calendar that leaves gets `listed: false` with `last_seen_ms` the earlier
/// `calendars_listed_at_ms`, and leaves the record; when it returns it keeps its id and its
/// `first_seen_ms`, is listed again and comes back not selected. The Google account is written
/// by hand; the broker never makes that write.
#[test]
fn a_calendar_that_leaves_and_returns_keeps_its_id_and_comes_back_unselected() {
    let mut h = stopped_with("gl-leave", &three());
    let _ = list_cycle(&mut h, ListAnswer::Listed(same()));
    let (_, provider, rows) = stored(&mut h);
    let listed_at = provider.calendars_listed_at_ms.expect("listed");
    let first_seen = row_of(&rows, TEAM_GID).first_seen_ms;

    h.advance(1_000);
    let _ = h.start();
    select(&mut h, &[PRIMARY, TEAM], None);
    let _ = h.quit();

    let without: Vec<ListedCalendarEntry> = same()
        .into_iter()
        .filter(|e| e.provider_calendar_id != TEAM_GID)
        .collect();
    let _ = list_cycle(&mut h, ListAnswer::Listed(without));
    let (account, _, rows) = stored(&mut h);
    let team = row_of(&rows, TEAM_GID);
    assert!(!team.listed);
    assert_eq!(team.last_seen_ms, listed_at);
    assert!(
        account
            .calendars
            .iter()
            .all(|c| c.calendar_id.as_str() != TEAM)
    );

    let _ = list_cycle(&mut h, ListAnswer::Listed(same()));
    let (account, _, rows) = stored(&mut h);
    let team = row_of(&rows, TEAM_GID);
    assert!(team.listed);
    assert_eq!(team.calendar_id.as_str(), TEAM);
    assert_eq!(team.first_seen_ms, first_seen);
    let back = account
        .calendars
        .iter()
        .find(|c| c.calendar_id.as_str() == TEAM)
        .expect("the team calendar is back");
    assert!(!back.selected);
    assert_eq!(
        account.calendars.last().map(|c| c.calendar_id.as_str()),
        Some(TEAM),
        "a calendar that comes is appended"
    );
    h.verify();
}

/// R8-29: a listed row that no entry names, in an account that was never listed, gets
/// `listed: false` with its own `last_seen_ms`, not the commit's time. The case is reached only
/// by a hand-written fixture: a Google account with listed rows and no `calendars_listed_at_ms`;
/// the broker never makes that write.
#[test]
fn a_calendar_that_leaves_an_account_never_listed_keeps_its_own_last_seen() {
    let mut h = stopped_with("gl-never-listed", &three());
    let (_, provider, rows) = stored(&mut h);
    assert_eq!(provider.calendars_listed_at_ms, None, "never listed");
    let own = row_of(&rows, TEAM_GID).last_seen_ms;
    let without: Vec<ListedCalendarEntry> = same()
        .into_iter()
        .filter(|e| e.provider_calendar_id != TEAM_GID)
        .collect();
    let _ = list_cycle(&mut h, ListAnswer::Listed(without));
    let (_, provider, rows) = stored(&mut h);
    let listed_at = provider.calendars_listed_at_ms.expect("listed now");
    let team = row_of(&rows, TEAM_GID);
    assert!(!team.listed);
    assert_eq!(team.revision, 2);
    assert_eq!(team.last_seen_ms, own, "the row's own last seen");
    assert_ne!(team.last_seen_ms, listed_at, "not the commit's time");
    h.verify();
}

/// R8-30, R8-34: where the record and a row's flag differ (a hand-written fixture; the core
/// never leaves such a store), the record decides: a calendar of the record whose row is
/// `listed: false` and that the answer names stays, keeps its selection, and its row is listed
/// again; a row `listed: true` whose calendar is not in the record and that the answer names
/// comes, not selected. The broker never writes this fixture.
#[test]
fn the_record_decides_whether_a_calendar_stays_or_comes() {
    let calendars = vec![
        Cal {
            primary: true,
            selected: true,
            ..cal(PRIMARY, PRIMARY_GID, "Primary")
        },
        Cal {
            access: "writer",
            selected: true,
            listed: false,
            ..cal(TEAM, TEAM_GID, "Team")
        },
        Cal {
            access: "reader",
            zone: "America/New_York",
            in_record: false,
            ..cal(SHARED, SHARED_GID, "Shared")
        },
    ];
    let mut h = stopped_with("gl-differ", &calendars);
    let _ = list_cycle(&mut h, ListAnswer::Listed(same()));
    let (account, _, rows) = stored(&mut h);
    let ids: Vec<&str> = account
        .calendars
        .iter()
        .map(|c| c.calendar_id.as_str())
        .collect();
    assert_eq!(ids, vec![PRIMARY, TEAM, SHARED]);
    assert!(
        account.calendars[1].selected,
        "the team calendar stays selected"
    );
    assert!(
        !account.calendars[2].selected,
        "the shared calendar comes unselected"
    );
    assert!(row_of(&rows, TEAM_GID).listed);
    assert_eq!(row_of(&rows, TEAM_GID).revision, 2);
    assert_eq!(
        row_of(&rows, SHARED_GID).revision,
        1,
        "a listed row needs no put"
    );
    h.verify();
}

// Reductions.

/// The fixture of the reduction tests, set through the owner channel: the three calendars and
/// an unselected fourth one; the primary, team and shared calendars selected and the team one
/// Agent Drafts; a live one-request grant and a pending approval on the primary and on the team
/// calendar. Returns the harness, stopped, and the grants and pending requests by calendar.
fn reduction_fixture(label: &str) -> (Harness, [(String, String); 2]) {
    let mut calendars = three();
    calendars.push(cal(
        "cal-g-extra",
        "extra@group.calendar.google.com",
        "Extra",
    ));
    let mut h = stopped_with(label, &calendars);
    h.advance(1_000);
    let _ = h.start();
    let _ = h.connect(1, AGENT);
    select(&mut h, &[PRIMARY, TEAM, SHARED], Some(TEAM));
    let mut made = Vec::new();
    for (n, calendar) in [PRIMARY, TEAM].into_iter().enumerate() {
        let (_, grant, _) =
            h.approved_on(1, &format!("call-g{n}"), GOOGLE, calendar, "one_request");
        let pending = h.pending_on(1, &format!("call-p{n}"), GOOGLE, calendar);
        made.push((grant, pending));
    }
    let _ = h.quit();
    let made: [(String, String); 2] = made.try_into().expect("two calendars");
    (h, made)
}

/// The end reason of the grant `grant_id`, `None` while it is live.
fn end_reason(h: &mut Harness, grant_id: &str) -> Option<GrantEndReason> {
    h.read(|r| r.grant(&id(grant_id)))
        .expect("the grant")
        .ended
        .map(|e| e.reason)
}

/// The state of the request `request_id`.
fn request_state(h: &mut Harness, request_id: &str) -> RequestState {
    h.read(|r| r.request(&id(request_id)))
        .expect("the request")
        .row
        .request
        .status
        .state()
}

/// R8-29, R8-31, R8-32: a selected calendar that leaves the record (the primary one) and one
/// whose access falls (the team one, writer to reader) end their live grants
/// `authority_reduced` and make their pending approvals stale; the team calendar's Agent Drafts
/// flag is cleared, it stays selected and takes the access `reader`, and its row is put again
/// with the role `reader` at its revision plus one; the grants' ends raise the revocation epoch
/// and no further raise follows. The Google account is written by hand; the broker never makes
/// that write.
#[test]
fn a_selected_calendar_that_leaves_or_falls_ends_its_grants_and_stales_its_approvals() {
    let (mut h, [(primary_grant, primary_pending), (team_grant, team_pending)]) =
        reduction_fixture("gl-reduce");
    let epoch = revocation_epoch(&h);
    let team_revision = row_of(&stored(&mut h).2, TEAM_GID).revision;
    let answer = vec![
        entry(TEAM_GID, "Team", "reader", false, "Europe/Berlin"),
        entry(SHARED_GID, "Shared", "reader", false, "America/New_York"),
        entry(
            "extra@group.calendar.google.com",
            "Extra",
            "owner",
            true,
            "Europe/Berlin",
        ),
    ];
    let output = list_cycle(&mut h, ListAnswer::Listed(answer));
    assert_eq!(kinds(&output).last().map(String::as_str), Some("account"));
    for grant in [&primary_grant, &team_grant] {
        assert_eq!(
            end_reason(&mut h, grant),
            Some(GrantEndReason::AuthorityReduced)
        );
    }
    for pending in [&primary_pending, &team_pending] {
        assert_eq!(request_state(&mut h, pending), RequestState::Stale);
    }
    assert_eq!(
        revocation_epoch(&h),
        epoch + 2,
        "one raise for each ended grant"
    );
    let (account, _, rows) = stored(&mut h);
    let team = account
        .calendars
        .iter()
        .find(|c| c.calendar_id.as_str() == TEAM)
        .expect("the team calendar");
    assert!(team.selected && !team.agent_drafts);
    assert_eq!(
        serde_json::to_value(team.access).unwrap(),
        json!("reader"),
        "the record takes the answer's access"
    );
    let team_row = row_of(&rows, TEAM_GID);
    assert_eq!(team_row.access_role, "reader");
    assert_eq!(team_row.revision, team_revision + 1);
    assert!(
        account
            .calendars
            .iter()
            .all(|c| c.calendar_id.as_str() != PRIMARY)
    );
    h.verify();
}

/// R8-31, R5-86: a calendar that is not selected and leaves ends no grant and stales nothing;
/// the record changed, so the revocation epoch rises once and the account's notice is sent. An
/// access that falls (owner to reader) on a calendar that is not selected is no reduction
/// either: no grant ends, no approval goes stale, the calendar stays in the record with the new
/// access, the epoch rises once and the account's notice is sent. The Google account is written
/// by hand; the broker never makes that write.
#[test]
fn an_unselected_calendar_that_leaves_or_falls_ends_no_grant() {
    const EXTRA: &str = "cal-g-extra";
    const EXTRA_GID: &str = "extra@group.calendar.google.com";
    let falls = {
        let mut entries = same();
        entries.push(entry(EXTRA_GID, "Extra", "reader", false, "Europe/Berlin"));
        entries
    };
    for (case, answer) in [("leaves", same()), ("falls", falls)] {
        let (mut h, [(primary_grant, primary_pending), (team_grant, team_pending)]) =
            reduction_fixture("gl-unselected");
        let epoch = revocation_epoch(&h);
        let output = list_cycle(&mut h, ListAnswer::Listed(answer));
        assert_eq!(kinds(&output), vec!["account".to_owned()], "{case}");
        for grant in [&primary_grant, &team_grant] {
            assert_eq!(end_reason(&mut h, grant), None, "{case}");
        }
        for pending in [&primary_pending, &team_pending] {
            assert_eq!(
                request_state(&mut h, pending),
                RequestState::PendingApproval,
                "{case}"
            );
        }
        assert_eq!(revocation_epoch(&h), epoch + 1, "{case}: raised once");
        let (account, _, _) = stored(&mut h);
        let extra = account
            .calendars
            .iter()
            .find(|c| c.calendar_id.as_str() == EXTRA);
        if case == "leaves" {
            assert!(extra.is_none(), "{case}");
        } else {
            let extra = extra.expect("the extra calendar stays");
            assert!(!extra.selected);
            assert_eq!(serde_json::to_value(extra.access).unwrap(), json!("reader"));
        }
        assert!(account.calendars.iter().any(|c| c.agent_drafts), "{case}");
        h.verify();
    }
}

// Failures.

/// The design's test (D.9.2, R8-27, R8-33): `TooMany` sets `too_many_calendars` in one commit
/// with one `provider_account` notice; the same answer again writes nothing and sends none. The
/// Google account is written by hand; the broker never makes that write.
#[test]
fn a_list_answered_too_many_sets_too_many_calendars_once() {
    let mut h = stopped_with("gl-too-many", &three());
    let output = list_cycle(&mut h, ListAnswer::TooMany);
    assert_eq!(kinds(&output), vec!["provider_account".to_owned()]);
    assert_eq!(
        notices_of(&output, "provider_account")[0]["change"]["provider_account"]["last_list_problem"],
        json!("too_many_calendars")
    );
    assert_eq!(problem(&mut h), Some(ListProblem::TooManyCalendars));
    let (_, provider, _) = stored(&mut h);
    assert_eq!(
        provider.calendars_listed_at_ms, None,
        "a failed list lists nothing"
    );

    h.advance(1_000);
    let started = h.start();
    let _ = h.subscribe();
    let order = permit(&mut h, &started);
    let head = h.ledger_head();
    let again = answer(&mut h, &order, ListAnswer::TooMany);
    assert!(notices(&again).is_empty());
    assert_eq!(h.ledger_head(), head, "the same failure writes nothing");
    let _ = h.quit();
    assert_eq!(stored(&mut h).1.revision, provider.revision);
    assert_record_is_the_listed_rows(&mut h);
    h.verify();
}

/// The design's test (D.9.2 item 5, R8-27): a list whose rebuilt record, at its widest form,
/// and provider account entry pass `ACCOUNT_RESERVE_BYTES` less the margin fails as a whole,
/// `too_large`: 200 calendars whose names are 200 characters of three bytes each. The names
/// alone pass the reserve, so the case holds whatever form is measured. Nothing of the record or
/// the rows changes. The Google account is written by hand; the broker never makes that write.
#[test]
fn a_list_past_the_account_reserve_sets_too_large() {
    let mut h = stopped_with("gl-too-large", &three());
    let long = "語".repeat(200);
    let mut entries = same();
    for n in 0..200 {
        entries.push(entry(
            &format!("long-{n}@group.calendar.google.com"),
            &long,
            "reader",
            false,
            "Europe/Berlin",
        ));
    }
    assert!(entries.len() <= MAX_CALENDARS_PER_ACCOUNT);
    assert!(
        200 * long.len() > ACCOUNT_RESERVE_BYTES,
        "the names alone pass the reserve"
    );
    let output = list_cycle(&mut h, ListAnswer::Listed(entries));
    assert_eq!(kinds(&output), vec!["provider_account".to_owned()]);
    assert_eq!(problem(&mut h), Some(ListProblem::TooLarge));
    let (account, _, rows) = stored(&mut h);
    assert_eq!(account.revision.get(), 1);
    assert_eq!(rows.len(), 3);
    h.verify();
}

/// The design's test (D.9.2 item 6, R8-27, R8-28): a list of more than 250 entries fails as a
/// whole, `too_many_calendars`, and no row or record changes. The Google account is written by
/// hand; the broker never makes that write.
#[test]
fn a_list_of_more_than_250_entries_sets_too_many_calendars() {
    let mut h = stopped_with("gl-251", &three());
    let mut entries = same();
    let mut n = 0;
    while entries.len() <= MAX_CALENDARS_PER_ACCOUNT {
        entries.push(entry(
            &format!("more-{n}@group.calendar.google.com"),
            "More",
            "reader",
            false,
            "Europe/Berlin",
        ));
        n += 1;
    }
    assert_eq!(entries.len(), 251);
    let _ = list_cycle(&mut h, ListAnswer::Listed(entries));
    assert_eq!(problem(&mut h), Some(ListProblem::TooManyCalendars));
    let (account, _, rows) = stored(&mut h);
    assert_eq!(account.revision.get(), 1);
    assert_eq!(rows.len(), 3);
    h.verify();
}

/// The design's test (D.9.2, R8-13, R8-32): after a failed list, a list that succeeds clears
/// `last_list_problem`, with one `provider_account` notice, and the list time is set. The
/// Google account is written by hand; the broker never makes that write.
#[test]
fn a_list_that_succeeds_clears_the_list_problem() {
    let mut h = stopped_with("gl-clears", &three());
    let _ = list_cycle(
        &mut h,
        ListAnswer::Failed(ReadFailure::Transient {
            retry_after_ms: None,
        }),
    );
    assert_eq!(problem(&mut h), Some(ListProblem::Unreachable));
    let output = list_cycle(&mut h, ListAnswer::Listed(same()));
    let sent = notices_of(&output, "provider_account");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["change"]["provider_account"]["last_list_problem"],
        Value::Null
    );
    let (_, provider, _) = stored(&mut h);
    assert_eq!(provider.last_list_problem, None);
    assert!(provider.calendars_listed_at_ms.is_some());
    h.verify();
}

/// R8-13, R8-32: a list that succeeds and changes the record after a failed one sends, in its
/// one commit, the `provider_account` notice that clears the problem and then the `account`
/// notice, the last. The Google account is written by hand; the broker never makes that write.
#[test]
fn a_list_that_clears_a_problem_and_changes_the_record_sends_the_account_notice_last() {
    let mut h = stopped_with("gl-notice-order", &three());
    let _ = list_cycle(&mut h, ListAnswer::TooMany);
    assert_eq!(problem(&mut h), Some(ListProblem::TooManyCalendars));
    let mut renamed = same();
    renamed[2].name = label("Shared, renamed");
    let output = list_cycle(&mut h, ListAnswer::Listed(renamed));
    assert_eq!(
        kinds(&output),
        vec!["provider_account".to_owned(), "account".to_owned()]
    );
    assert_eq!(problem(&mut h), None);
    h.verify();
}

/// The design's test (D.9.2, R8-33): no failed list, of any kind, ends a grant, stales an
/// approval, raises an epoch or changes the record, the rows or the list time. The kinds
/// include a list past the account reserve (`too_large`, decided after the reductions are
/// computed) and a list of 251 entries, both of which would otherwise drop the primary
/// calendar and lower the team calendar's access. The Google account is written by hand; the
/// broker never makes that write.
#[test]
fn no_failed_list_ends_a_grant_or_raises_an_epoch() {
    let (mut h, [(primary_grant, primary_pending), (team_grant, team_pending)]) =
        reduction_fixture("gl-no-failure");
    let epoch = revocation_epoch(&h);
    let (account, _, rows) = stored(&mut h);
    // The primary calendar leaves and the team one falls to reader, as in the reduction test.
    let reducing = vec![
        entry(TEAM_GID, "Team", "reader", false, "Europe/Berlin"),
        entry(SHARED_GID, "Shared", "reader", false, "America/New_York"),
        entry(
            "extra@group.calendar.google.com",
            "Extra",
            "owner",
            true,
            "Europe/Berlin",
        ),
    ];
    let long = "語".repeat(200);
    let mut too_large = reducing.clone();
    for n in 0..200 {
        too_large.push(entry(
            &format!("long-{n}@group.calendar.google.com"),
            &long,
            "reader",
            false,
            "Europe/Berlin",
        ));
    }
    let mut too_many = reducing;
    for n in 0..MAX_CALENDARS_PER_ACCOUNT + 1 - too_many.len() {
        too_many.push(entry(
            &format!("more-{n}@group.calendar.google.com"),
            "More",
            "reader",
            false,
            "Europe/Berlin",
        ));
    }
    assert_eq!(too_many.len(), MAX_CALENDARS_PER_ACCOUNT + 1);
    let failures = [
        ListAnswer::TooMany,
        ListAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }),
        ListAnswer::Failed(ReadFailure::Transient {
            retry_after_ms: Some(1_000),
        }),
        ListAnswer::Listed(too_large),
        ListAnswer::Listed(too_many),
        ListAnswer::Listed(Vec::new()),
    ];
    let problems = [
        ListProblem::TooManyCalendars,
        ListProblem::Rejected,
        ListProblem::Unreachable,
        ListProblem::TooLarge,
        ListProblem::TooManyCalendars,
        ListProblem::Rejected,
    ];
    for (failure, expected) in failures.into_iter().zip(problems) {
        let _ = list_cycle(&mut h, failure);
        assert_eq!(problem(&mut h), Some(expected));
        assert_eq!(revocation_epoch(&h), epoch);
        for (grant, pending) in [
            (&primary_grant, &primary_pending),
            (&team_grant, &team_pending),
        ] {
            assert_eq!(end_reason(&mut h, grant), None);
            assert_eq!(
                request_state(&mut h, pending),
                RequestState::PendingApproval
            );
        }
        let (now_account, provider, now_rows) = stored(&mut h);
        assert_eq!(now_account, account);
        assert_eq!(now_rows, rows);
        assert_eq!(provider.calendars_listed_at_ms, None);
    }
    h.verify();
}

/// R8-27: each whole-list refusal sets `rejected` and changes no calendar, record, grant or
/// epoch: a repeated Google id, an unknown role text, an empty or a too long Google id, no
/// entry, entries with no primary, two primaries. The Google account is written by hand; the
/// broker never makes that write.
#[test]
fn each_refused_list_sets_rejected_and_changes_no_calendar() {
    let mut repeated = same();
    repeated.push(entry(
        TEAM_GID,
        "Team again",
        "writer",
        false,
        "Europe/Berlin",
    ));
    let mut role = same();
    role[1].access_role = "admin".to_owned();
    let mut empty = same();
    empty[2].provider_calendar_id = String::new();
    let mut long = same();
    long[2].provider_calendar_id = "x".repeat(1_025);
    let mut no_primary = same();
    no_primary[0].is_primary = false;
    let mut two = same();
    two[1].is_primary = true;
    let cases = [
        ("repeated", repeated),
        ("role", role),
        ("empty id", empty),
        ("long id", long),
        ("no entry", Vec::new()),
        ("no primary", no_primary),
        ("two primaries", two),
    ];
    for (name, entries) in cases {
        let mut h = stopped_with("gl-rejected", &three());
        let epoch = revocation_epoch(&h);
        let (account, _, rows) = stored(&mut h);
        let output = list_cycle(&mut h, ListAnswer::Listed(entries));
        assert_eq!(
            kinds(&output),
            vec!["provider_account".to_owned()],
            "{name}"
        );
        assert_eq!(problem(&mut h), Some(ListProblem::Rejected), "{name}");
        assert_eq!(revocation_epoch(&h), epoch, "{name}");
        let (now_account, _, now_rows) = stored(&mut h);
        assert_eq!(now_account, account, "{name}");
        assert_eq!(now_rows, rows, "{name}");
        h.verify();
    }

    // A Google id of exactly 1,024 bytes is taken.
    let mut h = stopped_with("gl-1024", &three());
    let mut longest = same();
    longest[2].provider_calendar_id = "x".repeat(1_024);
    let _ = list_cycle(&mut h, ListAnswer::Listed(longest));
    assert_eq!(problem(&mut h), None);
    h.verify();
}

/// R8-28: lists that keep naming new Google ids, at most 250 in each list, all succeed although
/// the account then has more than 250 rows in all. The Google account is written by hand; the
/// broker never makes that write.
#[test]
fn calendars_that_come_and_go_never_lock_the_account() {
    let mut h = stopped_with("gl-churn", &three());
    for round in 0..3 {
        let entries: Vec<ListedCalendarEntry> = (0..MAX_CALENDARS_PER_ACCOUNT)
            .map(|n| {
                entry(
                    &format!("churn-{round}-{n}@group.calendar.google.com"),
                    "Churn",
                    "reader",
                    n == 0,
                    "Europe/Berlin",
                )
            })
            .collect();
        let _ = list_cycle(&mut h, ListAnswer::Listed(entries));
        assert_eq!(problem(&mut h), None, "round {round}");
        let (account, _, rows) = stored(&mut h);
        assert_eq!(account.calendars.len(), MAX_CALENDARS_PER_ACCOUNT);
        assert_eq!(rows.len(), 3 + (round + 1) * MAX_CALENDARS_PER_ACCOUNT);
    }
    h.verify();
}

// The owner.

/// D.8.7, R8-13, R8-33: after a list the snapshot's account has the listed calendars; a failed
/// list shows `last_list_problem` in `provider_accounts` and sends one `provider_account`
/// notice; the same failure again sends none. Neither failure changes the list time the list
/// before them set. The Google account is written by hand; the broker never makes that write.
#[test]
fn the_owner_sees_the_list_and_its_problem() {
    let mut h = stopped_with("gl-owner", &[]);
    let _ = list_cycle(&mut h, ListAnswer::Listed(same()));
    let listed_at = stored(&mut h).1.calendars_listed_at_ms;
    assert!(listed_at.is_some(), "the list set the list time");
    h.advance(1_000);
    let started = h.start();
    let _ = h.subscribe();
    let names: Vec<Value> = snapshot_account(&mut h)["calendars"]
        .as_array()
        .expect("calendars")
        .iter()
        .map(|c| c["name"].clone())
        .collect();
    assert_eq!(
        names,
        vec![json!("Primary"), json!("Team"), json!("Shared")]
    );
    let order = permit(&mut h, &started);
    let failed = answer(
        &mut h,
        &order,
        ListAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }),
    );
    assert_eq!(notices_of(&failed, "provider_account").len(), 1);
    let entries = h.snapshot()["provider_accounts"].clone();
    assert_eq!(entries[0]["last_list_problem"], json!("rejected"));
    let _ = h.quit();
    assert_record_is_the_listed_rows(&mut h);
    let (_, provider, _) = stored(&mut h);
    assert_eq!(provider.last_list_problem, Some(ListProblem::Rejected));
    assert_eq!(
        provider.calendars_listed_at_ms, listed_at,
        "a failed list leaves the list time"
    );
    let again = list_cycle(
        &mut h,
        ListAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }),
    );
    assert!(notices_of(&again, "provider_account").is_empty());
    assert_eq!(stored(&mut h).1.calendars_listed_at_ms, listed_at);
    h.verify();
}

// Quit.

/// R8-14: with a list order in flight at quit, a restart lists the connected Google account
/// again (a new list proof and no order), and the answer to the old run's order is ignored. A
/// start builds a new broker here, so this does not pin that quit itself forgets the lists; the
/// unit test `quit_leaves_the_lists_idle` in `service/lists.rs` pins that (R8-23). The Google
/// account is written by hand; the broker never makes that write.
#[test]
fn a_restart_lists_again_and_ignores_the_old_runs_answer() {
    let mut h = stopped_with("gl-quit", &three());
    let output = h.start();
    let order = permit(&mut h, &output);
    let _ = h.quit();
    h.advance(1_000);
    let started = h.start();
    let _ = h.subscribe();
    assert_eq!(list_proofs(&started).len(), 1, "listed again");
    assert!(list_orders(&started).is_empty());
    let head = h.ledger_head();
    let old = answer(&mut h, &order, ListAnswer::TooMany);
    assert!(notices(&old).is_empty());
    assert_eq!(h.ledger_head(), head, "the old run's answer is ignored");
    let _ = h.quit();
    assert_eq!(problem(&mut h), None);
    h.verify();
}
