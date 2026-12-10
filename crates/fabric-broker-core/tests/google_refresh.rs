//! `refresh_calendars` (phase 2 design D.9.5; rulings R8-6, R8-24 to R8-26), the narrowing of a
//! list commit (R8-35), and hostile list answers (R8-22, R8-27, R8-29).
//!
//! The broker never writes a provider account. Every Google account here is written to the
//! store by hand, in one write that holds its record, its provider account and its provider
//! calendars, so that the store's checks I22 and I23 hold. After every list answer the record's
//! calendars are checked to be exactly the provider calendars that are `listed` (R8-34).

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    AccountSignal, AccountSignalKind, AuthLostCause, ListAnswer, ListDone, ListOrder,
    ListedCalendarEntry, ProverStatus, SystemProofJob,
};
use fabric_broker_core::{
    ACCOUNT_RESERVE_BYTES, Attachments, Input, Job, MAX_CALENDARS_PER_ACCOUNT, MAX_REPROOFS,
    Output, ProviderKind,
};
use fabric_desktop_contracts::owner::{Account, ProofPurpose};
use fabric_desktop_contracts::scalar::IanaZone;
use fabric_storage::{
    ListProblem, Mutation, ProviderAccountRow, ProviderCalendarRow, StoreFault, SystemAction,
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

/// The fixed answer to `refresh_calendars` in a run without Google
/// (`frames::REFRESH_CALENDARS_MESSAGE`).
const REFRESH_WITHOUT_GOOGLE: &str = "This run of Fabric Calendar is not set up for Google, so it cannot list calendars. Nothing was changed.";
/// The fixed answer to a method or change that this build cannot run yet
/// (`frames::NOT_IN_THIS_BUILD_MESSAGE`), which `list_ended_requests` and the deletion of a
/// custom profile keep (R8-83).
const NOT_IN_THIS_BUILD: &str =
    "This build cannot do this yet; it came with contract schema version 3.";
/// The refusal of an account with no provider account.
const NOT_GOOGLE: &str = "This account is not a Google account.";
/// The refusal of an account that is not `connected`.
const NOT_CONNECTED: &str = "This account is not connected.";

/// One calendar of a hand-written Google account: its row, and its calendar in the record.
#[derive(Clone)]
struct Cal {
    calendar_id: &'static str,
    google_id: &'static str,
    name: &'static str,
    access: &'static str,
    primary: bool,
    zone: &'static str,
}

/// The fixture's three calendars: the primary one (owner), the team one (writer), the shared
/// one (reader); none selected.
fn three() -> Vec<Cal> {
    vec![
        Cal {
            calendar_id: PRIMARY,
            google_id: PRIMARY_GID,
            name: "Primary",
            access: "owner",
            primary: true,
            zone: "Europe/Berlin",
        },
        Cal {
            calendar_id: TEAM,
            google_id: TEAM_GID,
            name: "Team",
            access: "writer",
            primary: false,
            zone: "Europe/Berlin",
        },
        Cal {
            calendar_id: SHARED,
            google_id: SHARED_GID,
            name: "Shared",
            access: "reader",
            primary: false,
            zone: "America/New_York",
        },
    ]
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
    three()
        .iter()
        .map(|c| entry(c.google_id, c.name, c.access, c.primary, c.zone))
        .collect()
}

/// The fixture's entries with the team calendar renamed: a list that changes the record.
fn renamed() -> Vec<ListedCalendarEntry> {
    let mut entries = same();
    entries[1].name = label("Team, renamed");
    entries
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

/// Writes the connected Google account `account_id` with `calendars` to the stopped broker's
/// store: its record (no calendar selected), its provider account and one listed provider
/// calendar at revision 1 for each calendar, in one write. The broker never makes this write; a
/// test that calls it says so. The write sends no notice.
fn hand_google(h: &mut Harness, account_id: &str, calendars: &[Cal]) {
    let record: Vec<Value> = calendars
        .iter()
        .map(|c| {
            json!({"calendar_id": c.calendar_id, "name": c.name, "access": c.access,
                   "selected": false, "agent_drafts": false})
        })
        .collect();
    let account: Account = common::record(&json!({
        "account_id": account_id, "revision": 1, "state": "connected",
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
                listed: true,
                first_seen_ms: at,
                last_seen_ms: at,
            },
        });
    }
    h.write(mutations);
}

/// A Google run with the seeded agent and practice account, stopped, and the connected Google
/// account `GOOGLE` with the fixture's three calendars written by hand. The seed sent notices,
/// so the store's notice sequence is at least 1.
fn stopped(label: &str) -> Harness {
    let mut h = Harness::new(label, google());
    h.setup();
    let _ = h.quit();
    hand_google(&mut h, GOOGLE, &three());
    h
}

/// `stopped`, started again and subscribed, with the list the start asked for proved, ordered
/// and answered with the fixture's own calendars, so that no list is wanted or in flight.
fn idle(label: &str) -> Harness {
    let mut h = stopped(label);
    h.advance(1_000);
    let started = h.start();
    let _ = h.subscribe();
    let order = permit(&mut h, &started);
    let answered = answer(&mut h, &order, ListAnswer::Listed(same()));
    assert!(notices(&answered).is_empty(), "the fixture's own calendars");
    h
}

/// The list proofs in `output`: system jobs on `ListCalendars` that serve no request.
fn list_proofs(output: &Output) -> Vec<SystemProofJob> {
    system_jobs(output)
        .into_iter()
        .filter(|j| matches!(j.action, SystemAction::ListCalendars { .. }))
        .collect()
}

/// The list proof of `account_id` in `output`.
fn list_proof_of(output: &Output, account_id: &str) -> SystemProofJob {
    list_proofs(output)
        .into_iter()
        .find(|j| {
            matches!(&j.action, SystemAction::ListCalendars { account_id: a }
                     if a.as_str() == account_id)
        })
        .unwrap_or_else(|| panic!("no list proof of {account_id}"))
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
    permit_job(h, &jobs[0])
}

/// The list proof `job`, permitted; returns the one list order that follows.
fn permit_job(h: &mut Harness, job: &SystemProofJob) -> ListOrder {
    let answered = h.prove_system(system_done(job, Outcome::Permit));
    assert!(answered.halt.is_none());
    let orders = list_orders(&answered);
    assert_eq!(orders.len(), 1, "one list order");
    orders.into_iter().next().expect("an order")
}

/// The answer `answer` to `order`, with no account signal.
fn answer(h: &mut Harness, order: &ListOrder, answer: ListAnswer) -> Output {
    answer_with(h, order, answer, None)
}

/// The answer `answer` to `order`, carrying `signal`. Then checks R8-34.
fn answer_with(
    h: &mut Harness,
    order: &ListOrder,
    answer: ListAnswer,
    signal: Option<AccountSignalKind>,
) -> Output {
    let output = h.handle(Input::Listed(ListDone {
        order_id: order.order_id,
        account_id: order.account_id.clone(),
        answer,
        finished_at_ms: h.now,
        account_signal: signal.map(|kind| AccountSignal {
            account_id: order.account_id.clone(),
            kind,
        }),
    }));
    assert!(output.halt.is_none());
    assert_record_is_the_listed_rows(h);
    output
}

/// R8-34: `GOOGLE`'s record's calendars are exactly its provider calendars that are `listed`,
/// read with a second connection while the broker runs. Every fixture here has calendars, so an
/// empty side means the read is wrong.
fn assert_record_is_the_listed_rows(h: &Harness) {
    let connection = h.raw();
    let ids = |sql: &str| -> Vec<String> {
        let mut statement = connection.prepare(sql).expect("prepare the read");
        let mut ids: Vec<String> = statement
            .query_map([GOOGLE], |row| row.get(0))
            .expect("query the calendars")
            .collect::<Result<_, _>>()
            .expect("read the calendar ids");
        ids.sort();
        ids
    };
    let record = ids("SELECT json_extract(c.value, '$.calendar_id') \
         FROM accounts, json_each(accounts.record, '$.calendars') AS c \
         WHERE accounts.account_id = ?1");
    let listed = ids("SELECT calendar_id FROM provider_calendars \
         WHERE account_id = ?1 AND json_extract(record, '$.listed') = 1");
    assert!(!listed.is_empty(), "the fixture lists calendars");
    assert_eq!(record, listed, "the record is the listed rows (R8-34)");
}

/// `refresh_calendars` on `account_id` with the command id `command_id`; returns the response
/// and the whole output.
fn refresh(h: &mut Harness, command_id: &str, account_id: &str) -> (Value, Output) {
    h.send(
        command_id,
        "refresh_calendars",
        json!({"account_id": account_id}),
    )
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

/// Every counter of the store by name, read with a second connection.
fn counters(h: &Harness) -> Vec<(String, i64)> {
    let connection = h.raw();
    let mut statement = connection
        .prepare("SELECT name, value FROM counters ORDER BY name")
        .expect("read the counters");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query the counters")
        .collect::<Result<_, _>>()
        .expect("read the counter rows")
}

/// The revisions of `GOOGLE`'s provider account and of each of its provider calendars, read
/// with a second connection while the broker runs.
fn provider_revisions(h: &Harness) -> (i64, Vec<i64>) {
    let connection = h.raw();
    let account: i64 = connection
        .query_row(
            "SELECT revision FROM provider_accounts WHERE account_id = ?1",
            [GOOGLE],
            |row| row.get(0),
        )
        .expect("read the provider account");
    let mut statement = connection
        .prepare(
            "SELECT revision FROM provider_calendars WHERE account_id = ?1 \
             ORDER BY calendar_id",
        )
        .expect("read the provider calendars");
    let calendars = statement
        .query_map([GOOGLE], |row| row.get(0))
        .expect("query the provider calendars")
        .collect::<Result<_, _>>()
        .expect("read the provider calendar rows");
    (account, calendars)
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

/// The operation type of the ledger's last row.
fn last_operation(h: &Harness) -> String {
    h.ledger()
        .last()
        .expect("a ledger row")
        .operation_type
        .clone()
}

/// The refusal in `response`: its code and message are `code` and `message`; returns it.
fn refused_with(response: &Value, code: &str, message: &str) -> Value {
    let refusal = error(response);
    assert_eq!(refusal["code"], json!(code), "{response}");
    assert_eq!(refusal["message"], json!(message), "{response}");
    refusal
}

/// Ticks after `ms` and asserts that no list proof or list order leaves.
fn no_list_later(h: &mut Harness, ms: u64) {
    h.advance(ms);
    let later = h.tick();
    assert!(list_proofs(&later).is_empty(), "a list proof left later");
    assert!(list_orders(&later).is_empty(), "a list order left later");
}

/// The value of the counter `name`.
fn counter(h: &Harness, name: &str) -> i64 {
    counters(h)
        .into_iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no counter {name}"))
        .1
}

/// `GOOGLE`'s provider account as (revision, `calendars_listed_at_ms`), read with a second
/// connection while the broker runs.
fn listed_at(h: &Harness) -> (i64, Option<i64>) {
    h.raw()
        .query_row(
            "SELECT revision, json_extract(record, '$.calendars_listed_at_ms') \
             FROM provider_accounts WHERE account_id = ?1",
            [GOOGLE],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the provider account")
}

/// `disconnect_google` on `account_id` at its revision in the running broker's snapshot.
fn disconnect(h: &mut Harness, account_id: &str) {
    let revision = h.snapshot()["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|a| a["account_id"] == json!(account_id))
        .map(|a| a["revision"].clone())
        .expect("the account");
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": account_id, "expected_revision": revision,
               "revoke_provider_token": false}),
    );
}

/// The operation types of the ledger rows after `head`.
fn operations_after(h: &Harness, head: i64) -> Vec<String> {
    h.ledger()
        .into_iter()
        .filter(|row| row.seq > head)
        .map(|row| row.operation_type)
        .collect()
}

// Without Google.

/// R8-6, R8-26: in a practice run, in a run with no provider and in the synthetic run,
/// `refresh_calendars` is refused `unknown_method` with the fixed text and no detail. It is not
/// stored: the same command id is answered the same way again, and can then name another
/// command, which is accepted. Nothing is committed by the refusal.
#[test]
fn refresh_calendars_without_google_is_unknown_method_and_not_stored() {
    let runs = [
        ("gr-practice", isabelle()),
        ("gr-no-provider", isabelle_without_provider()),
        ("gr-nothing", no_prover()),
        ("gr-synthetic", synthetic()),
    ];
    for (name, attachments) in runs {
        let mut h = Harness::new(name, attachments);
        h.setup();
        let head = h.ledger_head();
        let (first, output) = refresh(&mut h, "command-refresh", ACCOUNT);
        let refusal = refused_with(&first, "unknown_method", REFRESH_WITHOUT_GOOGLE);
        assert!(refusal["detail"].is_null(), "{name}: {refusal}");
        assert!(notices(&output).is_empty(), "{name}");
        assert!(list_proofs(&output).is_empty(), "{name}");
        assert_eq!(h.ledger_head(), head, "{name}: nothing is committed");

        let (again, _) = refresh(&mut h, "command-refresh", ACCOUNT);
        assert_eq!(again, first, "{name}: answered the same way again");
        assert_eq!(h.ledger_head(), head, "{name}: nothing is committed");

        let (other, _) = h.send(
            "command-refresh",
            "save_group",
            json!({"expected_revision": 0, "change": {"kind": "save", "recipient_set_id": null,
                   "definition": {"name": "Team", "members": [], "domains": []}}}),
        );
        let _ = result(&other);
        h.verify();
    }
}

/// R8-83: in a run without Google, `list_ended_requests` keeps the shared text: it is refused
/// `unknown_method` with exactly that text and no detail, and is not stored (the same id is
/// answered the same way again, and nothing is committed). `refresh_calendars` in the same run
/// carries its own text, not the shared one. The deletion of a custom profile is refused
/// `unknown_method` with the shared text as well.
#[test]
fn list_ended_requests_keeps_the_shared_text_and_refresh_calendars_has_its_own() {
    let mut h = Harness::new("gr-shared-text", isabelle());
    h.setup();
    let head = h.ledger_head();
    let params = json!({"before": null, "limit": 50});
    let (first, output) = h.send("ended-1", "list_ended_requests", params.clone());
    let refusal = refused_with(&first, "unknown_method", NOT_IN_THIS_BUILD);
    assert!(refusal["detail"].is_null(), "{refusal}");
    assert!(notices(&output).is_empty());
    let (again, _) = h.send("ended-1", "list_ended_requests", params);
    assert_eq!(again, first, "answered the same way again");
    assert_eq!(h.ledger_head(), head, "nothing is committed");

    let (refreshed, _) = refresh(&mut h, "command-refresh", ACCOUNT);
    let refusal = refused_with(&refreshed, "unknown_method", REFRESH_WITHOUT_GOOGLE);
    assert_ne!(refusal["message"], json!(NOT_IN_THIS_BUILD));

    let (deleted, _) = h.send(
        "command-delete",
        "save_profile",
        json!({"expected_revision": 0,
               "change": {"kind": "delete_custom", "profile_id": "custom-assistant"}}),
    );
    let _ = refused_with(&deleted, "unknown_method", NOT_IN_THIS_BUILD);
    h.verify();
}

// Refusals with Google.

/// R8-24: with Google attached, an unknown account is `not_found`; the seeded practice account,
/// which has no provider account, is `invalid_params` at `/params/account_id`, "This account is
/// not a Google account."; a Google account that `disconnect_google` disconnected is
/// `invalid_params` at `/params/account_id`, "This account is not connected.". Each refusal is
/// stored by its own `owner.refused` row and changes no account, provider row or counter; none
/// asks for a list, in its step or later, and neither does its stored repeat. The provider
/// account is checked before the state: the practice account after `disconnect_google`, which
/// has no provider account and is not `connected`, is "This account is not a Google account.".
/// The Google account is written by hand; the broker never makes that write.
#[test]
fn each_refused_refresh_stores_its_answer_and_asks_for_no_list() {
    let mut h = idle("gr-refused");
    let revision = snapshot_account(&mut h)["revision"].clone();
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": GOOGLE, "expected_revision": revision,
               "revoke_provider_token": false}),
    );
    let _ = h.quit();
    let before = stored(&mut h);
    h.advance(1_000);
    let started = h.start();
    assert!(
        list_proofs(&started).is_empty(),
        "no connected Google account"
    );
    let _ = h.subscribe();
    let epochs = counters(&h);

    let cases = [
        (
            "command-unknown",
            "acct-unknown",
            "not_found",
            "The broker has no account with this id.",
        ),
        ("command-practice", ACCOUNT, "invalid_params", NOT_GOOGLE),
        (
            "command-disconnected",
            GOOGLE,
            "invalid_params",
            NOT_CONNECTED,
        ),
    ];
    for (command_id, account_id, code, message) in cases {
        let head = h.ledger_head();
        let (first, output) = refresh(&mut h, command_id, account_id);
        let refusal = refused_with(&first, code, message);
        if code == "invalid_params" {
            assert_eq!(refusal["detail"]["pointer"], json!("/params/account_id"));
        }
        assert!(notices(&output).is_empty(), "{command_id}");
        assert!(list_proofs(&output).is_empty(), "{command_id}");
        assert_eq!(
            h.ledger_head(),
            head + 1,
            "{command_id}: the stored refusal"
        );
        assert_eq!(last_operation(&h), "owner.refused", "{command_id}");
        no_list_later(&mut h, 1_000);

        let (again, output) = refresh(&mut h, command_id, account_id);
        assert_eq!(again, first, "{command_id}: the stored answer");
        assert!(list_proofs(&output).is_empty(), "{command_id}");
        assert_eq!(
            h.ledger_head(),
            head + 1,
            "{command_id}: the repeat writes nothing"
        );
        no_list_later(&mut h, 1_000);
    }
    assert_eq!(counters(&h), epochs, "no counter moved");

    disconnect(&mut h, ACCOUNT);
    let head = h.ledger_head();
    let (response, output) = refresh(&mut h, "command-practice-off", ACCOUNT);
    let refusal = refused_with(&response, "invalid_params", NOT_GOOGLE);
    assert_eq!(refusal["detail"]["pointer"], json!("/params/account_id"));
    assert!(list_proofs(&output).is_empty());
    assert_eq!(h.ledger_head(), head + 1, "the stored refusal");
    no_list_later(&mut h, 1_000);
    let _ = h.quit();
    assert_eq!(stored(&mut h), before, "no change is stored");
    h.verify();
}

