# Store fixtures

The files in this directory are frozen. A fixture is never regenerated and never edited after it
merges: a test that needs another store gets a new fixture under a new name. Migration tests compare
against these files because they were written by released code, not by the code under test (phase
2 design A.8.1 and AD12).

| File | What it is |
|---|---|
| `schema-v1.sql` | The normalized schema of store version 1 (migration 1), read by test s09. Its header says how it was made |
| `schema-v2.sql` | The normalized schema of store version 2 (migrations 1 and 2), read by test s09. It was written in step P3 by a copy, in Python, of the `normalize` and `schema_dump` of `tests/migration.rs`, which gives `schema-v1.sql` byte for byte. `migration_1_matches_the_frozen_schema` compares it with migrations 1 and 2 on an empty database; `the_frozen_schema_reads_the_same_from_a_crlf_checkout` reads it from a CRLF checkout. Its header says how it was made |
| `schema-v3.sql` | The normalized schema of store version 3 (migrations 1, 2 and 3), read by test s09. It was written by a copy, in Python, of the `normalize` and `schema_dump` of `tests/migration.rs`, which gives `schema-v1.sql` and `schema-v2.sql` byte for byte. `migration_1_matches_the_frozen_schema` compares it with migrations 1 to 3 on an empty database and with a store made by `Store::open`; `the_frozen_schema_reads_the_same_from_a_crlf_checkout` reads it from a CRLF checkout. Its header says how it was made |
| `store-v1-2d41210.sql` | A frozen version 1 store written by main at `2d41210`, before step P0, as a text dump |
| `store-v1-20eb2d8.sql` | A frozen version 1 store written by main at `20eb2d8`, the base of the step P3 pull request and the last main commit at store version 1, as a text dump |
| `store-v1-20eb2d8.macos.db` | The same store as `store-v1-20eb2d8.sql`, as the SQLCipher file itself, keyed with `TEST_KEY` on macOS |
| `write_frozen_store-2d41210.rs.txt` | The generator that wrote `store-v1-2d41210.sql`, kept as a record. It is not compiled |
| `write_frozen_store-20eb2d8.rs.txt` | The generator that wrote `store-v1-20eb2d8.sql` and `store-v1-20eb2d8.macos.db`, kept as a record. It is not compiled |
| `store-v2-62173af.sql` | A frozen version 2 store written by main at `62173af`, the last main commit at store version 2, as a text dump. It starts from `store-v1-20eb2d8.sql` |
| `store-v2-62173af.macos.db` | The same store as `store-v2-62173af.sql`, as the SQLCipher file itself, keyed with `TEST_KEY` on macOS |
| `write_frozen_store-62173af.rs.txt` | The generator that wrote `store-v2-62173af.sql` and `store-v2-62173af.macos.db`, kept as a record. It is not compiled |

`tests/common` loads a fixture (`open_frozen`): a `.sql` dump goes into a new database file keyed
with the test key (SQLCipher on macOS, plain SQLite elsewhere) in one transaction, and a `.macos.db`
file is copied as it is (`load_frozen`); then `Store::open_with_migrations` opens it with `TestKey`
and the migration list the test gives. `tests/frozen.rs` gives the migrations up to the fixture's
own store version (`&MIGRATIONS[..1]` for a version 1 store, `&MIGRATIONS[..2]` for a version 2
store), so each fixture opens at the version it was written at, whatever `SCHEMA_VERSION` is, and
checks `verify_chain` and `verify_replay`; the `.macos.db` tests run on macOS only. The rehearsal
in `tests/migration.rs` loads a fixture and opens it with `Store::open`, which migrates it.

## The text dump

A `.sql` fixture holds, in this order: two comment lines; every statement of `sqlite_schema` in
rowid order, as SQLite stored it (comments inside a statement kept); every row of every table
(`meta`, `ledger`, `audit` and the 17 projection tables, in `sqlite_schema` order, which puts each
parent table before its children) as an `INSERT` with its column names, in rowid order; and
`PRAGMA user_version = 1`. Text is quoted with `''` for a quote, a store of version 1 holds no real
number and no blob, and NULL is `NULL`.

