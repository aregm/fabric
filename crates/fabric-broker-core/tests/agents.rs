//! The owner's agent commands (design C.3; ruling R6-23): `add_agent`, its destination by the
//! contract's table of clients, its notice, its repeat through the command deduplication and
//! its budget.

#![cfg(debug_assertions)]

mod common;

use std::path::Path;

use common::*;
use fabric_desktop_contracts::MAX_FRAME_BYTES;
use fabric_desktop_contracts::owner::AgentClient;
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
