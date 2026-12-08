//! The broker on a store that main wrote at store version 1 and that this build's migrations
//! upgrade at its first start (c40 of the store design; phase 2 design A.8.2, which calls it s18;
//! rulings R-11: the 20eb2d8 fixtures only, since the 2d41210 fixture holds no stored
//! `pause_agent` answer).
//!
//! The fixture holds one answered `pause_agent` whose stored answer carries an agent record of
//! contract version 2 (`tests/fixtures/README.md` of the storage crate). A repeat of that command
//! is answered from the stored answer, read through the contract's reader of stored answers, and
//! the broker neither writes nor halts.

mod common;

use common::*;
use fabric_broker_core::Input;
use fabric_desktop_contracts::{command_digest, decode_stored_owner_response};
use fabric_storage::{MIGRATIONS, SCHEMA_VERSION};
use serde_json::{Value, json};

/// The text dump of the frozen store written by main at `20eb2d8`.
const FROZEN_SQL: &str = "store-v1-20eb2d8.sql";
/// The same store as the SQLCipher file itself (macOS only).
#[cfg(target_os = "macos")]
const FROZEN_DB: &str = "store-v1-20eb2d8.macos.db";

/// The ledger head of the frozen store and the time of its last commit (seq 130).
const FROZEN_HEAD: i64 = 130;
const FROZEN_LAST_COMMIT_MS: u64 = 1_795_276_990_000;
/// The number of rows of `commands` in the frozen store.
const FROZEN_COMMANDS: i64 = 20;

/// The answered `pause_agent` of the fixture: its command id and its params, from which the
/// owner request's digest is the stored one.
const COMMAND_ID: &str = "command-frozen-pause-agent";
const STORED_DIGEST: &str =
    "sha256:0e67e27950c88cc4913c50701debde3be98a0286c1df37a868665af91ba830ef";

fn pause_params() -> Value {
    json!({
        "paused": true,
        "target": {"agent_id": "agent-codex-desktop", "expected_revision": 1, "kind": "agent"}
    })
}

