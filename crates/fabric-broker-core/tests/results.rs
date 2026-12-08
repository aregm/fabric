//! The release of a result (phase 2 design B.2, B.3.2, B.3.5, B.4, B.5, BD2 to BD4, BD10 to
//! BD12, B.8.3; rulings R5-116 to R5-119, R5-166 to R5-172; the tests r01, r03, r04, r11, r16,
//! h11, h15 and h16): a list whose fresh Permit from Isabelle rests on a valid grant releases
//! its result, built from the accounts' records, to the call that waits for it, in one
//! `request.release` commit that writes the release record and completes the list. A result
//! request (`fabric_request_result`) is validated against the request it names, proved as the
//! disclosure of that request's action, and releases a read's held result, which the same
//! commit purges, or a change's outcome. The result leaves only in the releasing call's held
//! answer, in the same step, after the commit. A request whose call no longer waits releases
//! nothing. The owner's details show the releases.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    AttemptReport, ProofAction, ProofJob, ReadAnswer, ReadBack, ReadFailure, ReturnedEvent,
};
use fabric_broker_core::{
    AGENT_ANSWER_HOLD_MS, Output, RECONCILE_FIRST_READ_DELAY_MS, RECONCILE_SECOND_READ_MS,
};
use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::common::FailureCode;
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
    answer_line_of(h, call_id, LIST, request_id, result)
}

