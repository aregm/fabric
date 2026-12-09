//! The account signals of provider answers (phase 2 design DD15, D.8.2; ruling R8-57) and the
//! rules of the calendar lists (rulings R8-22, R8-49, R8-61): `AuthLost` on each of the
//! five answers, `AccessChanged` and the least interval of a list, one list proof at a time, and
//! no cause that is not a verdict dropping a list for the run.
//!
//! Every Google account here is made by the broker: `connect_google`, then the `Connect` it
//! hands out answered by hand with `Input::Connected`, then its list proof permitted and its list
//! order answered by hand. No account is written by hand.

#![cfg(debug_assertions)]

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use fabric_broker_core::ports::{
    AccountSignal, AccountSignalKind, AttemptDone, AttemptReport, AuthLostCause, ConnectOrder,
    ConnectOutcome, ConnectResult, DispatchOrder, ListAnswer, ListDone, ListOrder,
    ListedCalendarEntry, ObserveAnswer, ObserveDone, ObserveOrder, ProofJob, ProverStatus,
    ReadAnswer, ReadBack, ReadDone, ReadFailure, ReadOrder, ReconcileDone, ReconcileOrder,
    SystemProofJob,
};
use fabric_broker_core::{
    Attachments, Input, Job, MAX_REPROOFS, Output, PROOF_WATCHDOG_MS, ProviderKind,
    RECONCILE_FIRST_READ_DELAY_MS,
};
use fabric_desktop_contracts::common::FailureCode;
use fabric_desktop_contracts::scalar::{Email, IanaZone};
use fabric_storage::{ProviderAccountRow, SystemAction};
use serde_json::{Value, json};

/// Google's names of the five scopes, in the port's order.
const FIVE: [&str; 5] = [
    "openid",
    "email",
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "https://www.googleapis.com/auth/calendar.freebusy",
    "https://www.googleapis.com/auth/calendar.events",
];
/// When the refresh token of a passing outcome ends.
const TOKEN_ENDS_MS: i64 = 1_800_000_000_000;
/// The least interval between the start of an account's last list and a list that
/// `AccessChanged` asks for, and the wait of a list whose new starts are used up (R8-22, R8-49).
const LIST_MIN_INTERVAL_MS: u64 = 60_000;
/// The update tool, and the event and revision it names.
const UPDATE: &str = "fabric_calendar_propose_update";
const EVENT: &str = "evt-fabric-0042";
const NAMED: &str = "3181161799000000";
/// An order id no order of a run has.
const UNKNOWN_ORDER: u64 = 999_999;

static NEXT_CALL: AtomicU64 = AtomicU64::new(0);

/// A new call id.
fn call_id() -> String {
    format!("call-{}", NEXT_CALL.fetch_add(1, Ordering::Relaxed))
}

/// Attachments with Google as the provider and a ready Isabelle prover.
fn google() -> Attachments {
    Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle()
    }
}

/// A Google run with the seeded agent on connection 1 and the practice account, subscribed.
fn google_run(label: &str) -> Harness {
    let mut h = Harness::new(label, google());
    h.setup();
    let _ = h.subscribe();
    h
}

/// A Google account the broker made, connected and listed, with its one calendar selected.
struct Google {
    /// The account.
    account_id: String,
    /// Its calendar.
    calendar_id: String,
    /// The raw time its list proof started.
    listed_from: u64,
}

/// The list proofs in `output`.
fn list_proofs(output: &Output) -> Vec<SystemProofJob> {
    system_jobs(output)
        .into_iter()
        .filter(|j| matches!(j.action, SystemAction::ListCalendars { .. }))
        .collect()
}

/// The account a list proof lists.
fn listed_by(job: &SystemProofJob) -> String {
    match &job.action {
        SystemAction::ListCalendars { account_id } => account_id.as_str().to_owned(),
        _ => unreachable!("a list proof"),
    }
}

