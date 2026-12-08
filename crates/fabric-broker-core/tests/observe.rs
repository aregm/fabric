//! The observation before a proof (phase 2 design D.6, B.11, rulings R5-9 to R5-14 and R5-22
//! to R5-28): the system proof on `Refresh`, the observe order it permits, and every row of
//! D.6.3's `validating` column.

#![cfg(debug_assertions)]

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use fabric_broker_core::ports::{
    CalendarFact, FactActor, ObserveAnswer, ObserveOrder, OrderProof, ProofDone, ProofJob,
    ProverCause, ProverStatus, ReadFailure, SystemProofJob, system_action_digest,
};
use fabric_broker_core::{
    Input, MAX_BEFORE_VIEW_BYTES, MAX_DETAIL_VIEWS_BYTES, Output, PROOF_WATCHDOG_MS,
};
use fabric_desktop_contracts::agent::EventView;
use fabric_desktop_contracts::common::{CalendarRef, FailureCode};
use fabric_desktop_contracts::owner::{
    Mode, ProfileRows, ProofOutcome, ProofPurpose, RequestDetails,
};
use fabric_desktop_contracts::scalar::{Digest, ProviderRef};
use fabric_desktop_contracts::{Entry, MAX_FRAME_BYTES, canonical, decode};
use fabric_storage::{
    MAX_EVIDENCE_BYTES, ObservationOutcome, ObservationRow, ProverKind, SystemProofRow,
};
use serde_json::{Value, json};

/// The event the calls name.
const EVENT: &str = "evt-fabric-0042";
/// The revision they name.
const NAMED: &str = "3181161799000000";
/// Another revision of the event.
const OTHER: &str = "3181161799000099";
/// The tools that name an event.
const UPDATE: &str = "fabric_calendar_propose_update";
const INVITATION: &str = "fabric_calendar_propose_invitation";
const RESPONSE: &str = "fabric_calendar_propose_response";
const DELETE: &str = "fabric_calendar_propose_delete";

static NEXT_CALL: AtomicU64 = AtomicU64::new(0);

/// The arguments of `tool` naming `event_id` at `revision` on `CALENDAR`.
fn params(tool: &str, event_id: &str, revision: &str) -> Value {
    let event = json!({"event_id": event_id, "revision": revision});
    match tool {
        UPDATE => json!({"account_id": ACCOUNT, "calendar_id": CALENDAR, "event": event,
                         "changes": {"title": "Design review", "start": null, "end": null,
                                     "description": null, "location": null},
                         "send_updates": "none", "task": "Rename the event."}),
        INVITATION => json!({"account_id": ACCOUNT, "calendar_id": CALENDAR, "event": event,
                             "attendees": ["ally@example.net"], "send_updates": "all",
                             "task": "Invite the team."}),
        RESPONSE => json!({"account_id": ACCOUNT, "calendar_id": CALENDAR,
                           "target": {"kind": "event", "event": event},
                           "response": "accepted", "send_updates": "all",
                           "task": "Answer the invitation."}),
        DELETE => json!({"account_id": ACCOUNT, "calendar_id": CALENDAR, "event": event,
                         "send_updates": "none", "task": "Remove the event."}),
        other => panic!("{other} names no event"),
    }
}

/// One call of `tool` with `params`; returns the request id and the output.
fn call(h: &mut Harness, tool: &str, params: Value) -> (String, Output) {
    let call_id = format!("call-{}", NEXT_CALL.fetch_add(1, Ordering::Relaxed));
    h.propose_call(1, &call_id, tool, params)
}

/// An update of `EVENT` at `NAMED`; returns the request id and the output.
fn update(h: &mut Harness) -> (String, Output) {
    call(h, UPDATE, params(UPDATE, EVENT, NAMED))
}

/// The one system job in `output`.
fn system_job(output: &Output) -> SystemProofJob {
    let jobs = system_jobs(output);
    assert_eq!(jobs.len(), 1, "expected one system job");
    jobs.into_iter().next().expect("one job")
}

/// The one observe order in `output`.
fn observe_order(output: &Output) -> ObserveOrder {
    let orders = observe_orders(output);
    assert_eq!(orders.len(), 1, "expected one observe order");
    orders.into_iter().next().expect("one order")
}

/// An update whose system proof is permitted: its request and its observe order.
fn observing(h: &mut Harness) -> (String, ObserveOrder) {
    let (request_id, output) = update(h);
    let job = system_job(&output);
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    (request_id, observe_order(&output))
}

/// True when `output` holds no system job and no observe order.
fn observes_nothing(output: &Output) -> bool {
    system_jobs(output).is_empty() && observe_orders(output).is_empty()
}

/// The status of a request, from its details.
fn status(h: &mut Harness, request_id: &str) -> Value {
    h.details(request_id)["request"]["status"].clone()
}

/// The operation types of the ledger rows after `seq`.
fn operations_after(h: &Harness, seq: i64) -> Vec<String> {
    h.ledger()
        .into_iter()
        .filter(|row| row.seq > seq)
        .map(|row| row.operation_type)
        .collect()
}

/// The stored observations and system proofs of `request_id`; the broker must be stopped.
fn stored(h: &mut Harness, request_id: &str) -> (Vec<ObservationRow>, Vec<SystemProofRow>) {
    let request = id(request_id);
    h.read(|r| {
        Ok((
            r.observations_of(&request)?,
            r.system_proofs_of(&request, 100)?,
        ))
    })
}

/// A result for `job` that blocks on `rule`.
fn block_on(job: &ProofJob, rule: &str) -> ProofDone {
    let mut done = proof_done(job, Outcome::Block, &[]);
    let mut report = serde_json::to_value(done.report.as_ref().expect("a report")).expect("json");
    report["failing_rule"] = json!(rule);
    let proof_id = report["proof_id"].clone();
    done.report = Some(record(&report));
    done.ruling = Some(record(&json!({
        "rule": rule,
        "explanation": "The test prover says so.",
        "proof_id": proof_id
    })));
    done
}

/// Saves a custom profile with `rows`, acknowledging its expansion if asked, and activates it.
fn activate_custom(h: &mut Harness, name: &str, rows: &Value) {
    let revision = h.snapshot()["profiles"]["revision"].clone();
    let save = |acknowledged: Value| {
        json!({"expected_revision": revision,
               "change": {"kind": "save_custom",
                          "profile": {"profile_id": null, "name": name, "rows": rows},
                          "acknowledged_expansion": acknowledged}})
    };
    let (response, _) = h.owner("save_profile", save(Value::Null));
    let answer = match response.get("error") {
        Some(refusal) => {
            assert_eq!(refusal["code"], json!("expansion_not_acknowledged"));
            h.ok(
                "save_profile",
                save(refusal["detail"]["expansion_digest"].clone()),
            )
        }
        None => result(&response),
    };
    let profile_id = answer["profiles"]["items"]
        .as_array()
        .expect("profiles")
        .iter()
        .find(|p| p["name"] == json!(name))
        .expect("the saved profile")["profile_id"]
        .as_str()
        .expect("a profile id")
        .to_owned();
    let _ = h.activate(&profile_id);
}

/// D.6.1's last row: a classification proof of an update that is proved again, after a
/// `Discard` and after a restart, starts at once from the request's stored observation: no
/// second system proof, no second observe, and one `observations` row.
#[test]
fn a_discarded_classification_proof_of_an_update_is_proved_again_with_no_second_observe() {
    let mut h = Harness::new("obs-discard", isabelle());
    h.setup();
    let (request_id, output) = update(&mut h);
    let output = h.observe(&output, NAMED);
    let first = job_for(&output, &request_id, ProofPurpose::Classification);
    assert!(first.facts.event.is_some());
    assert_eq!(first.fence.event_revision.as_deref(), Some(NAMED));

    h.change_fence();
    let output = h.prove(&first, Outcome::NeedApproval, &[]);
    assert!(observes_nothing(&output), "a discard observed again");
    let second = job_for(&output, &request_id, ProofPurpose::Classification);
    assert_eq!(second.facts.event, first.facts.event);
    assert_eq!(second.fence.event_revision.as_deref(), Some(NAMED));

    let output = h.restart();
    assert!(observes_nothing(&output), "a restart observed again");
    let third = job_for(&output, &request_id, ProofPurpose::Classification);
    assert_eq!(third.facts.event, first.facts.event);
    let _ = h.prove(&third, Outcome::NeedApproval, &[]);
    assert_eq!(h.state(&request_id), "pending_approval");

    h.kill();
    let (observations, proofs) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 1);
    assert_eq!(proofs.len(), 1);
    h.verify();
}

/// D.6.1 (I.5 D-12): when the profile in force blocks the row of a response, an invitation or
/// an update (both edit rows), no system proof and no observe start, whatever the event's
/// state, which no one reads: the classification starts at once with no event, and the theory
/// blocks `mode_not_blocked`. No `observations` row is written.
#[test]
fn a_blocked_row_causes_no_observe_and_gets_mode_not_blocked_for_every_event_state() {
    let mut h = Harness::new("obs-blocked-row", isabelle());
    h.setup();
    let mut rows = serde_json::to_value(ProfileRows::CAREFUL).expect("rows");
    for row in [
        "respond_to_invitation",
        "send_or_change_invitations",
        "edit_fabric_created_event",
        "edit_preexisting_event",
    ] {
        rows[row] = serde_json::to_value(Mode::Block).expect("a mode");
    }
    activate_custom(&mut h, "Blocks the event rows", &rows);
    let head = h.ledger_head();
    let mut requests = Vec::new();
    // The event at the named revision, at another revision, and gone: the core asks no one.
    for (event_id, revision) in [(EVENT, NAMED), (EVENT, OTHER), ("evt-gone-0001", NAMED)] {
        for tool in [RESPONSE, INVITATION, UPDATE] {
            let (request_id, output) = call(&mut h, tool, params(tool, event_id, revision));
            assert!(observes_nothing(&output), "{tool} observed");
            let job = job_for(&output, &request_id, ProofPurpose::Classification);
            assert_eq!(job.facts.event, None, "{tool}");
            assert_eq!(job.fence.event_revision, None, "{tool}");
            let _ = h.prove_with(block_on(&job, "mode_not_blocked"));
            assert_eq!(h.state(&request_id), "blocked", "{tool}");
            requests.push(request_id);
        }
    }
    let operations = operations_after(&h, head);
    assert!(
        !operations
            .iter()
            .any(|o| o == "system.proof" || o == "provider.observation")
    );
    h.kill();
    for request_id in &requests {
        let (observations, proofs) = stored(&mut h, request_id);
        assert!(observations.is_empty() && proofs.is_empty());
    }
    h.verify();
}