/// The line of the answer to the call `call_id` to `method` for `request_id` as the request is
/// now, with its agent status and `result`.
fn answer_line_of(
    h: &mut Harness,
    call_id: &str,
    method: &str,
    request_id: &str,
    result: &Value,
) -> String {
    let request = h.details(request_id)["request"].clone();
    let status = match request["status"]["state"].as_str() {
        Some("terminal_failure") => json!({
            "state": "terminal_failure",
            "failure_code": request["status"]["failure"]["code"]
        }),
        _ => json!({"state": request["status"]["state"]}),
    };
    let mut line = canonical(&json!({
        "protocol": "fabric-desktop/1",
        "id": call_id,
        "method": method,
        "result": {
            "request": {
                "request_id": request_id,
                "updated_at": request["updated_at"],
                "status": status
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

/// h11 for a completed list: a status call on it is answered with its status and no result,
/// the bytes of the frame checked. Every state a stored request of each kind rests in is
/// checked in `tests/held.rs`, and every state's frame in the core's own unit test, both under
/// h11's name.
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

// The release of a read's held result and of a change's outcome (B.4.1, B.5).

/// The result request tool.
const RESULT: &str = "fabric_request_result";

/// The delete tool, and the event and revision it names.
const DELETE: &str = "fabric_calendar_propose_delete";
const EVENT: &str = "evt-fabric-0042";
const NAMED: &str = "3181161799000000";

/// The operations of the commit that releases a read's held result: the proof, the relied
/// grants, the release, the purge, the end of the read's grant with its epoch, the move.
const READ_RELEASE: [&str; 7] = [
    "proof_recorded",
    "relied_grant_set",
    "result_released",
    "held_result_purged",
    "grant_ended",
    "counter_raised",
    "request_moved",
];

/// The operations of the commit that releases a read's held result under a lasting grant: the
/// purge ends no grant, so no epoch rises.
const READ_RELEASE_LASTING: [&str; 5] = [
    "proof_recorded",
    "relied_grant_set",
    "result_released",
    "held_result_purged",
    "request_moved",
];

/// The operations of the commit that releases a change's outcome.
const EFFECT_RELEASE: [&str; 4] = [
    "proof_recorded",
    "relied_grant_set",
    "result_released",
    "request_moved",
];

/// The operations of a proof result's commit that moves the request and releases nothing.
const NOTHING_RELEASED: [&str; 3] = ["proof_recorded", "relied_grant_set", "request_moved"];

/// Owned strings of `ops`.
fn ops(ops: &[&str]) -> Vec<String> {
    ops.iter().map(|op| (*op).to_owned()).collect()
}

/// An availability read of `CALENDAR` on connection `connection`, approved for one request and
/// brought to `reconciled` with one busy hour held; returns the read, its grant and the held
/// result as the agent will get it.
fn held_availability(h: &mut Harness, connection: u64, call_id: &str) -> (String, String, Value) {
    let answer = busy_answer(&[(
        CALENDAR,
        WINDOW_START_MS + 9 * HOUR_MS,
        WINDOW_START_MS + 10 * HOUR_MS,
    )]);
    let (read, grant, _, _) = h.read_held(
        connection,
        call_id,
        AVAILABILITY,
        availability_params(&[CALENDAR]),
        answer,
    );
    let payload = h.held_payload(&read).expect("the read holds its result");
    let result: Value = serde_json::from_str(&payload).expect("a JSON payload");
    assert_eq!(result["kind"], json!("availability"));
    (read, grant, result)
}

/// A result request for `target` on connection 1 whose classification the test answers
/// `Permit` on `grants`; returns the request and its fresh-permit job. The call waits.
fn permitted_release(
    h: &mut Harness,
    call_id: &str,
    target: &str,
    grants: &[&str],
) -> (String, ProofJob) {
    let (release, output) = h.propose_call(1, call_id, RESULT, json!({"request_id": target}));
    assert!(
        output.agent.is_empty(),
        "the result request was answered at once"
    );
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, grants);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert!(
        output.agent.is_empty(),
        "the result request was answered early"
    );
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    assert_eq!(h.state(&release), "proving_fresh_permit");
    (release, fresh)
}

/// The stored explanation of the request's `terminal_failure`.
fn explanation(h: &mut Harness, request_id: &str) -> Value {
    h.details(request_id)["request"]["status"]["failure"]["explanation"].clone()
}

/// A result request for `target` on connection 1 that validation refuses: it is answered in
/// its step with `terminal_failure` (`invalid_arguments`) and no result, nothing is proved, and
/// its stored explanation is returned.
fn refused_release(h: &mut Harness, call_id: &str, target: &str) -> String {
    let (release, output) = h.propose_call(1, call_id, RESULT, json!({"request_id": target}));
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert!(
        proof_jobs(&output).is_empty(),
        "a refused request was proved"
    );
    assert_eq!(h.state(&release), "terminal_failure");
    let line = answer_line_of(h, call_id, RESULT, &release, &Value::Null);
    assert!(
        line.contains("\"failure_code\":\"invalid_arguments\""),
        "{line}"
    );
    assert_eq!(lines(&output), vec![(1, line)]);
    explanation(h, &release)
        .as_str()
        .expect("a stored explanation")
        .to_owned()
}

/// The release rows of `subject`, newest last, as (releasing request, kind, proof, grant ids,
/// held result, digest).
#[allow(clippy::type_complexity)]
fn releases_of(
    h: &Harness,
    subject: &str,
) -> Vec<(
    String,
    String,
    String,
    Value,
    Option<String>,
    Option<String>,
)> {
    let connection = h.raw();
    let mut statement = connection
        .prepare(
            "SELECT request_id, kind, proof_id, grant_ids, held_result_id, result_digest \
             FROM releases WHERE subject_request_id = ?1 ORDER BY rowid",
        )
        .expect("read the releases");
    statement
        .query_map([subject], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                serde_json::from_str(&row.get::<_, String>(3)?).expect("JSON grant ids"),
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .expect("query the releases")
        .collect::<Result<_, _>>()
        .expect("read the release rows")
}

/// The stored record of `grant`.
fn grant_record(h: &Harness, grant: &str) -> Value {
    let record: String = h
        .raw()
        .query_row(
            "SELECT record FROM grants WHERE grant_id = ?1",
            [grant],
            |row| row.get(0),
        )
        .expect("the grant");
    serde_json::from_str(&record).expect("a JSON grant")
}

/// The store's revocation epoch.
fn revocation_epoch(h: &Harness) -> i64 {
    h.raw()
        .query_row(
            "SELECT value FROM counters WHERE name = 'revocation_epoch'",
            [],
            |row| row.get(0),
        )
        .expect("the epoch")
}

/// The id of the held result of `read`.
fn held_result_id(h: &Harness, read: &str) -> String {
    h.raw()
        .query_row(
            "SELECT held_result_id FROM held_results WHERE request_id = ?1",
            [read],
            |row| row.get(0),
        )
        .expect("the held result")
}

/// A create on `CALENDAR` approved for one request and applied as approved; returns the
/// request, the event it made and its action.
fn applied_create(h: &mut Harness, call_id: &str) -> (String, String, Action) {
    let (request_id, grant, fresh) = h.approved(1, call_id, "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let output = h.attempt(&order, applied_as_approved(&order));
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&request_id), "reconciled");
    (request_id, order_event_id(&order), order.action.clone())
}

/// The outcome the agent gets of a change that left `event_id` at `revision`.
fn effect_of(event_id: &str, revision: &str) -> Value {
    json!({"kind": "effect", "event": {"event_id": event_id, "revision": revision}})
}

/// A result request for the change `target` whose two proofs Isabelle permits with no grant,
/// on connection 1, released after `head`: asserts the release commit's operations and the
/// answer's bytes, and returns the release request and its proof.
fn release_outcome(h: &mut Harness, call_id: &str, target: &str, expected: &Value) -> String {
    let (release, fresh) = permitted_release(h, call_id, target, &[]);
    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(
        rows_after(h, head),
        vec![(
            "request.release".to_owned(),
            Some(release.clone()),
            ops(&EFFECT_RELEASE)
        )]
    );
    assert_eq!(h.state(&release), "completed");
    let line = answer_line_of(h, call_id, RESULT, &release, expected);
    assert_eq!(lines(&output), vec![(1, line)]);
    release
}

/// B.2 R1 to R4, B.4.1, R5-169: a read's held result is released once, in the held answer of
/// the result request's call and in no other frame, the bytes of that frame checked. The
/// `request.release` commit writes, in this order, the proof, the relied grant, the release,
/// the purge of the held result, the end of the read's grant with its epoch and the move to
/// `completed`. The WAL holds frames before the release and is empty after its step (R5-161).
/// The release names the result request, the read as its subject, the fresh proof, the read's
/// grant and the held result, and no digest; the held result is purged with the cause
/// `released` and its payload is gone. The details of the read and of the result request show
/// the same one release.
#[test]
fn a_reads_result_is_released_once_in_the_held_answer_of_the_result_requests_call() {
    let mut h = Harness::new("release-read", isabelle());
    h.setup();
    let (read, grant, result) = held_availability(&mut h, 1, "call-read");
    let held = held_result_id(&h, &read);
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &[&grant]);
    let head = h.ledger_head();
    let done = proof_done(&fresh, Outcome::Permit, &[&grant]);
    let proof = proof_id(&done);
    assert!(
        h.wal_len() > 0,
        "the WAL holds the commits before the release"
    );
    let output = h.prove_with(done);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.wal_len(), 0, "the release's purge checkpointed the WAL");
    assert_eq!(
        rows_after(&h, head),
        vec![(
            "request.release".to_owned(),
            Some(release.clone()),
            ops(&READ_RELEASE)
        )]
    );
    assert_eq!(h.state(&release), "completed");
    assert_eq!(h.state(&read), "reconciled");
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &result);
    assert_eq!(lines(&output), vec![(1, line)]);
    assert_eq!(
        releases_of(&h, &read),
        vec![(
            release.clone(),
            "availability".to_owned(),
            proof.clone(),
            json!([grant]),
            Some(held),
            None
        )]
    );
    let row = h.held_row(&read).expect("the held row stays");
    assert!(row.4, "the held result is purged");
    assert!(!row.5, "the payload is kept");
    assert_eq!(h.held_payload(&read), None);
    let cause: String = h
        .raw()
        .query_row(
            "SELECT purge_cause FROM held_results WHERE request_id = ?1",
            [&read],
            |row| row.get(0),
        )
        .expect("the purge cause");
    assert_eq!(cause, "released");
    let release_id: String = h
        .raw()
        .query_row("SELECT release_id FROM releases", [], |row| row.get(0))
        .expect("one release");
    let expected = json!([{
        "release_id": release_id,
        "request_id": release,
        "kind": "availability",
        "proof_id": proof,
        "grant_ids": [grant],
        "released_at": timestamp(h.now)
    }]);
    for request in [&read, &release] {
        let details = h.details(request);
        assert_eq!(details["releases"], expected, "{request}");
        assert_eq!(details["more_releases"], json!(false), "{request}");
    }
    let later = h.tick();
    assert!(later.agent.is_empty(), "{:?}", lines(&later));
    h.verify();
}

/// K-23, B.4.1 step 5, R5-159: the release of a read's result ends the read's one-request
/// grant `consumed` in the release commit and raises `revocation_epoch` once; the owner is told
/// the grant's end before the result request's move to `completed`. Nothing else ends.
#[test]
fn a_read_release_ends_the_reads_one_request_grant_consumed_and_raises_the_revocation_epoch() {
    let mut h = Harness::new("release-grant", isabelle());
    h.setup();
    let (read, grant, _) = held_availability(&mut h, 1, "call-read");
    assert!(h.live_grants().contains(&grant));
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &[&grant]);
    let _ = h.subscribe();
    let list_grant = h.list_grant(AGENT);
    let epoch = revocation_epoch(&h);
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert_eq!(h.state(&release), "completed");
    assert_eq!(revocation_epoch(&h), epoch + 1);
    let ended = grant_record(&h, &grant);
    assert_eq!(ended["ended"]["reason"], json!("consumed"));
    assert_eq!(ended["ended"]["at"], timestamp(h.now));
    assert!(!h.live_grants().contains(&grant));
    assert_eq!(h.list_grant(AGENT), list_grant);
    let sent = notices(&output);
    let kinds: Vec<&str> = sent
        .iter()
        .map(|n| n["change"]["kind"].as_str().expect("a kind"))
        .collect();
    assert_eq!(kinds, ["grant", "request"]);
    assert_eq!(sent[0]["change"]["grant"]["grant_id"], json!(grant));
    assert_eq!(
        sent[0]["change"]["grant"]["ended"]["reason"],
        json!("consumed")
    );
    assert_eq!(sent[1]["change"]["request"]["request_id"], json!(release));
    assert_eq!(
        sent[1]["change"]["request"]["status"]["state"],
        json!("completed")
    );
    h.verify();
}

/// Q1's second half, B.5.1 VC4: once a read's result was released, a second result request for
/// the same read ends `terminal_failure` at validation with VC4's sentence and is never proved.
/// The read keeps its one release.
#[test]
fn a_second_result_request_for_a_released_read_is_refused_at_validation() {
    let mut h = Harness::new("release-twice", isabelle());
    h.setup();
    let (read, grant, _) = held_availability(&mut h, 1, "call-read");
    let (_, fresh) = permitted_release(&mut h, "call-result", &read, &[&grant]);
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    let sentence = refused_release(&mut h, "call-again", &read);
    assert_eq!(sentence, "No result is held for that request.");
    assert_eq!(releases_of(&h, &read).len(), 1);
    h.verify();
}

/// B.2 R5: a status call on a read and on its result request carries the request's status and
/// a null result, before the release and after it, the bytes of each frame checked.
#[test]
fn a_status_call_on_a_read_and_on_its_result_request_carries_no_result() {
    let mut h = Harness::new("release-status", isabelle());
    h.setup();
    let (read, grant, _) = held_availability(&mut h, 1, "call-read");
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &[&grant]);
    let mut n = 0;
    let mut poll = |h: &mut Harness, request_id: &str, state: &str| {
        n += 1;
        let call_id = format!("status-{n}");
        let (_, output) = h.poll(1, &call_id, request_id);
        let line = answer_line_of(
            h,
            &call_id,
            "fabric_request_status",
            request_id,
            &Value::Null,
        );
        assert!(line.contains(&format!("\"state\":\"{state}\"")), "{line}");
        assert_eq!(lines(&output), vec![(1, line)]);
    };
    poll(&mut h, &read, "reconciled");
    poll(&mut h, &release, "proving_fresh_permit");
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    poll(&mut h, &read, "reconciled");
    poll(&mut h, &release, "completed");
    h.verify();
}

