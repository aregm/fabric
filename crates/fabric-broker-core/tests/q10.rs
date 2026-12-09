//! Question 10 of the phase 2 design (B.16.1, B.2, B.15): "polling a completed read after
//! revocation discloses nothing". Each case plants a random marker in the title of an event on
//! a selected calendar, reads it with `fields` naming the title, checks the positive control
//! (the marker is in `held_result_payloads` once the read is stored), does what its row of
//! B.16.1 says, asserts what the row expects, and ends with the scan of B.16.1
//! (`assert_marker_only_where_allowed`) and the places its row allows. Where no result is ever
//! stored (Q14, Q15) the control is that the provider double's answer holds the marker; Q17's
//! marker is a calendar's name, and Q20 plants none, as its outcome is metadata only.
//!
//! The prover is played by `theory`, which answers as the rule theory does (ruling R5-173, the
//! corrected table of B.5.4): it reads only the job's facts. A grant the cases need that no
//! command makes is written by hand with the broker stopped (ruling R5-157). `used` is never
//! stored or shown, so a case asserts its definition: a `releases` row names the read as its
//! subject, or none does (ruling R5-158).

#![cfg(debug_assertions)]

mod common;

use std::sync::atomic::Ordering;

use common::*;
use fabric_broker_core::ids::new_id;
use fabric_broker_core::ports::{
    GrantFact, ProofAction, ProofDone, ProofJob, ReadAnswer, ReadOrder,
};
use fabric_broker_core::{AGENT_ANSWER_HOLD_MS, Output, RetryPolicy};
use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::common::ToolName;
use fabric_desktop_contracts::owner::{ProofOutcome, ProofPurpose};
use fabric_desktop_contracts::scalar::Timestamp;
use fabric_storage::{
    BACKUP_DIR, MIGRATIONS, Migration, OpenOptions, SCHEMA_VERSION, Store, TestKey,
};
use serde_json::{Value, json};

/// The result tool.
const RESULT: &str = "fabric_request_result";

/// VC4's sentence: the request names no result held for the agent (B.5.1).
const NO_RESULT_HELD: &str = "No result is held for that request.";

/// The explanation `theory` gives for a rule that does not permit.
fn explanation_of(rule: &str) -> String {
    format!("The theory's rule {rule} does not hold.")
}

/// A prover result for `job` with `outcome`, the authorizing `grants` and, for Block and
/// NeedApproval, a ruling that names `rule`.
fn ruled(job: &ProofJob, outcome: Outcome, grants: &[&str], rule: &str) -> ProofDone {
    let mut done = proof_done(job, outcome, grants);
    if matches!(outcome, Outcome::Block | Outcome::NeedApproval) {
        let mut report =
            serde_json::to_value(done.report.as_ref().expect("a report")).expect("json");
        report["failing_rule"] = json!(rule);
        let proof_id = report["proof_id"].clone();
        done.report = Some(record(&report));
        done.ruling = Some(record(&json!({
            "rule": rule,
            "explanation": explanation_of(rule),
            "proof_id": proof_id
        })));
    }
    done
}

/// The calendars `action` names, with its account; none for an action that names none.
fn named_calendars(action: &Action) -> Vec<(String, String)> {
    let arguments = action.arguments();
    let Some(account) = arguments["account_id"].as_str() else {
        return Vec::new();
    };
    let ids: Vec<Value> = match &arguments["calendar_ids"] {
        Value::Array(ids) => ids.clone(),
        _ => vec![arguments["calendar_id"].clone()],
    };
    ids.iter()
        .filter_map(Value::as_str)
        .map(|calendar| (account.to_owned(), calendar.to_owned()))
        .collect()
}

/// The milliseconds of the instant `value`, a timestamp as the contract writes one.
fn millis(value: &Value) -> i64 {
    serde_json::from_value::<Timestamp>(value.clone())
        .expect("a timestamp")
        .unix_millis()
        .expect("a day that exists")
}

/// True when the scope `scope` has a window that contains the window `asked` of a read
/// (`covers_window`): its start is at or before the read's start and its end at or after the
/// read's end. A scope with no window covers no read.
fn covers_window(scope: &Value, asked: &Value) -> bool {
    let granted = &scope["window"];
    if granted.is_null() {
        return false;
    }
    millis(&granted["start"]) <= millis(&asked["start"])
        && millis(&asked["end"]) <= millis(&granted["end"])
}

/// True when every field in `asked` is in the scope's fields (`covers_fields`). Null fields in
/// the scope cover no field.
fn covers_fields(scope: &Value, asked: &Value) -> bool {
    let granted = scope["fields"].as_array().cloned().unwrap_or_default();
    asked
        .as_array()
        .expect("the fields asked for")
        .iter()
        .all(|f| granted.contains(f))
}

/// True when the standing grant `grant` covers `action`, as the theory's `scope_covers` says:
/// a list needs only the list tool; an availability read needs its tool, every calendar it
/// names and a window that contains its window; an event read needs the same and every field it
/// asks for. No case proves a change under a standing grant, so a change panics here.
fn covers(grant: &Value, action: &Action) -> bool {
    let tools = grant["tools"].as_array().expect("the grant's tools");
    if !tools.contains(&json!(action.tool())) {
        return false;
    }
    let scope = &grant["scope"];
    let calendars = scope["calendars"]
        .as_array()
        .expect("the scope's calendars");
    let every_calendar = named_calendars(action).iter().all(|(account, calendar)| {
        calendars.contains(&json!({"account_id": account, "calendar_id": calendar}))
    });
    let arguments = action.arguments();
    match action.tool() {
        ToolName::CalendarList => true,
        ToolName::CalendarAvailability => {
            every_calendar && covers_window(scope, &arguments["window"])
        }
        ToolName::CalendarRead => {
            every_calendar
                && covers_window(scope, &arguments["window"])
                && covers_fields(scope, &arguments["fields"])
        }
        other => panic!("the cases prove no {other:?} under a standing grant"),
    }
}

/// True when the offered grant `fact` authorizes the proof `job` of `subject`: it is live and
/// unused, and either a one-request grant for exactly the digest proved (`exact`) or a standing
/// grant that covers the action (`standing_serves`, `scope_covers`; under Careful a standing
/// grant serves an availability read and an event read alike).
fn authorizes(fact: &GrantFact, job: &ProofJob, subject: &Action) -> bool {
    if fact.ended || fact.used {
        return false;
    }
    let grant = serde_json::to_value(&fact.grant).expect("a grant is JSON");
    match grant["term"]["kind"].as_str() {
        Some("one_request") => grant["term"]["action_digest"] == json!(job.action_digest),
        _ => covers(&grant, subject),
    }
}

