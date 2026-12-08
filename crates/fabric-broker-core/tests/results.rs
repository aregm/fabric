//! The release of a calendar list (phase 2 design B.2, B.3.2, B.4, BD2, BD3, B.8.3; rulings
//! R5-116 to R5-119; the tests r01, r03, r04, r11, h11, h15 and h16): a list whose fresh Permit
//! from Isabelle rests on a valid grant releases its result, built from the accounts' records,
//! to the call that waits for it, in one `request.release` commit that writes the release
//! record and completes the list. The result leaves only in that call's held answer, in the
//! same step, after the commit. A list whose call no longer waits releases nothing. The
//! owner's details show the release.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::ProofJob;
use fabric_broker_core::{AGENT_ANSWER_HOLD_MS, Output};
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::digest::sha256_hex;
use fabric_desktop_contracts::owner::{Account, ProofPurpose};
use serde_json::{Value, json};

/// The hold in the raw clock's unit.
const HOLD: u64 = AGENT_ANSWER_HOLD_MS as u64;

/// The list tool.
const LIST: &str = "fabric_calendar_list";

/// The rows of `table`.
fn rows(h: &Harness, table: &str) -> i64 {
    h.raw()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap_or_else(|e| panic!("count {table}: {e}"))
}

/// The ledger rows after `head`, as (operation type, correlation, operations).
fn rows_after(h: &Harness, head: i64) -> Vec<(String, Option<String>, Vec<String>)> {
    h.ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| (r.operation_type, r.correlation_id, h.operations(r.seq)))
        .collect()
}

/// A list call of `AGENT` on connection 1 whose classification the test answers `Permit` on
/// the agent's list grant; returns the list's request, the fresh-permit job and the grant.
fn permitted_list(h: &mut Harness, call_id: &str) -> (String, ProofJob, String) {
    let grant = h
        .list_grant(AGENT)
        .expect("the seeded agent holds the list grant");
    let (request_id, output) = h.propose_call(1, call_id, LIST, json!({}));
    assert!(output.agent.is_empty(), "the list was answered at once");
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    assert!(
        output.agent.is_empty(),
        "the list was answered before its release"
    );
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(h.state(&request_id), "proving_fresh_permit");
    (request_id, fresh, grant)
}

/// The line of the answer to `call_id` for `request_id` as the request is now, with `result`.
fn answer_line(h: &mut Harness, call_id: &str, request_id: &str, result: &Value) -> String {
    let request = h.details(request_id)["request"].clone();
    let mut line = canonical(&json!({
        "protocol": "fabric-desktop/1",
        "id": call_id,
        "method": LIST,
        "result": {
            "request": {
                "request_id": request_id,
                "updated_at": request["updated_at"],
                "status": {"state": request["status"]["state"]}
            },
            "result": result
        }
    }));
    line.push('\n');
    line
}

/// The lines of the agent replies in `output`, with their connections.
fn lines(output: &Output) -> Vec<(u64, String)> {
    output
        .agent
        .iter()
        .map(|r| (r.connection.0, r.frame.to_line()))
        .collect()
}

/// True when no output holds a provider order: a list asks no provider.
fn no_provider_order(outputs: &[&Output]) -> bool {
    outputs.iter().all(|o| {
        o.jobs.iter().all(|j| {
            matches!(
                j,
                fabric_broker_core::Job::Prove(_) | fabric_broker_core::Job::ProveSystem(_)
            )
        })
    })
}

/// The result `{"kind": "calendars", ...}` of one calendar `CALENDAR` and the Agent Drafts
/// calendar `DRAFTS` of `ACCOUNT`, as `setup` seeds them.
fn setup_calendars() -> Value {
    json!({
        "kind": "calendars",
        "accounts": [{
            "account_id": ACCOUNT,
            "calendars": [
                {"calendar_id": DRAFTS, "name": "Agent Drafts", "access": "owner",
                 "agent_drafts": true},
                {"calendar_id": CALENDAR, "name": "Calendar", "access": "owner",
                 "agent_drafts": false}
            ]
        }]
    })
}