/// The number of list proofs in `output` that list `account_id`.
fn proofs_of(output: &Output, account_id: &str) -> usize {
    list_proofs(output)
        .iter()
        .filter(|j| listed_by(j) == account_id)
        .count()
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

/// The one list proof of `account_id` in `output`, permitted; returns the list order that
/// follows.
fn permit_list(h: &mut Harness, output: &Output, account_id: &str) -> ListOrder {
    let proof = list_proofs(output)
        .into_iter()
        .find(|j| listed_by(j) == account_id)
        .expect("the account's list proof");
    let permitted = h.prove_system(system_done(&proof, Outcome::Permit));
    assert!(permitted.halt.is_none());
    list_orders(&permitted)
        .into_iter()
        .find(|o| o.account_id.as_str() == account_id)
        .expect("the account's list order")
}

/// A new account connected as `subject` by the broker; returns its id and the output of the
/// outcome, which asked for its list.
fn connect_account(h: &mut Harness, subject: &str) -> (String, Output) {
    let (response, output) = h.owner("connect_google", json!({ "account_id": null }));
    let _ = result(&response);
    let order: ConnectOrder = output
        .jobs
        .iter()
        .find_map(|j| match j {
            Job::Connect(order) => Some(order.clone()),
            _ => None,
        })
        .expect("a Connect");
    let connected = h.handle(Input::Connected(ConnectOutcome {
        account_id: order.account_id.clone(),
        generation: order.generation,
        result: ConnectResult::Connected {
            subject: subject.to_owned(),
            email: Email::new(format!("{subject}@example.com")).expect("an address"),
            scopes: FIVE.iter().map(|s| (*s).to_owned()).collect(),
            refresh_token_ends_at_ms: Some(TOKEN_ENDS_MS),
            token_ref: format!("refresh-token-v1.{}", order.account_id.as_str()),
        },
    }));
    assert!(connected.halt.is_none());
    (order.account_id.as_str().to_owned(), connected)
}

/// The primary calendar of `subject`'s Google account, as a list names it.
fn primary_entry(subject: &str) -> ListedCalendarEntry {
    ListedCalendarEntry {
        provider_calendar_id: format!("primary-{subject}@example.com"),
        name: label("Primary"),
        access_role: "owner".to_owned(),
        is_primary: true,
        time_zone: IanaZone::new("Europe/Berlin").expect("a zone"),
    }
}

/// A Google account connected as `subject`, listed and its calendar selected, all by the broker.
/// No other list proof may be in flight.
fn listed_account(h: &mut Harness, subject: &str) -> Google {
    let listed_from = h.now;
    let (account_id, connected) = connect_account(h, subject);
    let order = permit_list(h, &connected, &account_id);
    let answered = list_answer(
        h,
        order.order_id,
        &account_id,
        ListAnswer::Listed(vec![primary_entry(subject)]),
        None,
    );
    assert!(answered.halt.is_none());
    let record = account(h, &account_id);
    let calendar_id = record["calendars"][0]["calendar_id"]
        .as_str()
        .expect("the listed calendar")
        .to_owned();
    let _ = h.ok(
        "select_calendars",
        json!({"account_id": account_id, "expected_revision": record["revision"],
               "selected": [calendar_id], "agent_drafts": null}),
    );
    Google {
        account_id,
        calendar_id,
        listed_from,
    }
}

/// A Google run with one account made as in `listed_account`.
fn fixture(label: &str) -> (Harness, Google) {
    let mut h = google_run(label);
    let g = listed_account(&mut h, "subject-a");
    (h, g)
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

/// The operation type of the ledger row `seq`.
fn operation_at(h: &Harness, seq: i64) -> String {
    h.ledger()
        .into_iter()
        .find(|r| r.seq == seq)
        .map(|r| r.operation_type)
        .expect("the ledger row")
}

/// The state of `account_id` in the running broker's snapshot.
fn snapshot_state(h: &mut Harness, account_id: &str) -> Value {
    h.snapshot()["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|a| a["account_id"] == json!(account_id))
        .map(|a| a["state"].clone())
        .expect("the account")
}

/// The signal `kind` on `account_id`.
fn signal(account_id: &str, kind: AccountSignalKind) -> Option<AccountSignal> {
    Some(AccountSignal {
        account_id: id(account_id),
        kind,
    })
}

/// `AuthLost(GrantEnded)` on `account_id`.
fn auth_lost(account_id: &str) -> Option<AccountSignal> {
    signal(
        account_id,
        AccountSignalKind::AuthLost(AuthLostCause::GrantEnded),
    )
}

/// `AccessChanged` on `account_id`.
fn access_changed(account_id: &str) -> Option<AccountSignal> {
    signal(account_id, AccountSignalKind::AccessChanged)
}

/// A list's answer `answer` with `order_id` and `account_id`, carrying `account_signal`.
fn list_answer(
    h: &mut Harness,
    order_id: u64,
    account_id: &str,
    answer: ListAnswer,
    account_signal: Option<AccountSignal>,
) -> Output {
    let output = h.handle(Input::Listed(ListDone {
        order_id,
        account_id: id(account_id),
        answer,
        finished_at_ms: h.now,
        account_signal,
    }));
    assert!(output.halt.is_none());
    output
}

// The five kinds of answer.

/// The five kinds of provider order whose answers carry an account signal.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Dispatch,
    Observe,
    Read,
    Reconcile,
    List,
}

const KINDS: [Kind; 5] = [
    Kind::Dispatch,
    Kind::Observe,
    Kind::Read,
    Kind::Reconcile,
    Kind::List,
];

/// A provider order in flight.
enum InFlight {
    Dispatch(DispatchOrder),
    Observe(ObserveOrder),
    Read(ReadOrder),
    Reconcile(ReconcileOrder),
    List(ListOrder),
}

/// The arguments of an update of `EVENT` at `NAMED` on `g`'s calendar.
fn update_params(g: &Google) -> Value {
    json!({"account_id": g.account_id, "calendar_id": g.calendar_id,
           "event": {"event_id": EVENT, "revision": NAMED},
           "changes": {"title": "Design review", "start": null, "end": null,
                       "description": null, "location": null},
           "send_updates": "none", "task": "Rename the event."})
}

/// The arguments of an availability read of `g`'s calendar over the harness's window.
fn availability_params(g: &Google) -> Value {
    json!({"account_id": g.account_id, "calendar_ids": [g.calendar_id],
           "window": {"start": WINDOW_START, "end": WINDOW_END}, "task": "Find a free hour."})
}

/// A create on `g`'s calendar, approved and dispatched: its order.
fn dispatched(h: &mut Harness, g: &Google) -> DispatchOrder {
    let (_, grant, fresh) =
        h.approved_on(1, &call_id(), &g.account_id, &g.calendar_id, "one_request");
    h.dispatch(&fresh, &[&grant])
}

/// A list of `g` asked by `refresh_calendars` and permitted: its order.
fn refreshed_list(h: &mut Harness, g: &Google) -> ListOrder {
    let (response, output) = h.owner("refresh_calendars", json!({"account_id": g.account_id}));
    let _ = result(&response);
    permit_list(h, &output, &g.account_id)
}

/// An order of `kind` on `g` in flight, made by the broker.
fn in_flight(h: &mut Harness, g: &Google, kind: Kind) -> InFlight {
    match kind {
        Kind::Dispatch => InFlight::Dispatch(dispatched(h, g)),
        Kind::Observe => {
            let (_, output) = h.propose_call(1, &call_id(), UPDATE, update_params(g));
            let jobs = system_jobs(&output);
            assert_eq!(jobs.len(), 1, "the observe's system proof");
            let permitted = h.prove_system(system_done(&jobs[0], Outcome::Permit));
            let mut orders = observe_orders(&permitted);
            assert_eq!(orders.len(), 1, "one observe order");
            InFlight::Observe(orders.remove(0))
        }
        Kind::Read => {
            let (_, _, order) =
                h.dispatched_read(1, &call_id(), AVAILABILITY, availability_params(g));
            InFlight::Read(order)
        }
        Kind::Reconcile => {
            let order = dispatched(h, g);
            let lost = h.attempt(&order, AttemptReport::NoAnswer);
            assert!(lost.halt.is_none());
            h.advance(u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).expect("a delay"));
            let due = h.tick();
            let jobs: Vec<SystemProofJob> = system_jobs(&due)
                .into_iter()
                .filter(|j| matches!(j.action, SystemAction::Reconcile { .. }))
                .collect();
            assert_eq!(jobs.len(), 1, "the reconcile's system proof");
            let permitted = h.prove_system(system_done(&jobs[0], Outcome::Permit));
            let mut orders = reconcile_orders(&permitted);
            assert_eq!(orders.len(), 1, "one reconcile order");
            InFlight::Reconcile(orders.remove(0))
        }
        Kind::List => InFlight::List(refreshed_list(h, g)),
    }
}

/// The answer of `order` that the tests feed: each writes the answer's own commit and hands out
/// no job (a lost dispatch, an absent event, a rejected read, a read back as approved, a
/// transient list failure), carrying `account_signal`.
fn answer(h: &mut Harness, order: &InFlight, account_signal: Option<AccountSignal>) -> Output {
    let now = h.now;
    let input = match order {
        InFlight::Dispatch(order) => Input::Attempt(
            AttemptDone {
                order_id: order.order_id,
                request_id: order.request_id.clone(),
                effect_id: order.effect_id.clone(),
                attempt: order.attempt,
                report: AttemptReport::NoAnswer,
                finished_at_ms: now,
                account_signal,
            },
            None,
        ),
        InFlight::Observe(order) => Input::Observed(ObserveDone {
            order_id: order.order_id,
            answer: ObserveAnswer::Absent,
            finished_at_ms: now,
            account_signal,
        }),
        InFlight::Read(order) => Input::ReadDone(ReadDone {
            order_id: order.order_id,
            answer: ReadAnswer::Failed(ReadFailure::Rejected {
                code: FailureCode::ProviderRejected,
            }),
            finished_at_ms: now,
            account_signal,
        }),
        InFlight::Reconcile(order) => Input::Reconciled(
            ReconcileDone {
                order_id: order.order_id,
                read_back: ReadBack::Found {
                    revision: "1".to_owned(),
                    matches_approved: true,
                    evidence: br#"{"a":1}"#.to_vec(),
                },
                finished_at_ms: now,
                account_signal,
            },
            None,
        ),
        InFlight::List(order) => Input::Listed(ListDone {
            order_id: order.order_id,
            account_id: order.account_id.clone(),
            answer: ListAnswer::Failed(ReadFailure::Transient {
                retry_after_ms: None,
            }),
            finished_at_ms: now,
            account_signal,
        }),
    };
    let output = h.handle(input);
    assert!(output.halt.is_none());
    output
}

/// An answer of `kind` whose order id no order of the run has, on `account_id`, carrying
/// `account_signal`. Its handling ignores it and writes nothing.
fn answer_unknown(
    h: &mut Harness,
    kind: Kind,
    account_id: &str,
    account_signal: Option<AccountSignal>,
) -> Output {
    let now = h.now;
    let failed = ReadFailure::Transient {
        retry_after_ms: None,
    };
    let input = match kind {
        Kind::Dispatch => Input::Attempt(
            AttemptDone {
                order_id: UNKNOWN_ORDER,
                request_id: id("request-unknown"),
                effect_id: id("effect-unknown"),
                attempt: 1,
                report: AttemptReport::NoAnswer,
                finished_at_ms: now,
                account_signal,
            },
            None,
        ),
        Kind::Observe => Input::Observed(ObserveDone {
            order_id: UNKNOWN_ORDER,
            answer: ObserveAnswer::Failed(failed),
            finished_at_ms: now,
            account_signal,
        }),
        Kind::Read => Input::ReadDone(ReadDone {
            order_id: UNKNOWN_ORDER,
            answer: ReadAnswer::Failed(failed),
            finished_at_ms: now,
            account_signal,
        }),
        Kind::Reconcile => Input::Reconciled(
            ReconcileDone {
                order_id: UNKNOWN_ORDER,
                read_back: ReadBack::Failed(failed),
                finished_at_ms: now,
                account_signal,
            },
            None,
        ),
        Kind::List => Input::Listed(ListDone {
            order_id: UNKNOWN_ORDER,
            account_id: id(account_id),
            answer: ListAnswer::Failed(failed),
            finished_at_ms: now,
            account_signal,
        }),
    };
    let output = h.handle(input);
    assert!(output.halt.is_none());
    output
}

/// Asserts that `account_id` is as an applied `AuthLost(GrantEnded)` leaves it: the account is
/// `reauthentication_required`; its provider account records the cause and has no token's name,
/// no token's end and no scopes.
fn assert_auth_lost(h: &Harness, account_id: &str) {
    assert_eq!(
        account(h, account_id)["state"],
        json!("reauthentication_required")
    );
    let row = provider(h, account_id);
    assert_eq!(row.auth_lost, Some(AuthLostCause::GrantEnded));
    assert_eq!(row.token_ref, None);
    assert_eq!(row.refresh_token_ends_at_ms, None);
    assert!(row.granted_scopes.is_empty());
}

/// Asserts that the ledger row `seq` is the `provider.auth_lost` commit: one raise of the
/// revocation epoch, the provider account, then the account.
fn assert_auth_lost_row(h: &Harness, seq: i64) {
    assert_eq!(operation_at(h, seq), "provider.auth_lost");
    assert_eq!(
        h.operations(seq),
        ["counter_raised", "provider_account_put", "account_put"]
    );
}

// AuthLost.

/// R8-57, R8-62, DD15, D.8.2: `AuthLost` on each of the
/// five answers of a connected Google account, whose order is in flight, beside a list order of
/// the account in flight. The answer's own commit is made, then the `provider.auth_lost` commit,
/// in that order (two ledger rows). The account is `reauthentication_required` and the snapshot
/// taken right after says so; `auth_lost` holds the cause; the token's name, its end and the
/// scopes are gone; the auth_lost commit raises the epoch once. The notices come in order: the
/// answer's, then the provider account's, then the account's, last. In this fixture no job
/// leaves in that step; R8-62 says what can leave, and the tests further down pin it. The
/// answer of the list that was in flight writes nothing afterwards; that the list is ended is
/// pinned by `auth_lost_ends_the_accounts_list_so_a_reconnect_is_listed`. A second `AuthLost`
/// then changes nothing.
#[test]
fn auth_lost_on_each_answer_makes_the_account_reauthentication_required() {
    for kind in KINDS {
        let (mut h, g) = fixture(&format!("gs-auth-lost-{kind:?}"));
        let list = (kind != Kind::List).then(|| refreshed_list(&mut h, &g));
        let order = in_flight(&mut h, &g, kind);
        let head = h.ledger_head();
        let output = answer(&mut h, &order, auth_lost(&g.account_id));
        assert_eq!(h.ledger_head(), head + 2, "{kind:?}: two commits");
        assert_ne!(operation_at(&h, head + 1), "provider.auth_lost", "{kind:?}");
        assert_auth_lost_row(&h, head + 2);
        assert_auth_lost(&h, &g.account_id);
        let kinds = kinds(&output);
        assert!(kinds.len() >= 3, "{kind:?}: {kinds:?}");
        assert_eq!(
            kinds[kinds.len() - 2..],
            ["provider_account", "account"],
            "{kind:?}: the answer's notices, then the account's"
        );
        let last = notices(&output).pop().expect("a notice");
        assert_eq!(
            last["change"]["account"]["state"],
            json!("reauthentication_required")
        );
        assert!(output.jobs.is_empty(), "{kind:?}: no job leaves");
        assert_eq!(
            snapshot_state(&mut h, &g.account_id),
            json!("reauthentication_required")
        );

        if let Some(list) = list {
            let head = h.ledger_head();
            let late = list_answer(
                &mut h,
                list.order_id,
                &g.account_id,
                ListAnswer::Listed(vec![primary_entry("subject-a")]),
                None,
            );
            assert_eq!(h.ledger_head(), head, "{kind:?}: the list was dropped");
            assert!(notices(&late).is_empty());
        }

        let (head, epoch_before) = (h.ledger_head(), epoch(&h));
        let again = answer_unknown(&mut h, kind, &g.account_id, auth_lost(&g.account_id));
        assert_eq!(h.ledger_head(), head, "{kind:?}: a second AuthLost");
        assert_eq!(epoch(&h), epoch_before);
        assert!(notices(&again).is_empty());
        h.verify();
    }
}

/// R8-57, DD15: an `AuthLost` on an answer whose order is not in flight (an unknown order id) is
/// still applied, for each of the five kinds: the answer itself writes nothing, and one
/// `provider.auth_lost` commit makes the account `reauthentication_required`.
#[test]
fn auth_lost_on_an_answer_whose_order_is_not_in_flight_is_applied() {
    for kind in KINDS {
        let (mut h, g) = fixture(&format!("gs-auth-lost-unknown-{kind:?}"));
        let (head, epoch_before) = (h.ledger_head(), epoch(&h));
        let output = answer_unknown(&mut h, kind, &g.account_id, auth_lost(&g.account_id));
        assert_eq!(h.ledger_head(), head + 1, "{kind:?}: one commit");
        assert_auth_lost_row(&h, head + 1);
        assert_eq!(epoch(&h), epoch_before + 1, "{kind:?}");
        assert_auth_lost(&h, &g.account_id);
        assert_eq!(kinds(&output), ["provider_account", "account"], "{kind:?}");
        h.verify();
    }
}

/// D.8.2, DD15: `AuthLost` changes an account only when it has a provider account and is
/// `connected`. On the practice account, which has none, on an account id that names no
/// account, and on a Google account that is `awaiting_consent`, nothing is written.
#[test]
fn auth_lost_on_any_other_account_writes_nothing() {
    let (mut h, g) = fixture("gs-auth-lost-others");
    let (_, _) = h.owner("connect_google", json!({ "account_id": g.account_id }));
    assert_eq!(
        account(&h, &g.account_id)["state"],
        json!("awaiting_consent")
    );
    for account_id in [ACCOUNT, "acct-nobody", g.account_id.as_str()] {
        let head = h.ledger_head();
        let output = answer_unknown(&mut h, Kind::Dispatch, account_id, auth_lost(account_id));
        assert_eq!(h.ledger_head(), head, "{account_id}");
        assert!(notices(&output).is_empty(), "{account_id}");
    }
    assert_eq!(
        account(&h, &g.account_id)["state"],
        json!("awaiting_consent")
    );
    assert_eq!(account(&h, ACCOUNT)["state"], json!("connected"));
    h.verify();
}

/// R8-57: a stop between the answer's commit and the signal's heals. The state
/// with the answer's result stored and its signal not is reached by feeding the same answer
/// without its signal. The next answer of the account that carries `AuthLost`, here the read
/// back of that change, is applied.
#[test]
fn a_lost_auth_lost_heals_at_the_next_answer() {
    let (mut h, g) = fixture("gs-heal-next");
    let order = dispatched(&mut h, &g);
    let head = h.ledger_head();
    let _ = answer(&mut h, &InFlight::Dispatch(order), None);
    assert_eq!(h.ledger_head(), head + 1, "the result is stored");
    assert_eq!(account(&h, &g.account_id)["state"], json!("connected"));

    h.advance(u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).expect("a delay"));
    let due = h.tick();
    let job = system_jobs(&due)
        .into_iter()
        .find(|j| matches!(j.action, SystemAction::Reconcile { .. }))
        .expect("the reconcile's system proof");
    let permitted = h.prove_system(system_done(&job, Outcome::Permit));
    let read = reconcile_orders(&permitted).remove(0);
    let head = h.ledger_head();
    let _ = answer(&mut h, &InFlight::Reconcile(read), auth_lost(&g.account_id));
    assert_eq!(h.ledger_head(), head + 2);
    assert_auth_lost_row(&h, head + 2);
    assert_auth_lost(&h, &g.account_id);
    h.verify();
}

