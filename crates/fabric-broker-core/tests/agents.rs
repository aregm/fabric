//! The owner's agent commands (design C.3; ruling R6-23): `add_agent`, its destination by the
//! contract's table of clients, its notice, its repeat through the command deduplication and
//! its budget; `approve_agent`, its refusals in their order, its one commit and the list grant
//! it gives (C.3.2, C.4.1); `remove_agent`, its refusals and what a removed agent can still
//! do (C.3.3); the query `get_agent_configuration` (C.3.4); and the list grant at work (ct29).
//! The removal's whole commit with requests in every state is tested in the crate, where a
//! request can be left `queued` (ct17).

#![cfg(debug_assertions)]

mod common;

use std::path::Path;

use common::*;
use fabric_broker_core::HANDSHAKE_AUDIT_WINDOW_MS;
use fabric_broker_core::ports::ConnectionId;
use fabric_desktop_contracts::MAX_FRAME_BYTES;
use fabric_desktop_contracts::owner::{AgentClient, GrantOrigin, ProofPurpose};
use fabric_desktop_contracts::scalar::{ConfigurationText, Id};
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

/// An agent the owner added, that proved `key` on `connection`, was approved and then
/// removed by `remove_agent`; returns its id.
fn removed(h: &mut Harness, key: &AgentKey, connection: u64) -> String {
    let agent_id = h.enroll("Removed", key, connection);
    let (response, output) = h.remove_agent(&agent_id);
    assert!(output.halt.is_none());
    assert_eq!(result(&response)["agent"]["enrollment"], json!("removed"));
    agent_id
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

    let removed_id = removed(&mut h, &AgentKey::fixture_3(), 90);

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
    let removed = h.agent_view(&removed_id)["revision"].clone();
    let code = AgentKey::fixture_3().pairing_code();
    let response = approve(&mut h, &removed_id, &removed, &code);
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
            "Fabric Calendar has no room for this: your groups, profiles, permissions, \
             agents and accounts together must fit in a fixed space, and this would pass it. \
             Delete or shorten a group, or take back a permission, and try again. Removing an \
             agent or disconnecting an account frees no room."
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

/// The message of a removal of a seeded agent (ruling R6-18).
const SEEDED: &str = "This agent is built into this test build and cannot be removed.";
/// The message of a removal of an agent removed already (C.3.3).
const REMOVED_ALREADY: &str = "This agent was removed already.";

/// The operation types of the ledger rows after `head`.
fn operation_types_after(h: &Harness, head: i64) -> Vec<String> {
    h.ledger()
        .into_iter()
        .filter(|r| r.seq > head)
        .map(|r| r.operation_type)
        .collect()
}

/// The value of the store's counter `name`.
fn counter(h: &Harness, name: &str) -> i64 {
    h.raw()
        .query_row(
            "SELECT value FROM counters WHERE name = ?1",
            [name],
            |row| row.get(0),
        )
        .expect("read the counter")
}

/// C.3.3 and CD6: `remove_agent` refuses, first one wins: an id nothing has `not_found`; a
/// seeded agent `invalid_params` at `/params/agent_id` with ruling R6-18's message, at any
/// revision; another revision than the agent's `conflict` with the current one; an agent
/// removed already `conflict` with its current revision and its own message, after the
/// revision check. Each refusal writes only its own `owner.refused` row.
#[test]
fn remove_agent_refuses_in_its_order() {
    let mut h = Harness::new("remove-refusals", isabelle());
    let _ = h.seed(&[AGENT], vec![]);
    let agent = h.enroll("Approved", &AgentKey::numbered(1), 90);
    let remove = |h: &mut Harness, agent_id: &str, revision: &Value| {
        h.owner(
            "remove_agent",
            json!({"agent_id": agent_id, "expected_revision": revision}),
        )
        .0
    };

    let head = h.ledger_head();
    let response = remove(&mut h, "agent-unknown", &json!(1));
    let _ = refused_with(
        &response,
        "not_found",
        "The broker has no agent with this id.",
    );
    for revision in [json!(0), h.agent_view(AGENT)["revision"].clone()] {
        let response = remove(&mut h, AGENT, &revision);
        let refusal = refused_with(&response, "invalid_params", SEEDED);
        assert_eq!(refusal["detail"], json!({"pointer": "/params/agent_id"}));
    }
    let revision = h.agent_view(&agent)["revision"].clone();
    let response = remove(&mut h, &agent, &json!(1));
    let refusal = refused_with(&response, "conflict", CHANGED);
    assert_eq!(refusal["detail"], json!({"current_revision": revision}));
    assert_eq!(operation_types_after(&h, head), ["owner.refused"; 4]);
    assert_eq!(h.agent_view(&agent)["enrollment"], json!("approved"));
    assert_eq!(h.agent_view(AGENT)["enrollment"], json!("approved"));

    let (response, _) = h.remove_agent(&agent);
    let _ = result(&response);
    let revision = h.agent_view(&agent)["revision"].clone();
    let response = remove(&mut h, &agent, &json!(1));
    let refusal = refused_with(&response, "conflict", CHANGED);
    assert_eq!(refusal["detail"], json!({"current_revision": revision}));
    let head = h.ledger_head();
    let response = remove(&mut h, &agent, &revision);
    let refusal = refused_with(&response, "conflict", REMOVED_ALREADY);
    assert_eq!(refusal["detail"], json!({"current_revision": revision}));
    assert_eq!(operation_types_after(&h, head), ["owner.refused"]);
    h.verify();
}

/// ct19 (C.3.3, CD5): removing a pending agent, one that proved its key, writes steps 5 to 7
/// only: one raise of `revocation_epoch`, the enrollment removed with its key, and the agent's
/// notice, the result's sequence. No session, grant or request is touched, and the result
/// ends no grant. The removed record keeps its pairing code and its times.
#[test]
fn removing_a_pending_agent_raises_the_revocation_epoch_once() {
    let mut h = Harness::new("ct19", isabelle());
    let agent = added(&mut h, "Pending");
    let key = AgentKey::numbered(1);
    let _ = h.prove_on(1, &agent, &key);
    let _ = h.disconnect(1);
    let _ = h.subscribe();
    let before = h.agent_view(&agent);
    assert_eq!(before["enrollment"], json!("pending"));
    let epoch = counter(&h, "revocation_epoch");
    let pause = counter(&h, "pause_epoch");
    let head = h.ledger_head();

    let (response, output) = h.remove_agent(&agent);
    assert!(output.halt.is_none());
    let removed = result(&response);
    assert_eq!(removed["ended_grant_ids"], json!([]));
    assert_eq!(operation_types_after(&h, head), ["owner.remove_agent"]);
    assert_eq!(
        h.operations(head + 1),
        ["counter_raised", "enrollment_put", "command_answered"]
    );
    assert_eq!(counter(&h, "revocation_epoch"), epoch + 1);
    assert_eq!(counter(&h, "pause_epoch"), pause);
    let agent_notices = notices_of(&output, "agent");
    assert_eq!(notices(&output).len(), 1);
    assert_eq!(agent_notices[0]["sequence"], removed["commit_sequence"]);
    let record = &removed["agent"];
    assert_eq!(record, &agent_notices[0]["change"]["agent"]);
    assert_eq!(record["enrollment"], json!("removed"));
    assert_eq!(record["revision"], json!(3));
    assert_eq!(record["pairing_code"], json!(key.pairing_code()));
    assert_eq!(record["removed_at"], timestamp(h.now));
    assert_eq!(record["approved_at"], Value::Null);
    for (member, value) in before.as_object().expect("a record") {
        if !["enrollment", "revision", "removed_at"].contains(&member.as_str()) {
            assert_eq!(&record[member], value, "{member}");
        }
    }
    assert_eq!(h.agent_view(&agent), *record);
    let count = |table: &str| -> i64 {
        h.raw()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count")
    };
    for table in [
        "sessions",
        "grants",
        "enrollment_grants",
        "agents",
        "requests",
    ] {
        assert_eq!(count(table), 0, "{table}");
    }
    h.verify();
}

/// C.3.3, C.6.4 row c, C.2.1 and C.3.2: a removed agent can do nothing again. Removing the agent
/// in session on connection 1 closes that connection in the removal's output. Its later
/// handshake is refused at the proof as `removed`, counted with its id, and binds nothing; its
/// debug connect is closed with an `unknown_agent` audit row and starts no session; its
/// approval is `conflict`; and the snapshot keeps it, removed, with no session.
#[test]
fn a_removed_agent_is_refused_at_every_door() {
    let mut h = Harness::new("removed-doors", isabelle());
    let key = AgentKey::numbered(1);
    let agent = h.enroll("Assistant", &key, 90);
    let output = h.prove_on(1, &agent, &key);
    assert_eq!(output.bound, vec![ConnectionId(1)]);
    let (response, output) = h.remove_agent(&agent);
    let _ = result(&response);
    assert_eq!(output.close, vec![ConnectionId(1)]);
    assert!(agent_replies(&output, 1).is_empty());
    let _ = h.disconnect(1);

    let head = h.ledger_head();
    let output = h.prove_on(2, &agent, &key);
    let replies = agent_replies(&output, 2);
    let refusal = replies.last().expect("the proof's answer");
    assert_eq!(
        refusal["error"]["code"],
        json!("not_permitted"),
        "{refusal}"
    );
    assert_eq!(output.close, vec![ConnectionId(2)]);
    assert!(output.bound.is_empty());
    let unknown = h
        .audit()
        .iter()
        .filter(|r| r.kind == "unknown_agent")
        .count();
    let output = h.connect(3, &agent);
    assert_eq!(output.close, vec![ConnectionId(3)]);
    assert!(output.agent.is_empty());
    assert_eq!(
        h.audit()
            .iter()
            .filter(|r| r.kind == "unknown_agent")
            .count(),
        unknown + 1
    );
    assert_eq!(h.ledger_head(), head);
    h.advance(u64::try_from(HANDSHAKE_AUDIT_WINDOW_MS).expect("a window"));
    let _ = h.tick();
    let rows = h.handshake_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].detail["cause"], json!("removed"));
    assert_eq!(rows[0].detail["enrollment_id"], json!(agent));

    let shown = h.agent_view(&agent);
    let response = approve(&mut h, &agent, &shown["revision"], &key.pairing_code());
    let _ = refused_with(&response, "conflict", NOT_WAITING);
    let shown = h.agent_view(&agent);
    assert_eq!(shown["enrollment"], json!("removed"));
    assert_eq!(shown["session"], Value::Null);
    h.verify();
}

