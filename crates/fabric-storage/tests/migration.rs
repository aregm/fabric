//! Migrations, backups and the frozen schema (design 3.6, 9.2 s08 and s09; phase 2 design A.8).
//!
//! A version 1 store comes from the frozen fixtures that main wrote (`tests/fixtures`, phase 2
//! design A.8.1); the rehearsal opens each with migrations 1 and 2 and migrates it to version 2,
//! and one open by this build takes it to version 3. A version 2 store comes from the frozen
//! fixtures of `62173af`, and one open by this build migrates it to version 3. The s08 tests
//! build a version 3 store at test time through `Store::open` with the test key and ordinary
//! writes, and a test-only migration 4 runs through `Store::open_with_migrations`.

mod common;

use std::path::{Path, PathBuf};

use common::{
    T0, TempDir, agent_row, apply_all, contract, has_agent, id, load_frozen, make_data_dir, meta,
    new_store, open, preferences, query_i64, raw, seed_agent, seed_meta, ts, verify,
};
use fabric_desktop_contracts::owner::{AgentClient, GrantEnd, GrantEndReason};
use fabric_desktop_contracts::scalar::{Digest, IanaZone, Label, PublicKey};
use fabric_storage::{
    Actor, AuthorizationRecord, AuthorizationState, BACKUP_DIR, DATABASE_FILE, EnrollmentRow,
    EnrollmentState, Fence, HeldResultRow, MIGRATIONS, Migration, Mutation, OpenOptions,
    ProviderAccountRow, ProviderCalendarRow, PurgeCause, ReadAttemptRow, ReadOutcome, ReleaseKind,
    RequestRow, SCHEMA_VERSION, Store, TestKey,
};
use serde_json::Value;

/// The released migrations 1 to 3 followed by a test-only migration 4.
static WITH_V4: [Migration; 4] = [
    Migration {
        to: 1,
        sql: MIGRATIONS[0].sql,
    },
    Migration {
        to: 2,
        sql: MIGRATIONS[1].sql,
    },
    Migration {
        to: 3,
        sql: MIGRATIONS[2].sql,
    },
    Migration {
        to: 4,
        sql: "CREATE TABLE rehearsal (rehearsal_id INTEGER PRIMARY KEY, note TEXT NOT NULL) STRICT;",
    },
];

fn options(data_dir: &Path, now_ms: i64) -> OpenOptions {
    common::options(data_dir, TestKey, now_ms)
}

fn open_v4(data_dir: &Path, now_ms: i64) -> Store {
    match Store::open_with_migrations(options(data_dir, now_ms), &WITH_V4) {
        Ok(store) => store,
        Err(e) => panic!("the store did not open with migration 4: {e} ({e:?})"),
    }
}

/// What a v3 store looked like before its migration.
struct V3 {
    store_id: String,
    head: u64,
    last_commit_ms: i64,
}

/// A closed v3 store with a run, two agents and saved preferences; its last commit is at
/// `last_commit_ms`.
fn v3_store(data_dir: &Path, last_commit_ms: i64) -> V3 {
    let mut store = new_store(data_dir);
    seed_agent(&mut store, "agent-one", "Agent One", T0 + 10);
    seed_agent(&mut store, "agent-two", "Agent Two", T0 + 20);
    apply_all(
        &mut store,
        seed_meta(last_commit_ms),
        vec![Mutation::PreferencesPut {
            preferences: preferences(1),
        }],
    )
    .unwrap();
    let meta = store.read(|r| r.meta()).unwrap();
    assert_eq!(meta.schema_version, SCHEMA_VERSION);
    let v3 = V3 {
        store_id: store.store_id().to_owned(),
        head: meta.ledger_head_seq,
        last_commit_ms: store.read(|r| r.last_committed_ms()).unwrap().unwrap(),
    };
    assert_eq!(v3.last_commit_ms, last_commit_ms);
    store.close().unwrap();
    v3
}

/// The files in the data directory's backup directory.
fn backups(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(data_dir.join(BACKUP_DIR)) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

fn only_backup(data_dir: &Path) -> PathBuf {
    let files = backups(data_dir);
    assert_eq!(files.len(), 1, "expected one backup, found {files:?}");
    files.into_iter().next().unwrap()
}

/// The last ledger row: its operation type, committed time and payload.
fn last_ledger_row(data_dir: &Path) -> (u64, String, i64, Value) {
    let connection = raw(data_dir);
    connection
        .query_row(
            "SELECT seq, operation_type, committed_at_ms, payload FROM ledger ORDER BY seq DESC LIMIT 1",
            [],
            |r| {
                let payload: String = r.get(3)?;
                Ok((
                    u64::try_from(r.get::<_, i64>(0)?).unwrap(),
                    r.get(1)?,
                    r.get(2)?,
                    serde_json::from_str(&payload).unwrap(),
                ))
            },
        )
        .unwrap()
}

fn table_exists(connection: &rusqlite::Connection, name: &str) -> bool {
    connection
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [name],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
        == 1
}

/// s08 (3.6): a v3 store migrates to version 4 in one transaction that sets `user_version`
/// and `meta.schema_version` and appends a `schema.migrated` row `{from 3, to 4}`, after one
/// backup; the data is kept and the chain and the replay verify.
#[test]
fn the_v3_store_migrates_with_a_verified_backup() {
    let dir = TempDir::new("s08-migrate");
    let data = dir.data_dir();
    let v3 = v3_store(&data, T0 + 1_000);

    let store = open_v4(&data, T0 + 100_000);
    let meta = store.read(|r| r.meta()).unwrap();
    assert_eq!(meta.schema_version, 4);
    assert_eq!(meta.ledger_head_seq, v3.head + 1);
    assert!(has_agent(&store, "agent-one"));
    assert!(has_agent(&store, "agent-two"));
    assert_eq!(verify(&store), v3.head + 1);

    let (seq, operation_type, _, payload) = last_ledger_row(&data);
    assert_eq!(seq, v3.head + 1);
    assert_eq!(operation_type, "schema.migrated");
    let mutations = payload["mutations"].as_array().unwrap();
    assert!(
        mutations
            .iter()
            .any(|m| m["op"] == "schema_migrated" && m["from"] == 3 && m["to"] == 4),
        "no schema_migrated 3 -> 4 in {payload}"
    );

    let connection = raw(&data);
    assert_eq!(query_i64(&connection, "PRAGMA user_version"), 4);
    assert!(table_exists(&connection, "rehearsal"));
    drop(connection);
    only_backup(&data);
}

/// s08 (3.6; PLAN 11 para 8): the backup is encrypted with the store key (macOS), opens with
/// that key, and as a store verifies its chain up to the pre-migration head and its replay.
#[test]
fn the_backup_opens_with_the_same_key_and_verifies_chain_and_replay() {
    let dir = TempDir::new("s08-backup");
    let data = dir.data_dir();
    let v3 = v3_store(&data, T0 + 1_000);
    open_v4(&data, T0 + 100_000).close().unwrap();
    let backup = only_backup(&data);

    #[cfg(target_os = "macos")]
    {
        let bytes = std::fs::read(&backup).unwrap();
        assert_ne!(
            &bytes[..16],
            b"SQLite format 3\0",
            "the backup is plaintext"
        );
        fabric_storage::start_up_sqlite().expect("SQLite starts up");
        let wrong = rusqlite::Connection::open(&backup).unwrap();
        common::key_connection(&wrong, &[0x47; 32]);
        assert!(
            wrong
                .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r
                    .get::<_, i64>(0))
                .is_err(),
            "another key opened the backup"
        );
    }

    fabric_storage::start_up_sqlite().expect("SQLite starts up");
    let connection =
        rusqlite::Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    common::key_connection(&connection, &fabric_storage::TEST_KEY);
    assert_eq!(query_i64(&connection, "PRAGMA user_version"), 3);
    assert_eq!(
        query_i64(&connection, "SELECT count(*) FROM ledger"),
        i64::try_from(v3.head).unwrap()
    );
    drop(connection);

    // As a store of its own, the backup verifies its chain and its replay.
    let copy = TempDir::new("s08-backup-copy");
    let copy_data = copy.data_dir();
    make_data_dir(&copy_data);
    std::fs::copy(&backup, copy_data.join(DATABASE_FILE)).unwrap();
    let store = open(&copy_data, T0 + 200_000);
    assert_eq!(store.store_id(), v3.store_id);
    assert_eq!(verify(&store), v3.head);
}

