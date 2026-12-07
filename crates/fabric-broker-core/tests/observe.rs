//! The observation before a proof (phase 2 design D.6, B.11, rulings R5-9 to R5-14 and R5-22
//! to R5-28): the system proof on `Refresh`, the observe order it permits, and every row of
//! D.6.3's `validating` column.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use fabric_broker_core::ports::{
    ObserveAnswer, ObserveOrder, OrderProof, ProofDone, ProofJob, ProverStatus, ReadFailure,
    SystemProofJob,
};
use fabric_broker_core::{Input, Output};
use fabric_desktop_contracts::common::FailureCode;
use fabric_desktop_contracts::owner::{Mode, ProfileRows, ProofOutcome, ProofPurpose};
use fabric_desktop_contracts::scalar::{Digest, ProviderRef};
use fabric_storage::{ObservationOutcome, ObservationRow, ProverKind, SystemProofRow};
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
    let (reply, output) = h.call(1, &call_id, tool, params);
    (request_id_of(&reply), output)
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

/// B.16.2 s01 (B.11.3, R5-10, R5-11): a system proof is recorded whatever its outcome, with its
/// job's digest, and only an Isabelle permit issues its observe, which names the proof. A
/// result with no report, or with a report bound to another digest, is not recorded. Every
/// refused result ends the request `undecided` with the cause `observation_failed`, through
/// `proving_classification`, in one `system.proof` commit. A result of no job in flight changes
/// nothing a `Tick` at the same time does not.
#[test]
fn a_system_proof_is_recorded_whatever_its_outcome_and_only_a_permit_issues_its_order() {
    let mut h = Harness::new("obs-s01", isabelle());
    h.setup();
    let mut cases = Vec::new();
    for outcome in [
        Outcome::Permit,
        Outcome::Block,
        Outcome::NeedApproval,
        Outcome::Undecided,
    ] {
        let (request_id, output) = update(&mut h);
        let job = system_job(&output);
        let done = system_done(&job, outcome);
        let head = h.ledger_head();
        let output = h.prove_system(done.clone());
        assert_eq!(operations_after(&h, head)[0], "system.proof");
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
            assert_eq!(
                h.stored_cause(&request_id).as_deref(),
                Some("observation_failed")
            );
        }
        cases.push((request_id, job, Some(done)));
    }
    let (request_id, output) = update(&mut h);
    let job = system_job(&output);
    let _ = h.prove_system(system_no_report(&job));
    assert_eq!(h.state(&request_id), "undecided");
    assert_eq!(
        h.stored_cause(&request_id).as_deref(),
        Some("observation_failed")
    );
    cases.push((request_id, job, None));
    let (request_id, output) = update(&mut h);
    let job = system_job(&output);
    let mut unbound = system_done(&job, Outcome::Permit);
    unbound.action_digest =
        Some(Digest::new(format!("sha256:{}", "e".repeat(64))).expect("a digest"));
    let output = h.prove_system(unbound);
    assert!(observes_nothing(&output));
    assert_eq!(h.state(&request_id), "undecided");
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
/// revision, evidence that is not UTF-8) is handled as `Failed(Rejected { provider_rejected })`:
/// nothing is stored.
#[test]
fn a_found_answer_that_does_not_fit_its_order_is_a_refused_read() {
    let mut h = Harness::new("obs-misfit", isabelle());
    h.setup();
    let breaks: [fn(&mut ObserveAnswer); 3] = [
        |answer| {
            if let ObserveAnswer::Found { event, .. } = answer {
                event.event_id = "evt-other-0001".to_owned();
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
/// gets for that status, through `proving_classification`.
#[test]
fn an_update_while_isabelle_is_not_ready_ends_undecided_with_its_cause() {
    let mut h = Harness::new("obs-not-ready", isabelle_starting());
    h.setup();
    let (request_id, output) = update(&mut h);
    assert!(observes_nothing(&output) && proof_jobs(&output).is_empty());
    assert_eq!(h.state(&request_id), "undecided");
    assert_eq!(
        h.stored_cause(&request_id).as_deref(),
        Some("prover_starting")
    );
    let _ = h.handle(Input::ProverHealth(ProverStatus::Unavailable(None)));
    let (request_id, output) = update(&mut h);
    assert!(observes_nothing(&output));
    assert_eq!(
        h.stored_cause(&request_id).as_deref(),
        Some("prover_not_running")
    );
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
/// system proofs, two observes, two agent proofs and one dispatch, in eleven commits.
#[test]
fn an_approved_update_is_observed_before_its_classification_and_before_its_fresh_permit() {
    let mut h = Harness::new("obs-fresh-count", isabelle());
    h.setup();
    let head = h.ledger_head();
    let (request_id, output) = update(&mut h);
    let system = system_job(&output);
    let output = h.prove_system(system_done(&system, Outcome::Permit));
    let order = observe_order(&output);
    let output = h.answer_observe(&order, found(&order, NAMED));
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
    let (response, output) = h.decide(&request_id, "approve", json!({"kind": "one_request"}));
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("a grant")
        .to_owned();
    let system = system_job(&output);
    let output = h.prove_system(system_done(&system, Outcome::Permit));
    let order = observe_order(&output);
    let output = h.answer_observe(&order, found(&order, NAMED));
    let job = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let _ = h.dispatch(&job, &[&grant]);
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

/// D.6.3, `proving_fresh_permit`, the system proof does not permit: a block, a result with no
/// report and the system proof's watchdog each end the request `undecided` with the cause
/// `observation_failed`, in one `system.proof` commit; while the Isabelle prover is not ready,
/// no system proof starts and the cause is the one an agent proof gets for that status.
#[test]
fn a_system_proof_that_does_not_permit_a_fresh_permit_ends_it_undecided() {
    let mut h = Harness::new("obs-fresh-refused", isabelle());
    h.setup();
    for refusal in 0..3 {
        let (request_id, _, output) = approved_update(&mut h);
        let job = system_job(&output);
        let head = h.ledger_head();
        let output = match refusal {
            0 => h.prove_system(system_done(&job, Outcome::Block)),
            1 => h.prove_system(system_no_report(&job)),
            _ => {
                h.advance(job.deadline_ms + 1 - h.now);
                h.tick()
            }
        };
        assert!(proof_jobs(&output).is_empty() && observes_nothing(&output));
        assert_eq!(operations_after(&h, head), ["system.proof"], "{refusal}");
        assert_eq!(h.state(&request_id), "undecided", "{refusal}");
        assert_eq!(
            h.stored_cause(&request_id).as_deref(),
            Some("observation_failed")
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
