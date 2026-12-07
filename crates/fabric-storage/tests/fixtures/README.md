# Store fixtures

The files in this directory are frozen. A fixture is never regenerated and never edited after it
merges: a test that needs another store gets a new fixture under a new name. Migration tests compare
against these files because they were written by released code, not by the code under test (phase
2 design A.8.1 and AD12).

| File | What it is |
|---|---|
| `schema-v1.sql` | The normalized schema of store version 1 (migration 1), read by test s09. Its header says how it was made |
| `schema-v2.sql` | The normalized schema of store version 2 (migrations 1 and 2), read by test s09. It was written in step P3 by a copy, in Python, of the `normalize` and `schema_dump` of `tests/migration.rs`, which gives `schema-v1.sql` byte for byte. `migration_1_matches_the_frozen_schema` compares it with migrations 1 and 2 on an empty database and with a store made by `Store::open`; `the_frozen_schema_reads_the_same_from_a_crlf_checkout` reads it from a CRLF checkout. Its header says how it was made |
| `store-v1-2d41210.sql` | A frozen version 1 store written by main at `2d41210`, before step P0, as a text dump |
| `store-v1-20eb2d8.sql` | A frozen version 1 store written by main at `20eb2d8`, the base of the step P3 pull request and the last main commit at store version 1, as a text dump |
| `store-v1-20eb2d8.macos.db` | The same store as `store-v1-20eb2d8.sql`, as the SQLCipher file itself, keyed with `TEST_KEY` on macOS |
| `write_frozen_store-2d41210.rs.txt` | The generator that wrote `store-v1-2d41210.sql`, kept as a record. It is not compiled |
| `write_frozen_store-20eb2d8.rs.txt` | The generator that wrote `store-v1-20eb2d8.sql` and `store-v1-20eb2d8.macos.db`, kept as a record. It is not compiled |

`tests/common` loads a fixture (`open_frozen`): a `.sql` dump goes into a new database file keyed
with the test key (SQLCipher on macOS, plain SQLite elsewhere) in one transaction, and a `.macos.db`
file is copied as it is (`load_frozen`); then `Store::open_with_migrations` opens it with `TestKey`
and the migration list the test gives. `tests/frozen.rs` gives migration 1 alone
(`&MIGRATIONS[..1]`), so each fixture opens at store version 1 although `SCHEMA_VERSION` is 2, and
checks `verify_chain` and `verify_replay`; the `.macos.db` test runs on macOS only. The rehearsal
in `tests/migration.rs` loads a fixture and opens it with `Store::open`, which migrates it.

## The text dump

A `.sql` fixture holds, in this order: two comment lines; every statement of `sqlite_schema` in
rowid order, as SQLite stored it (comments inside a statement kept); every row of every table
(`meta`, `ledger`, `audit` and the 17 projection tables, in `sqlite_schema` order, which puts each
parent table before its children) as an `INSERT` with its column names, in rowid order; and
`PRAGMA user_version = 1`. Text is quoted with `''` for a quote, a store of version 1 holds no real
number and no blob, and NULL is `NULL`.

## How each was made

Each generator is one test file, `write_frozen_store.rs`, with one ignored test of the same name. It
is self-contained: its own fixed script of writes, not the replay model of `tests/replay.rs`, which
gains version 2 writes in the step P3 pull request (rulings F-2). It uses the public API of
`fabric-storage` at its commit and `tests/common`, and builds contract values from JSON. The two
copies differ only where the code of the two commits differs: the copy for `2d41210` writes no
undecided cause (step P0 added it) and no answered `pause_agent`, and makes no `.macos.db`.

Both were run on 2026-11-30, on macOS (Apple silicon), each in a scratch worktree detached at its
commit, with nothing committed there:

1. Copy `write_frozen_store-<commit>.rs.txt` to `crates/fabric-storage/tests/write_frozen_store.rs`.
2. From the root of the worktree, run

   ```sh
   FABRIC_FROZEN_STORE_DIR=<output directory> sh scripts/run.sh cargo test -p fabric-storage \
     --locked --test write_frozen_store -- --ignored --exact write_frozen_store --nocapture
   ```