/// C.3.1 step 1, C.6.4 row g: an agent added again after its removal, under the same name and
/// client, is a new agent with a new id, waiting. Its old key is refused `key_in_use` (the
/// removed enrollment keeps it for good), so the new agent proves a new key and is approved by
/// that key's code. The removed record stays, removed.
#[test]
fn an_agent_added_again_after_its_removal_is_a_new_agent_with_a_new_key() {
    let mut h = Harness::new("added-again", isabelle());
    let old_key = AgentKey::numbered(1);
    let old = h.enroll("Assistant", &old_key, 90);
    let (response, _) = h.remove_agent(&old);
    let _ = result(&response);

    let again = added(&mut h, "Assistant");
    assert_ne!(again, old);
    let shown = h.agent_view(&again);
    assert_eq!(shown["registered_name"], json!("Assistant"));
    assert_eq!(shown["enrollment"], json!("pending"));
    let head = h.ledger_head();
    let output = h.prove_on(1, &again, &old_key);
    let refusal = agent_replies(&output, 1)
        .last()
        .cloned()
        .expect("an answer");
    assert_eq!(
        refusal["error"]["code"],
        json!("not_permitted"),
        "{refusal}"
    );
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.agent_view(&again)["pairing_code"], Value::Null);

    let new_key = AgentKey::numbered(2);
    let output = h.prove_on(2, &again, &new_key);
    let answer = agent_replies(&output, 2)
        .last()
        .cloned()
        .expect("an answer");
    assert_eq!(answer["result"]["enrollment"], json!("pending"), "{answer}");
    let _ = h.disconnect(2);
    let (response, _) = h.approve_agent(&again);
    assert_eq!(result(&response)["agent"]["enrollment"], json!("approved"));
    assert_eq!(h.agent_view(&old)["enrollment"], json!("removed"));
    h.advance(u64::try_from(HANDSHAKE_AUDIT_WINDOW_MS).expect("a window"));
    let _ = h.tick();
    let causes: Vec<Value> = h
        .handshake_rows()
        .iter()
        .map(|r| r.detail["cause"].clone())
        .collect();
    assert_eq!(causes, [json!("key_in_use")]);
    h.verify();
}

