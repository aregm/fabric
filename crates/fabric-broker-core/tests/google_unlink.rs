//! The unlink of a Google account (phase 2 design D.8.1 item 4, D.8.3 steps 4 and 5, D.8.4,
//! D.8.6; rulings R8-40, R8-43 to R8-46, R8-51, R8-52, R8-58, R8-59): `disconnect_google`'s
//! provider account and its `Unlink`, the unlink's answer and the commit `provider.revoke`, the
//! `Connect` held while an unlink is in flight, recovery of accounts with the unlinks of a start,
//! the sign-in watchdog, and the supersede at quit.
//!
//! Every Google account here is made by the broker: `connect_google`, then the `Connect` it
//! hands out answered by hand with `Input::Connected`. One test then writes a provider account
//! by hand, with a state before a sign-in that the broker never stores, to pin how recovery
//! treats it; no other account is written by hand.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    ConnectOrder, ConnectOutcome, ConnectResult, FlowName, ListAnswer, ListDone, ListOrder,
    ListedCalendarEntry, ReadFailure, RevokeOutcome, SystemProofJob, UnlinkOrder,
};
use fabric_broker_core::{Attachments, Input, Job, Output, ProviderKind};
use fabric_desktop_contracts::owner::AccountState;
use fabric_desktop_contracts::scalar::{Email, IanaZone};
use fabric_storage::{ConnectProblem, ProviderAccountRow, RevocationState, SystemAction};
use serde_json::{Value, json};

/// Google's names of the five scopes, in the port's order.
const FIVE: [&str; 5] = [
    "openid",
    "email",
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "https://www.googleapis.com/auth/calendar.freebusy",
    "https://www.googleapis.com/auth/calendar.events",
];
/// The sign-in watchdog of D.8.6 (`CONNECT_WATCHDOG_MS`).
const WATCHDOG_MS: u64 = 455_000;

/// Attachments with Google as the provider and a ready Isabelle prover.
fn google() -> Attachments {
    Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle()
    }
}

/// A Google run with the seeded agent and practice account, subscribed.
fn google_run(label: &str) -> Harness {
    let mut h = Harness::new(label, google());
    h.setup();
    let _ = h.subscribe();
    h
}

/// A link job of an output, as the tests compare it.
#[derive(Debug, PartialEq)]
enum Link {
    Connect(ConnectOrder),
    Supersede(FlowName),
    Forget(String),
    Unlink(UnlinkOrder),
}

/// The link jobs in `output`, in order.
fn link_jobs(output: &Output) -> Vec<Link> {
    output
        .jobs
        .iter()
        .filter_map(|job| match job {
            Job::Connect(order) => Some(Link::Connect(order.clone())),
            Job::Supersede(flow) => Some(Link::Supersede(flow.clone())),
            Job::Forget(account_id) => Some(Link::Forget(account_id.as_str().to_owned())),
            Job::Unlink(order) => Some(Link::Unlink(order.clone())),
            _ => None,
        })
        .collect()
}

/// The `Connect`s in `output`.
fn connects(output: &Output) -> Vec<ConnectOrder> {
    link_jobs(output)
        .into_iter()
        .filter_map(|job| match job {
            Link::Connect(order) => Some(order),
            _ => None,
        })
        .collect()
}

/// The `Unlink`s in `output`.
fn unlinks(output: &Output) -> Vec<UnlinkOrder> {
    link_jobs(output)
        .into_iter()
        .filter_map(|job| match job {
            Link::Unlink(order) => Some(order),
            _ => None,
        })
        .collect()
}

/// `connect_google` with `account_id`, which must be accepted; returns its result and output.
fn connect(h: &mut Harness, account_id: Option<&str>) -> (Value, Output) {
    let (response, output) = h.owner("connect_google", json!({ "account_id": account_id }));
    assert!(output.halt.is_none());
    (result(&response), output)
}

/// `connect_google` that must hand out one `Connect`; returns it.
fn connect_order(h: &mut Harness, account_id: Option<&str>) -> ConnectOrder {
    let (_, output) = connect(h, account_id);
    let mut orders = connects(&output);
    assert_eq!(orders.len(), 1, "one Connect");
    orders.remove(0)
}

/// A sign-in's outcome `result` for `order`.
fn outcome(h: &mut Harness, order: &ConnectOrder, result: ConnectResult) -> Output {
    let output = h.handle(Input::Connected(ConnectOutcome {
        account_id: order.account_id.clone(),
        generation: order.generation,
        result,
    }));
    assert!(output.halt.is_none());
    output
}

/// A `Connected` for `order` that passes every check, as `subject`.
fn passing(order: &ConnectOrder, subject: &str) -> ConnectResult {
    ConnectResult::Connected {
        subject: subject.to_owned(),
        email: Email::new(format!("{subject}@example.com")).expect("an address"),
        scopes: FIVE.iter().map(|s| (*s).to_owned()).collect(),
        refresh_token_ends_at_ms: Some(1_800_000_000_000),
        token_ref: format!("refresh-token-v1.{}", order.account_id.as_str()),
    }
}

/// A new account made connected as `subject` by the broker; returns its id.
fn connected_account(h: &mut Harness, subject: &str) -> String {
    let order = connect_order(h, None);
    let _ = outcome(h, &order, passing(&order, subject));
    let account_id = order.account_id.as_str().to_owned();
    assert_eq!(account(h, &account_id)["state"], json!("connected"));
    account_id
}

/// `disconnect_google` of `account_id` at its stored revision; returns its result and output.
fn disconnect(h: &mut Harness, account_id: &str, revoke: bool) -> (Value, Output) {
    let revision = account(h, account_id)["revision"].clone();
    let (response, output) = h.owner(
        "disconnect_google",
        json!({"account_id": account_id, "expected_revision": revision,
               "revoke_provider_token": revoke}),
    );
    assert!(output.halt.is_none());
    (result(&response), output)
}

/// A disconnect that must hand out one `Unlink`; returns it.
fn disconnect_unlink(h: &mut Harness, account_id: &str, revoke: bool) -> UnlinkOrder {
    let (_, output) = disconnect(h, account_id, revoke);
    let mut orders = unlinks(&output);
    assert_eq!(orders.len(), 1, "one Unlink");
    orders.remove(0)
}

/// The answer of the unlink `order` with `outcome`.
fn unlinked(h: &mut Harness, order: &UnlinkOrder, outcome: Option<RevokeOutcome>) -> Output {
    answer_unlink(h, order.unlink_id, order.account_id.as_str(), outcome)
}

/// An unlink's answer with `unlink_id` for `account_id`.
fn answer_unlink(
    h: &mut Harness,
    unlink_id: u64,
    account_id: &str,
    outcome: Option<RevokeOutcome>,
) -> Output {
    let output = h.handle(Input::Unlinked {
        unlink_id,
        account_id: id(account_id),
        outcome,
    });
    assert!(output.halt.is_none());
    output
}

/// The stored record of `account_id`, read with a second connection.
fn account(h: &Harness, account_id: &str) -> Value {
    let record: String = h
        .raw()
        .query_row(
            "SELECT record FROM accounts WHERE account_id = ?1",
            [account_id],
            |row| row.get(0),
        )
        .expect("the account");
    serde_json::from_str(&record).expect("a JSON record")
}

/// The stored provider account of `account_id`, read with a second connection.
fn provider(h: &Harness, account_id: &str) -> ProviderAccountRow {
    let record: String = h
        .raw()
        .query_row(
            "SELECT record FROM provider_accounts WHERE account_id = ?1",
            [account_id],
            |row| row.get(0),
        )
        .expect("the provider account");
    serde_json::from_str(&record).expect("a provider account record")
}

