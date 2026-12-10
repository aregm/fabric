//! Unit tests of the service over a real store (design 9.1, B): the core on a test-key store in a
//! temporary directory, driven without the owner channel. The owner's decision is written here
//! the way `decide_request` writes it, with the service's own helpers.

use fabric_desktop_contracts::agent::AgentRequest;
use fabric_desktop_contracts::common::{CalendarRef, EventRef};
use fabric_desktop_contracts::owner::{
    Account, Approval, Approved, AttemptOutcome, Authorization, Duration, DurationKind,
    GrantEndReason, LifecycleStatus, OwnerMethod, OwnerNotice, ProofPurpose, ProofReport, Ruling,
};
use fabric_desktop_contracts::scalar::{IanaZone, Id, Label, ProviderRef};
use fabric_desktop_contracts::{Decision, Entry, Frame, RequestState, approval_digest};
use fabric_storage::{
    Actor, AuthorizationState, Mutation, ProverKind, StoreFault, TxError, UndecidedCause,
    VoidReason,
};
use serde_json::{Value, json};

use super::core::testing::{self, T0, TempDir};
use super::core::{Core, ObserveTries, Outbox};
use super::grants::{create_grant, end_grant};
use super::pipeline::{Handoff, advance, handoff, undecide};
use super::reducer::Event;
use super::relied::set_relied;
use super::requests::{decided, move_request, move_request_with, record_of};
use super::{OwnerRefusal, timestamp};
use crate::broker::{
    AGENT_ANSWER_HOLD_MS, HANDSHAKE_AUDIT_WINDOW_MS, Job, MAX_REPROOFS, ORDER_WATCHDOG_MARGIN_MS,
    PROOF_WATCHDOG_MS, PROVIDER_CALL_MS, RECONCILE_FIRST_READ_DELAY_MS, RetryPolicy, Seed,
    SeedAgent,
};
use crate::ports::{
    AgentInput, AgentReply, AttemptDone, AttemptReport, CalendarTarget, ConnectionId,
    DispatchOrder, Notification, ObserveAnswer, ObserveDone, ObserveOrder, OrderProof, ProofDone,
    ProofJob, ReadFailure, SystemProofDone, SystemProofJob,
};

const AGENT: &str = "agent-a";
const ACCOUNT: &str = "acct-1";
const CALENDAR: &str = "cal-1";

fn id(text: &str) -> Id {
    Id::new(text).unwrap()
}

fn record<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    fabric_desktop_contracts::decode_record(serde_json::to_string(value).unwrap().as_bytes())
        .unwrap()
}

fn account(account_id: &str, state: &str, calendars: &[(&str, bool)]) -> Account {
    let calendars: Vec<Value> = calendars
        .iter()
        .map(|(calendar_id, selected)| {
            json!({"calendar_id": calendar_id, "name": "Calendar", "access": "owner",
                   "selected": selected, "agent_drafts": false})
        })
        .collect();
    record(
        &json!({"account_id": account_id, "revision": 1, "state": state,
                   "email": "owner@example.com", "calendars": calendars}),
    )
}

/// A broker run in a test: the core, its directory and the raw clock.
struct Run {
    dir: TempDir,
    core: Option<Core>,
    now: u64,
    calls: u64,
    /// Every agent frame and every owner notice the steps of this run returned, as JSON.
    said: Vec<Value>,
}

impl Run {
    fn new() -> Run {
        let dir = TempDir::new();
        let core = testing::open(&dir, testing::isabelle(), T0);
        Run {
            dir,
            core: Some(core),
            now: T0,
            calls: 0,
            said: Vec::new(),
        }
    }

    fn core(&mut self) -> &mut Core {
        self.core.as_mut().expect("the core is open")
    }

    /// Drops the core without quit, then opens it again (a kill and a restart).
    fn restart(&mut self) -> Outbox {
        self.core = None;
        let core = testing::open(&self.dir, testing::isabelle(), self.now);
        self.core = Some(core);
        Outbox::default()
    }

    /// One step as the broker runs it: the clock, due work, `f`, due work again, the end of
    /// the step.
    fn step(&mut self, f: impl FnOnce(&mut Core)) -> Outbox {
        let now = self.now;
        let core = self.core();
        let _ = core.now_ms(now);
        core.pump().unwrap();
        f(core);
        core.pump().unwrap();
        core.wake_held().unwrap();
        let out = core.take_outbox();
        self.hear(&out);
        out
    }

    /// Keeps the agent frames and the owner notices of `out` in `said`.
    fn hear(&mut self, out: &Outbox) {
        self.said
            .extend(out.agent.iter().map(|r| r.frame.to_value()));
        self.said.extend(
            out.notices
                .iter()
                .map(|n| serde_json::to_value(n).expect("a notice is JSON")),
        );
    }

    /// Stops the core and checks the ledger chain and the replay of everything it wrote.
    fn verify(&mut self) {
        self.core = None;
        let store = (testing::opener(&self.dir))(i64::try_from(self.now).unwrap()).unwrap();
        store.verify_chain().unwrap();
        store.verify_replay().unwrap();
        store.close().unwrap();
    }

    fn tick(&mut self) -> Outbox {
        self.step(|_| {})
    }

    fn seed(&mut self, agents: &[&str], accounts: Vec<Account>) {
        let seed = Seed {
            agents: agents
                .iter()
                .map(|a| SeedAgent {
                    agent_id: id(a),
                    registered_name: Label::new(*a).unwrap(),
                    destination: fabric_desktop_contracts::owner::Destination::Local {
                        endpoint: Label::new("in-process").unwrap(),
                    },
                })
                .collect(),
            accounts,
        };
        let _ = self.step(|core| core.seed(&seed).unwrap());
    }

    fn setup(&mut self) {
        self.seed(
            &[AGENT],
            vec![account(ACCOUNT, "connected", &[(CALENDAR, true)])],
        );
        let _ = self.connect(1, AGENT);
    }

    fn connect(&mut self, connection: u64, agent: &str) -> Outbox {
        let input = AgentInput::Connect {
            connection: ConnectionId(connection),
            agent_id: id(agent),
        };
        self.step(|core| core.agent(input).unwrap())
    }

    fn call(&mut self, connection: u64, call_id: &str, method: &str, params: Value) -> Outbox {
        let line = serde_json::to_vec(&json!({"protocol": "fabric-desktop/1", "id": call_id,
                                               "method": method, "params": params}))
        .unwrap();
        let Ok(Frame::AgentRequest(request)) =
            fabric_desktop_contracts::decode(Entry::AgentRequest, &line)
        else {
            panic!("not an agent request");
        };
        let request: AgentRequest = request;
        let input = AgentInput::Call {
            connection: ConnectionId(connection),
            request,
        };
        self.step(|core| core.agent(input).unwrap())
    }

    /// A `propose_create` on `account`/`calendar`; returns the request id and the output.
    fn propose_on(&mut self, account: &str, calendar: &str) -> (Id, Outbox) {
        self.calls += 1;
        let call_id = format!("call-{}", self.calls);
        let out = self.call(
            1,
            &call_id,
            "fabric_calendar_propose_create",
            json!({"account_id": account, "calendar_id": calendar,
                   "event": {"title": "Plan",
                             "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
                             "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"},
                             "description": null, "location": null},
                   "task": "Plan the week."}),
        );
        (request_of(&out, &call_id), out)
    }

    fn propose(&mut self) -> (Id, Outbox) {
        self.propose_on(ACCOUNT, CALENDAR)
    }

    fn prove(&mut self, done: ProofDone) -> Outbox {
        self.step(|core| core.proof_done(done).unwrap())
    }

    fn prove_system(&mut self, done: SystemProofDone) -> Outbox {
        self.step(|core| core.system_proof_done(done).unwrap())
    }

    /// The provider's answer to the observe `order`.
    fn observed(&mut self, order: &ObserveOrder, answer: ObserveAnswer) -> Outbox {
        let done = ObserveDone {
            order_id: order.order_id,
            answer,
            finished_at_ms: self.now,
            account_signal: None,
        };
        self.step(|core| core.observed(done).unwrap())
    }

    fn attempt(&mut self, order: &DispatchOrder, report: AttemptReport) -> Outbox {
        let done = AttemptDone {
            order_id: order.order_id,
            request_id: order.request_id.clone(),
            effect_id: order.effect_id.clone(),
            attempt: order.attempt,
            report,
            finished_at_ms: self.now,
            account_signal: None,
        };
        self.step(|core| core.attempt_done(done, None).unwrap())
    }

    fn state(&mut self, request_id: &Id) -> RequestState {
        self.core()
            .read(|r| r.request(request_id))
            .unwrap()
            .expect("the request")
            .row
            .request
            .status
            .state()
    }

    fn ledger_head(&mut self) -> u64 {
        self.core().read(|r| r.meta()).unwrap().ledger_head_seq
    }

    /// A proposal asked to the owner: `pending_approval`.
    fn pending(&mut self) -> Id {
        let (request_id, out) = self.propose();
        let job = job(&out, &request_id, ProofPurpose::Classification);
        let _ = self.prove(done(&job, "need_approval", &[]));
        assert_eq!(self.state(&request_id), RequestState::PendingApproval);
        request_id
    }

    /// The owner approves for `kind`, as `decide_request` writes it; returns the grant and the
    /// fresh-permit job the pump then starts.
    fn approve(&mut self, request_id: &Id, kind: DurationKind) -> (Id, ProofJob) {
        let (grant, out) = self.approve_out(request_id, kind);
        (grant, job(&out, request_id, ProofPurpose::FreshPermit))
    }

    /// The owner approves for `kind`, as `decide_request` writes it; returns the grant and the
    /// outbox of the approval's step.
    fn approve_out(&mut self, request_id: &Id, kind: DurationKind) -> (Id, Outbox) {
        let now = self.now;
        let request_id = request_id.clone();
        let mut granted = None;
        let out = self.step(|core| {
            let meta = core.meta(
                "owner.decide_request",
                Actor::owner(),
                Some(&request_id),
                None,
            );
            let written = core.write::<Id, OwnerRefusal>(meta, |tx, cx| {
                let record = record_of(tx, &request_id)?;
                let scope = record.card.as_ref().expect("a card").scope.clone();
                let duration = Duration { kind };
                let digest = approval_digest(
                    &request_id,
                    &record.row.request.request_digest,
                    &Decision::Approve {
                        scope: scope.clone(),
                        duration,
                    },
                );
                let (grant, _) = create_grant(tx, cx, &record, &scope, duration, &digest)?;
                tx.apply(Mutation::ApprovalRecorded {
                    request_id: request_id.clone(),
                    approval: Approval::Approve(Approved {
                        command_id: id("command-1"),
                        decided_at: timestamp(i64::try_from(now).unwrap()),
                        approval_digest: digest,
                        scope,
                        duration,
                        effective_request_digest: record.row.request.request_digest.clone(),
                        grant_id: grant.grant_id.clone(),
                    }),
                })?;
                set_relied(tx, &request_id, vec![grant.grant_id.clone()])?;
                let status = decided(record.row.request.status.state(), true).expect("pending");
                let due = cx.now_ms;
                move_request(tx, cx, &request_id, status, Some(due))?;
                Ok(grant.grant_id)
            });
            match written {
                Ok(committed) => granted = Some(committed.value),
                Err(TxError::Fault(f)) => panic!("the approval failed: {f}"),
                Err(TxError::Refused(r)) => panic!("the approval was refused: {}", r.message),
            }
        });
        (granted.expect("a grant"), out)
    }

    /// Ends a grant as `revoke_grant` does.
    fn end(&mut self, grant_id: &Id) {
        let grant_id = grant_id.clone();
        let _ = self.step(|core| {
            let meta = core.meta("owner.revoke_grant", Actor::owner(), None, None);
            core.commit(meta, |tx, cx| {
                end_grant(tx, cx, &grant_id, GrantEndReason::RevokedByOwner).map(|_| ())
            })
            .unwrap();
        });
    }
}

fn jobs(out: &Outbox) -> Vec<ProofJob> {
    out.jobs
        .iter()
        .filter_map(|j| match j {
            Job::Prove(p) => Some(p.clone()),
            Job::Dispatch(_)
            | Job::ProveSystem(_)
            | Job::Observe(_)
            | Job::Read(_)
            | Job::Reconcile(_)
            | Job::List(_)
            | Job::Connect(_)
            | Job::Supersede(_)
            | Job::Forget(_)
            | Job::Unlink(_) => None,
        })
        .collect()
}

/// The agent's authorization a dispatch order carries.
fn authorization_of(order: &DispatchOrder) -> &Authorization {
    match &order.proof {
        OrderProof::Agent(authorization) => authorization,
        OrderProof::System { .. } => panic!("a dispatch order carries an agent's authorization"),
    }
}

fn orders(out: &Outbox) -> Vec<DispatchOrder> {
    out.jobs
        .iter()
        .filter_map(|j| match j {
            Job::Dispatch(d) => Some(d.clone()),
            Job::Prove(_)
            | Job::ProveSystem(_)
            | Job::Observe(_)
            | Job::Read(_)
            | Job::Reconcile(_)
            | Job::List(_)
            | Job::Connect(_)
            | Job::Supersede(_)
            | Job::Forget(_)
            | Job::Unlink(_) => None,
        })
        .collect()
}

/// The reply to `call_id` in an outbox, if it left in that step.
fn reply_to(out: &Outbox, call_id: &str) -> Option<Value> {
    out.agent
        .iter()
        .map(|r| r.frame.to_value())
        .find(|r| r["id"] == json!(call_id))
}

/// The request a proposal `call_id` made, from its own step's outbox: the reply when it left
/// at once, otherwise the request of the one classification job or the one system proof job
/// the step started.
fn request_of(out: &Outbox, call_id: &str) -> Id {
    if let Some(reply) = reply_to(out, call_id) {
        let request_id = reply["result"]["request"]["request_id"]
            .as_str()
            .unwrap_or_else(|| panic!("no request: {reply}"));
        return id(request_id);
    }
    let mut found: Vec<Id> = jobs(out)
        .into_iter()
        .filter(|j| j.purpose == ProofPurpose::Classification)
        .map(|j| j.request_id)
        .collect();
    if found.is_empty() {
        found = system_jobs(out)
            .into_iter()
            .filter_map(|j| j.serves)
            .collect();
    }
    found.dedup();
    assert_eq!(found.len(), 1, "expected the one request {call_id} made");
    found.remove(0)
}

fn job(out: &Outbox, request_id: &Id, purpose: ProofPurpose) -> ProofJob {
    let found: Vec<ProofJob> = jobs(out)
        .into_iter()
        .filter(|j| &j.request_id == request_id && j.purpose == purpose)
        .collect();
    assert_eq!(found.len(), 1, "expected one {purpose:?} job");
    found.into_iter().next().unwrap()
}

/// The system proof jobs in an outbox.
fn system_jobs(out: &Outbox) -> Vec<SystemProofJob> {
    out.jobs
        .iter()
        .filter_map(|j| match j {
            Job::ProveSystem(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// The observe orders in an outbox.
fn observes(out: &Outbox) -> Vec<ObserveOrder> {
    out.jobs
        .iter()
        .filter_map(|j| match j {
            Job::Observe(o) => Some(o.clone()),
            _ => None,
        })
        .collect()
}

static PROOFS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A result for `job` with `outcome` and `grants` as its authorizing grants.
fn done(job: &ProofJob, outcome: &str, grants: &[&Id]) -> ProofDone {
    let n = PROOFS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let proof_id = format!("proof-{n}");
    let rule = matches!(outcome, "block" | "need_approval").then_some("test_rule");
    let report: ProofReport = record(&json!({
        "proof_id": proof_id, "request_id": job.request_id, "purpose": job.purpose,
        "outcome": outcome, "failing_rule": rule, "rule_verdicts": [],
        "isabelle_version": "Isabelle2025",
        "theory_hash": format!("sha256:{}", "a".repeat(64)),
        "context_digest": format!("sha256:{}", "b".repeat(64)),
        "action_digest": job.action_digest,
        "started_at": timestamp(i64::try_from(job.started_at_ms).unwrap()),
        "elapsed_ms": 10
    }));
    let ruling = rule.map(|rule| {
        record::<Ruling>(&json!({"rule": rule, "explanation": "Because.", "proof_id": proof_id}))
    });
    ProofDone {
        job_id: job.job_id,
        request_id: job.request_id.clone(),
        purpose: job.purpose,
        report: Some(report),
        ruling,
        authorizing_grants: grants.iter().map(|g| (*g).clone()).collect(),
        undecided_reason: None,
        check_theory_text: None,
        cause: None,
    }
}

/// An Isabelle permit for the system job `job`, bound to its digest.
fn system_permit(job: &SystemProofJob) -> SystemProofDone {
    let n = PROOFS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    SystemProofDone {
        job_id: job.job_id,
        proof_id: Some(id(&format!("system-proof-{n}"))),
        outcome: fabric_desktop_contracts::owner::ProofOutcome::Permit,
        action_digest: Some(job.action_digest.clone()),
        failing_rule: None,
        undecided_reason: None,
        check_theory_text: None,
        cause: None,
    }
}

/// The answer of a provider that found `EVENT` at `revision`.
fn found(revision: &str) -> ObserveAnswer {
    ObserveAnswer::Found {
        event: observed_event(revision),
        before: record(&json!({
            "event_id": EVENT, "revision": revision, "calendar_id": CALENDAR,
            "fabric_created": false, "occurrence": null, "time": null, "title": null,
            "location": null, "description": null, "attendees": null, "organizer": null,
            "own_response": null
        })),
        evidence: format!("{{\"id\":\"{EVENT}\",\"etag\":\"{revision}\"}}").into_bytes(),
    }
}

/// Plays the observation the update in `out` started: a permit for its system job, then a
/// provider that found `EVENT` at `revision`. Returns the answer's outbox.
fn observe_update(run: &mut Run, out: &Outbox, revision: &str) -> Outbox {
    let jobs = system_jobs(out);
    assert_eq!(jobs.len(), 1, "expected one system job");
    let permitted = run.prove_system(system_permit(&jobs[0]));
    let orders = observes(&permitted);
    assert_eq!(orders.len(), 1, "expected one observe order");
    run.observed(&orders[0], found(revision))
}

fn ruling() -> Ruling {
    record(&json!({"rule": "test_rule", "explanation": "Because.", "proof_id": "proof-1"}))
}

fn offered(job: &ProofJob) -> Vec<(String, bool)> {
    job.facts
        .grants
        .iter()
        .map(|f| (f.grant.grant_id.as_str().to_owned(), f.ended))
        .collect()
}

#[test]
fn facts_hold_every_connected_account_and_its_selected_calendars() {
    // 11.3 W2: no filter by the accounts the action names.
    let mut run = Run::new();
    run.seed(
        &[AGENT],
        vec![
            account("acct-a", "connected", &[("cal-1", true), ("cal-2", false)]),
            account("acct-b", "connected", &[("cal-1", true)]),
            account("acct-c", "disconnected", &[("cal-1", true)]),
        ],
    );
    let _ = run.connect(1, AGENT);
    let (request_id, out) = run.propose_on("acct-b", "cal-1");
    let job = job(&out, &request_id, ProofPurpose::Classification);
    let connected: Vec<&str> = job.facts.connected.iter().map(Id::as_str).collect();
    assert_eq!(connected, ["acct-a", "acct-b"]);
    let calendars: Vec<(&str, &str)> = job
        .facts
        .calendars
        .iter()
        .map(|c| {
            (
                c.calendar.account_id.as_str(),
                c.calendar.calendar_id.as_str(),
            )
        })
        .collect();
    assert_eq!(calendars, [("acct-a", "cal-1"), ("acct-b", "cal-1")]);
    assert!(job.facts.calendars.iter().all(|c| c.writable));
    assert_eq!(job.facts.relied, Vec::<Id>::new());
    assert!(!job.facts.paused);
    assert!(job.facts.session.is_some());
    assert_eq!(job.deadline_ms, job.started_at_ms + PROOF_WATCHDOG_MS);
}

#[test]
fn a_classification_has_no_relied_list_and_a_fresh_proof_the_stored_one() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    assert_eq!(fresh.facts.relied, vec![grant.clone()]);
    assert!(offered(&fresh).contains(&(grant.as_str().to_owned(), false)));

    // A later classification is offered the live grant but no relied list.
    let (other, out) = run.propose();
    let classification = job(&out, &other, ProofPurpose::Classification);
    assert!(classification.facts.relied.is_empty());
    assert!(offered(&classification).contains(&(grant.as_str().to_owned(), false)));
}

#[test]
fn an_ended_relied_grant_is_offered_to_the_fresh_proof_marked_ended() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    run.end(&grant);
    // The permit was computed before the end: the fence changed, so it is proved again.
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    assert!(orders(&out).is_empty());
    let again = job(&out, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(again.facts.relied, vec![grant.clone()]);
    assert_eq!(offered(&again), vec![(grant.as_str().to_owned(), true)]);
    let reproofs = run
        .core()
        .read(|r| r.request(&request_id))
        .unwrap()
        .unwrap()
        .reproofs;
    assert_eq!(reproofs.fresh_permit, 1);
    assert_eq!(reproofs.classification, 0);
}

#[test]
fn a_one_request_grant_is_offered_only_to_its_origin_request() {
    let mut run = Run::new();
    run.setup();
    let origin = run.pending();
    let (grant, fresh) = run.approve(&origin, DurationKind::OneRequest);
    assert!(offered(&fresh).contains(&(grant.as_str().to_owned(), false)));
    let (other, out) = run.propose();
    let classification = job(&out, &other, ProofPurpose::Classification);
    assert!(
        offered(&classification)
            .iter()
            .all(|(g, _)| g != grant.as_str())
    );
}

#[test]
fn a_result_naming_a_grant_outside_its_facts_is_undecided_for_every_purpose_and_verdict() {
    let mut run = Run::new();
    run.setup();
    let unknown = id("grant-unknown");
    for outcome in ["permit", "need_approval", "block", "undecided"] {
        // Classification.
        let (request_id, out) = run.propose();
        let job = job(&out, &request_id, ProofPurpose::Classification);
        let result = done(&job, outcome, &[&unknown]);
        let proof_id = result.report.as_ref().unwrap().proof_id.clone();
        let out = run.prove(result);
        assert!(jobs(&out).is_empty(), "{outcome}");
        assert_eq!(run.state(&request_id), RequestState::Undecided, "{outcome}");
        let recorded = run.core().read(|r| r.proof(&proof_id)).unwrap().unwrap();
        assert_eq!(
            recorded.undecided_reason.as_deref(),
            Some("authorizing grant outside the facts")
        );
        assert_eq!(recorded.authorizing_grants, vec![unknown.clone()]);
        assert_eq!(recorded.prover, ProverKind::Isabelle);

        // Fresh permit: the relied list stays the approval's grant.
        let pending = run.pending();
        let (grant, fresh) = run.approve(&pending, DurationKind::UntilRevoked);
        let out = run.prove(done(&fresh, outcome, &[&grant, &unknown]));
        assert!(out.jobs.is_empty(), "{outcome}");
        assert_eq!(run.state(&pending), RequestState::Undecided, "{outcome}");
        let relied = run.core().read(|r| r.request(&pending)).unwrap().unwrap();
        assert_eq!(relied.relied_grant_ids, vec![grant], "{outcome}");
        run.now += 61_000;
    }
    run.verify();
}

#[test]
fn the_watchdog_ends_a_proof_past_35_s_and_a_late_result_is_ignored() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = run.propose();
    let job = job(&out, &request_id, ProofPurpose::Classification);
    run.now = job.deadline_ms;
    let _ = run.tick();
    assert_eq!(run.state(&request_id), RequestState::ProvingClassification);
    run.now = job.deadline_ms + 1;
    let _ = run.tick();
    assert_eq!(run.state(&request_id), RequestState::Undecided);
    let head = run.ledger_head();
    let out = run.prove(done(&job, "permit", &[]));
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head, "a late result was recorded");
}

#[test]
fn a_fresh_permit_is_authorized_then_handed_off_in_its_own_commit() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let head = run.ledger_head();
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    // One commit authorizes (`queued`), the next hands off (`dispatching`).
    assert_eq!(run.ledger_head(), head + 2);
    let orders = orders(&out);
    assert_eq!(orders.len(), 1);
    let order = &orders[0];
    assert_eq!(order.attempt, 1);
    assert_eq!(authorization_of(order).grant_id, grant);
    assert!(authorization_of(order).consumed_at.is_some());
    assert_eq!(order.provider_event_id.as_ref().map(String::len), Some(26));
    assert_eq!(run.state(&request_id), RequestState::Dispatching);
    let authorization = run
        .core()
        .read(|r| r.latest_authorization_of(&request_id))
        .unwrap()
        .unwrap();
    assert_eq!(authorization.state, AuthorizationState::Consumed);
    assert_eq!(authorization.grant_ids, vec![grant]);
}

#[test]
fn a_transient_attempt_waits_and_the_retry_proves_again_on_the_relied_list() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = orders(&out).remove(0);
    let out = run.attempt(
        &order,
        AttemptReport::Transient {
            retry_after_ms: None,
        },
    );
    assert!(out.jobs.is_empty());
    assert_eq!(run.state(&request_id), RequestState::RetryWait);
    assert_eq!(run.core().next_due_raw_ms(), Some(run.now + 2_000));
    run.now += 1_999;
    assert!(run.tick().jobs.is_empty());
    run.now += 1;
    let out = run.tick();
    let retry = job(&out, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(retry.facts.relied, vec![grant.clone()]);
    let out = run.prove(done(&retry, "permit", &[&grant]));
    assert_eq!(orders(&out)[0].attempt, 2);
    // A different authorization for the second attempt.
    assert_ne!(
        authorization_of(&orders(&out)[0]).authorization_id,
        authorization_of(&order).authorization_id
    );
    run.verify();
}

#[test]
fn recovery_ends_the_dead_runs_sessions_and_leaves_its_dispatch_unknown() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::Session);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = orders(&out).remove(0);
    run.now += 1_000;
    let _ = run.restart();
    assert_eq!(run.state(&request_id), RequestState::OutcomeUnknown);
    let (ended, sessions, attempts) = run
        .core()
        .read(|r| {
            Ok((
                r.grant(&grant)?.unwrap().ended,
                r.live_sessions()?,
                r.attempts(&order.effect_id)?,
            ))
        })
        .unwrap();
    assert_eq!(ended.map(|e| e.reason), Some(GrantEndReason::BrokerRestart));
    assert!(sessions.is_empty());
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        attempts[0].attempt.outcome,
        Some(AttemptOutcome::OutcomeUnknown)
    );
    // Nothing is handed off again.
    assert!(orders(&run.tick()).is_empty());
    run.verify();
}

#[test]
fn a_restart_with_nothing_open_sends_no_notice() {
    let mut run = Run::new();
    run.seed(
        &[AGENT],
        vec![account(ACCOUNT, "connected", &[(CALENDAR, true)])],
    );
    let before = run.core().read(|r| r.meta()).unwrap().notice_sequence;
    run.now += 1_000;
    let _ = run.restart();
    let after = run.core().read(|r| r.meta()).unwrap().notice_sequence;
    assert_eq!(after, before);
}

#[test]
fn a_repeated_call_returns_its_request_and_writes_nothing() {
    let mut run = Run::new();
    run.setup();
    let params = |title: &str| {
        json!({"account_id": ACCOUNT, "calendar_id": CALENDAR,
               "event": {"title": title,
                         "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
                         "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"},
                         "description": null, "location": null},
               "task": "Plan."})
    };
    let out = run.call(1, "call-1", "fabric_calendar_propose_create", params("A"));
    let first = json!(request_of(&out, "call-1"));
    let head = run.ledger_head();
    let out = run.call(1, "call-1", "fabric_calendar_propose_create", params("A"));
    assert_eq!(
        out.agent[0].frame.to_value()["result"]["request"]["request_id"],
        first
    );
    let out = run.call(
        1,
        "call-2",
        "fabric_request_status",
        json!({"request_id": first}),
    );
    assert_eq!(
        out.agent[0].frame.to_value()["result"]["request"]["request_id"],
        first
    );
    let out = run.call(1, "call-1", "fabric_calendar_propose_create", params("B"));
    assert_eq!(
        out.agent[0].frame.to_value()["error"]["code"],
        "invalid_params"
    );
    assert_eq!(run.ledger_head(), head);
}

#[test]
fn a_call_past_a_limit_is_busy_and_counted_in_the_agents_window() {
    let mut run = Run::new();
    run.setup();
    for _ in 0..15 {
        let _ = run.propose();
    }
    run.now += 1_000;
    let head = run.ledger_head();
    let out = run.call(
        1,
        "call-busy",
        "fabric_calendar_propose_create",
        json!({"account_id": ACCOUNT, "calendar_id": CALENDAR,
               "event": {"title": "x",
                         "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
                         "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"},
                         "description": null, "location": null},
               "task": "x"}),
    );
    let error = out.agent[0].frame.to_value()["error"].clone();
    assert_eq!(error["code"], "busy");
    assert_eq!(error["detail"]["limit"], "requests_per_minute_per_agent");
    assert_eq!(error["detail"]["retry_after_ms"], 59_000);
    assert_eq!(run.ledger_head(), head);
    assert_eq!(
        run.core().busy.next_end_ms(),
        Some(T0 as i64 + 1_000 + 60_000)
    );
}

