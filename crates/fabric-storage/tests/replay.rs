//! Replay: the projection is the fold of the ledger's mutations (design 4, D3; 9.2 s13).
//!
//! Seeded random sequences of writes, each the kind of write the core makes (section 4's
//! operation types, revisions that rise by one, lifecycle moves the contract allows), touch
//! every projection table; `verify_replay` must rebuild all of them from the ledger. A
//! projection changed outside `apply` must make it fail.

mod common;

use std::path::Path;

use common::{
    T0, TempDir, agent_row, contract, count_rows, id, meta, new_store, open, preferences, raw, ts,
    verify,
};
use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::common::{CalendarRef, EventRef, ToolName};
use fabric_desktop_contracts::digest::sha256_hex;
use fabric_desktop_contracts::owner::{
    AgentClient, AttemptOutcome, CustomProfile, GrantEnd, GrantEndReason, LifecycleStatus,
    ProfileRows, ProofOutcome,
};
use fabric_desktop_contracts::scalar::{
    CustomProfileId, Digest, IanaZone, Label, PositiveCount, PublicKey,
};
use fabric_storage::{
    Actor, AttemptRow, AuthLostCause, AuthorizationRecord, AuthorizationState, CommandRow, Counter,
    EffectRow, EnrollmentRow, EnrollmentState, Fence, HeldResultRow, IdempotencyScope, Mutation,
    Notification, ObservationOutcome, ObservationPurpose, ObservationRow, OpMeta, ProofRecord,
    ProverKind, ProviderAccountRow, ProviderCalendarRow, PurgeCause, ReadAttemptRow, ReadOutcome,
    ReleaseKind, ReleaseRow, RequestRow, ResolutionCause, SessionEndReason, SessionRow, Store,
    StoreFault, SystemAction, SystemActionKind, SystemProofRecord, SystemProofRow, UndecidedCause,
};
use serde_json::{Value, json};

/// Every projection table the model writes (3.5: every table except `meta`, `ledger` and `audit`;
/// phase 2 design A.8.3: every table of migrations 2 and 3 but the two kept outside the ledger).
const PROJECTION_TABLES: [&str; 26] = [
    "runs",
    "counters",
    "profile_versions",
    "profile_state",
    "preferences",
    "recipient_sets",
    "recipient_set_versions",
    "accounts",
    "agents",
    "sessions",
    "requests",
    "grants",
    "proof_reports",
    "authorizations",
    "effects",
    "attempts",
    "commands",
    "enrollments",
    "enrollment_grants",
    "held_results",
    "releases",
    "read_attempts",
    "system_proofs",
    "observations",
    "provider_accounts",
    "provider_calendars",
];

/// The tables of a store outside the projection: `meta`, `ledger` and `audit` (3.5), and the two
/// kept outside the ledger (phase 2 design A.7).
const NOT_PROJECTION: [&str; 5] = [
    "meta",
    "ledger",
    "audit",
    "held_result_payloads",
    "observation_evidence",
];

/// The model's one Google account.
const GOOGLE_ACCOUNT: &str = "acct-google";

/// A small deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

fn digest_of(text: &str) -> Digest {
    Digest::new(format!("sha256:{}", sha256_hex(text))).unwrap()
}

fn status(state: &str) -> LifecycleStatus {
    contract(json!({ "state": state }))
}

fn scope() -> Value {
    json!({
        "calendars": [{ "account_id": "acct-1", "calendar_id": "cal-primary" }],
        "window": null,
        "fields": null,
        "recipients": null,
        "send_updates": null
    })
}

fn ruling(rule: &str, proof_id: &str) -> Value {
    json!({ "rule": rule, "explanation": "The profile asks the owner.", "proof_id": proof_id })
}

/// Where a request is in the pipeline the test drives.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    Received,
    Validating,
    ProvingClassification,
    PendingApproval,
    Approved,
    ProvingFreshPermit,
    Queued,
    Dispatching,
    /// A change whose attempt's outcome is unknown.
    OutcomeUnknown,
    /// A change being reconciled, before its read-back is proved.
    Reconciling,
    /// A change whose read-back is proved, before the read.
    ReconcileProved,
    Done,
}

#[derive(Clone, Debug)]
struct Pipeline {
    request_id: String,
    agent_id: String,
    revision: u64,
    stage: Stage,
    action: Action,
    grant_id: Option<String>,
    authorization_id: Option<String>,
    fresh_proof_id: Option<String>,
    effect_id: Option<String>,
    approved_path: bool,
}

impl Pipeline {
    /// Whether the request reads (availability or events): it holds a result and reserves no
    /// effect (phase 2 design A.4.8).
    fn reads(&self) -> bool {
        matches!(
            self.action.tool(),
            ToolName::CalendarAvailability | ToolName::CalendarRead
        )
    }
}

/// What the test knows of the store, so that each write it makes is one the core could make.
struct Model {
    rng: Rng,
    seed: u64,
    now: i64,
    run: i64,
    next: u64,
    agents: Vec<(String, u64, bool)>,
    sessions: Vec<(String, String)>,
    pause_epoch: u64,
    revocation_epoch: u64,
    preferences_revision: u64,
    sets: Vec<(String, u64, bool)>,
    accounts: Vec<(String, u64)>,
    custom_profiles: Vec<(String, u64)>,
    profiles_revision: u64,
    pipelines: Vec<Pipeline>,
    completed_approved: usize,
    undecided_with_cause: usize,
    /// Each enrollment's last row, and whether its list grant ended.
    enrollments: Vec<(EnrollmentRow, bool)>,
    /// Held results not yet released or purged: the read request, its agent and its grant.
    held: Vec<(String, String, String)>,
    releases: usize,
    /// Changes Google applied with content that differs (V23), and changes reconciled.
    differing: usize,
    reconciled: usize,
    /// The Google account once connected (phase 2 design D.8, D.9). It is not in the model's
    /// `accounts` list: only its own writes change it, and each keeps its provider rows in step
    /// with its record.
    google: Option<Google>,
    /// Google writes of each kind past the first sign-in and list: the sign-in lost, the sign-in
    /// made again, a calendar unlisted and a calendar listed again.
    google_auth_lost: usize,
    google_reconnected: usize,
    google_unlisted: usize,
    google_relisted: usize,
}

/// What the model knows of its Google account.
struct Google {
    account_revision: u64,
    connected: bool,
    provider: ProviderAccountRow,
    /// Each calendar's last row, listed or not.
    calendars: Vec<ProviderCalendarRow>,
}

impl Google {
    /// The account record: its state, and one calendar per listed provider calendar row.
    fn account_put(&self) -> Mutation {
        let calendars: Vec<Value> = self
            .calendars
            .iter()
            .filter(|row| row.listed)
            .map(|row| {
                json!({
                    "calendar_id": row.calendar_id.as_str(),
                    "name": "Google",
                    "access": row.access_role,
                    "selected": false,
                    "agent_drafts": false
                })
            })
            .collect();
        Mutation::AccountPut {
            account: contract(json!({
                "account_id": GOOGLE_ACCOUNT,
                "revision": self.account_revision,
                "state": if self.connected { "connected" } else if self.provider.subject.is_some() {
                    "reauthentication_required"
                } else {
                    "awaiting_consent"
                },
                "email": self.provider.subject.as_ref().map(|_| "google@example.com"),
                "calendars": calendars
            })),
        }
    }

    fn provider_put(&self) -> Mutation {
        Mutation::ProviderAccountPut {
            row: self.provider.clone(),
        }
    }
}

/// One write: its metadata, its mutations and what it is, for the failure message. A held read's
/// payload and an observation's or attempt's evidence are put right after the mutation at their
/// index (phase 2 design A.4.8).
struct Step {
    meta: OpMeta,
    mutations: Vec<Mutation>,
    what: String,
    payload: Option<(usize, String, Vec<u8>)>,
    evidence: Option<(usize, String, Vec<u8>)>,
}