/// The number of rows of `provider_accounts`.
fn provider_rows(h: &Harness) -> i64 {
    h.raw()
        .query_row("SELECT count(*) FROM provider_accounts", [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// The revocation epoch.
fn epoch(h: &Harness) -> i64 {
    h.raw()
        .query_row(
            "SELECT value FROM counters WHERE name = 'revocation_epoch'",
            [],
            |row| row.get(0),
        )
        .expect("the revocation epoch")
}

/// The kinds of the notices in `output`, in order.
fn kinds(output: &Output) -> Vec<String> {
    notices(output)
        .iter()
        .map(|n| n["change"]["kind"].as_str().expect("a kind").to_owned())
        .collect()
}

/// The operation type of the last ledger row.
fn last_operation(h: &Harness) -> String {
    h.ledger()
        .last()
        .map(|r| r.operation_type.clone())
        .expect("a ledger row")
}

/// The state of `account_id`.
fn state(h: &Harness, account_id: &str) -> Value {
    account(h, account_id)["state"].clone()
}

// `disconnect_google`, steps 4 and 5.

/// D.8.3 steps 4 and 5, R8-43: a disconnect of a connected Google account puts its provider
/// account at revision and generation plus one, `revocation` `pending` with
/// `revoke_provider_token` true and `not_requested` with false, and the token's name and end, the
/// scopes, the list problem, the missing scope and the state before cleared, in the same commit
/// as the account. The provider account's notice comes before the account's, which is the last
/// and the answer's `commit_sequence`. After the commit one `Unlink` leaves, numbered, with the
/// command's revocation and the generation before the commit to supersede, and nothing else.
#[test]
fn a_disconnect_of_a_google_account_marks_its_revocation_and_sends_one_unlink() {
    for revoke in [true, false] {
        let mut h = google_run(&format!("gu-disconnect-{revoke}"));
        let a = connected_account(&mut h, "subject-a");
        let before = provider(&h, &a);
        assert!(before.token_ref.is_some());
        let head = h.ledger_head();
        let (answer, output) = disconnect(&mut h, &a, revoke);
        assert_eq!(h.ledger_head(), head + 1, "one commit");
        assert_eq!(last_operation(&h), "owner.disconnect_google");
        assert_eq!(state(&h, &a), json!("disconnected"));
        let expected = if revoke {
            RevocationState::Pending
        } else {
            RevocationState::NotRequested
        };
        assert_eq!(
            provider(&h, &a),
            ProviderAccountRow {
                revision: before.revision + 1,
                revocation: Some(expected),
                connect_generation: before.connect_generation + 1,
                granted_scopes: Vec::new(),
                token_ref: None,
                refresh_token_ends_at_ms: None,
                last_list_problem: None,
                missing_scope: None,
                state_before_connect: None,
                ..before.clone()
            }
        );
        assert_eq!(kinds(&output), ["provider_account", "account"]);
        assert_eq!(
            notices(&output)[1]["sequence"],
            answer["commit_sequence"],
            "the account's notice is the answer's commit_sequence"
        );
        let jobs = link_jobs(&output);
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        let Link::Unlink(order) = &jobs[0] else {
            panic!("an Unlink: {jobs:?}");
        };
        assert!(order.unlink_id >= 1);
        assert_eq!(
            *order,
            UnlinkOrder {
                unlink_id: order.unlink_id,
                account_id: id(&a),
                revoke,
                supersede: Some(before.connect_generation),
            }
        );
        h.verify();
    }
}

/// R8-43: the practice account has no provider account, so its disconnect writes none and hands
/// out no job, in a run with Google attached.
#[test]
fn a_disconnect_of_the_practice_account_writes_no_provider_account_and_sends_no_job() {
    let mut h = google_run("gu-practice");
    assert_eq!(provider_rows(&h), 0);
    let (_, output) = disconnect(&mut h, ACCOUNT, true);
    assert_eq!(state(&h, ACCOUNT), json!("disconnected"));
    assert_eq!(kinds(&output), ["account"]);
    assert!(output.jobs.is_empty());
    assert_eq!(provider_rows(&h), 0);
    h.verify();
}

/// D.8.3, R8-44: a second disconnect of an account already `disconnected` puts its provider
/// account again, with the generation plus one more, and hands out a second `Unlink` with a new
/// id. It never undoes a revocation: after a disconnect that asked to revoke, one that does not
/// ask leaves the revocation `pending`, and its `Unlink` makes the attempt again. The first
/// answer `Revoked` is recorded; the second answer changes nothing.
#[test]
fn a_second_disconnect_never_undoes_a_pending_revocation() {
    let mut h = google_run("gu-twice");
    let a = connected_account(&mut h, "subject-a");
    let generation = provider(&h, &a).connect_generation;
    let first = disconnect_unlink(&mut h, &a, true);
    let second = disconnect_unlink(&mut h, &a, false);
    assert_ne!(first.unlink_id, second.unlink_id);
    assert_eq!(second.supersede, Some(generation + 1));
    assert!(first.revoke);
    assert!(second.revoke, "the attempt is made again");
    let stored = provider(&h, &a);
    assert_eq!(stored.connect_generation, generation + 2);
    assert_eq!(stored.revocation, Some(RevocationState::Pending));

    let head = h.ledger_head();
    let _ = unlinked(&mut h, &first, Some(RevokeOutcome::Revoked));
    assert_eq!(h.ledger_head(), head + 1);
    assert_eq!(provider(&h, &a).revocation, Some(RevocationState::Revoked));
    let recorded = provider(&h, &a);
    let output = unlinked(&mut h, &second, Some(RevokeOutcome::NotConfirmed));
    assert!(notices(&output).is_empty());
    assert_eq!(
        h.ledger_head(),
        head + 1,
        "the second answer changes nothing"
    );
    assert_eq!(provider(&h, &a), recorded);
    h.verify();
}

/// D.8.3: a revocation that ended, `revoked` or `not_confirmed`, stays when a later disconnect
/// asks to revoke again or does not ask; that disconnect's `Unlink` makes no attempt, since the
/// token is gone.
#[test]
fn a_revocation_that_ended_stays_at_a_later_disconnect() {
    for (outcome, recorded) in [
        (RevokeOutcome::Revoked, RevocationState::Revoked),
        (RevokeOutcome::NotConfirmed, RevocationState::NotConfirmed),
    ] {
        let mut h = google_run(&format!("gu-ended-{recorded:?}"));
        let a = connected_account(&mut h, "subject-a");
        let first = disconnect_unlink(&mut h, &a, true);
        let _ = unlinked(&mut h, &first, Some(outcome));
        assert_eq!(provider(&h, &a).revocation, Some(recorded));
        for asked in [true, false] {
            let again = disconnect_unlink(&mut h, &a, asked);
            assert!(!again.revoke, "{recorded:?}, asked {asked}");
            assert_eq!(
                provider(&h, &a).revocation,
                Some(recorded),
                "{recorded:?}, asked {asked}"
            );
            let head = h.ledger_head();
            let _ = unlinked(&mut h, &again, None);
            assert_eq!(h.ledger_head(), head);
        }
        h.verify();
    }
}

/// D.8.3, R8-60: a disconnect that asks to revoke after one that did not (stored
/// `not_requested`) makes the revocation `pending`, and its `Unlink` has the attempt; one that
/// asks again while the revocation is `pending` leaves it `pending`, and its `Unlink` has the
/// attempt too.
#[test]
fn a_disconnect_that_asks_makes_a_revocation_pending_or_keeps_it() {
    let mut h = google_run("gu-asks");
    let a = connected_account(&mut h, "subject-a");
    let first = disconnect_unlink(&mut h, &a, false);
    assert!(!first.revoke);
    assert_eq!(
        provider(&h, &a).revocation,
        Some(RevocationState::NotRequested)
    );
    let second = disconnect_unlink(&mut h, &a, true);
    assert!(second.revoke, "not_requested, then asked");
    assert_eq!(provider(&h, &a).revocation, Some(RevocationState::Pending));
    let third = disconnect_unlink(&mut h, &a, true);
    assert!(third.revoke, "pending, then asked again");
    assert_eq!(provider(&h, &a).revocation, Some(RevocationState::Pending));
    h.verify();
}

// The unlink's answer.

/// D.8.3 step 5, R8-44: the answer of an unlink with a revocation is one `provider.revoke`
/// commit that puts the provider account at revision plus one with `revoked` or
/// `not_confirmed`, and one `provider_account` notice. An answer with an unknown id, one with
/// another account's id, and the same answer sent again write nothing.
#[test]
fn an_unlinks_revocation_is_recorded_once() {
    for (outcome, recorded) in [
        (RevokeOutcome::Revoked, RevocationState::Revoked),
        (RevokeOutcome::NotConfirmed, RevocationState::NotConfirmed),
    ] {
        let mut h = google_run(&format!("gu-revoke-{recorded:?}"));
        let a = connected_account(&mut h, "subject-a");
        let b = connected_account(&mut h, "subject-b");
        let order = disconnect_unlink(&mut h, &a, true);
        let before = provider(&h, &a);
        let head = h.ledger_head();

        let output = answer_unlink(&mut h, order.unlink_id + 100, &a, Some(outcome.clone()));
        assert!(notices(&output).is_empty());
        let output = answer_unlink(&mut h, order.unlink_id, &b, Some(outcome.clone()));
        assert!(notices(&output).is_empty());
        assert_eq!(h.ledger_head(), head, "an unknown id and another account");

        let output = unlinked(&mut h, &order, Some(outcome.clone()));
        assert_eq!(h.ledger_head(), head + 1, "one commit");
        assert_eq!(last_operation(&h), "provider.revoke");
        assert_eq!(
            provider(&h, &a),
            ProviderAccountRow {
                revision: before.revision + 1,
                revocation: Some(recorded),
                ..before.clone()
            }
        );
        assert_eq!(kinds(&output), ["provider_account"]);
        assert!(output.jobs.is_empty());

        let again = unlinked(&mut h, &order, Some(outcome));
        assert!(notices(&again).is_empty());
        assert_eq!(h.ledger_head(), head + 1, "the same answer again");
        h.verify();
    }
}

/// D.8.3 step 5: the answer of an unlink with no revocation writes nothing.
#[test]
fn an_unlink_with_no_revocation_writes_nothing() {
    let mut h = google_run("gu-no-revoke");
    let a = connected_account(&mut h, "subject-a");
    let order = disconnect_unlink(&mut h, &a, false);
    let head = h.ledger_head();
    let output = unlinked(&mut h, &order, None);
    assert!(notices(&output).is_empty());
    assert!(output.jobs.is_empty());
    assert_eq!(h.ledger_head(), head);
    assert_eq!(
        provider(&h, &a).revocation,
        Some(RevocationState::NotRequested)
    );
    h.verify();
}

// The `Connect` held while an unlink is in flight.

/// D.8.1 item 4, D.8.3 step 5: a `connect_google` of an account whose unlink is in flight
/// commits and sends no `Connect`. When the unlink answers, the held `Connect` leaves with the
/// account's current generation, and its passing outcome connects the account with no `Forget`.
#[test]
fn a_reconnect_queued_behind_an_unlink_of_the_same_account_keeps_its_new_token() {
    let mut h = google_run("gu-queued");
    let a = connected_account(&mut h, "subject-a");
    let unlink = disconnect_unlink(&mut h, &a, false);
    let head = h.ledger_head();
    let (answer, output) = connect(&mut h, Some(&a));
    assert_eq!(h.ledger_head(), head + 1, "the command commits");
    assert_eq!(answer["account"]["state"], json!("awaiting_consent"));
    assert!(link_jobs(&output).is_empty(), "the Connect is held");

    let released = unlinked(&mut h, &unlink, None);
    let generation = provider(&h, &a).connect_generation;
    assert_eq!(
        link_jobs(&released),
        [Link::Connect(ConnectOrder {
            account_id: id(&a),
            generation,
            subject: Some("subject-a".to_owned()),
            known_subjects: Vec::new(),
        })]
    );
    let order = connects(&released).remove(0);
    let output = outcome(&mut h, &order, passing(&order, "subject-a"));
    assert_eq!(state(&h, &a), json!("connected"));
    assert!(
        !link_jobs(&output)
            .iter()
            .any(|j| matches!(j, Link::Forget(_))),
        "no Forget deletes the new token"
    );
    h.verify();
}

/// D.8.1 item 4, I.5 D-23: while an unlink is in flight, a second `connect_google` of the account
/// raises its generation and replaces the held `Connect`: only the current one is ever sent. A
/// held `Connect` waits for every unlink of the account in flight, and one dropped by a later
/// disconnect is never sent.
#[test]
fn a_held_connect_whose_generation_is_no_longer_current_is_dropped() {
    let mut h = google_run("gu-held");
    let a = connected_account(&mut h, "subject-a");
    let unlink = disconnect_unlink(&mut h, &a, false);
    let (_, first) = connect(&mut h, Some(&a));
    let (_, second) = connect(&mut h, Some(&a));
    assert!(link_jobs(&first).is_empty());
    assert!(link_jobs(&second).is_empty());
    let released = unlinked(&mut h, &unlink, None);
    let sent = connects(&released);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].generation, provider(&h, &a).connect_generation);
    let _ = outcome(&mut h, &sent[0], ConnectResult::ConsentDenied);

    // Two unlinks in flight: the held `Connect` waits for both.
    let u1 = disconnect_unlink(&mut h, &a, false);
    let u2 = disconnect_unlink(&mut h, &a, false);
    let (_, held) = connect(&mut h, Some(&a));
    assert!(link_jobs(&held).is_empty());
    assert!(
        link_jobs(&unlinked(&mut h, &u1, None)).is_empty(),
        "one left"
    );
    let sent = connects(&unlinked(&mut h, &u2, None));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].generation, provider(&h, &a).connect_generation);
    let _ = outcome(&mut h, &sent[0], ConnectResult::ConsentDenied);

    // A held `Connect` dropped by a later disconnect.
    let u3 = disconnect_unlink(&mut h, &a, false);
    let (_, held) = connect(&mut h, Some(&a));
    assert!(link_jobs(&held).is_empty());
    let u4 = disconnect_unlink(&mut h, &a, false);
    assert!(link_jobs(&unlinked(&mut h, &u3, None)).is_empty());
    assert!(link_jobs(&unlinked(&mut h, &u4, None)).is_empty());
    assert_eq!(state(&h, &a), json!("disconnected"));
    h.verify();
}