// The accepted command.

/// R8-24, R8-25: an accepted `refresh_calendars` sends no notice; its `commit_sequence` is the
/// cursor of a `get_snapshot` taken just before it, the store's notice sequence, at least 1 (the
/// seed of the practice account and the agent sent notices before the Google account was
/// written). Its one ledger row is `owner.refresh_calendars`. The account's revision, the
/// revisions of its provider account and provider calendars and every counter are unchanged. A
/// list proof of the account leaves in the same step, since the prover is ready, and the list's
/// commit then arrives as a change of the account. The Google account is written by hand; the
/// broker never makes that write.
#[test]
fn an_accepted_refresh_sends_no_notice_and_starts_the_list() {
    let mut h = idle("gr-accepted");
    let account = snapshot_account(&mut h);
    let provider = provider_revisions(&h);
    let epochs = counters(&h);
    let cursor = h.snapshot()["cursor"].as_u64().expect("a cursor");
    assert!(cursor >= 1);
    let head = h.ledger_head();

    let (response, output) = refresh(&mut h, "command-refresh", GOOGLE);
    assert!(output.halt.is_none());
    assert_eq!(result(&response), json!({"commit_sequence": cursor}));
    assert!(notices(&output).is_empty(), "the command sends no notice");
    assert_eq!(h.ledger_head(), head + 1);
    assert_eq!(last_operation(&h), "owner.refresh_calendars");
    assert_eq!(snapshot_account(&mut h), account);
    assert_eq!(provider_revisions(&h), provider);
    assert_eq!(counters(&h), epochs);
    assert_eq!(h.snapshot()["cursor"], json!(cursor));

    let job = list_proof_of(&output, GOOGLE);
    assert!(job.serves.is_none());
    let order = permit_job(&mut h, &job);
    let listed = answer(&mut h, &order, ListAnswer::Listed(renamed()));
    let changes = notices_of(&listed, "account");
    assert_eq!(changes.len(), 1);
    assert_eq!(
        changes[0]["change"]["account"]["calendars"][1]["name"],
        json!("Team, renamed")
    );
    h.verify();
}

