//! An agent's read through the broker (design B.3.3, B.3.4, B.7, B.13, B.15, D.3 to D.5): a
//! read's fresh Permit authorizes it, its handoff hands out a read order, and the order's answer
//! is checked and stored as a held result in one `request.read` commit, or the read retries or
//! fails as BD8 says. The tests r21 to r24, the read parts of o01 and c04, and the commit shapes
//! of a read; the purges of a held result by the timer, at a start and at a disconnect, the WAL
//! checkpoint after a purge and the close of the store. The release of a held result by a
//! result request is tested in `results.rs`.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{AttemptReport, OrderProof, ReadAnswer, ReadDone, ReadFailure};
use fabric_broker_core::{
    HELD_RESULT_LIFETIME_MS, Input, Job, MAX_REPROOFS, ORDER_WATCHDOG_MARGIN_MS, Output,
    PROVIDER_CALL_MS, RetryPolicy,
};
use fabric_desktop_contracts::agent::ToolResult;
use fabric_desktop_contracts::canonical;
use fabric_desktop_contracts::common::FailureCode;
use fabric_desktop_contracts::digest::sha256_hex;
use fabric_desktop_contracts::owner::ProofPurpose;
use serde_json::{Value, json};

/// The explanation of a read the provider refused (R5-156).
const REFUSED: &str = "The calendar refused this read. Nothing was kept.";
/// The explanation of a read whose answer does not fit its order (R5-156).
const MISFIT: &str = "The calendar's answer did not fit this read, so nothing was kept.";
/// The explanation of a read whose retry budget is spent (R5-156).
const BUDGET_SPENT: &str = "This read could not finish within its retry budget. Nothing was kept.";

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

/// The ledger rows after `head`, as (operation type, operations).
fn rows_after(h: &Harness, head: i64) -> Vec<(String, Vec<String>)> {
    h.ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| (r.operation_type, h.operations(r.seq)))
        .collect()
}

/// One row of `operation_type` with `operations`, as `rows_after` gives it.
fn row(operation_type: &str, operations: &[&str]) -> (String, Vec<String>) {
    (
        operation_type.to_owned(),
        operations.iter().map(|&o| o.to_owned()).collect(),
    )
}

/// The operations of a `request.read` commit that finishes the attempt and retries.
const RETRIES: &[&str] = &["read_finished", "request_moved"];

/// The operations of a `request.read` commit that finishes the attempt and fails the read,
/// which ends its one-request grant `consumed`.
const FAILS: &[&str] = &[
    "read_finished",
    "grant_ended",
    "counter_raised",
    "request_moved",
];

