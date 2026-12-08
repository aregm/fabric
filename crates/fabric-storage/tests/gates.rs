//! The branches of store version 2 in existing code, G1 to G9 (phase 2 design A.4.5, A.4.6, A.8.2).
//!
//! One test per gate. Each shows the branch at version 2; no change at version 1, on a store opened
//! with the first migration only; and a replay of one ledger in which the rows before the migration
//! row take the closed side of the gate and the rows after it the open side.

mod common;

use std::path::Path;

use common::{T0, TempDir, agent_row, apply_all, contract, id, meta, raw, start_run, ts, verify};
use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::owner::{AgentClient, Grant, GrantEnd, GrantEndReason};
use fabric_desktop_contracts::scalar::{Label, PublicKey};
use fabric_storage::{
    Actor, AuthorizationRecord, AuthorizationState, EffectRow, EnrollmentRow, EnrollmentState,
    Fence, MIGRATIONS, Mutation, RequestRow, SCHEMA_VERSION, SessionRow, Store, StoreFault,
    TestKey, TxError,
};
use serde_json::{Value, json};

/// A store under test and the time of its next write.
struct World {
    store: Store,
    now: i64,
}

impl World {
    /// A store at version 1 (the first migration only) with run 1 started.
    fn v1(data: &Path) -> World {
        let mut store =
            Store::open_with_migrations(common::options(data, TestKey, T0), &MIGRATIONS[..1])
                .unwrap_or_else(|e| panic!("a version 1 store did not open: {e}"));
        start_run(&mut store, 1, T0);
        World { store, now: T0 }
    }

    /// A store made by this build, at `SCHEMA_VERSION`, with run 1 started.
    fn newest(data: &Path) -> World {
        World {
            store: common::new_store(data),
            now: T0,
        }
    }

    /// Closes the store and opens it with this build, which runs every migration after the first.
    /// Run 1 goes on.
    fn migrate(self, data: &Path) -> World {
        let now = self.now + 1_000;
        self.store.close().unwrap();
        let store = common::open(data, now);
        assert_eq!(
            store.read(|r| r.meta()).unwrap().schema_version,
            SCHEMA_VERSION
        );
        World { store, now }
    }