/// s08 (3.6): the backup's name is `broker-v{n}-{store_id}-h{ledger_head_seq}-{at_ms}.db`,
/// binding the schema and the ledger watermark it holds.
#[test]
fn the_backup_name_binds_schema_and_ledger_head() {
    let dir = TempDir::new("s08-name");
    let data = dir.data_dir();
    let v3 = v3_store(&data, T0 + 1_000);
    let now_ms = T0 + 100_000;
    open_v4(&data, now_ms).close().unwrap();

    let backup = only_backup(&data);
    let name = backup.file_name().unwrap().to_str().unwrap();
    assert_eq!(
        name,
        format!("broker-v3-{}-h{}-{now_ms}.db", v3.store_id, v3.head)
    );
}

/// s08 (3.6; PLAN 11 para 8): a downgrade is restoring the backup by hand; the restored file
/// opens as version 3 with the data and the ledger it had before the migration.
#[test]
fn restoring_the_backup_reopens_version_3() {
    let dir = TempDir::new("s08-restore");
    let data = dir.data_dir();
    let v3 = v3_store(&data, T0 + 1_000);
    open_v4(&data, T0 + 100_000).close().unwrap();
    let backup = only_backup(&data);

    for suffix in ["", "-wal", "-shm"] {
        let path = data.join(format!("{DATABASE_FILE}{suffix}"));
        if path.exists() {
            std::fs::remove_file(path).unwrap();
        }
    }
    std::fs::copy(&backup, data.join(DATABASE_FILE)).unwrap();

    let store = open(&data, T0 + 200_000);
    let meta = store.read(|r| r.meta()).unwrap();
    assert_eq!(meta.schema_version, SCHEMA_VERSION);
    assert_eq!(meta.ledger_head_seq, v3.head);
    assert_eq!(store.store_id(), v3.store_id);
    assert!(has_agent(&store, "agent-one"));
    assert_eq!(verify(&store), v3.head);
    store.close().unwrap();
    assert!(!table_exists(&raw(&data), "rehearsal"));
}

/// s08 (3.6, D34): a migration whose wall clock is behind the last commit dates
/// its `schema.migrated` row and its backup at the last commit, so ledger time never decreases
/// and the next start verifies the chain.
#[test]
fn a_migration_with_a_clock_behind_the_last_commit_keeps_ledger_time_non_decreasing() {
    let dir = TempDir::new("s08-clock");
    let data = dir.data_dir();
    let v3 = v3_store(&data, T0 + 10_000);

    let store = open_v4(&data, T0);
    store.close().unwrap();
    let (seq, operation_type, committed_at_ms, _) = last_ledger_row(&data);
    assert_eq!(seq, v3.head + 1);
    assert_eq!(operation_type, "schema.migrated");
    assert_eq!(committed_at_ms, T0 + 10_000);
    let name = only_backup(&data);
    assert!(
        name.to_str()
            .unwrap()
            .ends_with(&format!("-{}.db", T0 + 10_000)),
        "the backup name is not dated at the last commit: {name:?}"
    );

    let store = open_v4(&data, T0);
    assert_eq!(verify(&store), v3.head + 1);
}

/// The content of a held read in the purge tests.
const HELD_CONTENT: &[u8] = b"{\"events\":[{\"title\":\"FABRIC-HELD-MARKER\"}]}";

/// The sha256 digest of the held content, in the contract's text form.
fn held_digest() -> Digest {
    use sha2::Digest as _;
    let hex: String = sha2::Sha256::digest(HELD_CONTENT)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Digest::new(format!("sha256:{hex}")).unwrap()
}

/// Writes a read request `request` of `agent-one` through to a held result `held` with its
/// payload, in the writes the core makes (phase 2 design A.4.8), in run 1.
fn hold_read(store: &mut Store, request: &str, held: &str, now_ms: i64) {
    let correlated = |operation_type, actor| {
        let mut m = meta(operation_type, actor, now_ms);
        m.correlation_id = Some(id(request));
        m
    };
    let row: RequestRow = contract(serde_json::json!({
        "request": {
            "request_id": request,
            "revision": 1,
            "agent_id": "agent-one",
            "tool": "fabric_calendar_read",
            "account_id": "account-one",
            "received_at": ts(now_ms),
            "updated_at": ts(now_ms),
            "request_digest": held_digest(),
            "status": { "state": "received" },
        },
        "action": { "tool": "fabric_calendar_read", "arguments": {
            "account_id": "account-one",
            "calendar_ids": ["calendar-one"],
            "window": { "start": ts(now_ms), "end": ts(now_ms + 86_400_000) },
            "fields": ["time", "title"],
            "task": "see the week",
        } },
        "scope": null,
        "session_id": null,
        "call_id": format!("call-{request}"),
    }));
    let grant_id = format!("grant-{request}");
    let grant = contract(serde_json::json!({
        "grant_id": grant_id,
        "revision": 1,
        "agent_id": "agent-one",
        "purpose": "see the week",
        "tools": ["fabric_calendar_read"],
        "scope": {
            "calendars": [{ "account_id": "account-one", "calendar_id": "calendar-one" }],
            "window": null, "fields": null, "recipients": null, "send_updates": null,
        },
        "term": { "kind": "until_revoked", "expires_at": null },
        "origin": { "request_id": request, "approval_digest": held_digest() },
        "policy": { "profile_id": "careful", "version": 1 },
        "revocation_epoch": 0,
        "created_at": ts(now_ms),
        "ended": null,
    }));
    let moved = |revision: u64, state: &str| Mutation::RequestMoved {
        request_id: id(request),
        revision,
        status: contract(serde_json::json!({ "state": state })),
        at_ms: now_ms,
        due_at_ms: None,
        undecided_cause: None,
    };
    let authorization_id = format!("auth-{request}");
    let authorization = AuthorizationRecord {
        authorization: contract(serde_json::json!({
            "profile": "fabric-broker-authorization/1",
            "authorization_id": authorization_id,
            "request_id": request,
            "agent_id": "agent-one",
            "action_digest": held_digest(),
            "proof_id": "proof-1",
            "grant_id": grant_id,
            "issued_at": ts(now_ms),
            "expires_at": ts(now_ms + 60_000),
            "lifetime_seconds": 60,
            "consumed_at": null,
        })),
        grant_ids: vec![id(&grant_id)],
        attempt: 1,
        run_id: 1,
        fence: Fence {
            pause_epoch: 0,
            revocation_epoch: 0,
            event_revision: None,
        },
        state: AuthorizationState::Issued,
    };
    apply_all(
        store,
        correlated("agent.call", Actor::agent(id("agent-one"))),
        vec![Mutation::RequestInserted {
            row,
            due_at_ms: None,
        }],
    )
    .unwrap();
    apply_all(
        store,
        correlated("request.authorize", Actor::broker()),
        vec![
            Mutation::GrantInserted { grant },
            moved(2, "validating"),
            moved(3, "proving_classification"),
            moved(4, "allowed"),
            moved(5, "proving_fresh_permit"),
            moved(6, "queued"),
            Mutation::AuthorizationIssued {
                record: authorization,
            },
        ],
    )
    .unwrap();
    apply_all(
        store,
        correlated("request.dispatch", Actor::broker()),
        vec![
            Mutation::AuthorizationConsumed {
                authorization_id: id(&authorization_id),
                at_ms: now_ms,
            },
            Mutation::ReadIntent {
                attempt: ReadAttemptRow {
                    request_id: id(request),
                    number: 1,
                    authorization_id: id(&authorization_id),
                    started_at_ms: now_ms,
                },
            },
            moved(7, "dispatching"),
        ],
    )
    .unwrap();
    store
        .write(correlated("request.read", Actor::broker()), |tx| {
            tx.apply(Mutation::ReadFinished {
                request_id: id(request),
                number: 1,
                finished_at_ms: now_ms,
                outcome: ReadOutcome::Held,
            })?;
            tx.apply(Mutation::HeldResultStored {
                held: HeldResultRow {
                    held_result_id: id(held),
                    request_id: id(request),
                    agent_id: id("agent-one"),
                    account_id: id("account-one"),
                    kind: ReleaseKind::Events,
                    bytes: u64::try_from(HELD_CONTENT.len()).unwrap(),
                    stored_at_ms: now_ms,
                    purge_due_at_ms: now_ms + 86_400_000,
                },
            })?;
            tx.put_held_payload(&id(held), &held_digest(), HELD_CONTENT)?;
            tx.apply(moved(8, "applied"))?;
            tx.apply(moved(9, "reconciled"))?;
            Ok::<_, fabric_storage::TxError<()>>(())
        })
        .unwrap();
}

