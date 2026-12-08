//! s16: a fitness test over the store's source (design 3.5, D3, 9.2): only `apply` writes the
//! projection tables. `WriteTx::apply` is the only projection write, so replay can rebuild
//! the projection from the ledger.
//!
//! The scan reads every `.rs` file under `crates/fabric-storage/src`, drops whole-line `//`
//! comments, splits the text into lowercase identifier tokens and looks for SQL that writes a
//! table: `INSERT [OR x] INTO t`, `REPLACE INTO t`, `UPDATE [OR x] t`, `DELETE FROM t`
//! (with an optional `main.`, `temp.` or `backup.` prefix). SQL built from a table name held in a
//! variable is not seen; the review covers that.
//!
//! A second scan (phase 2 design A.4.4, ruling R-26) finds the writes of the two tables kept
//! outside the ledger, as (verb, table), in each file's code outside its test module, and
//! compares them with the exact list of A.4.4: the two inserts in `tx.rs` (the two store calls),
//! the delete of `held_result_payloads` in `apply.rs` (the purge) and the one in `backup.rs` (the
//! backup copy), and nothing anywhere else.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The projection tables of section 3.5 and of migrations 2 and 3 (phase 2 design A.8.3): every
/// table except `meta`, `ledger`, `audit`, `held_result_payloads` and `observation_evidence`.
const PROJECTION_TABLES: [&str; 26] = [
    "runs",
    "counters",
    "profile_versions",
    "profile_state",
    "preferences",
    "recipient_sets",
    "recipient_set_versions",
    "accounts",
    "agents",
    "sessions",
    "requests",
    "grants",
    "proof_reports",
    "authorizations",
    "effects",
    "attempts",
    "commands",
    "enrollments",
    "enrollment_grants",
    "held_results",
    "releases",
    "read_attempts",
    "system_proofs",
    "observations",
    "provider_accounts",
    "provider_calendars",
];

/// The tables kept outside the ledger (phase 2 design A.7).
const OUTSIDE_LEDGER: [&str; 2] = ["held_result_payloads", "observation_evidence"];

/// The writes of the tables of `OUTSIDE_LEDGER` that A.4.4 allows, as (file, verb, table); A.7
/// deletes no evidence row.
const OUTSIDE_LEDGER_WRITES: [(&str, &str, &str); 4] = [
    ("apply.rs", "delete", "held_result_payloads"),
    ("backup.rs", "delete", "held_result_payloads"),
    ("tx.rs", "insert", "held_result_payloads"),
    ("tx.rs", "insert", "observation_evidence"),
];