/// R8-20, R8-26: while a list of the account is in flight, its proof and then its order, a
/// `refresh_calendars` is answered and starts no second proof and no second order, then or
/// later. The Google account is written by hand; the broker never makes that write.
#[test]
fn a_refresh_while_a_list_is_in_flight_starts_no_second_list() {
    let mut h = stopped("gr-in-flight");
    let started = h.start();
    let _ = h.subscribe();
    let job = list_proof_of(&started, GOOGLE);

    let (response, output) = refresh(&mut h, "command-1", GOOGLE);
    let _ = result(&response);
    assert!(
        list_proofs(&output).is_empty(),
        "the proof in flight serves it"
    );
    no_list_later(&mut h, 1_000);

    let order = permit_job(&mut h, &job);
    let (response, output) = refresh(&mut h, "command-2", GOOGLE);
    let _ = result(&response);
    assert!(
        list_proofs(&output).is_empty(),
        "the order in flight serves it"
    );
    assert!(list_orders(&output).is_empty());
    no_list_later(&mut h, 1_000);

    let _ = answer(&mut h, &order, ListAnswer::Listed(same()));
    no_list_later(&mut h, 1_000);
    h.verify();
}

/// R8-16, R8-26: with the prover not ready, `refresh_calendars` is answered and the list waits;
/// it starts when the prover becomes ready. The Google account is written by hand; the broker
/// never makes that write.
#[test]
fn a_refresh_while_the_prover_starts_lists_once_it_is_ready() {
    let mut h = idle("gr-starting");
    let _ = h.handle(Input::ProverHealth(ProverStatus::Starting));
    let (response, output) = refresh(&mut h, "command-refresh", GOOGLE);
    let _ = result(&response);
    assert!(list_proofs(&output).is_empty(), "the prover is starting");
    no_list_later(&mut h, 1_000);
    let ready = h.handle(Input::ProverHealth(ProverStatus::Ready));
    let _ = list_proof_of(&ready, GOOGLE);
    assert_eq!(list_proofs(&ready).len(), 1);
    h.verify();
}