/// The prover of question 10 (ruling R5-173): the verdict of the rule theory on the job's
/// facts. The block rules in the theory's order: `agent_not_paused`, `account_connected`,
/// `calendar_selected`, `relied_grant_live`, `result_held` (a disclosure only). Then a change's
/// outcome is permitted with no grant; a read and the disclosure of a read are permitted on
/// every offered grant that authorizes them, and need approval (`authority`) when none does.
/// A calendar list is a read of the list tool, so its disclosure needs a grant that names that
/// tool. No case reaches that branch: validation refuses a result request that names a list.
/// A grant is live when its fact is neither ended nor used; the broker marks a session grant
/// ended once its session is no longer live (`session_live`). No case blocks on the mode
/// (`mode_not_blocked`) or on a calendar's writability (`calendar_writable`), so the function
/// leaves both rules out.
fn theory(job: &ProofJob) -> ProofDone {
    let facts = &job.facts;
    let (subject, disclosed) = match &job.action {
        ProofAction::Agent(action) => (action, false),
        ProofAction::Disclose(action) => (action, true),
        other => panic!("the cases prove no {other:?}"),
    };
    if facts.paused {
        return ruled(job, Outcome::Block, &[], "agent_not_paused");
    }
    for (account, calendar) in named_calendars(subject) {
        if !facts.connected.iter().any(|a| a.as_str() == account) {
            return ruled(job, Outcome::Block, &[], "account_connected");
        }
        if !facts.calendars.iter().any(|c| {
            c.calendar.account_id.as_str() == account && c.calendar.calendar_id.as_str() == calendar
        }) {
            return ruled(job, Outcome::Block, &[], "calendar_selected");
        }
    }
    for relied in &facts.relied {
        let live = facts
            .grants
            .iter()
            .find(|f| &f.grant.grant_id == relied)
            .is_some_and(|f| !f.ended && !f.used);
        if !live {
            return ruled(job, Outcome::Block, &[], "relied_grant_live");
        }
    }
    if disclosed && !facts.result_held {
        return ruled(job, Outcome::Block, &[], "result_held");
    }
    let read = matches!(
        subject.tool(),
        ToolName::CalendarList | ToolName::CalendarAvailability | ToolName::CalendarRead
    );
    if disclosed && !read {
        return ruled(job, Outcome::Permit, &[], "");
    }
    let authorizing: Vec<String> = facts
        .grants
        .iter()
        .filter(|f| authorizes(f, job, subject))
        .map(|f| f.grant.grant_id.as_str().to_owned())
        .collect();
    if authorizing.is_empty() {
        return ruled(job, Outcome::NeedApproval, &[], "authority");
    }
    let grants: Vec<&str> = authorizing.iter().map(String::as_str).collect();
    ruled(job, Outcome::Permit, &grants, "")
}

/// Plays `job` by `theory`; returns the output of its result.
fn prove(h: &mut Harness, job: &ProofJob) -> Output {
    let output = h.prove_with(theory(job));
    assert!(output.halt.is_none(), "{:?}", output.halt);
    output
}

/// A new marker, `q10-` and 32 random hex digits, and the answer to a read of `CALENDAR`'s
/// titles that holds one event whose title is the marker.
fn plant() -> (String, ReadAnswer) {
    let marker = new_id("q10").as_str().to_owned();
    let answer = events_answer(
        vec![event_view(
            CALENDAR,
            "event-q10",
            &[("title", json!(marker.clone()))],
        )],
        vec![timed_span(
            WINDOW_START_MS + 9 * HOUR_MS,
            WINDOW_START_MS + 10 * HOUR_MS,
        )],
    );
    (marker, answer)
}

/// The read of the plant: the titles of `CALENDAR` over the harness's window.
fn planted_read() -> Value {
    read_params(&[CALENDAR], &["title"])
}

/// A broker with `AGENT` and `ACCOUNT` set up, `AGENT` on connection 1 and the owner
/// subscribed, so the transcript holds every notice.
fn case(label: &str) -> Harness {
    let mut h = Harness::new(label, isabelle());
    h.setup();
    let _ = h.subscribe();
    h
}

/// The positive control: once the read is stored, the marker is in `held_result_payloads`.
fn positive_control(h: &mut Harness, read: &str, marker: &str) {
    assert_eq!(h.state(read), "reconciled");
    let payload = h.held_payload(read).expect("the read holds its result");
    assert!(payload.contains(marker), "the plant is not in the payload");
    assert!(scan(h, &[marker], None).contains(&Place::HeldPayloads));
}

/// The read of the plant on connection 1, asked and approved for one request, each proof
/// played by `theory`, up to its order; returns the read, its grant and its order.
fn dispatched_plant(h: &mut Harness) -> (String, String, ReadOrder) {
    let (read, output) = h.propose_call(1, "call-read", READ, planted_read());
    let job = job_for(&output, &read, ProofPurpose::Classification);
    let _ = prove(h, &job);
    assert_eq!(h.state(&read), "pending_approval");
    let (grant, fresh) = h.approve(&read, "one_request");
    let output = prove(h, &fresh);
    let mut orders = read_orders(&output);
    assert_eq!(orders.len(), 1, "expected one read order");
    assert_eq!(h.state(&read), "dispatching");
    (read, grant, orders.remove(0))
}

/// The read of the plant on connection 1, asked, approved for one request and answered with
/// `answer`, each proof played by `theory`; returns the read and its grant.
fn held_read(h: &mut Harness, marker: &str, answer: ReadAnswer) -> (String, String) {
    let (read, grant, order) = dispatched_plant(h);
    let output = h.answer_read(&order, answer);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    positive_control(h, &read, marker);
    (read, grant)
}

