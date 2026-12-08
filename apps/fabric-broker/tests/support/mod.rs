//! An in-process driver of the broker's authority core (`fabric_broker_core::Broker`), shared by
//! the tests that need a card the real `open_card` opened and the fresh-permit job the real core
//! hands out after an approval (tests p09 and p10 of the CD-W04 design, D40).
//!
//! It is a small copy of the core's own test harness (`crates/fabric-broker-core/tests/common`):
//! the public test key, a temporary data directory of its own, a clock the test moves, an
//! Isabelle prover and the practice provider attached, and a scripted classification. No prover
//! and no provider run here: the test answers the classification itself and takes the
//! fresh-permit job from the output. A call that names an event is observed before its
//! classification and again before its fresh permit, so the driver plays that too, by hand: an
//! Isabelle `Permit` for the system proof, bound to its digest, and a provider that found the
//! event at the revision the call names. The answer to a call that inserts a request is held
//! until the request settles, so the driver learns the request's id from the call's own output:
//! the reply when it left in that step, otherwise the request of the classification job or the
//! request the system proof job serves; `reply_to` finds a later reply in any output.
//!
//! [`Core::practice`] is the same driver seeded with the built-in agent's own account and
//! calendar, which the practice provider accepts, and with a practice calendar of its own. On
//! it a test asks for a read, approves its card, carries out its read order on the practice
//! provider and asks for its result; the test answers every proof itself, by hand or with the
//! gate. The driver keeps a transcript of every agent frame, owner frame and stderr line the
//! core wrote, from its start on, and the list of its owner frames in order.
//!
//! Seeding, the built-in agent and the practice calendar are for debug builds only
//! (`fabric_broker_core::Seed`), so every user of this driver is too.

#![allow(
    dead_code,
    reason = "each test binary uses a part of the shared driver"
)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fabric_broker::practice::{Faults, PracticeCalendar};
use fabric_broker::synthetic::SyntheticAgent;
use fabric_broker_core::ports::{
    AgentInput, ConnectionId, GrantFact, ObserveAnswer, ObserveDone, ObservedEvent, ProofDone,
    ProofJob, ProverIdentity, ProverKind, ProverStatus, Provider, ReadDone, ReadOrder,
    SystemProofDone,
};
use fabric_broker_core::{
    Attachments, Broker, Input, Job, Output, PROVIDER_CALL_MS, ProviderKind, Seed, SeedAgent,
    Settings, format_timestamp,
};
use fabric_desktop_contracts::agent::EventView;
use fabric_desktop_contracts::owner::{
    Account, Change, Destination, ProofOutcome, ProofPurpose, ProofReport, Ruling,
};
use fabric_desktop_contracts::scalar::{Id, Label};
use fabric_desktop_contracts::{Entry, Frame, decode, decode_record};
use fabric_storage::{OpenOptions, Store, TestKey};
use serde_json::{Value, json};

/// The start time of every run: 2026-11-20T16:00:00.000Z, as in the core's tests.
pub const T0: u64 = 1_795_190_400_000;
/// The enrolled agent.
pub const AGENT: &str = "agent-a";
/// The connected account.
pub const ACCOUNT: &str = "acct-1";
/// Its plain selected calendar.
pub const CALENDAR: &str = "cal-primary";
/// Its Agent Drafts calendar.
pub const DRAFTS: &str = "cal-drafts";
/// The agent's connection.
pub const CONNECTION: u64 = 1;
/// The built-in agent's account, which the practice provider accepts.
pub const PRACTICE_ACCOUNT: &str = fabric_broker::synthetic::ACCOUNT_ID;
/// The built-in agent's calendar, the practice calendar's one calendar.
pub const PRACTICE_CALENDAR: &str = fabric_broker::synthetic::CALENDAR_ID;
/// The start of the day of the practice calendar's seeded event, seven days after `T0`:
/// 2026-11-27T00:00:00.000Z. The event is from 09:00 to 10:00 UTC that day.
pub const PRACTICE_DAY_MS: u64 = 1_795_737_600_000;
/// One day in milliseconds.
pub const DAY_MS: u64 = 86_400_000;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// A directory under the system's temporary directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> TempDir {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "fabric-broker-driver-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("a fresh temporary directory");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An id the test knows is valid.
#[must_use]
pub fn id(value: &str) -> Id {
    Id::new(value).unwrap_or_else(|e| panic!("{value} is not an id: {e}"))
}