    /// One write of `mutations`; the text of the broken rule when it is refused.
    fn write(
        &mut self,
        operation_type: &'static str,
        actor: Actor,
        mutations: Vec<Mutation>,
    ) -> Result<(), &'static str> {
        self.now += 1;
        match apply_all(
            &mut self.store,
            meta(operation_type, actor, self.now),
            mutations,
        ) {
            Ok(_) => Ok(()),
            Err(TxError::Fault(StoreFault::Invariant { what })) => Err(what),
            Err(other) => panic!("expected a broken rule or a commit, got {other:?}"),
        }
    }

    /// One write that must commit.
    fn commit(&mut self, operation_type: &'static str, actor: Actor, mutations: Vec<Mutation>) {
        let what = format!("{mutations:?}");
        if let Err(rule) = self.write(operation_type, actor, mutations) {
            panic!("the write was refused ({rule}): {what}");
        }
    }

    /// A broker write.
    fn broker(&mut self, mutations: Vec<Mutation>) -> Result<(), &'static str> {
        self.write("request.advance", Actor::broker(), mutations)
    }

    /// A seeded agent: an agents row and no enrollment (V13).
    fn seed(&mut self, agent_id: &str) {
        let mut agent = agent_row(agent_id, 1, "Seeded agent");
        agent.enrolled_at_ms = self.now;
        self.commit(
            "broker.seed",
            Actor::broker(),
            vec![Mutation::AgentPut { agent }],
        );
    }

    /// `owner.add_agent`: a pending enrollment with no key.
    fn add(&mut self, agent_id: &str) -> EnrollmentRow {
        let row = EnrollmentRow {
            enrollment_id: id(agent_id),
            revision: 1,
            registered_name: Label::new("Enrolled agent").unwrap(),
            destination: contract(json!({ "kind": "cloud", "processor": "Anthropic" })),
            client: AgentClient::ClaudeCode,
            state: EnrollmentState::Pending,
            public_key: None,
            added_at_ms: self.now + 1,
            key_proven_at_ms: None,
            approved_at_ms: None,
            removed_at_ms: None,
        };
        self.commit("owner.add_agent", Actor::owner(), vec![put(&row)]);
        row
    }

    /// `agent.prove_key`: the key `fill` proved.
    fn prove(&mut self, row: &EnrollmentRow, fill: char) -> EnrollmentRow {
        let row = EnrollmentRow {
            revision: row.revision + 1,
            public_key: Some(key(fill)),
            key_proven_at_ms: Some(self.now + 1),
            ..row.clone()
        };
        self.commit(
            "agent.prove_key",
            Actor::agent(row.enrollment_id.clone()),
            vec![put(&row)],
        );
        row
    }

    /// `owner.approve_agent` in the order of A.4.8: the agents row, the approval, the list grant.
    fn approve(&mut self, row: &EnrollmentRow) -> EnrollmentRow {
        let at = self.now + 1;
        let row = EnrollmentRow {
            revision: row.revision + 1,
            state: EnrollmentState::Approved,
            approved_at_ms: Some(at),
            ..row.clone()
        };
        let agent_id = row.enrollment_id.as_str();
        let mut agent = agent_row(agent_id, 1, "Enrolled agent");
        agent.enrolled_at_ms = at;
        self.commit(
            "owner.approve_agent",
            Actor::owner(),
            vec![
                Mutation::AgentPut { agent },
                put(&row),
                Mutation::EnrollmentGrantInserted {
                    grant: list_grant(agent_id, at),
                },
            ],
        );
        row
    }

    /// An agent added, proved with the key `fill` and approved.
    fn approved(&mut self, agent_id: &str, fill: char) -> EnrollmentRow {
        let added = self.add(agent_id);
        let proved = self.prove(&added, fill);
        self.approve(&proved)
    }

    /// `owner.remove_agent` of an approved agent with no session: its list grant ends, then the
    /// removal.
    fn remove(&mut self, row: &EnrollmentRow) -> EnrollmentRow {
        let at = self.now + 1;
        let removed = EnrollmentRow {
            revision: row.revision + 1,
            state: EnrollmentState::Removed,
            removed_at_ms: Some(at),
            ..row.clone()
        };
        let agent_id = row.enrollment_id.as_str();
        self.commit(
            "owner.remove_agent",
            Actor::owner(),
            vec![
                end(&list_id(agent_id), GrantEndReason::AgentRemoved, at),
                put(&removed),
            ],
        );
        removed
    }

    /// A request of `agent_id` received now, with the action of the contract fixture `fixture`.
    fn request(&mut self, request_id: &str, agent_id: &str, fixture: &str) -> Mutation {
        Mutation::RequestInserted {
            row: request_row(request_id, agent_id, fixture, self.now),
            due_at_ms: None,
        }
    }

    /// Reads the store.
    fn read<T>(&self, f: impl FnOnce(&fabric_storage::ReadTx<'_>) -> Result<T, StoreFault>) -> T {
        self.store.read(f).unwrap()
    }
}

fn put(row: &EnrollmentRow) -> Mutation {
    Mutation::EnrollmentPut {
        enrollment: row.clone(),
    }
}

fn key(fill: char) -> PublicKey {
    PublicKey::new(format!("ed25519:{}", fill.to_string().repeat(64))).unwrap()
}

/// The id of `agent_id`'s list grant.
fn list_id(agent_id: &str) -> String {
    format!("list-{agent_id}")
}

/// The list grant of `agent_id`, made at `at_ms` (A.4.3, I13).
fn list_grant(agent_id: &str, at_ms: i64) -> Grant {
    contract(json!({
        "grant_id": list_id(agent_id),
        "revision": 1,
        "agent_id": agent_id,
        "purpose": "",
        "tools": ["fabric_calendar_list"],
        "scope": {
            "calendars": [], "window": null, "fields": null, "recipients": null,
            "send_updates": null,
        },
        "term": { "kind": "until_revoked", "expires_at": null },
        "origin": { "enrollment_id": agent_id },
        "policy": { "profile_id": "careful", "version": 1 },
        "revocation_epoch": 0,
        "created_at": ts(at_ms),
        "ended": null,
    }))
}

/// A live until-revoked grant `grant_id` of `agent_id`, made by the approval of `origin`.
fn request_grant(grant_id: &str, agent_id: &str, origin: &str) -> Mutation {
    Mutation::GrantInserted {
        grant: contract(json!({
            "grant_id": grant_id,
            "revision": 1,
            "agent_id": agent_id,
            "purpose": "plan the review",
            "tools": ["fabric_calendar_propose_create"],
            "scope": {
                "calendars": [{ "account_id": "acct-1", "calendar_id": "cal-team-shared" }],
                "window": null, "fields": null, "recipients": null, "send_updates": null,
            },
            "term": { "kind": "until_revoked", "expires_at": null },
            "origin": { "request_id": origin, "approval_digest": digest('b') },
            "policy": { "profile_id": "careful", "version": 1 },
            "revocation_epoch": 0,
            "created_at": ts(T0),
            "ended": null,
        })),
    }
}