impl Model {
    fn new(seed: u64) -> Model {
        Model {
            rng: Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1),
            seed,
            now: T0,
            run: 1,
            next: 0,
            agents: Vec::new(),
            sessions: Vec::new(),
            pause_epoch: 0,
            revocation_epoch: 0,
            preferences_revision: 0,
            sets: Vec::new(),
            accounts: Vec::new(),
            custom_profiles: Vec::new(),
            profiles_revision: 0,
            pipelines: Vec::new(),
            completed_approved: 0,
            undecided_with_cause: 0,
            enrollments: Vec::new(),
            held: Vec::new(),
            releases: 0,
            differing: 0,
            reconciled: 0,
            google: None,
            google_auth_lost: 0,
            google_reconnected: 0,
            google_unlisted: 0,
            google_relisted: 0,
        }
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}-{}-{}", self.seed, self.next)
    }

    fn tick(&mut self) -> i64 {
        self.now += 1 + i64::try_from(self.rng.below(3_000)).unwrap();
        self.now
    }

    fn fence(&self) -> Fence {
        Fence {
            pause_epoch: self.pause_epoch,
            revocation_epoch: self.revocation_epoch,
            event_revision: None,
        }
    }

    fn step(&self, meta: OpMeta, mutations: Vec<Mutation>, what: impl Into<String>) -> Step {
        Step {
            meta,
            mutations,
            what: what.into(),
            payload: None,
            evidence: None,
        }
    }

    /// An owner command's metadata and its dedup row (D23).
    fn command(&mut self, operation_type: &'static str, method: &str) -> (OpMeta, Mutation) {
        let now = self.now;
        let command_id = self.fresh("command");
        let mut m = meta(operation_type, Actor::owner(), now);
        m.idempotency = Some((IdempotencyScope::OwnerCommand, command_id.clone()));
        m.causation_id = Some(command_id.clone());
        let row = CommandRow {
            command_id: id(&command_id),
            method: method.to_owned(),
            digest: digest_of(&command_id),
            answer: format!(
                r#"{{"protocol":"fabric-desktop/1","id":"{command_id}","result":{{}}}}"#
            ),
        };
        (m, Mutation::CommandAnswered { row })
    }

    fn add_agent(&mut self) -> Step {
        let now = self.tick();
        let agent_id = self.fresh("agent");
        self.agents.push((agent_id.clone(), 1, false));
        let mut row = agent_row(&agent_id, 1, "Random agent");
        row.enrolled_at_ms = now;
        self.step(
            meta("broker.seed", Actor::broker(), now),
            vec![Mutation::AgentPut { agent: row }],
            format!("add {agent_id}"),
        )
    }

    /// One step of an enrollment, as the owner and the agent take them (phase 2 design A.6,
    /// A.4.8): `owner.add_agent`, `agent.prove_key` (a new key each time) or
    /// `owner.approve_agent` with the agents row, the approval and the list grant. An approved
    /// agent then acts as any other.
    fn enrollment_step(&mut self) -> Step {
        let now = self.tick();
        let pending: Vec<usize> = (0..self.enrollments.len())
            .filter(|&i| self.enrollments[i].0.state == EnrollmentState::Pending)
            .collect();
        if pending.is_empty() || self.rng.chance(30) {
            let agent_id = self.fresh("enrolled");
            let row = EnrollmentRow {
                enrollment_id: id(&agent_id),
                revision: 1,
                registered_name: Label::new("Enrolled agent").unwrap(),
                destination: contract(json!({ "kind": "cloud", "processor": "Anthropic" })),
                client: AgentClient::ClaudeDesktop,
                state: EnrollmentState::Pending,
                public_key: None,
                added_at_ms: now,
                key_proven_at_ms: None,
                approved_at_ms: None,
                removed_at_ms: None,
            };
            self.enrollments.push((row.clone(), false));
            let (m, answered) = self.command("owner.add_agent", "add_agent");
            return self.step(
                m,
                vec![Mutation::EnrollmentPut { enrollment: row }, answered],
                format!("add enrollment {agent_id}"),
            );
        }
        let i = pending[usize::try_from(self.rng.below(pending.len() as u64)).unwrap()];
        let old = self.enrollments[i].0.clone();
        let agent_id = old.enrollment_id.as_str().to_owned();
        if old.public_key.is_none() || self.rng.chance(30) {
            self.next += 1;
            let row = EnrollmentRow {
                revision: old.revision + 1,
                public_key: Some(PublicKey::new(format!("ed25519:{:064x}", self.next)).unwrap()),
                key_proven_at_ms: Some(now),
                ..old
            };
            self.enrollments[i].0 = row.clone();
            return self.step(
                meta("agent.prove_key", Actor::agent(id(&agent_id)), now),
                vec![Mutation::EnrollmentPut { enrollment: row }],
                format!("prove the key of {agent_id}"),
            );
        }
        let row = EnrollmentRow {
            revision: old.revision + 1,
            state: EnrollmentState::Approved,
            approved_at_ms: Some(now),
            ..old
        };
        self.enrollments[i].0 = row.clone();
        self.agents.push((agent_id.clone(), 1, false));
        let mut agent = agent_row(&agent_id, 1, "Enrolled agent");
        agent.enrolled_at_ms = now;
        let grant = contract(json!({
            "grant_id": format!("list-{agent_id}"),
            "revision": 1,
            "agent_id": agent_id,
            "purpose": "",
            "tools": ["fabric_calendar_list"],
            "scope": {
                "calendars": [], "window": null, "fields": null, "recipients": null,
                "send_updates": null
            },
            "term": { "kind": "until_revoked", "expires_at": null },
            "origin": { "enrollment_id": agent_id },
            "policy": { "profile_id": "careful", "version": 1 },
            "revocation_epoch": self.revocation_epoch,
            "created_at": ts(now),
            "ended": null
        }));
        let (m, answered) = self.command("owner.approve_agent", "approve_agent");
        self.step(
            m,
            vec![
                Mutation::AgentPut { agent },
                Mutation::EnrollmentPut { enrollment: row },
                Mutation::EnrollmentGrantInserted { grant },
                answered,
            ],
            format!("approve {agent_id}"),
        )
    }

    /// The owner revokes the list grant of an approved agent (G3).
    fn revoke_list(&mut self) -> Option<Step> {
        let live: Vec<usize> = (0..self.enrollments.len())
            .filter(|&i| {
                self.enrollments[i].0.state == EnrollmentState::Approved && !self.enrollments[i].1
            })
            .collect();
        if live.is_empty() {
            return None;
        }
        let now = self.tick();
        let i = live[usize::try_from(self.rng.below(live.len() as u64)).unwrap()];
        self.enrollments[i].1 = true;
        let agent_id = self.enrollments[i].0.enrollment_id.as_str().to_owned();
        self.revocation_epoch += 1;
        let (m, answered) = self.command("owner.revoke_grant", "revoke_grant");
        Some(self.step(
            m,
            vec![
                Mutation::GrantEnded {
                    grant_id: id(&format!("list-{agent_id}")),
                    revision: 2,
                    end: GrantEnd {
                        at: ts(now),
                        reason: GrantEndReason::RevokedByOwner,
                    },
                },
                Mutation::CounterRaised {
                    counter: Counter::RevocationEpoch,
                    to: self.revocation_epoch,
                },
                answered,
            ],
            format!("revoke the list grant of {agent_id}"),
        ))
    }

    /// The owner removes an enrollment before its approval.
    fn remove_pending(&mut self) -> Option<Step> {
        let pending: Vec<usize> = (0..self.enrollments.len())
            .filter(|&i| self.enrollments[i].0.state == EnrollmentState::Pending)
            .collect();
        if pending.is_empty() {
            return None;
        }
        let now = self.tick();
        let i = pending[usize::try_from(self.rng.below(pending.len() as u64)).unwrap()];
        let old = self.enrollments[i].0.clone();
        let agent_id = old.enrollment_id.as_str().to_owned();
        let row = EnrollmentRow {
            revision: old.revision + 1,
            state: EnrollmentState::Removed,
            removed_at_ms: Some(now),
            ..old
        };
        self.enrollments[i].0 = row.clone();
        let (m, answered) = self.command("owner.remove_agent", "remove_agent");
        Some(self.step(
            m,
            vec![Mutation::EnrollmentPut { enrollment: row }, answered],
            format!("remove {agent_id}"),
        ))
    }

    fn pause_agent(&mut self) -> Option<Step> {
        if self.agents.is_empty() {
            return None;
        }
        self.tick();
        let i = usize::try_from(self.rng.below(self.agents.len() as u64)).unwrap();
        let (agent_id, revision, paused) = self.agents[i].clone();
        self.agents[i] = (agent_id.clone(), revision + 1, !paused);
        let mut row = agent_row(&agent_id, revision + 1, "Random agent");
        row.paused = !paused;
        let (m, answered) = self.command("owner.pause_agent", "pause_agent");
        let mut mutations = vec![Mutation::AgentPut { agent: row }];
        if !paused {
            self.pause_epoch += 1;
            mutations.push(Mutation::CounterRaised {
                counter: Counter::PauseEpoch,
                to: self.pause_epoch,
            });
        }
        mutations.push(answered);
        Some(self.step(m, mutations, format!("pause {agent_id} -> {}", !paused)))
    }

    fn start_session(&mut self) -> Option<Step> {
        let free: Vec<String> = self
            .agents
            .iter()
            .map(|a| a.0.clone())
            .filter(|a| !self.sessions.iter().any(|s| &s.1 == a))
            .collect();
        if free.is_empty() {
            return None;
        }
        let now = self.tick();
        let agent_id = free[usize::try_from(self.rng.below(free.len() as u64)).unwrap()].clone();
        let session_id = self.fresh("session");
        self.sessions.push((session_id.clone(), agent_id.clone()));
        let session = SessionRow {
            session_id: id(&session_id),
            agent_id: id(&agent_id),
            run_id: self.run,
            started_at_ms: now,
            ended: None,
        };
        Some(self.step(
            meta("agent.connect", Actor::agent(id(&agent_id)), now),
            vec![Mutation::SessionStarted { session }],
            format!("connect {agent_id}"),
        ))
    }

    fn end_session(&mut self) -> Option<Step> {
        if self.sessions.is_empty() {
            return None;
        }
        let now = self.tick();
        let i = usize::try_from(self.rng.below(self.sessions.len() as u64)).unwrap();
        let (session_id, agent_id) = self.sessions.remove(i);
        Some(self.step(
            meta("agent.disconnect", Actor::agent(id(&agent_id)), now),
            vec![Mutation::SessionEnded {
                session_id: id(&session_id),
                at_ms: now,
                reason: SessionEndReason::Disconnected,
            }],
            format!("disconnect {session_id}"),
        ))
    }

    fn raise_revocation(&mut self) -> Step {
        self.tick();
        self.revocation_epoch += 1;
        let (m, answered) = self.command("owner.revoke_grant", "revoke_grant");
        let to = self.revocation_epoch;
        self.step(
            m,
            vec![
                Mutation::CounterRaised {
                    counter: Counter::RevocationEpoch,
                    to,
                },
                answered,
            ],
            format!("revocation epoch -> {to}"),
        )
    }

    fn save_preferences(&mut self) -> Step {
        self.tick();
        self.preferences_revision += 1;
        let (m, answered) = self.command("owner.save_preferences", "save_preferences");
        let revision = self.preferences_revision;
        self.step(
            m,
            vec![
                Mutation::PreferencesPut {
                    preferences: preferences(revision),
                },
                answered,
            ],
            format!("preferences -> {revision}"),
        )
    }

    fn save_group(&mut self) -> Step {
        let now = self.tick();
        let live: Vec<usize> = (0..self.sets.len()).filter(|&i| !self.sets[i].2).collect();
        let (set_id, revision) = if live.is_empty() || self.rng.chance(40) {
            let set_id = self.fresh("rset");
            self.sets.push((set_id.clone(), 1, false));
            (set_id, 1)
        } else {
            let i = live[usize::try_from(self.rng.below(live.len() as u64)).unwrap()];
            self.sets[i].1 += 1;
            (self.sets[i].0.clone(), self.sets[i].1)
        };
        let set = contract(json!({
            "recipient_set_id": set_id,
            "revision": revision,
            "source": { "kind": "local" },
            "definition": {
                "name": format!("Group {revision}"),
                "members": [format!("member{revision}@example.net")],
                "domains": []
            }
        }));
        let (m, answered) = self.command("owner.save_group", "save_group");
        self.step(
            m,
            vec![
                Mutation::RecipientSetVersionAdded { set, at_ms: now },
                answered,
            ],
            format!("group {set_id} -> {revision}"),
        )
    }

    fn delete_group(&mut self) -> Option<Step> {
        let live: Vec<usize> = (0..self.sets.len()).filter(|&i| !self.sets[i].2).collect();
        if live.is_empty() {
            return None;
        }
        let now = self.tick();
        let i = live[usize::try_from(self.rng.below(live.len() as u64)).unwrap()];
        self.sets[i].2 = true;
        let set_id = self.sets[i].0.clone();
        let (m, answered) = self.command("owner.save_group", "save_group");
        Some(self.step(
            m,
            vec![
                Mutation::RecipientSetDeleted {
                    recipient_set_id: id(&set_id),
                    at_ms: now,
                },
                answered,
            ],
            format!("delete group {set_id}"),
        ))
    }

    fn put_account(&mut self) -> Step {
        let now = self.tick();
        let (account_id, revision) = if self.accounts.is_empty() || self.rng.chance(30) {
            let account_id = if self.accounts.is_empty() {
                "acct-1".to_owned()
            } else {
                self.fresh("acct")
            };
            self.accounts.push((account_id.clone(), 1));
            (account_id, 1)
        } else {
            let i = usize::try_from(self.rng.below(self.accounts.len() as u64)).unwrap();
            self.accounts[i].1 += 1;
            (self.accounts[i].0.clone(), self.accounts[i].1)
        };
        let account = contract(json!({
            "account_id": account_id,
            "revision": revision,
            "state": "connected",
            "email": "owner@example.com",
            "calendars": [{
                "calendar_id": "cal-primary",
                "name": "Owner",
                "access": "owner",
                "selected": true,
                "agent_drafts": false
            }]
        }));
        self.step(
            meta("broker.seed", Actor::broker(), now),
            vec![Mutation::AccountPut { account }],
            format!("account {account_id} -> {revision}"),
        )
    }

    /// The Google account made, signed in and listed, as the core does it (phase 2 design D.8.1,
    /// D.8.2, D.9.2): `owner.connect_google` writes the account awaiting consent and its provider
    /// account with no subject; `provider.connect` sets the subject and the account `connected`;
    /// then its first calendar list.
    fn connect_google(&mut self) -> Vec<Step> {
        let (mut m, answered) = self.command("owner.connect_google", "connect_google");
        m.now_ms = self.tick();
        let mut google = Google {
            account_revision: 1,
            connected: false,
            provider: ProviderAccountRow {
                account_id: id(GOOGLE_ACCOUNT),
                revision: 1,
                provider: "google".to_owned(),
                subject: None,
                granted_scopes: Vec::new(),
                token_ref: None,
                connect_generation: 1,
                state_before_connect: None,
                connected_at_ms: None,
                refresh_token_ends_at_ms: None,
                calendars_listed_at_ms: None,
                last_connect_problem: None,
                auth_lost: None,
                revocation: None,
                last_list_problem: None,
                missing_scope: None,
            },
            calendars: Vec::new(),
        };
        let made = self.step(
            m,
            vec![answered, google.account_put(), google.provider_put()],
            "connect google",
        );
        let now = self.tick();
        google.account_revision += 1;
        google.connected = true;
        google.provider.revision += 1;
        google.provider.subject = Some("google-subject-1".to_owned());
        google.provider.token_ref = Some(format!("refresh-token-v1.{GOOGLE_ACCOUNT}"));
        google.provider.connected_at_ms = Some(now);
        let signed_in = self.step(
            meta("provider.connect", Actor::broker(), now),
            vec![google.provider_put(), google.account_put()],
            "google signed in",
        );
        self.google = Some(google);
        let listed = self.google_step();
        vec![made, signed_in, listed]
    }

    /// One write of the Google account, the provider rows in step with the record in it: a calendar
    /// list that adds the primary calendar, or lists or unlists a second one (`provider.calendars`),
    /// the account's sign-in lost (`provider.auth_lost`), or its sign-in again (`provider.connect`).
    fn google_step(&mut self) -> Step {
        let now = self.tick();
        let mut google = self.google.take().expect("the Google account exists");
        google.account_revision += 1;
        google.provider.revision += 1;
        let step = if !google.connected {
            google.connected = true;
            google.provider.auth_lost = None;
            google.provider.connected_at_ms = Some(now);
            self.google_reconnected += 1;
            self.step(
                meta("provider.connect", Actor::broker(), now),
                vec![google.provider_put(), google.account_put()],
                "google signed in again",
            )
        } else if !google.calendars.is_empty() && self.rng.chance(25) {
            google.connected = false;
            google.provider.auth_lost = Some(AuthLostCause::GrantEnded);
            self.google_auth_lost += 1;
            self.step(
                meta("provider.auth_lost", Actor::broker(), now),
                vec![google.provider_put(), google.account_put()],
                "google sign-in lost",
            )
        } else {
            let (calendar_id, google_id) = if google.calendars.is_empty() {
                ("cal-google-primary", "google@example.com")
            } else {
                ("cal-google-team", "team@group.calendar.google.com")
            };
            let changed = match google
                .calendars
                .iter_mut()
                .find(|row| row.calendar_id.as_str() == calendar_id)
            {
                Some(row) => {
                    row.revision += 1;
                    row.listed = !row.listed;
                    // An unlisted calendar was last seen at the list before this one (D.9.2).
                    row.last_seen_ms = if row.listed {
                        self.google_relisted += 1;
                        now
                    } else {
                        self.google_unlisted += 1;
                        google.provider.calendars_listed_at_ms.unwrap_or(now)
                    };
                    row.clone()
                }
                None => {
                    let row = ProviderCalendarRow {
                        account_id: id(GOOGLE_ACCOUNT),
                        calendar_id: id(calendar_id),
                        provider_calendar_id: google_id.to_owned(),
                        revision: 1,
                        access_role: "owner".to_owned(),
                        is_primary: google.calendars.is_empty(),
                        time_zone: IanaZone::new("Europe/Berlin").unwrap(),
                        listed: true,
                        first_seen_ms: now,
                        last_seen_ms: now,
                    };
                    google.calendars.push(row.clone());
                    row
                }
            };
            google.provider.calendars_listed_at_ms = Some(now);
            let what = format!("google list: {calendar_id} listed {}", changed.listed);
            let mut mutations = vec![
                Mutation::ProviderCalendarPut { row: changed },
                google.provider_put(),
            ];
            // The commit check runs at the end of the write: the record may come first or last.
            if self.rng.chance(50) {
                mutations.insert(0, google.account_put());
            } else {
                mutations.push(google.account_put());
            }
            self.step(
                meta("provider.calendars", Actor::broker(), now),
                mutations,
                what,
            )
        };
        self.google = Some(google);
        step
    }

    /// One `save_profile` commit: maybe a new custom version, and exactly one
    /// `ProfileStateSet` with the profiles revision plus one (D20).
    fn save_profile(&mut self, force_custom: bool) -> Step {
        let now = self.tick();
        let mut mutations = Vec::new();
        let (active_id, active_version) = if force_custom || self.rng.chance(70) {
            let (profile_id, version) = if self.custom_profiles.is_empty() || self.rng.chance(40) {
                let profile_id = self.fresh("custom");
                self.custom_profiles.push((profile_id.clone(), 1));
                (profile_id, 1)
            } else {
                let i = usize::try_from(self.rng.below(self.custom_profiles.len() as u64)).unwrap();
                self.custom_profiles[i].1 += 1;
                self.custom_profiles[i].clone()
            };
            mutations.push(Mutation::ProfileVersionAdded {
                profile: CustomProfile {
                    profile_id: CustomProfileId::new(profile_id.clone()).unwrap(),
                    name: Label::new("Assistant hours").unwrap(),
                    version: PositiveCount::new(version).unwrap(),
                    rows: ProfileRows::CAREFUL,
                },
                at_ms: now,
            });
            if self.rng.chance(50) {
                (profile_id, version)
            } else {
                ("careful".to_owned(), 1)
            }
        } else if self.rng.chance(50) {
            ("flexible".to_owned(), 1)
        } else {
            ("careful".to_owned(), 1)
        };
        self.profiles_revision += 1;
        mutations.push(Mutation::ProfileStateSet {
            active_profile_id: id(&active_id),
            active_version,
            revision: self.profiles_revision,
        });
        let (m, answered) = self.command("owner.save_profile", "save_profile");
        mutations.push(answered);
        self.step(
            m,
            mutations,
            format!("profiles -> {}", self.profiles_revision),
        )
    }

    /// Ends the run (its live sessions end with it) and starts the next, as quit and the next
    /// start do. Not while an authorization is issued: it is bound to its run.
    fn restart(&mut self, store: &mut Store) -> Option<String> {
        if self
            .pipelines
            .iter()
            .any(|p| matches!(p.stage, Stage::Queued))
        {
            return None;
        }
        let now = self.tick();
        let mut mutations: Vec<Mutation> = self
            .sessions
            .drain(..)
            .map(|(session_id, _)| Mutation::SessionEnded {
                session_id: id(&session_id),
                at_ms: now,
                reason: SessionEndReason::AppQuit,
            })
            .collect();
        mutations.push(Mutation::RunEnded {
            run_id: self.run,
            at_ms: now,
            clean: true,
        });
        let what = format!("quit run {}", self.run);
        commit(
            store,
            self.step(meta("broker.quit", Actor::broker(), now), mutations, what),
        );
        self.run += 1;
        let now = self.tick();
        common::start_run(store, self.run, now);
        Some(format!("restart as run {}", self.run))
    }

    fn insert_request(&mut self) -> Option<Step> {
        let reads = self.rng.chance(25);
        self.insert(reads)
    }

    /// A new request of a random agent: a create, or a read of availability or events.
    fn insert(&mut self, reads: bool) -> Option<Step> {
        if self.agents.is_empty() {
            return None;
        }
        let now = self.tick();
        let agent_id = self.agents
            [usize::try_from(self.rng.below(self.agents.len() as u64)).unwrap()]
        .0
        .clone();
        let request_id = self.fresh("request");
        let call_id = self.fresh("call");
        let window = json!({ "start": ts(now), "end": ts(now + 86_400_000) });
        let action: Action = if !reads {
            self.create_action()
        } else if self.rng.chance(50) {
            contract(json!({
                "tool": "fabric_calendar_availability",
                "arguments": {
                    "account_id": "acct-1",
                    "calendar_ids": ["cal-primary"],
                    "window": window,
                    "task": "Find a free hour."
                }
            }))
        } else {
            contract(json!({
                "tool": "fabric_calendar_read",
                "arguments": {
                    "account_id": "acct-1",
                    "calendar_ids": ["cal-primary"],
                    "window": window,
                    "fields": ["time", "title"],
                    "task": "See the week."
                }
            }))
        };
        let request = contract(json!({
            "request_id": request_id,
            "revision": 1,
            "agent_id": agent_id,
            "tool": action.tool(),
            "account_id": "acct-1",
            "received_at": ts(now),
            "updated_at": ts(now),
            "request_digest": digest_of(&request_id),
            "status": { "state": "received" }
        }));
        let row = RequestRow {
            request,
            action: action.clone(),
            scope: None,
            session_id: None,
            call_id: id(&call_id),
        };
        self.pipelines.push(Pipeline {
            request_id: request_id.clone(),
            agent_id: agent_id.clone(),
            revision: 1,
            stage: Stage::Received,
            action,
            grant_id: None,
            authorization_id: None,
            fresh_proof_id: None,
            effect_id: None,
            approved_path: false,
        });
        let mut m = meta("agent.call", Actor::agent(id(&agent_id)), now);
        m.idempotency = Some((IdempotencyScope::AgentCall, format!("{agent_id}/{call_id}")));
        m.correlation_id = Some(id(&request_id));
        Some(self.step(
            m,
            vec![Mutation::RequestInserted {
                row,
                due_at_ms: None,
            }],
            format!("insert {request_id}"),
        ))
    }

    /// The action of a create.
    fn create_action(&self) -> Action {
        contract(json!({
            "tool": "fabric_calendar_propose_create",
            "arguments": {
                "account_id": "acct-1",
                "calendar_id": "cal-primary",
                "event": {
                    "title": "Planning",
                    "start": { "date_time": "2026-11-20T14:00:00-06:00", "zone": "America/Chicago" },
                    "end": { "date_time": "2026-11-20T15:00:00-06:00", "zone": "America/Chicago" },
                    "description": "",
                    "location": ""
                },
                "task": "Block time to plan next week."
            }
        }))
    }

    fn proof(&self, p: &Pipeline, proof_id: &str, purpose: &str, outcome: &str) -> ProofRecord {
        let failing_rule = match outcome {
            "need_approval" => json!("owner_approval_required"),
            "block" => json!("recurring_mutation_unsupported"),
            _ => Value::Null,
        };
        let ruling = match outcome {
            "need_approval" => Some(contract(ruling("owner_approval_required", proof_id))),
            "block" => Some(contract(ruling("recurring_mutation_unsupported", proof_id))),
            _ => None,
        };
        ProofRecord {
            report: contract(json!({
                "proof_id": proof_id,
                "request_id": p.request_id,
                "purpose": purpose,
                "outcome": outcome,
                "failing_rule": failing_rule,
                "rule_verdicts": [],
                "isabelle_version": "Isabelle2025",
                "theory_hash": digest_of("theory"),
                "context_digest": digest_of(proof_id),
                "action_digest": p.action.digest(),
                "started_at": ts(self.now),
                "elapsed_ms": 287
            })),
            prover: ProverKind::Isabelle,
            ruling,
            authorizing_grants: p.grant_id.iter().map(|g| id(g.as_str())).collect(),
            undecided_reason: None,
            fence: self.fence(),
            check_theory_text: None,
        }
    }

    /// Moves one request a step along the lifecycle of the contract.
    fn advance(&mut self, index: usize) -> Step {
        let now = self.tick();
        let mut p = self.pipelines[index].clone();
        let request_id = id(&p.request_id);
        let moved_with = |p: &mut Pipeline, state: LifecycleStatus, cause| {
            p.revision += 1;
            Mutation::RequestMoved {
                request_id: request_id.clone(),
                revision: p.revision,
                status: state,
                at_ms: now,
                due_at_ms: None,
                undecided_cause: cause,
            }
        };
        let moved = |p: &mut Pipeline, state: LifecycleStatus| moved_with(p, state, None);
        let mut m = meta("request.advance", Actor::broker(), now);
        m.correlation_id = Some(request_id.clone());
        let (m, mutations, what) = match p.stage.clone() {
            Stage::Received => {
                p.stage = Stage::Validating;
                (m, vec![moved(&mut p, status("validating"))], "validating")
            }
            Stage::Validating => {
                p.stage = Stage::ProvingClassification;
                let mutation = moved(&mut p, status("proving_classification"));
                (m, vec![mutation], "proving_classification")
            }
            Stage::ProvingClassification => {
                let proof_id = format!("{}-classification", p.request_id);
                let mut m = m;
                m.operation_type = "request.proof";
                m.causation_id = Some(proof_id.clone());
                if self.rng.chance(10) {
                    // The undecided end: the move states the broker's cause; the write is
                    // correlated to the request, as every move that states one is.
                    let cause = UndecidedCause::ALL[usize::try_from(
                        self.rng.below(UndecidedCause::ALL.len() as u64),
                    )
                    .unwrap()];
                    p.stage = Stage::Done;
                    self.undecided_with_cause += 1;
                    let mutation = moved_with(&mut p, status("undecided"), Some(cause));
                    (m, vec![mutation], "undecided")
                } else if self.rng.chance(20) {
                    let proof = self.proof(&p, &proof_id, "classification", "block");
                    p.stage = Stage::Done;
                    let blocked = contract(json!({
                        "state": "blocked",
                        "denial": ruling("recurring_mutation_unsupported", &proof_id)
                    }));
                    let mutations = vec![
                        Mutation::ProofRecorded { proof, at_ms: now },
                        moved(&mut p, blocked),
                    ];
                    (m, mutations, "blocked")
                } else {
                    let proof = self.proof(&p, &proof_id, "classification", "need_approval");
                    let expires = ts(now + 86_400_000);
                    let card = contract(json!({
                        "scope": scope(),
                        "proposed_duration": { "kind": "one_request" },
                        "insufficiency": ruling("owner_approval_required", &proof_id),
                        "expires_at": expires
                    }));
                    p.stage = Stage::PendingApproval;
                    let pending = contract(json!({
                        "state": "pending_approval",
                        "approval_expires_at": expires
                    }));
                    let mutations = vec![
                        Mutation::ProofRecorded { proof, at_ms: now },
                        Mutation::CardOpened {
                            request_id: request_id.clone(),
                            card,
                            opened_at_ms: now,
                        },
                        moved(&mut p, pending),
                    ];
                    (m, mutations, "pending_approval")
                }
            }
            Stage::PendingApproval => {
                let (mut m, answered) = self.command("owner.decide_request", "decide_request");
                m.correlation_id = Some(request_id.clone());
                let command_id = match &answered {
                    Mutation::CommandAnswered { row } => row.command_id.as_str().to_owned(),
                    _ => unreachable!(),
                };
                if self.rng.chance(25) {
                    let approval = contract(json!({
                        "decision": "deny",
                        "command_id": command_id,
                        "decided_at": ts(now),
                        "approval_digest": digest_of(&command_id),
                        "scope": null,
                        "duration": null,
                        "effective_request_digest": null,
                        "grant_id": null
                    }));
                    p.stage = Stage::Done;
                    let mutations = vec![
                        Mutation::ApprovalRecorded {
                            request_id: request_id.clone(),
                            approval,
                        },
                        moved(&mut p, status("denied")),
                        answered,
                    ];
                    (m, mutations, "denied")
                } else {
                    let grant_id = self.fresh("grant");
                    let approval = contract(json!({
                        "decision": "approve",
                        "command_id": command_id,
                        "decided_at": ts(now),
                        "approval_digest": digest_of(&command_id),
                        "scope": scope(),
                        "duration": { "kind": "one_request" },
                        "effective_request_digest": digest_of(&p.request_id),
                        "grant_id": grant_id
                    }));
                    let grant = contract(json!({
                        "grant_id": grant_id,
                        "revision": 1,
                        "agent_id": p.agent_id,
                        "purpose": "Block time to plan next week.",
                        "tools": [p.action.tool()],
                        "scope": scope(),
                        "term": { "kind": "one_request", "action_digest": p.action.digest() },
                        "origin": { "request_id": p.request_id, "approval_digest": digest_of(&command_id) },
                        "policy": { "profile_id": "careful", "version": 1 },
                        "revocation_epoch": self.revocation_epoch,
                        "created_at": ts(now),
                        "ended": null
                    }));
                    p.grant_id = Some(grant_id.clone());
                    p.stage = Stage::Approved;
                    p.approved_path = true;
                    let mutations = vec![
                        Mutation::ApprovalRecorded {
                            request_id: request_id.clone(),
                            approval,
                        },
                        Mutation::GrantInserted { grant },
                        Mutation::ReliedGrantSet {
                            request_id: request_id.clone(),
                            grant_ids: vec![id(&grant_id)],
                        },
                        moved(&mut p, status("approved")),
                        answered,
                    ];
                    (m, mutations, "approved")
                }
            }
            Stage::Approved => {
                p.stage = Stage::ProvingFreshPermit;
                let mutation = moved(&mut p, status("proving_fresh_permit"));
                (m, vec![mutation], "proving_fresh_permit")
            }
            Stage::ProvingFreshPermit => {
                let proof_id = format!("{}-permit-1", p.request_id);
                let authorization_id = format!("authz-{}", p.request_id);
                let proof = self.proof(&p, &proof_id, "fresh_permit", "permit");
                let grant_id = p.grant_id.clone().unwrap();
                let record = AuthorizationRecord {
                    authorization: contract(json!({
                        "profile": "fabric-broker-authorization/1",
                        "authorization_id": authorization_id,
                        "request_id": p.request_id,
                        "agent_id": p.agent_id,
                        "action_digest": p.action.digest(),
                        "proof_id": proof_id,
                        "grant_id": grant_id,
                        "issued_at": ts(now),
                        "expires_at": ts(now + 60_000),
                        "lifetime_seconds": 60,
                        "consumed_at": null
                    })),
                    grant_ids: vec![id(&grant_id)],
                    attempt: 1,
                    run_id: self.run,
                    fence: self.fence(),
                    state: AuthorizationState::Issued,
                };
                p.fresh_proof_id = Some(proof_id.clone());
                p.authorization_id = Some(authorization_id);
                p.stage = Stage::Queued;
                let mut m = m;
                m.operation_type = "request.authorize";
                m.causation_id = Some(proof_id);
                let mutations = vec![
                    Mutation::ProofRecorded { proof, at_ms: now },
                    Mutation::AuthorizationIssued { record },
                    moved(&mut p, status("queued")),
                ];
                (m, mutations, "queued")
            }
            // A read reserves no effect: its attempt is a read attempt (phase 2 design A.4.8).
            Stage::Queued if p.reads() => {
                let authorization_id = p.authorization_id.clone().unwrap();
                p.stage = Stage::Dispatching;
                let mut m = m;
                m.operation_type = "request.dispatch";
                let mutations = vec![
                    Mutation::AuthorizationConsumed {
                        authorization_id: id(&authorization_id),
                        at_ms: now,
                    },
                    Mutation::ReadIntent {
                        attempt: ReadAttemptRow {
                            request_id: request_id.clone(),
                            number: 1,
                            authorization_id: id(&authorization_id),
                            started_at_ms: now,
                        },
                    },
                    moved(&mut p, status("dispatching")),
                ];
                (m, mutations, "dispatching")
            }
            // The read's answer is held; its grant ends at the release or the purge.
            Stage::Dispatching if p.reads() => {
                p.stage = Stage::Done;
                let mut m = m;
                m.operation_type = "request.read";
                let held_result_id = format!("held-{}", p.request_id);
                let content = format!("{{\"result\":\"{}\"}}", p.request_id).into_bytes();
                let kind = if p.action.tool() == ToolName::CalendarRead {
                    ReleaseKind::Events
                } else {
                    ReleaseKind::Availability
                };
                let held = HeldResultRow {
                    held_result_id: id(&held_result_id),
                    request_id: request_id.clone(),
                    agent_id: id(&p.agent_id),
                    account_id: id("acct-1"),
                    kind,
                    bytes: u64::try_from(content.len()).unwrap(),
                    stored_at_ms: now,
                    purge_due_at_ms: now + 86_400_000,
                };
                self.held.push((
                    p.request_id.clone(),
                    p.agent_id.clone(),
                    p.grant_id.clone().unwrap(),
                ));
                let mutations = vec![
                    Mutation::ReadFinished {
                        request_id: request_id.clone(),
                        number: 1,
                        finished_at_ms: now,
                        outcome: ReadOutcome::Held,
                    },
                    Mutation::HeldResultStored { held },
                    moved(&mut p, status("applied")),
                    moved(&mut p, status("reconciled")),
                ];
                let what = format!("{} -> held", p.request_id);
                self.pipelines[index] = p;
                let mut step = self.step(m, mutations, what);
                step.payload = Some((1, held_result_id, content));
                return step;
            }
            Stage::Queued => {
                let effect_id = format!("effect-{}", p.request_id);
                let authorization_id = p.authorization_id.clone().unwrap();
                let effect = EffectRow {
                    effect_id: id(&effect_id),
                    request_id: request_id.clone(),
                    tool: p.action.tool(),
                    account_id: id("acct-1"),
                    calendar_id: id("cal-primary"),
                    action_digest: p.action.digest(),
                    provider_event_id: Some(format!("evt{}", p.request_id.replace('-', ""))),
                    created_at_ms: now,
                    attempts_started: 0,
                    first_attempt_at_ms: None,
                };
                let attempt = AttemptRow {
                    effect_id: id(&effect_id),
                    authorization_id: id(&authorization_id),
                    attempt: contract(json!({
                        "number": 1,
                        "proof_id": p.fresh_proof_id.clone().unwrap(),
                        "started_at": ts(now),
                        "finished_at": null,
                        "outcome": null
                    })),
                };
                p.effect_id = Some(effect_id);
                p.stage = Stage::Dispatching;
                let mut m = m;
                m.operation_type = "request.dispatch";
                let mutations = vec![
                    Mutation::AuthorizationConsumed {
                        authorization_id: id(&authorization_id),
                        at_ms: now,
                    },
                    Mutation::EffectReserved { effect },
                    Mutation::DispatchIntent { attempt },
                    moved(&mut p, status("dispatching")),
                ];
                (m, mutations, "dispatching")
            }
            // The attempt's answer: applied and confirmed, applied with content that differs from
            // the approval (V23, B.14), or unknown, which goes to reconciliation.
            Stage::Dispatching => {
                let mut m = m;
                m.operation_type = "request.attempt";
                let effect_id = id(p.effect_id.as_deref().unwrap());
                let event = self.created_event(&p, now);
                let roll = self.rng.below(10);
                let outcome = if roll < 3 {
                    AttemptOutcome::OutcomeUnknown
                } else {
                    AttemptOutcome::Applied
                };
                let mut mutations = vec![Mutation::AttemptFinished {
                    effect_id: effect_id.clone(),
                    number: 1,
                    finished_at_ms: now,
                    outcome,
                }];
                if roll < 3 {
                    p.stage = Stage::OutcomeUnknown;
                    mutations.push(moved(&mut p, status("outcome_unknown")));
                    (m, mutations, "outcome_unknown")
                } else if roll < 5 {
                    p.stage = Stage::Done;
                    let evidence_id = self.fresh("evidence");
                    mutations.push(Mutation::EffectEventRecorded {
                        effect_id: effect_id.clone(),
                        event: Some(event),
                        notification: Notification::Sent,
                        evidence_id: Some(id(&evidence_id)),
                        at_ms: now,
                    });
                    mutations.push(moved(&mut p, status("needs_owner_resolution")));
                    mutations.push(Mutation::ResolutionCauseRecorded {
                        effect_id,
                        cause: ResolutionCause::AttemptDiffers,
                    });
                    mutations.push(self.consumed(&p, now));
                    self.differing += 1;
                    self.completed_approved += 1;
                    let what = format!("{} -> needs_owner_resolution", p.request_id);
                    self.pipelines[index] = p;
                    let mut step = self.step(m, mutations, what);
                    step.evidence = Some((1, evidence_id, evidence_of(&request_id)));
                    return step;
                } else {
                    p.stage = Stage::Done;
                    mutations.push(Mutation::EffectEventRecorded {
                        effect_id,
                        event: Some(event),
                        notification: Notification::NotRequested,
                        evidence_id: None,
                        at_ms: now,
                    });
                    mutations.push(moved(&mut p, status("applied")));
                    mutations.push(self.consumed(&p, now));
                    (m, mutations, "applied")
                }
            }
            Stage::OutcomeUnknown => {
                p.stage = Stage::Reconciling;
                (m, vec![moved(&mut p, status("reconciling"))], "reconciling")
            }
            // The system proof of the read-back (V8).
            Stage::Reconciling => {
                p.stage = Stage::ReconcileProved;
                let proof_id = format!("{}-system-1", p.request_id);
                let mut m = m;
                m.operation_type = "system.proof";
                m.causation_id = Some(proof_id.clone());
                let calendar: CalendarRef =
                    contract(json!({ "account_id": "acct-1", "calendar_id": "cal-primary" }));
                let event_id = self.created_event(&p, now).event_id;
                let proof = SystemProofRow {
                    proof_id: id(&proof_id),
                    action_kind: SystemActionKind::Reconcile,
                    account_id: id("acct-1"),
                    serves_request_id: Some(request_id.clone()),
                    action_digest: digest_of(&proof_id),
                    prover_kind: ProverKind::Isabelle,
                    record: SystemProofRecord {
                        action: SystemAction::Reconcile { calendar, event_id },
                        outcome: ProofOutcome::Permit,
                        failing_rule: None,
                        fence: self.fence(),
                        undecided_reason: None,
                        check_theory_text: None,
                    },
                    recorded_at_ms: now,
                };
                (
                    m,
                    vec![Mutation::SystemProofRecorded { proof }],
                    "reconcile proved",
                )
            }
            // The read-back finds the approved change: its observation and evidence, the event,
            // and the move to `applied` (D.7).
            Stage::ReconcileProved => {
                p.stage = Stage::Done;
                let mut m = m;
                m.operation_type = "request.reconcile";
                let event = self.created_event(&p, now);
                let evidence_id = self.fresh("evidence");
                let observation = ObservationRow {
                    observation_id: id(&self.fresh("obs")),
                    request_id: request_id.clone(),
                    purpose: ObservationPurpose::Reconcile,
                    proof_id: id(&format!("{}-system-1", p.request_id)),
                    account_id: id("acct-1"),
                    calendar_id: id("cal-primary"),
                    event_id: event.event_id.as_str().to_owned(),
                    outcome: ObservationOutcome::Found,
                    revision: Some(event.revision.as_str().to_owned()),
                    facts: None,
                    matches_approved: Some(true),
                    evidence_id: Some(id(&evidence_id)),
                    observed_at_ms: now,
                };
                let mutations = vec![
                    Mutation::ObservationRecorded { observation },
                    Mutation::EffectEventRecorded {
                        effect_id: id(p.effect_id.as_deref().unwrap()),
                        event: Some(event),
                        notification: Notification::Unknown,
                        evidence_id: None,
                        at_ms: now,
                    },
                    moved(&mut p, status("applied")),
                    self.consumed(&p, now),
                ];
                self.reconciled += 1;
                let what = format!("{} -> reconciled applied", p.request_id);
                self.pipelines[index] = p;
                let mut step = self.step(m, mutations, what);
                step.evidence = Some((0, evidence_id, evidence_of(&request_id)));
                self.completed_approved += 1;
                return step;
            }
            Stage::Done => unreachable!("a done request is not advanced"),
        };
        if p.stage == Stage::Done && p.approved_path && !p.reads() {
            self.completed_approved += 1;
        }
        let what = format!("{} -> {what}", p.request_id);
        self.pipelines[index] = p;
        self.step(m, mutations, what)
    }

    /// The event a create's attempt reserved, at a revision of `now`.
    fn created_event(&self, p: &Pipeline, now: i64) -> EventRef {
        contract(json!({
            "event_id": format!("evt{}", p.request_id.replace('-', "")),
            "revision": format!("rev{now}")
        }))
    }

    /// The end of a change's one-request grant once Google made the change.
    fn consumed(&self, p: &Pipeline, now: i64) -> Mutation {
        Mutation::GrantEnded {
            grant_id: id(p.grant_id.as_deref().unwrap()),
            revision: 2,
            end: GrantEnd {
                at: ts(now),
                reason: GrantEndReason::Consumed,
            },
        }
    }

    /// Ends a held result: its release to its agent through a `fabric_request_result` request
    /// (`request.release`), or, with `may_expire`, sometimes its purge when its time passed
    /// (`timer.result_purge`). Each ends the read's grant (phase 2 design A.4.8).
    fn finish_held(&mut self, may_expire: bool) -> Vec<Step> {
        if self.held.is_empty() {
            return Vec::new();
        }
        let i = usize::try_from(self.rng.below(self.held.len() as u64)).unwrap();
        let (subject, agent_id, grant_id) = self.held.remove(i);
        let held_result_id = format!("held-{subject}");
        let end_grant = |model: &mut Model, now, reason| {
            model.revocation_epoch += 1;
            vec![
                Mutation::GrantEnded {
                    grant_id: id(&grant_id),
                    revision: 2,
                    end: GrantEnd {
                        at: ts(now),
                        reason,
                    },
                },
                Mutation::CounterRaised {
                    counter: Counter::RevocationEpoch,
                    to: model.revocation_epoch,
                },
            ]
        };
        if may_expire && self.rng.chance(25) {
            let now = self.tick();
            let mut mutations = vec![Mutation::HeldResultPurged {
                held_result_id: id(&held_result_id),
                at_ms: now,
                cause: PurgeCause::Expired,
            }];
            mutations.extend(end_grant(self, now, GrantEndReason::ResultExpired));
            let step = self.step(
                meta("timer.result_purge", Actor::broker(), now),
                mutations,
                format!("purge {held_result_id}"),
            );
            return vec![step];
        }
        let now = self.tick();
        let request_id = self.fresh("request");
        let call_id = self.fresh("call");
        let action: Action = contract(json!({
            "tool": "fabric_request_result",
            "arguments": { "request_id": subject }
        }));
        let mut p = Pipeline {
            request_id: request_id.clone(),
            agent_id: agent_id.clone(),
            revision: 1,
            stage: Stage::Received,
            action: action.clone(),
            grant_id: Some(grant_id.clone()),
            authorization_id: None,
            fresh_proof_id: None,
            effect_id: None,
            approved_path: false,
        };
        let request = contract(json!({
            "request_id": request_id,
            "revision": 1,
            "agent_id": agent_id,
            "tool": "fabric_request_result",
            "account_id": null,
            "received_at": ts(now),
            "updated_at": ts(now),
            "request_digest": digest_of(&request_id),
            "status": { "state": "received" }
        }));
        let correlated = |operation_type, actor, now| {
            let mut m = meta(operation_type, actor, now);
            m.correlation_id = Some(id(&request_id));
            m
        };
        let mut call = correlated("agent.call", Actor::agent(id(&agent_id)), now);
        call.idempotency = Some((IdempotencyScope::AgentCall, format!("{agent_id}/{call_id}")));
        let mut steps = vec![self.step(
            call,
            vec![Mutation::RequestInserted {
                row: RequestRow {
                    request,
                    action,
                    scope: None,
                    session_id: None,
                    call_id: id(&call_id),
                },
                due_at_ms: None,
            }],
            format!("insert {request_id}"),
        )];
        let moved = |p: &mut Pipeline, state: &str, now| {
            p.revision += 1;
            Mutation::RequestMoved {
                request_id: id(&p.request_id),
                revision: p.revision,
                status: status(state),
                at_ms: now,
                due_at_ms: None,
                undecided_cause: None,
            }
        };
        let now = self.tick();
        steps.push(self.step(
            correlated("request.advance", Actor::broker(), now),
            vec![
                moved(&mut p, "validating", now),
                moved(&mut p, "proving_classification", now),
            ],
            format!("{request_id} -> proving_classification"),
        ));
        let now = self.tick();
        let classification = format!("{request_id}-classification");
        let mut m = correlated("request.proof", Actor::broker(), now);
        m.causation_id = Some(classification.clone());
        steps.push(self.step(
            m,
            vec![
                Mutation::ProofRecorded {
                    proof: self.proof(&p, &classification, "classification", "permit"),
                    at_ms: now,
                },
                moved(&mut p, "allowed", now),
                moved(&mut p, "proving_fresh_permit", now),
            ],
            format!("{request_id} -> proving_fresh_permit"),
        ));
        let now = self.tick();
        let permit = format!("{request_id}-permit-1");
        let mut m = correlated("request.release", Actor::broker(), now);
        m.causation_id = Some(permit.clone());
        let held_kind = self
            .pipelines
            .iter()
            .find(|q| q.request_id == subject)
            .is_some_and(|q| q.action.tool() == ToolName::CalendarRead);
        let release = ReleaseRow {
            release_id: id(&self.fresh("release")),
            request_id: id(&request_id),
            subject_request_id: id(&subject),
            agent_id: id(&agent_id),
            kind: if held_kind {
                ReleaseKind::Events
            } else {
                ReleaseKind::Availability
            },
            proof_id: id(&permit),
            grant_ids: vec![id(&grant_id)],
            held_result_id: Some(id(&held_result_id)),
            result_digest: None,
            released_at_ms: now,
        };
        let mut mutations = vec![
            Mutation::ProofRecorded {
                proof: self.proof(&p, &permit, "fresh_permit", "permit"),
                at_ms: now,
            },
            Mutation::ReliedGrantSet {
                request_id: id(&request_id),
                grant_ids: vec![id(&grant_id)],
            },
            Mutation::ResultReleased { release },
            Mutation::HeldResultPurged {
                held_result_id: id(&held_result_id),
                at_ms: now,
                cause: PurgeCause::Released,
            },
        ];
        mutations.extend(end_grant(self, now, GrantEndReason::Consumed));
        mutations.push(moved(&mut p, "completed", now));
        steps.push(self.step(m, mutations, format!("{request_id} releases {subject}")));
        self.releases += 1;
        steps
    }

    fn open_pipeline(&mut self) -> Option<usize> {
        let open: Vec<usize> = (0..self.pipelines.len())
            .filter(|&i| self.pipelines[i].stage != Stage::Done)
            .collect();
        if open.is_empty() {
            return None;
        }
        Some(open[usize::try_from(self.rng.below(open.len() as u64)).unwrap()])
    }
}

