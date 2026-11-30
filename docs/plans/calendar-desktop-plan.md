# Fabric Calendar Desktop — Standalone Implementation Plan

Prepared: 2026-11-15. Status: planning deliverable; application implementation was not authorized in the planning task. G0 decisions were recorded on 2026-11-15 (section 15.1); G0 authorizes all work packages up to G5 under the conditions stated there. Owner/product decider: Areg Melik-Adamyan. Intended readers: independent software agents, implementers, reviewers, and release engineers.

Repository: https://github.com/aregm/fabric. Audited upstream baseline: `4fb3330` (main). Integration baseline including preserved local architecture: `54dd653`. Clone the repository and check out the delivered plan branch, `codex/calendar-desktop-plan`, then record its exact commit in the implementation evidence. When this plan was prepared, a local checkout existed at `/Users/intel/Documents/ChatGPT/fabric`; implementations on other machines must derive their own checkout path. Since G0 (2026-11-15) the plan branch is merged unchanged into `main`, and implementation starts from the `main` commit that records the G0 decisions.

This document contains the requirements, source interpretation, architecture (chosen at G0), interfaces, work sequence, verification gates, and agent handoff instructions. Implementation must not depend on access to the originating conversation or private Google Doc. The portable export is `fabric-calendar-desktop-plan-2026-11-15.zip`, containing `IMPLEMENTATION_PLAN.md`, `BUILD_AUDIT.md`, `README.md`, `manifest.json`, `SHA256SUMS`, and `reference-mockups/`. The manifest identifies the exact plan commit, source revision and image-to-screen mapping; SHA256SUMS covers every other packet file. Visual references stay in that local packet; the normative behaviors are restated here so the repository plan is usable on its own.

## 1. Outcome and confirmed scope

Build a minimal macOS desktop application that lets a person control what AI agents may read and change in Google Calendar. It is a permission broker, with an approval interface and an action history. Calendar intelligence may propose actions; an independent trusted Rust broker proves and enforces authority.

Confirmed product decisions:

| ID | Decision |
|---|---|
| C01 | Deliver a plan now. Do not implement the application as part of this planning task. |
| C02 | Calendar is the first vertical. Email is planned for later. |
| C03 | Use real personal Google/Gmail accounts and real agents. Synthetic fixtures remain necessary for tests and early development. |
| C04 | The first release must pass integration with Claude Desktop over MCP, Claude Code over MCP, Codex desktop, and Ollama running through an agent runtime inside Fabric. All four client paths are release gates. |
| C05 | Every agent/provider action requires a live Isabelle proof. An offline-validated Rust evaluator is not an acceptable substitution. |
| C06 | Include time-protection and scheduling-buffer warnings in the first release. Warnings inform; they do not block actions. |
| C07 | Support editing existing selected calendars and sending invitations. A dedicated draft calendar alone is insufficient. |
| C08 | Include Google Cloud project, Calendar API, and Desktop OAuth client setup; none has been created for this app. |
| C09 | Plan distribution to other Macs, including signing, notarization, installation, and recipient-machine validation. |
| C10 | Minimize TypeScript. Compare approaches and recommend a desktop architecture. macOS is the target; preserve existing Rust work. |
| C11 | Distribute to Apple Silicon Macs only. The OS baseline may be selected in this plan. |
| C12 | Support multiple personal Google accounts connected simultaneously. |
| C13 | Support owned calendars and writable calendars shared by another person. |

Selected OS target: macOS 15.0 and newer on arm64. This is a target chosen under C11, not a claim of tested compatibility. Use APIs available at that baseline, and require minimum-version plus current-version native/prover release tests. Current build evidence covers only macOS 27.0.1. Reopen the target if a required third-party component cannot support macOS 15; do not silently raise it.

An action is an agent-requested read, disclosure, or provider mutation. Broker-initiated provider refresh, reconciliation, and setup mutations also need explicitly modeled, proven system authority. UI rendering, broker health reads, and editing an unsaved local form do not grant provider authority.

The first release excludes Gmail operations, peer-to-peer Rendezvous, mobile changes, multi-device sync, a general knowledge vault, autonomous rule learning, person/fact-level disclosure classification, undoing sent invitations, recurring-event mutations other than a reply to one occurrence of a recurring invitation, travel-route lookup, and a Mac App Store submission. Unsupported provider event types must be rejected explicitly; version 1 mutates only the default event type. G0 froze this list on 2026-11-15 (CD-Q05e), as amended by CD-Q05b; it is not an assertion that the source document forbids these items. G0 also brought deletion of Fabric-created events (always Ask) and Google People import into version 1 (section 15.1).

## 2. Source analysis and precedence

### 2.1 Sources inspected