3. Copy `store-v1-<commit>.sql` (and at `20eb2d8` `store-v1-20eb2d8.macos.db`) from the output
   directory here.

There is no seed: the script makes no random choice. The store id and the ledger's operation ids are
random, so a second run would write other ids and other hashes. That is one more reason a fixture is
never regenerated.

The generator checks, before it writes anything:

- the ledger holds each of the 30 mutation kinds of version 1 (the creation row holds
  `store_created` and `schema_migrated`), and no other;
- the ledger holds every `SessionEndReason` (5), every `VoidReason` (5), every authorization state
  (`issued`, `consumed`, `voided`), and exactly the grant end reasons main's core writes (8:
  `consumed`, `revoked_by_owner`, `account_disconnected`, `authority_reduced`,
  `session_disconnected`, `session_idle_timeout`, `app_quit`, `broker_restart`);
- the ledger's request states are exactly the 18 states of contract version 2 that main's core
  reaches, named in the generator: `received`, `validating`, `proving_classification`, `allowed`,
  `pending_approval`, `blocked`, `undecided`, `approved`, `denied`, `expired`, `stale`,
  `proving_fresh_permit`, `queued`, `dispatching`, `applied`, `retry_wait`, `outcome_unknown`,
  `terminal_failure`;
- no request is in `needs_owner_resolution` or `completed`, at least one is in `applied` and one in
  `outcome_unknown`, and every effect has a tool that changes a calendar;
- every projection table has a row;
- at `20eb2d8`, the answered `pause_agent` below is in `commands`, and its answer decodes with the
  contract's reader of stored answers.

It also checks `verify_chain` and `verify_replay`, that the store is at version 1, and that no
`-wal` file is left after `Store::close`.

## What a frozen store holds

The script writes what main's core writes, grouped into commits as the core groups them, over three
runs:

- Run 1: three agents (`agent-claude-code`, `agent-claude-desktop`, `agent-codex-desktop`), two
  accounts, preferences, a recipient set at two revisions, two profile saves, two sessions. Requests
  that end `applied` (on an `until_revoked` grant), `terminal_failure` after a transient failure and
  a retry, `terminal_failure` for invalid arguments, `blocked`, `undecided`, `denied` and `expired`.
  The run then stops without `broker.quit`, as a crash, with one request `queued` on a session grant
  and one `dispatching`.
- Run 2: the recovery commit (sessions end `broker_restart` with their session grants, the issued
  authorization is voided `broker_restart`, `queued` goes back to a fresh proof, `dispatching`
  becomes `outcome_unknown`). Session grants that end `session_disconnected` (a session replaced),
  `session_idle_timeout` and `app_quit`. A grant that names the recipient set ends
  `authority_reduced` when the set is deleted; a grant on the second account ends
  `account_disconnected` when it is disconnected. One request is voided `expired`, `fence_changed`
  (after the owner revokes a grant, `revoked_by_owner`), `agent_paused` (with a pause and a resume of
  its agent) and `grant_invalid`, and then goes `stale` with its one-request grant `consumed`. One
  audit row (`command_reused`), then `broker.quit`.
- Run 3: a clean start. At `20eb2d8` only, the answered `pause_agent` below.

At `20eb2d8` the two moves to `undecided` carry their causes (`check_not_decided` and
`deadline_passed`); at `2d41210` they carry none, as main wrote them before step P0.

### The answered pause_agent (20eb2d8 only)

The core test of A.8.2 (s18 in the phase 2 design, c40 in the W04 design, TEST-17;
`crates/fabric-broker-core/tests/migrated.rs`) repeats this command on the migrated store and
expects the stored answer with the members of contract version 3 added.

| | |
|---|---|
| command id | `command-frozen-pause-agent` |
| method | `pause_agent` |
| params | `{"paused":true,"target":{"agent_id":"agent-codex-desktop","expected_revision":1,"kind":"agent"}}` |
| digest | `sha256:0e67e27950c88cc4913c50701debde3be98a0286c1df37a868665af91ba830ef` |
| ledger row | seq 130, `owner.pause_agent`, idempotency `owner_command`/`command-frozen-pause-agent` |