/// R8-57: the healing at the next start. The answer's result is stored and its
/// signal not, reached by feeding the same answer without its signal; the broker is then killed
/// and started again. The start lists the connected account, and the `AuthLost` that the list's
/// answer carries is applied.
#[test]
fn a_lost_auth_lost_heals_at_the_list_of_the_next_start() {
    let (mut h, g) = fixture("gs-heal-start");
    let order = dispatched(&mut h, &g);
    let _ = answer(&mut h, &InFlight::Dispatch(order), None);
    assert_eq!(account(&h, &g.account_id)["state"], json!("connected"));
    h.kill();
    h.advance(1_000);
    let started = h.start();
    assert!(started.halt.is_none());
    let list = permit_list(&mut h, &started, &g.account_id);
    let head = h.ledger_head();
    let _ = list_answer(
        &mut h,
        list.order_id,
        &g.account_id,
        ListAnswer::Listed(vec![primary_entry("subject-a")]),
        auth_lost(&g.account_id),
    );
    assert_eq!(h.ledger_head(), head + 2, "the list, then the signal");
    assert_eq!(operation_at(&h, head + 1), "provider.calendars");
    assert_auth_lost_row(&h, head + 2);
    assert_auth_lost(&h, &g.account_id);
    h.verify();
}

// AccessChanged.