/// B.5.1 VC1, Q13: a result request that names another agent's request, even one that holds a
/// result, and one that names no request at all are refused at validation with the same stored
/// sentence and the same answer, so a request's existence never leaks. The other agent's result
/// stays held.
#[test]
fn a_result_request_for_another_agents_or_an_unknown_request_gets_one_sentence() {
    let mut h = Harness::new("release-vc1", isabelle());
    h.setup();
    let _ = h.seed(&[OTHER], vec![]);
    let _ = h.connect(2, OTHER);
    let (foreign, _, _) = held_availability(&mut h, 2, "call-other");
    let foreign_sentence = refused_release(&mut h, "call-foreign", &foreign);
    let unknown_sentence = refused_release(&mut h, "call-unknown", "request-unknown");
    assert_eq!(foreign_sentence, "No request of this agent has that id.");
    assert_eq!(unknown_sentence, foreign_sentence);
    let row = h.held_row(&foreign).expect("the other agent's result");
    assert!(!row.4 && row.5, "the other agent's result is held");
    h.verify();
}

/// B.5.1 VC2, R5-167: a result request that names a list is refused at validation with VC2's
/// sentence and is never proved: a list keeps no result, and a release never discloses one.
/// R5-144's filter rests on this: `offered_grants` offers a list-only grant only to a list,
/// deciding by the request's own tool, which is sound only because no proof of a result
/// request ever discloses a list.
#[test]
fn a_result_request_that_names_a_list_is_refused_at_validation() {
    let mut h = Harness::new("release-vc2", isabelle());
    h.setup();
    let (listed, fresh, grant) = permitted_list(&mut h, "call-list");
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert_eq!(h.state(&listed), "completed");
    let sentence = refused_release(&mut h, "call-result", &listed);
    assert_eq!(
        sentence,
        "A list keeps no result; call fabric_calendar_list again."
    );
    assert_eq!(releases_of(&h, &listed).len(), 1);
    h.verify();
}