/// The due time of `request_id`.
fn due_of(h: &Harness, request_id: &str) -> Option<i64> {
    h.raw()
        .query_row(
            "SELECT due_at_ms FROM requests WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .expect("read the request")
}

/// The number of effects rows of `request_id`.
fn effects_of(h: &Harness, request_id: &str) -> i64 {
    h.raw()
        .query_row(
            "SELECT count(*) FROM effects WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .expect("count the effects")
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

/// The code and explanation of a request's terminal failure, from the owner's details.
fn failure_of(h: &mut Harness, request_id: &str) -> (String, String) {
    let status = h.details(request_id)["request"]["status"].clone();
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

/// The read of `CALENDAR` of the tests: its title only.
fn title_read() -> Value {
    read_params(&[CALENDAR], &["title"])
}

/// A fitting answer to a read of `CALENDAR` that shows `fields` of `time` and `title`: one event
/// from 10:00 to 11:00 on the window's day.
fn one_event(fields: &[&str]) -> ReadAnswer {
    let mut members = Vec::new();
    if fields.contains(&"time") {
        members.push((
            "time",
            timed_time("2026-11-27T10:00:00+00:00", "2026-11-27T11:00:00+00:00"),
        ));
    }
    if fields.contains(&"title") {
        members.push(("title", json!("Lunch")));
    }
    events_answer(
        vec![event_view(CALENDAR, "event-1", &members)],
        vec![timed_span(
            WINDOW_START_MS + 10 * HOUR_MS,
            WINDOW_START_MS + 11 * HOUR_MS,
        )],
    )
}

/// `ms` on the core clock.
fn ms(raw: u64) -> i64 {
    i64::try_from(raw).expect("a time fits")
}

/// B.3.3, B.3.4, D.3, D.4 and R5-152: a read's fresh Permit is one `request.authorize` commit
/// with no `EffectReserved`; its handoff is one `request.dispatch` commit that consumes the
/// authorization, writes the read intent and moves the read, and hands out one read order that
/// names the action's calendars in order, the events Fabric created in them, the consumed
/// authorization, a set flag and its deadline. The fitting answer is one `request.read` commit:
/// the attempt finished `held`, the held result, then `applied` and `reconciled`. The held
/// payload is the result's canonical text under its SHA-256, kept 24 hours, and the read's
/// one-request grant stays live. A read never gets an effects row.
#[test]
fn a_read_is_authorized_dispatched_and_stored_in_three_commits() {
    let mut h = Harness::new("read-commits", isabelle());
    h.setup();
    // A create of the agent on `CALENDAR`, applied: the read order names its event (DD12).
    let (created, create_grant, fresh) = h.approved(1, "call-0", "one_request");
    let dispatch = h.dispatch(&fresh, &[&create_grant]);
    let _ = h.attempt(&dispatch, applied_as_approved(&dispatch));
    assert_eq!(h.state(&created), "reconciled");

    let (request_id, grant, fresh) = h.approved_read(
        1,
        "call-1",
        READ,
        read_params(&[CALENDAR, DRAFTS], &["time", "title"]),
    );
    let head = h.ledger_head();
    let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
    assert!(output.halt.is_none());
    assert_eq!(
        rows_after(&h, head),
        vec![
            row(
                "request.authorize",
                &[
                    "proof_recorded",
                    "relied_grant_set",
                    "authorization_issued",
                    "request_moved"
                ]
            ),
            row(
                "request.dispatch",
                &["authorization_consumed", "read_intent", "request_moved"]
            ),
        ]
    );
    assert_eq!(effects_of(&h, &request_id), 0, "a read has no effect");
    assert_eq!(h.state(&request_id), "dispatching");
    assert_eq!(h.read_outcomes(&request_id), vec![None]);

    let orders = read_orders(&output);
    assert_eq!(orders.len(), 1, "one read order");
    let order = &orders[0];
    assert_eq!(order.order_id, dispatch.order_id + 1, "numbered in the run");
    assert_eq!(order.request_id.as_str(), request_id);
    assert_eq!(order.deadline_ms, h.now + PROVIDER_CALL_MS);
    assert_eq!(
        due_of(&h, &request_id),
        Some(ms(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS))
    );
    let targets: Vec<(String, String, String, String, bool)> = order
        .targets
        .iter()
        .map(|t| {
            (
                t.calendar.account_id.as_str().to_owned(),
                t.calendar.calendar_id.as_str().to_owned(),
                t.provider_calendar_id.clone(),
                t.time_zone.as_str().to_owned(),
                t.is_primary,
            )
        })
        .collect();
    let target = |calendar: &str| {
        (
            ACCOUNT.to_owned(),
            calendar.to_owned(),
            calendar.to_owned(),
            "Etc/UTC".to_owned(),
            true,
        )
    };
    assert_eq!(targets, vec![target(CALENDAR), target(DRAFTS)]);
    let fabric_created: Vec<(String, String, String)> = order
        .fabric_created
        .iter()
        .map(|(c, e)| {
            (
                c.account_id.as_str().to_owned(),
                c.calendar_id.as_str().to_owned(),
                e.clone(),
            )
        })
        .collect();
    assert_eq!(
        fabric_created,
        vec![(
            ACCOUNT.to_owned(),
            CALENDAR.to_owned(),
            order_event_id(&dispatch)
        )]
    );
    let OrderProof::Agent(authorization) = &order.proof else {
        panic!("a read order carries the agent's authorization");
    };
    assert_eq!(authorization.request_id.as_str(), request_id);
    assert_eq!(authorization.grant_id.as_str(), grant);
    assert!(authorization.consumed_at.is_some(), "it is consumed");
    assert_eq!(authorization.action_digest, order.action.digest());
    assert_eq!(
        order.action.tool(),
        fabric_desktop_contracts::common::ToolName::CalendarRead
    );
    assert!(
        order
            .still_allowed
            .load(std::sync::atomic::Ordering::SeqCst)
    );

    // The answer is stored.
    let answer = one_event(&["time", "title"]);
    let ReadAnswer::Done { result, .. } = &answer else {
        panic!("a fitting answer");
    };
    let content = canonical(&serde_json::to_value(result).expect("a result serializes"));
    let head = h.ledger_head();
    let output = h.answer_read(order, answer.clone());
    assert!(output.halt.is_none());
    assert!(output.jobs.is_empty());
    assert_eq!(
        rows_after(&h, head),
        vec![row(
            "request.read",
            &[
                "read_finished",
                "held_result_stored",
                "request_moved",
                "request_moved"
            ]
        )]
    );
    assert_eq!(h.state(&request_id), "reconciled");
    assert_eq!(h.read_outcomes(&request_id), vec![Some("held".to_owned())]);
    let now = ms(h.now);
    assert_eq!(
        h.held_row(&request_id),
        Some((
            "events".to_owned(),
            i64::try_from(content.len()).expect("a size"),
            now,
            now + HELD_RESULT_LIFETIME_MS,
            false,
            true
        ))
    );
    assert_eq!(h.held_payload(&request_id), Some(content.clone()));
    let digest: String = h
        .raw()
        .query_row("SELECT digest FROM held_result_payloads", [], |row| {
            row.get(0)
        })
        .expect("read the payload's digest");
    assert_eq!(digest, format!("sha256:{}", sha256_hex(&content)));
    assert!(h.live_grants().contains(&grant), "the read's grant stays");
    assert_eq!(end_reason(&h, &grant), None);
    assert_eq!(effects_of(&h, &request_id), 0, "a read has no effect");
    h.verify();
}

/// r21. I19 and R5-155: a read never gets an effects row, and a read found in `dispatching` at
/// a start is never in doubt: `broker.started` finishes its open attempt `no_answer_in_time`
/// and applies BD8 with no hint. Within the budget it waits in `retry_wait` until `retry_due`,
/// then reads again under a fresh proof; past the budget it ends `terminal_failure`
/// (`retry_budget_exhausted`) with R5-156's sentence and its grant ends `consumed`. In both,
/// the `broker.started` row is pinned operation by operation: the start's own operations, then
/// the attempt finished before the move, and past the budget the grant's end before the move.
#[test]
fn a_read_never_gets_an_effects_row_and_recovery_moves_it_to_retry_wait() {
    // Within the budget.
    let mut h = Harness::new("r21-within", isabelle());
    h.setup();
    let (request_id, grant, _) =
        h.dispatched_read(1, "call-1", AVAILABILITY, availability_params(&[CALENDAR]));
    h.advance(1_000);
    let head = h.ledger_head();
    let _ = h.restart();
    let started = rows_after(&h, head);
    assert_eq!(started.len(), 1, "{started:?}");
    assert_eq!(started[0].0, "broker.started");
    assert!(started[0].1.contains(&"read_finished".to_owned()));
    assert_eq!(
        started,
        vec![row(
            "broker.started",
            &[
                "run_started",
                "session_ended",
                "agent_put",
                "read_finished",
                "request_moved"
            ]
        )]
    );
    assert_eq!(h.state(&request_id), "retry_wait");
    assert_eq!(
        h.read_outcomes(&request_id),
        vec![Some("no_answer_in_time".to_owned())]
    );
    let backoff = RetryPolicy::PLAN.backoff_ms[0];
    assert_eq!(due_of(&h, &request_id), Some(ms(h.now + backoff)));
    assert!(h.live_grants().contains(&grant));
    h.advance(backoff - 1);
    let output = h.tick();
    assert!(output.jobs.is_empty(), "the retry started early");
    h.advance(1);
    let output = h.tick();
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let order = h.read_order(&fresh, &[&grant]);
    let _ = h.answer_read(&order, busy_answer(&[]));
    assert_eq!(h.state(&request_id), "reconciled");
    assert_eq!(
        h.read_outcomes(&request_id),
        vec![
            Some("no_answer_in_time".to_owned()),
            Some("held".to_owned())
        ]
    );
    assert_eq!(effects_of(&h, &request_id), 0);
    assert_eq!(h.attempt_rows(), 0, "a read has no attempt of a change");
    h.verify();

    // Past the budget.
    let mut h = Harness::new("r21-past", isabelle());
    h.setup();
    let (request_id, grant, _) =
        h.dispatched_read(1, "call-1", AVAILABILITY, availability_params(&[CALENDAR]));
    h.advance(RetryPolicy::PLAN.budget_ms);
    let head = h.ledger_head();
    let _ = h.restart();
    assert_eq!(
        rows_after(&h, head),
        vec![row(
            "broker.started",
            &[
                "run_started",
                "session_ended",
                "agent_put",
                "read_finished",
                "grant_ended",
                "counter_raised",
                "request_moved"
            ]
        )]
    );
    assert_eq!(
        failure_of(&mut h, &request_id),
        ("retry_budget_exhausted".to_owned(), BUDGET_SPENT.to_owned())
    );
    assert_eq!(
        h.read_outcomes(&request_id),
        vec![Some("no_answer_in_time".to_owned())]
    );
    assert_eq!(due_of(&h, &request_id), None);
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("consumed"));
    assert_eq!(effects_of(&h, &request_id), 0);
    h.verify();
}

/// r22. BD8: a read whose storing check fails (the fence changed while it was in flight) finishes
/// its attempt `stale`, stores nothing and waits in `retry_wait` for each backoff of the policy;
/// each retry is a fresh proof and a new order. The read after the last retry the policy allows
/// ends `terminal_failure` (`retry_budget_exhausted`) with R5-156's sentence, and its grant
/// ends `consumed`: no loop.
#[test]
fn a_stale_read_retries_within_the_budget_then_fails() {
    let mut h = Harness::new("r22", isabelle());
    h.setup();
    let (request_id, grant, mut order) = h.dispatched_read(1, "call-1", READ, title_read());
    let policy = RetryPolicy::PLAN;
    let attempts = policy.max_retries as usize + 1;
    for attempt in 1..=attempts {
        h.change_fence();
        let head = h.ledger_head();
        let output = h.answer_read(&order, one_event(&["title"]));
        assert!(output.halt.is_none());
        assert_eq!(h.held_row(&request_id), None, "attempt {attempt}");
        if attempt < attempts {
            assert_eq!(rows_after(&h, head), vec![row("request.read", RETRIES)]);
            assert_eq!(h.state(&request_id), "retry_wait");
            let backoff = policy.backoff_ms[attempt - 1];
            assert_eq!(due_of(&h, &request_id), Some(ms(h.now + backoff)));
            h.advance(backoff);
            let output = h.tick();
            let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
            order = h.read_order(&fresh, &[&grant]);
        } else {
            assert_eq!(rows_after(&h, head), vec![row("request.read", FAILS)]);
        }
    }
    assert_eq!(
        failure_of(&mut h, &request_id),
        ("retry_budget_exhausted".to_owned(), BUDGET_SPENT.to_owned())
    );
    assert_eq!(
        h.read_outcomes(&request_id),
        vec![Some("stale".to_owned()); attempts]
    );
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("consumed"));
    h.verify();
}

/// One read of `tool` with `params` in its own run, answered with `answer`; returns the run,
/// the request and its grant.
fn answered(
    label: &str,
    tool: &str,
    params: Value,
    answer: ReadAnswer,
) -> (Harness, String, String) {
    let mut h = Harness::new(label, isabelle());
    h.setup();
    let (request_id, grant, order) = h.dispatched_read(1, "call-1", tool, params);
    let output = h.answer_read(&order, answer);
    assert!(output.halt.is_none(), "{label}");
    (h, request_id, grant)
}

/// The answer of a read that does not fit: nothing is held, the attempt finished `rejected`, the
/// read ended `terminal_failure` (`provider_rejected`) with R5-156's sentence in one
/// `request.read` commit, and its grant ended `consumed`.
fn assert_not_stored(label: &str, tool: &str, params: Value, answer: ReadAnswer) {
    let (mut h, request_id, grant) = answered(label, tool, params, answer);
    let head = h.ledger_head();
    assert_eq!(
        h.operations(head),
        FAILS.iter().map(|&o| o.to_owned()).collect::<Vec<_>>(),
        "{label}"
    );
    assert_eq!(
        failure_of(&mut h, &request_id),
        ("provider_rejected".to_owned(), MISFIT.to_owned()),
        "{label}"
    );
    assert_eq!(
        h.read_outcomes(&request_id),
        vec![Some("rejected".to_owned())],
        "{label}"
    );
    assert_eq!(h.held_row(&request_id), None, "{label}");
    let held: i64 = h
        .raw()
        .query_row("SELECT count(*) FROM held_result_payloads", [], |row| {
            row.get(0)
        })
        .expect("count the payloads");
    assert_eq!(held, 0, "{label}");
    assert_eq!(
        end_reason(&h, &grant).as_deref(),
        Some("consumed"),
        "{label}"
    );
    h.verify();
}

/// The answer of a read that fits: held, and the read `reconciled`.
fn assert_stored(label: &str, params: Value, answer: ReadAnswer) {
    let (mut h, request_id, grant) = answered(label, READ, params, answer);
    assert_eq!(h.state(&request_id), "reconciled", "{label}");
    assert!(h.held_row(&request_id).is_some(), "{label}");
    assert_eq!(end_reason(&h, &grant), None, "{label}");
    h.verify();
}

/// r23. B.3.4 step 2.1 (W5-2, DD17): the core checks a read's answer against its order itself,
/// so a field or an interval the adapter failed to cut is never held. Each answer that does not
/// fit ends the read `terminal_failure` (`provider_rejected`) with nothing stored: a member the
/// fields do not name, a busy interval outside the window, one that starts before it, a
/// title-only event whose span lies outside it, an all-day event two days before a window that
/// starts at 00:00 UTC, a span count that differs from the event count, and a timed view whose
/// time differs from its span. Accepted: an all-day event on the day before the window (the
/// known residual of `ZONE_SLACK_MS`, I.5 D-18), and an all-day event on the edge day of a
/// window that is a local day at `Pacific/Kiritimati` (UTC+14) or `Pacific/Pago_Pago` (UTC-11),
/// as a calendar of the other zone dates it. The check reads no zone, and the practice target of
/// every calendar is `Etc/UTC`, so the zones are in the windows only.
#[test]
fn a_read_result_with_a_field_or_an_interval_outside_the_action_is_not_stored() {
    let ten = WINDOW_START_MS + 10 * HOUR_MS;
    let eleven = WINDOW_START_MS + 11 * HOUR_MS;
    let titled = |span| {
        events_answer(
            vec![event_view(
                CALENDAR,
                "event-1",
                &[("title", json!("Lunch"))],
            )],
            vec![span],
        )
    };
    assert_not_stored(
        "r23-member",
        READ,
        title_read(),
        events_answer(
            vec![event_view(
                CALENDAR,
                "event-1",
                &[("title", json!("Lunch")), ("location", json!("Cafe"))],
            )],
            vec![timed_span(ten, eleven)],
        ),
    );
    assert_not_stored(
        "r23-busy-after",
        AVAILABILITY,
        availability_params(&[CALENDAR]),
        busy_answer(&[
            (CALENDAR, ten, eleven),
            (
                CALENDAR,
                WINDOW_END_MS + HOUR_MS,
                WINDOW_END_MS + 2 * HOUR_MS,
            ),
        ]),
    );
    assert_not_stored(
        "r23-busy-before",
        AVAILABILITY,
        availability_params(&[CALENDAR]),
        busy_answer(&[(CALENDAR, WINDOW_START_MS - HOUR_MS, ten)]),
    );
    assert_not_stored(
        "r23-span-outside",
        READ,
        title_read(),
        titled(timed_span(
            WINDOW_END_MS + HOUR_MS,
            WINDOW_END_MS + 2 * HOUR_MS,
        )),
    );
    assert_not_stored(
        "r23-two-days-before",
        READ,
        title_read(),
        titled(all_day_span("2026-11-25", "2026-11-26")),
    );
    assert_not_stored(
        "r23-span-count",
        READ,
        title_read(),
        events_answer(
            vec![
                event_view(CALENDAR, "event-1", &[("title", json!("Lunch"))]),
                event_view(CALENDAR, "event-2", &[("title", json!("Tea"))]),
            ],
            vec![timed_span(ten, eleven)],
        ),
    );
    assert_not_stored(
        "r23-time",
        READ,
        read_params(&[CALENDAR], &["time"]),
        events_answer(
            vec![event_view(
                CALENDAR,
                "event-1",
                &[(
                    "time",
                    timed_time("2026-11-27T10:00:00+00:00", "2026-11-27T11:00:00+00:00"),
                )],
            )],
            vec![timed_span(ten, eleven + HOUR_MS)],
        ),
    );

    assert_stored(
        "r23-day-before",
        title_read(),
        titled(all_day_span("2026-11-26", "2026-11-27")),
    );
    // The 27th at UTC+14 is [26T10:00Z, 27T10:00Z); a UTC-11 calendar's 25th runs
    // [25T11:00Z, 26T11:00Z) and overlaps it by an hour.
    assert_stored(
        "r23-kiritimati",
        read_params_in(
            &[CALENDAR],
            &["title"],
            "2026-11-26T10:00:00.000Z",
            "2026-11-27T10:00:00.000Z",
        ),
        titled(all_day_span("2026-11-25", "2026-11-26")),
    );
    // The 27th at UTC-11 is [27T11:00Z, 28T11:00Z); a UTC+14 calendar's 29th runs
    // [28T10:00Z, 29T10:00Z) and overlaps it by an hour.
    assert_stored(
        "r23-pago-pago",
        read_params_in(
            &[CALENDAR],
            &["title"],
            "2026-11-27T11:00:00.000Z",
            "2026-11-28T11:00:00.000Z",
        ),
        titled(all_day_span("2026-11-29", "2026-11-30")),
    );
}

/// o01, the read part. B.13, D.5 and R5-154: the commit that sends a read order makes the read
/// due at the order's watchdog, `deadline_ms + ORDER_WATCHDOG_MARGIN_MS`, and not one
/// millisecond before. There the attempt finishes `no_answer_in_time` and the read waits in
/// `retry_wait` for its first backoff, in one `request.read` row, and the pump does not repeat
/// it. `tests/reconcile.rs` and the core's own test of this name watch the other kinds.
#[test]
fn every_order_kind_is_watched_and_a_late_answer_is_ignored() {
    let mut h = Harness::new("o01-read", isabelle());
    h.setup();
    let (request_id, grant, order) = h.dispatched_read(1, "call-1", READ, title_read());
    assert_eq!(order.deadline_ms, h.now + PROVIDER_CALL_MS);
    let watchdog = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    assert_eq!(due_of(&h, &request_id), Some(ms(watchdog)));

    h.now = watchdog - 1;
    let head = h.ledger_head();
    let output = h.tick();
    assert!(output.jobs.is_empty());
    assert_eq!(h.ledger_head(), head, "the watchdog fired early");
    assert_eq!(h.state(&request_id), "dispatching");

    h.now = watchdog;
    let output = h.tick();
    assert!(output.jobs.is_empty(), "the watchdog sent a job");
    assert_eq!(rows_after(&h, head), vec![row("request.read", RETRIES)]);
    assert_eq!(h.state(&request_id), "retry_wait");
    assert_eq!(
        h.read_outcomes(&request_id),
        vec![Some("no_answer_in_time".to_owned())]
    );
    let backoff = RetryPolicy::PLAN.backoff_ms[0];
    assert_eq!(due_of(&h, &request_id), Some(ms(watchdog + backoff)));
    let _ = h.tick();
    assert_eq!(h.ledger_head(), head + 1, "the watchdog repeated");

    // The late answer stores nothing; the retry reads again.
    let _ = h.answer_read(&order, one_event(&["title"]));
    assert_eq!(h.ledger_head(), head + 1, "a late answer was recorded");
    assert_eq!(h.held_row(&request_id), None);
    h.now = watchdog + backoff;
    let output = h.tick();
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let retried = h.read_order(&fresh, &[&grant]);
    assert!(retried.order_id > order.order_id, "a new order");
    h.verify();
}

/// B.3.4 step 1 and D.5: an answer to a read order that its watchdog ended, and a second answer
/// to an order already answered, are ignored and write nothing: each run is the run with a
/// `Tick` at the same time in its place, with the same ledger head, output and state.
#[test]
fn a_late_or_second_read_answer_writes_nothing() {
    let run = |case: usize| {
        let mut h = Harness::new("read-late", isabelle());
        h.setup();
        let (request_id, _, order) = h.dispatched_read(1, "call-1", READ, title_read());
        if case < 2 {
            h.now = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
            let _ = h.tick();
            assert_eq!(h.state(&request_id), "retry_wait");
        } else {
            let _ = h.answer_read(&order, one_event(&["title"]));
            assert_eq!(h.state(&request_id), "reconciled");
        }
        let input = if case.is_multiple_of(2) {
            Input::Tick
        } else {
            Input::ReadDone(ReadDone {
                order_id: order.order_id,
                answer: one_event(&["title"]),
                finished_at_ms: h.now,
                account_signal: None,
            })
        };
        let output = h.handle(input);
        let seen = (
            h.ledger_head(),
            shape(&output),
            h.state(&request_id),
            h.read_outcomes(&request_id),
            h.held_row(&request_id).is_some(),
        );
        h.verify();
        seen
    };
    assert_eq!(run(1), run(0), "a late answer");
    assert_eq!(run(3), run(2), "a second answer");
}

/// B.13, R5-153 and B.3.4 step 2.2: the owner's revoke of a read's grant while its order is in
/// flight stores `false` into the order's flag. The answer that follows fails the storing check:
/// the attempt finishes `stale`, nothing is held, and the read waits in `retry_wait`.
#[test]
fn a_revoke_while_a_read_is_in_flight_clears_its_flag_and_its_answer_stores_nothing() {
    use std::sync::atomic::Ordering;
    let mut h = Harness::new("read-revoke", isabelle());
    h.setup();
    let (request_id, grant, order) = h.dispatched_read(1, "call-1", READ, title_read());
    assert!(order.still_allowed.load(Ordering::SeqCst));
    let _ = h.revoke(&grant);
    assert!(!order.still_allowed.load(Ordering::SeqCst));
    let head = h.ledger_head();
    let _ = h.answer_read(&order, one_event(&["title"]));
    assert_eq!(rows_after(&h, head), vec![row("request.read", RETRIES)]);
    assert_eq!(h.read_outcomes(&request_id), vec![Some("stale".to_owned())]);
    assert_eq!(h.state(&request_id), "retry_wait");
    assert_eq!(h.held_row(&request_id), None);
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("revoked_by_owner"));
    h.verify();
}

/// B.13, R5-153, B.3.4 step 2.2 and D.8.3: the two owner commands that take a read's authority
/// by its account or its calendar, sent while the read's order is in flight where Q15 sends its
/// revoke: `disconnect_google` (the provider token kept) and `select_calendars` that unticks the
/// read's calendar. Each ends the read's grant with its own reason (`account_disconnected`,
/// `authority_reduced`) and stores `false` into the order's flag. The fitting answer that follows
/// fails the storing check: the attempt finishes `stale`, nothing is held and no payload is
/// kept. At the backoff the read is proved again on facts whose relied grant has ended;
/// answered as the theory would (a block), the read ends `blocked` without storing, and the
/// grant's end reason is the command's, never `consumed`.
#[test]
fn a_disconnect_or_an_unticked_calendar_while_a_read_is_in_flight_stores_nothing() {
    use std::sync::atomic::Ordering;
    for (command, reason) in [
        ("disconnect_google", "account_disconnected"),
        ("select_calendars", "authority_reduced"),
    ] {
        let mut h = Harness::new("read-account", isabelle());
        h.setup();
        let (request_id, grant, order) = h.dispatched_read(1, "call-1", READ, title_read());
        assert!(order.still_allowed.load(Ordering::SeqCst));
        let params = if command == "disconnect_google" {
            json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false})
        } else {
            json!({"account_id": ACCOUNT, "expected_revision": 1, "selected": [DRAFTS],
                   "agent_drafts": DRAFTS})
        };
        let _ = h.ok(command, params);
        assert!(!order.still_allowed.load(Ordering::SeqCst), "{command}");
        assert_eq!(end_reason(&h, &grant).as_deref(), Some(reason), "{command}");
        let head = h.ledger_head();
        let output = h.answer_read(&order, one_event(&["title"]));
        assert!(output.halt.is_none(), "{:?}", output.halt);
        assert_eq!(rows_after(&h, head), vec![row("request.read", RETRIES)]);
        assert_eq!(h.read_outcomes(&request_id), vec![Some("stale".to_owned())]);
        assert_eq!(h.state(&request_id), "retry_wait", "{command}");
        assert_eq!(h.held_row(&request_id), None);
        assert_eq!(h.held_payload(&request_id), None);
        assert_eq!(end_reason(&h, &grant).as_deref(), Some(reason), "{command}");

        h.advance(RetryPolicy::PLAN.backoff_ms[0]);
        let output = h.tick();
        let again = job_for(&output, &request_id, ProofPurpose::FreshPermit);
        assert_eq!(relied(&again), vec![grant.clone()]);
        assert!(offered_grants(&again).contains(&(grant.clone(), true)));
        let output = h.prove(&again, Outcome::Block, &[]);
        assert!(output.halt.is_none(), "{:?}", output.halt);
        assert!(read_orders(&output).is_empty(), "{command}");
        assert_eq!(h.state(&request_id), "blocked", "{command}");
        assert_eq!(h.read_outcomes(&request_id), vec![Some("stale".to_owned())]);
        assert_eq!(h.held_row(&request_id), None);
        assert_eq!(end_reason(&h, &grant).as_deref(), Some(reason), "{command}");
        h.verify();
    }
}