/// Ticks at the raw time `at`; returns the output.
fn tick_at(h: &mut Harness, at: u64) -> Output {
    h.now = at;
    let output = h.tick();
    assert!(output.halt.is_none());
    output
}

/// R8-22, R8-57: `AccessChanged` on a dispatch, observe, read or reconcile answer whose order is
/// in flight writes nothing of its own (the step writes only the answer's commit) and asks for
/// the account's list, which was listed in this run: not before `LIST_MIN_INTERVAL_MS` after
/// its last list's start. The next due time names that time; one ms before it no list proof
/// leaves, and at it the account's list proof starts.
#[test]
fn access_changed_on_an_answer_in_flight_asks_for_the_list_after_the_interval() {
    for kind in [Kind::Dispatch, Kind::Observe, Kind::Read, Kind::Reconcile] {
        let (mut h, g) = fixture(&format!("gs-access-{kind:?}"));
        let order = in_flight(&mut h, &g, kind);
        let head = h.ledger_head();
        let output = answer(&mut h, &order, access_changed(&g.account_id));
        assert_eq!(
            h.ledger_head(),
            head + 1,
            "{kind:?}: the answer's commit only"
        );
        assert_ne!(operation_at(&h, head + 1), "provider.auth_lost");
        assert!(list_proofs(&output).is_empty(), "{kind:?}: not at once");
        let due = g.listed_from + LIST_MIN_INTERVAL_MS;
        let early = tick_at(&mut h, due - 1);
        assert!(list_proofs(&early).is_empty(), "{kind:?}: not before");
        assert_eq!(h.broker().next_due_ms(), Some(due), "{kind:?}");
        let started = tick_at(&mut h, due);
        assert_eq!(proofs_of(&started, &g.account_id), 1, "{kind:?}: the list");
        assert_eq!(account(&h, &g.account_id)["state"], json!("connected"));
        h.verify();
    }
}