A version 2 dump has the same form, with three differences. It holds 29 tables: the 20 of version
1 and the 9 of migration 2 (7 projection tables, `held_result_payloads` and
`observation_evidence`), still in `sqlite_schema` order; `effects` keeps its place, and its
statement is the one SQLite stored after migration 2 added its five columns. A blob (the content of
a held payload or of evidence) is written as `X'<lowercase hex>'`; a real number is still refused.
The last line is `PRAGMA user_version = 2`.

## How each was made

Each generator is one test file, `write_frozen_store.rs`, with one ignored test of the same name. It
reads its output directory from `FABRIC_FROZEN_STORE_DIR`. The rest of this section and the two
sections after it are about the two version 1 stores; the section "The version 2 store of
`62173af`" is about the version 2 store.

The version 1 generator is self-contained: its own fixed script of writes, not the replay model of
`tests/replay.rs`, which gains version 2 writes in the step P3 pull request (rulings F-2). It uses
the public API of `fabric-storage` at its commit and `tests/common`, and builds contract values from
JSON. The two copies differ only where the code of the two commits differs: the copy for `2d41210`
writes no undecided cause (step P0 added it) and no answered `pause_agent`, and makes no
`.macos.db`.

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

## What a version 1 store holds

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

## What a version 1 store leaves out, and why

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

## The version 2 store of `62173af`

### How it was made

The generator has the shape of the version 1 generators. It is self-contained: its own fixed script
of writes, not `run_sequence` of `tests/replay.rs`, whose model gains version 3 writes later on the
branch that adds migration 3 (rulings R7-17, R7-21). It uses the public API of `fabric-storage` at
`62173af` and `tests/common`, builds contract values from JSON, and writes no table with SQL. Its
dump writer is the one of `20eb2d8`, with the header and the version changed.

It was run on 2026-12-08, on macOS (Apple silicon), in the worktree of the branch that adds
migration 3, before any commit of that branch, so the tree was main `62173af` plus the generator
file:

1. Put the generator at `crates/fabric-storage/tests/write_frozen_store.rs`.
2. From the root of the worktree, run

   ```sh
   FABRIC_FROZEN_STORE_DIR=<output directory> sh scripts/run.sh cargo test -p fabric-storage \
     --locked --test write_frozen_store -- --ignored --exact write_frozen_store --nocapture
   ```

3. Copy `store-v2-62173af.sql` and `store-v2-62173af.macos.db` from the output directory here, and
   move the generator here as `write_frozen_store-62173af.rs.txt`, so nothing compiles it.

The script starts from `store-v1-20eb2d8.sql`. It loads that dump through `tests/common` into a new
data directory and opens it with `Store::open` and the test key at `T0` plus two days
(2026-11-22T16:00:00Z), a day after the last commit of the dump. The build is at store version 2,
so the open migrates the store: ledger row 131 is `schema.migrated` from 1 to 2. Rows 132 to 353
are the script's. They are one second apart, except where a time of the core's sets the next
write later: a first reconcile read 10 seconds after an unknown outcome, a retry after its backoff
(2, 4 and 8 seconds), an order's watchdog 35 seconds after a read starts, and one jump of the clock
to the purge time of a held result, 24 hours after it was stored. The first is at
2026-11-22T16:00:01Z, the last at 2026-11-23T16:05:50Z (`T0` plus 259,550,000 ms), before the
open time of `tests/frozen.rs`. So the ledger crosses the row of migration 2 in its middle, as an
owner's store does. The store id and rows 1 to 130 are the dump's; the operation ids of the later
rows are random, so a second run would write other ids and other hashes.

The generator checks, before it writes anything:

- right after the open, the store is at version 2 and its ledger head is 131;
- row 131 is `schema.migrated` from 1 to 2, and the rows after it hold each of the eleven mutation
  kinds that came with store version 2: `enrollment_put`, `enrollment_grant_inserted`,
  `held_result_stored`, `held_result_purged`, `result_released`, `read_intent`, `read_finished`,
  `effect_event_recorded`, `system_proof_recorded`, `resolution_cause_recorded`,
  `observation_recorded`;
