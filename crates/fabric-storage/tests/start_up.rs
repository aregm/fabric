//! The store finishes SQLite's start-up before its first connection, so stores opened at once on
//! many threads all open. This file is its own test binary with one test, so the test's threads
//! make the process's first SQLite call.
//!
//! SQLite marks itself started before SQLCipher's own start-up has run; a thread whose first call
//! falls between the two could not key its connection. That gap is rare and depends on load, so
//! this test guards against the fault's return. It cannot reproduce the fault on demand.

mod common;

use std::sync::{Arc, Barrier};

use common::{T0, TempDir};
use fabric_storage::{OpenOptions, Store, TestKey};

/// More threads than the cores of a usual machine, so some wait while others start up. Each open
/// store holds about four file descriptors (the lock file, the store, its -wal and -shm), so 32
/// stays well under the soft limit of 256 that a process started from the macOS GUI inherits.
const THREADS: usize = 32;

/// Every thread waits at a barrier, then opens a new store in a directory of its own with the
/// test key as its first SQLite call. Every open succeeds. Each thread gives back its open's or
/// close's refusal as text, and every thread is joined before the test asserts, so no store is
/// still open when the directories are removed.
#[test]
fn stores_opened_at_once_on_many_threads_all_open() {
    let barrier = Arc::new(Barrier::new(THREADS));
    let dirs: Vec<TempDir> = (0..THREADS).map(|_| TempDir::new("start-up")).collect();
    let threads: Vec<_> = dirs
        .iter()
        .map(|dir| {
            let barrier = Arc::clone(&barrier);
            let data_dir = dir.data_dir();
            std::thread::spawn(move || -> Result<(), String> {
                barrier.wait();
                let store = Store::open(OpenOptions {
                    data_dir,
                    key: Box::new(TestKey),
                    now_ms: T0,
                })
                .map_err(|error| format!("open: {error}"))?;
                store.close().map_err(|fault| format!("close: {fault}"))
            })
        })
        .collect();
    let results: Vec<Result<(), String>> = threads
        .into_iter()
        .map(|thread| {
            thread
                .join()
                .unwrap_or_else(|_| Err("the thread panicked".to_owned()))
        })
        .collect();
    let refused: Vec<String> = results
        .into_iter()
        .enumerate()
        .filter_map(|(n, result)| result.err().map(|error| format!("thread {n}: {error}")))
        .collect();
    assert!(
        refused.is_empty(),
        "{} of {THREADS} stores were refused: {refused:?}",
        refused.len()
    );
}