/// B.5.1 VC3: a result request that names a result request is refused at validation with
/// VC3's sentence and is never proved: a result request has no result of its own.
#[test]
fn a_result_request_that_names_a_result_request_is_refused_at_validation() {
    let mut h = Harness::new("release-vc3", isabelle());
    h.setup();
    let (read, grant, _) = held_availability(&mut h, 1, "call-read");
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &[&grant]);
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    let sentence = refused_release(&mut h, "call-nested", &release);
    assert_eq!(sentence, "A result request has no result of its own.");
    h.verify();
}

/// B.5.3, BD11: a change holds its outcome only once `applied` or `reconciled`: a result
/// request for a change waiting for its card, one denied, one handed to the provider, one
/// whose answer was lost (`outcome_unknown`), one waiting for the owner's resolution, one the
/// owner resolved as applied, one resolved as absent, one read back absent twice
/// (`absence_confirmed`) and one whose attempt the provider refused (`terminal_failure`) is
/// refused at validation with VC4's sentence.
#[test]
fn a_change_in_any_state_but_applied_or_reconciled_holds_no_result() {
    let mut h = Harness::new("release-vc4-change", isabelle());
    h.setup();
    // The changes read back move the clock, so they are made before the others.
    let absent = read_back(&mut h, "call-absent", vec![ReadBack::Cancelled]);
    assert_eq!(h.state(&absent), "needs_owner_resolution");
    let confirmed = read_back(
        &mut h,
        "call-confirmed",
        vec![ReadBack::NotFound, ReadBack::NotFound],
    );
    assert_eq!(h.state(&confirmed), "absence_confirmed");
    let pending = h.pending(1, "call-pending");
    let denied = h.pending(1, "call-denied");
    let _ = h.decide(&denied, "deny", Value::Null);
    let (dispatched, grant, fresh) = h.approved(1, "call-dispatched", "one_request");
    let _ = h.dispatch(&fresh, &[&grant]);
    let (unknown, grant, fresh) = h.approved(1, "call-unknown", "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let output = h.attempt(&order, AttemptReport::NoAnswer);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    let resolved = needs_resolution(&mut h, "call-resolved");
    let sentence = refused_release(&mut h, "call-result-resolution", &resolved);
    assert_eq!(
        sentence, "No result is held for that request.",
        "needs_owner_resolution"
    );
    let revision = h.details(&resolved)["request"]["revision"].clone();
    let answer = h.ok(
        "resolve_outcome",
        json!({"request_id": resolved, "expected_revision": revision, "resolution": "applied"}),
    );
    assert_eq!(
        answer["request"]["status"]["state"],
        json!("resolved_as_applied")
    );
    let revision = h.details(&absent)["request"]["revision"].clone();
    let answer = h.ok(
        "resolve_outcome",
        json!({"request_id": absent, "expected_revision": revision, "resolution": "absent"}),
    );
    assert_eq!(
        answer["request"]["status"]["state"],
        json!("resolved_as_absent")
    );
    let (failed, grant, fresh) = h.approved(1, "call-failed", "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let output = h.attempt(&order, rejected());
    assert!(output.halt.is_none(), "{:?}", output.halt);
    for (n, (target, state)) in [
        (&pending, "pending_approval"),
        (&denied, "denied"),
        (&dispatched, "dispatching"),
        (&unknown, "outcome_unknown"),
        (&resolved, "resolved_as_applied"),
        (&absent, "resolved_as_absent"),
        (&confirmed, "absence_confirmed"),
        (&failed, "terminal_failure"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(h.state(target), state);
        let sentence = refused_release(&mut h, &format!("call-result-{n}"), target);
        assert_eq!(sentence, "No result is held for that request.", "{state}");
    }
    h.verify();
}

/// A create approved for one request whose answer was lost, then read back once for each of
/// `backs`, each read at its delay after the answer before it; returns the request.
fn read_back(h: &mut Harness, call_id: &str, backs: Vec<ReadBack>) -> String {
    let (request_id, grant, fresh) = h.approved(1, call_id, "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let output = h.attempt(&order, AttemptReport::NoAnswer);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&request_id), "outcome_unknown");
    let mut wait = RECONCILE_FIRST_READ_DELAY_MS;
    for back in backs {
        h.advance(wait.unsigned_abs());
        let output = h.tick();
        let jobs = system_jobs(&output);
        assert_eq!(jobs.len(), 1, "expected one system job");
        let output = h.prove_system(system_done(&jobs[0], Outcome::Permit));
        let orders = reconcile_orders(&output);
        assert_eq!(orders.len(), 1, "the permit sent no order");
        let output = h.answer_reconcile(&orders[0], back);
        assert!(output.halt.is_none(), "{:?}", output.halt);
        wait = RECONCILE_SECOND_READ_MS;
    }
    request_id
}

/// A create approved for one request whose provider made it with another title than approved,
/// so it waits in `needs_owner_resolution`; returns the request.
fn needs_resolution(h: &mut Harness, call_id: &str) -> String {
    let (request_id, grant, fresh) = h.approved(1, call_id, "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let reserved = order_event_id(&order);
    let raw = canonical(&json!({
        "event_id": reserved,
        "revision": "1",
        "title": "Another title",
        "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
        "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"},
        "description": null,
        "location": null
    }));
    let returned = ReturnedEvent {
        raw: raw.into_bytes(),
        differs: vec!["title"],
    };
    let output = h.attempt(
        &order,
        applied_report(Some((&reserved, "1")), false, Some(returned)),
    );
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&request_id), "needs_owner_resolution");
    request_id
}

/// B.4.1, B.5.3, BD11, R5-169: a change's outcome is released with no grant, as often as the
/// agent asks: each `request.release` commit writes the proof, the relied grants (none), the
/// release and the move, and nothing is purged and no grant ends. Each answer carries the
/// event the change left; each release is of kind `effect`, rests on no grant and keeps the
/// digest of the outcome.
#[test]
fn a_changes_outcome_is_released_with_no_grant_as_often_as_asked() {
    let mut h = Harness::new("release-change", isabelle());
    h.setup();
    let (change, event, _) = applied_create(&mut h, "call-create");
    let expected = effect_of(&event, "1");
    let epoch = revocation_epoch(&h);
    let first = release_outcome(&mut h, "call-result-1", &change, &expected);
    h.advance(1_000);
    let second = release_outcome(&mut h, "call-result-2", &change, &expected);
    assert_eq!(revocation_epoch(&h), epoch);
    let stored = releases_of(&h, &change);
    assert_eq!(stored.len(), 2);
    for ((request, kind, _, grants, held, digest), release) in
        stored.into_iter().zip([first, second])
    {
        assert_eq!(request, release);
        assert_eq!(kind, "effect");
        assert_eq!(grants, json!([]));
        assert_eq!(held, None);
        assert_eq!(digest, Some(digest_of(&expected)));
    }
    assert_eq!(h.state(&change), "reconciled");
    h.verify();
}

/// B.5.3: a delete's outcome is released with a null event.
#[test]
fn a_deletes_outcome_is_released_with_a_null_event() {
    let mut h = Harness::new("release-delete", isabelle());
    h.setup();
    let params = json!({"account_id": ACCOUNT, "calendar_id": CALENDAR,
                        "event": {"event_id": EVENT, "revision": NAMED},
                        "send_updates": "none", "task": "Remove the event."});
    let (delete, output) = h.propose_call(1, "call-delete", DELETE, params);
    let output = h.observe(&output, NAMED);
    let job = job_for(&output, &delete, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (response, output) = h.decide(&delete, "approve", json!({"kind": "one_request"}));
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("the approval names its grant")
        .to_owned();
    let output = h.observe(&output, NAMED);
    let fresh = job_for(&output, &delete, ProofPurpose::FreshPermit);
    let order = h.dispatch(&fresh, &[&grant]);
    let _ = h.attempt(&order, applied_as_approved(&order));
    assert_eq!(h.state(&delete), "reconciled");
    let expected = json!({"kind": "effect", "event": null});
    let _ = release_outcome(&mut h, "call-result", &delete, &expected);
    let stored = releases_of(&h, &delete);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].5, Some(digest_of(&expected)));
    h.verify();
}

/// K-24b, R5-119, B.4.3: a change's outcome released 21 times: the change's details show the
/// newest 20 releases, newest first, each of kind `effect` with no grant, and say older ones
/// exist; the details of each result request show its own one release. The clock moves between
/// the calls so the agent stays within its call limits.
#[test]
fn the_details_of_a_change_show_its_newest_twenty_releases_and_say_more_exist() {
    let mut h = Harness::new("release-21", isabelle());
    h.setup();
    let (change, event, _) = applied_create(&mut h, "call-create");
    let expected = effect_of(&event, "1");
    let mut releases = Vec::new();
    for n in 1..=21 {
        h.advance(5_000);
        releases.push(release_outcome(
            &mut h,
            &format!("call-result-{n}"),
            &change,
            &expected,
        ));
    }
    let shown = |details: &Value| -> Vec<String> {
        details["releases"]
            .as_array()
            .expect("releases")
            .iter()
            .map(|r| r["request_id"].as_str().expect("a request").to_owned())
            .collect()
    };
    let newest: Vec<String> = releases.iter().rev().take(20).cloned().collect();
    let details = h.details(&change);
    assert_eq!(shown(&details), newest);
    assert_eq!(details["more_releases"], json!(true));
    for record in details["releases"].as_array().expect("releases") {
        assert_eq!(record["kind"], json!("effect"));
        assert_eq!(record["grant_ids"], json!([]));
    }
    let full = h.ok(
        "get_request_details",
        json!({"request_id": change, "redaction": "full"}),
    );
    assert_eq!(full["releases"], details["releases"]);
    assert_eq!(full["more_releases"], json!(true));
    for release in &releases {
        let own = h.details(release);
        assert_eq!(shown(&own), vec![release.clone()]);
        assert_eq!(own["more_releases"], json!(false));
    }
    h.verify();
}

/// c33 on a result request (R5-128), BD12: a result request whose classification asks for
/// approval opens no card: it has no scope, so it ends `undecided` with the cause `no_scope`,
/// and its details read the reason null and show no card. Its call is answered with that
/// state and no result; the read's result stays held.
#[test]
fn an_approval_with_no_scope_stores_its_cause_and_reads_null() {
    let mut h = Harness::new("release-c33", isabelle());
    h.setup();
    let (read, _, _) = held_availability(&mut h, 1, "call-read");
    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&release), "undecided");
    assert_eq!(h.stored_cause(&release).as_deref(), Some("no_scope"));
    let details = h.details(&release);
    assert_eq!(details["undecided_reason"], Value::Null);
    assert_eq!(details["card"], Value::Null);
    assert!(proof_jobs(&output).is_empty());
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    let row = h.held_row(&read).expect("the held result");
    assert!(!row.4 && row.5);
    h.verify();
}