/// Q21 (D.6.1, D.6.3): a paused agent drives no observe. Paused before its update, whatever
/// the event's state, no system proof starts and the classification starts at once with no
/// event; a pause that arrives while the first system proof runs changes its fence, and the
/// gate it then meets starts the classification at once; a pause that arrives while the
/// observe runs makes the answer store nothing, and the classification starts at once. Each
/// proof is blocked `agent_not_paused`; no `observations` row is written.
#[test]
fn a_paused_agent_causes_no_observe_and_gets_agent_not_paused_for_every_event_state() {
    let mut h = Harness::new("obs-paused", isabelle());
    h.setup();
    let mut requests = Vec::new();
    let _ = h.pause(AGENT, true);
    for (event_id, revision) in [(EVENT, NAMED), (EVENT, OTHER), ("evt-gone-0001", NAMED)] {
        let (request_id, output) = call(&mut h, UPDATE, params(UPDATE, event_id, revision));
        assert!(observes_nothing(&output));
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        assert!(job.facts.paused);
        assert_eq!(job.facts.event, None);
        let _ = h.prove_with(block_on(&job, "agent_not_paused"));
        assert_eq!(h.state(&request_id), "blocked");
        requests.push(request_id);
    }

    // The pause arrives while the first system proof runs.
    let _ = h.pause(AGENT, false);
    let (request_id, output) = update(&mut h);
    let system = system_job(&output);
    let _ = h.pause(AGENT, true);
    let output = h.prove_system(system_done(&system, Outcome::Permit));
    assert!(observes_nothing(&output));
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    assert!(job.facts.paused);
    assert_eq!(job.facts.event, None);
    let _ = h.prove_with(block_on(&job, "agent_not_paused"));
    assert_eq!(h.state(&request_id), "blocked");
    requests.push(request_id);

    // The pause arrives while the observe runs.
    let _ = h.pause(AGENT, false);
    let (request_id, order) = observing(&mut h);
    let _ = h.pause(AGENT, true);
    let output = h.answer_observe(&order, found(&order, NAMED));
    assert!(observes_nothing(&output));
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    assert!(job.facts.paused);
    assert_eq!(job.facts.event, None);
    let _ = h.prove_with(block_on(&job, "agent_not_paused"));
    assert_eq!(h.state(&request_id), "blocked");
    requests.push(request_id);

    h.kill();
    for request_id in &requests {
        let (observations, _) = stored(&mut h, request_id);
        assert!(
            observations.is_empty(),
            "a paused agent's observe was stored"
        );
    }
    h.verify();
}

/// B.16.2 s01 (B.11.3, R5-10, R5-11, R5-36): a system proof is recorded whatever its outcome,
/// with its job's digest, and only an Isabelle permit issues its observe, which names the
/// proof. A result with no report, or with a report bound to another digest, is not recorded.
/// Every other result ends the request `undecided` through `proving_classification`, in one
/// `system.proof` commit: a block or a need-approval with the cause `observation_failed`; an
/// undecided verdict, no report and an unbound report with the cause an agent proof gets for
/// them (`check_not_decided`, `not_stated` and `report_unusable` when the prover states no
/// cause). A result of no job in flight changes nothing a `Tick` at the same time does not.
#[test]
fn a_system_proof_is_recorded_whatever_its_outcome_and_only_a_permit_issues_its_order() {
    let mut h = Harness::new("obs-s01", isabelle());
    h.setup();
    let mut cases = Vec::new();
    for (outcome, cause) in [
        (Outcome::Permit, None),
        (Outcome::Block, Some("observation_failed")),
        (Outcome::NeedApproval, Some("observation_failed")),
        (Outcome::Undecided, Some("check_not_decided")),
    ] {
        let (request_id, output) = update(&mut h);
        let job = system_job(&output);
        let done = system_done(&job, outcome);
        let head = h.ledger_head();
        let output = h.prove_system(done.clone());
        assert_eq!(operations_after(&h, head), ["system.proof"], "{outcome:?}");
        if outcome == Outcome::Permit {
            let order = observe_order(&output);
            assert_eq!(
                order.proof,
                OrderProof::System {
                    proof_id: done.proof_id.clone().expect("a report"),
                    action_digest: job.action_digest.clone(),
                }
            );
            assert_eq!(order.event_id.as_str(), EVENT);
            assert_eq!(order.target.calendar.calendar_id.as_str(), CALENDAR);
            assert!(!order.fabric_created);
            assert_eq!(h.state(&request_id), "validating");
        } else {
            assert!(observes_nothing(&output), "{outcome:?} issued an order");
            assert_eq!(h.state(&request_id), "undecided", "{outcome:?}");
            assert_eq!(h.stored_cause(&request_id).as_deref(), cause);
        }
        cases.push((request_id, job, Some(done)));
    }
    let (request_id, output) = update(&mut h);
    let job = system_job(&output);
    let head = h.ledger_head();
    let output = h.prove_system(system_no_report(&job));
    assert_eq!(operations_after(&h, head), ["system.proof"]);
    assert!(observes_nothing(&output));
    assert_eq!(h.state(&request_id), "undecided");
    assert_eq!(h.stored_cause(&request_id).as_deref(), Some("not_stated"));
    cases.push((request_id, job, None));
    let (request_id, output) = update(&mut h);
    let job = system_job(&output);
    let mut unbound = system_done(&job, Outcome::Permit);
    unbound.action_digest =
        Some(Digest::new(format!("sha256:{}", "e".repeat(64))).expect("a digest"));
    let head = h.ledger_head();
    let output = h.prove_system(unbound);
    assert_eq!(operations_after(&h, head), ["system.proof"]);
    assert!(observes_nothing(&output));
    assert_eq!(h.state(&request_id), "undecided");
    assert_eq!(
        h.stored_cause(&request_id).as_deref(),
        Some("report_unusable")
    );
    cases.push((request_id, job, None));

    // A result of no job in flight.
    let _ = h.tick();
    let head = h.ledger_head();
    let mut stray = system_done(&cases[0].1, Outcome::Permit);
    stray.job_id += 1_000;
    let output = h.prove_system(stray);
    assert!(output.jobs.is_empty() && output.owner.is_empty());
    assert_eq!(h.ledger_head(), head);

    h.kill();
    for (request_id, job, done) in cases {
        let (_, proofs) = stored(&mut h, &request_id);
        match done {
            Some(done) => {
                assert_eq!(proofs.len(), 1, "{:?}", done.outcome);
                let row = &proofs[0];
                assert_eq!(Some(&row.proof_id), done.proof_id.as_ref());
                assert_eq!(row.action_digest, job.action_digest);
                assert_eq!(row.prover_kind, ProverKind::Isabelle);
                assert_eq!(row.serves_request_id, Some(id(&request_id)));
                assert_eq!(row.record.outcome, done.outcome);
                assert_eq!(row.record.fence, job.fence);
            }
            None => assert!(proofs.is_empty(), "a result with no report was recorded"),
        }
    }
    h.verify();
}

/// B.11.3 and R5-12: a permit whose fence changed is recorded and a new system proof starts for
/// the same need, at most `MAX_REPROOFS` times for the request; the next ends it `undecided`
/// with the cause `observation_failed`.
#[test]
fn a_permit_after_a_changed_fence_is_proved_again_at_most_three_times() {
    let mut h = Harness::new("obs-fence", isabelle());
    h.setup();
    let (request_id, output) = update(&mut h);
    let mut job = system_job(&output);
    for _ in 0..3 {
        h.change_fence();
        let output = h.prove_system(system_done(&job, Outcome::Permit));
        assert!(observe_orders(&output).is_empty());
        job = system_job(&output);
        assert_eq!(h.state(&request_id), "validating");
    }
    h.change_fence();
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    assert!(observes_nothing(&output));
    assert_eq!(h.state(&request_id), "undecided");
    assert_eq!(
        h.stored_cause(&request_id).as_deref(),
        Some("observation_failed")
    );
    h.kill();
    let (observations, proofs) = stored(&mut h, &request_id);
    assert!(observations.is_empty());
    assert_eq!(proofs.len(), 4);
    assert!(
        proofs
            .iter()
            .all(|p| p.record.outcome == ProofOutcome::Permit)
    );
    h.verify();
}

/// D.6.3, found at the revision the action names: one `provider.observation` commit stores the
/// observation (the core's own calendar and Fabric mark in place of the provider's) and its
/// evidence (`{"before", "raw"}`), and starts the classification, whose facts and fence carry
/// the stored event. The fresh permit after the approval observes the event again first, and
/// its proof carries the event that observe stored.
#[test]
fn an_event_found_at_the_named_revision_is_classified_in_the_answers_commit() {
    let mut h = Harness::new("obs-found", isabelle());
    h.setup();
    let (request_id, order) = observing(&mut h);
    let mut answer = found(&order, NAMED);
    if let ObserveAnswer::Found { event, before, .. } = &mut answer {
        event.fabric_created = true;
        before.fabric_created = true;
        event.calendar.calendar_id = id(DRAFTS);
        before.calendar_id = id(DRAFTS);
    }
    let head = h.ledger_head();
    let output = h.answer_observe(&order, answer);
    assert_eq!(operations_after(&h, head), ["provider.observation"]);
    assert_eq!(h.state(&request_id), "proving_classification");
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let event = job.facts.event.clone().expect("the stored event");
    assert!(!event.fabric_created, "the provider's mark was kept");
    assert_eq!(
        event.calendar, order.target.calendar,
        "the provider's calendar was kept"
    );
    assert_eq!(event.revision, NAMED);
    assert_eq!(job.fence.event_revision.as_deref(), Some(NAMED));

    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (response, output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let _ = result(&response);
    assert!(
        proof_jobs(&output).is_empty(),
        "a fresh permit before its observe"
    );
    let output = h.observe(&output, NAMED);
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(fresh.facts.event, Some(event.clone()));

    h.kill();
    let (observations, proofs) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 2);
    let row = &observations[0];
    assert_eq!(row.outcome, ObservationOutcome::Found);
    assert_eq!(row.revision.as_deref(), Some(NAMED));
    assert_eq!(row.facts.as_ref(), Some(&event));
    // The system proofs are listed newest first.
    assert_eq!(row.proof_id, proofs[1].proof_id);
    let evidence_id = row.evidence_id.clone().expect("evidence");
    let content = h
        .read(|r| r.evidence(&evidence_id))
        .expect("the evidence row");
    let content: Value = serde_json::from_slice(&content).expect("JSON evidence");
    assert_eq!(content["before"]["fabric_created"], json!(false));
    assert_eq!(content["before"]["calendar_id"], json!(CALENDAR));
    assert_eq!(content["before"]["revision"], json!(NAMED));
    let raw: Value =
        serde_json::from_str(content["raw"].as_str().expect("raw text")).expect("raw JSON");
    assert_eq!(raw["etag"], json!(NAMED));
    h.verify();
}

/// The terminal failure of a request: its code and explanation.
fn failure(h: &mut Harness, request_id: &str) -> (String, String) {
    let status = status(h, request_id);
    assert_eq!(status["state"], json!("terminal_failure"), "{status}");
    (
        status["failure"]["code"]
            .as_str()
            .expect("a code")
            .to_owned(),
        status["failure"]["explanation"]
            .as_str()
            .expect("an explanation")
            .to_owned(),
    )
}

/// D.6.3, found at another revision: the observation is stored, and the request ends
/// `terminal_failure` `revision_conflict` with its fixed explanation (R5-28); nothing is proved.
#[test]
fn an_event_found_at_another_revision_ends_revision_conflict() {
    let mut h = Harness::new("obs-other", isabelle());
    h.setup();
    let (request_id, order) = observing(&mut h);
    let output = h.answer_observe(&order, found(&order, OTHER));
    assert!(proof_jobs(&output).is_empty());
    assert_eq!(
        failure(&mut h, &request_id),
        (
            "revision_conflict".to_owned(),
            "The event changed since the revision this request names. Nothing was changed."
                .to_owned()
        )
    );
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].revision.as_deref(), Some(OTHER));
    h.verify();
}