/// The bytes of a JSON value, for `decode_record`, which reads a contract record from them as
/// the contract reads it.
fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("a JSON value serializes")
}

/// The arguments of a `propose_create` on `ACCOUNT` and `calendar`.
#[must_use]
pub fn create_params(calendar: &str) -> Value {
    json!({
        "account_id": ACCOUNT,
        "calendar_id": calendar,
        "event": {
            "title": "Plan the week",
            "start": {"date_time": "2026-11-27T10:00:00+01:00", "zone": "Europe/Berlin"},
            "end": {"date_time": "2026-11-27T11:00:00+01:00", "zone": "Europe/Berlin"},
            "description": null,
            "location": null
        },
        "task": "Plan the week."
    })
}

/// The connected `ACCOUNT` with `CALENDAR` as a plain calendar and `DRAFTS` as its Agent Drafts
/// calendar, both selected and owned.
#[must_use]
pub fn account() -> Account {
    let value = json!({
        "account_id": ACCOUNT,
        "revision": 1,
        "state": "connected",
        "email": "owner@example.com",
        "calendars": [
            {"calendar_id": CALENDAR, "name": "Calendar", "access": "owner", "selected": true,
             "agent_drafts": false},
            {"calendar_id": DRAFTS, "name": "Agent Drafts", "access": "owner", "selected": true,
             "agent_drafts": true}
        ]
    });
    decode_record(&bytes(&value)).unwrap_or_else(|e| panic!("not an account ({e:?}): {value}"))
}

/// The arguments of a read of the titles and times on the practice calendar over the day of its
/// seeded event.
#[must_use]
pub fn practice_read_params() -> Value {
    json!({
        "account_id": PRACTICE_ACCOUNT,
        "calendar_ids": [PRACTICE_CALENDAR],
        "window": {
            "start": format_timestamp(PRACTICE_DAY_MS).as_str(),
            "end": format_timestamp(PRACTICE_DAY_MS + DAY_MS).as_str()
        },
        "fields": ["time", "title"],
        "task": "See what is on Friday."
    })
}

/// One broker core in its own data directory, with an Isabelle prover and the practice provider
/// attached (the attachments of a run that can carry out a change, D40), one agent seeded and
/// connected, and its account seeded.
pub struct Core {
    _dir: TempDir,
    broker: Broker,
    /// The clock the test moves.
    pub now: u64,
    counter: u64,
    /// The revision each pending request's call names, for a call that names an event.
    revisions: HashMap<String, String>,
    /// The practice calendar the driver's provider answers on, when it has one.
    calendar: Option<PracticeCalendar>,
    /// Every agent frame, owner frame and stderr line the core wrote, step by step: each
    /// step's agent frames, then its owner frames, then its stderr lines.
    pub transcript: Vec<String>,
    /// Every owner frame the core wrote, in order, each a line without its line feed.
    pub owner_lines: Vec<String>,
}

impl Core {
    /// Starts the core at `T0`, seeds `AGENT` and `account()`, and connects `AGENT`.
    #[must_use]
    pub fn start(label: &str) -> Core {
        let seed = Seed {
            agents: vec![SeedAgent {
                agent_id: id(AGENT),
                registered_name: Label::new(AGENT).expect("a label"),
                destination: Destination::Local {
                    endpoint: Label::new("in-process").expect("a label"),
                },
            }],
            accounts: vec![account()],
        };
        Core::begin(label, &seed, AGENT, None)
    }