/// B.3.4 step 2.2 (V6): the storing check reads the authority again in the storing commit. A
/// fence that changed while the read was in flight, and an agent paused meanwhile, each finish
/// the attempt `stale`, store nothing and send the read to `retry_wait` at its first backoff.
#[test]
fn the_storing_check_refuses_a_changed_fence_or_a_paused_agent() {
    for paused in [false, true] {
        let mut h = Harness::new("read-check", isabelle());
        h.setup();
        let (request_id, grant, order) = h.dispatched_read(1, "call-1", READ, title_read());
        if paused {
            let _ = h.pause(AGENT, true);
        } else {
            h.change_fence();
        }
        let head = h.ledger_head();
        let _ = h.answer_read(&order, one_event(&["title"]));
        assert_eq!(rows_after(&h, head), vec![row("request.read", RETRIES)]);
        assert_eq!(h.read_outcomes(&request_id), vec![Some("stale".to_owned())]);
        assert_eq!(h.state(&request_id), "retry_wait");
        assert_eq!(
            due_of(&h, &request_id),
            Some(ms(h.now + RetryPolicy::PLAN.backoff_ms[0]))
        );
        assert_eq!(h.held_row(&request_id), None);
        assert_eq!(end_reason(&h, &grant), None);
        h.verify();
    }
}