/// R8-22, R8-57: `AccessChanged` on a list's own answer asks for nothing (a list answered 403
/// would otherwise list without end), and neither does `AccessChanged` on an answer of any kind
/// whose order is not in flight. No list proof leaves after the interval or later.
#[test]
fn access_changed_on_a_list_answer_or_an_answer_not_in_flight_asks_for_nothing() {
    let (mut h, g) = fixture("gs-access-nothing");
    let list = refreshed_list(&mut h, &g);
    let _ = answer(&mut h, &InFlight::List(list), access_changed(&g.account_id));
    for kind in KINDS {
        let head = h.ledger_head();
        let output = answer_unknown(&mut h, kind, &g.account_id, access_changed(&g.account_id));
        assert_eq!(h.ledger_head(), head, "{kind:?}");
        assert!(list_proofs(&output).is_empty());
    }
    for later in [LIST_MIN_INTERVAL_MS, 10 * LIST_MIN_INTERVAL_MS] {
        h.advance(later);
        let output = h.tick();
        assert!(list_proofs(&output).is_empty(), "{later} ms later");
    }
    h.verify();
}

/// R8-22: an `AccessChanged` that arrives while a list of the account is in flight keeps the
/// account wanted, since that list may have read Google before the change: the list in flight
/// is answered and applied, and a second list follows it `LIST_MIN_INTERVAL_MS` after the first
/// one's start, not before.
#[test]
fn access_changed_during_a_list_in_flight_asks_for_a_second_list_after_the_interval() {
    let (mut h, g) = fixture("gs-access-during");
    h.advance(5_000);
    let first_from = h.now;
    let list = refreshed_list(&mut h, &g);
    let order = in_flight(&mut h, &g, Kind::Dispatch);
    let _ = answer(&mut h, &order, access_changed(&g.account_id));
    let head = h.ledger_head();
    let applied = list_answer(
        &mut h,
        list.order_id,
        &g.account_id,
        ListAnswer::Listed(vec![primary_entry("subject-a")]),
        None,
    );
    assert_eq!(h.ledger_head(), head + 1, "the first list is applied");
    assert!(list_proofs(&applied).is_empty(), "the second waits");
    let due = first_from + LIST_MIN_INTERVAL_MS;
    let early = tick_at(&mut h, due - 1);
    assert!(list_proofs(&early).is_empty(), "not before the interval");
    let second = tick_at(&mut h, due);
    assert_eq!(proofs_of(&second, &g.account_id), 1, "the second list");
    h.verify();
}

// One list proof at a time.

/// How the first list proof of a start ends.
#[derive(Clone, Copy, Debug)]
enum Ends {
    /// Permitted: its order is sent.
    Permit,
    /// Refused: its list is dropped.
    Refused,
    /// With no report: its account is wanted again.
    NoReport,
}

/// R8-49: with two connected Google accounts at a start, one list proof leaves; the second
/// leaves when the first has ended, whether its order was sent, its list was dropped by a
/// verdict, or its account is wanted again after a result with no report (the second, asked
/// first, goes first).
#[test]
fn a_start_proves_one_list_at_a_time() {
    let mut h = google_run("gs-one-at-a-time");
    let a = listed_account(&mut h, "subject-a").account_id;
    let b = listed_account(&mut h, "subject-b").account_id;
    for ends in [Ends::Permit, Ends::Refused, Ends::NoReport] {
        let _ = h.quit();
        h.advance(1_000);
        let started = h.start();
        let proofs = list_proofs(&started);
        assert_eq!(proofs.len(), 1, "{ends:?}: one list proof at a time");
        let first = listed_by(&proofs[0]);
        let second = if first == a { b.clone() } else { a.clone() };
        assert!(
            list_proofs(&h.tick()).is_empty(),
            "{ends:?}: the second waits"
        );
        let done = match ends {
            Ends::Permit => system_done(&proofs[0], Outcome::Permit),
            Ends::Refused => system_done(&proofs[0], Outcome::Block),
            Ends::NoReport => system_no_report(&proofs[0]),
        };
        let ended = h.prove_system(done);
        let next = list_proofs(&ended);
        assert_eq!(next.len(), 1, "{ends:?}: one list proof follows");
        assert_eq!(listed_by(&next[0]), second, "{ends:?}");
        assert_eq!(
            list_orders(&ended).len(),
            usize::from(matches!(ends, Ends::Permit)),
            "{ends:?}"
        );
    }
    h.verify();
}

// No cause that is not a verdict drops a list.

/// How a list proof ends with no verdict.
#[derive(Clone, Copy, Debug)]
enum NoVerdict {
    /// Its watchdog.
    Watchdog,
    /// A result with no report.
    NoReport,
}

/// Starts `g`'s list proof again `MAX_REPROOFS` times by `way`, from its proof `job`; then no
/// proof is in flight and none leaves at once. Returns the raw time the count was used up.
fn use_up(h: &mut Harness, mut job: SystemProofJob, way: NoVerdict) -> u64 {
    for round in 0..=MAX_REPROOFS {
        let output = match way {
            NoVerdict::Watchdog => {
                h.advance(PROOF_WATCHDOG_MS + 1);
                h.tick()
            }
            NoVerdict::NoReport => h.prove_system(system_no_report(&job)),
        };
        let again = list_proofs(&output);
        if round < MAX_REPROOFS {
            assert_eq!(again.len(), 1, "{way:?} round {round}: at once");
            job = again.into_iter().next().expect("a proof");
        } else {
            assert!(again.is_empty(), "{way:?}: no new proof at once");
        }
    }
    h.now
}