/// D.8.6, R8-59: when a sign-in's watchdog passes, its clean-up is one `Unlink` with no
/// revocation that supersedes the watched generation, and no `Forget`. A new `Connect` of the
/// account is held until that unlink answers, then leaves with the current generation.
#[test]
fn the_watchdog_cleanup_is_one_unlink_job_without_revoke_and_holds_a_new_connect_until_it_answers()
{
    let mut h = google_run("gu-watchdog-hold");
    let order = connect_order(&mut h, None);
    let a = order.account_id.as_str().to_owned();
    h.advance(WATCHDOG_MS);
    let fired = h.tick();
    assert_eq!(
        link_jobs(&fired),
        [Link::Unlink(UnlinkOrder {
            unlink_id: unlinks(&fired)[0].unlink_id,
            account_id: id(&a),
            revoke: false,
            supersede: Some(order.generation),
        })]
    );
    let unlink = unlinks(&fired).remove(0);
    let (_, held) = connect(&mut h, Some(&a));
    assert!(link_jobs(&held).is_empty(), "held behind the unlink");
    let released = unlinked(&mut h, &unlink, None);
    let sent = connects(&released);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].generation, provider(&h, &a).connect_generation);
    assert_eq!(sent[0].generation, order.generation + 2);
    h.verify();
}