#[test]
fn a_connect_that_replaces_a_session_raises_the_revision_once_and_closes_the_old_connection() {
    let mut run = Run::new();
    run.setup();
    let before = run
        .core()
        .read(|r| r.agent(&id(AGENT)))
        .unwrap()
        .unwrap()
        .revision;
    let head = run.ledger_head();
    let out = run.connect(2, AGENT);
    assert_eq!(run.ledger_head(), head + 1);
    let agent_notices = out
        .notices
        .iter()
        .filter(|n| matches!(n.change, fabric_desktop_contracts::owner::Change::Agent(_)))
        .count();
    assert_eq!(agent_notices, 1);
    assert_eq!(out.close, vec![ConnectionId(1)]);
    let after = run
        .core()
        .read(|r| r.agent(&id(AGENT)))
        .unwrap()
        .unwrap()
        .revision;
    assert_eq!(after, before + 1);
    let sessions = run.core().read(|r| r.live_sessions()).unwrap();
    assert_eq!(sessions.len(), 1);
    run.verify();
}

#[test]
fn a_call_on_a_connection_without_a_session_is_not_permitted() {
    let mut run = Run::new();
    run.setup();
    let out = run.call(
        9,
        "call-1",
        "fabric_request_status",
        json!({"request_id": "request-1"}),
    );
    assert_eq!(
        out.agent[0].frame.to_value()["error"]["code"],
        "not_permitted"
    );
    let out = run.connect(7, "agent-unknown");
    assert_eq!(out.close, vec![ConnectionId(7)]);
}

#[test]
fn the_handshake_is_refused_even_on_a_connection_with_a_session() {
    let mut run = Run::new();
    run.setup();
    let hello = json!({"schema_version": 3, "enrollment_id": AGENT,
                       "public_key": format!("ed25519:{}", "0".repeat(64))});
    let prove = json!({"signature": "0".repeat(128)});
    for (method, params) in [("agent_hello", hello), ("agent_prove", prove)] {
        let out = run.call(1, "hello-1", method, params);
        assert_eq!(out.agent.len(), 1, "{method}");
        let reply = out.agent[0].frame.to_value();
        assert_eq!(reply["error"]["code"], "not_permitted", "{method}");
        assert_eq!(reply["method"], method);
        assert!(out.notices.is_empty(), "{method}");
    }
}

#[test]
fn quit_ends_live_sessions_and_their_grants_with_app_quit() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, _) = run.approve(&request_id, DurationKind::Session);
    let core = run.core();
    core.quit().unwrap();
    let ended = core.read(|r| r.grant(&grant)).unwrap().unwrap().ended;
    assert_eq!(ended.map(|e| e.reason), Some(GrantEndReason::AppQuit));
    assert!(core.read(|r| r.live_sessions()).unwrap().is_empty());
    assert!(core.take_outbox().close.contains(&ConnectionId(1)));
}

#[test]
fn an_idle_session_ends_with_its_grants_at_1800000_ms() {
    // c39: the session is live while now < last activity + the limit (5.5), so it ends
    // at the limit itself, with its grant.
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, _) = run.approve(&request_id, DurationKind::Session);
    let last_call = run.now;
    run.now = last_call + 1_799_999;
    let _ = run.tick();
    assert_eq!(run.core().read(|r| r.live_sessions()).unwrap().len(), 1);
    run.now = last_call + 1_800_000;
    let _ = run.tick();
    let (ended, sessions) = run
        .core()
        .read(|r| Ok((r.grant(&grant)?.unwrap().ended, r.live_sessions()?)))
        .unwrap();
    assert!(sessions.is_empty());
    assert_eq!(
        ended.map(|e| e.reason),
        Some(GrantEndReason::SessionIdleTimeout)
    );
    let session = run.core().read(|r| r.live_session(&id(AGENT))).unwrap();
    assert!(session.is_none());
    run.verify();
}

#[test]
fn a_discarded_classification_is_proved_again_until_its_counter_is_spent() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = run.propose();
    let mut current = job(&out, &request_id, ProofPurpose::Classification);
    for n in 1..=MAX_REPROOFS {
        // Any ended grant raises the revocation epoch; a fence change stands for all.
        let _ = run.step(|core| {
            let meta = core.meta("owner.save_group", Actor::owner(), None, None);
            core.commit(meta, |tx, _| {
                super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch).map(|_| ())
            })
            .unwrap();
        });
        let out = run.prove(done(&current, "need_approval", &[]));
        current = job(&out, &request_id, ProofPurpose::Classification);
        let reproofs = run
            .core()
            .read(|r| r.request(&request_id))
            .unwrap()
            .unwrap()
            .reproofs;
        assert_eq!(reproofs.classification, n);
    }
    let _ = run.step(|core| {
        let meta = core.meta("owner.save_group", Actor::owner(), None, None);
        core.commit(meta, |tx, _| {
            super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch).map(|_| ())
        })
        .unwrap();
    });
    let last = done(&current, "need_approval", &[]);
    let last_proof = last.report.as_ref().unwrap().proof_id.clone();
    let out = run.prove(last);
    assert!(out.jobs.is_empty());
    assert_eq!(run.state(&request_id), RequestState::Undecided);
    // c33: the discarded proof is recorded, and the move states that the re-proofs are spent.
    let (cause, recorded) = run
        .core()
        .read(|r| Ok((r.undecided_cause_of(&request_id)?, r.proof(&last_proof)?)))
        .unwrap();
    assert_eq!(cause, Some(UndecidedCause::ReproofsSpent));
    assert_eq!(
        cause.and_then(crate::owner::views::reason_of),
        Some(fabric_desktop_contracts::common::UndecidedReason::Failed)
    );
    assert!(recorded.is_some(), "the discarded proof was not recorded");
    run.verify();
}

/// c34. 5.7: only `undecide` moves a request to `undecided`, with its cause. `advance`
/// refuses the event, and `move_request_with` refuses a move to `undecided` without a cause and
/// a cause on any other move.
#[test]
fn advance_refuses_undecide() {
    let mut run = Run::new();
    run.setup();
    let (request_id, _) = run.propose();
    assert_eq!(run.state(&request_id), RequestState::ProvingClassification);
    let refused = |run: &mut Run,
                   f: &dyn Fn(
        &mut fabric_storage::WriteTx<'_>,
        &mut super::Cx<'_>,
    ) -> Result<(), StoreFault>| {
        let core = run.core();
        let meta = core.meta("request.advance", Actor::broker(), Some(&request_id), None);
        match core.commit(meta, f) {
            Err(StoreFault::Invariant { what }) => what,
            other => panic!("expected an invariant, got {other:?}"),
        }
    };
    assert_eq!(
        refused(&mut run, &|tx, cx| advance(
            tx,
            cx,
            &request_id,
            Event::Undecide,
            None,
            None
        )),
        "undecided names its cause"
    );
    assert_eq!(
        refused(&mut run, &|tx, cx| {
            let to = super::plain(RequestState::Undecided)?;
            move_request(tx, cx, &request_id, to, None).map(|_| ())
        }),
        "a move to undecided names its cause"
    );
    assert_eq!(
        refused(&mut run, &|tx, cx| {
            let to = LifecycleStatus::Blocked { denial: ruling() };
            move_request_with(
                tx,
                cx,
                &request_id,
                to,
                None,
                Some(UndecidedCause::NoRuling),
            )
            .map(|_| ())
        }),
        "only a move to undecided names its cause"
    );
    assert_eq!(run.state(&request_id), RequestState::ProvingClassification);
    let core = run.core();
    let meta = core.meta("request.advance", Actor::broker(), Some(&request_id), None);
    core.commit(meta, |tx, cx| {
        undecide(tx, cx, &request_id, UndecidedCause::NoRuling)
    })
    .unwrap();
    assert_eq!(run.state(&request_id), RequestState::Undecided);
    let cause = run
        .core()
        .read(|r| r.undecided_cause_of(&request_id))
        .unwrap();
    assert_eq!(cause, Some(UndecidedCause::NoRuling));
    run.verify();
}

#[test]
fn a_backward_clock_step_is_reported_once_and_never_lowers_now() {
    let mut run = Run::new();
    let core = run.core();
    let first = core.now_ms(T0 + 5_000);
    let back = core.now_ms(T0 + 1_000);
    assert_eq!(back, first);
    let lines = core.take_outbox().stderr;
    assert_eq!(
        lines,
        vec!["the clock went back 4000 ms; time continues from the last commit".to_owned()]
    );
    let _ = core.now_ms(T0 + 1_500);
    assert!(core.take_outbox().stderr.is_empty());
}

/// Puts a request in `queued` with an issued authorization of this run, without the pump that
/// hands it off in the same step (5.1). No public input stops there, so this is the only way to
/// reach the dispatch check's void branches other than `broker_restart` (design 9.3 c08, c29).
fn queued(run: &mut Run) -> (Id, Id) {
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let now = run.now;
    let core = run.core();
    let _ = core.now_ms(now);
    core.pump().unwrap();
    core.proof_done(done(&fresh, "permit", &[&grant])).unwrap();
    let _ = core.take_outbox();
    assert_eq!(run.state(&request_id), RequestState::Queued);
    (request_id, grant)
}

/// The dispatch check of a queued request at the raw time `raw_now`: `None` when it hands off,
/// the void reason otherwise.
fn handoff_at(run: &mut Run, request_id: &Id, raw_now: u64) -> Option<VoidReason> {
    let core = run.core();
    let now = core.now_ms(raw_now);
    let record = core
        .read(|r| r.request(request_id))
        .unwrap()
        .expect("the request");
    let check = core
        .read(|r| handoff(r, &core.activity, now, core.run_id, &record))
        .unwrap();
    match check {
        Handoff::Ready(_) => None,
        Handoff::Void(_, reason) => Some(reason),
        Handoff::Missing => panic!("no issued authorization"),
    }
}

/// The reason the store holds for the voided authorization `authorization_id`, read on a
/// second connection because no reader of the store returns it.
fn stored_void_reason(run: &Run, authorization_id: &Id) -> VoidReason {
    let reason: String = raw_connection(run)
        .query_row(
            "SELECT void_reason FROM authorizations WHERE authorization_id = ?1",
            [authorization_id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    serde_json::from_value(json!(reason)).unwrap()
}

/// A second connection to the store of `run`, for what no reader of the store returns.
fn raw_connection(run: &Run) -> rusqlite::Connection {
    fabric_storage::start_up_sqlite().expect("SQLite starts up");
    let connection =
        rusqlite::Connection::open(run.dir.data().join(fabric_storage::DATABASE_FILE)).unwrap();
    #[cfg(target_os = "macos")]
    {
        let hex: String = fabric_storage::TEST_KEY
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        connection
            .execute_batch(&format!("PRAGMA key = \"x'{hex}'\";"))
            .unwrap();
    }
    connection
        .busy_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    connection
}

/// The operation type of the ledger row `seq` and the `op` of each of its mutations, in order.
fn ledger_row(run: &Run, seq: u64) -> (String, Vec<String>) {
    let (operation_type, payload): (String, String) = raw_connection(run)
        .query_row(
            "SELECT operation_type, payload FROM ledger WHERE seq = ?1",
            [i64::try_from(seq).unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
    let ops = payload["mutations"]
        .as_array()
        .expect("the row's mutations")
        .iter()
        .map(|m| m["op"].as_str().expect("an op").to_owned())
        .collect();
    (operation_type, ops)
}

/// One commit of `operation_type` by the owner, with no pump around it.
fn commit_now(
    run: &mut Run,
    operation_type: &'static str,
    f: impl FnOnce(&mut fabric_storage::WriteTx<'_>) -> Result<(), fabric_storage::StoreFault>,
) {
    commit_as(run, operation_type, Actor::owner(), None, f);
}

/// One commit of `operation_type` by `actor`, correlated with `request_id` when one is given,
/// with no pump around it.
fn commit_as(
    run: &mut Run,
    operation_type: &'static str,
    actor: Actor,
    request_id: Option<&Id>,
    f: impl FnOnce(&mut fabric_storage::WriteTx<'_>) -> Result<(), fabric_storage::StoreFault>,
) {
    let core = run.core();
    let meta = core.meta(operation_type, actor, request_id, None);
    core.commit(meta, |tx, _| f(tx)).unwrap();
}

/// After a void: the next step hands nothing off, the authorization is voided and a fresh
/// proof starts (5.7 `queued -> proving_fresh_permit`).
fn assert_voided_on_the_next_step(run: &mut Run, request_id: &Id) {
    let out = run.tick();
    assert!(
        orders(&out).is_empty(),
        "a voided authorization was handed off"
    );
    let _ = job(&out, request_id, ProofPurpose::FreshPermit);
    assert_eq!(run.state(request_id), RequestState::ProvingFreshPermit);
    let authorization = run
        .core()
        .read(|r| r.latest_authorization_of(request_id))
        .unwrap()
        .unwrap();
    assert_eq!(authorization.state, AuthorizationState::Voided);
    run.verify();
}

/// c29 (unit). Design D34 and 5.7: an authorization issued before a backward clock step is
/// expired at issued + 60 000 on the floored clock: the wall clock goes back 30 s, time runs on
/// at wall rate from the last value, so it is handed off up to 59 999 ms of floored time and
/// voided `expired` at 60 000.
#[test]
fn an_authorization_issued_before_a_clock_step_expires_60_s_later_on_the_floored_clock() {
    let mut run = Run::new();
    let (request_id, _) = queued(&mut run);
    let issued = run.now;
    let step = 30_000;
    assert_eq!(handoff_at(&mut run, &request_id, issued - step), None);
    assert_eq!(
        handoff_at(&mut run, &request_id, issued - step + 59_999),
        None
    );
    assert_eq!(
        handoff_at(&mut run, &request_id, issued - step + 60_000),
        Some(VoidReason::Expired)
    );
    run.now = issued - step + 60_000;
    assert_voided_on_the_next_step(&mut run, &request_id);
}

/// c08 (unit). Design 5.6 and PLAN 8 step 7: a fence that changed while the request sat in
/// `queued` voids its authorization `fence_changed`.
#[test]
fn a_fence_changed_while_queued_voids_the_authorization() {
    let mut run = Run::new();
    let (request_id, _) = queued(&mut run);
    commit_now(&mut run, "owner.save_group", |tx| {
        super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch).map(|_| ())
    });
    let now = run.now;
    assert_eq!(
        handoff_at(&mut run, &request_id, now),
        Some(VoidReason::FenceChanged)
    );
    assert_voided_on_the_next_step(&mut run, &request_id);
}

/// c08 (unit). Design 5.5 and PLAN 8 step 7: a relied grant that ended while the request sat in
/// `queued` voids its authorization `grant_invalid`. The owner's revoke also raises the
/// revocation epoch, so it is caught as `fence_changed` first; here the grant ends alone.
#[test]
fn a_grant_ended_while_queued_voids_the_authorization() {
    let mut run = Run::new();
    let (request_id, grant_id) = queued(&mut run);
    let now = i64::try_from(run.now).unwrap();
    commit_now(&mut run, "owner.revoke_grant", |tx| {
        let grant = tx.read().grant(&grant_id)?.expect("the grant");
        tx.apply(Mutation::GrantEnded {
            grant_id: grant_id.clone(),
            revision: grant.revision.get() + 1,
            end: fabric_desktop_contracts::owner::GrantEnd {
                at: timestamp(now),
                reason: GrantEndReason::RevokedByOwner,
            },
        })
    });
    let raw = run.now;
    assert_eq!(
        handoff_at(&mut run, &request_id, raw),
        Some(VoidReason::GrantInvalid)
    );
    assert_voided_on_the_next_step(&mut run, &request_id);
}

/// c08 (unit). Design 5.6 and PLAN 8 step 7: an agent paused while its request sat in `queued`
/// has the authorization voided `agent_paused`. The owner's pause also raises the pause epoch,
/// so it is caught as `fence_changed` first; here the agent row changes alone.
#[test]
fn an_agent_paused_while_queued_voids_the_authorization() {
    let mut run = Run::new();
    let (request_id, _) = queued(&mut run);
    commit_now(&mut run, "owner.pause_agent", |tx| {
        let mut agent = tx.read().agent(&id(AGENT))?.expect("the agent");
        agent.paused = true;
        agent.revision += 1;
        tx.apply(Mutation::AgentPut { agent })
    });
    let now = run.now;
    assert_eq!(
        handoff_at(&mut run, &request_id, now),
        Some(VoidReason::AgentPaused)
    );
    assert_voided_on_the_next_step(&mut run, &request_id);
}

/// The event an update names in the tests of the fence.
const EVENT: &str = "evt-fabric-0042";
/// The revision the update names.
const NAMED: &str = "3181161799000000";

/// A `propose_update` of `EVENT` on the test calendar; returns the request id and the output.
fn propose_update(run: &mut Run) -> (Id, Outbox) {
    run.calls += 1;
    let call_id = format!("call-{}", run.calls);
    let out = run.call(
        1,
        &call_id,
        "fabric_calendar_propose_update",
        json!({"account_id": ACCOUNT, "calendar_id": CALENDAR,
               "event": {"event_id": EVENT, "revision": NAMED},
               "changes": {"title": "Design review", "start": null, "end": null,
                           "description": null, "location": null},
               "send_updates": "none", "task": "Rename the event."}),
    );
    (request_of(&out, &call_id), out)
}

/// The facts of `EVENT` observed at `revision`.
fn observed_event(revision: &str) -> fabric_storage::ObservedEvent {
    fabric_storage::ObservedEvent {
        calendar: CalendarRef {
            account_id: id(ACCOUNT),
            calendar_id: id(CALENDAR),
        },
        event_id: EVENT.to_owned(),
        revision: revision.to_owned(),
        fabric_created: false,
        recurring: false,
        default_type: true,
        timed: true,
        invitation: false,
        attendees: Vec::new(),
        occurrence_start_ms: None,
    }
}

/// Stores an observation of `request_id` that found `EVENT` at `revision`, in one commit with
/// no pump around it. The store takes an observation only on a stored permit of the Isabelle
/// prover that serves the request, so the commit records that system proof first.
fn store_observation(run: &mut Run, request_id: &Id, n: u64, revision: &str) {
    let now = i64::try_from(run.now).unwrap();
    commit_as(
        run,
        "provider.observation",
        Actor::broker(),
        Some(request_id),
        |tx| {
            let counters = tx.read().counters()?;
            let action = fabric_storage::SystemAction::Refresh {
                calendar: CalendarRef {
                    account_id: id(ACCOUNT),
                    calendar_id: id(CALENDAR),
                },
            };
            let proof_id = id(&format!("sysproof-{n:032x}"));
            tx.apply(Mutation::SystemProofRecorded {
                proof: fabric_storage::SystemProofRow {
                    proof_id: proof_id.clone(),
                    action_kind: action.kind(),
                    account_id: id(ACCOUNT),
                    serves_request_id: Some(request_id.clone()),
                    action_digest: crate::ports::system_action_digest(&action),
                    prover_kind: ProverKind::Isabelle,
                    record: fabric_storage::SystemProofRecord {
                        action,
                        outcome: fabric_desktop_contracts::owner::ProofOutcome::Permit,
                        failing_rule: None,
                        fence: super::epochs::fence_now(counters, None),
                        undecided_reason: None,
                        check_theory_text: None,
                    },
                    recorded_at_ms: now,
                },
            })?;
            tx.apply(Mutation::ObservationRecorded {
                observation: fabric_storage::ObservationRow {
                    observation_id: id(&format!("obs-{n:032x}")),
                    request_id: request_id.clone(),
                    purpose: fabric_storage::ObservationPurpose::Observe,
                    proof_id,
                    account_id: id(ACCOUNT),
                    calendar_id: id(CALENDAR),
                    event_id: EVENT.to_owned(),
                    outcome: fabric_storage::ObservationOutcome::Found,
                    revision: Some(revision.to_owned()),
                    facts: Some(observed_event(revision)),
                    matches_approved: None,
                    evidence_id: None,
                    observed_at_ms: now,
                },
            })
        },
    );
}

/// f01. B.12, D.10 and R5-6 to R5-8: a proof carries the event and the event revision of the
/// request's latest found observation, read once. `judge` and the handoff compare with the
/// stored revision now: a proof or an authorization holds while that revision is unchanged
/// and is discarded, or voided `fence_changed`, after another revision is stored. Each fresh
/// permit observes the event again first (D.6.1), here at the revision the update names.
#[test]
fn an_observed_proof_holds_while_the_stored_revision_is_unchanged() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = propose_update(&mut run);
    assert!(
        jobs(&out).is_empty(),
        "the update was classified before its observation"
    );
    let out = observe_update(&mut run, &out, NAMED);
    let first = job(&out, &request_id, ProofPurpose::Classification);
    assert_eq!(first.facts.event, Some(observed_event(NAMED)));
    assert_eq!(first.fence.event_revision.as_deref(), Some(NAMED));

    // An observation stored while the first proof runs: its result is discarded and the
    // re-proof carries the stored event and revision.
    store_observation(&mut run, &request_id, 1, "rev-1");
    let out = run.prove(done(&first, "need_approval", &[]));
    assert_eq!(run.state(&request_id), RequestState::ProvingClassification);
    let second = job(&out, &request_id, ProofPurpose::Classification);
    assert_eq!(second.facts.event, Some(observed_event("rev-1")));
    assert_eq!(second.fence.event_revision.as_deref(), Some("rev-1"));

    // Judge: accepted while the stored revision is unchanged.
    let _ = run.prove(done(&second, "need_approval", &[]));
    assert_eq!(run.state(&request_id), RequestState::PendingApproval);

    // Judge: discarded after another revision is stored.
    let (grant, out) = run.approve_out(&request_id, DurationKind::OneRequest);
    assert!(jobs(&out).is_empty(), "a fresh permit before its observe");
    let out = observe_update(&mut run, &out, NAMED);
    let fresh = job(&out, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(fresh.facts.event, Some(observed_event(NAMED)));
    assert_eq!(fresh.fence.event_revision.as_deref(), Some(NAMED));
    store_observation(&mut run, &request_id, 2, "rev-2");
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    assert!(orders(&out).is_empty(), "a discarded proof was dispatched");
    assert!(jobs(&out).is_empty(), "a fresh permit before its observe");
    assert_eq!(run.state(&request_id), RequestState::ProvingFreshPermit);
    let out = observe_update(&mut run, &out, NAMED);
    let again = job(&out, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(again.facts.event, Some(observed_event(NAMED)));
    assert_eq!(again.fence.event_revision.as_deref(), Some(NAMED));

    // The handoff: the authorization of the re-proof holds while the stored revision is
    // unchanged.
    let now = run.now;
    let core = run.core();
    let _ = core.now_ms(now);
    core.proof_done(done(&again, "permit", &[&grant])).unwrap();
    let _ = core.take_outbox();
    assert_eq!(run.state(&request_id), RequestState::Queued);
    let authorization = run
        .core()
        .read(|r| r.latest_authorization_of(&request_id))
        .unwrap()
        .unwrap();
    assert_eq!(authorization.fence.event_revision.as_deref(), Some(NAMED));
    assert_eq!(handoff_at(&mut run, &request_id, now), None);

    // The handoff: voided `fence_changed` after another revision is stored.
    store_observation(&mut run, &request_id, 3, "rev-3");
    assert_eq!(
        handoff_at(&mut run, &request_id, now),
        Some(VoidReason::FenceChanged)
    );
    let out = run.tick();
    assert!(
        orders(&out).is_empty(),
        "a voided authorization was handed off"
    );
    assert_eq!(run.state(&request_id), RequestState::ProvingFreshPermit);
    let voided = run
        .core()
        .read(|r| r.latest_authorization_of(&request_id))
        .unwrap()
        .unwrap();
    assert_eq!(voided.state, AuthorizationState::Voided);
    assert!(jobs(&out).is_empty(), "a fresh permit before its observe");
    let out = observe_update(&mut run, &out, NAMED);
    let last = job(&out, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(last.fence.event_revision.as_deref(), Some(NAMED));

    // The step path: the authorization of the last re-proof holds while the stored revision is
    // unchanged, and its order leaves.
    let out = run.prove(done(&last, "permit", &[&grant]));
    let sent = orders(&out);
    assert_eq!(sent.len(), 1, "a holding authorization was not handed off");
    assert_eq!(sent[0].request_id, request_id);
    assert_eq!(run.state(&request_id), RequestState::Dispatching);
    run.verify();
}

/// D.5 and R4-12: order ids come from one counter of the run, start at 1 and have no gap. A
/// handoff that voids its authorization sends no order and takes no id.
#[test]
fn order_ids_count_from_1_with_no_gap_across_a_voided_handoff() {
    let mut run = Run::new();
    run.setup();
    let first = run.pending();
    let (grant, fresh) = run.approve(&first, DurationKind::UntilRevoked);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    assert_eq!(orders(&out).len(), 1);
    assert_eq!(orders(&out)[0].order_id, 1);

    // A second request sits in `queued`, and a fence change voids its handoff.
    let second = run.pending();
    let (grant, fresh) = run.approve(&second, DurationKind::UntilRevoked);
    let now = run.now;
    let core = run.core();
    let _ = core.now_ms(now);
    core.pump().unwrap();
    core.proof_done(done(&fresh, "permit", &[&grant])).unwrap();
    assert!(orders(&core.take_outbox()).is_empty());
    assert_eq!(run.state(&second), RequestState::Queued);
    commit_now(&mut run, "owner.save_group", |tx| {
        super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch).map(|_| ())
    });
    let out = run.tick();
    assert!(orders(&out).is_empty());
    let again = job(&out, &second, ProofPurpose::FreshPermit);
    assert_eq!(
        run.core()
            .read(|r| r.latest_authorization_of(&second))
            .unwrap()
            .unwrap()
            .state,
        AuthorizationState::Voided
    );

    let out = run.prove(done(&again, "permit", &[&grant]));
    assert_eq!(orders(&out).len(), 1);
    assert_eq!(orders(&out)[0].request_id, second);
    assert_eq!(orders(&out)[0].order_id, 2);
    run.verify();
}

/// D.2, D.3, D.4 and R4-13, R4-14: the order carries the authorization consumed in the commit
/// that sent it as `OrderProof::Agent`, and the practice target of the request's calendar. The
/// core checks no account id (ED7): the request's account is not the practice account.
#[test]
fn the_order_carries_the_consumed_authorization_and_the_practice_target() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let head = run.ledger_head();
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    // Two commits: the authorization, then the handoff that consumes it and sends the order.
    assert_eq!(run.ledger_head(), head + 2);
    let order = orders(&out).remove(0);
    let stored = run
        .core()
        .read(|r| r.latest_authorization_of(&request_id))
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, AuthorizationState::Consumed);
    assert_eq!(order.proof, OrderProof::Agent(stored.authorization.clone()));
    assert_eq!(
        stored.authorization.consumed_at,
        Some(timestamp(i64::try_from(run.now).unwrap()))
    );
    assert_eq!(
        order.target,
        CalendarTarget {
            calendar: CalendarRef {
                account_id: id(ACCOUNT),
                calendar_id: id(CALENDAR),
            },
            provider_calendar_id: CALENDAR.to_owned(),
            time_zone: IanaZone::new("Etc/UTC").unwrap(),
            is_primary: true,
        }
    );
    run.verify();
}

/// What an outbox holds, comparable: its notices, the kinds of its jobs, its agent replies, the
/// connections it closes and its lines for stderr.
#[allow(clippy::type_complexity, reason = "a test's shape of an outbox")]
fn outbox_shape(
    out: &Outbox,
) -> (
    Vec<OwnerNotice>,
    Vec<&'static str>,
    Vec<AgentReply>,
    Vec<ConnectionId>,
    Vec<String>,
) {
    let jobs = out
        .jobs
        .iter()
        .map(|j| match j {
            Job::Prove(_) => "prove",
            Job::ProveSystem(_) => "prove_system",
            Job::Dispatch(_) => "dispatch",
            Job::Observe(_) => "observe",
            Job::Read(_) => "read",
            Job::Reconcile(_) => "reconcile",
            Job::List(_) => "list",
            Job::Connect(_) => "connect",
            Job::Supersede(_) => "supersede",
            Job::Forget(_) => "forget",
            Job::Unlink(_) => "unlink",
        })
        .collect();
    (
        out.notices.clone(),
        jobs,
        out.agent.clone(),
        out.close.clone(),
        out.stderr.clone(),
    )
}

/// The request's due time.
fn due_of(run: &mut Run, request_id: &Id) -> Option<i64> {
    run.core()
        .read(|r| r.request(request_id))
        .unwrap()
        .expect("the request")
        .due_at_ms
}

/// The outcomes of the request's attempts, in order.
fn attempt_outcomes(run: &mut Run, request_id: &Id) -> Vec<Option<AttemptOutcome>> {
    run.core()
        .read(|r| {
            let effect = r.effect_of(request_id)?.expect("the effect");
            r.attempts(&effect.effect_id)
        })
        .unwrap()
        .into_iter()
        .map(|a| a.attempt.outcome)
        .collect()
}

/// A confirmed `Applied` of the create `order` carries out: its reserved event at revision 1.
fn applied(order: &DispatchOrder) -> AttemptReport {
    let event_id = order
        .provider_event_id
        .as_deref()
        .expect("a create's reserved id");
    AttemptReport::Applied {
        event: Some(EventRef {
            event_id: ProviderRef::new(event_id).unwrap(),
            revision: ProviderRef::new("1").unwrap(),
        }),
        confirmed: true,
        notification: Notification::NotRequested,
        returned: None,
    }
}

/// o01. B.13, D.5 and R5-17 to R5-20: an order whose answer is withheld is ended by its
/// watchdog at `deadline_ms + ORDER_WATCHDOG_MARGIN_MS` and not one millisecond before, in one
/// commit; the late answer is then ignored and stores nothing. One part for a dispatch and one
/// for an observe; `tests/reconcile.rs` watches a reconcile.
#[test]
fn every_order_kind_is_watched_and_a_late_answer_is_ignored() {
    a_dispatch_is_watched();
    an_observe_is_watched();
}

/// The observe of o01: the commit of the system proof that sends it makes the request due at
/// the watchdog; there the observe ends as a transient failure in one `provider.observation`
/// row, the request stays in `validating`, due at the first retry, and the pump does not
/// repeat it. The late answer stores nothing; at the retry a new system proof starts.
fn an_observe_is_watched() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = propose_update(&mut run);
    let system = system_jobs(&out).remove(0);
    let out = run.prove_system(system_permit(&system));
    let order = observes(&out).remove(0);
    assert_eq!(order.deadline_ms, run.now + PROVIDER_CALL_MS);
    let watchdog = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    assert_eq!(
        due_of(&mut run, &request_id),
        Some(i64::try_from(watchdog).unwrap())
    );

    // One millisecond before the watchdog the order still waits.
    run.now = watchdog - 1;
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head, "the watchdog fired early");
    assert_eq!(run.state(&request_id), RequestState::Validating);

    // At the watchdog: one ledger row, and nothing more on the next tick.
    run.now = watchdog;
    let out = run.tick();
    assert!(out.jobs.is_empty(), "the watchdog sent a job");
    assert_eq!(run.ledger_head(), head + 1, "one watchdog writes one row");
    assert_eq!(run.state(&request_id), RequestState::Validating);
    let retry = i64::try_from(watchdog).unwrap() + RetryPolicy::PLAN.backoff_ms[0] as i64;
    assert_eq!(due_of(&mut run, &request_id), Some(retry));
    assert!(run.core().orders.is_empty(), "the watchdog kept the order");
    let _ = run.tick();
    assert_eq!(run.ledger_head(), head + 1, "the watchdog repeated");

    // The late answer is ignored and stores nothing.
    let out = run.observed(&order, found(NAMED));
    assert!(out.jobs.is_empty());
    assert!(out.notices.is_empty());
    assert_eq!(run.ledger_head(), head + 1, "a late answer was recorded");
    let observations = run.core().read(|r| r.observations_of(&request_id)).unwrap();
    assert!(observations.is_empty(), "a late answer was stored");

    // At the retry the observe starts again under a new system proof.
    run.now = u64::try_from(retry).unwrap();
    let out = run.tick();
    assert_eq!(system_jobs(&out).len(), 1);
    assert_eq!(run.state(&request_id), RequestState::Validating);
    run.verify();
}

/// The dispatch of o01: the sending commit makes the request due at the watchdog; there the
/// open attempt finishes `outcome_unknown` and the request moves to `outcome_unknown`, due for
/// its first read `RECONCILE_FIRST_READ_DELAY_MS` later, in one ledger row, and the pump does
/// not repeat it.
fn a_dispatch_is_watched() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = orders(&out).remove(0);
    assert_eq!(order.deadline_ms, run.now + PROVIDER_CALL_MS);
    let watchdog = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    assert_eq!(
        due_of(&mut run, &request_id),
        Some(i64::try_from(watchdog).unwrap())
    );

    // One millisecond before the watchdog the order still waits.
    run.now = watchdog - 1;
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head, "the watchdog fired early");
    assert_eq!(run.state(&request_id), RequestState::Dispatching);

    // At the watchdog: one ledger row, and nothing more on the next tick.
    run.now = watchdog;
    let out = run.tick();
    assert!(out.jobs.is_empty(), "the watchdog sent a job");
    assert_eq!(run.ledger_head(), head + 1, "one watchdog writes one row");
    assert_eq!(run.state(&request_id), RequestState::OutcomeUnknown);
    assert_eq!(
        due_of(&mut run, &request_id),
        Some(i64::try_from(watchdog).unwrap() + RECONCILE_FIRST_READ_DELAY_MS)
    );
    assert_eq!(
        attempt_outcomes(&mut run, &request_id),
        vec![Some(AttemptOutcome::OutcomeUnknown)]
    );
    assert!(run.core().orders.is_empty(), "the watchdog kept the order");
    let _ = run.tick();
    assert_eq!(run.ledger_head(), head + 1, "the watchdog repeated");

    // The late answer is ignored and stores nothing.
    let out = run.attempt(&order, applied(&order));
    assert!(out.jobs.is_empty());
    assert!(out.notices.is_empty());
    assert_eq!(run.ledger_head(), head + 1, "a late answer was recorded");
    assert_eq!(run.state(&request_id), RequestState::OutcomeUnknown);
    assert_eq!(
        attempt_outcomes(&mut run, &request_id),
        vec![Some(AttemptOutcome::OutcomeUnknown)]
    );
    run.verify();
}

