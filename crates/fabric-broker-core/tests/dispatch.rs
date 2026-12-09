//! Authorizations across a restart, retries and the clock (design 5.1, 5.7, 5.8, D16, D34;
//! section 9.3 c05, c26, c29). Gate G2a rows DEF-4, "Expire grants; restart" and "Kill Isabelle /
//! budget (store half)" (design 7.3).

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    AttemptReport, ListAnswer, ListDone, ObserveAnswer, ObserveDone, ProverCause, ReadAnswer,
    ReadBack, ReadDone, ReconcileDone, SystemAction, SystemProofDone, system_action_digest,
};
use fabric_broker_core::{Input, Job, ORDER_WATCHDOG_MARGIN_MS, Output, RetryPolicy};
use fabric_desktop_contracts::Limits;
use fabric_desktop_contracts::common::CalendarRef;
use fabric_desktop_contracts::owner::{ProofOutcome, ProofPurpose};
use fabric_storage::{AuthorizationState, SCHEMA_VERSION};
use serde_json::json;

/// c05. Design DEF-4, 5.8 and 3.5 (`authorizations`): an authorization from before a restart is
/// never handed off, even within its 60 s: a consumed one stays consumed and its call is not
/// repeated; an issued one is voided `broker_restart` and a new proof issues a new one.
#[test]
fn an_authorization_from_before_a_restart_is_never_handed_off() {
    // Consumed stays consumed.
    let mut h = Harness::new("c05a", isabelle());
    h.setup();
    let (request_id, grant, fresh) = h.approved(1, "call-1", "until_revoked");
    let order = h.dispatch(&fresh, &[&grant]);
    h.kill();
    h.advance(10_000);
    let output = h.start();
    assert!(
        dispatches(&output).is_empty(),
        "a consumed authorization was handed off again"
    );
    assert_eq!(h.state(&request_id), "outcome_unknown");
    h.kill();
    let authorization = h
        .read(|r| r.authorization(&authorization_of(&order).authorization_id))
        .expect("the authorization stays");
    assert_eq!(authorization.state, AuthorizationState::Consumed);
    h.verify();

    // Issued is voided.
    let mut h = Harness::new("c05b", isabelle());
    h.setup();
    let (request_id, grant, fresh) = h.approved(1, "call-1", "until_revoked");
    h.inject_fault("request.dispatch");
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_some());
    h.kill();
    h.clear_faults();
    let issued = h
        .read(|r| r.latest_authorization_of(&id(&request_id)))
        .expect("an authorization was issued");
    assert_eq!(issued.state, AuthorizationState::Issued);

    h.advance(10_000);
    let output = h.start();
    assert!(
        dispatches(&output).is_empty(),
        "an issued authorization outlived its run"
    );
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let order = h.dispatch(&fresh, &[&grant]);
    assert_ne!(
        authorization_of(&order).authorization_id,
        issued.authorization.authorization_id,
        "the old authorization was handed off"
    );
    h.kill();
    let old = h
        .read(|r| r.authorization(&issued.authorization.authorization_id))
        .expect("the old authorization stays");
    assert_eq!(old.state, AuthorizationState::Voided);
    assert_eq!(
        h.void_reason(issued.authorization.authorization_id.as_str())
            .as_deref(),
        Some("broker_restart")
    );
    h.verify();
}

/// The explanation of a change whose retry budget is spent. It names no provider, so it holds
/// on the practice calendar as on any other.
const RETRY_BUDGET_SPENT: &str =
    "The calendar failed for a passing reason too often; the retry budget is spent.";

