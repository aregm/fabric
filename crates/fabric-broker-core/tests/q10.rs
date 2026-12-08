//! Question 10 of the phase 2 design (B.16.1, B.2, B.15): "polling a completed read after
//! revocation discloses nothing". Each case plants a random marker in the title of an event on
//! a selected calendar, reads it with `fields` naming the title, checks the positive control
//! (the marker is in `held_result_payloads` once the read is stored), does what its row of
//! B.16.1 says, asserts what the row expects, and ends with the scan of B.16.1
//! (`assert_marker_only_where_allowed`) and the places its row allows.
//!
//! The prover is played by `theory`, which answers as the rule theory does (ruling R5-173, the
//! corrected table of B.5.4): it reads only the job's facts. A grant the cases need that no
//! command makes is written by hand with the broker stopped (ruling R5-157). `used` is never
//! stored or shown, so a case asserts its definition: a `releases` row names the read as its
//! subject, or none does (ruling R5-158).

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::Output;
use fabric_broker_core::ids::new_id;
use fabric_broker_core::ports::{GrantFact, ProofAction, ProofDone, ProofJob, ReadAnswer};
use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::common::ToolName;
use fabric_desktop_contracts::owner::{ProofOutcome, ProofPurpose};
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

/// True when the standing grant `grant` covers `action`: it names the action's tool, every
/// calendar the action names, and every field it asks for when it limits the fields.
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
    let fields = action.arguments()["fields"].clone();
    let every_field = match (&scope["fields"], fields) {
        (Value::Array(granted), Value::Array(asked)) => asked.iter().all(|f| granted.contains(f)),
        _ => true,
    };
    every_calendar && every_field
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
        ToolName::CalendarAvailability | ToolName::CalendarRead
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

/// The read of the plant on connection 1, asked, approved for one request and answered with
/// `answer`, each proof played by `theory`; returns the read and its grant.
fn held_read(h: &mut Harness, marker: &str, answer: ReadAnswer) -> (String, String) {
    let (read, output) = h.propose_call(1, "call-read", READ, planted_read());
    let job = job_for(&output, &read, ProofPurpose::Classification);
    let _ = prove(h, &job);
    assert_eq!(h.state(&read), "pending_approval");
    let (grant, fresh) = h.approve(&read, "one_request");
    let output = prove(h, &fresh);
    let orders = read_orders(&output);
    assert_eq!(orders.len(), 1, "expected one read order");
    let output = h.answer_read(&orders[0], answer);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    positive_control(h, &read, marker);
    (read, grant)
}

/// The read of the plant on connection 1 under the until-revoked grant `grant-read`, which
/// covers the titles of `CALENDAR`, answered with `answer`; returns the read. No command makes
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
            "window": null, "fields": ["title"], "recipients": null, "send_updates": null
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
/// now, with its agent status (a blocked request's denial without its proof) and `result`.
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
    let (_, output) = h.poll(1, call_id, request_id);
    let line = answer_line_of(
        h,
        call_id,
        "fabric_request_status",
        request_id,
        &Value::Null,
    );
    assert!(line.contains(&format!("\"state\":\"{state}\"")), "{line}");
    assert_eq!(lines(&output), vec![(1, line)]);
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