/// R8-24, D23: the same `refresh_calendars` sent twice with one command id returns the stored
/// answer byte for byte, writes nothing and asks for no second list, then or later. The Google
/// account is written by hand; the broker never makes that write.
#[test]
fn the_same_refresh_twice_returns_the_stored_answer_and_asks_for_no_second_list() {
    let mut h = idle("gr-twice");
    let line = owner_line(
        "command-refresh",
        "refresh_calendars",
        json!({"account_id": GOOGLE}),
    );
    let output = h.handle(Input::OwnerLine(line.clone()));
    let first = response_frame(&output, "command-refresh").to_line();
    let order = permit(&mut h, &output);
    let _ = answer(&mut h, &order, ListAnswer::Listed(same()));
    no_list_later(&mut h, 1_000);

    let head = h.ledger_head();
    let again = h.handle(Input::OwnerLine(line));
    assert_eq!(response_frame(&again, "command-refresh").to_line(), first);
    assert!(notices(&again).is_empty());
    assert!(list_proofs(&again).is_empty(), "a replay asks for no list");
    assert_eq!(h.ledger_head(), head, "a replay writes nothing");
    no_list_later(&mut h, 1_000);
    h.verify();
}

/// D23, as `duplicate_commands_after_restart_get_the_same_bytes` for the other stored commands:
/// a `refresh_calendars` repeated with its id after a restart gets the stored answer byte for
/// byte, writes nothing and asks for no list, in its step or later. The list the restart's start
/// asks for is proved and answered first, so that no list is in flight when the repeat arrives.
/// The Google account is written by hand; the broker never makes that write.
#[test]
fn a_refresh_repeated_after_a_restart_gets_the_stored_answer() {
    let mut h = idle("gr-restart");
    let line = owner_line(
        "command-refresh",
        "refresh_calendars",
        json!({"account_id": GOOGLE}),
    );
    let output = h.handle(Input::OwnerLine(line.clone()));
    let first = response_frame(&output, "command-refresh").to_line();

    let order = permit(&mut h, &output);
    let _ = answer(&mut h, &order, ListAnswer::Listed(same()));

    h.advance(1_000);
    let restarted = h.restart();
    let _ = h.subscribe();
    let order = permit(&mut h, &restarted);
    let _ = answer(&mut h, &order, ListAnswer::Listed(same()));
    no_list_later(&mut h, 1_000);
    let head = h.ledger_head();
    let again = h.handle(Input::OwnerLine(line));
    assert!(again.halt.is_none());
    assert_eq!(response_frame(&again, "command-refresh").to_line(), first);
    assert!(list_proofs(&again).is_empty(), "a repeat asks for no list");
    assert_eq!(
        h.ledger_head(),
        head,
        "a repeat after a restart writes nothing"
    );
    no_list_later(&mut h, 1_000);
    h.verify();
}