/// B.3.4 steps 3 and 4, BD8 and R5-156: `Stopped` and a transient failure finish the attempt as
/// they say and retry at the first backoff, or at the provider's hint when it is later; a
/// refusal ends the read `terminal_failure` with its code and R5-156's sentence and ends its
/// grant `consumed`. None stores anything.
#[test]
fn a_stopped_transient_or_refused_read_retries_or_fails_as_bd8_says() {
    let backoff = RetryPolicy::PLAN.backoff_ms[0];
    let retries = [
        ("stopped", ReadAnswer::Stopped, backoff),
        (
            "transient",
            ReadAnswer::Failed(ReadFailure::Transient {
                retry_after_ms: None,
            }),
            backoff,
        ),
        (
            "transient",
            ReadAnswer::Failed(ReadFailure::Transient {
                retry_after_ms: Some(backoff - 1),
            }),
            backoff,
        ),
        (
            "transient",
            ReadAnswer::Failed(ReadFailure::Transient {
                retry_after_ms: Some(5_000),
            }),
            5_000,
        ),
    ];
    for (outcome, answer, wait) in retries {
        let (mut h, request_id, grant) = answered("read-retry", READ, title_read(), answer);
        assert_eq!(
            h.operations(h.ledger_head()),
            RETRIES.iter().map(|&o| o.to_owned()).collect::<Vec<_>>()
        );
        assert_eq!(h.read_outcomes(&request_id), vec![Some(outcome.to_owned())]);
        assert_eq!(h.state(&request_id), "retry_wait");
        assert_eq!(due_of(&h, &request_id), Some(ms(h.now + wait)), "{outcome}");
        assert_eq!(h.held_row(&request_id), None);
        assert_eq!(end_reason(&h, &grant), None);
        h.verify();
    }
    for (code, name) in [
        (FailureCode::ProviderRejected, "provider_rejected"),
        (
            FailureCode::AccountAuthenticationRequired,
            "account_authentication_required",
        ),
    ] {
        let (mut h, request_id, grant) = answered(
            "read-refused",
            READ,
            title_read(),
            ReadAnswer::Failed(ReadFailure::Rejected { code }),
        );
        assert_eq!(
            h.operations(h.ledger_head()),
            FAILS.iter().map(|&o| o.to_owned()).collect::<Vec<_>>()
        );
        assert_eq!(
            failure_of(&mut h, &request_id),
            (name.to_owned(), REFUSED.to_owned())
        );
        assert_eq!(
            h.read_outcomes(&request_id),
            vec![Some("rejected".to_owned())]
        );
        assert_eq!(h.held_row(&request_id), None);
        assert_eq!(end_reason(&h, &grant).as_deref(), Some("consumed"));
        h.verify();
    }
}

