//! The frozen stores (phase 2 design A.8.1): each fixture, written by main at its commit, loads
//! with the test key and opens at its own store version, whose chain and replay verify.
//! `tests/fixtures/README.md` says how each was made.

mod common;

#[cfg(target_os = "macos")]
use common::database_bytes;
use common::{T0, TempDir, open_frozen, verify};
use fabric_storage::{KeyKind, MIGRATIONS, Store};

/// A time after every commit of the fixtures.
const LATER: i64 = T0 + 10 * 86_400_000;

/// Opens the fixture `name` in a new data directory with the first `version` migrations, so it
/// stays at that version, and checks it; returns its ledger head.
fn opens_and_replays(dir: &TempDir, name: &str, version: usize) -> (Store, u64) {
    let store = open_frozen(&dir.data_dir(), name, LATER, &MIGRATIONS[..version]);
    let meta = store.read(|r| r.meta()).unwrap();
    assert_eq!(
        meta.schema_version,
        u32::try_from(version).unwrap(),
        "{name}"
    );
    assert_eq!(meta.key_kind, KeyKind::Test, "{name}");
    let head = verify(&store);
    assert_eq!(head, meta.ledger_head_seq, "{name}");
    (store, head)
}

#[test]
fn the_frozen_store_of_2d41210_opens_and_replays() {
    let dir = TempDir::new("frozen-2d41210");
    let (store, head) = opens_and_replays(&dir, "store-v1-2d41210.sql", 1);
    assert_eq!(head, 129);
    store.close().unwrap();
}

#[test]
fn the_frozen_store_of_20eb2d8_opens_and_replays() {
    let dir = TempDir::new("frozen-20eb2d8");
    let (store, head) = opens_and_replays(&dir, "store-v1-20eb2d8.sql", 1);
    assert_eq!(head, 130);
    store.close().unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn the_encrypted_frozen_store_of_20eb2d8_opens_and_replays() {
    let dir = TempDir::new("frozen-20eb2d8-db");
    let (store, head) = opens_and_replays(&dir, "store-v1-20eb2d8.macos.db", 1);
    assert_eq!(head, 130);
    store.close().unwrap();
    assert_ne!(&database_bytes(&dir.data_dir())[..16], b"SQLite format 3\0");
}

#[test]
fn the_frozen_store_of_62173af_opens_and_replays() {
    let dir = TempDir::new("frozen-62173af");
    let (store, head) = opens_and_replays(&dir, "store-v2-62173af.sql", 2);
    assert_eq!(head, 353);
    store.close().unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn the_encrypted_frozen_store_of_62173af_opens_and_replays() {
    let dir = TempDir::new("frozen-62173af-db");
    let (store, head) = opens_and_replays(&dir, "store-v2-62173af.macos.db", 2);
    assert_eq!(head, 353);
    store.close().unwrap();
    assert_ne!(&database_bytes(&dir.data_dir())[..16], b"SQLite format 3\0");
}