/// Phase 2 design A.8.2 and A.7: after `HeldResultPurged` the payload row is gone and the reader
/// answers None; the backup before the next migration (version 3 to the test-only version 4)
/// holds no payload row, not even of a result that is still held.
#[test]
fn a_held_payload_is_gone_after_its_purge() {
    let dir = TempDir::new("held-purge");
    let data = dir.data_dir();
    let mut store = new_store(&data);
    seed_agent(&mut store, "agent-one", "Agent One", T0 + 2);
    hold_read(&mut store, "read-one", "held-one", T0 + 3);
    hold_read(&mut store, "read-two", "held-two", T0 + 4);
    assert_eq!(
        store.read(|r| r.held_payload(&id("held-one"))).unwrap(),
        Some(HELD_CONTENT.to_vec())
    );
    apply_all(
        &mut store,
        meta("timer.result_purge", Actor::broker(), T0 + 5),
        vec![Mutation::HeldResultPurged {
            held_result_id: id("held-one"),
            at_ms: T0 + 5,
            cause: PurgeCause::Expired,
        }],
    )
    .unwrap();
    assert_eq!(
        store.read(|r| r.held_payload(&id("held-one"))).unwrap(),
        None
    );
    assert_eq!(
        query_i64(
            &raw(&data),
            "SELECT count(*) FROM held_result_payloads WHERE held_result_id = 'held-one'"
        ),
        0
    );
    verify(&store);
    store.close().unwrap();

    let store = open_v4(&data, T0 + 100_000);
    assert_eq!(
        store.read(|r| r.held_payload(&id("held-two"))).unwrap(),
        Some(HELD_CONTENT.to_vec())
    );
    verify(&store);
    drop(store);
    let backup = only_backup(&data);
    assert!(
        backup
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("broker-v3-")
    );
    fabric_storage::start_up_sqlite().expect("SQLite starts up");
    let connection =
        rusqlite::Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    common::key_connection(&connection, &fabric_storage::TEST_KEY);
    assert_eq!(
        query_i64(&connection, "SELECT count(*) FROM held_result_payloads"),
        0
    );
    assert_eq!(
        query_i64(&connection, "SELECT count(*) FROM held_results"),
        2
    );
    drop(connection);
    let bytes = std::fs::read(&backup).unwrap();
    assert!(
        !bytes
            .windows(b"FABRIC-HELD-MARKER".len())
            .any(|w| w == b"FABRIC-HELD-MARKER"),
        "the backup file holds held content"
    );
}

/// Whether `bytes` hold the marker of [`HELD_CONTENT`].
fn holds_marker(bytes: &[u8]) -> bool {
    bytes
        .windows(b"FABRIC-HELD-MARKER".len())
        .any(|w| w == b"FABRIC-HELD-MARKER")
}

/// The store's database as SQLite reads it, page by page, through the keyed connection; `None`
/// when this SQLite build has no `sqlite_dbpage` table.
fn decrypted_pages(data: &Path) -> Option<Vec<u8>> {
    let connection = raw(data);
    let mut statement = connection.prepare("SELECT data FROM sqlite_dbpage").ok()?;
    let pages = statement
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    Some(pages.concat())
}

/// AD5, AD13 and ruling R-26 (review F16): after a purge and the close that checkpoints it, no
/// byte of the purged payload is left in the store's file, free pages included (`secure_delete`).
///
/// Off macOS the store is plain SQLite and the file and any WAL beside it are searched as they
/// are. On macOS the file is encrypted, so the search reads the decrypted pages through the keyed
/// connection with `SELECT data FROM sqlite_dbpage`. The SQLCipher that `rusqlite` bundles is
/// built without `SQLITE_ENABLE_DBPAGE_VTAB`, so on macOS this table is missing today and the
/// search cannot run there: that is a gap of this test, which only checks the live rows on
/// macOS (no payload row, the reader answers None). The test searches the pages as soon as a
/// build offers the table.
#[test]
fn a_purged_payload_leaves_no_bytes_in_the_store_file() {
    let dir = TempDir::new("held-bytes");
    let data = dir.data_dir();
    let mut store = new_store(&data);
    seed_agent(&mut store, "agent-one", "Agent One", T0 + 2);
    hold_read(&mut store, "read-one", "held-one", T0 + 3);
    store.close().unwrap();
    // The search sees the payload before its purge, which shows it finds what it looks for.
    let before = if cfg!(target_os = "macos") {
        decrypted_pages(&data)
    } else {
        Some(std::fs::read(data.join(DATABASE_FILE)).unwrap())
    };
    if let Some(bytes) = &before {
        assert!(holds_marker(bytes), "the search does not see the payload");
    }

    let mut store = common::open(&data, T0 + 5);
    apply_all(
        &mut store,
        meta("timer.result_purge", Actor::broker(), T0 + 5),
        vec![Mutation::HeldResultPurged {
            held_result_id: id("held-one"),
            at_ms: T0 + 5,
            cause: PurgeCause::Expired,
        }],
    )
    .unwrap();
    assert_eq!(
        store.read(|r| r.held_payload(&id("held-one"))).unwrap(),
        None
    );
    store.close().unwrap();
    assert_eq!(
        query_i64(&raw(&data), "SELECT count(*) FROM held_result_payloads"),
        0
    );
    if cfg!(target_os = "macos") {
        assert_eq!(before.is_some(), decrypted_pages(&data).is_some());
        if let Some(pages) = decrypted_pages(&data) {
            assert!(!holds_marker(&pages), "a decrypted page holds held content");
        }
    } else {
        for suffix in ["", "-wal", "-journal"] {
            let file = data.join(format!("{DATABASE_FILE}{suffix}"));
            if let Ok(bytes) = std::fs::read(&file) {
                assert!(
                    !holds_marker(&bytes),
                    "{} holds held content",
                    file.display()
                );
            }
        }
    }
}