    /// Starts the core at `T0`, seeds the built-in agent with its own account and calendar
    /// (`SyntheticAgent::seed`, with the agent's list grant), connects it, and makes a practice
    /// calendar whose seeded event is on `PRACTICE_DAY_MS`. The practice provider accepts that
    /// account and calendar (row C3 of E.1.4).
    #[must_use]
    pub fn practice(label: &str) -> Core {
        let calendar = PracticeCalendar::new(T0, Faults::default());
        Core::begin(
            label,
            &SyntheticAgent::seed(),
            fabric_broker::synthetic::AGENT_ID,
            Some(calendar),
        )
    }

    /// Starts the core at `T0` with `seed`, and connects `agent`.
    fn begin(label: &str, seed: &Seed, agent: &str, calendar: Option<PracticeCalendar>) -> Core {
        let dir = TempDir::new(label);
        let data_dir = dir.0.join("data");
        let opener = Box::new(move |now_ms| {
            Store::open(OpenOptions {
                data_dir: data_dir.clone(),
                key: Box::new(TestKey),
                now_ms,
            })
        });
        let attachments = Attachments {
            prover: Some(ProverIdentity {
                kind: ProverKind::Isabelle,
                health: ProverStatus::Ready,
            }),
            provider: Some(ProviderKind::Practice),
        };
        let (broker, started) = Broker::start(
            opener,
            Settings::cd_w04("0.1.0 CD-W04 test".to_owned()),
            attachments,
            Box::new(|_, _| None),
            T0,
        )
        .unwrap_or_else(|e| panic!("the core does not start: {e}"));
        let mut core = Core {
            _dir: dir,
            broker,
            now: T0,
            counter: 0,
            revisions: HashMap::new(),
            calendar,
            transcript: Vec::new(),
            owner_lines: Vec::new(),
        };
        assert!(
            started.halt.is_none(),
            "the core halted: {:?}",
            started.halt
        );
        core.record(&started);
        let seeded = core.broker.seed(seed, core.now);
        core.record(&seeded);
        let _ = core.handle(Input::Agent(AgentInput::Connect {
            connection: ConnectionId(CONNECTION),
            agent_id: id(agent),
        }));
        core
    }

    /// One input to the core at `now`; the frames and stderr lines it wrote join the
    /// transcript. A halt fails the test.
    pub fn handle(&mut self, input: Input) -> Output {
        let output = self.broker.handle(input, self.now);
        assert!(output.halt.is_none(), "the core halted: {:?}", output.halt);
        self.record(&output);
        output
    }

    /// Adds the frames and stderr lines of `output` to the transcript.
    fn record(&mut self, output: &Output) {
        let agent = output.agent.iter().map(|r| r.frame.to_line());
        let owner: Vec<String> = output.owner.iter().map(Frame::to_line).collect();
        self.transcript.extend(agent);
        self.transcript.extend(owner.iter().cloned());
        self.owner_lines.extend(
            owner
                .iter()
                .map(|line| line.trim_end_matches('\n').to_owned()),
        );
        self.transcript.extend(output.stderr.iter().cloned());
    }

    /// The lines of the transcript that hold `needle`.
    #[must_use]
    pub fn transcript_holding(&self, needle: &str) -> Vec<String> {
        self.transcript
            .iter()
            .filter(|line| line.contains(needle))
            .cloned()
            .collect()
    }

    /// Moves the clock on by `ms` and gives the core one tick.
    pub fn tick_after(&mut self, ms: u64) -> Output {
        self.now += ms;
        self.handle(Input::Tick)
    }