/// R8-25: a store where no notice was ever sent (a fresh store with no seed, and the Google
/// account written by hand, which sends no notice; the broker never makes that write): the
/// snapshot's cursor is 0, and an accepted `refresh_calendars` halts the broker with the
/// invariant fault, since a command's commit follows a notice.
#[test]
fn a_refresh_on_a_store_with_no_notice_is_an_invariant_fault() {
    let mut h = Harness::new("gr-no-notice", google());
    let _ = h.quit();
    hand_google(&mut h, GOOGLE, &three());
    let _ = h.start();
    assert_eq!(h.snapshot()["cursor"], json!(0), "no notice was ever sent");
    let (_, output) = h.owner("refresh_calendars", json!({"account_id": GOOGLE}));
    assert_eq!(
        output.halt,
        Some(StoreFault::Invariant {
            what: "a command's commit follows a notice"
        })
    );
}

// The narrowing of a list commit (R8-35).

/// The fixture of R8-35: the stopped Google run started again, its start's list answered with
/// the fixture's calendars, the agent connected, the primary and team calendars selected, a
/// request on the primary calendar approved for one request with its fresh proof in flight, and
/// a `refresh_calendars` whose list proof was permitted. Returns the harness, the request, its
/// grant, its fresh proof and the list order in flight.
fn approved_with_a_list_in_flight(
    label: &str,
) -> (
    Harness,
    String,
    String,
    fabric_broker_core::ports::ProofJob,
    ListOrder,
) {
    let mut h = idle(label);
    let _ = h.connect(1, AGENT);
    let revision = snapshot_account(&mut h)["revision"].clone();
    let _ = h.ok(
        "select_calendars",
        json!({"account_id": GOOGLE, "expected_revision": revision,
               "selected": [PRIMARY, TEAM], "agent_drafts": null}),
    );
    let (request_id, grant, fresh) = h.approved_on(1, "call-a", GOOGLE, PRIMARY, "one_request");
    let (_, output) = refresh(&mut h, "command-refresh", GOOGLE);
    let order = permit(&mut h, &output);
    (h, request_id, grant, fresh, order)
}

