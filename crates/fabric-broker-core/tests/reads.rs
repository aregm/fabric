//! An agent's read through the broker (design B.3.3, B.3.4, B.13, D.5): the answers of read
//! orders.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{AttemptReport, ReadAnswer, ReadDone, ReadFailure};
use fabric_broker_core::{Input, Job, Output, RetryPolicy};
use fabric_desktop_contracts::agent::ToolResult;
use fabric_desktop_contracts::common::FailureCode;
use fabric_desktop_contracts::owner::ProofPurpose;
use serde_json::json;

/// Every kind of read answer, each naming `order_id`: a fitting empty result, `Stopped`, a
/// transient failure and a refusal.
fn read_answers(order_id: u64, now: u64) -> Vec<Input> {
    let events: ToolResult = record(&json!({
        "kind": "events", "observed_at": "2026-11-20T00:00:00.000Z", "events": []
    }));
    [
        ReadAnswer::Done {
            result: events,
            spans: Vec::new(),
        },
        ReadAnswer::Stopped,
        ReadAnswer::Failed(ReadFailure::Transient {
            retry_after_ms: Some(1_000),
        }),
        ReadAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }),
    ]
    .into_iter()
    .map(|answer| {
        Input::ReadDone(ReadDone {
            order_id,
            answer,
            finished_at_ms: now,
            account_signal: None,
        })
    })
    .collect()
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

/// B.3.4 step 1, D.5: a read answer whose order id names no read order in flight is ignored
/// and writes nothing, whatever it answers. With a retry due, the input runs the due work a
/// `Tick` at the same time runs and nothing more: the same ledger head, the same output and
/// the same state. Its order id names an order that was answered (order 1), one never handed
/// out (order 99), or a dispatch still in flight, which is of another kind: that dispatch
/// stays in flight, so its own answer still finishes its attempt.
#[test]
fn a_read_answer_that_names_no_read_order_in_flight_changes_nothing() {
    // With a retry due: each run is the same up to the input.
    let run = |which: Option<(u64, usize)>| {
        let mut h = Harness::new("read-none", isabelle());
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
        let input = match which {
            None => Input::Tick,
            Some((order_id, answer)) => read_answers(order_id, h.now).remove(answer),
        };
        let output = h.handle(input);
        let _ = job_for(&output, &request_id, ProofPurpose::FreshPermit);
        let state = h.state(&request_id);
        h.verify();
        (h.ledger_head(), shape(&output), state)
    };
    let tick = run(None);
    for order_id in [1, 99] {
        for answer in 0..4 {
            assert_eq!(
                run(Some((order_id, answer))),
                tick,
                "order {order_id}, answer {answer}"
            );
        }
    }

    // Under the order id of a dispatch in flight.
    let run = |answer: Option<usize>| {
        let mut h = Harness::new("read-kind", isabelle());
        h.setup();
        let (request_id, grant, fresh) = h.approved(1, "call-1", "until_revoked");
        let order = h.dispatch(&fresh, &[&grant]);
        let input = match answer {
            None => Input::Tick,
            Some(answer) => read_answers(order.order_id, h.now).remove(answer),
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
    let tick = run(None);
    for answer in 0..4 {
        assert_eq!(run(Some(answer)), tick, "answer {answer}");
    }
}
