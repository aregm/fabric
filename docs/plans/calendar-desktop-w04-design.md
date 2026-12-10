# CD-W04 design: encrypted store, authority core, owner channel

**What this is.** The design of work package `CD-W04` of the Calendar Desktop plan, as built: the encrypted
store (`crates/fabric-storage`), the authority core (`crates/fabric-broker-core`), the broker executable
(`apps/fabric-broker`) and the shell changes that run them. It describes the code as it is, not a plan for it.

**How code comments cite it.** A number in a code comment of those three crates, such as `(5.7)`, `section 3.4`
or `(D17)`, names a section or a decision of this document. Test ids such as `c18`, `s08` or `p04` name the tests
of section 9. `L1` to `L7` are the package decisions of section 0.2, `CCR-n` the contract change requests of
section 6.2, `Rn` the risks of section 11.1 (two-digit ids such as `R08` are the plan's requirements, see 7.3),
`Qn` the owner's questions of section 11.2, and `W1`, `W2` the readings of section 11.3.

**Who decides.** Every decision marked open is the owner's: section 11.2 lists them with the default the code
implements today. The Calendar Desktop plan and the contract (`contracts/desktop/v1`) win wherever they differ
from this document. Section 4 is proposed to the owner as ADR-115 (Proposed).

Date 2026-11-16. Status: as built, describing the worktree of `CD-W04` before merge; updated 2026-11-17 by the broker
part of contract schema version 2 (branch `claude/cd-broker-prover-reasons`): the stored cause of a move to
`undecided` (3.6, 4, 5.7), the prover's status (10.3) and the synthetic classifier's health (5.10), with the tests
s18 to s23 and c32 to c36; updated 2026-11-17 by the duration rule of contract schema version 2 (branch
`claude/cd-broker-duration-rule`): the duration a card proposes and the refusal of a longer one (D40, D22, D20, 5.7,
6.1), the approval the details carry (6.1), the session's idle boundary (5.5), with the tests c37 to c39, p09 and p10
and the changed process tests p04, p06 and p07 (9.4); updated 2026-11-30 by step P3 of phase 2, store migration 2
(branch `claude/cd-p3-store-migration-2`): store schema version 2, whose tables, mutations and guards section A of
`docs/plans/calendar-desktop-phase2-design.md` describes; the other writers of D3, 3.4 step 10 (the invariants by
version), 3.5, 3.6 (the backup without held payloads, and the rules R1 to R11 of ADR-115's amendment), the operation
types of section 4, 5.3 step 3 (a repeated `pause_agent`), the list of 10.2 and the risk R22 (11.1), with the tests
s24 to s37 and the changed tests of s08, s09, s16, s27, s28 and s30 (9.1, 9.2) and c40 (9.3).

Abbreviations (paths relative to the repository root):

| Short | Means |
|---|---|
| PLAN | `docs/plans/calendar-desktop-plan.md` |
| RM | `docs/roadmap.md` |
| ADR107, ADR108 | `docs/adr/ADR-107-operation-log-and-sync-evolution.md`, `docs/adr/ADR-108-agent-and-mcp-permission-model.md` |
| ADR-115 | `docs/adr/ADR-115-broker-ledger-envelope.md` (Proposed; section 4 of this document) |
| CR | `contracts/desktop/v1/README.md` (the contract; "README section n" in code comments) |
| CC | `crates/fabric-desktop-contracts/src/` |
| BR | `apps/fabric-broker/` |
| HOST, RELAY | `apps/fabric-desktop/src-tauri/src/`, `apps/fabric-desktop/relay/src/` |
| W03 | work package CD-W03 (the broker's rule theory and `BrokerGate`, pull request 22, not merged) |
| SPIKE | the SQLCipher storage spike run before this package; not in the repository, summarized in appendix A.1 |
| THEORY | a reading of W03's theory interface made for this package; not in the repository, summarized in appendix A.2 |
| DEF-n | the demo's recorded defects (RM, `RD-11`); DEF-1, DEF-2, DEF-4 and DEF-7 are broker acceptance rows of 7.3 |

---------------------------------------------------------------------------------------------------------------------

## 0. Decisions

### 0.1 Design decisions

| # | Topic | Chosen | Why |
|---|---|---|---|
| D1 | Crate layout | Directories and packages `crates/fabric-storage`, `crates/fabric-broker-core`; `apps/fabric-broker` composes. This deviates from PLAN 13's proposed `crates/fabric-broker` (L2) | PLAN 13 puts the Google adapter in its own crate; ports inside the executable's lib would force a dependency cycle. The package name `fabric-broker` is taken by the executable. |
| D2 | Schema shape | Relational STRICT tables; contract objects as canonical JSON columns beside key columns | Database constraints carry authority invariants (one live session, one live authorization per request, `expires = issued + 60000`, attempt and authorization unique). |
| D3 | Write path | Typed `Mutation` applied only through `WriteTx::apply`; one ledger row per transaction that applied a mutation; `verify_replay` rebuilds the projection. The other writers: a migration's SQL (3.6), and, since store version 2, `WriteTx::put_held_payload` and `WriteTx::put_evidence`, which write only the two non-projection tables of ADR-115 D1, and `backup::take`, which deletes held payloads in the backup copy. | ADR107 D1 "no other write path" becomes structural; replay is checkable (PLAN 11 para 8). |
| D4 | Tables for CD-W05/W06 data | None now; they come by their migrations | No speculative schema; W04 owns and rehearses the migration runner. |
| D5 | Notice durability | Sequence counter durable in `meta`; bodies in a 256-entry in-memory ring whose base is `meta.notice_sequence` at run start; no `notices` table | Gap-free durable sequences; `snapshot_required` for history not kept; a cursor equal to the run's base is accepted. |
| D6 | Subscriber bound | Synchronous stdout writes; one step producing more than 256 notices sends one `snapshot_required` change and ends the subscription | No memory growth (PLAN 9.1), no writer thread. |
| D7 | Write failure mid-run | Answer the frame in hand (`store_unavailable` owner, `internal` agent), one stderr line, exit 75. The jobs of the halted step are dropped, also those an earlier commit of the same step queued; a committed `dispatching` becomes `outcome_unknown` at the next start. After a halt every call answers the halt again. Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A committed `dispatching` change becomes `outcome_unknown` at the next start; a committed `dispatching` read has its attempt finished `no_answer_in_time`, and BD8 decides between `retry_wait` and `terminal_failure` (`retry_budget_exhausted`) (section 5.8; phase 2 design, ruling R5-155). After a halt main stops the shell and then closes the store; a fault of the close writes one more stderr line (section 10.6; ruling R5-160) | No in-memory state the store lacks; deterministic. |
| D8 | Store unavailable at start | Stay up; `hello` answers; every other owner method `store_unavailable` with a message naming cause and recovery; an agent connect is closed and an agent call answered `internal`. Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). An agent's line or oversized line also closes its connection with no answer, and a count of refusals is dropped. The agent connect and the agent call exist in debug builds only (3.4; phase 2 design C.5, ruling R6-14) | The page ignores `health` and shows error text (`model.ts` 323-341). |
| D9 | Retrying the open | Only `InUse`, `KeychainLocked` (which includes `KeyError::Failed`), `KeyGeneration` (the system random source failed, `KeyError::Random`) and `Io` (a passing I/O condition: SQLite `CANTOPEN`, `IOERR`, `FULL` or `NOMEM`, or an unreadable store file), at most once per 5 s, when an owner frame needing the store arrives. A successful reopen goes through `Core::open`, the only constructor, which runs the 5.8 recovery and the first pump before the broker leaves the unavailable mode | A retry after `KeychainRefused` re-prompts. A reopen without recovery would let a dead run's authority live on. A passing I/O failure is not an integrity failure, whose recovery is to move the store aside. |
| D10 | Key sources | `FABRIC_BROKER_KEY_SOURCE` required: `keychain` (macOS) or `test` (debug builds only; public constant key; SQLCipher on macOS, plaintext elsewhere). No key file. `key_kind` in `meta`; a mismatch refuses. Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request). `FABRIC_BROKER_KEY_SOURCE` may also be `keychain-debug` (macOS, debug builds only): the Keychain under the debug service, sent by the debug host for a scratch directory; a release build refuses it. `key_kind` stays `keychain`. Off macOS it is refused as `keychain` is (phase 2 design, ED14, ruling R6-7) | Explicit (DEF-2), no silent plaintext (PLAN 11), a test-key store never becomes a Keychain store. |
| D11 | Developer seams | `cfg(debug_assertions)`, no Cargo features: key source `test`, the synthetic agent, `Broker::seed`, `FABRIC_DESKTOP_DATA_DIR`. Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request). Also the key source `keychain-debug` and its Keychain services, on macOS only. The broker has one such service, `ai.paracels.fabric.calendar.store.debug`, for the store's key (ruling R6-7); the phase 2 design gives Google's token items theirs in step P7b (LK9, LK12). Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). Also `AgentInput::Connect` and `AgentInput::Call`, and the configuration text's debug paths: the agent socket `<data_dir>/run/agent.sock` and, with the key source `test`, the bridge's key directory `<data_dir>/bridge-keys` (phase 2 design C.5, C.10 and C.12, ruling R6-14). Amendment (2026-12-09, step P6, fourth pull request; approved by the owner with the merge of its pull request). Also the practice provider (`apps/fabric-broker/src/practice.rs`) and its kind `ProviderKind::Practice`; the shell's practice seed (`practice::seed` through `Broker::seed`, from `Shell::seed_practice`: the account `synthetic-account` with one calendar `synthetic-calendar` named "Practice calendar (test build)", and no agent); the build label's ending ` practice` and the practice run's one stderr line; and `hello`'s capability `practice_calendar`, read from `Attachments::practice`, which is false in a release build, whose `hello` lists no capability. A release test matches `ProviderKind` with Google as its only kind (phase 2 design, rulings R6-99, R6-110 and R6-111). Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request). `hello`'s capability is read from `Attachments::capability`, not `Attachments::practice`; its arm for `practice_calendar` is debug-only, so a release build never lists that name, but a release build with the Google provider attached lists `google_calendar` (phase 2 design E.1.6, ruling R8-85) | `--all-features` CI needs nothing; release builds drop them; `verify-desktop.sh` compiles the release broker and runs its configuration tests in release. Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). It also lints the release broker, compiles the release bridge and runs the bridge's release library tests, never the ignored ones; the broker's release library tests also run the listener's unit tests (phase 2 design, rulings R6-68 and R6-71). |
| D12 | Fault injection | No product hooks: SQL triggers and a held `BEGIN IMMEDIATE` from a second test connection; a crash child that re-executes its test binary; in-process drop of `Broker` for "killed after commit" | Nothing test-only ships. |
| D13 | Prover kind | Fixed at start from `Attachments.prover.kind`, never taken from a result. Only an `Isabelle` permit can lead to an authorization. No prover or provider double in product code; tests read `Output.jobs` and feed `Input::ProofDone` / `Input::Attempt`. Amendment, proposed with the pull request of the prover wiring and the owner's to accept: one debug-only exception, the practice calendar (`apps/fabric-broker/src/practice.rs`), an in-memory provider on the synthetic account, compiled only in debug builds and attached only with the synthetic agent (so the test key) and a configured Isabelle; it carries out only dispatch orders the core makes after a consumed authorization resting on an Isabelle permit, and never counts as evidence for a Google gate (`docs/plans/calendar-desktop-prover-wiring-design.md`, sections 4.1 and 9.3 O1). Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The practice calendar also carries out read orders, each after a consumed authorization resting on an Isabelle permit (phase 2 design, ruling R5-151), and observe and reconcile orders, each after a system proof that Isabelle permits. Only a dispatch order changes it. Amendment (2026-12-09, step P6, fourth pull request; approved by the owner with the merge of its pull request). This replaces the first amendment sentence above (phase 2 design, E.1.9; rulings R6-103 and R6-111): accepted by the owner on 2026-11-17 (PLAN 15.2 NOV17-PRACTICE) and widened by phase 2, one debug-only exception, the practice calendar (`apps/fabric-broker/src/practice.rs`), an in-memory provider on the practice account, compiled only in debug builds and attached only with the test key and a configured Isabelle (`Config::practice`), for the synthetic agent's script and for agents enrolled through the owner commands alike. A configured Isabelle is the three paths or an installed Isabelle that was found (ruling R6-112). It answers dispatch, observe, read, reconcile and list orders; it carries out only orders the core makes after a consumed authorization resting on an Isabelle permit, or after an accepted Isabelle system proof; it never counts as evidence for a Google gate (phase 2 design, E.1). Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request). The clause that ruling R6-103 left for step P7b: the practice calendar is attached only with the test key, a configured Isabelle and no Google provider (`Config::practice`, whose body ends `&& self.google.is_none()`); a configuration with the test key, Isabelle and Google is refused, exit 78 (phase 2 design E.0 ED2, E.1.1; ruling R8-69). | A port result could claim any kind; a synthetic proof never authorizes (PLAN 1 C05, PLAN 14). |
| D14 | No prover attached | Request goes `undecided` with no proof report. Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). With no prover attached, or while its status is not Ready (the synthetic classifier of a debug build counts as ready), a call that would create a request is refused `prover_unavailable` and nothing is recorded (phase 2, P8). A request already open when a proof is due and no prover is attached ends `undecided` at once with no report, as before. With no prover attached such a request is one left open by an earlier run. The check comes after the check of a repeated call id and before the limits; a repeat, a status call and `agent_cancel` are answered as before (phase 2 design B.10, rulings R5-109 and R5-110) | Inventing a report would be a fake proof. |
| D15 | Fence | `{pause_epoch, revocation_epoch, event_revision}`; broad rule for raising `revocation_epoch` (5.6) | Coarse is fail-closed and cheap. |
| D16 | Re-proofs, watchdog, retries | `MAX_REPROOFS = 3` per purpose (classification, fresh permit), counted over the request's life and never reset by a retry; then `stale` (fresh permit) or `undecided` (classification). Watchdog 35 s. Retries 3, backoff 2/4/8 s or the provider's hint if longer, budget 120 s, decided at `dispatching` | PLAN 5 values; the contract has no `retry_wait -> terminal_failure` edge. |
| D17 | Permit that cannot authorize | `proving_fresh_permit -> undecided`, no authorization, when there is no provider, the prover is not Isabelle, the agent is paused, the tool changes no calendar, or `authorizing_grants` is empty (L7). A result is first checked for its binding to its job (D39); then a result whose `authorizing_grants` names an id outside the job's `facts.grants` is refused before the fence or the verdict is looked at, whatever its purpose and verdict: recorded, relied list unchanged, request `undecided` (5.7); it is never a store fault. Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A fresh Permit of a calendar list (`fabric_calendar_list`) now releases the list instead (phase 2 design B.3.2, B.4.1 and B.6.1, rulings R5-116 and R5-117). It needs an authorizing grant (with none it ends `undecided` with `release_not_authorizable`), an agent that is not paused and an Isabelle prover; it needs no provider. Only a read still ends `undecided` with `read_tool`, until the second pull request of step P5b. Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A fresh Permit of a read is now authorized as a change's is. It needs an authorizing grant (`no_grant`), an agent that is not paused (`agent_paused`), a run that can carry out an order on the read's account (`no_provider`) and an Isabelle prover (`no_prover`), tried in that order; the core no longer produces `read_tool` (phase 2 design B.3.3 and B.6.1, ruling R5-151). A fresh Permit of a `fabric_request_result` request releases the result it names and needs no provider. The release of a read's held result needs an authorizing grant (with none it ends `undecided` with `release_not_authorizable`). The release of a change's outcome rests on no grant: a Permit that names one ends `undecided` with `release_not_authorizable` (phase 2 design B.3.5 and B.6.1, ruling R5-168) | Fail-closed; no authorization exists that nothing can use or that rests on no grant. A wrong adapter cannot halt the broker, which would recur after every restart. |
| D18 | One-request grant | Offered only to its origin request; ends `consumed` in the commit that makes the origin request terminal; stays live until then, also while `applied` or `outcome_unknown`; the desktop README says so (L2). Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The phase 2 design's B.7.1 gives the text that replaces this decision: A one-request grant is offered to its origin request. When the origin is a read (availability or event details), it is also offered to a `fabric_request_result` request of the same agent that names that read, and to no other. A one-request grant ends `consumed` in the commit that makes its origin terminal, except a read's grant when the read ends `reconciled` with a held result: that grant stays live until the release of the result (`consumed`), the purge of the result (with the purge's reason), or any owner action that ends grants. It is live meanwhile, also while its origin is `applied` or `outcome_unknown`. As built: `grants::origin_terms` reads from a grant's origin whether the grant is still open and whether it is `used`; a read keeps its one-request grant open until a release row names the read, and the grant is then `used` (B.7.2). `move_request` keeps a read's grant live at the move to `reconciled` only when an unpurged held result of that read exists in the same transaction; otherwise it ends the grant `consumed` (ruling R5-158). The grant is offered to the release only while the read's result is held for the agent now (ruling R5-186). A purge ends it `consumed` at a release, `account_disconnected` at a disconnect, and `result_expired` after 24 hours and at a start (ruling R5-159). A read's card keeps the ceiling `one_request`, so every read asks the owner (D40, ruling R5-157) | Retries of the same effect need it; a second request cannot reuse it. |
| D19 | Recipient-set edits | Narrowing applies at once; adding a member or domain, or a delete, ends live grants naming the set (`authority_reduced`) | PLAN 7: expansion needs owner acceptance at grant level. Open: Q6. |
| D20 | Profile changes | Activation ends no grant and stales no card; expansion baseline: previous version, Careful for a new profile. Every `save_profile` commit applies exactly one `ProfileStateSet` with revision + 1; `ProfileVersionAdded` never touches the revision. A card keeps the duration it proposed (D40) across a profile change and a restart. After a narrowing its `until_revoked` ceiling is stale: an approval within it is accepted and its lasting grant made; the fresh proof under the new profile then either asks again (the row now asks; the new card proposes `one_request`) or blocks (the row now blocks, the agent was paused, or another block rule fails). A card stored in a run that can carry out a change and decided in a later run that cannot is accepted within its stored ceiling as well; its fresh Permit ends `undecided` (`no_provider`, or `no_prover` without the Isabelle kind). The lasting grant stays in all three ends (Q7's default, no grant ends; c38). It serves nothing under the narrower profile and serves again if the profile is widened back. The commands CD-W05 adds that change what D40 reads (selecting calendars, naming the Agent Drafts calendar, a sync that changes a calendar's access) must raise `revocation_epoch` (5.6), so no proof across them is accepted and no card is opened from older facts | One rule for the profiles revision. Open: Q5, Q7. |
| D21 | Methods implemented | All except `connect_google` (`unknown_method`, CCR-1); `save_preferences`, `disconnect_google` store halves implemented. Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). `add_agent`, `approve_agent`, `remove_agent` and `get_agent_configuration` are implemented (6.1; phase 2 design C.3). Of the methods of contract schema version 3, `refresh_calendars` and `list_ended_requests` answer `unknown_method`. Amendment (2026-12-08, step P7b, first pull request; approved by the owner with the merge of its pull request). `refresh_calendars` is answered as a stored command only in a run with a Google provider attached, which no binary builds before the third pull request of step P7b; in every other run it is refused `unknown_method` with the same text, not stored, as before; that it is refused `unknown_method` and not stored stays so, and its text gets new wording in the third pull request (phase 2 design D.9.5, rulings R8-6, R8-24 and R8-47). `connect_google` and `list_ended_requests` are unchanged. Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request). `connect_google` is answered as a stored command only in a run with a Google provider attached, which no binary builds before the third pull request of step P7b; in every other run it is refused `unknown_method` with the same text, not stored, as before, and its text gets new wording in the third pull request (phase 2 design D.8.1, rulings R8-46, R8-47 and R8-56). The same case departs from 5.3 step 3 and D23 as for `refresh_calendars`: the refusal of `connect_google` without Google comes before step 3, so an answer that a run with Google stored is answered `unknown_method` by a later run without Google on the same store when the same command id comes again, and the stored row stays; no binary can reach it before the third pull request of step P7b (ruling R8-65). `disconnect_google` of an account that has a provider account also stores the revocation as phase 2 design D.8.3 rules (a second disconnect never undoes one, ruling R8-60), and hands out the unlink, which forgets the token and revokes it only when the stored revocation is `pending` after the commit; no binary carries out the unlink before the third pull request (rulings R8-43 and R8-60) | `connect_google` needs OAuth (CD-W05). |
| D22 | Edge answers | `selected` non-null `invalid_params` (acceptable only with CCR-7 and before CD-W08); `revoke_grant` on an ended grant `conflict`; `pause_agent all_agents` with no agents `not_found`; `decide_request` with a duration longer than the card's `proposed_duration` `invalid_params` at `/params/duration/kind` ("The duration is not one the broker offers.", the contract's fixture), checked after `selected` and before the session check (D40); `session` duration without a live session `invalid_params` at `/params/duration`, reachable only on an `until_revoked` card; `decide_request` revision mismatch `stale_request` | No false success; the page relies on `stale_request`. |
| D23 | Command dedup | Success row in the command's transaction; a refusal in its own transaction (`owner.refused`); `store_unavailable`/`internal` never stored; never pruned | Commit-before-answer and durable dedup. |
| D24 | Access audit | `audit` table: full-detail reads (`request_details_full`), `command_reused`, unknown agents (`unknown_agent`), `not_permitted`; `busy` refusals aggregated to one `agent_busy` row per agent per one-minute window with a count. Audit-only writes go through `Store::write_audit` and append no ledger row. Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). Failed handshakes are aggregated too: one `handshake_failed` row per cause and known agent id per 60 s window, with a count (phase 2 design C.6.5). `unknown_agent` is written only by a debug build's connect, for an id that is not a seeded agent's (ruling R6-14). `not_permitted` is written only for a debug build's call (`AgentInput::Call`) on a connection with no live session. On a connection with no binding, a line that is neither an `agent_hello` with no challenge open nor an `agent_prove` after a challenge is refused `not_permitted` with the handshake's one message; a line that does not decode gets its own refusal. Either way the connection is closed, the line is counted `frame_before_hello` in a `handshake_failed` window, and no `not_permitted` row is written (phase 2 design C.6.2, ruling R6-51) | ADR107 D1 keeps audit apart from the ledger; a flooding agent cannot turn the limit into a write amplifier (L2). |
| D25 | Agent entry | `AgentInput::{Connect, Call(AgentRequest), Disconnect}`; `UNIQUE(agent_id, call_id)`: a repeated call returns its request and writes nothing (another action under the same call id: `invalid_params` at `/params`). Only the transaction that inserts a request carries `agent_call` idempotency. `fabric_request_status` is implemented and writes nothing. Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). `AgentInput::{Line, Oversized, Refused, Disconnect}`; `Connect` and `Call` in debug builds only, for the synthetic agent and the tests. `UNIQUE(agent_id, call_id)` as before: a repeated call returns its request and writes nothing, across sessions (phase 2 design C.5 and C.12, ruling R6-14) | PLAN 7 "a retry returns the existing lifecycle"; a repeat must not hit the ledger's UNIQUE key and halt. |
| D26 | Synthetic agent | `apps/fabric-broker/src/synthetic.rs`, debug builds, opt-in `FABRIC_BROKER_SYNTHETIC_AGENT=1`, refused unless `FABRIC_BROKER_KEY_SOURCE=test`; the host passes it only with the test key and an explicit `FABRIC_DESKTOP_DATA_DIR`. It starts after the run's first successful `subscribe`; its classifier answers only `need_approval` or `undecided`. Amendment, proposed with the pull request of the prover wiring and the owner's to accept: with Isabelle configured as well, the classifier is not attached; the agent runs a practice script against the practice calendar, the debug-only exception to D13 (`docs/plans/calendar-desktop-prover-wiring-design.md`, section 5). Amendment (2026-12-09, step P6, fourth pull request; approved by the owner with the merge of its pull request). This replaces the first amendment sentence above (phase 2 design, E.1.9; ruling R6-111): with Isabelle configured as well, the run is a practice run (D13) and the classifier is not attached; the agent then runs its practice script. A practice run without the synthetic agent has the practice account, seeded by the shell, and no script (phase 2 design, E.1.3) | No synthetic record in a product store; the packaged check sees its notices. Open: Q4. |
| D27 | Broker variables | The broker reads exactly three names and refuses any other `FABRIC_BROKER_*` name with exit 78. Test helpers and the host remove inherited `FABRIC_BROKER_*` names before setting their own. Amendment, proposed with the pull request of the prover wiring and the owner's to accept: the broker reads six names, the three above and `FABRIC_BROKER_ISABELLE_HOME`, `FABRIC_BROKER_ISABELLE_USER_HOME` and `FABRIC_BROKER_RULES_DIR` (all three or none), and still refuses any other `FABRIC_BROKER_*` name (`docs/plans/calendar-desktop-prover-wiring-design.md`, section 3.1). Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request). The broker reads ten names in a debug build and nine in a release build: `FABRIC_BROKER_DATA_DIR`, `FABRIC_BROKER_KEY_SOURCE`, `FABRIC_BROKER_SYNTHETIC_AGENT`, `FABRIC_BROKER_ISABELLE_HOME`, `FABRIC_BROKER_ISABELLE_USER_HOME`, `FABRIC_BROKER_RULES_DIR`, the two folders of the installed layout, `FABRIC_BROKER_APP_RESOURCES_DIR` and `FABRIC_BROKER_APP_SUPPORT_DIR` (prover wiring design, 10.2), then the two names of CO10, `FABRIC_BROKER_GOOGLE_CLIENT_FILE` and, in a debug build only, `FABRIC_BROKER_GOOGLE_LOOPBACK_PORT`, which a release build does not know and refuses as any other name. It still refuses any other `FABRIC_BROKER_*` name, and its refusal lists the names it reads (phase 2 design D.13 CO10 and E.1.1; rulings R8-69 and R8-70) | A misspelt name is an error, not a silent default (DEF-2; L2). |
| D28 | Locations and names | `<app_data_dir>/broker/broker.db`; Keychain service `ai.paracels.fabric.calendar.store`, account `database-key-v1`; `<data_dir>/prover` reserved for the prover's work directory (L7). Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request). With `keychain-debug`, service `ai.paracels.fabric.calendar.store.debug`, the same account (`shell::store_key_names`; phase 2 design, ruling R6-7). Question Q2 on the names was answered with its default on 2026-11-17 (11.2). Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). On unix `<data_dir>/run` (0700) holds the agent socket `agent.sock` (0600), which a stop removes; in a debug build with the test key, `<data_dir>/bridge-keys` (0700) is the bridge's key directory, made when absent (`shell::agent_socket`, `shell::BRIDGE_KEY_DIR`; phase 2 design C.9.1 and C.12, ruling R6-56) | Keeps the host's `instance.lock` apart. Open: Q2. |
| D29 | `locking_mode = EXCLUSIVE` | Not used | Untested in SPIKE; blocks the second test connection. |
| D30 | Recovery | One transaction (`broker.started`) at every `Core::open`: at start and at every successful reopen | Atomic; a reopen is a restart. |
| D31 | Rate window | Counted from `requests.received_at_ms` | Durable, no extra state. |
| D32 | Envelope | The field set of section 4, proposed in ADR-115 | Keeps every ADR107 D2 field that means something on one device; adds the actor. |
| D33 | Read results and disclosure | Not in W04: no provider can produce a result. A fresh Permit for a tool that changes no calendar goes `undecided`; a `request_result` call ends `terminal_failure` (`invalid_arguments`, "no result is held"). The release of a change's outcome and the broker's own reads, which a later package may permit with no grant, are not dispatches and need no authorization record. Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A fresh Permit of a calendar list now releases the list when its call still waits: one commit `request.release`, and the request moves to `completed`; when its call has left, the list is cancelled and nothing is released (phase 2 design B.3.2, B.4.1 and B.6.1, rulings R5-117 and R5-129). The list is built from the broker's own records, so no provider is asked. A read's fresh Permit still ends `undecided` with `read_tool`, and a `request_result` call still ends `terminal_failure`, until the second pull request of step P5b (ruling R5-96). Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A read is now carried out. Its fresh Permit is authorized, the handoff commit `request.dispatch` sends a read order, and the commit `request.read` checks the answer's shape against the order and the authority the read rests on, then stores the answer as a held result and moves the read `dispatching -> applied -> reconciled` (phase 2 design B.3.3 and B.3.4, rulings R5-151 and R5-152). A held result leaves the broker only through a `fabric_request_result` request of the same agent. Its validation checks VC1 to VC4: the target is a request of this agent, is not a list, is not a result request, and holds a result for the agent now. The request is proved as `ProofAction::Disclose` of the target's action, and its accepted fresh Permit releases the result in one commit `request.release` (phase 2 design B.3.5, B.4.1 and B.5, rulings R5-166 to R5-169). The same request releases a change's outcome, with no authorization record and no grant. `GrantFact.used` for a read is true once a release row names the read (B.7.2) | CD-W05/W06 add the result table (L7(d)). Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The tables `held_results`, `held_result_payloads`, `releases` and `read_attempts` came with the store's migration 2, and the core writes them now. |
| D34 | Clock | A per-step monotonic clock: `now = raw + offset`, and when that falls below the last `now` of the run the offset grows by the difference. `committed_at_ms` never decreases and `verify_chain` checks it; `Store::write` refuses a row dated before the last one. A `schema.migrated` row, written inside `Store::open` before the clock exists, takes `max(OpenOptions.now_ms, last committed_at_ms)` (3.6) | A backward wall-clock step neither halts the broker nor writes a decreasing ledger; lifetimes keep running at wall rate after the step. |
| D35 | Agent activity | Every agent call, a status poll included, is activity. Activity is kept in memory only: a session's `last_active` (set to the session's start at connect, so never null) and the agent's `last_tool_call_at` (null until its first call in the run); it raises no revision, writes no row and sends no notice. The durable event is the session ending. Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). `agent_cancel` is not activity: it is answered after the session check, at once, and records nothing (phase 2 design B.8.2, ruling R5-104). A call refused `prover_unavailable` still counts as the call's own activity | No fsync'd row per call; pause cannot be starved (L2). The two fields are live, outside the cursor (CCR-17, R23). |
| D36 | Relied grants | The store keeps each request's relied grant list: set in the commit that makes it `allowed` (the classification's `authorizing_grants`) or `approved` (the approval's grant), replaced by each accepted fresh proof's `authorizing_grants`. Every result not accepted, for any reason, leaves it unchanged (L7's "previous check" read as the previous accepted check; 11.3 W1). A fresh proof's `TrustedFacts.relied` is that list; the authorization names its first id and keeps the whole list | L7; the theory blocks a request when any relied grant is no longer live. |
| D37 | Error texts | `StoreFault`, `KeyError`, `OpenError` carry only fixed labels, codes, numbers and the data-directory path; no rusqlite or serde error is ever formatted; key statements live in `Zeroizing<String>` | rusqlite's `SqlInputError` prints the SQL, which holds the key; serde quotes values. |
| D38 | Frame bound | No owner frame is written over 1,048,576 bytes (CR section 1). The owner's own records (recipient sets, profiles, live grants) are kept within a budget of 720 KiB of canonical JSON: a command that would grow them past it is refused `invalid_params` and stores nothing; a command that shrinks them is never refused. An answer that still does not fit becomes `internal` with its id and method; a notice that does not fit becomes one `snapshot_required` change and ends the subscription. The broker runs on. Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). The budget also counts every agent at its widest form, and the refusal's message names agents (6.1; rulings R6-19 and R6-37). Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request). The budget also counts `ACCOUNT_RESERVE_BYTES` (98 304) for each account that has a provider account, a disconnected one and one that never connected included, from the commit that creates it; the practice account has none and counts nothing. A `connect_google` that would add an account past the budget is refused `invalid_params` at `/params/account_id`, "Fabric cannot hold another account.", and stores nothing; a reconnect is never refused for it (phase 2 design D.11 as amended, rulings R8-9 and R8-56). Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request). That refusal now says "Fabric Calendar has no room left for another account. Disconnecting an account does not make room; deleting a group or taking back a permission can.", and the refusal of every other command past the budget says "Fabric Calendar has no room for this: your groups, profiles, permissions, agents and accounts together must fit in a fixed space, and this would pass it. Delete or shorten a group, or take back a permission, and try again. Removing an agent or disconnecting an account frees no room." (phase 2 design D.11, ruling R8-83) | The contract bounds frames; a snapshot must fit in one. The contract has no owner limit code (CCR-18). |
| D39 | Proof binding | A result's report must name its job's request, purpose and action digest (PLAN 8 step 5). One that does not proves nothing: the request goes `undecided`, nothing is recorded, the relied list is unchanged. This check runs before the grant check of D17 | A report filed under the request it names, not the job's, could fault the store or authorize another request. |
| D40 | Proposed duration | A card's `proposed_duration` is the longest duration the owner may choose, computed by `service::durations::proposed_duration` when `open_card` opens the card, never by a prover: `until_revoked` only when (1) the action is a `fabric_calendar_propose_create` whose row in the profile in force is `allow` (`create_in_agent_drafts` when any entry of the calendar has `agent_drafts`, as the theory's `drafts`, else `create_in_existing_calendar`); (2) the calendar is a selected calendar of a connected account and writable; (3) the run can carry out a change: the prover's kind is `Isabelle` and a provider is attached, the two facts `accepted()` checks before it authorizes; (4) no lasting grant of the agent has the request as its origin, so a request asked again after a lasting approval never adds another one. Every other case, every fact it cannot read included, proposes `one_request`; `session` is never proposed and is offered below `until_revoked`. Reads, availability, updates, invitations and responses propose `one_request` on purpose (PW K14 names what lifts each); a delete always does. `decide_request` compares the chosen duration with the stored card, never computing it again (D22); a card keeps its proposal (D20). Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A calendar list now has a cell of its own: `until_revoked` exactly when the row `list_and_availability` of the profile in force is `allow` and the prover's kind is `Isabelle`, and `one_request` in every other case. No provider is asked for, since a list reads only the broker's own records (phase 2 design C.4.2, ruling R5-113) | A lasting approval the next fresh proof would not accept leaves a grant that serves nothing and asks the owner again; the theory still decides every request, the ceiling only keeps the card from offering what the fresh proof cannot honour. With the synthetic classifier or no provider nothing is carried out, so no card opened in such a run offers a lasting grant; a card carried over from an earlier run keeps its ceiling (D20). |

### 0.2 Package decisions (L1 to L7)

These were settled while the package was prepared. The labels stay because the code cites them.

| # | Decision | Where it lands |
|---|---|---|
| L1 | Recovery runs at every open, including a reopen (D9, D30, 5.8); the clock never goes back (D34); a key left without a store is reused and a store left without tables is created again (3.2, 3.4); no error formats key material or content (D37); a fresh Permit with no authorizing grant authorizes nothing (D17, D36). The packaged script has no cursor check: store survival is proven by the process tests its step 1 runs against the bundled broker (p04). `time.rs` moved from the broker into `fabric-storage`, and `fabric-broker-core` re-exports `format_timestamp` (section 2). A repeated agent call writes nothing (D25) | D9, D17, D25, D26, D30, D34, D36, D37; 2, 3.2, 3.4, 5.8, 5.10, 10.6 |
| L2 | Activity never raises the agent's revision; `get_proof` answers `not_found` for synthetic rows; open-card and open-request limits are checked only at creation, so a re-ask may exceed five open cards; the re-proof counter is per purpose and not reset by a retry; every agent call is activity, kept in memory, and the session ending is the durable event; `busy` is audited as one row per agent per one-minute window; D27 as written; D18 kept and stated in the desktop README; no owner-uid check, mode checks kept on Unix; `verify-desktop.sh` compiles the release broker; the crate is `crates/fabric-broker-core` (D1). Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). Every agent call but `agent_cancel` is activity (D35; ruling R5-104). Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). The data directory still has no owner-uid check. At the bind the agent socket checks that `run/` and the socket belong to this user, and it checks the peer's user id on every connection: macOS and Linux read it, and on other unix systems every peer is refused (phase 2 design C.9.1, C.9.3 and C.12, rulings R6-36 and R6-79). `verify-desktop.sh` also lints the release broker and checks and tests the release bridge (D11) | D5, D7, D13, D16, D20, D24, D25, D27, D35; 3.1, 3.3, 3.4, 3.6, 5.4, 5.5, 5.7, 5.9, 6.1, 10.6; section 9 |
| L3 | The owner's Q1 to Q10 stay open; the code runs on the defaults of 11.2. Q3: one Keychain prompt per ad-hoc rebuild is accepted. Q4: the synthetic agent stays opt-in, only with the test key and an explicit scratch data directory. Q8: proceed without the missing owner commands. Q9: the Isabelle prover is wired in a follow-up branch after CD-W03 merges. Q10: accepted for this package | 11.2, 1.2, 1.3, 7.3 |
| L4 | Section 4's envelope is a proposal, written up as ADR-115 (Proposed), and implemented as written | 4 |
| L5 | No change to `contracts/desktop/v1` or `crates/fabric-desktop-contracts`; contract change requests stay a list | 6.2 |
| L6 | W03 interface: `BrokerGate::check(&mut self, &Context, &Action) -> Result<Check, PolicyError>`; `Check` holds the verdict (Decided Permit/NeedApproval/Block, or Undecided with a reason), `failing_rule`, all 18 rule results, `proof_id`, `theory_sha256`, `isabelle`, `context_digest`, `action_digest`, `seconds`. The broker builds every `Context` field from its own records. A one-request grant is spent by the change it permits (for a read, by the release of its result); a request whose relied grant is no longer live is blocked even if another grant covers it | 10.3 `TrustedFacts` and its field table; 5.5 `used`; 5.6 dispatch checks |
| L7 | Every check result carries `authorizing_grants`. `Context.relied` is a list: empty for classification; for a fresh proof, the previous accepted check's `authorizing_grants`, or the grant a just-made approval created. (a) `ProofDone.authorizing_grants: Vec<Id>`, `TrustedFacts.relied: Vec<Id>`; (b) the store keeps the list (`ReliedGrantSet` carries a list); (c) `Authorization.grant_id` records the first id of the fresh proof's list, the store keeps all (CCR-15); (d) a fresh-proof Permit with an empty list issues no authorization and goes `undecided`; (e) `<data_dir>/prover` is reserved for the prover's work directory. Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). (d) holds for every request but the release of a change's outcome, whose fresh Permit must name no grant: it issues no authorization and releases the outcome, and one that names a grant ends `undecided` (`release_not_authorizable`; D17, phase 2 design B.6.1, ruling R5-168) | D17, D28, D36; 3.3, 3.5, 5.7, 6.2, 10.2, 10.3 |