/// The line of an answer to `call_id` of `method` for `request_id` as the request is now, with
/// no result. The request's state carries no member but its name.
fn status_line(h: &mut Harness, call_id: &str, method: &str, request_id: &str) -> String {
    let request = h.details(request_id)["request"].clone();
    status_line_with(
        call_id,
        method,
        request_id,
        &request["updated_at"],
        json!({"state": request["status"]["state"]}),
    )
}

/// The line of an answer to `call_id` of `method` for `request_id`, updated at `updated_at`,
/// with the agent's `status` and no result.
fn status_line_with(
    call_id: &str,
    method: &str,
    request_id: &str,
    updated_at: &Value,
    status: Value,
) -> String {
    let mut line = canonical(&json!({
        "protocol": "fabric-desktop/1",
        "id": call_id,
        "method": method,
        "result": {
            "request": {
                "request_id": request_id,
                "updated_at": updated_at,
                "status": status
            },
            "result": null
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

/// B.15 step 10, B.2 R5: a read's held answer leaves when the read settles at `reconciled`,
/// in the step of the storing commit, with the read's status and a null result: the bytes of
/// the frame are checked. The read rests on an until-revoked grant, so no card answers its call
/// earlier. No command makes such a grant: a read's card proposes `one_request` (R5-157), so the
/// test writes it with the broker stopped. Its window contains the read's, because a grant with
/// no window covers no read.
#[test]
fn a_read_call_is_answered_at_reconciled_with_its_status_and_no_result() {
    let mut h = Harness::new("read-answer", isabelle());
    h.setup();
    let (origin, output) = h.propose_call(1, "call-0", READ, title_read());
    let job = job_for(&output, &origin, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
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

    let (request_id, output) = h.propose_call(1, "call-1", READ, title_read());
    assert!(output.agent.is_empty(), "the call waits");
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &["grant-read"]);
    assert!(output.agent.is_empty(), "the call waits");
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let order = h.read_order(&fresh, &["grant-read"]);
    let output = h.answer_read(&order, one_event(&["title"]));
    assert_eq!(h.state(&request_id), "reconciled");
    let line = status_line(&mut h, "call-1", READ, &request_id);
    assert!(line.contains("\"reconciled\""));
    assert_eq!(lines(&output), vec![(1, line)]);
    assert!(h.held_row(&request_id).is_some());
    assert!(h.live_grants().contains(&"grant-read".to_owned()));
    h.verify();
}

/// B.2 R5 and h11 for a read: a status call on a read carries its status and a null result in
/// every state a read passes through here (`dispatching`, `retry_wait`, `reconciled` with a held
/// result, `terminal_failure`), the bytes of the frame checked.
#[test]
fn a_status_call_on_a_read_carries_no_result() {
    let mut h = Harness::new("read-status", isabelle());
    h.setup();
    let poll = |h: &mut Harness, request_id: &str, n: usize, state: &str| {
        let call_id = format!("status-{n}");
        let (_, output) = h.poll(1, &call_id, request_id);
        let line = status_line(h, &call_id, "fabric_request_status", request_id);
        assert!(line.contains(&format!("\"{state}\"")), "{line}");
        assert_eq!(lines(&output), vec![(1, line)]);
    };
    let (request_id, _, order) = h.dispatched_read(1, "call-1", READ, title_read());
    poll(&mut h, &request_id, 1, "dispatching");
    let _ = h.answer_read(&order, ReadAnswer::Stopped);
    poll(&mut h, &request_id, 2, "retry_wait");
    let (held, _, _, _) = h.read_held(1, "call-2", READ, title_read(), one_event(&["title"]));
    poll(&mut h, &held, 3, "reconciled");
    let (failed, _, order) = h.dispatched_read(1, "call-3", READ, title_read());
    let _ = h.answer_read(
        &order,
        ReadAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }),
    );
    let (_, output) = h.poll(1, "status-4", &failed);
    let updated_at = h.details(&failed)["request"]["updated_at"].clone();
    let line = status_line_with(
        "status-4",
        "fabric_request_status",
        &failed,
        &updated_at,
        json!({"state": "terminal_failure", "failure_code": "provider_rejected"}),
    );
    assert_eq!(lines(&output), vec![(1, line)]);
    h.verify();
}

/// c04, the read half (B.7.1, AM-D18, R5-158): a read's one-request grant stays live when the
/// read ends `reconciled` with a held result, is offered to no other request, and ends
/// `consumed` at every other terminal move of the read: a refusal, an answer that does not fit,
/// a spent retry budget, an undecided or blocked fresh proof, and a fresh proof whose re-proofs
/// are spent (`stale`).
#[test]
fn a_one_request_grant_ends_consumed_with_its_request_and_serves_no_other() {
    let mut h = Harness::new("c04-read", isabelle());
    h.setup();
    let (held, grant, _, _) = h.read_held(1, "call-1", READ, title_read(), one_event(&["title"]));
    assert!(h.held_row(&held).is_some());
    assert!(h.live_grants().contains(&grant), "the read's grant ended");

    // Another read and a change of the same agent are not offered the grant and cannot use it.
    for (call_id, tool, params) in [
        ("call-2", READ, title_read()),
        ("call-3", CREATE, create_params(ACCOUNT, CALENDAR, "call-3")),
    ] {
        let (other, output) = h.propose_call(1, call_id, tool, params);
        let job = job_for(&output, &other, ProofPurpose::Classification);
        assert!(
            offered_grants(&job).iter().all(|(g, _)| *g != grant),
            "the grant was offered to {tool}"
        );
        let output = h.prove(&job, Outcome::Permit, &[&grant]);
        assert!(output.halt.is_none());
        assert_eq!(h.state(&other), "undecided");
    }
    assert!(h.live_grants().contains(&grant), "the read's grant ended");

    // Every other terminal move of a read ends its grant consumed.
    let mut ended = Vec::new();
    let (failed, g, order) = h.dispatched_read(1, "call-4", READ, title_read());
    let _ = h.answer_read(
        &order,
        ReadAnswer::Failed(ReadFailure::Rejected {
            code: FailureCode::ProviderRejected,
        }),
    );
    ended.push((failed, g, "terminal_failure"));
    let (misfit, g, order) = h.dispatched_read(1, "call-5", READ, title_read());
    let _ = h.answer_read(&order, busy_answer(&[]));
    ended.push((misfit, g, "terminal_failure"));
    let (spent, g, mut order) = h.dispatched_read(1, "call-6", READ, title_read());
    for attempt in 0..=RetryPolicy::PLAN.max_retries as usize {
        let _ = h.answer_read(&order, ReadAnswer::Stopped);
        if attempt < RetryPolicy::PLAN.max_retries as usize {
            h.advance(RetryPolicy::PLAN.backoff_ms[attempt]);
            let output = h.tick();
            let fresh = job_for(&output, &spent, ProofPurpose::FreshPermit);
            order = h.read_order(&fresh, &[&g]);
        }
    }
    ended.push((spent, g, "terminal_failure"));
    let (undecided, g, fresh) = h.approved_read(1, "call-7", READ, title_read());
    let _ = h.prove(&fresh, Outcome::Undecided, &[]);
    ended.push((undecided, g, "undecided"));
    let (blocked, g, fresh) = h.approved_read(1, "call-8", READ, title_read());
    let _ = h.prove(&fresh, Outcome::Block, &[]);
    ended.push((blocked, g, "blocked"));
    let (stale, g, mut fresh) = h.approved_read(1, "call-9", READ, title_read());
    for reproof in 0..=MAX_REPROOFS {
        h.change_fence();
        let output = h.prove(&fresh, Outcome::Permit, &[&g]);
        if reproof < MAX_REPROOFS {
            fresh = job_for(&output, &stale, ProofPurpose::FreshPermit);
        }
    }
    ended.push((stale, g, "stale"));
    for (request_id, g, state) in &ended {
        assert_eq!(h.state(request_id), *state, "{state}");
        assert_eq!(end_reason(&h, g).as_deref(), Some("consumed"), "{state}");
    }
    assert!(
        h.live_grants().contains(&grant),
        "the held read's grant ended"
    );
    assert_eq!(end_reason(&h, &grant), None);
    h.verify();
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

/// The time the held result of `request_id` is purged at.
fn purge_due(h: &Harness, request_id: &str) -> i64 {
    h.held_row(request_id).expect("a held result").3
}

/// Whether the held result of `request_id` is purged and has no payload.
fn purged(h: &Harness, request_id: &str) -> bool {
    h.held_row(request_id)
        .is_some_and(|(_, _, _, _, purged, payload)| purged && !payload)
}

/// Whether the held result of `request_id` is kept unpurged with its payload.
fn kept(h: &Harness, request_id: &str) -> bool {
    h.held_row(request_id)
        .is_some_and(|(_, _, _, _, purged, payload)| !purged && payload)
}

/// The rows of `operation_type` after `head`, as (correlation id, operations).
fn rows_of(h: &Harness, head: i64, operation_type: &str) -> Vec<(Option<String>, Vec<String>)> {
    h.ledger()
        .into_iter()
        .filter(|r| r.seq > head && r.operation_type == operation_type)
        .map(|r| (r.correlation_id, h.operations(r.seq)))
        .collect()
}

/// The raw clock at `ms` of the core clock.
fn raw_at(ms: i64) -> u64 {
    u64::try_from(ms).expect("a time after 1970")
}

/// Starts a read snapshot on a second connection: until it ends, no checkpoint can truncate the
/// WAL past the commits after it, so a checkpoint answers busy.
fn snapshot(h: &Harness) -> rusqlite::Connection {
    let connection = h.raw();
    connection.execute_batch("BEGIN").expect("begin a read");
    let _: i64 = connection
        .query_row("SELECT count(*) FROM held_results", [], |row| row.get(0))
        .expect("read inside the snapshot");
    connection
}

/// B.9, V15, R5-159, R5-162 and R5-165: once the core clock reaches a held result's
/// `purge_due_at_ms`, one tick purges it in one `timer.result_purge` commit with no
/// correlation: the row is purged `expired` and its payload is gone, the read's one-request
/// grant ends `result_expired` and raises the revocation epoch, and the read stays
/// `reconciled`. A tick one millisecond earlier purges nothing. The broker's next due time names
/// the purge time while it waits and no longer once it is purged.
#[test]
fn a_held_result_past_its_time_is_purged_by_the_timer_and_its_grant_ends_result_expired() {
    let mut h = Harness::new("purge-timer", isabelle());
    h.setup();
    let (request_id, grant, _, _) =
        h.read_held(1, "call-1", READ, title_read(), one_event(&["title"]));
    let due = purge_due(&h, &request_id);
    assert_eq!(due, ms(h.now) + HELD_RESULT_LIFETIME_MS);

    h.now = raw_at(due - 1);
    let output = h.tick();
    assert!(output.halt.is_none());
    assert!(kept(&h, &request_id), "purged before its time");
    assert_eq!(end_reason(&h, &grant), None);
    assert_eq!(h.broker().next_due_ms(), Some(raw_at(due)));

    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();
    h.now = raw_at(due);
    let output = h.tick();
    assert!(output.halt.is_none());
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    assert_eq!(
        rows_after(&h, head),
        vec![row(
            "timer.result_purge",
            &["held_result_purged", "grant_ended", "counter_raised"]
        )]
    );
    assert_eq!(rows_of(&h, head, "timer.result_purge")[0].0, None);
    assert!(purged(&h, &request_id));
    assert_eq!(purge_cause(&h, &request_id).as_deref(), Some("expired"));
    assert_eq!(h.held_payload(&request_id), None);
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("result_expired"));
    assert_eq!(revocation_epoch(&h), epoch + 1);
    assert_eq!(h.state(&request_id), "reconciled");
    assert!(
        h.broker()
            .next_due_ms()
            .is_none_or(|next| next > raw_at(due)),
        "the purge time is still due"
    );

    // A later tick finds nothing to purge.
    let head = h.ledger_head();
    h.advance(1_000);
    let _ = h.tick();
    assert!(rows_of(&h, head, "timer.result_purge").is_empty());
    h.verify();
}

/// AD13, R5-161 and R5-165: after a commit that purged a held result the store's `-wal` file is
/// empty while the store is still open, because the core checkpoints the WAL once the commit
/// returned.
#[test]
fn a_purge_commit_leaves_the_wal_empty_while_the_store_is_open() {
    let mut h = Harness::new("purge-wal", isabelle());
    h.setup();
    let (request_id, _, _, _) = h.read_held(1, "call-1", READ, title_read(), one_event(&["title"]));
    let due = purge_due(&h, &request_id);
    h.now = raw_at(due - 1);
    let _ = h.tick();
    assert!(
        h.wal_len() > 0,
        "the commits before the purge are in the WAL"
    );

    h.now = raw_at(due);
    let output = h.tick();
    assert!(output.halt.is_none());
    assert_eq!(h.wal_len(), 0);
    assert!(h.running());
    assert!(purged(&h, &request_id));
    h.verify();
}

/// B.9's start row, R5-162 and R5-165: a held result whose time passed while the broker was
/// stopped is purged in the `broker.started` commit of the next start, after the recovery's own
/// mutations: `expired`, its read's one-request grant ended `result_expired`, its payload gone,
/// the WAL checkpointed. No `timer.result_purge` commit follows.
#[test]
fn a_held_result_past_its_time_at_a_start_is_purged_in_broker_started() {
    let mut h = Harness::new("purge-start", isabelle());
    h.setup();
    let (request_id, grant, _, _) =
        h.read_held(1, "call-1", READ, title_read(), one_event(&["title"]));
    let due = purge_due(&h, &request_id);
    h.kill();
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();
    h.now = raw_at(due + 1_000);
    let output = h.start();
    assert!(output.halt.is_none());
    assert_eq!(
        rows_after(&h, head),
        vec![row(
            "broker.started",
            &[
                "run_started",
                "session_ended",
                "agent_put",
                "held_result_purged",
                "grant_ended",
                "counter_raised"
            ]
        )]
    );
    assert!(purged(&h, &request_id));
    assert_eq!(purge_cause(&h, &request_id).as_deref(), Some("expired"));
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("result_expired"));
    assert_eq!(revocation_epoch(&h), epoch + 1);
    assert_eq!(h.wal_len(), 0);
    assert_eq!(h.state(&request_id), "reconciled");
    h.verify();
}

/// D.8.3 step 2, R5-159 and R5-163: `disconnect_google` purges the account's held results
/// `account_disconnected` after the ends of the account's grants, which already ended the
/// read's one-request grant `account_disconnected`, so the purge ends none and the command
/// raises the epoch once. The answer names the ended grant, the notices are the grant then the
/// account, the account's notice is the answer's `commit_sequence`, and the WAL is empty after
/// the commit.
#[test]
fn a_disconnect_purges_the_held_results_of_its_account() {
    let mut h = Harness::new("purge-disconnect", isabelle());
    h.setup();
    let (request_id, grant, _, _) =
        h.read_held(1, "call-1", READ, title_read(), one_event(&["title"]));
    let _ = h.subscribe();
    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();
    let (response, output) = h.owner(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "revoke_provider_token": false}),
    );
    let answer = result(&response);
    assert_eq!(
        rows_after(&h, head),
        vec![row(
            "owner.disconnect_google",
            &[
                "grant_ended",
                "counter_raised",
                "held_result_purged",
                "account_put",
                "command_answered"
            ]
        )]
    );
    assert_eq!(answer["ended_grant_ids"], json!([grant]));
    let sent = notices(&output);
    let kinds: Vec<&str> = sent
        .iter()
        .map(|n| n["change"]["kind"].as_str().expect("a kind"))
        .collect();
    assert_eq!(kinds, ["grant", "account"]);
    assert_eq!(sent[0]["change"]["grant"]["grant_id"], json!(grant));
    assert_eq!(
        sent[0]["change"]["grant"]["ended"]["reason"],
        json!("account_disconnected")
    );
    assert_eq!(answer["commit_sequence"], sent[1]["sequence"]);
    assert_eq!(answer["account"]["state"], json!("disconnected"));
    assert!(purged(&h, &request_id));
    assert_eq!(
        purge_cause(&h, &request_id).as_deref(),
        Some("account_disconnected")
    );
    assert_eq!(
        end_reason(&h, &grant).as_deref(),
        Some("account_disconnected")
    );
    assert_eq!(revocation_epoch(&h), epoch + 1);
    assert_eq!(h.state(&request_id), "reconciled");
    assert_eq!(h.wal_len(), 0);
    h.verify();
}