/// R8-35: a list that changes the record changes the fence. With request A approved and its
/// fresh proof in flight, a list whose answer renames a calendar changes the record and raises
/// the revocation epoch, and A's fresh Permit, proved under the fence before it, is then not
/// accepted: no dispatch, a new fresh proof instead. An authorization already queued is not
/// held here: the pump hands it off in the step of the permit that issued it. The Google
/// account is written by hand; the broker never makes that write.
#[test]
fn a_list_that_changes_the_record_changes_the_fence_of_a_proof_in_flight() {
    let (mut h, request_id, grant, fresh, order) = approved_with_a_list_in_flight("gr-narrows");
    let revocation = counter(&h, "revocation_epoch");
    let pause = counter(&h, "pause_epoch");
    let listed = answer(&mut h, &order, ListAnswer::Listed(renamed()));
    assert_eq!(
        notices_of(&listed, "account").len(),
        1,
        "the record changed"
    );
    assert_eq!(
        counter(&h, "revocation_epoch"),
        revocation + 1,
        "a rename ends no grant, so the epoch rises once"
    );
    assert_eq!(counter(&h, "pause_epoch"), pause);

    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(dispatches(&output).is_empty(), "the fence changed");
    let _ = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(h.state(&request_id), "proving_fresh_permit");
    h.verify();
}

/// R8-35, the other half: a list that changes nothing raises no counter, so the fence of A's
/// fresh proof in flight holds, and its Permit is accepted and dispatched. R8-20: the list order
/// leaves first and the dispatch order next, and the dispatch order's id is the list order's
/// plus one, since both are numbered from one counter. The Google account is written by hand;
/// the broker never makes that write.
#[test]
fn a_list_that_changes_nothing_leaves_the_fence_of_a_proof_in_flight() {
    let (mut h, request_id, grant, fresh, order) = approved_with_a_list_in_flight("gr-keeps");
    let epochs = counters(&h);
    let (revision, at) = listed_at(&h);
    h.advance(1_000);
    let listed = answer(&mut h, &order, ListAnswer::Listed(same()));
    assert!(notices(&listed).is_empty(), "the record is unchanged");
    assert_eq!(counters(&h), epochs, "no counter moved");
    let (now_revision, now_at) = listed_at(&h);
    assert_eq!(now_revision, revision + 1, "the list commit ran");
    assert_ne!(now_at, at, "the list time moved");
    assert!(now_at.is_some());

    let dispatched = h.dispatch(&fresh, &[&grant]);
    assert_eq!(
        dispatched.order_id,
        order.order_id + 1,
        "one counter numbers both orders"
    );
    assert_eq!(dispatched.request_id.as_str(), request_id);
    assert_eq!(h.state(&request_id), "dispatching");
    h.verify();
}

// Hostile answers.

/// R8-22, R8-57: a list's answer that carries an account signal is applied as a list first (the
/// provider account, never listed in the fixture, is listed at the commit's time and its
/// revision rises by one), and asks for no further list, then or later. `AccessChanged` on a
/// list's own answer changes nothing else (R8-22): the account stays `connected` and its
/// provider account records no lost authorization.
///
/// R8-57 changed the two `AuthLost` cases. Before, the signal was not read, and they asserted
/// what `AccessChanged` asserts: provider account revision 2, no notice, the account
/// `connected`, no cause recorded. Now the signal is applied in its own commit after the list's:
/// provider account revision 3, the notice `account` only (the hand-written provider account
/// names no token's end, so the owner's entry does not change), the account
/// `reauthentication_required`, the cause recorded and no token's name.
/// The Google account is written by hand; the broker never makes that write.
#[test]
fn a_list_answer_with_an_account_signal_is_applied_as_a_list_first_and_asks_for_no_list() {
    let signals = [
        (
            AccountSignalKind::AuthLost(AuthLostCause::GrantEnded),
            Some(AuthLostCause::GrantEnded),
        ),
        (
            AccountSignalKind::AuthLost(AuthLostCause::ClientRejected),
            Some(AuthLostCause::ClientRejected),
        ),
        (AccountSignalKind::AccessChanged, None),
    ];
    for (signal, lost) in signals {
        let mut h = stopped("gr-signal");
        h.advance(1_000);
        let started = h.start();
        let _ = h.subscribe();
        let order = permit(&mut h, &started);
        assert_eq!(listed_at(&h), (1, None), "never listed");
        let answered_at = i64::try_from(h.now).expect("a time fits i64");
        let output = answer_with(&mut h, &order, ListAnswer::Listed(same()), Some(signal));
        let revision = if lost.is_some() { 3 } else { 2 };
        assert_eq!(
            listed_at(&h),
            (revision, Some(answered_at)),
            "the answer was applied as a list"
        );
        if lost.is_some() {
            let kinds: Vec<String> = notices(&output)
                .iter()
                .map(|n| n["change"]["kind"].as_str().expect("a kind").to_owned())
                .collect();
            // The hand-written provider account names no token's end, so the owner's entry
            // does not change and only the account's notice is sent.
            assert_eq!(kinds, ["account"]);
        } else {
            assert!(notices(&output).is_empty());
        }
        assert!(list_proofs(&output).is_empty());
        no_list_later(&mut h, 1_000);
        no_list_later(&mut h, 600_000);
        let _ = h.quit();
        let (account, provider, _) = stored(&mut h);
        let state = if lost.is_some() {
            "reauthentication_required"
        } else {
            "connected"
        };
        assert_eq!(serde_json::to_value(account.state).unwrap(), json!(state));
        assert_eq!(provider.auth_lost, lost);
        assert_eq!(provider.token_ref.is_none(), lost.is_some());
        assert_eq!(provider.last_list_problem, None);
        assert_eq!(provider.connect_generation, 1);
        h.verify();
    }
}