---------------------------------------------------------------------------------------------------------------------

## 1. Scope

### 1.1 CD-W04 delivers (PLAN 13 row W04; RM 242)

1. `crates/fabric-storage`: SQLCipher store (macOS) / plain SQLite (Linux, Windows, tests only), key providers,
   single-writer lock, migrations with a verified pre-migration backup, start-up checks, refusal of a newer schema,
   hash-chained ledger, access audit, typed mutations and reads, and the contract timestamp formatter (`time.rs`,
   moved from BR).
2. `crates/fabric-broker-core`: the single-writer service. Request reducer over the 23 states; grants with three
   terms; sessions; pause and revocation epochs; relied grant lists; exact-action authorizations used once, durably
   (DEF-4); effect reservation, dispatch intent, attempts, `outcome_unknown` at restart; request limits; restart
   recovery (at start and at every reopen) and quit; the owner channel (13 methods, dedup, revisions, notices,
   subscribe, the frame bound); the agent entry including `fabric_request_status`; the prover and provider ports.
3. `apps/fabric-broker`: composition (configuration checked first, store, service, workers), the synthetic agent;
   `src/spike.rs` and `src/time.rs` deleted.
4. Shell changes to run it: relay allowlist and shared variable names, host store settings, harness, packaged and
   release checks, banner, desktop README.
5. Gate G2a evidence (7.3).

### 1.2 Left to other packages, and their port

| Package | Owns | Plugs into |
|---|---|---|
| CD-W03 (PR 22) | theory, `BrokerGate`, `Check.authorizing_grants` | `ports::Prover` (10.3). An `IsabelleProver` adapter (`apps/fabric-broker/src/prover.rs`: `TrustedFacts` -> `Context`, `Check` -> `ProofDone`, work directory `<data_dir>/prover`) comes in a follow-up branch after CD-W03 merges (L3, Q9) |
| CD-W05 | OAuth, token refs, provider calls, observations, reconciliation (`outcome_unknown -> reconciling -> ...`, `applied -> reconciled`), held results, `connect_google`, provider token revocation | `ports::Provider` (extends it with reconcile), migration 2+ (3.6, R22), `TrustedFacts.event`, `Fence.event_revision`, `GrantFact.used` for reads. Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). Reads with their held results, the release of a held result and of a change's outcome, and `GrantFact.used` for reads are now built in the core (phase 2 design B.3.3, B.3.4, B.3.5, B.4.1 and B.5) |
| CD-W06/W07 | socket, enrollment, key-possession handshake, runtime | `Input::Agent(AgentInput)`, `Output.agent`, `Output.close`; enrollment replaces `Broker::seed`. Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). Enrollment exists beside the debug-only `Broker::seed`, which makes seeded agents (an agents row and no enrollment) and skips an id that has an enrollment (phase 2 design C.2.1, ruling R6-20). Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). The socket is built in the broker's binary on unix (`apps/fabric-broker/src/listener.rs`): its connections reach the core as `Input::Agent`, and the listener's state as `Input::AgentChannel` (10.4; phase 2 design C.9, rulings R6-57 and R6-63) |
| CD-W08 | screens, `selected` narrowing, pause/revoke UI | the owner channel |
| CD-W09 | warnings, zone checks | `PrivateDetails.warnings` stays `[]`; preferences stored now |

### 1.3 Not in W04

Owner-facing backup/restore and redacted export (no contract method); audit deletion; multi-device envelope fields;
the missing owner commands of CR 15 (L3, Q8: proceed without them); read-result storage and disclosure (D33);
Isabelle wiring (L3, Q9); SQLCipher third-party notices in the bundle (CD-W11; recorded in
`apps/fabric-desktop/README.md` now).

### 1.4 What the owner sees

`sh scripts/build-desktop.sh --configuration debug`, launch: store `ready` (Keychain prompt on first run and after
each ad-hoc rebuild, L3, Q3), prover `unavailable`, empty lists. A synthetic demo never touches that store: from a
terminal,

```sh
FABRIC_DESKTOP_DATA_DIR="$(mktemp -d)" FABRIC_BROKER_KEY_SOURCE=test FABRIC_BROKER_SYNTHETIC_AGENT=1 \
  "<bundle>/Contents/MacOS/fabric-desktop"
```

Once the window has subscribed, a synthetic agent and account appear, a request reaches `pending_approval`, approval
creates a grant, the request ends `undecided`, and everything survives a restart with the same directory. The host
refuses the test key or the synthetic agent without `FABRIC_DESKTOP_DATA_DIR` (configuration error, no broker).
Nothing can be authorized or dispatched until CD-W03 is wired and CD-W05 lands.

---------------------------------------------------------------------------------------------------------------------

## 2. Crates and modules

```
fabric-desktop-contracts  <-  fabric-storage  <-  fabric-broker-core  <-  apps/fabric-broker
                                                                          (later: the IsabelleProver adapter over
                                                                           fabric-broker-policy; fabric-google-calendar, W05)
```

Modules:
- `fabric-storage`: `lib`, `key`, `keychain` (macOS), `store` (open, probe, pragmas, lock, checks), `migrate`,
  `migrations/0001_initial.sql`, `tx` (`WriteTx`, `OpMeta`, faults), `mutation`, `apply` (the only Rust code that
  writes projection tables), `rows`, `read` (`ReadTx`), `ledger` (envelope, hashes, operation ids, verify, replay),
  `backup`, `time` (moved unchanged from BR `src/time.rs`, with its tests), `testing` (unit-test helpers).
- `fabric-broker-core`: `lib` (re-exports `fabric_storage::time::{format_timestamp, MAX_TIMESTAMP_MS}`), `broker`
  (facade, unavailable mode, reopen, halt), `ports`, `ids`, `service/{mod, core, clock, activity, reducer, requests,
  grants, relied, sessions, epochs, facts, pipeline, agent, limits, recovery}`, `owner/{mod, frames, dedup, commands,
  profiles, groups, preferences, views, subscribe}`.
- `apps/fabric-broker`: `main`, `config`, `reader` (unchanged), `synthetic` (`cfg(debug_assertions)`), `lib`.

Dependencies. `fabric-storage`: the contracts crate, `getrandom`, `serde`, `serde_json`, `zeroize`; on macOS
`rusqlite =0.43.0` with `bundled-sqlcipher` and `security-framework`; elsewhere `rusqlite =0.43.0` with `bundled`.
Its `crash` test runs with `harness = false`. `fabric-broker-core`: the contracts crate, `fabric-storage`,
`getrandom`, `serde`, `serde_json`, and rusqlite as a dev-dependency (the second connection of 7.2).
`apps/fabric-broker` adds `fabric-broker-core` and `fabric-storage`. New locked crates: fallible-iterator,
fallible-streaming-iterator, hashlink, libsqlite3-sys, rsqlite-vfs, rusqlite, sqlcipher-src, sqlite-wasm-rs,
thiserror and thiserror-impl (the last four reached only through the wasm target but locked and fetched). No crate the
frozen demo uses moved.

`.cargo/config.toml` sets `[env] LIBSQLITE3_FLAGS = "-USQLITE_TEMP_STORE -DSQLITE_TEMP_STORE=3"` (SPIKE 2: file
temp storage leaks plaintext; `libsqlite3-sys`'s build script passes the tokens through). `.gitattributes` keeps
`*.sql` at LF, so the frozen schema compares the same on a Windows checkout.

Forbidden dependencies (PLAN 4.3, 4.4; RM RD-9, RD-11), checked by `crates/fabric-broker-core/tests/fitness.rs`
(manifest scan):

| Crate | Must not depend on |
|---|---|
| `fabric-storage` | `fabric-broker-core`, `fabric-policy`, `fabric-token`, `fabric-broker-policy`, `fabric-demo`, `fabric-core`, any HTTP/async/model crate |
| `fabric-broker-core` | `fabric-policy`, `fabric-token`, `fabric-broker-policy`, `fabric-demo`, `fabric-core`, any HTTP/async/model crate, Tauri |
| `apps/fabric-broker` | `fabric-demo`, `fabric-token`, `fabric-policy` (the Isabelle wiring adds `fabric-broker-policy` only for the adapter) |
| relay, host | `fabric-storage`, `fabric-broker-core` |

The demo's `AuditLog` and `fabric-token`'s `ReplayCache` are not used (PLAN 11 para 5; DEF-1, DEF-4).

---------------------------------------------------------------------------------------------------------------------

## 3. Storage

### 3.1 Engine and connection

SQLCipher 4.20.0 community / SQLite 3.54.1 via `rusqlite =0.43.0` `bundled-sqlcipher` on macOS (CommonCrypto, no
OpenSSL); `bundled` plain SQLite elsewhere (SPIKE option (c)). One read-write connection, owned by the service
thread; every write is `BEGIN IMMEDIATE ... COMMIT`. Start-up also uses one short read-only probe connection (3.4).

Amendment (2026-12-09, the store's start-up of SQLCipher; approved by the owner with the merge of its pull request).
Before its first connection in a process, the store finishes SQLite's start-up, and on macOS SQLCipher's:
`start_up_sqlite` in `store.rs`, a public function of the crate. SQLite 3.54.1 as vendored with SQLCipher 4.20.0 marks
itself initialised and lets other threads through before it runs SQLCipher's own start-up (`SQLITE_EXTRA_INIT`). So a
thread whose first SQLite call falls into that gap runs the key statement while SQLCipher is not ready, and SQLCipher
answers `SQLITE_ERROR`. One attempt opens one in-memory connection. On macOS it keys it with `START_UP_KEY`, a constant
of its own that is the key of nothing, and reads `PRAGMA cipher_version`, which must give a non-empty text to show the
codec is live. Then it closes the connection. Elsewhere plain SQLite has no codec, and the in-memory open alone runs.
Only a success is kept, as a flag under a `std::sync::Mutex`; after one, a call returns at once. Callers are
serialised: while one thread runs the attempt, the others wait for its answer. A failed attempt refuses the call that
met it, and the next caller tries again. Nothing is retried within a call and nothing sleeps. A poisoned lock is read as
it is. At open the refusal is the final refusal `OpenError::Config { check: "sqlite start-up" }` (3.4); at the
backup's and the replay's connections it is `StoreFault::Invariant { what: "sqlite start-up" }`. Every other
connection the crate's code opens goes through `connect`, which calls `start_up_sqlite` first: the probe, the
read-write connection, the test-key check of 3.2, the backup's connections (3.6) and the in-memory database of
`verify_replay`. The crate's unit tests that open SQLite directly go through `connect` too. `start_up_sqlite` is public
for code that opens a SQLite connection of its own in a process that also opens a store: such code calls it first, so
that the start-up is the thread that initialises SQLite. Every test and test helper of the workspace that opens SQLite
directly calls it first: the store's `tests/common/mod.rs`, `tests/encryption.rs` and `tests/migration.rs`, and the
core's `tests/common/mod.rs`, `src/service/tests.rs` and `src/service/release_tests.rs`. Code that opens SQLite without
calling it first can still make its first SQLite call in the gap. It is exported as `fabric_storage::start_up_sqlite`.
Rulings R6-121 and R6-122.

Key statement (macOS): `PRAGMA key = "x'<64 hex>'"` built in a `Zeroizing<String>`, executed, dropped. An error of
that statement or of the keyed `ATTACH` (3.6) maps to a fixed result (`WrongKey` or `StoreFault::Sql { op, code }`);
the rusqlite error is never formatted, logged or kept (its `SqlInputError` prints the SQL; D37).

Amendment (2026-12-09, the store's start-up of SQLCipher; approved by the owner with the merge of its pull request). A
failed key statement is no longer a wrong key. In SQLCipher the statement only attaches the codec; a wrong key shows at
the first read of a page, as `SQLITE_NOTADB`. `key_connection` maps the statement's failure by its code alone
(`key_statement_refusal`) and never formats it, since its text can hold the key. `SQLITE_NOMEM` is `Io`, which passes.
Any other failure is the final refusal `OpenError::Config { check: "key statement" }` (exit 78), whose text is "store
configuration refused: key statement". SQLCipher reports every failure inside the key statement as `SQLITE_ERROR`, out
of memory in its codec included, so in practice only out of memory in SQLite's own parser passes. `WrongKey` stays for
`SQLITE_NOTADB` at the build assertions, the probe and the pragmas. The keyed `ATTACH` of 3.6 is unchanged. One copy of
the statement is not the store's to wipe: on a parse error at a token, rusqlite's error keeps the statement's text in a
plain `String`, which is dropped unformatted and not zeroed, and SQLite's own copies are not zeroed either. The
statement's fixed syntax does not reach that parse error.

On every keyed connection (macOS), right after the key statement and before any other statement, the build
assertions run: `cipher_version` returns a row; `cipher_provider` = `commoncrypto`; `compile_options` contains
`HAS_CODEC` and `TEMP_STORE=3`; then `cipher_log_level = NONE` (no SQLCipher log line on stdout or stderr; a level
other than `NONE` is refused). A failure is `OpenError::Config` (exit 78), never plaintext. `SQLITE_NOTADB` there is
`WrongKey`; a passing I/O code is `Io`.

Pragmas on the read-write connection, in order, each asserted: `cipher_memory_security = ON` (macOS),
`temp_store = MEMORY`, `secure_delete = ON`, `journal_mode = WAL` (assert `wal`), `synchronous = FULL`,
`fullfsync = ON`, `checkpoint_fullfsync = ON`, `foreign_keys = ON`, `busy_timeout = 250`.

File assertion, macOS only (elsewhere the test store is plaintext by design, D10): an existing `broker.db` of 16
bytes or more whose first 16 bytes are `SQLite format 3\0` is `Unavailable::NotEncrypted`. A file that cannot be
opened or read for this check is `Unavailable::Io`.

### 3.2 Keys

- Sources: `keychain` (macOS only; generic password, service `ai.paracels.fabric.calendar.store`, account
  `database-key-v1`; code copied from `crates/fabric-token/src/keys.rs`, not a dependency) and `test`
  (`TEST_KEY = [0x46; 32]`; accepted by the broker only in debug builds).
  Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request).
  With `keychain-debug` (macOS, debug builds only), service `ai.paracels.fabric.calendar.store.debug`, the same
  account. The broker's `shell::store_key_names` gives the service and account of each Keychain value, and its
  opener builds the key with `KeychainKey::with_names` for both; the broker's source does not name
  `KeychainKey::product()` (phase 2 design, ruling R6-7).
- No `broker.db`: call `read()` first. A key that exists (left by a crash between creating the key and creating the
  file) is reused. Only when `read()` answers `None`: generate 32 bytes, `create`, then create the file. A file never
  exists without its key, and a crash in that window never locks the store.
- An existing file with no key: `KeyMissing`; never a new key over an existing file.
- `key_kind` is written in `meta` at creation; a provider of another kind: `KeyKindMismatch` (3.4 step 8). Because a
  Keychain key never equals the public test key, step 8 cannot see a test-key store opened by a Keychain-kind
  provider: that provider meets `KeyMissing` or `WrongKey` first. So when a non-test provider meets either at step 3
  or 4, the store tries the public test key read-only, and if it opens the file and `meta.key_kind` is `test`, the
  answer is `KeyKindMismatch { stored: Test }`. The reverse case, a Keychain store opened with the test key, stays
  `WrongKey` (the stored kind cannot be read without the Keychain key; R26).
- Keychain status mapping: `errSecItemNotFound` (-25300) -> no key; `errSecUserCanceled` (-128), `errSecAuthFailed`
  (-25293) -> `KeyError::Refused` -> `Unavailable::KeychainRefused`; `errSecInteractionNotAllowed` (-25308) ->
  `KeyError::Locked` -> `Unavailable::KeychainLocked`; any other status -> `KeyError::Failed { status }` ->
  `Unavailable::KeychainLocked` (retried, reported `locked`). An item that does not hold 32 bytes is
  `Failed { status: errSecDecode }`.
- A failure of the system random source in `StoreKey::generate`, or when drawing the new store's id, is not a
  Keychain status and never maps to one: `KeyError::Random` -> `Unavailable::KeyGeneration` (retried like
  `KeychainLocked`, reported `locked`, with its own owner message: "The broker could not get random bytes from the
  system to create the store key. Nothing was written; it tries again when the page next asks.").
- The key lives in `Zeroizing`; never in arguments, environment, stdout, stderr, logs, error values or the ledger
  (PLAN 12 para 3). A key read from the Keychain is copied straight into zeroed-on-drop memory
  (`StoreKey::from_slice`); the framework's own buffer cannot be wiped under `forbid(unsafe_code)` (R25).
- Tests never touch the Keychain: library tests use `TestKey` or a scripted `KeyProvider`; every binary test sets
  `FABRIC_BROKER_KEY_SOURCE=test`. The one Keychain test is `#[ignore]`d, uses service
  `ai.paracels.fabric.calendar.store.test`, and is the owner's manual check M1 (7.3).
  Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request).
  One binary test starts the broker with `keychain-debug` and the synthetic agent
  (`keychain_debug_with_the_synthetic_agent_exits_78_before_any_store`): the configuration check refuses it with
  exit 78 before any store opens, so the Keychain is never asked (phase 2 design, ruling R6-10).

### 3.3 Configuration and files (DEF-2)

The relay starts the broker with `env_clear()` and no arguments (RELAY `config.rs`). The broker checks its
environment before reading stdin or starting any thread. Refusal: one stderr line naming the variable and the
reason (never the value of a variable other than a path), **exit 78**.

Amendment (2026-12-10, step P7b, third pull request; approved by the owner with the merge of its pull request). In a
run with Google the broker still checks its whole environment, and refuses a client file it cannot read or parse,
before reading stdin or starting any thread. Building the adapter's transport may start a thread, and the three
workers start before the store opens, so a transport that cannot be built (exit 78), a worker that cannot be started
(exit 75) and the store's own refusals at open (exit 78) come after a thread, always before the store is written
(phase 2 design, E.1.1, its paragraph "The start, as built").

| Variable | Values | Refused when |
|---|---|---|
| `FABRIC_BROKER_DATA_DIR` | absolute directory | unset, relative, an existing non-directory; a directory that cannot be created, or whose mode is open to others, is refused by the store at open (`OpenError::Config`, also exit 78) |
| `FABRIC_BROKER_KEY_SOURCE` | `keychain`, `test` | unset; another value; `keychain` off macOS; `test` in a release build. Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request). The values are `keychain`, `keychain-debug` and `test`; `keychain-debug` is refused in a release build and off macOS (D10; phase 2 design, ruling R6-7) |
| `FABRIC_BROKER_SYNTHETIC_AGENT` | absent or `1` | another value; set in a release build; `1` with a key source other than `test` |
| any other name starting `FABRIC_BROKER_` | none | always (D27) |

The broker's configuration never creates the data directory (a directory it made with the default mode would then
fail the store's mode check). The variable names are spelt once in the relay (`BROKER_DATA_DIR`,
`BROKER_KEY_SOURCE`, `BROKER_SYNTHETIC_AGENT`, `BROKER_VARIABLE_PREFIX`, `is_broker_variable`, `same_name`); the
host uses the relay's, and the broker's own copy is pinned by a test to the same literals.

Data directory and files: the store creates the directory if it is missing (mode 0700 on Unix) and its files with
mode 0600. On Unix an existing data directory whose mode grants group or other any permission is
`OpenError::Config { check: "data directory mode" }`. There is no owner-uid check (std has no safe `getuid`; L2).
Contents: `broker.db` (+ `-wal`, `-shm`), `broker.lock` (`File::try_lock` for the life of the store; released by the
OS on death), `backups/`, and `prover/`, reserved for the prover's work directory, which the Isabelle wiring sets
(L7(e)); W04 neither creates nor reads `prover/`. Exit codes: 64 usage and 74 stdin/stdout failure keep their
meaning; 78 configuration; 75 halt after a failed write (5.2).
Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request). 75 is
also returned when a worker of a run with Google cannot be started, before the store opens (phase 2 design, ruling
R8-84).

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). On
Unix the data directory also holds `run/` (mode 0700, made at the bind when it is absent) and in it `agent.sock`
(mode 0600), which a stop removes. In a debug build with the test key it also holds `bridge-keys/` (mode 0700, made
after the bind when it is absent). See D28, phase 2 design C.9.1, and rulings R6-56 and R6-66. The data directory
still has no owner-uid check (L2), although the listener reads the effective user id through `nix` on unix (phase 2
design C.9.3, ruling R6-93).

### 3.4 Start-up, in order (PLAN 11 para 8)