/// D.6.3, absent: the observation is stored with no revision, facts or evidence, and the
/// request ends `terminal_failure` `invalid_arguments` "There is no such event."
#[test]
fn an_absent_event_ends_invalid_arguments() {
    let mut h = Harness::new("obs-absent", isabelle());
    h.setup();
    let (request_id, order) = observing(&mut h);
    let output = h.answer_observe(&order, ObserveAnswer::Absent);
    assert!(proof_jobs(&output).is_empty());
    assert_eq!(
        failure(&mut h, &request_id),
        (
            "invalid_arguments".to_owned(),
            "There is no such event.".to_owned()
        )
    );
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 1);
    let row = &observations[0];
    assert_eq!(row.outcome, ObservationOutcome::Absent);
    assert!(row.revision.is_none() && row.facts.is_none() && row.evidence_id.is_none());
    h.verify();
}

/// D.6.3, `Failed(Rejected { code })`: nothing is stored, and the request ends
/// `terminal_failure` with that code and the fixed explanation of a refused read (R5-28).
#[test]
fn a_rejected_observe_ends_with_its_code() {
    let mut h = Harness::new("obs-rejected", isabelle());
    h.setup();
    let (request_id, order) = observing(&mut h);
    let _ = h.answer_observe(
        &order,
        ObserveAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::AccountAuthenticationRequired,
        }),
    );
    assert_eq!(
        failure(&mut h, &request_id),
        (
            "account_authentication_required".to_owned(),
            "The calendar refused to show the event. Nothing was changed.".to_owned()
        )
    );
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert!(observations.is_empty());
    h.verify();
}

/// R5-23: a found answer that does not fit its order (another event, a before-view of another
/// event or of another revision, evidence that is not UTF-8) is handled as
/// `Failed(Rejected { provider_rejected })`: nothing is stored.
#[test]
fn a_found_answer_that_does_not_fit_its_order_is_a_refused_read() {
    let mut h = Harness::new("obs-misfit", isabelle());
    h.setup();
    let breaks: [fn(&mut ObserveAnswer); 4] = [
        |answer| {
            if let ObserveAnswer::Found { event, .. } = answer {
                event.event_id = "evt-other-0001".to_owned();
            }
        },
        |answer| {
            if let ObserveAnswer::Found { before, .. } = answer {
                before.event_id = ProviderRef::new("evt-other-0001").expect("an event id");
            }
        },
        |answer| {
            if let ObserveAnswer::Found { before, .. } = answer {
                before.revision = ProviderRef::new(OTHER).expect("a revision");
            }
        },
        |answer| {
            if let ObserveAnswer::Found { evidence, .. } = answer {
                *evidence = vec![0xff, 0xfe];
            }
        },
    ];
    let mut requests = Vec::new();
    for spoil in breaks {
        let (request_id, order) = observing(&mut h);
        let mut answer = found(&order, NAMED);
        spoil(&mut answer);
        let _ = h.answer_observe(&order, answer);
        assert_eq!(failure(&mut h, &request_id).0, "provider_rejected");
        requests.push(request_id);
    }
    h.kill();
    for request_id in &requests {
        let (observations, _) = stored(&mut h, request_id);
        assert!(observations.is_empty());
    }
    h.verify();
}

/// D.6.3: a response to an occurrence is found at its named revision only at the original start
/// it names; at another original start it ends `revision_conflict`.
#[test]
fn a_response_to_an_occurrence_is_found_only_at_its_original_start() {
    let mut h = Harness::new("obs-occurrence", isabelle());
    h.setup();
    let occurrence = json!({"account_id": ACCOUNT, "calendar_id": CALENDAR,
        "target": {"kind": "occurrence", "occurrence": {
            "instance_id": "evt-series-0001_20261127T090000Z",
            "original_start_time": {"date_time": "2026-11-27T10:00:00+01:00",
                                    "zone": "Europe/Berlin"},
            "revision": NAMED}},
        "response": "accepted", "send_updates": "all", "task": "Answer the invitation."});
    // 2026-11-27T09:00:00Z.
    let start_ms = 1_795_770_000_000;
    for (start, state) in [
        (start_ms, "proving_classification"),
        (start_ms + 3_600_000, "terminal_failure"),
    ] {
        let (request_id, output) = call(&mut h, RESPONSE, occurrence.clone());
        let job = system_job(&output);
        let output = h.prove_system(system_done(&job, Outcome::Permit));
        let order = observe_order(&output);
        assert_eq!(order.event_id.as_str(), "evt-series-0001_20261127T090000Z");
        let mut answer = found(&order, NAMED);
        if let ObserveAnswer::Found { event, .. } = &mut answer {
            event.recurring = true;
            event.occurrence_start_ms = Some(start);
        }
        let _ = h.answer_observe(&order, answer);
        assert_eq!(h.state(&request_id), state);
    }
    h.verify();
}

/// R5-13 (5), D.6.1: while the Isabelle prover starts or is unavailable, no system proof starts;
/// the update is handled as a system proof that does not permit, with the cause an agent proof
/// gets for that status, through `proving_classification`. A new update is refused at entry
/// while the prover is not ready (B.10), so each update is made while it is ready and the next
/// run starts with it starting, then unavailable.
#[test]
fn an_update_while_isabelle_is_not_ready_ends_undecided_with_its_cause() {
    let mut h = Harness::new("obs-not-ready", isabelle());
    h.setup();
    for (attachments, cause) in [
        (isabelle_starting(), "prover_starting"),
        (isabelle_unavailable(), "prover_not_running"),
    ] {
        let (request_id, output) = update(&mut h);
        let _ = system_job(&output);
        h.kill();
        h.attachments = attachments;
        h.advance(1_000);
        let output = h.start();
        assert!(observes_nothing(&output) && proof_jobs(&output).is_empty());
        assert_eq!(h.state(&request_id), "undecided");
        assert_eq!(h.stored_cause(&request_id).as_deref(), Some(cause));

        let _ = h.connect(1, AGENT);
        let output = h.send_call(1, "call-not-ready", UPDATE, params(UPDATE, EVENT, NAMED));
        let refusal = error(&reply_to(&output, 1, "call-not-ready").expect("an answer"));
        assert_eq!(refusal["code"], json!("prover_unavailable"));
        assert!(observes_nothing(&output) && proof_jobs(&output).is_empty());

        h.kill();
        h.attachments = isabelle();
        let _ = h.start();
        let _ = h.connect(1, AGENT);
    }
    h.verify();
}

/// R5-13 (3), (4): a run with the synthetic classifier, or with Isabelle and no provider,
/// observes nothing: the update's classification starts at once with no event, as before.
#[test]
fn a_run_without_isabelle_or_a_provider_classifies_an_update_at_once() {
    for (label, attachments) in [
        ("obs-synthetic", synthetic()),
        ("obs-no-provider", isabelle_without_provider()),
    ] {
        let mut h = Harness::new(label, attachments);
        h.setup();
        let (request_id, output) = update(&mut h);
        assert!(observes_nothing(&output), "{label}");
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        assert_eq!(job.facts.event, None, "{label}");
        h.verify();
    }
}

/// D.6.1: a restart while an observe runs forgets it; recovery makes the `validating` request
/// due, and it starts a new system proof. The old observe's answer is then ignored.
#[test]
fn a_restart_while_an_observe_runs_starts_a_new_system_proof() {
    let mut h = Harness::new("obs-restart", isabelle());
    h.setup();
    let (request_id, order) = observing(&mut h);
    let output = h.restart();
    let job = system_job(&output);
    assert_eq!(
        job.serves.as_ref().map(|s| s.as_str()),
        Some(request_id.as_str())
    );
    let _ = h.tick();
    let head = h.ledger_head();
    let _ = h.answer_observe(&order, found(&order, NAMED));
    assert_eq!(h.ledger_head(), head, "the old observe was matched");
    assert_eq!(h.state(&request_id), "validating");
    h.verify();
}

/// D.6.3's first paragraph: when the profile in force comes to block the row of an update while
/// its observe runs, the answer stores nothing and the classification starts at once with no
/// event, in the answer's commit; the theory blocks `mode_not_blocked`.
#[test]
fn a_row_blocked_while_the_observe_runs_stores_nothing_and_proves_at_once() {
    let mut h = Harness::new("obs-blocked-late", isabelle());
    h.setup();
    let (request_id, order) = observing(&mut h);
    let mut rows = serde_json::to_value(ProfileRows::CAREFUL).expect("rows");
    for row in ["edit_fabric_created_event", "edit_preexisting_event"] {
        rows[row] = serde_json::to_value(Mode::Block).expect("a mode");
    }
    activate_custom(&mut h, "Blocks the edit rows", &rows);
    let head = h.ledger_head();
    let output = h.answer_observe(&order, found(&order, NAMED));
    assert_eq!(operations_after(&h, head), ["provider.observation"]);
    assert!(observes_nothing(&output));
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    assert_eq!(job.facts.event, None);
    assert_eq!(job.fence.event_revision, None);
    let _ = h.prove_with(block_on(&job, "mode_not_blocked"));
    assert_eq!(h.state(&request_id), "blocked");
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert!(
        observations.is_empty(),
        "a blocked row's observe was stored"
    );
    h.verify();
}

/// R5-13 (1), D.6.1: an update on a calendar the account may only read, or write without
/// private access, starts no system proof and no observe: its classification starts at once
/// with no event.
#[test]
fn an_update_on_a_calendar_that_is_not_writable_is_classified_at_once() {
    for access in ["reader", "writer_without_private_access"] {
        let mut h = Harness::new("obs-not-writable", isabelle());
        let account = record(&json!({
            "account_id": ACCOUNT, "revision": 1, "state": "connected",
            "email": "owner@example.com",
            "calendars": [{"calendar_id": CALENDAR, "name": "Calendar", "access": access,
                           "selected": true, "agent_drafts": false}]
        }));
        let _ = h.seed(&[AGENT], vec![account]);
        let _ = h.connect(1, AGENT);
        let (request_id, output) = update(&mut h);
        assert!(observes_nothing(&output), "{access}");
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        assert_eq!(job.facts.event, None, "{access}");
        assert_eq!(h.state(&request_id), "proving_classification", "{access}");
        h.verify();
    }
}

/// An update observed at `NAMED`, classified `need_approval` and approved for one request: its
/// request, the approval's grant and the output of the approval.
fn approved_update(h: &mut Harness) -> (String, String, Output) {
    let (request_id, output) = update(h);
    let output = h.observe(&output, NAMED);
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (response, output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("the approval names its grant")
        .to_owned();
    (request_id, grant, output)
}

/// An approved update whose fresh permit waits for its observe: its request, its grant and the
/// observe order its permitted system proof sent.
fn fresh_observing(h: &mut Harness) -> (String, String, ObserveOrder) {
    let (request_id, grant, output) = approved_update(h);
    assert!(
        proof_jobs(&output).is_empty(),
        "a fresh permit before its observe"
    );
    let job = system_job(&output);
    assert_eq!(
        job.expects,
        Some(fabric_desktop_contracts::RequestState::ProvingFreshPermit)
    );
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    assert_eq!(h.state(&request_id), "proving_fresh_permit");
    (request_id, grant, observe_order(&output))
}

/// D.6.3, `proving_fresh_permit`, found at the revision the action names: one
/// `provider.observation` commit stores the observation and starts the fresh-permit proof,
/// whose facts and fence carry the event just stored; its permit dispatches.
#[test]
fn an_event_found_at_the_named_revision_before_a_fresh_permit_is_proved_in_the_answers_commit() {
    let mut h = Harness::new("obs-fresh-found", isabelle());
    h.setup();
    let (request_id, grant, order) = fresh_observing(&mut h);
    let head = h.ledger_head();
    let output = h.answer_observe(&order, found(&order, NAMED));
    assert_eq!(operations_after(&h, head), ["provider.observation"]);
    assert_eq!(h.state(&request_id), "proving_fresh_permit");
    let job = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let event = job.facts.event.clone().expect("the stored event");
    assert_eq!(event.revision, NAMED);
    assert_eq!(job.fence.event_revision.as_deref(), Some(NAMED));
    let _ = h.dispatch(&job, &[&grant]);
    assert_eq!(h.state(&request_id), "dispatching");
    h.kill();
    let (observations, proofs) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 2);
    assert_eq!(observations[1].facts.as_ref(), Some(&event));
    assert_eq!(observations[1].proof_id, proofs[0].proof_id);
    h.verify();
}