    fn next(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}-{}", self.counter)
    }

    /// Sends one owner request; returns its response.
    pub fn owner(&mut self, method: &str, params: Value) -> Value {
        let id = self.next("owner");
        let line = serde_json::to_vec(&json!({
            "protocol": "fabric-desktop/1",
            "id": id,
            "method": method,
            "params": params
        }))
        .expect("a JSON value serializes");
        let output = self.handle(Input::OwnerLine(line));
        output
            .owner
            .iter()
            .find(|f| matches!(f, Frame::OwnerResponse(_)) && f.to_value()["id"] == json!(id))
            .unwrap_or_else(|| panic!("no owner response to {method}"))
            .to_value()
    }

    /// The result of an owner request that must succeed.
    pub fn ok(&mut self, method: &str, params: Value) -> Value {
        let response = self.owner(method, params);
        match response.get("result") {
            Some(result) => result.clone(),
            None => panic!("expected a result: {response}"),
        }
    }

    /// The snapshot.
    pub fn snapshot(&mut self) -> Value {
        self.ok("get_snapshot", json!({}))
    }

    /// Subscribes the owner at the snapshot's cursor, so the notices of every later step join
    /// the transcript.
    pub fn subscribe(&mut self) {
        let cursor = self.snapshot()["cursor"].clone();
        let answer = self.ok("subscribe", json!({"cursor": cursor}));
        assert_eq!(answer["cursor"], cursor);
    }

    /// Activates the profile `profile_id` at the profiles revision of the snapshot.
    pub fn activate(&mut self, profile_id: &str) {
        let revision = self.snapshot()["profiles"]["revision"].clone();
        let _ = self.ok(
            "save_profile",
            json!({
                "expected_revision": revision,
                "change": {"kind": "activate", "profile_id": profile_id}
            }),
        );
    }

    /// Saves a custom profile with `rows`, acknowledging its expansion when it widens, and
    /// activates it.
    pub fn activate_custom(&mut self, name: &str, rows: &Value) {
        let revision = self.snapshot()["profiles"]["revision"].clone();
        let save = |acknowledged: Value| {
            json!({"expected_revision": revision,
                   "change": {"kind": "save_custom",
                              "profile": {"profile_id": null, "name": name, "rows": rows},
                              "acknowledged_expansion": acknowledged}})
        };
        let response = self.owner("save_profile", save(Value::Null));
        let answer = match response.get("error") {
            Some(refusal) => {
                assert_eq!(refusal["code"], json!("expansion_not_acknowledged"));
                self.ok(
                    "save_profile",
                    save(refusal["detail"]["expansion_digest"].clone()),
                )
            }
            None => response["result"].clone(),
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
        self.activate(&profile_id);
    }

    /// The redacted details of a request.
    pub fn details(&mut self, request_id: &str) -> Value {
        self.ok(
            "get_request_details",
            json!({"request_id": request_id, "redaction": "redacted"}),
        )
    }

    /// The duration the card of `request_id` proposes.
    pub fn proposed(&mut self, request_id: &str) -> String {
        self.details(request_id)["card"]["proposed_duration"]["kind"]
            .as_str()
            .expect("the request has a card")
            .to_owned()
    }

    /// One agent call of `tool` whose classification the test answers `need_approval`: the
    /// request waits in `pending_approval` with a card the real `open_card` opened.
    pub fn pending(&mut self, tool: &str, params: Value) -> String {
        let call_id = self.next("call");
        let line = serde_json::to_vec(&json!({
            "protocol": "fabric-desktop/1",
            "id": call_id,
            "method": tool,
            "params": &params
        }))
        .expect("a JSON value serializes");
        let request = match decode(Entry::AgentRequest, &line) {
            Ok(Frame::AgentRequest(request)) => request,
            other => panic!("not an agent request: {other:?}"),
        };
        let output = self.handle(Input::Agent(AgentInput::Call {
            connection: ConnectionId(CONNECTION),
            request,
        }));
        let request_id = request_made(&output, &call_id);
        let observed = output.jobs.iter().any(|j| matches!(j, Job::ProveSystem(_)));
        if let Some(revision) = named_revision(&params) {
            self.revisions
                .insert(request_id.clone(), revision.to_owned());
        }
        let output = match named_revision(&params) {
            Some(revision) if observed => self.observe(&output, revision),
            _ => output,
        };
        let job = job_for(&output, &request_id, ProofPurpose::Classification);
        let _ = self.handle(Input::ProofDone(need_approval(&job)));
        assert_eq!(
            self.details(&request_id)["request"]["status"]["state"],
            json!("pending_approval"),
            "{tool}"
        );
        request_id
    }

    /// Plays the observation of the event a call names: an Isabelle `Permit` for the one
    /// system job in `output`, bound to its digest, then a provider that found the event at
    /// `revision`. Returns the output of the answer, which holds the classification job.
    fn observe(&mut self, output: &Output, revision: &str) -> Output {
        let jobs: Vec<_> = output
            .jobs
            .iter()
            .filter_map(|j| match j {
                Job::ProveSystem(job) => Some(job.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(jobs.len(), 1, "expected one system job");
        let permit = SystemProofDone {
            job_id: jobs[0].job_id,
            proof_id: Some(id(&format!("sysproof-{}", jobs[0].job_id))),
            outcome: ProofOutcome::Permit,
            action_digest: Some(jobs[0].action_digest.clone()),
            failing_rule: None,
            undecided_reason: None,
            check_theory_text: None,
            cause: None,
        };
        let permitted = self.handle(Input::SystemProofDone(permit));
        let orders: Vec<_> = permitted
            .jobs
            .iter()
            .filter_map(|j| match j {
                Job::Observe(order) => Some(order.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(orders.len(), 1, "expected one observe order");
        let order = &orders[0];
        let event = ObservedEvent {
            calendar: order.target.calendar.clone(),
            event_id: order.event_id.as_str().to_owned(),
            revision: revision.to_owned(),
            fabric_created: false,
            recurring: false,
            default_type: true,
            timed: true,
            invitation: false,
            attendees: Vec::new(),
            occurrence_start_ms: None,
        };
        let before: EventView = decode_record(&bytes(&json!({
            "event_id": order.event_id.as_str(),
            "revision": revision,
            "calendar_id": order.target.calendar.calendar_id,
            "fabric_created": false,
            "occurrence": null,
            "time": null,
            "title": null,
            "location": null,
            "description": null,
            "attendees": null,
            "organizer": null,
            "own_response": null
        })))
        .expect("an event view");
        let evidence = bytes(&json!({"id": order.event_id.as_str(), "etag": revision}));
        self.handle(Input::Observed(ObserveDone {
            order_id: order.order_id,
            answer: ObserveAnswer::Found {
                event,
                before,
                evidence,
            },
            finished_at_ms: self.now,
            account_signal: None,
        }))
    }

    /// Approves a pending request for `duration` at its current revision and digest; returns
    /// the new grant's id and the fresh-permit job the approval started, after the observation
    /// of the event the call names when one started.
    pub fn approve(&mut self, request_id: &str, duration: &str) -> (String, ProofJob) {
        let details = self.details(request_id);
        let request = &details["request"];
        let line = serde_json::to_vec(&json!({
            "protocol": "fabric-desktop/1",
            "id": self.next("decide"),
            "method": "decide_request",
            "params": {
                "request_id": request_id,
                "request_digest": request["request_digest"],
                "expected_revision": request["revision"],
                "decision": "approve",
                "selected": null,
                "duration": {"kind": duration}
            }
        }))
        .expect("a JSON value serializes");
        let output = self.handle(Input::OwnerLine(line));
        let response = output
            .owner
            .iter()
            .find(|f| matches!(f, Frame::OwnerResponse(_)))
            .expect("an answer to decide_request")
            .to_value();
        let grant = response["result"]["approval"]["grant_id"]
            .as_str()
            .unwrap_or_else(|| panic!("the approval was refused: {response}"))
            .to_owned();
        let observed = output.jobs.iter().any(|j| matches!(j, Job::ProveSystem(_)));
        let output = match self.revisions.get(request_id).cloned() {
            Some(revision) if observed => self.observe(&output, &revision),
            _ => output,
        };
        (
            grant,
            job_for(&output, request_id, ProofPurpose::FreshPermit),
        )
    }

    /// Approves the list card `request_id` for `duration`. No fresh proof follows: the list is
    /// cancelled in the approval's own step, since its call was answered when the card opened.
    /// Then the agent lists again. Returns the new grant and the classification job of that
    /// second list, with the new grant among its grants as the approval made it: a one-request
    /// grant has ended with its list and is offered to no other request, so it is added.
    pub fn approve_list(&mut self, request_id: &str, duration: &str) -> (String, ProofJob) {
        let cursor = self.snapshot()["cursor"].clone();
        let _ = self.ok("subscribe", json!({"cursor": cursor}));
        let details = self.details(request_id);
        let request = &details["request"];
        let line = serde_json::to_vec(&json!({
            "protocol": "fabric-desktop/1",
            "id": self.next("decide"),
            "method": "decide_request",
            "params": {
                "request_id": request_id,
                "request_digest": request["request_digest"],
                "expected_revision": request["revision"],
                "decision": "approve",
                "selected": null,
                "duration": {"kind": duration}
            }
        }))
        .expect("a JSON value serializes");
        let output = self.handle(Input::OwnerLine(line));
        assert!(output.jobs.is_empty(), "an approved list started a proof");
        let response = output
            .owner
            .iter()
            .find(|f| matches!(f, Frame::OwnerResponse(_)))
            .expect("an answer to decide_request")
            .to_value();
        let grant_id = response["result"]["approval"]["grant_id"]
            .as_str()
            .unwrap_or_else(|| panic!("the approval was refused: {response}"))
            .to_owned();
        let grant = output
            .owner
            .iter()
            .filter_map(|f| match f {
                Frame::OwnerNotice(n) => match &n.change {
                    Change::Grant(g) if g.grant_id.as_str() == grant_id && g.ended.is_none() => {
                        Some(g.clone())
                    }
                    _ => None,
                },
                _ => None,
            })
            .next()
            .expect("the notice of the new grant");
        assert_eq!(
            self.details(request_id)["request"]["status"]["state"],
            json!("cancelled")
        );
        let call_id = self.next("call");
        let line = serde_json::to_vec(&json!({
            "protocol": "fabric-desktop/1",
            "id": call_id,
            "method": "fabric_calendar_list",
            "params": {}
        }))
        .expect("a JSON value serializes");
        let call = match decode(Entry::AgentRequest, &line) {
            Ok(Frame::AgentRequest(call)) => call,
            other => panic!("not an agent request: {other:?}"),
        };
        let output = self.handle(Input::Agent(AgentInput::Call {
            connection: ConnectionId(CONNECTION),
            request: call,
        }));
        let next = request_made(&output, &call_id);
        let mut job = job_for(&output, &next, ProofPurpose::Classification);
        if !job
            .facts
            .grants
            .iter()
            .any(|g| g.grant.grant_id == grant.grant_id)
        {
            job.facts.grants.push(GrantFact {
                grant,
                used: false,
                ended: false,
            });
        }
        (grant_id, job)
    }
}

impl Core {
    /// One agent call of `method` with `params` on the agent's connection; returns its call id
    /// and the output of its step.
    pub fn call(&mut self, method: &str, params: Value) -> (String, Output) {
        let call_id = self.next("call");
        let line = serde_json::to_vec(&json!({
            "protocol": "fabric-desktop/1",
            "id": call_id,
            "method": method,
            "params": params
        }))
        .expect("a JSON value serializes");
        let request = match decode(Entry::AgentRequest, &line) {
            Ok(Frame::AgentRequest(request)) => request,
            other => panic!("not an agent request: {other:?}"),
        };
        let output = self.handle(Input::Agent(AgentInput::Call {
            connection: ConnectionId(CONNECTION),
            request,
        }));
        (call_id, output)
    }

    /// One agent call that makes a request; returns its call id, the request and the output.
    pub fn propose(&mut self, method: &str, params: Value) -> (String, String, Output) {
        let (call_id, output) = self.call(method, params);
        let request_id = request_made(&output, &call_id);
        (call_id, request_id, output)
    }

    /// The reply to a status call on `request_id`, which leaves in its own step.
    pub fn status(&mut self, request_id: &str) -> Value {
        let (call_id, output) =
            self.call("fabric_request_status", json!({"request_id": request_id}));
        reply_to(&output, &call_id).expect("a status call is answered at once")
    }

    /// The state of `request_id`.
    pub fn state(&mut self, request_id: &str) -> String {
        self.details(request_id)["request"]["status"]["state"]
            .as_str()
            .expect("a state")
            .to_owned()
    }

    /// Approves the card of `request_id` for `duration` at its current revision and digest;
    /// returns the new grant and the output of the decision, which holds the fresh-permit job
    /// of a request that names no event.
    pub fn approve_card(&mut self, request_id: &str, duration: &str) -> (String, Output) {
        let details = self.details(request_id);
        let request = &details["request"];
        let id = self.next("decide");
        let line = serde_json::to_vec(&json!({
            "protocol": "fabric-desktop/1",
            "id": id,
            "method": "decide_request",
            "params": {
                "request_id": request_id,
                "request_digest": request["request_digest"],
                "expected_revision": request["revision"],
                "decision": "approve",
                "selected": null,
                "duration": {"kind": duration}
            }
        }))
        .expect("a JSON value serializes");
        let output = self.handle(Input::OwnerLine(line));
        let response = output
            .owner
            .iter()
            .find(|f| matches!(f, Frame::OwnerResponse(_)) && f.to_value()["id"] == json!(id))
            .expect("an answer to decide_request")
            .to_value();
        let grant = response["result"]["approval"]["grant_id"]
            .as_str()
            .unwrap_or_else(|| panic!("the approval was refused: {response}"))
            .to_owned();
        (grant, output)
    }

    /// Revokes the live grant `grant_id` at its current revision.
    pub fn revoke(&mut self, grant_id: &str) {
        let grants = self.snapshot()["grants"].clone();
        let grant = grants
            .as_array()
            .expect("grants")
            .iter()
            .find(|g| g["grant_id"] == json!(grant_id))
            .cloned()
            .unwrap_or_else(|| panic!("no live grant {grant_id}"));
        let _ = self.ok(
            "revoke_grant",
            json!({"grant_id": grant_id, "expected_revision": grant["revision"]}),
        );
    }

    /// The live grant of the agent that names only the list tool: the list grant of its seed.
    pub fn list_grant(&mut self) -> String {
        self.snapshot()["grants"]
            .as_array()
            .expect("grants")
            .iter()
            .find(|g| g["tools"] == json!(["fabric_calendar_list"]))
            .and_then(|g| g["grant_id"].as_str())
            .expect("the seed's list grant")
            .to_owned()
    }

    /// Carries out `order` on the practice provider, with the bound the shell stamps on an
    /// order, and gives its answer to the core; returns the answer and the output of its step.
    pub fn carry_out(&mut self, order: &ReadOrder) -> (ReadDone, Output) {
        let calendar = self
            .calendar
            .as_ref()
            .expect("a practice driver carries out reads");
        let until = Instant::now() + Duration::from_millis(PROVIDER_CALL_MS);
        let done = calendar.provider().read(order, until);
        let output = self.handle(Input::ReadDone(done.clone()));
        (done, output)
    }

    /// The practice calendar's count of calls of every method of the provider, and of
    /// dispatches.
    #[must_use]
    pub fn provider_calls(&self) -> (u32, u32) {
        let calendar = self.calendar.as_ref().expect("a practice driver");
        (calendar.calls(), calendar.dispatches())
    }
}

/// The one read order in `output`.
#[must_use]
pub fn read_order(output: &Output) -> ReadOrder {
    let orders: Vec<ReadOrder> = output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Read(order) => Some(order.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(orders.len(), 1, "expected one read order");
    orders.into_iter().next().expect("one read order")
}

/// The proof jobs in `output`.
#[must_use]
pub fn proof_jobs(output: &Output) -> Vec<ProofJob> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Prove(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

/// The reply to `call_id` in `output`, if it left in that step.
#[must_use]
pub fn reply_to(output: &Output, call_id: &str) -> Option<Value> {
    output
        .agent
        .iter()
        .map(|r| r.frame.to_value())
        .find(|r| r["id"] == json!(call_id))
}

/// The request the call `call_id` made, from the call's own output: the reply when it left in
/// that step, otherwise the request of the one classification job, or the request the one
/// system proof job serves.
#[must_use]
pub fn request_made(output: &Output, call_id: &str) -> String {
    if let Some(reply) = reply_to(output, call_id) {
        return reply["result"]["request"]["request_id"]
            .as_str()
            .unwrap_or_else(|| panic!("the reply names no request: {reply}"))
            .to_owned();
    }
    let mut found: Vec<String> = output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Prove(p) if p.purpose == ProofPurpose::Classification => {
                Some(p.request_id.as_str().to_owned())
            }
            _ => None,
        })
        .collect();
    if found.is_empty() {
        found = output
            .jobs
            .iter()
            .filter_map(|j| match j {
                Job::ProveSystem(s) => s.serves.as_ref().map(|r| r.as_str().to_owned()),
                _ => None,
            })
            .collect();
    }
    found.dedup();
    assert_eq!(
        found.len(),
        1,
        "the output of {call_id} names no single request: {found:?}"
    );
    found.remove(0)
}

/// The one proof job of `request_id` for `purpose` in `output`.
#[must_use]
pub fn job_for(output: &Output, request_id: &str, purpose: ProofPurpose) -> ProofJob {
    let jobs: Vec<&ProofJob> = output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Prove(p) if p.request_id.as_str() == request_id && p.purpose == purpose => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(
        jobs.len(),
        1,
        "expected one {purpose:?} job for {request_id}"
    );
    jobs[0].clone()
}

/// The revision of the event a call's arguments name: an update's, an invitation's, a delete's
/// or a response's; `None` for a call that names no event.
fn named_revision(params: &Value) -> Option<&str> {
    params["event"]["revision"]
        .as_str()
        .or_else(|| params["target"]["event"]["revision"].as_str())
        .or_else(|| params["target"]["occurrence"]["revision"].as_str())
}

/// A scripted `need_approval` result for `job`, as the core's tests write one.
fn need_approval(job: &ProofJob) -> ProofDone {
    let proof_id = format!("proof-{}", job.job_id);
    let report = json!({
        "proof_id": proof_id,
        "request_id": job.request_id,
        "purpose": job.purpose,
        "outcome": "need_approval",
        "failing_rule": "test_rule",
        "rule_verdicts": [],
        "isabelle_version": "Isabelle2025",
        "theory_hash": format!("sha256:{}", "a".repeat(64)),
        "context_digest": format!("sha256:{}", "b".repeat(64)),
        "action_digest": job.action_digest,
        "started_at": format_timestamp(job.started_at_ms),
        "elapsed_ms": 10
    });
    let report: ProofReport = decode_record(&bytes(&report)).expect("a proof report");
    let ruling = json!({
        "rule": "test_rule",
        "explanation": "The test classification asks the owner.",
        "proof_id": proof_id
    });
    let ruling: Ruling = decode_record(&bytes(&ruling)).expect("a ruling");
    ProofDone {
        job_id: job.job_id,
        request_id: job.request_id.clone(),
        purpose: job.purpose,
        report: Some(report),
        ruling: Some(ruling),
        authorizing_grants: Vec::new(),
        undecided_reason: None,
        check_theory_text: None,
        cause: None,
    }
}
