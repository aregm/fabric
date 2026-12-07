//! Which calendars agents may use, and the warning calendars (phase 2 design D.9.3, DD10;
//! rulings R5-70 and R5-71): `select_calendars` with its checks, the grants it ends, the
//! approvals it makes stale and the one epoch it raises, and `save_preferences`, which raises the
//! revocation epoch when the set of warning calendars changes.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::Output;
use fabric_desktop_contracts::owner::ProofPurpose;
use serde_json::{Value, json};

/// A second selected calendar of the account.
const SECOND: &str = "cal-second";
/// A selected calendar the account changes without its private details.
const SHARED: &str = "cal-shared";
/// A calendar the account reads only, not selected.
const READ_ONLY: &str = "cal-read-only";

/// The account of these tests: `CALENDAR`, `SECOND` and `DRAFTS` owned and selected, `DRAFTS`
/// its Agent Drafts calendar, `SHARED` selected and writable without private details, and
/// `READ_ONLY` not selected.
fn calendars_account() -> fabric_desktop_contracts::owner::Account {
    let calendar = |calendar_id: &str, access: &str, selected: bool, agent_drafts: bool| {
        json!({"calendar_id": calendar_id, "name": "Calendar", "access": access,
               "selected": selected, "agent_drafts": agent_drafts})
    };
    record(&json!({
        "account_id": ACCOUNT,
        "revision": 1,
        "state": "connected",
        "email": "owner@example.com",
        "calendars": [
            calendar(CALENDAR, "owner", true, false),
            calendar(SECOND, "owner", true, false),
            calendar(DRAFTS, "owner", true, true),
            calendar(SHARED, "writer_without_private_access", true, false),
            calendar(READ_ONLY, "reader", false, false),
        ]
    }))
}

/// A harness with `AGENT` connected on connection 1 and the account of these tests.
fn harness(label: &str) -> Harness {
    let mut h = Harness::new(label, isabelle());
    let _ = h.seed(&[AGENT], vec![calendars_account()]);
    let _ = h.connect(1, AGENT);
    h
}

/// The account `account_id` in the snapshot.
fn account_of(h: &mut Harness, account_id: &str) -> Value {
    h.snapshot()["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|a| a["account_id"] == json!(account_id))
        .cloned()
        .unwrap_or_else(|| panic!("no account {account_id}"))
}

/// The params of `select_calendars` on `account_id` at `revision`.
fn params_at(account_id: &str, revision: u64, selected: &[&str], drafts: Option<&str>) -> Value {
    json!({"account_id": account_id, "expected_revision": revision, "selected": selected,
           "agent_drafts": drafts})
}

/// `select_calendars` on `ACCOUNT` at its current revision.
fn select(h: &mut Harness, selected: &[&str], drafts: Option<&str>) -> (Value, Output) {
    let revision = account_of(h, ACCOUNT)["revision"]
        .as_u64()
        .expect("a revision");
    h.owner(
        "select_calendars",
        params_at(ACCOUNT, revision, selected, drafts),
    )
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

/// The kinds of the notices in `output`, in order.
fn kinds(output: &Output) -> Vec<String> {
    notices(output)
        .iter()
        .map(|n| n["change"]["kind"].as_str().expect("a kind").to_owned())
        .collect()
}

/// The one ledger row after `head`: it is `owner.select_calendars` with no correlation; returns
/// its operations.
fn select_operations(h: &Harness, head: i64) -> Vec<String> {
    let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].operation_type, "owner.select_calendars");
    assert_eq!(rows[0].correlation_id, None);
    h.operations(rows[0].seq)
}

/// The `selected` and `agent_drafts` of each calendar of an account record, in its order.
fn selection(account: &Value) -> Vec<(String, bool, bool)> {
    account["calendars"]
        .as_array()
        .expect("calendars")
        .iter()
        .map(|c| {
            (
                c["calendar_id"].as_str().expect("an id").to_owned(),
                c["selected"].as_bool().expect("selected"),
                c["agent_drafts"].as_bool().expect("agent_drafts"),
            )
        })
        .collect()
}

/// A read of `calendars` asked to the owner: it waits in `pending_approval`.
fn pending_read(h: &mut Harness, call_id: &str, calendars: &[&str]) -> String {
    let (reply, output) = h.call(
        1,
        call_id,
        "fabric_calendar_read",
        json!({"account_id": ACCOUNT, "calendar_ids": calendars,
               "window": {"start": "2026-11-27T06:00:00.000Z", "end": "2026-11-28T06:00:00.000Z"},
               "fields": ["time", "title"], "task": "See what is on Friday."}),
    );
    let request_id = request_id_of(&reply);
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&request_id), "pending_approval");
    request_id
}