1. Data directory: create if missing; Unix mode check (3.3).

   Amendment (2026-12-09, the store's start-up of SQLCipher; approved by the owner with the merge of its pull request).
   Before this step, after it checks the migration list, the store runs the start-up of 3.1 (`start_up_sqlite`). A
   failure is `OpenError::Config { check: "sqlite start-up" }`, exit 78, and nothing is made: no directory, no lock
   file, no key and no store file. A failure is not kept: the next open runs the start-up again.

2. Lock `broker.lock`; held -> `Unavailable::InUse`.
3. Key (3.2). Remember whether `broker.db` existed before this step.
4. Probe, only for an existing file: the macOS plaintext-header check (3.1); a read-only connection
   (`SQLITE_OPEN_READ_ONLY`), the key and the build assertions (macOS), then `PRAGMA user_version` and
   `SELECT count(*) FROM sqlite_schema`; `SQLITE_NOTADB` or a key failure -> `WrongKey` (or `KeyKindMismatch`, 3.2),
   `SQLITE_BUSY` -> `InUse`, a passing I/O code -> `Io`. Close the probe. No pragma that writes runs before this step.

   Amendment (2026-12-09, the store's start-up of SQLCipher; approved by the owner with the merge of its pull request).
   A failure of the key statement here or at step 6 is not `WrongKey` (3.1): `SQLITE_NOMEM` is `Io`, and anything else
   is `OpenError::Config { check: "key statement" }`. That refusal is not `WrongKey`, so the test key is not tried for
   `KeyKindMismatch` (3.2). `SQLITE_NOTADB` at the build assertions or at the reads of this step is still `WrongKey`.

5. `user_version` > the newest migration -> `NewerSchema`; nothing further is read or written. `user_version = 0`
   with a non-empty `sqlite_schema` is `Integrity` (`check: "unversioned schema"`).
6. Create the file privately if it did not exist; open the read-write connection with the pragmas and assertions of
   3.1.
7. Not created yet (no file before step 3, or `user_version = 0` and an empty `sqlite_schema`, which a crash between
   `Connection::open` and the first migration's commit leaves): draw a store id and run every migration (3.6) with no
   backup, since there is nothing to save; continue at step 10.

   Amendment (2026-12-09, the store's start-up of SQLCipher; approved by the owner with the merge of its pull request).
   A first open that fails after step 6 made the file and before `PRAGMA journal_mode = WAL` leaves an empty `broker.db`
   of 0 bytes. The next open takes that file as not created and creates the store at this step. A file of fewer than 16
   bytes is not refused by the plaintext check of 3.1. The unit test `an_empty_store_file_opens_as_a_new_store`
   (`store.rs`) pins this with the test key and with a Keychain-kind key that already exists: the store opens at
   `SCHEMA_VERSION`, its replay verifies, no key is created, and it opens again. The test makes the empty file directly
   with `create_private_file`; it does not make an open fail. A file that already has page 1 is s15
   (`a_store_left_without_tables_is_created_on_the_next_open`).

8. A created store: `meta.key_kind` differs from the provider's kind -> `KeyKindMismatch`; `PRAGMA integrity_check` =
   `ok`; macOS `PRAGMA cipher_integrity_check` no rows; `PRAGMA foreign_key_check` no rows; ledger: every
   `payload_hash`/`envelope_hash` recomputed and the chain verified from seq 1, gap-free, known types and versions,
   `committed_at_ms` non-decreasing, head equal to `meta.ledger_head_*`. Any failure -> `Integrity` naming the first
   failing check.
9. `user_version` < `SCHEMA_VERSION`: backup (3.6), then migrate.
10. The invariants chosen by the store's version, run after any migration. Read `user_version`; a failed read is
    `Integrity` with the check `user_version`. Then run the open invariants that apply at that version: 7 at version
    1 and 26 at version 2 (phase 2 design A.4.7; rule R5 of 3.6). Each must return no row. The seven of version 1:
    a request state not among the 23 or `terminal` disagreeing with it; `pending_approval` without a card; more than
    one live session per agent; a session grant whose session is unknown; an `issued` authorization of a run earlier
    than the newest run; a relied grant id that names no grant of the request's agent; the active profile not
    existing. Failure -> `Integrity` naming the query.

    Amendment (2026-12-08, step P7a, store migration 3; approved by the owner with the merge of its pull request).
    The list holds 29 open invariants: 7 apply at version 1, 26 at version 2 and 28 at version 3. The two new ones
    apply since version 3: I22 (provider calendar of a record) and I23 (connected account without subject) (phase 2
    design A.5).
11. Return `Store`.

Steps 1-5 write nothing to `broker.db`, so a refusal there leaves the file byte-identical (step 1 may create the
directory, step 3 may create a Keychain item when no file exists). Refusals at steps 8 and 10 run no transaction, so
the logical content is unchanged; closing the connection may checkpoint the WAL into the main file.

A failed statement at any step is `Io` when SQLite answers a passing I/O code (`CANTOPEN`, `IOERR`, `FULL`, `NOMEM`)
and `Integrity` otherwise. A bad result, a broken chain, a decode failure or `CORRUPT` stay `Integrity`; a file error
of the store's own (a file where `backups/` belongs) stays `Integrity { check: "backup" }`.

The service then builds `Core` only through `Core::open`, which runs recovery as one transaction (5.8) and the first
pump, at start and at every reopen. Store outcomes:

| Outcome | Broker |
|---|---|
| `OpenError::Config` (build assertions, unusable data directory) | exit 78 before any frame. At a reopen it keeps the earlier reason |
| `Unavailable::{InUse, KeychainLocked, KeyGeneration, Io}` | stay up; `store_unavailable{locked}`; on an owner frame that needs the store, at most every 5 s, try `Core::open` again; on success recovery and the first pump run, then the frame is answered |
| `Unavailable::KeychainRefused` | stay up; `store_unavailable{keychain_refused}`; no reopen in this run |
| `Unavailable::{KeyMissing, WrongKey, KeyKindMismatch, NotEncrypted, NewerSchema, Integrity}` | stay up; `store_unavailable{locked}`; final for the run |

Amendment (2026-12-09, the store's start-up of SQLCipher; approved by the owner with the merge of its pull request).
`OpenError::Config` also has the checks `sqlite start-up` (before step 1) and `key statement` (steps 4 and 6; 3.1). Each
exits 78 when it is met at start. At a reopen the broker keeps the earlier reason, as for the other checks, so a key
statement that first fails at a reopen is not shown and the process does not exit. The earlier reason stays until the
next ask that needs the store and is due opens again. The comment at that reopen in the core's `broker.rs` says the
same. A start-up that passed at start is not run again at a reopen: its success is kept for the process.

In the unavailable mode `hello` answers normally (with `Limits::CD_G0`), every other owner method, `connect_google`
included, answers `store_unavailable` with a message built from the reason alone (example: "The store was written by
a newer Fabric Calendar (schema 2); this build reads schema 1. Nothing was changed."), an agent connect is closed
and an agent call answered `internal`. The `Io` message never tells the owner to move the store aside.

Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). In
the unavailable mode an agent's line or oversized line also closes its connection with no answer, and a count of
refusals is dropped, as a disconnect is. The agent connect and the agent call exist in debug builds only (phase 2
design C.5, ruling R6-14).

### 3.5 Schema version 1 (`crates/fabric-storage/migrations/0001_initial.sql`)

Schema version 2 is described in section A of the phase 2 design and frozen in `tests/fixtures/schema-v2.sql`.

Amendment (2026-12-08, step P7a, store migration 3; approved by the owner with the merge of its pull request). Schema
version 3 is described in section A.5 of the phase 2 design and frozen in `tests/fixtures/schema-v3.sql` (migrations
1 to 3). `migrations/0003_google.sql` adds `provider_accounts` and `provider_calendars`, the Google side of an
account and its calendars. No path of the broker writes them yet.

Timestamps are integer UTC ms. `record`, `action`, `scope`, `card`, `approval`, `report`, `fence`, `grant_ids`,
`relied_grant_ids` columns hold canonical JSON (`fabric_desktop_contracts::canonical`) of the named contract or row
type. The file is the source; this is its content.

```sql
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
  -- store_id, key_kind, schema_version, created_at_ms, notice_sequence, ledger_head_seq, ledger_head_hash
CREATE TABLE runs (run_id INTEGER PRIMARY KEY, started_at_ms INTEGER NOT NULL, ended_at_ms INTEGER,
  clean INTEGER NOT NULL DEFAULT 0 CHECK (clean IN (0,1))) STRICT;
CREATE TABLE counters (name TEXT PRIMARY KEY CHECK (name IN ('pause_epoch','revocation_epoch')),
  value INTEGER NOT NULL CHECK (value >= 0)) STRICT;

CREATE TABLE ledger (
  seq INTEGER PRIMARY KEY,
  operation_id TEXT NOT NULL UNIQUE,
  operation_type TEXT NOT NULL,
  payload_version INTEGER NOT NULL,
  committed_at_ms INTEGER NOT NULL,
  run_id INTEGER,
  actor_kind TEXT NOT NULL CHECK (actor_kind IN ('owner','agent','broker')),
  actor_agent_id TEXT,
  idempotency_scope TEXT, idempotency_key TEXT,
  causation_id TEXT, correlation_id TEXT,
  payload TEXT NOT NULL, payload_hash TEXT NOT NULL,
  previous_hash TEXT NOT NULL, envelope_hash TEXT NOT NULL UNIQUE,
  CHECK ((actor_kind = 'agent') = (actor_agent_id IS NOT NULL)),
  CHECK ((idempotency_scope IS NULL) = (idempotency_key IS NULL)),
  UNIQUE (idempotency_scope, idempotency_key)) STRICT;
CREATE INDEX ledger_correlation ON ledger(correlation_id, seq) WHERE correlation_id IS NOT NULL;
CREATE TRIGGER ledger_no_update BEFORE UPDATE ON ledger BEGIN SELECT RAISE(ABORT, 'ledger is append-only'); END;
CREATE TRIGGER ledger_no_delete BEFORE DELETE ON ledger BEGIN SELECT RAISE(ABORT, 'ledger is append-only'); END;

CREATE TABLE audit (audit_id INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL, run_id INTEGER,
  actor_kind TEXT NOT NULL CHECK (actor_kind IN ('owner','agent','broker')), actor_agent_id TEXT,
  kind TEXT NOT NULL, request_id TEXT, detail TEXT NOT NULL) STRICT;
CREATE TRIGGER audit_no_update BEFORE UPDATE ON audit BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END;
CREATE TRIGGER audit_no_delete BEFORE DELETE ON audit BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END;

CREATE TABLE profile_versions (profile_id TEXT NOT NULL, version INTEGER NOT NULL CHECK (version >= 1),
  record TEXT NOT NULL, created_at_ms INTEGER NOT NULL, PRIMARY KEY (profile_id, version)) STRICT;
CREATE TABLE profile_state (id INTEGER PRIMARY KEY CHECK (id = 1), active_profile_id TEXT NOT NULL,
  active_version INTEGER NOT NULL, revision INTEGER NOT NULL) STRICT;          -- seeded: careful, revision 0
CREATE TABLE preferences (id INTEGER PRIMARY KEY CHECK (id = 1), revision INTEGER NOT NULL,
  settings TEXT NOT NULL) STRICT;                                              -- seeded: revision 0, empty (CD-Q11i)
CREATE TABLE recipient_sets (recipient_set_id TEXT PRIMARY KEY, revision INTEGER NOT NULL,
  deleted_at_ms INTEGER) STRICT;
CREATE TABLE recipient_set_versions (recipient_set_id TEXT NOT NULL REFERENCES recipient_sets,
  revision INTEGER NOT NULL, record TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
  PRIMARY KEY (recipient_set_id, revision)) STRICT;

CREATE TABLE accounts (account_id TEXT PRIMARY KEY, revision INTEGER NOT NULL, state TEXT NOT NULL,
  record TEXT NOT NULL) STRICT;                                                -- contract Account (calendars inside)
CREATE TABLE agents (agent_id TEXT PRIMARY KEY, revision INTEGER NOT NULL,
  paused INTEGER NOT NULL CHECK (paused IN (0,1)), record TEXT NOT NULL,      -- AgentRow (no activity fields)
  enrolled_at_ms INTEGER NOT NULL) STRICT;
CREATE TABLE sessions (session_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents,
  run_id INTEGER NOT NULL REFERENCES runs, started_at_ms INTEGER NOT NULL,     -- last activity: memory only (D35)
  ended_at_ms INTEGER, end_reason TEXT, CHECK ((ended_at_ms IS NULL) = (end_reason IS NULL))) STRICT;
CREATE UNIQUE INDEX sessions_one_live ON sessions(agent_id) WHERE ended_at_ms IS NULL;

CREATE TABLE requests (request_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents,
  call_id TEXT NOT NULL, session_id TEXT REFERENCES sessions, account_id TEXT,
  state TEXT NOT NULL, terminal INTEGER NOT NULL CHECK (terminal IN (0,1)), revision INTEGER NOT NULL,
  received_at_ms INTEGER NOT NULL, record TEXT NOT NULL, action TEXT NOT NULL, scope TEXT,
  card TEXT, card_expires_at_ms INTEGER, approval TEXT,
  relied_grant_ids TEXT NOT NULL DEFAULT '[]',                                 -- JSON list of grant ids (D36)
  reproofs_classification INTEGER NOT NULL DEFAULT 0,
  reproofs_fresh_permit INTEGER NOT NULL DEFAULT 0,
  due_at_ms INTEGER,
  CHECK ((state = 'pending_approval') <= (card IS NOT NULL)),
  UNIQUE (agent_id, call_id)) STRICT;
CREATE INDEX requests_open_by_agent ON requests(agent_id) WHERE terminal = 0;
CREATE INDEX requests_received ON requests(agent_id, received_at_ms);
CREATE INDEX requests_due ON requests(due_at_ms) WHERE due_at_ms IS NOT NULL;

CREATE TABLE grants (grant_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents,
  revision INTEGER NOT NULL,
  term_kind TEXT NOT NULL CHECK (term_kind IN ('one_request','session','until_revoked')),
  action_digest TEXT, session_id TEXT REFERENCES sessions,
  origin_request_id TEXT NOT NULL REFERENCES requests, record TEXT NOT NULL,
  ended_at_ms INTEGER, end_reason TEXT,
  CHECK ((term_kind = 'one_request') = (action_digest IS NOT NULL)),
  CHECK ((term_kind = 'session') = (session_id IS NOT NULL)),
  CHECK ((ended_at_ms IS NULL) = (end_reason IS NULL))) STRICT;
CREATE INDEX grants_live_by_agent ON grants(agent_id) WHERE ended_at_ms IS NULL;
CREATE INDEX grants_live_by_session ON grants(session_id) WHERE ended_at_ms IS NULL;

CREATE TABLE proof_reports (proof_row INTEGER PRIMARY KEY, proof_id TEXT NOT NULL,
  request_id TEXT NOT NULL REFERENCES requests, purpose TEXT NOT NULL,
  prover_kind TEXT NOT NULL CHECK (prover_kind IN ('isabelle','synthetic')),
  record TEXT NOT NULL, recorded_at_ms INTEGER NOT NULL) STRICT;              -- ProofRecord
CREATE INDEX proof_reports_id ON proof_reports(proof_id);                     -- not unique (THEORY 4 item 4)
CREATE INDEX proof_reports_request ON proof_reports(request_id, proof_row);
CREATE TRIGGER proof_reports_no_update BEFORE UPDATE ON proof_reports BEGIN SELECT RAISE(ABORT, 'append-only'); END;
CREATE TRIGGER proof_reports_no_delete BEFORE DELETE ON proof_reports BEGIN SELECT RAISE(ABORT, 'append-only'); END;

CREATE TABLE authorizations (authorization_id TEXT PRIMARY KEY, request_id TEXT NOT NULL REFERENCES requests,
  attempt INTEGER NOT NULL, run_id INTEGER NOT NULL REFERENCES runs, record TEXT NOT NULL, fence TEXT NOT NULL,
  grant_ids TEXT NOT NULL,                                                     -- the fresh proof's authorizing_grants
  issued_at_ms INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('issued','consumed','voided')),
  consumed_at_ms INTEGER, voided_at_ms INTEGER, void_reason TEXT,
  CHECK (expires_at_ms = issued_at_ms + 60000),
  CHECK ((state = 'consumed') = (consumed_at_ms IS NOT NULL)),
  CHECK ((state = 'voided') = (voided_at_ms IS NOT NULL)),
  UNIQUE (request_id, attempt)) STRICT;
CREATE UNIQUE INDEX authorizations_one_live ON authorizations(request_id) WHERE state = 'issued';
CREATE TABLE effects (effect_id TEXT PRIMARY KEY, request_id TEXT NOT NULL UNIQUE REFERENCES requests,
  tool TEXT NOT NULL, account_id TEXT NOT NULL, calendar_id TEXT NOT NULL, action_digest TEXT NOT NULL,
  provider_event_id TEXT, created_at_ms INTEGER NOT NULL,
  attempts_started INTEGER NOT NULL DEFAULT 0, first_attempt_at_ms INTEGER) STRICT;
CREATE UNIQUE INDEX effects_provider_event ON effects(account_id, calendar_id, provider_event_id)
  WHERE provider_event_id IS NOT NULL;
CREATE TABLE attempts (effect_id TEXT NOT NULL REFERENCES effects, number INTEGER NOT NULL,
  authorization_id TEXT NOT NULL UNIQUE REFERENCES authorizations, record TEXT NOT NULL,   -- contract Attempt
  PRIMARY KEY (effect_id, number)) STRICT;

CREATE TABLE commands (command_id TEXT PRIMARY KEY, method TEXT NOT NULL, digest TEXT NOT NULL,
  answer TEXT NOT NULL) STRICT;
```

The file ends with the seeds of the projection: both epochs at 0, the Careful profile (version 1) active at
revision 0, and empty preferences at revision 0 (CD-Q11i).

Projection tables: every table except `meta`, `ledger`, `audit`, `held_result_payloads` and
`observation_evidence` (`NOT_PROJECTION`). Only `apply.rs` writes them from Rust (s16); the
migration SQL writes the seeds (D3, 3.6).

PLAN 11 para 2 families: accounts/selected calendars -> `accounts`; agents/enrollments -> `agents`; sessions ->
`sessions`; immutable profile versions -> `profile_versions`, `profile_state`; recipient groups/versions ->
`recipient_sets`, `recipient_set_versions`; global preferences -> `preferences`; grants/revocation epochs -> `grants`,
`counters`; requests/approvals/relied grants -> `requests`; proof reports -> `proof_reports`; effects/attempts ->
`effects`, `attempts`; consumed authorizations -> `authorizations`; command deduplication -> `commands`,
`requests(agent_id, call_id)`; audit lifecycle -> `ledger`, `audit`; schema migrations -> `user_version`,
`meta.schema_version`, ledger `schema.migrated`; token refs, provider observations, results -> CD-W05 migration 2+.
Per-account namespacing: every scope, calendar and effect names its account; a calendar is always named with its
account, so the same calendar id in two accounts is two calendars. `TrustedFacts` carries every connected account
(11.3 W2).

What `apply` guards (each mutation runs in a savepoint, so a refused guard leaves no part of it; a refusal is
`StoreFault::Invariant` and halts):
- `StoreCreated` and `SchemaMigrated` are the migration runner's; `WriteTx::apply` refuses them.
- Requests: `RequestInserted` has status `received`, revision 1 and `request.tool == action.tool()`; a move follows
  `RequestState::can_transition_to`; `CardOpened` comes before the move to `pending_approval` (the CHECK above);
  `ApprovalRecorded` only while the request is `pending_approval`.
- Revisions: `AgentPut`, `AccountPut`, `RecipientSetVersionAdded`, `ProfileVersionAdded` (version) start at 1 and
  rise by exactly 1; `RequestMoved`, `GrantEnded`, `ProfileStateSet`, `PreferencesPut` rise by 1;
  `ProfileVersionAdded` never touches the profiles revision. `CounterRaised` refuses only a decrease. Re-proof counts
  never decrease.
- Grants: `GrantInserted` has revision 1, is not ended, and its origin request is of the same agent; an ended grant
  never changes. `GrantInserted` comes before a `ReliedGrantSet` naming it, and every relied id is a grant of the
  request's agent.
- Authorizations: `AuthorizationIssued` is of the current run, `grant_ids[0] == authorization.grant_id`, every id a
  grant of the authorization's agent, and each issue of one request takes a new `attempt` number
  (`UNIQUE(request_id, attempt)`). `AuthorizationConsumed` needs `issued`, `at_ms < expires`, the current run.
  A voided authorization is never consumed or voided again.
- Effects: `EffectReserved` has the request's tool, a `provider_event_id` if and only if the tool is a create, no
  attempt yet. `DispatchIntent` needs `attempt.number == effects.attempts_started + 1`, a `consumed` authorization of
  the same request.
- Sessions: `SessionStarted` is of the current run and a known agent; a session ends once.

### 3.6 Migrations and backup

- `SCHEMA_VERSION = 2`; `MIGRATIONS: &[Migration { to, sql }]`, SQL via `include_str!`; a list with a gap is
  `OpenError::Config { check: "migration list" }`. Each migration runs in one transaction that sets `user_version`
  and `meta.schema_version` and appends one `schema.migrated` ledger row with `run_id` null. Migration 1 of a new
  store writes one row whose payload is `[SchemaMigrated {0, 1}, StoreCreated {..}]`: no separate `store.created`
  row is written, though the type stays in the list of section 4. The migration SQL may seed projection rows (version
  1 seeds `counters`, `profile_state`, `preferences`); `verify_replay` runs the same SQL at each `SchemaMigrated`.
- A migration row's `committed_at_ms` is `max(OpenOptions.now_ms, the last committed_at_ms)` (no earlier row for
  migration 1 of a new store): the core clock does not exist yet, and a wall clock that went back between two runs
  must not write a decreasing ledger time, which the next start's `verify_chain` would refuse as `Integrity` for
  good (D34; s08). The backup name's `at_ms` is the same value. A failure inside migration 1 rolls back to a file
  with no tables, which the next open treats as not created (3.4 step 7).
- Released migration SQL is frozen: a test compares migration 1 on an empty database with `schema-v1.sql`, and
  migrations 1 and 2 on an empty database and a store made by `Store::open` with `schema-v2.sql`.

  Amendment (2026-12-08, step P7a, store migration 3; approved by the owner with the merge of its pull request).
  `SCHEMA_VERSION = 3`, and `MIGRATIONS` has three entries, the third `migrations/0003_google.sql`. A store made by
  this build starts with three `schema.migrated` rows, so its head is 3. The test compares migration 1 alone with
  `schema-v1.sql`, migrations 1 and 2 with `schema-v2.sql`, and migrations 1 to 3 and a store made by `Store::open`
  with `schema-v3.sql` (phase 2 design A.5 and A.8.2).
- Before migrating a created store: `wal_checkpoint(TRUNCATE)` (busy -> `StoreFault::Busy`), then
  `backups/broker-v{n}-{store_id}-h{ledger_head_seq}-{at_ms}.db` (the name binds schema and ledger watermark) via
  `ATTACH ... KEY "x'..'"` (statement in `Zeroizing<String>`, errors mapped to fixed text);
  `SELECT sqlcipher_export('backup'); DETACH` (macOS) or `VACUUM INTO` (elsewhere). Then reopen the backup read-only
  with the same key, run `verify_chain` and `verify_replay` on it, and check its head and version equal the name's
  (PLAN 11 para 8 "verifies replay"). Failure removes the backup file, leaves the store unavailable (`Integrity`,
  `check: "backup"`, or `Io` for a passing I/O code) and the store file unchanged. Since store version 2 the rows of
  `held_result_payloads` are deleted in the copy before it is verified, when the copy has that table (A.7).
- No reverse migration; downgrade = restore the backup by hand (PLAN 11 para 8). Backups contain no token.
- The rules R1 to R11 in the next bullet are those of ADR-115's amendment, copied word for word. They are not the
  risks of section 11 of this design, which use the same letter. "A.7" above is section A.7 of the phase 2 design.
- **Migrations without version-aware replay (amendment, 2026-11-17, accepted by the owner 2026-11-22).** Replay applies
  this build's apply code to every ledger row, and runs each migration's SQL at its `SchemaMigrated` row, so a row
  committed before migration N is applied while the replay database's `user_version` is below N. Until replay chooses
  its apply and decode rules by version, every migration and every change to replay code keeps these rules.

  - **R1 Only add.** A migration only creates tables, adds nullable or constant-defaulted columns
    (`ALTER TABLE ... ADD COLUMN`), and creates indexes and triggers on its own tables. It never drops, renames or
    retypes a column, changes a constraint, backfills other than by a constant default, or changes a seed of an
    earlier migration. Released migration SQL is frozen; its number is taken when it merges to main and is never
    reused.
  - **R2 New tables, new variants.** A new table is written only by mutation variants added with it, and, for a
    table outside the projection, by the store calls R9 names. An existing variant's apply writes the same tables
    and columns as before and never refuses a row it accepted before. It may read or write a table of migration N,
    or refuse more, only on a branch taken when the database's `user_version` is at least N; a row committed before
    N is applied below N and cannot take the branch. Each branch is named here with its test (the replay of the
    frozen stores of version N-1 and a unit test of the branch at version N). For migration 2: `ReadTx::grant` and
    `ReadTx::grant_agent` also look in `enrollment_grants` (G1, G2); `GrantEnded` ends a row of `enrollment_grants`
    (G3); `GrantInserted`, `SessionStarted` and `RequestInserted` refuse an agent whose enrollment is not approved,
    and `GrantInserted` a grant id that `enrollment_grants` holds (G4, G5, G8); `AgentPut` accepts a new row for an
    id that has an enrollment only while that enrollment is pending with a key, and refuses an update once it is
    removed (G7); `EffectReserved` refuses a tool that changes no calendar (G9). A reader that no guard uses may read
    a later table behind the same gate (G6: `live_grants`, `grants_of_agent`). Migration 3 names none.
  - **R3 Readers of guards.** No reader used by a guard during replay names a column of a later migration.
    `EFFECT_COLUMNS` (`crates/fabric-storage/src/read.rs`), read by the guard of `DispatchIntent`, keeps the
    ten columns of version 1; later columns of `effects` are read by queries of their own.
  - **R4 Constraints of new tables.** A new table carries no CHECK that lists values or fixes a text format; apply
    guards and one open invariant check those. Structural CHECKs (paired NULL columns, `revision >= 1`, `number >=
    1`) and UNIQUE indexes stay. A projection table never has a foreign key to a table outside the projection.
  - **R5 Invariants by version.** Each open invariant states the schema version it starts at (`since`) and, when a
    later version replaces it, the last version it applies to (`until`). The check at open skips an invariant
    outside the store's version.
  - **R6 Stored shapes only widen.** A stored JSON shape (a row type, a contract type kept in a `record` column or
    in a ledger payload, a `Mutation` variant) gains only optional members, left out when absent and defaulted when
    read. An enum gains only values. A new `Mutation` variant ships with the migration that creates what it
    writes; no code that writes one merges before it. A new optional member and a new value of a stored enum that
    need no new table or column ship no later than the first code that writes them, with the record R7 asks.
  - **R7 Contract code is replay code.** The contract crate's encoders of stored types, and the contract functions
    that apply calls (`RequestState::is_terminal`, `RequestState::can_transition_to`, the decoders), may only widen
    from one schema version to the next. A change that is not a widening records why no committed row is affected.
    A test in the contract crate pins every version 2 fixture of a stored type byte for byte.
  - **R8 Values come from the core.** Ids, times and every other new value are made in the core and carried in the
    mutation, never made while applying. An apply guard never compares a value with a constant that may change (a
    lifetime, a size, a count); the core checks those.
  - **R9 Content outside the ledger.** Content kept outside the ledger and the projection lives in tables named in
    `NOT_PROJECTION`, written by named store calls in the same SQLite transaction as the mutation that names it.
    The ledger names such content by a random id, never by a digest of the content.
  - **R10 Operation types.** A new operation type is added by a dated amendment of D2 and ships in the pull request
    of the migration that lets it be written. `payload_version` stays 1.
  - **R11 What a migration's pull request carries.** The raised `SCHEMA_VERSION`, the frozen `schema-vN.sql`, a
    frozen store of version N-1 written by the code of version N-1, the rehearsal on it, and every list that names
    tables: `PROJECTION_TABLES` (fitness and replay tests), `replay_differs`, `NOT_PROJECTION`, the replay model.

  Version-aware replay is not built now. It is needed before the first migration that cannot keep R1 to R9. It
  takes: apply rules and guard readers chosen by the replay database's `user_version`; one decode type per
  `payload_version`, with `verify_chain` accepting every known version; and a rehearsal migration that alters a
  projection table.
- Under `payload_version` 1 a stored JSON shape (a `Mutation` variant or a record it holds) may gain a member only
  when the member is optional, left out when absent (`skip_serializing_if`), defaulted when read, and its decoding
  accepts values it does not know. Then every earlier row, and every row without it, keeps its bytes, and older
  builds of the same schema decode it (`Mutation` has no `deny_unknown_fields`). Any other change needs a
  `payload_version` bump. The first such member is `RequestMoved.undecided_cause` (4); s18 pins the bytes of a
  payload of every variant as written before it, and s21 its tolerant decoding.

---------------------------------------------------------------------------------------------------------------------

## 4. Ledger and envelope (RD-14; ADR107 D1-D3; ADR-115)

Rule: every projection change is a `Mutation` applied inside `Store::write`; at commit exactly one ledger row is
appended for the transaction (if it applied at least one mutation) and the head in `meta` is updated in the same
transaction. The projection is the fold of the mutations: `verify_replay` rebuilds an in-memory database from the
ledger (running migration SQL at each `schema.migrated`) and compares every projection table. `Store::write` refuses
an operation type outside the list below and a row dated before the last one (D34). A fault that ends the
transaction poisons the `WriteTx`: every later `apply`, `notify` or `audit` of the closure fails, and the write
returns the fault even when the closure went on, so no part of a failed write commits.

The envelope is proposed to the owner as ADR-115 (Q1) and implemented as written (L4). If the owner changes it,
every hash vector changes.

| Field | Rule | ADR107 D2 |
|---|---|---|
| `seq` | gap-free from 1 | `device_sequence` (`meta.store_id` stands for `device_id`) |
| `operation_id` | `op-` + 32 hex (128 random bits), generated by `fabric-storage` | `operation_id` (no UUIDv7 in tree) |
| `operation_type`, `payload_version` | list below; version 1; unknown type or version fails verification | same |
| `committed_at_ms` | the step's `now` from the core's clock (D34); never below the previous row; `verify_chain` checks it | replaces HLC |
| `run_id` | the current run after the write's mutations (so the recovery row carries the new run and the quit row the ending run); null only on migration rows | new |
| `actor_kind`, `actor_agent_id` | `owner`, `broker`, or `agent` + the agent id the adapter authenticated | **the agent field** |
| `idempotency_scope`, `idempotency_key` | rule below; UNIQUE | same |
| `causation_id`, `correlation_id` | cause: the owner command id, the agent call id, or the proof id of the report being settled; null otherwise. Correlation: the request id; null on rows not tied to a request (connect, disconnect, seed, timers, start, quit, the health write) | same |
| `payload`, `payload_hash` | canonical JSON `{"mutations":[...]}`; `sha256_hex(payload)` | same |
| `previous_hash`, `envelope_hash` | see below | `previous_device_hash` (SHA-256, no BLAKE3 in tree) |
| absent | `space_id`, `key_epoch`, HLC, COSE signature | deferred to ADR107 S1 (PLAN 11 para 3) |

`RequestMoved` may carry `undecided_cause`, the broker's cause of a move to `undecided` (5.7), as its bare stored
text. It is written only on that move, and every such move this build writes carries it: `WriteTx::apply` refuses a
move to `undecided` without a cause and a cause on any other move, beside its other write-only refusals, and
`ledger::append` refuses a cause in a commit whose `correlation_id` is not that request's id. Replay applies neither
rule and writes the member into no table, so a verified row of an older build (no member) or of a newer one (a cause
this build does not know) replays to the same projection (s20, s23). `ReadTx::undecided_cause_of(request_id)` reads
it with SQLite's JSON functions over the request's committed ledger rows (`correlation_id` = request id, the index
`ledger_correlation`): SQLite parses each row's payload and the query returns one text, the cause of the request's
newest move to `undecided`; an unknown text, another JSON type or no member reads as no cause (s22). The value is
ledger-only: no table holds it, so replay does not compare it and only the chain protects it, until a version-aware
replay (CD-W05) may build a column from it.

Idempotency: `owner_command`/`<command id>` on a command's transaction or on its `owner.refused` transaction (only
one of the two ever commits for one id); `agent_call`/`<agent_id>/<call_id>` only on the transaction that inserts the
request; `startup`/`<run id>` on the recovery transaction. Every other transaction carries none: a repeated agent
call and `fabric_request_status` write nothing at all, and session starts and ends, timers, the pipeline and quit
carry `None`. A UNIQUE violation is therefore a fault (5.2), never a normal repeat.

```text
envelope_hash = sha256_hex("fabric-broker-ledger-v1\n" + canonical({seq, operation_id, operation_type,
                payload_version, committed_at_ms, run_id, actor: {kind, agent_id}, idempotency: {scope, key} | null,
                causation_id, correlation_id, payload_hash, previous_hash}))
previous_hash = envelope_hash of seq - 1; "0" x 64 for seq 1
```

No signature: the signing key would sit beside the store key, readable by the same process; it adds nothing against
anyone who can rewrite the store (same-user malware is an accepted residual, PLAN 4.3 para 2). The chain detects
edits, reordering and truncation inside the file; SQLCipher's page HMAC detects page tampering. Not detected: the
whole file replaced by an older copy (R14). Canonical JSON, not CBOR (CBOR via `fabric-token` links `fabric-policy`,
RD-9).

Operation types (fixed; tests target them by name): `store.created`, `schema.migrated`, `broker.started`,
`broker.quit`, `broker.seed`, `owner.decide_request`, `owner.pause_agent`, `owner.revoke_grant`, `owner.save_profile`,
`owner.save_preferences`, `owner.save_group`, `owner.disconnect_google`, `owner.refused`, `agent.connect`,
`agent.disconnect`, `agent.call`, `timer.session_idle`, `request.advance` (pump steps, and the prover-health write,
which only notifies and appends no row), `request.proof` (results and the watchdog), `request.authorize` (only an
accepted fresh Permit that authorizes), `request.dispatch` (the handoff, or its void), `request.attempt`.
Store schema version 2 and 3 add the types of the ADR-115 D2 amendment.

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). The
write of the agent channel's state (`Input::AgentChannel`, 10.4) is a `request.advance` too: it only notifies and
appends no row (phase 2 design, ruling R6-57).

Amendment (2026-12-08, step P7a, store migration 3; approved by the owner with the merge of its pull request).
`OPERATION_TYPES` has 40 names. The six of store version 3 are `owner.connect_google`, `provider.connect`,
`provider.calendars`, `provider.auth_lost`, `provider.revoke` and `owner.refresh_calendars` (phase 2 design A.6). No
path of the broker writes them yet.

Access audit (`audit` table; not chained, never replayed, same writer, fail-closed for the first four kinds):
`request_details_full` (owner `get_request_details` with `redaction: full`, detail `{frame_id}`, committed before the
answer); `command_reused` (detail `command_id, method, stored_method`); `unknown_agent` (actor broker, detail
`agent_id, connection`; one row per connection attempt); `not_permitted` (actor broker, detail `connection, call_id,
tool`); and `agent_busy`: the first `busy` of an agent opens a window of 60 s in memory that counts its `busy`
refusals; when the window ends (a pump step) or at quit one row `{agent_id, window_start_ms, window_end_ms, count,
limits}` is written; a crash loses at most the open window's count (R16). Audit-only writes use `Store::write_audit`
and append no ledger row. One logical request = one `requests` row + many ledger rows with `correlation_id` = request
id (PLAN 11 para 3, PLAN 5 R09).

Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request).
Failed handshakes have their own kind, `handshake_failed` (actor broker): the first failure of a cause opens a window
of 60 s in memory that counts that cause's failures for one agent id, or for none; when the window ends (a pump step)
or at quit one row `{cause, enrollment_id, window_start_ms, window_end_ms, count}` is written, in the same audit write
as the ended `agent_busy` windows (phase 2 design C.6.5). A failure is counted under an agent id only when the store
holds that id. `unknown_agent` is written only by a debug build's connect, for an id that is not a seeded agent's
(ruling R6-14). `not_permitted` is written only for a debug build's call (`AgentInput::Call`) on a connection with no
live session. On a connection with no binding, a line that is neither an `agent_hello` with no challenge open nor an
`agent_prove` after a challenge is refused `not_permitted` with the handshake's one message; a line that does not
decode gets its own refusal. Either way the connection is closed, the line is counted `frame_before_hello` in a
`handshake_failed` window, and no `not_permitted` row is written (phase 2 design C.6.2, ruling R6-51).

---------------------------------------------------------------------------------------------------------------------

## 5. Application service

### 5.1 One writer

`Broker` is a pure state machine on the main thread; the caller passes the raw wall-clock `now_ms` each call (the
executable reads `SystemTime`, not a start time plus `Instant`, because `Instant` on macOS does not advance while the
Mac sleeps). It owns the one `Store`. Workers (stdin reader, prover, provider, later agent adapters) never touch the
store; their results come back as `Input`s. Revoke and pause are ordinary inputs, so they never wait behind a proof
(PLAN 5, PLAN 8), and all accounts' authority transitions are serialized. `handle` reads the step's `now` once, runs
due work, then the input, then due work again, so a step the input made due (an approval's fresh proof) starts
without waiting for the next wake-up; notices of the first pump precede the answer. A pump takes due requests one at
a time, at most 10 000 steps per pump (a bound against a fault of the pump, not a limit of normal work).

`Core` is built only by `Core::open` (10.5): open the store through the `Opener`, start the clock, run the recovery
transaction (5.8), run the first pump. `Broker::start` and the reopen path both use it.

In memory only (safe to lose; every restart ends every session anyway): in-flight proof jobs (job id -> request id,
purpose, action digest, fence, deadline, the grant ids of the job's `facts.grants`); agent connections (connection
-> agent id, session id); agent activity (D35: per live session `last_active_ms`, per agent `last_tool_call_ms`);
open `busy` audit windows; the subscription flag, the 256-notice ring and its base; the last reopen attempt; the
clock. After a halt (D7) every call answers the halt again; after `quit` nothing more is taken.

Clock (D34). At `Core::open`: `last = max(raw, last committed_at_ms)` (the last row may be a `schema.migrated` row
of this open, already floored, 3.6), `offset = last - raw` (0 when the wall clock is ahead). Each step:
`t = raw + offset`; if `t < last` then `offset += last - t` and `t = last`; `last = t`. Every `now` of the step
(decisions, lifetimes, `committed_at_ms`) is that `t`; `Core::write` sets `OpMeta.now_ms` to it. A backward
wall-clock step mid-run neither halts nor lowers time; the elapsed time across the step counts as zero, and after it
lifetimes (authorization 60 s, idle 30 min, card 24 h) run at wall rate. A forward step shortens them (fail-closed).
When the offset changes the step adds one stderr line to `Output.stderr` ("the clock went back <n> ms; time
continues from the last commit").

### 5.2 Steps, atomicity, halt

Each step is one `Store::write(OpMeta, |tx| ...)`: reads and decisions inside the transaction, mutations, notices,
audit rows, one ledger row, `COMMIT`. Frames, jobs and changes to the in-memory activity are built from the closure's
returned value only after commit. A closure returning `TxError::Refused` rolls back and appends nothing. A
`TxError::Fault` (I/O, busy, constraint, `apply` invariant) halts: the frame in hand gets `store_unavailable{locked}`
(owner, with a fixed message) or `internal` (agent); `Output.halt` holds the fault (its Display is fixed text, D37);
the jobs of the halted step are dropped, including those an earlier commit of the same step queued (`Output.jobs` is
empty in a halted output; a `dispatching` committed earlier becomes `outcome_unknown` at the next start); main writes
the frames, prints one stderr line, exits 75. The next start runs every check (3.4).

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request).
A committed `dispatching` change becomes `outcome_unknown` at the next start. A committed `dispatching` read has its
attempt finished `no_answer_in_time`, and BD8 decides between `retry_wait` and `terminal_failure`
(`retry_budget_exhausted`) (section 5.8; phase 2 design, ruling R5-155).

### 5.3 Commands (CR 4, 7; PLAN 9.1)

1. Frame/protocol/schema refusals: `refusal_answer` (moved from BR `spike.rs`); never stored.
2. `connect_google`: `unknown_method`, "This build cannot connect a Google account yet; CD-W05 adds it."; not stored
   (CR 5 reserves that code for a method the channel does not have; CCR-1).
   Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request).
   In a run with a Google provider attached `connect_google` is a command handled from step 3 on, operation type
   `owner.connect_google`; in every other run step 2 stays as written, with the same text (phase 2 design D.8.1,
   rulings R8-46 and R8-56). No binary attaches Google before the third pull request of step P7b, which rewords the
   text (ruling R8-47).
   Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request).
   In a run without Google `connect_google` is refused `unknown_method` with "This run of Fabric Calendar is not set
   up for Google, so it cannot start a sign-in. Nothing was changed.", not stored, and `refresh_calendars` with a text
   of its own, "This run of Fabric Calendar is not set up for Google, so it cannot list calendars. Nothing was
   changed.", not stored (CORE `owner/frames.rs` `CONNECT_GOOGLE_MESSAGE` and `REFRESH_CALENDARS_MESSAGE`; phase 2
   design, rulings R8-81 and R8-83). The binary attaches Google from this pull request on (phase 2 design E.1.2).
3. Look up `commands` by frame id: same `OwnerRequest::command_digest()` -> the stored answer, byte for byte, nothing
   written, no notices; different digest -> `command_reused` (+ audit row through `write_audit`, committed before the
   answer).
   Amendment (2026-11-22, approved by the owner with the merge of the pull request of migration 2). A version 2
   `pause_agent` answer is given again with the agent members that schema version 3 added.
4. Run the command in one write (idempotency `owner_command`/id, causation the command id; `decide_request` also
   carries the request id as correlation): mutations, notices, `CommandAnswered` with the answer line (including
   `commit_sequence`). Commit, then answer: the command's notices (written while subscribed) come first, then its
   response.
5. A decided refusal (`not_found`, `conflict`, `stale_request`, `invalid_params`, `expansion_not_acknowledged`):
   rollback, then a write of type `owner.refused` with only `CommandAnswered`; then answer.
6. `expected_revision` mismatch -> `conflict{current_revision}`, except `decide_request` (`stale_request`, D22).
7. A failed read or write answers the frame in hand `store_unavailable{locked}` with fixed text and halts (5.2).

### 5.4 Revisions, notices, subscribe

- Each record revision rises by exactly 1 per change (`apply` enforces); a request's revision rises on every move.
- Agent revision: rises by 1 in each commit that enrolls (or seeds) the agent, that a `pause_agent` naming it makes,
  or that starts or ends its session (durable changes of the `Agent` record), never by more than 1 in one commit: a
  connect that replaces a live session ends the old one with `SessionEndReason::Replaced` (and closes the old
  connection), for which `end_session` neither raises the revision nor emits the agent notice, and the
  `SessionStarted` of the same commit raises it once and emits one agent notice (5.5; c30). Activity never raises it
  (D35): the `Agent` view joins `session.last_active_at` and `last_tool_call_at` from memory, and a call sends no
  notice. So an active agent cannot starve `pause_agent{expected_revision}`; a `conflict` carries
  `current_revision`, which the page may use at once. The two activity fields are live, outside the cursor: two
  snapshots at one cursor may differ in them (CCR-17, R23).
  Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). An
  agent's revision is the sum of its enrollment's and its agents row's revisions (6.1). `add_agent` makes it 1. It
  also rises by 1 in the commit that stores a key the agent proved (`agent.prove_key`), by 2 in `approve_agent` (the
  new agents row at revision 1 and the enrollment's revision + 1), and in `remove_agent` by 1, or by 2 when the removal
  ends a live session. A commit that changes the agents row alone still raises it by at most 1 (phase 2 design C.2.1).
- Profiles revision (D20): every `save_profile` commit applies exactly one `ProfileStateSet` with the active profile
  id and version after the command and `revision + 1`; `ProfileVersionAdded` never touches it.
- `WriteTx::notify(change)` assigns `meta.notice_sequence + 1` inside the transaction; sequences never repeat across
  restarts; a refused write takes none. `get_snapshot.cursor = meta.notice_sequence`.
- `commit_sequence` is the last notice of the command: `decide_request` the request notice (grant notice first);
  `revoke_grant` the grant notice; `pause_agent` the last agent notice; `save_profile` the profiles notice;
  `save_preferences` the preferences notice; `save_group` the set or set-deleted notice (grant notices first);
  `disconnect_google` the account notice, emitted after its grant notices and its `request` notices
  (`pending_approval -> stale`).
- After commit, notices enter the ring (last 256 of this run); they are written to stdout only while subscribed. The
  service's own writes (pump, agent, proofs, attempts, seed, quit) are published by the facade after each phase; a
  command's notices go back to the owner channel, which writes them before its response.
- Ring base: at every `Core::open` the ring empties, the subscription ends, and the base becomes
  `meta.notice_sequence` read before the recovery transaction; the recovery's and the first pump's notices are rung.
  `subscribe(cursor)`: `cursor > notice_sequence` -> `snapshot_required` error; `cursor < base` or the ring no longer
  holding every notice after `cursor` -> `snapshot_required` error; otherwise answer `{cursor}` (the requested one)
  and write the ring's notices after it. A page that took a snapshot right after a restart therefore subscribes
  without a loop. A second `subscribe` replaces the first; a refused one leaves an existing subscription as it was.
  The first successful `subscribe` of the process sets `Broker::subscribed()` (5.10).
- One step producing more than 256 notices while subscribed: write one `snapshot_required` change whose `sequence`
  is the first unsent notice's, end the subscription (CCR-4).
- A notice over the frame bound is never written: it becomes one `snapshot_required` change with its sequence, ends
  the subscription, and the later notices of the step are dropped (D38).

### 5.5 Sessions, activity and grant terms (PLAN 7; CR 10; ADR108 D4)

| Term | Bound to | Valid at use iff | Ends with |
|---|---|---|---|
| `one_request` | action digest; origin request | not ended; used only by its origin request, which is not terminal | `consumed` in the commit that makes the origin request terminal; `revoked_by_owner`, `account_disconnected`, `authority_reduced` |
| `session` | session id | not ended; the session is live in memory for the current run; `now - last_active < 1_800_000` | `session_disconnected`, `session_idle_timeout`, `app_quit`, `broker_restart`, and the reasons above |
| `until_revoked` | nothing (`expires_at: null`) | not ended | `revoked_by_owner`, `account_disconnected`, `authority_reduced`, `agent_removed` |

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The row
`one_request` now reads as D18 amended has it (phase 2 design B.7.1, ruling R5-158). A read's one-request grant is valid
at use iff it is not ended and no release row names the read as its subject, whatever the read's state. It is used by
the read and by a `fabric_request_result` request of the same agent that names the read, only while the read's result is
held for the agent now (ruling R5-186). Besides the reasons in the row it ends `consumed` at the release of the read's
result, `result_expired` at the purge after 24 hours or at a start, and `account_disconnected` at the purge of a
disconnect (ruling R5-159). A one-request grant of any other origin is valid as the row says.

- Validity is a predicate checked wherever a grant is used (facts, proof acceptance, dispatch); sweeps only make
  endings durable. A session grant from an earlier run is invalid before the recovery commits, because no session of
  an earlier run is in memory.
- A one-request grant stays live until its origin request is terminal, also while `applied` or `outcome_unknown`
  (D18; the desktop README says so, R19). Its `used` fact (L6) is true once the change it permits was applied (the
  origin request reached `applied` or `reconciled`); for a read it will be true once the result is released
  (CD-W05/W06).

  Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A
  read's one-request grant stays live after the read ends `reconciled` with a held result, until the result is released
  or purged or an owner action ends the grant (D18 as amended, ruling R5-158). Its `used` fact is the phase 2 design's
  B.7.2 (`grants::origin_terms`): for a read, a release row names the read as its subject; for a change, the change
  reached `applied` or `reconciled`; for a list, the list reached `completed`. `used` is computed with the facts and
  never stored.

- `AgentInput::Connect` for a registered agent starts a session in the current run (`SessionStarted`, agent revision
  + 1, agent notice; idempotency none) and sets its in-memory `last_active_ms` to `started_at_ms`. An agent's live
  session is ended first in the same commit (`SessionEnded{Replaced}`; its session grants end `session_disconnected`
  with their grant notices); `Replaced` raises no agent revision and emits no agent notice, so the commit raises the
  revision once (5.4). Unknown agent: connection closed, `unknown_agent` audit row, nothing else stored.
  `AgentInput::Disconnect` ends the connection's session only when it is still the agent's live one.

  Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A
  disconnect first drops the connection's held answers with no reply (5.7). A connect of an unknown agent on a
  connection id that is bound first does what a disconnect does: it drops the held answers, removes the binding and ends
  the session when it is the agent's live one. Then it closes the connection and writes the `unknown_agent` audit row. A
  held list on that connection is cancelled in that step and never released (phase 2 design B.8.4, ruling R5-135).

  Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). The
  debug connect (`AgentInput::Connect`, debug builds only) starts a session only for a seeded agent: an agents row
  with no enrollment. For any other id, an agent the owner added included, it closes the connection and writes the
  `unknown_agent` row. It is not counted among the handshake's session starts (rulings R6-14 and R6-38). An enrolled
  agent gets a session only through a proved handshake: an `agent_prove` of an approved agent with its stored key
  (phase 2 design C.6.4 row f), one `agent.connect` commit through the same session start, at most 6 per agent in
  60 s; one more is answered `busy` and its connection closed. A session also ends `agent_removed`: `remove_agent`
  ends the agent's live session and every live grant of the agent `agent_removed` (phase 2 design C.3.3 and C.12).

- A call on a connection with no live session of its agent is answered `not_permitted` and audited (`not_permitted`).

  Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). On
  a connection with no binding, a line that is neither an `agent_hello` with no challenge open nor an `agent_prove`
  after a challenge is refused `not_permitted` with the handshake's one message, "The broker refused this
  connection." The connection is closed, and the line is counted `frame_before_hello` in a `handshake_failed` window
  (phase 2 design C.6.2). A line that does not decode gets its own refusal, and is closed and counted the same way.
  Neither writes a `not_permitted` audit row. A bound connection whose session ends is closed in the step that ends
  it, and a line on a closing connection is dropped. The audit row `not_permitted` is written only for a debug
  build's call (`AgentInput::Call`) on a connection with no live session (ruling R6-51).

- Activity (D35): every other `AgentInput::Call`, `fabric_request_status` included, sets the session's
  `last_active_ms` and the agent's `last_tool_call_ms` in memory. Nothing is written and no revision changes. A status
  poll therefore keeps a session alive (R20); a poll of a request of another agent is `not_found`. A session's
  `last_active_ms` starts at its `started_at_ms` (connect), so the contract's required `Session.last_active_at`
  always has a value and a session with no call idles 1 800 000 ms after its connect. Only the agent's
  `last_tool_call_ms` (contract `Agent.last_tool_call_at`, nullable) is absent until the agent's first call in the
  run; no session survives a restart (5.8). The idle deadline of each live session (`last_active_ms + 1_800_000`) is
  part of `Broker::next_due_ms`; at the deadline one commit (`timer.session_idle`) ends the session
  (`SessionEnded{IdleTimeout}`), its grants, and raises the agent revision. 1 800 000 ms =
  `Limits::CD_G0.session_idle_timeout_seconds`, kept equal by hand to the theory's `session_idle_timeout_ms`
  (THEORY note B).

  Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request).
  `agent_cancel` is not activity: on a bound connection with a live session it is answered at once with `{held}` and
  changes nothing in memory (phase 2 design B.8.2, ruling R5-104). A call refused `prover_unavailable` is activity, as
  every other call is.

- The boundary is the theory's: `session_live` holds while `now < last_active + session_idle_timeout_ms`.
  `activity::session_live_at` states it once, and the validity predicate, the idle end and its deadline all use
  it. So at `last_active + 1_799_999` a session decision is accepted and the job carries the session, and at
  exactly `last_active + 1_800_000` the session has ended `idle_timeout`, its grants `session_idle_timeout`, a
  session decision is refused at `/params/duration` and a call on the old connection is `not_permitted` (c39).
  Before the duration rule the core kept a session 1 ms longer than the theory.