/// The proofs, orders and commits of one approved update, from the call to its dispatch: two
/// system proofs, two observes, two agent proofs and one dispatch, in eleven commits. The two
/// observes and the dispatch are orders 1, 2 and 3, and the jobs of both kinds take rising ids
/// from one counter (R5-9, R5-17).
#[test]
fn an_approved_update_is_observed_before_its_classification_and_before_its_fresh_permit() {
    let mut h = Harness::new("obs-fresh-count", isabelle());
    h.setup();
    let head = h.ledger_head();
    let (request_id, output) = update(&mut h);
    let system = system_job(&output);
    let mut job_ids = vec![system.job_id];
    let output = h.prove_system(system_done(&system, Outcome::Permit));
    let order = observe_order(&output);
    let mut order_ids = vec![order.order_id];
    let output = h.answer_observe(&order, found(&order, NAMED));
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    job_ids.push(job.job_id);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (response, output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("a grant")
        .to_owned();
    let system = system_job(&output);
    job_ids.push(system.job_id);
    let output = h.prove_system(system_done(&system, Outcome::Permit));
    let order = observe_order(&output);
    order_ids.push(order.order_id);
    let output = h.answer_observe(&order, found(&order, NAMED));
    let job = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    job_ids.push(job.job_id);
    order_ids.push(h.dispatch(&job, &[&grant]).order_id);
    // R5-17: one counter numbers observe and dispatch orders, from 1.
    assert_eq!(order_ids, [1, 2, 3]);
    // R5-9: one counter numbers agent and system jobs: the ids rise, none repeats.
    assert!(
        job_ids.windows(2).all(|pair| pair[0] < pair[1]),
        "{job_ids:?}"
    );
    let operations = operations_after(&h, head);
    assert_eq!(
        operations,
        [
            "agent.call",
            "request.advance",
            "system.proof",
            "provider.observation",
            "request.proof",
            "owner.decide_request",
            "request.advance",
            "system.proof",
            "provider.observation",
            "request.authorize",
            "request.dispatch",
        ],
        "{operations:?}"
    );
    h.verify();
}

/// B.11.2: the facts of a system job are the broker's own, also for a request whose agent has a
/// live session and a lasting grant and whose event is already observed: the actor `System`,
/// not paused, no session, no grant, no recipient set, no relied grant, no held result, no event
/// and a fence with no event revision. The connected accounts, the calendars, the warning
/// calendars, the profile, the open effects and both epochs are what the store holds, as the
/// agent's own proof reads them.
#[test]
fn a_system_job_holds_the_brokers_facts_and_none_of_the_agents() {
    let mut h = Harness::new("obs-system-facts", isabelle());
    h.setup();
    let (_, lasting, create) = h.approved(1, "call-lasting", "until_revoked");
    let _ = h.dispatch(&create, &[&lasting]);
    let (request_id, _, output) = approved_update(&mut h);
    let system = system_job(&output);
    assert_eq!(system.serves, Some(id(&request_id)));
    assert_eq!(
        system.expects,
        Some(fabric_desktop_contracts::RequestState::ProvingFreshPermit)
    );
    let facts = system.facts.clone();
    assert_eq!(facts.actor, FactActor::System);
    assert!(!facts.paused);
    assert_eq!(facts.session, None);
    assert!(facts.grants.is_empty());
    assert!(facts.recipient_sets.is_empty());
    assert!(facts.relied.is_empty());
    assert!(!facts.result_held);
    assert_eq!(facts.event, None);
    assert_eq!(system.fence.event_revision, None);
    assert_eq!(system.action_digest, system_action_digest(&system.action));
    assert_eq!(system.deadline_ms, system.started_at_ms + PROOF_WATCHDOG_MS);

    // The agent's fresh permit after the observe: its own session, grants and event.
    let output = h.prove_system(system_done(&system, Outcome::Permit));
    let order = observe_order(&output);
    let output = h.answer_observe(&order, found(&order, NAMED));
    let agent = job_for(&output, &request_id, ProofPurpose::FreshPermit).facts;
    assert!(agent.session.is_some());
    assert!(
        agent
            .grants
            .iter()
            .any(|g| g.grant.grant_id.as_str() == lasting)
    );
    assert!(agent.event.is_some());
    assert_eq!(facts.connected, agent.connected);
    assert_eq!(facts.connected, [id(ACCOUNT)]);
    assert_eq!(facts.calendars, agent.calendars);
    // The seeded account's two selected calendars, both of access `owner`.
    let calendar = |calendar_id: &str, agent_drafts: bool| CalendarFact {
        calendar: CalendarRef {
            account_id: id(ACCOUNT),
            calendar_id: id(calendar_id),
        },
        writable: true,
        agent_drafts,
    };
    assert_eq!(
        facts.calendars,
        [calendar(CALENDAR, false), calendar(DRAFTS, true)]
    );
    assert_eq!(facts.pending_effects, agent.pending_effects);
    assert_eq!(facts.pending_effects.len(), 1, "the dispatched create");

    h.kill();
    let (profile, warnings, counters) = h.read(|r| {
        Ok((
            r.active_profile()?.2,
            r.preferences()?.settings.warning_calendars.to_vec(),
            r.counters()?,
        ))
    });
    assert_eq!(facts.profile, profile);
    assert_eq!(facts.warning_calendars, warnings);
    assert_eq!(facts.pause_epoch, counters.pause_epoch);
    assert_eq!(facts.revocation_epoch, counters.revocation_epoch);
    assert_eq!(system.fence.pause_epoch, counters.pause_epoch);
    assert_eq!(system.fence.revocation_epoch, counters.revocation_epoch);
    h.verify();
}

/// D.6.3, `proving_fresh_permit`, found at another revision: the observation is stored and the
/// request ends `stale` by `ObservedStale`; nothing is proved.
#[test]
fn an_event_found_at_another_revision_before_a_fresh_permit_ends_stale() {
    let mut h = Harness::new("obs-fresh-other", isabelle());
    h.setup();
    let (request_id, _, order) = fresh_observing(&mut h);
    let output = h.answer_observe(&order, found(&order, OTHER));
    assert!(proof_jobs(&output).is_empty() && observes_nothing(&output));
    assert_eq!(h.state(&request_id), "stale");
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 2);
    assert_eq!(observations[1].revision.as_deref(), Some(OTHER));
    h.verify();
}

/// D.6.3, `proving_fresh_permit`, absent: the observation is stored with no revision and the
/// request ends `stale` by `ObservedStale`.
#[test]
fn an_absent_event_before_a_fresh_permit_ends_stale() {
    let mut h = Harness::new("obs-fresh-absent", isabelle());
    h.setup();
    let (request_id, _, order) = fresh_observing(&mut h);
    let output = h.answer_observe(&order, ObserveAnswer::Absent);
    assert!(proof_jobs(&output).is_empty() && observes_nothing(&output));
    assert_eq!(h.state(&request_id), "stale");
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 2);
    assert_eq!(observations[1].outcome, ObservationOutcome::Absent);
    assert!(observations[1].revision.is_none());
    h.verify();
}

/// D.6.3 and R5-26, `proving_fresh_permit`, `Failed(Transient)` or the watchdog: the observe
/// starts again under a new system proof at 2, 4 and 8 s, counted from the fresh permit's own
/// need, and the fourth failure ends the request `undecided` with the cause
/// `observation_failed`. The first failure here is the watchdog's. Nothing is stored for a
/// failed observe.
#[test]
fn a_transient_observe_before_a_fresh_permit_is_tried_again_then_ends_observation_failed() {
    let mut h = Harness::new("obs-fresh-transient", isabelle());
    h.setup();
    let transient = || {
        ObserveAnswer::Failed(ReadFailure::Transient {
            retry_after_ms: None,
        })
    };
    // One transient failure before the classification.
    let (request_id, order) = observing(&mut h);
    let _ = h.answer_observe(&order, transient());
    assert_eq!(h.state(&request_id), "validating");
    h.advance(2_000);
    let output = h.tick();
    let output = h.observe(&output, NAMED);
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (response, mut output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let _ = result(&response);

    for (n, wait) in [2_000_u64, 4_000, 8_000, 0].into_iter().enumerate() {
        let system = system_job(&output);
        let permitted = h.prove_system(system_done(&system, Outcome::Permit));
        let order = observe_order(&permitted);
        if n == 0 {
            // The watchdog: one millisecond before it the order still waits.
            let watchdog = order.deadline_ms + 5_000;
            h.advance(watchdog - 1 - h.now);
            let head = h.ledger_head();
            let _ = h.tick();
            assert_eq!(h.ledger_head(), head, "the watchdog fired early");
            h.advance(1);
            let head = h.ledger_head();
            let output = h.tick();
            assert!(output.jobs.is_empty());
            assert_eq!(operations_after(&h, head), ["provider.observation"]);
        } else {
            let _ = h.answer_observe(&order, transient());
        }
        if wait == 0 {
            break;
        }
        assert_eq!(h.state(&request_id), "proving_fresh_permit", "try {n}");
        h.advance(wait);
        output = h.tick();
    }
    assert_eq!(h.state(&request_id), "undecided");
    assert_eq!(
        h.stored_cause(&request_id).as_deref(),
        Some("observation_failed")
    );
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 1, "a failed observe was stored");
    h.verify();
}

/// D.6.3, `proving_fresh_permit`, `Failed(Rejected { code })`: nothing is stored, and the
/// request ends `undecided` with the cause `observation_failed`; so does a found answer that
/// does not fit its order (R5-23).
#[test]
fn a_rejected_observe_before_a_fresh_permit_ends_observation_failed() {
    let mut h = Harness::new("obs-fresh-rejected", isabelle());
    h.setup();
    let mut requests = Vec::new();
    let (request_id, _, order) = fresh_observing(&mut h);
    let output = h.answer_observe(
        &order,
        ObserveAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::AccountAuthenticationRequired,
        }),
    );
    assert!(proof_jobs(&output).is_empty() && observes_nothing(&output));
    requests.push(request_id);
    let (request_id, _, order) = fresh_observing(&mut h);
    let mut answer = found(&order, NAMED);
    if let ObserveAnswer::Found { event, .. } = &mut answer {
        event.event_id = "evt-other-0001".to_owned();
    }
    let _ = h.answer_observe(&order, answer);
    requests.push(request_id);
    for request_id in &requests {
        assert_eq!(h.state(request_id), "undecided");
        assert_eq!(
            h.stored_cause(request_id).as_deref(),
            Some("observation_failed")
        );
    }
    h.kill();
    for request_id in &requests {
        let (observations, _) = stored(&mut h, request_id);
        assert_eq!(observations.len(), 1, "a refused read was stored");
    }
    h.verify();
}

/// How a system proof ends with no permit (R5-36).
#[derive(Clone, Copy, Debug)]
enum Refusal {
    /// A result with no report that states this cause.
    NoReport(ProverCause),
    /// A recorded undecided verdict that states this cause.
    Undecided(ProverCause),
    /// No result before the job's deadline: its watchdog.
    Watchdog,
    /// A recorded block.
    Block,
}