/// D.9.3 and R5-70: taking `CALENDAR` out ends the live grant that names it
/// `authority_reduced`, makes the approval waiting on it stale and leaves the one on another
/// calendar waiting. The grant's end raises the revocation epoch, and the command adds no raise
/// of its own. The account's revision rises by one, its notice is the last and is the result's
/// `commit_sequence`.
#[test]
fn select_calendars_ends_grants_stales_cards_and_raises_the_epoch_once() {
    let mut h = harness("select-untick");
    let (_, grant, _) = h.approved_on(1, "call-1", ACCOUNT, CALENDAR, "one_request");
    let (_, kept, _) = h.approved_on(1, "call-2", ACCOUNT, DRAFTS, "until_revoked");
    let stale = h.pending_on(1, "call-3", ACCOUNT, CALENDAR);
    let waiting = h.pending_on(1, "call-4", ACCOUNT, SECOND);
    let _ = h.subscribe();
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();

    let (response, output) = select(&mut h, &[SECOND, DRAFTS, SHARED], Some(DRAFTS));
    let answer = result(&response);

    assert_eq!(
        select_operations(&h, head),
        [
            "grant_ended",
            "counter_raised",
            "request_moved",
            "account_put",
            "command_answered"
        ]
    );
    assert_eq!(kinds(&output), ["grant", "request", "account"]);
    let sent = notices(&output);
    assert_eq!(sent[0]["change"]["grant"]["grant_id"], json!(grant));
    assert_eq!(
        sent[0]["change"]["grant"]["ended"]["reason"],
        json!("authority_reduced")
    );
    assert_eq!(sent[1]["change"]["request"]["request_id"], json!(stale));
    assert_eq!(
        sent[1]["change"]["request"]["status"]["state"],
        json!("stale")
    );
    assert_eq!(answer["commit_sequence"], sent[2]["sequence"]);
    assert_eq!(sent[2]["change"]["account"], answer["account"]);
    assert_eq!(answer["account"]["revision"], json!(2));
    assert_eq!(answer["account"]["state"], json!("connected"));
    assert_eq!(
        selection(&answer["account"]),
        [
            (CALENDAR.to_owned(), false, false),
            (SECOND.to_owned(), true, false),
            (DRAFTS.to_owned(), true, true),
            (SHARED.to_owned(), true, false),
            (READ_ONLY.to_owned(), false, false),
        ]
    );
    assert_eq!(revocation_epoch(&h), epoch + 1);
    assert_eq!(h.live_grants(), [kept]);
    assert_eq!(h.state(&stale), "stale");
    assert_eq!(h.state(&waiting), "pending_approval");
    assert_eq!(account_of(&mut h, ACCOUNT), answer["account"]);

    // A later proposal on the calendar taken out is refused before any proof.
    let (reply, _) = h.call(
        1,
        "call-5",
        CREATE,
        create_params(ACCOUNT, CALENDAR, "Later"),
    );
    let request_id = request_id_of(&reply);
    assert_eq!(h.state(&request_id), "terminal_failure");
    h.verify();
}

/// R5-70: two grants end, so the epoch rises by the two ends alone.
#[test]
fn select_calendars_raises_the_epoch_by_the_grant_ends_alone_when_one_ended() {
    let mut h = harness("select-two-ends");
    let (_, first, _) = h.approved_on(1, "call-1", ACCOUNT, CALENDAR, "one_request");
    let (_, second, _) = h.approved_on(1, "call-2", ACCOUNT, SECOND, "one_request");
    let _ = h.subscribe();
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();

    let (response, output) = select(&mut h, &[DRAFTS], Some(DRAFTS));
    let _ = result(&response);
    assert_eq!(
        select_operations(&h, head),
        [
            "grant_ended",
            "counter_raised",
            "grant_ended",
            "counter_raised",
            "account_put",
            "command_answered"
        ]
    );
    assert_eq!(kinds(&output), ["grant", "grant", "account"]);
    assert_eq!(revocation_epoch(&h), epoch + 2);
    let live = h.live_grants();
    assert!(
        !live.contains(&first) && !live.contains(&second),
        "{live:?}"
    );
    h.verify();
}