/// D.5 and R5-19: a dispatch answer is matched by its order id. An answer whose order id is not
/// in flight changes nothing a `Tick` at the same time does not; the order's own answer then
/// still finishes its attempt, and the same answer again is ignored.
#[test]
fn an_answer_is_matched_by_its_order_id() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = orders(&out).remove(0);

    // The same answer under another order id: its request, effect and attempt are the open ones.
    let head = run.ledger_head();
    let tick = run.tick();
    assert_eq!(run.ledger_head(), head);
    let stray = DispatchOrder {
        order_id: order.order_id + 1,
        ..order.clone()
    };
    let out = run.attempt(&stray, applied(&stray));
    assert_eq!(outbox_shape(&out), outbox_shape(&tick));
    assert_eq!(
        run.ledger_head(),
        head,
        "an answer of no order was recorded"
    );
    assert_eq!(run.state(&request_id), RequestState::Dispatching);
    assert_eq!(attempt_outcomes(&mut run, &request_id), vec![None]);

    // The order's own answer.
    let _ = run.attempt(&order, applied(&order));
    assert_eq!(run.ledger_head(), head + 1);
    assert_eq!(run.state(&request_id), RequestState::Reconciled);
    assert_eq!(
        attempt_outcomes(&mut run, &request_id),
        vec![Some(AttemptOutcome::Applied)]
    );

    // It left the orders in flight: the same answer again is ignored.
    let _ = run.attempt(&order, applied(&order));
    assert_eq!(
        run.ledger_head(),
        head + 1,
        "an answered order was matched again"
    );
    run.verify();
}

/// R5-20, R5-59: a `dispatching` request that falls due with no order in flight (here, the
/// orders of this run were forgotten) is ended as the watchdog ends it, in one
/// `request.attempt` commit, due for its first read.
#[test]
fn a_due_dispatch_with_no_order_in_flight_ends_outcome_unknown() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = orders(&out).remove(0);
    run.core().orders.clear();
    run.now = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head + 1);
    assert_eq!(run.state(&request_id), RequestState::OutcomeUnknown);
    assert_eq!(
        due_of(&mut run, &request_id),
        Some(i64::try_from(run.now).unwrap() + RECONCILE_FIRST_READ_DELAY_MS)
    );
    assert_eq!(
        attempt_outcomes(&mut run, &request_id),
        vec![Some(AttemptOutcome::OutcomeUnknown)]
    );
    let _ = run.attempt(&order, applied(&order));
    assert_eq!(
        run.ledger_head(),
        head + 1,
        "an answer of no order was recorded"
    );
    run.verify();
}

/// R5-20: a `dispatching` request that falls due before its order is overdue is made due again
/// at the order's watchdog, in one `request.advance` row; the order stays in flight and its
/// answer still finishes the attempt.
#[test]
fn an_early_due_dispatch_is_rescheduled_to_its_watchdog() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = orders(&out).remove(0);
    let watchdog = i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).unwrap();
    let reproofs = run
        .core()
        .read(|r| r.request(&request_id))
        .unwrap()
        .expect("the request")
        .reproofs;
    let early = i64::try_from(run.now).unwrap();
    commit_as(
        &mut run,
        "request.advance",
        Actor::broker(),
        Some(&request_id),
        |tx| {
            tx.apply(Mutation::RequestScheduled {
                request_id: request_id.clone(),
                due_at_ms: Some(early),
                reproofs,
            })
        },
    );
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head + 1, "one reschedule writes one row");
    assert_eq!(due_of(&mut run, &request_id), Some(watchdog));
    assert_eq!(run.state(&request_id), RequestState::Dispatching);
    assert_eq!(
        run.core().orders.len(),
        1,
        "the reschedule dropped the order"
    );
    let _ = run.tick();
    assert_eq!(run.ledger_head(), head + 1, "the reschedule repeated");

    let _ = run.attempt(&order, applied(&order));
    assert_eq!(run.state(&request_id), RequestState::Reconciled);
    assert_eq!(
        attempt_outcomes(&mut run, &request_id),
        vec![Some(AttemptOutcome::Applied)]
    );
    run.verify();
}

/// R5-17: quit forgets the orders in flight; no answer is matched after it.
#[test]
fn quit_forgets_the_orders_in_flight() {
    let mut run = Run::new();
    run.setup();
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    assert_eq!(orders(&out).len(), 1);
    assert_eq!(run.core().orders.len(), 1);
    run.core().quit().unwrap();
    assert!(run.core().orders.is_empty());
    assert_eq!(run.state(&request_id), RequestState::Dispatching);
    run.verify();
}

/// R5-46: quit forgets every in-memory map of the run's work: the system jobs in flight, the
/// system re-proof counts, the observe tries and the orders. A system proof's result and an
/// observe answer that arrive after it change nothing.
#[test]
fn quit_forgets_the_system_jobs_the_observes_and_their_tries() {
    let mut run = Run::new();
    run.setup();
    // A system job in flight, started again after a changed fence.
    let (proving, out) = propose_update(&mut run);
    let first = system_jobs(&out).remove(0);
    commit_now(&mut run, "owner.revoke_grant", |tx| {
        super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch).map(|_| ())
    });
    let out = run.prove_system(system_permit(&first));
    let system = system_jobs(&out).remove(0);
    // An observe in flight, with its tries.
    let (observing, out) = propose_update(&mut run);
    let permitted = run.prove_system(system_permit(&system_jobs(&out).remove(0)));
    let order = observes(&permitted).remove(0);
    {
        let core = run.core();
        assert!(!core.system_in_flight.is_empty() && !core.system_reproofs.is_empty());
        assert!(!core.observe_tries.is_empty() && !core.orders.is_empty());
    }
    run.core().quit().unwrap();
    let core = run.core();
    assert!(core.in_flight.is_empty() && core.system_in_flight.is_empty());
    assert!(core.system_reproofs.is_empty() && core.observe_tries.is_empty());
    assert!(core.orders.is_empty());

    let head = run.ledger_head();
    run.core()
        .system_proof_done(system_permit(&system))
        .unwrap();
    let answer = ObserveDone {
        order_id: order.order_id,
        answer: found(NAMED),
        finished_at_ms: run.now,
        account_signal: None,
    };
    run.core().observed(answer).unwrap();
    assert_eq!(run.ledger_head(), head, "an answer after quit was stored");
    assert_eq!(run.state(&proving), RequestState::Validating);
    assert_eq!(run.state(&observing), RequestState::Validating);
    assert!(run.core().take_outbox().jobs.is_empty());
    run.verify();
}

/// R5-26, R5-46: an observe's tries are dropped when its need ends. After a failed try, the
/// next system proof is permitted after a pause changed the fence: the gate then proves at once
/// (the agent is paused), the request leaves `validating`, and its tries are gone.
#[test]
fn the_tries_of_an_observe_end_when_a_changed_fence_proves_at_once() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = propose_update(&mut run);
    let permitted = run.prove_system(system_permit(&system_jobs(&out).remove(0)));
    let order = observes(&permitted).remove(0);
    let _ = run.observed(&order, transient());
    assert_eq!(run.core().observe_tries[&request_id].failed, 1);
    run.now += 2_000;
    let out = run.tick();
    let system = system_jobs(&out).remove(0);
    commit_now(&mut run, "owner.pause_agent", |tx| {
        let _ = super::epochs::raise(tx, fabric_storage::Counter::PauseEpoch)?;
        let mut agent = tx.read().agent(&id(AGENT))?.expect("the agent");
        agent.paused = true;
        agent.revision += 1;
        tx.apply(Mutation::AgentPut { agent })
    });
    let out = run.prove_system(system_permit(&system));
    assert!(system_jobs(&out).is_empty() && observes(&out).is_empty());
    let _ = job(&out, &request_id, ProofPurpose::Classification);
    assert_eq!(run.state(&request_id), RequestState::ProvingClassification);
    assert!(!run.core().observe_tries.contains_key(&request_id));
    run.verify();
}

/// B.13 and R5-18: the boundary of the order watchdog: an order is overdue from its deadline
/// plus the margin on, and never before.
#[test]
fn an_order_is_overdue_from_its_deadline_plus_the_margin() {
    use super::pipeline::order_overdue;
    assert!(!order_overdue(1_000, 1_000));
    assert!(!order_overdue(1_000, 1_000 + ORDER_WATCHDOG_MARGIN_MS - 1));
    assert!(order_overdue(1_000, 1_000 + ORDER_WATCHDOG_MARGIN_MS));
    assert!(order_overdue(1_000, u64::MAX));
    assert!(!order_overdue(u64::MAX, u64::MAX - 1));
}

/// Makes `request_id` due now, in one commit with no pump around it.
fn due_now(run: &mut Run, request_id: &Id) {
    let reproofs = run
        .core()
        .read(|r| r.request(request_id))
        .unwrap()
        .expect("the request")
        .reproofs;
    let early = i64::try_from(run.now).unwrap();
    commit_as(
        run,
        "request.advance",
        Actor::broker(),
        Some(request_id),
        |tx| {
            tx.apply(Mutation::RequestScheduled {
                request_id: request_id.clone(),
                due_at_ms: Some(early),
                reproofs,
            })
        },
    );
}

/// R5-30: a `validating` request that falls due while its system proof or its observe runs is
/// not validated or proved again: it is made due again at the system proof's deadline plus 1,
/// then at the observe's watchdog, in one `request.advance` row each, and the job and the order
/// stay in flight.
#[test]
fn a_request_due_while_its_system_proof_or_observe_runs_waits_for_it() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = propose_update(&mut run);
    let system = system_jobs(&out).remove(0);
    let deadline = i64::try_from(system.deadline_ms).unwrap();
    assert_eq!(due_of(&mut run, &request_id), Some(deadline + 1));

    due_now(&mut run, &request_id);
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty(), "a second job started");
    assert_eq!(run.ledger_head(), head + 1, "one reschedule writes one row");
    assert_eq!(due_of(&mut run, &request_id), Some(deadline + 1));
    assert_eq!(run.core().system_in_flight.len(), 1);

    let out = run.prove_system(system_permit(&system));
    let order = observes(&out).remove(0);
    let watchdog = i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).unwrap();
    due_now(&mut run, &request_id);
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty(), "a job started while the observe runs");
    assert_eq!(run.ledger_head(), head + 1, "one reschedule writes one row");
    assert_eq!(due_of(&mut run, &request_id), Some(watchdog));
    assert_eq!(
        run.core().orders.len(),
        1,
        "the reschedule dropped the order"
    );

    let out = run.observed(&order, found(NAMED));
    let _ = job(&out, &request_id, ProofPurpose::Classification);
    assert_eq!(run.state(&request_id), RequestState::ProvingClassification);
    run.verify();
}

/// R5-14, R5-36: a system proof with no result is ended by its watchdog after its deadline, not
/// at it, in one `system.proof` row: the request passes its argument checks and ends `undecided`
/// with the cause an agent proof's watchdog gives, `deadline_passed`. The late result is then
/// ignored.
#[test]
fn a_system_proof_past_its_deadline_ends_deadline_passed() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = propose_update(&mut run);
    let system = system_jobs(&out).remove(0);
    run.now = system.deadline_ms;
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty());
    assert_eq!(
        run.ledger_head(),
        head,
        "the watchdog fired at the deadline"
    );
    run.now = system.deadline_ms + 1;
    let out = run.tick();
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head + 1, "one watchdog writes one row");
    assert_eq!(run.state(&request_id), RequestState::Undecided);
    let cause = run
        .core()
        .read(|r| r.undecided_cause_of(&request_id))
        .unwrap();
    assert_eq!(cause, Some(UndecidedCause::DeadlinePassed));
    assert!(run.core().system_in_flight.is_empty());

    let out = run.prove_system(system_permit(&system));
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head + 1, "a late result was recorded");
    let proofs = run
        .core()
        .read(|r| r.system_proofs_of(&request_id, 10))
        .unwrap();
    assert!(proofs.is_empty());
    run.verify();
}

/// D.6.3, R5-26: the retries of an observe count in memory per need: a transient failure is
/// observed again at 2, 4 and 8 s, each under a new system proof, and the fourth ends the
/// request `terminal_failure` `retry_budget_exhausted` with its fixed explanation. Nothing is
/// stored for a failed observe.
#[test]
fn a_transient_observe_is_observed_again_until_the_retries_are_spent() {
    let mut run = Run::new();
    run.setup();
    let (request_id, mut out) = propose_update(&mut run);
    for (n, wait) in [2_000_u64, 4_000, 8_000, 0].into_iter().enumerate() {
        let system = system_jobs(&out).remove(0);
        let permitted = run.prove_system(system_permit(&system));
        let order = observes(&permitted).remove(0);
        let _ = run.observed(
            &order,
            ObserveAnswer::Failed(ReadFailure::Transient {
                retry_after_ms: None,
            }),
        );
        if wait == 0 {
            break;
        }
        assert_eq!(run.state(&request_id), RequestState::Validating, "try {n}");
        assert_eq!(
            due_of(&mut run, &request_id),
            Some(i64::try_from(run.now + wait).unwrap())
        );
        assert_eq!(run.core().observe_tries[&request_id].failed, n as u32 + 1);
        run.now += wait;
        out = run.tick();
    }
    let record = run
        .core()
        .read(|r| r.request(&request_id))
        .unwrap()
        .expect("the request");
    let LifecycleStatus::TerminalFailure { failure } = record.row.request.status else {
        panic!("not a terminal failure");
    };
    assert_eq!(
        failure.code,
        fabric_desktop_contracts::common::FailureCode::RetryBudgetExhausted
    );
    assert_eq!(
        failure.explanation.as_str(),
        "The calendar could not be read to look at the event. Nothing was changed."
    );
    assert!(!run.core().observe_tries.contains_key(&request_id));
    let observations = run.core().read(|r| r.observations_of(&request_id)).unwrap();
    assert!(observations.is_empty());
    run.verify();
}

/// D.6.3, R5-13 (2): a retry of a failed observe goes through the gate alone. When, after the
/// first try, the account was disconnected, or the account stays connected and the calendar is
/// no longer selected, no system proof and no observe start, the classification starts at once
/// with no event, and the observe tries are dropped; the argument checks are not run again.
#[test]
fn a_retry_after_a_disconnect_starts_the_classification_at_once() {
    for (state, selected) in [("disconnected", true), ("connected", false)] {
        let mut run = Run::new();
        run.setup();
        let (request_id, out) = propose_update(&mut run);
        let system = system_jobs(&out).remove(0);
        let permitted = run.prove_system(system_permit(&system));
        let order = observes(&permitted).remove(0);
        let _ = run.observed(
            &order,
            ObserveAnswer::Failed(ReadFailure::Transient {
                retry_after_ms: None,
            }),
        );
        assert_eq!(run.state(&request_id), RequestState::Validating);
        assert!(run.core().observe_tries.contains_key(&request_id));
        let mut changed = account(ACCOUNT, state, &[(CALENDAR, selected)]);
        changed.revision = fabric_desktop_contracts::scalar::PositiveCount::new(2).unwrap();
        commit_now(&mut run, "owner.disconnect_google", |tx| {
            let _ = super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch)?;
            tx.apply(Mutation::AccountPut { account: changed })
        });
        run.now += 2_000;
        let out = run.tick();
        assert!(
            system_jobs(&out).is_empty() && observes(&out).is_empty(),
            "{state} {selected}"
        );
        let jobs: Vec<ProofJob> = out
            .jobs
            .iter()
            .filter_map(|j| match j {
                Job::Prove(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(jobs.len(), 1, "{state} {selected}");
        assert_eq!(jobs[0].purpose, ProofPurpose::Classification);
        assert_eq!(jobs[0].facts.event, None);
        assert_eq!(run.state(&request_id), RequestState::ProvingClassification);
        assert!(!run.core().observe_tries.contains_key(&request_id));
        run.verify();
    }
}

/// D.6.1 and D.6.3: a fresh-permit proof discarded because a second observation stored another
/// revision of the event observes the event again; found at that other revision, the request
/// ends `stale` by `ObservedStale` and nothing is dispatched.
#[test]
fn a_fresh_permit_discarded_after_another_revision_is_stored_ends_stale() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = propose_update(&mut run);
    let out = observe_update(&mut run, &out, NAMED);
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let _ = run.prove(done(&classification, "need_approval", &[]));
    let (grant, out) = run.approve_out(&request_id, DurationKind::OneRequest);
    let out = observe_update(&mut run, &out, NAMED);
    let fresh = job(&out, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(fresh.fence.event_revision.as_deref(), Some(NAMED));

    store_observation(&mut run, &request_id, 1, "rev-1");
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    assert!(orders(&out).is_empty() && jobs(&out).is_empty());
    assert_eq!(run.state(&request_id), RequestState::ProvingFreshPermit);
    let out = observe_update(&mut run, &out, "rev-1");
    assert!(orders(&out).is_empty() && jobs(&out).is_empty());
    assert_eq!(run.state(&request_id), RequestState::Stale);
    assert!(!run.core().observe_tries.contains_key(&request_id));
    let observations = run.core().read(|r| r.observations_of(&request_id)).unwrap();
    assert_eq!(observations.len(), 4);
    assert_eq!(observations[3].revision.as_deref(), Some("rev-1"));
    run.verify();
}

/// The answer of a provider whose read failed for a while.
fn transient() -> ObserveAnswer {
    ObserveAnswer::Failed(ReadFailure::Transient {
        retry_after_ms: None,
    })
}

/// D.6.3, R5-26: the fresh permit's observe need starts afresh at the approval. Failures counted
/// before it do not count: the first three failures are retried and the fourth ends the request
/// `undecided` with the cause `observation_failed`.
#[test]
fn the_tries_of_a_fresh_permit_start_afresh_at_the_approval() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = propose_update(&mut run);
    let out = observe_update(&mut run, &out, NAMED);
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let _ = run.prove(done(&classification, "need_approval", &[]));
    let now = i64::try_from(run.now).unwrap();
    run.core().observe_tries.insert(
        request_id.clone(),
        ObserveTries {
            failed: 2,
            first_ms: now,
        },
    );
    let (_, mut out) = run.approve_out(&request_id, DurationKind::OneRequest);
    assert!(!run.core().observe_tries.contains_key(&request_id));
    for (n, wait) in [2_000_u64, 4_000, 8_000, 0].into_iter().enumerate() {
        let system = system_jobs(&out).remove(0);
        let permitted = run.prove_system(system_permit(&system));
        let order = observes(&permitted).remove(0);
        let _ = run.observed(&order, transient());
        if wait == 0 {
            break;
        }
        assert_eq!(
            run.state(&request_id),
            RequestState::ProvingFreshPermit,
            "try {n}"
        );
        assert_eq!(run.core().observe_tries[&request_id].failed, n as u32 + 1);
        run.now += wait;
        out = run.tick();
    }
    assert_eq!(run.state(&request_id), RequestState::Undecided);
    let cause = run
        .core()
        .read(|r| r.undecided_cause_of(&request_id))
        .unwrap();
    assert_eq!(cause, Some(UndecidedCause::ObservationFailed));
    assert!(!run.core().observe_tries.contains_key(&request_id));
    run.verify();
}

/// D.6.3, R5-26: a fresh permit proved again after a `Discard` starts its observe need afresh:
/// its first failure counts one.
#[test]
fn the_tries_of_a_fresh_permit_start_afresh_at_a_discard() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = propose_update(&mut run);
    let out = observe_update(&mut run, &out, NAMED);
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let _ = run.prove(done(&classification, "need_approval", &[]));
    let (grant, out) = run.approve_out(&request_id, DurationKind::OneRequest);
    let out = observe_update(&mut run, &out, NAMED);
    let fresh = job(&out, &request_id, ProofPurpose::FreshPermit);

    store_observation(&mut run, &request_id, 1, "rev-1");
    let now = i64::try_from(run.now).unwrap();
    run.core().observe_tries.insert(
        request_id.clone(),
        ObserveTries {
            failed: 2,
            first_ms: now,
        },
    );
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    assert!(!run.core().observe_tries.contains_key(&request_id));
    let system = system_jobs(&out).remove(0);
    let permitted = run.prove_system(system_permit(&system));
    let order = observes(&permitted).remove(0);
    let _ = run.observed(&order, transient());
    assert_eq!(run.state(&request_id), RequestState::ProvingFreshPermit);
    assert_eq!(run.core().observe_tries[&request_id].failed, 1);
    run.verify();
}

/// D.6.3, R5-26: the fresh permit's observe need starts afresh when the handoff of a queued
/// update finds its authorization voided (the agent paused) or missing (no issued one): failures
/// counted before do not count.
#[test]
fn the_tries_of_a_fresh_permit_start_afresh_at_a_void_or_missing_handoff() {
    for missing in [false, true] {
        let mut run = Run::new();
        run.setup();
        let (request_id, out) = propose_update(&mut run);
        let out = observe_update(&mut run, &out, NAMED);
        let classification = job(&out, &request_id, ProofPurpose::Classification);
        let _ = run.prove(done(&classification, "need_approval", &[]));
        let (grant, out) = run.approve_out(&request_id, DurationKind::OneRequest);
        let out = observe_update(&mut run, &out, NAMED);
        let fresh = job(&out, &request_id, ProofPurpose::FreshPermit);
        let _ = run.core().proof_done(done(&fresh, "permit", &[&grant]));
        let _ = run.core().take_outbox();
        assert_eq!(run.state(&request_id), RequestState::Queued);
        if missing {
            let authorization = run
                .core()
                .read(|r| r.latest_authorization_of(&request_id))
                .unwrap()
                .expect("an authorization");
            let at_ms = i64::try_from(run.now).unwrap();
            commit_as(
                &mut run,
                "request.advance",
                Actor::broker(),
                Some(&request_id),
                |tx| {
                    tx.apply(Mutation::AuthorizationVoided {
                        authorization_id: authorization.authorization.authorization_id,
                        at_ms,
                        reason: VoidReason::AgentPaused,
                    })
                },
            );
        } else {
            commit_now(&mut run, "owner.pause_agent", |tx| {
                let mut agent = tx.read().agent(&id(AGENT))?.expect("the agent");
                agent.paused = true;
                agent.revision += 1;
                tx.apply(Mutation::AgentPut { agent })
            });
        }
        let now = i64::try_from(run.now).unwrap();
        run.core().observe_tries.insert(
            request_id.clone(),
            ObserveTries {
                failed: 2,
                first_ms: now,
            },
        );
        let out = run.tick();
        assert!(orders(&out).is_empty(), "missing {missing}");
        assert_eq!(run.state(&request_id), RequestState::ProvingFreshPermit);
        assert!(
            !run.core().observe_tries.contains_key(&request_id),
            "missing {missing}"
        );
        if missing {
            // The fresh permit observes its event again, as a new need.
            let system = system_jobs(&out).remove(0);
            let permitted = run.prove_system(system_permit(&system));
            let order = observes(&permitted).remove(0);
            let _ = run.observed(&order, transient());
            assert_eq!(run.core().observe_tries[&request_id].failed, 1);
        } else {
            // The paused agent's fresh permit is proved at once, with no observe.
            assert!(system_jobs(&out).is_empty());
            let _ = job(&out, &request_id, ProofPurpose::FreshPermit);
        }
        run.verify();
    }
}

/// The reconcile orders in `out`.
fn reconciles(out: &Outbox) -> Vec<crate::ports::ReconcileOrder> {
    out.jobs
        .iter()
        .filter_map(|j| match j {
            Job::Reconcile(o) => Some(o.clone()),
            _ => None,
        })
        .collect()
}

/// A change approved until revoked, handed off and answered with no answer: its request, due
/// for its first read.
fn lost_answer(run: &mut Run) -> Id {
    let request_id = run.pending();
    let (grant, fresh) = run.approve(&request_id, DurationKind::UntilRevoked);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = orders(&out).remove(0);
    let _ = run.attempt(&order, AttemptReport::NoAnswer);
    assert_eq!(run.state(&request_id), RequestState::OutcomeUnknown);
    request_id
}

/// R5-62: a `reconciling` request that falls due while its reconcile's system proof or its
/// reconcile order runs starts no second proof and no second order: it is made due again at the
/// system proof's deadline plus 1, then at the order's watchdog, in one `request.advance` row
/// each, and the job and the order stay in flight.
#[test]
fn a_reconciling_request_due_while_its_system_proof_or_order_runs_waits_for_it() {
    let mut run = Run::new();
    run.setup();
    let request_id = lost_answer(&mut run);
    run.now += u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).unwrap();
    let out = run.tick();
    let system = system_jobs(&out).remove(0);
    assert_eq!(run.state(&request_id), RequestState::Reconciling);
    let deadline = i64::try_from(system.deadline_ms).unwrap();

    due_now(&mut run, &request_id);
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty(), "a second system proof started");
    assert_eq!(run.ledger_head(), head + 1, "one reschedule writes one row");
    assert_eq!(due_of(&mut run, &request_id), Some(deadline + 1));
    assert_eq!(run.core().system_in_flight.len(), 1);

    let out = run.prove_system(system_permit(&system));
    let order = reconciles(&out).remove(0);
    let watchdog = i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).unwrap();
    due_now(&mut run, &request_id);
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty(), "a job started while the order runs");
    assert_eq!(run.ledger_head(), head + 1, "one reschedule writes one row");
    assert_eq!(due_of(&mut run, &request_id), Some(watchdog));
    assert_eq!(
        run.core().orders.len(),
        1,
        "the reschedule dropped the order"
    );
    assert!(run.core().system_in_flight.is_empty());
    assert_eq!(run.state(&request_id), RequestState::Reconciling);
    run.verify();
}