/// Source files compiled only for tests (`#[cfg(test)] mod testing;` in `lib.rs`), which the
/// second scan treats as a test module.
const TEST_ONLY_FILES: [&str; 1] = ["testing.rs"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Lowercase identifier tokens of `source`, without whole-line `//` comments.
fn tokens(source: &str) -> Vec<String> {
    let code: Vec<&str> = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect();
    code.join("\n")
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The projection tables `source` writes with literal SQL.
fn written_tables(source: &str) -> Vec<String> {
    written_of(source, &PROJECTION_TABLES)
}

/// The tables of `tables` that `source` writes with literal SQL.
fn written_of(source: &str, tables: &[&str]) -> Vec<String> {
    writes_of(source, tables)
        .into_iter()
        .map(|(_, table)| table)
        .collect()
}

/// The writes of `tables` in `source` with literal SQL, as (verb, table) in source order; the verb
/// is `insert` (also `INSERT OR REPLACE`), `replace`, `update` or `delete`.
fn writes_of(source: &str, tables: &[&str]) -> Vec<(String, String)> {
    let tokens = tokens(source);
    let at = |i: usize| tokens.get(i).map_or("", String::as_str);
    let table_at = |i: usize| -> Option<String> {
        let name = match at(i) {
            "main" | "temp" | "backup" => at(i + 1),
            other => other,
        };
        tables.contains(&name).then(|| name.to_owned())
    };
    let mut written = Vec::new();
    for i in 0..tokens.len() {
        let verb = at(i);
        let target = match verb {
            "insert" => {
                let into = if at(i + 1) == "or" { i + 3 } else { i + 1 };
                (at(into) == "into").then(|| table_at(into + 1)).flatten()
            }
            // `INSERT OR REPLACE INTO` is counted at its `insert`.
            "replace" if at(i + 1) == "into" && (i == 0 || at(i - 1) != "or") => table_at(i + 2),
            "update" => {
                let table = if at(i + 1) == "or" { i + 3 } else { i + 1 };
                table_at(table)
            }
            "delete" if at(i + 1) == "from" => table_at(i + 2),
            _ => None,
        };
        written.extend(target.map(|table| (verb.to_owned(), table)));
    }
    written
}

/// `source` without its test modules: each runs from a line `#[cfg(test)]` followed by a line
/// `mod <name> {` to the next line `}` at column 0, which rustfmt gives the module's closing brace.
/// Code after a test module is kept, so production code placed below one is still scanned.
fn outside_test_module(source: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut kept = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let opens = lines[i] == "#[cfg(test)]"
            && lines
                .get(i + 1)
                .is_some_and(|next| next.starts_with("mod ") && next.ends_with('{'));
        if opens {
            i += 2;
            while i < lines.len() && lines[i] != "}" {
                i += 1;
            }
            assert!(
                i < lines.len(),
                "a test module ends with a brace at column 0"
            );
        } else {
            kept.push(lines[i]);
        }
        i += 1;
    }
    kept.join("\n")
}

/// Whether `path` is the `apply` module (`src/apply.rs` or a file under `src/apply/`).
fn is_apply(src: &Path, path: &Path) -> bool {
    let relative = path.strip_prefix(src).unwrap();
    relative == Path::new("apply.rs") || relative.starts_with("apply")
}

/// s16 (3.5, D3): no source file of the store other than `apply` writes a projection table;
/// `apply` does, which shows the scan finds what it looks for.
#[test]
fn only_apply_writes_projection_tables() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    assert!(!files.is_empty(), "no source files under {}", src.display());

    let mut offenders = Vec::new();
    let mut written_by_apply = Vec::new();
    for path in &files {
        let written = written_tables(&std::fs::read_to_string(path).unwrap());
        if is_apply(&src, path) {
            written_by_apply.extend(written);
        } else if !written.is_empty() {
            offenders.push(format!("{}: {written:?}", path.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "projection tables written outside apply:\n{}",
        offenders.join("\n")
    );
    assert!(
        !written_by_apply.is_empty(),
        "apply writes no projection table that the scan can see"
    );
}

/// s16, second scan (phase 2 design A.4.4, ruling R-26): the writes of the tables outside the
/// ledger, as (file, verb, table) outside each file's test module, are exactly
/// `OUTSIDE_LEDGER_WRITES`. A missing write and an extra one both fail.
#[test]
fn only_the_store_calls_the_purge_and_the_backup_write_the_tables_outside_the_ledger() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    assert!(!files.is_empty(), "no source files under {}", src.display());

    let mut found: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for path in &files {
        let relative = path
            .strip_prefix(&src)
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        if TEST_ONLY_FILES.contains(&relative.as_str()) {
            continue;
        }
        let source = outside_test_module(&std::fs::read_to_string(path).unwrap());
        let writes: BTreeSet<_> = writes_of(&source, &OUTSIDE_LEDGER).into_iter().collect();
        if !writes.is_empty() {
            found.insert(relative, writes);
        }
    }
    let mut allowed: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for (file, verb, table) in OUTSIDE_LEDGER_WRITES {
        allowed
            .entry(file.to_owned())
            .or_default()
            .insert((verb.to_owned(), table.to_owned()));
    }
    assert_eq!(found, allowed);
}

/// The scan itself: it sees the statement forms it promises and ignores comments and names
/// that only contain a table name.
#[test]
fn the_scan_finds_projection_writes_and_ignores_comments() {
    let source = r#"
        // UPDATE agents SET paused = 1
        const A: &str = "INSERT INTO agents (agent_id) VALUES (?1)";
        const B: &str = "insert or replace into main.grants(grant_id) values (?1)";
        const C: &str = "UPDATE requests SET state = ?1";
        const D: &str = "DELETE FROM sessions WHERE session_id = ?1";
        const E: &str = "REPLACE INTO commands VALUES (?1)";
        const F: &str = "INSERT INTO ledger (seq) VALUES (?1)";
        const G: &str = "DELETE FROM backup.held_results";
        const H: &str = "DELETE FROM backup.held_result_payloads";
        fn update_agents() {}
    "#;
    assert_eq!(
        written_tables(source),
        vec![
            "agents",
            "grants",
            "requests",
            "sessions",
            "commands",
            "held_results"
        ]
    );
    assert_eq!(
        written_of(source, &OUTSIDE_LEDGER),
        vec!["held_result_payloads"]
    );
    let outside = r#"
        const A: &str = "INSERT INTO held_result_payloads (held_result_id) VALUES (?1)";
        const B: &str = "insert or replace into observation_evidence values (?1)";
        const C: &str = "UPDATE observation_evidence SET content = ?1";
        const D: &str = "DELETE FROM main.observation_evidence";
        const E: &str = "REPLACE INTO held_result_payloads VALUES (?1)";
        #[cfg(test)]
        const F: &str = "DELETE FROM held_result_payloads";
#[cfg(test)]
mod tests {
    const G: &str = "UPDATE held_result_payloads SET content = ?1";
}
        const H: &str = "DELETE FROM observation_evidence WHERE evidence_id = ?1";
    "#;
    let pairs = |list: &[(&str, &str)]| -> Vec<(String, String)> {
        list.iter()
            .map(|&(verb, table)| (verb.to_owned(), table.to_owned()))
            .collect()
    };
    assert_eq!(
        writes_of(&outside_test_module(outside), &OUTSIDE_LEDGER),
        pairs(&[
            ("insert", "held_result_payloads"),
            ("insert", "observation_evidence"),
            ("update", "observation_evidence"),
            ("delete", "observation_evidence"),
            ("replace", "held_result_payloads"),
            ("delete", "held_result_payloads"),
            ("delete", "observation_evidence"),
        ])
    );
    let uncut = writes_of(outside, &OUTSIDE_LEDGER);
    assert_eq!(
        uncut[uncut.len() - 2],
        ("update".to_owned(), "held_result_payloads".to_owned())
    );
}
