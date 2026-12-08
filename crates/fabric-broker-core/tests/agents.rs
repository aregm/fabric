//! The owner's agent commands (design C.3; ruling R6-23): `add_agent`, its destination by the
//! contract's table of clients, its notice, its repeat through the command deduplication and
//! its budget; `approve_agent`, its refusals in their order, its one commit and the list grant
//! it gives (C.3.2, C.4.1).

#![cfg(debug_assertions)]

mod common;

use std::path::Path;

use common::*;
use fabric_desktop_contracts::MAX_FRAME_BYTES;
use fabric_desktop_contracts::owner::{AgentClient, Destination};
use fabric_desktop_contracts::scalar::{Label, PublicKey};
use fabric_storage::{AgentRow, EnrollmentRow, EnrollmentState, Mutation};
use serde_json::{Value, json};

/// The members an added agent has null: no key, no approval, no removal and no session.
const UNSET: [&str; 6] = [
    "pairing_code",
    "key_proven_at",
    "approved_at",
    "removed_at",
    "session",
    "last_tool_call_at",
];

/// The contract's table of clients, `data/agent-clients.json`.
fn client_table() -> Vec<(String, Value)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/desktop/v1/data/agent-clients.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let table: Value = serde_json::from_str(&text).expect("the table is JSON");
    table["clients"]
        .as_array()
        .expect("a list of clients")
        .iter()
        .map(|row| {
            (
                row["client"].as_str().expect("a client").to_owned(),
                row["destination"].clone(),
            )
        })
        .collect()
}

/// ct01 (C.3.1). `add_agent` gives a pending agent at revision 1 with the client as given and
/// the destination of its client, in one `owner.add_agent` row with one agent notice whose
/// sequence is the result's; the snapshot shows it, and after a restart it is the same. The same
/// command again gets the stored answer and writes nothing; another command under its id is
/// `command_reused`.
#[test]
fn an_added_agent_is_pending_with_its_client_and_destination() {
    let mut h = Harness::new("ct01", isabelle());
    let _ = h.subscribe();
    let head = h.ledger_head();
    let params = json!({"registered_name": "Claude Code in a folder", "client": "claude_code"});
    let (response, output) = h.send("add-1", "add_agent", params.clone());
    assert!(output.halt.is_none());
    let answer = result(&response);
    let agent = answer["agent"].clone();
    let agent_id = agent["agent_id"].as_str().expect("an id").to_owned();
    assert!(agent_id.starts_with("agent-"), "{agent_id}");
    assert_eq!(agent["revision"], json!(1));
    assert_eq!(agent["enrollment"], json!("pending"));
    assert_eq!(agent["client"], json!("claude_code"));
    assert_eq!(agent["registered_name"], json!("Claude Code in a folder"));
    assert_eq!(
        agent["destination"],
        json!({"kind": "cloud", "processor": "Anthropic"})
    );
    assert_eq!(agent["added_at"], timestamp(h.now));
    assert_eq!(agent["paused"], json!(false));
    for member in UNSET {
        assert_eq!(agent[member], Value::Null, "{member}");
    }

    let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
    assert_eq!(rows.len(), 1, "{:?}", rows.len());
    assert_eq!(rows[0].operation_type, "owner.add_agent");
    assert_eq!(
        h.operations(rows[0].seq),
        vec!["enrollment_put", "command_answered"]
    );
    let sent = notices_of(&output, "agent");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["change"]["agent"], agent);
    assert_eq!(sent[0]["sequence"], answer["commit_sequence"]);
    assert_eq!(h.agent_view(&agent_id), agent);

    // The repeat: the stored answer, nothing written, no notice.
    let head = h.ledger_head();
    let (again, output) = h.send("add-1", "add_agent", params);
    assert_eq!(again, response);
    assert!(notices(&output).is_empty());
    assert_eq!(h.ledger_head(), head);
    let refusal = error(
        &h.send(
            "add-1",
            "add_agent",
            json!({"registered_name": "Other",
        "client": "claude_code"}),
        )
        .0,
    );
    assert_eq!(refusal["code"], json!("command_reused"));
    assert_eq!(h.ledger_head(), head);
    assert_eq!(
        h.snapshot()["agents"].as_array().map(Vec::len),
        Some(1),
        "a repeat added an agent"
    );

    let _ = h.restart();
    assert_eq!(h.agent_view(&agent_id), agent);
    h.verify();
}

