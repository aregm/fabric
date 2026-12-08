//! The verified backup taken before a migration (design 3.6): keyed with the store's key, named
//! by schema version and ledger head, and opened and verified before the migration runs.

use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::key::StoreKey;
use crate::migrate::Migration;
use crate::read::ReadTx;
use crate::tx::{StoreFault, invariant, sql_fault};

/// The backup file name: `broker-v{n}-{store_id}-h{ledger_head_seq}-{at_ms}.db`.
pub(crate) fn file_name(version: u32, store_id: &str, head: u64, at_ms: i64) -> String {
    format!("broker-v{version}-{store_id}-h{head}-{at_ms}.db")
}

/// The files SQLite may leave beside a database file.
const BESIDE: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Writes the backup of a store at schema `version` as `<name>.partial`, deletes the held payloads
/// in it (version 2 and later), reopens it read-only with the same key and verifies its chain, its
/// replay, its head and its version, then renames it to `<name>` (phase 2 design A.7). Every file
/// a failed backup left is removed first. A failure removes the partial copy and the files beside
/// it, and leaves the store unchanged.
pub(crate) fn take(
    connection: &Connection,
    data_dir: &Path,
    key: &StoreKey,
    version: u32,
    at_ms: i64,
    migrations: &[Migration],
) -> Result<PathBuf, StoreFault> {
    let directory = data_dir.join(crate::BACKUP_DIR);
    remove_partial_copies(&directory)?;
    let checkpoint: i64 = connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(|e| sql_fault("checkpoint", &e))?;
    if checkpoint != 0 {
        return Err(StoreFault::Busy);
    }
    let meta = ReadTx::new(connection).meta()?;
    create_directory(&directory)?;
    let name = file_name(version, &meta.store_id, meta.ledger_head_seq, at_ms);
    let path = directory.join(&name);
    let partial = directory.join(format!("{name}.partial"));
    let result = write_and_verify(
        connection,
        &partial,
        key,
        version,
        meta.ledger_head_seq,
        migrations,
    )
    .and_then(|()| remove_beside(&partial))
    .and_then(|()| {
        std::fs::rename(&partial, &path).map_err(|e| StoreFault::Io {
            op: "name backup",
            kind: e.kind(),
        })
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
        let _ = remove_beside(&partial);
    }
    result.map(|()| path)
}

/// Removes every file in the backup directory whose name holds `.partial`: a copy a failed or
/// interrupted backup left, which may still hold payloads, and the files beside it.
fn remove_partial_copies(directory: &Path) -> Result<(), StoreFault> {
    let fault = |e: std::io::Error| StoreFault::Io {
        op: "remove partial backup",
        kind: e.kind(),
    };
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(fault(e)),
    };
    for entry in entries {
        let entry = entry.map_err(fault)?;
        let partial = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.contains(".partial"));
        if partial && entry.file_type().map_err(fault)?.is_file() {
            std::fs::remove_file(entry.path()).map_err(fault)?;
        }
    }
    Ok(())
}

/// Removes the `-wal`, `-shm` and `-journal` files beside `path`, if any.
fn remove_beside(path: &Path) -> Result<(), StoreFault> {
    for suffix in BESIDE {
        let mut beside = path.as_os_str().to_owned();
        beside.push(suffix);
        match std::fs::remove_file(PathBuf::from(beside)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(StoreFault::Io {
                    op: "remove backup journal",
                    kind: e.kind(),
                });
            }
        }
    }
    Ok(())
}

/// Creates the backup directory with mode 0700 when it is missing.
fn create_directory(directory: &Path) -> Result<(), StoreFault> {
    if directory.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(directory).map_err(|e| StoreFault::Io {
        op: "create backup directory",
        kind: e.kind(),
    })
}

fn write_and_verify(
    connection: &Connection,
    path: &Path,
    key: &StoreKey,
    version: u32,
    head: u64,
    migrations: &[Migration],
) -> Result<(), StoreFault> {
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| StoreFault::Io {
            op: "replace backup",
            kind: e.kind(),
        })?;
    }
    crate::store::create_private_file(path).map_err(|e| StoreFault::Io {
        op: "create backup",
        kind: e.kind(),
    })?;
    let target = path.to_str().ok_or(invariant("the backup path is UTF-8"))?;
    export(connection, target, key, version)?;
    verify(path, key, version, head, migrations)
}