// A disconnect during the account's own sign-in.

/// D.8.3 step 4: a disconnect during the account's own sign-in raises its generation, so the
/// late `Connected` of the old generation is not applied, and the account stays `disconnected`;
/// a `Forget` of the account follows it, since the account is not connected and awaits no newer
/// sign-in. The disconnect hands out its `Unlink` only: the supersede is the unlink's. It clears
/// the state before the sign-in that the reconnect stored (R8-43).
#[test]
fn a_disconnect_during_its_own_sign_in_leaves_the_account_disconnected() {
    let mut h = google_run("gu-own-sign-in");
    let a = connected_account(&mut h, "subject-a");
    let order = connect_order(&mut h, Some(&a));
    assert_eq!(
        provider(&h, &a).state_before_connect,
        Some(AccountState::Connected)
    );
    let (_, output) = disconnect(&mut h, &a, true);
    let jobs = link_jobs(&output);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert!(matches!(&jobs[0], Link::Unlink(u) if u.supersede == Some(order.generation)));
    let before = provider(&h, &a);
    assert_eq!(
        before.state_before_connect, None,
        "cleared by the disconnect"
    );
    let head = h.ledger_head();
    let late = outcome(&mut h, &order, passing(&order, "subject-a"));
    assert!(notices(&late).is_empty());
    assert_eq!(h.ledger_head(), head, "the late outcome is not applied");
    assert_eq!(
        link_jobs(&late),
        [Link::Forget(a.clone())],
        "the token its flow stored is forgotten (R8-55)"
    );
    assert_eq!(state(&h, &a), json!("disconnected"));
    assert_eq!(provider(&h, &a), before);
    h.verify();
}

// Recovery.

/// D.8.4, R8-40, R8-42, R8-58: at a restart, a placeholder in `awaiting_consent` is `cancelled`
/// with no connect problem and no missing scope; a reconnect of a `connected` account is
/// `connected` again; a reconnect of a `consent_denied` account is `consent_denied` again. Each
/// provider account loses its state before, each account's revision rises by one, and the
/// revocation epoch rises once for the three. The owner is sent each account's notice, and the
/// placeholder's provider account notice before it: its entry lost the connect problem of its
/// first sign-in; the entries of the other two show nothing that changed. A second restart, with
/// no account `awaiting_consent`, changes nothing and raises no epoch. Then the placeholder,
/// which has no subject, is signed in again: a partial grant stores a missing scope, and one
/// more `connect_google` stores `partial_grant` as the state before the sign-in; a third restart
/// makes it `cancelled` with no missing scope and no connect problem (R8-58).
#[test]
fn recovery_settles_every_account_awaiting_consent() {
    let mut h = google_run("gu-recovery");
    let a = connected_account(&mut h, "subject-a");
    let b = connected_account(&mut h, "subject-b");
    let _ = connect_order(&mut h, Some(&a));
    let denied = connect_order(&mut h, Some(&b));
    let _ = outcome(&mut h, &denied, ConnectResult::ConsentDenied);
    let _ = connect_order(&mut h, Some(&b));
    let first = connect_order(&mut h, None);
    let _ = outcome(
        &mut h,
        &first,
        ConnectResult::Cancelled(ConnectProblem::BrowserNotOpened),
    );
    let placeholder = connect_order(&mut h, None);
    assert_eq!(placeholder.account_id, first.account_id, "the placeholder");
    let p = placeholder.account_id.as_str().to_owned();
    assert_eq!(
        provider(&h, &p).last_connect_problem,
        Some(ConnectProblem::BrowserNotOpened)
    );
    for account_id in [&a, &b, &p] {
        assert_eq!(state(&h, account_id), json!("awaiting_consent"));
    }
    let before: Vec<(ProviderAccountRow, u64)> = [&a, &b, &p]
        .iter()
        .map(|id| {
            (
                provider(&h, id),
                account(&h, id)["revision"].as_u64().expect("a revision"),
            )
        })
        .collect();
    let cursor = h.snapshot()["cursor"].clone();
    let epoch_before = epoch(&h);

    let _ = h.restart();
    assert_eq!(epoch(&h), epoch_before + 1, "the epoch rises once");
    assert_eq!(state(&h, &a), json!("connected"));
    assert_eq!(state(&h, &b), json!("consent_denied"));
    assert_eq!(state(&h, &p), json!("cancelled"));
    for (account_id, (stored, revision)) in [&a, &b, &p].iter().zip(&before) {
        assert_eq!(
            account(&h, account_id)["revision"],
            json!(revision + 1),
            "{account_id}"
        );
        let after = provider(&h, account_id);
        assert_eq!(after.revision, stored.revision + 1, "{account_id}");
        assert_eq!(after.state_before_connect, None, "{account_id}");
        assert_eq!(after.connect_generation, stored.connect_generation);
    }
    let cancelled = provider(&h, &p);
    assert_eq!(cancelled.last_connect_problem, None);
    assert_eq!(cancelled.missing_scope, None);
    assert_eq!(cancelled.token_ref, None);
    assert_eq!(cancelled.refresh_token_ends_at_ms, None);
    assert!(cancelled.granted_scopes.is_empty());
    let recovered = h.ledger().last().expect("a row").seq;
    let operations = h.operations(recovered);
    assert_eq!(
        operations
            .iter()
            .filter(|op| op.as_str() == "account_put")
            .count(),
        3,
        "{operations:?}"
    );

    let (_, replay) = h.owner("subscribe", json!({"cursor": cursor}));
    let account_kinds: Vec<(String, String)> = notices(&replay)
        .iter()
        .filter_map(|n| {
            let kind = n["change"]["kind"].as_str()?;
            let id = match kind {
                "account" => n["change"]["account"]["account_id"].as_str()?,
                "provider_account" => n["change"]["provider_account"]["account_id"].as_str()?,
                _ => return None,
            };
            Some((kind.to_owned(), id.to_owned()))
        })
        .collect();
    let mut expected: Vec<(String, String)> = [&a, &b, &p]
        .iter()
        .map(|id| ("account".to_owned(), (*id).clone()))
        .collect();
    expected.push(("provider_account".to_owned(), p.clone()));
    let mut sorted_seen = account_kinds.clone();
    sorted_seen.sort();
    expected.sort();
    assert_eq!(sorted_seen, expected, "{account_kinds:?}");
    let at = |kind: &str| {
        account_kinds
            .iter()
            .position(|(k, i)| k == kind && *i == p)
            .expect(kind)
    };
    assert!(at("provider_account") < at("account"));

    let epoch_after = epoch(&h);
    let revisions: Vec<Value> = [&a, &b, &p]
        .iter()
        .map(|id| account(&h, id)["revision"].clone())
        .collect();
    let restarted = h.restart();
    assert_eq!(epoch(&h), epoch_after, "no account changed, no epoch");
    let again: Vec<Value> = [&a, &b, &p]
        .iter()
        .map(|id| account(&h, id)["revision"].clone())
        .collect();
    assert_eq!(again, revisions);

    // This case differs from the three above: the account has no subject, and its stored state
    // before the sign-in is `partial_grant`, neither `cancelled` nor `awaiting_consent`. Only the
    // check of the subject makes it `cancelled` (restoring the state before would make it
    // `partial_grant`), and only the clears of that cancel drop its missing scope.
    for unlink in unlinks(&restarted) {
        let _ = unlinked(&mut h, &unlink, None);
    }
    let retry = connect_order(&mut h, Some(&p));
    let _ = outcome(
        &mut h,
        &retry,
        ConnectResult::PartialGrant {
            missing: vec!["events".to_owned()],
        },
    );
    assert_eq!(state(&h, &p), json!("partial_grant"));
    let _ = connect_order(&mut h, Some(&p));
    let stored = provider(&h, &p);
    assert_eq!(state(&h, &p), json!("awaiting_consent"));
    assert_eq!(stored.subject, None);
    assert_eq!(
        stored.state_before_connect,
        Some(AccountState::PartialGrant)
    );
    assert!(stored.missing_scope.is_some());
    let _ = h.restart();
    assert_eq!(state(&h, &p), json!("cancelled"));
    let after = provider(&h, &p);
    assert_eq!(after.state_before_connect, None);
    assert_eq!(after.missing_scope, None);
    assert_eq!(after.last_connect_problem, None);
    h.verify();
}