/// D.7.4 and R5-64: the due time of the next read after a failed read is `retry_due` of the
/// plan with the count of the earlier failed reads plus 1, from the time of the first, and the
/// provider's hint when it is longer than the plan's wait; `None` once the budget is spent.
#[test]
fn the_next_read_after_a_failed_read_follows_the_plan_and_the_providers_hint() {
    use super::core::FailedReads;
    let mut run = Run::new();
    let request_id = id("request-1");
    let now = i64::try_from(run.now).unwrap();
    let core = run.core();
    core.now = now;
    assert_eq!(core.next_read(&request_id, None).1, Some(now + 2_000));
    assert_eq!(
        core.next_read(&request_id, Some(9_000)).1,
        Some(now + 9_000)
    );
    core.failed_reads.insert(
        request_id.clone(),
        FailedReads {
            failed: 2,
            first_ms: now - 6_000,
        },
    );
    assert_eq!(core.next_read(&request_id, None).1, Some(now + 8_000));
    core.failed_reads.insert(
        request_id.clone(),
        FailedReads {
            failed: 3,
            first_ms: now - 14_000,
        },
    );
    assert_eq!(core.next_read(&request_id, None).1, None);
    core.failed_reads.insert(
        request_id.clone(),
        FailedReads {
            failed: 1,
            first_ms: now - 119_000,
        },
    );
    assert_eq!(core.next_read(&request_id, None).1, None);
}

/// R5-64: quit forgets the failed reads of the run and the re-proof counts of their reads.
#[test]
fn quit_forgets_the_failed_reads() {
    let mut run = Run::new();
    run.setup();
    let request_id = lost_answer(&mut run);
    run.now += u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).unwrap();
    let out = run.tick();
    let system = system_jobs(&out).remove(0);
    let _ = run.prove_system(SystemProofDone {
        proof_id: None,
        outcome: fabric_desktop_contracts::owner::ProofOutcome::Undecided,
        action_digest: None,
        ..system_permit(&system)
    });
    assert_eq!(run.core().failed_reads[&request_id].failed, 1);
    run.core().quit().unwrap();
    assert!(run.core().failed_reads.is_empty());
    run.verify();
}

/// D.8.3 step 3 and R5-69: `disconnect_google`, run through the owner's path, ends the work in
/// memory of every change it moves: the reconcile order of one, the reconcile system proof and
/// the failed reads of another, and nothing of the change it moves from `outcome_unknown`
/// stays. The observe order of a change it does not move, and that change's observe tries,
/// stay.
#[test]
fn a_disconnect_ends_the_work_in_memory_of_the_changes_it_moves() {
    let mut run = Run::new();
    run.setup();
    let proving = lost_answer(&mut run);
    let ordered = lost_answer(&mut run);
    run.now += u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).unwrap();
    let out = run.tick();
    let systems = system_jobs(&out);
    assert_eq!(systems.len(), 2);
    let job_of = |request_id: &Id| {
        systems
            .iter()
            .find(|j| j.serves.as_ref() == Some(request_id))
            .cloned()
            .unwrap()
    };
    let out = run.prove_system(system_permit(&job_of(&ordered)));
    assert_eq!(reconciles(&out).len(), 1);
    let _ = run.prove_system(SystemProofDone {
        proof_id: None,
        outcome: fabric_desktop_contracts::owner::ProofOutcome::Undecided,
        action_digest: None,
        ..system_permit(&job_of(&proving))
    });
    assert_eq!(run.core().failed_reads[&proving].failed, 1);
    run.now += 2_000;
    let out = run.tick();
    assert_eq!(
        system_jobs(&out).len(),
        1,
        "the next read of the failed one"
    );
    let unknown = lost_answer(&mut run);
    let (observing, out) = propose_update(&mut run);
    let permitted = run.prove_system(system_permit(&system_jobs(&out).remove(0)));
    assert_eq!(observes(&permitted).len(), 1);
    let serves = |core: &mut Core, request_id: &Id| {
        core.orders.values().any(|o| &o.request_id == request_id)
            || core
                .system_in_flight
                .values()
                .any(|j| j.serves.as_ref() == Some(request_id))
    };
    assert!(serves(run.core(), &proving) && serves(run.core(), &ordered));

    let line = serde_json::to_vec(&json!({"protocol": "fabric-desktop/1", "id": "command-9",
        "method": "disconnect_google",
        "params": {"account_id": ACCOUNT, "expected_revision": 1,
                   "revoke_provider_token": false}}))
    .unwrap();
    let Ok(Frame::OwnerRequest(request)) =
        fabric_desktop_contracts::decode(Entry::OwnerRequest, &line)
    else {
        panic!("not an owner request");
    };
    let _ = run.step(|core| {
        let _ = crate::owner::dedup::command(core, &request).unwrap();
    });

    for request_id in [&proving, &ordered, &unknown] {
        assert_eq!(
            run.state(request_id),
            RequestState::NeedsOwnerResolution,
            "{request_id}"
        );
        let core = run.core();
        assert!(!serves(core, request_id), "{request_id}");
        assert!(!core.failed_reads.contains_key(request_id), "{request_id}");
        assert!(!core.observe_tries.contains_key(request_id), "{request_id}");
        assert!(
            !core.system_reproofs.keys().any(|(id, _)| id == request_id),
            "{request_id}"
        );
    }
    let core = run.core();
    assert_eq!(core.orders.len(), 1);
    assert!(core.orders.values().all(|o| o.request_id == observing));
    assert!(core.system_in_flight.is_empty());
    assert!(core.observe_tries.contains_key(&observing));
    assert_eq!(run.state(&observing), RequestState::Validating);
    run.verify();
}

/// How a read fails in a test: its system proof does not permit, its order passes its
/// watchdog, or the provider answers with a passing failure.
#[derive(Clone, Copy, Debug)]
enum ReadFailureWay {
    Proof,
    Watchdog,
    Answer,
}

/// D.7.4 second bullet and R5-65: a failed read whose commit finds the effect's account not
/// connected is not counted. On a disconnected account the change goes on to
/// `needs_owner_resolution` with the cause `account_disconnected`, by one move from
/// `reconciling`; on an account in another state it waits in `reconciling` with no due time and
/// no cause. Either way no failed read is kept in memory. The account is changed by a hand
/// commit of the broker that is no owner command, so the request is still reading when its read
/// fails.
#[test]
fn a_failed_read_on_an_account_that_is_not_connected_is_not_counted() {
    use fabric_storage::ResolutionCause;
    for state in ["disconnected", "reauthentication_required"] {
        for way in [
            ReadFailureWay::Proof,
            ReadFailureWay::Watchdog,
            ReadFailureWay::Answer,
        ] {
            let mut run = Run::new();
            run.setup();
            let request_id = lost_answer(&mut run);
            run.now += u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).unwrap();
            let out = run.tick();
            let system = system_jobs(&out).remove(0);
            let order = match way {
                ReadFailureWay::Proof => None,
                ReadFailureWay::Watchdog | ReadFailureWay::Answer => {
                    let out = run.prove_system(system_permit(&system));
                    Some(reconciles(&out).remove(0))
                }
            };
            let mut changed = account(ACCOUNT, state, &[(CALENDAR, true)]);
            changed.revision = fabric_desktop_contracts::scalar::PositiveCount::new(2).unwrap();
            commit_as(&mut run, "broker.seed", Actor::broker(), None, |tx| {
                let _ = super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch)?;
                tx.apply(Mutation::AccountPut { account: changed })
            });
            assert_eq!(run.state(&request_id), RequestState::Reconciling);

            let head = run.ledger_head();
            let out = match (way, order) {
                (ReadFailureWay::Proof, _) => run.prove_system(SystemProofDone {
                    proof_id: None,
                    outcome: fabric_desktop_contracts::owner::ProofOutcome::Undecided,
                    action_digest: None,
                    ..system_permit(&system)
                }),
                (ReadFailureWay::Watchdog, Some(order)) => {
                    run.now = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
                    run.tick()
                }
                (ReadFailureWay::Answer, Some(order)) => {
                    let done = crate::ports::ReconcileDone {
                        order_id: order.order_id,
                        read_back: crate::ports::ReadBack::Failed(ReadFailure::Transient {
                            retry_after_ms: None,
                        }),
                        finished_at_ms: run.now,
                        account_signal: None,
                    };
                    run.step(|core| core.reconciled(done, None).unwrap())
                }
                _ => unreachable!("an order was sent"),
            };
            assert!(out.jobs.is_empty(), "{state} {way:?}");
            assert_eq!(run.ledger_head(), head + 1, "{state} {way:?}");
            let cause = run
                .core()
                .read(|r| r.resolution_cause(&request_id))
                .unwrap();
            if state == "disconnected" {
                assert_eq!(
                    run.state(&request_id),
                    RequestState::NeedsOwnerResolution,
                    "{way:?}"
                );
                assert_eq!(cause, Some(ResolutionCause::AccountDisconnected), "{way:?}");
            } else {
                assert_eq!(run.state(&request_id), RequestState::Reconciling, "{way:?}");
                assert_eq!(cause, None, "{way:?}");
            }
            assert_eq!(due_of(&mut run, &request_id), None, "{state} {way:?}");
            assert!(
                !run.core().failed_reads.contains_key(&request_id),
                "{state} {way:?}"
            );
            run.verify();
        }
    }
}

/// R5-85: a read-back that succeeds is recorded and judged whatever the account's state at its
/// commit. After the same hand commit as above, a create found as approved is recorded as a
/// reconcile row and settles `reconciled`, on a disconnected account and on one in another
/// state.
#[test]
fn a_read_back_on_an_account_that_is_not_connected_is_recorded_and_judged() {
    use fabric_storage::ObservationPurpose;
    for state in ["disconnected", "reauthentication_required"] {
        let mut run = Run::new();
        run.setup();
        let request_id = lost_answer(&mut run);
        run.now += u64::try_from(RECONCILE_FIRST_READ_DELAY_MS).unwrap();
        let out = run.tick();
        let system = system_jobs(&out).remove(0);
        let out = run.prove_system(system_permit(&system));
        let order = reconciles(&out).remove(0);
        let mut changed = account(ACCOUNT, state, &[(CALENDAR, true)]);
        changed.revision = fabric_desktop_contracts::scalar::PositiveCount::new(2).unwrap();
        commit_as(&mut run, "broker.seed", Actor::broker(), None, |tx| {
            let _ = super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch)?;
            tx.apply(Mutation::AccountPut { account: changed })
        });
        assert_eq!(run.state(&request_id), RequestState::Reconciling);

        let head = run.ledger_head();
        let done = crate::ports::ReconcileDone {
            order_id: order.order_id,
            read_back: crate::ports::ReadBack::Found {
                revision: "1".to_owned(),
                matches_approved: true,
                evidence: br#"{"a":1}"#.to_vec(),
            },
            finished_at_ms: run.now,
            account_signal: None,
        };
        let out = run.step(|core| core.reconciled(done, None).unwrap());
        assert!(out.jobs.is_empty(), "{state}");
        assert_eq!(run.ledger_head(), head + 1, "{state}");
        assert_eq!(run.state(&request_id), RequestState::Reconciled, "{state}");
        let observations = run.core().read(|r| r.observations_of(&request_id)).unwrap();
        assert_eq!(observations.len(), 1, "{state}");
        assert_eq!(observations[0].purpose, ObservationPurpose::Reconcile);
        assert_eq!(observations[0].matches_approved, Some(true));
        run.verify();
    }
}

/// D.9.4's store: request A queued under an authorization issued in this run, and request B's
/// classification proof in flight. B's proof starts while A's fresh proof is in flight, then
/// A's permit is handled with no pump, so nothing hands A off. Returns A, B and A's grant.
fn queued_beside_a_proof(run: &mut Run) -> (Id, Id, Id) {
    run.setup();
    let a = run.pending();
    let (grant, fresh) = run.approve(&a, DurationKind::UntilRevoked);
    let (b, out) = run.propose();
    let _ = job(&out, &b, ProofPurpose::Classification);
    assert_eq!(run.state(&a), RequestState::ProvingFreshPermit);
    let now = run.now;
    let core = run.core();
    let _ = core.now_ms(now);
    core.proof_done(done(&fresh, "permit", &[&grant])).unwrap();
    let _ = core.take_outbox();
    assert_eq!(run.state(&a), RequestState::Queued);
    assert_eq!(run.state(&b), RequestState::ProvingClassification);
    (a, b, grant)
}

/// The params of a narrowing owner command that changes something in the fixture's store, or
/// `None` for a command that runs from the Google fixture instead. `enrolled` is the approved
/// agent a removal removes.
fn narrowing_params(
    run: &mut Run,
    method: OwnerMethod,
    grant: &Id,
    enrolled: Option<&str>,
) -> Option<Value> {
    Some(match method {
        OwnerMethod::PauseAgent => {
            let revision = run
                .core()
                .read(|r| r.agent(&id(AGENT)))
                .unwrap()
                .expect("the agent")
                .revision;
            json!({"target": {"kind": "agent", "agent_id": AGENT, "expected_revision": revision},
                   "paused": true})
        }
        OwnerMethod::RevokeGrant => json!({"grant_id": grant, "expected_revision": 1}),
        OwnerMethod::SaveProfile => {
            json!({"expected_revision": 0,
                   "change": {"kind": "activate", "profile_id": "flexible"}})
        }
        OwnerMethod::SaveGroup => json!({"expected_revision": 0,
            "change": {"kind": "save", "recipient_set_id": null,
                       "definition": {"name": "Team", "members": [], "domains": []}}}),
        OwnerMethod::SavePreferences => json!({"expected_revision": 0,
            "settings": {"zone": null, "workday": null, "protected_times": [],
                         "uninterrupted": null, "buffer": null,
                         "warning_calendars": [{"account_id": ACCOUNT, "calendar_id": CALENDAR}]}}),
        OwnerMethod::DisconnectGoogle => json!({"account_id": ACCOUNT, "expected_revision": 1,
                                                "revoke_provider_token": false}),
        // Names Agent Drafts and ends no grant: the command's own raise.
        OwnerMethod::SelectCalendars => json!({"account_id": ACCOUNT, "expected_revision": 1,
                                               "selected": [CALENDAR], "agent_drafts": CALENDAR}),
        // Another agent, approved: its list grant ends.
        OwnerMethod::RemoveAgent => {
            let agent = enrolled.expect("an approved agent to remove");
            let revision = run
                .core()
                .read(|r| r.agent_view(&id(agent)))
                .unwrap()
                .map(|view| super::sessions::revision_of(&view))
                .expect("the agent");
            json!({"agent_id": agent, "expected_revision": revision})
        }
        // Answered for real only with Google attached: it runs from the Google fixture.
        OwnerMethod::ConnectGoogle => return None,
        OwnerMethod::Hello
        | OwnerMethod::GetSnapshot
        | OwnerMethod::DecideRequest
        | OwnerMethod::GetRequestDetails
        | OwnerMethod::GetProof
        | OwnerMethod::Subscribe
        | OwnerMethod::RefreshCalendars
        | OwnerMethod::ResolveOutcome
        | OwnerMethod::AddAgent
        | OwnerMethod::ApproveAgent
        | OwnerMethod::GetAgentConfiguration
        | OwnerMethod::ListEndedRequests => panic!("{method:?} does not narrow"),
    })
}

/// The attachments of a Google run: Google and a ready Isabelle prover.
fn google_attachments() -> crate::broker::Attachments {
    crate::broker::Attachments {
        provider: Some(crate::broker::ProviderKind::Google),
        ..testing::isabelle()
    }
}

/// One owner command `method` with `params` and the command id `command_id`, through the
/// owner's own path; with `step`, inside one step as the broker runs it, otherwise with no pump
/// around it. Returns the answer and the outbox.
fn owner_command(
    run: &mut Run,
    command_id: &str,
    method: &str,
    params: Value,
    step: bool,
) -> (Value, Outbox) {
    let line = serde_json::to_vec(&json!({"protocol": "fabric-desktop/1", "id": command_id,
        "method": method, "params": params}))
    .unwrap();
    let Ok(Frame::OwnerRequest(request)) =
        fabric_desktop_contracts::decode(Entry::OwnerRequest, &line)
    else {
        panic!("not an owner request");
    };
    let mut answer = None;
    let out = if step {
        run.step(|core| {
            let (_, a) = crate::owner::dedup::command(core, &request).unwrap();
            answer = Some(a.to_value());
        })
    } else {
        let (_, a) = crate::owner::dedup::command(run.core(), &request).unwrap();
        answer = Some(a.to_value());
        Outbox::default()
    };
    let answer = answer.expect("an answer");
    assert!(answer.get("result").is_some(), "{method}: {answer}");
    (answer, out)
}

/// The one `Connect` an outbox hands out.
fn connect_order(out: &Outbox) -> crate::ports::ConnectOrder {
    let orders: Vec<_> = out
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Connect(order) => Some(order.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(orders.len(), 1, "one Connect");
    orders.into_iter().next().unwrap()
}

/// A passing `Connected` outcome of `order` as `subject`.
fn passing_outcome(
    order: &crate::ports::ConnectOrder,
    subject: &str,
) -> crate::ports::ConnectOutcome {
    use crate::ports::{ConnectOutcome, ConnectResult};
    ConnectOutcome {
        account_id: order.account_id.clone(),
        generation: order.generation,
        result: ConnectResult::Connected {
            subject: subject.to_owned(),
            email: fabric_desktop_contracts::scalar::Email::new(format!("{subject}@example.com"))
                .unwrap(),
            scopes: [
                "openid",
                "email",
                "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
                "https://www.googleapis.com/auth/calendar.freebusy",
                "https://www.googleapis.com/auth/calendar.events",
            ]
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
            refresh_token_ends_at_ms: Some(1_800_000_000_000),
            token_ref: format!("refresh-token-v1.{}", order.account_id.as_str()),
        },
    }
}

/// A list entry of a calendar with Google's id `google_id`, owned, primary or not.
fn list_entry(google_id: &str, primary: bool) -> crate::ports::ListedCalendarEntry {
    crate::ports::ListedCalendarEntry {
        provider_calendar_id: google_id.to_owned(),
        name: Label::new("Calendar").unwrap(),
        access_role: "owner".to_owned(),
        is_primary: primary,
        time_zone: IanaZone::new("Europe/Berlin").unwrap(),
    }
}

/// The one list order an outbox hands out after the list proof `out` held was permitted.
fn permitted_list(run: &mut Run, out: &Outbox) -> crate::ports::ListOrder {
    let proofs: Vec<SystemProofJob> = system_jobs(out)
        .into_iter()
        .filter(|j| matches!(j.action, fabric_storage::SystemAction::ListCalendars { .. }))
        .collect();
    assert_eq!(proofs.len(), 1, "one list proof");
    let permitted = run.prove_system(system_permit(&proofs[0]));
    let orders: Vec<_> = permitted
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::List(order) => Some(order.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(orders.len(), 1, "one list order");
    orders.into_iter().next().unwrap()
}

/// The list order `order` answered with `entries`, in one step.
fn answer_list(
    run: &mut Run,
    order: &crate::ports::ListOrder,
    entries: Vec<crate::ports::ListedCalendarEntry>,
) -> Outbox {
    let done = crate::ports::ListDone {
        order_id: order.order_id,
        account_id: order.account_id.clone(),
        answer: crate::ports::ListAnswer::Listed(entries),
        finished_at_ms: run.now,
        account_signal: None,
    };
    run.step(|core| core.listed(done).unwrap())
}

/// D.9.4's store in a Google run, made by the broker: the agent, a Google account connected by
/// `connect_google` and a passing outcome, listed by its list proof's permit and a list answer
/// naming one calendar, and that calendar selected by `select_calendars`; then `prepare` runs,
/// and then, on that calendar, request A queued under an authorization issued in this run and
/// request B's classification proof in flight, as `queued_beside_a_proof` makes them. Returns
/// the run, the account, A, B and what `prepare` returned.
fn google_queued_beside_a_proof<T>(
    prepare: impl FnOnce(&mut Run, &Id) -> T,
) -> (Run, Id, Id, Id, T) {
    let dir = TempDir::new();
    let core = testing::open(&dir, google_attachments(), T0);
    let mut run = Run {
        dir,
        core: Some(core),
        now: T0,
        calls: 0,
        said: Vec::new(),
    };
    run.seed(&[AGENT], Vec::new());
    let _ = run.connect(1, AGENT);
    let (_, out) = owner_command(
        &mut run,
        "google-connect",
        "connect_google",
        json!({"account_id": null}),
        true,
    );
    let order = connect_order(&out);
    let account = order.account_id.clone();
    let outcome = passing_outcome(&order, "subject-g");
    let out = run.step(|core| core.connected(outcome).unwrap());
    let list = permitted_list(&mut run, &out);
    let _ = answer_list(
        &mut run,
        &list,
        vec![list_entry("primary-g@example.com", true)],
    );
    let record = run
        .core()
        .read(|r| r.account(&account))
        .unwrap()
        .expect("the Google account");
    assert_eq!(
        record.state,
        fabric_desktop_contracts::owner::AccountState::Connected
    );
    let calendar = record.calendars[0].calendar_id.clone();
    let _ = owner_command(
        &mut run,
        "google-select",
        "select_calendars",
        json!({"account_id": account, "expected_revision": record.revision,
               "selected": [calendar], "agent_drafts": null}),
        true,
    );
    let prepared = prepare(&mut run, &account);

    let (a, out) = run.propose_on(account.as_str(), calendar.as_str());
    let classification = job(&out, &a, ProofPurpose::Classification);
    let _ = run.prove(done(&classification, "need_approval", &[]));
    assert_eq!(run.state(&a), RequestState::PendingApproval);
    let (grant, fresh) = run.approve(&a, DurationKind::UntilRevoked);
    let (b, out) = run.propose_on(account.as_str(), calendar.as_str());
    let _ = job(&out, &b, ProofPurpose::Classification);
    assert_eq!(run.state(&a), RequestState::ProvingFreshPermit);
    let now = run.now;
    let core = run.core();
    let _ = core.now_ms(now);
    core.proof_done(done(&fresh, "permit", &[&grant])).unwrap();
    let _ = core.take_outbox();
    assert_eq!(run.state(&a), RequestState::Queued);
    assert_eq!(run.state(&b), RequestState::ProvingClassification);
    (run, account, a, b, prepared)
}

/// What the test asserts after each narrowing command or commit: the counters differ from
/// `before`, B's fence no longer holds, A's authorization is voided `fence_changed` at its
/// handoff, and the next step hands A off to nobody. Then the store is verified.
fn assert_narrowed(run: &mut Run, a: &Id, b: &Id, before: fabric_storage::Counters, what: &str) {
    use super::epochs::{fence_holds, fence_now};
    let core = run.core();
    let counters = core.read(|r| r.counters()).unwrap();
    assert_ne!(counters, before, "{what} raised no epoch");
    let proved = core
        .in_flight
        .values()
        .find(|f| &f.request_id == b)
        .expect("B's proof is in flight")
        .fence
        .clone();
    let observed = core
        .read(|r| super::epochs::observed_revision(r, b))
        .unwrap();
    assert!(
        !fence_holds(&proved, &fence_now(counters, observed)),
        "{what} left B's fence holding"
    );
    let now = run.now;
    assert_eq!(
        handoff_at(run, a, now),
        Some(VoidReason::FenceChanged),
        "{what}"
    );
    let out = run.tick();
    assert!(orders(&out).is_empty(), "{what} handed A off");
    let authorization = run
        .core()
        .read(|r| r.latest_authorization_of(a))
        .unwrap()
        .unwrap();
    assert_eq!(authorization.state, AuthorizationState::Voided, "{what}");
    assert_eq!(
        stored_void_reason(run, &authorization.authorization.authorization_id),
        VoidReason::FenceChanged,
        "{what}"
    );
    run.verify();
}

/// D.9.4, P10, R8-35: every owner method is in exactly one of the two lists, and every
/// narrowing command and every narrowing commit of the broker changes the fence of a proof in
/// flight and voids a queued authorization `fence_changed` at its handoff. Each command goes
/// through the owner's own path with no pump around it. `remove_agent` removes another agent,
/// approved by `add_agent`, the handshake's key proof and `approve_agent` before the fixture is
/// made: the end of its list grant raises the epoch. The commands run on the practice account
/// under the practice provider, except `connect_google`, which is answered for real only with
/// Google attached: it runs from a second fixture, a Google run whose account the broker made,
/// as a reconnect of that account; `disconnect_google` runs from that fixture too, on the Google
/// account the requests are on. Each entry of `NARROWING_COMMITS` runs from its own Google
/// fixture, with no pump around the commit: `provider.connect` as the passing outcome, and as
/// the failed outcome `ConsentDenied`, of a new account's sign-in whose `Connect` left before
/// the requests were made (the sign-in watchdog's `provider.connect` waits 455 s, past this
/// fixture's other deadlines: `a_sign_in_with_no_outcome_is_cancelled_by_its_watchdog` in
/// `tests/google_unlink.rs` pins that it raises the revocation epoch); `provider.calendars`
/// as the answer, naming a second calendar, of a list order that left before the requests were
/// made; `provider.auth_lost` as an answer that carries `AuthLost`, handled as the broker's
/// step handles it. A restart forgets what is in memory, so for `broker.started` the test
/// asserts what a restart can show: the revocation epoch is higher after a start whose recovery
/// changed an account (a new account left `awaiting_consent`) and not after a start that changed
/// none, and the queued authorization is voided by the restart.
#[test]
fn every_narrowing_commit_raises_an_epoch_of_the_fence() {
    use super::epochs::{
        NARROWING_COMMANDS, NARROWING_COMMITS, NOT_NARROWING, fence_holds, fence_now,
    };

    assert_eq!(NARROWING_COMMANDS.len(), 9);
    assert_eq!(NOT_NARROWING.len(), 12);
    assert_eq!(OwnerMethod::ALL.len(), 21);
    for method in OwnerMethod::ALL {
        let lists = usize::from(NARROWING_COMMANDS.contains(&method))
            + usize::from(NOT_NARROWING.contains(&method));
        assert_eq!(lists, 1, "{method:?} is in {lists} lists");
    }

    let mut ran = Vec::new();
    for (n, method) in NARROWING_COMMANDS.iter().copied().enumerate() {
        let mut run = Run::new();
        let enrolled =
            (method == OwnerMethod::RemoveAgent).then(|| enrolled::approved(&mut run, "Other", 7));
        let (a, b, grant) = queued_beside_a_proof(&mut run);
        let Some(params) = narrowing_params(&mut run, method, &grant, enrolled.as_deref()) else {
            continue;
        };
        let line = serde_json::to_vec(&json!({"protocol": "fabric-desktop/1",
            "id": format!("command-{n}"), "method": method.as_str(), "params": params}))
        .unwrap();
        let Ok(Frame::OwnerRequest(request)) =
            fabric_desktop_contracts::decode(Entry::OwnerRequest, &line)
        else {
            panic!("not an owner request");
        };
        let before = run.core().read(|r| r.counters()).unwrap();
        let (_, answer) = crate::owner::dedup::command(run.core(), &request).unwrap();
        let answer = answer.to_value();
        assert!(answer.get("result").is_some(), "{method:?}: {answer}");

        let core = run.core();
        let counters = core.read(|r| r.counters()).unwrap();
        assert_ne!(counters, before, "{method:?} raised no epoch");
        let proved = core
            .in_flight
            .values()
            .find(|f| f.request_id == b)
            .expect("B's proof is in flight")
            .fence
            .clone();
        let observed = core
            .read(|r| super::epochs::observed_revision(r, &b))
            .unwrap();
        assert!(
            !fence_holds(&proved, &fence_now(counters, observed)),
            "{method:?} left B's fence holding"
        );
        let now = run.now;
        assert_eq!(
            handoff_at(&mut run, &a, now),
            Some(VoidReason::FenceChanged),
            "{method:?}"
        );
        let out = run.tick();
        assert!(orders(&out).is_empty(), "{method:?} handed A off");
        let authorization = run
            .core()
            .read(|r| r.latest_authorization_of(&a))
            .unwrap()
            .unwrap();
        assert_eq!(
            authorization.state,
            AuthorizationState::Voided,
            "{method:?}"
        );
        assert_eq!(
            stored_void_reason(&run, &authorization.authorization.authorization_id),
            VoidReason::FenceChanged,
            "{method:?}"
        );
        run.verify();
        ran.push(method);
    }
    assert_eq!(
        ran,
        [
            OwnerMethod::PauseAgent,
            OwnerMethod::RevokeGrant,
            OwnerMethod::SaveProfile,
            OwnerMethod::SaveGroup,
            OwnerMethod::SavePreferences,
            OwnerMethod::DisconnectGoogle,
            OwnerMethod::SelectCalendars,
            OwnerMethod::RemoveAgent,
        ]
    );

    // `connect_google` from the Google fixture: a reconnect of the account.
    let (mut run, account, a, b, ()) = google_queued_beside_a_proof(|_, _| ());
    let before = run.core().read(|r| r.counters()).unwrap();
    let _ = owner_command(
        &mut run,
        "command-connect",
        "connect_google",
        json!({"account_id": account}),
        false,
    );
    assert_narrowed(&mut run, &a, &b, before, "connect_google");

    // `disconnect_google` from the Google fixture too, on the account the requests are on: it
    // also puts the provider account and hands out its `Unlink`.
    let (mut run, account, a, b, ()) = google_queued_beside_a_proof(|_, _| ());
    let revision = run
        .core()
        .read(|r| r.account(&account))
        .unwrap()
        .expect("the Google account")
        .revision;
    let before = run.core().read(|r| r.counters()).unwrap();
    let _ = owner_command(
        &mut run,
        "command-disconnect",
        "disconnect_google",
        json!({"account_id": account, "expected_revision": revision,
               "revoke_provider_token": false}),
        false,
    );
    assert_narrowed(
        &mut run,
        &a,
        &b,
        before,
        "disconnect_google on a Google account",
    );

    // Every narrowing commit, each from its own Google fixture.
    assert_eq!(NARROWING_COMMITS.len(), 4);
    let mut committed = Vec::new();
    for &operation in NARROWING_COMMITS {
        match operation {
            "provider.connect" => {
                // A passing outcome, and a failed one.
                for denied in [false, true] {
                    let (mut run, _, a, b, order) = google_queued_beside_a_proof(|run, _| {
                        let (_, out) = owner_command(
                            run,
                            "new-connect",
                            "connect_google",
                            json!({"account_id": null}),
                            true,
                        );
                        connect_order(&out)
                    });
                    let before = run.core().read(|r| r.counters()).unwrap();
                    let head = run.ledger_head();
                    let outcome = if denied {
                        crate::ports::ConnectOutcome {
                            result: crate::ports::ConnectResult::ConsentDenied,
                            ..passing_outcome(&order, "subject-new")
                        }
                    } else {
                        passing_outcome(&order, "subject-new")
                    };
                    run.core().connected(outcome).unwrap();
                    assert_eq!(run.ledger_head(), head + 1);
                    assert_eq!(ledger_row(&run, head + 1).0, operation);
                    let what = if denied {
                        "consent_denied"
                    } else {
                        "connected"
                    };
                    assert_narrowed(&mut run, &a, &b, before, what);
                }
            }
            "provider.calendars" => {
                let (mut run, _, a, b, list) = google_queued_beside_a_proof(|run, account| {
                    let (_, out) = owner_command(
                        run,
                        "refresh",
                        "refresh_calendars",
                        json!({"account_id": account}),
                        true,
                    );
                    permitted_list(run, &out)
                });
                let before = run.core().read(|r| r.counters()).unwrap();
                let head = run.ledger_head();
                let done = crate::ports::ListDone {
                    order_id: list.order_id,
                    account_id: list.account_id.clone(),
                    answer: crate::ports::ListAnswer::Listed(vec![
                        list_entry("primary-g@example.com", true),
                        list_entry("second-g@group.calendar.google.com", false),
                    ]),
                    finished_at_ms: run.now,
                    account_signal: None,
                };
                run.core().listed(done).unwrap();
                assert_eq!(run.ledger_head(), head + 1);
                assert_eq!(ledger_row(&run, head + 1).0, operation);
                assert_narrowed(&mut run, &a, &b, before, operation);
            }
            "provider.auth_lost" => {
                use crate::ports::{AccountSignal, AccountSignalKind};
                use crate::service::link::Answered;
                let (mut run, account, a, b, ()) = google_queued_beside_a_proof(|_, _| ());
                let before = run.core().read(|r| r.counters()).unwrap();
                let head = run.ledger_head();
                let signal = AccountSignal {
                    account_id: account.clone(),
                    kind: AccountSignalKind::AuthLost(fabric_storage::AuthLostCause::GrantEnded),
                };
                // An answer whose order is not in flight, handled as the broker's step does.
                let done = crate::ports::ListDone {
                    order_id: 999_999,
                    account_id: account.clone(),
                    answer: crate::ports::ListAnswer::Listed(Vec::new()),
                    finished_at_ms: run.now,
                    account_signal: Some(signal),
                };
                let core = run.core();
                let noted = core.note_signal(done.account_signal.as_ref(), 999_999, Answered::List);
                core.listed(done).unwrap();
                core.account_signal(noted).unwrap();
                assert_eq!(run.ledger_head(), head + 1);
                assert_eq!(ledger_row(&run, head + 1).0, operation);
                assert_narrowed(&mut run, &a, &b, before, operation);
            }
            "broker.started" => {
                let (mut run, _, a, _, _) = google_queued_beside_a_proof(|run, _| {
                    let (_, out) = owner_command(
                        run,
                        "new-connect",
                        "connect_google",
                        json!({"account_id": null}),
                        true,
                    );
                    connect_order(&out)
                });
                let epoch = |run: &mut Run| run.core().read(|r| r.counters()).unwrap();
                let before = epoch(&mut run);
                let restart = |run: &mut Run| {
                    run.core = None;
                    run.now += 1_000;
                    run.core = Some(testing::open(&run.dir, google_attachments(), run.now));
                };
                restart(&mut run);
                let changed = epoch(&mut run);
                assert!(
                    changed.revocation_epoch > before.revocation_epoch,
                    "a start that changed an account"
                );
                assert_eq!(changed.pause_epoch, before.pause_epoch);
                restart(&mut run);
                assert_eq!(epoch(&mut run), changed, "a start that changed none");
                let authorization = run
                    .core()
                    .read(|r| r.latest_authorization_of(&a))
                    .unwrap()
                    .unwrap();
                assert_eq!(authorization.state, AuthorizationState::Voided);
                assert_eq!(
                    stored_void_reason(&run, &authorization.authorization.authorization_id),
                    VoidReason::BrokerRestart
                );
                run.verify();
            }
            other => panic!("{other} has no case"),
        }
        committed.push(operation);
    }
    // Written out here, not taken from the list: a new entry with no case, or a case whose entry
    // left the list, fails.
    assert_eq!(
        committed,
        [
            "provider.connect",
            "provider.calendars",
            "provider.auth_lost",
            "broker.started",
        ]
    );
}

/// B.8.1: a held entry whose connection is still open is valid only while that connection is
/// bound to the session it was held for and that session is the agent's live one. Each case
/// changes memory by hand: the broker's disconnect, stale and quit paths drop the entries
/// first, so this check is reached here directly. An entry whose session differs, or whose
/// session is no longer live, is dropped by the end of a step with no reply and is not
/// answered by quit.
#[test]
fn a_held_entry_whose_session_differs_or_is_not_live_is_dropped_with_no_reply() {
    let mut run = Run::new();
    run.setup();
    let session = run.core().connections[&ConnectionId(1)].session_id.clone();
    let rebind = |run: &mut Run, session: &Id| {
        let connection = run.core().connections.get_mut(&ConnectionId(1)).unwrap();
        connection.session_id = session.clone();
    };
    let other = id("session-other");

    // The session differs: quit answers nothing.
    let (_, out) = run.propose();
    assert!(out.agent.is_empty(), "the answer is held");
    rebind(&mut run, &other);
    assert!(run.core().take_held_for_quit().unwrap().is_empty());
    assert!(run.core().held.is_empty());

    // The session differs: the end of a step drops the entry with no reply.
    rebind(&mut run, &session);
    let (_, out) = run.propose();
    assert!(out.agent.is_empty(), "the answer is held");
    rebind(&mut run, &other);
    let out = run.tick();
    assert!(out.agent.is_empty());
    assert!(run.core().held.is_empty());

    // The session is no longer live: the end of a step drops the entry with no reply.
    rebind(&mut run, &session);
    let (_, out) = run.propose();
    assert!(out.agent.is_empty(), "the answer is held");
    let live = run.core().activity.sessions.remove(&id(AGENT)).unwrap();
    let out = run.tick();
    assert!(out.agent.is_empty());
    assert!(run.core().held.is_empty());

    // The session is no longer live: quit answers nothing.
    let _ = run.core().activity.sessions.insert(id(AGENT), live);
    let (_, out) = run.propose();
    assert!(out.agent.is_empty(), "the answer is held");
    let live = run.core().activity.sessions.remove(&id(AGENT)).unwrap();
    assert!(run.core().take_held_for_quit().unwrap().is_empty());
    assert!(run.core().held.is_empty());
    let _ = run.core().activity.sessions.insert(id(AGENT), live);
}

/// A `fabric_calendar_list` call on connection 1; returns the request id and the outbox.
fn list(run: &mut Run, call_id: &str) -> (Id, Outbox) {
    let out = run.call(1, call_id, "fabric_calendar_list", json!({}));
    (request_of(&out, call_id), out)
}

/// The hold in the raw clock's unit.
const HOLD: u64 = AGENT_ANSWER_HOLD_MS.unsigned_abs();

/// R5-102, BD4: the commit that cancels a list whose hold passed ends its work in memory: its
/// classification job in flight is dropped, so a prover that never answers leaves nothing
/// behind, and the job's late result matches nothing and changes nothing.
#[test]
fn a_cancelled_list_leaves_no_proof_job_in_flight() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = list(&mut run, "call-1");
    assert!(out.agent.is_empty(), "the answer is held");
    let job = job(&out, &request_id, ProofPurpose::Classification);
    assert_eq!(run.core().in_flight[&job.job_id].request_id, request_id);

    run.now += HOLD;
    let out = run.tick();
    assert_eq!(out.agent.len(), 1);
    assert_eq!(run.state(&request_id), RequestState::Cancelled);
    assert!(
        run.core()
            .in_flight
            .values()
            .all(|j| j.request_id != request_id)
    );
    assert!(run.core().held.is_empty());

    let head = run.ledger_head();
    let out = run.prove(done(&job, "permit", &[]));
    assert!(out.agent.is_empty() && out.jobs.is_empty() && out.notices.is_empty());
    assert_eq!(run.ledger_head(), head);
    assert_eq!(run.state(&request_id), RequestState::Cancelled);
    run.verify();
}

/// R5-98, BD4: a held list whose entry the end of a step finds invalid (its connection is bound
/// to another session; memory is changed by hand, as in the test of B.8.1 above) is dropped
/// with no reply, and its request is cancelled in that step.
#[test]
fn a_list_whose_held_entry_is_found_invalid_is_cancelled() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = list(&mut run, "call-1");
    assert!(out.agent.is_empty(), "the answer is held");
    run.core()
        .connections
        .get_mut(&ConnectionId(1))
        .unwrap()
        .session_id = id("session-other");
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.agent.is_empty());
    assert!(run.core().held.is_empty());
    assert_eq!(run.state(&request_id), RequestState::Cancelled);
    assert_eq!(run.ledger_head(), head + 1);
    run.verify();
}