/// Phase 2 design A.8.2 and A.7: a `.partial` copy left in `backups/`, and the files beside it,
/// are gone after the next open that migrates, which leaves one finished backup.
#[test]
fn a_partial_backup_is_removed_at_the_next_migrating_open() {
    let dir = TempDir::new("partial-backup");
    let data = dir.data_dir();
    v3_store(&data, T0 + 1_000);
    let backups_dir = data.join(BACKUP_DIR);
    make_data_dir(&backups_dir);
    let left = "broker-v3-store-0-h3-1.db.partial";
    for suffix in ["", "-journal", "-wal", "-shm"] {
        std::fs::write(backups_dir.join(format!("{left}{suffix}")), b"payload").unwrap();
    }

    open_v4(&data, T0 + 100_000).close().unwrap();
    let backup = only_backup(&data);
    let name = backup.file_name().unwrap().to_str().unwrap();
    assert!(
        name.starts_with("broker-v3-") && name.ends_with(".db"),
        "{name}"
    );
    assert!(!name.contains(".partial"), "{name}");
}

/// A time after every commit of the frozen stores.
const LATER: i64 = T0 + 10 * 86_400_000;

/// The tables migration 2 adds that are projection.
const PROJECTION_OF_V2: [&str; 7] = [
    "enrollments",
    "enrollment_grants",
    "held_results",
    "releases",
    "read_attempts",
    "system_proofs",
    "observations",
];

/// The tables migration 2 adds that are not projection.
const NOT_PROJECTION_OF_V2: [&str; 2] = ["held_result_payloads", "observation_evidence"];

/// The columns migration 2 adds to `effects`, after the ten of version 1.
const EFFECTS_COLUMNS_OF_V2: [&str; 5] = [
    "event_id_after",
    "revision_after",
    "notification",
    "evidence_id_after",
    "resolution_cause",
];