/// D.9.3: naming another Agent Drafts calendar makes stale the approvals that wait on the two
/// calendars whose flag changed, ends no grant (not even one on the old Agent Drafts calendar)
/// and raises the revocation epoch exactly once.
#[test]
fn a_changed_agent_drafts_stales_its_approvals_and_ends_no_grant() {
    let mut h = harness("select-drafts");
    let (_, grant, _) = h.approved_on(1, "call-1", ACCOUNT, DRAFTS, "until_revoked");
    let on_drafts = h.pending_on(1, "call-2", ACCOUNT, DRAFTS);
    let on_second = h.pending_on(1, "call-3", ACCOUNT, SECOND);
    let waiting = h.pending_on(1, "call-4", ACCOUNT, CALENDAR);
    let _ = h.subscribe();
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();

    let (response, output) = select(&mut h, &[CALENDAR, SECOND, DRAFTS, SHARED], Some(SECOND));
    let answer = result(&response);
    assert_eq!(
        select_operations(&h, head),
        [
            "request_moved",
            "request_moved",
            "counter_raised",
            "account_put",
            "command_answered"
        ]
    );
    assert_eq!(kinds(&output), ["request", "request", "account"]);
    assert_eq!(answer["commit_sequence"], notices(&output)[2]["sequence"]);
    assert_eq!(revocation_epoch(&h), epoch + 1);
    assert_eq!(h.live_grants(), [grant]);
    assert_eq!(h.state(&on_drafts), "stale");
    assert_eq!(h.state(&on_second), "stale");
    assert_eq!(h.state(&waiting), "pending_approval");
    assert_eq!(
        selection(&answer["account"]),
        [
            (CALENDAR.to_owned(), true, false),
            (SECOND.to_owned(), true, true),
            (DRAFTS.to_owned(), true, false),
            (SHARED.to_owned(), true, false),
            (READ_ONLY.to_owned(), false, false),
        ]
    );
    h.verify();
}

/// R5-70: a request on a calendar both taken out and no longer Agent Drafts, and a read of two
/// calendars taken out, each go stale once. Nothing ended, so the command raises the epoch
/// once.
#[test]
fn each_pending_approval_goes_stale_once() {
    let mut h = harness("select-once");
    let on_drafts = h.pending_on(1, "call-1", ACCOUNT, DRAFTS);
    // The store lists open requests by received time, then by id: a later receipt fixes the
    // order of the two moves.
    h.advance(1);
    let read = pending_read(&mut h, "call-2", &[CALENDAR, SECOND]);
    let _ = h.subscribe();
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();

    let (response, output) = select(&mut h, &[SHARED], None);
    let _ = result(&response);
    assert_eq!(
        select_operations(&h, head),
        [
            "request_moved",
            "request_moved",
            "counter_raised",
            "account_put",
            "command_answered"
        ]
    );
    let moved: Vec<Value> = notices_of(&output, "request")
        .iter()
        .map(|n| n["change"]["request"]["request_id"].clone())
        .collect();
    assert_eq!(moved, [json!(on_drafts), json!(read)]);
    assert_eq!(h.state(&on_drafts), "stale");
    assert_eq!(h.state(&read), "stale");
    assert_eq!(revocation_epoch(&h), epoch + 1);
    h.verify();
}

/// R5-86: a newly ticked calendar alone is a change: nothing is taken out and Agent Drafts
/// stays, so no grant ends and no approval goes stale, and the command raises the revocation
/// epoch once.
#[test]
fn a_newly_ticked_calendar_alone_raises_the_epoch_once() {
    let mut h = harness("select-tick");
    let (_, grant, _) = h.approved_on(1, "call-1", ACCOUNT, CALENDAR, "one_request");
    let waiting = h.pending_on(1, "call-2", ACCOUNT, SECOND);
    let live = h.live_grants();
    assert!(live.contains(&grant), "{live:?}");
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();

    let (response, _) = select(
        &mut h,
        &[CALENDAR, SECOND, DRAFTS, SHARED, READ_ONLY],
        Some(DRAFTS),
    );
    let answer = result(&response);
    assert_eq!(
        select_operations(&h, head),
        ["counter_raised", "account_put", "command_answered"]
    );
    assert_eq!(revocation_epoch(&h), epoch + 1);
    assert_eq!(
        selection(&answer["account"]),
        [
            (CALENDAR.to_owned(), true, false),
            (SECOND.to_owned(), true, false),
            (DRAFTS.to_owned(), true, true),
            (SHARED.to_owned(), true, false),
            (READ_ONLY.to_owned(), true, false),
        ]
    );
    assert_eq!(h.state(&waiting), "pending_approval");
    assert_eq!(h.live_grants(), live);
    h.verify();
}