/// R8-27 and the owner's note on long names: a list of exactly `MAX_CALENDARS_PER_ACCOUNT`
/// entries whose names are 200 characters of three bytes each fails as a whole, `too_large`,
/// and changes no record or row. The Google account is written by hand; the broker never makes
/// that write.
#[test]
fn a_list_of_250_long_names_of_three_byte_characters_is_too_large() {
    let mut h = stopped("gr-250-long");
    let long = "語".repeat(200);
    assert_eq!(long.len(), 600);
    let mut entries = same();
    let mut n = 0;
    while entries.len() < MAX_CALENDARS_PER_ACCOUNT {
        entries.push(entry(
            &format!("long-{n}@group.calendar.google.com"),
            &long,
            "reader",
            false,
            "Europe/Berlin",
        ));
        n += 1;
    }
    for e in &mut entries {
        e.name = label(&long);
    }
    assert_eq!(entries.len(), 250);
    assert!(250 * long.len() > ACCOUNT_RESERVE_BYTES);
    let before = stored(&mut h);
    h.advance(1_000);
    let started = h.start();
    let _ = h.subscribe();
    let order = permit(&mut h, &started);
    let output = answer(&mut h, &order, ListAnswer::Listed(entries));
    assert_eq!(notices_of(&output, "provider_account").len(), 1);
    assert!(notices_of(&output, "account").is_empty());
    let _ = h.quit();
    let (account, provider, rows) = stored(&mut h);
    assert_eq!(provider.last_list_problem, Some(ListProblem::TooLarge));
    assert_eq!(account, before.0);
    assert_eq!(rows, before.2);
    h.verify();
}

/// R8-29 and the store's unique index, which is per account: a list of `GOOGLE` whose entry
/// names a Google id that a row of another account holds is accepted and makes `GOOGLE` its own
/// row, with its own calendar id; the other account's row is unchanged. Both Google accounts
/// are written by hand; the broker never makes that write.
#[test]
fn a_google_id_another_account_holds_makes_its_own_row() {
    let shared_gid = "both@group.calendar.google.com";
    let mut h = stopped("gr-other-account");
    hand_google(
        &mut h,
        "acct-g2",
        &[Cal {
            calendar_id: "cal-g2-both",
            google_id: shared_gid,
            name: "Both",
            access: "owner",
            primary: true,
            zone: "Europe/Berlin",
        }],
    );
    let other_before = h.read(|r| r.provider_calendars(&id("acct-g2")));
    h.advance(1_000);
    let started = h.start();
    let _ = h.subscribe();
    let order = permit_job(&mut h, &list_proof_of(&started, GOOGLE));
    let mut entries = same();
    entries.push(entry(shared_gid, "Both", "reader", false, "Europe/Berlin"));
    let output = answer(&mut h, &order, ListAnswer::Listed(entries));
    assert!(output.halt.is_none());
    assert_eq!(notices_of(&output, "account").len(), 1);
    let _ = h.quit();
    let (account, provider, rows) = stored(&mut h);
    assert_eq!(provider.last_list_problem, None);
    let row = rows
        .iter()
        .find(|r| r.provider_calendar_id == shared_gid)
        .expect("GOOGLE's own row");
    assert_ne!(row.calendar_id.as_str(), "cal-g2-both");
    assert!(row.listed);
    assert_eq!(account.calendars.len(), 4);
    assert_eq!(
        account.calendars[3].calendar_id, row.calendar_id,
        "the new calendar is in the record"
    );
    assert_eq!(
        h.read(|r| r.provider_calendars(&id("acct-g2"))),
        other_before
    );
    h.verify();
}

// Runs where a refresh lists nothing.

/// R8-16: in a Google run whose prover is not Isabelle (the synthetic prover, or none),
/// `refresh_calendars` is answered and stored, sends no notice, and no list proof leaves in its
/// step or later; no list problem is set. The Google account is written by hand; the broker
/// never makes that write.
#[test]
fn a_refresh_in_a_run_without_an_isabelle_prover_lists_nothing() {
    let runs = [
        (
            "gr-synthetic-google",
            Attachments {
                provider: Some(ProviderKind::Google),
                ..synthetic()
            },
        ),
        (
            "gr-no-prover-google",
            Attachments {
                provider: Some(ProviderKind::Google),
                ..no_prover()
            },
        ),
    ];
    for (name, attachments) in runs {
        let mut h = Harness::new(name, attachments);
        h.setup();
        let _ = h.quit();
        hand_google(&mut h, GOOGLE, &three());
        let started = h.start();
        assert!(list_proofs(&started).is_empty(), "{name}");
        let _ = h.subscribe();
        let head = h.ledger_head();
        let (response, output) = refresh(&mut h, "command-refresh", GOOGLE);
        let _ = result(&response);
        assert!(notices(&output).is_empty(), "{name}");
        assert!(list_proofs(&output).is_empty(), "{name}");
        assert_eq!(h.ledger_head(), head + 1, "{name}: the stored answer");
        assert_eq!(last_operation(&h), "owner.refresh_calendars", "{name}");
        no_list_later(&mut h, 1_000);
        no_list_later(&mut h, 600_000);
        let _ = h.quit();
        assert_eq!(stored(&mut h).1.last_list_problem, None, "{name}");
        h.verify();
    }
}