fn commit(store: &mut Store, step: Step) {
    let ops: Vec<String> = step
        .mutations
        .iter()
        .map(|m| serde_json::to_value(m).unwrap()["op"].to_string())
        .collect();
    let Step {
        meta,
        mutations,
        payload,
        evidence,
        ..
    } = step;
    let digest =
        |content: &[u8]| Digest::new(format!("sha256:{}", common::hex(&sha256(content)))).unwrap();
    let result = store.write(meta, |tx| {
        for (i, mutation) in mutations.into_iter().enumerate() {
            tx.apply(mutation)?;
            if let Some((at, held_result_id, content)) = &payload
                && *at == i
            {
                tx.put_held_payload(&id(held_result_id), &digest(content), content)?;
            }
            if let Some((at, evidence_id, content)) = &evidence
                && *at == i
            {
                tx.put_evidence(&id(evidence_id), &digest(content), content)?;
            }
        }
        Ok::<_, fabric_storage::TxError<()>>(())
    });
    if let Err(e) = result {
        panic!(
            "the write `{}` ({}) was refused: {e:?}",
            step.what,
            ops.join(", ")
        );
    }
}

/// Advances request `index` one step; an issued authorization is consumed by the dispatch
/// that follows it at once, as the core does, well inside its 60 s lifetime. A read's answer
/// follows its dispatch at once, so its authorization's epochs are still the counters'.
fn advance(store: &mut Store, model: &mut Model, index: usize) {
    let step = model.advance(index);
    commit(store, step);
    while model.pipelines[index].stage == Stage::Queued
        || (model.pipelines[index].stage == Stage::Dispatching && model.pipelines[index].reads())
    {
        let step = model.advance(index);
        commit(store, step);
    }
}