/// BD3, V10: a result request whose fresh Permit arrives once its call's hold has passed is
/// cancelled in one `request.proof` commit (the proof, the relied grant and the move by
/// `CallGone`) and releases nothing: no release row, the result stays held and the read's grant
/// stays live. Its held answer leaves with `cancelled` and no result.
#[test]
fn a_result_request_whose_call_left_before_its_fresh_proof_ends_cancelled() {
    let mut h = Harness::new("release-bd3", isabelle());
    h.setup();
    let (read, grant, _) = held_availability(&mut h, 1, "call-read");
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &[&grant]);
    h.advance(HOLD);
    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(
        rows_after(&h, head),
        vec![(
            "request.proof".to_owned(),
            Some(release.clone()),
            ops(&NOTHING_RELEASED)
        )]
    );
    assert_eq!(h.state(&release), "cancelled");
    assert!(releases_of(&h, &read).is_empty());
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    let row = h.held_row(&read).expect("the held result");
    assert!(!row.4 && row.5);
    assert!(h.live_grants().contains(&grant));
    h.verify();
}

/// BD4, B.8.4: a disconnect drops the held answer of a result request waiting for its fresh
/// proof and cancels the request in that step, with no answer. The fresh Permit that arrives
/// later is ignored: nothing is written and nothing is sent, on the old connection or on a new
/// one, and the result stays held with the read's grant live. The request's one answer is never
/// sent.
#[test]
fn a_result_requests_answer_after_a_disconnect_is_never_sent() {
    let mut h = Harness::new("release-gone", isabelle());
    h.setup();
    let (read, grant, _) = held_availability(&mut h, 1, "call-read");
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &[&grant]);
    let output = h.disconnect(1);
    assert!(output.agent.is_empty(), "{:?}", lines(&output));
    assert_eq!(h.state(&release), "cancelled");
    let _ = h.connect(1, AGENT);
    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.agent.is_empty(), "{:?}", lines(&output));
    assert_eq!(h.ledger_head(), head);
    h.advance(HOLD);
    let output = h.tick();
    assert!(output.agent.is_empty(), "{:?}", lines(&output));
    assert!(releases_of(&h, &read).is_empty());
    let row = h.held_row(&read).expect("the held result");
    assert!(!row.4 && row.5);
    assert!(h.live_grants().contains(&grant));
    h.verify();
}