/// R8-49, D.6: no cause that is not a verdict drops a list for the run. After `MAX_REPROOFS` new
/// starts by the watchdog or by results with no report, the account is wanted again
/// `LIST_MIN_INTERVAL_MS` later: that is the next due time (nothing else waits), nothing starts
/// one ms before, and the list proof starts at it, with a fresh count. A verdict other than
/// `Permit` drops the list, and nothing starts it again by itself.
#[test]
fn no_cause_but_a_verdict_drops_a_list_for_the_run() {
    for way in [NoVerdict::Watchdog, NoVerdict::NoReport] {
        let mut h = google_run(&format!("gs-no-drop-{way:?}"));
        let (account_id, connected) = connect_account(&mut h, "subject-a");
        let job = list_proofs(&connected).remove(0);
        let used_up = use_up(&mut h, job, way);
        let due = used_up + LIST_MIN_INTERVAL_MS;
        assert_eq!(h.broker().next_due_ms(), Some(due), "{way:?}");
        let early = tick_at(&mut h, due - 1);
        assert!(list_proofs(&early).is_empty(), "{way:?}: not before");
        let started = tick_at(&mut h, due);
        let mut again = list_proofs(&started);
        assert_eq!(again.len(), 1, "{way:?}: the list starts again");
        assert_eq!(listed_by(&again[0]), account_id);
        // A fresh count: `MAX_REPROOFS` new starts at once again.
        let _ = use_up(&mut h, again.remove(0), way);
        h.verify();
    }

    let mut h = google_run("gs-verdict-drops");
    let (_, connected) = connect_account(&mut h, "subject-a");
    let job = list_proofs(&connected).remove(0);
    let refused = h.prove_system(system_done(&job, Outcome::Block));
    assert!(list_proofs(&refused).is_empty() && list_orders(&refused).is_empty());
    for later in [LIST_MIN_INTERVAL_MS, 10 * LIST_MIN_INTERVAL_MS] {
        h.advance(later);
        assert!(list_proofs(&h.tick()).is_empty(), "{later} ms later");
    }
    h.verify();
}

/// R8-22, R8-49, D.6: with no request due and nothing in flight, a wanted list whose time is in
/// the future gives that time as the next due time; once it has passed it gives none, while the
/// prover's gate holds the list, so nothing turns without pause. When the prover is ready the
/// list starts.
#[test]
fn a_wanted_list_gives_its_time_as_the_next_due_time_only_while_it_is_ahead() {
    let mut h = google_run("gs-next-due");
    let (account_id, connected) = connect_account(&mut h, "subject-a");
    let job = list_proofs(&connected).remove(0);
    let used_up = use_up(&mut h, job, NoVerdict::NoReport);
    let due = used_up + LIST_MIN_INTERVAL_MS;
    assert_eq!(h.broker().next_due_ms(), Some(due), "a time ahead");
    let starting = h.handle(Input::ProverHealth(ProverStatus::Starting));
    assert!(starting.halt.is_none());
    let held = tick_at(&mut h, due + 1);
    assert!(list_proofs(&held).is_empty(), "the gate holds the list");
    assert!(
        h.broker().next_due_ms().is_none_or(|next| next > h.now),
        "a passed time gives no due time"
    );
    let ready = h.handle(Input::ProverHealth(ProverStatus::Ready));
    assert_eq!(
        proofs_of(&ready, &account_id),
        1,
        "the list starts once Ready"
    );
    h.verify();
}

// The account an answer's order is for (R8-61).

/// R8-61: `AccessChanged` asks for a list only when the answer's order is in flight for the
/// signal's account. With two Google accounts, an in-flight dispatch of account A answered with
/// `AccessChanged` naming account B asks for no list of A and none of B: nothing at the answer,
/// nothing 60 s after either account's list, nothing later.
#[test]
fn access_changed_naming_another_account_than_its_order_asks_for_nothing() {
    let mut h = google_run("gs-access-other");
    let a = listed_account(&mut h, "subject-a");
    let b = listed_account(&mut h, "subject-b");
    let order = in_flight(&mut h, &a, Kind::Dispatch);
    let output = answer(&mut h, &order, access_changed(&b.account_id));
    assert!(list_proofs(&output).is_empty(), "nothing at the answer");
    for at in [
        a.listed_from + LIST_MIN_INTERVAL_MS,
        b.listed_from + LIST_MIN_INTERVAL_MS,
        b.listed_from + 10 * LIST_MIN_INTERVAL_MS,
    ] {
        let at = at.max(h.now);
        let ticked = tick_at(&mut h, at);
        assert!(list_proofs(&ticked).is_empty(), "nothing at {at}");
    }
    h.verify();
}

// The signal's commit before the pump (R8-62).

/// A dispatch's answer `report` to `order`, carrying `account_signal`.
fn answer_dispatch(
    h: &mut Harness,
    order: &DispatchOrder,
    report: AttemptReport,
    account_signal: Option<AccountSignal>,
) -> Output {
    let done = AttemptDone {
        order_id: order.order_id,
        request_id: order.request_id.clone(),
        effect_id: order.effect_id.clone(),
        attempt: order.attempt,
        report,
        finished_at_ms: h.now,
        account_signal,
    };
    let output = h.handle(Input::Attempt(done, None));
    assert!(output.halt.is_none());
    output
}

/// R8-62: the signal's commit comes before the pump that follows the answer. The account's list
/// proof starts at t0 (`refresh_calendars`); while it is in flight, `AccessChanged` on the answer
/// of an in-flight dispatch of the account asks for a list at t0 plus 60 s; the proof is
/// permitted at t0 plus 34 s, so the list's order is in flight (its watchdog at t0 plus 69 s)
/// and the wanted list is skipped at t0 plus 60 s. At t0 plus 61 s the list's answer carries
/// `AuthLost`: that step's pump would start the wanted list if the signal came after it. No job
/// at all leaves in that step, the account is `reauthentication_required`, and nothing starts
/// later.
#[test]
fn a_list_due_in_the_step_of_auth_lost_does_not_start() {
    let (mut h, g) = fixture("gs-due-auth-lost");
    let (proof, t0) = access_changed_during_the_proof(&mut h, &g);
    h.now = t0 + 34_000;
    let permitted = h.prove_system(system_done(&proof, Outcome::Permit));
    let list = list_orders(&permitted).remove(0);
    let skipped = tick_at(&mut h, t0 + LIST_MIN_INTERVAL_MS);
    assert!(list_proofs(&skipped).is_empty(), "its order is in flight");
    h.now = t0 + LIST_MIN_INTERVAL_MS + 1_000;
    let output = list_answer(
        &mut h,
        list.order_id,
        &g.account_id,
        ListAnswer::Listed(vec![primary_entry("subject-a")]),
        auth_lost(&g.account_id),
    );
    assert!(output.jobs.is_empty(), "no job: {:?}", output.jobs.len());
    assert_auth_lost(&h, &g.account_id);
    for later in [LIST_MIN_INTERVAL_MS, 10 * LIST_MIN_INTERVAL_MS] {
        h.advance(later);
        assert!(list_proofs(&h.tick()).is_empty(), "{later} ms later");
    }
    h.verify();
}