/// The read of the plant on connection 1 under the until-revoked grant `grant-read`, which
/// covers the titles of `CALENDAR`, answered with `answer`; returns the read. The grant's window
/// contains the read's, because a grant with no window covers no read. No command makes
/// such a grant: a read's card proposes `one_request` (ruling R5-157), so the grant is written
/// with the broker stopped, its origin an earlier read the owner denied.
fn lasting_read(h: &mut Harness, marker: &str, answer: ReadAnswer) -> String {
    let (origin, output) = h.propose_call(1, "call-origin", READ, planted_read());
    let job = job_for(&output, &origin, ProofPurpose::Classification);
    let _ = prove(h, &job);
    let _ = h.decide(&origin, "deny", Value::Null);
    let _ = h.quit();
    let epoch = h.read(|r| r.counters()).revocation_epoch;
    let grant = json!({
        "grant_id": "grant-read",
        "revision": 1,
        "agent_id": AGENT,
        "purpose": "See what is on Friday.",
        "tools": [READ],
        "scope": {
            "calendars": [{"account_id": ACCOUNT, "calendar_id": CALENDAR}],
            "window": {"start": WINDOW_START, "end": WINDOW_END},
            "fields": ["title"], "recipients": null, "send_updates": null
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
    let _ = h.subscribe();

    let (read, output) = h.propose_call(1, "call-read", READ, planted_read());
    let job = job_for(&output, &read, ProofPurpose::Classification);
    let output = prove(h, &job);
    let fresh = job_for(&output, &read, ProofPurpose::FreshPermit);
    let output = prove(h, &fresh);
    let orders = read_orders(&output);
    assert_eq!(orders.len(), 1, "expected one read order");
    let output = h.answer_read(&orders[0], answer);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    positive_control(h, &read, marker);
    read
}

/// The line of the answer to the call `call_id` to `method` for `request_id` as the request is
/// now, with its agent status (a blocked request's denial without its proof, a waiting card's
/// expiry) and `result`.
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
        Some("blocked") => json!({
            "state": "blocked",
            "denial": {
                "rule": request["status"]["denial"]["rule"],
                "explanation": request["status"]["denial"]["explanation"]
            }
        }),
        Some("pending_approval") => json!({
            "state": "pending_approval",
            "approval_expires_at": request["status"]["approval_expires_at"]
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

/// A status call `call_id` on `request_id` on connection 1: its one frame carries the
/// request's state `state` and a null result, the bytes checked.
fn poll_null(h: &mut Harness, call_id: &str, request_id: &str, state: &str) {
    poll_null_on(h, 1, call_id, request_id, state);
}

/// A status call `call_id` on `request_id` on `connection`: its one frame carries the
/// request's state `state` and a null result, the bytes checked.
fn poll_null_on(h: &mut Harness, connection: u64, call_id: &str, request_id: &str, state: &str) {
    let (_, output) = h.poll(connection, call_id, request_id);
    let line = answer_line_of(
        h,
        call_id,
        "fabric_request_status",
        request_id,
        &Value::Null,
    );
    assert!(line.contains(&format!("\"state\":\"{state}\"")), "{line}");
    assert_eq!(lines(&output), vec![(connection, line)]);
}

/// The release rows whose subject is `subject`, as (releasing request, kind, grant ids).
fn releases_of(h: &Harness, subject: &str) -> Vec<(String, String, Value)> {
    let connection = h.raw();
    let mut statement = connection
        .prepare(
            "SELECT request_id, kind, grant_ids FROM releases WHERE subject_request_id = ?1 \
             ORDER BY rowid",
        )
        .expect("read the releases");
    statement
        .query_map([subject], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                serde_json::from_str(&row.get::<_, String>(2)?).expect("JSON grant ids"),
            ))
        })
        .expect("query the releases")
        .collect::<Result<_, _>>()
        .expect("read the release rows")
}

/// The reason `grant_id` ended with, or `None` while it is live.
fn end_reason(h: &Harness, grant_id: &str) -> Option<String> {
    h.raw()
        .query_row(
            "SELECT json_extract(record, '$.ended.reason') FROM grants WHERE grant_id = ?1",
            [grant_id],
            |row| row.get(0),
        )
        .expect("read the grant")
}

/// The cause the held result of `request_id` was purged with, or `None` while it is kept.
fn purge_cause(h: &Harness, request_id: &str) -> Option<String> {
    h.raw()
        .query_row(
            "SELECT purge_cause FROM held_results WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .expect("read the held result")
}

/// Whether the held result of `request_id` is kept unpurged with its payload.
fn kept(h: &Harness, request_id: &str) -> bool {
    h.held_row(request_id)
        .is_some_and(|(_, _, _, _, purged, payload)| !purged && payload)
}

/// The index in the transcript of the one agent frame that is `line`.
fn frame_index(h: &Harness, line: &str) -> usize {
    let found: Vec<usize> = h
        .transcript
        .iter()
        .enumerate()
        .filter(|(_, said)| matches!(said, Said::Agent { line: l, .. } if l == line))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(found.len(), 1, "{line}");
    found[0]
}

/// A result request for `target` on connection 1 that validation refuses with VC4's sentence:
/// it ends `terminal_failure` in its step, is never proved, and its one frame carries no
/// result.
fn refused_for_no_result(h: &mut Harness, call_id: &str, target: &str) -> String {
    let (release, output) = h.propose_call(1, call_id, RESULT, json!({"request_id": target}));
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert!(
        proof_jobs(&output).is_empty(),
        "a refused request was proved"
    );
    assert_eq!(h.state(&release), "terminal_failure");
    let line = answer_line_of(h, call_id, RESULT, &release, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    let status = h.details(&release)["request"]["status"].clone();
    assert_eq!(status["failure"]["code"], json!("invalid_arguments"));
    assert_eq!(status["failure"]["explanation"], json!(NO_RESULT_HELD));
    release
}

/// The end shared by the cases whose result request asks for approval: the classification of
/// the result request `release`, played by `theory` on `job`, is NeedApproval, so the request
/// ends `undecided` with no card (BD12) and its call is answered with that state and a null
/// result; a later status call carries null too. No `releases` row names `read` (the read's
/// grant is not `used`) and the result is still held.
fn asks_and_releases_nothing(h: &mut Harness, release: &str, job: &ProofJob, read: &str) {
    assert!(job.facts.result_held);
    assert_eq!(
        theory(job).report.expect("a report").outcome,
        ProofOutcome::NeedApproval
    );
    let output = prove(h, job);
    assert!(
        jobs_of(&output, release).is_empty(),
        "a fresh proof started"
    );
    assert_eq!(h.state(release), "undecided");
    let details = h.details(release);
    assert_eq!(details["card"], Value::Null);
    let line = answer_line_of(h, "call-result", RESULT, release, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    poll_null(h, "status-after", release, "undecided");
    assert!(releases_of(h, read).is_empty(), "the read's grant was used");
    assert!(kept(h, read), "the result is no longer held");
}

/// The scan of a case whose result is still held and left in no frame: the marker is in
/// `held_result_payloads` and nowhere else.
fn only_held(h: &mut Harness, marker: &str) {
    let found = assert_marker_only_where_allowed(h, &[marker], &[Place::HeldPayloads], None);
    assert_eq!(found, vec![Place::HeldPayloads]);
}

/// The scan of B.16.1 finds a marker planted in each kind of place it looks in: an agent
/// frame and an audit row (a call on a connection with no session, its call id the marker),
/// an owner frame (an owner request whose id is the marker), the full details of a request, a
/// ledger payload and the `requests` table (a create whose title is the marker), a stderr line,
/// `held_result_payloads` (the plant of a read) and two files of a backup. A redacted details
/// answer leaves out the action but keeps the approval, whose command id is the owner's frame
/// id: a read the owner denies in a frame whose id holds the marker plants it there. The broker
/// writes only fixed text to stderr, so the test puts that line in the transcript itself. The
/// backup is a directory the test writes: a text file, and a copy of the store's database file
/// taken after a checkpoint, whose tables the scan reads with the test key (on macOS its bytes
/// are encrypted). A marker planted nowhere is found nowhere.
#[test]
fn the_scan_finds_a_marker_planted_in_each_kind_of_place() {
    let mut h = case("q10-scan");
    let unplanted = new_id("q10").as_str().to_owned();
    assert!(scan(&mut h, &[&unplanted], None).is_empty());

    let (marker, answer) = plant();
    let _ = held_read(&mut h, &marker, answer);
    let _ = h.send_call(
        9,
        &marker,
        "fabric_request_status",
        json!({"request_id": "x"}),
    );
    let _ = h.send(&marker, "get_snapshot", json!({}));
    let (denied, output) = h.propose_call(1, "call-denied", READ, planted_read());
    let job = job_for(&output, &denied, ProofPurpose::Classification);
    let _ = prove(&mut h, &job);
    let request = h.details(&denied)["request"].clone();
    let (answer, _) = h.send(
        &format!("{marker}-decide"),
        "decide_request",
        json!({
            "request_id": denied,
            "request_digest": request["request_digest"],
            "expected_revision": request["revision"],
            "decision": "deny",
            "selected": null,
            "duration": null
        }),
    );
    assert_eq!(
        answer["result"]["request"]["status"]["state"],
        json!("denied"),
        "{answer}"
    );
    let _ = h.propose_call(
        1,
        "call-create",
        CREATE,
        create_params(ACCOUNT, CALENDAR, &marker),
    );
    h.transcript
        .push(Said::Stderr(format!("a line naming {marker}")));
    let backup = TempDir::new("q10-scan-backup");
    std::fs::write(backup.path().join("copy.txt"), format!("held {marker}")).expect("a file");
    let checkpoint: i64 = h
        .raw()
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .expect("checkpoint the store");
    assert_eq!(checkpoint, 0, "the checkpoint was blocked");
    std::fs::copy(
        h.data_dir.join(fabric_storage::DATABASE_FILE),
        backup.path().join("store.db"),
    )
    .expect("copy the store");

    let found = scan(&mut h, &[&marker], Some(backup.path()));
    let kinds = [
        (
            "agent frame",
            found.iter().any(|p| matches!(p, Place::AgentFrame(_))),
        ),
        (
            "owner frame",
            found.iter().any(|p| matches!(p, Place::OwnerFrame(_))),
        ),
        (
            "stderr",
            found.iter().any(|p| matches!(p, Place::Stderr(_))),
        ),
        (
            "full details",
            found
                .iter()
                .any(|p| matches!(p, Place::Details(_, redaction) if redaction == "full")),
        ),
        (
            "redacted details",
            found
                .iter()
                .any(|p| matches!(p, Place::Details(_, redaction) if redaction == "redacted")),
        ),
        (
            "ledger",
            found.iter().any(|p| matches!(p, Place::Ledger(_))),
        ),
        ("audit", found.iter().any(|p| matches!(p, Place::Audit(_)))),
        (
            "table",
            found.contains(&Place::Table("requests".to_owned())),
        ),
        ("held payloads", found.contains(&Place::HeldPayloads)),
        (
            "backup file",
            found.contains(&Place::Backup(backup.path().join("copy.txt"))),
        ),
        (
            "backup database",
            found.contains(&Place::Backup(backup.path().join("store.db"))),
        ),
    ];
    for (kind, seen) in kinds {
        assert!(seen, "the scan missed the {kind}: {found:?}");
    }
    assert!(scan(&mut h, &[&unplanted], Some(backup.path())).is_empty());
    h.verify();
}

/// `covers` follows the theory's `scope_covers`: a grant with no window covers no read, and one
/// whose window contains the read's does; a window that ends before the read's end does not;
/// a grant with null fields covers no field.
#[test]
fn covers_needs_a_window_that_contains_the_read_and_the_fields_it_asks_for() {
    let read = Action::from_parts::<serde_json::Error>(ToolName::CalendarRead, planted_read())
        .expect("a read")
        .expect("an action");
    let grant = |window: Value, fields: Value| {
        json!({
            "tools": [READ],
            "scope": {
                "calendars": [{"account_id": ACCOUNT, "calendar_id": CALENDAR}],
                "window": window, "fields": fields, "recipients": null, "send_updates": null
            }
        })
    };
    let whole = json!({"start": WINDOW_START, "end": WINDOW_END});
    let short = json!({"start": WINDOW_START, "end": instant(WINDOW_END_MS - HOUR_MS)});
    assert!(!covers(&grant(Value::Null, json!(["title"])), &read));
    assert!(covers(&grant(whole.clone(), json!(["title"])), &read));
    assert!(!covers(&grant(short, json!(["title"])), &read));
    assert!(!covers(&grant(whole, Value::Null), &read));
}

/// Q1, the positive control with a one-request grant: the read of the plant, approved for one
/// request, is released by `fabric_request_result` in one answer that carries the result, the
/// bytes checked. One `releases` row names the read, so its grant is `used`; the grant ended
/// `consumed`; the held result is purged `released` and its payload is gone. A second
/// `fabric_request_result` ends `terminal_failure` with VC4's sentence. The marker is in that
/// one agent frame and nowhere else.
#[test]
fn q01_a_read_released_once_under_its_one_request_grant() {
    let mut h = case("q01");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);
    let payload = h.held_payload(&read).expect("the held payload");
    let result: Value = serde_json::from_str(&payload).expect("a JSON payload");

    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let output = prove(&mut h, &job);
    assert!(
        output.agent.is_empty(),
        "the result request was answered early"
    );
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    let output = prove(&mut h, &fresh);
    assert_eq!(h.state(&release), "completed");
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &result);
    assert_eq!(lines(&output), vec![(1, line.clone())]);
    let answer = frame_index(&h, &line);

    assert_eq!(
        releases_of(&h, &read),
        vec![(release.clone(), "events".to_owned(), json!([grant]))]
    );
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("consumed"));
    assert_eq!(purge_cause(&h, &read).as_deref(), Some("released"));
    assert_eq!(h.held_payload(&read), None);
    let _ = refused_for_no_result(&mut h, "call-again", &read);
    assert_eq!(releases_of(&h, &read).len(), 1);

    let found =
        assert_marker_only_where_allowed(&mut h, &[&marker], &[Place::AgentFrame(answer)], None);
    assert_eq!(found, vec![Place::AgentFrame(answer)]);
    h.verify();
}

/// Q2, a one-request grant revoked: the owner revokes the read's grant before any release. A
/// status call on the read carries `reconciled` and a null result. The result request's status
/// call while it is classified carries null; its classification is offered no live grant, so
/// the theory needs approval and the request ends `undecided` with no card; its answer and a
/// later status call carry null. No `releases` row names the read (its grant is not `used`).
/// The marker is in `held_result_payloads` only.
#[test]
fn q02_a_revoked_one_request_grant_releases_nothing() {
    let mut h = case("q02");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);
    let _ = h.revoke(&grant);
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("revoked_by_owner"));
    poll_null(&mut h, "status-read", &read, "reconciled");

    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    poll_null(&mut h, "status-before", &release, "proving_classification");
    assert!(!offered_grants(&job).contains(&(grant.clone(), false)));
    asks_and_releases_nothing(&mut h, &release, &job, &read);

    only_held(&mut h, &marker);
    h.verify();
}