- Grant fields from the approval: `purpose` = the action's `task`; `tools` = `[action.tool()]`; `scope` = the card
  scope; `term`; `origin` = `{request_id, approval_digest}`; `policy` = active profile id and version;
  `revocation_epoch` = counter at creation (CCR-5); `revision` 1; `ended` null. A `session` duration binds the agent's
  current live session, which may be a later session than the one the request came from (PLAN 7 "bind to the
  registered agent session and current broker run").

  Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A
  list's grant has the purpose `""` and the scope that names no calendar, since a list names no task and no calendar
  (phase 2 design C.4.2, ruling R5-112).

### 5.6 Epochs and the fence

- `pause_epoch` +1 in every `pause_agent` commit that sets `paused = true` on at least one agent. Resume changes no
  epoch and revives nothing.
- `revocation_epoch` +1 for each grant a transaction ends (any reason, including session ends and consumption), and
  once in every transaction that activates a profile, saves a version of the active custom profile, saves or deletes
  a recipient set or disconnects an account when it ends no grant, or changes an account's state or calendars.

  Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). The
  revocation epoch also rises once in a `select_calendars` commit that changes the selected flag or the Agent Drafts
  flag of a calendar and ends no grant (a grant's end raises it itself), and once in a `save_preferences` commit that
  changes the set of warning calendars; a reordered list is no change (phase 2 design D.9.3, D.9.4 and DD10, rulings
  R5-70, R5-71 and R5-86). The raises for a sign-in outcome and a calendar list come with step P7b.

  Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). The
  revocation epoch also rises once in a `remove_agent` commit that ends no grant; a grant's end raises it itself
  (phase 2 design C.3.3, ruling R6-18).

  Amendment (2026-12-08, step P7b, first pull request; approved by the owner with the merge of its pull request). The
  revocation epoch also rises once in a `provider.calendars` commit that changes an account's calendars and ends no
  grant; a grant's end raises it itself, and a list that changes no calendar raises nothing (phase 2 design D.9.2,
  rulings R8-31 and R8-32). Only a run with a Google provider attached lists calendars. The raise for a sign-in
  outcome comes with the second pull request of step P7b.

  Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request). The
  revocation epoch also rises once in each of these commits, which change an account's state: a `connect_google`
  commit (`owner.connect_google`); the `provider.connect` commit of an applied sign-in outcome, and of a sign-in's
  watchdog that cancels the account; a `provider.auth_lost` commit that makes a connected account
  `reauthentication_required`; and the recovery of `broker.started` when it changes an account that was
  `awaiting_consent`, once for all of them (phase 2 design D.8.1, D.8.2, D.8.4, D.8.6, D.9.4 and DD15, rulings
  R8-35, R8-54, R8-57, R8-58 and R8-59). An outcome or a watchdog that changes no account raises nothing. Only a run
  with a Google provider attached makes the first three; recovery's rule holds in every run, and changes nothing on a
  store with no provider account.

- `Fence { pause_epoch, revocation_epoch, event_revision }` is read with the facts of each proof (one read
  transaction) and stored with the proof and the authorization. A proof result is accepted only when the current
  fence equals it (PLAN 8 step 5); otherwise it is recorded, discarded and the proof re-run (5.7, D16).

  Amendment (2026-12-07, step P5a, first half; approved by the owner with the merge of its pull request).
  `event_revision` is now the revision of the request's latest `observations` row with purpose `observe` and
  outcome `found`, `None` when it has none (phase 2 design `docs/plans/calendar-desktop-phase2-design.md` B.12 and
  D.10, rulings R5-6 to R5-8). `proof_job` reads that row once, in the facts' transaction, for both the event of the
  facts and the fence of the job. The current fence is `fence_now(counters, observed_revision)`, read from the store
  with the same reader: `judge` compares with it at acceptance and the handoff at dispatch. So a proof or an
  authorization holds only while the stored revision is unchanged; after another revision is stored for the request
  a result is discarded and an authorization voided `fence_changed`. A system proof's fence names no event revision,
  and its acceptance compares with `fence_now(counters, None)`.

- At dispatch (PLAN 8 step 7) the authorization must be `issued`, of the current run and unexpired at the current
  clock (PLAN 8 para 1), the current fence must equal the authorization's, every grant in the authorization's
  `grant_ids` must be valid (L6: a request whose relied grant is no longer live never dispatches, even if another
  grant covers it), and the agent must not be paused. The checks run in that order; the first that fails names the
  void reason (`broker_restart`, `expired`, `fence_changed`, `grant_invalid`, `agent_paused`). Because the owner
  paths that end a grant or pause an agent also raise an epoch, `fence_changed` fires first for them;
  `grant_invalid` and `agent_paused` are reached only without an epoch raise (unit tests in 9.1).
- Recipient sets: narrowing applies at once; adding a member or domain, or deleting the set, ends live grants whose
  scope names it (`authority_reduced`; CCR-9).

### 5.7 Reducer and pipeline

One function moves a request: checks `RequestState::can_transition_to`, builds the `LifecycleStatus` payload, raises
the revision, writes `RequestMoved`, emits the request notice, sets `due_at_ms`. A move to a terminal state first
ends the request's own live one-request grants `consumed` (grant notices before the request notice) and clears its
due time. A pump runs before and after every input and on every `Tick`: it takes due requests in order (`due_at_ms`,
then `received_at_ms`, then id) and performs one step per commit (timers, the pipeline after a command, recovery).

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A
read's move to `reconciled` ends no grant when an unpurged held result of the read exists in the same transaction: its
one-request grant stays live as D18 says (ruling R5-158). Each pump, after the idle sessions and the `busy` windows,
purges every held result whose purge time has come, in one commit `timer.result_purge` with no correlation: each read's
own live one-request grant ends `result_expired`, and a lasting grant is untouched (phase 2 design B.9, rulings R5-159
and R5-162).

Request scope and digest: `RequestRow.scope` is derived from the action (the calendars of its account; the window for
reads, the fields for `calendar_read`, `Exact(attendees)` for an invitation with attendees, `send_updates` where the
tool has it; `None` for `calendar_list` and `request_result`). `request_digest` is the contract's
`request_digest(agent, action, scope)`, or the `request` domain digest of `{"agent_id", "action", "scope": null}` when
the scope is `None`.

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A
calendar list now has the scope that names no calendar, so its card can show it; a list stored before this change keeps
the scope `None` (phase 2 design C.4.2, ruling R5-112). `request_result` keeps `None`.

Relied grants (D36; L7). Each request keeps a list `relied_grant_ids`:
- set by `ReliedGrantSet` in the commit that moves it to `allowed` (the classification's `authorizing_grants`, which
  may be empty) or `approved` (exactly `[the grant the approval created]`);
- replaced by `ReliedGrantSet` with the `authorizing_grants` of every accepted fresh proof, whatever its outcome, in
  the commit that handles it;
- unchanged by every result that is not accepted, whatever the reason (a report bound to another job, a changed
  fence, an authorizing grant invalid at acceptance, an id outside the job's facts, a late or unknown job), and by a
  void at dispatch. L7's "the request's previous check" is read as the previous accepted check (11.3 W1).
A classification job's `TrustedFacts.relied` is empty. A fresh-permit job's `relied` is the stored list, and
`TrustedFacts.grants` holds each relied grant even if it has ended (marked `ended`), so the theory can block on it.
`set_relied` itself does not re-check the ids: the store's `apply` guard (every id a grant of the request's agent)
decides, and callers pass only ids that passed the grant check below, or the grant an approval just created.

Re-proof counters (D16; L2): `reproofs_classification` and `reproofs_fresh_permit` count discarded results (fence
changed, or for a fresh permit an authorizing grant invalid at acceptance) and voids at dispatch. They are never
reset, by a retry or otherwise. When a counter is at `MAX_REPROOFS` and another re-proof would be needed:
classification -> `undecided`, fresh permit -> `stale` (the pump moves `proving_fresh_permit -> stale` without
starting a proof).

Prover kind: always `Attachments.prover.kind` fixed at start (D13); a `ProofDone` carries no kind.

Handling a result, in order:
1. A result for an unknown or expired job id, one whose `request_id` or `purpose` differs from its job's, or one for
   a request no longer in the job's proving state is ignored and not recorded.
2. Binding (D39): a report whose `request_id`, `purpose` or `action_digest` is not its job's proves nothing. The
   request goes `undecided` (`report_unusable`) in one commit (`request.proof`); nothing is recorded and the relied
   list is unchanged, so no proof is filed under the request the report names.
3. Grant check (D17): each id in `ProofDone.authorizing_grants` must be among the grant ids of the job's
   `facts.grants`, kept with the in-flight job (5.1). If one is not (a wrong adapter, a grant of another agent, an
   unknown id), the result is refused in one commit (`request.proof`): `ProofRecorded` (the report and list as
   received, `undecided_reason` "authorizing grant outside the facts"), no `ReliedGrantSet`, and the request goes
   `undecided` (`report_unusable`), for every purpose and verdict. It is not a re-proof. So a prover result never
   becomes a `StoreFault`, and a restart cannot replay a halt (c18). Grant ids are unique within one context: the
   offered grants come from one list of the agent's grants.
4. No report: `undecided` with the cause the result states (`not_stated` when it states none), nothing recorded.
5. Fence changed, or a fresh Permit naming a grant no longer valid now (5.5): recorded with the job's fence and
   discarded; proved again while the purpose's counter allows.
6. Otherwise accepted: recorded, and the verdict decides (table below).

| From -> to | Driver in W04 |
|---|---|
| (new) -> received | `agent.call` after limits pass (5.9); the only transaction with `agent_call` idempotency. A repeated `(agent_id, call_id)` returns the existing request and writes nothing (different action: `invalid_params`) |
| received -> validating -> proving_classification | pump. World checks: account known and connected, every calendar known and selected, a window starts before it ends. Zones: CD-W09 |
| validating -> terminal_failure (`invalid_arguments`) | pump, when a world check fails or the call is `request_result` (no result is held, D33) |
| proving_classification -> allowed | accepted Permit, prover kind `Isabelle`: `ProofRecorded`, `ReliedGrantSet(authorizing_grants)`, move, one commit (`request.proof`) |
| proving_classification -> pending_approval / blocked | accepted NeedApproval / Block with a `Ruling`. `pending_approval` opens a 24 h card showing the request's scope with the proposed duration of D40 (`until_revoked` only for a create whose row is `allow` in a run that can carry out a change; `one_request` otherwise); a request with no scope cannot show a card and goes `undecided` |
| proving_classification -> undecided | no prover attached (at once, no report); watchdog 35 s (late result ignored by job id); an Undecided verdict; a missing report; Block or NeedApproval without a `Ruling`; NeedApproval for a request with no scope; a Permit from a non-Isabelle prover; a report bound to another job; an `authorizing_grants` id outside the job's facts (any verdict); the classification counter exhausted |
| pending_approval -> approved / denied | `decide_request`; a duration longer than the card's proposal is refused first and changes nothing (D22, D40); approve: `create_grant`, `ApprovalRecorded` (while still pending), `ReliedGrantSet([grant])`, move, one commit; the pump of the same step then starts the fresh proof |
| pending_approval -> expired | pump at `card_expires_at_ms` (opened + 86 400 000) |
| pending_approval -> stale | `disconnect_google` of its account; W05 for provider changes |
| approved / allowed -> proving_fresh_permit | pump; the job's `relied` is the stored list |
| proving_fresh_permit -> queued | accepted Permit, every id in `authorizing_grants` valid now (5.5), prover kind `Isabelle`, provider present, `authorizing_grants` non-empty, agent not paused, the tool changes a calendar: one commit (`request.authorize`) with `ProofRecorded`, `ReliedGrantSet(authorizing_grants)`, `AuthorizationIssued` (60 s; `grant_id` = `authorizing_grants[0]`, `grant_ids` = the whole list; a new attempt number; L7(c)), `EffectReserved` (first time; `provider_event_id` set for creates and only for creates, an `apply` guard), move |
| proving_fresh_permit -> undecided | Permit with an empty `authorizing_grants` (L7(d)), no provider, a non-Isabelle prover, a paused agent, or a tool that changes no calendar (D17, D33); a report bound to another job; an `authorizing_grants` id outside the job's facts (any verdict); an Undecided verdict; watchdog; a missing report; Block or NeedApproval without a `Ruling` |
| proving_fresh_permit -> blocked | Block with a `Ruling` (a relied grant that is no longer live ends here: the theory blocks, L6) |
| proving_fresh_permit -> pending_approval | NeedApproval with a `Ruling`: a new 24 h card, whose proposed duration D40 computes again (`one_request` once a lasting grant has this request as its origin); the earlier approval stays in the store and the details carry none while the request waits (6.1). The open-card limit is not checked here; a re-ask may exceed five open cards (5.9, R18) |
| proving_fresh_permit -> stale | the fresh-permit counter exhausted |
| queued -> dispatching | pump: one commit (`request.dispatch`) when every dispatch check of 5.6 holds: `AuthorizationConsumed`, `DispatchIntent` (attempt row, number `attempts_started + 1`), move. Only after commit: `Job::Dispatch` (provider deadline 30 s). The handoff is the linearization point (PLAN 8) |
| queued -> proving_fresh_permit | a dispatch check failed: `AuthorizationVoided{BrokerRestart, Expired, FenceChanged, GrantInvalid or AgentPaused}` + move, one commit; the fresh-permit counter + 1. The fresh proof then sees the change (a paused agent or an ended grant blocks). A `queued` request with no issued authorization also goes back to a fresh proof |
| dispatching -> applied | `Input::Attempt` Applied (`request.attempt`) |
| dispatching -> retry_wait | `Input::Attempt` Transient, decided here: `backoff = max(RetryPolicy.backoff_ms[retries], retry_after_ms or 0)`; `retries` counts the retries already made for this effect, `effects.attempts_started - 1` (0 when the first attempt reports Transient); `retry_wait` with `due = now + backoff` only if `retries < RetryPolicy.max_retries` (3) and `now + backoff <= first_attempt_at_ms + 120_000`. So at most four attempts: Transient on attempts 1, 2 and 3 waits 2, 4 and 8 s; Transient on attempt 4 ends `terminal_failure` |
| dispatching -> terminal_failure | `Input::Attempt` Rejected (its code), or Transient past the rule above (`retry_budget_exhausted`) |
| dispatching -> outcome_unknown | `Input::Attempt` NoAnswer; startup recovery |
| retry_wait -> proving_fresh_permit | pump at `due`; fresh proof (relied list kept) and a new authorization |
| outcome_unknown -> reconciling -> ...; applied -> reconciled | CD-W05; in W04 these stay open and visible |
| any -> cancelled | not driven (no cancel message in v1) |

Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). The core now
drives the moves of reconciliation (phase 2 design B.14 and D.7, rulings R5-51, R5-59 and R5-61 to R5-66). `Applied`
with `confirmed: true` moves `dispatching -> applied -> reconciled` in one commit and records the event; a delete is
confirmed by one read of the event inside its own order. A fitting `Applied` of a create, update, invitation or response
that is not confirmed records the event (none when Google's answer gives no revision that can be held) and waits for the
owner in `needs_owner_resolution`; it is never sent again or read back. `NoAnswer`, an `Applied` that does not fit, an
unconfirmed delete and the order watchdog move it to `outcome_unknown`, due in 10 s for reconciliation (D.7). The move
`applied -> reconciled` is terminal, so a one-request grant ends `consumed` in the attempt's commit. The fitting,
unconfirmed answer moves `dispatching -> needs_owner_resolution` with the stored cause `attempt_differs` and a
`provider_differs` audit row; an `Applied` that does not fit writes a `provider_mismatch` audit row. When the effect's
account is disconnected at the commit of an answer or a watchdog that leaves the outcome unknown, that commit goes on
through `reconciling` to `needs_owner_resolution` with the cause `account_disconnected`, and no due time. A due request
in `outcome_unknown` or `reconciling` meets the read's gate in a commit `request.advance`: when the account is
connected, the run can carry out the action and an Isabelle prover is attached and `Ready`, a request in
`outcome_unknown` first moves `outcome_unknown -> reconciling`, and a system proof starts on
`Reconcile { calendar, event }`; a disconnected account moves the request to `needs_owner_resolution` with
`account_disconnected`; any other failed condition leaves it with no due time, and the commit in which the prover's
status becomes `Ready` makes it due at once. An accepted system proof sends the reconcile order in its `system.proof`
commit. The read-back is judged in a commit `request.reconcile` by the table of that design's D.7.3:
`reconciling -> applied -> reconciled` with the event recorded, `reconciling -> absence_confirmed`, or
`reconciling -> needs_owner_resolution` with its stored cause. A failed read stores nothing of the read; when the budget
of D.7.4 is spent the request moves `reconciling -> needs_owner_resolution` with `reads_failed`. `resolve_outcome` moves
`needs_owner_resolution -> resolved_as_applied` or `resolved_as_absent`, and `disconnect_google` sends the account's
requests in `outcome_unknown` or `reconciling` to the owner (6.1). `select_calendars` also moves
`pending_approval -> stale` for a request whose calendar is no longer selected or whose Agent Drafts flag changed
(6.1, ruling R5-70).

Amendment (2026-12-07, step P5a, first half; approved by the owner with the merge of its pull request). A request
whose action names an event (an update, an invitation, a response or a delete) observes the event before its
classification and before every fresh permit, the re-proof after a discarded fresh permit included (phase 2 design
D.6, rulings R5-13 and R5-22). After its world checks pass it stays in `validating`; before a fresh permit it stays in
`proving_fresh_permit`. A gate decides, in this order: the agent is not paused, the profile does not block the
action's row, the named calendar's access is `owner` or `writer`, the account is connected and the calendar selected,
the run can carry out an order on the account, and an Isabelle prover is attached. When one of these fails, no system
proof and no observe start, and the request's own proof starts at once. When the Isabelle prover's status is not
`Ready`, the request goes `undecided` with the cause an agent proof gets for that status (from `validating` through
`proving_classification`, in one commit). Otherwise a system proof on `Refresh { calendar }` starts (10.3) and the
request is due at its deadline plus 1. A system proof's report bound to the job's digest is recorded in
`system_proofs`; an accepted one (an Isabelle `Permit` with its fence unchanged) sends the observe order in the same
`system.proof` commit. A system proof with no report, undecided or past its watchdog ends the request `undecided`
with the cause an agent proof gets for the same event; a `Block` or `NeedApproval` of Isabelle, a permit whose fence
changed after the re-proofs of ruling R5-12 are spent, or a result of another prover kind ends it `undecided` with
`observation_failed` (ruling R5-36). The answer to the observe is handled in one `provider.observation` commit by
the table of that design's D.6.3. An answer that finds the event at the revision the action names is stored as an
`observations` row with its evidence, and the request's proof starts in the same commit with that observation as
`TrustedFacts.event`. When the agent is paused or the row blocked at that commit, nothing is stored and the proof
starts at once (ruling R5-24). A classification proved again in `proving_classification` proves from the stored
observation with no new observe.

Amendment (2026-12-07, step P5a, first half; approved by the owner with the merge of its pull request). Every
dispatch and observe order is now kept in flight, in memory only, by its order id, with its kind, its request, the
state the request was in when it was sent, its account, its `deadline_ms` (the sending commit's time plus
`PROVIDER_CALL_MS`) and, for an observe, the system proof that sent it (phase 2 design B.13 and D.5, rulings R5-17
and R5-37). One counter numbers dispatch and observe orders, after commit. The sending commit makes the request due
at the order's watchdog, `deadline_ms` plus `ORDER_WATCHDOG_MARGIN_MS` (5 000 ms). An answer is matched by its order
id and kind, and its request must still be in the state the order expects; otherwise it is ignored and nothing is
stored. Either way the order leaves the map. A matched dispatch answer is still checked against the open attempt
(ruling R5-19). The dispatch watchdog ends as `NoAnswer` does: the open attempt finishes `outcome_unknown` and the
request moves `dispatching -> outcome_unknown` with no due time, in a commit `request.attempt`; a due `dispatching`
request with no order in flight ends the same way (ruling R5-20). The observe watchdog is handled as a transient
failure of the observe. Quit clears the map; after a restart no order is in flight, and recovery handles
`dispatching` as 5.8 says.

Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). Every way into
`outcome_unknown` now makes the request due for its first reconcile read `RECONCILE_FIRST_READ_DELAY_MS` (10 000 ms)
after its commit: `NoAnswer`, the dispatch watchdog, a due `dispatching` request with no order in flight, an `Applied`
that does not fit, an unconfirmed delete and recovery (5.8) (phase 2 design D.7.1, ruling R5-59, which replaces ruling
R5-20's "no due time"). When the effect's account is disconnected at the commit of an answer or a watchdog, that commit
goes on through `reconciling` to `needs_owner_resolution` with the cause `account_disconnected`, and no due time.
Reconcile orders are numbered by the same counter and kept in flight in the same map, with the system proof that sent
them, expecting `reconciling`; the sending commit makes the request due at the order's watchdog, and a reconcile order
past its watchdog is a failed read, in a commit `request.reconcile` (rulings R5-62 and R5-63).

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). The
answer to an agent's call that inserted a request is now held in memory until the request settles or
`AGENT_ANSWER_HOLD_MS` (20 000 ms) passes, at most `MAX_HELD_PER_CONNECTION` (16) on one connection (phase 2 design B.8,
CORE `service/held.rs`, rulings R5-98 to R5-106). A request has settled when it is terminal or in `pending_approval`,
`applied`, `outcome_unknown` or `needs_owner_resolution`. A held answer leaves at the end of a step with the request's
status; the answer to a list released in that step also carries the calendars. A call past the 16 is answered at once
with its status. A repeated call id, a status call, `agent_cancel` and every refusal are answered at once. A held answer
is valid only while its connection stays bound to the session it was held for and that session is the agent's live one;
otherwise it is dropped with no reply. Quit answers each held call with its status (5.8).

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). The row
`proving_classification -> undecided` for no prover attached now covers only a request left open by an earlier run: with
no prover attached a new call is refused `prover_unavailable` and nothing is recorded (D14; phase 2 design B.10, ruling
R5-110).

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A fresh
Permit of a calendar list no longer ends `undecided` (D17, D33; phase 2 design B.3.2, B.4.1 and B.6.1, rulings R5-116,
R5-117 and R5-129). When its call still waits in that step, one commit `request.release` writes `ProofRecorded`,
`ReliedGrantSet`, `ResultReleased` and the move `proving_fresh_permit -> completed` by the reducer event `Release`,
which first ends the list's one-request grant `consumed`; the held answer of the same step carries the calendars. The
list's content is built in that commit from the broker's own records, and only its digest is stored. When the answer
with the list would pass the frame bound, the list ends `undecided` with `result_too_large` and nothing is released.
When no call waits any more, the commit is `request.proof`: `ProofRecorded`, `ReliedGrantSet` and the move
`proving_fresh_permit -> cancelled` by `CallGone`, with no release row. A list approved through a card is cancelled by
`CallGone` in a commit `request.advance` where its fresh proof would start, since its call was answered when the card
opened; a one-request grant it made ends `consumed` (BD5, ruling R5-114). A read's fresh Permit still ends `undecided`
with `read_tool` until the second pull request of step P5b (ruling R5-96).

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A read
is now carried out (phase 2 design B.3.3 and B.3.4, rulings R5-150 to R5-154). The rows `proving_fresh_permit -> queued`
and `proving_fresh_permit -> undecided` hold for a read as for a change, and a tool that changes no calendar is no
longer a cause; a read's commit `request.authorize` writes no `EffectReserved`. The handoff commit `request.dispatch`
writes `AuthorizationConsumed`, `ReadIntent` and the move to `dispatching`, due at the order's watchdog. Only after
commit does `Job::Read` leave, numbered and kept in flight like a dispatch order, with a `still_allowed` flag that the
core sets to false after any commit that raised an epoch; the flag only saves pages, and the guard is the storing check.
The answer is handled in one commit `request.read`. An answer that fits its order, under authority that still holds,
finishes the attempt `held`, stores the held result and its payload with a purge time 24 hours later
(`HELD_RESULT_LIFETIME_MS`), and moves the read `dispatching -> applied -> reconciled` by the event `ReadStored`. An
answer that does not fit ends it `terminal_failure` (`provider_rejected`), and a refusal ends it with the provider's
code. A failed authority check (`stale`), `Stopped`, a transient failure and the order's watchdog finish the attempt and
apply BD8: `dispatching -> retry_wait` by the event `ReadRetry` at the time `retry_due` gives, or `terminal_failure`
(`retry_budget_exhausted`) once the budget is spent. A read due in `dispatching` with no order in flight is handled as
its watchdog. A read never reaches `outcome_unknown`.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The row
`validating -> terminal_failure` (`invalid_arguments`) for a `fabric_request_result` request now follows VC1 to VC4, in
that order: the target is a request of this agent ("No request of this agent has that id.", the same for another agent's
request and an unknown id), is not a list, is not a result request, and holds a result for the agent now
(`results::result_source`); each failure stores its own sentence (phase 2 design B.5.1, rulings R5-166 and R5-167). A
request that passes is proved as any other request is, with `ProofAction::Disclose` of the target's action (10.3). An
accepted fresh Permit that can release is released in one commit `request.release` while its call still waits and the
target still holds its result: `ProofRecorded`, `ReliedGrantSet`, `ResultReleased`, for a read's result the purge
`released`, which ends the read's one-request grant `consumed`, then the move `proving_fresh_permit -> completed` by
`Release` (phase 2 design B.4.1, ruling R5-169). With no call waiting the request is cancelled by `CallGone`, as a list
is. With a call waiting and no result held, the commit `request.proof` writes `ProofRecorded`, `ReliedGrantSet` and the
move to `undecided` (`result_not_held`). Inside the release commit a read's payload that is gone, does not decode or
decodes to another kind ends the request `undecided` (`result_not_held`), and an answer past the frame bound ends it
`undecided` (`result_too_large`); that commit keeps the operation type `request.release` and releases, purges and ends
nothing.

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). The row
`any -> cancelled` no longer holds for six states. The reducer event `CallGone` cancels a calendar list or a release
(`fabric_request_result`) whose call has left, from `received`, `validating`, `proving_classification`, `allowed`,
`approved` or `proving_fresh_permit` (phase 2 design BD4 and BD5, rulings R5-99 to R5-102). It runs at the end of a
step, in one commit `request.advance` per request, for a list or a release whose answer left before the request settled
or was dropped with no reply: by a disconnect, by `agent_cancel`, by a connection or session that changed, or because
its connection already held 16 answers. The commit ends the request's work in memory, its proof job in flight included.
A request that is terminal or in another state is left alone and nothing is written. `CallGone` also cancels a list
approved through a card and a list whose fresh Permit finds no waiting call, as the amendment above says. `agent_cancel`
is answered at once with `{held}`, true when a held answer of that connection with that call id was dropped; the
cancelled call is never answered (ruling R5-104). The moves `pending_approval -> cancelled`, `queued -> cancelled` and
`retry_wait -> cancelled` are still not driven.

Undecided and its cause. Only `pipeline::undecide(tx, cx, request_id, cause)` moves a request to `undecided`, and it
stores the cause on that move (`RequestMoved.undecided_cause`, 4), in the commit that sends the request notice:
`advance` refuses `Event::Undecide`, and `move_request_with` refuses a move to `undecided` without a cause and a
cause on any other move (c34). The causes are one closed list, `fabric_storage::UndecidedCause`; a stored text is
never renamed or reused (s19). A prover states its own cause on a result that decides nothing (`ProofDone.cause`, a
`ProverCause`, 10.3), and `stored_cause` converts it. `get_request_details` gives `undecided_reason` only while the
request is `undecided`, mapped by `reason_of`, in full and redacted details alike (c35); a request whose move has no
cause (as builds before it wrote) reads null.

| Stored cause | Stated by | `undecided_reason` |
|---|---|---|
| `prover_starting` | the adapter's STARTING | `prover_unavailable` |
| `prover_not_running` | the adapter's NOT_RUNNING (down, a stop sent); the shell for a lost worker and a job it cannot hand over | `prover_unavailable` |
| `no_prover` | `start_proof` with no prover attached; `accepted()` and a result with no report for a kind that is not Isabelle | `prover_unavailable` |
| `deadline_passed` | the watchdog; the adapter's PAST_DEADLINE; a check that returned at or after its job's deadline without deciding | `out_of_time` |
| `check_limit_reached` | the adapter: a check that took its whole limit before the deadline without deciding | `out_of_time` |
| `check_not_decided` | an Undecided verdict in time and under the limit (also when no cause is stated); the adapter's FAILED | `failed` |
| `report_unusable` | the adapter's OTHER_THEORY, UNBOUND, NOT_FIT; a report bound to another job (D39); a grant outside the facts (D17) | `failed` |
| `no_ruling` | `accepted()`: Block or NeedApproval without a `Ruling` | `failed` |
| `no_grant` | `accepted()`: an Isabelle fresh Permit that names no authorizing grant (L7(d)) | `failed` |
| `reproofs_spent` | a classification whose counter is spent (D16) | `failed` |
| `job_refused` | the adapter's refusals before any check that are not about the prover's state or time, and RENDER | `failed` |
| `no_provider` | `accepted()`: an Isabelle fresh Permit with grants, no provider | null |
| `agent_paused` | `accepted()`: the same with the agent paused; defensive, since a correct gate blocks it first | null |
| `read_tool` | `accepted()`: the same for a tool that changes no calendar | null |
| `no_scope` | `accepted()`: NeedApproval with a `Ruling` for a request with no scope | null |
| `not_stated` | a result with no report and no stated cause | null |

For an Isabelle fresh Permit `accepted()` checks in this order: no grant, a read tool, a paused agent, no provider,
then it authorizes. A null-mapped cause is recorded although the contract has no value for it; a fourth value could
serve those rows later.

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). Two
causes are now stored for a list (phase 2 design B.4.1 and B.6.1, rulings R5-116 and R5-117):
`release_not_authorizable`, a list's fresh Permit that names no authorizing grant, and `result_too_large`, a release
whose answer would pass the frame bound; both read `failed`. The row `read_tool` now covers only a read. For a fresh
Permit `accepted()` checks in this order: no authorizing grant (`no_grant` for a change or a read,
`release_not_authorizable` for a list), a read, a paused agent, no provider (a change only), a prover that is not
Isabelle (`no_prover`); then a change is authorized and a list released.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The
core no longer produces `read_tool`; the store keeps the value, and `reason_of` still reads it null, so the row
`read_tool` now covers only a request stored by an earlier build (ruling R5-151). For a fresh Permit `accepted()` checks
in this order: the grants (no authorizing grant: `no_grant` for a change or a read, `release_not_authorizable` for a
list or the release of a read; an authorizing grant for the release of a change's outcome, which rests on none:
`release_not_authorizable`), a paused agent, no provider (a change or a read), a prover that is not Isabelle
(`no_prover`); then a change or a read is authorized, and a list or a release released (phase 2 design B.6.1, rulings
R5-151 and R5-168). A release takes its kind from its target's tool (`ReleaseOfRead` or `ReleaseOfChange`); a target
that is neither ends `undecided` (`release_not_authorizable`), which no validated request reaches, and is no fault
(ruling R5-167). One more cause can now be stored, `result_not_held`, which reads `failed`. `result_too_large`, which
the first pull request's amendment above already lists, now also covers the release of a read's result or a change's
outcome, a branch no stored read reaches (ruling R5-170).

The reducer drives 25 of the contract's 39 transitions; the rest belong to later packages. An attempt result for
another attempt than the open one is ignored.

Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). The reducer now
drives 33 of the contract's 43 transitions (CORE `service/reducer.rs`, ruling R5-51). The 10 it leaves are the nine
moves to `cancelled` and `proving_fresh_permit -> completed`.

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). The
reducer now drives 40 of the contract's 43 transitions, with two new events: `CallGone` moves `received`, `validating`,
`proving_classification`, `allowed`, `approved` and `proving_fresh_permit` to `cancelled`, and `Release` moves
`proving_fresh_permit -> completed` (CORE `service/reducer.rs`, rulings R5-101 and R5-117). The three it leaves are
`pending_approval -> cancelled`, `queued -> cancelled` and `retry_wait -> cancelled`.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The
reducer now has 33 events (`Event::ALL`): `ReadStored` moves a read `dispatching -> applied` and `applied ->
reconciled`, and `ReadRetry` moves it `dispatching -> retry_wait`; a read reuses `Authorize` and `Fail` (phase 2 design
B.3.7, ruling R5-150). They drive no transition that no other event drives, so the reducer still drives 40 of the
contract's 43 transitions, and the same three are left (ruling R5-147).

Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). The
reducer now has 34 events: `AgentRemoved` moves a request in `received`, `validating`, `proving_classification`,
`allowed`, `approved`, `proving_fresh_permit`, `queued`, `retry_wait` or `pending_approval` to `cancelled`. With it the
reducer drives all 43 of the contract's transitions (phase 2 design 0.4.5, ruling R6-17). `remove_agent` cancels its
agent's open requests through it. A request whose agent is not approved and that would move
`dispatching -> retry_wait` moves on to `cancelled` through it in the same commit (X22). X22 also cancels such a
request at a start through the same event. A release whose agent is not approved is cancelled through it before
anything is released (phase 2 design C.3.3, rulings R5-184 and R6-17).

Audit before effect: no `Job::Dispatch` leaves unless the commit holding `AuthorizationConsumed` + `DispatchIntent`
returned; no command answer before its commit; no full-detail read answer before its audit row (PLAN 11 para 5;
PLAN 14 "block release if local audit can fail open").

### 5.8 Recovery, reopen and quit

Recovery, in every `Core::open` (start and reopen; one transaction `broker.started`, idempotency `startup`/run id):
`RunStarted` with run id `meta.ledger_head_seq + 1` read before recovery, so run ids rise (a previous run without
`RunEnded` ended uncleanly); end every live session and its session grants (`broker_restart`); void every `issued`
authorization (`broker_restart`); `queued -> proving_fresh_permit`; `dispatching -> outcome_unknown` (open attempt
finished `outcome_unknown`); `due_at_ms = now` for `received`, `validating`, `proving_*`, `allowed`, `approved`;
`retry_wait` and `pending_approval` keep their due times (expired cards expire in the first pump). Untouched:
until-revoked grants, ended grants, epochs, consumed authorizations, approvals, proofs, relied lists, re-proof
counters, commands (RM 242). A restart with nothing open sends no notice. Then the first pump. Only then does a
reopen leave the unavailable mode and answer the frame that triggered it (c27). The in-memory activity, jobs,
connections and ring start empty.

Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). Recovery now
gives a change in doubt a due time and settles an applied request (phase 2 design D.7.4, rulings R5-60 and R5-88).
`dispatching -> outcome_unknown` is due at the recovery time plus `RECONCILE_FIRST_READ_DELAY_MS` (10 000 ms), and so is
a request in `outcome_unknown`. A request in `reconciling` is due at the later of that time and the earliest reconcile
row's `observed_at_ms` plus `RECONCILE_SECOND_READ_MS` (60 000 ms), or at that time when it has no reconcile row. A
request found in `applied` (a store written before this change) moves `applied -> reconciled` with no event recorded;
the move is terminal, so its live one-request grants end `consumed`, and each end raises the revocation epoch. A request
in `needs_owner_resolution` gets no due time. The failed-read memory of D.7.4 starts empty, and quit clears it. The
account rules of that design's D.8.4 are step P7b's.

Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request).
The account rules of that design's D.8.4 are built (rulings R8-40, R8-42, R8-58 and R8-60). In `broker.started`, in
every run, each account that has a provider account and is `awaiting_consent` takes the state stored before its
sign-in when its provider account has a subject and that state is not `awaiting_consent`, and is `cancelled`
otherwise; a cancelled account names no token. Each changed account is put with revision + 1 and its notice, and
`revocation_epoch` + 1 once when any account changed. Then, only with a Google provider attached, the unlinks of a
start leave before the calendar lists are asked for: one with the revocation attempt for each provider account whose
revocation is `pending`, one without for each other Google account that is not `connected`. Quit, with Google
attached, hands out the supersede of the sign-in under way; the shell's wait for it is the third pull request's.

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A
calendar list or a release (`fabric_request_result`) found in `received`, `validating`, `proving_classification`,
`allowed`, `approved` or `proving_fresh_permit` is now moved to `cancelled` in `broker.started` instead of being made
due, since no held answer outlives its run (phase 2 design BD4, ruling R5-107). The move is terminal, so a one-request
grant it made ends `consumed`. A list in `pending_approval` keeps its card and its due time.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A read
found in `dispatching` at a start finishes its open attempt `no_answer_in_time`, and BD8 decides with no hint:
`retry_wait` at the time `retry_due` gives, or `terminal_failure` (`retry_budget_exhausted`); a read never becomes
`outcome_unknown` (phase 2 design B.3.3, ruling R5-155). In the same `broker.started` commit every held result whose
purge time has come is purged `expired`, and the read's own live one-request grant ends `result_expired` (phase 2 design
B.9, rulings R5-159 and R5-162). After every commit that purged a held result the core runs a WAL checkpoint (10.5,
ruling R5-161).