/// ct39 (C.3.1 step 2; X3-23). The core's table of clients is the contract's
/// `data/agent-clients.json`: it names every client the contract has, once, and `add_agent`
/// gives each the destination the table gives it.
#[test]
fn the_destination_of_each_client_is_the_contract_s() {
    let table = client_table();
    let names: Vec<&str> = table.iter().map(|(client, _)| client.as_str()).collect();
    let every = [
        AgentClient::ClaudeDesktop,
        AgentClient::ClaudeCode,
        AgentClient::CodexDesktop,
    ];
    // A new client of the contract breaks this match, and so this test.
    for client in every {
        match client {
            AgentClient::ClaudeDesktop | AgentClient::ClaudeCode | AgentClient::CodexDesktop => {}
        }
    }
    let mut expected: Vec<String> = every
        .iter()
        .map(|c| {
            serde_json::to_value(c)
                .expect("a client")
                .as_str()
                .expect("a client is a string")
                .to_owned()
        })
        .collect();
    let mut sorted: Vec<&str> = names.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        names.len(),
        "a client is named twice: {names:?}"
    );
    expected.sort();
    assert_eq!(sorted, expected);

    let mut h = Harness::new("ct39", isabelle());
    for (client, destination) in &table {
        let agent = h.add_agent(&format!("A {client} agent"), client)["agent"].clone();
        assert_eq!(agent["client"], json!(client));
        assert_eq!(&agent["destination"], destination, "{client}");
    }
    h.verify();
}

/// A recipient set definition of `members` addresses of 320 bytes, the schema's longest.
fn long_definition(members: usize) -> Value {
    let label = |c: char| c.to_string().repeat(63);
    let domain = format!(
        "{}.{}.{}.{}",
        label('d'),
        label('e'),
        label('f'),
        label('g')
    );
    let members: Vec<String> = (0..members)
        .map(|n| format!("{:a>64}@{domain}", format!("m{n}")))
        .collect();
    json!({"name": "Everyone", "members": members, "domains": []})
}

/// C.3.1 step 4 (CD23; ruling R6-19). The agents count toward the owner's budget at their
/// widest form: next to the schema's largest recipient set, agents are added until one would
/// pass the budget, and that one is refused `invalid_params` at `/params/registered_name` with
/// the design's message; nothing of it is stored and the snapshot still fits one frame.
#[test]
fn an_agent_past_the_owner_budget_is_refused() {
    let mut h = Harness::new("agents-budget", isabelle());
    let (response, _) = h.owner(
        "save_group",
        json!({"expected_revision": 0,
               "change": {"kind": "save", "recipient_set_id": null,
                          "definition": long_definition(2000)}}),
    );
    let _ = result(&response);
    let name = "n".repeat(200);
    let mut added = 0;
    loop {
        let (response, output) = h.owner(
            "add_agent",
            json!({"registered_name": name, "client": "codex_desktop"}),
        );
        assert!(output.halt.is_none());
        if let Some(refusal) = response.get("error") {
            assert_eq!(refusal["code"], json!("invalid_params"), "{response}");
            assert_eq!(
                refusal["detail"]["pointer"],
                json!("/params/registered_name"),
                "{response}"
            );
            assert_eq!(
                refusal["message"],
                json!(
                    "Fabric Calendar holds too many agents to show them in one snapshot; this \
                     build cannot add another."
                )
            );
            break;
        }
        added += 1;
        assert!(added < 2_000, "the agents were never bounded");
    }
    assert!(added > 0, "no agent fitted next to the largest set");
    let (response, output) = h.owner("get_snapshot", json!({}));
    let snapshot = result(&response);
    assert_eq!(snapshot["agents"].as_array().map(Vec::len), Some(added));
    let longest = output
        .owner
        .iter()
        .map(|frame| frame.to_line().len() - 1)
        .max()
        .unwrap_or(0);
    assert!(longest <= MAX_FRAME_BYTES);
    h.verify();
}

/// An agent the owner added; returns its id.
fn added(h: &mut Harness, name: &str) -> String {
    h.add_agent(name, "claude_code")["agent"]["agent_id"]
        .as_str()
        .expect("an id")
        .to_owned()
}