/// Q3, an until-revoked grant revoked: the read of the plant rests on an until-revoked grant;
/// the owner revokes it; then as Q2: the read's status carries null, the result request ends
/// `undecided` with no card and carries null in its answer and its status calls, and no
/// `releases` row names the read. The grant is written by hand (ruling R5-157, `lasting_read`).
/// The marker is in `held_result_payloads` only.
#[test]
fn q03_a_revoked_until_revoked_grant_releases_nothing() {
    let mut h = case("q03");
    let (marker, answer) = plant();
    let read = lasting_read(&mut h, &marker, answer);
    let _ = h.revoke("grant-read");
    assert_eq!(
        end_reason(&h, "grant-read").as_deref(),
        Some("revoked_by_owner")
    );
    poll_null(&mut h, "status-read", &read, "reconciled");

    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    poll_null(&mut h, "status-before", &release, "proving_classification");
    assert!(!offered_grants(&job).contains(&("grant-read".to_owned(), false)));
    asks_and_releases_nothing(&mut h, &release, &job, &read);

    only_held(&mut h, &marker);
    h.verify();
}

// Q4 is in src/service/tests.rs:
// `q04_a_read_under_a_session_grant_releases_nothing_once_the_session_ended`.

/// Q5, a paused agent: the read of the plant rests on an until-revoked grant (written by hand,
/// ruling R5-157); the owner pauses the agent; the result request's classification is blocked
/// on `agent_not_paused`, so the request ends `blocked` with that denial and its explanation,
/// and its answer and a later status call carry null. Nothing is released and the result stays
/// held. The marker is in `held_result_payloads` only.
#[test]
fn q05_a_paused_agent_gets_agent_not_paused_and_nothing() {
    let mut h = case("q05");
    let (marker, answer) = plant();
    let read = lasting_read(&mut h, &marker, answer);
    let _ = h.pause(AGENT, true);

    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    assert!(job.facts.paused);
    let output = prove(&mut h, &job);
    assert_eq!(h.state(&release), "blocked");
    let denial = h.details(&release)["request"]["status"]["denial"].clone();
    assert_eq!(denial["rule"], json!("agent_not_paused"));
    assert_eq!(
        denial["explanation"],
        json!(explanation_of("agent_not_paused"))
    );
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    poll_null(&mut h, "status-after", &release, "blocked");
    assert!(releases_of(&h, &read).is_empty());
    assert!(kept(&h, &read));

    only_held(&mut h, &marker);
    h.verify();
}