Quit (end of stdin): one transaction `broker.quit`: end live sessions and session grants (`app_quit`), write the open
`busy` windows' audit rows, `RunEnded{clean: true}`. No new job after quit begins; `dispatching` effects are left for
the next start. One fsync'd commit (about 5 ms, SPIKE 2) fits the 1 s stop bound (`STOP_BOUND`,
`quit_stops_the_broker_without_a_kill`). The tests assert that bound on macOS only; on the other systems of CI
they only catch a hang, because a Windows runner under load once took 1.19 s for this stop.

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). Quit now
answers the held calls (phase 2 design B.8.4, ruling R5-106). Before the `broker.quit` commit it takes every held
answer, reads their requests and keeps the answers still valid; after the commit returns it answers each kept call with
the status it read and no result, before the connections close. A fault of the commit answers nothing.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). Quit
itself is unchanged. Once the shell has stopped the prover's worker, the executable calls `Broker::close`, which runs
one WAL checkpoint when a purge committed that no checkpoint followed, closes the store and releases its lock (10.4,
10.6, ruling R5-160).

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). On
unix the shell feeds the listener's refusal counts once more before the `broker.quit` commit. The reader of stdin
raises an end flag before it queues the end of input, and the main loop looks at it before each turn: up to
`QUEUED_EVENTS` (4) events still in the channel go through, and then the broker quits, so a flood of agent lines
cannot keep the quit waiting. After the quit, and on the exits after a fault alike, `Shell::stop` first ends the
agent channel within `QUIT_WRITE_BOUND_MS` (500 ms) from its start: the accept thread refuses new streams, every
writer is sent its close, the writers are awaited, the ones left are shut down, and the socket file is removed if
it is still this user's socket. Then the connections' entries are dropped, and only then does the Isabelle worker's
stop begin; `Broker::close` follows (10.6; phase 2 design C.9.6, rulings R6-61, R6-64, R6-72 and R6-84).

### 5.9 Request limits (CR 8; ADR108 D9; `Limits::CD_G0`)

Checked only in the `agent.call` transaction that would insert a request, before inserting (L2): open requests 100
total (checked first) and 25 per agent (`terminal = 0`); 5 `pending_approval` per agent
(`open_approval_cards_per_agent`); 15 received per agent in the last 60 s (D31). Past one: `busy{limit, maximum,
retry_after_ms}` (for the rate, the time until the oldest call leaves the window, else 5000), counted into the
agent's `busy` audit window (section 4), no request, no ledger row. The contract says no request is created past a
limit; a later transition of an existing request is not refused, so `proving_fresh_permit -> pending_approval` may
make a sixth open card (R18).

### 5.10 Synthetic agent (debug builds, test key, scratch directory)

`apps/fabric-broker/src/synthetic.rs`, compiled only with `debug_assertions`, active only with
`FABRIC_BROKER_SYNTHETIC_AGENT=1` and `FABRIC_BROKER_KEY_SOURCE=test` (3.3). It does nothing until
`Broker::subscribed()` is true (the run's first successful `subscribe`). Then: `Broker::seed` (debug builds; one
`broker.seed` commit, idempotent) creates agent `synthetic-agent` (`Local{endpoint: "in-process"}`, name "Synthetic
agent (test build)") and account `synthetic-account` (`connected`, one selected calendar `synthetic-calendar`); it
connects through `AgentInput::Connect` on `SyntheticAgent::CONNECTION`; 1 s later it proposes a `propose_create` on
that calendar (one hour, on the hour, seven days ahead, zone `Etc/UTC`, title `synthetic::TITLE`, a marker the tests
look for). Call and poll ids are fresh ids, so a later run's proposals never meet `UNIQUE(agent_id, call_id)`. It
learns the request id from the reply (main hands it every `AgentReply` on its connection, `take_replies`), polls
`fabric_request_status` once a second while that request is open, and proposes again 1 s after it is terminal, at
most 2 proposals per run. If the broker closes its connection it stops for the run.

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). The
seed's commit also gives each seeded agent that never had it the calendar list until revoked: one grant with the tool
`fabric_calendar_list`, the scope that names no calendar, the purpose `""` and the enrollment as its origin, written
after the agents and the accounts (phase 2 design C.4.1, ruling R5-111). The store keeps one such grant per agent ever,
so an agent whose list permission the owner revoked gets none back from the seed. The answer to each proposal is now
held until its request settles or 20 s pass (5.7). The agent takes the turn's time before it reads its replies, so a
held answer schedules the next poll or proposal one second after the answer arrived (ruling R5-140).

Amendment (2026-12-09, step P6, fourth pull request; approved by the owner with the merge of its pull request).
In a practice run the shell has seeded the account already, so the agent's seed adds only the agent, and from phase 2
its list grant (V13; phase 2 design, E.1.9). The shell's seed (`practice::seed`) names the calendar "Practice
calendar (test build)". `Shell::turn` calls `Shell::seed_practice` before it routes the input and again after the
input's settle, before the agent's tick; it seeds once the store is ready, and once in a process. The core skips an
account that exists, so the name of the first seed stays (rulings R6-98 and R6-104).

A `SyntheticClassifier` is the attached prover (`Attachments.prover = Some({kind: Synthetic, health:
Unavailable(Some(NotConfigured))})`), run on a worker thread: classification -> `need_approval` with rule
`synthetic_no_rule_theory`, `isabelle_version` "synthetic (no prover)", `authorizing_grants` empty; fresh permit ->
`undecided` with an `undecided_reason`. Its result type cannot express permit, and the core refuses any non-Isabelle
permit. Health stays `prover: unavailable` with `prover_problem: not_configured`: this run has no rule prover. Inside
`accepted()`, and for a result with no report, a kind that is not Isabelle stores `no_prover` whatever the result
states; outside it (spent re-proofs, a report bound to another job, a grant outside the facts, the watchdog) a
synthetic run stores the same cause as an Isabelle run (5.7). `hello`'s build label is `"<version> CD-W04
synthetic"`. Its reports are stored but `get_proof` answers `not_found` for them (6.1).

Amendment (2026-12-09, step P6, fourth pull request; approved by the owner with the merge of its pull request).
In a practice run (a debug build with the test key and Isabelle) the classifier is not attached (D26), and the build
label ends ` synthetic practice`; a practice run without the synthetic agent ends ` practice` (6.1; phase 2 design,
E.1.6, ruling R6-114).

---------------------------------------------------------------------------------------------------------------------

## 6. Owner channel

### 6.1 The 13 methods

| Method | CD-W04 |
|---|---|
| `hello` | name `fabric-broker`, build `Settings.build` (`"<version> CD-W04"`, + ` synthetic` in a synthetic run), limits `Limits::CD_G0`; answers in the unavailable mode. Amendment (2026-12-09, step P6, fourth pull request; approved by the owner with the merge of its pull request). In a debug build's practice run the build also ends ` practice` (` synthetic practice` with the synthetic agent). `capabilities` is `["practice_calendar"]` exactly when the practice provider is attached (`Attachments::practice`), on a ready store and in the unavailable mode alike; otherwise it is empty, and a release build always lists none (phase 2 design, E.1.6, rulings R6-16 and R6-99). Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request). The capabilities are `practice_calendar` exactly with the practice provider (debug builds) and `google_calendar` exactly with the Google provider (every build), never both, since the provider is one value; both on a ready store and in the unavailable mode (`Attachments::capability`; phase 2 design, E.1.6, ruling R8-85) |
| `get_snapshot` | One read: cursor, health `{prover: attached prover's health or unavailable, store: ready}`, profiles (built-ins + latest custom versions, active, revision), accounts, agents (live session joined, its `last_active_at` from memory, which starts at the session's start; `last_tool_call_at` from memory, null until the agent's first call in this run), recipient sets (not deleted), preferences, open requests, live grants (a one-request grant of an `applied` or `outcome_unknown` request is among them, D18). An answer over the frame bound is `internal` (D38) |
| `connect_google` | `unknown_method` (5.3). Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request). With a Google provider attached: an unknown account id `not_found`; an account with no provider account `invalid_params` `/params/account_id`; a new account past the budget (D38) `invalid_params` `/params/account_id`; else, with no account id, the account that never connected is reused, or a new account is made `awaiting_consent` at revision 1; a given or reused account becomes `awaiting_consent`, revision + 1; in each case `revocation_epoch` + 1, the provider account's notice when its entry changed, the account notice last (`commit_sequence`), then the sign-in job (phase 2 design D.8.1). In every other run as before |
| `save_profile` | `activate`: unknown id `not_found`; `ProfileStateSet` revision + 1; `revocation_epoch` + 1; no grant ended. `save_custom`: a name that reads as Careful or Flexible `invalid_params` `/params/change/profile/name` (compared after dropping invisible characters, trimming and collapsing whitespace, in any case); unknown id `not_found`; expansion = rows wider (`Mode::is_wider_than`) than the previous version, or Careful for a new profile; non-empty and `acknowledged_expansion != expansion_digest` -> `expansion_not_acknowledged{expansion, expansion_digest}`; past the budget (D38) `invalid_params` `/params/change/profile`; else new immutable version (new id `custom-` + 16 hex), `ProfileVersionAdded`, then `ProfileStateSet` (the active id and version after the command, revision + 1), `revocation_epoch` + 1 if active |
| `save_preferences` | revision check; store; `invalid_params` at `/params/settings/warning_calendars/<index>` when an entry names no stored calendar; zones by pattern only (CD-W09) |
| `save_group` | create: id null and `expected_revision` 0, new id, source local; update: `not_found`/`conflict`, new version; delete: `not_found`/`conflict`, `recipient_set_deleted`, result `null`; past the budget `invalid_params` `/params/change/definition`; grants per 5.6; `revocation_epoch` + 1 |
| `decide_request` | `not_found`; state not `pending_approval`, revision or `request_digest` mismatch -> `stale_request`; `selected` non-null -> `invalid_params` `/params/selected` (acceptable for W04 only with CCR-7 and before CD-W08); a duration longer than the stored card's `proposed_duration` -> `invalid_params` `/params/duration/kind` ("The duration is not one the broker offers."), compared with the stored card, never computed again, before `create_grant` (D40); `session` duration with no live session of the request's agent -> `invalid_params` `/params/duration` (only an `until_revoked` card reaches it); an approval past the budget `invalid_params` `/params/decision`. Approve: `Approval::Approve` (`approval_digest(request_id, request_digest, Decision::Approve{scope, duration})`, `effective_request_digest` = request digest), grant (5.5; a `session` grant binds the agent's current live session), `ReliedGrantSet([grant])`, grant notice, request -> `approved`. Deny: `Approval::Deny`, -> `denied` |
| `pause_agent` | one agent: `not_found`/`conflict`; all agents: every agent, none -> `not_found`; each targeted agent gets its own `AgentPut` (paused, revision + 1) and a notice even when unchanged; pause raises `pause_epoch`. Activity never raises an agent revision (5.4) |
| `revoke_grant` | `not_found`; revision mismatch or already ended -> `conflict{current_revision}`; else ended `revoked_by_owner`, revision + 1, `revocation_epoch` + 1; committed before the answer; never waits for a proof. A call already handed off stays `dispatching` with its open attempt visible (W08 says it may still reach Google) |
| `get_request_details` | request, card, approval (null while the request is `pending_approval` and once it is `expired`: a request asked again keeps its earlier approval in the store, which is not a decision on the card now shown; a `stale` request shows the stored approval, the last one the owner gave, if any, since the contract gives a stale request no meaning of waiting; c39), `proof_ids` (distinct ids of the request's Isabelle reports, newest first, at most 200), latest authorization, attempts (at most 20), provider event (null); `full` adds `private{action, before: null, warnings: []}` after its audit row commits; `not_found` |
| `get_proof` | the newest `proof_reports` row with that id; `not_found` when there is none or when its `prover_kind` is `synthetic` (CC `owner.rs`: a proof report is one live Isabelle check; L2; CCR-10) |
| `subscribe` | 5.4 |
| `disconnect_google` | `not_found`/`conflict`; its live grants end `account_disconnected` (grant notices); its `pending_approval` requests -> `stale` (request notices); account -> `disconnected`, revision + 1, account notice last (`commit_sequence`); `revocation_epoch` + 1; `ended_grant_ids`. An already disconnected account still succeeds (revision + 1). `revoke_provider_token: true` revokes nothing (no token exists before CD-W05). Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request). For an account that has a provider account, the same commit puts it with revision and connect generation + 1, the revocation `pending` when the command asks and none was asked before, `not_requested` when it does not ask and none is stored, and otherwise the stored one, which a disconnect never undoes; then the unlink leaves, with the revocation attempt exactly when the revocation is `pending`. Its answer is recorded in a later commit `provider.revoke` (phase 2 design D.8.3, rulings R8-43 and R8-60). The practice account has none: nothing changes for it |

Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request).
`select_calendars` and `resolve_outcome` are now answered, each a command handled as in 5.3, with the operation type
`owner.select_calendars` or `owner.resolve_outcome`. `select_calendars` checks in this order (phase 2 design D.9.3,
rulings R5-70 and R5-86): no such account, `not_found`; the revision differs, `conflict`; a selected id or the Agent
Drafts id names no calendar of the account, `not_found`; the Agent Drafts calendar is not selected or its access is not
`owner` or `writer`, `invalid_params` at `/params/agent_drafts`. It is allowed in any account state. A calendar no
longer selected ends the live grants that name it `authority_reduced`; every `pending_approval` request that names a
calendar no longer selected, or one whose Agent Drafts flag changed, goes `stale` once; the revocation epoch rises once
when a flag changed and no grant ended; the account's revision rises by one and its notice is the last
(`commit_sequence`). `resolve_outcome` checks in this order (that design's D.7.5, ruling R5-68): no such request,
`not_found`; the revision differs or the state is not `needs_owner_resolution`, `stale_request`; the resolution is
`absent` and the stored cause reads `applied_differs`, `invalid_params` at `/params/resolution`. Then one move by
`Resolved` to `resolved_as_applied` or `resolved_as_absent`; the terminal move ends the request's one-request grants
`consumed`, their notices before the request notice, which is the result's `commit_sequence`. Its ledger row's
correlation is the request id, and nothing is sent to the provider. `save_preferences` raises the revocation epoch once
when the set of warning calendars changes (5.6; DD10, ruling R5-71). `disconnect_google` now also moves every request of
the account in `outcome_unknown` or `reconciling` to `needs_owner_resolution` with the cause `account_disconnected`
(through `reconciling` from `outcome_unknown`), after the moves to `stale` and before the account is written, so the
account notice stays the last (D.8.3 step 1, ruling R5-69). After its commit the work in memory of each moved request
ends: every order and system job in flight that serves it is dropped with its observe tries, re-proof counts and
failed-read memory, so a late answer matches nothing (D.8.3 step 3). A request in `dispatching` runs on, and an observe
order of a request the disconnect did not move stays. No request rests in `applied` after a commit; a one-request grant
of a request in `outcome_unknown`, `reconciling` or `needs_owner_resolution` is among the live grants of `get_snapshot`
(D18).

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request).
`disconnect_google` now also purges the account's held results `account_disconnected`, after the requests are moved to
the owner and before the account is written; a grant that purge ends is among `ended_grant_ids` (phase 2 design D.8.3
step 2 and B.9, rulings R5-159 and R5-163). A read's one-request grant whose read is `reconciled` with its result held
is among the live grants of `get_snapshot` until the result is released or purged, at most 24 hours (D18 as amended). A
held result is kept when its calendar is no longer selected or its grant is revoked; a later release is then blocked or
ends `undecided` by its own proof (ruling R5-164).

Amendment (2026-12-08, step P7b, first pull request; approved by the owner with the merge of its pull request).
`refresh_calendars` is answered only in a run with a Google provider attached, which no binary builds before the third
pull request of step P7b; in every other run it is refused `unknown_method`, not stored, as before. With Google
attached it is a command handled as in 5.3, operation type `owner.refresh_calendars`, and checks in this order: no
such account, `not_found`; an account with no provider account, `invalid_params` at `/params/account_id`; an account
that is not `connected`, `invalid_params` at `/params/account_id`. Its commit stores the answer and changes nothing,
with no notice; the answer's `commit_sequence` is the store's notice sequence read in that commit, and the account's
calendar list is then asked for (phase 2 design D.9.5, rulings R8-6 and R8-24 to R8-26). `get_snapshot`'s
`provider_accounts` now holds one entry for each stored provider account, which no store of a binary has before the
second pull request of step P7b (that design's D.8.7, ruling R8-12). `connect_google` is unchanged (5.3). One case
departs from 5.3 step 3 and D23, which give a repeated command its stored answer byte for byte: the refusal of
`refresh_calendars` without Google comes before step 3, so an answer that a run with Google stored is answered
`unknown_method` by a later run without Google on the same store, and the stored row stays (ruling R8-6).

Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request).
The broker now makes a provider account only in a run with a Google provider attached (`connect_google`), so no store
of a binary has one before the third pull request of step P7b, not the second as the amendment above says. A commit
that puts a provider account sends the change `provider_account` when the owner's entry changed (phase 2 design
D.8.7, ruling R8-13). `connect_google` and `disconnect_google` change as the rows of the table above say. The same
case departs from 5.3 step 3 and D23 as the `refresh_calendars` case above: the refusal of `connect_google` without
Google comes before step 3, so an answer that a run with Google stored is answered `unknown_method` by a later run
without Google on the same store when the same command id comes again, and the stored row stays. No binary can reach
it before the third pull request of step P7b (ruling R8-65).

Amendment (2026-12-07, step P5a, first half; approved by the owner with the merge of its pull request).
`get_request_details` now fills `system_proofs` with the newest 20 system proofs that serve the request
(`MAX_DETAIL_SYSTEM_PROOFS`); it reads one more and sets `more_system_proofs` when older ones exist. A `full` answer
fills `private.before` with the member `before` of the evidence of the request's latest observation that found the
event (phase 2 design B.11.4 and D.6.2, rulings R5-31, R5-34 and R5-44). It is null when the request has no such
observation, no evidence, a view past `MAX_BEFORE_VIEW_BYTES` or a view that does not decode. It shows the event as
the broker last saw it for the request, whatever the request's end (ruling R5-47). `private.after` stays null.

Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request).
`get_request_details` now fills `provider_event`, `notification` and `owner_resolution_reason`, and `private.after` in a
full answer (phase 2 design D.7.6, rulings R5-73 and R5-84). `provider_event` is the event the request's change recorded
and `notification` the recorded notification of its attendees, mapped to the contract's value; both are null when
nothing was recorded, and `provider_event` is null for a delete and for an answer that named no event.
`owner_resolution_reason` is the stored cause read by `resolution_reason_of`, only in `needs_owner_resolution`,
`resolved_as_applied` and `resolved_as_absent`, in full and redacted answers alike. In a full answer in those states,
`private.after` is the member `after` of the evidence the attempt recorded (cause `attempt_differs`) or of the evidence
of the request's latest reconcile row (cause `created_found_differs`). It is null for every other cause, when there is
no such view, when it does not decode or passes `MAX_BEFORE_VIEW_BYTES`, and when it and the before-view together pass
`MAX_DETAIL_VIEWS_BYTES` (the before-view then stays). `releases` stays empty.

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request).
`get_request_details` now fills `releases` (phase 2 design B.4.3, ruling R5-119). A `fabric_request_result` request
lists its own release; every other request lists the releases of its result, newest first, at most `MAX_DETAIL_RELEASES`
(20), and one more row read sets `more_releases`. A record names the release, the request that released, the kind, the
proof, the grants it rested on and the time; it carries no content and no digest. Until the second pull request of step
P5b only a list writes a release, its own.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A
release of a read's held result and of a change's outcome now writes a release row too (phase 2 design B.4.1, ruling
R5-169). A read's release row names its held result and carries no digest; the result is read from the held payload in
the release commit, and the purge `released` in the same commit deletes the payload. A change's release row names no
grant and holds the digest of the outcome; nothing is purged and no grant ends, and the outcome may be released again to
a later request. A release record shows the first 50 of its grant ids (ruling R5-171). A read's details keep `attempts`
empty (ruling R5-174). A release or a purge sends no notice of its own (ruling R5-175).

Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). The
four agent methods are answered (phase 2 design C.3 and C.12). `add_agent`, `approve_agent` and `remove_agent` are
commands handled as in 5.3, with the operation types `owner.add_agent`, `owner.approve_agent` and
`owner.remove_agent`; `get_agent_configuration` is a query that writes nothing. An agent's revision is the sum of its
enrollment's and its agents row's revisions. `add_agent` makes a pending agent at revision 1 with no key.
`approve_agent` checks in this order: no such agent, `not_found`; the revision differs, `conflict`; an agent that is
approved, removed or seeded, `conflict` with "This agent is not waiting for approval."; no key proved, or a pairing
code that is not its key's, `invalid_params` at `/params/pairing_code` (ruling R6-42). It then writes the agents row,
the approved enrollment and the agent notice, then the calendar list until revoked and its notice, which is the
`commit_sequence`. `remove_agent` checks: no such agent, `not_found`; a seeded agent, `invalid_params` at
`/params/agent_id` with "This agent is built into this test build and cannot be removed."; the revision differs,
`conflict`; removed already, `conflict` with "This agent was removed already.". In one commit it ends the agent's
session and every live grant `agent_removed`, voids its issued authorizations, cancels its open requests by
`AgentRemoved`, purges its held results `agent_removed`, raises the revocation epoch once when no grant ended, marks
the enrollment removed and sends the agent notice last; `ended_grant_ids` lists every live grant read before the first
step, and the agent's connection closes after the commit (rulings R6-18 and R6-43). `get_agent_configuration` answers
the text for a pending or approved agent, and `not_found` with one message for an unknown, a removed and a seeded agent
(ruling R6-42). The text is null when no bridge sits beside the broker, when the bridge's own function refuses its
path, when a path is not text, or when the text would pass 8,192 characters (rulings R6-21 and R6-44). `pause_agent`
answers `conflict` with "This agent is not approved." for one agent that is pending or removed, and all agents are the
approved and the seeded ones. `decide_request` answers `stale_request` for a request whose agent is not approved
(ruling R6-13). `get_snapshot` lists every agent: pending, approved, removed and seeded. No binary produces the frames
of a handshake, so no run proves a key and no agent can be approved in a run.

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). A
binary now produces the frames of a handshake. On macOS and Linux, in a debug and a release build, a broker listens
on `run/agent.sock` in its data directory from the first step with an open store. A program of an agent connects
there, behind the check of the peer's user id and the caps on connections and handshakes, and the core runs the
handshake on its frames, so a run proves a key and the owner can approve the agent (phase 2 design C.9, rulings
R6-47 and R6-56). On Windows nothing listens.

The budget of D38 is 720 KiB of canonical JSON over the recipient sets, the custom profiles and the live grants;
one recipient set at the schema maximum (about 660 KB) fits. Accounts (CD-W05) and agents are not budgeted, and the
open requests (at most 100) are assumed to fit in the rest of the frame (R24).

Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). The
budget also counts every agent, pending, approved, removed or seeded, at its widest form built from the store's rows:
an agent's record grows without an owner command (a key proof adds the pairing code, a session adds its members), so
it counts at what it can grow to (ruling R6-19). Accounts are still not budgeted. The refusal's message names agents:
"The recipient sets, profiles, grants and agents would no longer fit in one snapshot frame of 1,048,576 bytes, so
remove or shorten some recipient sets, profiles or grants first." (ruling R6-37). `add_agent` past the budget is
refused `invalid_params` at `/params/registered_name` with "Fabric Calendar holds too many agents to show them in one
snapshot; this build cannot add another."

Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request). The
refusal's message names accounts too, as D38 counts them: "Fabric Calendar has no room for this: your groups,
profiles, permissions, agents and accounts together must fit in a fixed space, and this would pass it. Delete or
shorten a group, or take back a permission, and try again. Removing an agent or disconnecting an account frees no
room." (CORE `owner/commands.rs` `BUDGET_MESSAGE`; phase 2 design, ruling R8-83). The text of `add_agent` past the
budget does not change.

`refusal_answer`, `error_frame`, `result_frame`, `handle_oversized` and the `hello` checks moved from BR `spike.rs`
to `owner/frames.rs` with their tests.

### 6.2 Contract change requests (not made here, L5; for the contract owner)

- CCR-1 An error code for "method not implemented in this build". Today `connect_google` answers `unknown_method`,
  which CR 5 reserves for a method the channel does not have.
- CCR-2 `health.store` / `StoreReason` values for in use, newer schema, integrity failed, key missing, wrong key,
  key-kind mismatch, not encrypted, Keychain failure, random-source failure at key generation, and a passing I/O
  failure (all `locked` today); what a locked snapshot means.
- CCR-3 `commit_sequence` for a command that changes nothing (`pause_agent all_agents` with no agents answers
  `not_found` today).
- CCR-4 Whether a `snapshot_required` notice consumes a sequence (today: the first unsent sequence is reused).
- CCR-5 Meaning of `grant.revocation_epoch` (proposal: the counter at creation).
- CCR-6 `revoke_grant` on an ended grant (today `conflict`).
- CCR-7 `decide_request`: `conflict` vs `stale_request` on revision mismatch; code when no longer pending; code for a
  `session` duration with no live session (today `invalid_params`); `selected` narrowing, which CR 7 allows and W04
  refuses with `invalid_params` until CD-W08.
- CCR-8 End reason of a one-request grant whose request ended without use (today `consumed`).
- CCR-9 End reason for "a recipient set the grant names was widened or deleted" (today `authority_reduced`).
- CCR-10 A prover-kind marker on `proof_report`, so a synthetic report can never pass for Isabelle (today
  `get_proof` hides synthetic reports).
- CCR-11 The missing commands of CR 15 / RM 254: cancel, select calendars and Agent Drafts, approve/remove enrollment,
  resolve unknown outcome, People import, list ended requests.
- CCR-12 `subscribe` result cursor (requested vs current); behaviour of a second `subscribe`; the accepted cursor
  range after a restart (`base <= cursor <= notice_sequence`).
- CCR-13 A JSON Pointer in `Refusal`; the bounded line reader in the contract crate.
- CCR-14 The formal context and digest for broker-initiated actions (CR 15; THEORY 4 item 9).
- CCR-15 `Authorization.grant_ids` (a list) in place of the single `grant_id`: a Permit can rest on several grants
  (L7(c)). Today the first id is recorded and the store keeps the list.
- CCR-16 Whether `Agent.last_tool_call_at` may reset to null at a restart (D35; today it is null until the agent's
  first call in the run).
- CCR-17 `session.last_active_at` and `agent.last_tool_call_at` are live fields outside the cursor: they change in
  memory with no commit and no notice (D35), so two snapshots at one cursor may differ in them and a subscriber sees
  them only in its next snapshot. This departs from CR section 7 ("the state at a cursor"). The contract should say
  so, or give them a notice.
- CCR-18 An owner-side limit code. Today a command that would grow the owner's records past their budget is refused
  `invalid_params` (D38), and an answer too long for one frame is refused `internal` with its id and method. Both
  are limits of the owner channel, not wrong parameters or broker faults.

---------------------------------------------------------------------------------------------------------------------

## 7. Audit before effect and gate G2a

### 7.1 Rule

Nothing reaches a provider, an agent result, or an owner success unless the transaction recording it committed
(5.2, 5.7). Any failed write halts the run and drops the step's jobs. There is no path that sends first and records
after.

### 7.2 Fault injection (no product hooks)

- Failing write: the test opens a second connection with the test key and creates
  `CREATE TRIGGER fault BEFORE INSERT ON ledger WHEN NEW.operation_type = '<type>' BEGIN SELECT RAISE(ABORT,
  'injected'); END;` The broker's next commit of that type fails and rolls back; dropping the trigger ends the fault.
  A `RAISE(ROLLBACK)` trigger on a projection table ends the transaction under the writer (the poisoned `WriteTx`,
  section 4).
- Locked database: the second connection holds `BEGIN IMMEDIATE`; the broker's write gets `SQLITE_BUSY` after 250 ms.
  At start: hold `broker.lock` or start a second store on the directory.
- Kill inside a transaction: `crates/fabric-storage/tests/crash.rs` (`harness = false`) re-executes itself; the child
  starts a write, prints `STALLED`, sleeps (or calls `std::process::abort()`); the parent SIGKILLs / waits and
  reopens: no trace of the write, chain verifies. After a kill the reopen retries `InUse` for up to 2 s, because the
  operating system may release the dead process's lock a moment later (Windows).
- A store left without tables (a crash between `Connection::open` and the first migration's commit): built directly
  (a raw keyed connection that creates `broker.db` and closes; a first open whose migration list fails inside
  migration 1), then a clean open.
- Kill after a commit: drop `Broker` without `quit` and start a new one on the same directory (equivalent, 5.1);
  process tests add real SIGKILLs and wait up to 2 s for the lock before the next start.
- Passing I/O at open: the store file made unreadable (`chmod 000`, Unix) and readable again.
- Clock steps: tests pass `now_ms` values that go backward mid-run.

### 7.3 G2a evidence (PLAN 13; RM 242; PLAN 14 store-level rows; ADR108 D10)

| Requirement | Tests (section 9) |
|---|---|
| Fail audit persistence or lock the database | c12, c13, c14 (both tests), s12, s06, p02; the poisoned write (9.1 `tx.rs`) |
| Expire grants; restart (also a reopen) | c01-c06, c27, c27b, c29 (the authorization half in 9.1 `service/tests.rs`), p04 |
| Revoke/pause during proof, queued, before retry | c07-c10 (a void while `queued` is reachable only in-process: the three void reasons are unit tests in 9.1 `service/tests.rs`), c28 |
| Approve, then alter | c11 |
| Accepted insert, response lost, broker killed (store half) | c15, c30 |
| Double-click, dropped notice, cursor gap | c16, c17, p05 |
| Upgrade encrypted fixture database | s07, s08, s09 |
| Kill Isabelle / budget (store half) | c18 (including the report bound to another job), c26, c31 |
| Account A vs B (store half) | c21 |
| Unregistered agent (store half) | c22 |
| DEF-1 (one writer) | s06, p02 (no second writer), c24 (sequential load, gap-free sequences), s11, s15, s16 |
| DEF-2 (configuration first) | p01; the configuration unit tests of 9.1 |
| DEF-4 (used authorizations survive) | c05, c27 |
| DEF-7 (the failing rule stays shown) | c19, c19b |
| PLAN 5 R08 (pause and revoke before the next dispatch) | c07-c10 |
| PLAN 5 R09 (one correlated lifecycle) | c24 (ledger correlation) |
| PLAN 5 R12 (no blind duplicates after restarts) | s12, s15, c12-c15 |
| PLAN 5 R13 (secrets and content protected locally) | s02, s03, s17, p08 |
| Frame bound (CR section 1) | the two frame tests of c20's file (`limits.rs`), 9.1 `owner/subscribe.rs` |
| Not provable in W04 | poll a completed read after revocation (no result storage, D33): moved to CD-W05/W06; accepted for this package (L3) and open for the owner (Q10) |

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The row
"Not provable in W04" is now proved by the tests of question 10 of the phase 2 design's B.16.1:
`crates/fabric-broker-core/tests/q10.rs` (Q1 to Q3, Q5 to Q17, Q19 and Q20) and, for Q4, CORE `service/tests.rs`
(rulings R5-176 and R5-187). A completed read discloses nothing after a revocation, a pause, a disconnect or 24 hours.
Q18, the case of a removed agent, is built with `remove_agent` in step P6 (ruling R5-147).

Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). Q18
is built in `crates/fabric-broker-core/tests/q10.rs`: `remove_agent` purges the agent's held result, cancels its
waiting result request and closes its connection with no reply, and nothing is released (ruling R6-23).

Results as they stand (macOS, Apple silicon, 2026-11-16, debug profile):
- `sh scripts/run.sh cargo test -p fabric-storage -p fabric-broker-core -p fabric-broker --locked`: 329 passed,
  0 failed; 1 ignored (the Keychain test, M1).
- `sh scripts/verify.sh`: passed.
- `sh scripts/verify-desktop.sh`: passed (host tests; release check of the broker and its configuration tests in
  release: 17 passed).
- `sh scripts/verify-desktop.sh --packaged`: passed on a packaged debug build of an earlier state of this
  package; not run against the final code.
- Not run: Linux and Windows builds and tests (CI runners); the release-profile run of the acceptance tests (they are
  `cfg(debug_assertions)`); the Keychain test.

Manual checks by the owner: M1 `cargo test -p fabric-storage --test keychain -- --ignored`; M2 a packaged debug build
launched twice across a rebuild (record the Keychain prompt); M3 Keychain denial shows the `keychain_refused` message
and a relaunch after allowing works. Also open for the owner: ADR-115 (RD-14) and acceptance by the
other-model-family reviewer (PLAN 15.1 CD-W00d).

---------------------------------------------------------------------------------------------------------------------

## 8. Cross-platform and CI

- CI: `cargo check/clippy/test --workspace --all-targets --all-features --locked` on macos-26, ubuntu-24.04,
  windows-2025-vs2026. No Cargo features are added.
- `cfg(target_os = "macos")`: SQLCipher, key pragma, `cipher_log_level`, cipher assertions, the plaintext-header
  check, `keychain` module and `KeychainKey`, `security-framework`, encryption tests s02/s03, the Keychain test.
- `cfg(debug_assertions)` (in `apps/fabric-broker`, `fabric-broker-core` and the host): key source `test`, the
  synthetic agent, `Broker::seed`, `Seed`, `FABRIC_DESKTOP_DATA_DIR`, test key forwarding, and the core's acceptance
  tests. Every CI build is a debug build, so `scripts/verify-desktop.sh` adds, on macOS, `cargo check --release
  --locked -p fabric-broker` (compile only) and `cargo test --release --locked -p fabric-broker --lib` (the release
  configuration refuses the test key and the synthetic agent; parsing only, no store, no Keychain). CD-W11 tests the
  shipped release broker.
  Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request).
  The key source `keychain-debug` is under `cfg(all(target_os = "macos", debug_assertions))` in the broker and under
  `cfg(debug_assertions)` in the host. The release library tests also show that a release build refuses it
  (`a_release_build_refuses_keychain_debug`; phase 2 design, ruling R6-10).
  Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request).
  `scripts/verify-desktop.sh` also runs `cargo clippy --release --locked -p fabric-broker --all-targets -- -D
  warnings`, `cargo check --release --locked -p fabric-mcp-bridge` and `cargo test --release --locked -p
  fabric-mcp-bridge --lib`; the broker's release library tests also run the listener's unit tests (phase 2 design,
  rulings R6-68 and R6-71).
- `cfg(unix)`: modes 0700/0600 and the data-directory mode check; the unreadable-file tests. No owner-uid check.
  Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request).
  Also the agent channel's listener (`apps/fabric-broker/src/listener.rs`) and its dependency `nix` 0.32.0. At the
  bind it checks that `run/` and the socket belong to this user, and it checks the peer's user id on every
  connection, read on macOS and Linux only (L2; phase 2 design C.9, rulings R6-35 and R6-79). The data directory
  still has no owner-uid check.
- Everything else (schema, migrations, ledger, replay, reducer, owner channel, crash harness, process tests) runs on
  all three runners. Process tests use `FABRIC_BROKER_KEY_SOURCE=test` everywhere (SQLCipher with the test key on
  macOS, plain SQLite elsewhere) and never start a macOS broker with `keychain`.
  Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request).
  One process test starts a broker with `keychain-debug` and the synthetic agent; it is refused with exit 78
  before any store opens (3.2).
- `OPENSSL_DIR`, `OPENSSL_LIB_DIR`, `OPENSSL_INCLUDE_DIR` silently switch SQLCipher to OpenSSL. `scripts/build-desktop.sh`
  and `scripts/verify-desktop.sh` unset them before building the broker; CI never sets them; the `cipher_provider`
  assertion catches any other path (exit 78).
- Cost: one SQLite amalgamation compile per cold runner (about 16 s); `sqlcipher-src` (13 MB) fetched on every runner.
- Unverified: Linux/Windows compile of the target split; MSVC with `-U` in `LIBSQLITE3_FLAGS` (low risk: the build
  script passes the tokens unchanged and `cl.exe` accepts `-` options). Fallback if MSVC refuses:
  `-DSQLITE_TEMP_STORE=3` alone on non-macOS.
- `#[allow(clippy::large_enum_variant, reason = "...")]` on `Mutation`, `Input`, `Job`, `ports::AgentInput` and the
  facade's private state; proof results travel boxed between threads in the executable.
- The Tauri sub-workspace does not link the store; the broker is built from the root workspace, so `[env]` applies.

---------------------------------------------------------------------------------------------------------------------

## 9. Test plan

No test touches the Keychain or the network unless `#[ignore]`d; nobody runs an ignored test except the owner (M1).
Temporary directories are made by hand under `std::env::temp_dir()` (pid + counter), removed on `Drop`; the data
directory a test passes is a not-yet-existing child of its temporary directory, so the store creates it with mode
0700. Every core acceptance test ends with `verify_chain()` and `verify_replay()`. The tests start at
`T0 = 1_795_190_400_000` (2026-11-20T16:00:00.000Z). The ids (s, c, p) below are the ones the code's comments use; a
test whose id is shared proves part of the row named.

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). This
change adds two ignored tests that others than the owner run by name. `scripts/verify-desktop.sh` runs
`the_real_debug_bridge_enrolls_and_reaches_the_broker` (`apps/fabric-broker/tests/agent_socket.rs`) in its sources mode
and with `--packaged`, with the real debug bridge, the test key, `--key-dir` and a scratch home, so it opens
no Keychain. A stress run of the listener's reader in `apps/fabric-broker/src/listener.rs`,
`a_peer_that_shuts_down_both_directions_and_keeps_its_descriptor_is_closed_in_time`, is run by name by hand (phase 2
design, rulings R6-67, R6-75 and R6-88).