/// The end of a live grant at revision 1.
fn end(grant_id: &str, reason: GrantEndReason, at_ms: i64) -> Mutation {
    Mutation::GrantEnded {
        grant_id: id(grant_id),
        revision: 2,
        end: GrantEnd {
            at: ts(at_ms),
            reason,
        },
    }
}

fn digest(fill: char) -> String {
    format!("sha256:{}", fill.to_string().repeat(64))
}

/// The action of a contract fixture `accept-agent-request-{fixture}.json`: its method and params.
fn action(fixture: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/desktop/v1/fixtures/messages")
        .join(format!("accept-agent-request-{fixture}.json"));
    let message: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let value = &message["value"];
    json!({ "tool": value["method"], "arguments": value["params"] })
}

/// A new request of `agent_id` with the action of the fixture `fixture`, received at `at_ms`.
fn request_row(request_id: &str, agent_id: &str, fixture: &str, at_ms: i64) -> RequestRow {
    let action = action(fixture);
    let tool = contract::<Action>(action.clone()).tool();
    contract(json!({
        "request": {
            "request_id": request_id,
            "revision": 1,
            "agent_id": agent_id,
            "tool": tool,
            "account_id": "acct-1",
            "received_at": ts(at_ms),
            "updated_at": ts(at_ms),
            "request_digest": digest('a'),
            "status": { "state": "received" },
        },
        "action": action,
        "scope": null,
        "session_id": null,
        "call_id": format!("call-{request_id}"),
    }))
}

/// A live session of `agent_id` in run 1.
fn session(session_id: &str, agent_id: &str, at_ms: i64) -> Mutation {
    Mutation::SessionStarted {
        session: SessionRow {
            session_id: id(session_id),
            agent_id: id(agent_id),
            run_id: 1,
            started_at_ms: at_ms,
            ended: None,
        },
    }
}

/// An issued authorization of `request_id` in run 1, resting on `grant_id`.
fn authorization(request_id: &str, agent_id: &str, grant_id: &str, at_ms: i64) -> Mutation {
    let authorization_id = format!("authz-{request_id}");
    Mutation::AuthorizationIssued {
        record: AuthorizationRecord {
            authorization: contract(json!({
                "profile": "fabric-broker-authorization/1",
                "authorization_id": authorization_id,
                "request_id": request_id,
                "agent_id": agent_id,
                "action_digest": digest('c'),
                "proof_id": "proof-1",
                "grant_id": grant_id,
                "issued_at": ts(at_ms),
                "expires_at": ts(at_ms + 60_000),
                "lifetime_seconds": 60,
                "consumed_at": null,
            })),
            grant_ids: vec![id(grant_id)],
            attempt: 1,
            run_id: 1,
            fence: Fence {
                pause_epoch: 0,
                revocation_epoch: 0,
                event_revision: None,
            },
            state: AuthorizationState::Issued,
        },
    }
}

/// The effect of `request_id`, whose action is that of the fixture `fixture`.
fn effect(effect_id: &str, request_id: &str, fixture: &str) -> Mutation {
    let tool = contract::<Action>(action(fixture)).tool();
    let create = tool == fabric_desktop_contracts::common::ToolName::ProposeCreate;
    Mutation::EffectReserved {
        effect: EffectRow {
            effect_id: id(effect_id),
            request_id: id(request_id),
            tool,
            account_id: id("acct-1"),
            calendar_id: id("cal-team-shared"),
            action_digest: contract(json!(digest('c'))),
            provider_event_id: create.then(|| format!("fabriccreated{effect_id}")),
            created_at_ms: T0,
            attempts_started: 0,
            first_attempt_at_ms: None,
        },
    }
}

/// The ids of a list of grants.
fn ids(grants: &[Grant]) -> Vec<&str> {
    grants.iter().map(|grant| grant.grant_id.as_str()).collect()
}