/// The evidence of a read-back or an attempt, as the core writes it (D.6.2, B.14).
fn evidence_of(request_id: &fabric_desktop_contracts::scalar::Id) -> Vec<u8> {
    let raw = json!({ "id": request_id.as_str() }).to_string();
    json!({ "before": null, "raw": raw })
        .to_string()
        .into_bytes()
}

/// The sha256 of `content`.
fn sha256(content: &[u8]) -> Vec<u8> {
    use sha2::Digest as _;
    sha2::Sha256::digest(content).to_vec()
}

/// Runs one seeded sequence of `steps` random writes on a new store in `data_dir`, then drives
/// every open request to its end.
fn run_sequence(data_dir: &Path, seed: u64, steps: usize) -> Store {
    let mut store = new_store(data_dir);
    let mut model = Model::new(seed);
    // A prologue that writes each simple kind once, so no table depends on chance.
    commit(&mut store, model.add_agent());
    commit(&mut store, model.put_account());
    for step in model.connect_google() {
        commit(&mut store, step);
    }
    let session = model.start_session().unwrap();
    commit(&mut store, session);
    commit(&mut store, model.save_preferences());
    commit(&mut store, model.save_group());
    commit(&mut store, model.raise_revocation());
    commit(&mut store, model.save_profile(true));
    // An agent added, proved and approved, with its list grant (phase 2 design A.8.3).
    while !model
        .enrollments
        .iter()
        .any(|(row, _)| row.state == EnrollmentState::Approved)
    {
        let step = model.enrollment_step();
        commit(&mut store, step);
    }
    for _ in 0..steps {
        let step = match model.rng.below(21) {
            0 => Some(model.add_agent()),
            1 => model.pause_agent(),
            2 => model.start_session(),
            3 => model.end_session(),
            4 => Some(model.raise_revocation()),
            5 => Some(model.save_preferences()),
            6 => Some(model.save_group()),
            7 => model.delete_group(),
            8 => Some(model.put_account()),
            9 => Some(model.save_profile(false)),
            10 => {
                model.restart(&mut store);
                None
            }
            11 | 12 => model.insert_request(),
            13 => Some(model.enrollment_step()),
            14 => model.revoke_list(),
            15 => model.remove_pending(),
            16 => {
                for step in model.finish_held(true) {
                    commit(&mut store, step);
                }
                None
            }
            17 => Some(model.google_step()),
            _ => {
                if let Some(index) = model.open_pipeline() {
                    advance(&mut store, &mut model, index);
                }
                None
            }
        };
        if let Some(step) = step {
            commit(&mut store, step);
        }
    }
    // Every table is touched: at least one request goes the whole approved way, at least one
    // ends undecided with its cause, and changes end both differing and reconciled (phase 2
    // design A.8.3).
    while model.completed_approved == 0
        || model.undecided_with_cause == 0
        || model.differing == 0
        || model.reconciled == 0
    {
        let step = model.insert(false).unwrap();
        commit(&mut store, step);
        let index = model.pipelines.len() - 1;
        while model.pipelines[index].stage != Stage::Done {
            advance(&mut store, &mut model, index);
        }
    }
    // A read is held and released (phase 2 design A.8.3).
    while model.releases == 0 {
        if model.held.is_empty() {
            let step = model.insert(true).unwrap();
            commit(&mut store, step);
            let index = model.pipelines.len() - 1;
            while model.pipelines[index].stage != Stage::Done {
                advance(&mut store, &mut model, index);
            }
        } else {
            for step in model.finish_held(false) {
                commit(&mut store, step);
            }
        }
    }
    // The Google account loses its sign-in and signs in again, and a calendar is unlisted and
    // listed again (phase 2 design D.8, D.9).
    while model.google_auth_lost == 0
        || model.google_reconnected == 0
        || model.google_unlisted == 0
        || model.google_relisted == 0
    {
        let step = model.google_step();
        commit(&mut store, step);
    }
    while let Some(index) = model.open_pipeline() {
        advance(&mut store, &mut model, index);
    }
    store
}