/// B.6.1, R5-168: a result request whose fresh proof runs while its agent is paused releases
/// nothing. The pause changes the fence, so the Permit proved before it is proved again; the
/// Permit of that proof ends the request `undecided` (`agent_paused`), its call is answered with
/// that state and no result, and the result stays held with the read's grant live.
#[test]
fn a_result_request_of_a_paused_agent_releases_nothing() {
    let mut h = Harness::new("release-paused", isabelle());
    h.setup();
    let (read, grant, _) = held_availability(&mut h, 1, "call-read");
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &[&grant]);
    let _ = h.pause(AGENT, true);
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.agent.is_empty(), "{:?}", lines(&output));
    let again = job_for(&output, &release, ProofPurpose::FreshPermit);
    assert!(again.facts.paused);
    let output = h.prove(&again, Outcome::Permit, &[&grant]);
    assert_eq!(h.state(&release), "undecided");
    assert_eq!(h.stored_cause(&release).as_deref(), Some("agent_paused"));
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    assert!(releases_of(&h, &read).is_empty());
    let row = h.held_row(&read).expect("the held result");
    assert!(!row.4 && row.5);
    assert!(h.live_grants().contains(&grant));
    h.verify();
}

/// r16. B.5.2, B.5.3, B.7.1: the proofs of a result request prove the disclosure of the
/// request it names: the action is `Disclose` of the target's action and the digest is the
/// target's, not the result request's own; `result_held` is true while the target holds a
/// result for the agent; the read's one-request grant is offered; no event is named. The same
/// holds for a change's outcome, whose grant ended with the change.
#[test]
fn the_disclose_job_carries_the_target_digest_and_result_held() {
    let mut h = Harness::new("r16", isabelle());
    h.setup();
    let (read, output) = h.propose_call(
        1,
        "call-read",
        AVAILABILITY,
        availability_params(&[CALENDAR]),
    );
    let read_job = job_for(&output, &read, ProofPurpose::Classification);
    let ProofAction::Agent(read_action) = read_job.action.clone() else {
        panic!("a read proves its own action");
    };
    let _ = h.prove(&read_job, Outcome::NeedApproval, &[]);
    let (grant, fresh) = h.approve(&read, "one_request");
    let order = h.read_order(&fresh, &[&grant]);
    let _ = h.answer_read(
        &order,
        busy_answer(&[(CALENDAR, WINDOW_START_MS, WINDOW_START_MS + HOUR_MS)]),
    );
    assert_eq!(h.state(&read), "reconciled");

    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let own: Action = record(&json!({"tool": RESULT, "arguments": {"request_id": read}}));
    let classification = job_for(&output, &release, ProofPurpose::Classification);
    let output = h.prove(&classification, Outcome::Permit, &[&grant]);
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    for job in [&classification, &fresh] {
        assert_eq!(job.action, ProofAction::Disclose(read_action.clone()));
        assert_eq!(job.action_digest, read_action.digest());
        assert_ne!(job.action_digest, own.digest());
        assert!(job.facts.result_held);
        assert!(job.facts.event.is_none());
        assert!(offered_grants(job).contains(&(grant.clone(), false)));
    }
    let _ = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert_eq!(h.state(&release), "completed");

    let (change, _, change_action) = applied_create(&mut h, "call-create");
    let (outcome, output) =
        h.propose_call(1, "call-outcome", RESULT, json!({"request_id": change}));
    let job = job_for(&output, &outcome, ProofPurpose::Classification);
    assert_eq!(job.action, ProofAction::Disclose(change_action.clone()));
    assert_eq!(job.action_digest, change_action.digest());
    assert!(job.facts.result_held);
    assert!(job.facts.event.is_none());
    h.verify();
}