/// The digest a release keeps of a result: over the line `fabric-broker-result-v1` and the
/// canonical result.
fn digest_of(result: &Value) -> String {
    format!(
        "sha256:{}",
        sha256_hex(&format!("fabric-broker-result-v1\n{}", canonical(result)))
    )
}

/// One account record from JSON.
fn account_of(value: Value) -> Account {
    record(&value)
}

/// r01. B.4.2, B.3.2: a list under the seeded list grant completes, and its answer lists every
/// connected account that has a selected calendar, in account id order, each with its selected
/// calendars only, in calendar id order. An account that is not connected and a connected
/// account with no selected calendar are left out. No provider order leaves.
#[test]
fn a_list_under_the_list_grant_completes_with_connected_accounts_and_selected_calendars_only() {
    let mut h = Harness::new("r01", isabelle());
    let calendar = |id: &str, name: &str, selected: bool| {
        json!({"calendar_id": id, "name": name, "access": "writer", "selected": selected,
               "agent_drafts": false})
    };
    let accounts = vec![
        account_of(json!({
            "account_id": "acct-3", "revision": 1, "state": "connected",
            "email": "three@example.com",
            "calendars": [calendar("cal-c", "Third", true)]
        })),
        account_of(json!({
            "account_id": "acct-1", "revision": 1, "state": "connected",
            "email": "one@example.com",
            "calendars": [
                calendar("cal-z", "Zed", true),
                calendar("cal-m", "Not selected", false),
                calendar("cal-a", "Ay", true)
            ]
        })),
        account_of(json!({
            "account_id": "acct-0", "revision": 1, "state": "connected",
            "email": "zero@example.com",
            "calendars": [calendar("cal-n", "None selected", false)]
        })),
        account_of(json!({
            "account_id": "acct-2", "revision": 1, "state": "disconnected",
            "email": "two@example.com",
            "calendars": [calendar("cal-d", "Disconnected", true)]
        })),
    ];
    let _ = h.seed(&[AGENT], accounts);
    let _ = h.connect(1, AGENT);
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&listed), "completed");
    let expected = json!({
        "kind": "calendars",
        "accounts": [
            {"account_id": "acct-1", "calendars": [
                {"calendar_id": "cal-a", "name": "Ay", "access": "writer", "agent_drafts": false},
                {"calendar_id": "cal-z", "name": "Zed", "access": "writer", "agent_drafts": false}
            ]},
            {"account_id": "acct-3", "calendars": [
                {"calendar_id": "cal-c", "name": "Third", "access": "writer",
                 "agent_drafts": false}
            ]}
        ]
    });
    let line = answer_line(&mut h, "call-1", &listed, &expected);
    assert_eq!(lines(&output), vec![(1, line)]);
    assert!(no_provider_order(&[&output]));
    h.verify();
}