/// Each way a system proof ends with no permit, the cause the served request is then
/// `undecided` with, and whether the system proof is recorded.
const REFUSALS: [(Refusal, &str, bool); 5] = [
    (
        Refusal::NoReport(ProverCause::NotRunning),
        "prover_not_running",
        false,
    ),
    (
        Refusal::NoReport(ProverCause::CheckLimitReached),
        "check_limit_reached",
        false,
    ),
    (
        Refusal::Undecided(ProverCause::CheckLimitReached),
        "check_limit_reached",
        true,
    ),
    (Refusal::Watchdog, "deadline_passed", false),
    (Refusal::Block, "observation_failed", true),
];

/// Ends the system job `job` by `refusal`; returns the output.
fn refuse(h: &mut Harness, job: &SystemProofJob, refusal: Refusal) -> Output {
    match refusal {
        Refusal::NoReport(cause) => {
            let mut done = system_no_report(job);
            done.cause = Some(cause);
            h.prove_system(done)
        }
        Refusal::Undecided(cause) => {
            let mut done = system_done(job, Outcome::Undecided);
            done.cause = Some(cause);
            h.prove_system(done)
        }
        Refusal::Watchdog => {
            h.advance(job.deadline_ms + 1 - h.now);
            h.tick()
        }
        Refusal::Block => h.prove_system(system_done(job, Outcome::Block)),
    }
}

/// R5-36, `validating`: a system proof that ends with no report, with an undecided verdict or
/// by its watchdog ends the request `undecided` with the cause an agent proof gets for the same
/// result; a block ends it `observation_failed`. Each ends in one `system.proof` commit, through
/// `proving_classification`, and sends no observe and no proof.
#[test]
fn a_system_proof_that_decides_nothing_ends_the_classification_with_its_prover_cause() {
    let mut h = Harness::new("obs-refused-cause", isabelle());
    h.setup();
    let mut requests = Vec::new();
    for (refusal, cause, recorded) in REFUSALS {
        let (request_id, output) = update(&mut h);
        let job = system_job(&output);
        let head = h.ledger_head();
        let output = refuse(&mut h, &job, refusal);
        assert!(proof_jobs(&output).is_empty() && observes_nothing(&output));
        assert_eq!(operations_after(&h, head), ["system.proof"], "{refusal:?}");
        assert_eq!(h.state(&request_id), "undecided", "{refusal:?}");
        assert_eq!(
            h.stored_cause(&request_id).as_deref(),
            Some(cause),
            "{refusal:?}"
        );
        requests.push((request_id, recorded));
    }
    h.kill();
    for (request_id, recorded) in requests {
        let (observations, proofs) = stored(&mut h, &request_id);
        assert!(observations.is_empty());
        assert_eq!(proofs.len(), usize::from(recorded), "{request_id}");
    }
    h.verify();
}

/// B.11.3, R5-12, `proving_fresh_permit`: a permit whose fence changed starts a new system
/// proof for the fresh permit's observe, at most `MAX_REPROOFS` times; the next permit past
/// them ends the request `undecided` with the cause `observation_failed`, in one
/// `system.proof` commit, and nothing is observed.
#[test]
fn a_fresh_permit_past_its_system_reproofs_ends_observation_failed() {
    let mut h = Harness::new("obs-fresh-fence", isabelle());
    h.setup();
    let (request_id, _, output) = approved_update(&mut h);
    let mut job = system_job(&output);
    for _ in 0..3 {
        h.change_fence();
        let output = h.prove_system(system_done(&job, Outcome::Permit));
        assert!(observe_orders(&output).is_empty() && proof_jobs(&output).is_empty());
        job = system_job(&output);
        assert_eq!(
            job.expects,
            Some(fabric_desktop_contracts::RequestState::ProvingFreshPermit)
        );
        assert_eq!(h.state(&request_id), "proving_fresh_permit");
    }
    h.change_fence();
    let head = h.ledger_head();
    let output = h.prove_system(system_done(&job, Outcome::Permit));
    assert!(observes_nothing(&output) && proof_jobs(&output).is_empty());
    assert_eq!(operations_after(&h, head), ["system.proof"]);
    assert_eq!(h.state(&request_id), "undecided");
    assert_eq!(
        h.stored_cause(&request_id).as_deref(),
        Some("observation_failed")
    );
    h.kill();
    let (observations, proofs) = stored(&mut h, &request_id);
    assert_eq!(
        observations.len(),
        1,
        "the classification's observation only"
    );
    assert_eq!(
        proofs.len(),
        5,
        "one before the classification, four before the permit"
    );
    h.verify();
}

/// D.6.3, `proving_fresh_permit`, the system proof does not permit (R5-36): a result with no
/// report, an undecided verdict and the system proof's watchdog end the request `undecided`
/// with the cause an agent proof gets for the same result, a block with the cause
/// `observation_failed`, each in one `system.proof` commit; while the Isabelle prover is not
/// ready, no system proof starts and the cause is the one an agent proof gets for that status.
#[test]
fn a_system_proof_that_does_not_permit_a_fresh_permit_ends_it_undecided() {
    let mut h = Harness::new("obs-fresh-refused", isabelle());
    h.setup();
    for (refusal, cause, _) in REFUSALS {
        let (request_id, _, output) = approved_update(&mut h);
        let job = system_job(&output);
        let head = h.ledger_head();
        let output = refuse(&mut h, &job, refusal);
        assert!(proof_jobs(&output).is_empty() && observes_nothing(&output));
        assert_eq!(operations_after(&h, head), ["system.proof"], "{refusal:?}");
        assert_eq!(h.state(&request_id), "undecided", "{refusal:?}");
        assert_eq!(
            h.stored_cause(&request_id).as_deref(),
            Some(cause),
            "{refusal:?}"
        );
    }
    let (request_id, output) = update(&mut h);
    let output = h.observe(&output, NAMED);
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let _ = h.handle(Input::ProverHealth(ProverStatus::Unavailable(None)));
    let (response, output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let _ = result(&response);
    assert!(observes_nothing(&output) && proof_jobs(&output).is_empty());
    assert_eq!(h.state(&request_id), "undecided");
    assert_eq!(
        h.stored_cause(&request_id).as_deref(),
        Some("prover_not_running")
    );
    h.verify();
}

/// D.6.3's first paragraph, `proving_fresh_permit`: an agent paused while the observe before
/// its fresh permit runs makes the answer store nothing, and the fresh permit starts at once
/// with the stored observation of its classification; the theory blocks `agent_not_paused`
/// and the request is not made stale.
#[test]
fn a_pause_while_the_observe_before_a_fresh_permit_runs_stores_nothing_and_proves_at_once() {
    let mut h = Harness::new("obs-fresh-paused", isabelle());
    h.setup();
    let (request_id, _, order) = fresh_observing(&mut h);
    let _ = h.pause(AGENT, true);
    let head = h.ledger_head();
    let output = h.answer_observe(&order, found(&order, OTHER));
    assert_eq!(operations_after(&h, head), ["provider.observation"]);
    assert!(observes_nothing(&output));
    let job = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    assert!(job.facts.paused);
    assert_eq!(
        job.facts.event.as_ref().map(|e| e.revision.as_str()),
        Some(NAMED)
    );
    assert_eq!(job.fence.event_revision.as_deref(), Some(NAMED));
    let _ = h.prove_with(block_on(&job, "agent_not_paused"));
    assert_eq!(h.state(&request_id), "blocked");
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 1, "a paused agent's observe was stored");
    h.verify();
}

/// D.6.3's first paragraph, `proving_fresh_permit`: when the profile in force comes to block the
/// row of an update while the observe before its fresh permit runs, the answer stores nothing
/// and the fresh permit starts at once with the stored observation of its classification; the
/// theory blocks `mode_not_blocked` and the request is not made stale.
#[test]
fn a_row_blocked_while_the_observe_before_a_fresh_permit_runs_stores_nothing_and_proves_at_once() {
    let mut h = Harness::new("obs-fresh-blocked", isabelle());
    h.setup();
    let (request_id, _, order) = fresh_observing(&mut h);
    let mut rows = serde_json::to_value(ProfileRows::CAREFUL).expect("rows");
    for row in ["edit_fabric_created_event", "edit_preexisting_event"] {
        rows[row] = serde_json::to_value(Mode::Block).expect("a mode");
    }
    activate_custom(&mut h, "Blocks the edit rows", &rows);
    let head = h.ledger_head();
    let output = h.answer_observe(&order, found(&order, OTHER));
    assert_eq!(operations_after(&h, head), ["provider.observation"]);
    assert!(observes_nothing(&output));
    let job = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(
        job.facts.event.as_ref().map(|e| e.revision.as_str()),
        Some(NAMED)
    );
    assert_eq!(job.fence.event_revision.as_deref(), Some(NAMED));
    let _ = h.prove_with(block_on(&job, "mode_not_blocked"));
    assert_eq!(h.state(&request_id), "blocked");
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 1, "a blocked row's observe was stored");
    h.verify();
}

/// D.6.1: a restart while the observe before a fresh permit runs forgets it; recovery makes the
/// `proving_fresh_permit` request due, and it starts a new system proof. The old observe's answer
/// is then ignored, and the new observe found at the named revision starts the fresh permit.
#[test]
fn a_restart_while_the_observe_before_a_fresh_permit_runs_starts_a_new_system_proof() {
    let mut h = Harness::new("obs-fresh-restart", isabelle());
    h.setup();
    let (request_id, _, order) = fresh_observing(&mut h);
    let output = h.restart();
    assert!(
        proof_jobs(&output).is_empty(),
        "a fresh permit before its observe"
    );
    let job = system_job(&output);
    assert_eq!(
        job.serves.as_ref().map(|s| s.as_str()),
        Some(request_id.as_str())
    );
    assert_eq!(
        job.expects,
        Some(fabric_desktop_contracts::RequestState::ProvingFreshPermit)
    );
    let head = h.ledger_head();
    let _ = h.answer_observe(&order, found(&order, NAMED));
    assert_eq!(h.ledger_head(), head, "the old observe was matched");
    assert_eq!(h.state(&request_id), "proving_fresh_permit");
    let output = h.observe(&output, NAMED);
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(fresh.fence.event_revision.as_deref(), Some(NAMED));
    h.kill();
    let (observations, _) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 2);
    h.verify();
}