/// `approve_agent` of `agent_id` with `revision` and `code`; returns the response.
fn approve(h: &mut Harness, agent_id: &str, revision: &Value, code: &str) -> Value {
    h.owner(
        "approve_agent",
        json!({"agent_id": agent_id, "expected_revision": revision, "pairing_code": code}),
    )
    .0
}

/// Asserts `response` is the refusal `code` with `message`, and returns its error.
fn refused_with(response: &Value, code: &str, message: &str) -> Value {
    let refusal = error(response);
    assert_eq!(refusal["code"], json!(code), "{response}");
    assert_eq!(refusal["message"], json!(message), "{response}");
    refusal
}

/// The message of a `conflict` on a changed agent.
const CHANGED: &str =
    "The agent changed since it was shown, so look at it again before changing it.";
/// The message of an approval of an agent that is not waiting.
const NOT_WAITING: &str = "This agent is not waiting for approval.";
/// The message of an approval of an agent with no key.
const NO_KEY: &str =
    "This agent has not shown a pairing code: it shows one when it first connects.";
/// The message of an approval with another pairing code.
const WRONG_CODE: &str =
    "The pairing code is not the one this agent shows, so it was not approved.";

/// The rows of an agent the owner approved with `key` and then removed, written by hand in one
/// write: the enrollment `add_agent` writes, the key a proof writes, the agents row and the
/// approval `approve_agent` writes, and the removal `remove_agent` writes. `remove_agent` makes
/// this state and does not run in this core, so nothing but a write by hand can.
fn removed_by_hand(h: &mut Harness, agent_id: &str, key: &str) {
    let name = Label::new("By hand").expect("a label");
    let destination = Destination::Cloud {
        processor: Label::new("Anthropic").expect("a label"),
    };
    let at = i64::try_from(h.now).expect("a time");
    let pending = EnrollmentRow {
        enrollment_id: id(agent_id),
        revision: 1,
        registered_name: name.clone(),
        destination: destination.clone(),
        client: AgentClient::ClaudeCode,
        state: EnrollmentState::Pending,
        public_key: None,
        added_at_ms: at,
        key_proven_at_ms: None,
        approved_at_ms: None,
        removed_at_ms: None,
    };
    let proved = EnrollmentRow {
        revision: 2,
        public_key: Some(PublicKey::new(key).expect("a key")),
        key_proven_at_ms: Some(at),
        ..pending.clone()
    };
    let approved = EnrollmentRow {
        revision: 3,
        state: EnrollmentState::Approved,
        approved_at_ms: Some(at),
        ..proved.clone()
    };
    let removed = EnrollmentRow {
        revision: 4,
        state: EnrollmentState::Removed,
        removed_at_ms: Some(at),
        ..approved.clone()
    };
    h.kill();
    h.write(vec![
        Mutation::EnrollmentPut {
            enrollment: pending,
        },
        Mutation::EnrollmentPut { enrollment: proved },
        Mutation::AgentPut {
            agent: AgentRow {
                agent_id: id(agent_id),
                revision: 1,
                registered_name: name,
                destination,
                paused: false,
                enrolled_at_ms: at,
            },
        },
        Mutation::EnrollmentPut {
            enrollment: approved,
        },
        Mutation::EnrollmentPut {
            enrollment: removed,
        },
    ]);
    let _ = h.start();
}