/// R5-70: the same selection again changes nothing a proof reads: no epoch, no move, and the
/// account's revision still rises by one with its notice.
#[test]
fn an_unchanged_selection_raises_nothing_but_the_revision() {
    let mut h = harness("select-same");
    let (_, grant, _) = h.approved_on(1, "call-1", ACCOUNT, CALENDAR, "one_request");
    let waiting = h.pending_on(1, "call-2", ACCOUNT, DRAFTS);
    let _ = h.subscribe();
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();

    let (response, output) = select(&mut h, &[CALENDAR, SECOND, DRAFTS, SHARED], Some(DRAFTS));
    let answer = result(&response);
    assert_eq!(
        select_operations(&h, head),
        ["account_put", "command_answered"]
    );
    assert_eq!(kinds(&output), ["account"]);
    assert_eq!(answer["commit_sequence"], notices(&output)[0]["sequence"]);
    assert_eq!(answer["account"]["revision"], json!(2));
    assert_eq!(
        selection(&answer["account"]),
        selection(&json!(calendars_account()))
    );
    assert_eq!(revocation_epoch(&h), epoch);
    assert_eq!(h.live_grants(), [grant]);
    assert_eq!(h.state(&waiting), "pending_approval");

    // The same command again gets the stored answer and writes nothing.
    let params = params_at(ACCOUNT, 2, &[CALENDAR], None);
    let (first, _) = h.send("select-1", "select_calendars", params.clone());
    let head = h.ledger_head();
    let (again, output) = h.send("select-1", "select_calendars", params);
    assert_eq!(again, first);
    assert!(notices(&output).is_empty());
    assert_eq!(h.ledger_head(), head);
    h.verify();
}

/// R5-70: the checks in their order, each with its answer, and nothing written by a refusal
/// but its stored answer. The command is allowed in any state of the account.
#[test]
fn the_checks_of_select_calendars_come_in_their_order() {
    let mut h = harness("select-checks");
    let epoch = revocation_epoch(&h);

    // 1. No such account comes before every other check.
    let refusal = h.refused(
        "select_calendars",
        params_at("acct-unknown", 7, &["cal-unknown"], Some(READ_ONLY)),
    );
    assert_eq!(refusal["code"], json!("not_found"));
    assert_eq!(refusal["detail"], Value::Null);

    // 2. Another revision comes before the calendars.
    let refusal = h.refused(
        "select_calendars",
        params_at(ACCOUNT, 7, &["cal-unknown"], Some(READ_ONLY)),
    );
    assert_eq!(refusal["code"], json!("conflict"));
    assert_eq!(refusal["detail"]["current_revision"], json!(1));

    // 3. A selected calendar or the Agent Drafts calendar the record does not hold, before
    // the check of Agent Drafts.
    for (selected, drafts) in [
        (vec![CALENDAR, "cal-unknown"], Some(READ_ONLY)),
        (vec![CALENDAR], Some("cal-unknown")),
    ] {
        let refusal = h.refused("select_calendars", params_at(ACCOUNT, 1, &selected, drafts));
        assert_eq!(
            refusal["code"],
            json!("not_found"),
            "{selected:?} {drafts:?}"
        );
        assert_eq!(refusal["detail"], Value::Null);
        assert_eq!(
            refusal["message"],
            json!("The broker has no calendar with this id."),
            "{selected:?} {drafts:?}"
        );
    }

    // 4. Agent Drafts not selected, or not owned or written.
    for (selected, drafts) in [
        (vec![CALENDAR], DRAFTS),
        (vec![CALENDAR, READ_ONLY], READ_ONLY),
        (vec![CALENDAR, SHARED], SHARED),
    ] {
        let refusal = h.refused(
            "select_calendars",
            params_at(ACCOUNT, 1, &selected, Some(drafts)),
        );
        assert_eq!(refusal["code"], json!("invalid_params"), "{drafts}");
        assert_eq!(
            refusal["detail"]["pointer"],
            json!("/params/agent_drafts"),
            "{drafts}"
        );
        assert_eq!(
            refusal["message"],
            json!(
                "The Agent Drafts calendar must be selected, and the account must own it or \
                 write to it."
            ),
            "{drafts}"
        );
    }
    let account = account_of(&mut h, ACCOUNT);
    assert_eq!(account["revision"], json!(1));
    assert_eq!(selection(&account), selection(&json!(calendars_account())));
    assert_eq!(revocation_epoch(&h), epoch);

    // A writer may hold Agent Drafts, and a disconnected account may change its selection.
    let mut writer = serde_json::to_value(calendars_account()).expect("an account");
    writer["account_id"] = json!("acct-2");
    writer["state"] = json!("disconnected");
    writer["calendars"][0]["access"] = json!("writer");
    let _ = h.seed(&[], vec![record(&writer)]);
    let answer = h.ok(
        "select_calendars",
        params_at("acct-2", 1, &[CALENDAR], Some(CALENDAR)),
    );
    assert_eq!(answer["account"]["state"], json!("disconnected"));
    assert_eq!(answer["account"]["revision"], json!(2));
    assert_eq!(
        answer["account"]["calendars"][0]["agent_drafts"],
        json!(true)
    );
    h.verify();
}