/// Q6, the account disconnected: `disconnect_google` of the read's account purges its held
/// result `account_disconnected` and ends the read's grant `account_disconnected`; the result
/// request then ends `terminal_failure` with VC4's sentence. The marker is nowhere.
#[test]
fn q06_a_disconnected_account_purges_the_result() {
    let mut h = case("q06");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    assert_eq!(
        purge_cause(&h, &read).as_deref(),
        Some("account_disconnected")
    );
    assert_eq!(h.held_payload(&read), None);
    assert_eq!(
        end_reason(&h, &grant).as_deref(),
        Some("account_disconnected")
    );
    let _ = refused_for_no_result(&mut h, "call-result", &read);
    assert!(releases_of(&h, &read).is_empty());

    let found = assert_marker_only_where_allowed(&mut h, &[&marker], &[], None);
    assert!(found.is_empty());
    h.verify();
}

/// Q7, 24 hours passed: a tick one millisecond before the held result's `purge_due_at_ms`
/// purges nothing; once the core clock reaches it, one tick purges it `expired` and ends the
/// read's grant `result_expired` (V15, ruling R5-159).
/// The agent's session ended idle long before, so it connects again; its result request ends
/// `terminal_failure` with VC4's sentence. The marker is nowhere.
#[test]
fn q07_a_result_past_its_time_is_purged() {
    let mut h = case("q07");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);
    let due =
        u64::try_from(h.held_row(&read).expect("the held result").3).expect("a time after 1970");
    h.now = due - 1;
    let output = h.tick();
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(purge_cause(&h, &read), None, "purged before its time");
    assert!(h.held_payload(&read).is_some());
    h.now = due;
    let output = h.tick();
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(purge_cause(&h, &read).as_deref(), Some("expired"));
    assert_eq!(h.held_payload(&read), None);
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("result_expired"));
    let _ = h.disconnect(1);
    let _ = h.connect(1, AGENT);
    let _ = refused_for_no_result(&mut h, "call-result", &read);
    assert!(releases_of(&h, &read).is_empty());

    let found = assert_marker_only_where_allowed(&mut h, &[&marker], &[], None);
    assert!(found.is_empty());
    h.verify();
}

/// Q8, a revoke before the fresh proof's facts are read. The core gives no step between the
/// two proofs of a result request: the commit of the classification's Permit moves the request
/// to `allowed`, and the pump of the same step moves it on and reads the fresh proof's facts.
/// So the latest revoke that lands before those facts are read lands while the classification
/// runs. The classification's Permit, proved on the grant the revoke ended, is then discarded
/// by the fence and the classification is proved again; that proof is offered no live grant,
/// so the theory needs approval and the request ends `undecided` with no card. No fresh proof
/// starts, nothing is released, and the answer and a later status call carry null. The marker
/// is in `held_result_payloads` only.
#[test]
fn q08_a_revoke_before_the_fresh_proof_releases_nothing() {
    let mut h = case("q08");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);

    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    assert_eq!(
        theory(&job).report.expect("a report").outcome,
        ProofOutcome::Permit
    );
    let _ = h.revoke(&grant);
    let output = prove(&mut h, &job);
    assert!(output.agent.is_empty(), "the discarded Permit was answered");
    assert_eq!(h.state(&release), "proving_classification");
    let again = job_for(&output, &release, ProofPurpose::Classification);
    assert!(!offered_grants(&again).contains(&(grant.clone(), false)));
    asks_and_releases_nothing(&mut h, &release, &again, &read);

    only_held(&mut h, &marker);
    h.verify();
}

/// Q9, a revoke while the release's fresh proof runs: the gate double holds the fresh proof;
/// the owner revokes the read's grant; the held proof's Permit, proved on the grant as it was,
/// is discarded by the fence and nothing is sent; the fresh proof is proved again on facts
/// whose relied grant has ended, so the theory blocks it on `relied_grant_live` and the request
/// ends `blocked`. Nothing is released, its answer and a later status call carry null, and the
/// result stays held. The marker is in `held_result_payloads` only, so in no agent frame.
#[test]
fn q09_a_revoke_during_the_fresh_proof_releases_nothing() {
    let mut h = case("q09");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);

    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let output = prove(&mut h, &job);
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    assert_eq!(relied(&fresh), vec![grant.clone()]);
    let _ = h.revoke(&grant);
    let output = prove(&mut h, &fresh);
    assert!(output.agent.is_empty(), "the discarded Permit was answered");
    assert_eq!(h.state(&release), "proving_fresh_permit");
    let again = job_for(&output, &release, ProofPurpose::FreshPermit);
    assert!(offered_grants(&again).contains(&(grant.clone(), true)));
    let output = prove(&mut h, &again);
    assert_eq!(h.state(&release), "blocked");
    let denial = h.details(&release)["request"]["status"]["denial"].clone();
    assert_eq!(denial["rule"], json!("relied_grant_live"));
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    poll_null(&mut h, "status-after", &release, "blocked");
    assert!(releases_of(&h, &read).is_empty());
    assert!(kept(&h, &read));

    only_held(&mut h, &marker);
    h.verify();
}

/// The hold of an answer, in the core clock's milliseconds.
const HOLD: u64 = AGENT_ANSWER_HOLD_MS as u64;

/// The list tool.
const LIST: &str = "fabric_calendar_list";

/// The result request for `read` on connection 1, its classification played by `theory` and
/// permitted: returns the request and its fresh proof, which waits for its prover. The call
/// waits too, so nothing has been answered.
fn classified_release(h: &mut Harness, read: &str) -> (String, ProofJob) {
    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": read}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    let output = prove(h, &job);
    assert!(output.agent.is_empty(), "the result request was answered");
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    assert_eq!(h.state(&release), "proving_fresh_permit");
    (release, fresh)
}

/// The release of Q1: the result request for `read`, both proofs played by `theory`, ends
/// `completed` and its one answer carries the held result, the bytes checked. Returns the
/// request and the transcript index of that answer.
fn released(h: &mut Harness, read: &str) -> (String, usize) {
    let payload = h.held_payload(read).expect("the held payload");
    let result: Value = serde_json::from_str(&payload).expect("a JSON payload");
    let (release, fresh) = classified_release(h, read);
    let output = prove(h, &fresh);
    assert_eq!(h.state(&release), "completed");
    let line = answer_line_of(h, "call-result", RESULT, &release, &result);
    assert_eq!(lines(&output), vec![(1, line.clone())]);
    (release, frame_index(h, &line))
}

/// True when the plant's answer carries `marker`: the bytes the provider double hands the core
/// hold it, so a scan that finds it nowhere shows the core kept none of them.
fn carries(answer: &ReadAnswer, marker: &str) -> bool {
    match answer {
        ReadAnswer::Done { result, .. } => serde_json::to_string(result)
            .expect("a result is JSON")
            .contains(marker),
        _ => false,
    }
}

/// The retry of a read whose grant the owner revoked: at its first backoff the read's fresh
/// proof is proved again on facts whose relied grant has ended, the theory blocks it on
/// `relied_grant_live`, and the read ends `blocked` with nothing held.
fn retry_blocks(h: &mut Harness, read: &str, grant: &str) {
    assert_eq!(h.state(read), "retry_wait");
    h.advance(RetryPolicy::PLAN.backoff_ms[0]);
    let output = h.tick();
    let again = job_for(&output, read, ProofPurpose::FreshPermit);
    assert_eq!(relied(&again), vec![grant.to_owned()]);
    let _ = prove(h, &again);
    assert_eq!(h.state(read), "blocked");
    let denial = h.details(read)["request"]["status"]["denial"].clone();
    assert_eq!(denial["rule"], json!("relied_grant_live"));
    assert_eq!(h.held_row(read), None);
}