### 9.1 Unit tests (in source files)

Each name states what the test proves.

`crates/fabric-storage/src/`:
- `apply.rs` (the guards of 3.5): `a_request_moves_only_along_the_lifecycle`, `a_revision_never_skips`,
  `an_ended_grant_never_changes`, `an_authorization_is_consumed_once`, `an_expired_authorization_is_never_consumed`,
  `an_authorization_of_another_run_is_never_consumed`, `a_voided_authorization_is_never_consumed_or_voided_again`,
  `an_authorization_is_issued_in_the_current_run_on_its_agents_grants`,
  `a_dispatch_intent_needs_the_consumption_of_its_authorization`, `a_counter_never_decreases`,
  `a_relied_grant_belongs_to_the_requests_agent`, `only_a_create_reserves_its_event_id_and_always`,
  `a_profile_version_never_touches_the_profiles_revision`, `a_session_starts_live_in_the_current_run_and_ends_once`,
  `re_proof_counts_never_decrease`, `a_pending_request_carries_its_card_and_its_decision`,
  `a_grant_belongs_to_its_origin_requests_agent`, `recipient_sets_rise_by_one_and_stay_deleted`,
  `replay_rebuilds_the_projection_and_finds_a_change_made_beside_it`,
  `a_corrupted_column_is_a_decode_fault_without_its_content`.
- `key.rs` (3.2): `a_generated_key_is_new_each_time`, `the_sql_literal_is_the_raw_key_in_lowercase_hex`,
  `a_key_from_a_slice_takes_exactly_32_bytes`, `the_test_key_is_the_public_constant`,
  `each_key_error_maps_to_its_unavailable_reason`, `a_random_source_failure_has_its_own_message_and_is_retried`,
  `key_kinds_have_their_stored_names`.
- `keychain.rs` (3.2 status mapping, no Keychain call): `a_denial_is_refused_and_never_retried`,
  `a_locked_keychain_and_any_other_status_are_retried`.
- `ledger.rs` (section 4): `the_envelope_hash_covers_the_canonical_envelope` (hash vectors),
  `a_row_without_actor_agent_idempotency_or_run_hashes_nulls`, `operation_ids_are_op_and_32_lowercase_hex`,
  `verify_chain_accepts_equal_times_and_refuses_a_time_that_goes_back`, `a_changed_ledger_row_fails_the_chain`,
  `a_truncated_tail_fails_the_head_check`, `ledger_rows_cannot_be_changed_or_deleted`,
  `a_row_of_an_unknown_type_fails_the_chain`.
- `lib.rs` (D37): `faults_and_errors_print_no_key_and_no_content`, `a_wrong_key_error_prints_neither_key` (macOS),
  `a_failed_backup_prints_no_key`.
- `read.rs`: `next_due_is_the_earliest_due_request`, `proof_ids_are_distinct_newest_first_and_of_one_kind`,
  `an_open_effect_names_the_event_it_targets`, `counts_and_lookups_follow_the_requests`.
- `store.rs` (3.1-3.4, 3.6): `the_read_write_connection_holds_every_pragma`,
  `a_new_store_is_created_at_the_newest_schema_with_two_creation_rows`, `a_store_reopens_with_its_state`,
  `the_directory_and_files_are_private` (Unix), `a_data_directory_open_to_others_is_a_configuration_error` (Unix),
  `a_second_open_of_the_same_directory_is_in_use`, `an_existing_key_without_a_file_is_reused_and_never_created_again`,
  `no_key_and_no_file_creates_the_key_once`, `a_file_without_its_key_is_key_missing_and_no_key_is_created`,
  `a_keychain_failure_is_its_unavailable_reason`, `a_store_refuses_a_key_of_another_kind`,
  `a_wrong_key_is_unavailable_and_the_file_is_never_plaintext` (macOS), `a_plaintext_store_file_is_refused` (macOS),
  `a_passing_io_failure_at_open_is_retried_not_an_integrity_failure`,
  `an_unreadable_store_file_is_unavailable_until_it_can_be_read` (Unix),
  `a_newer_schema_is_refused_and_the_file_is_unchanged`, `a_migration_row_is_dated_no_earlier_than_the_last_commit`,
  `the_backup_opens_with_the_store_key_and_verifies`, `migrations_run_in_order_and_a_gap_is_refused`,
  `a_failed_migration_changes_nothing`, `a_store_left_without_tables_is_created_on_the_next_open`.
- `time.rs` (moved): `known_instants`, `a_later_instant_is_written_as_the_last_one`,
  `the_contract_crate_reads_every_day_back`.
- `tx.rs` (section 4, D34): `a_write_appends_one_ledger_row_and_a_refused_write_appends_none`,
  `a_write_without_a_mutation_appends_no_ledger_row`, `an_audit_only_write_appends_no_ledger_row`,
  `notices_take_the_next_sequences_and_a_refusal_takes_none`, `a_write_dated_before_the_last_commit_is_refused`,
  `an_unknown_operation_type_is_refused`, `creation_and_migration_mutations_are_the_runner_s`,
  `the_run_of_a_write_is_the_run_it_starts`, `a_write_that_goes_on_after_a_refused_mutation_commits_only_the_rest`,
  `a_fault_that_ends_the_transaction_fails_the_whole_write_even_when_the_caller_goes_on` (the poisoned write).

Amendment (2026-12-08, step P7a, store migration 3; approved by the owner with the merge of its pull request). The
`store.rs` test `a_new_store_is_created_at_the_newest_schema_with_two_creation_rows` is now
`a_new_store_is_created_at_the_newest_schema_with_three_creation_rows`. The new unit tests of migration 3 are listed
in the amendment under the table of 9.2.