/// r03. BD3, V10: a list whose fresh Permit arrives once its call's hold has passed, before
/// the end of that step answered the call, is cancelled in one `request.proof` commit (the
/// proof, the relied grants and the move by `CallGone`) and writes no release. Its held answer
/// then leaves with `cancelled` and no result, and nothing else is written.
#[test]
fn a_list_whose_call_left_ends_cancelled_with_no_release_row_and_operation_type_request_proof() {
    let mut h = Harness::new("r03", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    h.advance(HOLD);
    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(
        rows_after(&h, head),
        vec![(
            "request.proof".to_owned(),
            Some(listed.clone()),
            vec![
                "proof_recorded".to_owned(),
                "relied_grant_set".to_owned(),
                "request_moved".to_owned()
            ]
        )]
    );
    assert_eq!(h.state(&listed), "cancelled");
    assert_eq!(rows(&h, "releases"), 0);
    let line = answer_line(&mut h, "call-1", &listed, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    assert_eq!(h.list_grant(AGENT), Some(grant));
    h.verify();
}

/// r04. B.2 R4, B.4.1, R5-117: the release commit is `request.release` and holds, in this
/// order, the proof, the relied grants, the release and the move to `completed`; the release
/// names the list as its own subject, the fresh proof, its authorizing grant and the digest of
/// the result the answer carries. When that commit fails, the broker halts and the answer does
/// not leave: the release record commits before the answer.
#[test]
fn the_request_release_row_commits_before_the_answer_and_its_digest_is_the_answers_result() {
    let mut h = Harness::new("r04", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    let head = h.ledger_head();
    let done = proof_done(&fresh, Outcome::Permit, &[&grant]);
    let proof = proof_id(&done);
    let output = h.prove_with(done);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(
        rows_after(&h, head),
        vec![(
            "request.release".to_owned(),
            Some(listed.clone()),
            vec![
                "proof_recorded".to_owned(),
                "relied_grant_set".to_owned(),
                "result_released".to_owned(),
                "request_moved".to_owned()
            ]
        )]
    );
    let replies = agent_replies(&output, 1);
    assert_eq!(replies.len(), 1, "{replies:?}");
    let result = replies[0]["result"]["result"].clone();
    assert_eq!(result, setup_calendars());
    let line = answer_line(&mut h, "call-1", &listed, &setup_calendars());
    assert_eq!(lines(&output), vec![(1, line)]);
    let stored: (
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        String,
    ) = h
        .raw()
        .query_row(
            "SELECT request_id, subject_request_id, agent_id, kind, proof_id, held_result_id, \
             result_digest FROM releases",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .expect("one release");
    assert_eq!(
        stored,
        (
            listed.clone(),
            listed.clone(),
            AGENT.to_owned(),
            "calendars".to_owned(),
            proof,
            None,
            digest_of(&result)
        )
    );
    let grants: String = h
        .raw()
        .query_row("SELECT grant_ids FROM releases", [], |row| row.get(0))
        .expect("the release's grants");
    assert_eq!(
        serde_json::from_str::<Value>(&grants).expect("JSON"),
        json!([grant])
    );

    // The same release whose commit fails: the broker halts and no answer leaves.
    let mut h = Harness::new("r04-fault", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    h.inject_fault("request.release");
    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_some(), "the failed release did not halt");
    assert!(output.agent.is_empty(), "{:?}", lines(&output));
    assert_eq!(h.ledger_head(), head);
    assert_eq!(rows(&h, "releases"), 0);
    h.clear_faults();
    let _ = h.restart();
    // Recovery cancels the list: no call can wait for it after a restart (BD4).
    assert_eq!(h.state(&listed), "cancelled");
    assert_eq!(rows(&h, "releases"), 0);
    h.verify();
}

/// r11. B.3.1: a completed list stays `completed` across a quit and a new start, the store
/// opens with its release, and its details still show it.
#[test]
fn a_completed_state_survives_close_and_open() {
    let mut h = Harness::new("r11", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert_eq!(h.state(&listed), "completed");
    let _ = h.quit();
    let output = h.start();
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&listed), "completed");
    let releases = h.details(&listed)["releases"].clone();
    assert_eq!(releases.as_array().map(Vec::len), Some(1), "{releases}");
    let _ = h.restart();
    assert_eq!(h.state(&listed), "completed");
    h.verify();
}

/// R5-119, B.4.3: the details of a completed list show its one release, in a redacted and in
/// a full answer: the release, the list as the request that asked for it, the kind
/// `calendars`, the fresh proof, the authorizing grant and the time, and no older one.
#[test]
fn the_details_of_a_completed_list_show_its_one_release() {
    let mut h = Harness::new("list-details", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    let done = proof_done(&fresh, Outcome::Permit, &[&grant]);
    let proof = proof_id(&done);
    let _ = h.prove_with(done);
    let release_id: String = h
        .raw()
        .query_row("SELECT release_id FROM releases", [], |row| row.get(0))
        .expect("one release");
    let expected = json!([{
        "release_id": release_id,
        "request_id": listed,
        "kind": "calendars",
        "proof_id": proof,
        "grant_ids": [grant],
        "released_at": timestamp(h.now)
    }]);
    let redacted = h.details(&listed);
    assert_eq!(redacted["releases"], expected);
    assert_eq!(redacted["more_releases"], json!(false));
    let full = h.ok(
        "get_request_details",
        json!({"request_id": listed, "redaction": "full"}),
    );
    assert_eq!(full["releases"], expected);
    assert_eq!(full["more_releases"], json!(false));
    h.verify();
}

/// h15. B.8.3: a list released one millisecond before its call's hold passes still finds its
/// held answer in the step of the release, and that answer carries the result; a tick after it
/// sends nothing more.
#[test]
fn a_released_result_always_finds_its_held_answer() {
    let mut h = Harness::new("h15", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    h.advance(HOLD - 1);
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert_eq!(h.state(&listed), "completed");
    let line = answer_line(&mut h, "call-1", &listed, &setup_calendars());
    assert_eq!(lines(&output), vec![(1, line)]);
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", lines(&output));
    h.verify();
}

/// h16. B.8.4, P2-30, BD4: a cancel drops the held answer of a list waiting for its fresh
/// proof and cancels the list in that step. The fresh Permit that arrives later is ignored: no
/// release, no answer, nothing written, and the list grant is live as before.
#[test]
fn a_cancelled_held_call_is_dropped_and_a_later_release_for_it_releases_nothing_and_spends_no_permission()
 {
    let mut h = Harness::new("h16", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    let before = h.snapshot()["grants"].clone();
    let output = h.send_call(1, "cancel-1", "agent_cancel", json!({"call_id": "call-1"}));
    assert_eq!(output.agent.len(), 1);
    assert_eq!(
        output.agent[0].frame.to_value()["result"],
        json!({"held": true})
    );
    assert_eq!(h.state(&listed), "cancelled");

    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.agent.is_empty(), "{:?}", lines(&output));
    assert!(output.jobs.is_empty());
    assert_eq!(h.ledger_head(), head);
    assert_eq!(rows(&h, "releases"), 0);
    assert_eq!(h.state(&listed), "cancelled");
    assert_eq!(h.snapshot()["grants"], before);
    assert_eq!(h.list_grant(AGENT), Some(grant));
    h.verify();
}

/// BD4, BD3: a list whose call left by a disconnect before its fresh Permit is cancelled in
/// the disconnect's step; the Permit that arrives later writes nothing and releases nothing.
#[test]
fn a_list_whose_call_left_before_its_permit_is_cancelled_and_writes_no_release() {
    let mut h = Harness::new("list-left", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    let output = h.disconnect(1);
    assert!(output.agent.is_empty());
    assert_eq!(h.state(&listed), "cancelled");
    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.agent.is_empty(), "{:?}", lines(&output));
    assert_eq!(h.ledger_head(), head);
    assert_eq!(rows(&h, "releases"), 0);
    h.verify();
}

/// B.6.1, R5-116: a list released under the agent's list grant keeps that grant live and
/// unchanged; a list whose fresh Permit names no grant ends `undecided`
/// (`release_not_authorizable`) with no release, and its held answer leaves with that state.
#[test]
fn a_list_rests_on_its_grant_and_never_releases_without_one() {
    let mut h = Harness::new("list-grant", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    let before = h.snapshot()["grants"].clone();
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert_eq!(h.state(&listed), "completed");
    assert_eq!(h.snapshot()["grants"], before);

    let (second, fresh, _) = permitted_list(&mut h, "call-2");
    let output = h.prove(&fresh, Outcome::Permit, &[]);
    assert_eq!(h.state(&second), "undecided");
    assert_eq!(
        h.stored_cause(&second).as_deref(),
        Some("release_not_authorizable")
    );
    assert_eq!(rows(&h, "releases"), 1);
    let line = answer_line(&mut h, "call-2", &second, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    h.verify();
}

/// h11, the part a store the broker writes can show: a status call on a completed list is
/// answered with its status and no result, the bytes of the frame checked. Every state is
/// checked in the core's own unit test of the same name.
#[test]
fn fabric_request_status_of_a_completed_list_carries_no_result() {
    let mut h = Harness::new("h11-list", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-1");
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    let (_, output) = h.poll(1, "status-1", &listed);
    let request = h.details(&listed)["request"].clone();
    let mut line = canonical(&json!({
        "protocol": "fabric-desktop/1",
        "id": "status-1",
        "method": "fabric_request_status",
        "result": {
            "request": {
                "request_id": listed,
                "updated_at": request["updated_at"],
                "status": {"state": "completed"}
            },
            "result": null
        }
    }));
    line.push('\n');
    assert_eq!(lines(&output), vec![(1, line)]);
    h.verify();
}