/// AD13 and R5-161: a checkpoint that a read snapshot on another connection keeps busy is no
/// fault: the purge stands, the broker runs on and the WAL keeps its frames. Once the snapshot
/// ended, the next purge's checkpoint empties the WAL.
#[test]
fn a_busy_checkpoint_is_no_fault_and_the_next_purges_checkpoint_succeeds() {
    let mut h = Harness::new("purge-busy", isabelle());
    h.setup();
    let (first, _, _, _) = h.read_held(1, "call-1", READ, title_read(), one_event(&["title"]));
    h.advance(60_000);
    let (second, _, _, _) = h.read_held(1, "call-2", READ, title_read(), one_event(&["title"]));
    let (first_due, second_due) = (purge_due(&h, &first), purge_due(&h, &second));
    assert!(first_due < second_due);
    h.now = raw_at(first_due - 1);
    let _ = h.tick();

    let reader = snapshot(&h);
    h.now = raw_at(first_due);
    let output = h.tick();
    assert!(output.halt.is_none());
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    assert!(purged(&h, &first));
    assert!(kept(&h, &second));
    assert!(h.wal_len() > 0, "a busy checkpoint truncated the WAL");
    reader.execute_batch("COMMIT").expect("end the read");
    drop(reader);

    h.now = raw_at(second_due);
    let output = h.tick();
    assert!(output.halt.is_none());
    assert!(purged(&h, &second));
    assert_eq!(h.wal_len(), 0);
    h.verify();
}