Amendment (2026-12-09, the store's start-up of SQLCipher; approved by the owner with the merge of its pull request).
`store.rs` adds `sqlite_starts_up_and_connect_then_opens` (`start_up_sqlite` succeeds, a second call succeeds too, and
`connect` then opens), `a_failed_start_up_is_not_kept_and_the_next_call_tries_again` (with an attempt given by the
test: a failed attempt refuses its call as `sqlite start-up`, the next call tries again, and after a success no attempt
runs), `a_poisoned_start_up_lock_is_read_as_it_is` (a poisoned lock does not panic the start-up, and a success is kept),
`a_failed_key_statement_is_mapped_by_its_code_alone` (on errors built by code, `SQLITE_NOMEM`
is `Io`; `SQLITE_ERROR`, `SQLITE_MISUSE`, `SQLITE_NOTADB`, `SQLITE_CANTOPEN`, `SQLITE_IOERR`, `SQLITE_BUSY` and an error
without a code are the refusal `key statement`; for the refusal of `SQLITE_ERROR`, neither the Display nor the Debug
form holds the key's hex or the text `PRAGMA` in any letter case), `a_failed_start_up_is_a_configuration_refusal`
(`sqlite start-up` at open, a broken rule outside it) and `an_empty_store_file_opens_as_a_new_store` (3.4 step 7). The
wrong-key tests are unchanged.

`crates/fabric-broker-core/src/`:
- `ids.rs`: `a_new_id_is_the_prefix_and_32_hex_digits`, `a_provider_event_id_is_26_base32hex_digits`,
  `base32hex_writes_every_bit`.
- `owner/groups.rs` (D19): `removing_members_or_domains_narrows_a_set`, `a_new_member_or_domain_widens_a_set`.
- `owner/profiles.rs` (D20, 6.1): `the_same_rows_or_narrower_rows_are_no_expansion`,
  `every_wider_row_is_listed_in_matrix_order`, `block_to_ask_is_an_expansion_and_allow_to_block_is_not`,
  `the_expansion_digest_is_over_the_listed_rows`, `a_built_in_name_in_any_case_is_taken`,
  `a_built_in_name_with_spaces_or_invisible_characters_is_taken`, `a_new_profile_id_is_custom_and_16_hex_digits`.
- `owner/subscribe.rs` (5.4, D5, D6, D38): `a_cursor_ahead_of_the_store_needs_a_snapshot`,
  `a_cursor_below_the_base_needs_a_snapshot`, `a_cursor_equal_to_the_base_after_a_restart_is_accepted`,
  `a_cursor_older_than_the_ring_needs_a_snapshot`, `a_subscription_sends_the_ringed_notices_after_its_cursor`,
  `nothing_is_written_before_a_subscription`, `a_step_of_256_notices_is_sent_whole_and_257_needs_a_snapshot`,
  `a_frame_over_the_bound_is_never_written`, `a_new_run_empties_the_ring_and_ends_the_subscription`.
- `owner/tests.rs` (5.3, 6.1): `hello_reports_the_broker_the_build_and_the_limits`,
  `hello_with_another_schema_version_is_refused`, `refusals_by_layer`, `an_oversized_line_is_malformed`,
  `connect_google_is_unknown_in_this_build_and_not_stored`,
  `a_duplicate_command_gets_the_same_bytes_and_changes_nothing`, `a_duplicate_refusal_is_answered_again`,
  `a_reused_command_id_is_refused`, `stale_unknown_and_narrowed_decisions_are_refused`,
  `activation_raises_the_profiles_revision_and_the_revocation_epoch_once`,
  `a_custom_profile_named_like_a_built_in_is_refused`, `an_expansion_needs_the_owner_to_acknowledge_its_digest`,
  `saving_a_custom_profile_raises_the_revision_and_only_the_active_one_the_epoch`,
  `a_subscription_at_the_base_after_a_restart_is_accepted_and_below_it_is_not`, `get_proof_hides_a_synthetic_report`,
  `proof_ids_are_distinct_and_newest_first`, `full_details_carry_the_action_and_redacted_ones_do_not`,
  `disconnect_google_sends_the_account_notice_last_and_answers_with_its_sequence`,
  `pausing_all_agents_raises_each_revision_and_the_pause_epoch`, `a_revoked_grant_ends_and_a_second_revoke_is_conflict`,
  `a_warning_calendar_must_name_a_stored_calendar`.
- `service/activity.rs` (D35, 5.5): `a_session_with_no_call_idles_1800000_ms_after_its_connect`,
  `a_call_moves_the_idle_deadline_and_records_the_last_tool_call`, `an_ended_session_has_no_deadline`,
  `a_session_is_idle_at_exactly_the_idle_limit` (c39).
- `service/clock.rs` (D34): `a_clock_starts_at_the_wall_clock_when_it_is_ahead`,
  `a_clock_starts_at_the_last_commit_when_the_wall_clock_is_behind`, `a_backward_step_keeps_now_and_grows_the_offset`,
  `a_forward_step_moves_now_forward_and_keeps_the_offset`, `now_never_decreases`.
- `service/durations.rs` (D40; c37):
  `the_table_proposes_until_revoked_only_for_an_allowed_create_in_a_writable_calendar`,
  `a_custom_profile_chooses_the_row_by_the_calendar`, `a_duplicated_calendar_entry_reads_as_the_theory_reads_it`,
  `a_calendar_missing_from_the_facts_fails_closed`, `a_run_that_cannot_carry_out_a_change_proposes_one_request`,
  `a_request_that_is_the_origin_of_a_lasting_grant_proposes_one_request`, `the_function_never_proposes_a_session`,
  `a_duration_is_longer_only_above_the_ceiling`.
- `service/epochs.rs` (5.6): `a_fence_holds_only_while_every_version_is_unchanged`.
- `service/facts.rs` (10.3): `a_one_request_grant_is_offered_only_to_its_origin_request`,
  `a_classification_is_offered_no_ended_grant`, `a_fresh_proof_is_offered_every_relied_grant_even_ended`,
  `a_pending_effect_names_its_calendar_and_its_target_event`.
- `service/grants.rs` (5.5): `an_ended_grant_of_any_term_is_never_valid`,
  `a_one_request_grant_is_valid_only_while_its_origin_is_open`, `an_until_revoked_grant_is_valid_until_it_ends`,
  `a_session_grant_needs_its_session_live_in_this_run`, `a_session_grant_is_live_until_just_before_the_idle_limit`
  (c39), `a_session_with_no_call_idles_1800000_ms_after_its_connect`, `a_grant_names_its_sets_and_its_accounts`.
- `service/limits.rs` (5.9, D24): `each_limit_refuses_at_its_maximum_and_not_below`, `the_total_is_checked_first`,
  `the_rate_waits_until_the_oldest_call_leaves_the_window`, `a_busy_window_is_one_row_per_agent_with_its_count`,
  `quit_flushes_every_open_window`.
- `service/pipeline.rs` (5.7, D16, D17): `the_grant_check_refuses_any_id_outside_the_facts`,
  `only_an_isabelle_permit_allows_a_classification`, `a_fresh_permit_authorizes_only_when_everything_it_needs_is_there`,
  `block_and_need_approval_need_a_ruling`, `the_reproof_counters_are_per_purpose_and_stop_at_the_maximum`,
  `transient_failures_wait_2_4_and_8_s_then_end`, `a_provider_hint_longer_than_the_backoff_is_used_within_the_budget`.
- `service/reducer.rs` (5.7): `the_reducer_never_yields_a_move_the_lifecycle_refuses` (all 23 x 23 pairs),
  `the_reducer_drives_exactly_the_transitions_of_the_w04_table` (25 of 39), `no_event_moves_a_terminal_request`,
  `the_transitions_left_to_later_packages_are_not_driven`.

  Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request).
  `the_transitions_left_to_later_packages_are_not_driven` is now `the_reducer_drives_every_transition_of_the_contract`
  (all 43), and `agent_removed_cancels_exactly_its_nine_states` is added (ruling R6-17).
- `service/tests.rs` (in-process service): `facts_hold_every_connected_account_and_its_selected_calendars` (11.3 W2),
  `a_classification_has_no_relied_list_and_a_fresh_proof_the_stored_one`,
  `an_ended_relied_grant_is_offered_to_the_fresh_proof_marked_ended`,
  `a_one_request_grant_is_offered_only_to_its_origin_request`,
  `a_result_naming_a_grant_outside_its_facts_is_undecided_for_every_purpose_and_verdict`,
  `the_watchdog_ends_a_proof_past_35_s_and_a_late_result_is_ignored`,
  `a_fresh_permit_is_authorized_then_handed_off_in_its_own_commit`,
  `a_transient_attempt_waits_and_the_retry_proves_again_on_the_relied_list`,
  `recovery_ends_the_dead_runs_sessions_and_leaves_its_dispatch_unknown`, `a_restart_with_nothing_open_sends_no_notice`,
  `a_repeated_call_returns_its_request_and_writes_nothing`, `a_call_past_a_limit_is_busy_and_counted_in_the_agents_window`,
  `a_connect_that_replaces_a_session_raises_the_revision_once_and_closes_the_old_connection`,
  `a_call_on_a_connection_without_a_session_is_not_permitted`, `quit_ends_live_sessions_and_their_grants_with_app_quit`,
  `an_idle_session_ends_with_its_grants_at_1800000_ms` (c39),
  `a_discarded_classification_is_proved_again_until_its_counter_is_spent`,
  `a_backward_clock_step_is_reported_once_and_never_lowers_now`,
  `an_authorization_issued_before_a_clock_step_expires_60_s_later_on_the_floored_clock` (the authorization half of
  c29), `a_fence_changed_while_queued_voids_the_authorization`, `a_grant_ended_while_queued_voids_the_authorization`,
  `an_agent_paused_while_queued_voids_the_authorization` (the three `queued` voids of c08).

`apps/fabric-broker/src/`:
- `config.rs` (3.3, D27): `the_test_key_and_a_directory_are_a_configuration` (debug),
  `the_synthetic_agent_runs_with_the_test_key` (debug), `the_synthetic_agent_is_refused_without_the_test_key`,
  `a_missing_variable_is_named`, `a_relative_data_directory_is_refused`, `a_data_directory_that_is_a_file_is_refused`,
  `an_unknown_value_is_refused_without_printing_it`, `a_release_build_refuses_the_test_key` (release),
  `a_release_build_refuses_the_synthetic_agent` (macOS release),
  `the_variable_names_are_those_the_host_and_the_relay_spell`, `an_unknown_broker_variable_is_refused`,
  `variables_outside_the_prefix_are_ignored`, `the_keychain_is_refused_off_macos` (not macOS),
  `the_keychain_is_a_key_source_on_macos` (macOS).
- `reader.rs` (unchanged): `splits_at_line_feeds`, `a_line_at_the_bound_is_a_frame`,
  `a_longer_line_is_reported_once_and_skipped`, `an_unterminated_last_line_is_reported`,
  `end_inside_an_oversized_line_is_the_end`, `carriage_returns_are_kept`.
- `synthetic.rs` (5.10): `a_proposal_is_a_valid_create_on_the_synthetic_calendar`,
  `the_seed_names_the_synthetic_agent_and_account`, `the_classifier_never_answers_a_permit`,
  `a_new_agent_has_nothing_due`.

### 9.2 Storage acceptance (`crates/fabric-storage/tests/`)

| Id | File | Test | Proves |
|---|---|---|---|
| s01 | `open.rs` | `pragmas_hold_on_every_connection` | WAL and the 250 ms busy timeout hold on every open (3.1) |
| s02 | `encryption.rs` (macOS) | `no_plaintext_in_db_wal_shm_or_open_files` | no byte of a marker in `broker.db`, `-wal`, `-shm`, any file of the directory or any open file, store open and closed; a control shows the scanner sees it (3.1; R12, R13) |
| s02 | `encryption.rs` (macOS) | `compile_options_have_codec_and_temp_store_3` | the linked SQLite is SQLCipher with `TEMP_STORE=3` |
| s02 | `encryption.rs` (macOS) | `cipher_provider_is_commoncrypto` | the provider is CommonCrypto (SPIKE option (c)) |
| s03 | `encryption.rs` (macOS) | `a_wrong_key_is_unavailable_never_plaintext` | a wrong key is `WrongKey`, final; the file is byte-identical |
| s03 | `encryption.rs` (macOS) | `a_plaintext_file_at_the_store_path_is_refused` | a plaintext SQLite file is `NotEncrypted` and left untouched |
| s04 | `open.rs` | `an_existing_store_without_its_key_is_key_missing_and_unchanged` | 3.2: no new key over an existing file |
| s04b | `open.rs` | `a_key_left_without_a_store_is_reused_and_never_created_again` | 3.2: a key left by a crash is reused; `create` never called |
| s05 | `open.rs` | `a_store_refuses_a_key_of_another_kind` | 3.4 step 8: `KeyKindMismatch`, store unchanged |
| s05b | `open.rs` | `a_test_store_refuses_the_keychain_kind_whatever_key_it_holds` | 3.2: a test-key store meets a Keychain-kind provider as `KeyKindMismatch` with no key and with its own key; a Keychain-kind store whose key is gone stays `KeyMissing` |
| s06 | `open.rs` | `a_second_open_of_the_same_directory_is_in_use` | one process per data directory; the lock frees when the store is gone |
| s06 | `crash.rs` | `the_lock_is_free_after_its_process_is_killed` | the OS releases `broker.lock` when its process dies |
| s07 | `open.rs` | `a_newer_schema_is_refused_and_the_file_is_unchanged` | 3.4 step 5: byte-identical file, no backup |
| s08 | `migration.rs` | `the_v2_store_migrates_with_a_verified_backup` | one migration transaction after one backup; chain and replay verify; a version 2 store and a test-only migration 3 (`WITH_V3`) |
| s08 | `migration.rs` | `the_backup_opens_with_the_same_key_and_verifies_chain_and_replay` | the backup is keyed with the store key and verifies as a store |
| s08 | `migration.rs` | `the_backup_name_binds_schema_and_ledger_head` | the name of 3.6 |
| s08 | `migration.rs` | `restoring_the_backup_reopens_version_2` | a downgrade is restoring the backup by hand |
| s08 | `migration.rs` | `a_migration_with_a_clock_behind_the_last_commit_keeps_ledger_time_non_decreasing` | D34 at a migration; the next start verifies |
| s09 | `migration.rs` | `migration_1_matches_the_frozen_schema` | migration 1 alone has the schema of `fixtures/schema-v1.sql`; migrations 1 and 2 on an empty database, and a store made by `Store::open`, have the schema of `fixtures/schema-v2.sql` |
| s09 | `migration.rs` | `the_frozen_schema_reads_the_same_from_a_crlf_checkout` | the comparison holds on a CRLF checkout, for `schema-v1.sql` and `schema-v2.sql` |
| s10 | `ledger.rs` | `a_write_appends_one_ledger_row_and_a_refused_write_appends_none` | section 4, D3 |
| s10 | `ledger.rs` | `a_write_without_mutations_appends_no_ledger_row` | section 4 |
| s10 | `ledger.rs` | `an_audit_only_write_appends_no_ledger_row` | D24 |
| — | `ledger.rs` | `ledger_rows_carry_the_envelope_and_hashes_of_section_4` | the envelope fields and the hash rule |
| s11 | `ledger.rs` | `a_changed_ledger_row_makes_the_store_unavailable` | a changed row is named; the next open is `Integrity` |
| s11 | `ledger.rs` | `a_truncated_tail_fails_the_head_check` | the head in `meta` catches truncation |
| s11 | `ledger.rs` | `a_ledger_time_that_goes_backward_fails_verification` | D34 in `verify_chain` |
| s11 | `ledger.rs` | `ledger_and_audit_rows_cannot_be_updated_or_deleted` | the append-only triggers hold for a second keyed connection |
| s12 | `ledger.rs` | `a_failed_commit_leaves_no_row_and_the_head_unchanged` | 5.2, 7.2: an injected trigger rolls the whole write back |
| s13 | `replay.rs` | `replay_rebuilds_every_projection_table` | seeded random writes over every projection table replay equal, before and after a reopen |
| s13 | `replay.rs` | `replay_detects_a_projection_changed_outside_apply` | a projection change beside `apply` fails replay while the chain verifies |
| s14 | `ledger.rs` | `notice_sequences_rise_by_one_and_survive_reopen` | D5 |
| s15 | `crash.rs` | `an_abort_inside_a_write_leaves_nothing` | 7.2 |
| s15 | `crash.rs` | `a_sigkill_inside_a_write_leaves_nothing` | 7.2 |
| s15 | `crash.rs` | `a_committed_write_survives_sigkill` | 7.1, `synchronous = FULL` |
| s15 | `crash.rs` | `a_store_left_without_tables_is_created_on_the_next_open` | 3.4 step 7, both setups of 7.2 |
| s16 | `fitness.rs` | `only_apply_writes_projection_tables` | D3: a source scan of `crates/fabric-storage/src` |
| — | `fitness.rs` | `the_scan_finds_projection_writes_and_ignores_comments` | the scan itself; also each verb of the second scan, and the cut of a test module that keeps the code after it |
| s16 | `fitness.rs` | `only_the_store_calls_the_purge_and_the_backup_write_the_tables_outside_the_ledger` | D3 since store version 2: `held_result_payloads` and `observation_evidence` are written only by `WriteTx::put_held_payload`, `WriteTx::put_evidence`, the purge in `apply.rs` and the backup copy; the scan compares what each file of `src` writes (verb and table, outside its test modules, `src/testing.rs` skipped) with that exact list, so a missing write fails as an extra one does |
| s17 | `secrecy.rs` | `failures_print_no_key_and_no_content` | D37: a wrong key (macOS), an injected trigger, a JSON column corrupted to hold a marker (as a JSON string, which serde would quote), a failed backup; no Display, Debug or owner message holds the key's hex or the marker |
| M1 | `keychain.rs` (macOS, ignored) | `keychain_key_round_trip` | 3.2: the key goes into the Keychain and comes back unchanged |
| s18 | `src/ledger.rs` (unit) | `old_payloads_decode_and_encode_to_the_same_bytes` | 3.6: a payload of every `Mutation` variant as the store wrote it before `undecided_cause` existed decodes and encodes to the same bytes; a move with the member does too, and the reader finds it |
| s19 | `src/rows.rs` (unit) | `every_undecided_cause_has_its_stored_text` | 5.7: each cause keeps its stored text, serde writes the same text, and `ALL` holds each once |
| s20 | `src/tx.rs` (unit) | `only_a_move_to_undecided_names_its_cause` | 4: `WriteTx::apply` refuses a move to `undecided` without a cause and a cause on another move; the moves it applies pass `verify_chain` and `verify_replay` |
| s20 | `src/ledger.rs` (unit) | `a_move_that_names_its_cause_is_correlated_to_its_request` | 4: `append` refuses a cause in a commit correlated to another id |
| s21 | `src/ledger.rs` (unit) | `an_unknown_or_odd_cause_decodes_as_none` | 3.6: a newer text, a number, `null` and an unknown member decode, as no cause |
| s22 | `src/read.rs` (unit) | `the_reader_finds_the_cause_of_the_undecided_move` | 4: the newest move of the request itself, not another request's move in the same row; an unknown text and a number read as no cause without a fault; committed rows only |
| s23 | `src/ledger.rs` (unit) | `a_store_with_causes_replays` | 4: `verify_chain` and `verify_replay` over an old move with no member and a cause this build does not know; the `requests` row has the same bytes with and without a cause |
| s23 | `replay.rs` | `replay_rebuilds_every_projection_table` | 4: the random model's moves to `undecided`, with causes drawn from `UndecidedCause::ALL`, replay |
| s24 | `migration.rs` | `a_store_written_by_main_migrates_and_replays` | 3.6, phase 2 design A.8.2: each frozen version 1 store written by main (`store-v1-2d41210.sql`, `store-v1-20eb2d8.sql`, and `store-v1-20eb2d8.macos.db` on macOS) opens with this build, which takes and verifies the version 1 backup and runs migration 2; chain, replay and invariants pass; every row of a version 1 table is the fixture's, the five new columns of `effects` are NULL, the tables of migration 2 are empty; a version 2 write then replays across the migration row |
| s24 | `frozen.rs` | `the_frozen_store_of_2d41210_opens_and_replays`, `the_frozen_store_of_20eb2d8_opens_and_replays`, `the_encrypted_frozen_store_of_20eb2d8_opens_and_replays` (macOS) | each fixture loads with the test key and opens at version 1 with migration 1 alone; its chain and replay verify to its head |
| s25 | `gates.rs` | `g1_grant_finds_an_enrollment_grant_at_version_2` to `g9_only_a_change_reserves_an_effect`, one test per gate | R2 of 3.6: the branch of each gate G1 to G9 at version 2, no change on a store opened with migration 1 alone, and a replay of one ledger whose rows before and after the migration row take the two sides of the gate |
| s26 | `src/read.rs` (unit) | `effect_columns_stay_version_1` | R3 of 3.6: `EFFECT_COLUMNS` keeps the ten columns of version 1 |
| s27 | `migration.rs` | `a_held_payload_is_gone_after_its_purge` | after `HeldResultPurged` the payload row is gone and the reader answers None; the backup before a migration to a test-only version 3 holds no payload row |
| s27 | `src/apply.rs` (unit) | `the_close_after_a_purge_empties_the_wal` | after a purge, `Store::close` checkpoints, so the `-wal` file is gone or empty while a second connection stays open |
| s27 | `src/apply.rs` (unit) | `a_busy_checkpoint_answers_false_and_keeps_the_flag` | while another connection reads, `Store::checkpoint` answers false and the purge flag stays set; `Store::close` still succeeds; after the reader ends, a reopened store checkpoints |
| s27 | `migration.rs` | `a_purged_payload_leaves_no_bytes_in_the_store_file` | after a purge and `Store::close` no payload row is left; off macOS no byte of the payload's marker is in `broker.db` or a file beside it; on macOS the search runs through the keyed connection only when the build has `sqlite_dbpage`, which this SQLCipher build lacks, so there it checks the rows alone (the gap is stated in the test) |
| s28 | `migration.rs` | `a_partial_backup_is_removed_at_the_next_migrating_open` | a `.partial` copy left in `backups/`, and the files beside it, are gone after the next open that migrates |
| s28 | `src/backup.rs` (unit) | `a_failed_backup_leaves_no_file` | a backup that fails its check leaves no partial copy and no file beside it, and names its error (`StoreFault::Chain`) |
| s28 | `src/backup.rs` (unit) | `remove_beside_removes_the_journal_files_beside_a_path` | `remove_beside` removes exactly the `-wal`, `-shm` and `-journal` files of its path; a second call is a no-op |
| s29 | `src/apply.rs` (unit) | `a_stored_read_commits_and_a_stale_one_is_refused` | `ReadFinished` held, `HeldResultStored`, `put_held_payload` and `RequestMoved` in that order commit; `HeldResultStored` after a stale `ReadFinished` is refused |
| s30 | `src/apply.rs` (unit) | `the_commit_check_refuses_a_held_result_without_its_payload` | a `HeldResultStored` without `put_held_payload` commits nothing, also when the write goes on after a refused put; the reader fails closed on a changed payload |
| s30 | `src/apply.rs` (unit) | `the_commit_check_refuses_evidence_that_is_missing_or_not_named` | an `ObservationRecorded` that names missing evidence commits nothing, and evidence commits only with a change that names it |
| s30 | `src/apply.rs` (unit) | `evidence_of_exactly_the_bound_is_put` | evidence of exactly `MAX_EVIDENCE_BYTES`, named by its observation, commits and reads back with its digest |
| s30 | `src/apply.rs` (unit) | `a_second_put_of_one_id_commits_nothing` | a second `put_evidence` or `put_held_payload` of one id fails and the whole write commits nothing |
| s31 | `invariants.rs` | `the_test_world_passes_every_invariant` and one `i<n>_..._fails_the_open` test per invariant it reaches (I1, I5 to I21, I24 to I28) | R5 of 3.6: a store that breaks an open invariant at a version it applies to fails the next open |
| s31 | `src/store.rs` (unit) | `twenty_six_invariants_apply_at_version_2_and_seven_at_version_1`, `the_lists_of_i27_are_every_stored_value` | R5 of 3.6: seven invariants apply at version 1 and 26 at version 2; each list of I27 is every value of its stored enum |
| s32 | `src/ledger.rs` (unit) | `new_payloads_decode_and_encode_to_the_same_bytes` | R6 of 3.6: a payload of every `Mutation` variant migration 2 adds, with every optional member null at least once, decodes and encodes to the same bytes; a new variant does not compile until it has a payload |
| s33 | `src/ledger.rs` (unit) | `migration_2_adds_the_twelve_types_of_a6_in_order` | section 4: the twelve operation types of store version 2 follow the 22 of version 1, and `NOT_PROJECTION` names the two tables outside the ledger |
| s34 | `src/rows.rs` (unit) | every `..._keeps_its_stored_json`, `..._keeps_its_three_stored_forms` and `every_..._has_its_stored_text` test of the file other than s19's, and `an_observed_event_prints_no_content` | R6 of 3.6: the stored JSON of each new row type, of `ObservedEvent` and of `SystemAction`, byte for byte with null optional members; the stored text of every value of every new stored enum, and `ProverKind`'s; the `Debug` of an observed event prints no address, event id or revision |
| s34 | `src/mutation.rs` (unit) | `every_session_end_reason_has_its_stored_text`, `every_void_reason_has_its_stored_text` | R6 of 3.6: each value keeps its stored text, `agent_removed` included |
| s35 | `src/apply.rs` (unit) | the other tests that migration 2 added to the file | the guards of the new `Mutation` variants (enrollments and their grants, releases, held results and their purge, read attempts, effect events, resolution causes, observations) and the gated branches of existing variants commit what they allow and refuse the rest with their texts; a change of version 2 is refused on a version 1 store |
| s36 | `src/read.rs` (unit) | `schema_at_least_reads_the_store_s_version`, `agent_views_hold_every_agent_in_the_order_it_was_added` | the gate reads the version of the store it is on; the agent views hold every agent, enrolled or seeded and a removed one included, in the order it was added |
| s36 | `src/apply.rs` (unit) | `observations_of_one_time_are_read_in_the_order_written` | the three observation readers break a tie of equal `observed_at_ms` by the order written, live, after replay and after a reopen |
| s36 | `src/apply.rs` (unit) | `a_mismatched_evidence_row_has_no_digest` | `evidence_digest` answers None for evidence whose content no longer matches its digest, as `evidence` does |
| s36 | `src/apply.rs` (unit) | `the_releases_of_a_subject_are_newest_first_up_to_the_limit`, `a_held_result_is_purged_once_with_its_content` | `releases_of_subject` lists newest first by `released_at_ms`, and of equal times the one written last first, up to its limit; the unpurged held results of an account and of an agent hold the stored result until its purge |
| s37 | `src/apply.rs` (unit) | `a_removal_commits_with_the_ends_of_the_agents_grants_and_session`, `an_enrolled_agents_row_commits_with_its_approval`, `a_release_and_its_requests_completion_commit_together`, `an_owners_resolution_commits_with_its_cause`, `a_purged_result_keeps_no_payload` | the commit check refuses what the open would refuse (I10 and I11, I8, I15, I28, I18 at store version 2): each such write is refused, the ledger head does not move and the store opens again; the order of phase 2 design A.4.8 still commits |

Amendment (2026-12-08, step P7a, store migration 3; approved by the owner with the merge of its pull request). The
rows above changed with migration 3 as follows (phase 2 design A.8.2 to A.8.4; rulings R7-18 to R7-21 of its I.20).
Each new test is listed under the id whose subject it extends, so no new id was needed.
- s08: the tests run on a store of version 3 made by this build (`v3_store`) and a test-only migration 4 on the three
  real ones (`WITH_V4`). `the_v2_store_migrates_with_a_verified_backup` is now
  `the_v3_store_migrates_with_a_verified_backup`, and `restoring_the_backup_reopens_version_2` is now
  `restoring_the_backup_reopens_version_3`. The backup is named `broker-v3-...`. New:
  `a_store_with_a_google_account_migrates_with_a_backup_that_replays_it`, a store with rows in both new tables whose
  backup of version 3 verifies its chain and replay.
- s09: `migration_1_matches_the_frozen_schema` also compares migrations 1 to 3 on an empty database, and a store made
  by `Store::open`, with `fixtures/schema-v3.sql`; migrations 1 and 2 alone still match `schema-v2.sql`. The CRLF test
  also reads `schema-v3.sql`.
- s13: the replay model also writes `provider_accounts` and `provider_calendars`, through one Google account whose
  provider rows follow its account record. `the_lists_name_every_table_of_a_new_store` (`replay.rs`): the tables of a
  store made by this build are `PROJECTION_TABLES` (26 names) and the five outside the projection, and the lists of
  `fitness.rs` and `replay.rs` are equal.
- s17: `a_refused_token_reference_leaves_no_trace` (`secrecy.rs`): a `ProviderAccountPut` whose `token_ref` is not the
  token's fixed name is refused, and the refused text is in no error, no ledger payload and no row of
  `provider_accounts`; the refusal leaves the write usable.
- s24: `a_store_written_by_main_migrates_and_replays` opens each version 1 fixture with `&MIGRATIONS[..2]`, so it
  still runs migration 2 alone. New in `migration.rs`: `a_version_1_store_goes_to_version_3_in_one_open` (one backup
  of version 1, then two migration rows) and `a_version_2_store_migrates_and_replays`, on the frozen version 2 store
  `fixtures/store-v2-62173af.sql` and, on macOS, `store-v2-62173af.macos.db` (one backup of version 2, one migration
  row, every row of a version 2 table kept, then a Google account written and replayed across the migration row).
  New in `frozen.rs`: `the_frozen_store_of_62173af_opens_and_replays` and
  `the_encrypted_frozen_store_of_62173af_opens_and_replays` (macOS), which open that fixture at version 2 with
  `&MIGRATIONS[..2]`. The fixture's generator is kept as the record `write_frozen_store-62173af.rs.txt`.
- s25: each gate test runs on a store made by this build (version 3) and on a version 1 store migrated by this build.
- s27: `a_held_payload_is_gone_after_its_purge` checks the backup before the test-only migration 4.
- s31: `invariants.rs` adds `i22_a_record_calendar_without_its_provider_calendar_fails_the_open`,
  `i23_a_connected_google_account_without_its_subject_fails_the_open` and
  `an_account_without_a_provider_account_passes_i22_and_i23`. The count test of `src/store.rs` is now
  `twenty_eight_invariants_apply_at_version_3_twenty_six_at_version_2_and_seven_at_version_1`.
- s32: `new_payloads_decode_and_encode_to_the_same_bytes` covers sixteen literals, three of them for the two variants
  of migration 3.
- s33: `migration_3_adds_the_six_types_of_a6_in_order` (`src/ledger.rs`): the six types of store version 3 follow the
  34 of version 2.
- s34: `src/rows.rs` adds `a_provider_account_row_keeps_its_stored_json`,
  `a_provider_calendar_row_keeps_its_stored_json`, `every_revocation_state_has_its_stored_text`,
  `a_provider_account_row_prints_no_subject` and `a_provider_calendar_row_prints_no_google_id`.
- s35: `src/apply.rs` adds `a_change_of_version_3_is_refused_on_a_version_2_store`,
  `a_provider_account_put_follows_its_guards`, `a_provider_calendar_put_follows_its_guards` and
  `a_subject_another_provider_account_holds_is_refused_by_the_index`.
- s36: `src/read.rs` adds `the_provider_readers_find_nothing_on_a_new_store` and
  `the_provider_readers_follow_their_keys_and_orders`; `src/apply.rs` adds
  `the_provider_readers_fail_on_a_record_that_does_not_decode`.
- s37: the commit check also refuses what I22 and I23 would refuse at store version 3:
  `a_google_accounts_calendars_commit_with_their_provider_rows`, `a_connected_google_account_commits_with_its_subject`,
  `the_writes_of_a_google_account_commit_in_each_order` and
  `an_account_without_a_provider_account_commits_its_calendars` (`src/apply.rs`).

Amendment (2026-12-09, the store's start-up of SQLCipher; approved by the owner with the merge of its pull request).
`start_up.rs` is a new test file, its own binary with one test, so that the test's threads make the process's first
SQLite call: `stores_opened_at_once_on_many_threads_all_open`. 32 threads wait at a `std::sync::Barrier`, then each
opens a new store with the test key in a directory of its own and closes it. Every open and every close must succeed,
and every thread is joined before the test asserts. The test guards against the fault's return; it cannot reproduce the
fault on demand. The effect of a start-up of this kind (one keyed in-memory open before the threads' opens) was measured
in a minimal program and in a model with the gap widened, not in a real test binary. The test has no id in the table
above.

### 9.3 Core acceptance (`crates/fabric-broker-core/tests/`; in-process, test key)

The tests start the broker with `Attachments { prover: Some(ProverIdentity { kind: Isabelle, .. }), provider_present:
true }` where needed and feed `ProofDone` / `AttemptDone`. The shared harness is `tests/common/mod.rs`.

Amendment (2026-12-06, step P4; approved by the owner with the merge of that step's pull request). The member
`provider_present` is now `provider: Option<ProviderKind>`: where the tests attached a provider they attach
`Some(ProviderKind::Practice)`, and where they attached none, `None` (`tests/common/mod.rs`).
One new test in `tests/durations.rs`,
`a_google_run_cannot_carry_out_a_change_on_an_account_without_a_provider_account`, attaches
`Some(ProviderKind::Google)` to show that such a run cannot carry out a change on an account without a provider account.

| Id | File | Test | Proves |
|---|---|---|---|
| c01 | `grants.rs` | `restart_ends_session_grants_with_broker_restart` | 5.5, 5.8; an until-revoked grant is untouched |
| c02 | `grants.rs` | `quit_ends_session_grants_with_app_quit` | 5.8; a clean end of the run |
| c03 | `grants.rs` | `until_revoked_survives_restart_and_revoked_stays_revoked` | 5.5, 5.8 |
| c04 | `grants.rs` | `a_one_request_grant_ends_consumed_with_its_request_and_serves_no_other` | D18 |
| c05 | `dispatch.rs` | `an_authorization_from_before_a_restart_is_never_handed_off` | DEF-4: consumed stays consumed; issued is voided `broker_restart`; within 60 s |
| c06 | `sessions.rs` | `an_idle_session_ends_at_1800_s_with_session_idle_timeout` | 5.5; changed with c39: it ends at the last call + 1 800 000 ms, no longer 1 ms later |
| c06 | `sessions.rs` | `a_status_poll_keeps_a_session_alive` | D35, R20; ends at the poll + 1 800 000 ms (c39) |
| c06 | `sessions.rs` | `a_session_with_no_call_has_last_active_at_its_start_and_idles_1800_s_after_connect` | D35; `last_tool_call_at` null; ends at the connect + 1 800 000 ms (c39) |
| c07 | `races.rs` | `revoke_while_a_proof_runs_is_acknowledged_first_and_the_permit_is_discarded` | 5.1, 5.6: the permit is discarded and the re-proof blocks |
| c08 | `races.rs` | `pause_while_queued_refuses_the_handoff` | a pause before the handoff: no dispatch, no consumed authorization, the fresh proof sees the pause. The `queued` setting has no public entry (5.1 pumps after every input); its void reasons are unit tests (9.1) |
| c09 | `races.rs` | `revoke_before_a_retry_refuses_the_retry` | the retry's fresh proof sees the relied grant ended; Block ends `blocked` |
| c10 | `races.rs` | `a_revoke_after_handoff_leaves_the_attempt_visible` | 6.1 `revoke_grant` |
| c11 | `grants.rs` | `an_approval_binds_the_digest_and_the_order_names_one_action` | 6.1 `decide_request`, 5.5 |
| c11 | `grants.rs` | `a_session_grant_binds_the_current_live_session` | 5.5, D22: on an `until_revoked` card in Agent Drafts (D40), with `create_grant`'s message |
| c12 | `faults.rs` | `a_failed_authorize_or_dispatch_write_hands_off_nothing_and_halts` | triggers on `request.authorize`, `request.dispatch`, `agent.call`, `owner.revoke_grant`, `owner.decide_request` |
| c13 | `faults.rs` | `a_busy_store_answers_store_unavailable_and_halts` | 5.2, 7.2 |
| c14 | `faults.rs` | `a_halted_output_carries_no_job_and_a_committed_dispatch_restarts_as_outcome_unknown` | D7 |
| c14 | `faults.rs` | `a_halted_step_drops_the_job_of_an_earlier_commit_in_the_same_step` | D7, deterministically: a due retry commits and queues its proof, the owner write of the same step fails, no job leaves |
| c15 | `faults.rs` | `a_kill_after_dispatch_intent_restarts_as_outcome_unknown_with_the_same_provider_event_id` | 5.8, 3.5 `effects` |
| c16 | `owner_channel.rs` | `duplicate_commands_after_restart_get_the_same_bytes` | D23 |
| c16 | `owner_channel.rs` | `a_reused_command_id_is_command_reused` | 5.3, audited |
| c16 | `owner_channel.rs` | `a_stale_expected_revision_is_conflict` | 5.3 step 6 |
| c17 | `owner_channel.rs` | `subscribe_gaps_and_the_256_bound` | 5.4, D6 |
| c17 | `owner_channel.rs` | `after_a_restart_a_cursor_at_the_base_is_accepted` | 5.4 ring base |
| c18 | `proofs.rs` | `no_prover_ends_every_request_undecided_with_no_report` | D14 |
| c18 | `proofs.rs` | `a_synthetic_permit_is_never_accepted` | D13; its report is never shown as a proof |
| c18 | `proofs.rs` | `a_proof_past_35_s_is_undecided_and_a_late_result_is_ignored` | D16 watchdog |
| c18 | `proofs.rs` | `permit_without_a_provider_is_undecided` | D17; approved for one request, because without a provider every card proposes `one_request` (D40) |
| c18 | `proofs.rs` | `a_fresh_permit_with_no_authorizing_grant_is_undecided` | L7(d), D17 |
| c18 | `proofs.rs` | `a_result_naming_a_grant_outside_its_facts_is_undecided_and_never_halts` | D17: recorded, relied list unchanged, `undecided`, no halt, a restart repeats nothing |
| c18 | `proofs.rs` | `a_report_bound_to_another_job_neither_authorizes_nor_halts` | D39: request, purpose or action digest of another job; nothing recorded under either request |
| c19 | `proofs.rs` | `a_blocked_request_keeps_rule_and_proof_after_restart` | DEF-7 store half |
| c19b | `proofs.rs` | `a_request_blocked_by_its_fresh_proof_keeps_rule_and_proof_after_restart` | DEF-7 for an action denied when authorizing |
| c20 | `limits.rs` | `busy_limits_create_no_request` | 5.9: the four limits |
| c20 | `limits.rs` | `busy_refusals_are_audited_once_per_agent_per_minute` | D24 |
| c20 | `limits.rs` | `the_open_card_limit_is_checked_only_at_creation` | 5.9, R18 |
| — | `limits.rs` | `the_owner_records_are_bounded_so_a_snapshot_fits_in_one_frame` | D38: the budget for sets, profiles and approvals; refusals store nothing; deny still works. Its until-revoked approval is on an Agent Drafts card, so the budget is reached before the ceiling of D40 |
| — | `limits.rs` | `an_answer_over_the_frame_bound_is_refused_and_the_broker_runs_on` | D38: `internal` with id and method, no halt |
| c21 | `grants.rs` | `grants_and_calendars_are_namespaced_by_account` | 3.5, 11.3 W2: every connected account and every selected calendar, each named with its account; a disconnect ends that account's grants only. Flexible is activated first, so its creates in plain calendars propose `until_revoked` (D40) |
| c22 | `sessions.rs` | `an_unknown_agent_gets_no_session_and_no_request` | 5.5, section 4 access audit |
| c23 | `grants.rs` | `widening_or_deleting_a_recipient_set_ends_the_grants_that_name_it` | 5.6, D19 |
| c24 | `load.rs` | `one_writer_under_load_every_record_verifies` | PLAN 5 R09 and the DEF-1 sequences: 500 agent calls interleaved with owner commands through one in-process writer (a second writer is ruled out by s06, p02) |
| c25 | `faults.rs` | `an_unavailable_store_answers_hello_and_refuses_everything_else` | D8, 3.4: owner methods and the agent entry |
| c26 | `dispatch.rs` | `the_retry_budget_ends_in_retry_budget_exhausted` | D16: waits of 2, 4, 8 s; the fourth Transient ends `terminal_failure`; a hint past 120 s ends it at once. Amendment (2026-12-09, step P6, fourth pull request; approved by the owner with the merge of its pull request). Both endings' explanation is "The calendar failed for a passing reason too often; the retry budget is spent.", which names no provider (phase 2 design, ruling R6-102) |
| c27 | `faults.rs` | `a_reopen_after_in_use_runs_recovery` | D9, D30, 5.8: the dead run's grant and authorization end before the frame is answered |
| c27b | `faults.rs` (Unix) | `a_reopen_after_a_passing_io_failure_opens_the_store` | D9 `Io`: unavailable with the `Io` message, reopened after 5 s |
| c28 | `proofs.rs` | `an_allowed_request_rests_on_the_classification_grants` | D36 |
| c28 | `proofs.rs` | `an_approved_request_rests_on_the_approval_grant` | D36 |
| c28 | `proofs.rs` | `the_authorization_names_the_first_authorizing_grant_and_the_store_keeps_the_list` | L7(c) |
| c28 | `proofs.rs` | `each_accepted_fresh_proof_replaces_the_relied_list` | D36 |
| c28 | `proofs.rs` | `a_discarded_fresh_result_leaves_the_relied_list_unchanged` | D36, 11.3 W1 |
| c28 | `proofs.rs` | `a_relied_grant_that_ended_is_offered_to_the_proof_as_ended` | 5.7, 10.3 |
| c29 | `dispatch.rs` | `a_backward_clock_step_neither_halts_nor_lowers_time` | D34, 5.1 (the authorization half is a unit test, 9.1) |
| c30 | `sessions.rs` | `repeated_calls_and_status_polls_write_no_ledger_row` | D25 |
| c30 | `sessions.rs` | `activity_never_raises_the_agent_revision` | 5.4, D35 |
| c30 | `sessions.rs` | `a_connect_that_replaces_a_live_session_raises_the_agent_revision_once` | 5.4, 5.5 |
| c31 | `proofs.rs` | `the_reproof_counter_is_per_purpose_and_survives_a_retry` | D16 |
| c32 | `src/ports.rs` (unit) | `prover_status_has_no_cause_unless_unavailable` | 10.3: only `Unavailable` names a problem |
| c32 | `src/service/core.rs` (unit) | `health_follows_the_status` | 10.3: `Core::health()` follows the status; no prover reads `not_configured` |
| c32 | `src/service/core.rs` (unit) | `a_change_of_cause_alone_sends_one_notice` | 10.3: the filter drops only a repeat of the whole status |
| c33 | `src/service/pipeline.rs` (unit) | `accepted_states_each_cause` | 5.7: every undecided outcome of `accepted()` names its cause, in the order of 5.7 |
| c33 | `src/service/pipeline.rs` (unit) | `each_prover_cause_has_its_stored_cause` | 5.7: `stored_cause` |
| c33 | `src/service/tests.rs` (unit) | `a_discarded_classification_is_proved_again_until_its_counter_is_spent` | 5.7, D16: a spent classification counter stores `reproofs_spent` |
| c33 | `proofs.rs` | `each_stated_no_report_cause_reads_its_value` | 5.7: each cause a result with no report states, and `not_stated` |
| c33 | `proofs.rs` | `a_synthetic_result_with_no_report_stores_no_prover` | 5.7, 5.10: a synthetic result with no report stores `no_prover` whatever cause it states (`prover_not_running`, or none) |
| c33 | `proofs.rs` | `an_undecided_verdict_reads_its_stated_cause` | 5.7: an Undecided verdict's stated cause, and `check_not_decided` without one |
| c33 | `proofs.rs` | `an_approval_with_no_scope_stores_its_cause_and_reads_null` | 5.7: a null-mapped cause end to end (`no_scope`) |
| c34 | `src/service/tests.rs` (unit) | `advance_refuses_undecide` | 5.7: `advance` and `move_request_with` refuse; `undecide` moves |
| c34 | `fitness.rs` | `only_undecide_moves_a_request_to_undecided` | 5.7: no production file outside the reducer and `undecide` names `Event::Undecide` or passes a cause |
| c34 | `fitness.rs` | `the_source_scan_reads_past_a_test_module_declaration` | 5.7: the scan above reads past an out-of-line test module declaration (all of `owner/mod.rs` and `service/mod.rs`) and stops at an inline one |
| c34 | `common/mod.rs` | `Harness::verify` (every test that calls it) | 5.7: every move to `undecided` in the ledger has a known cause and the request's correlation |
| c35 | `src/owner/views.rs` (unit) | `each_cause_reads_its_contract_value` | 5.7: `reason_of`, one row per cause |
| c35 | `src/owner/tests.rs` (unit) | `details_carry_a_reason_only_when_undecided` | 5.7, CR 7: null in every other state; full and redacted details carry the reason |
| c35 | `proofs.rs` | `the_state_check_in_read_details_matters` | 5.7: a forged cause on a request that is not `undecided` reads null |
| c35 | `proofs.rs` | `an_old_move_without_a_cause_reads_null` | 5.7: a move as earlier builds wrote it, and an unknown text, read null |
| c36 | `proofs.rs` | `a_restart_keeps_the_cause_and_restates_starting` | 5.7, 5.8: a stored cause survives a restart; a job proved again while Isabelle starts reads `prover_unavailable`; health reads `starting` |
| c37 | `src/service/durations.rs` (unit) | the eight tests of 9.1 | D40: the whole table (every tool, Careful, Flexible and profiles that set every row to allow, ask and block, on Agent Drafts, plain, read-only and missing calendars); a duplicated entry reads as the theory reads it; a missing calendar, a run that cannot carry out a change and a request that is the origin of a lasting grant propose `one_request`; never `session`; `longer` over all nine pairs |
| c37 | `durations.rs` | `careful_create_in_agent_drafts_proposes_until_revoked` | D40: `until_revoked`, a session bound to the current live session and `one_request` are all accepted |
| c37 | `durations.rs` | `flexible_create_in_an_existing_calendar_proposes_until_revoked` | D40: the profile in force decides; under Careful the same create proposes `one_request` |
| c37 | `durations.rs` | `a_custom_profile_in_force_sets_the_ceiling` | D40 through the real `open_card`: `create_in_existing_calendar` allow gives `until_revoked` on a plain calendar; `create_in_agent_drafts` ask gives `one_request` on Agent Drafts |
| c37 | `durations.rs` | `a_run_that_cannot_carry_out_a_change_proposes_one_request` | D40 (3): an Agent Drafts create proposes `one_request` with the synthetic classifier and with Isabelle but no provider |
| c37 | `durations.rs` | `reads_and_availability_propose_one_request` | D40: the under-proposal of reads under Careful and Flexible; `until_revoked` refused |
| c37 | `durations.rs` | `updates_invitations_responses_and_deletes_propose_one_request` | D40: on Agent Drafts and plain calendars, under Careful, Flexible and a custom profile that allows every row it can |
| c37 | `durations.rs` | `a_reask_after_a_lasting_approval_proposes_one_request` | D40 (4): asked again after an `until_revoked` approval, the new card proposes `one_request` although the row still allows; it can be decided and the request goes on |
| c37 | `durations.rs` | `a_request_with_a_lasting_grant_never_proposes_until_revoked_again` | D40 (4), three cards: the guard is the stored lasting grant, not the latest approval; a `one_request` approval alone adds no guard |
| c37 | `durations.rs` | `a_reask_after_a_session_approval_proposes_one_request` | D40 (4): a session approval is a lasting one; asked again after it, the card proposes `one_request` and refuses `until_revoked` and `session` |
| c37 | `durations.rs` | `a_reask_after_the_lasting_grant_is_revoked_proposes_one_request` | D40 (4): an ended lasting grant still counts; asked again after it was revoked, the card proposes `one_request` |
| c37 | `durations.rs` | `a_create_on_a_calendar_without_write_access_proposes_one_request` | D40 (2), through the real `facts::selected_calendars`: under Flexible a create on a `reader` and on a `free_busy_reader` calendar proposes `one_request`, the proof's facts call the calendar not writable and `until_revoked` is refused; the `owner` calendar of the same account proposes `until_revoked` |
| c38 | `durations.rs` | `careful_create_in_an_existing_calendar_proposes_one_request_and_refuses_longer` | D22, D40 (pull requests 24 and 28): `until_revoked` and `session` refused at `/params/duration/kind` with the fixture's message, `retryable` false; no notice, no job, no grant, the same revision; then `one_request` is approved |
| c38 | `durations.rs` | `the_ceiling_comes_before_the_session_check` | D22: with the agent disconnected, a session on a `one_request` card is refused at `/params/duration/kind`; on an `until_revoked` card at `/params/duration` with `create_grant`'s message, while `one_request` and `until_revoked` are accepted |
| c38 | `durations.rs` | `selected_is_checked_before_the_ceiling` | D22: `/params/selected` first |
| c38 | `durations.rs` | `deny_is_not_checked` | D22: a denial carries no duration |
| c38 | `durations.rs` | `a_stored_one_request_card_refuses_longer_after_a_widening` | D20, D40: the stored card is compared, never computed again |
| c38 | `durations.rs` | `a_stale_until_revoked_ceiling_is_accepted_and_asked_again` | D20: the stale ceiling ends asked again; the new card proposes `one_request` and can be decided, the details carry no approval, the lasting grant stays live, and the request goes on to a dispatch |
| c38 | `durations.rs` | `a_stale_until_revoked_ceiling_can_end_blocked` | D20: the stale ceiling ends blocked (the row now blocks) and the lasting grant stays live |
| c38 | `durations.rs` | `a_stale_until_revoked_ceiling_ends_blocked_when_the_agent_is_paused` | D20: a pause leaves the ceiling alone; the `until_revoked` approval is accepted, the fresh proof blocks on `agent_not_paused` (a Permit is `undecided`, `agent_paused`), the lasting grant stays live and, after a resume, serves the agent's next create in that calendar |
| c38 | `durations.rs` | `a_stored_until_revoked_card_decided_in_a_run_that_cannot_change_ends_undecided` | D20: the card keeps its `until_revoked` proposal across a restart into a run without a provider or without the Isabelle kind; the approval is accepted, the fresh Permit ends `undecided` (`no_provider`, `no_prover`) and the lasting grant stays live |
| c38 | `durations.rs` | `a_refused_duration_replays` | D23: the same command id and params get the same bytes and write nothing; another duration under the id is `command_reused` |
| c39 | `durations.rs` | `details_carry_the_approval_outside_pending_approval` | 6.1: after an approval and after a denial the details carry it |
| c39 | `durations.rs` | `an_expired_reask_shows_no_approval_and_keeps_the_lasting_grant` | 6.1: after the re-asked card expires the approval is null and the lasting grant is listed |
| c39 | `durations.rs` | `a_stale_reask_shows_the_stored_approval` | 6.1: a request that went stale while asked again shows the stored, earlier approval |
| c39 | `durations.rs` | `a_session_decision_follows_the_idle_limit_to_the_millisecond` | 5.5: at the limit - 1 ms a session decision is accepted with the job's session fact and the grant not ended; at the limit a session decision is refused at `/params/duration`, the earlier session grant ends `session_idle_timeout`, a one-request job carries no session fact and a call on the old connection is `not_permitted` |
| c39 | unit (9.1) | `activity.rs`, `grants.rs` and `service/tests.rs` tests marked c39 | 5.5: live at the limit - 1 ms, idle and invalid at the limit, the deadline at the limit |
| c40 | `migrated.rs` | `a_repeated_pause_agent_on_a_migrated_store_is_answered_from_its_stored_answer` | 5.3 step 3 and its amendment (phase 2 design A.8.2, there called s18): the first start on `store-v1-20eb2d8.sql` migrates it with no halt and adds only `schema.migrated` and `broker.started`; a `pause_agent` with the stored command id and digest is answered from the stored version 2 answer with the members schema version 3 added (`enrollment` `approved`, six null) and writes nothing |
| c40 | `migrated.rs` (macOS) | `a_repeated_pause_agent_on_the_migrated_encrypted_store_is_answered_from_its_stored_answer` | the same on the SQLCipher file `store-v1-20eb2d8.macos.db` |
| — | `fitness.rs` | `forbidden_dependencies_are_absent` | the table of section 2 |
| — | `fitness.rs` | `the_manifest_scan_reads_every_dependency_form` | the scan itself |

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). The c18
test `no_prover_ends_every_request_undecided_with_no_report` is now `proofs.rs`
`a_request_left_open_by_an_earlier_run_ends_undecided_at_a_start_with_no_prover` (D14: a request left open by an earlier
run ends `undecided` at a start with no prover), the refusal of a new call is `ready.rs`
`a_call_is_refused_prover_unavailable_while_not_ready_and_nothing_is_written` (the phase 2 design's p01), and the c33
test `an_approval_with_no_scope_stores_its_cause_and_reads_null` is now in `src/service/tests.rs` (unit), on a list row
stored before a list's scope named no calendar (rulings R5-110 and R5-128).

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The
read half of c04 is `crates/fabric-broker-core/tests/reads.rs`
`a_one_request_grant_ends_consumed_with_its_request_and_serves_no_other`: a read's one-request grant stays live when the
read ends `reconciled` with a held result, is offered to no other read or change, and ends `consumed` at every other
terminal move of the read (D18 as amended, ruling R5-158). The c33 test `accepted_states_each_cause` no longer has a row
for `read_tool`: a read without a provider states `no_provider`, and a paused read without a provider states
`agent_paused` (5.7, ruling R5-151).

Amendment (2026-12-08, step P7a, store migration 3; approved by the owner with the merge of its pull request). c40's
first start no longer adds only `schema.migrated` and `broker.started`. Past the fixture's head it writes one
`schema.migrated` row per migration after the first, each from n to n + 1, then `broker.started`: with migration 3
that is two migration rows. The test reads the version and the list from the storage crate (`SCHEMA_VERSION`,
`MIGRATIONS`), as `tests/applied.rs` does for its first start on the frozen stores. Q19 of `tests/q10.rs` builds its
newer store from `MIGRATIONS` and one entry at `SCHEMA_VERSION + 1`, as p03 does (phase 2 design A.8.2 and A.8.4,
ruling R7-2).

### 9.4 Process and shell tests

`apps/fabric-broker/tests/process.rs`: every start removes each inherited variable whose name starts
`FABRIC_BROKER_` (`FABRIC_BROKER_UNDER_TEST` among them), then passes `FABRIC_BROKER_DATA_DIR` = its own new
directory and `FABRIC_BROKER_KEY_SOURCE=test`. After a kill it waits up to 2 s for `broker.lock`.
- Kept from CD-W02: `malformed_frames`, `a_line_of_exactly_the_bound_is_read_as_a_frame`,
  `an_oversized_line_is_answered_once_and_skipped`, `wrong_protocol`, `schema_refusals_carry_the_id_and_method`,
  `hello_with_another_schema_version_is_refused`, `subscribe_with_a_cursor_ahead_needs_a_snapshot`,
  `an_argument_is_a_usage_error`, `end_of_input_stops_the_broker_and_stdout_holds_only_frames`,
  `end_of_input_before_anything_exits_zero`, `a_write_error_ends_the_broker`.
- Changed: `hello_reports_the_limits_of_the_contract` (name, build), `the_first_run_snapshot` (`store: ready`, cursor
  0), `connect_google_is_not_available_until_cd_w05`, and with the synthetic agent after subscribing:
  `an_approval_of_a_synthetic_request_creates_a_grant_and_ends_undecided` (its card proposes `one_request`, D40),
  `refused_decisions_and_a_denial` (also `until_revoked` and `session` refused at `/params/duration/kind` with the
  fixture's message while the request stays pending, D22).
- The synthetic classifier cannot carry out a change, so every synthetic card proposes `one_request` (D40) and no
  process test with the synthetic agent can approve for a session or until revoked. p04, p06 and p07 assert the
  proposal and the refusal of a longer duration instead; what they asserted of lasting grants is covered by the
  in-process core tests with an Isabelle prover and a provider: made and used, c37 and c05; ended at a restart, c01
  and c27; kept across a restart, c03; at quit, c02; at an idle end, c06 and c39. A card keeping an `until_revoked`
  proposal across a restart is c38.
- New:

| Id | Test | Proves |
|---|---|---|
| p01 | `configuration_errors_exit_78_before_any_frame` | each refused setting exits 78 with one stderr line, before any frame; never a macOS broker with `keychain` |
| p02 | `a_second_broker_on_the_same_directory_answers_store_unavailable` | the lock keeps a second broker out; it answers `hello` |
| p03 | `a_newer_schema_store_is_refused_but_hello_answers` | the store is left alone; stdout holds frames only |
| p04 | `state_survives_sigkill_and_restart` | a pending request and its card survive; sequences continue; a session and until revoked are refused in both runs and one request is approved (D40; the lasting grants are c01, c03 and c27; an `until_revoked` proposal kept across a restart is c38). The store-survival check of the packaged run (L1) |
| p05 | `a_duplicate_command_after_restart_gets_the_same_bytes` | the command table is durable |
| p06 | `end_of_input_ends_sessions_and_exits_within_the_bound` | quit in one commit within the stop bound; the session ends; a session duration is refused (D40; the `app_quit` grant end is c02) |
| p07 | `the_synthetic_agent_waits_for_subscribe_asks_and_an_approval_ends_undecided` | 5.10; the card proposes `one_request`, until revoked is refused, and the one-request grant ends `consumed` with its request, so no grant is left (D18, D40) |
| p08 | `stdout_and_stderr_carry_no_event_content` | PLAN 5 R13: no event content outside a full-detail read; no key on stderr |
| p09 | `lasting_grant.rs`: `a_lasting_grant_for_a_create_in_agent_drafts_maps_to_the_create_on_that_calendar`, `a_lasting_grant_for_a_create_in_a_plain_calendar_maps_to_the_create_on_that_calendar` | D40: the real core (`tests/support`, Isabelle kind and a provider) through proposal, card and an approval until revoked; the fresh-permit job mapped by the adapter's `context_of` gives the create tool alone, the request's calendar alone, no window, fields, recipients or notice choice, `relied` = the grant, the profile and the calendar's Agent Drafts mark, for both cells that propose `until_revoked` (Careful in Agent Drafts, Flexible in a plain calendar); a session approval maps to the job's session |
| p10 | `live.rs` (ignored, live): `the_proposed_duration_agrees_with_the_rule_theory` | D40 against the rule theory: for each cell of the table, the proposal of the real core, and Isabelle's outcome with only the real grant in the context, under `until_revoked` and the live session (compared with the worked cases of "What a lasting approval is worth" in `isabelle/Fabric_Broker_Examples/Broker_Examples.thy`) and under one request (the real one-request grant unchanged where the card proposes `one_request`; read from `exact` and `No_strangers` in `isabelle/Fabric_Broker/Fabric_Broker.thy`); it prints the table. A cell proposing `until_revoked` must be permitted on that grant |

`apps/fabric-broker/tests/relay_round_trip.rs`: `start_at` builds its environment without any `FABRIC_BROKER_*`
name, then the three variables (own directory, test key, synthetic). Tests: `echo_through_the_relay`,
`notices_are_pushed_over_time`, `approval_then_denial`, `a_duplicate_command_is_answered_once` (the synthetic agent
after subscribing; ids read from notices; sequences rise by one, no fixed list; a session is refused over the relay
at `/params/duration/kind` and the duplicate approval is for one request, D40),
`a_refused_frame_never_reaches_the_broker`, `the_death_of_the_broker_ends_the_session`,
`quit_stops_the_broker_without_a_kill`, `a_broker_in_a_directory_with_spaces`.

Relay unit tests: `allowlist_names_the_broker_variables`, `broker_variables_are_named_by_the_prefix`. Host tests: the
existing `Host::start` tests pass a per-test directory and the test key, and the real-broker round trip also restarts
with the same store; new: `a_refused_store_setting_is_a_configuration_error_and_nothing_starts`,
`a_debug_host_takes_the_test_key_only_with_a_scratch_directory`, `a_release_host_ignores_all_three`,
`every_broker_variable_the_host_sets_passes_the_relay_allowlist`, `the_broker_environment_drops_inherited_broker_variables`.
`verify-desktop.sh --packaged` (10.6) and `harness/serve.ts` use a scratch data directory and the test key.

---------------------------------------------------------------------------------------------------------------------

## 10. Interfaces

The public interfaces are documented in the code. `sh scripts/run.sh cargo doc --workspace --no-deps --locked` builds
the rustdoc of `fabric_storage`, `fabric_broker_core` and `fabric_broker`; this section says what each part is for.

### 10.1 Where the code is

Section 2 lists the modules. The three crates have one direction of dependency: the executable composes the core,
the core uses the store, the store uses only the contract crate. Nothing outside `fabric-storage` opens a
connection to the store, except the tests' second connection for fault injection (7.2).

### 10.2 `fabric-storage`

- Keys: `KeyProvider` (`kind`, `read`, `create`), `TestKey`, `KeychainKey` (macOS; `product()` with the names of
  D28, `with_names` for the ignored test), `StoreKey` (32 bytes in zeroed-on-drop memory; no Debug, no Display),
  `KeyError`, `KeyKind`, `TEST_KEY`.
- Opening: `Store::open(OpenOptions { data_dir, key, now_ms })` runs 3.4; `Store::open_with_migrations` takes
  another migration list (tests rehearse N -> N+1 and a failing migration 1). Errors: `OpenError::Config` (exit 78)
  and `OpenError::Unavailable(Unavailable)`, whose `store_reason()`, `retry_may_help()` and `message()` drive 3.4's
  table.
- Writing: `Store::write(OpMeta, |tx: &mut WriteTx| ...)` returns `Committed { value, ledger_seq, notices }` or
  `TxError::{Refused, Fault}`; inside, `WriteTx::apply(Mutation)`, `notify(Change)`, `audit(AuditEntry)`, `read()`,
  and since store version 2 `WriteTx::put_held_payload` and `WriteTx::put_evidence`, which write the two tables
  outside the ledger in the same transaction.
  `Store::write_audit` writes audit rows only. `OpMeta` carries the operation type, the actor, the idempotency key,
  causation, correlation and `now_ms` (section 4).
- Reading: `Store::read(|r: &ReadTx| ...)`, one consistent view: meta, counters, runs, profiles, preferences,
  recipient sets, accounts, agents, sessions, requests (by id, by call, open, due, counts), grants, proofs,
  authorizations, effects (`open_effects` with each effect's target event, `OpenEffect`), attempts, commands,
  `next_due_ms`.
- Checking: `Store::verify_chain`, `Store::verify_replay`. `Store::checkpoint` runs `wal_checkpoint(TRUNCATE)` and
  answers false when it was busy.
- Records: `rows` (`AgentRow`, `SessionRow`, `RequestRow`, `RequestRecord`, `Reproofs`, `ProofRecord`, `ProverKind`,
  `Fence`, `AuthorizationRecord`, `EffectRow`, `OpenEffect`, `AttemptRow`, `CommandRow`, `Meta`, `Counters`) and
  `mutation` (`Mutation`, `Counter`, `SessionEndReason`, `VoidReason`; serialized with tag `op`, payload version 1).
- Constants: `DATABASE_FILE`, `LOCK_FILE`, `BACKUP_DIR`, `PROVER_DIR`, `SCHEMA_VERSION`, `MIGRATIONS`,
  `MAX_EVIDENCE_BYTES`; `time`: `format_timestamp`, `MAX_TIMESTAMP_MS`; `ledger::operation_id`.
- Version 2: the new rows and readers are in section 0.5.2 of the phase 2 design, the new mutations in its A.4.3,
  and the store calls outside `apply` with the commit check in its A.4.4.

  Amendment (2026-12-08, step P7a, store migration 3; approved by the owner with the merge of its pull request).
  Version 3: `Mutation` has 43 variants. `ProviderAccountPut` and `ProviderCalendarPut` are new, each refused below
  store version 3. The new readers are `provider_account`, `provider_accounts`, `provider_account_by_subject`,
  `provider_calendars` and `provider_calendar`, and the new stored types in `rows` are `ProviderAccountRow`,
  `ProviderCalendarRow` and `RevocationState`. `tx::check_commit` runs two more checks at store version 3 or later,
  (f) for I22 and (g) for I23, on the account of every `AccountPut` and `ProviderAccountPut` of the write. The
  guards and the readers are in section A.5 of the phase 2 design, and the rulings in its I.20.

### 10.3 Ports (`crates/fabric-broker-core/src/ports.rs`)

- Prover: `Prover::{identity, prove}` runs on a worker thread. A `ProofJob` carries the job id, request id, purpose,
  `ProofAction::Agent(Action)`, the contract `action_digest` (`sha256:` + 64 hex; the W03 adapter strips the prefix),
  `TrustedFacts`, the `Fence`, the start and the deadline (start + 35 s). A `ProofDone` carries the job id, request
  id, purpose, an optional `ProofReport`, an optional `Ruling` (required for block and need_approval),
  `authorizing_grants` in the prover's order, `undecided_reason` and `check_theory_text`, kept only in the encrypted
  store, and `cause`: a `ProverCause` (`Starting`, `NotRunning`, `DeadlinePassed`, `CheckLimitReached`,
  `CheckNotDecided`, `ReportUnusable`, `JobRefused`) that says why the result decides nothing, required with no
  report and with an Undecided verdict and `None` otherwise; the core ignores it for a kind that is not Isabelle
  (5.7). A prover never errs: every failure of the prover itself is a `ProofDone` without a permit. `ProverIdentity {
  kind, health }` is fixed at start (D13); its `health` is a `ProverStatus { Starting, Ready,
  Unavailable(Option<ProverProblem>) }`, the contract's `prover` and, while unavailable, its `prover_problem`, and
  `Input::ProverHealth` carries the same type. With no prover attached the core's status is
  `Unavailable(Some(NotConfigured))`. `Core::health()` is the only place that builds the contract's `Health`, and the
  core sends a health notice for every change of the whole status, a change of the problem alone included (c32).

  Amendment (2026-12-07, step P5a, first half; approved by the owner with the merge of its pull request).
  Since step P5a the trait `Prover` also has `prove_system(&SystemProofJob) -> SystemProofDone`, the broker's own
  proof of a `SystemAction` (phase 2 design `docs/plans/calendar-desktop-phase2-design.md` 0.5.1 and B.11, rulings
  R5-9, R5-10 and R5-36). A `SystemProofJob` carries the job id (one counter numbers agent and system jobs), the
  action, its `system_action_digest`, the facts of B.11.2 (the actor `System`, no session, no grant and no event),
  the fence with no event revision, the request it serves, that request's state when the job started (`expects`),
  the start and the deadline (start + 35 s). A `SystemProofDone` carries the job id, an optional `proof_id`, the
  outcome, the action digest the check bound, the failing rule, `undecided_reason`, `check_theory_text` and `cause`,
  a `ProverCause` as on `ProofDone`: required with no report and with an undecided verdict, `None` otherwise. It has
  a report exactly when `proof_id` is `Some`; a result with no report has the outcome `Undecided` and no action
  digest, and nothing is recorded for it. The Isabelle adapter computes the digest itself and answers a job whose
  digest differs with no report. In this step the core starts system proofs on `Refresh` only.

  Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). The core now
  also starts system proofs on `Reconcile { calendar, event }`: each reconcile read runs under a system proof of its own
  (phase 2 design D.7.2, ruling R5-62).

  Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A
  `ProofJob` of a `fabric_request_result` request carries `ProofAction::Disclose(Action)` with the target's action, and
  the target's `action_digest`. Its facts name no event, and `result_held` says whether the target holds a result for
  the agent now (phase 2 design B.5.2, ruling R5-166). The Isabelle adapter maps it to the policy model's disclosure of
  that action (`apps/fabric-broker/src/prover/map.rs`).

- Provider: `Provider::dispatch(&DispatchOrder) -> AttemptDone` runs on a worker thread. A `DispatchOrder` carries the
  consumed `Authorization`, the action, account, calendar, attempt number, the provider event id reserved for a
  create, and the deadline (start + 30 s). `AttemptReport` is `Applied`, `Transient { retry_after_ms }`,
  `Rejected { code, explanation }` or `NoAnswer`. CD-W05 implements and extends it (reconcile, token revocation).

  Amendment (2026-12-06, step P4; approved by the owner with the merge of that step's pull request).
  Since step P4 of phase 2 the provider port is section D.2 of `docs/plans/calendar-desktop-phase2-design.md`: five
  orders (dispatch, observe, read, reconcile, list), each with an order id, a proof (`OrderProof`) and a deadline
  and, but for the list, a calendar target (`CalendarTarget`; a read order holds one for each calendar it reads).
  Each method takes the shell's monotonic bound `until: Instant`. `AttemptReport::Applied` also carries
  `confirmed`, `notification` and `returned`. A second trait, `AccountLink`, is defined beside it for the sign-in
  and the unlink. The text above describes the port before that step.

  Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). The trait
  `Provider` also has a method with a default body,
  `view(&mut self, target: &CalendarTarget, raw: &[u8]) -> Option<EventView>`: the owner's view of an event the provider
  returned, `None` by default (phase 2 design D.2, ruling R5-55). The shell calls it on the provider's worker right
  after the answer, for a dispatch answer `Applied` that is not confirmed and has a returned event, and for a reconcile
  answer `Found` that does not match the approval of a create. The practice provider implements it; the Google adapter
  keeps the default.

- Agent adapter: `AgentInput::{Connect, Call, Disconnect}` on a `ConnectionId`; answers come back as `AgentReply`.

  Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). The
  agent adapter's inputs are `AgentInput::{Line, Oversized, Refused, Disconnect}` on a `ConnectionId`, with `Connect`
  and `Call` in debug builds only; a handshake that ends `approved` lists its connection in `Output.bound` (phase 2
  design C.5, ruling R6-14). No binary produces `Line`, `Oversized` or `Refused`.

  Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). On
  unix the broker's listener (`apps/fabric-broker/src/listener.rs`) produces each connection's lines and oversized
  lines, and the shell feeds them as `Line` and `Oversized`, the listener's refusal counts as `Refused`, and one
  `Disconnect` for each connection the core was told of (phase 2 design C.9.5, rulings R6-63 and R6-64).

`TrustedFacts` holds broker records only, read in one transaction plus the core's activity (THEORY section 1; L6);
nothing from an agent or a model. Where each W03 `Context` field comes from (the Isabelle wiring maps field for
field):

| `Context` (L6) | `TrustedFacts` / `ProofJob` | Source |
|---|---|---|
| actor | `actor` | the request's agent; `System` only for later broker actions |
| paused | `paused` | `agents.paused` |
| now (UTC ms) | `now_ms` | the core clock (D34) |
| session id and last active | `session` | live session of this run; activity in memory |
| profile in force | `profile` | the active profile's rows |
| connected account ids | `connected` | every connected account (11.3 W2) |
| selected calendars (account, id, writable, Agent Drafts) | `calendars` | every selected calendar of those accounts (11.3 W2) |
| warning calendars | `warning_calendars` | `preferences` |
| grants (id, tools, duration incl. one-request digest and used, or session id, or until revoked; ended; calendars; window; fields; recipient rule; send_updates) | `grants` (`GrantFact { grant, used, ended }`) | the agent's live grants (a one-request grant only for its origin request) and every relied grant even when ended; `ended` = ended or failing the validity predicate (5.5) now; `used` from the origin request's state |
| recipient sets the grants name | `recipient_sets` | `recipient_set_versions` (current) |
| observation of the named event | `event` | CD-W05 (None now) |
| action digest (64 hex) | `ProofJob.action_digest` with `sha256:` stripped | the contract's `action_digest` |
| relied (list) | `relied` | `requests.relied_grant_ids` (empty for classification) |
| result_held | `result_held` | CD-W05/W06 (false now) |
| pending effects (account, calendar, event) | `pending_effects` | `ReadTx::open_effects`: effects whose request is `dispatching`, `outcome_unknown` or `reconciling`; the event is the reserved id for a create and the action's target (`EventRef.event_id`, or `OccurrenceRef.instance_id` for a response to one occurrence) for every other tool |
| pause and revocation epochs | `pause_epoch`, `revocation_epoch` | `counters` |

Amendment (2026-12-07, step P5a, first half; approved by the owner with the merge of its pull request). The row
`actor` is `System` in a system proof (10.3 above). The row `event` is now read from the store: `proof_job` builds it
from the facts of the request's latest `observations` row with purpose `observe` and outcome `found`, read once with
the fence's `event_revision`, and it is `None` only when the request has no such row (phase 2 design D.6.2, ruling
R5-7).

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request). A live
grant that names only the tool `fabric_calendar_list` and carries no recipient rule is now offered only to the proofs of
a `fabric_calendar_list` request; a relied grant is offered as before, and a list's own proofs are offered the agent's
grants as before (ruling R5-144). The lead measured that the seeded list permission, offered to every proof of a change,
made each check about 0.3 s slower (the practice script's seven checks: mean 1.23 to 1.27 s without it, 1.40 to 1.57 s
with it). That put the live test `checks_are_timed` over PLAN 5's mean of 1.5 s. No verdict changes: in the theory such
a grant is `exact` only for the list it was approved for (a one-request grant is offered only to its origin request,
and an approval's grant names its request's own tool), `scope_covers` is false for it on every action but
`List_calendars`, and it approves no
recipient, so `row_authorized`, `authorizes` and `approved_recipient` read the same with or without it, and offering
every relied grant keeps `Relied_grant_live`.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The row
`grants` now follows the phase 2 design's B.7.1 and B.5.2. A read's one-request grant is also offered to a
`fabric_request_result` request of the same agent that names the read, only while `result_source` says the read's result
is held for the agent now (ruling R5-186). The release of a change's outcome is offered the agent's live grants as any
other request is (ruling R5-172); its Permit must name none (5.7). `used` is B.7.2's (5.5). The reason above that a
one-request grant is offered only to its origin request is now worded so: a list's one-request grant is offered only to
that list, because a list holds no result and no release names a list (VC2; ruling R5-167). The row `result_held` is
read with every proof's facts: true for a release whose target holds a result for the agent now (`result_source`, phase
2 design B.5.3), and false for every other proof.