/// D.8.4, R8-40: an account `awaiting_consent` whose provider account has a subject and a token
/// but no usable state before the sign-in, none or `awaiting_consent`, is `cancelled` at a
/// restart, and its provider account names no token: the token's name and end and the scopes
/// are cleared, and the start's `Unlink` without a revocation forgets the token. A second
/// restart writes nothing to the account and raises no epoch. The broker never stores either
/// state before: the account is made connected and reconnected by the broker, then the provider
/// account is written again by hand with that state before.
#[test]
fn recovery_cancels_an_account_with_a_subject_and_no_usable_state_before() {
    for before in [None, Some(AccountState::AwaitingConsent)] {
        let mut h = google_run(&format!("gu-state-before-{before:?}"));
        let a = connected_account(&mut h, "subject-a");
        let _ = connect_order(&mut h, Some(&a));
        let _ = h.quit();
        h.kill();
        let stored = provider(&h, &a);
        assert!(stored.token_ref.is_some() && stored.subject.is_some());
        h.write(vec![fabric_storage::Mutation::ProviderAccountPut {
            row: ProviderAccountRow {
                revision: stored.revision + 1,
                state_before_connect: before,
                ..stored.clone()
            },
        }]);
        let started = h.start();
        assert_eq!(state(&h, &a), json!("cancelled"), "{before:?}");
        let after = provider(&h, &a);
        assert_eq!(
            after,
            ProviderAccountRow {
                revision: stored.revision + 2,
                state_before_connect: None,
                token_ref: None,
                refresh_token_ends_at_ms: None,
                granted_scopes: Vec::new(),
                last_connect_problem: None,
                missing_scope: None,
                ..stored
            },
            "{before:?}"
        );
        assert_eq!(
            link_jobs(&started),
            [Link::Unlink(UnlinkOrder {
                unlink_id: unlinks(&started)[0].unlink_id,
                account_id: id(&a),
                revoke: false,
                supersede: None,
            })],
            "{before:?}"
        );

        let record = account(&h, &a);
        let epoch_before = epoch(&h);
        let _ = h.restart();
        assert_eq!(account(&h, &a), record, "{before:?}: the second start");
        assert_eq!(provider(&h, &a), after, "{before:?}: the second start");
        assert_eq!(epoch(&h), epoch_before, "{before:?}: no epoch");
        h.verify();
    }
}

/// D.8.4, R8-58: with Google attached, a start hands out an `Unlink` with a revocation for the
/// account whose revocation is `pending`, one without for each other Google account that is not
/// `connected` after recovery (a `consent_denied` one and a `cancelled` placeholder), and none
/// for a `connected` one, each with its own id and nothing to supersede; they come before the
/// start's list proof. A restart after an unanswered revocation sends it again; its
/// `NotConfirmed` answer ends the pending state, and the next start unlinks the account with no
/// revocation. It pins the order of the jobs in the start's output, which holds whatever order
/// recovery asks in.
#[test]
fn the_unlinks_of_a_start_come_before_the_lists() {
    let mut h = google_run("gu-start");
    let connected = connected_account(&mut h, "subject-a");
    let revoked = connected_account(&mut h, "subject-b");
    let denied = connected_account(&mut h, "subject-c");
    let order = connect_order(&mut h, Some(&denied));
    let _ = outcome(&mut h, &order, ConnectResult::ConsentDenied);
    let placeholder = connect_order(&mut h, None).account_id.as_str().to_owned();
    let _ = disconnect_unlink(&mut h, &revoked, true);

    let output = h.restart();
    let expected = |output: &Output, revoked_revokes: bool| {
        let found = unlinks(output);
        let mut ids: Vec<u64> = found.iter().map(|u| u.unlink_id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), found.len(), "distinct ids");
        assert!(ids.iter().all(|id| *id >= 1));
        let mut seen: Vec<(String, bool, Option<u64>)> = found
            .iter()
            .map(|u| (u.account_id.as_str().to_owned(), u.revoke, u.supersede))
            .collect();
        seen.sort();
        let mut wanted = vec![
            (revoked.clone(), revoked_revokes, None),
            (denied.clone(), false, None),
            (placeholder.clone(), false, None),
        ];
        wanted.sort();
        assert_eq!(seen, wanted);
        let first_proof = output
            .jobs
            .iter()
            .position(|j| matches!(j, Job::ProveSystem(_)))
            .expect("the list proof of the connected account");
        let last_unlink = output
            .jobs
            .iter()
            .rposition(|j| matches!(j, Job::Unlink(_)))
            .expect("an unlink");
        assert!(last_unlink < first_proof, "the unlinks come first");
        found
    };
    let _ = expected(&output, true);
    assert_eq!(state(&h, &placeholder), json!("cancelled"));
    assert!(
        !unlinks(&output)
            .iter()
            .any(|u| u.account_id.as_str() == connected)
    );

    // Unanswered: sent again.
    let output = h.restart();
    let found = expected(&output, true);
    let revoke = found
        .iter()
        .find(|u| u.account_id.as_str() == revoked)
        .expect("the revocation")
        .clone();
    let _ = h.subscribe();
    let answered = unlinked(&mut h, &revoke, Some(RevokeOutcome::NotConfirmed));
    assert_eq!(kinds(&answered), ["provider_account"]);
    assert_eq!(
        provider(&h, &revoked).revocation,
        Some(RevocationState::NotConfirmed)
    );
    let output = h.restart();
    let _ = expected(&output, false);
    h.verify();
}