/// ct11 (C.3.2, CD4): `approve_agent` refuses, first one wins: an id nothing has `not_found`;
/// another revision `conflict` with the current one, also when the code is wrong, so a key proved
/// after the owner looked is never approved by the code he saw; an agent with no key and a code
/// that is not its key's `invalid_params` at `/params/pairing_code`; an approved, a removed and a
/// seeded agent `conflict` with the current revision and their own message, after the revision
/// check. Each refusal writes only its own `owner.refused` row and leaves the agent waiting.
#[test]
fn approve_agent_refuses_in_its_order() {
    let mut h = Harness::new("ct11-refusals", isabelle());
    let _ = h.seed(&[AGENT], vec![]);
    let agent = added(&mut h, "Waiting");
    let pointer = json!({"pointer": "/params/pairing_code"});
    let key = AgentKey::fixture_2();

    removed_by_hand(&mut h, "agent-removed", &AgentKey::fixture_3().public_key());

    let response = approve(&mut h, "agent-unknown", &json!(1), &key.pairing_code());
    let _ = refused_with(
        &response,
        "not_found",
        "The broker has no agent with this id.",
    );
    let response = approve(&mut h, &agent, &json!(1), &key.pairing_code());
    assert_eq!(
        refused_with(&response, "invalid_params", NO_KEY)["detail"],
        pointer
    );

    let _ = h.prove_on(1, &agent, &key);
    // The owner saw revision 1; the proof made it 2.
    let response = approve(&mut h, &agent, &json!(1), &key.pairing_code());
    let refusal = refused_with(&response, "conflict", CHANGED);
    assert_eq!(refusal["detail"], json!({"current_revision": 2}));
    let other = AgentKey::fixture_3().pairing_code();
    let response = approve(&mut h, &agent, &json!(2), &other);
    assert_eq!(
        refused_with(&response, "invalid_params", WRONG_CODE)["detail"],
        pointer
    );
    let head = h.ledger_head();
    let response = approve(&mut h, &agent, &json!(2), &other);
    let _ = error(&response);
    let rows: Vec<String> = h
        .ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| r.operation_type)
        .collect();
    assert_eq!(rows, ["owner.refused"]);
    assert_eq!(h.agent_view(&agent)["enrollment"], json!("pending"));

    let seeded = h.agent_view(AGENT)["revision"].clone();
    let response = approve(&mut h, AGENT, &seeded, &key.pairing_code());
    let refusal = refused_with(&response, "conflict", NOT_WAITING);
    assert_eq!(refusal["detail"], json!({"current_revision": seeded}));
    let removed = h.agent_view("agent-removed")["revision"].clone();
    let code = AgentKey::fixture_3().pairing_code();
    let response = approve(&mut h, "agent-removed", &removed, &code);
    let refusal = refused_with(&response, "conflict", NOT_WAITING);
    assert_eq!(refusal["detail"], json!({"current_revision": removed}));

    let (response, _) = h.approve_agent(&agent);
    let _ = result(&response);
    let revision = h.agent_view(&agent)["revision"].clone();
    let response = approve(&mut h, &agent, &json!(1), &key.pairing_code());
    let refusal = refused_with(&response, "conflict", CHANGED);
    assert_eq!(refusal["detail"], json!({"current_revision": revision}));
    let response = approve(&mut h, &agent, &revision, &key.pairing_code());
    let refusal = refused_with(&response, "conflict", NOT_WAITING);
    assert_eq!(refusal["detail"], json!({"current_revision": revision}));
    h.verify();
}