/// R8-16: a refresh while the prover starts, then `disconnect_google` before the prover is
/// ready: once it is ready the account is no longer a connected Google account, so it leaves
/// the wanted set; no list proof leaves, then or later, and nothing is written for the list.
/// The disconnect itself puts the provider account (R8-43); the list changes nothing after it.
/// The Google account is written by hand; the broker never makes that write.
#[test]
fn a_refresh_of_an_account_disconnected_before_the_prover_is_ready_lists_nothing() {
    let mut h = stopped("gr-disconnect-starting");
    h.attachments = Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle_starting()
    };
    h.advance(1_000);
    let started = h.start();
    assert!(list_proofs(&started).is_empty(), "the prover is starting");
    let _ = h.subscribe();
    let (response, output) = refresh(&mut h, "command-refresh", GOOGLE);
    let _ = result(&response);
    assert!(list_proofs(&output).is_empty());
    disconnect(&mut h, GOOGLE);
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
    let ready = h.handle(Input::ProverHealth(ProverStatus::Ready));
    assert!(list_proofs(&ready).is_empty(), "no list proof once ready");
    no_list_later(&mut h, 1_000);
    let written = operations_after(&h, head);
    assert!(
        written
            .iter()
            .all(|op| op != "system.proof" && op != "provider.calendars"),
        "{written:?}"
    );
    let _ = h.quit();
    let (_, provider, _) = stored(&mut h);
    assert_eq!(
        provider, disconnected,
        "the provider account is as the disconnect left it"
    );
    assert_eq!(provider.last_list_problem, None);
    h.verify();
}

/// Answers the list proof `job` with no report until its new starts are used up:
/// `MAX_REPROOFS` new proofs follow, then none at once, nor a second later (R8-49: the list then
/// waits `LIST_MIN_INTERVAL_MS`).
fn use_up_reproofs(h: &mut Harness, mut job: SystemProofJob) {
    for round in 0..=MAX_REPROOFS {
        let answered = h.prove_system(system_no_report(&job));
        assert!(list_orders(&answered).is_empty(), "round {round}");
        let again = list_proofs(&answered);
        if round < MAX_REPROOFS {
            assert_eq!(again.len(), 1, "round {round}: a new proof");
            job = again.into_iter().next().expect("a proof");
        } else {
            assert!(again.is_empty(), "no new proof at once");
        }
    }
    no_list_later(h, 1_000);
}

/// R8-18, R8-22, R8-49: after a list's proof was started again `MAX_REPROOFS` times and the list
/// waits its interval (R8-49 replaced the drop), a new `refresh_calendars` starts a list at once
/// (only asks from `AccessChanged` wait, R8-22), and that list again has the full count of
/// re-proofs: a new ask starts with a fresh count. The Google account is written by hand; the
/// broker never makes that write.
#[test]
fn a_refresh_after_the_reproofs_are_used_up_starts_at_once_with_a_fresh_reproof_count() {
    let mut h = idle("gr-fresh-count");
    let (response, output) = refresh(&mut h, "command-1", GOOGLE);
    let _ = result(&response);
    use_up_reproofs(&mut h, list_proof_of(&output, GOOGLE));

    let (response, output) = refresh(&mut h, "command-2", GOOGLE);
    let _ = result(&response);
    use_up_reproofs(&mut h, list_proof_of(&output, GOOGLE));
    h.verify();
}

/// R8-6: without Google the method is answered before the stored commands are looked at. A
/// command id whose `refresh_calendars` answer a Google run stored is answered `unknown_method`
/// with the fixed text by a later practice run on the same store; nothing is written, and the
/// stored row stays: the same id with another method is still `command_reused`. The Google
/// account is written by hand; the broker never makes that write.
#[test]
fn a_stored_refresh_is_unknown_method_in_a_later_run_without_google() {
    let mut h = idle("gr-later-practice");
    let (stored_answer, _) = refresh(&mut h, "command-refresh", GOOGLE);
    let _ = result(&stored_answer);
    let _ = h.quit();

    h.attachments = isabelle();
    h.advance(1_000);
    let _ = h.start();
    let head = h.ledger_head();
    let (response, output) = refresh(&mut h, "command-refresh", GOOGLE);
    let refusal = refused_with(&response, "unknown_method", REFRESH_WITHOUT_GOOGLE);
    assert!(refusal["detail"].is_null(), "{refusal}");
    assert!(notices(&output).is_empty());
    assert_eq!(h.ledger_head(), head, "nothing is written");

    let (other, _) = h.send(
        "command-refresh",
        "save_group",
        json!({"expected_revision": 0, "change": {"kind": "save", "recipient_set_id": null,
               "definition": {"name": "Team", "members": [], "domains": []}}}),
    );
    assert_eq!(
        error(&other)["code"],
        json!("command_reused"),
        "the row stays"
    );
    h.verify();
}