The stored answer, the agent in the form of contract version 2:

```json
{"id":"command-frozen-pause-agent","method":"pause_agent","protocol":"fabric-desktop/1","result":{"agents":[{"agent_id":"agent-codex-desktop","destination":{"kind":"cloud","processor":"OpenAI"},"last_tool_call_at":null,"paused":true,"registered_name":"Codex Desktop","revision":2,"session":null}],"commit_sequence":1}}
```

### Row counts

| Table | `store-v1-2d41210.sql` | `store-v1-20eb2d8.sql` and `.macos.db` |
|---|---|---|
| meta | 6 | 7 (`notice_sequence`) |
| runs | 3 | 3 |
| counters | 2 | 2 |
| ledger | 129 | 130 |
| audit | 1 | 1 |
| profile_versions | 2 | 2 |
| profile_state | 1 | 1 |
| preferences | 1 | 1 |
| recipient_sets | 1 | 1 |
| recipient_set_versions | 2 | 2 |
| accounts | 2 | 2 |
| agents | 3 | 3 |
| sessions | 5 | 5 |
| requests | 15 | 15 |
| grants | 8 | 8 |
| proof_reports | 27 | 27 |
| authorizations | 14 | 14 |
| effects | 10 | 10 |
| attempts | 9 | 9 |
| commands | 19 | 20 |

## What a frozen store leaves out, and why

- The request states `cancelled`, `reconciling`, `reconciled`, `absence_confirmed` and
  `needs_owner_resolution`: main's core does not move a request there (A.8.1). The states of
  contract version 3 (`resolved_as_applied`, `resolved_as_absent`, `completed`) are not states of
  contract version 2.
- The grant end reasons `agent_removed` and, at `20eb2d8`, `result_expired`: main's core writes
  neither (rulings F-3); `result_expired` does not exist at `2d41210`.
- Any row of store version 2: these stores are written by code that knows no migration 2.
- Answers of the other owner commands: each is a short placeholder of the form
  `{"id":…,"method":…,"protocol":"fabric-desktop/1","result":{}}` with the digest of its command id,
  not a full answer. The store does not read an answer, and no test repeats those commands. Only
  the answered `pause_agent` above is a real stored answer.
- Owner notices: only the `pause_agent` above takes one, for its commit sequence, so
  `notice_sequence` is 1 at `20eb2d8` and absent at `2d41210`. Notices are not stored.
- Refusals (`owner.refused`) and the tools other than `fabric_calendar_propose_create`: every
  request and every effect is a create. Event revisions in fences are always null, as in main,
  which observes no event.
- The ids (`request-N`, `grant-N`, `authorization-N`, `effect-N`, `fabricevtNNNN`), the times,
  the due times and the proof reports are the script's own, in the forms the core uses. They are
  not copies of a run of the core.

## Checksums (SHA-256)

The text files are checked out with LF line endings (`.gitattributes`), and the values below are
those of the LF form, as the files were written.

| File | SHA-256 |
|---|---|
| `store-v1-2d41210.sql` | `4144473b8074a7cbf7f4791b2ba8154ff112b6acc57ed3015639dcb9646fd828` |
| `store-v1-20eb2d8.sql` | `3ed85650527b071e42c96529d011cdb85420d1039ea2ad1d9e8500644cbaa564` |
| `store-v1-20eb2d8.macos.db` | `a1cff27f2046c36114ed9bf6defd278dfc212e8325b0402f462152ce9a407aee` |
| `write_frozen_store-2d41210.rs.txt` | `dda31190410b0b1c44de9d2c33b0d4187455df0c566b1ad5399694d76d8d4d01` |
| `write_frozen_store-20eb2d8.rs.txt` | `556642ada66bb13a12b05865da984426dd6c39529dfaf44e0f188e2360970ad8` |