/// ct11 (C.3.2, C.4.1, A.4.8): the approval by the code the agent shows is one
/// `owner.approve_agent` commit that writes the agents row, the approved enrollment with the
/// same key and the list grant, in that order; its notices are the agent's, then the grant's,
/// whose sequence is the result's. The result carries the approved agent and the grant: the
/// calendar list until revoked, with no purpose, a scope that names no calendar, and the
/// enrollment as its origin. The snapshot and a restart show both; the same command again gets
/// the stored answer.
#[test]
fn approve_agent_writes_the_agent_and_its_list_grant_in_one_commit() {
    let mut h = Harness::new("ct11-commit", isabelle());
    let agent = added(&mut h, "Waiting");
    let key = AgentKey::rfc_8032();
    let _ = h.prove_on(1, &agent, &key);
    let _ = h.subscribe();
    h.advance(1_000);
    let head = h.ledger_head();
    let params = json!({"agent_id": agent, "expected_revision": 2,
                        "pairing_code": key.pairing_code()});
    let (response, output) = h.send("approve-1", "approve_agent", params.clone());
    assert!(output.halt.is_none());
    let answer = result(&response);

    let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].operation_type, "owner.approve_agent");
    assert_eq!(
        h.operations(rows[0].seq),
        vec![
            "agent_put",
            "enrollment_put",
            "enrollment_grant_inserted",
            "command_answered"
        ]
    );

    let agent_view = answer["agent"].clone();
    assert_eq!(agent_view["agent_id"], json!(agent));
    assert_eq!(agent_view["enrollment"], json!("approved"));
    assert_eq!(agent_view["revision"], json!(3 + 1));
    assert_eq!(agent_view["pairing_code"], json!(key.pairing_code()));
    assert_eq!(agent_view["approved_at"], timestamp(h.now));
    assert_eq!(agent_view["paused"], json!(false));
    assert_eq!(agent_view["session"], Value::Null);
    let grant = answer["grant"].clone();
    assert_eq!(grant["agent_id"], json!(agent));
    assert_eq!(grant["revision"], json!(1));
    assert_eq!(grant["purpose"], json!(""));
    assert_eq!(grant["tools"], json!(["fabric_calendar_list"]));
    assert_eq!(
        grant["scope"],
        json!({"calendars": [], "window": null, "fields": null, "recipients": null,
               "send_updates": null})
    );
    assert_eq!(
        grant["term"],
        json!({"kind": "until_revoked", "expires_at": null})
    );
    assert_eq!(grant["origin"], json!({"enrollment_id": agent}));
    assert_eq!(grant["created_at"], timestamp(h.now));
    assert_eq!(grant["ended"], Value::Null);

    let sent: Vec<Value> = notices(&output);
    let kinds: Vec<&str> = sent
        .iter()
        .map(|n| n["change"]["kind"].as_str().expect("a kind"))
        .collect();
    assert_eq!(kinds, ["agent", "grant"]);
    assert_eq!(sent[0]["change"]["agent"], agent_view);
    assert_eq!(sent[1]["change"]["grant"], grant);
    assert_eq!(sent[1]["sequence"], answer["commit_sequence"]);

    assert_eq!(h.agent_view(&agent), agent_view);
    assert_eq!(
        h.list_grant(&agent),
        grant["grant_id"].as_str().map(str::to_owned)
    );
    let head = h.ledger_head();
    let (again, output) = h.send("approve-1", "approve_agent", params);
    assert_eq!(again, response);
    assert!(notices(&output).is_empty());
    assert_eq!(h.ledger_head(), head);
    let _ = h.restart();
    assert_eq!(h.agent_view(&agent), agent_view);
    h.verify();
}

/// C.3.2 check 5: an approval whose list grant would take the owner's records past their
/// budget is refused `invalid_params` at `/params` with the budget's message, and the agent
/// stays waiting with no agents row and no grant. The records are filled first with the
/// schema's largest recipient set, then agents, then recipient sets that name nothing, each
/// until the next one is refused, so what is left is less than the smallest set.
#[test]
fn an_approval_past_the_owner_budget_is_refused() {
    let mut h = Harness::new("ct11-budget", isabelle());
    let agent = added(&mut h, "Waiting");
    let _ = h.prove_on(1, &agent, &AgentKey::fixture_2());
    let (response, _) = h.owner(
        "save_group",
        json!({"expected_revision": 0,
               "change": {"kind": "save", "recipient_set_id": null,
                          "definition": long_definition(2000)}}),
    );
    let _ = result(&response);
    let name = "n".repeat(200);
    while h
        .owner(
            "add_agent",
            json!({"registered_name": name, "client": "codex_desktop"}),
        )
        .0
        .get("result")
        .is_some()
    {}
    let mut sets = 0;
    loop {
        let (response, _) = h.owner(
            "save_group",
            json!({"expected_revision": 0,
                   "change": {"kind": "save", "recipient_set_id": null,
                              "definition": {"name": "s", "members": [], "domains": []}}}),
        );
        if let Some(refusal) = response.get("error") {
            assert_eq!(refusal["code"], json!("invalid_params"), "{response}");
            break;
        }
        sets += 1;
        assert!(sets < 10_000, "the sets were never bounded");
    }
    let head = h.ledger_head();
    let (response, output) = h.approve_agent(&agent);
    assert!(output.halt.is_none());
    let refusal = error(&response);
    assert_eq!(refusal["code"], json!("invalid_params"), "{response}");
    assert_eq!(refusal["detail"], json!({"pointer": "/params"}));
    assert_eq!(
        refusal["message"],
        json!(
            "The recipient sets, profiles, grants and agents would no longer fit in one \
             snapshot frame of 1,048,576 bytes, so remove or shorten some recipient sets, \
             profiles or grants first."
        )
    );
    let rows: Vec<String> = h
        .ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| r.operation_type)
        .collect();
    assert_eq!(rows, ["owner.refused"]);
    assert_eq!(h.agent_view(&agent)["enrollment"], json!("pending"));
    assert_eq!(h.list_grant(&agent), None);
    h.verify();
}