/// R5-7 and R5-13: a request whose agent is paused after its approval meets the gate, which
/// starts no system proof and no observe: the fresh permit starts at once with the stored
/// observation of its classification and the theory blocks `agent_not_paused`; the request is
/// not made stale. Paused while the card waits and then approved, or paused while the fresh
/// permit's system proof runs (the pause changes its fence), alike.
#[test]
fn a_request_whose_agent_is_paused_after_its_approval_is_blocked_agent_not_paused() {
    let mut h = Harness::new("obs-fresh-paused-gate", isabelle());
    h.setup();
    let mut requests = Vec::new();
    let blocked = |h: &mut Harness, request_id: &str, output: &Output| {
        assert!(
            observes_nothing(output),
            "a paused agent's event was observed"
        );
        let job = job_for(output, request_id, ProofPurpose::FreshPermit);
        assert!(job.facts.paused);
        assert_eq!(
            job.facts.event.as_ref().map(|e| e.revision.as_str()),
            Some(NAMED)
        );
        assert_eq!(job.fence.event_revision.as_deref(), Some(NAMED));
        let _ = h.prove_with(block_on(&job, "agent_not_paused"));
        assert_eq!(h.state(request_id), "blocked");
    };

    // Paused while the card waits, then approved.
    let (request_id, output) = update(&mut h);
    let output = h.observe(&output, NAMED);
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let _ = h.pause(AGENT, true);
    let (response, output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let _ = result(&response);
    blocked(&mut h, &request_id, &output);
    requests.push(request_id);

    // Paused while the fresh permit's system proof runs.
    let _ = h.pause(AGENT, false);
    let (request_id, _, output) = approved_update(&mut h);
    let system = system_job(&output);
    let _ = h.pause(AGENT, true);
    let output = h.prove_system(system_done(&system, Outcome::Permit));
    blocked(&mut h, &request_id, &output);
    requests.push(request_id);

    h.kill();
    for request_id in &requests {
        let (observations, _) = stored(&mut h, request_id);
        assert_eq!(observations.len(), 1, "a paused agent's observe was stored");
    }
    h.verify();
}

/// D.6.1's third row: a fresh permit proved again after a `Discard` observes its event again,
/// under a new system proof, before the proof starts again.
#[test]
fn a_discarded_fresh_permit_observes_the_event_again() {
    let mut h = Harness::new("obs-fresh-discard", isabelle());
    h.setup();
    let (request_id, grant, order) = fresh_observing(&mut h);
    let output = h.answer_observe(&order, found(&order, NAMED));
    let first = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    h.change_fence();
    let output = h.prove(&first, Outcome::Permit, &[&grant]);
    assert!(proof_jobs(&output).is_empty() && dispatches(&output).is_empty());
    assert_eq!(h.state(&request_id), "proving_fresh_permit");
    let output = h.observe(&output, NAMED);
    let second = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(second.facts.event, first.facts.event);
    let _ = h.dispatch(&second, &[&grant]);
    h.kill();
    let (observations, proofs) = stored(&mut h, &request_id);
    assert_eq!(observations.len(), 3);
    assert_eq!(proofs.len(), 3);
    h.verify();
}

/// D.6.1's second row: a fresh permit that starts from `allowed` or from `retry_wait` observes
/// the event first.
#[test]
fn a_fresh_permit_from_allowed_or_retry_wait_observes_first() {
    let mut h = Harness::new("obs-fresh-entries", isabelle());
    h.setup();
    // From `allowed`.
    let (request_id, output) = update(&mut h);
    let output = h.observe(&output, NAMED);
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[]);
    assert!(proof_jobs(&output).is_empty());
    assert_eq!(system_job(&output).serves, Some(id(&request_id)));
    assert_eq!(h.state(&request_id), "proving_fresh_permit");

    // From `retry_wait`.
    let (request_id, grant, order) = fresh_observing(&mut h);
    let output = h.answer_observe(&order, found(&order, NAMED));
    let job = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let dispatch = h.dispatch(&job, &[&grant]);
    let _ = h.attempt(
        &dispatch,
        fabric_broker_core::ports::AttemptReport::Transient {
            retry_after_ms: None,
        },
    );
    assert_eq!(h.state(&request_id), "retry_wait");
    h.advance(2_000);
    let output = h.tick();
    assert!(proof_jobs(&output).is_empty());
    assert_eq!(h.state(&request_id), "proving_fresh_permit");
    let output = h.observe(&output, NAMED);
    let job = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(job.fence.event_revision.as_deref(), Some(NAMED));
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    assert_eq!(dispatches(&output).len(), 1, "the retry was not dispatched");
    h.verify();
}

/// The fixed sentence of a request whose event is past the bounds of its evidence (D.6.2).
const TOO_LARGE: &str = "Google's copy of this event is too large for Fabric to keep a record of. \
                         Nothing was changed. Make this change in Google Calendar.";

/// An address of 320 bytes, the longest the schema allows, different for each `tag` and `n`.
fn long_address(tag: &str, n: usize) -> String {
    let label = |c: char| c.to_string().repeat(63);
    let domain = format!(
        "{}.{}.{}.{}",
        label('d'),
        label('e'),
        label('f'),
        label('g')
    );
    let address = format!("{:a>64}@{domain}", format!("{tag}{n}"));
    assert_eq!(address.len(), 320);
    address
}

/// The before-view of `event_id` at `revision` on `CALENDAR`, as the core stores it (its own
/// calendar, not created by Fabric), whose canonical form takes exactly `bytes` bytes:
/// attendees of 320-byte addresses, and the rest in the description.
fn view_of_size(event_id: &str, revision: &str, bytes: usize) -> Value {
    let mut view = json!({
        "event_id": event_id, "revision": revision, "calendar_id": CALENDAR,
        "fabric_created": false, "occurrence": null, "time": null, "title": null,
        "location": null, "description": "", "attendees": [], "organizer": null,
        "own_response": null
    });
    let mut len = canonical(&view).len();
    let mut attendees = Vec::new();
    loop {
        let attendee = json!({"email": long_address("v", attendees.len()),
                              "response": "needs_action"});
        let more = canonical(&attendee).len() + usize::from(!attendees.is_empty());
        if len + more > bytes {
            break;
        }
        len += more;
        attendees.push(attendee);
    }
    view["attendees"] = json!(attendees);
    view["description"] = json!("d".repeat(bytes - len));
    assert_eq!(canonical(&view).len(), bytes);
    let _: EventView = record(&view);
    view
}

/// A found answer for `order` at `NAMED` with the before-view `view` and the raw text `raw`.
fn found_with(order: &ObserveOrder, view: &Value, raw: &str) -> ObserveAnswer {
    ObserveAnswer::Found {
        event: observed_event(order, NAMED),
        before: record(view),
        evidence: raw.as_bytes().to_vec(),
    }
}

/// A found answer for `order` whose before-view takes `bytes` bytes.
fn found_with_view(order: &ObserveOrder, bytes: usize) -> ObserveAnswer {
    found_with(order, &view_of_size(EVENT, NAMED, bytes), "{}")
}

/// A found answer for `order` whose whole evidence, `{"before", "raw"}` in canonical form,
/// takes `bytes` bytes.
fn found_with_evidence(order: &ObserveOrder, bytes: usize) -> ObserveAnswer {
    let view = view_of_size(EVENT, NAMED, 400);
    let base = canonical(&json!({"before": view, "raw": ""})).len();
    found_with(order, &view, &"r".repeat(bytes - base))
}

/// The rows of `observation_evidence`.
fn evidence_rows(h: &Harness) -> i64 {
    h.raw()
        .query_row("SELECT count(*) FROM observation_evidence", [], |row| {
            row.get(0)
        })
        .expect("count the evidence rows")
}

/// D.6.2 and R5-24: an observe answer whose before-view, or whose whole evidence, is one byte
/// past its bound stores no observation and no evidence. In `validating` the request ends
/// `terminal_failure` `invalid_arguments` with the fixed sentence; in `proving_fresh_permit` it
/// ends `undecided` with the cause `observation_too_large` and nothing is dispatched. At either
/// bound the answer is stored. A paused agent learns nothing: its proof starts as D.6.3's first
/// paragraph says, and nothing is stored.
#[test]
fn an_observe_answer_one_byte_past_either_bound_stores_nothing_and_fails() {
    let mut h = Harness::new("obs-bounds", isabelle());
    h.setup();
    let past: [fn(&ObserveOrder) -> ObserveAnswer; 2] = [
        |order| found_with_view(order, MAX_BEFORE_VIEW_BYTES + 1),
        |order| found_with_evidence(order, MAX_EVIDENCE_BYTES + 1),
    ];
    let mut nothing_stored = Vec::new();
    for answer in past {
        // In `validating`.
        let (request_id, order) = observing(&mut h);
        let rows = evidence_rows(&h);
        let output = h.answer_observe(&order, answer(&order));
        assert!(proof_jobs(&output).is_empty() && observes_nothing(&output));
        assert_eq!(
            failure(&mut h, &request_id),
            ("invalid_arguments".to_owned(), TOO_LARGE.to_owned())
        );
        assert_eq!(evidence_rows(&h), rows, "evidence of a too large event");
        nothing_stored.push((request_id, 0));

        // In `proving_fresh_permit`.
        let (request_id, _, order) = fresh_observing(&mut h);
        let rows = evidence_rows(&h);
        let output = h.answer_observe(&order, answer(&order));
        assert!(proof_jobs(&output).is_empty() && dispatches(&output).is_empty());
        assert!(observes_nothing(&output));
        assert_eq!(h.state(&request_id), "undecided");
        assert_eq!(
            h.stored_cause(&request_id).as_deref(),
            Some("observation_too_large")
        );
        assert_eq!(h.details(&request_id)["undecided_reason"], json!("failed"));
        assert_eq!(evidence_rows(&h), rows, "evidence of a too large event");
        nothing_stored.push((request_id, 1));

        // A paused agent: the proof starts with nothing stored.
        let (request_id, order) = observing(&mut h);
        let _ = h.pause(AGENT, true);
        let rows = evidence_rows(&h);
        let output = h.answer_observe(&order, answer(&order));
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        assert!(job.facts.paused);
        assert_eq!(job.facts.event, None);
        assert_eq!(h.state(&request_id), "proving_classification");
        assert_eq!(evidence_rows(&h), rows, "evidence for a paused agent");
        let _ = h.pause(AGENT, false);
        nothing_stored.push((request_id, 0));
    }

    // At either bound the answer is stored and the request goes on.
    let at: [fn(&ObserveOrder) -> ObserveAnswer; 2] = [
        |order| found_with_view(order, MAX_BEFORE_VIEW_BYTES),
        |order| found_with_evidence(order, MAX_EVIDENCE_BYTES),
    ];
    let mut kept = Vec::new();
    for answer in at {
        let (request_id, order) = observing(&mut h);
        let rows = evidence_rows(&h);
        let output = h.answer_observe(&order, answer(&order));
        let _ = job_for(&output, &request_id, ProofPurpose::Classification);
        assert_eq!(evidence_rows(&h), rows + 1);
        kept.push(request_id);
    }

    h.kill();
    for (request_id, rows) in &nothing_stored {
        let (observations, _) = stored(&mut h, request_id);
        assert_eq!(observations.len(), *rows, "a too large event was stored");
    }
    let content = |h: &mut Harness, request_id: &str| -> Vec<u8> {
        let (observations, _) = stored(h, request_id);
        let evidence_id = observations[0].evidence_id.clone().expect("evidence");
        h.read(|r| r.evidence(&evidence_id))
            .expect("the evidence row")
    };
    let view: Value = serde_json::from_slice(&content(&mut h, &kept[0])).expect("JSON");
    assert_eq!(canonical(&view["before"]).len(), MAX_BEFORE_VIEW_BYTES);
    assert_eq!(content(&mut h, &kept[1]).len(), MAX_EVIDENCE_BYTES);
    h.verify();
}