/// R5-160 and R5-165: after a purge whose checkpoint was busy and a quit, `Broker::close`
/// checkpoints the WAL and closes the store: with a second connection still open, so SQLite's
/// own close would keep the WAL, the `-wal` file is empty, no file of the store holds the purged
/// payload, the payload's row is gone, and the store opens again because its lock is released.
/// The scan of the store's files for the payload's bytes means something only where the store
/// is not encrypted: on macOS the test key encrypts it.
#[test]
fn closing_after_a_busy_checkpoint_leaves_no_purged_payload_and_releases_the_lock() {
    let mut h = Harness::new("purge-close", isabelle());
    h.setup();
    let (request_id, _, _, _) = h.read_held(1, "call-1", READ, title_read(), one_event(&["title"]));
    let payload = h.held_payload(&request_id).expect("a payload");
    let due = purge_due(&h, &request_id);
    h.now = raw_at(due - 1);
    let _ = h.tick();

    let reader = snapshot(&h);
    h.now = raw_at(due);
    let output = h.tick();
    assert!(output.halt.is_none());
    assert!(purged(&h, &request_id));
    assert!(h.wal_len() > 0, "a busy checkpoint truncated the WAL");
    reader.execute_batch("COMMIT").expect("end the read");

    let now = h.now;
    let output = h.broker_mut().quit(now);
    assert!(output.halt.is_none());
    h.close().expect("the store closes");
    assert_eq!(h.wal_len(), 0);
    let payloads: i64 = reader
        .query_row("SELECT count(*) FROM held_result_payloads", [], |row| {
            row.get(0)
        })
        .expect("count the payloads");
    assert_eq!(payloads, 0);
    for entry in std::fs::read_dir(&h.data_dir).expect("list the data directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_file() {
            let bytes = std::fs::read(&path).expect("read a store file");
            assert!(
                !bytes
                    .windows(payload.len())
                    .any(|w| w == payload.as_bytes()),
                "{} holds the purged payload",
                path.display()
            );
        }
    }
    drop(reader);
    h.open_store().close().expect("the store closes");
    h.verify();
}