The primary source is [Design Document: Sandbox for AI Agents](https://docs.google.com/document/d/1DLTm50iUQu31IqUnLb8uFolhnve4c04fGEiqbeuZzjU/edit). Its linked tab is `t.ct0v2cvfgagq`, **Rudimentary Mockups**, and the link points to `h.s3b5gr9a1vqe`, **Nice to have: smart warnings**. The source was read on 2026-11-15, revision `AHj4eMQqrKvw70IlS3r0ikNVF-7-Iz2CMXF_IVJZlSwMw0BbYe-tJFj0tAeitPhYVFlqnPPg32fHMU7fS6wTTFnXGbnEW1tqMxvx4csbm0g`.

All nine tabs' text was inspected: Design Document, AI Agent Use Cases, Data Standards, People, Disclosure Tracking, Context Modeling, Resources, Rudimentary Mockups, and Scratchpad. All 13 embedded images in Rudimentary Mockups were visually inspected. Other tabs contain background research, unresolved questions, and future ideas; they are not all first-release requirements. Scratchpad explicitly describes generated mockups as reference starting points.

Repository sources: `docs/PRD.md`, `docs/architecture.md`, `docs/calendar.md`, `docs/system-design.md`, `docs/agent-sandbox.md`, `docs/isabelle-calendar-demo.md`, `docs/requirements-trace.md`, and the implemented Rust modules listed in section 3.

### 2.2 What the source means for the product

The three goals are prevention of damaging actions, revocation of authority, and visibility of consequences. The source distinguishes agent policy (should it act), authority (may it act), and data validity (are the inputs trustworthy). The broker must not become a second autonomous scheduling agent.

The UI patterns are profiles plus fine-grained modes, incremental broker grants, visible duration, approval cards that narrow scope, contact groups, and action history. The source's party legend is blue for the agent, amber for the broker/Sandbox, and green for external services. Color supplements text and icons; it never carries authority by itself.

The calendar images are more specific than the early prose. Careful confines automatic event changes to an Agent Drafts calendar and asks before actions involving other people. Flexible offers more event permissions and selected-contact invitation rules. Both ask for invitation responses and block calendar deletion and sharing/ACL changes. The advanced-preferences image says the preferences apply across all agents and profiles, and explicitly says warnings never block calendar actions.

### 2.3 Conflicts that must remain visible

| Conflict | Resolution for this plan |
|---|---|
| `agent-sandbox.md` D11 proposes a web dashboard and excludes a native app | The new request calls for a desktop app; G0 chose a Tauri desktop application (CD-Q01a). The older proposal is historical input since 2026-11-15 (RD-5). |
| Sandbox D2 proposes Rust runtime evaluation; demo requires Isabelle | C05 controls: retain live proofs, including proof failure and timeout states. |
| Earlier system design assumes opaque Busy events in a pilot calendar | C07 requires a separate explicit provider-invitation mode and existing-calendar edits. Do not claim the private Rendezvous disclosure contract for Google invitations. |
| Broad Flexible mockup can look like automatic deletion of any event; baseline limits destructive automatic actions | The matrix below keeps destructive actions at Ask/Block (event deletion only for Fabric-created events, Ask in every profile) and defaults existing-event changes to Ask in both built-in profiles. G0 froze the defaults on 2026-11-15. |
| Older mockups may imply indefinitely approved contacts | A contact group is a selector, not a grant. Every authorization has an explicit duration and is separately revocable. |
| Prose calls smart warnings a nice-to-have | C06 makes time and fixed-buffer warnings required. Map-derived travel estimates remain deferred. |
| Source uses Flexible/Careful, Relaxed/Vigilant, Muse/Instinct/Sandbox | Use Careful/Flexible in the UI (frozen at G0, G0-NAMES). Use registered agent names rather than fictional agent brands. The product name is Fabric Calendar (G0, Q07). |

Precedence: confirmed decisions C01–C13; explicit safety invariants and accepted requirements; this plan's accepted G0 decisions; source illustrations; historical proposals. Recommendations remain recommendations until accepted. Never resolve a conflict by silently broadening a permission.

## 3. Actual starting point and reuse

The current workspace builds; it already includes a Rust calendar simulator, a separate Isabelle-gated multi-process demo, policy/token/wire crates, and an Expo iOS chat prototype. It has no macOS desktop application, Google Calendar adapter, OAuth broker, or MCP server. The iOS prototype is outside the Cargo workspace and is not the desktop foundation.

| Existing artifact | Reuse | Missing work or limit |
|---|---|---|
| `crates/fabric-core/src/calendar.rs` | Checked half-open UTC intervals | No complete recurrence/time-zone normalization |
| `crates/fabric-policy` and `isabelle/Fabric_Policy` | Trusted-context separation, proof transport, HOL rendering, explanations, corpus | Actions/context are negotiation-specific; profiles, grants and Google CRUD need new formal definitions |
| `crates/fabric-token` | CBOR, COSE signatures, exact argument binding, proof of possession, macOS Keychain pattern | No grant revocation lookup; replay cache is in memory; current proof field means an actual Isabelle proof ID |
| `apps/fabric-demo/src/host` | Separation of untrusted proposals and trusted owner authority | Demo state and launcher assumptions do not implement a general broker |
| `apps/fabric-demo/src/agent/planner.rs` | Typed planner boundary and Ollama example | Not a complete desktop assistant or MCP integration |
| `apps/fabric-demo/src/calendar/store.rs` | Encryption/key-management example | Whole-file CBOR fixture store, not durable grants/sync/effect storage |
| `apps/fabric-demo/src/dashboard.rs` and `demo/dashboard` | Behavior examples and request flow | Replace rendering with the desktop UI contract |
| `apps/fabric-demo/src/audit.rs` | Record vocabulary only | Logging can be disabled and I/O errors are swallowed. The new broker must fail closed when pre-call audit persistence fails. |
| `apps/paracels` | Prior examples of idempotent outbox behavior | Separate mobile prototype; the desktop does not depend on it |

Do not claim expiry equals revocation, signature verification equals policy approval, an in-memory nonce cache equals crash-safe idempotency, or an encrypted fixture file equals a canonical database.

Observed local environment when this plan was prepared: `sphynx`, arm64, macOS 27.0.1, Xcode 27.1, Swift 6.4, project Rust/Cargo 1.97.1. Claude Code 2.1.318, Codex CLI 0.169.0-alpha.11.1, and Ollama client 0.40.8 are present. Ollama did not report a running server; no model availability was established. Isabelle was not installed in the checkout where this plan was prepared; on 2026-11-15 DEMO-G3 ran Isabelle on this Mac in another checkout. Client versions are observations, not required release versions.

The integrated Rust check passed: formatting, check, Clippy, tests, docs; 93 passed, 0 failed, 11 ignored. Ignored live tests were not validated. See the companion build audit for commands and limits. A successful Cargo build does not establish working Google, desktop, or live-proof integration.

## 4. Architecture recommendation and alternatives

### 4.1 Derivation

Purpose: let the owner control real calendar access by multiple agents. Operand: typed action proposals and owner grants. Required attributes: comprehensible consent, enforceable revocation, reproducible proof, durable history, recoverable provider effects. Functions: propose, inspect, prove, approve, dispatch, reconcile, explain. Governing concept: an owner-controlled permission broker with a thin presentation layer.

### 4.2 Compare concrete forms

| Option | TypeScript added | Benefits | Cost and reason for choice |
|---|---:|---|---|
| SwiftUI application + Rust broker via IPC | Zero | Native macOS forms, accessibility and menus; keeps Rust policy/provider authority | Two language toolchains and a versioned IPC contract. This plan's original recommendation; not taken at G0 (CD-Q01a). |
| Tauri + static HTML/CSS + small vanilla TypeScript | Small | Familiar mockup layout; Rust backend; existing dashboard behavior examples | Webview and JS bridge, frontend build and capability configuration. Chosen at G0 on 2026-11-15 (CD-Q01a). |
| Rust egui application | Zero | One implementation language and direct Rust reuse | Must separately demonstrate accessibility and form fidelity. Suitable for diagnostics; not selected for this permission-oriented desktop UI. |
| Existing browser dashboard | Existing JavaScript | Least initial implementation | Does not satisfy the requested desktop application. |

Decision (G0, CD-Q01a): a Tauri application. The owner interface is static HTML and CSS with a small vanilla TypeScript layer in the system webview, with no component framework; Rust application services run in a separate broker process. The TypeScript added is small, not zero; C10 (minimize TypeScript) is honoured by choosing static HTML and vanilla TypeScript without a framework. Preserve the existing TypeScript mobile prototype. Use IPC rather than Rust FFI; the workspace currently forbids unsafe Rust, and IPC avoids introducing an ABI or unsafe-code exception. The plan's original recommendation (SwiftUI controls, Swift view state and Codable transport types, no new JavaScript/TypeScript) is recorded and was not taken; neither form uses FFI.

### 4.3 Process and authority boundaries

```mermaid
flowchart LR
    UI["Owner interface (webview)"] -->|"Allowlisted commands"| H["Tauri host (Rust)"]
    H -->|"Private owner pipe, fabric-desktop/1"| B["Rust broker"]
    CD["Claude Desktop / Claude Code"] -->|"MCP stdio"| M["Rust MCP bridge"]
    CX["Codex desktop"] -->|"MCP stdio"| M
    M -->|"Agent-only local channel"| B
    O["Ollama agent runtime"] -->|"Typed proposals"| B
    B --> P["Live Isabelle policy gate"]
    B --> D["Encrypted store and effect ledger"]
    B --> G["Google adapter"]
    G --> API["Google Calendar API"]
```

The Tauri host (Rust) launches one bundled broker as a child using private inherited stdin/stdout pipes and relays the versioned `fabric-desktop/1` JSON contract. The webview reaches only the Tauri host, through a minimal allowlisted command set. The host and the webview hold no Google credentials and no database, and make no policy decision. No GUI command goes through the agent tool surface. The broker owns one encrypted database and single-writer application service. Owner pipe lifetime defines the UI connection, not the entire scope of every grant. Launch children with an explicit environment allowlist; never inherit Google credentials, owner-channel handles or unrelated host secrets into an agent/bridge.

External clients launch a small Rust MCP bridge through stdio. The bridge joins an already running broker over a local Unix-domain socket in a private per-user runtime directory. Enrollment starts with the bridge generating a private key in its dedicated Keychain namespace and a public enrollment ID/key. The owner approves that public identity on the private owner channel; the broker binds the agent record and allowed tool scope to that key. Configuration contains only the public enrollment ID and executable location. The bridge proves key possession on connection; no bearer secret is printed, embedded in MCP configuration, or supplied in arguments. Define code-signing/Keychain access behavior for the distributed bridge in G1. It never receives an owner capability. The socket is mode 0600 in a mode 0700 directory, with peer and capability checks. Same-user hostile software is a stated residual threat; a socket mode is not an OS sandbox.

An embedded agent runtime in Rust calls local Ollama and sends typed proposals through the same agent application interface. It may be a bundled child mode of the broker executable to avoid a second binary/toolchain. It never receives Google credentials or permission to call owner methods.

Quit the app: stop accepting new proposals, end session grants, shut down workers with bounded drain, and preserve ambiguous effects for reconciliation. A crashed broker requires an owner-controlled restart; MCP bridges cannot restart it into an implicit owner session. Concurrent app launches attach to the single existing instance or show an explicit conflict.

### 4.4 Module ownership

| Module | Authoritative responsibility | Forbidden dependencies |
|---|---|---|
| Desktop UI | presentation, navigation, local form editing, accessible approval display | Direct Google/Keychain/DB access; policy decisions |
| Tauri host | launches the broker child over private pipes, relays the `fabric-desktop/1` contract, exposes a minimal allowlisted command set to the webview | Google credentials, database, policy decisions |
| Application service | request transitions, grants, profiles, identity, revocation, pause, ordering | Model-selected authority |
| Formal policy | actual permission decision over trusted immutable context; signed/tokened evidence from real proof | Network API calls, model outputs treated as facts |
| Google adapter | OAuth, endpoint validation, scopes, provider translation, revision conditions | Grant minting or UI consent |
| Effect coordinator | durable dispatch, retry/reconciliation, replay prevention | Reinterpreting approved arguments |
| Encrypted repository | migrations, durable state, pre-call audit and atomic local transitions | Scheduling intelligence |
| Warning engine | deterministic time-protection and buffer notices | Granting/blocking actions; external maps |
| Agent adapters | MCP/tools or Ollama proposals, stable request correlation | Owner approval methods, provider secrets |

## 5. Requirements and acceptance obligations

| ID | Requirement | Evidence required |
|---|---|---|
| R01 | Desktop app installs and launches on another supported arm64 Mac | Clean-machine signed/notarized bundle launch and recorded OS version |
| R02 | One Calendar permission surface works identically for all four client paths | Live integration matrix for Claude Desktop, Claude Code, Codex desktop, embedded Ollama |
| R03 | Connect personal Google accounts through app-owned OAuth | Consent denial, partial grant, refresh, revocation, reconnect, selected account/calendar tests |
| R03a | Connect multiple accounts simultaneously, including writable shared calendars | Account/calendar identity isolation, account-specific scopes, ACL downgrade, and explicit destination tests |
| R04 | Read bounded events/availability from selected calendars | Disallowed calendar/range/field requests never reach provider or leave broker |
| R05 | Create and edit events in selected existing calendars; send invitations | Exact owner preview, successful test-account mutation and recipient notification |
| R06 | Live Isabelle proof gates each agent/provider action | Real proof ID/theory hash/context digest logged; unavailable/timeout/undecided fails closed |
| R07 | Profiles, per-action modes, scope narrowing and durations are effective | Conformance tests from displayed settings to policy context to provider request |
| R08 | Pause and revoke take effect before any subsequently dispatched call | Revoke during proof, queued dispatch, pagination, retry, and restart tests |
| R09 | Review shows requests, denials, proof, approval, provider outcome, and recovery | One correlated durable lifecycle per logical request, with attempts underneath |
| R10 | Time-protection and buffer warnings are global and advisory | Same inputs produce identical warnings across profiles/agents; warnings alone never deny |
| R11 | UI is understandable and accessible | Keyboard-only paths, VoiceOver labels, contrast, resize/dark-mode checks |
| R12 | Restarts and uncertain Google responses do not create blind duplicates | Fault injection before/after each durable transition and provider acceptance |
| R13 | Secrets and sensitive calendar content are protected locally | Encrypted DB/WAL/temp-file test, Keychain access, redacted logs and exports |
| R14 | Users know when approved data goes to a cloud agent | Per-agent destination notice; Ollama local endpoint shown and remote endpoints explicit |

Quality targets frozen at G0 (2026-11-15): owner actions acknowledged within 100 ms, excluding proof and network. Within 500 ms a "received, checking" state is visible; the verdict follows when the proofs finish, and a denial keeps its failing rule on screen (DEF-7). Proof timeout 30 seconds per Isabelle check, counted from the check's start; W03 re-measures and reopens this if a mean check exceeds 1.5 s. At most 100 open requests in total and 25 per agent; 15 requests per minute and 5 open approval cards per agent; past a limit, a retryable busy answer; these limits are re-set after W03 measures the theory. Provider timeout 30 seconds per Google call; at most three transient retries with backoff; the 120 s retry budget wins; a fresh proof per retry; no blind resend of a notification. These are limits, not measured performance promises. Revoke acknowledgement must commit locally before success is displayed; it must not wait behind a long-running proof.

## 6. GUI specification derived from the mockups

### S01 — Setup and account connection

Show the three parties and explain the broker's role in plain language. Offer Careful and Flexible, with an explicit description and detailed-settings link. Careful is preselected (frozen at G0). Selecting a profile does not connect Google or create a grant. Explain that Google may grant broader API access than Fabric allows each agent.

Connect Google opens the system browser. Show verified account identity, provider permission result, selected calendars, and read/write scope. Provide Add account and separate connection/revocation controls for each connected personal account. Distinguish owner calendars from writable shared calendars. Every request and approval names its account and calendar explicitly; an ambiguous task asks the owner to choose, never silently uses `primary`. Connecting an account and authorizing an agent are separate steps. Do not promise that every Google calendar is writable.

### S02 — Agent permissions

Use the source's three destinations: Agent permissions, Contacts, Review agent actions. A left-hand profile list contains built-ins and named custom profiles; the main area displays Calendar action rows. Keep Email as a clearly labeled future area without interactive fake controls.

Calendar rows: view availability; view event details; create events; edit/reschedule events; delete events; send/change invitations; respond to invitations; delete calendars; change sharing. Use consequence text below each row. A mode pill is an accessible control with Allow/Ask/Block plus its resource scope. Locked prohibitions explain why they cannot be changed.

Cancel discards the form; Save as custom persists a new version after a preview of authority expansion. Built-in profiles remain immutable templates. Profile switching does not silently erase custom overrides or retroactively expand grants. The broker computes the effective policy.

### S03 — Incremental request and exact approval

Display registered agent identity, original task as untrusted text, requested operation, Google account, calendar, affected event, original and proposed values, local time and time zone, attendees, notification side effects, warning notices, proposed duration, and why the current grant is insufficient. Use separate read and mutation approvals.

The owner can narrow calendars, date window, fields, recipients, and duration. Deny and Allow selected are distinct. New scope causes a new canonical request digest and proof; the UI cannot widen the request invisibly. A create or edit preview shows the exact provider payload in plain language, including who will be notified. Invitation approval always identifies the recipient list. A summary says precisely what was approved and for how long.

On stale/changed request, disable approval and require refreshed review. Double-click/retry reuses the command ID. The agent sees pending status and a request ID; it cannot approve its own request. Escape/cancel leaves the request pending or explicitly denied according to the selected control; never interpret dismissal as consent.

### S04 — Contacts and recipient sets

The source shows groups, members, optional domains, and per-group invitation behavior. Implement manually curated local groups and exact addresses, plus an explicit domain selector. G0 (CD-Q06) requires Google People import in version 1: an extra Google scope and its verification, a new adapter, and a later Google work package. Local groups and exact or domain recipient sets remain, and import adds a source for them (interpretation 2 in section 15.1). Group deletion affects the permission selector, not the Google contact itself.

For mixed groups, evaluate every recipient; one recipient needing approval makes the whole invitation request Ask. A group membership change does not retroactively broaden an existing exact-recipient approval. Show the expansion before approving a domain-wide rule. Domain matching uses normalized exact domain equality; no substring matches. Full address normalization must preserve local-part distinctions and not invent Gmail alias equivalence.

### S05 — Review, active grants, pause, and recovery

Show pending, allowed, denied, executing, applied, failed, and outcome-unknown requests. Drill down to explanation, policy version, proof reference, exact approval snapshot, provider event/revision, and attempts. Default history omits private event details; details are available only to the owner from encrypted local state.

Show active grants separately with purpose, scope, duration, expiry, and Revoke. Provide Pause for each agent plus Pause all. These controls are additions needed to meet the source's revocation goal. Clearly distinguish stopping future calls from undoing an already accepted Google operation. Resume does not revive revoked grants or session grants from an old process.

For outcome unknown, offer reconciliation status and an explicit manual resolution path. Never show Scheduled or Invitation sent solely because a local approval exists.

### S06 — Advanced calendar preferences: required smart warnings

Reproduce the source's functional groups: protect certain times, preserve uninterrupted time, and leave breathing room between events. Preferences apply across profiles and agents. Provide add/remove controls, weekday/time ranges, named time zone, minimum uninterrupted duration, applicable workdays, preferred part of day, buffer duration, enable/disable, Cancel, and Save preferences.

Deterministic warning definitions:

1. **Protected time:** warn if the proposed event interval overlaps an enabled protected local-time rule after zone/DST resolution.
2. **Uninterrupted time:** compare free intervals before/after the proposal within configured workday bounds; warn when the change removes the requested contiguous free duration. Explain the specific affected day. Preferences must supply the workday boundaries; do not invent them from event history.
3. **Buffer:** for adjacent relevant non-free events, warn if the gap before/after the proposal is smaller than the configured buffer. Exclude the event's previous version when evaluating a reschedule.

Evaluate against the latest available observations and show freshness. Let the owner explicitly select the calendars, potentially across connected accounts, that contribute to global warnings. Those background reads have proven owner/system authority separate from an agent read grant. If data or time-zone interpretation is incomplete, say Warning unavailable or Incomplete calendar data; do not report No conflicts. Deleting an event is evaluated against the resulting calendar state. No model performs time arithmetic. A warning is never an additional permission or a policy denial; show the warning even when a separately proven permission allows the operation.

Full warning explanations are owner-only by default. A warning can reveal a private adjacent event's existence or timing, especially across accounts. Returning any warning detail to an agent requires its own proven, field-limited disclosure authority; neither global preferences nor a mutation grant imply access to the underlying calendar context. Add negative tests for warning-based cross-calendar/cross-account leakage.

The source's travel-mode/extra-travel-time fields depend on a map provider and location disclosure. They remain visibly deferred in this plan because C06 requests time and buffer warnings, not travel routing.

### S07 — Agent connections and local task entry

For each external agent, show enrollment, installation instructions, connection status, last tool call, and pause/revoke. Show the Google credentials remain with Fabric. Provide copyable MCP configuration generated for the installed application location, never a developer checkout path.

For embedded Ollama, provide a small task composer, chosen local model, progress, bounded tool steps, result, and links to pending approvals. Do not build a general chat platform. Missing Ollama/model produces an actionable state. Do not download a model silently or substitute a cloud model. Render model and provider text as plain text.

### Shared UI states

Each screen must handle loading, empty, offline, locked database, Keychain refusal, prover unavailable, provider authentication required, conflicting settings revision, and broker disconnected. Forms preserve unsaved local state across a recoverable broker disconnect; approvals must be revalidated. Native notifications may open the app but cannot approve an action.

## 7. Policy matrix and duration semantics

G0 froze the following defaults on 2026-11-15 (section 15.1). They preserve safe defaults while allowing C07 through explicit approval. Google ACLs and API scopes are necessary but never sufficient authority.

| Operation | Careful | Flexible | Hard constraints |
|---|---|---|---|
| List selected calendars / availability | Allow within an explicit broker read grant | Same | Calendar allowlist, date bounds, field minimization |
| Read event details | Ask; the owner approves a grant limited to the requested fields and date window, and reads inside it run for the grant's duration | Allow only in an explicitly accepted read grant | No hidden description/attendee disclosure |
| Create owner-only event in Agent Drafts | Allow in grant | Allow in grant | Calendar ID plus local creation record |
| Create in selected existing calendar | Ask | Allow only with an explicit user-created scoped grant | Must be writable; attendee side effects checked separately |
| Edit Fabric-created event | Ask outside drafts | Allow in accepted scoped grant if no new recipients | Ownership tracked locally; revision precondition |
| Edit pre-existing event | Ask | Ask | C07 is satisfied through a real approval, not unrestricted edits |
| Send/change invitations | Ask | Ask by default; may Allow an explicitly approved recipient set/grant | New recipients, changed message/time/notification scope require valid authority |
| Respond to an invitation | Ask | Ask | Bind event revision and exact response; a reply to one occurrence of a recurring invitation also binds instance id and originalStartTime |
| Delete event | Ask; enabled only for events Fabric created | Same | Ask in every profile, custom included; `events.delete` with If-Match and bound `sendUpdates`; no assumption of Google trash/undo guarantees |
| Delete calendar or modify ACL/sharing | Block | Block | No agent tool or general API proxy exposes it |

Priority: paused/revoked/expired/unsupported → Block; explicit prohibition → Block; insufficient capability or required human approval → Ask; otherwise prove permission and Allow. A read profile alone never implies sending rights. A warning cannot convert Block to Allow or Allow to Block.

Custom profiles (G0): a named custom profile may set any row up to Allow, and so may go wider than Flexible, except the blocked rows. "Edit pre-existing event" and "Respond to an invitation" are Ask in both built-in profiles and are not locked; a custom profile may set them to Allow, and saving such a profile shows the expansion first. "Delete event" stays Ask in every profile, and "Delete calendar or modify ACL/sharing" stays Block in every profile. An invitation to an address outside every approved recipient set is held for the owner's approval in every profile (strangers always ask, G0-STRANGERS).

Work package W03 must state how the "Edit Fabric-created event" row combines with the "Send/change invitations" row, so that a change of time for existing attendees is caught, with negative cases.

Durations (G0: one request, one session, until revoked, for every grant kind):

- **This request only:** bind one immutable action digest and one logical effect/read result, consumed durably. A retry of the same request returns its existing lifecycle, not another grant.
- **This session:** bind to the registered agent session and current broker run; end on explicit disconnect/end-session, app quit, broker restart, or idle expiration after 30 minutes. UI connection hiccups do not create a new unlimited session.
- **Until revoked:** explicit persistent choice, `expires_at = null` with a visible duration label; revoked by owner, account disconnect, relevant authority reduction, or agent removal. Do not describe it as a finite expiry.

Separately from grant durations, an exact-action authorization lives 60 s, with a fresh proof per retry, and an unanswered approval card expires after 24 hours (G0).

For a broader grant, record purpose, resources, actions, data fields, temporal range, recipient rule, notification rules, issuer, session/account binding, creation approval, policy version, revision, and revocation epoch. Any expansion requires owner acceptance. A safer profile change or revocation can narrow existing authority immediately.

## 8. Live-proof and authorization contract

Write the broker's rules as a separate theory and session, `isabelle/Fabric_Broker`, with separate namespaced broker actions; leave the demo's `Fabric_Policy` untouched and preserve its negotiation protocol (G0). New action families cover calendar enumeration, availability read, event read/create/update, invitation mutation/response, cached-result disclosure, warning disclosure, system refresh/reconciliation reads, and any accepted deletion scope. Formal context includes broker-derived identity, grants, selected account/calendar, current profile, pause/revocation epochs, ownership evidence, exact recipients/fields, original event revision, time, purpose, and approval digest. Re-evaluate actual time and grant/approval expiry at the dispatch boundary; a proof produced before expiry is not authority to dispatch after expiry.

For every action, prove permission or a failing condition using the real Isabelle server. Model three distinct outcomes in the broker theory: Permit, NeedApproval, and Block, plus operational Undecided. A proved missing-consent condition may produce NeedApproval and an approval card; it is not permission to execute. Only a fresh live Permit after the immutable consent exists may queue or dispatch a provider call or disclose data. An incomplete proof is Undecided and fails closed. Record actual proof ID, Isabelle version, theory hash, exact context/action digest, rule verdicts, and timings. Model statements are proposals, never facts supplied to Isabelle.

Before dispatch, with per-account serialized authority transitions:

1. Persist the canonical request and audit intent.
2. Resolve latest identity, grant, policy, provider observation, and owner approval.
3. Check typed inputs and compute warnings independently.
4. Run live proof over that immutable context and exact action outside the authority/dispatch lock. NeedApproval goes to the owner and cannot execute; after consent, obtain a new context and proof.
5. Recheck pause/revocation/policy/approval/provider revisions after the proof. If relevant facts changed, discard proof and re-prove or return stale.
6. Commit a short-lived (60 s, section 7), exact-action authorization and durable effect reservation.
7. Immediately before provider dispatch, verify authorization, current epochs, and provider preconditions; record dispatch intent durably.
8. Call Google, persist outcome, and reconcile observed state.

Revocation is serialized with the dispatch boundary, not blocked by the proof mutex. The dispatch linearization point is the broker's authorized handoff to its transport worker: compare epochs, expiry, policy and proof binding and enqueue the exact call atomically with respect to revocation. A revoke success acknowledgement guarantees that no subsequent handoff can use the old authority. A previously handed-off call may still reach or finish at Google; display that limit accurately. Do not hold the authority lock through a proof or network request. Every later handoff, including retries and paginated reads, rechecks authority. A consumed effect identity cannot become a second effect just because a token expired.

Preserve existing token wire semantics. If adding general broker actions, introduce a versioned token/profile or an internal authorization type with real proof provenance. Existing `Claims.proof` is not a place for a simulated or runtime-evaluation hash. Signing and proof-of-possession are reusable primitives; minting APIs and verifier rules require deliberate extension.

## 9. IPC and tool contracts

### 9.1 Owner channel

Proposed protocol `fabric-desktop/1`: UTF-8 JSON messages delimited by newline. Each message carries `protocol`, `id`, `method`, and typed `params`; replies carry the same ID plus `result` or structured `error`. No raw logs on stdout. Bounded frames (proposed 1 MiB) and strict schema validation. Unknown major versions fail with an actionable compatibility error.

Owner methods:

| Method | Essential fields / behavior |
|---|---|
| `hello` | build/protocol negotiation, broker identity, schema version, capabilities |
| `get_snapshot` | accounts, agents, profiles, pending requests, grants, health and event cursor |
| `connect_google` | begin OAuth; progress/consent result, never tokens |
| `save_profile` / `save_preferences` / `save_group` | command ID, expected revision, typed changes; conflict instead of overwrite |
| `decide_request` | command ID, request ID/digest, expected revision, selected subset, duration, approve/deny |
| `pause_agent` / `revoke_grant` | command ID, expected revision; commit sequence on success |
| `get_request_details` / `get_proof` | owner-only detail retrieval with redaction controls |
| `subscribe` | ordered broker changes after cursor; gap returns snapshot-required |
| `disconnect_google` | stop future dispatch, revoke broker grants, offer explicit provider token revocation |

All mutations are idempotent by command ID plus body digest. Reusing an ID with different content is an error. Subscriptions carry a monotonic sequence; UI recovers with a fresh snapshot if history was compacted. Proposed bounded subscriber queue: 256 notices, then disconnect/resnapshot rather than memory growth. Broker errors include code, user explanation, retryability, request/correlation ID, and recovery action.

Illustrative approval message (values are synthetic, not credentials):

```json
{
  "protocol": "fabric-desktop/1",
  "id": "command-42",
  "method": "decide_request",
  "params": {
    "request_id": "request-17",
    "request_digest": "sha256-of-canonical-action-and-scope",
    "expected_revision": 3,
    "decision": "approve",
    "duration": { "kind": "one_request" }
  }
}
```

Finalize real JSON Schemas, canonical hashing rules, timestamps, identifiers, and golden fixtures in W01 before parallel implementation. TypeScript and Rust serde types must pass the same fixtures; no policy is duplicated in TypeScript or in the Tauri host.

### 9.2 Agent channel

MCP tools expose only bounded actions: `fabric_calendar_list`, `fabric_calendar_availability`, `fabric_calendar_read`, `fabric_calendar_propose_create`, `fabric_calendar_propose_update`, `fabric_calendar_propose_invitation`, `fabric_calendar_propose_response`, `fabric_request_status`, `fabric_request_result`, and a delete proposal limited to Fabric-created events (accepted at G0, CD-Q05a). Agent identifiers come from enrollment, not a supplied display name. No tool exposes Google HTTP passthrough, arbitrary URLs, approval, grant creation, or profile editing.

An initial Ask returns `pending_approval` plus stable `request_id`; status polling observes the same action. Do not keep an MCP request open indefinitely while a person decides. Allow returns the proven filtered read result or the effect lifecycle. Block returns a bounded explanation. Cancellation before dispatch stops the operation; after dispatch it triggers reconciliation, not a false rollback.

Status polling returns only safe lifecycle metadata, never cached titles, descriptions, attendees, availability, or model summaries. Reading a completed result is a disclosure action: verify current session, grant, pause/revocation state and expiry and obtain a fresh live proof before releasing data. A one-request read grant permits one disclosure; the broker records consumption. Lost-response retries may inspect lifecycle metadata but require new consent or an existing still-valid broader grant and fresh proof to re-disclose content. Do not make command idempotency an authorization bypass. This rule also applies to the embedded Ollama adapter.

Use MCP initialization/version negotiation supported by the selected SDK/client versions and test the exact installed clients. Pin the SDK and negotiated version in the G2 report; do not assume a version from this plan is the latest.

### 9.3 Agent integration matrix

| Client | Integration / release evidence |
|---|---|
| Claude Desktop | Local bundled MCP bridge, configuration or desktop-extension installation supported by that client; read → Ask → owner approval → actual Google effect → pause test |
| Claude Code | Same tool schema through local stdio; verify supported command/configuration on tested version; same acceptance scenario |
| Codex desktop | Local MCP configuration supported by the tested desktop version; inspect local CLI/config support and official docs; verify in the desktop app itself, not only a CLI smoke test |
| Ollama inside Fabric | Rust agent runtime, owner-selected tool-capable installed local model, bounded turns/time, same canonical proposals; repeat scenario across an actual model output |

No client can reuse the host's Google credentials. The app must explain that approved calendar data returned to Claude/Codex can be processed by their configured cloud services. Ollama must remain on the explicitly selected local endpoint for the local mode. The desktop does not claim to contain an agent that independently controls a browser or already has its own Google OAuth grant.

## 10. Google integration and provisioning

### 10.1 Human-owned setup

The implementation runbook must guide the owner to create a Google Cloud project, enable Calendar API, configure the OAuth audience/branding/consent and test users, create a Desktop application client, and store the client configuration outside Git. A desktop client is a public client; a packaged client secret is not a security boundary. The developer owns the distribution client/project; each recipient authorizes their own account. Never export refresh tokens to another Mac.

Use a system-browser authorization-code flow with PKCE S256, state validation, loopback redirect, bounded callback lifetime, and single-use code handling. The Rust broker handles the token exchange and Keychain storage. Establish Google account identity using verified OpenID Connect identity (`openid email` scopes), including issuer, audience, signature, nonce and expiry validation against Google's documented metadata. Use stable provider subject as identity and verified email as display metadata; a typed email or Calendar scope is not identity proof. W05 must validate the exact flow and any added consent fields on personal accounts. Scope denial, partial grants, cancellation, account mismatch, token refresh failure, and reconnect must be explicit states. Tokens, cursors, caches, grants and effects are namespaced per account, even when the same calendar is shared into two accounts.

Google's installed-app documentation says incremental OAuth authorization is unsupported. Fabric's incremental **broker** grants still work; provider scope expansion requires a separate explicit supported consent/reconnection flow. Validate actual granted scopes instead of assuming that the requested set was granted. Never embed Google sign-in in the app's own webview.

For external distribution, complete the Google consent/verification requirements for the final scope set and audience. Testing mode is a development gate, not the release mode; include refresh-token expiry behavior in tests. Workspace administrator approval is outside this personal-account release, but accessRole changes on calendars shared with the personal account remain a required failure case.

### 10.2 Scope and endpoint matrix

Freeze scopes after a spike on personal accounts. Candidate minimums:

| Need | Candidate Google scope / boundary |
|---|---|
| Calendar enumeration | `calendar.calendarlist.readonly` |
| Availability only | `calendar.freebusy` or `calendar.events.freebusy`, depending on selected collection access |
| Event details | `calendar.events.readonly` if writes are not yet granted |
| Existing owner-calendar event writes | `calendar.events.owned` if sufficient for accepted calendars |
| Writable shared-calendar events (required by C13) | `calendar.events`, after confirming behavior in the scope spike |

All scopes above use the prefix `https://www.googleapis.com/auth/`. Do not request the blanket `calendar` or ACL scope. Scope selection is coarser than per-calendar/per-agent rules; the broker enforces those restrictions on every call. Request only the scopes necessary for the chosen release behavior. Do not add Gmail permissions. The manual contact-group UI needs no People permission; Google People import, required in version 1 by G0 (CD-Q06), adds a People scope and its verification.

Operations map to bounded calendar list/freeBusy/events get/list/insert/update or patch, response updates, and `events.delete` for Fabric-created events. Keep caller-selected account/calendar IDs resolved against local authorized records and current provider access roles. Shared-calendar write access never implies ownership or permission to modify sharing. ACL downgrade must stop writes and stale approvals. Never accept an arbitrary Google API URL from an agent.

### 10.3 Temporal and mutation rules

Preserve provider IDs, etags, raw encrypted evidence, original time zones, all-day local dates, cancellations, and recurrence metadata. For availability and warnings, use provider-expanded occurrences over a bounded window or a tested domain recurrence engine; do not treat recurrence masters as individual events. First-release recurring mutations are rejected with a clear explanation, except a reply to one occurrence of a recurring invitation (G0, CD-Q05b), which binds instance id, originalStartTime and revision; creating series and series or instance edits stay rejected. Version 1 creates and edits timed events only, each with an explicit IANA zone (G0, CD-Q05c); all-day events are read with date semantics, not an arbitrary midnight UTC conversion.

Existing-event updates must bind a before-image and etag, preserve untouched fields, and use conditional modification. Deleting a Fabric-created event uses `events.delete` with If-Match and `sendUpdates` bound to the approval, and is reconciled by reading the event back, to be confirmed in the W05 spike (G0, CD-Q05a). A stale etag produces a new preview/approval, not an overwrite. Distinguish owner-organized events, received invitations, and read-only subscribed events.

An invitation is an explicit compatibility mode: Google and recipients receive the approved event details and attendee information. Bind `sendUpdates`, attendee changes, description/location/conference fields and notification behavior to the approval. Do not market this as private peer scheduling. Setting `sendUpdates=none` alone is not a universal guarantee against external email; avoid claiming otherwise. A response operation may itself notify an organizer; show that consequence.

## 11. Durable state, effects, and recovery

Use an encrypted local database under macOS Application Support and Keychain-wrapped keys. SQLCipher is the proposed concrete store; validate its build/signing/license and encrypted WAL/temp behavior at G1. Never fall back to plaintext SQLite silently. Each macOS user has separate state; each Google account and agent is namespaced within it.

Minimum tables/record families: accounts/token references, selected calendars, agents/enrollments, sessions, immutable profile versions, recipient groups/versions, global preferences, grants/revocation epochs, requests/approvals, proof reports, provider observations, effects/attempts, consumed authorizations, command deduplication, audit lifecycle, and schema migrations.

Append canonical state transitions with the selected single-device operation-envelope pattern, but do not make the entire future multi-device vault a prerequisite. Follow the distinction in proposed ADR-107: canonical mutations and higher-volume access audit are different records. A logical request has one correlated lifecycle with multiple append-only observations/attempts; do not confuse this with exactly one immutable audit row for its entire life.

State grammar:

```text
received -> validating -> proving_classification -> allowed | pending_approval | blocked | undecided
pending_approval -> approved | denied | expired | cancelled | stale
approved/allowed -> proving_fresh_permit -> queued -> dispatching
dispatching -> applied -> reconciled
dispatching -> retry_wait | outcome_unknown | terminal_failure
outcome_unknown -> reconciling -> applied | absence_confirmed | needs_owner_resolution
```

Auditing is mandatory before any provider call or agent disclosure. Commit the intent/proof/grant/effect reservation locally; if that fails, stop. Google is outside the database transaction: after a crash, the durable dispatch intent is a known ambiguity to reconcile. Do not reuse the demo's best-effort `AuditLog` as the authority ledger.

For creates, generate a provider-compliant stable event ID tied to the effect and persist it before the first call. A retry uses the same ID. On timeout/conflict, query that exact event and compare approved content before deciding whether to retry. For updates, compare etag and post-image; for notifications, avoid blind mutation replays that may send repeated emails. If notification delivery cannot be established, display that uncertainty rather than send again automatically.

For retries, refresh, pagination, and reconciliation, require current proven authority at dispatch. Revoked mutations may still need a separately authorized broker-system read to learn whether Google already applied them. Never create a second user effect to make the recovery state look successful.

Startup verifies schema and durable history integrity, expires old sessions, recovers outstanding effects, and shows locked/recovery states before accepting new writes. Migrations are versioned and rehearsed on encrypted fixtures. Unknown newer schema refuses writes. Backup/restore excludes live token export, binds a schema/watermark, and verifies replay. Downgrade uses a tested pre-migration backup or read-only export; do not promise an automatic reverse migration.

## 12. Distribution and operations

Package a signed arm64 `.app` targeting macOS 15.0+, Rust broker/bridge executables, schema/assets, theory version, and a validated Isabelle runtime strategy. Developer ID signing, hardened runtime, notarization, and stapling are release gates. Build and sign nested components in the appropriate order; verify on a clean second Mac and the minimum supported macOS. Distribution is a stapled DMG (frozen at G0, CD-W00f); Mac App Store work is deferred.

Isabelle is a release-critical dependency. The existing macOS setup downloads roughly 1.7 GB and assumes repository-local paths. G1 must compare bundling a validated redistributable runtime against an explicit verified first-run installation; examine licenses, signing, JVM/PolyML executables, size, session build/cache paths, offline start, and upgrade behavior. Upstream's Isabelle2025-2 macOS distribution is not developer-signed/notarized; do not assume that nesting or downloading it makes the final product distributable. A manual external-runtime installation may be an explicitly accepted onboarding alternative, with its own Gatekeeper verification. Do not ship an app that points to the developer's `.tooling` directory. Prover absence blocks agent actions with actionable setup, never a permissive fallback. Select and document the runtime strategy before the GUI release is accepted.

Place writable state/caches outside the signed app bundle. Use a distinct Keychain service for the new product, not `fabric-demo`, with stable signing identity behavior. Handle screen lock, wake, Keychain denial, changed signing identity, and broker death. Secrets never appear in MCP configuration, arguments, stdout, telemetry, source control, or support bundles.

No background login agent is required by this plan. Users run Fabric for broker availability. Clients receive a clear Fabric-not-running response. Manual signed upgrades are sufficient initially; any automatic updater is a separate approved mechanism. Support export is local, explicit and redacted; no external telemetry service is required.

## 13. Work packages, dependencies, and agent assignments

Each package produces a focused commit/PR, artifact list, commands and results, and unresolved issues. Owner acceptance is required for product choices; independent QA accepts evidence. One implementer must not weaken acceptance tests to admit its own code.

| Package | Owner role | Depends on | Work / deliverable | Gate |
|---|---|---|---|---|
| W00 | Architect + product owner | None | Freeze proposed matrix/defaults, release operations, supported OS/account count, distribution identity, open decisions | G0: decisions recorded in this plan/ADRs. Done 2026-11-15 (section 15.1) |
| W01 | Contract engineer | W00 | JSON Schemas, Rust/TypeScript golden fixture agreement, canonical digests, error/status grammar, request state transitions, tool catalog | G1a: cross-language contract suite |
| W02 | Desktop engineer | W01 | Tauri shell and Rust child round trip (echo, progress, approval), crash and relaunch, packaging spike | G1b: packaged app round trip plus keyboard and VoiceOver evidence in the webview |
| W03 | Formal-methods engineer | W00/W01 | Broker action theory, trusted context, real proof reports, negative cases, timeout/revocation races | G1c: real Isabelle permission and denial; no fake prover |
| W04 | Storage/authority engineer | W01 | Encrypted store, grants, pause/revoke, owner-only channel, durable audit/effect state and migration | G2a: audit failure/replay/restart tests |
| W05 | Provider engineer | W01/W03/W04 | Google project runbook, OAuth/Keychain, scopes, selected reads and conditional writes, recovery | G2b: real test-account Google spike |
| W06 | Agent integration engineer | W01/W04 | Rust MCP bridge and enrollment; Claude Desktop/Code and Codex desktop connection tests | G2c: three external clients, pending/allow/block/pause paths |
| W07 | Local-agent engineer | W01/W04 | Embedded Ollama runtime, tool schema, bounded loop, task UI state, real model evaluation | G2d: actual local model scenario |
| W08 | Desktop engineer | W02/W04 | Setup, profiles, Calendar permissions, exact approval, contacts/groups, review/revoke/recovery UI | G3a: all functional screen scenarios |
| W09 | Calendar engineer | W01/W05 | Global preferences + protected-time/uninterrupted/buffer engine, DST/freshness fixtures | G3b: advisory warnings across agents/profiles |
| W10 | Integrator + independent QA | W03–W09 | Real end-to-end create/edit/invite/respond, negative cases, chaos, privacy and accessibility | G4: acceptance matrix below |
| W11 | Release engineer | G4 | Signing/notarization, Isabelle runtime installation, Google production-readiness, installation docs and support export | G5: clean second-Mac release rehearsal |

Sequence: W00/W01 first. W02/W03/W04 may then run in parallel against frozen contracts. Provider, agent and warning work follows their declared dependencies. Do not allow parallel agents to modify shared token formats or the policy theory without one designated contract owner.

G0 authorizes all work packages up to G5 (section 15.1); this sequence, the single contract owner, the independent reviewer and the owner's approval at each gate in order still apply. One branch and pull request per work package.

Mapping of earlier implementation slices (G0, RD-6). [`docs/system-design.md`](../system-design.md) is superseded as implementation baseline since 2026-11-15 and kept as design background; its single-process section 14 conflicts with the broker over IPC. The calendar slices C0 to C5 are those of [`docs/calendar.md`](../calendar.md).

| Earlier slice | Work package(s) | Note |
|---|---|---|
| System design A, deterministic calendar kernel | W09, W05 (part) | |
| System design B, encrypted canonical store | W04 | |
| System design C, Google observation | W05 | Sync deferred |
| System design D, local decision experience | W08 | Approval part only; no candidates |
| System design E, safe Google commit | W04, W05, W10 | On existing calendars, not a Busy pilot |
| System design F, Rendezvous laboratory | None | Parked |
| System design G, two-peer calendar commit | None | Parked |
| Calendar C0, standards/Google spike | W05, W09 spikes | |
| Calendar C1, personal calendar | W02, W04, W08 in part | No agenda UI, no replica |
| Calendar C2, two-agent Rendezvous | None | Parked |
| Calendar C3, safe commit | W04, W05 | Single-owner effects |
| Calendar C4, small groups/platform expansion | None | Parked |
| Calendar C5, bounded autonomy | None | Parked |

Proposed layout (create only when behavior is implemented):

```text
apps/fabric-desktop/              Tauri app, tests and release project
apps/fabric-broker/               Rust executable composition/lifecycle
crates/fabric-desktop-contracts/  schemas or Rust transport types
crates/fabric-broker/             application services, grants and request reducer
crates/fabric-google-calendar/    OAuth/provider adapter
crates/fabric-calendar/           normalized domain and warning engine
crates/fabric-storage/            encrypted repository and effects
isabelle/Fabric_Broker/           broker theory and corpus
contracts/desktop/v1/             JSON Schemas and golden fixtures
scripts/build-desktop.sh          proposed build/bundle entrypoint
scripts/verify-desktop.sh         proposed app/integration check entrypoint
```

Avoid creating empty crates solely to match the tree. Existing `fabric-policy`, `fabric-token` and demo callers must retain their documented behavior; new namespaces isolate new semantics.

## 14. Verification and falsification gates

Existing commands, runnable now:

```sh
sh scripts/verify.sh
sh scripts/run.sh cargo run --locked -p fabric-cli -- demo-meeting
sh scripts/isabelle.sh version
```

When this plan was prepared, the last command reported Isabelle missing in that checkout. `sh scripts/setup-demo.sh` is the existing macOS bootstrap but downloads a large runtime; the future broker packaging must be independently tested. Live tests are opt-in and may change Keychain entries or call paid model APIs; run only the relevant named tests with test identities, never blindly run every ignored test on a personal account.

Proposed new commands (must be implemented by W02/W11; they do not exist today):

```sh
sh scripts/build-desktop.sh --configuration debug
sh scripts/verify-desktop.sh --offline-fixtures
sh scripts/verify-desktop.sh --live-proofs
sh scripts/verify-desktop.sh --google-test-account
sh scripts/build-desktop.sh --configuration release --sign --notarize
```

Freeze actual flags with the scripts; never claim the above commands ran before they exist. The Tauri project must build and test from the command line without hidden GUI project edits; there is no Xcode project. CI checks the Rust workspace on all three runners, with macOS parts behind cfg, and, once W02 creates the project, builds the Tauri app (Rust and Node) on the macos-26 runner. Until RD-7 is decided (before W03 starts), Isabelle stays out of CI: the release run installs the pinned Isabelle runtime and actually proves the corpus, and policy changes are proved by hand; standard Rust tests alone cannot close G1c or G4.

Required scenarios:

| Test | Expected result |
|---|---|
| Unregistered agent or owner-method attempt through MCP | Denied; no provider dispatch |
| Missing Google scope or denied OAuth consent | No false connected/authorized state |
| Read a disallowed calendar or hidden field | Refused or filtered according to a proven narrowed grant |
| Account A request targets Account B or shared ACL is downgraded | No cross-account token/cache/grant use; old write authority is refused |
| Approve an event, then alter time/attendees/body/account | Stale or argument mismatch; new approval required |
| Revoke/pause while proof runs, while queued, or before retry | No subsequently dispatched effect under old authority |
| Expire one-request/session grant; restart broker | No authority resurrection; duplicate command remains one lifecycle |
| Poll a completed read after grant expiry/revocation | Safe status only; no cached content disclosure without new current proof/authority |
| Kill Isabelle or exceed proof budget | Undecided/blocked with visible recovery; no runtime-evaluator fallback |
| Fail audit persistence or lock the database | No external call or agent disclosure |
| Google accepted insert; response lost; broker killed | Reconcile stable provider ID, no duplicate create |
| Provider event changed after preview | Etag conflict; refresh exact diff and reapprove |
| Invitation recipients include an unapproved address | Ask/Block as policy requires; no partial silent invitation send |
| Approved cloud-agent read | Destination warning shown; only proven fields leave broker |
| Protected Friday / uninterrupted block / short buffer | Explain advisory warning; same result for all four clients |
| Warning uses a private calendar not granted to an agent | Full details remain owner-only; no hidden-event timing/details leak to agent |
| DST gap/fold, all-day occurrence, recurring master/exception | Correct bounded read/warning; unsupported mutation explicitly rejected |
| UI double-click, dropped notification, subscription cursor gap | Idempotent command and authoritative resnapshot |
| Clean recipient Mac and a path containing spaces | Installed app/bridge/prover work without checkout or developer toolchain |
| Upgrade encrypted fixture database | Verified migration and supported recovery path |

Each client gate must show a real availability read, a denied request, a pending approval, an approved create, an edit to an existing test event, a controlled invitation to an owned test recipient, and pause/revocation. Show actual provider outcome and proof evidence, not screenshots alone. Use disposable accounts/calendars/recipients for live acceptance. Do not send invitations to unrelated people to demonstrate the app.

Falsification conditions: reopen the desktop-shell selection (Tauri, G0) if packaged IPC/lifecycle/accessibility fails; reopen Google scope design if accepted restrictions cannot be enforced; block release if local audit can fail open; block release if a client cannot use the tool surface; block release if Isabelle runtime cannot legally and reliably run on a recipient Mac; block release if ambiguous notification outcomes lead to blind resend.

## 15. Open decisions and release inputs

These are deliberately unresolved, not assumptions implementers may fill silently. Record answers and affected contracts before the indicated gate.

| ID | Question / input | Needed by |
|---|---|---|
| Q01 | Accept SwiftUI + Rust IPC recommendation and proposed policy/default matrix? Answered at G0 (2026-11-15): Tauri form, not the SwiftUI recommendation; matrix as in section 7. See section 15.1. | G0, before implementation baseline |
| Q02 | Validate selected macOS 15.0+ arm64 baseline against native/prover dependencies; actual minimum-version tests still needed | G1 native and prover packaging |
| Q05 | Include event deletion and recurring/all-day mutations in v1? Proposed scope includes single non-recurring event edits and invitations; destructive/recurring scope needs explicit acceptance. Answered at G0 (2026-11-15): deletion of Fabric-created events (always Ask), replies to one occurrence of a recurring invitation, timed events only; see section 15.1. | W00/W03 |
| Q06 | Accept manually curated contacts/groups and exact/domain recipient sets, or require Google People import? Answered at G0 (2026-11-15): People import required in version 1; see section 15.1. | W01/W08 |
| Q07 | Product/app name, reverse-DNS bundle ID, Apple Developer team/Developer ID certificates, and distribution owner. Partly answered at G0 (2026-11-15): product name Fabric Calendar; distribution owner the owner as an individual; an Apple Developer Program team exists; bundle-id prefix `ai.paracels.fabric`, given by the owner on 2026-11-15; see section 15.1. | W02 identity, W11 signing |
| Q08 | Google project owner, consent branding/domain/privacy policy/support contact, verification audience | W05 setup; external distribution before G5 |
| Q09 | Bundled versus explicitly installed pinned Isabelle runtime; redistributed component licenses/signing and cache location. Dates set at G0: RD-8, a private byte-exact copy of the pinned Isabelle2025-2 archive before W03 starts, with a fallback URL in the setup script, the broker's Isabelle version chosen at G1 with Q09, no public mirror until the bundled licences are reviewed; RD-7, Isabelle in CI decided before W03 starts, release only until then. Partly answered on 2026-11-17: installed once by a script into a fixed folder that the app finds, version Isabelle2025-2; bundling or download is decided at release (W11); see section 15.2. | G1 packaging |
| Q10 | Ollama model/hardware budget and client versions to support; installed models have not been inspected | W07/G2d |
| Q11 | Exact duration/timeout/rate-limit defaults, audit retention/export policy and warning workday defaults. Answered at G0 (2026-11-15); see section 15.1. | W00/W01; do not invent user work hours |

Unresolved release identity/certificates may be supplied during development; they do not prevent pure contracts or fixture work after G0 authorizes implementation. Google setup and live tests need owner interaction. The plan does not authorize an implementation agent to publish credentials, send real invitations, register paid services, or release binaries without the applicable project authority and explicit in-product consent.

### 15.1 G0 decision record (2026-11-15)

The owner gave these decisions on 2026-11-15, group by group, closing W00 (gate CD-G0 in the roadmap). The ids are those of the G0 decision brief: CD-Qnn refers to this plan's Qnn, CD-M01 to CD-M10 are the rows of the section 7 matrix in order (CD-M09, event deletion, was merged into CD-Q05a), CD-W00a to CD-W00f are W00's items, G0-* are further points of this gate, and RD-* are points of the roadmap. "Not the recommended default" marks the eleven answers that differ from the brief's recommended default. CD-M05 keeps this plan's own wording, which the brief had proposed to narrow; RD-9 follows the session lead's recommendation, not the brief's. The CD-G0 permission-model decisions are also recorded in ADR-108 (Proposed).

| ID | Question | Owner's choice | What it changes |
|---|---|---|---|
| CD-Q01a | Desktop form | Tauri: static HTML and CSS, small vanilla TypeScript, no framework. Not the recommended default | Sections 4.2, 4.3, 4.4, 9.1, 13, 14 and 16; SwiftUI is the original recommendation, not taken |
| CD-Q01a, broker | Broker process | Separate broker process; the Tauri host launches it as a child over private pipes and relays the versioned JSON contract | Section 4.3 diagram and process text |
| CD-Q01a, frontend | Frontend | Static HTML, CSS and small TypeScript, no framework | Section 4.2 decision text |
| G0-THY | Broker rules theory | Separate theory and session, `isabelle/Fabric_Broker` | W03 leaves the demo's `Fabric_Policy` untouched |
| G0-RISK | Residual risk of cloud agents | Accept, with a destination notice per agent | R14 stands as written |
| CD-M01 | List calendars, availability | Allow in grant / Allow in grant | None; as proposed |
| CD-M02 | Read event details | Careful: a grant bound to the requested fields and date window, reads inside it run for the grant's duration; Flexible: allow inside an accepted grant. Not the recommended default | Section 7 Careful cell |
| CD-M03 | Create in Agent Drafts | Allow in grant / Allow in grant | None; as proposed |
| CD-M04 | Create in a selected existing calendar | Ask / Allow in a user-created grant naming the calendars | None; as proposed |
| CD-M05 | Edit Fabric-created event | As the plan words it: Flexible allows inside an accepted scoped grant if no new recipients. Not the recommended default | W03 must state how this row combines with the invitation row, with negative cases (section 7) |
| CD-M06 | Edit pre-existing event | Ask / Ask, not locked | A custom profile may set Allow (G0-CUSTOM) |
| CD-M07 | Send or change invitations | Careful asks; Flexible asks by default and allows only for an approved recipient set | None; as proposed |
| CD-M08 | Respond to an invitation | Ask / Ask, not locked | A custom profile may set Allow (G0-CUSTOM) |
| CD-M10 | Delete calendar, change sharing | Block in every profile | None; as proposed |
| G0-INVITE | Invitations | A compatibility mode outside CAL-010's private scheduling | `docs/calendar.md` wording follows in BASE-1 |
| G0-CUSTOM | Reach of custom profiles | Any row up to Allow, except the blocked rows; custom may set Allow on CD-M06 and CD-M08; saving shows the expansion first. Not the recommended default | Section 7 custom-profile paragraph; with CD-Q05a, see interpretation 1 |
| G0-STRANGERS | Invitations to addresses outside every approved recipient set | Strangers always ask: in every profile, custom ones included, such an invitation is held for the owner's approval (ruled on 2026-11-15, after the first BASE-1 draft) | Section 7 custom-profile paragraph; ADR-108 D1 and D5 |
| CD-M-DUR | Grant durations | One request, one session, until revoked, for every grant kind; session idle timeout 30 minutes (the owner's value) | Section 7 durations |
| CD-M-PROFILE | Profile preselected at setup | Careful | S01 |
| G0-WARNDISC | Warnings disclosed to agents | Owner-only in v1 | None; S06 stands |
| G0-NAMES | Profile and agent names | Careful and Flexible frozen; agents shown by registered names | Section 2.3 |
| CD-Q05a | Event deletion | Fabric-created events only, always Ask, in every profile. Not the recommended default | DeleteEvent action in W03; `events.delete` with If-Match and bound `sendUpdates` in W05; reconcile by reading back, to confirm in the W05 spike |
| CD-Q05b | Recurring events | Replies to one occurrence; no creating series, no series or instance edits. Not the recommended default | Instance identity (instance id, originalStartTime, revision) in the theory; amends the exclusion list (sections 1, 10.3) |
| CD-Q05c | All-day events and time zones | Timed events only, explicit IANA zone | Section 10.3 |
| CD-Q05d | Editable fields | Narrow list | None; as proposed |
| CD-Q05e | Exclusion list and event types | Frozen, default event type only, except as amended by CD-Q05b | Section 1 |
| CD-Q05f | Agent Drafts calendar | The owner creates it in Google and selects it | None; no calendar-creation scope |
| CD-Q11f | Authorization and approval lifetime | 60 s authorization, a fresh proof per retry; an unanswered approval card expires after 24 hours | Section 7 |
| RD-10, CD-Q11b, CD-Q11c | Proof latency targets | Reworded: within 500 ms a "received, checking" state is visible; the verdict follows; a denial keeps its failing rule on screen (DEF-7); 30 s per Isabelle check from its start; W03 reopens this if a mean check exceeds 1.5 s | Section 5 targets |
| CD-Q11d, CD-Q11g | Queue and rate limits | 100 open requests in total and 25 per agent; 15 requests per minute and 5 open approval cards per agent; retryable busy answer; re-set after W03 measures | Section 5 targets |
| CD-Q11a | Owner action acknowledgement | Within 100 ms, excluding proof and network | Section 5 targets |
| CD-Q11e | Provider timeout and retries | 30 s per Google call, at most three transient retries with backoff, the 120 s budget wins, a fresh proof per retry, no blind resend of a notification | Section 5 targets |
| CD-Q11h | Audit retention and export | Kept until the owner deletes it; redacted export by default; records needed to reconcile a pending effect are never deleted | Audit retention and export rules |
| CD-Q11i | Warning defaults | Workday, protected time and buffers ship empty ("Not configured"); the owner sets his own hours | S06 ships no default hours |
| CD-W00a | OS and hardware | macOS 15.0 or later on Apple Silicon | None; section 1 stands |
| CD-W00b | Accounts | No cap in code; acceptance uses two accounts, each with an owned and a writable shared calendar | Live acceptance uses two accounts |
| CD-W00c | Distribution identity timing | Name, bundle-id prefix and distribution owner now; Apple Developer team at W02; certificates at release | Q07 (see below) |
| CD-W00d | Independent reviewer | The other model family: a fresh Codex session reviews Claude's work and the reverse; the reviewer may not edit code or tests; live checks are re-run with the owner at the Mac | Evidence acceptance for G1 to G5 |
| CD-W00e | Baseline and authorization | Everything to CD-G5; implementation starts from the `main` commit that records these decisions, one branch and pull request per work package. Not the recommended default | All work packages authorized; see interpretation 3 |
| CD-W00f | Release operations | Section 12 as written, with a stapled DMG | Section 12 |
| G0-DEF | Demo lessons | DEF-1, DEF-2, DEF-4 and DEF-7 become broker acceptance tests | Tests in W02, W04 or W08 |
| RD-18 | ADR numbering | Renumber: add 100 to Fabric's own ADRs (ADR-107, 108, 109, 111, 112, 113, 114; next free 115); Fabric repository only. Not the recommended default | ADR ids in this plan are the new ones; permission-model decisions also go into a new ADR-108 (Proposed) |
| RD-5 | `docs/agent-sandbox.md` | Historical input since 2026-11-15; D1 to D13 superseded, C01 to C13 govern; AIA-009 to AIA-013 corrected in BASE-1 | Section 2.3 |
| RD-6 | `docs/system-design.md` | Superseded as implementation baseline; kept as design background; mapping table in section 13 | Section 13 mapping table |
| RD-11 | Demo freeze | Frozen at annotated tag `demo-g3-2026-11-15` on 7a54a5c, pushed; DEF-1 to DEF-7 stay unfixed | Demo semantics stay as the regression contract |
| RD-9 | CBOR/COSE codec split | Split later, when a crate that must not link policy code needs it. Not the recommended default | No codec move in W01 |
| G0-CI-PLATFORM | New crates on all runners | Platform-neutral core on all three runners; macOS parts behind cfg | Section 14 |
| G0-CI-NATIVE | App build in CI | A macos-26 job builds the Tauri app once W02 creates the project | Section 14 |
| RD-7 | Isabelle in CI | Decision due before W03 starts; release only until then. Not the recommended default | Section 14; Q09 |
| RD-8 | Isabelle second source and version | Private byte-exact copy of the pinned Isabelle2025-2 archive before W03 starts, with a fallback URL in the setup script; version chosen at G1 with Q09; no public mirror until the bundled licences are reviewed | Q09 |
| CD-Q06 | Contacts | Require People import in version 1. Not the recommended default | S04, section 10.2; an extra Google scope and its verification, a new adapter, a later Google work package; see interpretation 2 |
| Q07 | Product identity | Product name Fabric Calendar; an Apple Developer Program team exists and can be used; distribution owner: the owner, as an individual, under his own Apple Developer membership; bundle-id prefix on a domain the owner owns: `ai.paracels.fabric`, given by the owner on 2026-11-15 | Section 2.3; Q07 partly answered |

Bundle-id prefix: the owner gave the value `ai.paracels.fabric` on 2026-11-15, before the shell work package (W02). It is on a domain the owner owns.

Interpretations of the answers, which the owner confirmed on 2026-11-15:

1. Event deletion asks in every profile, custom ones included, because the answer chosen was "Fabric-created only, always ask". So a custom profile can raise every row to Allow except: delete event (Ask), delete calendar and change sharing (Block).
2. With People import required, local groups and exact or domain recipient sets remain, and import adds a source for them.
3. "Everything to CD-G5" authorizes all work packages, but the plan's dependency order, the single contract owner for schemas, token format and rule theory, the independent reviewer, and the owner's approval at each gate in order all still apply.

Authorization: CD-G0 authorizes all work packages up to CD-G5 (W01 to W11), with the conditions in interpretation 3. Implementation starts from the `main` commit that records these decisions, one branch and pull request per work package.

### 15.2 Decision record (2026-11-17)

On 2026-11-17 the owner answered eight decisions with one answer. Before them he had written: "And next steps should be building CD-W05, CD-W06 and rule checker. Is there any inputs pending from me?" He was shown a table headed "Decisions, each with my recommendation", with the session lead's recommendation for each, and asked: "Take my recommended answer for all eight decisions?" He answered: "Yes, defaults". The Owner's choice column gives each recommendation in the words he was shown. CD-Q09 refers to this plan's Q09; NOV17-* are the other decisions of that day, in the order he was shown them. No gate is closed by these answers.

| ID | Question | Owner's choice | What it changes |
|---|---|---|---|
| CD-Q09 | How the installed app gets Isabelle | Installed once by a script into a fixed folder that the app finds, version 2025-2. Bundling or download is decided at release | Q09 is answered for now in its form and in its version, Isabelle2025-2 (RD-8 left the version to G1 with Q09). Bundling against download stays open until release (W11). The gate configuration for a packaged layout can now be designed (T4 in section 9.2 of `docs/plans/calendar-desktop-prover-wiring-design.md`) |
| NOV17-SCHEMA3 | Contract schema version 3 with the missing owner commands | Go: the contract session drafts it. Your approval is the merge | Schema version 3 would cover choosing calendars and naming Agent Drafts, approving and removing an agent, and resolving an unknown outcome. Answers, for those commands, CCR-11 of the CD-W04 design and the roadmap's commands that "need your decision before `CD-W04` and `CD-W08`". The owner's approval of the schema is the merge of its pull request, as with schema version 2 |
| NOV17-LIST | How an agent may list your calendars. Today it cannot | Approving an agent's enrollment also gives it this permission | Pull request 24 told the contract owner that `fabric_calendar_list` has no scope and so never gets an approval card. The approval of an enrollment, a command of schema version 3 (NOV17-SCHEMA3), carries the permission to list calendars |
| NOV17-PRACTICE | A real agent on the practice calendar before Google exists | Yes, in debug builds only | Pull request 25 allowed the practice calendar only with the synthetic agent. A real enrolled agent may use it too, in debug builds only. It is evidence for the wiring only; gate G2c still needs a real Google effect (section 9.3) |
| NOV17-SIGN | Whether the bridge signs every agent request | No in version 1. The key is checked once per connection | Answers the open question of ADR-115 whether W06 adds a request signature by the agent's bridge |
| NOV17-SESSIONS | How to run the work | CD-W05 and CD-W06 as two parallel sessions. The rule checker stays here, after the broker part | Two sessions, started on 2026-11-17, build W05 and W06 and add new crates only. The session that owns the broker core and the store keeps them until its broker part of schema version 2 is merged, then builds the rule checker for the installed application |
| NOV17-STORE | The store's open questions Q2 to Q7 and Q10 | Keep the defaults the code runs on | Each default of section 11.2 of `docs/plans/calendar-desktop-w04-design.md` stands: Q2 "these names"; Q3 "accept the prompt"; Q4 "opt-in, and only with the test key and an explicit scratch data directory"; Q5 "yes"; Q6 "yes"; Q7 "ends none"; Q10 "accepted for this package; the owner's answer is needed before G2a is put to him" |
| NOV17-DURATION | Which duration a card selects first | The shortest | Answers half of choice 11 of pull request 28: the page selects the shortest offered duration first; today it selects the proposed one |

Still open after these answers:

- Bundling against download of the Isabelle runtime (Q09), decided at release (W11).
- Which duration the broker proposes when more than one would serve (the other half of choice 11 of pull request 28).
- Whether to anchor the ledger head outside the store file, to detect a whole-file rollback (ADR-115).
- Q10 of the CD-W04 design for gate G2a: its default says the owner's answer is needed before G2a is put to him.
- The CD-W04 design's Q8 is answered by NOV17-SCHEMA3 only as far as the commands it names. Cancelling a request, starting a People import and listing ended requests are not covered by it.

### 15.3 Decision record (2026-11-17 evening and 2026-11-18)

The owner answered four more decisions. Each was put to him as its own question with two options, the first marked as the recommendation, and he chose the first each time. He answered the Google switch on 2026-11-17, after the eight decisions of section 15.2, and the other three on 2026-11-18. The Owner's choice column gives the option he chose in the words he was shown. NOV17-* is a decision of 2026-11-17, as in section 15.2; NOV18-* are the decisions of 2026-11-18, in the order he was asked them. No gate is closed by these answers.

| ID | Question | Owner's choice | What it changes |
|---|---|---|---|
| NOV17-GOOGLE-SWITCH | "Leave Google's AI-agent switch off for the test OAuth client?" | "Yes, leave it off" | The switch "Use this client for an AI-powered agent" in Google's form for an OAuth client stays off, as step 6.3 of `docs/plans/calendar-desktop-google-runbook.md` says. It covers the development client only; the release client is asked again at CD-W11 |
| NOV18-READ-CALLS | "When an agent reads your calendar and the read is allowed, how should the content reach the agent?" | Two calls: the read's own answer carries no content; the agent fetches the result with a second call, and the rule checker proves that release again at that moment | A read's own answer carries no content. Its result is released by `fabric_request_result` under its own fresh proof. For version 1 this departs from the sentence of section 9.2 of this plan "Allow returns the proven filtered read result". The contract's schema version 3 states it |
| NOV18-RELEASE-CARD | "A read's result is kept until the agent fetches it. If your permission for that read has ended by then, the fetch would need your approval again. Should you get an approval card for it?" | No card: the fetch ends undecided and nothing is released; the agent has to read again, and that new read can ask you with an ordinary card | A release that would need approval ends `undecided` and nothing is released. Nothing new is needed in the contract |
| NOV18-LIST-CARD | "An approved agent lists your calendars without a card. A card for a list appears only if you took that permission back or set that row to Ask in a custom profile. By the time you approve such a card, the agent's call has ended. What should your approval do?" | Nothing more: the list is cancelled and your one-time approval is used up; the agent's next list asks you again, so under Ask no list completes in version 1; the card says so | A list approved through a card for one request is cancelled and the approval is used up. Under a row in mode `ask` no calendar list completes in version 1. The card tells the owner so |

The options he did not choose were "One call when in time", "A card" and "Serve the next list". The design these decisions belong to is `docs/plans/calendar-desktop-phase2-design.md` (its section E.3, decisions OD1, OD2 and OD24), proposed in pull request 43.

### 15.4 Decision record (2026-11-22)

On 2026-11-22 the session lead asked the owner: "Shall I put decisions OD5 and OD7 to you now?" He answered: "Yes, ask me". Three questions followed, each as its own question, the first option of each marked as the recommendation. The third question was put with the two because the same step, P3 of the design (migration 2), needs it. He chose the first option each time. The Owner's choice column gives the option he chose in the words he was shown. NOV22-* are the decisions of 2026-11-22, in the order he was asked them. No gate is closed by these answers.

| ID | Question | Owner's choice | What it changes |
|---|---|---|---|
| NOV22-LEDGER | "OD5: The phase 2 design proposes three amendments to ADR-115, the ledger's decision record. (a) A store migration may only add tables and columns, and replay code may only widen. (b) Read results and the event as Google returned it are kept outside the ledger, in the same encrypted file: a read result is deleted at its purge and in every backup copy, the event evidence is kept for good. (c) The ledger's list of operation types grows from 22 to 34 at store version 2 and to 39 at version 3. Do you accept them?" | Accept all three: Migration 2 is built as designed. Every older ledger stays replayable, and a purge really removes content. The exact wording is section A.3 of the design in pull request 43 | OD5 is answered: all three parts (a), (b) and (c) are accepted. The text of these three amendments in section A.3 of the design (ADR-115 D1, the D2 list of types, D7 and "Open") is written into ADR-115 in the pull request of migration 2 (step P3 of the design). Merging that pull request is his approval of the wording as it lands. Nothing is applied to ADR-115 by this record |
| NOV22-PROVEN-READS | "OD7: Should each of the broker's own calendar reads (the refresh before a proof, the check after a change, the calendar list at connect) need a proof from the rule checker first?" | Yes, proven: No calendar call without a proof id, and one invariant to test. It costs about 2 seconds per check, and no account can be set up or checked while the rule checker is not ready. One exception stays: a change's own single read of its target event, under the approval it already used | OD7 is answered: no calendar call of the broker's own is made without a proof from the rule checker. The one exception: a dispatch order's own single read (GET) of its target event, under the authorization it already consumed, is not a broker read and needs no proof of its own (D.4 of the design) |
| NOV22-STORE-TEXT | "OD20, the part the same step needs: the store design of CD-W04 gets matching text for OD5. It names the store's two new writers for content outside the ledger, the two tables replay does not rebuild, store version 2 with its frozen-schema test, the new operation types, and marks the migration risk R22 settled for migrations 2 and 3. Accept it as written in section A.3?" | Accept: The store design is amended in the same pull request as migration 2. The rest of OD20 is asked later, before the steps that need it | OD20 is answered only in its A.3 part: the text of section A.3 for `docs/plans/calendar-desktop-w04-design.md` (D3, 3.5, section 4, 9.2 and R22; 3.6 goes with OD5 (a)) is written into that design in the pull request of migration 2 (step P3), and merging it is his approval of the wording. Nothing is applied to the W04 design by this record. The rest of OD20 (the amendments of D.15 other than D27: W04 5.6 twice, 5.7, 5.8, D38 and R24) stays open and is asked before the steps that need it (P5 and P7b) |

The options he did not choose were "Not (a)", "Not (b)", "No proof for these" and "Hold it". The two blocks of section A.3 of the design that were not in the questions he was shown, "ADR-115 D2, the actor" (the actor of an `agent.prove_key` row) and "ADR-115 D6" (the audit kinds `handshake_failed`, `provider_mismatch` and `provider_differs`), are not covered by these answers: no decision of its section E.3 names them, so they stay Proposed and are his to approve with the pull request of step P3. The question of NOV22-LEDGER said 39 operation types at store version 3. The text of section A.3 of the design names a fortieth, `owner.refresh_calendars`, if the contract adds that command, and the contract's draft of schema version 3 (pull request 36) adds it; the list then grows to 40. The design these decisions belong to is `docs/plans/calendar-desktop-phase2-design.md` (its section E.3, decisions OD5, OD7 and the A.3 part of OD20), proposed in pull request 43.

### 15.5 Decision record (2026-11-30)

On 2026-11-30 the session lead asked the owner: "Shall I put the open decisions on the path to the real-account demo to you now?" He answered: "Yes, ask me". These were the twenty decisions of section E.3 of the design still open on the path to a first demonstration on real Google accounts, so they were asked together. Twenty questions followed, in five dialogs of four, each as its own question, the first option of each marked as the recommendation. The question for OD22 let him tick several options, and he ticked only the first. He chose the first option each time. The Owner's choice column gives the option he chose in the words he was shown. NOV30-* are the decisions of 2026-11-30, in the order he was asked them. OD10 (gate G2a) and OD14 (the switch of the release client) are not on that path; they were not asked and stay open. No gate is closed by these answers.

| ID | Question | Owner's choice | What it changes |
|---|---|---|---|
| NOV30-FIFTH-ACCESS | "OD27: Google has a fifth access level for a shared calendar: the account may change events but sees private events without their details. In version 1 Fabric shows such a calendar with its own label, lets agents read it as it reads a read-only calendar, never writes to it, and never offers it as your Agent Drafts calendar. The reason: for a private event Fabric would not hold the whole event, so your approval card and the check of what Google did would rest on part of it. Do you accept that Fabric does not write to such calendars in version 1?" | Read only: Agents can read these calendars but cannot change events there, and none can be Agent Drafts. Nothing more has to be designed or tested before the first live run on Google. | OD27 is answered: in version 1 Fabric does not write to a calendar with the fifth access level, `writer_without_private_access`. Agents read it as they read a `reader` calendar, it does not count as writable, and it cannot be Agent Drafts (D.9.2, D.9.3 and D.6.1 of the design) |
| NOV30-HELD-LIFETIME | "OD3: When an agent reads your calendar, Fabric keeps the content in its encrypted store until the agent fetches it with a second call. This kept content is a held result. By default it is deleted the first time the agent fetches it, when you disconnect the account, when you remove the agent, or after 24 hours. A permission you gave for that one read shows as in force until then. You are also told: deleted content can stay in the database's on-disk log until its next cleanup, and this has no alternative. How long should Fabric keep a held result, and should one fetch delete it?" | 24 hours, one fetch: Short enough to limit what the store holds, long enough for an agent that checks back late. Each result is handed out once, so no second copy outlives it. | OD3 is answered: a held result is kept for 24 hours at most and is purged at its first release, at the account's disconnect, at the agent's removal, or at 24 hours (V4, V15, `PurgeCause`). A permission for one read shows as in force until then. He was told, not asked, that a purged result can stay in older write-ahead-log frames until the next checkpoint (AO4) |
| NOV30-REVOKED-READ | "OD16: A held result is a read's content that Fabric keeps until the agent fetches it, for 24 hours at most. If you revoke the permission the read ran under before the fetch, Fabric keeps the content by default. The agent can still fetch it if another permission of yours, still in force, covers the same read; Fabric checks this afresh at the fetch and refuses otherwise. Should Fabric keep such a result?" | Keep it: The read stays fetchable, for up to 24 hours, under another permission of yours that covers it, as your approved plan allows. So revoking one permission does not by itself stop that content from reaching the agent. | OD16 is answered: a held result stays in the store when the permission its read ran under is revoked (B.9). It can still be released if another permission of his, still in force, covers the same read; the release is checked afresh and refused unless such a permission exists (B.5.4) |
| NOV30-LOST-ANSWER | "OD17: When an agent fetches a held result (calendar content the broker keeps until the agent asks for it), the broker records the release and deletes its copy in the same step. If the answer is then lost on the way, because the connection broke or the broker's outgoing queue to that agent was full, the content is gone, your history still shows it as released, and the agent must read again. The same holds if the agent's app cancels the call just after the release. If that read was allowed for one request only, the permission is used up, so the new read may need your approval again. Do you accept this?" | Accept, read again: No copy of your calendar content outlives its one delivery. The cost: now and then an agent reads twice, a lost answer still shows as released, and a permission for one request may have to be given again. | OD17 is answered: a held result is purged at its release, in the same commit that records the release. If the answer is then lost (a full writer queue, a broken connection), or the client cancels the call just after the release, the result is gone, the history shows it as released, and the agent reads again (OP13, B.2). Under a permission for one request that permission is then used up (B.8.4) |
| NOV30-READ-RULES | "OD11: Today no calendar content can reach an agent. To let agents read, the rules change. A read is checked and carried out like a change, and its result is held (kept by the broker until the agent fetches it). A second call releases it, with its own fresh check against a permission still in force. A permission for one read stays in force, and shows in your list, until its result is released or deleted, at most 24 hours; you can revoke it. Only the broker's own reads (still checked) and an agent's fetch of the id and revision of its own change need no permission; that fetch is asked separately. The exact wording comes with that step's pull request, and your merge approves it. Do you accept?" | Accept: Agents can list calendars, check free time and read events, and every release is checked fresh against your permissions. A one-read permission stays visible and counts toward your records' budget for up to 24 hours. | OD11 is answered: the rules the question described are accepted; they are the amendments of W04 D17, D18, D33 and of the meaning of "used" in section B of the design (B.6, B.7). A permit with no grant is accepted only for the broker's own reads and for the release of an agent's own change's outcome (OD15), and a one-request read permission lasts until its result is released or purged. Nothing is applied to the W04 design by this record: the exact wording is written in the pull request of step P5, and merging that pull request is his approval of the wording |
| NOV30-OWN-OUTCOME | "OD15: When an agent creates, changes or deletes an event, it can afterwards fetch the outcome of its own change: the event's id and revision number, with no title and no time. By default it can fetch this as often as it asks, even after you revoke all its permissions. It cannot while the agent is paused, the account is disconnected or the calendar is deselected, nor after you remove the agent. The agent needs the id to update or delete what it made. Do you accept that revoking every permission does not stop this?" | Allow it: The agent keeps the ids of events it made, so with a later permission it can update or delete them. It learns nothing about your calendar beyond its own actions. | OD15 is answered: after he revokes every permission of an agent, the agent can still fetch the outcome of its own change, the event's id and revision with no title and no time, as often as it asks (BD11, lift c of B.6). It cannot while the agent is paused, the account is disconnected or the calendar is deselected, nor after the agent is removed |
| NOV30-NOT-READY | "OD18: The rule checker (the Isabelle prover that checks every agent action against your rules) needs time to start and can be missing. Today an agent call made then is recorded and ends at once as undecided. The new rule: such a call is refused with "The rule checker is not ready. Nothing was recorded. Try again later." and nothing goes into your history. A request already open when its check is due still ends undecided. A debug build's stand-in checker counts as ready. The exact wording comes with that step's pull request, and your merge approves it. Do you accept this change?" | Refuse, record nothing: The agent is told to try again later, and your history holds no requests that could never be checked. The cost: these refused attempts leave no trace in your history. | OD18 is answered: the amendment of W04 D14 (E.1.9, B.10) is accepted as the question described it. While no rule checker is attached or it is not ready, a call that would create a request is refused `prover_unavailable` and nothing is recorded; a request already open when its proof is due still ends `undecided`. Nothing is applied to the W04 design by this record: the wording is written in the pull request of step P5, and merging that pull request is his approval of the wording |
| NOV30-PRACTICE-TEXT | "OD9: The practice calendar lives in memory in test builds, so nothing real changes. Today only the built-in demo agent can use it. On 17 November you said a real agent may use it too, in test builds only. The design: a test build with the test store key and the rule checker (Isabelle, which proves each action against your rules) is a practice run, with no extra switch. A shortcut that handed event details straight to the rule checker is removed, so the broker reads events the way it will from Google. Screens and agent are told it is practice. Release builds never get it, and it never runs with Google. Do you accept?" | Accept: A real agent can try the whole channel on the practice calendar before Google is connected, and no guard is removed. It proves the wiring only: the test with real clients still needs Google. Your merge of each pull request approves its wording. | OD9 is answered: the amendments for the practice mode in E.1.9 of the design are accepted as the question described them. In a debug build, the test key with the Isabelle rule checker and no Google provider is a practice run with no extra switch, a real enrolled agent may use the practice calendar, the shell's observation hook is removed, and screens and agent are told it is practice. Nothing is applied to the W04 design or to `docs/plans/calendar-desktop-prover-wiring-design.md` by this record: the wording is written in the pull request of step P5 (the hook) and of step P6 (the rest), and merging each pull request is his approval of its wording |
| NOV30-ACCOUNT-SPACE | "OD4: Each Google account you connect reserves 96 KiB of the 720 KiB that holds all your records in Fabric (accounts, agents, permissions, profiles, guest lists), because the app must load them in one piece. So at most 7 accounts fit with nothing else, fewer as your other records grow, and none beside one guest list at its largest size. A connect past the limit is refused, the space counts against adding agents and permissions too, and a disconnected account keeps its space. By default there is no fixed account count, only this space limit. Accept it?" | Space limit only: Accounts are limited only by space: up to 7 with nothing else, fewer as your other records grow. Each account can hold about 250 calendars; one with more cannot load its calendar list. | OD4 is answered: there is no fixed count of Google accounts. Every account counts at `ACCOUNT_RESERVE_BYTES` (96 KiB) into the 720 KiB budget of the owner's records, a connect past it is refused, and no command gives an account's reserve back (P10, D.11). So at most 7 accounts fit with no other records, none beside a recipient set at the schema's maximum, and an account with more than about 250 calendars cannot load its calendar list |
| NOV30-STORE-TEXT-REST | "OD20: The store design gets new text for how changes are carried out. A check holds only while nothing changed since: no pause, no revocation, no sign-in, calendar list or selection, and the event as Fabric last read it unchanged. A change Google confirms is recorded as done; a delete is confirmed by reading the event once. When Google gives no usable answer, Fabric reads the event back after 10 seconds, also after a restart. Each Google account takes 96 KiB of the 720 KiB budget for your records, and a connect past it is refused. The exact wording comes with each step's pull request, and your merge approves it. Do you accept?" | Accept: These rules are written into the store design as built. How many accounts you may connect, and what happens when Google's answer differs from what you approved, are asked separately; the account text follows that answer. | OD20 is answered in its remaining part: the amendments of D.15 other than D27 (W04 5.6 twice, 5.7, 5.8, D38 and R24) are accepted as the question described them; D38 and R24 follow OD4, and the text of 5.7 for a differing result follows OD25. Nothing is applied to the W04 design by this record: the wording of 5.6, 5.7 and 5.8 is written in the pull request of step P5 and that of D38 and R24 in the pull request of step P7b, and merging each pull request is his approval of its wording. With this answer every part of OD20 is answered (the A.3 part on 2026-11-22, NOV22-STORE-TEXT) |
| NOV30-LATE-CREATE | "OD6: When Fabric cannot tell whether Google made a new event, it reads twice, at least 60 seconds apart. If both reads find nothing, the request ends as not found. Google can still finish it later, and if the agent asks again you get two events. Changes and deletes are protected by Google's version check; a new event has none. By default Fabric keeps the id it chose for the first event on record; if that event appears later, it is marked as made by Fabric and shown to you, so you can remove it. You are also told: a delete that Google made, with the event then restored before Fabric's first check, also ends as not found. Accept this risk?" | Accept the risk: Fabric keeps the first event's id and shows you that event if it appears later. A second event can still be made, and you remove it yourself. | OD6 is answered: the residual risk is accepted with the mitigation of OP12. A create whose outcome was unknown ends absent when two reads at least 60 seconds apart find nothing; its reserved event id stays on record, and a later observe or read that finds the event records it as made by Fabric and shows it to him (D.7.3, OQ-D1). A second event can still be made, and he removes it himself |
| NOV30-GOOGLE-NAMES | "OD12: The broker reads only a fixed list of setting names at start and stops on any other, so a misspelt name is an error. The Google step adds two: the path of the Google client file, in every build, and a port for the fake Google used in tests, in debug builds with the test key only (the fixed developer key used instead of the Keychain). The broker also refuses to start with the test key, the Isabelle rule checker and Google together, so a practice run never reaches real Google. The exact wording comes with that step's pull request, and your merge approves it. Accept?" | Accept: The two Google names are added, any other name still stops the broker, and practice runs never meet Google. The live run on Google then cannot use the test key, which is asked separately. | OD12 is answered: the amendment of W04 D27 is accepted as the question described it. The broker's fixed list of setting names gains the two names of CO10 (D.13), the path of the Google client file in every build and the port of the fake Google in debug builds with the test key only, and the broker refuses the test key, Isabelle and Google together (ED2). Nothing is applied to the W04 design by this record: the wording is written in the pull request of step P7b, and merging that pull request is his approval of the wording |
| NOV30-AGENT-APPROVAL | "OD8: When you approve a new agent, the same click gives it a standing permission to list your calendars. The approval step is all you see of it. By default the step tells you five things: the agent's lists then need no approval each time, while your profile lets agents see calendar names, until you revoke it or remove the agent; where the AI client you named usually sends data, and that Fabric Calendar cannot check this; that it covers calendars you select and accounts you connect later; that a list shows each account, calendar names, access and which is Agent Drafts, and no events; and that you can revoke it alone. Should the step tell you all five?" | All five: You see the full reach of the standing permission before you approve. The approval step is longer to read. | OD8 is answered: the approval step of a new agent tells him all five things of the row (SR-4): that the agent's calendar lists then need no approval each time, while his profile allows listing, until he revokes that permission or removes the agent; where the client he named usually sends data, and that Fabric Calendar cannot check this (OPC9); that the permission covers calendars he selects and accounts he connects later; what a calendar list holds (each account, the calendars' names, their access and which is Agent Drafts, and no events); and that he can revoke this permission alone. The screens session builds it before step P6 merges |
| NOV30-AGENT-CHANNEL | "OD19: The design of the broker's store and core must change for the channel agents connect through. In a release build an agent starts a session only after its bridge proves it holds the agent's key and you approved the agent. Test builds keep a shortcut for the built-in demo agent. A new folder holds the local socket agents connect to, and the broker checks on every connection that the connecting program runs as your Mac user. An agent may start at most 6 sessions a minute and is told to wait past that. Removing an agent ends its session. Your command list grows from 13 to the 21 of the new contract; this step builds add, approve and remove agent and the setup text. Do you accept?" | Accept: The agent channel is built as designed. The exact wording comes with the pull request that builds the channel, and your merge approves it. | OD19 is answered: the amendments of C.12 (W04 D25, D11, D28, L2, 5.5 and 6.1) are accepted as the question described them. In a release build a session opens only after the bridge proves the agent's key and he approved the agent, at most 6 per agent per minute; the debug shortcut stays for the synthetic agent; the agent socket in `<data_dir>/run` checks the peer's user id on every connection; removing an agent ends its session; the owner methods grow from 13 to 21. Nothing is applied to the W04 design by this record: the wording is written in the pull request of step P6, and merging that pull request is his approval of the wording |
| NOV30-DEPENDENCIES | "OD21: The broker program needs two new code libraries. The first, nix, lets the broker check that each program connecting to its local socket runs as your Mac user. Rust's standard library has no stable call for this, and the project forbids unsafe low-level code. It is used on Mac and Linux only, with two of its features, and brings one small build helper, cfg_aliases. The second is the bridge's own library, so the broker uses the bridge's one function to write the setup text you paste into an agent's client. Do you accept both?" | Accept both: The user check on the socket and the setup text are built as designed. If the bridge library proves heavy, its one function moves into a small library of its own. | OD21 is answered: the broker binary gains two dependencies, `nix` (unix only, features `user` and `socket`, with `cfg_aliases`) for the peer's user id, and the bridge's library `fabric-mcp-bridge` for `config_text` (OPC1, OPC2). If the bridge library proves heavy, its one function moves into a small library of its own, as the chosen option said |
| NOV30-RESIDUALS | "OD22: You are told five limits of version 1 with no alternative: another program's key can show the same pairing code as your agent's before you look, and you would approve it; other software running as you can use an agent's key; a program that knows a waiting agent's id can, by 20 key changes, force you to remove and add it again; a deleted read result stays in old database pages until the next cleanup; a Mac short name over 18 bytes stops agents connecting to the installed app. Three defaults are your choice: setup text (what you paste into an agent's app) only for Fabric in /Applications, wrong agent keys only in the audit log, no warning at a disconnect. Keep all three, or which do you want changed?" | Keep all three: The setup text works only for Fabric in /Applications, repeated wrong keys show only in the audit log, and a disconnect gives no warning. Nothing more is built. | OD22 is answered: all three defaults stay. He was told, not asked, the five residuals with no alternative in version 1: a pairing code that can collide before he looks (OPC8), same-user software that has the agent's key (OPC9), a forced remove and add after 20 key changes (OPC10), a purged result in older write-ahead-log frames until the next checkpoint (AO4), and no agent channel of the installed application for a short name over 18 bytes (OPC5). His choice was the three defaults, and he kept them: setup text only for Fabric in /Applications, with no `HOME` in the broker's environment (OPC3); repeated wrong keys shown only in the audit log (OPC4); no warning at a disconnect while a change of that account is unknown (D-4) |
| NOV30-RECONNECT | "OD13: When you press "Sign in again" on a Google account that is already connected, the account shows as waiting for consent, the same state as a first connect. It stays so until you finish signing in, cancel, or Fabric stops waiting (at most 455 seconds, about 7.5 minutes). Meanwhile no agent can use that account. If the sign-in does not succeed, the account is no longer connected and its old sign-in is deleted, so you sign in again to restore it. The page says this before you press and while it waits, with no countdown. Do you accept this behaviour?" | Accept, page explains: A reconnect looks like a first connect, and the page tells you no agent can use the account until you finish. No change to the contract. | OD13 is answered: when he signs in again on a connected Google account, the account shows `awaiting_consent`, as at a first connect, until the sign-in ends, is cancelled or times out (at most 455 seconds, D.8.6), and no agent can use the account meanwhile. The page says so before he presses and while it waits, with no countdown (OP7). The contract gains no second state |
| NOV30-LIVE-RUN-FORM | "OD23: The first test on real Google accounts (the live run) needs a debug build of Fabric. Practice mode uses a fixed test key for its local data, and Fabric refuses that test key together with a real Google account, so practice and Google never mix. So the live run uses a debug build with its own data folder, set by FABRIC_DESKTOP_DATA_DIR, locked with a key from your Mac's Keychain, and it keeps the test accounts' Google sign-in tokens in your Keychain. Do you accept this setup for the live run?" | Accept this setup: The live run uses a debug build with its own data folder, apart from the practice data. The test accounts' Google refresh tokens are stored in your Keychain on this Mac only. | OD23 is answered: the G2b live run uses a debug build with a Keychain store in its own `FABRIC_DESKTOP_DATA_DIR`, apart from the practice data, and keeps the test accounts' Google refresh tokens in the Keychain of this Mac (ER5, W5-9). It cannot use the test key, because ED2 refuses the test key with Isabelle and Google (OD12) |
| NOV30-DIFFERING-RESULT | "OD25: Sometimes Google makes a change you approved, but the event it sends back differs from what you approved, for example a trimmed description. The same holds when Fabric finds an event it created and its content differs. The design counts the change as made and never sends it again. The request waits for you, you see the event as Google returned it, and you can only mark it as applied. Until the first test on real Google accounts (the live run), every difference waits for you. After it, only the rewrites that run showed keep your meaning are accepted without asking. Do you accept this?" | Wait for me: A changed result always reaches you and is never repeated. Cost: until the live run shows which rewrites Google makes, you resolve each difference by hand, and a real difference you then fix yourself in Google Calendar. | OD25 is answered: when Google applies a change but returns content that differs from what he approved, or Fabric finds the event it created and it differs, the change counts as made and is never sent again (V23; B.14, D.7.1). The request waits for him, shows the event as Google returned it, and can only be resolved as applied (D.7.6). The adapter's list of accepted rewrites is empty until the G2b live run; after it, only the rewrites that run showed keep his meaning are accepted without asking |
| NOV30-EVENT-SIZE | "OD26: Fabric keeps for good a copy of an event as Google returned it before an agent's change is sent, so your approval card can show it. The copy has a limit: 384 KiB for the event as shown and 1 MiB in all. An event past it, such as one with a very large guest list, cannot be changed through Fabric in version 1. The request ends with a message saying so, nothing is changed, and you make the change in Google Calendar. If the event grows past the limit after its card opened and before the change is sent, the request shows as failed, without that message, and nothing is sent. An agent can still read such an event within the usual size limit of a read. Do you accept this limit?" | Accept the limit: Very large events are refused with a clear message and nothing changes. Each copy, up to 1 MiB, is kept for good, and your card fits one 1 MiB message from the broker to the app. A test may lower both numbers if the largest card does not fit. | OD26 is answered: the event's view kept as evidence is bounded at `MAX_BEFORE_VIEW_BYTES` (384 KiB) and the whole record at `MAX_EVIDENCE_BYTES` (1 MiB), each kept for good, and an event past the limit cannot be changed through Fabric in version 1: the request ends and says so, and nothing is changed; if the event grows past it between the card and the dispatch, the request ends `undecided` and shows as failed, without that message (D.6.2). The two numbers may be lowered by the frame test of step P5a (`the_largest_request_details_answer_fits_one_frame`), as the chosen option told him, and his answer then holds at the value that test finds |

The options he did not choose were "Allow writing", "Shorter time", "Longer time", "Keep after fetch", "Delete it", "Keep until confirmed", "No results in version 1", "Require a permission", "Record, end undecided", "Demo agent only", "Fixed account count", "Smaller reserve per account", "Hold the steps", "Decide each one yourself", "Allow practice with Google", "Fewer items", "Refuse", "Refuse nix", "Refuse bridge library", "Allow home Applications folder", "Show wrong keys", "Warn before disconnect", "Add a separate state", "Another live run form", "Treat as unknown, re-read", "Accept every difference", "Larger limit" and "Smaller limit". These answers do not cover the three blocks of section A.3 of the design that no decision of its section E.3 names: "ADR-115 D2, the actor" and "ADR-115 D6", which section 15.4 names, and "W04 5.3 step 3", added 2026-11-22 (X3-1). They stay Proposed and are his to approve with the pull request of step P3. They do not cover OD10 and OD14, which stay open. A sentence that a question told him without asking (in OD3, OD6, OD13 and OD22) is recorded as a statement, not as his choice. In OD18 the sentence that a debug build's stand-in checker counts as ready is the lead's ruling of 2026-11-17 (I.3 B-8 of the design): it was told to him and is not part of what he chose. In three places the question he was shown differed from the design's own row in section E.3, and the question's text is what he answered. For OD15, pausing the agent, disconnecting the account and deselecting the calendar block the fetch only while they last (BD11, B.5.4), where the row said "until you pause or remove it, disconnect the account or deselect the calendar". For OD6, he was told that a delete Google made, with the event then restored before Fabric's first check, also ends as not found (D.7.3); the row left this out. For OD13, he was told that a reconnect that does not succeed leaves the account not connected and deletes its old sign-in (D.8.2); the row left this out. The design's rows are brought in line with the questions in the same pull request as this record. The design these decisions belong to is `docs/plans/calendar-desktop-phase2-design.md` (its section E.3), brought into main by pull request 43.

## 16. Copyable handoff instruction for an implementation agent

> Implement Fabric Calendar Desktop from this plan in https://github.com/aregm/fabric starting from the `main` commit that records the G0 decisions. First record the exact commit and read this complete plan, the companion build audit, applicable AGENTS.md files, and the architecture skill if available. Preserve user changes. Read the G0 decision record (section 15.1) and confirm your assigned work package before modifying implementation. Build the Tauri application chosen at G0: static HTML and CSS with a small vanilla TypeScript layer and no component framework, a Tauri host that launches the Rust broker as a child over private pipes, and no FFI. Support real personal Google Calendar reads, existing-calendar edits and invitations, with live Isabelle proofs for every action, explicit scoped consent, durable audit/recovery, and advisory global time/buffer warnings. All of Claude Desktop MCP, Claude Code MCP, Codex desktop, and embedded Ollama must pass release acceptance. Keep provider credentials and owner commands out of agent adapters. Work only in the declared package scope, implement the shared contract fixtures, and preserve demo semantics. Report changed files, actual build/test commands and results, proof/provider evidence where applicable, unresolved choices, and limitations. Never substitute mocks for a live release gate, broaden authority to make a test pass, or assume an unrecorded product decision. G0 authorizes all work packages up to G5 under the conditions in section 15.1; begin implementation only when assigned a package, on one branch and pull request per package.

## 17. Technical references

These links support API/framework mechanics. The behavior above is self-contained; implementations should recheck the specific pinned SDK/client versions.

- [Apple SwiftUI](https://developer.apple.com/documentation/swiftui): native declarative views and controls; the plan's original recommendation, not taken at G0.
- [Tauri frontend configuration](https://v2.tauri.app/start/frontend/): the web-frontend form chosen at G0.
- [egui upstream](https://github.com/emilk/egui): alternative Rust GUI form.
- [Google desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app): public clients, PKCE, browser/redirect and installed-app authorization limits.
- [Google token lifecycle](https://developers.google.com/identity/protocols/oauth2#expiration): token expiration/revocation and testing-mode considerations.
- [Google OpenID Connect](https://developers.google.com/identity/openid-connect/openid-connect): verified provider account identity.
- [Calendar scopes](https://developers.google.com/workspace/calendar/api/auth): scope selection and verification requirements.
- [Calendar insert](https://developers.google.com/workspace/calendar/api/v3/reference/events/insert), [conditional modifications](https://developers.google.com/workspace/calendar/api/guides/version-resources), [update](https://developers.google.com/workspace/calendar/api/v3/reference/events/update): event IDs, notification controls, etags and exact updates.
- [Calendar incremental synchronization](https://developers.google.com/workspace/calendar/api/guides/sync): optional future persisted replica mechanics; checkpoint resync must preserve audit evidence.
- [MCP transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports): stdio and transport semantics.
- [Claude Desktop local MCP](https://support.claude.com/en/articles/10949351-getting-started-with-local-mcp-servers-on-claude-desktop), [Claude Code MCP](https://code.claude.com/docs/en/mcp), [Codex MCP](https://developers.openai.com/codex/mcp): client configuration entrypoints to validate against release versions.
- [Ollama tool calling](https://docs.ollama.com/capabilities/tool-calling): local agent tool loop mechanics.
- [Apple notarization](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution): external macOS distribution mechanics.
- [Pinned Isabelle installation guidance](https://isabelle.in.tum.de/website-Isabelle2025-2/installation.html): platform and unsigned-distribution considerations.