/// The end columns of a row of `enrollment_grants`.
fn enrollment_grant_end(data: &Path, grant_id: &str) -> (Option<i64>, Option<String>) {
    raw(data)
        .query_row(
            "SELECT ended_at_ms, end_reason FROM enrollment_grants WHERE grant_id = ?1",
            [grant_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// G1: at version 2 `ReadTx::grant` finds a grant of `enrollment_grants`.
#[test]
fn g1_grant_finds_an_enrollment_grant_at_version_2() {
    let dir = TempDir::new("g1-newest");
    let mut world = World::newest(&dir.data_dir());
    world.seed("agent-s");
    let request = world.request("request-1", "agent-s", "propose-create-existing-calendar");
    world
        .broker(vec![
            request,
            request_grant("grant-1", "agent-s", "request-1"),
        ])
        .unwrap();
    world.approved("agent-e", 'a');
    let list = world.read(|r| r.grant(&id("list-agent-e"))).unwrap();
    assert_eq!(
        list,
        list_grant("agent-e", list.created_at.unix_millis().unwrap())
    );
    assert!(world.read(|r| r.grant(&id("grant-1"))).is_some());
    assert_eq!(world.read(|r| r.grant(&id("grant-x"))), None);

    // Version 1: `grants` only, and the missing table is never read.
    let dir = TempDir::new("g1-v1");
    let mut world = World::v1(&dir.data_dir());
    world.seed("agent-s");
    let request = world.request("request-1", "agent-s", "propose-create-existing-calendar");
    world
        .broker(vec![
            request,
            request_grant("grant-1", "agent-s", "request-1"),
        ])
        .unwrap();
    assert!(world.read(|r| r.grant(&id("grant-1"))).is_some());
    assert_eq!(world.read(|r| r.grant(&id("list-agent-e"))), None);

    // Replay: a grant of version 1, then an enrollment grant found by the end of version 2.
    let data = dir.data_dir();
    let mut world = world.migrate(&data);
    world.approved("agent-e", 'a');
    let at = world.now;
    world.commit(
        "owner.revoke_grant",
        Actor::owner(),
        vec![end("list-agent-e", GrantEndReason::RevokedByOwner, at)],
    );
    assert!(
        world
            .read(|r| r.grant(&id("list-agent-e")))
            .unwrap()
            .ended
            .is_some()
    );
    verify(&world.store);
}

/// G2: at version 2 `grants_of` accepts an enrollment grant of the request's agent, for
/// `ReliedGrantSet` and `AuthorizationIssued`, and refuses one of another agent.
#[test]
fn g2_an_enrollment_grant_is_a_grant_of_its_agent_at_version_2() {
    let relied = |request_id: &str, grant_id: &str| Mutation::ReliedGrantSet {
        request_id: id(request_id),
        grant_ids: vec![id(grant_id)],
    };
    let dir = TempDir::new("g2-newest");
    let mut world = World::newest(&dir.data_dir());
    world.seed("agent-s");
    world.approved("agent-e", 'a');
    let mine = world.request("request-e", "agent-e", "calendar-list");
    let other = world.request("request-s", "agent-s", "calendar-list");
    world.broker(vec![mine, other]).unwrap();
    assert_eq!(
        world.broker(vec![relied("request-s", "list-agent-e")]),
        Err("a relied grant belongs to the request's agent")
    );
    assert_eq!(
        world.broker(vec![authorization(
            "request-s",
            "agent-s",
            "list-agent-e",
            world.now
        )]),
        Err("an authorization rests on grants of its agent")
    );
    world
        .broker(vec![relied("request-e", "list-agent-e")])
        .unwrap();
    let now = world.now;
    world
        .broker(vec![authorization(
            "request-e",
            "agent-e",
            "list-agent-e",
            now,
        )])
        .unwrap();

    // Version 1: `grants` only, and the missing table is never read.
    let dir = TempDir::new("g2-v1");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    let request = world.request("request-1", "agent-s", "propose-create-existing-calendar");
    world
        .broker(vec![
            request,
            request_grant("grant-1", "agent-s", "request-1"),
        ])
        .unwrap();
    assert_eq!(
        world.broker(vec![relied("request-1", "list-agent-e")]),
        Err("a relied grant belongs to the request's agent")
    );
    world.broker(vec![relied("request-1", "grant-1")]).unwrap();

    // Replay: a relied grant of `grants` before the migration row, one of `enrollment_grants`
    // after it.
    let mut world = world.migrate(&data);
    world.approved("agent-e", 'a');
    let request = world.request("request-e", "agent-e", "calendar-list");
    world.broker(vec![request]).unwrap();
    world
        .broker(vec![relied("request-e", "list-agent-e")])
        .unwrap();
    verify(&world.store);
}

/// G3: at version 2 an enrollment grant ends by the owner's revocation or the agent's removal,
/// once, in `enrollment_grants`.
#[test]
fn g3_an_enrollment_grant_ends_by_revocation_or_removal() {
    let dir = TempDir::new("g3-newest");
    let data = dir.data_dir();
    let mut world = World::newest(&data);
    world.approved("agent-e", 'a');
    let at = world.now;
    for reason in [
        GrantEndReason::Consumed,
        GrantEndReason::AppQuit,
        GrantEndReason::ResultExpired,
    ] {
        assert_eq!(
            world.broker(vec![end("list-agent-e", reason, at)]),
            Err("an enrollment grant ends only by revocation or removal"),
            "{reason:?}"
        );
    }
    world.commit(
        "owner.revoke_grant",
        Actor::owner(),
        vec![end("list-agent-e", GrantEndReason::RevokedByOwner, at)],
    );
    assert_eq!(
        world.broker(vec![end(
            "list-agent-e",
            GrantEndReason::RevokedByOwner,
            at
        )]),
        Err("an ended grant never changes")
    );
    let approved = world.approved("agent-f", 'b');
    world.remove(&approved);
    assert_eq!(
        enrollment_grant_end(&data, "list-agent-e"),
        (Some(at), Some("revoked_by_owner".to_owned()))
    );
    assert_eq!(
        enrollment_grant_end(&data, "list-agent-f").1.as_deref(),
        Some("agent_removed")
    );
    verify(&world.store);

    // Version 1: `grants` only, and the missing table is never read.
    let dir = TempDir::new("g3-v1");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    let request = world.request("request-1", "agent-s", "propose-create-existing-calendar");
    world
        .broker(vec![
            request,
            request_grant("grant-1", "agent-s", "request-1"),
        ])
        .unwrap();
    assert_eq!(
        world.broker(vec![end(
            "list-agent-e",
            GrantEndReason::RevokedByOwner,
            T0
        )]),
        Err("only a known grant ends")
    );
    world
        .broker(vec![end("grant-1", GrantEndReason::Consumed, T0)])
        .unwrap();

    // Replay: a grant of `grants` ends before the migration row, an enrollment grant after it.
    let mut world = world.migrate(&data);
    let approved = world.approved("agent-e", 'a');
    world.remove(&approved);
    verify(&world.store);
}

/// G4: at version 2 a grant of `grants` needs an approved or seeded agent and an id that
/// `enrollment_grants` does not hold. An enrollment origin is refused at both versions.
#[test]
fn g4_a_grant_needs_an_approved_agent_and_its_own_id() {
    let dir = TempDir::new("g4-newest");
    let mut world = World::newest(&dir.data_dir());
    world.seed("agent-s");
    world.approved("agent-e", 'a');
    let gone = world.approved("agent-r", 'b');
    let requests = vec![
        world.request("request-s", "agent-s", "propose-create-existing-calendar"),
        world.request("request-e", "agent-e", "propose-create-existing-calendar"),
        world.request("request-r", "agent-r", "propose-create-existing-calendar"),
    ];
    world.broker(requests).unwrap();
    world.remove(&gone);
    assert_eq!(
        world.broker(vec![request_grant("grant-r", "agent-r", "request-r")]),
        Err("a grant belongs to an approved agent")
    );
    assert_eq!(
        world.broker(vec![request_grant("list-agent-e", "agent-e", "request-e")]),
        Err("a grant id is in one grant table")
    );
    assert_eq!(
        world.broker(vec![Mutation::GrantInserted {
            grant: list_grant("agent-s", T0),
        }]),
        Err("a grant made by an enrollment approval is stored only by EnrollmentGrantInserted")
    );
    world
        .broker(vec![
            request_grant("grant-e", "agent-e", "request-e"),
            request_grant("grant-s", "agent-s", "request-s"),
        ])
        .unwrap();

    // Version 1: as before, and the missing tables are never read.
    let dir = TempDir::new("g4-v1");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    let request = world.request("request-s", "agent-s", "propose-create-existing-calendar");
    world.broker(vec![request]).unwrap();
    assert_eq!(
        world.broker(vec![Mutation::GrantInserted {
            grant: list_grant("agent-s", T0),
        }]),
        Err("a grant made by an enrollment approval is stored only by EnrollmentGrantInserted")
    );
    world
        .broker(vec![request_grant("grant-s", "agent-s", "request-s")])
        .unwrap();

    // Replay: a grant before the migration row, then the grants and refusals of version 2.
    let mut world = world.migrate(&data);
    let gone = world.approved("agent-r", 'b');
    let request = world.request("request-r", "agent-r", "propose-create-existing-calendar");
    world.broker(vec![request]).unwrap();
    world
        .broker(vec![request_grant("grant-r", "agent-r", "request-r")])
        .unwrap();
    let at = world.now;
    world.commit(
        "owner.remove_agent",
        Actor::owner(),
        vec![end("grant-r", GrantEndReason::AgentRemoved, at)],
    );
    world.remove(&gone);
    assert_eq!(
        world.broker(vec![request_grant("grant-r2", "agent-r", "request-r")]),
        Err("a grant belongs to an approved agent")
    );
    verify(&world.store);
}

/// G5: at version 2 a session needs an approved or seeded agent.
#[test]
fn g5_a_session_needs_an_approved_agent() {
    let dir = TempDir::new("g5-newest");
    let mut world = World::newest(&dir.data_dir());
    world.seed("agent-s");
    let gone = world.approved("agent-r", 'b');
    world.remove(&gone);
    let added = world.add("agent-p");
    let proved = world.prove(&added, 'c');
    let now = world.now;
    assert_eq!(
        world.broker(vec![session("session-r", "agent-r", now)]),
        Err("a session belongs to an approved agent")
    );
    // A pending agent's row exists only inside its approval commit, before the approval.
    let mut agent = agent_row("agent-p", 1, "Enrolled agent");
    agent.enrolled_at_ms = now;
    assert_eq!(
        world.broker(vec![
            Mutation::AgentPut { agent },
            session("session-p", "agent-p", now),
        ]),
        Err("a session belongs to an approved agent")
    );
    world.approve(&proved);
    let now = world.now;
    world
        .broker(vec![
            session("session-p", "agent-p", now),
            session("session-s", "agent-s", now),
        ])
        .unwrap();

    // Version 1: as before.
    let dir = TempDir::new("g5-v1");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    world
        .broker(vec![session("session-s", "agent-s", T0)])
        .unwrap();

    // Replay: a session before the migration row, the refusal and the session after it.
    let mut world = world.migrate(&data);
    let gone = world.approved("agent-r", 'b');
    world.remove(&gone);
    let now = world.now;
    assert_eq!(
        world.broker(vec![session("session-r", "agent-r", now)]),
        Err("a session belongs to an approved agent")
    );
    world.approved("agent-e", 'a');
    world
        .broker(vec![session("session-e", "agent-e", now)])
        .unwrap();
    verify(&world.store);
}

/// G6: at version 2 `live_grants` and `grants_of_agent` hold both tables, `grants` first, each in
/// insertion order.
#[test]
fn g6_grant_lists_hold_both_tables_grants_first() {
    let dir = TempDir::new("g6-newest");
    let mut world = World::newest(&dir.data_dir());
    world.seed("agent-s");
    world.approved("agent-e", 'a');
    world.approved("agent-f", 'b');
    let requests = vec![
        world.request("request-s", "agent-s", "propose-create-existing-calendar"),
        world.request("request-e", "agent-e", "propose-create-existing-calendar"),
    ];
    world.broker(requests).unwrap();
    world
        .broker(vec![
            request_grant("grant-e", "agent-e", "request-e"),
            request_grant("grant-s", "agent-s", "request-s"),
        ])
        .unwrap();
    assert_eq!(
        ids(&world.read(|r| r.live_grants())),
        ["grant-e", "grant-s", "list-agent-e", "list-agent-f"]
    );
    let at = world.now;
    world.commit(
        "owner.revoke_grant",
        Actor::owner(),
        vec![end("list-agent-e", GrantEndReason::RevokedByOwner, at)],
    );
    assert_eq!(
        ids(&world.read(|r| r.live_grants())),
        ["grant-e", "grant-s", "list-agent-f"]
    );
    assert_eq!(
        ids(&world.read(|r| r.grants_of_agent(&id("agent-e")))),
        ["grant-e", "list-agent-e"]
    );
    assert_eq!(
        ids(&world.read(|r| r.grants_of_agent(&id("agent-s")))),
        ["grant-s"]
    );

    // Version 1: `grants` only, and the missing table is never read.
    let dir = TempDir::new("g6-v1");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    let request = world.request("request-s", "agent-s", "propose-create-existing-calendar");
    world
        .broker(vec![
            request,
            request_grant("grant-s", "agent-s", "request-s"),
        ])
        .unwrap();
    assert_eq!(ids(&world.read(|r| r.live_grants())), ["grant-s"]);
    assert_eq!(
        ids(&world.read(|r| r.grants_of_agent(&id("agent-s")))),
        ["grant-s"]
    );

    // Replay: the lists are read by the core only; the ledger across the migration row replays.
    let mut world = world.migrate(&data);
    world.approved("agent-s2", 'a');
    assert_eq!(
        ids(&world.read(|r| r.live_grants())),
        ["grant-s", "list-agent-s2"]
    );
    verify(&world.store);
}

/// G7: at version 2 the agents row of an enrolled agent is made only by its approval, while the
/// enrollment is pending with a key, and never changes once the agent is removed.
#[test]
fn g7_an_enrolled_agent_row_comes_with_its_approval() {
    let agent = |agent_id: &str, revision: u64, paused: bool| {
        let mut row = agent_row(agent_id, revision, "Enrolled agent");
        row.paused = paused;
        Mutation::AgentPut { agent: row }
    };
    let dir = TempDir::new("g7-newest");
    let mut world = World::newest(&dir.data_dir());
    let added = world.add("agent-p");
    assert_eq!(
        world.broker(vec![agent("agent-p", 1, false)]),
        Err("a new agent of an enrollment needs it pending with a key")
    );
    let left = world.add("agent-l");
    let left = EnrollmentRow {
        revision: left.revision + 1,
        state: EnrollmentState::Removed,
        removed_at_ms: Some(world.now),
        ..left
    };
    world.commit("owner.remove_agent", Actor::owner(), vec![put(&left)]);
    assert_eq!(
        world.broker(vec![agent("agent-l", 1, false)]),
        Err("a new agent of an enrollment needs it pending with a key")
    );
    let proved = world.prove(&added, 'a');
    world.approve(&proved);
    world.commit(
        "owner.pause_agent",
        Actor::owner(),
        vec![agent("agent-p", 2, true)],
    );
    let gone = world.approved("agent-r", 'b');
    world.remove(&gone);
    assert_eq!(
        world.broker(vec![agent("agent-r", 2, true)]),
        Err("a removed agent never changes")
    );
    world.seed("agent-s");
    world.commit(
        "owner.pause_agent",
        Actor::owner(),
        vec![agent("agent-s", 2, true)],
    );

    // Version 1: as before.
    let dir = TempDir::new("g7-v1");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    world.commit(
        "owner.pause_agent",
        Actor::owner(),
        vec![agent("agent-s", 2, true)],
    );

    // Replay: agents rows before the migration row; an approval and a refused change after it.
    let mut world = world.migrate(&data);
    world.commit(
        "owner.pause_agent",
        Actor::owner(),
        vec![agent("agent-s", 3, false)],
    );
    let gone = world.approved("agent-r", 'b');
    world.remove(&gone);
    assert_eq!(
        world.broker(vec![agent("agent-r", 2, true)]),
        Err("a removed agent never changes")
    );
    verify(&world.store);
}

/// G8: at version 2 a request needs an approved or seeded agent.
#[test]
fn g8_a_request_needs_an_approved_agent() {
    let dir = TempDir::new("g8-newest");
    let mut world = World::newest(&dir.data_dir());
    world.seed("agent-s");
    let gone = world.approved("agent-r", 'b');
    world.remove(&gone);
    let added = world.add("agent-p");
    let proved = world.prove(&added, 'c');
    let request = world.request("request-r", "agent-r", "calendar-list");
    assert_eq!(
        world.broker(vec![request]),
        Err("a request belongs to an approved agent")
    );
    // A pending agent's row exists only inside its approval commit, before the approval.
    let mut agent = agent_row("agent-p", 1, "Enrolled agent");
    agent.enrolled_at_ms = world.now;
    let request = world.request("request-p", "agent-p", "calendar-list");
    assert_eq!(
        world.broker(vec![Mutation::AgentPut { agent }, request]),
        Err("a request belongs to an approved agent")
    );
    world.approve(&proved);
    let requests = vec![
        world.request("request-p", "agent-p", "calendar-list"),
        world.request("request-s", "agent-s", "calendar-list"),
    ];
    world.broker(requests).unwrap();

    // Version 1: as before.
    let dir = TempDir::new("g8-v1");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    let request = world.request("request-s", "agent-s", "calendar-list");
    world.broker(vec![request]).unwrap();

    // Replay: a request before the migration row, the refusal and a request after it.
    let mut world = world.migrate(&data);
    let gone = world.approved("agent-r", 'b');
    world.remove(&gone);
    let request = world.request("request-r", "agent-r", "calendar-list");
    assert_eq!(
        world.broker(vec![request]),
        Err("a request belongs to an approved agent")
    );
    world.approved("agent-e", 'a');
    let request = world.request("request-e", "agent-e", "calendar-list");
    world.broker(vec![request]).unwrap();
    verify(&world.store);
}

/// The fixtures of the four tools that change no calendar.
const NO_CHANGE: [&str; 4] = [
    "calendar-list",
    "availability",
    "read-few-fields",
    "request-result",
];

/// The fixtures of the five tools that change one.
const CHANGE: [&str; 5] = [
    "propose-create-existing-calendar",
    "propose-update-title",
    "propose-invitation",
    "propose-response-event",
    "propose-delete",
];

/// Inserts one request of `agent-s` per fixture, numbered from `first`, in one write. The guard
/// of `EffectReserved` reads only the request's action, so the requests stay received.
fn requests_of(world: &mut World, first: usize, fixtures: &[&str]) -> Vec<String> {
    let mut ids = Vec::new();
    let mut mutations = Vec::new();
    for (n, fixture) in fixtures.iter().enumerate() {
        let request_id = format!("request-{}", first + n);
        mutations.push(world.request(&request_id, "agent-s", fixture));
        ids.push(request_id);
    }
    world.broker(mutations).unwrap();
    ids
}

/// G9: at version 2 only a request that changes a calendar reserves an effect.
#[test]
fn g9_only_a_change_reserves_an_effect() {
    let dir = TempDir::new("g9-newest");
    let mut world = World::newest(&dir.data_dir());
    world.seed("agent-s");
    let reads = requests_of(&mut world, 1, &NO_CHANGE);
    for (request_id, fixture) in reads.iter().zip(NO_CHANGE) {
        assert_eq!(
            world.broker(vec![effect(&format!("e{request_id}"), request_id, fixture)]),
            Err("only a change reserves an effect"),
            "{fixture}"
        );
    }
    let changes = requests_of(&mut world, 11, &CHANGE);
    for (request_id, fixture) in changes.iter().zip(CHANGE) {
        world
            .broker(vec![effect(&format!("e{request_id}"), request_id, fixture)])
            .unwrap_or_else(|rule| panic!("{fixture}: {rule}"));
    }

    // Version 1: as before; main never reserves one for a read, but the store did not refuse it.
    // Such a store fails I19, the open-time twin of G9, when this build migrates it.
    let dir = TempDir::new("g9-v1");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    let reads = requests_of(&mut world, 1, &NO_CHANGE);
    for (request_id, fixture) in reads.iter().zip(NO_CHANGE) {
        world
            .broker(vec![effect(&format!("e{request_id}"), request_id, fixture)])
            .unwrap_or_else(|rule| panic!("{fixture}: {rule}"));
    }
    verify(&world.store);
    world.store.close().unwrap();
    assert_eq!(
        common::unavailable(common::options(&data, TestKey, T0 + 1_000)),
        fabric_storage::Unavailable::Integrity {
            check: "read with an effect"
        }
    );

    // Replay: effects of changes before the migration row replay at version 1; after it a read
    // is refused and a change reserves its effect.
    let dir = TempDir::new("g9-replay");
    let data = dir.data_dir();
    let mut world = World::v1(&data);
    world.seed("agent-s");
    let changes = requests_of(&mut world, 11, &CHANGE);
    for (request_id, fixture) in changes.iter().zip(CHANGE) {
        world
            .broker(vec![effect(&format!("e{request_id}"), request_id, fixture)])
            .unwrap_or_else(|rule| panic!("{fixture}: {rule}"));
    }
    let mut world = world.migrate(&data);
    let late = requests_of(&mut world, 21, &["calendar-list", "propose-delete"]);
    assert_eq!(
        world.broker(vec![effect("e-late-list", &late[0], "calendar-list")]),
        Err("only a change reserves an effect")
    );
    world
        .broker(vec![effect("e-late-delete", &late[1], "propose-delete")])
        .unwrap();
    verify(&world.store);
}