// The sign-in watchdog.

/// D.8.6, R8-45, R8-59: with no request due, the next due time is the watchdog's deadline,
/// `CONNECT_WATCHDOG_MS` after the `connect_google`. Just before it nothing happens; at it the
/// account is `cancelled` with `timed_out` in one `provider.connect` commit by the broker, the
/// generation rose by one, the token's name and end and the scopes are empty, the epoch rose
/// once, the notices are sent with the account's last, an `Unlink` with no revocation leaves and
/// no `Forget`, and the next due time has moved past the deadline. A late `Connected` of the
/// watched generation is ignored, and a `Forget` of the account follows it (R8-55).
#[test]
fn a_sign_in_with_no_outcome_is_cancelled_by_its_watchdog() {
    let mut h = google_run("gu-watchdog");
    let order = connect_order(&mut h, None);
    let a = order.account_id.as_str().to_owned();
    let deadline = h.now + WATCHDOG_MS;
    assert_eq!(h.broker().next_due_ms(), Some(deadline));

    h.advance(WATCHDOG_MS - 1);
    let head = h.ledger_head();
    let early = h.tick();
    assert!(link_jobs(&early).is_empty());
    assert_eq!(h.ledger_head(), head, "not yet");
    assert_eq!(h.broker().next_due_ms(), Some(deadline));

    h.advance(1);
    let before = provider(&h, &a);
    let epoch_before = epoch(&h);
    let fired = h.tick();
    assert_eq!(h.ledger_head(), head + 1, "one commit");
    assert_eq!(last_operation(&h), "provider.connect");
    assert_eq!(state(&h, &a), json!("cancelled"));
    assert_eq!(
        provider(&h, &a),
        ProviderAccountRow {
            revision: before.revision + 1,
            connect_generation: order.generation + 1,
            last_connect_problem: Some(ConnectProblem::TimedOut),
            token_ref: None,
            refresh_token_ends_at_ms: None,
            granted_scopes: Vec::new(),
            state_before_connect: None,
            ..before.clone()
        }
    );
    assert_eq!(epoch(&h), epoch_before + 1);
    assert_eq!(kinds(&fired), ["provider_account", "account"]);
    assert_eq!(
        link_jobs(&fired),
        [Link::Unlink(UnlinkOrder {
            unlink_id: unlinks(&fired)[0].unlink_id,
            account_id: id(&a),
            revoke: false,
            supersede: Some(order.generation),
        })]
    );
    assert!(h.broker().next_due_ms().is_none_or(|due| due > deadline));

    let head = h.ledger_head();
    let late = outcome(&mut h, &order, passing(&order, "subject-a"));
    assert!(notices(&late).is_empty());
    assert_eq!(h.ledger_head(), head, "a late outcome is ignored");
    assert_eq!(
        link_jobs(&late),
        [Link::Forget(a.clone())],
        "the token its flow stored is forgotten (R8-55)"
    );
    assert_eq!(state(&h, &a), json!("cancelled"));
    h.verify();
}

/// Two connected accounts made by the broker, then a reconnect of each, the one with the larger
/// id first and the other `gap_ms` later, so both are `awaiting_consent` with a sign-in watchdog
/// set: the second `Connect` supersedes the first sign-in, which ends no watchdog. Then the clock
/// passes both deadlines and one tick runs. Returns the two ids, the smaller first, the ledger
/// rows that tick wrote and its output.
fn two_watchdogs_pass(label: &str, gap_ms: u64) -> (String, String, Vec<String>, Output) {
    let mut h = google_run(label);
    let x = connected_account(&mut h, "subject-x");
    let y = connected_account(&mut h, "subject-y");
    let (small, large) = if x < y { (x, y) } else { (y, x) };
    let _ = connect_order(&mut h, Some(&large));
    h.advance(gap_ms);
    let _ = connect_order(&mut h, Some(&small));
    assert_eq!(state(&h, &large), json!("awaiting_consent"));
    assert_eq!(state(&h, &small), json!("awaiting_consent"));
    h.advance(WATCHDOG_MS);
    let head = h.ledger_head();
    let fired = h.tick();
    assert!(fired.halt.is_none());
    let rows = h
        .ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| r.operation_type)
        .collect();
    assert_eq!(state(&h, &large), json!("cancelled"));
    assert_eq!(state(&h, &small), json!("cancelled"));
    h.verify();
    (small, large, rows, fired)
}

/// The accounts of the account notices in `output`, in order.
fn account_notices(output: &Output) -> Vec<String> {
    notices_of(output, "account")
        .iter()
        .map(|n| {
            n["change"]["account"]["account_id"]
                .as_str()
                .expect("an account id")
                .to_owned()
        })
        .collect()
}

/// D.8.6, R8-65: sign-in watchdogs that pass in the same tick are handled in the order of their
/// deadlines, then of their account ids: two `provider.connect` commits in that order, the
/// account notices in that order, and the ids of the two unlinks rising in that order. With
/// equal deadlines the smaller account id goes first, though its `Connect` left second; with
/// the larger id's deadline 1 ms earlier, the larger id goes first.
#[test]
fn watchdogs_that_pass_together_are_handled_by_deadline_then_account_id() {
    for (label, gap_ms) in [("gu-watchdogs-equal", 0), ("gu-watchdogs-apart", 1)] {
        let (small, large, rows, fired) = two_watchdogs_pass(label, gap_ms);
        let expected = if gap_ms == 0 {
            [small.clone(), large.clone()]
        } else {
            [large.clone(), small.clone()]
        };
        assert_eq!(rows, ["provider.connect", "provider.connect"], "{label}");
        assert_eq!(account_notices(&fired), expected, "{label}");
        let sent = unlinks(&fired);
        assert_eq!(
            sent.iter()
                .map(|u| u.account_id.as_str().to_owned())
                .collect::<Vec<_>>(),
            expected,
            "{label}"
        );
        assert!(sent[0].unlink_id < sent[1].unlink_id, "{label}: {sent:?}");
    }
}

/// D.8.6: an outcome of the watched generation that arrives in time ends the watchdog: the next
/// due time no longer names it, and past its deadline nothing is written.
#[test]
fn an_outcome_in_time_ends_the_watchdog() {
    let mut h = google_run("gu-watchdog-in-time");
    let order = connect_order(&mut h, None);
    let a = order.account_id.as_str().to_owned();
    let deadline = h.now + WATCHDOG_MS;
    assert_eq!(h.broker().next_due_ms(), Some(deadline));
    h.advance(1_000);
    let _ = outcome(&mut h, &order, ConnectResult::ConsentDenied);
    assert_ne!(h.broker().next_due_ms(), Some(deadline));
    h.advance(WATCHDOG_MS);
    let head = h.ledger_head();
    let output = h.tick();
    assert!(link_jobs(&output).is_empty());
    assert_eq!(h.ledger_head(), head);
    assert_eq!(state(&h, &a), json!("consent_denied"));
    h.verify();
}

// Quit.

/// D.8.1 item 4, R8-59: with a sign-in under way, the quit's output holds the `Supersede` of that
/// flow; with none under way, no job.
#[test]
fn quit_supersedes_the_sign_in_under_way() {
    let mut h = google_run("gu-quit");
    let order = connect_order(&mut h, None);
    let output = h.quit();
    assert_eq!(
        link_jobs(&output),
        [Link::Supersede(FlowName {
            account_id: order.account_id.clone(),
            generation: order.generation,
        })]
    );
    assert_eq!(output.jobs.len(), 1);
    h.verify();

    let mut h = google_run("gu-quit-none");
    let order = connect_order(&mut h, None);
    let _ = outcome(&mut h, &order, ConnectResult::ConsentDenied);
    let output = h.quit();
    assert!(output.jobs.is_empty());
    h.verify();
}