- each of the nine tables of migration 2 has a row, and each of the five columns migration 2 added
  to `effects` is set on at least one row;
- the enrollments are in exactly the states `pending`, `approved` and `removed`, and the enrollment
  grants end in exactly the ways `revoked_by_owner` and `agent_removed`;
- at least one held result keeps its payload row and at least one is purged, so a backup of this
  store has payloads to drop; at least one observation names evidence;
- each payload still held decodes as the contract's `ToolResult` of its kind with
  `serde_json::from_slice`, as the core's release reads it, is the canonical JSON of that result,
  is within the core's bound, and its row holds its digest and its length;
- each column that invariant I27 lists holds exactly the values it lists: held result kinds
  (`availability`, `events`), purge causes (`released`, `expired`, `account_disconnected`,
  `agent_removed`), release kinds (`calendars`, `availability`, `events`, `effect`), read outcomes
  (`held`, `stopped`, `stale`, `transient`, `rejected`, `no_answer_in_time`), system action kinds
  (`refresh`, `reconcile`, `list_calendars`), system prover kinds (`isabelle`, `synthetic`),
  observation purposes (`observe`, `reconcile`), observation outcomes (`found`, `cancelled`,
  `absent`), notifications (`sent`, `not_requested`, `unknown`) and resolution causes
  (`attempt_differs`, `created_found_differs`, `created_found_cancelled`, `found_changed`,
  `found_gone`, `reads_failed`, `account_disconnected`);
- the rows after 131 move requests to `completed`, `needs_owner_resolution`, `resolved_as_applied`,
  `resolved_as_absent`, `reconciling` and `reconciled`;
- one effect has its event recorded with no event (a V23 answer that named none), and one system
  proof is a `block` whose record holds its failing rule and the theory text of its check;
- the purge times hold as the core keeps them: a result purged `expired` is purged at or after its
  purge time, no result is purged for another cause after its purge time, and no result is
  unpurged past its purge time at the last commit.

It also checks `verify_chain` and `verify_replay`, that the store is at version 2 with the test key,
and that no `-wal` file is left after `Store::close`.

### What it holds

After row 131, the script writes, in this order:

- Run 4 starts. Run 3 of the dump is left as the dump left it, and run 4 does not end.
- Enrollments. `agent-enrolled-reader` is added, proves its key, and is approved with its agents
  row and its list grant. `agent-enrolled-helper` is added, proves its key and is approved.
  `agent-enrolled-pending` is added and proves its key, and stays pending, with no agents row.
- The reader lists the calendars on its list grant: a release of `calendars`, and its request
  `completed`.
- Changes of `agent-claude-code` on `acct-1`. A create is approved `until_revoked`, with a grant
  for creates and updates; Google applies it and confirms it (`not_requested`, `applied`, then
  `reconciled` in the same commit), and the agent asks for its result with
  `fabric_request_result`: a release of `effect`, with no grant. The other changes rely on that
  grant. A create that Google applies with content that differs (V23: `sent`, the attempt's
  evidence, `attempt_differs`), which the owner resolves `resolved_as_applied`; another whose
  answer names no event, which waits for the owner. Creates whose outcome is unknown, each moved to
  `reconciling` when its first read is due and read back under an Isabelle `reconcile` proof:
  found as approved (evidence, the event with `not_requested`, `applied` and `reconciled`); found
  with content that differs (evidence, `created_found_differs`); found cancelled
  (`created_found_cancelled`), which the owner resolves `resolved_as_absent`. An update of the first
  create's event, observed before its proof (an Isabelle `refresh` proof and an `observe`
  observation that found the event, with its facts and evidence), whose read back finds the event
  changed (`found_changed`). An update of the event of the create found as approved, whose read
  back finds it `absent` (`found_gone`). An update that asks Google to notify (`send_updates`
  `all`), found as approved (the event with `unknown`, `reconciled`). An update whose observation
  Isabelle refuses: a `refresh` proof that is a `block`, with its failing rule and the theory text
  of its check, and the request `undecided` (`observation_failed`) in the same commit. A create
  whose four read backs fail, each under its own proof, the first three followed by its next due
  time: `reads_failed`.