/// BD4, R5-100: a held list that settles in `pending_approval` is answered with that state in
/// the step its card opens, and is not cancelled; when its hold passes nothing leaves and
/// nothing is written.
#[test]
fn a_list_that_waits_for_its_card_is_answered_and_not_cancelled() {
    let mut run = Run::new();
    run.setup();
    let (request_id, out) = list(&mut run, "call-1");
    assert!(out.agent.is_empty(), "the answer is held");
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let head = run.ledger_head();
    let out = run.prove(done(&classification, "need_approval", &[]));
    assert_eq!(out.agent.len(), 1);
    let reply = out.agent[0].frame.to_value();
    assert_eq!(reply["id"], "call-1");
    assert_eq!(
        reply["result"]["request"]["status"]["state"],
        "pending_approval"
    );
    assert_eq!(run.ledger_head(), head + 1);

    run.now += HOLD;
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.agent.is_empty());
    assert_eq!(run.ledger_head(), head);
    assert_eq!(run.state(&request_id), RequestState::PendingApproval);
    run.verify();
}

/// c33. README section 7: a proof that decided but could not be acted on stores its cause, and
/// the details read null, since the contract has no value for it. Here a NeedApproval for a
/// request with no scope a card can show: the row an earlier build stored for a list, before a
/// list's scope named no calendar (CD21). A start cancels such a list, since no call waits for
/// it, so the row is written in the run as `propose` writes one. An agent's call reaches the
/// same cause through `fabric_request_result`, the one tool with no scope: CORE
/// `tests/results.rs` runs this test on such a request.
#[test]
fn an_approval_with_no_scope_stores_its_cause_and_reads_null() {
    use fabric_desktop_contracts::agent::Action;
    use fabric_desktop_contracts::common::ToolName;
    use fabric_desktop_contracts::owner::{
        GetRequestDetailsParams, OwnerResponse, OwnerResult, Redaction, Request,
    };
    use fabric_desktop_contracts::scalar::PositiveCount;
    use fabric_storage::{IdempotencyScope, RequestRow};

    use super::plain;
    use super::requests::request_digest_of;
    use crate::owner::views::details;

    let mut run = Run::new();
    run.setup();
    let request_id = id("request-stored-list");
    let action = Action::from_parts::<serde_json::Error>(ToolName::CalendarList, json!({}))
        .unwrap()
        .unwrap();
    let now = i64::try_from(run.now).unwrap();
    let row = RequestRow {
        request: Request {
            request_id: request_id.clone(),
            revision: PositiveCount::of(1),
            agent_id: id(AGENT),
            tool: ToolName::CalendarList,
            account_id: None,
            received_at: timestamp(now),
            updated_at: timestamp(now),
            request_digest: request_digest_of(&id(AGENT), &action, None),
            status: plain(RequestState::Received).unwrap(),
        },
        action,
        scope: None,
        session_id: None,
        call_id: id("call-stored"),
    };
    let core = run.core();
    let mut meta = core.meta(
        "agent.call",
        Actor::agent(id(AGENT)),
        Some(&request_id),
        Some("call-stored".to_owned()),
    );
    meta.idempotency = Some((IdempotencyScope::AgentCall, format!("{AGENT}/call-stored")));
    core.commit(meta, |tx, _| {
        tx.apply(Mutation::RequestInserted {
            row,
            due_at_ms: Some(now),
        })
    })
    .unwrap();
    let out = run.tick();
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let out = run.prove(done(&classification, "need_approval", &[]));
    assert!(out.agent.is_empty());
    assert_eq!(run.state(&request_id), RequestState::Undecided);
    let cause = run
        .core()
        .read(|r| r.undecided_cause_of(&request_id))
        .unwrap();
    assert_eq!(cause, Some(UndecidedCause::NoScope));
    let params = GetRequestDetailsParams {
        request_id: request_id.clone(),
        redaction: Redaction::Redacted,
    };
    let frame = details(run.core(), id("frame-details"), &params).unwrap();
    let Frame::OwnerResponse(OwnerResponse::Result {
        result: OwnerResult::GetRequestDetails(read),
        ..
    }) = frame
    else {
        panic!("not request details: {frame:?}")
    };
    assert_eq!(read.request.status.state(), RequestState::Undecided);
    assert_eq!(read.undecided_reason, None);
    run.verify();
}

/// R5-118, B.2 R3: the release commit hands the list's result to the held answers once it
/// returned; the wake at the end of the same step takes it for the answer, and no result is
/// left in memory after the wake.
#[test]
fn a_released_result_lives_only_until_the_end_of_its_step() {
    let mut run = Run::new();
    run.setup();
    let out = run.call(1, "call-1", "fabric_calendar_list", json!({}));
    let request_id = request_of(&out, "call-1");
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let grant = classification
        .facts
        .grants
        .iter()
        .find(|g| g.grant.origin.request_id().is_none())
        .expect("the seeded list grant is offered")
        .grant
        .grant_id
        .clone();
    let out = run.prove(done(&classification, "permit", &[&grant]));
    let fresh = job(&out, &request_id, ProofPurpose::FreshPermit);
    let permit = done(&fresh, "permit", &[&grant]);
    let mut held_before_the_wake = None;
    let out = run.step(|core| {
        core.proof_done(permit).unwrap();
        held_before_the_wake = Some(core.held.released.contains_key(&request_id));
    });
    assert_eq!(held_before_the_wake, Some(true));
    assert!(run.core().held.released.is_empty());
    assert_eq!(run.state(&request_id), RequestState::Completed);
    let reply = reply_to(&out, "call-1").expect("the held answer leaves");
    assert_eq!(reply["result"]["result"]["kind"], json!("calendars"));
    run.verify();
}

/// A read order of `request_id` on the test calendar, as the `request.dispatch` commit of an
/// authorized read builds it: numbered 0, with its flag set.
fn read_order(request_id: &Id) -> crate::ports::ReadOrder {
    let action = fabric_desktop_contracts::agent::Action::CalendarRead(record(&json!({
        "account_id": ACCOUNT, "calendar_ids": [CALENDAR],
        "window": {"start": "2026-11-20T00:00:00.000Z", "end": "2026-11-21T00:00:00.000Z"},
        "fields": ["time"], "task": "Read the day."
    })));
    crate::ports::ReadOrder {
        order_id: 0,
        request_id: request_id.clone(),
        targets: vec![CalendarTarget {
            calendar: CalendarRef {
                account_id: id(ACCOUNT),
                calendar_id: id(CALENDAR),
            },
            provider_calendar_id: CALENDAR.to_owned(),
            time_zone: IanaZone::new("Etc/UTC").unwrap(),
            is_primary: true,
        }],
        action,
        fabric_created: Vec::new(),
        proof: OrderProof::System {
            proof_id: id("proof-read"),
            action_digest: fabric_desktop_contracts::scalar::Digest::new(format!(
                "sha256:{}",
                "0".repeat(64)
            ))
            .unwrap(),
        },
        still_allowed: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        deadline_ms: T0 + PROVIDER_CALL_MS,
    }
}

/// Hands out a read order of `request_id` from one commit of `operation_type`, which raises
/// the pause epoch first when `raise` is set; returns the flag the order in flight keeps. No
/// stored request backs this order and the commit writes no read intent: the `request.dispatch`
/// commit of an authorized read hands out its order the same way, with the read intent and the
/// agent's consumed authorization as its proof (`tests/reads.rs` drives that commit). What
/// `after_commit` keeps for a read order does not depend on the proof or the request.
fn hand_out_read(
    run: &mut Run,
    operation_type: &'static str,
    request_id: &Id,
    raise: bool,
) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let order = read_order(request_id);
    let now = run.now;
    let core = run.core();
    let _ = core.now_ms(now);
    let actor = if raise {
        Actor::owner()
    } else {
        Actor::broker()
    };
    let meta = core.meta(operation_type, actor, None, None);
    core.commit(meta, |tx, cx| {
        if raise {
            let _ = super::epochs::raise(tx, fabric_storage::Counter::PauseEpoch)?;
        }
        cx.after.order(
            Job::Read(order),
            fabric_desktop_contracts::RequestState::Dispatching,
        );
        Ok(())
    })
    .unwrap();
    let in_flight: Vec<_> = core
        .orders
        .values()
        .filter(|o| o.kind == super::core::OrderKind::Read && &o.request_id == request_id)
        .collect();
    assert_eq!(in_flight.len(), 1, "the read order is kept in flight");
    let order = in_flight[0];
    assert_eq!(order.expects, RequestState::Dispatching);
    assert_eq!(order.account_id, id(ACCOUNT));
    assert_eq!(order.proof_id, None);
    assert_eq!(
        order.read_targets,
        vec![id(CALENDAR)],
        "the order keeps its targets"
    );
    std::sync::Arc::clone(order.still_allowed.as_ref().expect("a read keeps its flag"))
}

/// B.13 and R5-153: a commit that raises an epoch stores `false` into the flag of every read
/// order in flight, here the owner's pause of the agent. The order stays in flight: the flag is
/// a hint, and the storing check is the guard.
#[test]
fn a_commit_that_raises_an_epoch_clears_the_flag_of_a_read_order_in_flight() {
    use std::sync::atomic::Ordering;
    let mut run = Run::new();
    run.setup();
    let flag = hand_out_read(&mut run, "request.dispatch", &id("request-read"), false);
    assert!(flag.load(Ordering::SeqCst));
    commit_now(&mut run, "owner.pause_agent", |tx| {
        let _ = super::epochs::raise(tx, fabric_storage::Counter::PauseEpoch)?;
        let mut agent = tx.read().agent(&id(AGENT))?.expect("the agent");
        agent.paused = true;
        agent.revision += 1;
        tx.apply(Mutation::AgentPut { agent })
    });
    assert!(!flag.load(Ordering::SeqCst));
    assert!(
        run.core()
            .orders
            .values()
            .any(|o| o.kind == super::core::OrderKind::Read),
        "the order stays in flight"
    );
    run.verify();
}

/// B.13 and R5-153: a commit that raises no epoch leaves the flag of a read order in flight
/// set, here a proposal that inserts a request and starts its classification.
#[test]
fn a_commit_that_raises_no_epoch_leaves_the_flag_of_a_read_order_in_flight() {
    use std::sync::atomic::Ordering;
    let mut run = Run::new();
    run.setup();
    let flag = hand_out_read(&mut run, "request.dispatch", &id("request-read"), false);
    let head = run.ledger_head();
    let counters = run.core().read(|r| r.counters()).unwrap();
    let _ = run.propose();
    assert!(run.ledger_head() > head, "the proposal committed");
    assert_eq!(run.core().read(|r| r.counters()).unwrap(), counters);
    assert!(flag.load(Ordering::SeqCst));
    run.verify();
}

/// B.13 and R5-153: the flags are cleared before the jobs of the commit are registered, so a
/// read order handed out by the very commit that raised the epoch keeps its flag, while one
/// already in flight loses it. No command both raises an epoch and hands out a read order: the
/// test pins the order of `after_commit`'s work.
#[test]
fn a_read_order_handed_out_by_the_commit_that_raised_the_epoch_keeps_its_flag() {
    use std::sync::atomic::Ordering;
    let mut run = Run::new();
    run.setup();
    let earlier = hand_out_read(&mut run, "request.dispatch", &id("request-earlier"), false);
    let counters = run.core().read(|r| r.counters()).unwrap();
    let flag = hand_out_read(&mut run, "owner.pause_agent", &id("request-read"), true);
    let raised = run.core().read(|r| r.counters()).unwrap();
    assert_eq!(raised.pause_epoch, counters.pause_epoch + 1);
    assert!(flag.load(Ordering::SeqCst));
    assert!(!earlier.load(Ordering::SeqCst));
    run.verify();
}

/// The read orders in an outbox.
fn read_orders(out: &Outbox) -> Vec<crate::ports::ReadOrder> {
    out.jobs
        .iter()
        .filter_map(|j| match j {
            Job::Read(o) => Some(o.clone()),
            _ => None,
        })
        .collect()
}

/// A read of the day on `CALENDAR`, showing the title, asked to the owner and approved for one
/// request; returns the request, its grant and the fresh proof the approval started.
fn approved_read(run: &mut Run) -> (Id, Id, ProofJob) {
    run.calls += 1;
    let call_id = format!("call-{}", run.calls);
    let out = run.call(
        1,
        &call_id,
        "fabric_calendar_read",
        json!({"account_id": ACCOUNT, "calendar_ids": [CALENDAR],
               "window": {"start": "2026-11-27T00:00:00.000Z", "end": "2026-11-28T00:00:00.000Z"},
               "fields": ["title"], "task": "See what is on Friday."}),
    );
    let request_id = request_of(&out, &call_id);
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let _ = run.prove(done(&classification, "need_approval", &[]));
    let (grant, fresh) = run.approve(&request_id, DurationKind::OneRequest);
    (request_id, grant, fresh)
}

/// A read of the day on `CALENDAR`, showing the title, asked to the owner, approved for one
/// request and dispatched; returns the request, its grant and its order.
fn dispatched_read(run: &mut Run) -> (Id, Id, crate::ports::ReadOrder) {
    let (request_id, grant, fresh) = approved_read(run);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = read_orders(&out).remove(0);
    assert_eq!(run.state(&request_id), RequestState::Dispatching);
    (request_id, grant, order)
}

/// A read approved for one request and authorized, left in `queued` without the pump that hands
/// it off in the same step, as `queued` leaves a change; returns the request and its grant. No
/// public input stops there.
fn queued_read(run: &mut Run) -> (Id, Id) {
    let (request_id, grant, fresh) = approved_read(run);
    let now = run.now;
    let core = run.core();
    let _ = core.now_ms(now);
    core.pump().unwrap();
    core.proof_done(done(&fresh, "permit", &[&grant])).unwrap();
    let _ = core.take_outbox();
    assert_eq!(run.state(&request_id), RequestState::Queued);
    (request_id, grant)
}

/// B.3.3 and 5.7: a read whose authorization fails the dispatch check is handed to no provider.
/// The `request.dispatch` commit voids the authorization `fence_changed`, moves the read back to
/// `proving_fresh_permit` and starts its fresh proof at once: a read names no event to observe.
#[test]
fn a_read_whose_handoff_fails_voids_its_authorization_and_proves_afresh() {
    let mut run = Run::new();
    run.setup();
    let (request_id, _) = queued_read(&mut run);
    let authorization = run
        .core()
        .read(|r| r.latest_authorization_of(&request_id))
        .unwrap()
        .unwrap();
    commit_now(&mut run, "owner.save_group", |tx| {
        super::epochs::raise(tx, fabric_storage::Counter::RevocationEpoch).map(|_| ())
    });
    let head = run.ledger_head();
    let out = run.tick();
    assert!(read_orders(&out).is_empty(), "a voided read was handed off");
    assert!(
        !out.jobs.iter().any(|j| matches!(j, Job::Observe(_))),
        "a read observed an event"
    );
    let _ = job(&out, &request_id, ProofPurpose::FreshPermit);
    assert_eq!(run.state(&request_id), RequestState::ProvingFreshPermit);
    assert_eq!(run.ledger_head(), head + 1);
    assert_eq!(
        ledger_row(&run, head + 1),
        (
            "request.dispatch".to_owned(),
            vec![
                "authorization_voided".to_owned(),
                "request_moved".to_owned(),
                "request_scheduled".to_owned(),
            ]
        )
    );
    assert_eq!(
        stored_void_reason(&run, &authorization.authorization.authorization_id),
        VoidReason::FenceChanged
    );
    run.verify();
}

/// The provider's answer to the read `order`.
fn read_answer(
    run: &mut Run,
    order: &crate::ports::ReadOrder,
    answer: crate::ports::ReadAnswer,
) -> Outbox {
    let done = crate::ports::ReadDone {
        order_id: order.order_id,
        answer,
        finished_at_ms: run.now,
        account_signal: None,
    };
    run.step(|core| core.read_done(done).unwrap())
}

/// The outcomes of the read attempts of `request_id`, in order.
fn read_outcomes(run: &mut Run, request_id: &Id) -> Vec<Option<fabric_storage::ReadOutcome>> {
    run.core()
        .read(|r| r.read_attempts(request_id))
        .unwrap()
        .into_iter()
        .map(|a| a.finished.map(|(_, outcome)| outcome))
        .collect()
}

/// R5-154: a read in `dispatching` that falls due with no order in flight (here, the orders of
/// this run were forgotten) is ended as its watchdog ends it, in one `request.read` commit: the
/// attempt finishes `no_answer_in_time` and the read waits in `retry_wait` for its first
/// backoff. Its order's answer then names no order in flight and writes nothing. No command
/// makes a dispatching read due with no order in flight in a run, so the test forgets the
/// orders by hand to drive this defensive branch.
#[test]
fn a_due_read_with_no_order_in_flight_ends_as_its_watchdog() {
    let mut run = Run::new();
    run.setup();
    let (request_id, _, order) = dispatched_read(&mut run);
    run.core().orders.clear();
    run.now = order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS;
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head + 1);
    assert_eq!(run.state(&request_id), RequestState::RetryWait);
    assert_eq!(
        due_of(&mut run, &request_id),
        Some(i64::try_from(run.now + RetryPolicy::PLAN.backoff_ms[0]).unwrap())
    );
    assert_eq!(
        read_outcomes(&mut run, &request_id),
        vec![Some(fabric_storage::ReadOutcome::NoAnswerInTime)]
    );
    let answer = crate::ports::ReadAnswer::Stopped;
    let _ = read_answer(&mut run, &order, answer);
    assert_eq!(
        run.ledger_head(),
        head + 1,
        "an answer of no order was recorded"
    );
    run.verify();
}

/// B.13 and R5-154: a read in `dispatching` that falls due before its order is overdue is made
/// due again at the order's watchdog, in one `request.advance` row; the order stays in flight
/// and its answer still finishes the attempt. No command makes a dispatching read due before
/// its order's watchdog, since `request.dispatch` schedules it at the watchdog and the core's
/// clock does not go back, so the test writes the early due time by hand.
#[test]
fn an_early_due_read_is_rescheduled_to_its_watchdog() {
    let mut run = Run::new();
    run.setup();
    let (request_id, _, order) = dispatched_read(&mut run);
    let watchdog = i64::try_from(order.deadline_ms + ORDER_WATCHDOG_MARGIN_MS).unwrap();
    let reproofs = run
        .core()
        .read(|r| r.request(&request_id))
        .unwrap()
        .expect("the request")
        .reproofs;
    let early = i64::try_from(run.now).unwrap();
    commit_as(
        &mut run,
        "request.advance",
        Actor::broker(),
        Some(&request_id),
        |tx| {
            tx.apply(Mutation::RequestScheduled {
                request_id: request_id.clone(),
                due_at_ms: Some(early),
                reproofs,
            })
        },
    );
    let head = run.ledger_head();
    let out = run.tick();
    assert!(out.jobs.is_empty());
    assert_eq!(run.ledger_head(), head + 1, "one reschedule writes one row");
    assert_eq!(due_of(&mut run, &request_id), Some(watchdog));
    assert_eq!(run.state(&request_id), RequestState::Dispatching);
    assert_eq!(
        run.core().orders.len(),
        1,
        "the reschedule dropped the order"
    );
    let _ = run.tick();
    assert_eq!(run.ledger_head(), head + 1, "the reschedule repeated");

    let _ = read_answer(&mut run, &order, crate::ports::ReadAnswer::Stopped);
    assert_eq!(run.state(&request_id), RequestState::RetryWait);
    assert_eq!(
        read_outcomes(&mut run, &request_id),
        vec![Some(fabric_storage::ReadOutcome::Stopped)]
    );
    run.verify();
}