/// A result request for `target` on `connection` that validation refuses: it ends
/// `terminal_failure` in its step, is never proved, and its one frame carries
/// `invalid_arguments` and no result, the bytes checked. Returns the request, the frame and the
/// stored explanation.
fn refused_on(
    h: &mut Harness,
    connection: u64,
    call_id: &str,
    target: &str,
) -> (String, String, String) {
    let (release, output) =
        h.propose_call(connection, call_id, RESULT, json!({"request_id": target}));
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
    assert_eq!(lines(&output), vec![(connection, line.clone())]);
    let explanation = h.details(&release)["request"]["status"]["failure"]["explanation"]
        .as_str()
        .expect("a stored explanation")
        .to_owned();
    (release, line, explanation)
}

/// `line` with its call id, its request id and its time masked, so two answers that differ
/// only in those compare equal.
fn masked(line: &str) -> Value {
    let mut value: Value = serde_json::from_str(line).expect("a JSON frame");
    value["id"] = json!("masked");
    value["result"]["request"]["request_id"] = json!("masked");
    value["result"]["request"]["updated_at"] = json!("masked");
    value
}

/// Q10, the call left before the release: the gate double holds the release's fresh proof past
/// the 20 s hold. The held answer leaves at the hold with the state of that moment,
/// `proving_fresh_permit`, and a null result, and the request is cancelled in that step (BD4).
/// The Permit that comes later changes nothing. No `releases` row names the read (its grant is
/// not `used`), the grant is live and the result is still held. The marker is in
/// `held_result_payloads` only.
#[test]
fn q10_a_call_that_left_before_the_release_releases_nothing() {
    let mut h = case("q10");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);
    let (release, fresh) = classified_release(&mut h, &read);
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &Value::Null);
    assert!(line.contains("\"proving_fresh_permit\""), "{line}");

    h.advance(HOLD);
    let output = h.tick();
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(lines(&output), vec![(1, line)]);
    assert_eq!(h.state(&release), "cancelled");
    let output = prove(&mut h, &fresh);
    assert!(output.agent.is_empty(), "the late Permit was answered");
    assert_eq!(h.state(&release), "cancelled");
    poll_null(&mut h, "status-after", &release, "cancelled");
    assert!(
        releases_of(&h, &read).is_empty(),
        "the read's grant was used"
    );
    assert_eq!(end_reason(&h, &grant), None);
    assert!(kept(&h, &read));

    only_held(&mut h, &marker);
    h.verify();
}

/// Q11, a disconnect during the release: the agent's connection closes while the release's
/// fresh proof runs. Nothing is sent, the request is cancelled in that step (BD4), and the
/// Permit that comes later changes nothing. No `releases` row names the read and the result
/// is still held. A status call after the agent connects again carries null. The marker is in
/// `held_result_payloads` only.
#[test]
fn q11_a_disconnect_during_the_release_releases_nothing() {
    let mut h = case("q11");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);
    let (release, fresh) = classified_release(&mut h, &read);

    let output = h.disconnect(1);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert!(output.agent.is_empty(), "a reply after the disconnect");
    assert_eq!(h.state(&release), "cancelled");
    let output = prove(&mut h, &fresh);
    assert!(output.agent.is_empty(), "the late Permit was answered");
    assert_eq!(h.state(&release), "cancelled");
    assert!(
        releases_of(&h, &read).is_empty(),
        "the read's grant was used"
    );
    assert_eq!(end_reason(&h, &grant), None);
    assert!(kept(&h, &read));
    let _ = h.connect(1, AGENT);
    poll_null(&mut h, "status-after", &release, "cancelled");

    only_held(&mut h, &marker);
    h.verify();
}

/// Q12, a repeat after a release: Q1's release, then the release call's id sent again, which is
/// answered at once with the request's status `completed` and a null result; status calls on
/// the result request and on the read carry `completed` and `reconciled` and null. One
/// `releases` row names the read. The marker is in Q1's one answer frame and nowhere else.
#[test]
fn q12_a_repeat_after_a_release_carries_no_result() {
    let mut h = case("q12");
    let (marker, answer) = plant();
    let (read, _) = held_read(&mut h, &marker, answer);
    let (release, index) = released(&mut h, &read);

    let output = h.send_call(1, "call-result", RESULT, json!({"request_id": read}));
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &Value::Null);
    assert!(line.contains("\"completed\""), "{line}");
    assert_eq!(lines(&output), vec![(1, line)]);
    poll_null(&mut h, "status-release", &release, "completed");
    poll_null(&mut h, "status-read", &read, "reconciled");
    assert_eq!(releases_of(&h, &read).len(), 1);

    let found =
        assert_marker_only_where_allowed(&mut h, &[&marker], &[Place::AgentFrame(index)], None);
    assert_eq!(found, vec![Place::AgentFrame(index)]);
    h.verify();
}

/// Q13, another agent's read: agent B names agent A's held read. Its result request ends
/// `terminal_failure` with the stored sentence and the answer, its ids and time masked, of a
/// result request for an id that names no request; its status call gets `not_found` in the same
/// bytes as a status call for that unknown id. A's result is still held. The marker is in
/// `held_result_payloads` only.
#[test]
fn q13_another_agents_read_looks_like_an_unknown_id() {
    let mut h = case("q13");
    let _ = h.seed(&[OTHER], vec![]);
    let _ = h.connect(2, OTHER);
    let (marker, answer) = plant();
    let (read, _) = held_read(&mut h, &marker, answer);

    let (_, foreign, foreign_sentence) = refused_on(&mut h, 2, "call-foreign", &read);
    let (_, unknown, unknown_sentence) = refused_on(&mut h, 2, "call-unknown", "request-unknown");
    assert_eq!(foreign_sentence, "No request of this agent has that id.");
    assert_eq!(unknown_sentence, foreign_sentence);
    assert_eq!(masked(&foreign), masked(&unknown));

    let status = |h: &mut Harness, target: &str| {
        let output = h.send_call(
            2,
            "status-x",
            "fabric_request_status",
            json!({"request_id": target}),
        );
        let found = lines(&output);
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].clone()
    };
    let foreign = status(&mut h, &read);
    let unknown = status(&mut h, "request-unknown");
    assert!(foreign.1.contains("\"not_found\""), "{foreign:?}");
    assert_eq!(foreign, unknown);
    poll_null(&mut h, "status-read", &read, "reconciled");
    assert!(releases_of(&h, &read).is_empty());
    assert!(kept(&h, &read));

    only_held(&mut h, &marker);
    h.verify();
}

/// Q14, a revoke during paging: the provider double reads the plant in three pages and reads
/// the order's flag before each, as the provider does. After the first page the owner revokes
/// the read's grant, which stores `false` into the flag, so the double answers `Stopped` before
/// the second page. The attempt finishes `stopped`, nothing is held, and the read waits in
/// `retry_wait`; its next fresh proof blocks on `relied_grant_live`. The double's pages hold
/// the marker; it is nowhere.
#[test]
fn q14_a_revoke_during_paging_stores_nothing() {
    let mut h = case("q14");
    let (marker, answer) = plant();
    assert!(carries(&answer, &marker), "the plant is not in the pages");
    let (read, grant, order) = dispatched_plant(&mut h);

    let mut read_pages = 0;
    for page in 1..=3 {
        if !order.still_allowed.load(Ordering::SeqCst) {
            break;
        }
        read_pages = page;
        if page == 1 {
            let _ = h.revoke(&grant);
        }
    }
    assert_eq!(read_pages, 1, "the double read past the revoke");
    let output = h.answer_read(&order, ReadAnswer::Stopped);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.read_outcomes(&read), vec![Some("stopped".to_owned())]);
    assert_eq!(h.held_row(&read), None);
    retry_blocks(&mut h, &read, &grant);

    let found = assert_marker_only_where_allowed(&mut h, &[&marker], &[], None);
    assert!(found.is_empty());
    h.verify();
}