/// R8-62: an observe answer that finds the event and carries `AuthLost`, on a request of the
/// account. The answer's own commit starts the request's proof from the state before the
/// signal, so one `Job::Prove` for it leaves in that step, with facts that still show the
/// account connected. The signal's commit raises the revocation epoch, so that proof's permit is
/// discarded for its fence: no `Job::Dispatch` leaves, then or after the next pump. One new
/// proof of the request follows, made from the state the signal left: its facts no longer show
/// the account connected.
#[test]
fn the_proof_an_observe_answer_starts_with_auth_lost_is_discarded_at_its_permit() {
    let (mut h, g) = fixture("gs-observe-auth-lost");
    let InFlight::Observe(order) = in_flight(&mut h, &g, Kind::Observe) else {
        unreachable!("an observe");
    };
    let request_id = order.request_id.as_str().to_owned();
    let output = h.handle(Input::Observed(ObserveDone {
        order_id: order.order_id,
        answer: found(&order, NAMED),
        finished_at_ms: h.now,
        account_signal: auth_lost(&g.account_id),
    }));
    assert!(output.halt.is_none());
    assert_auth_lost(&h, &g.account_id);
    let proofs: Vec<ProofJob> = proof_jobs(&output)
        .into_iter()
        .filter(|j| j.request_id.as_str() == request_id)
        .collect();
    assert_eq!(proofs.len(), 1, "the answer's own proof leaves");
    assert!(
        proofs[0].facts.connected.contains(&id(&g.account_id)),
        "made from the state before the signal"
    );

    let permitted = h.prove(&proofs[0], Outcome::Permit, &[]);
    assert!(permitted.halt.is_none());
    assert!(dispatches(&permitted).is_empty(), "discarded for its fence");
    let next = h.tick();
    assert!(dispatches(&next).is_empty(), "nor after the next pump");
    let again: Vec<ProofJob> = proof_jobs(&permitted)
        .into_iter()
        .chain(proof_jobs(&next))
        .filter(|j| j.request_id.as_str() == request_id)
        .collect();
    assert_eq!(again.len(), 1, "the request is proved again");
    for job in &again {
        assert!(
            !job.facts.connected.contains(&id(&g.account_id)),
            "a proof made after the signal"
        );
    }
    h.verify();
}

// An ask made while the list proof is in flight (R8-61).

/// A list of `g` asked by `refresh_calendars`, its proof in flight, and an `AccessChanged` asked
/// meanwhile on the answer of a dispatch of `g` in flight since before the list's start. The
/// dispatch is answered as lost, which raises no epoch, so the list proof's fence still holds.
/// Returns the proof and when it started.
fn access_changed_during_the_proof(h: &mut Harness, g: &Google) -> (SystemProofJob, u64) {
    let order = dispatched(h, g);
    h.advance(1_000);
    let started = h.now;
    let (response, refreshed) = h.owner("refresh_calendars", json!({"account_id": g.account_id}));
    let _ = result(&response);
    let proof = list_proofs(&refreshed).remove(0);
    let output = answer_dispatch(
        h,
        &order,
        AttemptReport::NoAnswer,
        access_changed(&g.account_id),
    );
    assert!(list_proofs(&output).is_empty());
    (proof, started)
}

/// R8-61: an `AccessChanged` ask made while the account's list proof is in flight survives the
/// accepted permit and the list's answer: the second list proof leaves 60 s after the first
/// one's start and not 1 ms before.
#[test]
fn an_ask_made_while_the_list_proof_is_in_flight_survives_its_permit() {
    let (mut h, g) = fixture("gs-ask-during-proof");
    let (proof, started) = access_changed_during_the_proof(&mut h, &g);
    let permitted = h.prove_system(system_done(&proof, Outcome::Permit));
    let list = list_orders(&permitted).remove(0);
    let applied = list_answer(
        &mut h,
        list.order_id,
        &g.account_id,
        ListAnswer::Listed(vec![primary_entry("subject-a")]),
        None,
    );
    assert!(list_proofs(&applied).is_empty());
    let due = started + LIST_MIN_INTERVAL_MS;
    let early = tick_at(&mut h, due - 1);
    assert!(list_proofs(&early).is_empty(), "not before");
    let second = tick_at(&mut h, due);
    assert_eq!(proofs_of(&second, &g.account_id), 1, "the second list");
    h.verify();
}

/// R8-61: a verdict other than `Permit` on that proof ends the remembered ask too: nothing
/// starts 60 s after the first one's start, nor 600 s after.
#[test]
fn a_verdict_on_the_list_proof_ends_the_ask_made_meanwhile() {
    let (mut h, g) = fixture("gs-ask-verdict");
    let (proof, started) = access_changed_during_the_proof(&mut h, &g);
    let refused = h.prove_system(system_done(&proof, Outcome::Block));
    assert!(list_proofs(&refused).is_empty() && list_orders(&refused).is_empty());
    for at in [
        started + LIST_MIN_INTERVAL_MS,
        started + 10 * LIST_MIN_INTERVAL_MS,
    ] {
        assert!(list_proofs(&tick_at(&mut h, at)).is_empty(), "at {at}");
    }
    h.verify();
}

// AuthLost ends the account's list (R8-57, R8-50).

/// Where the account's list is when `AuthLost` arrives.
#[derive(Clone, Copy, Debug)]
enum ListAt {
    /// Its order is in flight.
    Order,
    /// Its proof is in flight.
    Proof,
}