/// c26. Design 5.7 (`dispatching -> retry_wait`), D16 and `RetryPolicy::PLAN`: transient
/// failures wait 2, 4 and 8 s; the fourth transient attempt ends `terminal_failure` with
/// `retry_budget_exhausted` and an explanation that names no provider; a provider hint that would
/// wake after the 120 s budget ends it at once.
#[test]
fn the_retry_budget_ends_in_retry_budget_exhausted() {
    let mut h = Harness::new("c26", isabelle());
    h.setup();
    let (request_id, grant, fresh) = h.approved(1, "call-1", "until_revoked");
    let mut order = h.dispatch(&fresh, &[&grant]);
    assert_eq!(order.attempt, 1);

    for (n, wait) in RetryPolicy::PLAN.backoff_ms.into_iter().enumerate() {
        let output = h.attempt(
            &order,
            AttemptReport::Transient {
                retry_after_ms: None,
            },
        );
        assert!(output.jobs.is_empty());
        assert_eq!(h.state(&request_id), "retry_wait");
        assert_eq!(h.broker().next_due_ms(), Some(h.now + wait));

        h.advance(wait - 1);
        let output = h.tick();
        assert!(output.jobs.is_empty(), "a retry started early");
        h.advance(1);
        let output = h.tick();
        let job = job_for(&output, &request_id, ProofPurpose::FreshPermit);
        order = h.dispatch(&job, &[&grant]);
        assert_eq!(order.attempt, u32::try_from(n).expect("a small number") + 2);
    }

    let output = h.attempt(
        &order,
        AttemptReport::Transient {
            retry_after_ms: None,
        },
    );
    assert!(output.jobs.is_empty());
    let details = h.details(&request_id);
    assert_eq!(
        details["request"]["status"]["state"],
        json!("terminal_failure")
    );
    assert_eq!(
        details["request"]["status"]["failure"]["code"],
        json!("retry_budget_exhausted")
    );
    assert_eq!(
        details["request"]["status"]["failure"]["explanation"],
        json!(RETRY_BUDGET_SPENT)
    );
    let attempts = details["attempts"].as_array().expect("attempts").clone();
    assert_eq!(attempts.len(), 4);
    assert!(
        attempts
            .iter()
            .all(|a| a["outcome"] == json!("transient_failure"))
    );

    // A hint past the budget.
    let (hinted, output) = h.propose(1, "call-2");
    let job = job_for(&output, &hinted, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    let fresh = job_for(&output, &hinted, ProofPurpose::FreshPermit);
    let order = h.dispatch(&fresh, &[&grant]);
    let output = h.attempt(
        &order,
        AttemptReport::Transient {
            retry_after_ms: Some(RetryPolicy::PLAN.budget_ms + 1_000),
        },
    );
    assert!(output.jobs.is_empty());
    let details = h.details(&hinted);
    assert_eq!(
        details["request"]["status"]["state"],
        json!("terminal_failure")
    );
    assert_eq!(
        details["request"]["status"]["failure"]["code"],
        json!("retry_budget_exhausted")
    );
    assert_eq!(
        details["request"]["status"]["failure"]["explanation"],
        json!(RETRY_BUDGET_SPENT)
    );
    h.verify();
}

/// c29. Design D34 and 5.1 (clock): a wall clock that goes back mid-run neither halts the broker
/// nor lowers time: the step reports the change on stderr, new records carry the last time, the
/// ledger's times never decrease, and lifetimes run on at wall rate from the floored clock.
///
/// Section 9.3 checks the lifetime with an authorization issued before the step. An issued
/// authorization never survives a step through the public API (5.1: an accepted permit is
/// dispatched in the same step), so the 24 h approval card stands in for it.
#[test]
fn a_backward_clock_step_neither_halts_nor_lowers_time() {
    let mut h = Harness::new("c29", isabelle());
    h.setup();
    let card = h.pending(1, "call-1");
    let opened = h.now;
    let step = 600_000;

    h.now = opened - step;
    let output = h.tick();
    assert!(output.halt.is_none(), "a backward clock halted the broker");
    assert_eq!(
        output.stderr.len(),
        1,
        "the clock change was not reported once"
    );

    let (later, output) = h.propose(1, "call-2");
    assert!(output.halt.is_none());
    assert_eq!(
        h.details(&later)["request"]["received_at"],
        timestamp(opened),
        "a record was dated before the last commit"
    );

    let expires = opened + Limits::CD_G0.approval_expiry_seconds.get() * 1_000;
    h.now = expires - step - 1;
    let _ = h.tick();
    assert_eq!(h.state(&card), "pending_approval");
    h.now = expires - step + 1;
    let _ = h.tick();
    assert_eq!(h.state(&card), "expired");

    let ledger = h.ledger();
    assert!(
        ledger
            .windows(2)
            .all(|w| w[0].committed_at_ms <= w[1].committed_at_ms),
        "the ledger's time went back"
    );
    h.verify();
}

/// One answer of each of four provider order kinds, in order: observe, read, reconcile, list,
/// each naming order 1, which is not in flight when the answer comes. `None` is a `Tick`.
fn provider_answer(which: Option<usize>, now: u64) -> Input {
    match which {
        None => Input::Tick,
        Some(0) => Input::Observed(ObserveDone {
            order_id: 1,
            answer: ObserveAnswer::Absent,
            finished_at_ms: now,
            account_signal: None,
        }),
        Some(1) => Input::ReadDone(ReadDone {
            order_id: 1,
            answer: ReadAnswer::Stopped,
            finished_at_ms: now,
            account_signal: None,
        }),
        Some(2) => Input::Reconciled(
            ReconcileDone {
                order_id: 1,
                read_back: ReadBack::NotFound,
                finished_at_ms: now,
                account_signal: None,
            },
            None,
        ),
        Some(_) => Input::Listed(ListDone {
            order_id: 1,
            account_id: id(ACCOUNT),
            answer: ListAnswer::TooMany,
            finished_at_ms: now,
            account_signal: None,
        }),
    }
}

/// What an output holds, without the ids a run draws at random: the number of owner frames
/// and agent replies, the closed connections, each job's kind with its purpose or attempt,
/// the stderr lines and whether it halted.
fn shape(output: &Output) -> (usize, usize, Vec<u64>, Vec<String>, Vec<String>, bool) {
    let jobs = output
        .jobs
        .iter()
        .map(|job| match job {
            Job::Prove(p) => format!("prove {:?}", p.purpose),
            Job::ProveSystem(p) => format!("prove system {}", p.action.kind().name()),
            Job::Dispatch(d) => format!("dispatch {} {}", d.order_id, d.attempt),
            Job::Observe(_) => "observe".to_owned(),
            Job::Read(_) => "read".to_owned(),
            Job::Reconcile(_) => "reconcile".to_owned(),
            Job::List(_) => "list".to_owned(),
            Job::Connect(_) => "connect".to_owned(),
            Job::Supersede(_) => "supersede".to_owned(),
            Job::Forget(_) => "forget".to_owned(),
            Job::Unlink(_) => "unlink".to_owned(),
        })
        .collect();
    (
        output.owner.len(),
        output.agent.len(),
        output.close.iter().map(|c| c.0).collect(),
        jobs,
        output.stderr.clone(),
        output.halt.is_some(),
    )
}

/// R4-15 (design 0.5.4): the core ignores an observe, read, reconcile or list answer that names
/// no order in flight of its kind. With a retry due, the input runs the due work a `Tick` at the
/// same time runs and nothing more: the same ledger head, the same output and the same state.
/// While the store is unavailable each answers what a `Tick` answers and stores nothing.
#[test]
fn a_provider_answer_no_order_asked_for_changes_nothing() {
    // The normal mode, with a retry due: each run is the same up to the input.
    let run = |which: Option<usize>| {
        let mut h = Harness::new("r4-15", isabelle());
        h.setup();
        let (request_id, grant, fresh) = h.approved(1, "call-1", "until_revoked");
        let order = h.dispatch(&fresh, &[&grant]);
        let _ = h.attempt(
            &order,
            AttemptReport::Transient {
                retry_after_ms: None,
            },
        );
        assert_eq!(h.state(&request_id), "retry_wait");
        h.advance(RetryPolicy::PLAN.backoff_ms[0]);
        let input = provider_answer(which, h.now);
        let output = h.handle(input);
        let _ = job_for(&output, &request_id, ProofPurpose::FreshPermit);
        let state = h.state(&request_id);
        h.kill();
        (h.ledger_head(), shape(&output), state)
    };
    let tick = run(None);
    for which in 0..4 {
        assert_eq!(run(Some(which)), tick, "answer {which}");
    }

    // The unavailable mode.
    let mut h = Harness::new("r4-15-unavailable", no_prover());
    let _ = h.quit();
    h.raw()
        .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
        .expect("mark the store as written by a newer build");
    h.advance(1_000);
    let _ = h.start();
    assert!(!h.broker().store_ready());
    let head = h.ledger_head();
    let tick = shape(&h.tick());
    for which in 0..4 {
        let input = provider_answer(Some(which), h.now);
        assert_eq!(shape(&h.handle(input)), tick, "answer {which}");
        assert_eq!(h.ledger_head(), head, "answer {which} stored something");
    }
    assert!(!h.broker().store_ready());
}

/// A system proof's result for job id 1: a permit with its report, or no report.
fn system_answer(permit: bool) -> Input {
    let action = SystemAction::Refresh {
        calendar: CalendarRef {
            account_id: id(ACCOUNT),
            calendar_id: id(CALENDAR),
        },
    };
    Input::SystemProofDone(SystemProofDone {
        job_id: 1,
        proof_id: permit.then(|| id("proof-system-1")),
        outcome: if permit {
            ProofOutcome::Permit
        } else {
            ProofOutcome::Undecided
        },
        action_digest: permit.then(|| system_action_digest(&action)),
        failing_rule: None,
        undecided_reason: None,
        check_theory_text: None,
        cause: (!permit).then_some(ProverCause::NotRunning),
    })
}

/// A system proof's result whose job id is in no system job in flight is ignored, with a report
/// or without: here job id 1 is an agent proof job. With a retry due, the input runs the due
/// work a `Tick` at the same time runs and nothing more. While the store is unavailable it
/// answers what a `Tick` answers and stores nothing.
#[test]
fn a_system_proof_result_no_job_asked_for_changes_nothing() {
    let run = |permit: Option<bool>| {
        let mut h = Harness::new("system-result", isabelle());
        h.setup();
        let (request_id, grant, fresh) = h.approved(1, "call-1", "until_revoked");
        let order = h.dispatch(&fresh, &[&grant]);
        let _ = h.attempt(
            &order,
            AttemptReport::Transient {
                retry_after_ms: None,
            },
        );
        assert_eq!(h.state(&request_id), "retry_wait");
        h.advance(RetryPolicy::PLAN.backoff_ms[0]);
        let input = permit.map_or(Input::Tick, system_answer);
        let output = h.handle(input);
        let _ = job_for(&output, &request_id, ProofPurpose::FreshPermit);
        let state = h.state(&request_id);
        h.kill();
        (h.ledger_head(), shape(&output), state)
    };
    let tick = run(None);
    for permit in [true, false] {
        assert_eq!(run(Some(permit)), tick, "permit {permit}");
    }

    let mut h = Harness::new("system-result-unavailable", no_prover());
    let _ = h.quit();
    h.raw()
        .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
        .expect("mark the store as written by a newer build");
    h.advance(1_000);
    let _ = h.start();
    assert!(!h.broker().store_ready());
    let head = h.ledger_head();
    let tick = shape(&h.tick());
    for permit in [true, false] {
        assert_eq!(
            shape(&h.handle(system_answer(permit))),
            tick,
            "permit {permit}"
        );
        assert_eq!(h.ledger_head(), head, "permit {permit} stored something");
    }
    assert!(!h.broker().store_ready());
}

/// o01, R5-18 and R5-19 through the broker. An observe answer that carries a dispatch's order id
/// is of another kind: it changes nothing a `Tick` at the same time does not, and the dispatch
/// stays in flight, so its own answer still finishes its attempt. A dispatch whose answer is
/// withheld ends at its watchdog in one `request.attempt` row correlated with its request.
#[test]
fn a_dispatch_is_matched_by_its_kind_and_its_watchdog_commits_request_attempt() {
    // Another kind under the dispatch's order id.
    let run = |observe: bool| {
        let mut h = Harness::new("o01-kind", isabelle());
        h.setup();
        let (request_id, grant, fresh) = h.approved(1, "call-1", "until_revoked");
        let order = h.dispatch(&fresh, &[&grant]);
        let input = if observe {
            Input::Observed(ObserveDone {
                order_id: order.order_id,
                answer: ObserveAnswer::Absent,
                finished_at_ms: h.now,
                account_signal: None,
            })
        } else {
            Input::Tick
        };
        let output = h.handle(input);
        let seen = (h.ledger_head(), shape(&output), h.state(&request_id));
        let _ = h.attempt(
            &order,
            AttemptReport::Transient {
                retry_after_ms: None,
            },
        );
        assert_eq!(
            h.state(&request_id),
            "retry_wait",
            "the dispatch left flight"
        );
        h.verify();
        seen
    };
    assert_eq!(run(true), run(false));

    // The watchdog.
    let mut h = Harness::new("o01-watchdog", isabelle());
    h.setup();
    let (request_id, grant, fresh) = h.approved(1, "call-1", "until_revoked");
    let order = h.dispatch(&fresh, &[&grant]);
    h.now = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS - 1;
    let _ = h.tick();
    assert_eq!(h.state(&request_id), "dispatching");
    let head = h.ledger_head();
    h.now += 1;
    let output = h.tick();
    assert!(
        dispatches(&output).is_empty(),
        "the watchdog sent the change again"
    );
    assert_eq!(h.state(&request_id), "outcome_unknown");
    let rows: Vec<LedgerRow> = h
        .ledger()
        .into_iter()
        .filter(|row| row.seq > head)
        .collect();
    assert_eq!(rows.len(), 1, "one watchdog writes one row: {rows:?}");
    assert_eq!(rows[0].operation_type, "request.attempt");
    assert_eq!(rows[0].correlation_id.as_deref(), Some(request_id.as_str()));
    let _ = h.attempt(&order, AttemptReport::NoAnswer);
    assert_eq!(h.ledger().len(), usize::try_from(head).unwrap() + 1);
    h.verify();
}