/// The text the test's configuration closure gives: the client and the id.
fn test_texts(id: &Id, client: AgentClient) -> Option<ConfigurationText> {
    let client = serde_json::to_value(client).expect("a client");
    ConfigurationText::new(format!("{} {}", client.as_str()?, id.as_str())).ok()
}

/// ct32 (C.3.4, C.10, P2-35): `get_agent_configuration` gives a pending and an approved agent
/// the one text of the binary's closure for its id and its stored client: a Codex agent the
/// Codex text, a Claude Code agent the Claude Code text. A removed, a seeded and an unknown id
/// are `not_found`. A broker whose closure names no bridge answers null. No query writes a
/// ledger row or an audit row.
#[test]
fn get_agent_configuration_gives_the_text_of_the_stored_client() {
    let mut h = Harness::new("ct32", isabelle());
    let _ = h.seed(&[AGENT], vec![]);
    let pending = h.add_agent("Codex", "codex_desktop")["agent"]["agent_id"]
        .as_str()
        .expect("an id")
        .to_owned();
    let approved = h.enroll("Code", &AgentKey::numbered(1), 90);
    let removed = removed(&mut h, &AgentKey::numbered(2), 91);
    h.kill();
    h.texts = test_texts;
    let _ = h.start();

    let head = h.ledger_head();
    let audit = h.audit().len();
    let answer = h.configuration_of(&pending);
    assert_eq!(
        result(&answer)["configuration"],
        json!(format!("codex_desktop {pending}"))
    );
    let answer = h.configuration_of(&approved);
    assert_eq!(
        result(&answer)["configuration"],
        json!(format!("claude_code {approved}"))
    );
    for agent in [removed.as_str(), AGENT, "agent-unknown"] {
        let answer = h.configuration_of(agent);
        let _ = refused_with(
            &answer,
            "not_found",
            "The broker has no agent with this id.",
        );
    }
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.audit().len(), audit);

    h.kill();
    h.texts = no_texts;
    let _ = h.start();
    let head = h.ledger_head();
    for agent in [&pending, &approved] {
        let answer = h.configuration_of(agent);
        assert_eq!(result(&answer)["configuration"], Value::Null, "{answer}");
    }
    assert_eq!(h.ledger_head(), head);
    h.verify();
}