/// s13 (4, D3): for seeded random sequences of writes that touch every projection table, the
/// projection rebuilt from the ledger equals the stored one, before and after a reopen.
#[test]
fn replay_rebuilds_every_projection_table() {
    for seed in 1..=6_u64 {
        let dir = TempDir::new(&format!("s13-{seed}"));
        let data = dir.data_dir();
        let store = run_sequence(&data, seed, 120);
        verify(&store);
        store.close().unwrap();
        for table in PROJECTION_TABLES {
            assert!(
                count_rows(&data, table) > 0,
                "seed {seed}: the sequence left `{table}` empty"
            );
        }
        let store = open(&data, T0 + 100_000_000);
        verify(&store);
    }
}

/// The tables of a store made by this build are exactly `PROJECTION_TABLES` and `NOT_PROJECTION`,
/// so a table a later migration adds cannot be left out of the lists unseen; and the list of
/// `tests/fitness.rs` names the same projection tables as this file's.
#[test]
fn the_lists_name_every_table_of_a_new_store() {
    let dir = TempDir::new("tables");
    let data = dir.data_dir();
    open(&data, T0).close().unwrap();
    let connection = raw(&data);
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .unwrap();
    let stored: std::collections::BTreeSet<String> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let listed: std::collections::BTreeSet<String> = PROJECTION_TABLES
        .iter()
        .chain(NOT_PROJECTION.iter())
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(stored, listed);
    assert_eq!(listed.len(), PROJECTION_TABLES.len() + NOT_PROJECTION.len());
    // The other list, read from its source: the quoted names of its `PROJECTION_TABLES`.
    let fitness = include_str!("fitness.rs");
    let start = fitness
        .find("const PROJECTION_TABLES")
        .expect("fitness.rs lists the projection tables");
    let end = start + fitness[start..].find("];").unwrap();
    let names: Vec<&str> = fitness[start..end].split('"').skip(1).step_by(2).collect();
    assert_eq!(names, PROJECTION_TABLES);
}