/// The until-revoked grant `grant-read` of `AGENT` for availability reads of `CALENDAR`,
/// written with the broker stopped, its origin an earlier read the owner denied; then an
/// availability read of `CALENDAR` on connection 1 permitted on that grant, dispatched and
/// answered with one busy hour, so it is `reconciled` with its result held. Returns the read.
/// No command makes such a grant: a read's card proposes `one_request` (R5-157). The grant's
/// window contains the read's, because a grant with no window covers no read; an availability
/// read asks for no fields, so the grant names none.
fn lasting_held(h: &mut Harness) -> String {
    let (origin, output) =
        h.propose_call(1, "call-0", AVAILABILITY, availability_params(&[CALENDAR]));

    let job = job_for(&output, &origin, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let _ = h.decide(&origin, "deny", Value::Null);
    let _ = h.quit();
    let epoch = h.read(|r| r.counters()).revocation_epoch;
    let grant = json!({
        "grant_id": "grant-read",
        "revision": 1,
        "agent_id": AGENT,
        "purpose": "Find a free hour.",
        "tools": [AVAILABILITY],
        "scope": {
            "calendars": [{"account_id": ACCOUNT, "calendar_id": CALENDAR}],
            "window": {"start": WINDOW_START, "end": WINDOW_END},
            "fields": null, "recipients": null, "send_updates": null
        },
        "term": {"kind": "until_revoked", "expires_at": null},
        "origin": {"request_id": origin, "approval_digest": format!("sha256:{}", "c".repeat(64))},
        "policy": {"profile_id": "careful", "version": 1},
        "revocation_epoch": epoch,
        "created_at": timestamp(h.now),
        "ended": null
    });
    h.write(vec![fabric_storage::Mutation::GrantInserted {
        grant: record(&grant),
    }]);
    h.advance(1_000);
    let _ = h.start();
    let _ = h.connect(1, AGENT);

    let (read, output) = h.propose_call(
        1,
        "call-read",
        AVAILABILITY,
        availability_params(&[CALENDAR]),
    );
    let job = job_for(&output, &read, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &["grant-read"]);
    let fresh = job_for(&output, &read, ProofPurpose::FreshPermit);
    let order = h.read_order(&fresh, &["grant-read"]);
    let _ = h.answer_read(
        &order,
        busy_answer(&[(CALENDAR, WINDOW_START_MS, WINDOW_START_MS + HOUR_MS)]),
    );
    assert_eq!(h.state(&read), "reconciled");
    read
}

/// B.4.1's row "source absent", R5-169: a read's result purged by the timer between the result
/// request's classification and its fresh proof is not released. The purge commits first in
/// the step; the fresh Permit is then handled in a `request.proof` commit that writes the
/// proof, the relied grant and the move to `undecided` (`result_not_held`), and no release.
/// The call is answered with that state and no result. The read rests on an until-revoked
/// grant, which the purge does not end, so the fence still holds at the fresh Permit. No
/// command makes such a grant: a read's card proposes `one_request` (R5-157), so the test
/// writes it with the broker stopped.
#[test]
fn a_result_purged_between_the_two_proofs_ends_undecided_result_not_held() {
    let mut h = Harness::new("release-purged", isabelle());
    h.setup();
    let read = lasting_held(&mut h);
    let due = h.held_row(&read).expect("the held result").3;

    let hold = u64::try_from(due).expect("a time") - h.now - 10_000;
    h.advance(hold);
    let _ = h.disconnect(1);
    let _ = h.connect(1, AGENT);
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &["grant-read"]);
    assert!(fresh.facts.result_held);
    h.advance(10_000);
    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &["grant-read"]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(
        rows_after(&h, head),
        vec![
            (
                "timer.result_purge".to_owned(),
                None,
                ops(&["held_result_purged"])
            ),
            (
                "request.proof".to_owned(),
                Some(release.clone()),
                ops(&NOTHING_RELEASED)
            ),
        ]
    );
    assert_eq!(h.state(&release), "undecided");
    assert_eq!(h.stored_cause(&release).as_deref(), Some("result_not_held"));
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    assert!(releases_of(&h, &read).is_empty());
    assert!(h.live_grants().contains(&"grant-read".to_owned()));
    h.verify();
}

/// The cause the held result of `read` was purged with, or `None` while it is held.
fn purge_cause(h: &Harness, read: &str) -> Option<String> {
    h.raw()
        .query_row(
            "SELECT purge_cause FROM held_results WHERE request_id = ?1",
            [read],
            |row| row.get(0),
        )
        .expect("the held result")
}

/// B.4.1, B.7.1, R5-159: a read held under a lasting grant is released in a `request.release`
/// commit of five operations: the proof, the relied grant, the release, the purge `released`
/// and the move to `completed`. The purge ends only the read's own one-request grant, and this
/// read has none, so no grant ends and the revocation epoch stays. The payload is gone, the
/// lasting grant is live with no end reason, the release names the read with that grant, and
/// the one answer frame carries the result. The read rests on an until-revoked grant written
/// with the broker stopped: no command makes one, because a read's card proposes `one_request`
/// (R5-157).
#[test]
fn a_read_released_under_a_lasting_grant_keeps_the_grant_live_and_raises_no_epoch() {
    let mut h = Harness::new("release-lasting", isabelle());
    h.setup();
    let read = lasting_held(&mut h);
    let payload = h.held_payload(&read).expect("the read holds its result");
    let result: Value = serde_json::from_str(&payload).expect("a JSON payload");
    let held = held_result_id(&h, &read);
    let (release, fresh) = permitted_release(&mut h, "call-result", &read, &["grant-read"]);
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();
    let done = proof_done(&fresh, Outcome::Permit, &["grant-read"]);
    let proof = proof_id(&done);
    let output = h.prove_with(done);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(
        rows_after(&h, head),
        vec![(
            "request.release".to_owned(),
            Some(release.clone()),
            ops(&READ_RELEASE_LASTING)
        )]
    );
    assert_eq!(h.state(&release), "completed");
    assert_eq!(purge_cause(&h, &read).as_deref(), Some("released"));
    assert_eq!(h.held_payload(&read), None);
    assert_eq!(grant_record(&h, "grant-read")["ended"], Value::Null);
    assert!(h.live_grants().contains(&"grant-read".to_owned()));
    assert_eq!(revocation_epoch(&h), epoch);
    assert_eq!(
        releases_of(&h, &read),
        vec![(
            release.clone(),
            "availability".to_owned(),
            proof,
            json!(["grant-read"]),
            Some(held),
            None
        )]
    );
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &result);
    assert_eq!(lines(&output), vec![(1, line)]);
    h.verify();
}

/// Two result requests for one read in flight at once, under the read's one-request grant: both
/// are classified while the result is held and wait for their fresh proofs. The first one's
/// Permit releases the result, ends the read's grant `consumed` and raises the revocation epoch.
/// The second one's Permit, proved before that, is then discarded by the fence and proved
/// again, on facts whose relied grant has ended and that hold no result; answered as the theory
/// would (a block on the relied grant), the request ends `blocked`. The second request never
/// writes `request.release`, the read has one release, and the second call's answer carries a
/// null result.
#[test]
fn a_second_result_request_in_flight_never_releases_a_read_the_first_released() {
    let mut h = Harness::new("release-two", isabelle());
    let (read, first, second, again, head) = two_in_flight(&mut h);
    let output = h.prove(&again, Outcome::Block, &[]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&second), "blocked");
    assert_null_answer(&output, &second, "blocked");
    assert_one_release(&h, head, &read, &first, &second);
    h.verify();
}