- A `list_calendars` proof of the synthetic prover, `undecided`, that serves no request.
- Reads, each approved for one request. An availability result and an events result of
  `agent-claude-code`, held and released to it (`availability`, `events`, purge `released`, the
  read's grant `consumed`). An events result of `agent-claude-desktop`, held. The clock then jumps
  to its purge time, and the timer purges it (`expired`, the grant `result_expired`); no other
  held result is unpurged then. An availability read of `agent-claude-desktop` whose attempts
  finish `transient`, `stopped` and `stale` (the owner revokes the list grant of
  `agent-enrolled-helper`, `revoked_by_owner`, while the third is in flight, so its authority no
  longer holds), each followed by `retry_wait` and a fresh proof, and then `held`; it is still held
  at the close, with its payload, its live grant and a purge time after the last commit. A read
  of `agent-claude-code` with no answer before its order's watchdog (`no_answer_in_time`), then
  rejected by Google (`terminal_failure`, the grant `consumed`). The reader connects, and a read of
  it is held.
- `acct-2` connected again (revision 3). A create on it reaches `reconciling` and a read on it is
  held. Then `owner.disconnect_google`, in the core's order: both one-request grants on the
  account end `account_disconnected`, the create moves to `needs_owner_resolution` with
  `account_disconnected`, the held result is purged `account_disconnected`, and the account is
  disconnected (revision 4).
- The owner removes the reader: its session ends `agent_removed`, its held result is purged
  `agent_removed`, its read grant and its list grant end `agent_removed`, and its enrollment is
  `removed`.

Every end of a grant raises `revocation_epoch` (17 at the end), as main's core does. Each result is
held, and each release made, under the epochs of the moment, as the store requires (AD8).

Each held payload is what main's core stores for a read (`shape` in
`crates/fabric-broker-core/src/service/reads.rs`): the contract's `ToolResult` of the read's kind
in canonical JSON, with the digest the core computes (`sha256:` over those bytes) and its length
in the `held_results` row. Its values are synthetic. An availability result holds one busy
interval of the read's calendar, an hour long, an hour after the start of the read's window. An
events result holds one timed event titled "Frozen test event" at the same time, with only its
time and title shown, the fields the read asks for. The generator decodes each payload when it is
stored, and the payload left at the close again before it writes any file. It uses
`serde_json::from_slice::<ToolResult>`, the call `source_result` in
`crates/fabric-broker-core/src/service/results.rs` makes before a release. So the core can release
the result still held (`held-218`, availability).

Main's core at `62173af` writes every mutation of version 2 but `EnrollmentPut`
(`grep -rhoE 'Mutation::[A-Za-z]+' crates/fabric-broker-core/src apps/fabric-broker/src | sort -u`):
the core has no command that adds an agent yet. So the enrollment rows, and the writes that add an
agent, prove its key, approve it and remove it, follow the store's own tests (`tests/gates.rs`,
`tests/migration.rs`), not a run of the core.

### What it leaves out, and why

The script is a fixed list of writes through the store, not a run of the core. Every write passed
the store's guards and its commit check. Where the rows differ from what main's core writes at
`62173af`, the list below says so.

- No value of the I27 lists, no enrollment state, no enrollment grant end and none of the six
  request states above is left out: the script reaches each from where it stands.
- The request states `cancelled` and `absence_confirmed`, as in version 1. The rows after 131 move
  no request to `blocked`, `denied`, `expired` or `stale`; the dump's rows do.
- Rows after 131 of `authorization_voided`, `run_ended`, the profile, preferences and recipient set
  mutations: version 1 kinds that the dump's rows already hold.
- The tools `fabric_calendar_propose_delete`, `fabric_calendar_propose_invitation` and
  `fabric_calendar_propose_response`, and `owner.refused`.