/// D.6.2 and R5-25: a second observation of an event at a revision already observed, with the
/// same content, names the evidence row of the first and puts none. Another content at that
/// revision, and another revision, each get a row of their own.
#[test]
fn two_observations_of_one_event_at_one_revision_leave_one_evidence_row() {
    let mut h = Harness::new("obs-dedupe", isabelle());
    h.setup();
    let rows = evidence_rows(&h);
    let (first, output) = update(&mut h);
    let _ = h.observe(&output, NAMED);
    assert_eq!(evidence_rows(&h), rows + 1);
    let (second, output) = update(&mut h);
    let _ = h.observe(&output, NAMED);
    assert_eq!(
        evidence_rows(&h),
        rows + 1,
        "the same content was put twice"
    );

    // Another content at the same revision.
    let (third, order) = observing(&mut h);
    let mut answer = found(&order, NAMED);
    if let ObserveAnswer::Found { evidence, .. } = &mut answer {
        *evidence = b"{\"etag\":\"another text\"}".to_vec();
    }
    let _ = h.answer_observe(&order, answer);
    assert_eq!(evidence_rows(&h), rows + 2);

    // Another revision.
    let (fourth, order) = observing(&mut h);
    let _ = h.answer_observe(&order, found(&order, OTHER));
    assert_eq!(h.state(&fourth), "terminal_failure");
    assert_eq!(evidence_rows(&h), rows + 3);

    // The first content again: the latest row of the event is at another revision, so an older
    // row with an equal digest is not reused.
    let (fifth, order) = observing(&mut h);
    let _ = h.answer_observe(&order, found(&order, NAMED));
    assert_eq!(evidence_rows(&h), rows + 4);

    h.kill();
    let evidence_of = |h: &mut Harness, request_id: &str| {
        let (observations, _) = stored(h, request_id);
        assert_eq!(observations.len(), 1);
        observations[0].evidence_id.clone().expect("evidence")
    };
    let first = evidence_of(&mut h, &first);
    assert_eq!(evidence_of(&mut h, &second), first);
    let third = evidence_of(&mut h, &third);
    let fourth = evidence_of(&mut h, &fourth);
    assert!(third != first && fourth != first && fourth != third);
    let fifth = evidence_of(&mut h, &fifth);
    assert!(fifth != first && fifth != third && fifth != fourth);
    h.verify();
}

/// D.6.3's absent row and R5-27: an event Fabric created a moment ago that the provider does not
/// show is observed again as for a transient failure, at 2, 4 and 8 s, with nothing stored;
/// when the tries end, the absence is stored and the request ends `invalid_arguments` "There is
/// no such event." Once the create was applied `FRESH_CREATE_ABSENT_MS` ago, an absent answer
/// ends the request at once.
#[test]
fn an_absent_fresh_create_is_observed_again_until_its_tries_end() {
    let mut h = Harness::new("obs-fresh-create", isabelle());
    h.setup();
    let (create, grant, fresh) = h.approved(1, "call-create", "one_request");
    let order = h.dispatch(&fresh, &[&grant]);
    let created = order.provider_event_id.clone().expect("a reserved id");
    let _ = h.attempt(&order, applied_as_approved(&order));
    assert_eq!(h.state(&create), "reconciled");
    let applied_at = h.now;

    let (request_id, mut output) = call(&mut h, UPDATE, params(UPDATE, &created, NAMED));
    for wait in [2_000_u64, 4_000, 8_000] {
        let system = system_job(&output);
        let permitted = h.prove_system(system_done(&system, Outcome::Permit));
        let order = observe_order(&permitted);
        let head = h.ledger_head();
        let answered = h.answer_observe(&order, ObserveAnswer::Absent);
        assert!(proof_jobs(&answered).is_empty() && observes_nothing(&answered));
        assert_eq!(operations_after(&h, head), ["provider.observation"]);
        assert_eq!(h.state(&request_id), "validating");
        h.advance(wait - 1);
        assert!(observes_nothing(&h.tick()), "observed again early");
        h.advance(1);
        output = h.tick();
    }
    let system = system_job(&output);
    let permitted = h.prove_system(system_done(&system, Outcome::Permit));
    let order = observe_order(&permitted);
    let answered = h.answer_observe(&order, ObserveAnswer::Absent);
    assert!(proof_jobs(&answered).is_empty() && observes_nothing(&answered));
    assert_eq!(
        failure(&mut h, &request_id),
        (
            "invalid_arguments".to_owned(),
            "There is no such event.".to_owned()
        )
    );

    // The create moved to `applied` long enough ago: no retry.
    h.advance(applied_at + 300_000 - h.now);
    let (late, output) = call(&mut h, UPDATE, params(UPDATE, &created, NAMED));
    let system = system_job(&output);
    let permitted = h.prove_system(system_done(&system, Outcome::Permit));
    let order = observe_order(&permitted);
    let _ = h.answer_observe(&order, ObserveAnswer::Absent);
    assert_eq!(failure(&mut h, &late).0, "invalid_arguments");

    h.kill();
    for request_id in [&request_id, &late] {
        let (observations, _) = stored(&mut h, request_id);
        assert_eq!(observations.len(), 1, "a retried absence was stored");
        assert_eq!(observations[0].outcome, ObservationOutcome::Absent);
    }
    h.verify();
}

/// The full details of `request_id`.
fn full_details(h: &mut Harness, request_id: &str) -> Value {
    h.ok(
        "get_request_details",
        json!({"request_id": request_id, "redaction": "full"}),
    )
}

/// B.11.4 and R5-31: a request's details list its system proofs newest first, at most
/// `MAX_DETAIL_SYSTEM_PROOFS` (20) of them, and `more_system_proofs` is true exactly when older
/// ones were left out.
#[test]
fn details_with_21_system_proofs_show_the_newest_20_and_more_system_proofs() {
    let mut h = Harness::new("details-system-proofs", isabelle());
    h.setup();
    let (request_id, output) = update(&mut h);
    let _ = h.observe(&output, NAMED);
    let details = h.details(&request_id);
    assert_eq!(details["more_system_proofs"], json!(false));
    let proofs = details["system_proofs"].as_array().expect("a list").clone();
    assert_eq!(proofs.len(), 1);
    assert_eq!(
        proofs[0]["action"],
        json!({"kind": "refresh", "account_id": ACCOUNT, "calendar_id": CALENDAR,
               "event_id": null})
    );
    assert_eq!(proofs[0]["outcome"], json!("permit"));
    assert_eq!(proofs[0]["prover_kind"], json!("isabelle"));
    assert_eq!(proofs[0]["recorded_at"], timestamp(h.now));

    h.kill();
    let (_, rows) = stored(&mut h, &request_id);
    let first = rows[0].clone();
    let more = |from: usize, to: usize| {
        (from..to)
            .map(|n| fabric_storage::Mutation::SystemProofRecorded {
                proof: SystemProofRow {
                    proof_id: id(&format!("sysproof-more-{n}")),
                    recorded_at_ms: first.recorded_at_ms + i64::try_from(n).expect("small"),
                    ..first.clone()
                },
            })
            .collect::<Vec<_>>()
    };
    h.write(more(1, 20));
    let _ = h.start();
    let details = h.details(&request_id);
    assert_eq!(
        details["system_proofs"].as_array().expect("a list").len(),
        20
    );
    assert_eq!(details["more_system_proofs"], json!(false));

    h.kill();
    h.write(more(20, 21));
    let _ = h.start();
    let details = h.details(&request_id);
    let proofs = details["system_proofs"].as_array().expect("a list");
    assert_eq!(proofs.len(), 20);
    assert_eq!(details["more_system_proofs"], json!(true));
    assert_eq!(proofs[0]["proof_id"], json!("sysproof-more-20"));
    assert_eq!(proofs[19]["proof_id"], json!("sysproof-more-1"));
    assert!(
        proofs
            .iter()
            .all(|p| p["proof_id"] != json!(first.proof_id.as_str())),
        "the oldest system proof was sent"
    );
    h.verify();
}

/// R5-31: `private.before` is the before-view of the request's latest observe that found the
/// event: null for a request with no such observation, and null when that view passes
/// `MAX_BEFORE_VIEW_BYTES`; a view at the bound is sent. A redacted answer has no private part.
#[test]
fn private_before_is_the_latest_found_view_and_null_with_none_or_past_its_bound() {
    let mut h = Harness::new("details-before", isabelle());
    h.setup();
    // No observation: a create, and an update whose observe has not answered.
    let (create, _) = h.propose(1, "call-create");
    assert_eq!(
        full_details(&mut h, &create)["private"]["before"],
        Value::Null
    );
    let (waiting, _) = update(&mut h);
    assert_eq!(
        full_details(&mut h, &waiting)["private"]["before"],
        Value::Null
    );

    // The view the core stored, with its own calendar and Fabric mark.
    let (request_id, output) = update(&mut h);
    let _ = h.observe(&output, NAMED);
    let details = full_details(&mut h, &request_id);
    let before = &details["private"]["before"];
    assert_eq!(before["event_id"], json!(EVENT));
    assert_eq!(before["revision"], json!(NAMED));
    assert_eq!(before["calendar_id"], json!(CALENDAR));
    assert_eq!(before["fabric_created"], json!(false));
    assert_eq!(h.details(&request_id)["private"], Value::Null);

    // A later observation with a view at, then past, the bound.
    for (bytes, shown) in [
        (MAX_BEFORE_VIEW_BYTES, true),
        (MAX_BEFORE_VIEW_BYTES + 1, false),
    ] {
        h.kill();
        let (observations, _) = stored(&mut h, &request_id);
        let latest = observations.last().expect("an observation").clone();
        let view = view_of_size(EVENT, NAMED, bytes);
        let content = canonical(&json!({"before": view, "raw": "{}"}));
        let evidence_id = id(&format!("evidence-test-{bytes}"));
        h.write_with_evidence(
            vec![fabric_storage::Mutation::ObservationRecorded {
                observation: ObservationRow {
                    observation_id: id(&format!("observation-test-{bytes}")),
                    evidence_id: Some(evidence_id.clone()),
                    ..latest
                },
            }],
            vec![(evidence_id, content)],
        );
        let _ = h.start();
        let before = full_details(&mut h, &request_id)["private"]["before"].clone();
        if shown {
            assert_eq!(before, view);
        } else {
            assert_eq!(before, Value::Null, "a view past its bound was sent");
        }
    }
    h.verify();
}

/// `done` with the proof id `proof-{job}-{n}`, the form the harness gives the first proofs of a
/// run, so that the size measured does not depend on how many proofs the other tests made.
fn numbered(mut done: ProofDone, n: usize) -> ProofDone {
    let proof_id = id(&format!("proof-{}-{n}", done.job_id));
    if let Some(report) = done.report.as_mut() {
        report.proof_id = proof_id.clone();
    }
    if let Some(ruling) = done.ruling.as_mut() {
        ruling.proof_id = proof_id;
    }
    done
}