/// R8-57, R8-50: `AuthLost` ends the account's list in flight, so a reconnect is listed. A list
/// of the account is in flight at generation g, its order or its proof, when `AuthLost` arrives
/// on the answer of an in-flight dispatch. The owner then reconnects through the broker
/// (`connect_google` on the `reauthentication_required` account, which ends no list since the
/// account is not `connected`, then the passing `Connected` at the new generation with the same
/// subject). The new connection's list proof leaves in the outcome's step: no list proof of any
/// account is in flight then, and the stale list no longer serves the ask. Its list is applied
/// at the new generation: the provider account is at that generation and listed at the
/// answer's time, and the record holds the second calendar the answer names. The stale list's
/// answer or the stale proof's permit, fed afterwards, changes nothing.
#[test]
fn auth_lost_ends_the_accounts_list_so_a_reconnect_is_listed() {
    for at in [ListAt::Order, ListAt::Proof] {
        let (mut h, g) = fixture(&format!("gs-auth-lost-relist-{at:?}"));
        let order = dispatched(&mut h, &g);
        let stale = match at {
            ListAt::Order => Ok(refreshed_list(&mut h, &g)),
            ListAt::Proof => {
                let (response, refreshed) =
                    h.owner("refresh_calendars", json!({"account_id": g.account_id}));
                let _ = result(&response);
                Err(list_proofs(&refreshed).remove(0))
            }
        };
        let _ = answer(&mut h, &InFlight::Dispatch(order), auth_lost(&g.account_id));
        assert_auth_lost(&h, &g.account_id);
        let old_generation = provider(&h, &g.account_id).connect_generation;

        h.advance(1_000);
        let (response, output) = h.owner("connect_google", json!({ "account_id": g.account_id }));
        let _ = result(&response);
        let connect: ConnectOrder = output
            .jobs
            .iter()
            .find_map(|j| match j {
                Job::Connect(order) => Some(order.clone()),
                _ => None,
            })
            .expect("a Connect");
        assert!(connect.generation > old_generation, "{at:?}");
        let connected = h.handle(Input::Connected(ConnectOutcome {
            account_id: connect.account_id.clone(),
            generation: connect.generation,
            result: ConnectResult::Connected {
                subject: "subject-a".to_owned(),
                email: Email::new("subject-a@example.com").expect("an address"),
                scopes: FIVE.iter().map(|s| (*s).to_owned()).collect(),
                refresh_token_ends_at_ms: Some(TOKEN_ENDS_MS),
                token_ref: format!("refresh-token-v1.{}", g.account_id),
            },
        }));
        assert!(connected.halt.is_none());
        assert_eq!(account(&h, &g.account_id)["state"], json!("connected"));
        assert_eq!(
            proofs_of(&connected, &g.account_id),
            1,
            "{at:?}: the new connection's list proof leaves at once"
        );

        let list = permit_list(&mut h, &connected, &g.account_id);
        let listed_at = i64::try_from(h.now).expect("a time fits i64");
        let second = ListedCalendarEntry {
            provider_calendar_id: "second-a@group.calendar.google.com".to_owned(),
            is_primary: false,
            ..primary_entry("subject-a")
        };
        let _ = list_answer(
            &mut h,
            list.order_id,
            &g.account_id,
            ListAnswer::Listed(vec![primary_entry("subject-a"), second]),
            None,
        );
        let row = provider(&h, &g.account_id);
        assert_eq!(row.connect_generation, connect.generation, "{at:?}");
        assert_eq!(row.calendars_listed_at_ms, Some(listed_at), "{at:?}");
        let record = account(&h, &g.account_id);
        assert_eq!(
            record["calendars"].as_array().expect("calendars").len(),
            2,
            "{at:?}: the new list is applied"
        );

        let head = h.ledger_head();
        let late = match stale {
            Ok(order) => list_answer(
                &mut h,
                order.order_id,
                &g.account_id,
                ListAnswer::Listed(vec![primary_entry("subject-a")]),
                None,
            ),
            Err(proof) => h.prove_system(system_done(&proof, Outcome::Permit)),
        };
        assert_eq!(
            h.ledger_head(),
            head,
            "{at:?}: the stale list changes nothing"
        );
        assert!(late.jobs.is_empty() && notices(&late).is_empty(), "{at:?}");
        assert_eq!(account(&h, &g.account_id), record, "{at:?}");
        h.verify();
    }
}

// The order of an answer is in flight by its id and its kind (R8-61).

/// R8-61: an answer's order is in flight when the core's orders hold its id with the answer's
/// kind. A read's answer that carries the order id of a dispatch in flight, and `AccessChanged`
/// for that dispatch's account, asks for no list: the read's handler ignores it and writes
/// nothing, and no list proof leaves at the answer, at the interval after the account's last
/// list, or later.
#[test]
fn access_changed_on_an_answer_of_another_kind_than_its_order_asks_for_nothing() {
    let (mut h, g) = fixture("gs-access-kind");
    let order = dispatched(&mut h, &g);
    let head = h.ledger_head();
    let output = h.handle(Input::ReadDone(ReadDone {
        order_id: order.order_id,
        answer: ReadAnswer::Failed(ReadFailure::Transient {
            retry_after_ms: None,
        }),
        finished_at_ms: h.now,
        account_signal: access_changed(&g.account_id),
    }));
    assert!(output.halt.is_none());
    assert_eq!(h.ledger_head(), head, "the read's handler ignores it");
    assert!(list_proofs(&output).is_empty(), "nothing at the answer");
    for at in [
        g.listed_from + LIST_MIN_INTERVAL_MS,
        g.listed_from + 10 * LIST_MIN_INTERVAL_MS,
    ] {
        let at = at.max(h.now);
        let ticked = tick_at(&mut h, at);
        assert!(list_proofs(&ticked).is_empty(), "nothing at {at}");
    }
    h.verify();
}

// `AuthLost` naming another account than its order's (R8-57).

/// R8-57: `AuthLost` is applied to the signal's account, whatever account the answer's order was
/// for. With two Google accounts, an in-flight dispatch of account A answered with `AuthLost`
/// naming account B: the answer's commit, then the `provider.auth_lost` commit of B; B is
/// `reauthentication_required`, and A stays `connected` with its token.
#[test]
fn auth_lost_naming_another_account_than_its_order_changes_that_account() {
    let mut h = google_run("gs-auth-lost-other");
    let a = listed_account(&mut h, "subject-a");
    let b = listed_account(&mut h, "subject-b");
    let order = in_flight(&mut h, &a, Kind::Dispatch);
    let head = h.ledger_head();
    let _ = answer(&mut h, &order, auth_lost(&b.account_id));
    assert_eq!(h.ledger_head(), head + 2, "two commits");
    assert_auth_lost_row(&h, head + 2);
    assert_auth_lost(&h, &b.account_id);
    assert_eq!(account(&h, &a.account_id)["state"], json!("connected"));
    let row = provider(&h, &a.account_id);
    assert_eq!(row.auth_lost, None);
    assert!(row.token_ref.is_some(), "A keeps its token");
    h.verify();
}