/// The tables of a database, by name, without the ones SQLite makes itself.
fn tables(connection: &rusqlite::Connection) -> Vec<String> {
    connection
        .prepare(
            "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
             ORDER BY name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The column names of `table`, in order.
fn columns(connection: &rusqlite::Connection, table: &str) -> Vec<String> {
    connection
        .prepare(&format!(
            "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
        ))
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Every row of `table` in rowid order, each as its values.
fn rows(connection: &rusqlite::Connection, table: &str) -> Vec<Vec<rusqlite::types::Value>> {
    let mut statement = connection
        .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
        .unwrap();
    let count = statement.column_count();
    statement
        .query_map([], |r| {
            (0..count)
                .map(|i| r.get::<_, rusqlite::types::Value>(i))
                .collect()
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// One case of the rehearsal (phase 2 design A.4.9, A.8.2): the frozen store `name`, written by
/// main at store version 1, opened with migrations 1 and 2. Opening takes the version 1 backup and
/// verifies it, then runs migration 2 in one transaction. The chain and the replay verify, every
/// row of a version 1 table is the fixture's, the five new columns of `effects` are NULL on every
/// old row, and the tables of migration 2 exist and are empty. Then an agent is enrolled and its
/// list grant revoked, and the replay verifies again across the migration row.
fn rehearse(name: &str) {
    let dir = TempDir::new("rehearsal");
    let data = dir.data_dir();
    load_frozen(&data, name);

    let before = raw(&data);
    assert_eq!(query_i64(&before, "PRAGMA user_version"), 1, "{name}");
    let v1_tables = tables(&before);
    assert_eq!(
        v1_tables.len(),
        20,
        "{name}: meta, ledger, audit and 17 projection tables"
    );
    let fixture: Vec<(String, Vec<String>, Vec<Vec<rusqlite::types::Value>>)> = v1_tables
        .iter()
        .map(|table| (table.clone(), columns(&before, table), rows(&before, table)))
        .collect();
    let store_id: String = before
        .query_row("SELECT value FROM meta WHERE key = 'store_id'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let head = u64::try_from(query_i64(&before, "SELECT max(seq) FROM ledger")).unwrap();
    let last_commit_ms = query_i64(&before, "SELECT max(committed_at_ms) FROM ledger");
    assert!(last_commit_ms <= LATER, "{name}");
    drop(before);

    let store = open_v2(&data, LATER);
    #[cfg(target_os = "macos")]
    assert_ne!(
        &common::database_bytes(&data)[..16],
        b"SQLite format 3\0",
        "{name}: the store is plaintext"
    );

    // The backup before migration 2 is a version 1 copy that verifies; it holds no table of
    // migration 2, so nothing was deleted from it.
    let backup = only_backup(&data);
    assert_eq!(
        backup.file_name().unwrap().to_str().unwrap(),
        format!("broker-v1-{store_id}-h{head}-{LATER}.db"),
        "{name}"
    );
    let copy = TempDir::new("rehearsal-backup");
    let copy_data = copy.data_dir();
    make_data_dir(&copy_data);
    std::fs::copy(&backup, copy_data.join(DATABASE_FILE)).unwrap();
    let copy_store = open_frozen_copy(&copy_data);
    assert_eq!(
        copy_store.read(|r| r.meta()).unwrap().schema_version,
        1,
        "{name}"
    );
    assert_eq!(verify(&copy_store), head, "{name}");
    copy_store.close().unwrap();
    let copy_connection = raw(&copy_data);
    assert_eq!(tables(&copy_connection), v1_tables, "{name}");
    drop(copy_connection);

    // The store is at version 2 with one more row, the migration, dated no earlier than the last
    // commit; the chain and the replay verify.
    let meta = store.read(|r| r.meta()).unwrap();
    assert_eq!(meta.schema_version, 2, "{name}");
    assert_eq!(meta.ledger_head_seq, head + 1, "{name}");
    assert_eq!(verify(&store), head + 1, "{name}");
    store.close().unwrap();
    let (seq, operation_type, committed_at_ms, payload) = last_ledger_row(&data);
    assert_eq!(seq, head + 1, "{name}");
    assert_eq!(operation_type, "schema.migrated", "{name}");
    assert!(committed_at_ms >= last_commit_ms, "{name}");
    assert_eq!(
        payload["mutations"],
        serde_json::json!([{ "from": 1, "op": "schema_migrated", "to": 2 }]),
        "{name}"
    );

    // Every row of a version 1 table is the fixture's. The ledger gains the migration row, meta
    // gains the new version and head, and effects gains five NULL columns.
    let after = raw(&data);
    assert_eq!(query_i64(&after, "PRAGMA user_version"), 2, "{name}");
    for (table, old_columns, old_rows) in &fixture {
        let new_rows = rows(&after, table);
        match table.as_str() {
            "meta" => {
                let changed = ["schema_version", "ledger_head_seq", "ledger_head_hash"];
                let keep =
                    |rows: &[Vec<rusqlite::types::Value>]| -> Vec<Vec<rusqlite::types::Value>> {
                        rows.iter()
                        .filter(|row| {
                            !matches!(&row[0], rusqlite::types::Value::Text(key) if changed.contains(&key.as_str()))
                        })
                        .cloned()
                        .collect()
                    };
                assert_eq!(keep(&new_rows), keep(old_rows), "{name}: meta");
            }
            "ledger" => {
                assert_eq!(new_rows.len(), old_rows.len() + 1, "{name}: ledger");
                assert_eq!(&new_rows[..old_rows.len()], &old_rows[..], "{name}: ledger");
            }
            "effects" => {
                let mut expected = old_columns.clone();
                expected.extend(EFFECTS_COLUMNS_OF_V2.iter().map(|c| (*c).to_owned()));
                assert_eq!(columns(&after, table), expected, "{name}: effects");
                assert_eq!(new_rows.len(), old_rows.len(), "{name}: effects");
                for (new, old) in new_rows.iter().zip(old_rows) {
                    assert_eq!(&new[..old.len()], &old[..], "{name}: effects");
                    assert!(
                        new[old.len()..]
                            .iter()
                            .all(|v| *v == rusqlite::types::Value::Null),
                        "{name}: a new column of effects is set on an old row"
                    );
                }
            }
            _ => {
                assert_eq!(&columns(&after, table), old_columns, "{name}: {table}");
                assert_eq!(&new_rows, old_rows, "{name}: {table}");
            }
        }
    }
    for table in PROJECTION_OF_V2.iter().chain(&NOT_PROJECTION_OF_V2) {
        assert!(table_exists(&after, table), "{name}: {table}");
        assert_eq!(
            query_i64(&after, &format!("SELECT count(*) FROM {table}")),
            0,
            "{name}: {table}"
        );
    }
    assert_eq!(
        tables(&after).len(),
        v1_tables.len() + PROJECTION_OF_V2.len() + NOT_PROJECTION_OF_V2.len(),
        "{name}"
    );
    drop(after);

    // A write of version 2 after the migration row: an agent added, its key proved, its approval
    // with the list grant, and the grant revoked. The replay takes G1, G3 and G7 after that row.
    let mut store = open_v2(&data, LATER + 1_000);
    enroll_and_revoke(&mut store, LATER + 1_000);
    assert_eq!(verify(&store), head + 5, "{name}");
    let enrollment = store
        .read(|r| r.enrollment(&id(ENROLLED)))
        .unwrap()
        .expect("the enrollment is stored");
    assert_eq!(enrollment.state, EnrollmentState::Approved, "{name}");
    let grant = store
        .read(|r| r.grant(&id(&format!("list-{ENROLLED}"))))
        .unwrap()
        .expect("the list grant is stored");
    assert!(grant.ended.is_some(), "{name}");
    store.close().unwrap();
}

/// The agent the rehearsal enrolls after the migration.
const ENROLLED: &str = "agent-enrolled-1";

/// Adds, proves and approves the agent `ENROLLED` and revokes its list grant, in four commits
/// from `now_ms` on (phase 2 design A.4.8, A.6).
fn enroll_and_revoke(store: &mut Store, now_ms: i64) {
    let added = EnrollmentRow {
        enrollment_id: id(ENROLLED),
        revision: 1,
        registered_name: Label::new("Enrolled agent").unwrap(),
        destination: contract(serde_json::json!({ "kind": "cloud", "processor": "Anthropic" })),
        client: AgentClient::CodexDesktop,
        state: EnrollmentState::Pending,
        public_key: None,
        added_at_ms: now_ms,
        key_proven_at_ms: None,
        approved_at_ms: None,
        removed_at_ms: None,
    };
    let proved = EnrollmentRow {
        revision: 2,
        public_key: Some(PublicKey::new(format!("ed25519:{}", "e".repeat(64))).unwrap()),
        key_proven_at_ms: Some(now_ms + 1),
        ..added.clone()
    };
    let approved = EnrollmentRow {
        revision: 3,
        state: EnrollmentState::Approved,
        approved_at_ms: Some(now_ms + 2),
        ..proved.clone()
    };
    let mut agent = agent_row(ENROLLED, 1, "Enrolled agent");
    agent.enrolled_at_ms = now_ms + 2;
    let grant_id = format!("list-{ENROLLED}");
    let grant = contract(serde_json::json!({
        "grant_id": grant_id,
        "revision": 1,
        "agent_id": ENROLLED,
        "purpose": "",
        "tools": ["fabric_calendar_list"],
        "scope": {
            "calendars": [], "window": null, "fields": null, "recipients": null,
            "send_updates": null
        },
        "term": { "kind": "until_revoked", "expires_at": null },
        "origin": { "enrollment_id": ENROLLED },
        "policy": { "profile_id": "careful", "version": 1 },
        "revocation_epoch": 0,
        "created_at": ts(now_ms + 2),
        "ended": null
    }));
    let put = |enrollment: &EnrollmentRow| Mutation::EnrollmentPut {
        enrollment: enrollment.clone(),
    };
    let writes = [
        ("owner.add_agent", Actor::owner(), vec![put(&added)]),
        (
            "agent.prove_key",
            Actor::agent(id(ENROLLED)),
            vec![put(&proved)],
        ),
        (
            "owner.approve_agent",
            Actor::owner(),
            vec![
                Mutation::AgentPut { agent },
                put(&approved),
                Mutation::EnrollmentGrantInserted { grant },
            ],
        ),
        (
            "owner.revoke_grant",
            Actor::owner(),
            vec![Mutation::GrantEnded {
                grant_id: id(&grant_id),
                revision: 2,
                end: GrantEnd {
                    at: ts(now_ms + 3),
                    reason: GrantEndReason::RevokedByOwner,
                },
            }],
        ),
    ];
    for (n, (operation_type, actor, mutations)) in writes.into_iter().enumerate() {
        let at = now_ms + i64::try_from(n).unwrap();
        apply_all(store, meta(operation_type, actor, at), mutations)
            .unwrap_or_else(|e| panic!("the write {operation_type} was refused: {e:?}"));
    }
}

/// Opens the store with migrations 1 and 2, so it goes to version 2 and no further.
fn open_v2(data_dir: &Path, now_ms: i64) -> Store {
    match Store::open_with_migrations(options(data_dir, now_ms), &MIGRATIONS[..2]) {
        Ok(store) => store,
        Err(e) => panic!("the store did not open with migrations 1 and 2: {e} ({e:?})"),
    }
}

/// Opens a backup copy of a version 1 store as it is, with migration 1 alone.
fn open_frozen_copy(data_dir: &Path) -> Store {
    match Store::open_with_migrations(options(data_dir, LATER), &MIGRATIONS[..1]) {
        Ok(store) => store,
        Err(e) => panic!("the backup did not open: {e} ({e:?})"),
    }
}

/// The rehearsal of migration 2 on each frozen store written by main (phase 2 design A.8.2): the
/// two text dumps on every platform, and the SQLCipher file on macOS.
#[test]
fn a_store_written_by_main_migrates_and_replays() {
    rehearse("store-v1-2d41210.sql");
    rehearse("store-v1-20eb2d8.sql");
    #[cfg(target_os = "macos")]
    rehearse("store-v1-20eb2d8.macos.db");
}

/// The tables migration 3 adds, both projection.
const PROJECTION_OF_V3: [&str; 2] = ["provider_accounts", "provider_calendars"];

/// One case of the open of a version 1 store by this build (phase 2 design A.4.9, A.5): the frozen
/// store `name` goes from version 1 to version 3 in one open. The open takes one backup, of
/// version 1, which verifies, and writes two migration rows, 1 to 2 and 2 to 3. The chain, the
/// replay and the invariants of version 3 pass, and the tables of migrations 2 and 3 are empty.
fn one_open_to_version_3(name: &str) {
    let dir = TempDir::new("one-open");
    let data = dir.data_dir();
    load_frozen(&data, name);

    let before = raw(&data);
    assert_eq!(query_i64(&before, "PRAGMA user_version"), 1, "{name}");
    let store_id: String = before
        .query_row("SELECT value FROM meta WHERE key = 'store_id'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let head = u64::try_from(query_i64(&before, "SELECT max(seq) FROM ledger")).unwrap();
    let last_commit_ms = query_i64(&before, "SELECT max(committed_at_ms) FROM ledger");
    assert!(last_commit_ms <= LATER, "{name}");
    drop(before);

    // The open checks the invariants of the version it reaches before it answers.
    let store = open(&data, LATER);
    let meta = store.read(|r| r.meta()).unwrap();
    assert_eq!(meta.schema_version, 3, "{name}");
    assert_eq!(meta.ledger_head_seq, head + 2, "{name}");
    assert_eq!(verify(&store), head + 2, "{name}");
    store.close().unwrap();

    // One backup, of version 1, that verifies.
    let backup = only_backup(&data);
    assert_eq!(
        backup.file_name().unwrap().to_str().unwrap(),
        format!("broker-v1-{store_id}-h{head}-{LATER}.db"),
        "{name}"
    );
    let copy = TempDir::new("one-open-backup");
    let copy_data = copy.data_dir();
    make_data_dir(&copy_data);
    std::fs::copy(&backup, copy_data.join(DATABASE_FILE)).unwrap();
    let copy_store = open_frozen_copy(&copy_data);
    assert_eq!(
        copy_store.read(|r| r.meta()).unwrap().schema_version,
        1,
        "{name}"
    );
    assert_eq!(verify(&copy_store), head, "{name}");
    copy_store.close().unwrap();

    // Exactly two ledger rows past the fixture's head: the migration to 2, then the one to 3.
    let after = raw(&data);
    assert_eq!(query_i64(&after, "PRAGMA user_version"), 3, "{name}");
    let added: Vec<(i64, String, i64, String)> = after
        .prepare(
            "SELECT seq, operation_type, committed_at_ms, payload FROM ledger WHERE seq > ?1 \
             ORDER BY seq",
        )
        .unwrap()
        .query_map([i64::try_from(head).unwrap()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(added.len(), 2, "{name}");
    for (from, (seq, operation_type, committed_at_ms, payload)) in (1_u32..).zip(&added) {
        assert_eq!(
            *seq,
            i64::try_from(head).unwrap() + i64::from(from),
            "{name}"
        );
        assert_eq!(operation_type, "schema.migrated", "{name}");
        assert!(*committed_at_ms >= last_commit_ms, "{name}");
        let payload: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(
            payload["mutations"],
            serde_json::json!([{ "from": from, "op": "schema_migrated", "to": from + 1 }]),
            "{name}"
        );
    }

    // The tables of migrations 2 and 3 exist and are empty.
    for table in PROJECTION_OF_V2
        .iter()
        .chain(&NOT_PROJECTION_OF_V2)
        .chain(&PROJECTION_OF_V3)
    {
        assert!(table_exists(&after, table), "{name}: {table}");
        assert_eq!(
            query_i64(&after, &format!("SELECT count(*) FROM {table}")),
            0,
            "{name}: {table}"
        );
    }
}

/// A version 1 store written by main goes to version 3 in one open by this build (phase 2 design
/// A.4.9, A.5): the two text dumps on every platform, and the SQLCipher file on macOS.
#[test]
fn a_version_1_store_goes_to_version_3_in_one_open() {
    one_open_to_version_3("store-v1-2d41210.sql");
    one_open_to_version_3("store-v1-20eb2d8.sql");
    #[cfg(target_os = "macos")]
    one_open_to_version_3("store-v1-20eb2d8.macos.db");
}

/// The ledger head of the version 2 fixtures.
const V2_HEAD: u64 = 353;

/// The time of the last commit of the version 2 fixtures (2026-11-23T16:05:50Z).
const V2_LAST_COMMIT_MS: i64 = 1_795_449_950_000;

/// The one held result of the version 2 fixtures whose payload is still stored.
const V2_HELD: &str = "held-218";

/// The `meta` values a migration changes: the version and the ledger head it appends to.
const META_A_MIGRATION_CHANGES: [&str; 3] =
    ["schema_version", "ledger_head_seq", "ledger_head_hash"];

/// Every table of a database with its rows, as `(table, rows)` in table name order.
fn all_rows(connection: &rusqlite::Connection) -> Vec<(String, Vec<Vec<rusqlite::types::Value>>)> {
    tables(connection)
        .into_iter()
        .map(|table| {
            let rows = rows(connection, &table);
            (table, rows)
        })
        .collect()
}

/// The rows of `meta` but the ones a migration changes.
fn meta_kept(rows: &[Vec<rusqlite::types::Value>]) -> Vec<Vec<rusqlite::types::Value>> {
    rows.iter()
        .filter(|row| {
            !matches!(&row[0], rusqlite::types::Value::Text(key)
                if META_A_MIGRATION_CHANGES.contains(&key.as_str()))
        })
        .cloned()
        .collect()
}

/// The writes of version 3 the core makes for a new Google account (phase 2 design D.8.1, D.8.2,
/// D.9.2), from `now_ms` on: `owner.connect_google` makes the account awaiting consent and its
/// provider account with no subject; `provider.connect` sets the subject and the account
/// `connected`; `provider.calendars` lists two calendars.
fn connect_google(store: &mut Store, now_ms: i64) {
    let account_id = "account-google-1";
    let account = |revision: u64, state: &str, calendars: &[&str]| {
        let calendars: Vec<Value> = calendars
            .iter()
            .map(|calendar_id| {
                serde_json::json!({
                    "calendar_id": calendar_id,
                    "name": "Google",
                    "access": "owner",
                    "selected": false,
                    "agent_drafts": false
                })
            })
            .collect();
        Mutation::AccountPut {
            account: contract(serde_json::json!({
                "account_id": account_id,
                "revision": revision,
                "state": state,
                "email": null,
                "calendars": calendars
            })),
        }
    };
    let new = ProviderAccountRow {
        account_id: id(account_id),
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
    };
    let signed_in = ProviderAccountRow {
        revision: 2,
        subject: Some("google-subject-1".to_owned()),
        token_ref: Some(format!("refresh-token-v1.{account_id}")),
        connected_at_ms: Some(now_ms + 1),
        ..new.clone()
    };
    let listed = ProviderAccountRow {
        revision: 3,
        calendars_listed_at_ms: Some(now_ms + 2),
        ..signed_in.clone()
    };
    let calendar =
        |calendar_id: &str, google_id: &str, is_primary: bool| Mutation::ProviderCalendarPut {
            row: ProviderCalendarRow {
                account_id: id(account_id),
                calendar_id: id(calendar_id),
                provider_calendar_id: google_id.to_owned(),
                revision: 1,
                access_role: "owner".to_owned(),
                is_primary,
                time_zone: IanaZone::new("Europe/Berlin").unwrap(),
                listed: true,
                first_seen_ms: now_ms + 2,
                last_seen_ms: now_ms + 2,
            },
        };
    let provider = |row: &ProviderAccountRow| Mutation::ProviderAccountPut { row: row.clone() };
    let writes = [
        (
            "owner.connect_google",
            Actor::owner(),
            vec![account(1, "awaiting_consent", &[]), provider(&new)],
        ),
        (
            "provider.connect",
            Actor::broker(),
            vec![provider(&signed_in), account(2, "connected", &[])],
        ),
        (
            "provider.calendars",
            Actor::broker(),
            vec![
                calendar("cal-google-1", "google@example.com", true),
                calendar("cal-google-2", "team@group.calendar.google.com", false),
                account(3, "connected", &["cal-google-1", "cal-google-2"]),
                provider(&listed),
            ],
        ),
    ];
    for (n, (operation_type, actor, mutations)) in writes.into_iter().enumerate() {
        let at = now_ms + i64::try_from(n).unwrap();
        apply_all(store, meta(operation_type, actor, at), mutations)
            .unwrap_or_else(|e| panic!("the write {operation_type} was refused: {e:?}"));
    }
}

/// One case of the rehearsal of migration 3 (phase 2 design A.8, ruling R7-18 a): the frozen
/// version 2 store `name`, opened by this build's `Store::open`. The open takes one backup, of
/// version 2, which verifies and holds the held results but no payload, while the store keeps its
/// one payload. It appends one migration row, 2 to 3. Every row of a version 2 table is as a second
/// load of the fixture opened at version 2 has it, but for that row and the `meta` values a
/// migration changes, and the two tables of migration 3 are empty. Then the writes of a new Google
/// account, and the replay verifies again across the migration row.
fn rehearse_v2(name: &str) {
    let dir = TempDir::new("rehearsal-v2");
    let data = dir.data_dir();
    load_frozen(&data, name);
    let before = raw(&data);
    assert_eq!(query_i64(&before, "PRAGMA user_version"), 2, "{name}");
    let store_id: String = before
        .query_row("SELECT value FROM meta WHERE key = 'store_id'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        query_i64(&before, "SELECT max(seq) FROM ledger"),
        i64::try_from(V2_HEAD).unwrap(),
        "{name}"
    );
    assert_eq!(
        query_i64(&before, "SELECT max(committed_at_ms) FROM ledger"),
        V2_LAST_COMMIT_MS,
        "{name}"
    );
    let held_results = rows(&before, "held_results");
    let payload: Vec<u8> = before
        .query_row(
            "SELECT content FROM held_result_payloads WHERE held_result_id = ?1",
            [V2_HELD],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        query_i64(&before, "SELECT count(*) FROM held_result_payloads"),
        1,
        "{name}"
    );
    drop(before);

    // A second load of the same fixture, opened as it is at version 2.
    let second = TempDir::new("rehearsal-v2-fixture");
    let second_data = second.data_dir();
    load_frozen(&second_data, name);
    open_v2(&second_data, LATER).close().unwrap();
    let fixture = all_rows(&raw(&second_data));

    let store = open(&data, LATER);
    let meta = store.read(|r| r.meta()).unwrap();
    assert_eq!(meta.schema_version, 3, "{name}");
    assert_eq!(meta.ledger_head_seq, V2_HEAD + 1, "{name}");
    assert_eq!(verify(&store), V2_HEAD + 1, "{name}");
    assert_eq!(
        store.read(|r| r.held_payload(&id(V2_HELD))).unwrap(),
        Some(payload.clone()),
        "{name}"
    );
    store.close().unwrap();
    // Off macOS the closed store's own file holds the payload's bytes. This shows the search of
    // the backup below finds the payload where it is, so its finding none means something.
    if !cfg!(target_os = "macos") {
        let bytes = std::fs::read(data.join(DATABASE_FILE)).unwrap();
        assert!(
            bytes
                .windows(payload.len())
                .any(|w| w == payload.as_slice()),
            "{name}: the search does not see the payload in the store's file"
        );
    }

    // One backup, of version 2, that verifies and holds the held results without a payload.
    let backup = only_backup(&data);
    assert_eq!(
        backup.file_name().unwrap().to_str().unwrap(),
        format!("broker-v2-{store_id}-h{V2_HEAD}-{LATER}.db"),
        "{name}"
    );
    let copy = TempDir::new("rehearsal-v2-backup");
    let copy_data = copy.data_dir();
    make_data_dir(&copy_data);
    std::fs::copy(&backup, copy_data.join(DATABASE_FILE)).unwrap();
    let copy_store = open_v2(&copy_data, LATER);
    assert_eq!(
        copy_store.read(|r| r.meta()).unwrap().schema_version,
        2,
        "{name}"
    );
    assert_eq!(verify(&copy_store), V2_HEAD, "{name}");
    copy_store.close().unwrap();
    let copy_connection = raw(&copy_data);
    assert_eq!(query_i64(&copy_connection, "PRAGMA user_version"), 2);
    assert_eq!(
        rows(&copy_connection, "held_results"),
        held_results,
        "{name}"
    );
    assert_eq!(
        query_i64(
            &copy_connection,
            "SELECT count(*) FROM held_result_payloads"
        ),
        0,
        "{name}"
    );
    drop(copy_connection);
    // Off macOS the test key leaves the files unencrypted: no byte of the payload is in the backup.
    if !cfg!(target_os = "macos") {
        let bytes = std::fs::read(&backup).unwrap();
        assert!(
            !bytes
                .windows(payload.len())
                .any(|w| w == payload.as_slice()),
            "{name}: the backup file holds the held payload"
        );
    }

    // Exactly one ledger row past the fixture's head: the migration from 2 to 3.
    let (seq, operation_type, committed_at_ms, ledger_payload) = last_ledger_row(&data);
    assert_eq!(seq, V2_HEAD + 1, "{name}");
    assert_eq!(operation_type, "schema.migrated", "{name}");
    assert!(committed_at_ms >= V2_LAST_COMMIT_MS, "{name}");
    assert_eq!(
        ledger_payload["mutations"],
        serde_json::json!([{ "from": 2, "op": "schema_migrated", "to": 3 }]),
        "{name}"
    );

    // Every row of every version 2 table is the fixture's, but the migration row and the `meta`
    // values a migration changes; the tables of migration 3 exist and are empty.
    let after = raw(&data);
    assert_eq!(query_i64(&after, "PRAGMA user_version"), 3, "{name}");
    assert_eq!(
        meta_value(&after, "schema_version"),
        "3",
        "{name}: meta.schema_version"
    );
    for (table, old_rows) in &fixture {
        let new_rows = rows(&after, table);
        match table.as_str() {
            "meta" => assert_eq!(meta_kept(&new_rows), meta_kept(old_rows), "{name}: meta"),
            "ledger" => {
                assert_eq!(new_rows.len(), old_rows.len() + 1, "{name}: ledger");
                assert_eq!(&new_rows[..old_rows.len()], &old_rows[..], "{name}: ledger");
            }
            _ => assert_eq!(&new_rows, old_rows, "{name}: {table}"),
        }
    }
    for table in PROJECTION_OF_V3 {
        assert!(table_exists(&after, table), "{name}: {table}");
        assert_eq!(
            query_i64(&after, &format!("SELECT count(*) FROM {table}")),
            0,
            "{name}: {table}"
        );
    }
    assert_eq!(
        tables(&after).len(),
        fixture.len() + PROJECTION_OF_V3.len(),
        "{name}"
    );
    drop(after);

    // The writes of version 3 after the migration row; the replay takes them across it.
    let mut store = open(&data, LATER + 1_000);
    connect_google(&mut store, LATER + 1_000);
    assert_eq!(verify(&store), V2_HEAD + 4, "{name}");
    assert_eq!(
        store
            .read(|r| r.provider_calendars(&id("account-google-1")))
            .unwrap()
            .len(),
        2,
        "{name}"
    );
    store.close().unwrap();
    let store = open(&data, LATER + 2_000);
    assert_eq!(verify(&store), V2_HEAD + 4, "{name}");
    store.close().unwrap();
}

/// One value of `meta`.
fn meta_value(connection: &rusqlite::Connection, key: &str) -> String {
    connection
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .unwrap()
}

/// The rehearsal of migration 3 on each frozen version 2 store written by main (ruling R7-18 a):
/// the text dump on every platform, and the SQLCipher file on macOS.
#[test]
fn a_version_2_store_migrates_and_replays() {
    rehearse_v2("store-v2-62173af.sql");
    #[cfg(target_os = "macos")]
    rehearse_v2("store-v2-62173af.macos.db");
}

/// s08 (3.6) on a store that holds a Google account: a store made by this build, with the writes
/// of a new Google account, migrates to the test-only version 4. Its backup is of version 3, opens
/// with the same key and verifies its chain and its replay, which rebuilds both tables of version 3
/// from the ledger. The migrated store verifies too, and both tables keep their rows.
#[test]
fn a_store_with_a_google_account_migrates_with_a_backup_that_replays_it() {
    let dir = TempDir::new("s08-google");
    let data = dir.data_dir();
    let mut store = new_store(&data);
    connect_google(&mut store, T0 + 1_000);
    let head = verify(&store);
    let store_id = store.store_id().to_owned();
    store.close().unwrap();
    let held = |connection: &rusqlite::Connection| -> Vec<i64> {
        PROJECTION_OF_V3
            .iter()
            .map(|table| query_i64(connection, &format!("SELECT count(*) FROM {table}")))
            .collect()
    };
    let before = held(&raw(&data));
    assert_eq!(before, vec![1, 2]);

    let store = open_v4(&data, T0 + 100_000);
    assert_eq!(store.read(|r| r.meta()).unwrap().schema_version, 4);
    assert_eq!(verify(&store), head + 1);
    store.close().unwrap();
    assert_eq!(held(&raw(&data)), before);

    // The backup, as a store of its own at version 3, with the same key.
    let backup = only_backup(&data);
    let copy = TempDir::new("s08-google-copy");
    let copy_data = copy.data_dir();
    make_data_dir(&copy_data);
    std::fs::copy(&backup, copy_data.join(DATABASE_FILE)).unwrap();
    let store = open(&copy_data, T0 + 200_000);
    assert_eq!(store.store_id(), store_id);
    assert_eq!(store.read(|r| r.meta()).unwrap().schema_version, 3);
    assert_eq!(verify(&store), head);
    assert_eq!(
        store
            .read(|r| r.provider_calendars(&id("account-google-1")))
            .unwrap()
            .len(),
        2
    );
    store.close().unwrap();
    assert_eq!(held(&raw(&copy_data)), before);
}

/// The normalized form of one schema statement: SQL comments removed, whitespace collapsed, no
/// space next to a parenthesis or a comma. The fixture was written with the same rule.
fn normalize(sql: &str) -> String {
    let without_comments: Vec<&str> = sql
        .split('\n')
        .map(|line| line.find("--").map_or(line, |i| &line[..i]))
        .collect();
    let collapsed = without_comments
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let chars: Vec<char> = collapsed.chars().collect();
    let tight = |c: char| matches!(c, '(' | ')' | ',');
    chars
        .iter()
        .enumerate()
        .filter(|&(i, &c)| !(c == ' ' && (tight(chars[i - 1]) || tight(chars[i + 1]))))
        .map(|(_, &c)| c)
        .collect()
}

/// The normalized `sqlite_schema` of `connection`, in the fixture's format.
fn schema_dump(connection: &rusqlite::Connection) -> String {
    let mut statement = connection
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")
        .unwrap();
    let rows = statement
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .unwrap();
    let mut out = String::new();
    for row in rows {
        let (kind, name, table, sql) = row.unwrap();
        out.push_str(&format!("-- {kind} {name} on {table}\n"));
        if let Some(sql) = sql {
            out.push_str(&normalize(&sql));
            out.push_str(";\n");
        }
    }
    out
}

/// The schema of version 1 without its header (everything up to the first blank line).
fn frozen_schema_v1() -> String {
    schema_of(include_str!("fixtures/schema-v1.sql"))
}

/// The schema of version 2 without its header.
fn frozen_schema_v2() -> String {
    schema_of(include_str!("fixtures/schema-v2.sql"))
}

/// The schema of version 3 without its header.
fn frozen_schema_v3() -> String {
    schema_of(include_str!("fixtures/schema-v3.sql"))
}

/// The schema part of the fixture's text, with line ends made LF: a checkout may turn them into
/// CRLF (Windows, `core.autocrlf`).
fn schema_of(fixture: &str) -> String {
    let fixture = fixture.replace("\r\n", "\n");
    fixture.split_once("\n\n").unwrap().1.to_owned()
}

#[test]
fn the_frozen_schema_reads_the_same_from_a_crlf_checkout() {
    let fixture = include_str!("fixtures/schema-v1.sql");
    assert_eq!(
        schema_of(&fixture.replace('\n', "\r\n")),
        frozen_schema_v1()
    );
    let fixture = include_str!("fixtures/schema-v2.sql");
    assert_eq!(
        schema_of(&fixture.replace('\n', "\r\n")),
        frozen_schema_v2()
    );
    let fixture = include_str!("fixtures/schema-v3.sql");
    assert_eq!(
        schema_of(&fixture.replace('\n', "\r\n")),
        frozen_schema_v3()
    );
}

/// s09 (3.5, 3.6; phase 2 design A.8.2): released migration SQL is frozen. Migration 1 alone on an
/// empty database has exactly the schema of `tests/fixtures/schema-v1.sql`; migrations 1 and 2 on
/// an empty database have exactly the schema of `tests/fixtures/schema-v2.sql`; migrations 1 to 3
/// on an empty database, and a store created by `Store::open`, have exactly the schema of
/// `tests/fixtures/schema-v3.sql`.
#[test]
fn migration_1_matches_the_frozen_schema() {
    assert_eq!(MIGRATIONS[0].to, 1);
    fabric_storage::start_up_sqlite().expect("SQLite starts up");
    let empty = rusqlite::Connection::open_in_memory().unwrap();
    empty.execute_batch(MIGRATIONS[0].sql).unwrap();
    assert_eq!(schema_dump(&empty), frozen_schema_v1(), "migration 1 SQL");

    assert_eq!(MIGRATIONS[1].to, 2);
    empty.execute_batch(MIGRATIONS[1].sql).unwrap();
    assert_eq!(
        schema_dump(&empty),
        frozen_schema_v2(),
        "migrations 1 and 2 SQL"
    );

    assert_eq!(MIGRATIONS[2].to, 3);
    empty.execute_batch(MIGRATIONS[2].sql).unwrap();
    assert_eq!(
        schema_dump(&empty),
        frozen_schema_v3(),
        "migrations 1 to 3 SQL"
    );

    let dir = TempDir::new("s09");
    let data = dir.data_dir();
    open(&data, T0).close().unwrap();
    assert_eq!(
        schema_dump(&raw(&data)),
        frozen_schema_v3(),
        "a created store"
    );
}