/// D.6.2's frame test, ruled by the lead (R5-34, R5-35, R5-48, R5-74): the largest
/// `get_request_details` answer fits `MAX_FRAME_BYTES`, at 999 128 bytes. A real invitation,
/// observed, approved and applied by Google with other content than approved (V23) with a small
/// view of the event, whose details fill `private.after`, `provider_event`, `notification` and
/// `owner_resolution_reason` on the real path; then every member is held at its largest size.
///
/// Values from outside the broker take the longest canonical form their schema allows:
/// - the agent's task: 1000 code points of U+0001, which canonical JSON writes in 6 bytes each;
/// - the invitation's 200 attendees: addresses of 320 bytes, the longest the schema allows;
/// - every provider ref (the action's event id and revision, the provider event, the event id
///   of each system proof's action): 1024 backslashes, which canonical JSON writes in 2 bytes
///   each;
/// - the account id and the calendar id, in the call and in each system proof's action: 128
///   characters, the longest id;
/// - the owner's frame ids of the decision and of the details request: 128 characters, so the
///   approval's command id and the answer's own id are the longest id;
/// - each enumeration at its longest value: `external_only` for the invitation's updates,
///   `uninterrupted_time` and `incomplete_data` for a warning, `need_approval` and `synthetic`
///   for a system proof, `availability` for a release, `transient_failure` for an attempt,
///   `not_requested` for the notification, `account_disconnected` for the owner's resolution,
///   `until_revoked` for the card's proposed duration and the approval's duration.
///   Three members pick the value whose whole member is largest instead: the status is
///   `blocked` with a denial, each system proof's action is a `reconcile`, which names a
///   calendar and an event, and the redaction is `full`, which shows the private member.
///
/// Texts the broker writes itself (the explanation of each warning, of the denial and of the
/// card's insufficiency) are 1000 code points of U+1F600, 4 bytes each: the broker's sentences
/// hold no control character, and no other character takes more than 4 bytes. The rule of the
/// denial and of the insufficiency has 64 characters.
///
/// The views: a before-view at `MAX_BEFORE_VIEW_BYTES` and an after-view of the rest of
/// `MAX_DETAIL_VIEWS_BYTES`. The lists: 200 proof ids, 20 attempts, 50 warnings, 20 system
/// proofs and 20 releases of 50 grant ids each, with both `more_*` booleans. Ids the broker or
/// the prover makes have the length they make.
#[test]
fn the_largest_request_details_answer_fits_one_frame() {
    let account = format!("account{}", "a".repeat(121));
    let calendar = format!("calendar{}", "c".repeat(120));
    assert_eq!((account.len(), calendar.len()), (128, 128));
    let provider_ref = || "\\".repeat(1024);
    assert_eq!(canonical(&json!(provider_ref())).len(), 2 + 2 * 1024);
    let task = "\u{1}".repeat(1000);
    assert_eq!(canonical(&json!(task)).len(), 2 + 6 * 1000);
    let frame_id = |tag: &str| format!("{tag}{}", "o".repeat(128 - tag.len()));
    let mut h = Harness::new("details-frame", isabelle());
    let _ = h.seed(
        &[AGENT],
        vec![account_with_drafts(&account, &[&calendar], DRAFTS)],
    );
    let _ = h.connect(1, AGENT);
    let mut arguments = params(INVITATION, &provider_ref(), &provider_ref());
    arguments["account_id"] = json!(account);
    arguments["calendar_id"] = json!(calendar);
    arguments["attendees"] = json!((0..200).map(|n| long_address("i", n)).collect::<Vec<_>>());
    arguments["send_updates"] = json!("external_only");
    arguments["task"] = json!(task);
    let (request_id, output) = call(&mut h, INVITATION, arguments);
    let output = h.observe(&output, &provider_ref());
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove_with(numbered(proof_done(&job, Outcome::NeedApproval, &[]), 0));
    let pending = h.details(&request_id)["request"].clone();
    let (response, output) = h.send(
        &frame_id("decide-"),
        "decide_request",
        json!({
            "request_id": request_id,
            "request_digest": pending["request_digest"],
            "expected_revision": pending["revision"],
            "decision": "approve",
            "selected": null,
            "duration": {"kind": "one_request"}
        }),
    );
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("a grant")
        .to_owned();
    let output = h.observe(&output, &provider_ref());
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let output = h.prove_with(numbered(proof_done(&fresh, Outcome::Permit, &[&grant]), 1));
    let order = dispatches(&output).pop().expect("a dispatch order");
    // Google applied the invitation with other content than approved (V23) and its view of the
    // event came with the answer: the details fill every member of the change on the real path.
    let raw = canonical(&json!({"id": provider_ref(), "etag": OTHER}));
    let mut after = view_of_size(&provider_ref(), OTHER, 4096);
    after["calendar_id"] = json!(calendar);
    let _ = h.attempt_with_view(
        &order,
        fabric_broker_core::ports::AttemptReport::Applied {
            event: Some(fabric_desktop_contracts::common::EventRef {
                event_id: ProviderRef::new(provider_ref()).expect("an event id"),
                revision: ProviderRef::new(OTHER).expect("a revision"),
            }),
            confirmed: false,
            notification: fabric_broker_core::ports::Notification::Sent,
            returned: Some(fabric_broker_core::ports::ReturnedEvent {
                raw: raw.into_bytes(),
                differs: vec!["title"],
            }),
        },
        Some(record(&after)),
    );
    let (mut response, _) = h.send(
        &frame_id("details-"),
        "get_request_details",
        json!({"request_id": request_id, "redaction": "full"}),
    );
    let real = &response["result"];
    assert_eq!(
        real["request"]["status"]["state"],
        json!("needs_owner_resolution"),
        "{real}"
    );
    assert_eq!(real["private"]["after"], after);
    assert_eq!(
        real["provider_event"],
        json!({"event_id": provider_ref(), "revision": OTHER})
    );
    assert_eq!(real["notification"], json!("sent"));
    assert_eq!(real["owner_resolution_reason"], json!("applied_differs"));
    assert!(real["private"]["before"].is_object(), "{real}");
    let at = timestamp(h.now);
    let hex = |tag: &str, n: usize| format!("{tag}{n:032x}");
    let proof_id = |n: usize| format!("{n:064x}");
    let details = &mut response["result"];
    details["private"]["before"] = view_of_size(EVENT, NAMED, MAX_BEFORE_VIEW_BYTES);
    details["private"]["after"] =
        view_of_size(EVENT, OTHER, MAX_DETAIL_VIEWS_BYTES - MAX_BEFORE_VIEW_BYTES);
    details["private"]["warnings"] = json!(
        (0..50)
            .map(
                |_| json!({"kind": "uninterrupted_time", "status": "incomplete_data",
                            "explanation": "\u{1F600}".repeat(1000), "observed_at": at})
            )
            .collect::<Vec<_>>()
    );
    details["proof_ids"] = json!((0..200).map(proof_id).collect::<Vec<_>>());
    details["attempts"] = json!(
        (1..=20)
            .map(
                |n| json!({"number": n, "proof_id": proof_id(n), "started_at": at,
                            "finished_at": at, "outcome": "transient_failure"})
            )
            .collect::<Vec<_>>()
    );
    details["provider_event"] = json!({"event_id": provider_ref(), "revision": provider_ref()});
    details["request"]["status"] = json!({
        "state": "blocked",
        "denial": {"rule": "r".repeat(64), "explanation": "\u{1F600}".repeat(1000),
                   "proof_id": proof_id(3_000)},
    });
    details["card"]["insufficiency"]["explanation"] = json!("\u{1F600}".repeat(1000));
    details["card"]["insufficiency"]["rule"] = json!("r".repeat(64));
    details["card"]["proposed_duration"] = json!({"kind": "until_revoked"});
    details["approval"]["duration"] = json!({"kind": "until_revoked"});
    details["owner_resolution_reason"] = json!("account_disconnected");
    details["notification"] = json!("not_requested");
    details["system_proofs"] = json!(
        (0..20)
            .map(|n| json!({"proof_id": proof_id(1_000 + n),
                            "action": {"kind": "reconcile",
                                       "account_id": account,
                                       "calendar_id": calendar,
                                       "event_id": provider_ref()},
                            "outcome": "need_approval", "prover_kind": "synthetic",
                            "recorded_at": at}))
            .collect::<Vec<_>>()
    );
    details["more_system_proofs"] = json!(true);
    details["releases"] = json!(
        (0..20)
            .map(|n| json!({"release_id": hex("release-", n),
                            "request_id": hex("request-", n),
                            "kind": "availability",
                            "proof_id": proof_id(2_000 + n),
                            "grant_ids": (0..50).map(|g| hex("grant-", n * 50 + g))
                                .collect::<Vec<_>>(),
                            "released_at": at}))
            .collect::<Vec<_>>()
    );
    details["more_releases"] = json!(true);

    // Every member is within the contract's bounds; the frame's own bound is measured below.
    let _: RequestDetails = serde_json::from_value(response["result"].clone())
        .unwrap_or_else(|refusal| panic!("not a contract answer: {refusal}"));
    let bytes = canonical(&response).len();
    let part = |name: &str| canonical(&response["result"][name]).len();
    let private = |name: &str| canonical(&response["result"]["private"][name]).len();
    let parts = format!(
        "frame {bytes} of {MAX_FRAME_BYTES}: before {}, after {}, action {}, warnings {}, \
         request {} (status {}), card {} (insufficiency {}), approval {}, authorization {}, \
         proof_ids {}, attempts {}, system_proofs {}, releases {}, provider_event {}",
        private("before"),
        private("after"),
        private("action"),
        private("warnings"),
        part("request"),
        canonical(&response["result"]["request"]["status"]).len(),
        part("card"),
        canonical(&response["result"]["card"]["insufficiency"]).len(),
        part("approval"),
        part("authorization"),
        part("proof_ids"),
        part("attempts"),
        part("system_proofs"),
        part("releases"),
        part("provider_event"),
    );
    eprintln!("{parts}");
    assert!(bytes <= MAX_FRAME_BYTES, "{parts}");
    assert_eq!(bytes, 999_128, "{parts}");
    let frame = decode(Entry::OwnerResponse, canonical(&response).as_bytes())
        .unwrap_or_else(|refusal| panic!("not a contract frame: {refusal}"));
    assert_eq!(frame.to_line().len() - 1, bytes);
    h.verify();
}

/// v01 (B.16.2): an agent with no grant for it names one event at its revision, which the
/// observe finds timed from 10:00 to 11:00; two updates set only a start, one at 12:00, after
/// the event's end, and one at 09:00, before its start. Each is observed and classified, and
/// each opens a card: no check of the start against the event's end runs before the
/// classification. Their first answers are the same bytes but for their call ids and request
/// ids, so the answer tells the agent nothing of the event's times.
#[test]
fn an_update_whose_start_is_after_the_events_end_gets_the_same_first_answer_as_one_before_it() {
    let mut h = Harness::new("v01", isabelle());
    h.setup();
    let time = json!({"kind": "timed",
                      "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
                      "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"}});
    let mut answers = Vec::new();
    for (call_id, start) in [
        ("call-after", "2026-11-27T12:00:00+01:00"),
        ("call-before", "2026-11-27T09:00:00+01:00"),
    ] {
        let mut params = params(UPDATE, EVENT, NAMED);
        params["changes"]["title"] = Value::Null;
        params["changes"]["start"] = json!({"date_time": start, "zone": "Europe/Berlin"});
        let (request_id, output) = h.propose_call(1, call_id, UPDATE, params);
        let job = system_job(&output);
        let output = h.prove_system(system_done(&job, Outcome::Permit));
        let order = observe_order(&output);
        let mut answer = found(&order, NAMED);
        if let ObserveAnswer::Found { before, .. } = &mut answer {
            let mut view = serde_json::to_value(&*before).expect("a view is JSON");
            view["time"] = time.clone();
            *before = record(&view);
        }
        let output = h.answer_observe(&order, answer);
        assert!(
            output.agent.is_empty(),
            "answered before the classification"
        );
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        assert!(
            offered_grants(&job).is_empty(),
            "{:?}",
            offered_grants(&job)
        );
        let output = h.prove(&job, Outcome::NeedApproval, &[]);
        assert_eq!(h.state(&request_id), "pending_approval");
        assert_ne!(h.details(&request_id)["card"], Value::Null);
        let replies = agent_replies(&output, 1);
        assert_eq!(replies.len(), 1, "{replies:?}");
        let mut reply = replies[0].clone();
        assert_eq!(reply["result"]["result"], Value::Null);
        reply["id"] = json!("masked");
        reply["result"]["request"]["request_id"] = json!("masked");
        answers.push(reply);
    }
    assert_eq!(answers[0], answers[1]);
    h.verify();
}