// Without Google.

/// R8-46: on a store that has provider rows, built in a Google run (a connected account, one
/// whose revocation is `pending` and a placeholder `awaiting_consent`), a run with the practice
/// provider and a run with no provider send no `Unlink` and no `Supersede`: not at the start,
/// not at a disconnect, not at quit; an unlink's answer is dropped unread. The stored changes of
/// recovery and of the disconnect are still made.
#[test]
fn without_google_no_unlink_and_no_supersede_leaves() {
    for (name, attachments) in [
        ("gu-practice-run", isabelle()),
        ("gu-no-provider-run", isabelle_without_provider()),
    ] {
        let mut h = google_run(name);
        let connected = connected_account(&mut h, "subject-a");
        let pending = connected_account(&mut h, "subject-b");
        let order = disconnect_unlink(&mut h, &pending, true);
        let placeholder = connect_order(&mut h, None).account_id.as_str().to_owned();
        let _ = h.quit();
        h.kill();
        h.attachments = attachments;

        let started = h.start();
        assert!(link_jobs(&started).is_empty(), "{name}: the start");
        assert_eq!(state(&h, &placeholder), json!("cancelled"), "{name}");
        assert_eq!(
            provider(&h, &pending).revocation,
            Some(RevocationState::Pending),
            "{name}"
        );

        let _ = h.subscribe();
        let head = h.ledger_head();
        let answered = unlinked(&mut h, &order, Some(RevokeOutcome::Revoked));
        assert!(notices(&answered).is_empty(), "{name}");
        assert_eq!(h.ledger_head(), head, "{name}: dropped unread");

        let generation = provider(&h, &connected).connect_generation;
        let (_, output) = disconnect(&mut h, &connected, true);
        assert!(link_jobs(&output).is_empty(), "{name}: the disconnect");
        let stored = provider(&h, &connected);
        assert_eq!(stored.revocation, Some(RevocationState::Pending), "{name}");
        assert_eq!(stored.connect_generation, generation + 1, "{name}");
        assert_eq!(kinds(&output), ["provider_account", "account"], "{name}");

        let output = h.quit();
        assert!(link_jobs(&output).is_empty(), "{name}: the quit");
        h.verify();
    }
}

// A disconnect ends the account's list.

/// A list entry of a primary calendar.
fn primary_entry() -> ListedCalendarEntry {
    ListedCalendarEntry {
        provider_calendar_id: "primary@example.com".to_owned(),
        name: label("Primary"),
        access_role: "owner".to_owned(),
        is_primary: true,
        time_zone: IanaZone::new("Europe/Berlin").expect("a zone"),
    }
}

/// The list proofs in `output`.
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

/// A disconnect of `account_id` with no revocation, its unlink answered, then a reconnect whose
/// passing outcome is fed; returns that outcome's output.
fn disconnect_and_reconnect(h: &mut Harness, account_id: &str) -> Output {
    let unlink = disconnect_unlink(h, account_id, false);
    let _ = unlinked(h, &unlink, None);
    let order = connect_order(h, Some(account_id));
    outcome(h, &order, passing(&order, "subject-a"))
}

/// R8-43: a disconnect ends the account's list order in flight. After the reconnect the passing
/// outcome hands out a list proof, which an order still in flight would swallow; then the late
/// answer of the old order writes nothing.
#[test]
fn a_disconnect_drops_its_list_order_in_flight() {
    let mut h = google_run("gu-disconnect-list");
    let order = connect_order(&mut h, None);
    let a = order.account_id.as_str().to_owned();
    let answered = outcome(&mut h, &order, passing(&order, "subject-a"));
    let proofs = list_proofs(&answered);
    assert_eq!(proofs.len(), 1);
    let permitted = h.prove_system(system_done(&proofs[0], Outcome::Permit));
    let lists = list_orders(&permitted);
    assert_eq!(lists.len(), 1, "a list order in flight");

    let reconnected = disconnect_and_reconnect(&mut h, &a);
    assert_eq!(
        list_proofs(&reconnected).len(),
        1,
        "no list is in flight, so the new connection is listed"
    );

    let head = h.ledger_head();
    let late = h.handle(Input::Listed(ListDone {
        order_id: lists[0].order_id,
        account_id: lists[0].account_id.clone(),
        answer: ListAnswer::Listed(vec![primary_entry()]),
        finished_at_ms: h.now,
        account_signal: None,
    }));
    assert!(late.halt.is_none());
    assert!(notices(&late).is_empty());
    assert!(list_orders(&late).is_empty());
    assert_eq!(
        h.ledger_head(),
        head,
        "the old order's answer changes nothing"
    );
    h.verify();
}

/// R8-43: a disconnect ends the account's list proof in flight, job and all. After the reconnect
/// the passing outcome starts a new list proof; the old proof's late Permit changes nothing.
#[test]
fn a_disconnect_drops_its_list_proof_in_flight() {
    let mut h = google_run("gu-disconnect-proof");
    let order = connect_order(&mut h, None);
    let a = order.account_id.as_str().to_owned();
    let answered = outcome(&mut h, &order, passing(&order, "subject-a"));
    let old = list_proofs(&answered);
    assert_eq!(old.len(), 1, "a list proof in flight");

    let reconnected = disconnect_and_reconnect(&mut h, &a);
    let new = list_proofs(&reconnected);
    assert_eq!(new.len(), 1, "the new connection's list proof");

    let head = h.ledger_head();
    let late = h.prove_system(system_done(&old[0], Outcome::Permit));
    assert!(late.halt.is_none());
    assert!(list_orders(&late).is_empty(), "the old proof sent an order");
    assert!(
        list_proofs(&late).is_empty(),
        "the old proof restarted the list"
    );
    assert_eq!(
        h.ledger_head(),
        head,
        "the old proof's result is not recorded"
    );
    h.verify();
}

// A watchdog behind an unlink.

/// D.8.6, R8-59: a watchdog that passes while its `Connect` is still held behind an unlink
/// cancels the account with `timed_out` and raises its generation; one more `Unlink` without a
/// revocation leaves, and the held `Connect` never leaves, also not when the unlinks answer.
#[test]
fn a_watchdog_of_a_held_connect_cancels_the_account_and_drops_the_order() {
    let mut h = google_run("gu-watchdog-held");
    let a = connected_account(&mut h, "subject-a");
    let first = disconnect_unlink(&mut h, &a, false);
    let (_, held) = connect(&mut h, Some(&a));
    assert!(link_jobs(&held).is_empty(), "held behind the unlink");
    let generation = provider(&h, &a).connect_generation;

    h.advance(WATCHDOG_MS);
    let fired = h.tick();
    assert_eq!(state(&h, &a), json!("cancelled"));
    let stored = provider(&h, &a);
    assert_eq!(stored.connect_generation, generation + 1);
    assert_eq!(stored.last_connect_problem, Some(ConnectProblem::TimedOut));
    let second = unlinks(&fired);
    assert_eq!(
        link_jobs(&fired),
        [Link::Unlink(UnlinkOrder {
            unlink_id: second[0].unlink_id,
            account_id: id(&a),
            revoke: false,
            supersede: Some(generation),
        })]
    );
    assert!(link_jobs(&unlinked(&mut h, &first, None)).is_empty());
    assert!(link_jobs(&unlinked(&mut h, &second[0], None)).is_empty());
    assert_eq!(state(&h, &a), json!("cancelled"));
    h.verify();
}