/// D.9.3: the command works on the practice account, the account with no provider account that
/// the practice provider serves. Taking its calendar out stops later proposals; selecting it
/// again lets them through.
#[test]
fn select_calendars_works_on_the_practice_account() {
    const PRACTICE_ACCOUNT: &str = "synthetic-account";
    const PRACTICE_CALENDAR: &str = "synthetic-calendar";
    let mut h = Harness::new("select-practice", isabelle());
    let _ = h.seed(
        &[AGENT],
        vec![account(PRACTICE_ACCOUNT, &[PRACTICE_CALENDAR])],
    );
    let _ = h.connect(1, AGENT);
    let epoch = revocation_epoch(&h);

    let answer = h.ok(
        "select_calendars",
        params_at(PRACTICE_ACCOUNT, 1, &[], None),
    );
    assert_eq!(answer["account"]["calendars"][0]["selected"], json!(false));
    assert_eq!(revocation_epoch(&h), epoch + 1);
    let (refused, _) = h.propose_on(1, "call-1", PRACTICE_ACCOUNT, PRACTICE_CALENDAR);
    let status = h.details(&refused)["request"]["status"].clone();
    assert_eq!(status["state"], json!("terminal_failure"), "{status}");
    assert_eq!(
        status["failure"]["explanation"],
        json!("A calendar is not selected for agents."),
        "{status}"
    );

    let answer = h.ok(
        "select_calendars",
        params_at(
            PRACTICE_ACCOUNT,
            2,
            &[PRACTICE_CALENDAR],
            Some(PRACTICE_CALENDAR),
        ),
    );
    assert_eq!(answer["account"]["revision"], json!(3));
    assert_eq!(
        answer["account"]["calendars"][0]["agent_drafts"],
        json!(true)
    );
    assert_eq!(revocation_epoch(&h), epoch + 2);
    let (request_id, output) = h.propose_on(1, "call-2", PRACTICE_ACCOUNT, PRACTICE_CALENDAR);
    let _ = job_for(&output, &request_id, ProofPurpose::Classification);
    h.verify();
}

/// The params of `save_preferences` at `revision` with `calendars` as warning calendars.
fn preferences(revision: u64, calendars: &[&str]) -> Value {
    let warning: Vec<Value> = calendars
        .iter()
        .map(|c| json!({"account_id": ACCOUNT, "calendar_id": c}))
        .collect();
    json!({"expected_revision": revision,
           "settings": {"zone": null, "workday": null, "protected_times": [],
                        "uninterrupted": null, "buffer": null, "warning_calendars": warning}})
}

/// DD10 and R5-71: a changed set of warning calendars raises the revocation epoch by one; the
/// same set in another order, and the same list, raise nothing. Every save raises the
/// preferences' revision.
#[test]
fn a_changed_set_of_warning_calendars_raises_the_revocation_epoch_once() {
    let mut h = harness("warning-calendars");
    let epoch = revocation_epoch(&h);
    let saves: [(&[&str], i64); 5] = [
        (&[CALENDAR, SECOND], 1),
        (&[SECOND, CALENDAR], 0),
        (&[SECOND, CALENDAR], 0),
        (&[SECOND], 1),
        (&[SECOND, DRAFTS], 1),
    ];
    let mut expected = epoch;
    for (revision, (calendars, raises)) in (0_u64..).zip(saves) {
        let head = h.ledger_head();
        let answer = h.ok("save_preferences", preferences(revision, calendars));
        assert_eq!(answer["preferences"]["revision"], json!(revision + 1));
        expected += raises;
        assert_eq!(revocation_epoch(&h), expected, "{calendars:?}");
        let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
        assert_eq!(rows.len(), 1);
        let operations = h.operations(rows[0].seq);
        if raises == 1 {
            assert_eq!(
                operations,
                ["counter_raised", "preferences_put", "command_answered"]
            );
        } else {
            assert_eq!(operations, ["preferences_put", "command_answered"]);
        }
    }
    h.verify();
}