/// The grant facts a proof of the agent would get of `grant_id` now: (`used`, `ended`).
fn fact_of(run: &mut Run, grant_id: &Id) -> (bool, bool) {
    let now = i64::try_from(run.now).unwrap();
    let core = run.core();
    let activity = &core.activity;
    let facts = core
        .read(|r| {
            let grant = r.grant(grant_id)?.expect("the grant");
            super::facts::grant_facts(r, activity, now, vec![grant])
        })
        .unwrap();
    (facts[0].used, facts[0].ended)
}

/// Writes a one-request grant `grant_id` of the agent whose origin is `origin`, as an
/// approval of `origin` would.
fn one_request_grant_of(run: &mut Run, grant_id: &str, origin: &Id) {
    let epoch = run.core().read(|r| r.counters()).unwrap().revocation_epoch;
    let now = i64::try_from(run.now).unwrap();
    let grant = record(&json!({
        "grant_id": grant_id, "revision": 1, "agent_id": AGENT, "purpose": "",
        "tools": ["fabric_calendar_list"],
        "scope": {"calendars": [], "window": null, "fields": null, "recipients": null,
                  "send_updates": null},
        "term": {"kind": "one_request", "action_digest": format!("sha256:{}", "d".repeat(64))},
        "origin": {"request_id": origin, "approval_digest": format!("sha256:{}", "c".repeat(64))},
        "policy": {"profile_id": "careful", "version": 1},
        "revocation_epoch": epoch,
        "created_at": timestamp(now),
        "ended": null
    }));
    commit_now(run, "owner.decide_request", |tx| {
        tx.apply(Mutation::GrantInserted { grant })
    });
}

/// Writes the release of the held result of the read `read_id` by a new result request of the
/// agent, resting on `grant_id`, as the release commit of `fabric_request_result` writes it:
/// the request, its moves to its fresh proof, the proof, the release and the move to
/// `completed`. That commit also purges the result and ends the read's grant `consumed`; this
/// one leaves both, a state no command makes, so the facts show what the release row alone
/// makes of the grant.
fn release_by_hand(run: &mut Run, read_id: &Id, grant_id: &Id) {
    use fabric_desktop_contracts::agent::Action;
    use fabric_desktop_contracts::common::ToolName;
    use fabric_desktop_contracts::owner::Request;
    use fabric_desktop_contracts::scalar::PositiveCount;
    use fabric_storage::{
        Fence, IdempotencyScope, ProofRecord, ReleaseKind, ReleaseRow, RequestRow,
    };

    use super::plain;
    use super::requests::request_digest_of;

    let release_id = id("request-release");
    let action = Action::from_parts::<serde_json::Error>(
        ToolName::RequestResult,
        json!({"request_id": read_id}),
    )
    .unwrap()
    .unwrap();
    let now = i64::try_from(run.now).unwrap();
    let row = RequestRow {
        request: Request {
            request_id: release_id.clone(),
            revision: PositiveCount::of(1),
            agent_id: id(AGENT),
            tool: ToolName::RequestResult,
            account_id: None,
            received_at: timestamp(now),
            updated_at: timestamp(now),
            request_digest: request_digest_of(&id(AGENT), &action, None),
            status: plain(RequestState::Received).unwrap(),
        },
        action: action.clone(),
        scope: None,
        session_id: None,
        call_id: id("call-release"),
    };
    let core = run.core();
    let mut meta = core.meta(
        "agent.call",
        Actor::agent(id(AGENT)),
        Some(&release_id),
        Some("call-release".to_owned()),
    );
    meta.idempotency = Some((IdempotencyScope::AgentCall, format!("{AGENT}/call-release")));
    core.commit(meta, |tx, _| {
        tx.apply(Mutation::RequestInserted {
            row,
            due_at_ms: None,
        })
    })
    .unwrap();
    let held = core
        .read(|r| r.held_result_of(read_id))
        .unwrap()
        .expect("the read holds its result");
    let meta = core.meta("request.release", Actor::broker(), Some(&release_id), None);
    core.commit(meta, |tx, cx| {
        for state in [
            RequestState::Validating,
            RequestState::ProvingClassification,
            RequestState::Allowed,
            RequestState::ProvingFreshPermit,
        ] {
            let _ = move_request(tx, cx, &release_id, plain(state)?, None)?;
        }
        let counters = tx.read().counters()?;
        let report: ProofReport = record(&json!({
            "proof_id": "proof-release", "request_id": release_id,
            "purpose": "fresh_permit", "outcome": "permit", "failing_rule": null,
            "rule_verdicts": [], "isabelle_version": "Isabelle2025",
            "theory_hash": format!("sha256:{}", "a".repeat(64)),
            "context_digest": format!("sha256:{}", "b".repeat(64)),
            "action_digest": action.digest(),
            "started_at": timestamp(now), "elapsed_ms": 10
        }));
        tx.apply(Mutation::ProofRecorded {
            proof: ProofRecord {
                report,
                prover: ProverKind::Isabelle,
                ruling: None,
                authorizing_grants: vec![grant_id.clone()],
                undecided_reason: None,
                fence: Fence {
                    pause_epoch: counters.pause_epoch,
                    revocation_epoch: counters.revocation_epoch,
                    event_revision: None,
                },
                check_theory_text: None,
            },
            at_ms: now,
        })?;
        tx.apply(Mutation::ResultReleased {
            release: ReleaseRow {
                release_id: id("release-1"),
                request_id: release_id.clone(),
                subject_request_id: read_id.clone(),
                agent_id: id(AGENT),
                kind: ReleaseKind::Events,
                proof_id: id("proof-release"),
                grant_ids: vec![grant_id.clone()],
                held_result_id: Some(held.row.held_result_id.clone()),
                result_digest: None,
                released_at_ms: now,
            },
        })?;
        let _ = move_request(tx, cx, &release_id, plain(RequestState::Completed)?, None)?;
        Ok(())
    })
    .unwrap();
}

/// B.7.1, B.7.2 and R5-158: `grant_facts` says `used` and `ended` of a one-request grant by its
/// origin. A read's grant is neither while the read is in flight, and neither once the read is
/// `reconciled` with its held result; a `releases` row that names the read makes it both. A
/// change's grant is neither while the change is dispatched, and both once it is applied and
/// settled. A list's grant is neither while the list is proved, and both once it completed.
/// No command makes a one-request grant whose list completes (a list approved through a card is
/// cancelled, BD5), so that grant is written by hand. The read's release is written by
/// `release_by_hand` without its purge and grant end, a state no command makes, so `used` is
/// shown to come from the releases row alone.
#[test]
fn grant_facts_say_used_for_a_read_a_change_and_a_list() {
    let mut run = Run::new();
    run.setup();

    // A read.
    let (read_id, read_grant, order) = dispatched_read(&mut run);
    assert_eq!(fact_of(&mut run, &read_grant), (false, false));
    let events = record(
        &json!({"kind": "events", "observed_at": "2026-11-27T00:00:00.000Z",
                                "events": []}),
    );
    let answer = crate::ports::ReadAnswer::Done {
        result: events,
        spans: Vec::new(),
    };
    let _ = read_answer(&mut run, &order, answer);
    assert_eq!(run.state(&read_id), RequestState::Reconciled);
    assert_eq!(fact_of(&mut run, &read_grant), (false, false));
    release_by_hand(&mut run, &read_id, &read_grant);
    assert_eq!(fact_of(&mut run, &read_grant), (true, true));

    // A change.
    let change_id = run.pending();
    let (change_grant, fresh) = run.approve(&change_id, DurationKind::OneRequest);
    let out = run.prove(done(&fresh, "permit", &[&change_grant]));
    let dispatch = orders(&out).remove(0);
    assert_eq!(fact_of(&mut run, &change_grant), (false, false));
    let _ = run.attempt(&dispatch, applied(&dispatch));
    assert_eq!(run.state(&change_id), RequestState::Reconciled);
    assert_eq!(fact_of(&mut run, &change_grant), (true, true));

    // A list.
    let out = run.call(1, "call-list", "fabric_calendar_list", json!({}));
    let list_id = request_of(&out, "call-list");
    let classification = job(&out, &list_id, ProofPurpose::Classification);
    let enrollment = classification
        .facts
        .grants
        .iter()
        .find(|g| g.grant.origin.request_id().is_none())
        .expect("the seeded list grant is offered")
        .grant
        .grant_id
        .clone();
    let out = run.prove(done(&classification, "permit", &[&enrollment]));
    let fresh = job(&out, &list_id, ProofPurpose::FreshPermit);
    one_request_grant_of(&mut run, "grant-list", &list_id);
    let list_grant = id("grant-list");
    assert_eq!(fact_of(&mut run, &list_grant), (false, false));
    let _ = run.prove(done(&fresh, "permit", &[&enrollment]));
    assert_eq!(run.state(&list_id), RequestState::Completed);
    assert_eq!(fact_of(&mut run, &list_grant), (true, true));
    run.verify();
}

/// A `fabric_calendar_availability` of the day on `CALENDAR`, asked to the owner, approved for
/// one request and dispatched; returns the request, its grant and its order.
fn dispatched_availability(run: &mut Run) -> (Id, Id, crate::ports::ReadOrder) {
    run.calls += 1;
    let call_id = format!("call-{}", run.calls);
    let out = run.call(
        1,
        &call_id,
        "fabric_calendar_availability",
        json!({"account_id": ACCOUNT, "calendar_ids": [CALENDAR],
               "window": {"start": "2026-11-27T00:00:00.000Z", "end": "2026-11-28T00:00:00.000Z"},
               "task": "Find a free hour."}),
    );
    let request_id = request_of(&out, &call_id);
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let _ = run.prove(done(&classification, "need_approval", &[]));
    let (grant, fresh) = run.approve(&request_id, DurationKind::OneRequest);
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    let order = read_orders(&out).remove(0);
    assert_eq!(run.state(&request_id), RequestState::Dispatching);
    (request_id, grant, order)
}

/// Writes the storing commit of the dispatched read `read_id` by hand, as `request.read` writes
/// it for a fitting answer (B.3.4): the attempt finished `held`, the held result of `kind` with
/// `content` as its payload, and the two moves to `reconciled`; the read's work in memory, its
/// order in flight included, ends with it. The caller chooses a payload no provider answer can
/// make.
fn store_by_hand(run: &mut Run, read_id: &Id, kind: fabric_storage::ReleaseKind, content: &str) {
    use fabric_storage::{HeldResultRow, ReadOutcome};

    use super::observe::evidence_digest;
    use super::reads::finish_read;

    let raw_now = run.now;
    let now = i64::try_from(raw_now).unwrap();
    let core = run.core();
    let _ = core.now_ms(raw_now);
    let meta = core.meta("request.read", Actor::broker(), Some(read_id), None);
    core.commit(meta, |tx, cx| {
        let _ = finish_read(tx, cx, read_id, ReadOutcome::Held)?;
        let held_result_id = id("held-planted");
        tx.apply(Mutation::HeldResultStored {
            held: HeldResultRow {
                held_result_id: held_result_id.clone(),
                request_id: read_id.clone(),
                agent_id: id(AGENT),
                account_id: id(ACCOUNT),
                kind,
                bytes: u64::try_from(content.len()).unwrap(),
                stored_at_ms: now,
                purge_due_at_ms: now + crate::broker::HELD_RESULT_LIFETIME_MS,
            },
        })?;
        tx.put_held_payload(
            &held_result_id,
            &evidence_digest(content)?,
            content.as_bytes(),
        )?;
        advance(tx, cx, read_id, Event::ReadStored, None, None)?;
        advance(tx, cx, read_id, Event::ReadStored, None, None)?;
        cx.after.end(read_id.clone());
        Ok(())
    })
    .unwrap();
    assert_eq!(run.state(read_id), RequestState::Reconciled);
}

/// A result request for `target` whose classification Isabelle permits on `grant`; returns the
/// request and its fresh proof. The call waits.
fn permitted_release(run: &mut Run, target: &Id, grant: &Id) -> (Id, ProofJob) {
    run.calls += 1;
    let call_id = format!("call-{}", run.calls);
    let out = run.call(
        1,
        &call_id,
        "fabric_request_result",
        json!({"request_id": target}),
    );
    let request_id = request_of(&out, &call_id);
    assert!(out.agent.is_empty(), "the call waits");
    let classification = job(&out, &request_id, ProofPurpose::Classification);
    let out = run.prove(done(&classification, "permit", &[grant]));
    assert!(out.agent.is_empty(), "the call waits");
    let fresh = job(&out, &request_id, ProofPurpose::FreshPermit);
    (request_id, fresh)
}

/// The undecided cause stored on the request's latest move.
fn undecided_cause_of(run: &Run, request_id: &Id) -> String {
    raw_connection(run)
        .query_row(
            "SELECT json_extract(m.value, '$.undecided_cause') \
             FROM ledger AS l, json_each(l.payload, '$.mutations') AS m \
             WHERE l.correlation_id = ?1 AND json_extract(m.value, '$.op') = 'request_moved' \
             AND json_extract(m.value, '$.status.state') = 'undecided' \
             ORDER BY l.seq DESC LIMIT 1",
            [request_id.as_str()],
            |row| row.get(0),
        )
        .unwrap()
}

/// Asserts that the release `request_id` ended `undecided` with `cause` in one `request.release`
/// commit after `head` that writes the proof, the relied grants and the move, and that nothing
/// was released, purged or ended: the read `read_id` keeps its payload and `grant` is live.
fn assert_released_nothing(
    run: &mut Run,
    head: u64,
    request_id: &Id,
    cause: &str,
    read_id: &Id,
    grant: &Id,
) {
    assert_eq!(run.ledger_head(), head + 1);
    assert_eq!(
        ledger_row(run, head + 1),
        (
            "request.release".to_owned(),
            vec![
                "proof_recorded".to_owned(),
                "relied_grant_set".to_owned(),
                "request_moved".to_owned(),
            ]
        )
    );
    assert_eq!(run.state(request_id), RequestState::Undecided);
    assert_eq!(undecided_cause_of(run, request_id), cause);
    let releases: i64 = raw_connection(run)
        .query_row("SELECT COUNT(*) FROM releases", [], |row| row.get(0))
        .unwrap();
    assert_eq!(releases, 0);
    let held = run
        .core()
        .read(|r| r.held_result_of(read_id))
        .unwrap()
        .unwrap();
    assert!(held.purged.is_none());
    let payload = run
        .core()
        .read(|r| r.held_payload(&held.row.held_result_id))
        .unwrap();
    assert!(payload.is_some());
    let live = run.core().read(|r| r.grant(grant)).unwrap().unwrap();
    assert!(live.ended.is_none());
}

/// R5-170, K-22: a held result whose answer would pass the frame bound is not released. The
/// release request's fresh Permit is handled in a `request.release` commit that writes the
/// proof, the relied grants and the move to `undecided` (`result_too_large`), and no release
/// row: nothing is purged and the read's grant stays live. Its call is answered with that
/// state and no result. No provider answer can make such a result: the storing check refuses a
/// read past `MAX_READ_RESULT_BYTES`, which leaves room for the largest answer in a frame. So
/// the read is dispatched through the core and its storing commit is written by hand with a
/// payload past the frame bound.
#[test]
fn a_held_result_too_large_for_one_frame_is_not_released() {
    let mut run = Run::new();
    run.setup();
    let (read_id, grant, _) = dispatched_availability(&mut run);
    let interval = json!({"calendar_id": CALENDAR, "start": "2026-11-27T09:00:00.000Z",
                          "end": "2026-11-27T10:00:00.000Z"});
    let busy: Vec<Value> = (0..13_000).map(|_| interval.clone()).collect();
    let content = fabric_desktop_contracts::canonical(&json!({
        "kind": "availability", "observed_at": "2026-11-27T00:00:00.000Z", "busy": busy
    }));
    assert!(content.len() > fabric_desktop_contracts::MAX_FRAME_BYTES);
    store_by_hand(
        &mut run,
        &read_id,
        fabric_storage::ReleaseKind::Availability,
        &content,
    );
    let (release, fresh) = permitted_release(&mut run, &read_id, &grant);
    let head = run.ledger_head();
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    assert_released_nothing(
        &mut run,
        head,
        &release,
        "result_too_large",
        &read_id,
        &grant,
    );
    assert_eq!(out.agent.len(), 1);
    let reply = out.agent[0].frame.to_value();
    assert_eq!(reply["result"]["request"]["status"]["state"], "undecided");
    assert_eq!(reply["result"]["result"], Value::Null);
    run.verify();
}

/// R5-169, N-10: a held payload that decodes to a result of another kind than its held row's is
/// not held. The release request's fresh Permit is handled in a `request.release` commit that
/// ends it `undecided` (`result_not_held`) with no release row; nothing is purged and the read's
/// grant stays live. No provider answer can make such a payload: the storing check refuses a
/// result of another kind than the read's tool (B.3.4 step 2.1), so the read is dispatched
/// through the core and its storing commit is written by hand with an events payload for an
/// availability read.
#[test]
fn a_held_payload_of_another_kind_is_not_held() {
    let mut run = Run::new();
    run.setup();
    let (read_id, grant, _) = dispatched_availability(&mut run);
    let content = fabric_desktop_contracts::canonical(&json!({
        "kind": "events", "observed_at": "2026-11-27T00:00:00.000Z", "events": []
    }));
    store_by_hand(
        &mut run,
        &read_id,
        fabric_storage::ReleaseKind::Availability,
        &content,
    );
    let (release, fresh) = permitted_release(&mut run, &read_id, &grant);
    let head = run.ledger_head();
    let out = run.prove(done(&fresh, "permit", &[&grant]));
    assert_released_nothing(
        &mut run,
        head,
        &release,
        "result_not_held",
        &read_id,
        &grant,
    );
    assert_eq!(out.agent.len(), 1);
    assert_eq!(
        out.agent[0].frame.to_value()["result"]["result"],
        Value::Null
    );
    run.verify();
}

/// How the session of Q4 ends.
#[derive(Clone, Copy, Debug)]
enum SessionEnd {
    /// The agent's connection closes.
    Disconnect,
    /// The session is idle for `SESSION_IDLE_MS`: a tick one millisecond earlier ends nothing.
    IdleTimeout,
    /// The broker quits and starts again.
    QuitAndRestart,
}