/// V15 and R5-159: a purge ends only the read's own one-request grant; a lasting grant stays
/// live, and the purge commit holds the purge alone. The read rests on an until-revoked grant
/// whose origin is an earlier request, and a second until-revoked grant has the read itself as
/// its origin, so only the term keeps that one live. No command makes either grant: a read's
/// card proposes `one_request` (R5-157), so the test writes each with the broker stopped. The
/// window of `grant-read` contains the read's, because a grant with no window covers no read;
/// no read rests on `grant-own`, so it names no window.
#[test]
fn a_purge_keeps_a_lasting_grant_the_read_rested_on() {
    let mut h = Harness::new("purge-lasting", isabelle());
    h.setup();
    let (origin, output) = h.propose_call(1, "call-0", READ, title_read());
    let job = job_for(&output, &origin, ProofPurpose::Classification);
    let _ = h.prove(&job, Outcome::NeedApproval, &[]);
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

    let (request_id, output) = h.propose_call(1, "call-1", READ, title_read());
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    let output = h.prove(&job, Outcome::Permit, &["grant-read"]);
    let fresh = job_for(&output, &request_id, ProofPurpose::FreshPermit);
    let order = h.read_order(&fresh, &["grant-read"]);
    let _ = h.answer_read(&order, one_event(&["title"]));
    assert_eq!(h.state(&request_id), "reconciled");
    let due = purge_due(&h, &request_id);

    let _ = h.quit();
    let epoch = h.read(|r| r.counters()).revocation_epoch;
    let own = json!({
        "grant_id": "grant-own",
        "revision": 1,
        "agent_id": AGENT,
        "purpose": "See what is on Friday.",
        "tools": [READ],
        "scope": {
            "calendars": [{"account_id": ACCOUNT, "calendar_id": CALENDAR}],
            "window": null, "fields": ["title"], "recipients": null, "send_updates": null
        },
        "term": {"kind": "until_revoked", "expires_at": null},
        "origin": {"request_id": request_id, "approval_digest": format!("sha256:{}", "d".repeat(64))},
        "policy": {"profile_id": "careful", "version": 1},
        "revocation_epoch": epoch,
        "created_at": timestamp(h.now),
        "ended": null
    });
    h.write(vec![fabric_storage::Mutation::GrantInserted {
        grant: record(&own),
    }]);
    let _ = h.start();

    let epoch = revocation_epoch(&h);
    let head = h.ledger_head();
    h.now = raw_at(due);
    let output = h.tick();
    assert!(output.halt.is_none());
    assert_eq!(
        rows_of(&h, head, "timer.result_purge"),
        vec![(None, vec!["held_result_purged".to_owned()])]
    );
    assert!(purged(&h, &request_id));
    for grant_id in ["grant-read", "grant-own"] {
        assert_eq!(end_reason(&h, grant_id), None);
        assert!(h.live_grants().contains(&grant_id.to_owned()));
    }
    assert_eq!(h.state(&request_id), "reconciled");
    // The tick purges and ends no grant.
    assert_eq!(revocation_epoch(&h), epoch);
    h.verify();
}

/// B.9 and R5-164: revoking a read's grant or unticking the read's calendar purges nothing:
/// each held result is kept with its payload. At their time both are purged in one
/// `timer.result_purge` commit that ends no grant, since both grants already ended.
#[test]
fn a_revoked_grant_or_an_unticked_calendar_purges_no_held_result() {
    let mut h = Harness::new("purge-kept", isabelle());
    h.setup();
    let (revoked, revoked_grant, _, _) =
        h.read_held(1, "call-1", READ, title_read(), one_event(&["title"]));
    let (unticked, unticked_grant, _, _) =
        h.read_held(1, "call-2", READ, title_read(), one_event(&["title"]));

    let head = h.ledger_head();
    let _ = h.revoke(&revoked_grant);
    assert_eq!(
        end_reason(&h, &revoked_grant).as_deref(),
        Some("revoked_by_owner")
    );
    let _ = h.ok(
        "select_calendars",
        json!({"account_id": ACCOUNT, "expected_revision": 1, "selected": [DRAFTS],
               "agent_drafts": DRAFTS}),
    );
    assert_eq!(
        end_reason(&h, &unticked_grant).as_deref(),
        Some("authority_reduced")
    );
    for request_id in [&revoked, &unticked] {
        assert!(kept(&h, request_id), "{request_id} was purged");
        assert_eq!(purge_cause(&h, request_id), None);
        assert_eq!(h.state(request_id), "reconciled");
    }
    assert!(
        rows_after(&h, head)
            .iter()
            .all(|(_, operations)| !operations.contains(&"held_result_purged".to_owned()))
    );

    let due = purge_due(&h, &unticked);
    assert_eq!(purge_due(&h, &revoked), due);
    let head = h.ledger_head();
    h.now = raw_at(due);
    let _ = h.tick();
    assert_eq!(
        rows_of(&h, head, "timer.result_purge"),
        vec![(
            None,
            vec![
                "held_result_purged".to_owned(),
                "held_result_purged".to_owned()
            ]
        )]
    );
    assert!(purged(&h, &revoked));
    assert!(purged(&h, &unticked));
    h.verify();
}

/// r24 (DD17): an event planted at a random second of the window's day, never on a whole
/// minute, is read with `fields` naming `title` only. The provider's answer carries its span,
/// which the core checks against the window; the read is stored. The scan of B.16.1 then looks
/// for the RFC 3339 text and the millisecond value of the event's start and end: no frame, no
/// stderr line, no details answer, no ledger payload, no audit row, no table and no held
/// payload holds either.
#[test]
fn a_read_without_time_puts_no_instant_of_an_event_anywhere() {
    let mut h = Harness::new("r24", isabelle());
    h.setup();
    let _ = h.subscribe();
    let random = fabric_broker_core::ids::new_id("r24");
    let random = u64::from_str_radix(&random.as_str()["r24-".len().."r24-".len() + 12], 16)
        .expect("hex digits");
    let mut second = 3_600 + random % 72_000;
    if second.is_multiple_of(60) {
        second += 7;
    }
    let start = WINDOW_START_MS + i64::try_from(second).expect("a second") * 1_000;
    let end = start + 1_000 * (1_801 + i64::try_from((random >> 24) % 997).expect("seconds"));
    let answer = events_answer(
        vec![event_view(
            CALENDAR,
            "event-1",
            &[("title", json!("Lunch"))],
        )],
        vec![timed_span(start, end)],
    );
    let (request_id, _, _, _) = h.read_held(1, "call-1", READ, title_read(), answer);
    let payload = h
        .held_payload(&request_id)
        .expect("the read holds its result");
    assert!(payload.contains("Lunch"), "{payload}");

    let texts: Vec<String> = [start, end]
        .iter()
        .flat_map(|&ms| {
            let text = instant(ms);
            [
                text[..text.len() - ".000Z".len()].to_owned(),
                ms.to_string(),
            ]
        })
        .collect();
    let needles: Vec<&str> = texts.iter().map(String::as_str).collect();
    let found = assert_marker_only_where_allowed(&mut h, &needles, &[], None);
    assert!(found.is_empty());
    h.verify();
}