/// Copies the store into `target`, keyed with the same key (macOS: `sqlcipher_export`).
#[cfg(target_os = "macos")]
fn export(
    connection: &Connection,
    target: &str,
    key: &StoreKey,
    version: u32,
) -> Result<(), StoreFault> {
    let literal = key.sql_literal();
    connection
        .execute(
            "ATTACH DATABASE ?1 AS backup KEY ?2",
            rusqlite::params![target, literal.as_str()],
        )
        .map_err(|e| sql_fault("attach backup", &e))?;
    drop(literal);
    let exported = connection
        .query_row("SELECT sqlcipher_export('backup')", [], |_| Ok(()))
        .map_err(|e| sql_fault("export backup", &e))
        .and_then(|()| {
            // sqlcipher_export copies tables, indexes and triggers, not the user version.
            connection
                .execute_batch(&format!("PRAGMA backup.user_version = {version}"))
                .map_err(|e| sql_fault("export backup", &e))
        })
        .and_then(|()| {
            // A copy of version 2 or later never holds a held result's content (A.7).
            if version < 2 {
                return Ok(());
            }
            connection
                .execute_batch(
                    "PRAGMA backup.secure_delete = ON; DELETE FROM backup.held_result_payloads;",
                )
                .map_err(|e| sql_fault("delete backup payloads", &e))
        });
    let detached = connection
        .execute_batch("DETACH DATABASE backup")
        .map_err(|e| sql_fault("detach backup", &e));
    exported.and(detached)
}

/// Copies the store into `target` (`VACUUM INTO`, which keeps the user version). A copy of
/// version 2 or later then loses its held payloads, through a connection of its own that does not
/// turn on WAL (A.7).
#[cfg(not(target_os = "macos"))]
fn export(
    connection: &Connection,
    target: &str,
    key: &StoreKey,
    version: u32,
) -> Result<(), StoreFault> {
    connection
        .execute("VACUUM INTO ?1", [target])
        .map_err(|e| sql_fault("export backup", &e))?;
    if version < 2 {
        return Ok(());
    }
    let copy = Connection::open_with_flags(
        target,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| sql_fault("open backup", &e))?;
    crate::store::key_connection(&copy, key)
        .map_err(|_| invariant("the backup opens with the store key"))?;
    copy.execute_batch("PRAGMA secure_delete = ON; DELETE FROM held_result_payloads;")
        .map_err(|e| sql_fault("delete backup payloads", &e))?;
    copy.close().map_err(|(_, e)| sql_fault("close backup", &e))
}

/// Opens the backup read-only with the key and checks it.
fn verify(
    path: &Path,
    key: &StoreKey,
    version: u32,
    head: u64,
    migrations: &[Migration],
) -> Result<(), StoreFault> {
    let backup = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| sql_fault("open backup", &e))?;
    crate::store::key_connection(&backup, key)
        .map_err(|_| invariant("the backup opens with the store key"))?;
    if crate::apply::user_version(&backup)? != version {
        return Err(invariant("the backup holds the schema it is named for"));
    }
    if crate::ledger::verify_chain(&backup)? != head {
        return Err(invariant(
            "the backup holds the ledger head it is named for",
        ));
    }
    crate::ledger::verify_replay(&backup, migrations)?;
    backup
        .close()
        .map_err(|(_, e)| sql_fault("close backup", &e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, T0, TempDir};

    /// Ruling S-7: a backup that fails its check leaves no partial copy and no file beside it.
    #[test]
    fn a_failed_backup_leaves_no_file() {
        let dir = TempDir::new();
        let store = testing::world(&dir);
        let key = StoreKey::from_bytes(crate::TEST_KEY);
        // With no migrations the check of the written copy fails: its ledger names a migration.
        // The copy is named for the store's own version, so its schema check passes however the
        // platform copies the user version.
        let taken = take(
            store.connection(),
            &dir.data(),
            &key,
            crate::SCHEMA_VERSION,
            T0,
            &[],
        );
        assert_eq!(
            taken,
            Err(StoreFault::Chain {
                seq: 1,
                what: "a migration this build does not have"
            })
        );
        let left: Vec<_> = std::fs::read_dir(dir.data().join(crate::BACKUP_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "{left:?}");
        store.close().unwrap();
    }

    /// Ruling S-7 and R-26 (review F17): `remove_beside` removes the `-wal`, `-shm` and
    /// `-journal` files beside a path, and only those; with none there it does nothing.
    #[test]
    fn remove_beside_removes_the_journal_files_beside_a_path() {
        let dir = TempDir::new();
        let path = dir.path().join("copy.db.partial");
        let names = [
            "copy.db.partial",
            "copy.db.partial-wal",
            "copy.db.partial-shm",
            "copy.db.partial-journal",
            "copy.db.partial-other",
            "copy.db-wal",
        ];
        for name in names {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        remove_beside(&path).unwrap();
        let mut left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["copy.db-wal", "copy.db.partial", "copy.db.partial-other"]
        );
        remove_beside(&path).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }
}