/// The race of the test before, with the second request's proof started again answered by
/// Permits the theory would not give. A Permit that names the read's ended grant fails the
/// grant's validity now, so it is discarded and proved again, and nothing is sent. A Permit
/// that names no grant does not fit a read's release, so the request ends `undecided`
/// (`release_not_authorizable`). Neither reaches the release commit: the second request never
/// writes `request.release`, the read has one release, and the second call's answer carries a
/// null result.
#[test]
fn a_permitted_second_result_request_never_releases_a_read_the_first_released() {
    let mut h = Harness::new("release-two-permit", isabelle());
    let (read, first, second, again, head) = two_in_flight(&mut h);
    let grant = relied(&again).remove(0);
    let output = h.prove(&again, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert!(
        output.agent.is_empty(),
        "the Permit on an ended grant was answered"
    );
    assert_eq!(h.state(&second), "proving_fresh_permit");
    let third = job_for(&output, &second, ProofPurpose::FreshPermit);
    assert!(!third.facts.result_held);
    let output = h.prove(&third, Outcome::Permit, &[]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&second), "undecided");
    assert_eq!(
        h.stored_cause(&second).as_deref(),
        Some("release_not_authorizable")
    );
    assert_null_answer(&output, &second, "undecided");
    assert_one_release(&h, head, &read, &first, &second);
    h.verify();
}

/// Sets up two result requests c1 and c2 for one read held under its one-request grant, both
/// brought to `proving_fresh_permit`; releases the result to c1 and delivers c2's Permit proved
/// before that, which the fence discards. Returns the read, c1, c2, c2's proof started again
/// and the ledger head taken before c1's release.
fn two_in_flight(h: &mut Harness) -> (String, String, String, ProofJob, i64) {
    h.setup();
    let (read, grant, result) = held_availability(h, 1, "call-read");
    let (first, first_fresh) = permitted_release(h, "call-c1", &read, &[&grant]);
    let (second, second_fresh) = permitted_release(h, "call-c2", &read, &[&grant]);
    let head = h.ledger_head();
    let epoch = revocation_epoch(h);

    let output = h.prove(&first_fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&first), "completed");
    assert_eq!(revocation_epoch(h), epoch + 1);
    let line = answer_line_of(h, "call-c1", RESULT, &first, &result);
    assert_eq!(lines(&output), vec![(1, line)]);

    let output = h.prove(&second_fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert!(output.agent.is_empty(), "the discarded Permit was answered");
    assert_eq!(h.state(&second), "proving_fresh_permit");
    let again = job_for(&output, &second, ProofPurpose::FreshPermit);
    assert_eq!(relied(&again), vec![grant.clone()]);
    assert!(offered_grants(&again).contains(&(grant.clone(), true)));
    assert!(!again.facts.result_held);
    (read, first, second, again, head)
}

/// The one frame of `output` answers call c2 with `second` in `state` and a null result.
fn assert_null_answer(output: &Output, second: &str, state: &str) {
    let sent = lines(output);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let frame: Value = serde_json::from_str(&sent[0].1).expect("a JSON frame");
    assert_eq!(frame["id"], json!("call-c2"));
    assert_eq!(frame["result"]["request"]["request_id"], json!(second));
    assert_eq!(frame["result"]["request"]["status"]["state"], json!(state));
    assert_eq!(frame["result"]["result"], Value::Null);
}

/// No row after `head` is a `request.release` of `second`, and `read` has exactly one release,
/// made by `first`.
fn assert_one_release(h: &Harness, head: i64, read: &str, first: &str, second: &str) {
    assert!(
        rows_after(h, head)
            .iter()
            .all(|(kind, correlation, _)| kind != "request.release"
                || correlation.as_deref() != Some(second)),
        "the second request released"
    );
    let releases = releases_of(h, read);
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].0, first);
}

/// B.5.1 VC4, R5-166: a read is a source only while its held result exists. A result request
/// for a read waiting for its card, one denied, one whose order is in flight, one waiting to
/// retry after its order was stopped and one the provider refused ends `terminal_failure`
/// (`invalid_arguments`) at validation with VC4's sentence: nothing is proved and its one frame
/// carries a null result. Once the read in flight stores its answer, a new result request for
/// it is classified with `result_held` true, so the refusals came from the missing held result.
#[test]
fn a_read_that_holds_no_result_is_refused_at_validation() {
    let mut h = Harness::new("release-vc4-read", isabelle());
    h.setup();
    let params = || availability_params(&[CALENDAR]);
    let (pending, output) = h.propose_call(1, "call-pending", AVAILABILITY, params());
    let job = job_for(&output, &pending, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (denied, output) = h.propose_call(1, "call-denied", AVAILABILITY, params());
    let job = job_for(&output, &denied, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let _ = h.decide(&denied, "deny", Value::Null);
    let (retrying, _, order) = h.dispatched_read(1, "call-retrying", AVAILABILITY, params());
    let output = h.answer_read(&order, ReadAnswer::Stopped);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    let (refused, _, order) = h.dispatched_read(1, "call-refused", AVAILABILITY, params());
    let output = h.answer_read(
        &order,
        ReadAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }),
    );
    assert!(output.halt.is_none(), "{:?}", output.halt);
    let (dispatching, _, order) = h.dispatched_read(1, "call-dispatching", AVAILABILITY, params());
    for (n, (target, state)) in [
        (&pending, "pending_approval"),
        (&denied, "denied"),
        (&dispatching, "dispatching"),
        (&retrying, "retry_wait"),
        (&refused, "terminal_failure"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(h.state(target), state);
        let sentence = refused_release(&mut h, &format!("call-result-{n}"), target);
        assert_eq!(sentence, "No result is held for that request.", "{state}");
        assert_eq!(h.held_row(target), None, "{state}");
    }

    let output = h.answer_read(
        &order,
        busy_answer(&[(CALENDAR, WINDOW_START_MS, WINDOW_START_MS + HOUR_MS)]),
    );
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&dispatching), "reconciled");
    let (release, output) = h.propose_call(
        1,
        "call-result-held",
        RESULT,
        json!({"request_id": dispatching}),
    );
    let job = job_for(&output, &release, ProofPurpose::Classification);
    assert!(job.facts.result_held);
    h.verify();
}