/// ct33 (V13, P2-35, CD6): a seeded agent has no client in the snapshot, cannot be removed
/// (`invalid_params` at `/params/agent_id`) and has no configuration text (`not_found`).
#[test]
fn a_seeded_agent_has_no_client_and_can_be_neither_removed_nor_configured() {
    let mut h = Harness::new("ct33", isabelle());
    let _ = h.seed(&[AGENT], vec![]);
    let shown = h.agent_view(AGENT);
    assert_eq!(shown["client"], Value::Null);
    let (response, _) = h.remove_agent(AGENT);
    let refusal = refused_with(&response, "invalid_params", SEEDED);
    assert_eq!(refusal["detail"], json!({"pointer": "/params/agent_id"}));
    let answer = h.configuration_of(AGENT);
    let _ = refused_with(
        &answer,
        "not_found",
        "The broker has no agent with this id.",
    );
    assert_eq!(h.agent_view(AGENT), shown);
    h.verify();
}

/// ct29 (C.4.1, P5): the list grant of an agent the owner approved is offered to its list and
/// to no proof of a change. Under Careful and again under Flexible, a list's classification is
/// offered the list grant; a Permit that names it is accepted and the list completes with one
/// release that names it, and the grant is still live. A create's classification is offered
/// no grant whose origin is an enrollment.
#[test]
fn the_list_grant_of_an_approved_agent_permits_its_list() {
    let mut h = Harness::new("ct29", isabelle());
    let _ = h.seed(&[], vec![account_with_drafts(ACCOUNT, &[CALENDAR], DRAFTS)]);
    let key = AgentKey::numbered(1);
    let agent = h.enroll("Assistant", &key, 90);
    let output = h.prove_on(1, &agent, &key);
    assert_eq!(output.bound, vec![ConnectionId(1)]);
    let grant = h.list_grant(&agent).expect("the list grant");
    let enrolled = |job: &fabric_broker_core::ports::ProofJob| -> Vec<String> {
        job.facts
            .grants
            .iter()
            .filter(|f| matches!(f.grant.origin, GrantOrigin::Enrollment { .. }))
            .map(|f| f.grant.grant_id.as_str().to_owned())
            .collect()
    };

    for (n, profile) in ["careful", "flexible"].into_iter().enumerate() {
        if profile == "flexible" {
            let _ = h.activate("flexible");
        }
        let call_id = format!("call-list-{n}");
        let (list, output) = h.propose_call(1, &call_id, "fabric_calendar_list", json!({}));
        let job = job_for(&output, &list, ProofPurpose::Classification);
        assert_eq!(enrolled(&job), std::slice::from_ref(&grant), "{profile}");
        let output = h.prove(&job, Outcome::Permit, &[&grant]);
        let fresh = job_for(&output, &list, ProofPurpose::FreshPermit);
        assert_eq!(enrolled(&fresh), std::slice::from_ref(&grant), "{profile}");
        let output = h.prove(&fresh, Outcome::Permit, &[&grant]);
        assert!(output.halt.is_none());
        assert_eq!(h.state(&list), "completed", "{profile}");
        let releases = h.details(&list)["releases"].clone();
        assert_eq!(releases[0]["grant_ids"], json!([grant]), "{profile}");
        let reply = reply_to(&output, 1, &call_id).expect("the held answer leaves");
        assert_eq!(reply["result"]["result"]["kind"], json!("calendars"));
        assert_eq!(h.list_grant(&agent), Some(grant.clone()));
    }
    let (created, output) = h.propose(1, "call-create");
    let job = job_for(&output, &created, ProofPurpose::Classification);
    assert!(enrolled(&job).is_empty(), "{:?}", enrolled(&job));
    h.verify();
}