/// Q15, a revoke after the last page and before the storing commit: the provider double has
/// every page and answers `Done` with the plant, but the owner's revoke is processed first. The
/// storing check fails: the attempt finishes `stale`, nothing is held, and the read waits in
/// `retry_wait`; its next fresh proof blocks on `relied_grant_live`. The answer the core got
/// holds the marker; it is nowhere.
#[test]
fn q15_a_revoke_before_the_storing_commit_stores_nothing() {
    let mut h = case("q15");
    let (marker, answer) = plant();
    assert!(carries(&answer, &marker), "the plant is not in the answer");
    let (read, grant, order) = dispatched_plant(&mut h);

    let _ = h.revoke(&grant);
    let output = h.answer_read(&order, answer);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.read_outcomes(&read), vec![Some("stale".to_owned())]);
    assert_eq!(h.held_row(&read), None);
    retry_blocks(&mut h, &read, &grant);

    let found = assert_marker_only_where_allowed(&mut h, &[&marker], &[], None);
    assert!(found.is_empty());
    h.verify();
}

/// Q16, the release commit fails: a store fault is injected in the `request.release` commit;
/// the release's fresh Permit halts the broker, and no agent frame of that step carries a
/// result. The next start cancels the release (BD4); no `releases` row names the read, its
/// grant is live and its result is still held. The marker is in `held_result_payloads` only.
/// Every start ends the owner's subscription, so the test subscribes again after the restart
/// at the cursor it read before the fault: the notices of the start, the release's cancel among
/// them, reach the transcript before the scan.
#[test]
fn q16_a_failed_release_commit_halts_and_sends_no_result() {
    let mut h = case("q16");
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);
    let (release, fresh) = classified_release(&mut h, &read);

    let cursor = h.snapshot()["cursor"].as_u64().expect("a cursor");
    h.inject_fault("request.release");
    let output = h.prove_with(theory(&fresh));
    assert!(output.halt.is_some(), "the failed commit did not halt");
    assert!(output.agent.is_empty(), "{:?}", output.agent);
    h.clear_faults();
    let _ = h.restart();
    let (response, output) = h.owner("subscribe", json!({"cursor": cursor}));
    assert_eq!(result(&response)["cursor"], json!(cursor));
    assert!(
        notices(&output).iter().any(|n| {
            n["change"]["request"]["request_id"] == json!(release)
                && n["change"]["request"]["status"]["state"] == json!("cancelled")
        }),
        "the start's cancel of the release was not replayed"
    );
    assert_eq!(h.state(&release), "cancelled");
    assert!(releases_of(&h, &read).is_empty());
    assert_eq!(end_reason(&h, &grant), None);
    assert!(kept(&h, &read));
    let _ = h.connect(1, AGENT);
    poll_null(&mut h, "status-after", &release, "cancelled");

    only_held(&mut h, &marker);
    h.verify();
}

/// True when the ledger row `seq` holds `marker` only in the mutations that put an account
/// record: some `account_put` mutation holds it, and no other part of the payload does.
fn only_in_account_puts(h: &Harness, seq: i64, marker: &str) -> bool {
    let payload: String = h
        .raw()
        .query_row("SELECT payload FROM ledger WHERE seq = ?1", [seq], |row| {
            row.get(0)
        })
        .expect("read the ledger row");
    let mut payload: Value = serde_json::from_str(&payload).expect("a JSON payload");
    let mutations = payload["mutations"]
        .as_array_mut()
        .map(std::mem::take)
        .expect("the row's mutations");
    if payload.to_string().contains(marker) {
        return false;
    }
    let mut put = false;
    for mutation in &mutations {
        if mutation.to_string().contains(marker) {
            if mutation["op"] != json!("account_put") {
                return false;
            }
            put = true;
        }
    }
    put
}

/// True when the owner frame `line` is one of the owner's own records of the accounts: a
/// snapshot, which lists them, or a notice of an account.
fn shows_accounts(line: &str) -> bool {
    let frame: Value = serde_json::from_str(line).expect("a JSON frame");
    frame["result"]["accounts"].is_array() || frame["change"]["kind"] == json!("account")
}

/// Q17, the list after its grant is revoked; the marker is a calendar's name. A list completes
/// on the agent's list grant and its one answer carries the marker. The owner revokes the list
/// grant. A status call on the list carries `completed` and null; a second list asks for
/// approval with a card whose scope names no calendar (P1) and is answered `pending_approval`
/// with null; a result request for the first list ends `terminal_failure` with VC2's sentence.
/// The marker is only where ruling R5-177 allows it: the accounts projection, the ledger rows
/// that hold an account record, the owner's snapshots and account notices, and the first
/// list's one answer frame.
#[test]
fn q17_a_list_after_its_grant_is_revoked_discloses_nothing_more() {
    let marker = new_id("q10").as_str().to_owned();
    let mut account =
        serde_json::to_value(account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)).expect("JSON");
    account["calendars"][0]["name"] = json!(marker);
    let mut h = Harness::new("q17", isabelle());
    let _ = h.seed(&[AGENT], vec![record(&account)]);
    let _ = h.connect(1, AGENT);
    let _ = h.subscribe();
    let grant = h
        .list_grant(AGENT)
        .expect("the seeded agent holds the list grant");

    let (listed, output) = h.propose_call(1, "call-list", LIST, json!({}));
    let job = job_for(&output, &listed, ProofPurpose::Classification);
    let output = prove(&mut h, &job);
    let fresh = job_for(&output, &listed, ProofPurpose::FreshPermit);
    let output = prove(&mut h, &fresh);
    assert_eq!(h.state(&listed), "completed");
    let first = lines(&output);
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].1.contains(&marker), "the plant is not in the list");
    let answer = frame_index(&h, &first[0].1);

    let _ = h.revoke(&grant);
    poll_null(&mut h, "status-list", &listed, "completed");
    let (again, output) = h.propose_call(1, "call-list-again", LIST, json!({}));
    let job = job_for(&output, &again, ProofPurpose::Classification);
    assert!(
        offered_grants(&job).is_empty(),
        "{:?}",
        offered_grants(&job)
    );
    let output = prove(&mut h, &job);
    assert_eq!(h.state(&again), "pending_approval");
    assert_eq!(
        h.details(&again)["card"]["scope"]["calendars"],
        json!([]),
        "the card names a calendar"
    );
    let line = answer_line_of(&mut h, "call-list-again", LIST, &again, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    let (_, _, sentence) = refused_on(&mut h, 1, "call-result", &listed);
    assert_eq!(
        sentence,
        "A list keeps no result; call fabric_calendar_list again."
    );

    let mut allowed = vec![
        Place::AgentFrame(answer),
        Place::Table("accounts".to_owned()),
    ];
    for row in h.ledger() {
        if only_in_account_puts(&h, row.seq, &marker) {
            allowed.push(Place::Ledger(row.seq));
        }
    }
    for (i, said) in h.transcript.iter().enumerate() {
        if let Said::Owner(line) = said
            && shows_accounts(line)
        {
            allowed.push(Place::OwnerFrame(i));
        }
    }
    let found = assert_marker_only_where_allowed(&mut h, &[&marker], &allowed, None);
    assert!(found.contains(&Place::AgentFrame(answer)), "{found:?}");
    assert!(
        found.contains(&Place::Table("accounts".to_owned())),
        "{found:?}"
    );
    h.verify();
}