- Sessions: every request after row 131 but the reader's read carries no session, although main's
  core gives each call the session it came on. The script connects only the reader in run 4, after
  its list request. The dump already holds two requests with no session. Main's core gives a
  release to a call that waits on a live connection, so the four releases here answer calls the
  core could not have held.
- The start of a run: main's core writes its recovery in the commit that starts a run (`recover` in
  `crates/fabric-broker-core/src/service/recovery.rs`). There it moves every `applied` request to
  `reconciled` and gives every `outcome_unknown` request the time of its first read. Row 132 holds
  the start of run 4 alone. So the six requests the dump holds in `applied` are still `applied` at
  the close, and `request-36` of the dump is still `outcome_unknown` with no read due.
- Observations before a proof: main's core observes the event that a request names while the
  request is `validating`, and again before each fresh permit, when the account is connected, the
  calendar is selected and writable and Isabelle is ready (`service/system.rs`). The script
  observes one update once, after its move to `proving_classification`, and does not observe the
  other updates. The refused observation's proof is recorded with its request already in
  `proving_classification`; the core records it with the request in `validating`.
- Unknown outcomes: each change whose outcome is unknown finishes one second after its dispatch.
  Main's core reaches that outcome through an answer that does not fit, with a `provider_mismatch`
  audit row, through the order's watchdog 35 seconds after the dispatch, or through recovery.
- Due times and commits of a request: the move to `dispatching` carries no due time, where the
  core's is the watchdog's; the move to `reconciling` carries its own time as the due time, where
  the core moves with none and then sets the proof's deadline; the commit of a reconcile proof
  sets no watchdog time; and no `request.advance` commit comes before the proof of each failed
  read back. Request digests and causation ids are the script's.
- An owner command that connects an account: main's core has none at `62173af`, so the reconnect
  of `acct-2` is written under the operation type `broker.seed`.
- Audit rows: the core writes one (`provider_differs`) with each V23 answer; the script writes
  none, and the audit table keeps the dump's one row.
- Owner notices: none is taken, so `notice_sequence` stays 1.
- Answers of owner commands are placeholders, as in version 1.
- The outcome of each proof is the script's own choice, and no rule checker ran. So a card can be
  opened for a read that the active profile would allow, as for the availability reads here.
- Evidence is test text (`frozen-evidence <evidence id> of <request id>`), not the JSON the core
  writes. The result digest of a release of `calendars` or `effect` is the digest of a test text,
  the theory text of the refused proof is a test text, and an observation's facts are the
  script's. Held payloads are not test text (see "What it holds").
- The ids (`request-N`, `grant-N`, `held-N`, `evidence-N`, `system-proof-N` and the others, all
  numbered from 101 on, above every id of the dump), the times and the proof reports are the
  script's own. They are not copies of a run of the core.

### Row counts

| Table | `store-v2-62173af.sql` and `.macos.db` |
|---|---|
| meta | 7 |
| runs | 4 |
| counters | 2 |
| ledger | 353 |
| audit | 1 |
| profile_versions | 2 |
| profile_state | 1 |
| preferences | 1 |
| recipient_sets | 1 |
| recipient_set_versions | 2 |
| accounts | 2 |
| agents | 5 |
| sessions | 6 |
| requests | 38 |
| grants | 17 |
| proof_reports | 75 |
| authorizations | 36 |
| effects | 21 |
| attempts | 20 |
| commands | 39 |
| enrollments | 3 |
| enrollment_grants | 2 |
| held_results | 6 |
| held_result_payloads | 1 |
| releases | 4 |
| read_attempts | 11 |
| system_proofs | 13 |
| observations | 7 |
| observation_evidence | 7 |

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
| `store-v2-62173af.sql` | `49ccb43be5e92da108d166401289111349fb87215da305750c8a9a05eebb091e` |
| `store-v2-62173af.macos.db` | `2b1b35133ccb08a98b257a03af9460c3bc424b7e1d2477f700ee6920173afb28` |
| `write_frozen_store-62173af.rs.txt` | `5e9da0aa4cacf403ddd7193dc022f12d2b07fed354a220cf7707c3def65e26e0` |
