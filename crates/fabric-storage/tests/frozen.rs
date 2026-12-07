//! The frozen version 1 stores (phase 2 design A.8.1): each fixture, written by main at its
//! commit, loads with the test key and opens as a store of version 1 whose chain and replay
//! verify. `tests/fixtures/README.md` says how each was made.

mod common;

#[cfg(target_os = "macos")]
use common::database_bytes;
use common::{T0, TempDir, open_frozen, verify};
use fabric_storage::{KeyKind, MIGRATIONS, Store};

/// A time after every commit of the fixtures.
const LATER: i64 = T0 + 10 * 86_400_000;

/// Opens the fixture `name` in a new data directory with migration 1 alone, so it stays at version
/// 1, and checks it; returns its ledger head.
fn opens_and_replays(dir: &TempDir, name: &str) -> (Store, u64) {
    let store = open_frozen(&dir.data_dir(), name, LATER, &MIGRATIONS[..1]);
    let meta = store.read(|r| r.meta()).unwrap();
    assert_eq!(meta.schema_version, 1, "{name}");
    assert_eq!(meta.key_kind, KeyKind::Test, "{name}");
    let head = verify(&store);
    assert_eq!(head, meta.ledger_head_seq, "{name}");
    (store, head)
}

#[test]
fn the_frozen_store_of_2d41210_opens_and_replays() {
    let dir = TempDir::new("frozen-2d41210");
    let (store, head) = opens_and_replays(&dir, "store-v1-2d41210.sql");
    assert_eq!(head, 129);
    store.close().unwrap();
}

#[test]
fn the_frozen_store_of_20eb2d8_opens_and_replays() {
    let dir = TempDir::new("frozen-20eb2d8");
    let (store, head) = opens_and_replays(&dir, "store-v1-20eb2d8.sql");
    assert_eq!(head, 130);
    store.close().unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn the_encrypted_frozen_store_of_20eb2d8_opens_and_replays() {
    let dir = TempDir::new("frozen-20eb2d8-db");
    let (store, head) = opens_and_replays(&dir, "store-v1-20eb2d8.macos.db");
    assert_eq!(head, 130);
    store.close().unwrap();
    assert_ne!(&database_bytes(&dir.data_dir())[..16], b"SQLite format 3\0");
}