/// Q4 of B.16.1 in the three ways its row names, `end` each time. No command makes a session
/// grant for a read: a read's card proposes `one_request` and `decide_request` refuses a longer
/// duration (R5-157). A grant written with the broker stopped can never be valid either: a
/// session id is made only by a connect in a running broker, and every start ends every live
/// session and its grants. So this test writes the grant in one commit of its own in a running
/// core, naming the live session (R5-187). The grant's window contains the read's, because a
/// grant with no window covers no read. The scan of the whole store for the other rows of
/// B.16.1 is in `tests/q10.rs`.
///
/// The read of a random title rests on the session grant, its proofs answered as the theory
/// would with that grant as the authorizing grant, until it is `reconciled` with its result
/// held. Then the session ends, which ends the grant with the session's reason. On a new
/// session the result request's classification is offered no live grant, so the theory needs
/// approval and the request ends `undecided` with no card, and a status call on it carries a
/// null result. No `releases` row names the read, the held result is kept with its payload, and
/// no agent frame or owner notice of any step carries a result or the title.
fn q04_session_ended(end: SessionEnd) {
    let title = crate::ids::new_id("q04").as_str().to_owned();
    let mut run = Run::new();
    run.setup();
    let origin = run.pending();
    let session = run
        .core()
        .read(|r| r.live_session(&id(AGENT)))
        .unwrap()
        .expect("the agent's live session")
        .session_id;
    let epoch = run.core().read(|r| r.counters()).unwrap().revocation_epoch;
    let now = i64::try_from(run.now).unwrap();
    let grant_id = id("grant-session");
    let grant = record(&json!({
        "grant_id": grant_id, "revision": 1, "agent_id": AGENT,
        "purpose": "See what is on Friday.",
        "tools": ["fabric_calendar_read"],
        "scope": {"calendars": [{"account_id": ACCOUNT, "calendar_id": CALENDAR}],
                  "window": {"start": "2026-11-27T00:00:00.000Z", "end": "2026-11-28T00:00:00.000Z"},
                  "fields": ["title"], "recipients": null, "send_updates": null},
        "term": {"kind": "session", "session_id": session},
        "origin": {"request_id": origin, "approval_digest": format!("sha256:{}", "c".repeat(64))},
        "policy": {"profile_id": "careful", "version": 1},
        "revocation_epoch": epoch,
        "created_at": timestamp(now),
        "ended": null
    }));
    let head = run.ledger_head();
    commit_now(&mut run, "owner.decide_request", |tx| {
        tx.apply(Mutation::GrantInserted { grant })
    });
    assert_eq!(
        ledger_row(&run, head + 1),
        (
            "owner.decide_request".to_owned(),
            vec!["grant_inserted".to_owned()]
        )
    );

    // The read rests on the session grant.
    let out = run.call(
        1,
        "call-read",
        "fabric_calendar_read",
        json!({"account_id": ACCOUNT, "calendar_ids": [CALENDAR],
               "window": {"start": "2026-11-27T00:00:00.000Z", "end": "2026-11-28T00:00:00.000Z"},
               "fields": ["title"], "task": "See what is on Friday."}),
    );
    let read_id = request_of(&out, "call-read");
    let classification = job(&out, &read_id, ProofPurpose::Classification);
    assert!(offered(&classification).contains(&(grant_id.as_str().to_owned(), false)));
    let out = run.prove(done(&classification, "permit", &[&grant_id]));
    let fresh = job(&out, &read_id, ProofPurpose::FreshPermit);
    assert!(offered(&fresh).contains(&(grant_id.as_str().to_owned(), false)));
    let out = run.prove(done(&fresh, "permit", &[&grant_id]));
    let order = read_orders(&out).remove(0);
    let events = record(&json!({
        "kind": "events", "observed_at": "2026-11-27T00:00:00.000Z",
        "events": [{
            "event_id": "event-q04", "revision": "1", "calendar_id": CALENDAR,
            "fabric_created": false, "occurrence": null, "time": null, "title": title,
            "location": null, "description": null, "attendees": null, "organizer": null,
            "own_response": null
        }]
    }));
    let nine = 1_795_770_000_000;
    let answer = crate::ports::ReadAnswer::Done {
        result: events,
        spans: vec![crate::ports::ReadSpan::Timed {
            start_ms: nine,
            end_ms: nine + 3_600_000,
        }],
    };
    let _ = read_answer(&mut run, &order, answer);
    assert_eq!(run.state(&read_id), RequestState::Reconciled);
    let held = run
        .core()
        .read(|r| r.held_result_of(&read_id))
        .unwrap()
        .expect("the read holds its result");
    let payload = run
        .core()
        .read(|r| r.held_payload(&held.row.held_result_id))
        .unwrap()
        .expect("the held payload");
    assert!(String::from_utf8_lossy(&payload).contains(&title));

    // The session ends.
    let reason = match end {
        SessionEnd::Disconnect => {
            let input = AgentInput::Disconnect {
                connection: ConnectionId(1),
            };
            let _ = run.step(|core| core.agent(input).unwrap());
            GrantEndReason::SessionDisconnected
        }
        SessionEnd::IdleTimeout => {
            // The agent's last call was at the current clock. One millisecond short of the
            // idle time the session and its grant stay; at the idle time one tick ends both.
            let idle = crate::broker::SESSION_IDLE_MS.unsigned_abs();
            run.now += idle - 1;
            let _ = run.tick();
            assert_eq!(
                run.core()
                    .read(|r| r.grant(&grant_id))
                    .unwrap()
                    .unwrap()
                    .ended,
                None
            );
            assert_eq!(run.core().read(|r| r.live_sessions()).unwrap().len(), 1);
            run.now += 1;
            let _ = run.tick();
            GrantEndReason::SessionIdleTimeout
        }
        SessionEnd::QuitAndRestart => {
            run.core().quit().unwrap();
            let out = run.core().take_outbox();
            run.hear(&out);
            run.core = None;
            let (core, opened) = Core::open(
                &mut testing::opener(&run.dir),
                crate::broker::Settings::cd_w04("test".to_owned()),
                testing::isabelle(),
                run.now,
            )
            .unwrap_or_else(|_| panic!("the core opens again"));
            run.core = Some(core);
            let out = Outbox {
                notices: opened.notices,
                ..Outbox::default()
            };
            run.hear(&out);
            GrantEndReason::AppQuit
        }
    };
    let ended = run
        .core()
        .read(|r| r.grant(&grant_id))
        .unwrap()
        .unwrap()
        .ended;
    assert_eq!(ended.map(|e| e.reason), Some(reason), "{end:?}");
    assert!(run.core().read(|r| r.live_sessions()).unwrap().is_empty());

    // A new session asks for the result.
    let _ = run.connect(2, AGENT);
    let out = run.call(
        2,
        "call-result",
        "fabric_request_result",
        json!({"request_id": read_id}),
    );
    let release = request_of(&out, "call-result");
    let classification = job(&out, &release, ProofPurpose::Classification);
    // No block rule fires, so need_approval is what the theory answers.
    assert!(classification.facts.result_held, "{end:?}");
    assert!(!classification.facts.paused, "{end:?}");
    assert!(
        classification.facts.connected.contains(&id(ACCOUNT)),
        "{end:?}"
    );
    assert!(
        offered(&classification).iter().all(|(_, ended)| *ended),
        "{end:?}: a live grant was offered: {:?}",
        offered(&classification)
    );
    let _ = run.prove(done(&classification, "need_approval", &[]));
    assert_eq!(run.state(&release), RequestState::Undecided, "{end:?}");
    let card = run
        .core()
        .read(|r| r.request(&release))
        .unwrap()
        .expect("the result request")
        .card;
    assert!(card.is_none(), "{end:?}: the result request has a card");
    let out = run.call(
        2,
        "status-after",
        "fabric_request_status",
        json!({"request_id": release}),
    );
    assert_eq!(out.agent.len(), 1, "{end:?}");
    let status = out.agent[0].frame.to_value();
    assert_eq!(
        status["result"]["request"]["status"]["state"],
        json!("undecided"),
        "{end:?}"
    );
    assert!(
        status["result"]
            .as_object()
            .is_some_and(|answer| answer.get("result") == Some(&Value::Null)),
        "{end:?}: the status answer carries a result: {status}"
    );
    let releases: i64 = raw_connection(&run)
        .query_row(
            "SELECT COUNT(*) FROM releases WHERE subject_request_id = ?1",
            [read_id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(releases, 0, "{end:?}");
    let kept = run
        .core()
        .read(|r| r.held_result_of(&read_id))
        .unwrap()
        .expect("the held result");
    assert!(kept.purged.is_none(), "{end:?}");
    let payload = run
        .core()
        .read(|r| r.held_payload(&kept.row.held_result_id))
        .unwrap();
    assert!(payload.is_some(), "{end:?}");
    assert!(
        run.said.iter().any(|f| f["id"] == json!("call-result")),
        "{end:?}: the result call was answered"
    );
    for frame in &run.said {
        assert!(
            frame["result"].get("result").is_none_or(Value::is_null),
            "{end:?}: a frame carries a result: {frame}"
        );
        assert!(
            !frame.to_string().contains(&title),
            "{end:?}: a frame holds the title: {frame}"
        );
    }
    run.verify();
}

/// Q4 of B.16.1, a read under a session grant: once the session ended by a disconnect, by the
/// idle timeout, or by a quit and a restart, the result request releases nothing
/// (`q04_session_ended`).
#[test]
fn q04_a_read_under_a_session_grant_releases_nothing_once_the_session_ended() {
    for end in [
        SessionEnd::Disconnect,
        SessionEnd::IdleTimeout,
        SessionEnd::QuitAndRestart,
    ] {
        q04_session_ended(end);
    }
}

/// Agents the owner added (C.2, C.3.5; rulings R6-13 to R6-20). The owner's `add_agent` and
/// `approve_agent` and the handshake's key proof make these agents through their own paths, and
/// a session starts by the handshake, and `remove_agent` removes them. A test that needs a
/// removal `remove_agent` cannot make writes it by hand and says why in its doc comment.
mod enrolled {
    use ed25519_dalek::{Signer, SigningKey};
    use fabric_desktop_contracts::owner::Change;
    use fabric_desktop_contracts::pairing_code;
    use fabric_desktop_contracts::scalar::{Nonce, PublicKey};
    use fabric_storage::{
        Counter, EnrollmentRow, EnrollmentState, PurgeCause, SessionEndReason, WriteTx,
    };

    use super::*;
    use crate::service::epochs;
    use crate::service::sessions::{agent_view, end_session, revision_of, widest_agent};
    use crate::service::{Cx, invariant};

    /// The key of the seed whose 32 bytes are all `n`.
    fn signing_key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    /// The public key of [`signing_key`] `n`, as the contract writes it.
    fn test_key(n: u8) -> PublicKey {
        PublicKey::new(format!(
            "ed25519:{}",
            fabric_desktop_contracts::digest::hex(&signing_key(n).verifying_key().to_bytes())
        ))
        .unwrap()
    }

    /// One commit of `operation_type` by `actor` at the run's time, with no pump around it.
    fn commit_by(
        run: &mut Run,
        operation_type: &'static str,
        actor: Actor,
        f: impl FnOnce(&mut WriteTx<'_>, &mut Cx<'_>) -> Result<(), StoreFault>,
    ) {
        let now = run.now;
        let core = run.core();
        let _ = core.now_ms(now);
        let meta = core.meta(operation_type, actor, None, None);
        core.commit(meta, f).unwrap();
    }

    /// The agent notice of `agent_id` as its two rows show it now.
    fn notify_agent(
        tx: &mut WriteTx<'_>,
        cx: &mut Cx<'_>,
        agent_id: &Id,
    ) -> Result<(), StoreFault> {
        let view =
            agent_view(&tx.read(), cx.activity, agent_id)?.ok_or(invariant("the agent exists"))?;
        tx.notify(Change::Agent(view)).map(|_| ())
    }

    fn enrollment(tx: &WriteTx<'_>, agent_id: &Id) -> Result<EnrollmentRow, StoreFault> {
        tx.read()
            .enrollment(agent_id)?
            .ok_or(invariant("the enrollment exists"))
    }

    /// `add_agent` of `name` for the client `claude_code`; returns the new agent's id.
    fn add(run: &mut Run, name: &str) -> String {
        let answer = owner_command(
            run,
            OwnerMethod::AddAgent,
            json!({"registered_name": name, "client": "claude_code"}),
        );
        answer["result"]["agent"]["agent_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{answer}"))
            .to_owned()
    }

    /// One raw line of `connection`, in its own step.
    fn line(run: &mut Run, connection: u64, frame_id: &str, method: &str, params: Value) -> Outbox {
        let line = serde_json::to_vec(&json!({"protocol": "fabric-desktop/1", "id": frame_id,
                                               "method": method, "params": params}))
        .unwrap();
        let input = AgentInput::Line {
            connection: ConnectionId(connection),
            line,
        };
        run.step(|core| core.agent(input).unwrap())
    }

    /// The handshake of `agent` with the key of seed `n` on `connection`: the hello, then the
    /// proof of its challenge; returns the answer to the proof.
    fn handshake(run: &mut Run, agent: &str, n: u8, connection: u64) -> Value {
        let out = line(
            run,
            connection,
            "hello-1",
            "agent_hello",
            json!({"schema_version": fabric_desktop_contracts::SCHEMA_VERSION,
                   "enrollment_id": agent, "public_key": test_key(n)}),
        );
        let nonce = out.agent[0].frame.to_value()["result"]["broker_nonce"]
            .as_str()
            .unwrap()
            .to_owned();
        let text = fabric_desktop_contracts::handshake::handshake_text(
            fabric_desktop_contracts::SCHEMA_VERSION,
            &id(agent),
            &test_key(n),
            &Nonce::new(nonce).unwrap(),
        );
        let signature =
            fabric_desktop_contracts::digest::hex(&signing_key(n).sign(text.as_bytes()).to_bytes());
        let out = line(
            run,
            connection,
            "prove-1",
            "agent_prove",
            json!({"signature": signature}),
        );
        assert_eq!(out.agent.len(), 1, "{:?}", out.agent.len());
        out.agent[0].frame.to_value()
    }

    /// The key proof of the waiting `agent` with the key of seed `n`, on a connection of its own
    /// that then disconnects.
    fn prove(run: &mut Run, agent: &str, n: u8) {
        run.calls += 1;
        let connection = 10_000 + run.calls;
        let answer = handshake(run, agent, n, connection);
        assert_eq!(answer["result"]["enrollment"], json!("pending"), "{answer}");
        let _ = run.step(|core| {
            core.agent(AgentInput::Disconnect {
                connection: ConnectionId(connection),
            })
            .unwrap();
        });
    }

    /// `approve_agent` of `agent` at its revision with the pairing code it shows.
    fn approve(run: &mut Run, agent: &str) {
        let shown = agent_of(run, agent);
        let answer = owner_command(
            run,
            OwnerMethod::ApproveAgent,
            json!({"agent_id": agent, "expected_revision": shown["revision"],
                   "pairing_code": shown["pairing_code"]}),
        );
        assert!(answer.get("result").is_some(), "{answer}");
    }

    /// An agent added as `name`, its key of seed `n` proved, and approved; returns its id.
    pub(super) fn approved(run: &mut Run, name: &str, n: u8) -> String {
        let agent = add(run, name);
        prove(run, &agent, n);
        approve(run, &agent);
        agent
    }

    /// The session of the approved `agent`, whose key is of seed `n`, by its handshake on
    /// `connection`, which the proof binds.
    fn session(run: &mut Run, agent: &str, n: u8, connection: u64) {
        let answer = handshake(run, agent, n, connection);
        assert_eq!(
            answer["result"]["enrollment"],
            json!("approved"),
            "{answer}"
        );
        assert!(
            run.core()
                .connections
                .contains_key(&ConnectionId(connection))
        );
    }

    /// `owner.remove_agent` as `remove_agent` writes it but for its third and fourth steps: the
    /// session ends, then every live grant of the agent, `agent_removed`; one raise of
    /// `revocation_epoch` when no grant ended; the removal and the last notice. The agent's
    /// open requests are left as they are. No command makes this state: `remove_agent` cancels
    /// every request the provider has not been handed in the same commit.
    fn remove_by_hand(run: &mut Run, agent: &str) {
        let agent_id = id(agent);
        commit_by(run, "owner.remove_agent", Actor::owner(), |tx, cx| {
            if let Some(live) = tx.read().live_session(&agent_id)? {
                let _ = end_session(tx, cx, &live.session_id, SessionEndReason::AgentRemoved)?;
            }
            let live: Vec<Id> = tx
                .read()
                .grants_of_agent(&agent_id)?
                .into_iter()
                .filter(|g| g.ended.is_none())
                .map(|g| g.grant_id)
                .collect();
            let mut ended = false;
            for grant_id in live {
                ended |= end_grant(tx, cx, &grant_id, GrantEndReason::AgentRemoved)?.is_some();
            }
            if !ended {
                let _ = epochs::raise(tx, Counter::RevocationEpoch)?;
            }
            let mut e = enrollment(tx, &agent_id)?;
            e.revision += 1;
            e.state = EnrollmentState::Removed;
            e.removed_at_ms = Some(cx.now_ms);
            tx.apply(Mutation::EnrollmentPut { enrollment: e })?;
            notify_agent(tx, cx, &agent_id)
        });
    }

    /// Sets the enrollment of `agent` removed in the database itself, with its session and its
    /// grants left as they are: a state no commit can make, since the store refuses a removal
    /// that leaves a live grant or a live session, and `remove_agent` ends both in its commit.
    /// The ledger does not hold this change, so a test that makes it does not replay the store.
    fn removed_by_sql(run: &Run, agent: &str) {
        let changed = raw_connection(run)
            .execute(
                "UPDATE enrollments SET state = 'removed', \
                 record = json_set(record, '$.state', 'removed', '$.removed_at_ms', ?2) \
                 WHERE enrollment_id = ?1",
                rusqlite::params![agent, i64::try_from(run.now).unwrap()],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }

    /// The snapshot as the owner reads it.
    fn snapshot(run: &mut Run) -> Value {
        let frame = crate::owner::views::snapshot(run.core(), id("snapshot")).unwrap();
        frame.to_value()["result"].clone()
    }

    /// The agent `agent` of the snapshot.
    fn agent_of(run: &mut Run, agent: &str) -> Value {
        snapshot(run)["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["agent_id"] == json!(agent))
            .unwrap_or_else(|| panic!("{agent} is not in the snapshot"))
            .clone()
    }

    /// The ids of the snapshot's agents, in its order.
    fn snapshot_ids(run: &mut Run) -> Vec<String> {
        snapshot(run)["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["agent_id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// One owner request of `method` with `params` and a fresh id.
    fn owner_request(
        run: &mut Run,
        method: OwnerMethod,
        params: Value,
    ) -> fabric_desktop_contracts::owner::OwnerRequest {
        run.calls += 1;
        let line = serde_json::to_vec(&json!({"protocol": "fabric-desktop/1",
            "id": format!("command-{}", run.calls), "method": method.as_str(), "params": params}))
        .unwrap();
        let Ok(Frame::OwnerRequest(request)) =
            fabric_desktop_contracts::decode(Entry::OwnerRequest, &line)
        else {
            panic!("not an owner request");
        };
        request
    }

    /// `remove_agent` of `agent` at the revision the snapshot shows, through the owner's own
    /// path, as its answer.
    pub(super) fn remove(run: &mut Run, agent: &str) -> Value {
        let revision = agent_of(run, agent)["revision"].clone();
        owner_command(
            run,
            OwnerMethod::RemoveAgent,
            json!({"agent_id": agent, "expected_revision": revision}),
        )
    }

    /// `remove_agent` of `agent` as the broker answers an owner line: the command, then due
    /// work and the held answers, with no due work before it, so a request left in `queued`
    /// is still there; returns the answer and the step's outbox, the command's notices first.
    fn remove_out(run: &mut Run, agent: &str) -> (Value, Outbox) {
        let revision = agent_of(run, agent)["revision"].clone();
        let request = owner_request(
            run,
            OwnerMethod::RemoveAgent,
            json!({"agent_id": agent, "expected_revision": revision}),
        );
        let now = run.now;
        let core = run.core();
        let _ = core.now_ms(now);
        let (notices, answer) = crate::owner::dedup::command(core, &request).unwrap();
        core.pump().unwrap();
        core.wake_held().unwrap();
        let mut out = core.take_outbox();
        out.notices.splice(0..0, notices);
        run.hear(&out);
        (answer.to_value(), out)
    }

    /// One owner command through the owner's own path, as its answer.
    fn owner_command(run: &mut Run, method: OwnerMethod, params: Value) -> Value {
        let request = owner_request(run, method, params);
        let now = run.now;
        let core = run.core();
        let _ = core.now_ms(now);
        let (_, answer) = crate::owner::dedup::command(core, &request).unwrap();
        let _ = core.take_outbox();
        answer.to_value()
    }

    /// The contract revision of `agent` from its two rows.
    fn rows_revision(run: &mut Run, agent: &str) -> u64 {
        let view = run
            .core()
            .read(|r| r.agent_view(&id(agent)))
            .unwrap()
            .expect("the agent");
        revision_of(&view)
    }

    fn time_of(ms: Option<i64>) -> Value {
        ms.map_or(Value::Null, |ms| json!(timestamp(ms)))
    }

    /// C.2.1 for the four kinds of agent (ct01, ct33 for a seeded agent): a pending agent
    /// before and after its key proof, an approved agent with and without a session, a removed
    /// agent removed after its approval and one removed while pending, and a seeded agent. The
    /// revision is the sum of the two rows' revisions, the client is null only for the seeded
    /// agent, the pairing code is the code of the stored key, and the times are the rows'. The
    /// view of one agent equals its entry in the snapshot, and no record encodes longer than
    /// the widest form the owner's budget counts for it. `add_agent`, the handshake's key proof
    /// and `approve_agent` make the agents, the handshake the session and `remove_agent` each
    /// removal.
    #[test]
    fn the_agent_record_follows_its_two_rows() {
        let mut run = Run::new();
        run.seed(&[AGENT], Vec::new());
        run.now += 1_000;
        let pending_id = add(&mut run, "Pending");
        run.now += 1_000;
        let keyed_id = add(&mut run, "Keyed");
        run.now += 1_000;
        prove(&mut run, &keyed_id, 1);
        run.now += 1_000;
        let approved_id = approved(&mut run, "Approved", 2);
        run.now += 1_000;
        let removed_id = approved(&mut run, "Removed", 3);
        run.now += 1_000;
        remove(&mut run, &removed_id);
        let withdrawn_id = add(&mut run, "Withdrawn");
        run.now += 1_000;
        remove(&mut run, &withdrawn_id);

        let rows = |run: &mut Run, agent: &str| {
            run.core()
                .read(|r| r.agent_view(&id(agent)))
                .unwrap()
                .expect("the agent")
        };
        for agent in [
            AGENT,
            pending_id.as_str(),
            keyed_id.as_str(),
            approved_id.as_str(),
            removed_id.as_str(),
            withdrawn_id.as_str(),
        ] {
            let view = agent_of(&mut run, agent);
            let core = run.core();
            let one = core
                .read(|r| agent_view(r, core.activity(), &id(agent)))
                .unwrap()
                .expect("the agent");
            assert_eq!(serde_json::to_value(one).unwrap(), view, "{agent}");
            assert_within_widest(&mut run, agent, &view);
            assert_eq!(view["revision"], json!(rows_revision(&mut run, agent)));
            assert_eq!(view["session"], Value::Null, "{agent}");
            assert_eq!(view["paused"], json!(false), "{agent}");
        }

        let seeded = agent_of(&mut run, AGENT);
        let row = rows(&mut run, AGENT).agent.unwrap();
        assert_eq!(seeded["revision"], json!(1));
        assert_eq!(seeded["client"], Value::Null);
        assert_eq!(seeded["enrollment"], json!("approved"));
        assert_eq!(seeded["pairing_code"], Value::Null);
        assert_eq!(seeded["added_at"], time_of(Some(row.enrolled_at_ms)));
        assert_eq!(seeded["approved_at"], time_of(Some(row.enrolled_at_ms)));
        assert_eq!(seeded["key_proven_at"], Value::Null);
        assert_eq!(seeded["removed_at"], Value::Null);

        let pending = agent_of(&mut run, &pending_id);
        let e = rows(&mut run, &pending_id).enrollment.unwrap();
        assert_eq!(pending["revision"], json!(1));
        assert_eq!(pending["client"], json!("claude_code"));
        assert_eq!(
            pending["destination"],
            json!({"kind": "cloud", "processor": "Anthropic"})
        );
        assert_eq!(pending["enrollment"], json!("pending"));
        assert_eq!(pending["pairing_code"], Value::Null);
        assert_eq!(pending["added_at"], time_of(Some(e.added_at_ms)));
        assert_eq!(pending["key_proven_at"], Value::Null);
        assert_eq!(pending["approved_at"], Value::Null);
        assert_eq!(pending["removed_at"], Value::Null);

        let keyed = agent_of(&mut run, &keyed_id);
        let e = rows(&mut run, &keyed_id).enrollment.unwrap();
        assert_eq!(keyed["revision"], json!(2));
        assert_eq!(keyed["enrollment"], json!("pending"));
        assert_eq!(keyed["pairing_code"], json!(pairing_code(&test_key(1))));
        assert_eq!(keyed["key_proven_at"], time_of(e.key_proven_at_ms));
        assert_ne!(keyed["key_proven_at"], keyed["added_at"]);

        let approved = agent_of(&mut run, &approved_id);
        let e = rows(&mut run, &approved_id).enrollment.unwrap();
        assert_eq!(approved["revision"], json!(3 + 1));
        assert_eq!(approved["client"], json!("claude_code"));
        assert_eq!(approved["enrollment"], json!("approved"));
        assert_eq!(approved["pairing_code"], json!(pairing_code(&test_key(2))));
        assert_eq!(approved["added_at"], time_of(Some(e.added_at_ms)));
        assert_eq!(approved["key_proven_at"], time_of(e.key_proven_at_ms));
        assert_eq!(approved["approved_at"], time_of(e.approved_at_ms));
        assert_eq!(approved["removed_at"], Value::Null);

        let removed = agent_of(&mut run, &removed_id);
        let e = rows(&mut run, &removed_id).enrollment.unwrap();
        assert_eq!(removed["revision"], json!(4 + 1));
        assert_eq!(removed["enrollment"], json!("removed"));
        assert_eq!(removed["client"], json!("claude_code"));
        assert_eq!(removed["pairing_code"], json!(pairing_code(&test_key(3))));
        assert_eq!(removed["approved_at"], time_of(e.approved_at_ms));
        assert_eq!(removed["removed_at"], time_of(e.removed_at_ms));
        assert_ne!(removed["removed_at"], Value::Null);

        let withdrawn = agent_of(&mut run, &withdrawn_id);
        let e = rows(&mut run, &withdrawn_id).enrollment.unwrap();
        assert_eq!(withdrawn["revision"], json!(2));
        assert_eq!(withdrawn["enrollment"], json!("removed"));
        assert_eq!(withdrawn["pairing_code"], Value::Null);
        assert_eq!(withdrawn["approved_at"], Value::Null);
        assert_eq!(withdrawn["removed_at"], time_of(e.removed_at_ms));

        // A session shows on the approved agent and raises its revision by one.
        session(&mut run, &approved_id, 2, 1);
        let live = agent_of(&mut run, &approved_id);
        assert_eq!(live["revision"], json!(5));
        assert_ne!(live["session"], Value::Null);
        assert_within_widest(&mut run, &approved_id, &live);
        run.verify();
    }

    /// Asserts that the record `view` of `agent` encodes no longer than the widest form of its
    /// rows, which the owner's budget counts.
    fn assert_within_widest(run: &mut Run, agent: &str, view: &Value) {
        let rows = run
            .core()
            .read(|r| r.agent_view(&id(agent)))
            .unwrap()
            .expect("the agent");
        let widest = serde_json::to_value(widest_agent(&rows).unwrap()).unwrap();
        assert!(
            fabric_desktop_contracts::canonical(view).len()
                <= fabric_desktop_contracts::canonical(&widest).len(),
            "{agent}"
        );
    }

    /// R6-19: the owner's budget counts every agent at its widest form. With three agents waiting
    /// (one of them past its key proof) and one approved agent in a session, the bytes the
    /// budget counts are the canonical lengths of the recipient sets, the profiles and the live
    /// grants, plus the canonical length of each agent's widest form; that total is more than
    /// the same sum over the agents' present forms, so a budget that counted the present form
    /// fails here. Each agent's widest form is pinned by a figure worked out here from the
    /// contract's members, not by the function under test.
    #[test]
    fn the_owner_budget_counts_every_agent_at_its_widest_form() {
        // The canonical length of an agent record with every member present at its largest
        // value, less the values of `agent_id`, `registered_name` and `destination`. Each term
        // is one member: the name in quotes, a colon, then the value. A timestamp is 24
        // characters, 26 with its quotes. Canonical JSON has no spaces.
        const WIDEST_FIXED: usize = 2 + 13 // the braces and the commas between 14 members
            + (10 + 1 + 26) // "added_at":"<timestamp>"
            + (10 + 1) // "agent_id": (the value is the stored id)
            + (13 + 1 + 26) // "approved_at":"<timestamp>"
            + (8 + 1 + 16) // "client":"claude_desktop", the longest client
            + (13 + 1) // "destination": (the value is the stored destination)
            + (12 + 1 + 10) // "enrollment":"approved", the longest state
            + (15 + 1 + 26) // "key_proven_at":"<timestamp>"
            + (19 + 1 + 26) // "last_tool_call_at":"<timestamp>"
            + (14 + 1 + 16) // "pairing_code":"XXXX-XXXX-XXXX"
            + (8 + 1 + 5) // "paused":false
            + (17 + 1) // "registered_name": (the value is the stored name)
            + (12 + 1 + 26) // "removed_at":"<timestamp>"
            + (10 + 1 + 16) // "revision":9007199254740991, 2^53 - 1
            + (9 + 1) // "session":
            + 2 + 2 // the session's braces and the commas between its 3 members
            + (16 + 1 + 26) // "last_active_at":"<timestamp>"
            + (12 + 1 + 42) // "session_id":"session-<32 hex>"
            + (12 + 1 + 26); // "started_at":"<timestamp>"
        assert_eq!(WIDEST_FIXED, 533);

        let mut run = Run::new();
        let b = agent_in_session(&mut run);
        let waiting = [add(&mut run, "C"), add(&mut run, "D"), add(&mut run, "E")];
        prove(&mut run, &waiting[0], 3);
        assert_eq!(agent_of(&mut run, &b)["enrollment"], json!("approved"));
        assert_ne!(agent_of(&mut run, &b)["session"], Value::Null);

        let core: &Core = run.core();
        let (counted, records, widest, present, agents, of_b) = core
            .read(|r| {
                let len = |value: Value| fabric_desktop_contracts::canonical(&value).len();
                let records = len(serde_json::to_value(r.recipient_sets()?).unwrap())
                    + len(serde_json::to_value(r.profiles()?).unwrap())
                    + len(serde_json::to_value(r.live_grants()?).unwrap());
                let (mut widest, mut present, mut agents, mut of_b) = (0, 0, 0, None);
                for view in r.agent_views()? {
                    let is_b = view
                        .enrollment
                        .as_ref()
                        .is_some_and(|e| e.enrollment_id.as_str() == b.as_str());
                    let wide = len(serde_json::to_value(widest_agent(&view)?).unwrap());
                    let (stored_id, name, destination) = match (&view.enrollment, &view.agent) {
                        (Some(e), _) => (&e.enrollment_id, &e.registered_name, &e.destination),
                        (None, Some(a)) => (&a.agent_id, &a.registered_name, &a.destination),
                        (None, None) => panic!("an agent has a row"),
                    };
                    let expected = WIDEST_FIXED
                        + len(serde_json::to_value(stored_id).unwrap())
                        + len(serde_json::to_value(name).unwrap())
                        + len(serde_json::to_value(destination).unwrap());
                    assert_eq!(wide, expected, "{stored_id:?}");
                    let shown = crate::service::sessions::agent_of(r, core.activity(), view)?;
                    let shown = len(serde_json::to_value(shown).unwrap());
                    if is_b {
                        of_b = Some((shown, wide));
                    }
                    widest += wide;
                    present += shown;
                    agents += 1;
                }
                let counted = crate::owner::views::owner_state_bytes(r)?;
                Ok((counted, records, widest, present, agents, of_b))
            })
            .unwrap();
        assert_eq!(agents, 4);
        let (shown_b, wide_b) = of_b.expect("the approved agent in a session");
        assert!(shown_b < wide_b, "{shown_b} {wide_b}");
        assert_eq!(counted, records + widest);
        assert!(counted > records + present, "{counted} {records} {present}");
    }

    /// C.2.1, CD23: the snapshot lists every agent, pending, approved, removed and seeded, in
    /// the store's order: by the time it was added (a seeded agent's enrollment time), then by
    /// id. `add_agent`, the handshake's key proof and `approve_agent` make the agents, and
    /// `remove_agent` the removal.
    #[test]
    fn the_snapshot_lists_every_agent_in_the_store_s_order() {
        let mut run = Run::new();
        run.seed(&[AGENT], Vec::new());
        run.now += 1_000;
        let first = add(&mut run, "Z");
        let second = add(&mut run, "C");
        let (low, high) = if first < second {
            (first, second)
        } else {
            (second, first)
        };
        run.now += 1_000;
        let approved_id = approved(&mut run, "B", 1);
        run.now += 1_000;
        let removed_id = approved(&mut run, "0", 2);
        remove(&mut run, &removed_id);
        run.now += 1_000;
        run.seed(&[AGENT, "agent-late"], Vec::new());
        let ids = snapshot_ids(&mut run);
        assert_eq!(
            ids,
            [
                AGENT,
                low.as_str(),
                high.as_str(),
                approved_id.as_str(),
                removed_id.as_str(),
                "agent-late"
            ]
        );
        let store: Vec<String> = run
            .core()
            .read(|r| r.agent_views())
            .unwrap()
            .into_iter()
            .map(|v| {
                v.enrollment.map_or_else(
                    || v.agent.unwrap().agent_id.as_str().to_owned(),
                    |e| e.enrollment_id.as_str().to_owned(),
                )
            })
            .collect();
        assert_eq!(ids, store);
        run.verify();
    }

    /// ct20: the contract revision never falls across the agent's addition, its key proof, its
    /// approval, a pause, a session's start by the handshake and its end, and its removal, and
    /// it is always the sum of the two rows' revisions. Each step goes through the owner's or
    /// the agent's own path.
    #[test]
    fn the_agent_revision_never_falls() {
        let mut run = Run::new();
        run.seed(
            &[],
            vec![account(ACCOUNT, "connected", &[(CALENDAR, true)])],
        );
        let mut seen = Vec::new();
        let b = add(&mut run, "B");
        let mut look = |run: &mut Run| {
            let revision = agent_of(run, &b)["revision"].as_u64().unwrap();
            assert_eq!(revision, rows_revision(run, &b));
            seen.push(revision);
        };
        look(&mut run);
        prove(&mut run, &b, 1);
        look(&mut run);
        approve(&mut run, &b);
        look(&mut run);
        let revision = rows_revision(&mut run, &b);
        let answer = owner_command(
            &mut run,
            OwnerMethod::PauseAgent,
            json!({"target": {"kind": "agent", "agent_id": b,
                              "expected_revision": revision}, "paused": true}),
        );
        assert_eq!(
            answer["result"]["agents"][0]["revision"],
            json!(revision + 1)
        );
        assert_eq!(answer["result"]["agents"][0]["paused"], json!(true));
        look(&mut run);
        session(&mut run, &b, 1, 1);
        look(&mut run);
        let _ = run.step(|core| {
            core.agent(AgentInput::Disconnect {
                connection: ConnectionId(1),
            })
            .unwrap();
        });
        look(&mut run);
        remove(&mut run, &b);
        look(&mut run);
        assert_eq!(seen, [1, 2, 4, 5, 6, 7, 8]);
        run.verify();
    }

    /// ct21 and R6-20: pausing all agents with a seeded, a pending, an approved and a removed
    /// agent pauses only the seeded and the approved one, in the snapshot's order, and leaves
    /// the pending and the removed one untouched; the broker does not halt. Pausing one agent
    /// that is pending or removed is `conflict` with its current revision and its own message,
    /// and a stale revision is `conflict` as for any record. With only a pending and a removed
    /// agent, pausing all is `not_found`. `remove_agent` makes the removals.
    #[test]
    fn pausing_all_agents_skips_pending_and_removed_agents() {
        let mut run = Run::new();
        run.seed(&[AGENT], Vec::new());
        run.now += 1_000;
        let pending_id = add(&mut run, "Pending");
        let approved_id = approved(&mut run, "Approved", 1);
        let removed_id = approved(&mut run, "Removed", 2);
        remove(&mut run, &removed_id);
        let before = snapshot(&mut run)["agents"].clone();

        let answer = owner_command(
            &mut run,
            OwnerMethod::PauseAgent,
            json!({"target": {"kind": "all_agents"}, "paused": true}),
        );
        let paused: Vec<&str> = answer["result"]["agents"]
            .as_array()
            .unwrap_or_else(|| panic!("{answer}"))
            .iter()
            .map(|a| a["agent_id"].as_str().unwrap())
            .collect();
        assert_eq!(paused, [AGENT, approved_id.as_str()]);
        let after = snapshot(&mut run)["agents"].clone();
        for (old, new) in before
            .as_array()
            .unwrap()
            .iter()
            .zip(after.as_array().unwrap())
        {
            let agent = old["agent_id"].as_str().unwrap();
            if [AGENT, approved_id.as_str()].contains(&agent) {
                assert_eq!(
                    new["revision"],
                    json!(old["revision"].as_u64().unwrap() + 1)
                );
                assert_eq!(new["paused"], json!(true));
            } else {
                assert_eq!(new, old, "{agent} changed");
            }
        }

        for agent in [pending_id.as_str(), removed_id.as_str()] {
            let revision = rows_revision(&mut run, agent);
            let answer = owner_command(
                &mut run,
                OwnerMethod::PauseAgent,
                json!({"target": {"kind": "agent", "agent_id": agent,
                                  "expected_revision": revision}, "paused": true}),
            );
            assert_eq!(answer["error"]["code"], json!("conflict"), "{answer}");
            assert_eq!(
                answer["error"]["detail"]["current_revision"],
                json!(revision)
            );
            assert_eq!(
                answer["error"]["message"],
                json!("This agent is not approved.")
            );
        }
        let revision = rows_revision(&mut run, &approved_id);
        let answer = owner_command(
            &mut run,
            OwnerMethod::PauseAgent,
            json!({"target": {"kind": "agent", "agent_id": approved_id,
                              "expected_revision": revision - 1}, "paused": false}),
        );
        assert_eq!(answer["error"]["code"], json!("conflict"), "{answer}");
        assert_eq!(
            answer["error"]["detail"]["current_revision"],
            json!(revision)
        );
        assert_ne!(
            answer["error"]["message"],
            json!("This agent is not approved.")
        );
        run.verify();

        let mut run = Run::new();
        let _ = add(&mut run, "Pending");
        let withdrawn_id = add(&mut run, "Withdrawn");
        remove(&mut run, &withdrawn_id);
        let answer = owner_command(
            &mut run,
            OwnerMethod::PauseAgent,
            json!({"target": {"kind": "all_agents"}, "paused": true}),
        );
        assert_eq!(answer["error"]["code"], json!("not_found"), "{answer}");
        run.verify();
    }

    /// The number of audit rows of `kind`.
    fn audit_rows(run: &Run, kind: &str) -> i64 {
        raw_connection(run)
            .query_row(
                "SELECT COUNT(*) FROM audit WHERE kind = ?1",
                [kind],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// ct31 for a seeded agent and for an id with an enrollment (R6-14, C.2.1): a debug connect
    /// starts a session only for a seeded agent. For a pending, an approved or a removed agent,
    /// as for an unknown id, it writes no commit and no session, closes the connection and
    /// writes one `unknown_agent` audit row. On a connection bound to the seeded agent it ends
    /// that binding first, as a disconnect does. `add_agent`, the handshake's key proof and
    /// `approve_agent` make the agents, and `remove_agent` the removal.
    #[test]
    fn a_debug_connect_serves_only_a_seeded_agent() {
        let mut run = Run::new();
        run.seed(
            &[AGENT],
            vec![account(ACCOUNT, "connected", &[(CALENDAR, true)])],
        );
        let pending_id = add(&mut run, "Pending");
        prove(&mut run, &pending_id, 1);
        let approved_id = approved(&mut run, "Approved", 2);
        let removed_id = approved(&mut run, "Removed", 3);
        remove(&mut run, &removed_id);

        let _ = run.connect(1, AGENT);
        assert!(
            run.core()
                .read(|r| r.live_session(&id(AGENT)))
                .unwrap()
                .is_some()
        );
        for (n, agent) in [
            pending_id.as_str(),
            approved_id.as_str(),
            removed_id.as_str(),
            "agent-unknown",
        ]
        .into_iter()
        .enumerate()
        {
            let connection = 2 + u64::try_from(n).unwrap();
            let head = run.ledger_head();
            let audits = audit_rows(&run, "unknown_agent");
            let out = run.connect(connection, agent);
            assert_eq!(out.close, [ConnectionId(connection)], "{agent}");
            assert_eq!(run.ledger_head(), head, "{agent}");
            assert_eq!(audit_rows(&run, "unknown_agent"), audits + 1, "{agent}");
            assert!(
                run.core()
                    .read(|r| r.live_session(&id(agent)))
                    .unwrap()
                    .is_none(),
                "{agent}"
            );
            assert!(
                !run.core()
                    .connections
                    .contains_key(&ConnectionId(connection))
            );
        }

        // An enrolled id on the seeded agent's connection: that binding ends first.
        let out = run.connect(1, &approved_id);
        assert_eq!(out.close, [ConnectionId(1)]);
        assert!(
            run.core()
                .read(|r| r.live_session(&id(AGENT)))
                .unwrap()
                .is_none()
        );
        assert!(
            run.core()
                .read(|r| r.live_session(&id(&approved_id)))
                .unwrap()
                .is_none()
        );
        run.verify();
    }

    /// R6-20: the debug seed skips an id that has an enrollment. A pending agent with a key is
    /// the case that would halt the broker: the store takes its agents row but refuses the
    /// commit, since the row has no approval beside it. An approved agent keeps its own rows
    /// and its one list grant. The seed writes nothing for either. `add_agent`, the handshake's
    /// key proof and `approve_agent` make the agents, and the seed names their ids.
    #[test]
    fn the_seed_skips_an_id_that_has_an_enrollment() {
        let mut run = Run::new();
        let keyed_id = add(&mut run, "Keyed");
        prove(&mut run, &keyed_id, 1);
        let approved_id = approved(&mut run, "Approved", 2);
        let head = run.ledger_head();
        run.seed(&[&keyed_id, &approved_id], Vec::new());
        assert_eq!(run.ledger_head(), head);
        let core = run.core();
        assert!(core.read(|r| r.agent(&id(&keyed_id))).unwrap().is_none());
        assert!(
            core.read(|r| r.grants_of_agent(&id(&keyed_id)))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            core.read(|r| r.grants_of_agent(&id(&approved_id)))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(rows_revision(&mut run, &keyed_id), 2);
        assert_eq!(rows_revision(&mut run, &approved_id), 4);
        run.verify();
    }

    /// C.3.5: `decide_request` answers `stale_request` for a request whose agent is not
    /// approved, so no grant reaches the store's guard. `remove_agent` cancels the agent's
    /// pending requests in its commit, so no command leaves such a card open; the removal here
    /// leaves the request pending to show the refusal. That removal is written by hand, as
    /// `remove_agent` writes it but for the cancel.
    #[test]
    fn a_decision_on_a_request_of_an_agent_not_approved_is_stale() {
        let mut run = Run::new();
        run.seed(
            &[],
            vec![account(ACCOUNT, "connected", &[(CALENDAR, true)])],
        );
        let b = approved(&mut run, "B", 1);
        session(&mut run, &b, 1, 1);
        let request_id = run.pending();
        remove_by_hand(&mut run, &b);
        let record = run
            .core()
            .read(|r| r.request(&request_id))
            .unwrap()
            .unwrap();
        let grants = run
            .core()
            .read(|r| r.grants_of_agent(&id(&b)))
            .unwrap()
            .len();
        let head = run.ledger_head();
        let answer = owner_command(
            &mut run,
            OwnerMethod::DecideRequest,
            json!({"request_id": request_id,
                   "request_digest": record.row.request.request_digest,
                   "expected_revision": record.row.request.revision,
                   "decision": "approve", "selected": null,
                   "duration": {"kind": "one_request"}}),
        );
        assert_eq!(answer["error"]["code"], json!("stale_request"), "{answer}");
        assert_eq!(run.state(&request_id), RequestState::PendingApproval);
        assert_eq!(
            run.core()
                .read(|r| r.grants_of_agent(&id(&b)))
                .unwrap()
                .len(),
            grants
        );
        // Only the refusal's own row.
        assert_eq!(run.ledger_head(), head + 1);
        assert_eq!(ledger_row(&run, head + 1).0, "owner.refused");
        run.verify();
    }

    /// The number of rows of `releases`.
    fn releases(run: &Run) -> i64 {
        raw_connection(run)
            .query_row("SELECT COUNT(*) FROM releases", [], |row| row.get(0))
            .unwrap()
    }

    /// Asserts that the release `request_id` was cancelled in one `request.proof` commit after
    /// `head` that writes the proof, the relied grants and the move, with no release, and that
    /// the agent's waiting call gets exactly one answer in `out`: on connection 1, under the
    /// call's tool, with the request `cancelled` and no result.
    fn assert_cancelled_with_no_release(
        run: &mut Run,
        head: u64,
        request_id: &Id,
        tool: &str,
        out: &Outbox,
    ) {
        assert_eq!(run.state(request_id), RequestState::Cancelled);
        assert_eq!(run.ledger_head(), head + 1);
        assert_eq!(
            ledger_row(run, head + 1),
            (
                "request.proof".to_owned(),
                vec![
                    "proof_recorded".to_owned(),
                    "relied_grant_set".to_owned(),
                    "request_moved".to_owned(),
                ]
            )
        );
        assert_eq!(releases(run), 0);
        assert_eq!(out.agent.len(), 1, "{:?}", out.agent.len());
        assert_eq!(out.agent[0].connection, ConnectionId(1));
        let reply = out.agent[0].frame.to_value();
        assert_eq!(reply["method"], json!(tool), "{reply}");
        assert_eq!(reply["result"]["request"]["request_id"], json!(request_id));
        assert_eq!(
            reply["result"]["request"]["status"],
            json!({"state": "cancelled"}),
            "{reply}"
        );
        assert_eq!(reply["result"]["result"], Value::Null, "{reply}");
    }

    /// ct40 (R6-17, R5-184) for a list: a release in `proving_fresh_permit` whose agent's
    /// enrollment is removed ends `cancelled` by `AgentRemoved` when its fresh Permit arrives,
    /// with no `ResultReleased`, so the store's guard on a release to an agent that is not
    /// approved never refuses and the broker runs on. No command makes this state:
    /// `remove_agent` cancels the agent's requests in `proving_fresh_permit` and ends its
    /// session and its grants in its commit, so the enrollment is set removed in the database
    /// with the list grant and the session left live, and the store is not replayed.
    #[test]
    fn a_list_of_an_agent_not_approved_is_cancelled_before_its_release() {
        let mut run = Run::new();
        run.seed(
            &[],
            vec![account(ACCOUNT, "connected", &[(CALENDAR, true)])],
        );
        let b = approved(&mut run, "B", 1);
        session(&mut run, &b, 1, 1);
        let list_grant = run
            .core()
            .read(|r| r.grants_of_agent(&id(&b)))
            .unwrap()
            .remove(0)
            .grant_id;
        let out = run.call(1, "call-list", "fabric_calendar_list", json!({}));
        let list_id = request_of(&out, "call-list");
        let classification = job(&out, &list_id, ProofPurpose::Classification);
        let out = run.prove(done(&classification, "permit", &[&list_grant]));
        let fresh = job(&out, &list_id, ProofPurpose::FreshPermit);
        removed_by_sql(&run, &b);
        let head = run.ledger_head();
        let out = run.prove(done(&fresh, "permit", &[&list_grant]));
        assert_cancelled_with_no_release(&mut run, head, &list_id, "fabric_calendar_list", &out);
        assert!(run.core().in_flight.is_empty());
    }

    /// ct40 (R6-17, R5-184) for a read: a release of a read's held result in
    /// `proving_fresh_permit` whose agent's enrollment is removed ends `cancelled` with no
    /// `ResultReleased`, and the held result is not purged. As for the list, no command makes
    /// this state, so the enrollment is set removed in the database and the store is not
    /// replayed.
    #[test]
    fn a_release_of_a_read_of_an_agent_not_approved_is_cancelled_before_it() {
        let mut run = Run::new();
        run.seed(
            &[],
            vec![account(ACCOUNT, "connected", &[(CALENDAR, true)])],
        );
        let b = approved(&mut run, "B", 1);
        session(&mut run, &b, 1, 1);
        let (read_id, read_grant, order) = dispatched_read(&mut run);
        let events = record(
            &json!({"kind": "events", "observed_at": "2026-11-27T00:00:00.000Z", "events": []}),
        );
        let _ = read_answer(
            &mut run,
            &order,
            crate::ports::ReadAnswer::Done {
                result: events,
                spans: Vec::new(),
            },
        );
        assert_eq!(run.state(&read_id), RequestState::Reconciled);
        let (release, fresh) = permitted_release(&mut run, &read_id, &read_grant);
        removed_by_sql(&run, &b);
        let head = run.ledger_head();
        let out = run.prove(done(&fresh, "permit", &[&read_grant]));
        assert_cancelled_with_no_release(&mut run, head, &release, "fabric_request_result", &out);
        let held = run
            .core()
            .read(|r| r.held_result_of(&read_id))
            .unwrap()
            .unwrap();
        assert!(held.purged.is_none());
    }

    /// ct40 (R6-17, R5-184) for a change: a release of a reconciled change's outcome in
    /// `proving_fresh_permit` whose agent's enrollment is removed ends `cancelled` with no
    /// `ResultReleased`, and the change stays `reconciled`. As for the list, no command makes
    /// this state, so the enrollment is set removed in the database and the store is not
    /// replayed.
    #[test]
    fn a_release_of_a_change_outcome_of_an_agent_not_approved_is_cancelled_before_it() {
        let mut run = Run::new();
        let b = agent_in_session(&mut run);
        let change = run.pending();
        let (grant, fresh) = run.approve(&change, DurationKind::OneRequest);
        let out = run.prove(done(&fresh, "permit", &[&grant]));
        let order = orders(&out).remove(0);
        let _ = run.attempt(&order, applied(&order));
        assert_eq!(run.state(&change), RequestState::Reconciled);

        run.calls += 1;
        let call_id = format!("call-{}", run.calls);
        let out = run.call(
            1,
            &call_id,
            "fabric_request_result",
            json!({"request_id": change}),
        );
        let release = request_of(&out, &call_id);
        assert!(out.agent.is_empty(), "the call waits");
        let classification = job(&out, &release, ProofPurpose::Classification);
        let out = run.prove(done(&classification, "permit", &[]));
        assert!(out.agent.is_empty(), "the call waits");
        let fresh = job(&out, &release, ProofPurpose::FreshPermit);
        assert_eq!(run.state(&release), RequestState::ProvingFreshPermit);

        removed_by_sql(&run, &b);
        let head = run.ledger_head();
        let out = run.prove(done(&fresh, "permit", &[]));
        assert_cancelled_with_no_release(&mut run, head, &release, "fabric_request_result", &out);
        assert_eq!(run.state(&change), RequestState::Reconciled);
    }

    /// The ids of the live grants of `agent`, in the store's order: the grants table, then the
    /// list grant.
    fn live_grants_of(run: &mut Run, agent: &str) -> Vec<Id> {
        run.core()
            .read(|r| r.grants_of_agent(&id(agent)))
            .unwrap()
            .into_iter()
            .filter(|g| g.ended.is_none())
            .map(|g| g.grant_id)
            .collect()
    }

    /// The end reason of the grant `grant_id`, `None` while it is live.
    fn grant_end(run: &mut Run, grant_id: &Id) -> Option<GrantEndReason> {
        run.core()
            .read(|r| r.grant(grant_id))
            .unwrap()
            .expect("the grant")
            .ended
            .map(|e| e.reason)
    }

    /// A read's answer that holds no event: it fits the read of the day on `CALENDAR`.
    fn no_events() -> crate::ports::ReadAnswer {
        crate::ports::ReadAnswer::Done {
            result: record(
                &json!({"kind": "events", "observed_at": "2026-11-27T00:00:00.000Z",
                        "events": []}),
            ),
            spans: Vec::new(),
        }
    }

    /// The approved agent `B` of seed 1 with its session on connection 1, beside the account;
    /// returns its id.
    fn agent_in_session(run: &mut Run) -> String {
        run.seed(
            &[],
            vec![account(ACCOUNT, "connected", &[(CALENDAR, true)])],
        );
        let b = approved(run, "B", 1);
        session(run, &b, 1, 1);
        b
    }

    /// The request `request_id` approved for one request and authorized, left in `queued`
    /// without the pump that hands it off in the same step; returns its grant. No public input
    /// stops there: the next step's pump would hand it off.
    fn queued_of(run: &mut Run, request_id: &Id) -> Id {
        let (grant, fresh) = run.approve(request_id, DurationKind::OneRequest);
        let now = run.now;
        let core = run.core();
        let _ = core.now_ms(now);
        core.pump().unwrap();
        core.proof_done(done(&fresh, "permit", &[&grant])).unwrap();
        let _ = core.take_outbox();
        assert_eq!(run.state(request_id), RequestState::Queued);
        grant
    }

    /// ct17 (C.3.3, A.4.8; rulings R5-147, R6-18). An approved agent holds a session on
    /// connection 1, its session grant, an until-revoked grant, two one-request read grants
    /// and its list grant; a read holds its result, a change and a read are dispatching with
    /// their orders in flight, and requests rest in `pending_approval`,
    /// `proving_fresh_permit`, `proving_classification` (its call held) and `queued` (its
    /// authorization issued; `queued_of` leaves it there with no pump). `remove_agent` is one
    /// `owner.remove_agent` commit in the order the store forces: the session and its grant,
    /// the agent's row raised, every other live grant, the issued authorization voided, the four
    /// requests the provider has not been handed cancelled, the held result purged, the enrollment removed.
    /// Every grant ends `agent_removed`, the epoch rises, the result lists every grant live
    /// before the commit, connection 1 closes in the same output with no reply to the held call,
    /// and the read order in flight loses its flag. The dispatching requests run on: the change
    /// answered `Transient` and the read answered `Done` end `cancelled` in the commit that
    /// finishes their attempt (X22) and open no card; the agent is `removed` in the snapshot,
    /// its later proof is refused, and a decision on its card is `stale_request`. When the
    /// handshake window closes, the one `handshake_failed` row names the cause `removed`.
    #[test]
    fn remove_agent_ends_everything_of_the_agent_in_one_commit() {
        let mut run = Run::new();
        let b = agent_in_session(&mut run);
        let (read_id, read_grant, order) = dispatched_read(&mut run);
        let _ = read_answer(&mut run, &order, no_events());
        assert_eq!(run.state(&read_id), RequestState::Reconciled);
        let change = run.pending();
        let (lasting, fresh) = run.approve(&change, DurationKind::UntilRevoked);
        let out = run.prove(done(&fresh, "permit", &[&lasting]));
        let change_order = orders(&out).remove(0);
        assert_eq!(run.state(&change), RequestState::Dispatching);
        let (reading, reading_grant, reading_order) = dispatched_read(&mut run);
        let pending = run.pending();
        let sessioned = run.pending();
        let (session_grant, _) = run.approve(&sessioned, DurationKind::Session);
        assert_eq!(run.state(&sessioned), RequestState::ProvingFreshPermit);
        let (classified, out) = run.propose();
        assert!(out.agent.is_empty(), "the call waits");
        assert_eq!(run.state(&classified), RequestState::ProvingClassification);
        let queued_id = run.pending();
        let queued_grant = queued_of(&mut run, &queued_id);
        let authorization = run
            .core()
            .read(|r| r.latest_authorization_of(&queued_id))
            .unwrap()
            .unwrap()
            .authorization
            .authorization_id;

        let live = live_grants_of(&mut run, &b);
        let list_grant = live.last().unwrap().clone();
        for grant in [
            &read_grant,
            &lasting,
            &reading_grant,
            &session_grant,
            &queued_grant,
        ] {
            assert!(live.contains(grant), "{grant:?}");
        }
        assert_eq!(live.len(), 6);
        let epoch = run.core().read(|r| r.counters()).unwrap().revocation_epoch;
        let head = run.ledger_head();
        let (answer, out) = remove_out(&mut run, &b);

        let result = &answer["result"];
        assert_eq!(result["ended_grant_ids"], json!(live), "{answer}");
        assert_eq!(result["agent"]["enrollment"], json!("removed"));
        assert_eq!(result["agent"]["session"], Value::Null);
        assert_eq!(run.ledger_head(), head + 1);
        let (operation_type, ops) = ledger_row(&run, head + 1);
        assert_eq!(operation_type, "owner.remove_agent");
        let mut expected = vec![
            "session_ended",
            "grant_ended",
            "counter_raised",
            "agent_put",
        ];
        for _ in 0..live.len() - 1 {
            expected.extend(["grant_ended", "counter_raised"]);
        }
        expected.push("authorization_voided");
        expected.extend(["request_moved"; 4]);
        expected.extend(["held_result_purged", "enrollment_put", "command_answered"]);
        assert_eq!(ops, expected);
        assert_eq!(
            run.core().read(|r| r.counters()).unwrap().revocation_epoch,
            epoch + 6
        );
        for grant in &live {
            assert_eq!(
                grant_end(&mut run, grant),
                Some(GrantEndReason::AgentRemoved),
                "{grant:?}"
            );
        }
        assert_eq!(
            grant_end(&mut run, &list_grant),
            Some(GrantEndReason::AgentRemoved)
        );
        assert_eq!(
            stored_void_reason(&run, &authorization),
            VoidReason::AgentRemoved
        );
        for request in [&pending, &sessioned, &classified, &queued_id] {
            assert_eq!(run.state(request), RequestState::Cancelled, "{request:?}");
        }
        assert_eq!(run.state(&change), RequestState::Dispatching);
        assert_eq!(run.state(&reading), RequestState::Dispatching);
        assert_eq!(run.state(&read_id), RequestState::Reconciled);
        let held = run
            .core()
            .read(|r| r.held_result_of(&read_id))
            .unwrap()
            .unwrap();
        assert_eq!(
            held.purged.map(|(_, cause)| cause),
            Some(PurgeCause::AgentRemoved)
        );
        assert_eq!(out.close, vec![ConnectionId(1)]);
        assert!(out.agent.is_empty(), "a reply to the held call");
        assert!(run.core().connections.is_empty());
        assert!(run.core().held.is_empty());
        assert!(
            !reading_order
                .still_allowed
                .load(std::sync::atomic::Ordering::SeqCst)
        );
        let notices: Vec<Value> = out
            .notices
            .iter()
            .map(|n| serde_json::to_value(n).unwrap())
            .collect();
        let last = notices.last().expect("notices");
        assert_eq!(last["change"]["kind"], json!("agent"));
        assert_eq!(last["change"]["agent"]["enrollment"], json!("removed"));
        assert_eq!(
            json!(last["sequence"]),
            result["commit_sequence"],
            "the agent notice is the last"
        );

        let shown = agent_of(&mut run, &b);
        assert_eq!(shown["enrollment"], json!("removed"));
        assert_eq!(shown["session"], Value::Null);

        let head = run.ledger_head();
        let out = run.attempt(
            &change_order,
            AttemptReport::Transient {
                retry_after_ms: None,
            },
        );
        assert!(orders(&out).is_empty());
        assert_eq!(run.state(&change), RequestState::Cancelled);
        let (operation_type, ops) = ledger_row(&run, head + 1);
        assert_eq!(operation_type, "request.attempt");
        assert_eq!(
            ops[ops.len() - 2..],
            ["request_moved".to_owned(), "request_moved".to_owned()]
        );
        let head = run.ledger_head();
        let out = read_answer(&mut run, &reading_order, no_events());
        assert!(read_orders(&out).is_empty());
        assert!(jobs(&out).is_empty());
        assert_eq!(run.state(&reading), RequestState::Cancelled);
        assert_eq!(run.ledger_head(), head + 1);
        assert_eq!(
            ledger_row(&run, head + 1),
            (
                "request.read".to_owned(),
                vec![
                    "read_finished".to_owned(),
                    "request_moved".to_owned(),
                    "request_moved".to_owned(),
                ]
            )
        );
        assert_eq!(
            read_outcomes(&mut run, &reading),
            vec![Some(fabric_storage::ReadOutcome::Stale)]
        );
        let open: Vec<Id> = run
            .core()
            .read(|r| r.open_requests())
            .unwrap()
            .into_iter()
            .filter(|q| q.row.request.agent_id == id(&b))
            .map(|q| q.row.request.request_id)
            .collect();
        assert!(open.is_empty(), "{open:?} wait for a card or the pipeline");

        let answer = handshake(&mut run, &b, 1, 30);
        assert_eq!(answer["error"]["code"], json!("not_permitted"), "{answer}");
        let record = run.core().read(|r| r.request(&pending)).unwrap().unwrap();
        let answer = owner_command(
            &mut run,
            OwnerMethod::DecideRequest,
            json!({"request_id": pending,
                   "request_digest": record.row.request.request_digest,
                   "expected_revision": record.row.request.revision,
                   "decision": "approve", "selected": null,
                   "duration": {"kind": "one_request"}}),
        );
        assert_eq!(answer["error"]["code"], json!("stale_request"), "{answer}");
        assert_eq!(live_grants_of(&mut run, &b), Vec::<Id>::new());

        run.now += u64::try_from(HANDSHAKE_AUDIT_WINDOW_MS).unwrap();
        let _ = run.tick();
        let details: Vec<Value> = raw_connection(&run)
            .prepare("SELECT detail FROM audit WHERE kind = 'handshake_failed' ORDER BY audit_id")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|detail| serde_json::from_str(&detail.unwrap()).unwrap())
            .collect();
        assert_eq!(details.len(), 1, "{details:?}");
        assert_eq!(details[0]["cause"], json!("removed"));
        assert_eq!(details[0]["enrollment_id"], json!(b));
        run.verify();
    }

    /// ct17 (C.3.3, A.4.8, X22; rulings R5-147, R6-43) for a read in `retry_wait`: an approved
    /// agent's read answered `Stopped` rests in `retry_wait` when `remove_agent` runs. The read
    /// ends `cancelled` by a `request_moved` in the `owner.remove_agent` commit, the core's
    /// memory holds no failed reads, proof job or order of it, and after the first backoff a
    /// pump hands out nothing and writes nothing: no fresh permit starts for a removed agent.
    /// The failed reads in memory are a reconcile's, so a calendar read has none before the
    /// removal either, and its order and proof job ended with the `Stopped` answer; these
    /// checks guard against new work of the read being added by the removal.
    #[test]
    fn a_removal_cancels_a_read_resting_in_retry_wait_and_nothing_retries_it() {
        let mut run = Run::new();
        let b = agent_in_session(&mut run);
        let (reading, _, order) = dispatched_read(&mut run);
        let _ = read_answer(&mut run, &order, crate::ports::ReadAnswer::Stopped);
        assert_eq!(run.state(&reading), RequestState::RetryWait);

        let head = run.ledger_head();
        let answer = remove(&mut run, &b);
        assert!(answer.get("result").is_some(), "{answer}");
        assert_eq!(run.state(&reading), RequestState::Cancelled);
        assert_eq!(run.ledger_head(), head + 1);
        assert_eq!(ledger_row(&run, head + 1).0, "owner.remove_agent");
        let moves: i64 = raw_connection(&run)
            .query_row(
                "SELECT COUNT(*) FROM ledger AS l, json_each(l.payload, '$.mutations') AS m \
                 WHERE l.seq = ?1 AND json_extract(m.value, '$.op') = 'request_moved' \
                 AND json_extract(m.value, '$.request_id') = ?2 \
                 AND json_extract(m.value, '$.status.state') = 'cancelled'",
                rusqlite::params![i64::try_from(head + 1).unwrap(), reading.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(moves, 1);
        let core = run.core();
        assert!(!core.failed_reads.contains_key(&reading));
        assert!(!core.in_flight.values().any(|j| j.request_id == reading));
        assert!(!core.orders.values().any(|o| o.request_id == reading));

        run.now += RetryPolicy::PLAN.backoff_ms[0];
        let head = run.ledger_head();
        let out = run.tick();
        assert!(out.jobs.is_empty(), "the pump handed out work");
        assert_eq!(run.ledger_head(), head);
        assert_eq!(run.state(&reading), RequestState::Cancelled);
        run.verify();
    }

    /// ct18 (B.11.3, D.5; ruling R5-147) for a removal: answers that come after `remove_agent`
    /// for the work of requests it cancelled change nothing: a `ProofDone` for a
    /// classification in flight, a `SystemProofDone` for an update's observation before its
    /// classification, an `ObserveDone` for another update whose observe order was in flight,
    /// and a second `AttemptDone` for a change that X22 cancelled at its first answer. Removal
    /// cancels no request that has a reconcile order (it leaves `outcome_unknown` and
    /// `reconciling` as they are), so the `ReconcileDone` is one whose order nothing holds.
    /// None writes a row, hands out an order or a job, or halts.
    #[test]
    fn late_answers_for_the_work_a_removal_ended_change_nothing() {
        let mut run = Run::new();
        let b = agent_in_session(&mut run);
        let (classified, out) = run.propose();
        let classification = job(&out, &classified, ProofPurpose::Classification);
        let (observed, out) = propose_update(&mut run);
        let system = system_jobs(&out).remove(0);
        let (observing, out) = propose_update(&mut run);
        let permitted = run.prove_system(system_permit(&system_jobs(&out)[0]));
        let observe = observes(&permitted).remove(0);
        let change = run.pending();
        let (lasting, fresh) = run.approve(&change, DurationKind::UntilRevoked);
        let out = run.prove(done(&fresh, "permit", &[&lasting]));
        let order = orders(&out).remove(0);

        let (answer, _) = remove_out(&mut run, &b);
        assert!(answer.get("result").is_some(), "{answer}");
        for request in [&classified, &observed, &observing] {
            assert_eq!(run.state(request), RequestState::Cancelled, "{request:?}");
        }
        let transient = AttemptReport::Transient {
            retry_after_ms: None,
        };
        let _ = run.attempt(&order, transient.clone());
        assert_eq!(run.state(&change), RequestState::Cancelled);

        let head = run.ledger_head();
        let mut outs = vec![
            run.prove(done(&classification, "permit", &[])),
            run.prove_system(system_permit(&system)),
            run.observed(&observe, found(NAMED)),
            run.attempt(&order, transient),
        ];
        let late = crate::ports::ReconcileDone {
            order_id: 9_999,
            read_back: crate::ports::ReadBack::NotFound,
            finished_at_ms: run.now,
            account_signal: None,
        };
        outs.push(run.step(|core| core.reconciled(late, None).unwrap()));
        for out in &outs {
            assert!(out.jobs.is_empty(), "a late answer handed out work");
            assert!(out.agent.is_empty() && out.notices.is_empty());
        }
        assert_eq!(run.ledger_head(), head);
        for request in [&classified, &observed, &observing, &change] {
            assert_eq!(run.state(request), RequestState::Cancelled, "{request:?}");
        }
        run.verify();
    }

    /// X22 at a start (A.4.8 `broker.started`; ruling R6-17): a read of a removed agent found
    /// in `dispatching` finishes its attempt `no_answer_in_time`, moves to `retry_wait` and on
    /// to `cancelled` by `AgentRemoved` in the recovery's commit. `remove_agent` leaves the
    /// read dispatching; the kill comes before its provider answers.
    #[test]
    fn a_removed_agents_read_found_dispatching_at_a_start_is_cancelled() {
        let mut run = Run::new();
        let b = agent_in_session(&mut run);
        let (reading, _, _) = dispatched_read(&mut run);
        let answer = remove(&mut run, &b);
        assert!(answer.get("result").is_some(), "{answer}");
        assert_eq!(run.state(&reading), RequestState::Dispatching);
        let head = run.ledger_head();
        run.now += 1_000;
        let _ = run.restart();
        assert_eq!(run.state(&reading), RequestState::Cancelled);
        assert_eq!(
            read_outcomes(&mut run, &reading),
            vec![Some(fabric_storage::ReadOutcome::NoAnswerInTime)]
        );
        let (operation_type, ops) = ledger_row(&run, head + 1);
        assert_eq!(operation_type, "broker.started");
        let moves = ops.iter().filter(|op| *op == "request_moved").count();
        assert_eq!(moves, 2, "{ops:?}");
        assert!(run.core().failed_reads.is_empty());
        run.verify();
    }

    /// X22 leaves the agents that are approved alone: an approved agent's read answered
    /// `Stopped` goes to `retry_wait` and stays there, and a seeded agent's change answered
    /// `Transient` too. Only an agent with an enrollment that is not approved is matched (R6-13).
    #[test]
    fn x22_leaves_an_approved_and_a_seeded_agents_retry_alone() {
        let mut run = Run::new();
        let _ = agent_in_session(&mut run);
        let (reading, _, order) = dispatched_read(&mut run);
        let _ = read_answer(&mut run, &order, crate::ports::ReadAnswer::Stopped);
        assert_eq!(run.state(&reading), RequestState::RetryWait);

        let mut run = Run::new();
        run.setup();
        let change = run.pending();
        let (lasting, fresh) = run.approve(&change, DurationKind::UntilRevoked);
        let out = run.prove(done(&fresh, "permit", &[&lasting]));
        let order = orders(&out).remove(0);
        let _ = run.attempt(
            &order,
            AttemptReport::Transient {
                retry_after_ms: None,
            },
        );
        assert_eq!(run.state(&change), RequestState::RetryWait);
        run.verify();
    }
}