fn count(h: &Harness, sql: &str) -> i64 {
    h.raw()
        .query_row(sql, [], |row| row.get(0))
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn text(h: &Harness, sql: &str) -> String {
    h.raw()
        .query_row(sql, [], |row| row.get(0))
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Loads `fixture`, starts the broker on it, and repeats the stored `pause_agent`.
fn repeat_on(label: &str, fixture: &str) {
    let (mut h, output) =
        Harness::on_frozen(label, no_prover(), fixture, FROZEN_LAST_COMMIT_MS + 60_000);
    assert!(output.halt.is_none(), "the start halted: {:?}", output.halt);
    assert!(h.running());

    // The start migrated the store to the newest version.
    assert_eq!(
        text(&h, "SELECT value FROM meta WHERE key = 'schema_version'"),
        SCHEMA_VERSION.to_string()
    );
    assert_eq!(count(&h, "PRAGMA user_version"), i64::from(SCHEMA_VERSION));

    // The open wrote exactly one migration row per migration after the first, then the start wrote
    // its own row, after the fixture's head.
    let migrated = MIGRATIONS.len() - 1;
    let written: Vec<(i64, String)> = h
        .ledger()
        .into_iter()
        .filter(|row| row.seq > FROZEN_HEAD)
        .map(|row| (row.seq, row.operation_type))
        .collect();
    let mut expected: Vec<(i64, String)> = (FROZEN_HEAD + 1..)
        .zip(std::iter::repeat_n("schema.migrated".to_owned(), migrated))
        .collect();
    expected.push((
        FROZEN_HEAD + 1 + i64::try_from(migrated).unwrap(),
        "broker.started".to_owned(),
    ));
    assert_eq!(
        written, expected,
        "the open and the start wrote other ledger rows"
    );
    for (seq, migration) in (FROZEN_HEAD + 1..).zip(&MIGRATIONS[1..]) {
        let payload = text(&h, &format!("SELECT payload FROM ledger WHERE seq = {seq}"));
        let from = migration.to - 1;
        let to = migration.to;
        assert!(
            payload.contains(&format!(
                r#""from":{from},"op":"schema_migrated","to":{to}"#
            )),
            "the migration row at {seq} is not from {from} to {to}: {payload}"
        );
    }
    assert_eq!(count(&h, "SELECT count(*) FROM commands"), FROZEN_COMMANDS);

    // The stored answer, as the fixture holds it.
    let stored = text(
        &h,
        &format!("SELECT answer FROM commands WHERE command_id = '{COMMAND_ID}'"),
    );
    assert_eq!(
        text(
            &h,
            &format!("SELECT digest FROM commands WHERE command_id = '{COMMAND_ID}'"),
        ),
        STORED_DIGEST
    );
    // The repeat's own digest is the stored one, so the broker can only serve the stored answer.
    assert_eq!(
        command_digest("pause_agent", &pause_params()).as_str(),
        STORED_DIGEST,
        "the repeated request's digest is not the stored digest"
    );
    // The stored answer is in contract version 2 form: its agent record has no `enrollment`, so
    // the repeat exercises the upgrade in the reader of stored answers.
    assert!(
        !stored.contains("enrollment"),
        "the stored answer is not in version 2 form: {stored}"
    );
    let expected = decode_stored_owner_response(stored.as_bytes())
        .unwrap_or_else(|e| panic!("the stored answer does not decode: {e:?}"));

    // The repeat.
    let head = h.ledger_head();
    let audit = h.audit().len();
    h.advance(1_000);
    let output = h.handle(Input::OwnerLine(owner_line(
        COMMAND_ID,
        "pause_agent",
        pause_params(),
    )));
    assert!(
        output.halt.is_none(),
        "the repeat halted: {:?}",
        output.halt
    );
    assert!(h.running(), "the broker stopped after the repeat");
    let frame = response_frame(&output, COMMAND_ID);
    assert_eq!(
        frame.to_line(),
        expected.to_line(),
        "the repeat is not the stored answer read through the stored decode"
    );

    // The agent of the answer: the stored members, with the members of contract version 3 added.
    let answer = result(&frame.to_value());
    let agents = answer["agents"].as_array().expect("agents");
    assert_eq!(agents.len(), 1);
    let agent = &agents[0];
    assert_eq!(agent["agent_id"], json!("agent-codex-desktop"));
    assert_eq!(agent["paused"], json!(true));
    assert_eq!(agent["revision"], json!(2));
    assert_eq!(agent["registered_name"], json!("Codex Desktop"));
    assert_eq!(agent["enrollment"], json!("approved"));
    for member in [
        "client",
        "pairing_code",
        "added_at",
        "key_proven_at",
        "approved_at",
        "removed_at",
    ] {
        assert_eq!(
            agent.get(member),
            Some(&Value::Null),
            "{member} is not null"
        );
    }
    assert_eq!(answer["commit_sequence"], json!(1));

    // Nothing was written: no ledger row, no second command row, no audit row.
    assert_eq!(h.ledger_head(), head, "the repeat wrote to the ledger");
    assert_eq!(count(&h, "SELECT count(*) FROM commands"), FROZEN_COMMANDS);
    assert_eq!(
        count(
            &h,
            &format!("SELECT count(*) FROM commands WHERE command_id = '{COMMAND_ID}'"),
        ),
        1
    );
    assert_eq!(h.audit().len(), audit, "the repeat was audited");

    h.verify();
}

/// c40 (s18 of the phase 2 design, A.8.2): on the frozen store of main at `20eb2d8`, loaded from its
/// text dump and migrated to the newest version at the broker's start, a `pause_agent` repeated
/// with its stored command id and digest is answered from the stored answer, with `enrollment`
/// approved and the six other members of contract version 3 null; nothing is written and the
/// broker runs.
#[test]
fn a_repeated_pause_agent_on_a_migrated_store_is_answered_from_its_stored_answer() {
    repeat_on("s18-sql", FROZEN_SQL);
}

/// The same on the SQLCipher file of that store, as main wrote it on macOS.
#[cfg(target_os = "macos")]
#[test]
fn a_repeated_pause_agent_on_the_migrated_encrypted_store_is_answered_from_its_stored_answer() {
    repeat_on("s18-db", FROZEN_DB);
}