// An outcome for a `Connect` held behind an unlink (R8-63).

/// R8-63: an outcome for an account whose `Connect` is held behind an unlink is dropped unread,
/// since that `Connect` was never sent. A connected account is disconnected (its unlink in
/// flight) and `connect_google` is sent for it again (the `Connect` is held); a passing
/// `Connected` at the account's generation writes nothing (the ledger head, the account and its
/// provider account are as before), the account still waits, and no job leaves. When the unlink
/// answers, the held `Connect` leaves. When its real outcome passes, the account is `connected`
/// and no `Forget` leaves; when it is `ConsentDenied`, the `Forget` the dropped `Connected` owed
/// follows it (the disconnect cleared the token's name, so only the owed mark sends it). Each
/// case has its own run.
#[test]
fn an_outcome_for_a_held_connect_is_dropped_and_owes_its_forget() {
    for real_passes in [true, false] {
        let mut h = google_run(&format!("gu-held-outcome-{real_passes}"));
        let a = connected_account(&mut h, "subject-a");
        let unlink = disconnect_unlink(&mut h, &a, false);
        let (_, held) = connect(&mut h, Some(&a));
        assert!(link_jobs(&held).is_empty(), "the Connect is held");
        let current = ConnectOrder {
            account_id: id(&a),
            generation: provider(&h, &a).connect_generation,
            subject: Some("subject-a".to_owned()),
            known_subjects: Vec::new(),
        };
        let head = h.ledger_head();
        let (record, row) = (account(&h, &a), provider(&h, &a));
        let dropped = outcome(&mut h, &current, passing(&current, "subject-a"));
        assert_eq!(h.ledger_head(), head, "nothing is written");
        assert!(notices(&dropped).is_empty());
        assert!(dropped.jobs.is_empty(), "no job leaves");
        assert_eq!(account(&h, &a), record);
        assert_eq!(provider(&h, &a), row);
        assert_eq!(state(&h, &a), json!("awaiting_consent"));

        let released = unlinked(&mut h, &unlink, None);
        assert_eq!(
            link_jobs(&released),
            [Link::Connect(current.clone())],
            "the held Connect leaves"
        );
        let result = if real_passes {
            passing(&current, "subject-a")
        } else {
            ConnectResult::ConsentDenied
        };
        let output = outcome(&mut h, &current, result);
        assert_eq!(h.ledger_head(), head + 1, "the real outcome is applied");
        if real_passes {
            assert_eq!(state(&h, &a), json!("connected"));
            assert!(link_jobs(&output).is_empty(), "no Forget");
        } else {
            assert_eq!(state(&h, &a), json!("consent_denied"));
            assert_eq!(link_jobs(&output), [Link::Forget(a.clone())]);
        }
        h.verify();
    }
}

// The revoke flag of an unlink (R8-63).

/// R8-60, R8-63: only the answer of an unlink that asked to revoke records a revocation. A
/// disconnect without revoke sends U1 with no attempt; a second disconnect with revoke makes the
/// revocation `pending` and sends U2 with the attempt. U1 answered `Revoked` writes nothing and
/// the revocation stays `pending`; U2's answer is recorded.
#[test]
fn only_the_answer_of_an_unlink_that_asked_records_the_revocation() {
    let mut h = google_run("gu-revoke-flag");
    let a = connected_account(&mut h, "subject-a");
    let u1 = disconnect_unlink(&mut h, &a, false);
    assert!(!u1.revoke);
    let u2 = disconnect_unlink(&mut h, &a, true);
    assert!(u2.revoke);
    let pending = provider(&h, &a);
    assert_eq!(pending.revocation, Some(RevocationState::Pending));

    let head = h.ledger_head();
    let output = unlinked(&mut h, &u1, Some(RevokeOutcome::Revoked));
    assert_eq!(h.ledger_head(), head, "nothing is written");
    assert!(notices(&output).is_empty());
    assert_eq!(provider(&h, &a), pending, "still pending");

    let output = unlinked(&mut h, &u2, Some(RevokeOutcome::NotConfirmed));
    assert_eq!(h.ledger_head(), head + 1, "recorded");
    assert_eq!(last_operation(&h), "provider.revoke");
    assert_eq!(kinds(&output), ["provider_account"]);
    assert_eq!(
        provider(&h, &a).revocation,
        Some(RevocationState::NotConfirmed)
    );
    h.verify();
}

/// R8-60: a stored `not_requested`, not asked again, stays `not_requested`: two disconnects
/// without revoke leave `not_requested`, and the second `Unlink` makes no attempt.
#[test]
fn two_disconnects_without_revoke_leave_not_requested() {
    let mut h = google_run("gu-not-requested-twice");
    let a = connected_account(&mut h, "subject-a");
    let first = disconnect_unlink(&mut h, &a, false);
    assert!(!first.revoke);
    assert_eq!(
        provider(&h, &a).revocation,
        Some(RevocationState::NotRequested)
    );
    let second = disconnect_unlink(&mut h, &a, false);
    assert!(!second.revoke, "no attempt");
    assert_eq!(
        provider(&h, &a).revocation,
        Some(RevocationState::NotRequested)
    );
    h.verify();
}

// What a disconnect clears (R8-43).

/// R8-43: a disconnect clears a stored list problem and a stored missing scope. One account's
/// list fails (`last_list_problem` set), then it is disconnected; another account's reconnect
/// ends in a partial grant (`missing_scope` set), then it is disconnected. Each run checks that
/// the member was set before the disconnect and is null after it.
#[test]
fn a_disconnect_clears_a_list_problem_and_a_missing_scope() {
    let mut h = google_run("gu-clears-list-problem");
    let order = connect_order(&mut h, None);
    let a = order.account_id.as_str().to_owned();
    let answered = outcome(&mut h, &order, passing(&order, "subject-a"));
    let proofs = list_proofs(&answered);
    assert_eq!(proofs.len(), 1);
    let permitted = h.prove_system(system_done(&proofs[0], Outcome::Permit));
    let list = list_orders(&permitted).remove(0);
    let failed = h.handle(Input::Listed(ListDone {
        order_id: list.order_id,
        account_id: list.account_id.clone(),
        answer: ListAnswer::Failed(ReadFailure::Transient {
            retry_after_ms: None,
        }),
        finished_at_ms: h.now,
        account_signal: None,
    }));
    assert!(failed.halt.is_none());
    assert!(
        provider(&h, &a).last_list_problem.is_some(),
        "the list failed"
    );
    let _ = disconnect_unlink(&mut h, &a, false);
    assert_eq!(provider(&h, &a).last_list_problem, None);
    h.verify();

    let mut h = google_run("gu-clears-missing-scope");
    let a = connected_account(&mut h, "subject-a");
    let reconnect = connect_order(&mut h, Some(&a));
    let _ = outcome(
        &mut h,
        &reconnect,
        ConnectResult::PartialGrant {
            missing: vec!["events".to_owned()],
        },
    );
    assert_eq!(state(&h, &a), json!("partial_grant"));
    assert!(provider(&h, &a).missing_scope.is_some(), "a partial grant");
    let _ = disconnect_unlink(&mut h, &a, false);
    assert_eq!(provider(&h, &a).missing_scope, None);
    h.verify();
}