/// s13 (4): replay compares the projection; a projection row changed outside `apply` (by a
/// second connection with the key) makes `verify_replay` fail with a fault that names the table,
/// while the chain still verifies.
#[test]
fn replay_detects_a_projection_changed_outside_apply() {
    for (table, sql) in [
        ("agents", "UPDATE agents SET paused = 1 - paused"),
        (
            "preferences",
            "UPDATE preferences SET revision = revision + 7",
        ),
        ("requests", "UPDATE requests SET revision = revision + 1"),
        ("grants", "DELETE FROM grants"),
        (
            "enrollments",
            "UPDATE enrollments SET added_at_ms = added_at_ms + 1",
        ),
        (
            "enrollment_grants",
            "UPDATE enrollment_grants SET revision = revision + 1",
        ),
        (
            "read_attempts",
            "UPDATE read_attempts SET started_at_ms = started_at_ms + 1",
        ),
        ("held_results", "UPDATE held_results SET bytes = bytes + 1"),
        (
            "releases",
            "UPDATE releases SET released_at_ms = released_at_ms + 1",
        ),
        (
            "observations",
            "UPDATE observations SET observed_at_ms = observed_at_ms + 1",
        ),
        ("effects", "UPDATE effects SET resolution_cause = NULL"),
        (
            "provider_accounts",
            "UPDATE provider_accounts SET subject = subject || '-changed'",
        ),
        (
            "provider_calendars",
            "UPDATE provider_calendars SET provider_calendar_id = provider_calendar_id || '-changed'",
        ),
    ] {
        let dir = TempDir::new(&format!("s13-tamper-{table}"));
        let data = dir.data_dir();
        let store = run_sequence(&data, 42, 40);
        verify(&store);
        raw(&data).execute_batch(sql).unwrap();
        store
            .verify_chain()
            .unwrap_or_else(|e| panic!("{table}: the chain failed: {e:?}"));
        // The fault names the table that differs.
        match store.verify_replay() {
            Err(StoreFault::Chain { what, .. }) => {
                assert_eq!(what, format!("replay differs in {table}"), "{table}");
            }
            other => panic!("{table}: a projection changed outside apply gave {other:?}"),
        }
    }
}