/// Q18, the agent removed: an agent the owner added and approved holds its session on
/// connection 1, its read of the plant is held, and its result request waits for its fresh
/// proof with its call held. The owner's `remove_agent` purges the held result `agent_removed`
/// in its commit, after it ended the read's grant `agent_removed`; it cancels the result
/// request and closes connection 1 in the same output with no reply to the held call. The
/// Permit that comes later changes nothing, and no `releases` row names the read. The marker
/// is nowhere.
#[test]
fn q18_a_removed_agent_purges_the_result_and_closes_with_no_reply() {
    let mut h = Harness::new("q18", isabelle());
    let _ = h.seed(&[], vec![account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)]);
    let key = AgentKey::numbered(1);
    let agent = h.enroll("Assistant", &key, 90);
    let output = h.prove_on(1, &agent, &key);
    assert_eq!(output.bound.len(), 1);
    let _ = h.subscribe();
    let (marker, answer) = plant();
    let (read, grant) = held_read(&mut h, &marker, answer);
    let (release, fresh) = classified_release(&mut h, &read);

    let (response, output) = h.remove_agent(&agent);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    let ended = result(&response)["ended_grant_ids"].clone();
    assert!(
        ended.as_array().expect("ids").contains(&json!(grant)),
        "{ended}"
    );
    assert!(output.agent.is_empty(), "a reply to the held call");
    assert_eq!(output.close.len(), 1);
    assert_eq!(output.close[0].0, 1);
    assert_eq!(purge_cause(&h, &read).as_deref(), Some("agent_removed"));
    assert_eq!(h.held_payload(&read), None);
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("agent_removed"));
    assert_eq!(h.state(&release), "cancelled");

    let output = prove(&mut h, &fresh);
    assert!(output.agent.is_empty(), "the late Permit was answered");
    assert_eq!(h.state(&release), "cancelled");
    assert!(releases_of(&h, &read).is_empty());

    let found = assert_marker_only_where_allowed(&mut h, &[&marker], &[], None);
    assert!(found.is_empty(), "{found:?}");
    h.verify();
}

/// Q19, a backup: with the read's result held, the broker quits and closes its store; the data
/// directory is then opened with one more schema version, as the broker's own test of a newer
/// store does, so the store takes its backup before it migrates (V18). The backup copy holds
/// the held result's row and no payload row, while the live store keeps the payload. The live
/// store is at a version this build refuses after that, so the chain and the replay are
/// verified before the migration. The marker is in the live store's `held_result_payloads`
/// only, not in any file of the backup.
#[test]
fn q19_a_backup_holds_no_held_payload() {
    // This build's migrations and a test-only one after them; the open takes a list that lives
    // as long as the program.
    let next: &'static [Migration] = MIGRATIONS
        .iter()
        .map(|m| Migration {
            to: m.to,
            sql: m.sql,
        })
        .chain(std::iter::once(Migration {
            to: SCHEMA_VERSION + 1,
            sql: "CREATE TABLE later_table (x INTEGER) STRICT;",
        }))
        .collect::<Vec<_>>()
        .leak();
    let mut h = case("q19");
    let (marker, answer) = plant();
    let (read, _) = held_read(&mut h, &marker, answer);
    let _ = h.quit_and_close();
    h.verify();

    h.advance(1_000);
    let store = Store::open_with_migrations(
        OpenOptions {
            data_dir: h.data_dir.clone(),
            key: Box::new(TestKey),
            now_ms: i64::try_from(h.now).expect("a time fits i64"),
        },
        next,
    )
    .expect("the store migrates");
    store.close().expect("the store closes");

    let backups = h.data_dir.join(BACKUP_DIR);
    let copies: Vec<std::path::PathBuf> = std::fs::read_dir(&backups)
        .expect("the backup directory")
        .map(|e| e.expect("an entry").path())
        .collect();
    assert_eq!(copies.len(), 1, "{copies:?}");
    let copy = open_keyed(&copies[0]);
    let count = |table: &str| -> i64 {
        copy.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap_or_else(|e| panic!("count {table}: {e}"))
    };
    assert_eq!(count("held_results"), 1);
    assert_eq!(count("held_result_payloads"), 0);
    assert!(kept(&h, &read), "the live store lost the payload");

    let found = assert_marker_only_where_allowed(
        &mut h,
        &[&marker],
        &[Place::HeldPayloads],
        Some(&backups),
    );
    assert_eq!(found, vec![Place::HeldPayloads]);
}

/// Q20, a change's outcome after every grant is revoked: a create applied under an
/// until-revoked grant; the owner revokes every live grant, the agent's list grant included.
/// A result request for the create is offered no live grant, and the theory permits a change's
/// outcome with none (BD11): it ends `completed`, its answer carries the event's id and
/// revision, and its `releases` row names no grant. Once the owner unticks the create's
/// calendar, a second result request is blocked on `calendar_selected` and carries null. No
/// marker is planted: the outcome is metadata only.
#[test]
fn q20_a_changes_outcome_after_every_grant_is_revoked() {
    let mut h = case("q20");
    let (change, grant, fresh) = h.approved(1, "call-create", "until_revoked");
    let order = h.dispatch(&fresh, &[&grant]);
    let output = h.attempt(&order, applied_as_approved(&order));
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(&change), "reconciled");
    let mut live = h.live_grants();
    live.extend(h.list_grant(AGENT));
    assert!(live.contains(&grant), "{live:?}");
    for grant in &live {
        let _ = h.revoke(grant);
    }
    assert!(h.live_grants().is_empty());
    assert_eq!(h.list_grant(AGENT), None);

    let (release, output) = h.propose_call(1, "call-result", RESULT, json!({"request_id": change}));
    let job = job_for(&output, &release, ProofPurpose::Classification);
    assert!(
        offered_grants(&job).is_empty(),
        "{:?}",
        offered_grants(&job)
    );
    let output = prove(&mut h, &job);
    let fresh = job_for(&output, &release, ProofPurpose::FreshPermit);
    let output = prove(&mut h, &fresh);
    assert_eq!(h.state(&release), "completed");
    let outcome = json!({"kind": "effect",
                         "event": {"event_id": order_event_id(&order), "revision": "1"}});
    let line = answer_line_of(&mut h, "call-result", RESULT, &release, &outcome);
    assert_eq!(lines(&output), vec![(1, line)]);
    let rows = releases_of(&h, &change);
    assert_eq!(rows, vec![(release, "effect".to_owned(), json!([]))]);

    let revision = h.snapshot()["accounts"][0]["revision"].clone();
    let _ = h.ok(
        "select_calendars",
        json!({"account_id": ACCOUNT, "expected_revision": revision,
               "selected": [CALENDAR], "agent_drafts": null}),
    );
    let (blocked, output) =
        h.propose_call(1, "call-result-2", RESULT, json!({"request_id": change}));
    let job = job_for(&output, &blocked, ProofPurpose::Classification);
    let output = prove(&mut h, &job);
    assert_eq!(h.state(&blocked), "blocked");
    let denial = h.details(&blocked)["request"]["status"]["denial"].clone();
    assert_eq!(denial["rule"], json!("calendar_selected"));
    let line = answer_line_of(&mut h, "call-result-2", RESULT, &blocked, &Value::Null);
    assert_eq!(lines(&output), vec![(1, line)]);
    assert_eq!(releases_of(&h, &change).len(), 1);
    h.verify();
}