### 10.4 Broker API (`crates/fabric-broker-core/src/broker.rs`)

`Broker::start(opener, settings, attachments, now_ms)` runs `Core::open` and returns the broker with its first
`Output`, or the unavailable mode on `OpenError::Unavailable`; `StartError::Config` is exit 78 and
`StartError::Halt` exit 75. `Broker::handle(Input, now_ms) -> Output` takes one input (`OwnerLine`, `OwnerOversized`,
`Agent`, `ProofDone`, `Attempt`, `ProverHealth`, `Tick`); `next_due_ms` is the earliest of the store's due requests,
live sessions' idle deadlines, proof watchdogs and `busy` windows; `quit` is the end of stdin (5.8); `seed` (debug
builds) creates agents and accounts if absent; `store_ready` and `subscribed` report state. An `Output` holds owner
frames, agent replies, connections to close, jobs (`Job::Prove`, `Job::Dispatch`), stderr lines and the halt.
`Settings::cd_w04(build)` uses `Limits::CD_G0` and `RetryPolicy::PLAN`; `Attachments` names the prover and whether a
provider is attached. The constants are `BROKER_NAME`, `PROOF_WATCHDOG_MS` (35 000), `MAX_REPROOFS` (3),
`PROVIDER_CALL_MS` (30 000), `REOPEN_INTERVAL_MS` (5 000), `SESSION_IDLE_MS` (1 800 000), `BUSY_AUDIT_WINDOW_MS`
(60 000). `ids::new_id(prefix)` is prefix + `-` + 32 hex; `ids::provider_event_id()` is 26 base32hex digits from 128
bits.

Amendment (2026-12-06, step P4; approved by the owner with the merge of that step's pull request). Since step
P4 of phase 2, `Job` also has `Observe`, `Read`, `Reconcile` and `List`, and `Input` also has `Observed`,
`ReadDone`, `Reconciled` and `Listed` (`docs/plans/calendar-desktop-phase2-design.md` 0.5.4, its ruling R4-1). The
core makes no such job and ignores such an input, until the step that first sends one. `Attachments` now holds
`provider: Option<ProviderKind>` in place of `provider_present` (that design's 0.5.3).

Amendment (2026-12-07, step P5a, first half; approved by the owner with the merge of its pull request). `Job`
also has `ProveSystem` and `Input` also has `SystemProofDone` (phase 2 design 0.5.1, ruling R5-9). The core now makes
`Job::Observe` and handles `Input::Observed` (that design's D.6, ruling R5-22); it still makes no `Read`, `Reconcile`
or `List` job and ignores `ReadDone`, `Reconciled` and `Listed`. The constants also include
`ORDER_WATCHDOG_MARGIN_MS` (5 000), `MAX_BEFORE_VIEW_BYTES` (393 216), `MAX_DETAIL_VIEWS_BYTES` (458 752) and
`FRESH_CREATE_ABSENT_MS` (300 000) (rulings R5-18, R5-24, R5-48 and R5-27).

Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). The core now
makes `Job::Reconcile` and handles `Input::Reconciled` (phase 2 design D.7.2, ruling R5-62); it still makes no `Read` or
`List` job and ignores `ReadDone` and `Listed`. `Input::Attempt` and `Input::Reconciled` each carry a second member,
`Option<EventView>`: the provider's view of the event it returned (10.3, ruling R5-55). The constants also include
`RECONCILE_FIRST_READ_DELAY_MS` (10 000) and `RECONCILE_SECOND_READ_MS` (60 000) (rulings R5-59 and R5-66).
While the store is unavailable the broker keeps the latest prover status it is told (`Input::ProverHealth`) and opens
the core with it, so a core that opens later never starts from a stale status (phase 2 design D.7.2, ruling R5-93).

Amendment (2026-12-07, step P5b, first pull request; approved by the owner with the merge of its pull request).
`next_due_ms` also includes the earliest deadline of a held answer, on the core clock; each step of `handle` and `seed`
ends with the wake of the held answers and the cancels of BD4 (5.7; phase 2 design B.8.3, rulings R5-100 and R5-103).
`seed` also gives each seeded agent its list grant (5.10). The constants also include `AGENT_ANSWER_HOLD_MS` (20 000).

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request).
`Broker::close(self)` closes the store of a ready broker, after a quit or a halt alike: one WAL checkpoint when a purge
committed that no checkpoint followed, then the connection closes and the store's lock is released. A broker whose store
is unavailable closes nothing (ruling R5-160). `next_due_ms` also includes the earliest purge time of a held result
(ruling R5-162). The core now makes `Job::Read` and handles `Input::ReadDone` (phase 2 design B.3.3 and B.3.4); it still
makes no `List` job and ignores `Listed`. The constants also include `MAX_READ_RESULT_BYTES` (786 432),
`HELD_RESULT_LIFETIME_MS` (86 400 000) and `ZONE_SLACK_MS` (50 400 000, 14 hours).

Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request).
`Broker::start(opener, settings, attachments, texts, now_ms)` also takes `texts: ConfigurationTexts`, the function
`Box<dyn Fn(&Id, AgentClient) -> Option<ConfigurationText> + Send>` that gives an agent's configuration text. The
process shell makes it once at start, and the owner's `get_agent_configuration` calls it (phase 2 design C.10).
`next_due_ms` also includes the earliest deadline of a challenge and the end of the earliest `handshake_failed`
window, on the core clock (phase 2 design C.6.5, ruling R6-15). An `Output` also holds `bound`: the connections
whose handshake ended `approved` in that call, each now with a session. The constants also include `HANDSHAKE_MS`
(5 000), `MAX_HANDSHAKES` (8), `NONCE_BYTES` (32), `HANDSHAKE_AUDIT_WINDOW_MS` (60 000), `KEY_CHANGE_INTERVAL_MS`
(60 000), `MAX_KEY_CHANGES` (20), `SESSIONS_PER_AGENT_WINDOW` (6) and `SESSION_START_WINDOW_MS` (60 000).

Amendment (2026-12-08, step P7b, first pull request; approved by the owner with the merge of its pull request). In a
run with a Google provider attached, the core now makes a `List` job for a Google account (an account with a provider
account that is `connected`), under an accepted system proof, and handles `Input::Listed` (phase 2 design D.9.1 and
D.9.2, rulings R8-15 to R8-21). No binary attaches Google before the third pull request of step P7b, so no run makes
one yet. `next_due_ms` also includes the deadline of a list's system proof and the watchdog time of a list order. The
crate also exports `MAX_CALENDARS_PER_ACCOUNT` (250) and `ACCOUNT_RESERVE_BYTES` (98 304) (rulings R8-10 and R8-27).
No `Job` or `Input` variant is added (ruling R8-3).

Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request). `Job`
also has `Connect(ConnectOrder)`, `Supersede(FlowName)`, `Forget(Id)` and `Unlink(UnlinkOrder)`, and `Input` also has
`Connected(ConnectOutcome)`, `Superseded { flow, ended }` and `Unlinked { unlink_id, account_id, outcome }` (phase 2
design 0.5.4, rulings R8-44 and R8-51). `FlowName` and `UnlinkOrder` are new port types in `ports.rs`; `UnlinkOrder`
carries an id of the run that its answer echoes, and the core keeps with each unlink in flight whether it asked to
revoke, so only the answer of an unlink that asked records a revocation (ruling R8-63). The core makes these jobs only
in a run with a Google provider attached, and handles the three inputs only there; while the store is unavailable the
broker drops them (rulings R8-46 and R8-52). No binary attaches Google before the third pull request of step P7b; the
shell drops each link job with a fixed stderr line and makes no input (ruling R8-53). The core now reads the account
signal of each provider answer (phase 2 design DD15 and D.5, ruling R8-57). `next_due_ms` also includes the deadline
of each sign-in watchdog and the time of a wanted calendar list that is still ahead. The core's new constants are
`CONNECT_WATCHDOG_MS` (455 000) and `LIST_MIN_INTERVAL_MS` (60 000), both crate-private (rulings R8-22, R8-49 and
R8-59).

Amendment (2026-12-09, step P7b, third pull request; approved by the owner with the merge of its pull request). The
binary attaches Google from this pull request on, exactly when its three workers were started (phase 2 design E.1.2,
rulings R8-84 and R8-85), so a run with Google makes the link's jobs, and `List` jobs while its rule checker runs,
and the shell routes each to its worker. The shell drops a link job with a fixed stderr line only in a run without
Google, or when the link worker that would take it has ended during the run (ruling R8-85).

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request).
`Input` also has `AgentChannel(Result<(), AgentChannelProblem>)`: the state of the agent channel's listener as the
shell feeds it, `Ok` while it listens, or the problem that keeps it from listening. The core keeps it as unknown
until the first value since it opened, and `Core::health()` shows unknown as `not_listening` with a null
`agent_channel_problem`. A change commits one health notice and no ledger row; the same state again sends nothing.
While the store is unavailable the broker drops the input, and a reopened core starts from unknown. On Windows no
binary feeds it. The constants also include `MAX_HELD_PER_CONNECTION` (16), now public in `broker.rs` (phase 2
design C.9.1, rulings R6-57 and R6-62).

### 10.5 Service and owner channel (crate-private)

The service (`src/service/`) owns `Core` (store, settings, attachments, run id, clock, activity, in-flight jobs,
connections, `busy` windows) and every write of the pipeline, the agent entry, recovery and quit. Its helpers for the
owner channel are `requests::move_request`, `grants::{create_grant, end_grant, end_grants_naming_set,
end_grants_of_account, grant_is_valid}`, `epochs::raise`, `sessions::{end_session, agent_view, raise_agent,
start_session}`, `relied::set_relied` and `stale_pending_of_account`. A step's in-memory effects (jobs, session
changes) are collected in `AfterCommit` and applied only after commit. The owner channel (`src/owner/`) owns
`OwnerChannel` (the subscription, the ring and its base, the build label): `begin_run` after every `Core::open`,
`answer` for one line against a ready core, `answer_unavailable` in the unavailable mode, `publish` for the service's
notices, `fit_frames` for the frame bound (D38).

Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). `AfterCommit`
also lists the requests whose work in memory ends with the commit (a disconnect's moves, phase 2 design D.8.3 step 3,
ruling R5-69); after commit the core drops every order and system job in flight that serves one of them, with its
observe tries, re-proof counts and failed-read memory. For `select_calendars` the helpers also include
`grants::end_grants_naming_calendar` and `sessions::stale_pending_of_calendars`.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request).
`AfterCommit` also says whether the commit raised an epoch and whether it purged a held result. `Core::write` reads the
store's counters at the start and at the end of its write; after a commit that raised an epoch, `after_commit` stores
false into the `still_allowed` flag of every read order in flight before it hands out the commit's jobs (ruling R5-153).
After a commit that purged, once `after_commit` ran, `Core::write` calls `Store::checkpoint`: a busy checkpoint is no
fault, and any other fault halts as a fault of the write does (ruling R5-161). Every purge goes through
`purge::purge_held`.

### 10.6 Composition and shell

Broker `main.rs`: arguments -> 64; `config_from(std::env::vars_os())` -> 78; opener from `KeychainKey::product()` or
`TestKey`; attachments: in synthetic mode `prover = SyntheticClassifier.identity()`, otherwise none; no provider;
`Broker::start` (`StartError::Config` -> 78, `Halt` -> 75). One bounded `sync_channel` (`QUEUED_LINES` = 4) carries
stdin lines from the reader thread and worker results. Jobs go to workers over unbounded channels, so main never
blocks on a worker; a worker may block on the full result channel until main drains it, which cannot deadlock. A
prover worker exists only in synthetic mode; no provider worker. The loop waits on `min(broker.next_due_ms(),
synthetic.next_due_ms())`; after every broker call `synthetic.take_replies`; `Output.stderr` lines go to stderr;
frames are written one at a time; `Output.halt` -> write frames, one stderr line with the fault's Display, exit 75;
end of input -> `quit`, exit 0.

Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). After
the loop, on every path that reaches it, main stops the shell, so the Isabelle worker stops and its work directory goes,
and then calls `Broker::close`, so the store's lock covers that stop. A fault of the close writes one line to stderr and
leaves the exit code as it is (ruling R5-160).

Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request). The
opener is from the Keychain key under the product's names, under the debug names with `keychain-debug`, or
`TestKey`. `shell::opener` takes the key from `shell::store_key_names` alone: names give the Keychain key under those
names, built with `KeychainKey::with_names`, and no names give `TestKey` (phase 2 design, rulings R6-7 and R6-30).

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request). On
unix `Plan::of` gives the shell a listener plan in a debug and a release build (`shell::listener_plan`: the data
directory and, in a debug build with the test key, the bridge's key directory); on other systems it gives none. The
shell binds the listener at the first route that sees the store ready and feeds the result as `Input::AgentChannel`
at the next turn, and `bind_failed` once if the accept thread ends. It keeps one entry for each connection and maps
the listener's events to inputs through `Shell::input`. Main settles the start's output with `Shell::settle`, looks
at the end flag of the owner's input before each turn, and at the end calls `Shell::stop`, which ends the agent
channel before the Isabelle worker stops (5.8; phase 2 design C.9.5 and C.9.6, rulings R6-56, R6-57, R6-61, R6-63
and R6-80).

Host (`apps/fabric-desktop/src-tauri/src/host.rs`): `BrokerStore::from_environment(app_data_dir, vars)` returns the
root (the lock directory) and the store settings (`data_dir = root/broker`). Release builds: root = `app_data_dir`,
Keychain, no synthetic agent, the three names ignored. Debug builds: root = `FABRIC_DESKTOP_DATA_DIR` if set (it must
be absolute; alone it moves the store and keeps the Keychain); `FABRIC_BROKER_KEY_SOURCE=test` and
`FABRIC_BROKER_SYNTHETIC_AGENT=1` are honoured only with `FABRIC_DESKTOP_DATA_DIR` set, the synthetic agent only with
the test key, and unknown values are refused; a refusal is a configuration error and nothing is locked or started.
`Host::start(lock_directory, broker, store)` keeps the settings for `restart()` and builds the broker's environment
from the host's own without any `FABRIC_BROKER_*` name (compared without case on Windows), then the store's
variables. The trace's connected line gains ` key=<keychain|test>[ synthetic]`.

Amendment (2026-12-08, step P6, first pull request; approved by the owner with the merge of its pull request).
`FABRIC_DESKTOP_DATA_DIR` in a debug build: alone it moves the store and keeps the Keychain key source, sent as
`keychain-debug`, with the store's key under the service `ai.paracels.fabric.calendar.store.debug`; it must not be the
application's data directory or lie inside it. With `FABRIC_BROKER_KEY_SOURCE=keychain` the host sends `keychain-debug`
too, and with `test` it sends `test`. Without a scratch directory it sends `keychain`, and it refuses `test` as before.
The host refuses `FABRIC_BROKER_KEY_SOURCE=keychain-debug` in its own environment, with or without a scratch directory.
It checks a scratch directory with any key source. A path with a `..` component is refused. Both paths are resolved, a
path that does not exist through its nearest existing ancestor, and nothing is created; a path that cannot be resolved
is refused, and the text says so. The comparison is component by component on lower-cased text, as given against as
given, resolved against resolved, and across. A scratch directory with an existing ancestor that is the same file
(device and inode) as the application's data directory lies inside it too; when that directory does not exist, its
nearest existing ancestor and the rest of its path stand for it. When the application's data directory does not exist,
two spellings of its missing components that differ only in Unicode normalization are not seen as equal. The host also
refuses a scratch directory whose path, as given or as resolved, holds next to each other and in this order the
components `Library`, `Application Support` and the application's identifier, on lower-cased text: that is the
product's directory under any home (ruling R6-28). It checks the store's entry `broker` under the scratch directory
by the same rule, so a link there into the application's directory is refused (ruling R6-29). Each refusal
is a configuration error, and nothing is locked or started. A release host ignores these variables, as before. The
trace's key is `keychain`, `keychain-debug` or `test` (phase 2 design, LK9 and LK10, rulings R6-8 and R6-9).

Relay (`apps/fabric-desktop/relay/src/config.rs`): `ENVIRONMENT_ALLOWLIST` holds the three broker variables (and
`SystemRoot` on Windows), built from the shared constants of 3.3.

`scripts/verify-desktop.sh`: unsets the OpenSSL variables before any broker build (section 8). Sources mode on macOS
adds the release check and the release configuration tests of the broker. `--packaged`: step 1 runs the process
tests and the relay round trip against the bundled broker (p04 there proves the store survives a kill). Steps 2, 3
and 5 start the host with `FABRIC_DESKTOP_DATA_DIR="$WORK/data" FABRIC_BROKER_KEY_SOURCE=test
FABRIC_BROKER_SYNTHETIC_AGENT=1 FABRIC_DESKTOP_TRACE=1`, the same directory every time, so step 3 meets the first
launch's lock and no launch opens the real store. Step 2 waits up to 20 s for a line matching
` <- notice sequence=[0-9]+ change=request ` and checks that the trace's notice sequences rise by one each, from
whatever the first one is. There is no cursor check (L1).

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request).
Sources mode on macOS builds the debug broker and the debug bridge and stages both for the host's build, runs
`the_real_debug_bridge_enrolls_and_reaches_the_broker` by name with the debug bridge, lints the release broker,
compiles the release bridge and runs the bridge's release library tests. `--packaged` also checks that
`fabric-mcp-bridge` is in `Contents/MacOS` beside the broker, answers `--version` and names the copy's own path in
its configuration text; its step 1 also runs that test against the bundle's broker and the bundle's bridge (phase 2
design C.10, rulings R6-26, R6-68 and R6-71).

`scripts/build-desktop.sh` unsets the OpenSSL variables before the broker build; it still builds the broker in
debug, so the test key and the synthetic agent remain available in the packaged MVP (R5). `harness/serve.ts` makes
one temporary directory per harness run and passes the three variables. The banner in `ui/index.html` says the
broker keeps its state in an encrypted store, that no rule prover runs, and that synthetic requests appear only in a
test run with a scratch directory and the test key. `apps/fabric-desktop/README.md` describes the store and where it
lives, that restart keeps pending requests, the synthetic demo (the command of 1.4), D18, the Keychain identifiers,
and the SQLCipher BSD-3 and rusqlite MIT notices to ship in CD-W11.

Amendment (2026-12-09, step P6, third pull request; approved by the owner with the merge of its pull request).
`scripts/build-desktop.sh` also builds the bridge, by its package name and in debug, and stages it beside the broker;
`apps/fabric-desktop/src-tauri/tauri.conf.json` names `binaries/fabric-mcp-bridge` as a second external binary, so
the bundle holds `fabric-mcp-bridge` in `Contents/MacOS` beside the broker. The script checks that the three
executables are arm64 only and that the bridge answers `--version`. CI's desktop job and the owner's packaged check
show the bundle (phase 2 design C.10, rulings R6-26, R6-53 and R6-70).

---------------------------------------------------------------------------------------------------------------------

## 11. Risks and owner questions

### 11.1 Risks

- R1 Keychain from a child with an empty environment (no `HOME`) is unverified; M3 checks. Fallback: allowlist
  `HOME` for the broker and keep process tests passing an explicit data dir.
- R2 Ad-hoc-signed rebuilds create a new code identity, so the Keychain prompts once per rebuild (accepted, L3, Q3;
  M2 records it). Denial -> `keychain_refused`, never plaintext.
- R3 Linux/Windows compile of the target split and MSVC `-U` unverified (section 8).
- R4 Keyed backup (`sqlcipher_export`) was untested by SPIKE; s08 now proves it on macOS.
- R5 The packaged MVP is a debug build and contains the test-key and synthetic seams, inert without their variables;
  the synthetic agent also needs the test key and a scratch directory. The release broker is compiled and its
  configuration tested in release by `verify-desktop.sh`, but not run; CD-W11 must build release and check the
  shipped broker refuses `FABRIC_BROKER_KEY_SOURCE=test` and `FABRIC_BROKER_SYNTHETIC_AGENT`.
- R6 Halt-on-write-failure turns a full disk into a stopped broker (deliberate, D7).
- R7 Start-up time grows with history (full chain verification, `cipher_integrity_check`); a verified-head checkpoint
  can come later.
- R8 Global epochs cause extra re-proofs once Isabelle runs (bounded by `MAX_REPROOFS` per purpose).
- R9 Synchronous stdout: a host that stops reading stalls the broker, including agent traffic after CD-W06.
- R10 W03 fit: `TrustedFacts` follows L6 and L7, not W03's code. The gate writes each check theory as a plaintext
  `.thy` file holding calendar data into its work directory (THEORY 4 item 6); the wiring sets it to
  `<data_dir>/prover` and must delete each file after its check, or R13 breaks. W03's `used` flag must mean "the
  permitted change was applied" (5.5).

  Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). For a
  read's one-request grant `used` means that its result was released, and for a list's that the list completed (5.5;
  phase 2 design B.7.2).

- R11 Merge conflict with CD-W03 in root `Cargo.toml` and `Cargo.lock`.
- R12 `-shm` is not encrypted (SPIKE 2: no row content observed).
- R13 Ledger payloads hold calendar content inside the encrypted file; audit deletion (CD-Q11h) needs a compaction
  design later.
- R14 The chain does not detect a whole-file rollback to an older copy.
- R15 Clock (D34): a backward wall-clock step counts as zero elapsed time, so lifetimes running across it end later in
  wall time by up to the step; a forward step ends them early (fail-closed).
- R16 A crash loses the count of each agent's open `busy` audit window (at most 60 s per agent).
- R17 `last_tool_call_at` is null after a restart until the agent's first call (D35; CCR-16). A session's
  `last_active_at` starts at its start, so a session with no call idles 30 min after its connect.
- R18 A re-ask (`proving_fresh_permit -> pending_approval`) may make a sixth open card for an agent (5.9).
- R19 A one-request grant whose request is `applied` or `outcome_unknown` stays live through W04 (no reconciliation
  until CD-W05) and shows in the snapshot as live (D18; desktop README).

  Amendment (2026-12-07, step P5a, second half; approved by the owner with the merge of its pull request). An applied
  request is now settled to `reconciled` in its attempt's commit, so a one-request grant of a confirmed change ends
  `consumed` there. A request in `outcome_unknown` is read back until it is `reconciled` or `absence_confirmed` or waits
  for the owner in `needs_owner_resolution`; its one-request grant stays live until the request is terminal, so also
  while it waits for the owner (phase 2 design B.14 and D.7, ruling R5-60). At the first start on a store written before
  this change, recovery settles every `applied` request with no event recorded and ends its live one-request grants
  `consumed` (5.8).

  Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). A
  read's one-request grant also stays live after the read ends `reconciled` with its result held, until the result is
  released or purged, at most 24 hours, and shows in the snapshot as live meanwhile (D18 as amended, ruling R5-158).

- R20 A status poll is activity, so a polling agent keeps its session (and session grants) alive indefinitely.
- R21 A Permit with an empty `authorizing_grants` ends `undecided`; the grant-less release of a change's outcome and
  the broker's own reads (D33) need a separate path in a later package.

  Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request). The
  release of a change's outcome is built: its fresh Permit must name no authorizing grant, and it is released with no
  authorization record (D17, D33; phase 2 design B.6.1, ruling R5-168).

- R22 Replay is not version-aware: it applies this build's `apply` code to every earlier ledger row. A migration that
  changes a table `apply` writes needs version-aware replay first; until then migrations may only add (3.6). This
  must be settled before CD-W05's migration 2. Settled for migrations 2 and 3 by the rule set of 3.6 (2026-11-17);
  version-aware replay stays a prerequisite for the first migration that cannot keep it.
- R23 `session.last_active_at` and `agent.last_tool_call_at` change without a notice, outside the cursor (D35,
  CCR-17); a page sees them only in its next snapshot.
- R24 The owner-state budget (D38) covers recipient sets, profiles and live grants only. Accounts (CD-W05) and
  agents are not budgeted, and the open requests are assumed to fit; at extreme sizes `get_snapshot` answers
  `internal`: the broker runs on, but the page cannot load.

  Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request). The
  budget counts every agent at its widest form (D38 as amended, ruling R6-19). Accounts are not budgeted, and the
  open requests are assumed to fit.

  Amendment (2026-12-09, step P7b, second pull request; approved by the owner with the merge of its pull request). The
  budget counts each account that has a provider account at `ACCOUNT_RESERVE_BYTES`, and a `connect_google` that
  would pass it is refused (D38 as amended; phase 2 design D.11, rulings R8-9 and R8-56). The practice account, which
  has none, is not budgeted, and the open requests are assumed to fit.
- R25 The Keychain framework's own copy of the key is freed but not wiped (no `unsafe`).
- R26 A Keychain store opened with the test key reports `WrongKey`, not `KeyKindMismatch` (3.2).
- R27 A real `SQLITE_IOERR`, `FULL` or `NOMEM` from this SQLCipher build was not produced in a test; the `Io` mapping
  is tested with an unreadable file and by code. On Linux and Windows the probe's `CANTOPEN`, not the plaintext
  check, is the path that fires, and it is not run there yet.

### 11.2 Questions only the owner can answer

They stay open for the owner; the code runs on the default after each (L3).

- Q1 RD-14: accept the single-device envelope of section 4 (actor field covered by a SHA-256 chain, not signed; no
  space, key epoch, HLC or signature until multi-device work)? Default: implemented as written; ADR-115 (Proposed)
  asks it.
- Q2 Keychain item: service `ai.paracels.fabric.calendar.store`, account `database-key-v1`? Default: these names.
- Q3 Developer builds: accept one Keychain prompt per ad-hoc rebuild, or sign debug builds with a stable identity
  (would add an optional `FABRIC_DEV_SIGN_IDENTITY` to `build-desktop.sh`)? Default: accept the prompt.
- Q4 Keep the debug-only synthetic agent (labelled, never permits, never dispatches) opt-in, or on by default in debug
  builds? Default: opt-in, and only with the test key and an explicit scratch data directory.
- Q5 Expansion baseline: previous version of the profile, Careful for a new one? Default: yes.
- Q6 A recipient-set edit that adds members, or a delete, ends the grants naming the set; narrowing applies at once.
  Accept? Default: yes.
- Q7 Activating a stricter profile ends no grant (every later proof applies it). Or end affected grants with
  `authority_reduced`? Default: ends none.
- Q8 May CD-W04 proceed without the missing owner commands (CCR-11), which RM 254 says need a decision "before CD-W04
  and CD-W08"? Default: proceed.
- Q9 Who wires `IsabelleProver` after CD-W03 merges? Default: a follow-up branch after CD-W03 merges, outside this
  package. (Packaging Isabelle is G1/Q09.)
- Q10 The store-half PLAN 14 row "poll a completed read after revocation" moves to CD-W05/W06 because W04 stores no
  results (D33). Accept for G2a? Default: accepted for this package; the owner's answer is needed before G2a is put
  to him.

  Amendment (2026-12-08, step P5b, second pull request; approved by the owner with the merge of its pull request).
  Question 10 is now answered by tests: `crates/fabric-broker-core/tests/q10.rs` and Q4 in CORE `service/tests.rs` show
  that a completed read discloses nothing after a revocation, a pause, a disconnect or 24 hours (phase 2 design B.16.1,
  rulings R5-176 and R5-187). The case of a removed agent is built with `remove_agent` in step P6 (ruling R5-147).

  Amendment (2026-12-08, step P6, second pull request; approved by the owner with the merge of its pull request).
  The case of a removed agent is built: Q18 in `crates/fabric-broker-core/tests/q10.rs` (ruling R6-23).

Q1 was answered on 2026-11-16: the owner accepted ADR-115 by merging pull request 23. On 2026-11-17 he kept the
defaults of Q2 to Q7 and Q10 (PLAN 15.2 NOV17-STORE). Q10's default still asks for his answer before G2a is put to
him. On the same day he gave the go for the contract session to draft contract schema version 3 (PLAN 15.2
NOV17-SCHEMA3), which would cover choosing calendars and naming Agent Drafts, approving and removing an agent, and
resolving an unknown outcome. His approval of the schema is the merge of its pull request. Q8 is answered for those
commands only; the other commands of CCR-11 stay open.

### 11.3 Readings of the W03 interface

They do not wait on the owner; the code runs on the reading written here.

- W1 `Context.relied` for a fresh proof is the `authorizing_grants` of the request's previous accepted check, or the
  grant a just-made approval created. A result not accepted, for any reason (a report bound to another job, a changed
  fence, an authorizing grant invalid at acceptance, an id outside the job's facts, a late or unknown job), leaves the
  stored list unchanged (5.7, D36). If W03 means the previous check whatever its fate, `ReliedGrantSet` also goes into
  the commit that records a discarded result.
- W2 Decided: `Context`'s connected accounts hold every connected account and its calendars every selected calendar
  of those accounts, as L6 words it; they are not filtered to the accounts the action names. Per-account namespacing
  (3.5) holds because every calendar is named with its account. The filter would live in `service/facts.rs` alone if
  the theory ever wants it.

---------------------------------------------------------------------------------------------------------------------

## Appendix A. Inputs outside the repository

The code cites two working inputs that are not in the repository. What it relies on from them is here.

### A.1 SPIKE: the SQLCipher storage spike (2026-11-16)

- Option (c), chosen: `rusqlite =0.43.0` with `bundled-sqlcipher` only as the macOS target dependency (SQLCipher
  4.20.0 community, SQLite 3.54.1, Apple CommonCrypto, no OpenSSL), and the same rusqlite with `bundled` elsewhere,
  so schema, migrations and crash tests run on all three runners while encryption and key handling are macOS code.
- 1, build: links `Security`, `CoreFoundation` and a static `sqlcipher`; no OpenSSL. `OPENSSL_*` variables would
  switch the crypto provider.
- 2, encryption at rest: with a raw 256-bit key SQLCipher encrypts the main file and the WAL; temporary databases
  and sorter spill files are plaintext when temp storage goes to files, so `SQLITE_TEMP_STORE=3` at compile time and
  `temp_store = MEMORY`; `-shm` is not encrypted but held no row content; a wrong key is `SQLITE_NOTADB`. One fsync'd
  commit with `fullfsync = ON` costs about 5 ms.
- 3, crash: uncommitted writes are absent after `abort` and SIGKILL; committed writes survive both.
- 5, other platforms: plain bundled SQLite compiles the same schema; Linux and Windows were not built.
- Not tested by the spike: keyed backup (`sqlcipher_export`), now s08; `locking_mode = EXCLUSIVE` (D29).

### A.2 THEORY: the W03 theory interface as read for this package

- Section 1, the trusted context: the theory's context holds only facts the broker derived from its own records,
  nothing an agent or a model said; times are UTC ms; digests are bare 64 hex. Its fields are the left column of the
  10.3 table.
- Section 4 item 4: a proof id is a hash of the check theory text, and check theory names restart per gate
  instance, so a proof id is not unique by construction; it is never a primary key (`proof_reports_id` is not
  unique; `get_proof` takes the newest row).
- Section 4 item 6: the gate writes each check theory as a plaintext `.thy` file into its work directory (R10).
- Section 4 item 9: no digest is defined for the broker's own actions (CCR-14).
- Note B: the theory defines `session_idle_timeout_ms = 30 * 60 * 1000` and the gate does not read it back, so the
  broker's constant is kept equal by hand (5.5).
