# CD-W05 design: the Google Calendar provider

**What this is.** The design of work package `CD-W05` of the Calendar Desktop plan: sign-in to Google, token
storage, the Calendar calls, recovery after an unknown outcome, and what the store, the core and the contract must
gain so that the adapter can be attached. Phase 1 builds the adapter as a crate of its own
(`crates/fabric-google-calendar`) and a fake Google server for its tests (`crates/fabric-google-fake`). Phase 1
makes no real Google call, touches no Keychain and edits no other crate.

**How code comments cite it.** In those two crates a number such as `(6.7)` or `section 3.5` names a section of this
document, `PDn` a decision of section 0, `FAn` an assumption of the fake (14.3), `LVn` a check only a live run can
make (15.3), and `g01`, `f01` the tests of section 15. Requests to other owners are `POn` (the provider port), `STn`
(the store), `COn` (the core), `V3-n` (the contract) and `THn` (the rule theory). `RKn` are risks and `OQn` the
owner's questions (section 18).

**Who decides.** Every `OQn` is the owner's; the code runs on the default written after it. The plan and the
contract win wherever they differ from this document. Sections 9 to 13 are requests: their owners decide the form,
and the lead writes the store design. Sections 8 and 6.9 are proposed to the owner as ADR-111 (Proposed), sections
6.6 to 7 as ADR-113 (Proposed).

Date 2026-11-17. Status: **Proposed**. Sections 2 to 8, 14 and 15 describe phase 1 as built. Three independent
readers went through the first draft before anything was built (18.4), and two more read the code (15.4).

Abbreviations (paths relative to the repository root):

| Short | Means |
|---|---|
| PLAN | `docs/plans/calendar-desktop-plan.md` |
| W04 | `docs/plans/calendar-desktop-w04-design.md` (the store and the core, as built) |
| PW | `docs/plans/calendar-desktop-prover-wiring-design.md` |
| RUNBOOK | `docs/plans/calendar-desktop-google-runbook.md` (the owner's Google setup; merged with pull request 33, followed up in pull request 37) |
| CR | `contracts/desktop/v1/README.md` (the contract, schema version 2) |
| THEORY | `isabelle/Fabric_Broker/Fabric_Broker.thy` |
| PORTS | `crates/fabric-broker-core/src/ports.rs` |
| GC | `crates/fabric-google-calendar/` |
| FAKE | `crates/fabric-google-fake/` |
| G-DOC | Google's documentation as read on 2026-11-17; appendix A lists the pages and what each states |

---------------------------------------------------------------------------------------------------------------------

## 0. Decisions

| # | Topic | Chosen | Why |
|---|---|---|---|
| PD1 | Crates | `crates/fabric-google-calendar` (the adapter) and `crates/fabric-google-fake` (a test double, only ever a dev-dependency). In phase 1 the adapter depends on the contract crate only, not on the core. In phase 2 it depends on the core for the port, and names the core nowhere but in its two port modules (2.1, 18.8) | PLAN 13 names the adapter crate. In phase 1 the port it must implement did not exist (section 10); a half implementation of the old `Provider` would have been thrown away. |
| PD2 | No Cargo features, no test seam in release | The endpoints are Google's fixed hosts. A loopback endpoint set exists only under `cfg(debug_assertions)`, only for `127.0.0.1`, and a broker may use it only with the test key source | W04 D11: CI builds with `--all-features`; a release broker can never be pointed at another host, and a debug broker with real tokens cannot either. |
| PD3 | HTTP client | `reqwest` 0.13, blocking, no default features; TLS through the operating system (`native-tls`) on macOS and Windows only; HTTP/1.1, a connection of its own per request, no redirects, no proxy, no compression, a deadline on every call. Behind one private module (`http`), so the choice can change without touching callers | It is already locked for the demo with the same TLS split, so the lock file gains no HTTP crate. Workers are threads (W04 5.1), so the calls are blocking. Open: OQ7. |
| PD4 | The identity token is checked in full | Signature (RS256, key by `kid` from Google's key set), issuer, audience, expiry, issue time, nonce, subject. Verification only, with the RustCrypto `rsa` crate | PLAN 10.1 asks for the signature. G-DOC allows skipping it for a token read straight from Google over TLS; the plan is stricter and wins. Open: OQ6. |
| PD5 | One sign-in at a time | A new `connect_google` ends a sign-in that is still waiting (`cancelled`) | One loopback listener, one verifier in memory, nothing to mix up. OQ12 is settled: fail closed (owner decision OD13, PLAN 15.5). |
| PD6 | The loopback listener | `127.0.0.1` on a port the system picks; redirect `http://127.0.0.1:<port>`; lives at most 300 s; only time, a supersede, or the one request with the right `state` ends it; a fixed page, nothing echoed | PLAN 10.1 (bounded lifetime, single use). G-DOC: loopback is the supported redirect for desktop apps. Open: OQ2. |
| PD7 | The broker opens the browser | `/usr/bin/open <url>`, one argument, built by the adapter. The page never sees the address | The contract's `connect_google` result carries no address, and the webview keeps no capability to open one (PLAN 4.3). Open: OQ10; RK12; LV10. |
| PD8 | A partial grant keeps no token | A missing permission: nothing is stored; state `partial_grant` | PLAN 14: no false connected state. G-DOC: installed apps cannot add scopes later, so the next attempt starts from zero anyway. Open: OQ3. |
| PD9 | More permission than asked is refused | A token whose scopes go beyond the five requested ones is not stored | PLAN 10.2: never the blanket or the ACL scope. The broker must not hold more than it shows. |
| PD10 | Identity is the subject | An account is its Google subject (`sub`); one record per subject, for good. Its verified address is required, so the owner sees what connected, but it is display only. Reconnecting an account under another subject, and adding a subject that a record already has, are `account_mismatch` | PLAN 10.1, S01; G-DOC: `sub` is "never reused", the address "could change". |
| PD11 | Only the refresh token is stored | In the token store, one item per account. Access tokens live in memory. Client secret, verifier, state, nonce and codes are never written anywhere | The least that survives a restart. A backup of the store holds no token (W04 3.6). |
| PD12 | Token store | A trait with a Keychain implementation (phase 2, macOS) and an in-memory double (phase 1). The Keychain store takes its service when it is constructed and does not choose it by the build: the broker passes `ai.paracels.fabric.calendar.google`, or `ai.paracels.fabric.calendar.google.debug` for the key source `keychain-debug` (the lead's decision ED14). The account is `refresh-token-v1.<account id>` under either service, this Mac only. With the test key source the broker uses the in-memory double | PLAN 12 (a distinct Keychain service), PLAN 10.1 (never exported to another Mac). A debug run with its own data directory keeps its tokens apart from an installed build's, so its clean-up is "delete every item of the debug service". No session may touch the Keychain. Open: OQ4. |
| PD13 | One changing request per order | A dispatch order makes at most one request that can change Google (POST, PATCH, DELETE). The adapter never sends it twice. Reads before it are allowed | PLAN 5 (a fresh proof per retry): every repeat is a new order from the core. |
| PD14 | Every change of an existing event is conditional | PATCH and DELETE always carry `If-Match` with the one revision the approval names, never a wildcard | PLAN 10.3. A change that can notify therefore cannot be applied twice. |
| PD15 | PATCH, not get-then-PUT | Field edits, attendee changes and answers are PATCH requests with only the approved members | PLAN 10.3 "preserve untouched fields": PATCH cannot drop a field the adapter does not model. LV3 confirms it, with get-then-PUT as the fallback. Open: OQ11. |
| PD16 | A create carries the reserved id and no attendees | `events.insert` with the id the core reserved (26 base32hex digits) and `sendUpdates=none` | PLAN 11; CR 14 item 21. G-DOC: ids are 5 to 1024 characters of `a-v` and `0-9`. |
| PD17 | Transient means it certainly did not happen | Transient is only: nothing was sent, or Google refused before acting (401, a rate limit, a conflict). Every other answer that is not a plain yes or a plain refusal (no answer, an unreadable 2xx, a 5xx) is an unknown outcome and is reconciled, never retried | The core proves each retry afresh on a new observation (CO6). A retry after an attempt that was in fact applied would be judged against the changed event and end as a conflict, or be sent twice. RK15 is the price. |
| PD18 | Outcome classes | Applied, Transient (with Google's wait hint), Rejected (with a contract failure code), NoAnswer; the table is 6.10 | W04 D16 decides waits from these classes. |
| PD19 | No marker in Google | Fabric writes no private property into an event. "Fabric created it" is the store's record of the create, keyed by account, calendar and event id | PLAN 7 ("ownership tracked locally"). A marker on a shared calendar can be forged by anyone who may write there. |
| PD20 | Absence needs two reads | After an unknown outcome a change is "not there" only when two reads at least 60 s apart, the first at least 10 s after the attempt ended, both show that | Google may finish a request after the broker stopped waiting, and "cannot guarantee that ID collisions will be detected at event creation time" (G-DOC). RK3. |
| PD21 | Calendar and account ids | The broker issues `cal-<32 hex>` per pair (account, Google calendar id) and keeps the pair for the life of the account record. Event ids and revisions are Google's, verbatim (the revision is the etag with its quotes) | PW 9.2 item T6, as the contract owner answered it. A Google calendar id is not a contract `id` (it holds `@`). |
| PD22 | Never `primary` | No request uses Google's keyword `primary`; every calendar is named by the id the calendar list returned | PLAN S01: never silently the primary calendar. |
| PD23 | Reads are bounded and never cut silently | A read that does not fit its bounds (2 500 events, 768 KiB of result, 2 000 attendees of one event), or whose attendee list Google cut, fails with "ask for a shorter window". A free/busy answer with an error for any calendar fails as a whole. A calendar list past 250 fails | PLAN 5 R04 bounds a read; a cut answer shown as whole would be a wrong answer. The contract's result has no "incomplete" member (V3-7). |
| PD24 | Fields are cut twice | A read asks Google only for the members the granted fields need (`fields=`), and the adapter builds the result from the granted fields only, whatever Google returned | PLAN 7 (field minimization); the second cut does not depend on the first. |
| PD25 | Texts that do not fit the contract | A title, place or description longer than the contract's bound is cut at the bound. An attendee address the contract cannot hold is left out of a read, but makes an observation fail | A read may show less; a check of who is notified may never miss a recipient. RK8; OQ15. |
| PD26 | A fifth access role | Google's `writerWithoutPrivateAccess` is the contract's `writer_without_private_access` (schema version 3) and is not writable through Fabric | G-DOC: this role sees private events without their details, exactly as `reader` does, and may also write. Until schema version 3 named it the adapter showed it as `reader`. The owner decided that it is read only in version 1 (OD27, PLAN 15.5), so `writable` stays `owner` or `writer`. An unknown role is never read upward (PLAN 2.3: never broaden silently). The cost: such a calendar cannot be changed through Fabric. |
| PD27 | No error text from Google or from a library is shown or stored | Explanations are fixed sentences of the adapter. Google's `reason` is read against a closed list; its `message` is dropped. No error of the HTTP, JSON, URL or RSA library is ever formatted | W04 D37; a server message is untrusted text, and library errors print addresses and values. |
| PD28 | Held read results | Kept in the encrypted store outside the ledger's payload, released only by a `Disclose` proof, purged on release of a one-request read, on disconnect, and after 24 h | W04 D33; CR 8; PLAN 9.2. OQ5 is answered: 24 hours, fetched once (OD3, PLAN 15.5). The lead's store design decides the form (ST4, CO5). |
| PD29 | Every Calendar call has a proof | The provider worker carries out only orders that name the proof that permits them: an agent's fresh permit, or a system proof for the broker's own reads | PLAN 1 and C05. The theory lacks one system action (TH1). OQ9 is answered: "Yes, proven" (OD7, PLAN 15.5). |
| PD30 | ADR-111 and ADR-113 | Written as Proposed with this design | `docs/architecture.md` 19: the broker settles their subjects before `CD-G5`; CD-W04 did the same with ADR-115. |
| PD31 | The account's own entry exists only on its primary calendar | An attendee entry marked `self` is the account's own only on the account's primary calendar. Elsewhere there is no invitation to answer and no own response | G-DOC: `self` marks the calendar the copy is on, not who is signed in. Without this rule Fabric would answer another person's invitation on a calendar that person shared. |
| PD32 | Ids are checked before they reach a URL or a header | An event id must be letters, digits and underscores; a revision one quoted entity tag; a calendar id comes only from the list. Anything else makes no request (5.3) | An agent writes these. `..` as an event id would be folded into the path of another Calendar method, and `If-Match: *` forces a change through. |
| PD33 | Times are read in the calendar's zone | Every events read names the calendar's zone; a view pairs Google's offset with that zone | The offset Google writes follows the zone the request names, not the event's own; pairing it with the event's zone would give times that contradict themselves (6.9). |
| PD34 | A failed sign-in revokes nothing | Tokens of a sign-in that does not end `Connected` are wiped from memory and not revoked. Revocation happens only when the owner asks for it at disconnect | A revocation is taken to end the whole grant of that Google account to the client (FA14), which would end a working account's token. |
| PD35 | One order reads every page | A read order reads all pages inside one deadline and asks the core's `still_allowed` flag before each | PLAN 8 wants authority checked at each page; the lifecycle has no way back from `dispatching` and an authorization is used once, so a page cannot be an attempt. |

---------------------------------------------------------------------------------------------------------------------

## 1. Scope

### 1.1 Phase 1 delivers

1. RUNBOOK (pull request 33, merged; pull request 37 adds to it).
2. This design, ADR-111 and ADR-113 (Proposed).
3. GC: the OAuth code, the token store trait with its in-memory double, the Calendar calls (calendar list,
   free/busy, events get, list, insert, patch, delete), translation between the contract's types and Google's,
   outcome classification, the retry rule and the reconciliation rule as plain functions.
4. FAKE: a Google double that speaks HTTP on `127.0.0.1`, with scripted faults and a request log.
5. Tests of 3 against 4 (section 15). Nothing else is evidence for anything.

### 1.2 Phase 2 (after the broker part of schema version 2 is merged; the lead schedules it)

The port, the store migration, the core's commands and jobs, the Keychain token store, the broker's configuration
and workers (sections 10 to 12, 16). Then the live run with the owner at the Mac, which alone can close `CD-G2b`.

### 1.3 Not in CD-W05

Google People import (its own later package, CD-Q06). Warnings and zone arithmetic (CD-W09). The MCP bridge
(CD-W06). Publishing the Google app and its verification (CD-W11, Q08). A persisted replica of calendars and
incremental sync (PLAN 13: "sync deferred").

---------------------------------------------------------------------------------------------------------------------

## 2. Crates and modules

```
fabric-desktop-contracts  <-  fabric-google-calendar  ->  fabric-broker-core   (phase 2: for the port only, 2.1)
                              fabric-google-fake  (dev-dependency of fabric-google-calendar; later of apps/fabric-broker)
```

GC modules:

| Module | Holds |
|---|---|
| `lib` | The public surface (2.2) |
| `endpoints` | Google's fixed addresses; the loopback set of debug builds (5.1) |
| `http` | The one place that talks HTTP: request, response, deadline, bounds, the nothing-sent and sent-unanswered split (5.2); `ids`, the checks of 5.3, beside it |
| `secret` | `Secret`: a string that is wiped on drop and prints as `[redacted]` |
| `client` | `ClientConfig` and reading Google's client file (3.1) |
| `oauth::{pkce, url, listener, exchange, id_token, scopes, flow}` | Section 3 |
| `tokens` | `TokenStore`, `MemoryTokenStore`, `AccessCache` (section 4) |
| `calendar::{list, freebusy, events, change}` | Section 6 |
| `translate` | Contract types to and from Google's resources; `time` beside it (6.9) |
| `outcome` | Classification of an HTTP result (6.10) and the retry rule (6.11) |
| `reconcile` | The decision after an unknown outcome (section 7), kept as the oracle of the tests |
| `provider` | Phase 2: `GoogleProvider`, the port's `Provider` over `calendar::Google` (18.8) |
| `link` | Phase 2: `GoogleLink`, the port's `AccountLink`, with its registry of running and superseded sign-ins (18.8) |
| `keychain` | Phase 2, macOS only: `KeychainTokenStore` (section 4) |

FAKE modules: `server` (a small HTTP/1.1 server on `std::net`), `state`, `oauth`, `calendar`, `faults`, `log`,
`keys` (a fixed RSA test key, written as numbers, not as a PEM file).

### 2.1 Dependencies

GC: the contract crate, `serde`, `serde_json`, `sha2`, `base64`, `getrandom`, `zeroize`, `reqwest` (PD3), `rsa`
(PD4, verification only); in phase 2 also `fabric-broker-core`, for the port, and on macOS `security-framework`, for
the Keychain (both were locked already). Dev: FAKE. FAKE: `serde_json`, `sha2`, `base64`, `rsa` (signing with the
test key). `reqwest`, `base64`, `getrandom` and `zeroize` are locked already. `rsa` is new: it brings about fourteen
crates the lock file did not have (its big-integer and encoding crates) and second versions of eleven it had
(`sha2`, `digest`, `pkcs8`, `spki`, `der`, `signature` and their base crates), because `rsa` 0.10 uses the newer
generation of them. The blocking client of `reqwest` adds `futures-io` and `futures-sink`. This is the cost of PD4
(OQ6).

Forbidden, checked by `crates/fabric-google-calendar/tests/fitness.rs` (a manifest scan, as W04 section 2):

| Crate | Must not depend on |
|---|---|
| GC | as a dependency of its own: `fabric-storage`, `fabric-policy`, `fabric-broker-policy`, `fabric-token`, `fabric-demo`, `fabric-core`, Tauri, FAKE outside `[dev-dependencies]` |
| every workspace member | FAKE outside `[dev-dependencies]` |
| FAKE | every `fabric-*` crate except the contract crate |

The dependency on the core brings the store crate into the adapter's build, because the port's file re-exports a
few stored enums (`Notification`, `ConnectProblem`, `AuthLostCause`, `ObservedEvent`, `SystemAction`). The lead
ruled on 2026-12-07 that this is accepted, and what this section protects stays true in this form: the adapter
opens no store and names no type of the store crate except through `fabric_broker_core::ports`. The same test
file checks it with three scans of the adapter's sources: no file names `fabric_storage`; every mention of
`fabric_broker_core` is `fabric_broker_core::ports`; and only the modules `provider` and `link` mention it at
all, so the rest of the adapter stays free of the core.

Platforms: both crates build and test on macOS, Linux and Windows. TLS is linked on macOS and Windows only; on
Linux GC can reach only the loopback double, which is all a test needs (the broker is a macOS product).

### 2.2 Public surface of GC (phase 1)

- `ClientConfig`, `Endpoints`, `Clock` (`SystemClock`), `Secret`.
- `oauth::Flow::new(transport, client, clock)`, `Flow::start(ConnectJob) -> PendingFlow` and
  `PendingFlow::wait(browser, store, cache) -> ConnectOutcome` (3.2), with `Flow::supersede_latest`,
  `Flow::supersede(generation)` and `PendingFlow::generation` (3.3); `oauth::GoogleAccess`, which gives a call its
  access token (3.8); `oauth::revoke`; `BrowserOpener` (a recording double in debug builds; `SystemBrowser` comes
  in phase 2).
- `tokens::{TokenStore, MemoryTokenStore, TokenStoreError, AccessCache, AccessTokens}` and `forget`.
- `calendar::Google::new(transport, access tokens)` with `list_calendars`, `free_busy`, `read_events`,
  `observe`, `change`, `reconcile_read`. `CalendarTarget` names a calendar for them (6.4).
- `outcome::{ChangeOutcome, ReadFailure, RetryPolicy, RetryDecision, next_attempt}`.
- `reconcile::{Effect, ReadBack, Verdict, decide, earliest_read_ms}`.
- No function takes an address, a path or a header from its caller. Callers pass typed ids and contract values
  (PLAN 10.2: never an arbitrary Google URL).

Phase 2 adds (18.8):

- `GoogleProvider::new(transport, access tokens)` and `GoogleProvider::over(&LinkParts)`, which implement the
  port's `Provider`; `GoogleProvider::read_while`.
- `GoogleLink::handles(LinkParts, browser)`, which gives the two handles that implement the port's
  `AccountLink`; `QuitMark`; `token_ref(account)`.
- `Deadline`, the bound of an order: Unix milliseconds on the transport's clock, or a monotonic instant.
- `CalendarListing`, the answer of `list_calendars`; `translate::access_text`.
- On macOS: `KeychainTokenStore::with_service(service)` and `SystemBrowser::new(endpoints)` (3.2.1).

---------------------------------------------------------------------------------------------------------------------

## 3. Sign-in (OAuth 2.0 for a desktop app, with OpenID Connect)

### 3.1 The client

`ClientConfig { client_id, client_secret: Secret }`. `ClientConfig::from_file(path)` reads the file Google's console
gives for a Desktop app client: a JSON object whose member `installed` holds `client_id` and `client_secret`. Both
are required. Every other member, `redirect_uris` among them, is ignored and never used. Any other shape is an
error that names the path and nothing of the content.

Only a regular file is read (added 2026-12-10; asked by the lead after its review of the binary). A path that
names anything else, a directory, a device or a FIFO, is refused as unreadable, as a path that cannot be opened
is. A FIFO would make the open wait until someone writes to it, and the broker reads the client file at its
start, before its store opens: the start would hang and not refuse. A symbolic link to a regular file is
followed. What stays: a path replaced by a FIFO between the check and the open still blocks. The path is the
owner's own configuration, and nothing in the product replaces it.

The adapter sends the secret in the token and refresh requests. G-DOC marks it optional and calls a desktop client
public, but reports from developers say Google refuses a Desktop app client without it; whether it can be left out
is LV2. Where the broker gets the path is CO10. The secret of a desktop client is not a security boundary (PLAN
10.1); it is still never logged, never in an error, never in the store.

### 3.2 The flow

```
owner: connect_google ──> core: account awaiting_consent (commit, notice, answer)
                           └─> job Connect(account, expected subject or the subjects already connected) ──> adapter
adapter: verifier, state, nonce (32 random bytes each, base64url, 43 characters)
         listener on 127.0.0.1:<port>          (3.3)
         browser <── authorization address     (3.2.1)
                 ... the person signs in and decides, in the system browser ...
listener <── GET /?state=..&code=..   or   ?state=..&error=..
adapter: code + verifier ──> token endpoint    (3.4)
         granted scopes                        (3.6)
         identity token checks                 (3.5)
         subject against what the job named    (3.7)
         refresh token ──> token store         (section 4)
         ConnectOutcome ──> core ──> account state (3.7)
```

Nothing is written to the token store before every check has passed. The scopes are judged before the identity
token: a person who unticked the address leaves the token without one, and that must read as a partial grant, not
as a failed identity check.

**3.2.1 The authorization address.** `https://accounts.google.com/o/oauth2/v2/auth` with exactly these parameters:

| Parameter | Value |
|---|---|
| `client_id` | from the client file |
| `redirect_uri` | `http://127.0.0.1:<port>` (no path) |
| `response_type` | `code` |
| `scope` | `openid email https://www.googleapis.com/auth/calendar.calendarlist.readonly https://www.googleapis.com/auth/calendar.freebusy https://www.googleapis.com/auth/calendar.events` |
| `code_challenge` | base64url of SHA-256 of the verifier |
| `code_challenge_method` | `S256` |
| `state` | the state |
| `nonce` | the nonce |
| `prompt` | `select_account`, only for a new account |
| `login_hint` | the stored subject, only when reconnecting a known account (G-DOC: an address or a `sub`; the subject keeps the address out of the URL) |

The address is opened with `BrowserOpener::open`. `SystemBrowser` (macOS) runs `/usr/bin/open` with that one
argument and refuses any address that does not start with the authorization endpoint of its `Endpoints`. As
built: `SystemBrowser::new(endpoints)` is the only way to make one, and it is given the endpoint set of the link.
It starts `/usr/bin/open` only for an address that is the text of that set's authorization endpoint followed by
`?`. The text is compared as it is: no letter is folded and nothing is parsed. For any other address it starts no
process, and the flow ends `Cancelled(BrowserNotOpened)`. A browser made with a set that is not the link's
therefore opens nothing, and every sign-in ends that way. (The check was built on 2026-12-08. Until then it stood in this
text and not in the code; the step P7b session's reading found that. Nothing was wrong meanwhile: one function
builds the address and one place hands it to the opener.) If the
browser cannot be started the flow ends `Cancelled(BrowserNotOpened)`. Sign-in never happens in the app's webview
(PLAN 10.1). The address, with state, nonce and challenge, is an argument of a process and so visible to other
programs of the same user while `open` runs (RK12, LV10); the verifier never leaves the broker's memory.

**3.2.2 Results.** `ConnectOutcome` is one of:

| Outcome | When |
|---|---|
| `Connected { subject, email, scopes, refresh_token_ends_at }` | Everything below held and the refresh token is in the token store |
| `ConsentDenied` | The callback carried `error=access_denied` |
| `PartialGrant { missing }` | The token lacks the address scope or one of the three calendar scopes (PD8) |
| `AccountMismatch` | A reconnect signed in as another subject, or a new connect as a subject already connected (3.7) |
| `Cancelled(reason)` | `TimedOut`, `Superseded` (PD5, or the broker quits), `BrowserNotOpened`, `GoogleError` (any other `error`, or an issuer other than Google's in the callback), `ClientRejected` (Google does not accept the client: `invalid_client`, `unauthorized_client`), `Network` (the token or key request failed), `IdentityCheckFailed` (3.5), `UnexpectedScope` (PD9), `NoRefreshToken`, `TokenStore` |

`IdentityCheckFailed` and `TokenStore` carry a fixed label of what failed. A flow that cannot open its listener
or get random bytes from the system ends `Cancelled(Network)`. A token answer that did not arrive, or is not
JSON, is `Network`; one that is readable and of the wrong shape, or of another token type, is `GoogleError`.

A flow that ends in anything but `Connected` stores nothing, and wipes from memory whatever Google issued. It does
**not** ask Google to revoke: as far as is known a revocation ends the whole grant of that person to this client,
and that would end the working token of an account that is already connected (FA14, LV5). Tokens that were issued
and wiped are held by nobody and age out at Google.

### 3.3 The loopback listener

- Binds `127.0.0.1:0`, IPv4 only, never another interface.
- Lives at most 300 s from `Flow::start`, on the adapter's clock and on a clock that cannot be set back,
  whichever ends first, or until the flow is superseded (a flag it reads at least every 250 ms). Starting a flow
  supersedes the one before it (PD5), and a superseded flow never deletes what a later flow stored.
- A flow is superseded by a new start, by `Flow::supersede(generation)`, which names one flow by
  `PendingFlow::generation()` and never another, or by `Flow::supersede_latest()`. The broker uses the first
  two only: a new connect and a quit are supersedes by generation, sent as jobs of its second worker (18.7
  point 5). `supersede_latest` stays for a caller that runs one flow at a time, and for the tests. Each takes
  the lock under which a flow makes its last check and writes the token store. So once a supersede has answered
  `true`, that flow ends `Cancelled(Superseded)` and writes neither the token store nor the access cache; when the
  flow had already ended, written or not, the answer is `false`. `start` only prepares a flow; `wait` opens the
  browser, after its first check for a supersede. So a flow superseded before `wait` ends at once: no browser
  opens, no listener runs and no token request is made (18.7 point 5).
  Nothing else ends it without a result: no number of wrong requests does, so that neither another local program
  nor a web page can end a sign-in by sending requests.
- Serves up to 8 connections at once; a ninth waits. Each has 2 s to send its request head of at most 8 KiB. No
  body is read. (A browser opens connections it does not use; one slot would let any of them delay the callback.)
- Accepts only `GET` with the path `/` and a `Host` of `127.0.0.1:<port>` (a guard against a web page that rebinds
  a name to the loopback address). Any other method, path or host is answered 400 or 404 (`/favicon.ico`: 404).
- A request for `/` must carry `state` exactly once. It is compared with the flow's state in constant time. A wrong
  or missing state is answered 400 and does not end the flow.
- The first request with the right state ends the listener, whatever else it carries: `code` exactly once, or
  `error` exactly once; both or neither is `Cancelled(GoogleError)`. An `iss` parameter, when present, must be
  `https://accounts.google.com` (G-DOC: Google always sends it, RFC 9207); another value is
  `Cancelled(GoogleError)`. Every other parameter (`scope`, `authuser`, `prompt`, `hd`, `error_description`, ...) is
  ignored and dropped. The listener closes before the token request is made, so a code can be presented once.
- The answer is one fixed page: "You can close this window and return to Fabric Calendar." No parameter is echoed.
  Headers: `Cache-Control: no-store`, `Content-Type: text/html; charset=utf-8`, `Connection: close`.

### 3.4 The token request

`POST https://oauth2.googleapis.com/token`, form encoded: `grant_type=authorization_code`, `code`, `code_verifier`,
`client_id`, `client_secret`, `redirect_uri` (the same string as in 3.2.1). One attempt, 30 s. It is not repeated: a
code is single use, and a request that may have reached Google has used it.

The answer must be JSON with `access_token`, `expires_in`, `token_type` equal to `Bearer` without regard to case,
`scope`, `id_token` and `refresh_token`. `expires_in` is held to 60 to 86 400 s. `refresh_token_expires_in`, when
present (G-DOC: time-based access), gives the time the connection ends; it is passed on so the owner can be shown
it (ST1). Unknown members are ignored (G-DOC). A missing `refresh_token` is `Cancelled(NoRefreshToken)`; G-DOC says
installed apps always get one. An error answer is `Cancelled(ClientRejected)` for `invalid_client` and
`unauthorized_client`, otherwise `Cancelled(GoogleError)`; its `error_description` is dropped.

### 3.5 The identity token

The `id_token` is a JWT. Every check must hold; a failure is `Cancelled(IdentityCheckFailed)` and the reason is a
fixed label, never a part of the token.

1. Three base64url parts; the whole token is at most 16 KiB. Header and payload are JSON objects, read by a strict
   reader that refuses a member that appears twice.
2. Header `alg` is exactly `RS256`. `none`, `HS256` and every other value are refused before any key is looked at.
   A header with `crit` is refused. `jku`, `jwk`, `x5u` and `x5c` are never used: the key comes from 3 only.
3. Header `kid` is present and names a key of Google's key set (`https://www.googleapis.com/oauth2/v3/certs`), with
   `kty` `RSA`, `alg` absent or `RS256`, `use` absent or `sig`, a modulus of 2048 to 8192 bits and the exponent
   65537. The key set is fetched over TLS, kept in memory for the `max-age` of its `Cache-Control` (not under 5
   minutes, not over 24 hours), and fetched once more when a `kid` is unknown, unless the set in hand was fetched
   for this same token, and at most once a minute.
4. The signature over `header.payload` verifies with that key: RSASSA-PKCS1-v1_5 with SHA-256 and its DigestInfo
   prefix.
5. `iss` is `https://accounts.google.com` or `accounts.google.com`.
6. `aud` is the client id (a string, or an array holding only it). `azp`, when present, is the client id.
7. `exp` is later than `iat` and later than now minus 60 s. `iat` is not later than now plus 60 s and not earlier
   than now minus 600 s.
8. `nonce` is present and equals the flow's nonce, compared in constant time (FA13).
9. `sub` is 1 to 255 printable ASCII characters.
10. `email_verified` is `true`, and `email` fits the contract's `email` after its domain is put in lower case. The
    owner must be able to see which account connected (PLAN S01), so an account without a verified address that
    the contract can hold does not connect.

`at_hash` is not checked and not needed: the identity token and the access token arrive together in one answer
from Google over TLS, not through the browser. The access token is not used to ask Google who the account is; the
identity token is the only source.

### 3.6 Granted scopes

The `scope` of the token answer is split at spaces. `email` and `https://www.googleapis.com/auth/userinfo.email`
count as the same scope. Then:

| Granted | Outcome |
|---|---|
| `openid`, the address scope and all three calendar scopes, nothing else | continue to `Connected` |
| the address scope or any of the three calendar scopes missing | `PartialGrant { missing }`: store nothing (PD8) |
| `openid` missing (then there is no usable identity token) | `Cancelled(IdentityCheckFailed)` |
| anything beyond the five | `Cancelled(UnexpectedScope)`: store nothing (PD9) |

When more than one row applies: a scope beyond the five wins, then a missing calendar or address scope, then a
missing `openid`.

G-DOC: a person can untick single scopes on the consent screen, and the app "must verify which scopes were actually
granted". The granted list is given to the core (ST1) and checked again by the core before it calls an account
connected. Google may list scopes this person granted to the same client earlier; `UnexpectedScope` then repeats
until the person removes Fabric Calendar's access in the Google account, and the page must say so (V3-2).

### 3.7 How the outcomes map to the contract's account states

The job names what the subject must be: for a reconnect the account's stored subject; for a new account the set of
subjects that any account record has, none of which it may be. The adapter compares before it writes anything,
so `AccountMismatch` never writes a token and never touches the token of another account.

| Contract state | Set when | Stored token of the account afterwards |
|---|---|---|
| `awaiting_consent` | `connect_google` committed; the flow runs | as before |
| `connected` | `Connected` | the new one |
| `consent_denied` | `ConsentDenied` | none |
| `partial_grant` | `PartialGrant` | none |
| `cancelled` | `Cancelled(_)`; also every `awaiting_consent` account at the next start of the broker (CO3) | none |
| `account_mismatch` | `AccountMismatch` | none |
| `reauthentication_required` | Google refused the refresh token, or the token store holds none for a connected account (3.8); or a Calendar call was answered 403 `insufficientPermissions` (6.10; this cause added 2026-12-09) | none after a refused refresh, unless the store refused the delete (RK26). After the 403: the one it had, until a reconnect, a disconnect or the next start (6.10) |
| `disconnected` | `disconnect_google` | none |

Only `connected` counts as connected for a proof (THEORY `Account_connected`). Every other state blocks every agent
action on that account.

A superseded flow forgets nothing, whatever else it met: what happens to the account's token then is the core's
decision, not the flow's (for a reconnect the core forgets it, unless the same account is being connected again).
Every other reconnect of an account that was `connected` and that ends in anything but `Connected` leaves it not
connected, and its old token is deleted with its cached access token (`Forget`): the owner asked to change the connection and
it did not succeed, so the broker stops and holds no credential for an account it does not use (fail closed;
OQ12, settled by OD13). The next successful `connect_google` restores it. Grants of the account that have not ended stay; they are
usable again only when the account is `connected` again, which is always the owner's own act.

A new connect (`account_id: null`) whose subject is already an account ends `AccountMismatch` for the new record
and leaves the existing account and its token untouched. So one Google account is never two accounts. Unfinished
records do not pile up: CO2.

### 3.8 Refresh

Before a Calendar call the adapter takes the account's access token from `AccessCache`. When there is none, or it
ends within 60 s, it refreshes: `POST` to the token endpoint with `grant_type=refresh_token`, `refresh_token`,
`client_id`, `client_secret`. One attempt, inside the call's own deadline. A call never reaches the Calendar host
without a token, so whatever happens to the refresh, nothing was sent to the calendar.

| Answer | Result for the call |
|---|---|
| 200 with `access_token` and `expires_in` (held to 60 to 86 400 s) | the call goes on. A new `refresh_token` in the answer replaces the stored one. A `scope` member is checked as in 3.6: fewer or more than the five is `AuthLost(GrantEnded)` |
| `error` `invalid_grant` (with any `error_subtype`), or `admin_policy_enforced` | the stored refresh token and the cached access token are deleted; the call ends `AuthLost(GrantEnded)` (6.10) |
| `error` `invalid_client` or `unauthorized_client` | the same deletion; the call ends `AuthLost(ClientRejected)`: Google no longer accepts this client (a deleted client, a disabled secret), and signing in again will not help until the client is repaired |
| any other answer, or none | Transient |

G-DOC lists why a refresh token stops working: the person removed access, six months without use, the limit of 100
tokens per account and client, time-based access that ran out, and in testing mode seven days after consent. A 401
from a Calendar call drops the cached access token and is Transient; the next attempt refreshes.

### 3.9 Revocation

`oauth::revoke(account)`: `POST https://oauth2.googleapis.com/revoke`, form encoded, `token=<refresh token>`. One
attempt, 30 s. 200 is `Revoked`. 400 is `Revoked` when its `error` is `invalid_token` (Google no longer knows it;
the code is not documented, LV5), otherwise `NotConfirmed`. Anything else is `NotConfirmed`.

It is used in one place: `disconnect_google` with `revoke_provider_token: true` (CO4). The caller deletes the
stored token afterwards in every case: a token that could not be revoked is not kept around for a disconnected
account, and the owner is told to remove the access in his Google account (V3-3). The revocation is taken to end
the whole grant of that Google account to this client, on every Mac that uses the same client (FA14); the page
should say so before the owner chooses it.

### 3.10 What never happens

No embedded sign-in. No password, authorization code, verifier, token or client secret in an argument, the
environment, standard output, standard error, a log line or an error value. No incremental authorization (G-DOC:
not supported for installed apps): another scope means connecting again. No request to an address that came from a
caller, a file or Google's answer; the endpoints are constants. No token sent to a host other than the one it is
for (5.1). No revocation except the one the owner asks for at disconnect. Cross-Account Protection (Google's
security event feed) needs an HTTPS receiver and does not apply to a desktop broker.

---------------------------------------------------------------------------------------------------------------------

## 4. Token storage

```rust
pub trait TokenStore: Send {
    fn read(&self, account: &Id) -> Result<Option<Secret>, TokenStoreError>;   // the refresh token
    fn write(&mut self, account: &Id, refresh_token: &Secret) -> Result<(), TokenStoreError>;
    fn delete(&mut self, account: &Id) -> Result<(), TokenStoreError>;         // deleting what is not there is Ok
}
pub enum TokenStoreError { Refused, Locked, Failed { status: i32 } }           // fixed labels only
```

- `MemoryTokenStore` (phase 1, and every run with `FABRIC_BROKER_KEY_SOURCE=test`): a map behind a mutex, shared by
  the sign-in worker and the provider worker. Its tokens end with the process, so after a restart every account of
  a test run is `reauthentication_required`. That is what a test of that state needs.
- `KeychainTokenStore` (phase 2, macOS only): one generic password per account. It takes its service when it is
  constructed and does not choose it by the build (PD12): the broker passes `ai.paracels.fabric.calendar.google`, or
  `ai.paracels.fabric.calendar.google.debug` for the key source `keychain-debug`; the crate offers both names as
  constants. The account is `refresh-token-v1.<account id>` under either; the value is the refresh token's bytes.
  The account id is the broker's, never the address. The item stays on this Mac (PLAN 10.1: a refresh token is never
  exported to another Mac): it is a generic password in the login keychain, as the store's key is, which is not
  synchronized through iCloud and cannot be read while that keychain is locked. The store sets no attribute of its
  own: an accessibility class applies only to the data-protection keychain, which needs a signed application with a
  keychain access group, so it is a question for the packaging (CD-W11). LV9 checks what the item is. Status mapping
  as W04 3.2: item not found is `None`; `errSecUserCanceled` and `errSecAuthFailed` are `Refused`;
  `errSecInteractionNotAllowed` is `Locked`; any other status is `Failed`. Its one real test is `#[ignore]`d, uses
  the service `ai.paracels.fabric.calendar.google.test` and is a round trip the owner may run by hand. It is not
  LV9: LV9 is the live run's check on the debug service (15.3).
- `AccessCache`: account id to `(access token, end time)`, memory only, shared the same way.
- `forget(account)` removes the account from the token store and from `AccessCache` in one step. A failed
  reconnect and `disconnect_google` go through it. So does a refresh that ends `AuthLost`, in a form that first
  checks that no sign-in and no forget came while it was under way. On these paths no access token outlives its
  refresh token. One `AuthLost` goes through no forget: a Calendar call answered 403 `insufficientPermissions`
  keeps both tokens (6.10). And a store that refuses a delete keeps the refresh token, while the cached token is
  dropped all the same (RK26). (Corrected 2026-12-09, after the lead's check of the second pull request of step
  P7b: this said that every `AuthLost` goes through it.) A
  refresh that was under way when the account was forgotten stores nothing when it returns. Since phase 2 the
  delete in the token store runs under the cache's lock, in the step that drops the cached token: with the
  provider and the unlink on two threads, a refresh could otherwise start between the two and leave an access
  token, or a rotated refresh token, behind. A sign-in writes its token the same way, in one step that also
  raises the account's generation, so a refresh of the old token that is under way keeps nothing (18.8).
- A token-store failure during a call happens before anything is sent: `Locked` is Transient (the Mac may be
  locked for the whole retry budget; the request then ends `retry_budget_exhausted`), `Refused` and `Failed` are
  Rejected with `account_authentication_required` and the fixed sentence "Fabric could not read this account's
  sign-in from the Keychain."
- The store's database keeps a token reference (the Keychain account name), never a token (ST1). A database whose
  account says `connected` while the token store has no item (a restored backup, a reset Keychain) becomes
  `reauthentication_required` at the first call.

---------------------------------------------------------------------------------------------------------------------

## 5. Transport

### 5.1 Endpoints

```rust
pub struct Endpoints { authorization, token, revocation, keys, calendar_api }   // private fields
impl Endpoints {
    pub const fn google() -> Endpoints;                      // the five constants below
    #[cfg(debug_assertions)]
    pub fn loopback(port: u16) -> Endpoints;                 // http://127.0.0.1:<port>/..., nothing else
}
```

| Use | Address | What is sent there |
|---|---|---|
| authorization | `https://accounts.google.com/o/oauth2/v2/auth` | nothing by the broker; the browser goes there |
| token | `https://oauth2.googleapis.com/token` | code, verifier, refresh token, client secret |
| revocation | `https://oauth2.googleapis.com/revoke` | refresh token |
| keys | `https://www.googleapis.com/oauth2/v3/certs` | nothing |
| Calendar | `https://www.googleapis.com/calendar/v3` | the access token, as `Authorization: Bearer` |

The transport refuses a bearer token on any target but the Calendar API, and a form body on any target but the
token and revocation endpoints, so that one wrong call cannot send a token to the wrong host.

The addresses are the ones G-DOC's discovery document shows. They are constants: the discovery document is not
read at run time, so no answer of a server can move a token to another host. If Google changes an address the
broker stops working with a clear error and needs an update; that is the safe direction. The loopback set exists
for tests; a broker may use it only with the test key source, never with either Keychain key source (`keychain`
or `keychain-debug`; CO10).

### 5.2 Rules of `http`

- HTTPS only for `Endpoints::google()`. Plain HTTP only for `Endpoints::loopback`, which a release build does not
  have.
- No redirect is followed. A 3xx is an answer like any other (6.10: Rejected).
- No proxy, whatever the environment says. TLS 1.2 or later, the system's trust store, no pinning.
- HTTP/1.1 only. No connection is kept for reuse: every request opens its own. The client repeats nothing by
  itself. (A reused connection that the server closed, and an automatic repeat, would both blur whether a request
  was sent.)
- No compression: `Accept-Encoding: identity`, and the size bounds below count the bytes as received.
- Every call has a deadline: the earlier of the order's deadline and now plus 30 s (PLAN 5). Connecting has at most
  10 s of it.
- A response body is read up to a bound and no further: 64 KiB for the token, revocation and error answers,
  256 KiB for the key set, 4 MiB for one event (an event may carry 2 000 attendees) and for a list page. More is
  treated as no usable answer.
- A JSON body is read only from an answer that says `application/json`. It is read into `serde_json::Value`
  first and then into lenient structs: unknown members are ignored, missing optional members are absent, a member
  of the wrong type is an error. An answer of another content type keeps its status (Google answers some errors
  with a page), but has no readable body: for a 2xx that is no usable answer (6.10). An answer that is not a 2xx
  is held to 64 KiB whatever was asked for.
- `User-Agent: FabricCalendar/<crate version>`. No other identifying header.
- The result separates three cases, which 6.10 needs. **Nothing was sent**: name lookup, connecting or the TLS
  handshake failed, or the deadline had passed before the request was handed to the client. **A complete answer
  arrived.** **Sent and unanswered**: every other failure, a time-out of any other kind among them.
- No error of the HTTP, JSON, URL or RSA libraries, and no address, is ever formatted, logged, kept in an error
  value or passed to a panic: the HTTP library prints the address (which holds calendar ids, windows and page
  tokens) and the JSON library quotes values. Each is turned into a fixed label inside `http` or `id_token`.
  Requests and responses have hand-written `Debug`. `Secret` wipes its own memory; copies the libraries make in
  their buffers are not wiped (RK14).

### 5.3 Ids in paths and headers

An agent writes event ids and revisions (the contract allows any printable ASCII up to 1024 characters), and Google
writes calendar ids. Before any request:

- An **event id** must match `^[A-Za-z0-9_]{1,1024}$`. Google's own ids are of this form (base32hex, a leading
  underscore for imported events, and `_<time>` for an occurrence); an id of another form is Rejected
  `invalid_arguments` and no request is made. In particular `.`, `..` and their percent-encoded forms never reach
  the URL library, which would fold them into the path of another Calendar method.
- A **reserved id** for a create must match `^[0-9a-v]{5,1024}$` (G-DOC: lower-case base32hex).
- A **revision** must be one strong entity tag: a double quote, 1 to 256 characters of printable ASCII other than
  the double quote, a double quote. `*`, a `W/` prefix and a list are Rejected `invalid_arguments` with no request:
  G-DOC says `If-Match: *` forces a change through, which would undo PD14.
- A **calendar id** is taken only from a calendar list. An entry whose id is empty, longer than 1024 characters,
  not printable ASCII, holds `/`, or is `.` or `..` is left out of the list (6.2).
- The path is built from segments, never by formatting a string: each id is one segment, percent-encoded (every
  character except `A-Z a-z 0-9 - . _ ~`). Query values are encoded the same way.

---------------------------------------------------------------------------------------------------------------------

## 6. Calendar operations

### 6.1 Common rules

Every operation takes the broker's account id and Google's calendar id (the core resolves the broker's calendar id
first, section 8), a deadline, and for a change the approved contract `Action`. Every operation uses the token of
the named account only. No operation names `primary` (PD22). Every result is built from typed values; nothing
Google wrote is passed through as text except event content in a read result or a before-image.

**"The account's own entry."** Google marks one attendee entry with `self: true`. G-DOC: it "represents the calendar
on which this copy of the event appears", not the account that is signed in. On a calendar that another person
shared with the account, the marked entry is that other person. So the adapter treats a marked entry as the
account's own only when the calendar is the account's primary calendar (the order says so, from the calendar list,
PO1) and the entry's address is that calendar's id. Everywhere below, "own entry" means that. On every other
calendar there is no own entry: no invitation to answer, no own response to show.

### 6.2 Calendar list

`GET /users/me/calendarList?maxResults=250&minAccessRole=freeBusyReader&showHidden=true[&pageToken=..]`, page after
page (Google may fill a page with fewer than it was asked for). More than 250 calendars in all, or more than 20
pages, fails the listing as a whole (PD23, ST2); a cut list would look like lost calendars (CO7). Both are one
value of their own, `CalendarListing::TooMany`, with no entry, which the port carries as `ListAnswer::TooMany`
(the lead's ruling of 2026-11-18, W5-17). It is not a refusal with a sentence: the listing is the core's own
order (PO5, CO7), the core records it as `too_many_calendars`, and the page has its own words. No agent's result
carries it (CO13). Deleted entries are not asked for. Hidden ones are: hiding a calendar in Google's page is a
display choice and takes no access away.

Result per entry: Google's `id` (5.3); the name (`summaryOverride`, else `summary`, cut to 200 characters, "(no
name)" when empty); `primary`; `timeZone`; the access role:

| Google `accessRole` | Contract `calendar_access` | Writable |
|---|---|---|
| `owner` | `owner` | yes |
| `writer` | `writer` | yes |
| `writerWithoutPrivateAccess` | `writer_without_private_access` (PD26, V3-1) | no (OD27) |
| `reader` | `reader` | no |
| `freeBusyReader` | `free_busy_reader` | no |
| anything else | the entry is left out | |

An entry is also left out when it is marked deleted, when its `timeZone` is missing or not a zone the contract can
hold, or when its id is the word `primary` (PD22). An entry that is left out still counts toward the 250.

Both bounds are on one listing: on what Google lists at one time. They are not bounds on the rows the store keeps,
which also hold the calendars Google no longer lists (section 11, "ST1 and ST2 as built").

A listing that names one Google id twice, on one page or on two, fails as a whole, as a listing with an entry of
the wrong shape does (RK27; added 2026-12-08). The ids are compared as Google wrote them, before an entry is
translated, so an entry that would be left out counts too. No further page is read. Nothing is kept from one
listing to the next, and the same id in the listings of two accounts is not a repeat.

When the entry left out is the account's primary calendar, the core gets a list with no primary (RK28; added
2026-12-08). The core fails such a list as a whole and changes no calendar (ruling R8-27 of the lead's phase 2
design, step P7b; read in pull request 83 before it was merged). The adapter does not fail the listing itself:
its own failure of a listing is recorded as `unreachable`, and the core's `rejected` says more. By Google's
pages a real account always lists exactly one primary calendar (RK28 names the pages).

The core turns the list into the account's calendars, issues ids (section 8), keeps `selected` and `agent_drafts`
as the owner set them, and treats a lost entry or a lower role as a reduction of authority (CO7).

### 6.3 Free/busy

`POST /freeBusy` with `{"timeMin", "timeMax", "timeZone": "UTC", "items": [{"id": <Google calendar id>}, ...]}`, at
most 50 calendars (the contract's bound and Google's). The answer has `calendars.<id>.busy[]` and
`calendars.<id>.errors[]`.

- An `errors` entry for any asked calendar, or a missing calendar, fails the whole read (PD23) with the fixed
  sentence "Google could not report busy times for one of the calendars."
- Each busy period becomes `BusyInterval { calendar_id (the broker's), start, end }` in UTC with milliseconds, cut
  to the asked window. Periods are ordered by calendar (the order asked) and then by start.
- `observed_at` is the adapter's clock when the answer arrived.
- G-DOC states no limit on the length of the window; LV8.

### 6.4 Reading events

Per calendar: `GET /calendars/<id>/events` with `singleEvents=true`, `orderBy=startTime`, `showDeleted=false`,
`timeMin`, `timeMax` (the window; G-DOC: `timeMin` bounds an event's end, `timeMax` its start, both exclusive, so
this is "every event that overlaps the half-open window"), `timeZone=<the calendar's zone>` (6.9), `maxResults=250`,
`fields=` (below) and `pageToken` for later pages. `maxAttendees` is not sent, so Google returns every attendee.

- Recurring events arrive as their occurrences (PLAN 10.3: provider-expanded occurrences). A recurring master is
  never returned and never treated as one event.
- One read order reads every page of every asked calendar, inside the order's one deadline. Before each page the
  adapter asks the caller's `still_allowed` check, which the core turns false the moment a pause, a revocation or
  any other change of the fence commits (PO3). When it is false the read stops: `Stopped`, no further request, and
  nothing of what was gathered is returned. So the handoff of each page checks authority (PLAN 8), and the core's
  lifecycle sees one dispatch.
- A result exists only when the last page of the last calendar arrived. A failure at any page leaves nothing
  (PD23).
- Bounds (PD23), counted over all pages and calendars: at most 2 500 events and at most 768 KiB for the whole
  result in canonical form. An item that cannot be read as an event fails the read (6.10); no item is skipped
  silently except a cancelled one. Past either, the read fails: "The window holds more events than one answer can carry. Ask for a shorter
  window." The same failure when an event has `attendeesOmitted: true` or more than 2 000 attendees and attendees
  were asked for: the contract's list cannot hold them, and a cut list is never shown as whole.
- An item with `status` `cancelled` is skipped.
- On a calendar where the account has the role `reader` (or Google's fifth role), Google returns a private event
  without its details. It appears in the result with its time and empty content; the adapter cannot tell it from
  an event that has no title.

`fields=` asks for `nextPageToken` and, per item, always `id,etag,status,recurringEventId` and the event's own
start and end (`start(date,dateTime),end(date,dateTime)` when `time` is not granted), and then by granted field:

| Granted field | Members asked | In `EventView` |
|---|---|---|
| `time` | `start,end,originalStartTime` | `time`; `occurrence` (instance id and original start) for an occurrence of a timed series |
| `title` | `summary` | `title` (empty when Google has none) |
| `location` | `location` | `location` |
| `description` | `description` | `description` |
| `attendees` | `attendees(email,responseStatus,self),attendeesOmitted` | `attendees` |
| `organizer` | `organizer(email)` | `organizer` |
| `own_response` | `attendees(email,responseStatus,self),attendeesOmitted` | `own_response`: the status of the own entry (6.1); `null` on a calendar that is not the account's primary |

A field that was not granted is `null` in the view even if Google sent it (PD24). `occurrence` holds the original
start, which is a time, so it is disclosed only with `time`; without it an occurrence looks like a single event and
cannot be answered one by one. An occurrence of an all-day series has a date, not a time, as its original start;
the contract's `occurrence` cannot hold it, so it is `null` and such an occurrence cannot be answered one by one.

The read order names each calendar by both ids (the broker's and Google's), its zone and whether it is the
account's primary, and carries the ids of the events Fabric created in those calendars; the adapter puts the
broker's calendar id and `fabric_created` into each view from them (PD19, PO3).

**Spans (18.7 point 4).** Beside the result the read returns one span for each event, in the result's order:
`Timed` with the start and end in milliseconds from Google's `dateTime`, or `AllDay` with Google's two dates
exactly (the end exclusive). A span is built from the event's own start and end, never from `originalStartTime`,
with no widening and no zone arithmetic. It is for the core's check that every event lies in the window; it is
never part of a view, so a read without `time` shows no time. An item whose start and end cannot be read as
either kind fails the read.

### 6.5 Observing one event

`observe(target, event id)`: `GET /calendars/<id>/events/<event id>?timeZone=<the calendar's zone>`. `target` is
the calendar as in 6.4, with `fabric_created` for this event. It is the broker's own read of the event an action
names, made before each proof on such an action (PO2), and gives:

| Member | From Google's event |
|---|---|
| `event_id`, `revision` | `id`, `etag` (verbatim) |
| `recurring` | `recurrence` present, or `recurringEventId` present |
| `occurrence_start_ms` | `originalStartTime.dateTime` of an occurrence, as UTC milliseconds; absent for an occurrence of an all-day series |
| `default_type` | `eventType` absent or `default` |
| `timed` | `start.dateTime` present (an all-day event has `start.date`) |
| `invitation` | an own entry exists (6.1) and `organizer.self` is not `true` |
| `attendees` | the `email` of every attendee entry except the own entry, as written, domain in lower case. Rooms and the organizer's entry are among them. On a calendar that is not the account's primary, the entry marked `self` is another person and is among them |
| `before` | an `EventView` with every content field, for the owner's card only (`private.before`) |

Results: `Found`, `Absent` (404, 410, or `status` `cancelled`), or a read failure (6.10). The observation fails
with `invalid_arguments` when `attendeesOmitted` is `true` or when an attendee address does not fit the contract's
`email` (PD25): the check of who is notified must see everyone. An answer whose event has another id than the one
asked for is no usable answer. `recurrence` counts as present when it is not empty.

### 6.6 Creating an event (`fabric_calendar_propose_create`)

`POST /calendars/<id>/events?sendUpdates=none` with the body

```json
{ "id": "<reserved id>", "summary": "<title>",
  "start": { "dateTime": "<date_time>", "timeZone": "<zone>" },
  "end":   { "dateTime": "<date_time>", "timeZone": "<zone>" },
  "description": "<description, when given>", "location": "<location, when given>" }
```

and nothing else: no attendees (CR 14 item 21), no recurrence, no event type (the default type). Everything else
keeps Google's default (OQ13 names one of them).

| Answer | Outcome |
|---|---|
| 2xx whose body is an object with the reserved `id` | Applied, with `(id, etag)` when the revision can be held, and `confirmed`: whether the returned event equals the approved one (6.12) |
| 2xx whose body is not an object, has no string id, or has another id | NoAnswer |
| 409 | Rejected `provider_rejected` ("an event with this id already exists"). No earlier attempt of this effect can have made it (PD17), so the event is not Fabric's, and it is never recorded as created |
| 404, 410, 412 | Rejected `provider_rejected` |
| others | 6.10 |

A retry after a Transient attempt sends the same body with the same reserved id (PLAN 11). An event counts as
created by Fabric only when Google answered Fabric's own POST with it, or when reconciliation finds under the
reserved id exactly what was approved (section 7; ST6).

### 6.7 Changing an existing event

All three are `PATCH /calendars/<id>/events/<event id>?sendUpdates=<approved>` with `If-Match: <approved
revision>` (PD14, PD15). `sendUpdates` is always written: `all`, `externalOnly` or `none`.

| Tool | Reads first | Body |
|---|---|---|
| `propose_update` | no | only the members that are set: `summary`; `start` and `end` as `{"dateTime", "timeZone", "date": null}`; `description`; `location` |
| `propose_invitation` | the event (GET) | `{"attendees": [...]}`: the approved list is the complete list after the change (CR 14 item 21). Each approved address in the approved order; an address that was an attendee keeps its whole entry, a new one is `{"email": ...}`. The own entry (6.1), when the event has one, is kept as it was whether or not the approved list names it. Every other entry that is not in the approved list is removed, the organizer's and a room's among them; the owner's card must show who is removed (CO6) |
| `propose_response` | the event (GET) | `{"attendees": [...]}`: the attendee list exactly as read, with the `responseStatus` of the own entry set to `accepted` or `declined`. Nothing else differs |

- The read, where there is one, must return the approved revision and must not have `attendeesOmitted: true`;
  otherwise Rejected (`revision_conflict`, or `invalid_arguments` for a cut list) without a PATCH. For an answer to
  one occurrence the path names the instance id, and the instance's `originalStartTime` must be the approved
  instant; otherwise `revision_conflict` (CD-Q05b: instance id, original start and revision are bound together).
- Two orders are refused before any request, as `invalid_arguments`: an update that sets no member (it would
  change nothing and could still notify everyone), and an invitation whose approved list names one mailbox twice
  (two addresses that differ only in the case of the domain; the contract's addresses cannot be written so today,
  and the check stays as a guard). The local part of an address is compared exactly;
  only the domain's case is ignored (PLAN S04: no invented equivalence).
- An answer needs an own entry (6.1); without one it is Rejected `provider_rejected` ("this account is not invited
  to this event on this calendar"). So an invitation of another person, seen on a calendar that person shared, is
  never answered.
- G-DOC also describes a shorter body for an answer (`attendeesOmitted: true` with the one entry). It is not
  used: if Google did not honour the flag, the other attendees would be removed. The full list under `If-Match`
  cannot remove anyone. If Google refuses the full list from an attendee (LV7), the shorter body is the fallback.

| Answer | Outcome |
|---|---|
| 2xx whose body is an object with the target's `id` | Applied, with `(id, new etag)` when the revision can be held, `confirmed` (6.12) and `notification` (`Sent` when `sendUpdates` is not `none`, else `NotRequested`) |
| 2xx whose body is not an object, has no string id, or has another id | NoAnswer |
| 412 | Rejected `revision_conflict` |
| 404, 410 | Rejected `revision_conflict` ("the event is gone") |
| 409 | Transient (G-DOC: a conflict with another request in progress; nothing was applied) |
| others | 6.10 |

### 6.8 Deleting an event (`fabric_calendar_propose_delete`)

`DELETE /calendars/<id>/events/<event id>?sendUpdates=<approved>` with `If-Match: <approved revision>`.

| Answer | Outcome |
|---|---|
| 204 or 200 | Applied, no event, `notification` as in 6.7, and `confirmed` from the read below |
| 412 | Rejected `revision_conflict` |
| 404, 410 | Rejected `revision_conflict` ("the event is already gone"). Fabric did not delete it and sent no notice; the agent reads again |
| 409 | Transient, as for a PATCH |
| others | 6.10 |

**The read after a delete (18.7 point 1; PLAN 10.3 CD-Q05a).** A DELETE answers with no body, so nothing in its
answer says what Google now holds. Only after a 204 or 200, the adapter makes one GET of the same event in the same
order: with the access token the DELETE used (no refresh, nothing read from the token store), only while the
order's deadline has not passed and bounded by it, with no retry. `confirmed` is true only when that GET answers
404, 410, or 200 with the event of that id and the status `cancelled`. For a live event, a read that failed, a body
that cannot be read, any other status, or no time left, it is false. The GET never changes the outcome's class and
returns nothing of the event. It is a read, so the order still makes one changing request (PD13).

That only an event Fabric created may be deleted is the theory's rule (`Fabric_created`) on the store's record
(PD19); the adapter does not decide it.

### 6.9 Translation (the time model; ADR-111)

| Contract | Google | Rule |
|---|---|---|
| `event_time { date_time, zone }`, written | `{ "dateTime", "timeZone" }` | As the action gives them |
| `event_time`, read | `dateTime`, with the request's `timeZone` | Every events read names the calendar's zone as `timeZone`. Google then writes each `dateTime` with that zone's offset. The view's `zone` is the calendar's zone, so offset and zone agree. A `Z` becomes `+00:00`; a fraction of a second is dropped |
| all-day | `{ "date" }` | Read only, as `start_date` and `end_date` (the end exclusive, as Google has it). Never converted to an instant. Never written |
| `window` | `timeMin`, `timeMax` | The contract's timestamps as they are (RFC 3339, UTC) |
| busy `start`, `end` | RFC 3339 | Converted to UTC with milliseconds |
| `revision` | `etag` | Verbatim, quotes included; sent back verbatim in `If-Match` (5.3) |
| `event_id`, `instance_id` | `id` | Verbatim (5.3) |
| `send_updates` `all`, `external_only`, `none` | `sendUpdates` `all`, `externalOnly`, `none` | |
| `response` `accepted`, `declined` | `responseStatus` | A read also knows `needsAction` and `tentative` |

An event keeps its own zone at Google (`start.timeZone`), which may differ from the calendar's. A view does not
show it: pairing Google's offset with the event's own zone would give a pair that disagrees (an event made in
Berlin on a New York calendar would read `-05:00` with `Europe/Berlin`), and the broker refuses such a pair in a
proposal (CR 5). The event's own zone stays in the raw evidence (ST3). An agent that changes a start or an end
writes a zone with it, and the owner sees that zone on the card.

The adapter does no zone arithmetic. It parses RFC 3339 to an instant only to compare instants (6.12, section 7)
and to cut busy periods to the window. Whether an offset agrees with its zone, and whether a changed start is
still before the end, are the broker's checks (CR 5; CD-W09; CO6); Google refuses an end before a start with 400.

### 6.10 Outcome classes (PD17, PD18)

**Transient means it certainly did not happen**: nothing was sent, or Google refused before acting. Everything
else that is not a plain yes or a plain refusal is an unknown outcome. For a change:

| What happened | Outcome |
|---|---|
| Nothing was sent (5.2), or the deadline had passed before sending | Transient |
| Fewer than 10 s of the deadline are left when the changing request is due | Transient, and nothing is sent: with less than the connect limit left, a connection that is cut off by the deadline could not be told from a request that was sent |
| The request was sent and no complete, readable answer arrived | **NoAnswer** |
| 5xx | **NoAnswer**: Google may have made the change and failed afterwards |
| 2xx as 6.6 to 6.8 | Applied |
| 400 | Rejected `invalid_arguments` |
| 401 | Transient; the cached access token is dropped (3.8) |
| the refresh before the call ended `AuthLost` | Rejected `account_authentication_required`, and `AuthLost(cause)` for the account |
| 429, or 403 with reason `rateLimitExceeded` or `userRateLimitExceeded` | Transient, with `Retry-After` in whole seconds when present (at most 120 s) |
| 403 with reason `quotaExceeded` | Rejected `provider_rejected` ("Google's usage limit for this calendar is reached") |
| 403 with reason `forbiddenForNonOrganizer` | Rejected `provider_rejected` ("only the organizer can change this") |
| 403 with reason `insufficientPermissions` | Rejected `account_authentication_required`, and `AuthLost(GrantEnded)`: the token no longer carries the scope. Nothing is deleted on this row: the stored refresh token and the cached access token stay. Only a failed refresh deletes (3.8). Google still accepts this token, so a disconnect can still revoke it; it leaves the store with a reconnect, a disconnect or the unlink of the next start (the lead's phase 2 design, D.8.3 and D.8.4). Stated 2026-12-09, after the review of the second pull request of step P7b: the row was built so and did not say it. A test at the port pins it since that day (15.10) |
| 403 with any other reason | Rejected `provider_rejected` ("Google refused the change for this account"), and `AccessChanged` for the account, so the core lists its calendars again |
| 404, 409, 410, 412 | 6.6 to 6.8 |
| any other status, a 3xx among them | Rejected `provider_rejected` |

The reasons are read against this closed list; an unknown reason is "any other" (PD27).

For a read (6.2 to 6.5, and the reads of section 7) there is no NoAnswer: an unanswered read, a 5xx and a 2xx
whose body is not complete JSON are Transient. A 2xx whose JSON is well formed and is not a usable event (a member
of the wrong type, an answer status the contract does not know) is Rejected `invalid_arguments` ("the event cannot
be read"): trying again would give the same. 404 on a calendar is Rejected `provider_rejected`; 404 on an event is `Absent`; the other rows hold.

`AuthLost` and `AccessChanged` are side results beside the outcome (PO6).

### 6.11 The retry rule (CD-Q11e)

`next_attempt(policy, retries_made, first_attempt_at_ms, now_ms, hint_ms) -> RetryDecision` with
`RetryPolicy::PLAN { max_retries: 3, backoff_ms: [2000, 4000, 8000], budget_ms: 120_000, call_ms: 30_000 }`:
wait `max(backoff_ms[retries_made], hint_ms)` when `retries_made < 3` and the wait ends inside the budget; otherwise
give up. It is the rule the core already applies to a dispatch (W04 D16), written once more as a plain function so
that the reads and jobs the core adds use the same numbers (CO9); a test holds the numbers equal to W04's, and
phase 2 keeps one copy. The adapter itself never waits and never repeats (PD13). The waits have no random part:
one broker serves one person, and CD-Q11e fixes the numbers.

Why a retry is safe: by PD17 a retry follows only attempts that certainly changed nothing. The core proves each
retry afresh on a new observation of the event (CO6); had an earlier attempt been applied, that observation would
show another revision and the retry would end as a conflict for a change that was in fact made. PD17 rules that
out by sending every doubtful answer to reconciliation instead.

"No blind resend of a notification" then holds twice over. A change whose outcome is in doubt is never sent again
(section 7). And the only requests that can notify, the PATCH and DELETE of 6.7 and 6.8, are conditional on the
approved revision, in a form that cannot be a wildcard (5.3); a send that was applied changed the revision (FA16),
so a second send could not be applied. Test g41 holds every such request to it.

### 6.12 Comparing what Google returned with what was approved

`differs(action, event) -> Vec<Differs>` names every member in which the event Google holds is not what was
approved, each as a fixed label with no content, each at most once and always in this order: `title`, `start`,
`end`, `zone`, `description`, `location`, `attendees`, `own_response`, `other_attendee`, `original_start`, and for
an answer `status` (the event came back cancelled) and `event` (the event or its revision could not be read or
held). Until phase 2 it named the first member only. `matches` is "no member differs". Used in 6.6, 6.7 and section
7:

- Create: `summary` equals the title; `start` and `end` are the approved instants; the zone, when Google returns
  the event's own `timeZone`, is the approved one; `description` and `location` equal the approved ones (absent
  and empty are equal); no attendees.
- Update: each member the action sets, compared as above. Members it does not set are not compared.
- Invitation: the set of attendee addresses, without the own entry and without the account's own address if the
  approved list names it, equals the approved set (local part exact, domain without regard to case).
- Response: the own entry has the approved status; for one occurrence, its original start is the approved one.

For the answer to the adapter's own request (18.7 point 2): a 2xx answer whose body is an object with the right
id is `Applied` whatever else it holds, a cancelled event and one that cannot be read among them. `confirmed` is true
when no member differs, and for a response when every other attendee entry is also as it was read; otherwise the
outcome carries every member that differed and the body of Google's answer exactly as received, uncut, under
the 4 MiB read bound (`returned`; the lead's requests W5-12 and W5-16). A body that cannot be read as an event
is labelled `event` alone. When the revision cannot be read the outcome names no event. A 2xx
answer whose body is not an object, has no string id, or has another id stays NoAnswer. The rulings say 200;
the code takes every 2xx for a create, an update, an invitation and a response, which the lead accepted. A
delete is applied on 200 or 204 only (6.8).

One invariant, which the core checks (18.7 point 2): for a create, an update, an invitation and a response, an
applied outcome names no event only when no revision could be held, and then `confirmed` is false and `event` is
among the labels. So a cancelled event whose revision cannot be held is labelled `status` and `event`, beside
whatever else of it differs (with the first-member rule it was `event` alone). The core treats any other
applied non-delete without an event as a provider mismatch. A delete names no event, carries no label and
returns no body.

Google may store a member in another form than it was sent. The comparison has one place where a normalisation
is applied to both sides, and a closed, named list of them, `NORMALISATIONS`, which is **empty**: an entry is
added only with a result from a live run (LV18) and a test against FAKE.

---------------------------------------------------------------------------------------------------------------------

## 7. Reconciliation (out of `outcome_unknown`; ADR-113)

A change whose outcome is unknown is never sent again. The broker reads and decides. The read is the broker's own
action (`System_reconcile account calendar event`, THEORY) and needs its proof (PD29).

The adapter's answer to a reconcile order says only what Google holds: `Found` (an event that is not cancelled,
with its revision and whether it equals what was approved, 6.12), `Cancelled`, or `NotFound` (404 or 410). Nothing
in it is Google's own shape, except the raw event that `Found` carries as evidence for the owner's record (18.7
point 3). The reconcile read refuses an effect that does not belong to the calendar it was
given, and for an answer to one occurrence "equals" also means the occurrence's original start is the approved
one. The table below is then a pure function of that answer,
`reconcile::decide(tool, approved revision, whether the change could notify, when an earlier read said "not
yet", read_back, time of this read) -> Verdict`. The lead's answer of 2026-11-17
is that the core owns this table (18.5), and its phase 2 design has it (D.7.3). `decide` in GC stays as the table
in plain code: it is the oracle the adapter's tests compare with, and nothing in the broker calls it (the lead's
request W5-3). As built in the second half of the lead's step P5a, the core's table is the function `verdict`
(CORE `service/reconcile.rs`), written to be the same table as `decide`; its doc says so. A change to `decide`
is therefore told to the lead (2026-12-07).

| Tool | Read back | Verdict | Lifecycle (CR 9) |
|---|---|---|---|
| create | found, and it equals the approved create (6.12) | `Applied` with `(id, revision)`, `confirmed` | `reconciling -> applied` |
| create | found, and it does not | `NeedsOwner` ("an event exists under this request's id and is not what was approved") | `needs_owner_resolution` |
| create | cancelled | `NeedsOwner` ("the event was created and then deleted") | `needs_owner_resolution` |
| create | not found | `NotYet` | below |
| update, invitation, response | found, and it equals the approved change, whatever the revision | `Applied`, `notification: Unknown` | `applied` |
| update, invitation, response | found, the revision is the approved one, and it does not equal the change | `NotYet` | below |
| update, invitation, response | found, another revision, and it does not equal the change | `NeedsOwner` ("the event changed, and Fabric cannot tell whether its change is part of it") | `needs_owner_resolution` |
| update, invitation, response | cancelled or not found | `NeedsOwner` ("the event is gone, and Fabric cannot tell whether its change was made first") | `needs_owner_resolution` |
| delete | cancelled or not found | `Applied`, no event, `notification: Unknown` | `applied` |
| delete | found, the revision is the approved one | `NotYet` | below |
| delete | found, another revision | `Absent`: it exists and changed, so the conditional delete cannot have been made and cannot be made later | `absence_confirmed` |

- **`NotYet` (PD20).** The change is not there now, but Google may still be finishing the request the broker
  stopped waiting for, and G-DOC gives no bound. `NotYet` is `ReadAgain`, no sooner than 60 s later, unless an
  earlier read that Google answered already said `NotYet` at least 60 s before; then it is `Absent`
  (`reconciling -> absence_confirmed`). A read that failed does not count. This holds for every tool: a late
  PATCH or DELETE still matches its `If-Match` as long as nobody else changed the event.
- `earliest_read_ms(attempt_finished_ms)` is the attempt's end plus 10 s. After a restart the end of the attempt is
  not known; the core uses the start of its recovery plus 10 s (CO8).
- A read that fails is Transient or Rejected by 6.10; the core repeats it by 6.11 and after the budget moves the
  request to `needs_owner_resolution` (CO8).
- Notification: a change with `send_updates` other than `none` that is found applied by reading carries
  `notification: Unknown`: whether Google sent the messages is not known. With `none`, and for a create, it is
  `NotRequested`. Nothing is sent again (PLAN 11). The
  owner sees it (V3-4).
- `absence_confirmed` ends the request. The agent may ask again; that is a new request with a new proof and, for a
  create, a new reserved id. The two reads of PD20 are what stands between that and a change made twice (RK3).

The lead's phase 2 design decides the rest of this section otherwise (18.6): no read follows a change that Google
plainly confirmed, and a change that was answered but not `confirmed` is treated as an unknown outcome. What was
proposed first:

`applied -> reconciled`: for an insert or a PATCH the answer itself is Google's statement of the event after the
change. When it is `confirmed` the core may move on to `reconciled` without another read. For a delete (no body),
or when the answer is not `confirmed`, the core runs one reconcile read and records what it finds; the request
then ends `reconciled` with the observation in its details, matching or not (CO8). Recommended; the lead may
prefer a read after every change, which costs one proof and one call more each.

---------------------------------------------------------------------------------------------------------------------

## 8. Ids (ADR-111)

| Thing | Id | Issued by | Kept |
|---|---|---|---|
| Account | the contract's `account_id` (`account-<32 hex>`) | the broker, at `connect_google` | with the Google subject (ST1) |
| Calendar | `cal-<32 hex>` | the broker, when a calendar list first shows the pair (account, Google calendar id) | the pair, for the life of the account record, also while Google does not list the calendar (ST2) |
| Event | Google's `id` | Google, or the broker for a create (the reserved id) | in requests, effects, observations |
| Occurrence | Google's instance `id` with its `originalStartTime` | Google | as an event |
| Revision | Google's `etag` | Google | with the observation |

- The same Google calendar reached through two accounts is two calendars with two ids (PLAN 10.1: everything is
  namespaced per account).
- An agent and the page never see a Google calendar id. An order to the adapter carries it; the core resolves it in
  the transaction that makes the order, under the account the action names. A calendar id of another account does
  not resolve (PLAN 14: account A against account B).
- Google is the authority for what an event is. Fabric keeps no copy of a calendar: only observations tied to
  requests, held read results, and its own records of what it created. Fabric is the authority for grants,
  authorizations, effects and "Fabric created this".

---------------------------------------------------------------------------------------------------------------------

## 9. Held read results (W04 D33; question 10 of W04 11.2)

What the plan and the contract fix: a status never carries calendar content (CR 8); reading a result is itself an
action with its own proof (PLAN 9.2); a one-request read grant permits one release.

What the adapter does (phase 1): its answer to a read order goes to the caller and nowhere else. It has no channel
to an agent and keeps nothing after it returns.

What the core must do is a request to the lead (CO5, ST4). The proposal:

1. A read request (availability, event details) runs the pipeline to a fresh permit like a change. The handoff of
   the read order is its dispatch point: no read reaches Google without a consumed authorization (PLAN 5 R04:
   "disallowed calendar/range/field requests never reach provider or leave broker"). `fabric_calendar_list` is
   answered from the broker's own records and makes no provider call (CO13).
2. The core stores the adapter's answer as the request's held result in the encrypted store. No part of it goes
   into a status, a notice or a redacted detail. The read request then ends (`dispatching -> applied ->
   reconciled`): a result that waits for its release should not hold one of the agent's open-request places.
3. `fabric_request_result` is a request of its own. Its proof is on `Disclose(a)`, where `a` is the read. THEORY
   then requires `Result_held` and, for a read, the authority of every row of `a` against the grants as they are
   now (`releasing_a_read_needs_its_authority`).
4. Only a fresh permit on that `Disclose` releases the result, in that request's tool outcome. The release is
   recorded; a one-request grant is then used, and its held result is purged.
5. A held result is purged also when its account is disconnected, and 24 h after it was stored (OQ5, answered by
   OD3).

This needs four changes to CD-W04 as built, all the lead's (CO14):

- D18 says a one-request grant is offered only to its origin request and ends when that request ends. For a read
  it must stay live after the read request ends, be offered to the `fabric_request_result` request that names the
  read, and end at the release or the purge.
- `GrantFact.used` for a read must mean "its result was released", not "its request reached `applied`".
- D17 sends a fresh permit for "a tool that changes no calendar", and one with no authorizing grant, to
  `undecided`. Both must be lifted for a read order and for a release. The release of a change's outcome has no
  row and so no authorizing grant at all (W04 R21).
- D33 goes.

**Question 10** ("polling a completed read after revocation discloses nothing"). With 1 to 5: after the grant is
revoked, a status poll returns the state and nothing else, by the contract's type. A `fabric_request_result` gets a
`Disclose` proof in which `Authority` no longer holds. `Authority` is an approval rule, so the outcome is
need-approval, not block; a `fabric_request_result` has no scope to put on a card, so W04 5.7 ends it `undecided`.
Nothing is released and the held result stays where it is. (So today a lost result can be read again only under a
grant that is still valid; the plan's "new consent" for a second release would need a card for a release, V3-10.)
The test belongs to the core, against FAKE as the provider: read to completion, revoke, poll, ask for the result,
and assert that no byte of the result's marker left the broker. It can be written when ST4 and CO5 exist. Phase 1
has no stand-in for it (15.2 row 7).

---------------------------------------------------------------------------------------------------------------------

## 10. What the provider port needs (request to the lead; PORTS)

Today `Provider::dispatch(&DispatchOrder) -> AttemptDone` only. Proposed, names free:

| # | Change | Why |
|---|---|---|
| PO1 | Every order names its calendar as a target: the broker's `CalendarRef`, Google's calendar id, the calendar's zone and whether it is the account's primary, all resolved by the core in the transaction that makes the order | The adapter must not read the store (W04 5.1) and must not be given an id by an agent; 6.1 and 6.9 need the last two |
| PO2 | An observe order: a target, the event id and whether Fabric created that event; under a system proof on `System_refresh account calendar` (the calendar is selected, or the action would not have passed its checks). Answered `Found(ObservedEvent, before: EventView)`, `Absent` or a failure. The core runs it before every proof on an action that names an event and fills `TrustedFacts.event` | THEORY `Event_known`, `Revision_current`, `Event_supported`, `Invitation_target`; it replaces the practice hook (PW 4.4) |
| PO3 | A read order for availability and for event details: the targets, the window, the fields, the ids of Fabric-created events in those calendars, and a `still_allowed` flag the core turns false when the fence changes. One order reads every page (6.4). Answered `Done(ToolResult)`, `Stopped` or a failure | D33 lifted; PLAN 8 (each page's handoff checks authority) without a lifecycle edge per page: the contract has none from `dispatching` back, and an authorization is used once |
| PO4 | A reconcile order: the effect and its target, under a system proof on `System_reconcile`. Answered with the read-back in a form that names nothing of Google (found with its revision and "equals what was approved", cancelled, not found); the core owns the table of section 7 | Section 7; 18.5 |
| PO5 | A calendar-list order per account, under a system proof (TH1) | 6.2; CO7 |
| PO6 | `AttemptReport::Applied` gains `confirmed: bool` and `notification: Sent, NotRequested or Unknown`; every result may carry `AuthLost(account, cause)` or `AccessChanged(account)` | Section 7; 3.8; 6.10 |
| PO7 | Sign-in is not a provider order. It runs on its own worker: `Connect(account, the stored subject, or for a new account every subject that any account record has)` answered with `ConnectOutcome`; `Revoke(account)` answered `Revoked` or `NotConfirmed`; `Forget(account)` | A sign-in waits up to 300 s and must not hold up a dispatch; 3.7 |
| PO8 | Every order names the proof that permits it (PD29); the worker refuses one that does not | One invariant to test: no Calendar call without a proof id |

The adapter maps its `ChangeOutcome` one to one onto `AttemptReport`. Phase 2 added that module and the dependency
on the core; the port as merged is the lead's (phase 2 design D.2), and 18.8 says how the adapter sits on it. The
practice calendar is the other implementation of the port: it must answer PO2 and PO4 too, or a practice run stops
at `applied` (section 16 step 6).

---------------------------------------------------------------------------------------------------------------------

## 11. What the store must keep (request to the lead)

W04 3.6 reserves the next migration for this package; the lead numbers the migrations of CD-W05 and CD-W06 and has
asked that this document give no number (18.5). The table below is the request as it was sent. The lead's phase 2
design answers each row; where it differs, it wins (18.6). Additive only, as W04 3.6 and R22 require: new tables, new
nullable columns. No existing column changes. No
contract value that the store keeps changes shape (the contract session's rule); what is new about an account
lives in ST1, beside the contract's `Account` record, not inside it.

| # | What | Proposed shape |
|---|---|---|
| ST1 | The Google side of an account | `provider_accounts(account_id PK, provider 'google', subject UNIQUE, granted_scopes JSON, token_ref, connected_at_ms, refresh_token_ends_at_ms, calendars_listed_at_ms, last_connect_problem, revocation_state)`. No token. One record per subject, for good |
| ST2 | The calendar map | `provider_calendars(account_id, calendar_id, provider_calendar_id, access_role, is_primary, time_zone, listed, first_seen_ms, last_seen_ms, PRIMARY KEY(account_id, calendar_id), UNIQUE(account_id, provider_calendar_id))`. At most 250 per account (6.2) |
| ST3 | Observations | Per request and proof: the facts (`revision`, the flags of 6.5, the attendee addresses, `observed_at_ms`) as a projection row; the before-image and the event as Google returned it (PLAN 10.3 "raw encrypted evidence"; at most 1 048 576 bytes for one observation and 393 216 for the before-image, 18.7 point 3) in a table outside the ledger's payload, named in the ledger by digest. Kept with the request; never purged by a disconnect (CD-Q11h) |
| ST4 | Held read results | A projection row per request (`request_id, kind, digest, bytes, observed_at_ms, stored_at_ms, released_count, purged_at_ms`) and the payload outside the projection and the ledger payload, so that it can be purged. The ledger row names the digest, not the content (W04 R13) |
| ST5 | Effects | Nullable columns: `revision_before`, `revision_after`, `confirmed`, `notification`, `reconcile_reads`, `next_reconcile_at_ms` |
| ST6 | "Fabric created this" | A create effect that reached `applied`: by Google's answer to Fabric's own POST, or by a reconcile read that found exactly what was approved. `effects_provider_event` (W04 3.5) already keys it by account, calendar and event id |
| ST7 | Open effects | `ReadTx::open_effects` must also return a change that is `applied` and not yet `reconciled`, if a read after a change is kept (section 7): THEORY authorizes `System_reconcile` only for a pending effect |
| ST8 | Mutations and operation types | For each row above, and for `owner.connect_google`, `provider.connect`, `provider.calendars`, `provider.observation`, `provider.auth_lost`, `request.read`, `request.release`, `request.reconcile` |
| ST9 | A backup still holds no token | True by ST1 |
| ST10 | Budget of the snapshot | Accounts are not in W04's D38 budget (R24). An account with 250 calendars is about 60 KiB of snapshot. How many accounts fit is the lead's arithmetic; the owner decided that only the space limits it (OQ14, answered by OD4): each account reserves 96 KiB of the 720 KiB budget, about 250 calendars |
| ST11 | Rehearsal | The migration run on an encrypted fixture of the version before it, with a verified backup, as W04 s08 does for its rehearsal (PLAN 14 "upgrade encrypted fixture database"). W04 R22 (replay is not version-aware) must be settled first; ST1 to ST5 only add |

**ST1 and ST2 as built** (added 2026-12-08). Store migration 3 is the lead's step P7a, pull request 80, read here
at `d1ea787` before it was merged; the lead's phase 2 design records it in A.5 and in rulings R7-5, R7-7, R7-8,
R7-11 and R7-12. Rows ST1 and ST2 above are the request as it was sent. They name as columns what the store keeps
as members of a record.

- `provider_accounts` has three columns of its own: the account id, the revision and the subject, with a unique
  index on the subject. Everything else is a member of the record `ProviderAccountRow`. It has sixteen members:
  the ten of ST1, with `revocation_state` named `revocation`, and `revision`, `connect_generation`,
  `state_before_connect`, `auth_lost`, `last_list_problem` and `missing_scope`.
- `missing_scope` is one Google scope name, or null. It is stored and not worked out from `granted_scopes`: a
  partial grant stores no token, so the stored scopes cannot say what was missing (this session's answer to the
  lead's question W5-7, 2026-12-06). The link gives one label for each missing scope (18.8); the core is to store
  the first of them as Google's name, in the second pull request of step P7b, the account link in the core
  (the lead's rulings R8-1 and R8-42). The store does not check the text.
- The store refuses a put that changes or removes a stored subject, and a `token_ref` that is not exactly
  `refresh-token-v1.` followed by the account id (section 4). A subject that another account holds is refused by
  the index. So ST1's "one record per subject, for good" is now the store's rule too.
- `provider_calendars` has four columns of its own: the account id, the calendar id, Google's id and the revision,
  with the two keys of ST2. Everything else is a member of the record `ProviderCalendarRow`, which has ten: the
  nine of ST2 and `revision`. It holds no name: a calendar's name is in the account's record. The store refuses a
  put that changes Google's id of a stored row.
- ST2's "at most 250 per account" is a bound on one listing (6.2), and so on the calendars listed at one time. It
  is not a bound on the rows. Rows are never deleted: the row of a calendar that Google no longer lists stays, with
  `listed` false, and a calendar that Google lists again is the same row with the same id (section 8).

---------------------------------------------------------------------------------------------------------------------

## 12. What the core must do (request to the lead)

| # | What |
|---|---|
| CO1 | `connect_google`: with `account_id: null` take the placeholder (CO2) or create an account; with an id, that account. State `awaiting_consent`, revision + 1, `revocation_epoch` + 1 (W04 5.6), notice, answer; then the `Connect` job. A second `connect_google` supersedes a waiting one (PD5) |
| CO2 | At most one account that never connected exists. A new connect reuses it, so failed attempts do not pile up as accounts |
| CO3 | Recovery (`broker.started`): every `awaiting_consent` account becomes `cancelled` |
| CO4 | `disconnect_google`: as today, then `Revoke` when `revoke_provider_token` is true, then `Forget` in every case; purge the account's held results, not its observations; record whether Google confirmed (ST1 `revocation_state`; V3-3). An effect of the account that is `outcome_unknown` or `reconciling` goes to `needs_owner_resolution` ("the account was disconnected before Fabric could check"); one that is `applied` goes to `reconciled`, recorded as not read back. Or the command warns first: the owner's call (OQ16) |
| CO5 | Reads, as section 9: the read order after a fresh permit; the held result; `fabric_request_result` as `Disclose`; `result_held` and `used` in the facts; the release in the outcome only. With R08's "revoke during pagination" as a test: the flag of PO3 |
| CO6 | Observation (PO2) before each proof on an action that names an event; `fabric_created` from ST6; `private.before`, with who an invitation change removes. What follows, on the lifecycle's existing edges: the table below. `Fence.event_revision` is the revision observed for that proof and nothing more: the handoff does not read Google again, and `If-Match` is what guards the gap (RK9). Also here: a changed start must stay before the end, checked against the before-image |
| CO7 | Calendar list (PO5): at connect, at each start, on `AccessChanged`, and before the owner chooses calendars. A lost calendar or a lower role is a reduction: `revocation_epoch` + 1, the grants that name it end `authority_reduced`, its waiting cards go `stale` (PLAN 10.2: "ACL downgrade must stop writes and stale approvals"). `CalendarFact.writable` stays "owner or writer" (PD26) |
| CO8 | Reconciliation: `outcome_unknown -> reconciling` at `earliest_read_ms`; system proof; reconcile order; `reconcile::decide`; `ReadAgain` waits 60 s; a failed read repeats by 6.11, then `needs_owner_resolution`. `applied -> reconciled` as section 7. While the account is `reauthentication_required` its open effects wait; they are reconciled when it is `connected` again (THEORY blocks `System_reconcile` on an account that is not connected) |
| CO9 | System proofs: `FactActor::System`; the system actions of THEORY and TH1; their digest (W04 CCR-14); a proof job without an agent request (the calendar list at connect has none), and with no authorizing grant, which D17 sends to `undecided` today; 6.11 for the retries of reads and jobs |
| CO10 | Configuration: one more broker variable for the client file's path in development, and a debug-only one that points the broker at a loopback port for process tests against FAKE, accepted only with the test key source (W04 D27 lists the names the broker accepts). In a release the client id and secret are part of the package (CD-W11). The token store follows the key source: the Keychain under the product's service with `keychain`, the Keychain under the debug service with `keychain-debug` (PD12; the lead's decision ED14), memory with `test`. The loopback variable stays accepted only with `test` |
| CO11 | `AuthLost`: the account becomes `reauthentication_required`, `revocation_epoch` + 1; nothing is dispatched for it until it is `connected` again. `AuthLost(ClientRejected)` is recorded so the page can say that signing in again will not help (V3-2) |
| CO12 | A card that waits while its event changes: PLAN S03 wants the approval disabled then. Proposal: observe again when the owner opens the card's details, and at most every 10 minutes while it waits; another revision moves the request `pending_approval -> stale`. May be deferred: a stale approval is caught after the decision in any case (CO6) |
| CO13 | `fabric_calendar_list` is answered from the store (the selected calendars of ST2, with `agent_drafts`), after its proof, with no provider call |
| CO14 | The amendments to CD-W04 that section 9 lists (D17, D18, D33, `used`), and the reducer's rows for the transitions W04 left to this package (`outcome_unknown -> reconciling -> ...`, `applied -> reconciled`, `pending_approval -> stale`) |

What the core does with an observation (CO6), using only transitions the contract has:

| Observation | Before the classification proof (request in `validating`) | Before a fresh-permit proof (request in `proving_fresh_permit`, a retry included) |
|---|---|---|
| `Found`, the revision the action names | the proof runs | the proof runs |
| `Found`, another revision | `terminal_failure` (`revision_conflict`) | `stale` |
| `Absent` | `terminal_failure` (`invalid_arguments`, "no such event"); for an event Fabric created in the last five minutes, try again by 6.11 first (G-DOC: a 404 may pass) | `stale` |
| failed: Transient | stays, tries again by 6.11; then `terminal_failure` (`retry_budget_exhausted`) | stays, tries again by 6.11; then `undecided` (V3-9 asks for a reason to show) |
| failed: Rejected | `terminal_failure` with its code | `undecided` |

---------------------------------------------------------------------------------------------------------------------

## 13. Requests to the contract session

Choosing calendars with Agent Drafts, and resolving an unknown outcome, are already asked. These are added. They
are sent once this design has been through its critique. `Account` is a value the store keeps, so V3-2 and V3-3
must not change its shape without the lead's store design; a member of the snapshot beside `accounts`, or a notice,
would not.

Schema version 3:

| # | What | Why |
|---|---|---|
| V3-1 | `calendar_access`: a fifth value for Google's `writerWithoutPrivateAccess` (may write; sees private events without details). Schema version 3 has it as `writer_without_private_access`, and the adapter maps the role to it; Fabric does not write to such a calendar (OD27) | PD26; G-DOC |
| V3-2 | Why a connection attempt ended, owner only: a closed list (`timed_out`, `superseded`, `browser_not_opened`, `google_error`, `client_rejected`, `network`, `identity_check_failed`, `unexpected_scope`, `no_refresh_token`, `token_store`, `already_an_account`), for `partial_grant` which permission was missing, and when a connection is due to end (`refresh_token_ends_at`) | The eight states say what, not why; the page cannot tell the owner what to do next. Same pattern as `prover_problem` |
| V3-3 | Whether Google confirmed the revocation at a disconnect: `not_requested`, `pending`, `revoked`, `not_confirmed`. Not in the command's result: the command answers after its commit, and the call to Google comes after | 3.9; PLAN 9.1 "offer explicit provider token revocation"; PLAN 5 (100 ms) |
| V3-4 | In a request's details: whether the notifications of an applied change are known to be sent | PLAN 11: "display that uncertainty" |
| V3-5 | A way for the owner to ask for a fresh calendar list of one account, with or beside the command that chooses calendars | 6.2; CO7 |
| V3-6 | Say that `occurrence` in an event view is disclosed with `time`, and is absent for an occurrence of an all-day series; or give it a date form | 6.4 |
| V3-7 | Optional: a read result that can say "incomplete". Without it a read past its bounds fails (PD23), which needs no change | |
| V3-8 | Proofs of the broker's own actions: a proof purpose beyond `classification` and `fresh_permit`, and a proof report that names no agent request (the calendar list at connect has none). With W04's CCR-14 (context and digest of the broker's own actions) and CCR-1 (`connect_google` gets implemented, the code goes) | CO9 |
| V3-9 | A reason for `undecided` when Google could not be reached to observe the event | CO6 |
| V3-10 | Whether a release may ask the owner: today a `fabric_request_result` has no scope, so a release that needs approval ends `undecided` | Section 9; PLAN 9.2 "require new consent" |

Rule theory (same owner):

| # | What | Why |
|---|---|---|
| TH1 | A system action for listing an account's calendars, authorized when the account is connected | PD29: `System_refresh` needs a selected calendar, and at connect none is selected. OQ9 is answered: the list needs a proof (OD7) |
| TH2 | Confirm in the theory's text what `ev_invitation` and `ev_attendees` mean on a calendar that is not the account's own (6.1, 6.5): no invitation there, and the calendar's owner counts among the attendees | PD31 |

---------------------------------------------------------------------------------------------------------------------

## 14. The fake Google server (FAKE)

### 14.1 What it is

`FakeGoogle::start() -> FakeGoogle` binds `127.0.0.1:0` and serves, on one port: the authorization endpoint, the
token and revocation endpoints, the key set, and the Calendar paths of section 6. It is a test double, written
from G-DOC. It is never evidence that Google behaves so (14.3).

- State: accounts (subject, address, verified or not), clients, per account calendars with roles, zone and the
  primary mark, events as JSON with a revision counter, issued codes (single use, bound to challenge, redirect,
  scopes, nonce), refresh and access tokens with end times on a clock the test moves, two signing keys.
- `fake.browser().visit(url, decision)` plays the person: it requests the authorization address, follows the
  redirect to the adapter's listener with a plain HTTP request, and returns the page the listener answered. The
  redirect carries `state`, `code` or `error`, and also `iss`, `scope` and `authuser`, as Google's does. Decisions:
  allow everything, deny, untick given scopes, sign in as another account, close the window.
- `fake.log()` is every request it received: method, path, query, whether `Authorization` was present and for
  which account, `If-Match`, the body, and which connection it came on. Tests assert on it ("no request was made",
  "one changing request", "never `primary`").

### 14.2 Faults, each set for the next matching request

Answer with a given status and Google's error shape (`reason`), with or without `Retry-After`; apply the change
and then close the connection without an answer, or answer 503; close without applying; delay past the deadline;
finish a change only after a delay (a late PATCH); answer an insert or a PATCH with a fitting 200 in which the
description lost its trailing white space, or the zone is written as an alias (18.7 point 2); a body that is not JSON, too long, compressed, or of another
content type; a redirect; an expired access token (401); a refresh that answers `invalid_grant`,
`admin_policy_enforced` or `invalid_client`, a new refresh token, or other scopes; an identity token with a wrong
issuer, audience, `azp`, nonce, no nonce, expiry, signature, algorithm, key id, no key id, a `crit` or `jwk`
header, a doubled member, another exponent; an unverified address; fewer or more scopes than asked; a lower role
or a vanished calendar; an event changed by someone else; an insert that becomes visible only after a number of
reads; an attendee list that Google cut (`attendeesOmitted`).

### 14.3 What FAKE assumes about Google

Each row is a place where FAKE was written from the documentation or from a guess, and the adapter depends on it.
Each has a live check in 15.3.

| # | Assumption | Basis |
|---|---|---|
| FA1 | PATCH and DELETE honour `If-Match` with one revision and answer 412 on another | G-DOC: "you must provide the current ETag value in the If-Match HTTP header" for a PATCH; 412 is stated for update and delete only |
| FA2 | An insert with an id that exists answers 409 | G-DOC (errors guide) |
| FA3 | GET of a deleted single event answers 200 with `status: cancelled`, or 404, or 410 | Not documented; the adapter treats all three as gone |
| FA4 | The token endpoint accepts a Desktop app client with its secret and PKCE | G-DOC marks the secret optional |
| FA5 | The consent screen lets a person untick single scopes, and the token then lists fewer | G-DOC |
| FA6 | An attendee may PATCH the whole attendee list with only the own answer changed | Not documented; G-DOC describes the shorter body |
| FA7 | The event Google returns after insert or PATCH holds `summary`, `start`, `end`, `description`, `location`, `attendees` as written | G-DOC |
| FA8 | `events.list` with `singleEvents=true` returns occurrences with `recurringEventId` and `originalStartTime`, and writes `dateTime` in the zone the request names | G-DOC |
| FA9 | A refresh token that ended answers `invalid_grant` | G-DOC names the causes; the answer is from community knowledge |
| FA10 | Rate limits arrive as 403 or 429 with the reasons of 6.10 | G-DOC |
| FA11 | The etag of an event is a quoted string | Not documented |
| FA12 | `freeBusy` reports a calendar it cannot read under `errors`, not as an empty list | G-DOC shows the member |
| FA13 | The identity token of a code exchange carries the `nonce` of the authorization request | G-DOC describes the claim; not stated for this flow |
| FA14 | A revocation ends the whole grant of that Google account to the client, not one token | Not documented |
| FA15 | On the account's primary calendar the entry marked `self` has the calendar's id as its address | G-DOC: `self` marks "the calendar on which this copy of the event appears" |
| FA16 | A change that Google applied always changes the event's etag | G-DOC: it "changes every time the resource changes"; unknown for a PATCH that changes nothing |
| FA17 | Google's own event ids match `^[A-Za-z0-9_]+$` | Not documented beyond the ids a client may choose |

---------------------------------------------------------------------------------------------------------------------

## 15. Tests

No test touches the Keychain, the network beyond `127.0.0.1`, or a real Google host. Every test that makes a
request makes it to FAKE. Each test name states what it proves; the ids are for citation. Every test that used
FAKE ends by checking its whole log: no path holds `primary` (PD22), and no request went out without the token
of its own account.

### 15.1 The list (GC `tests/` unless marked unit)

| Id | Proves |
|---|---|
| g01 | A full sign-in against FAKE ends `Connected`, with the subject, the verified address, the five scopes, and the refresh token in the token store |
| g02 | The authorization address has exactly the parameters of 3.2.1; the challenge is the SHA-256 of the verifier; verifier, state and nonce differ per flow and are 43 characters. Unit, macOS: `SystemBrowser` builds its command for that address and for no other (3.2.1; 15.9) |
| g03 | Denied consent is `ConsentDenied`; nothing is stored; no token request is made |
| g04 | A missing calendar scope, and a missing address scope, are `PartialGrant`; nothing is stored; no revocation is asked |
| g05 | A scope beyond the five is `UnexpectedScope`; nothing stored; no revocation is asked |
| g06 | A reconnect as another subject, and a new connect as a subject some account record has, are `AccountMismatch`; the token store is never written, and the existing account's token still refreshes at FAKE. A superseded reconnect never deletes the token of the flow that superseded it |
| g07 | The listener: a wrong state, a missing state, a doubled parameter, another path, another method, another `Host` each get an error page; sixty of them do not end the flow; the right state ends it once; a second callback finds no listener; a wrong `iss` is `GoogleError`; unknown parameters are ignored |
| g08 | The listener ends after 300 s (test clock) with `TimedOut`, and at once when superseded |
| g09 | The page the listener answers is the fixed text and echoes no parameter; seven idle connections do not delay the callback |
| g10 | Each identity-token fault of 14.2 is `IdentityCheckFailed`, and nothing is stored |
| g11 | A key that appears after the set was kept: one more fetch, then it verifies; a set fetched for this same token is not fetched again; at most one such fetch a minute; the key set is cached by its `max-age` within the bounds |
| g12 | An unverified address, and one the contract cannot hold, do not connect |
| g13 | The token answer: no refresh token, another token type, not JSON, each end `Cancelled`; `invalid_client` is `ClientRejected`; `refresh_token_expires_in` is passed on; `expires_in` is held to its bounds |
| g14 | Refresh: an access token near its end is refreshed before the call; a 401 drops it and is Transient; `invalid_grant` and `admin_policy_enforced` are `AuthLost(GrantEnded)`, `invalid_client` is `AuthLost(ClientRejected)`, each deletes the stored token and the cached one; a new refresh token is stored; other scopes are `AuthLost`; a refresh under way when the account is forgotten stores nothing; a 401 from a real Calendar call drops the cached token and the next call refreshes (`oauth_with_calendar`) |
| g15 | Revocation: 200 and `invalid_token` are `Revoked`; anything else is `NotConfirmed`. Its time bound: an answer held back past a monotonic deadline is `NotConfirmed` at the deadline and deletes nothing; and an unlink whose revocation never answers is cut after its 30 s and still forgets (3.9; 15.11) |
| g16 | No secret in any `Debug`, `Display` or error text: the verifier, state, code, tokens, client secret, a calendar id and an event title of a full run with injected faults are searched for in every formatted value the tests can reach |
| g17 | Token-store failures (a scripted store): `Locked` is Transient, `Refused` and `Failed` are Rejected, and in each case FAKE saw no request |
| g18 | The calendar list: pages, the roles of 6.2, names, hidden entries listed, an unknown role and an unusable id left out, more than 250 calendars fails; 20 pages are listed and 21 fail; a listing that names one id twice, on one page or on two, fails as a whole (RK27) |
| g19 | Two accounts: each call carries its own account's token; account A's token on a calendar only B has is Rejected by FAKE as Google would. (That the broker never resolves B's calendar under A is the core's, section 8) |
| g20 | Free/busy: periods per calendar under the broker's ids, in UTC, cut to the window; an error for one calendar fails the read |
| g21 | Reading events: the window bounds, occurrences of a recurring event with their identity, an all-day event as dates, an occurrence of an all-day series without `occurrence`, a cancelled item skipped, several pages and calendars in one order |
| g22 | `still_allowed` turned false between two pages: `Stopped`, nothing returned, no further request (PLAN 5 R08, the adapter's half) |
| g23 | Fields: for each granted field, `fields=` asks only its members and always the event's own start and end, and a view shows a field only when it is granted even if FAKE sends everything |
| g24 | Bounds: a read past 2 500 events or 768 KiB, with a cut attendee list, or with more than 2 000 attendees fails with the fixed sentence; nothing partial is returned |
| g25 | Times: `Z`, an offset, a fraction of a second; every events read names the calendar's zone and the view pairs Google's offset with it; a day-light-saving gap and fold as Google writes them; an all-day date is never an instant |
| g26 | The own entry: on the primary calendar `own_response` and `invitation` follow the entry marked `self`; on a shared calendar `own_response` is `null`, `invitation` is false and the marked entry is among the attendees |
| g27 | Observation: each member of 6.5 from fixtures: a plain event, an invitation, a recurring master, an occurrence, an all-day event, a focus-time event; `Absent` for 404, 410 and cancelled; a cut attendee list and an unusable attendee address fail it |
| g28 | Create: the request is exactly 6.6; Applied carries id, revision and `confirmed`; an order without a valid reserved id makes no request; 409 is Rejected; a 200 with another id is NoAnswer |
| g29 | Create, answer lost after FAKE applied it: NoAnswer; no second POST; reconciliation finds the event and says Applied; FAKE holds one event |
| g30 | Create, 503: NoAnswer, not Transient; with FAKE's late-visible insert the first reconcile read says read again and the second finds it |
| g31 | Update: PATCH with `If-Match`, only the set members, `sendUpdates` as approved; untouched members of the event are unchanged at FAKE |
| g32 | Update against a changed event: 412 is `revision_conflict` and FAKE's event is unchanged (PLAN 14, changed after preview); 404 and 410 are `revision_conflict`; 409 is Transient |
| g33 | Update, 503 after FAKE applied it: NoAnswer; reconciliation says Applied with `notification: Unknown`; one change at FAKE |
| g34 | Invitation: the attendee list after the change is exactly the approved one; kept attendees keep their answers; the own entry stays; a changed revision or a cut list at the read makes no PATCH |
| g35 | Response: the whole list is sent and only the own entry differs; an occurrence is addressed by instance id and its original start is checked; without an own entry, and on a shared calendar, Rejected and no PATCH |
| g36 | Delete: `If-Match` and `sendUpdates` as approved, then the one read of 6.8; 412, 404 and 410 are `revision_conflict` |
| g37 | Classification, one case per row of 6.10, for a change and for a read; `Retry-After` is passed on and capped. At the port, with the real token store: a 403 `insufficientPermissions` keeps the stored token and the cached one, and an unlink still revokes (6.10, RK29; 15.10) |
| g38 | Nothing sent (FAKE closed, deadline already past) is Transient; sent and unanswered is NoAnswer for a change and Transient for a read; every request came on its own connection |
| g39 | A redirect is not followed; a body over its bound, a compressed body and a wrong content type are no usable answer |
| g40 | One changing request per order: for every tool and every fault, FAKE's log holds at most one POST, PATCH or DELETE per order, and only a delete reads after it, at most once |
| g41 | Every PATCH and DELETE carries `If-Match` with one strong tag, and every changing request an explicit `sendUpdates` |
| g42 | Ids: an event id of `.`, `..`, `%2e%2e`, or with `/`, `?`, `#` or a space makes no request; a calendar id with `#` and `@` reaches FAKE as one path part; a revision of `*`, `W/"x"` or a list makes no request |
| g43 | Reconciliation: every row of section 7's table through `decide`, with FAKE as the source of the read-back; the two reads for a create with a late-visible insert and for an update with a late PATCH |
| g44 | The retry rule: waits of 2, 4 and 8 s, a hint longer than the wait, the fourth failure, the 120 s budget; the numbers are W04 D16's (unit) |
| g45 | The comparison: each tool, each member and its label, absent against empty, instants written with different offsets, the own address in an approved list; the list of normalisations is empty (unit) |
| g46 | Forbidden dependencies and FAKE only as a dev-dependency (the scan of 2.1) |
| g47 | `Endpoints::google()` is the five constants; the loopback set accepts only `127.0.0.1` (unit) |
| g48 | The client file: the `installed` shape is read, other members ignored; a missing secret and another shape are errors that name the path and no content (unit, with a made-up file). Only a regular file is read: a directory, a device and a FIFO are refused at once, and a symbolic link to a file is followed (3.1; 15.11) |
| g49 | The read after a delete (6.8): `confirmed` for each of FAKE's three answers to a deleted event; not confirmed, and still Applied, for a fault on the read, a live event, another event's id, and no time left (then no read is sent) |
| g50 | A yes with another content (6.12): for every tool a 200 with the right id is Applied and names the member that differed; FAKE's trimmed description and zone alias give `description` and `zone`, and a reconcile read of the rewritten event says it does not match |
| g51 | Spans (6.4): a read without `time` shows no time and gives one span per event from the event's own start and end; an all-day event gives its two dates; an occurrence's span is not its original start; an item without a usable start and end fails the read |
| g52 | Superseding a sign-in (3.3): a flow superseded by its generation while it waits for Google writes nothing and forgets nothing; another generation changes nothing; a supersede that meets the write waits for it and answers false with the token stored; a flow superseded before `wait` makes no token request. At the port: a quit mark set after a flow started and before its browser opens ends it `Cancelled(Superseded)` with no browser opened, and a reconnect then keeps its token (18.8, the lead's R8-85; 15.11) |
| f01 | FAKE's own rules: a code is single use and bound to its challenge and redirect; `If-Match`; a duplicate id; revisions rise; the log is complete |

The tests are in `crates/fabric-google-calendar/tests/`: `oauth_signin`, `oauth_listener`, `oauth_identity`,
`oauth_access`, `oauth_secrets`, `oauth_with_calendar` (g01 to g17), `calendar_list`, `calendar_read`,
`calendar_change`, `calendar_transport`, `reconcile` (g18 to g43), `http`, `tokens`, `fitness` (the transport
rules, g17's store, g46), and unit tests in the modules (g44, g45, g47, g48). FAKE's own are in
`crates/fabric-google-fake/tests/`.

### 15.2 The rows of gate `CD-G2b` and what stands in for each

`CD-G2b` is "a real test-account Google spike" (PLAN 13). No test of 15.1 closes it or any part of it. The table
says which tests show the adapter's side against FAKE, what the core must add, and what only the live run shows.

| # | Row (PLAN 5, 10, 14) | Stand-in here | Still needed |
|---|---|---|---|
| 1 | Missing scope or denied consent: no false connected state (PLAN 14; R03) | g03, g04, g05, g12, g13 | core: the account states (CO1); live: LV1, LV5 |
| 2 | Account A against account B; a shared calendar's role lowered (PLAN 14; R03a) | g18, g19, g37 (403), the adapter's half only | core: resolving a calendar under its account (section 8), CO7; live: LV6 |
| 3 | Insert accepted, answer lost, broker killed: one event (PLAN 14; R12) | g29, g30, g43 | core: the kill and CO8; live: LV4 |
| 4 | Event changed after the preview: conflict, new approval (PLAN 14) | g32, g34 | core: CO6, CO12; live: LV3 |
| 5 | Invitation: only the approved recipients, notified as approved (PLAN 14; R05) | g34, g41 | live: LV7 (a real message arrives) |
| 6 | DST gap and fold, an all-day occurrence, a recurring master and exception; an unsupported change refused (PLAN 14) | g21, g25, g27 | theory and core refuse the change; live: LV8 |
| 7 | Poll a completed read after revocation: status only (PLAN 14; W04 Q10) | none in phase 1 | core: ST4, CO5 and its test (section 9) |
| 8 | Refresh, its failure, reconnect; seven days in testing mode (R03; PLAN 10.1) | g14, g06 | core: CO11; live: LV5 |
| 9 | Disconnect and revocation at Google (R03; PLAN 9.1) | g15 | core: CO4; live: LV5 |
| 10 | Read bounded events and availability from selected calendars (R04) | g20 to g24 | core: CO5; live: LV8 |
| 11 | Create and edit in an existing calendar (R05; C07, C13) | g28, g31 | live: LV3, LV6 |
| 12 | Delete a Fabric-created event with `If-Match`, confirmed by reading back (CD-Q05a) | g36, g43 | live: LV3 |
| 13 | Answer one occurrence of a recurring invitation (CD-Q05b) | g35 | live: LV7, LV13 |
| 14 | Tokens in the Keychain, never elsewhere (R13) | g16 | phase 2: `KeychainTokenStore`; live: LV9 |
| 15 | Revoke or pause during a paged read (R08) | g22 | core: the flag of PO3 and its test |
| 16 | A failed audit write: no call and no release (PLAN 14) | none | core: W04's c12 to c14 extended to read orders and releases |
| 17 | Upgrade of an encrypted fixture store (PLAN 14) | none | lead: ST11 |

### 15.3 What only a live run can show

Each is run by the owner at the Mac with the accounts of RUNBOOK, in phase 2.

| # | Check |
|---|---|
| LV1 | The real consent screen for a Desktop app client: the unverified-app warning for test users, unticking one scope, what the token then lists, and how `email` appears in it (FA5) |
| LV2 | Whether the token endpoint needs the client secret for this client type (FA4); whether the identity token carries the nonce (FA13) |
| LV3 | PATCH and DELETE with `If-Match`: applied on the right revision, 412 on another (FA1); what a GET of a deleted event answers (FA3); the form of an etag (FA11); whether a PATCH that changes nothing changes the etag (FA16) |
| LV4 | A reused event id is refused (FA2); how soon after an insert a GET sees it (PD20, RK3); whether Google returns a created event's members exactly as written (FA7) |
| LV5 | Refresh; `invalid_grant` after access is removed in the Google account and after seven days (FA9); revocation, and whether revoking one refresh token ends another of the same account and client (FA14) |
| LV6 | A calendar shared with "make changes": create and edit there; lower the role and see the write refused; each of the five roles as the list reports it (PD26) |
| LV7 | A real invitation reaches the owner's mailbox for `all`, and what `externalOnly` and `none` do; an answer with the whole attendee list is accepted from an attendee, changes only the own entry and tells the organizer (FA6) |
| LV8 | Real recurring events as occurrences, with the offset of the zone asked for; a real all-day event; free/busy over several calendars and how long a window may be (FA8, FA12) |
| LV9 | The Keychain item, on the debug service `ai.paracels.fabric.calendar.google.debug`: created, read after a restart, deleted at disconnect; not synchronized; the prompt after a rebuild. After the disconnect no item of the debug service remains, and none appeared under the product's service |
| LV10 | `/usr/bin/open` from the broker as the host starts it, which also shows that the real address passes `SystemBrowser`'s check (3.2.1). The relay starts the broker with a bare environment, a fixed `PATH` and no `HOME`, and nobody has seen `open` start a browser from such a process: this is the first thing the live run shows (RUNBOOK 12.5; asked by the lead on 2026-12-09). Then the loopback redirect in Safari and in Chrome, and what another user's `ps` shows of the address |
| LV11 | Real rate-limit answers, if they can be provoked safely (FA10) |
| LV12 | The five scopes are enough for every call of section 6 and none is unused: the calendar list with `calendar.calendarlist.readonly`, free/busy with `calendar.freebusy` (it does not accept `calendar.events`), every events call with `calendar.events`. This is the scope freeze of PLAN 10.2 |
| LV13 | The entry marked `self`: on the primary calendar it is the account (FA15); on a calendar another account shared it is that other account, and Fabric refuses to answer that person's invitation |
| LV14 | The event ids Google itself gives, for ordinary, imported and recurring events, against 5.3 (FA17) |
| LV15 | What a GET answers right after a DELETE was answered 204 (the read-back of 18.7 point 1), and whether a deleted event can be restored under its id from Google's trash |
| LV16 | The bytes of one event with 1 000 and with 2 000 attendees as Google returns it, and whether `prettyPrint=false` makes the answer smaller (the evidence limit of 18.7 point 3) |
| LV17 | An all-day event next to the window in a calendar at `Pacific/Kiritimati` and in one at `Pacific/Pago_Pago`: what Google returns for the window, against the widening of 18.7 point 4 |
| LV18 | Which members of an event Google rewrites on an insert or a PATCH (a description stored as HTML, trailing white space, another spelling of a zone): each one found becomes a named entry of the comparison's list, with a test against FAKE (18.7 point 2; FA7) |
| LV19 | The calendar list of each test account is applied: the account shows its calendars with no list problem, and its own main calendar is among them. That shows Google gave exactly one primary entry, with a time zone and an id the adapter keeps (6.2, RK28). A refresh then shows the same calendars, not new ones: Google wrote each id as the same text again (section 8) |

**How the live run is set up and cleaned up** (the lead's rulings of 2026-11-30: decisions ED13 and ED14 and rows
LK5 to LK12 of I.13 of its phase 2 design; requests W5-19 and W5-20). RUNBOOK gains these steps before the run.

1. The run uses a debug build with a data directory of its own. The owner starts it with
   `FABRIC_DESKTOP_DATA_DIR` set and without `FABRIC_BROKER_KEY_SOURCE` (owner decision OD23). The host then gives
   the broker the key source `keychain-debug`: the store's key is kept under the service
   `ai.paracels.fabric.calendar.store.debug` and Google's tokens under `ai.paracels.fabric.calendar.google.debug`.
2. The same start names the rule prover and the client file, because with a directory of its own the host looks
   for nothing installed: `FABRIC_BROKER_ISABELLE_HOME`, `FABRIC_BROKER_ISABELLE_USER_HOME`,
   `FABRIC_BROKER_RULES_DIR`, and `FABRIC_BROKER_GOOGLE_CLIENT_FILE` (a path; no session reads the file).
3. The directory's path is at most 81 bytes, so that `<dir>/broker/run/agent.sock` fits the limit of a socket
   path. It is not the application's data directory and not inside it; the debug host refuses that.
4. Every request of the run comes from one real client through the MCP bridge. The synthetic agent is refused
   with a Keychain key source, and the owner channel creates no agent request. The lead named rows 3, 4, 5, 11
   and 12 of 15.2 for this, the rows that need an approved change. The steps say it for every row an agent's
   request stands behind, so also the answer to an invitation (13) and the reads of rows 7, 10 and 15; that
   reading is this session's.
5. The client is started from the debug configuration text, which names `--socket` alone. No key file is made.
   At the client's first tool call macOS asks nothing: the debug bridge finds no item for the new agent and adds
   its own (W06 14.4). A Keychain dialog at that moment means an item for that agent's id was already there: the
   owner denies it and stops. The agent's first answer after the bridge reaches the broker shows the pairing
   code; the owner compares it with the one on the Agents screen and approves only when they are the same. A
   dialog may appear later, after the debug bridge or the debug build was rebuilt, when it reads an item an
   earlier build made. Corrected 2026-12-08 by the lead's ruling R6-11: this step said before that the owner
   allows one Keychain dialog at the first tool call.
6. Clean-up, in this order: disconnect the Google account in the page, so that its token item leaves the
   Keychain; remove the agent; quit the debug build; delete in Keychain Access every item of the services
   `ai.paracels.fabric.calendar.store.debug`, `ai.paracels.fabric.calendar.google.debug` and
   `ai.paracels.fabric.calendar.bridge.debug`; remove the data directory last.
7. Proposed by this session and not ruled: disconnect at the end with the choice that also ends the sign-in at
   Google, so that a token item left behind by a run that stopped badly holds a token Google no longer accepts.
   In testing mode Google ends a refresh token after seven days in any case (RUNBOOK 7).

### 15.4 Results as they stand

macOS, Apple silicon, 2026-11-17, debug profile, on `main` at `2d41210` merged with this branch:

- `sh scripts/verify.sh` (format check, check, clippy with `-D warnings`, tests, docs, the whole workspace):
  passed. 994 tests passed, 0 failed, 43 ignored. None of the ignored tests is in the two new crates.
- `sh scripts/run.sh cargo test --locked -p fabric-google-calendar -p fabric-google-fake`: 289 passed, 0 failed, 0
  ignored (the adapter 226: 117 unit and 109 against FAKE or a scripted peer; FAKE 63). Five more runs in a row
  gave the same.
- `sh scripts/run.sh cargo check --release --locked -p fabric-google-calendar --lib` and `--tests`: finished. In
  a release build the loopback endpoints and the test doubles do not exist and the tests that need them compile
  to nothing.
- Not run: Linux and Windows (CI runs them on the pull request); any ignored test; `verify-desktop.sh` (nothing
  of the desktop app or the broker binary changed); anything against the real Google.

Two independent reviewers then read the code, one the transport and the sign-in, one the Calendar part. Neither
found a wrong result or a leak that the tests had missed; both found weaknesses, which were fixed before this
pull request: a superseded sign-in could delete the token of the sign-in that replaced it; a refresh under way
could store a token for an account that had just been forgotten; a token could be put on a request to the wrong
host by one wrong call; a reconcile read did not check that its effect belonged to its calendar; an update that
changed nothing was sent; several tests proved less than their names said.

### 15.5 Results after the rulings of 18.7 were built

macOS, Apple silicon, 2026-11-18, debug profile, on `main` at `595f1c8`:

- `sh scripts/verify.sh`: passed. 1058 tests passed, 0 failed, 43 ignored in the workspace; none of the ignored
  tests is in the two crates.
- `sh scripts/run.sh cargo test --locked -p fabric-google-calendar -p fabric-google-fake`: 316 passed, 0 failed,
  0 ignored (the adapter 251, FAKE 65). Three more runs in a row gave the same.
- `sh scripts/run.sh cargo check --release --locked -p fabric-google-calendar --lib --tests`: finished.
- Not run: Linux and Windows (CI runs them on the pull request); anything against the real Google.

An Opus agent built the changes; an independent reader then reviewed them. It found one place where a ruling was
not met: a 200 from Google with the right id was still treated as an unknown outcome when the returned event was
cancelled, could not be read, or had a revision that could not be held. That is fixed (6.12). It also found that
the browser was opened before a supersede could stop the flow (3.3), and tests that proved less than they said;
all fixed before the pull request.

### 15.6 Results after phase 2 of the crate was built

macOS, Apple silicon, 2026-12-07, debug profile, on a branch from `main` at `b8eb986`:

- `sh scripts/verify.sh`: passed. 1430 tests passed, 0 failed, 47 ignored in the workspace.
- `sh scripts/run.sh cargo test --locked --all-targets -p fabric-google-calendar -p fabric-google-fake`: 386
  passed, 0 failed, 1 ignored (the adapter 322 and the one ignored Keychain round trip, FAKE 64).
- `sh scripts/run.sh cargo check --release --locked -p fabric-google-calendar --lib --tests`: finished.
- Clippy with warnings as errors and the docs, on a scratch copy of the two crates with the platform switches set
  as on Linux and then as on Windows: no warning. This Mac builds only the macOS target; CI builds the others.
- The tests of the link, the sign-in and the provider, and the unit tests, five times in a row: every run passed.
- Not run: Linux and Windows builds; anything against the real Google; the Keychain; a browser.

New test files: `tests/port_provider.rs` (the three checks for every method, each mapping member by member, the
signals, the provider and the link over one store) and `tests/port_link.rs` (connect, the supersede before and
during a sign-in, the quit mark, unlink with and without revocation). The windows of 18.8 are shown by unit
tests whose token store double performs the other thread's step at the exact point where the two would cross,
so no test depends on timing.

How it was built: two independent readers criticised the plan before anything was built from it, one against
the port and the lead's design, one against the adapter's code. Opus agents then built it in stages, and a
third reader reviewed the whole change. The readers found the windows of 18.8, that the Keychain calls first
planned would have hidden a refused delete, and that `open` could print the sign-in address; the third reader
found no wrong mapping and no request past the three checks. All of it was fixed before the pull request.

### 15.7 Results after the view of a returned event was built

macOS, Apple silicon, 2026-12-08, debug profile, on a branch from `main` at `62173af`:

- `sh scripts/verify.sh`: passed. 1788 tests passed, 0 failed, 50 ignored in the workspace.
- The adapter alone: 327 passed, 0 failed, 1 ignored (the Keychain round trip). That is the 322 of 15.6 and five
  new tests.
- `sh scripts/run.sh cargo check --release --locked -p fabric-google-calendar --lib --tests`: finished.
- Clippy with warnings as errors and the docs, on a scratch copy of the two crates with the platform switches set
  as on Linux and then as on Windows: no warning.
- Not run: Linux and Windows builds; anything against the real Google; the core calling `view`.

The new tests (18.8, "The view of a returned event"): in `tests/port_provider.rs`, the view of a create answered
in another form and the view of a create read back with other content each have the order's event id and the
answer's revision and are within the core's bound; the view of an observe's evidence equals its before-image;
bytes that are no event and a target that is no calendar have no view. Each checks that `view` sent nothing. A
unit test in `translate` shows no view for an event without an id, a cancelled event and a cut attendee list.
No existing test changed.

### 15.8 Results after the check for a repeated calendar id was built

macOS, Apple silicon, 2026-12-08, debug profile, on a branch from `main` at `ecba5fd`:

- `sh scripts/verify.sh`: passed. 1798 tests passed, 0 failed, 50 ignored in the workspace.
- The adapter alone: 331 passed, 0 failed, 1 ignored (the Keychain round trip). That is the 327 of 15.7 and four
  new tests.
- Clippy with warnings as errors and the docs, on a scratch copy of the two crates with the platform switches set
  as on Linux and then as on Windows: no warning.
- With the check taken out, the three tests of a repeat fail and the test of two accounts passes.
- Not run: Linux and Windows builds; anything against the real Google; the core's list commit, which is not
  built.

The new tests (6.2, RK27). In `tests/calendar_list.rs`: one page that names an id twice fails as a whole, also
when the second entry would be left out, and the next listing of the account is listed; an id that comes again on
a later page, made by the fake's own paging while its list changes, fails the listing, and the third page is not
asked for; the same id in the listings of two accounts is listed in both. In `tests/port_provider.rs`: the port
answers such a listing as a failed read that may pass, with no entry and no signal. FAKE did not change. No
existing test changed.

### 15.9 Results after the browser's address check was built

macOS, Apple silicon, 2026-12-08, debug profile, on a branch from `main` at `45af330`:

- `sh scripts/verify.sh`: passed. 1901 tests passed, 0 failed, 50 ignored in the workspace.
- The adapter alone: 334 passed, 0 failed, 1 ignored (the Keychain round trip). That is the 331 of 15.8 and three
  new tests.
- Clippy with warnings as errors and the docs, on a scratch copy of the two crates with the platform switches set
  as on Linux and then as on Windows: no warning. The new code is compiled only on macOS.
- With the whole check taken out, the two tests of a refused address fail and the two tests of an accepted
  address pass. With only the `?` taken out, the test of the other addresses fails at the address with no query.
- Not run: Linux and Windows builds; `/usr/bin/open` and a real browser, by any session; anything against the
  real Google.

The tests (3.2.1), all unit tests in `oauth/flow.rs`, macOS only. Each builds a command and looks at it; none
runs one, also not with the check taken out. Changed: the test of the command calls the new function, and its
last line now checks that the browser's `Debug` text names no address. New: sixteen other addresses get no
command, among them the endpoint with no query, a longer path, another host, another scheme, another port, a
leading space, an option, a file path and a `file:` address; the address a sign-in builds gets its command, for a
new account and for a reconnect; and, in a debug build, a browser of the loopback set opens only the loopback
address and a browser of Google's set does not open it. `SystemBrowser::open` itself has no test, since a test of
it would start `/usr/bin/open`: it is four lines around the tested function, and LV10 is its first real run. No
test in `tests/` changed, and FAKE did not change.

### 15.10 Results after the test of the 403 for a missing permission was added

macOS, Apple silicon, 2026-12-09, debug profile, on a branch from `main` at `46c441a`. No source file of the
adapter changes: one new test.

- `sh scripts/verify.sh`: passed. 2158 tests passed, 0 failed, 54 ignored in the workspace. No other run of the
  script was under way on the Mac.
- Before `main` moved, on `4ebcae8` with the same adapter and the same test, the script failed once and then
  passed. The failure was in five tests of the core's `tests/google_unlink.rs`, each with the store's answer "the
  store key does not open the store". Those tests are the lead's; nothing of the adapter is in them. Two other
  sessions were running the same script on this Mac at that time. That test file alone then passed three times
  out of three, and a run of the whole script with no other run on the Mac passed. The lead is told.
- The adapter alone: 335 passed, 0 failed, 1 ignored (the Keychain round trip). That is the 334 of 15.9 and one
  new test.
- Clippy with warnings as errors and the docs, on a scratch copy of the two crates with the platform switches set
  as on Linux and then as on Windows: no warning.
- With the cached token dropped on a 403 as on a 401, in both places, the new test fails at "the access token
  stays".
- Not run: Linux and Windows builds; anything against the real Google.

The new test (6.10, RK29), in `tests/port_provider.rs`, with the real token store, the real cache, and the
provider and the link built over the same parts: a list and a create, each answered 403
`insufficientPermissions`, are answered `account_authentication_required` with the signal `AuthLost(GrantEnded)`
for the order's account; afterwards the stored token is the same text, the store counted no delete, the cached
access token is the same text and no refresh was asked for; the next list is listed with no refresh; and an
unlink that revokes answers `Revoked`, after which the store and the cache hold nothing. FAKE did not change. No
existing test changed.

### 15.11 Results after three points from the review of the binary were built

macOS, Apple silicon, 2026-12-10, debug profile, on a branch from `main` at `b4eb4b1`. Three things, each asked
after the reading of the binary that attaches Google (the lead's step P7b, third pull request): the quit mark is
read again before a sign-in opens its browser (18.8, the lead's R8-85); the client file is read only when it is
a regular file (3.1); and two tests of the time bound of a revocation (3.9), with no source change.

- `sh scripts/verify.sh`: passed. 2175 tests passed, 0 failed, 54 ignored in the workspace. No other run of the
  script was under way on the Mac.
- The adapter alone: 343 passed, 0 failed, 1 ignored (the Keychain round trip). That is the 335 of 15.10 and
  eight new tests: two of the quit mark, four of the client file, two of the revocation's bound.
- Clippy with warnings as errors and the docs, on a scratch copy of the two crates with the platform switches set
  as on Linux and then as on Windows: no warning. That copy cannot switch `cfg(unix)` off on a Mac. The three
  tests gated on unix were read for what Windows then sees: their imports sit inside the test functions.
- With the browser's read of the quit mark taken out, both new tests of the mark fail at once: the browser was
  given the address. With the read kept and the supersede taken out, both fail on their outcome, which is then
  `Cancelled(BrowserNotOpened)`.
- With both checks of the client file taken out, the tests of the device and of the FIFO fail, the second after
  its 5 s; the tests of the directory and of the symbolic link pass either way.
- Not run: Linux and Windows builds; `/usr/bin/open`, a real browser and the Keychain, by any session; anything
  against the real Google.

The new tests.

- The quit mark (`tests/port_link.rs`). A test clock sets the mark when the flow's start reads the link's clock,
  which is after the link's first check of the mark and before the flow asks for its browser. A new account's
  sign-in then ends `Cancelled(Superseded)`: the recording browser was given no address, the fake logged no
  request, the store counted no write. A reconnect of a connected account ends the same way and keeps its stored
  token and its cached access token. A build without the rule ends the flow through the unlink handle and fails
  at once, so no test waits for the listener's 300 s.
- The client file (unit tests in `client.rs`). A directory and, on unix, `/dev/null` are unreadable; a symbolic
  link to a good file is read; a FIFO, made with the program `mkfifo`, is unreadable at once. A build without
  the rule would wait on the FIFO: the test then opens it for writing after 5 s and fails.
- The revocation's bound. In `tests/oauth_access.rs`: an answer held back 3 s past a monotonic deadline of
  300 ms is `NotConfirmed` in under 2 s, with one attempt and the token still stored. In `tests/port_link.rs`:
  an unlink whose revocation is held back 33 s is cut after 30 s, answers `NotConfirmed`, and forgets. That test
  waits 30 real seconds on purpose: the bound is on the monotonic clock, which no test clock moves. The
  adapter's test run is 30 s longer for it.

FAKE did not change. No existing test changed. `Cargo.lock` did not change.

---------------------------------------------------------------------------------------------------------------------

## 16. Integration (phase 2), in order

1. The contract session drafts schema version 3 with V3-1 to V3-10 and the theory with TH1 and TH2; the owner's
   approval is the merge.
2. The lead writes one design for phase 2 of CD-W05 and CD-W06 (the store, the core, the port, held results, the
   order of pull requests), with an answer for every id of sections 10 to 12, as a pull request the owner merges;
   then builds the store part.
3. PORTS gains PO1 to PO8. GC gains the dependency on the core, the mapping of its outcomes, `KeychainTokenStore`
   with its ignored test, and `SystemBrowser`.
4. The core gains CO1 to CO14, each with acceptance tests that use FAKE as the provider, in process.
5. `apps/fabric-broker` gains the two workers (sign-in, provider), the configuration of CO10, and process tests
   against FAKE with the test key and the in-memory token store.
6. The practice calendar's observation hook goes (PW 4.4). If the practice calendar stays as the debug-only
   provider of the synthetic account (W04 D13; the lead's and the owner's call), it must answer the observe and
   reconcile orders too.
7. The live run of 15.3 with the owner, recorded as the evidence of `CD-G2b`, then the independent review.

Of phase 2, pull request 45 holds only the parts of the rulings of 18.7 that need no type of the port (15.5):
the read after a delete, the labels, the typed spans, the 20-page bound and the supersede methods. Steps 3 to 7
above are not in it.

The pull request of phase 2 of the crate holds GC's half of step 3: the dependency on the core, the two
implementations of the port, `KeychainTokenStore` with its ignored test and `SystemBrowser` (18.8). Nothing in it
attaches Google to the broker. Steps 4 and 5 are the lead's (its step P7b, with FAKE as a dev-dependency of
`apps/fabric-broker`); step 6 is done in the lead's step P4; step 7 follows. Step P7b is cut in three pull
requests (the lead's ruling R8-1 of 2026-12-08): the calendars in the core, the account link in the core, and
the binary. The first two are step 4, with tests that answer the core's orders by hand: the core's tests cannot
use the adapter, which depends on the core (ruling R8-37). The third is step 5, and the first that runs the core
with the adapter, against FAKE.

---------------------------------------------------------------------------------------------------------------------

## 17. Decision records

ADR-111 (calendar authority and time model) and ADR-113 (projection and commit) are written as Proposed with this
design, as CD-W04 wrote ADR-115. Each covers only what the broker settles; its Rendezvous part stays parked
(`docs/architecture.md` 19). Each names where the older specifications say otherwise and keeps the plan's
decision. Merging the pull request that carries them is the owner's acceptance.

---------------------------------------------------------------------------------------------------------------------

## 18. Risks, questions, not checked

### 18.1 Risks

- RK1 Everything in phase 1 is tested against a double written from documentation. 14.3 lists what it assumes; a
  wrong assumption shows only in the live run.
- RK2 If Google does not honour `If-Match` on PATCH as documented (FA1), PD14 and PD15 fall together and the
  fallback is a read followed by a full update with `If-Match`, with attachments and conference data kept by
  their version parameters.
- RK3 A read right after an unanswered change may not see what exists a moment later, and Google may finish a
  request after the broker read. PD20 waits and reads twice; Google gives no bound, so a change made twice after
  `absence_confirmed` cannot be ruled out, only made unlikely. The owner-resolution path covers what is left.
- RK4 `sendUpdates=none` "can have significant adverse effects" and "some emails might still be sent" (G-DOC). The
  broker promises the owner which value it sends, not what Google then does (PLAN 10.3).
- RK5 A Calendar scope is coarser than any Fabric rule: with `calendar.events` the broker can change every event
  the account can. The limit on what happens is the broker's own (PLAN 10.2). A stolen refresh token has the full
  scope.
- RK6 In testing mode a connection ends after seven days. Development and the gate run must expect
  `reauthentication_required` weekly.
- RK7 Google deletes a client unused for six months, and a refresh token unused for six months.
- RK8 PD25 cuts long texts and leaves out attendee addresses the contract cannot hold; an agent may act on a
  shortened description, and the owner's before-image is cut the same way (OQ15).
- RK9 A person can change an event between the observation and the dispatch. `If-Match` catches it at Google; the
  approval then shows as a conflict, never as an overwrite.
- RK10 The `rsa` crate has an open advisory about timing in private-key operations. The adapter only verifies with
  public keys; FAKE signs with a test key that protects nothing. The crate brings about fourteen new crates and
  second versions of eleven that are locked already (2.1; OQ6).
- RK11 `reqwest` brings an async runtime thread into the broker process for the blocking client. It is confined to
  the worker; the core stays free of it (W04 section 2).
- RK12 The same-user threat of PLAN 4.3 holds here too. A program running as the user can read the Keychain item
  after the user allowed it once for a build, and can see the authorization address while `/usr/bin/open` runs.
  With the state, the nonce and the challenge from that address it could finish a sign-in of its own Google
  account and hand that code to the listener first; the broker would then be connected to the wrong account. The
  owner sees the verified address of what connected (3.5 item 10) and must choose calendars before anything works.
  Opening the address without a child process needs code outside the workspace's no-`unsafe` rule and is not done.
- RK13 Two proofs and two reads for every change of an existing event (observe, then act) add about two seconds to
  each classification and each fresh permit. W04 R8 applies. A PATCH costs three of Google's quota units; the
  limit is 600 requests a minute per person.
- RK14 A secret is wiped from the adapter's own memory, not from the buffers of the HTTP and JSON libraries.
- RK15 A 5xx from Google ends a change in reconciliation, not in a retry (PD17). After a plain failure at Google
  the request ends `absence_confirmed` some seventy seconds later, and under a row that asks the owner approves
  again. That is the price of never reporting a made change as a conflict.
- RK16 A guest of an event Fabric made can invite others (Google's default), outside every Fabric rule (OQ13).
- RK17 An event whose id is not of the form of 5.3, or whose etag is not a quoted string, cannot be changed
  through Fabric (FA11, FA17).
- RK18 On Windows another program of the same user could bind the listener's port beside it and receive the
  redirect; closing that needs a socket option the workspace's no-`unsafe` rule keeps out of reach. The broker is a
  macOS product and Windows only runs its tests. On every platform a local program can also hold the listener's
  eight places and delay a sign-in until its 300 s end (3.3).
- RK27 A listing that names one Google calendar id twice. No such listing is expected, but nothing this design
  has read says that Google's pages cannot repeat an entry while the list changes. The store keeps one row for
  each pair of account and Google id (section 11). A core that made a row for each entry of such a listing would
  have its commit refused, and a refused commit halts the run. The adapter now fails such a listing as a whole
  (6.2), so the port's list never names an id twice. What stays: the core is told the list was not reachable,
  which is the label of every answer of the wrong shape; and a core that does not rely on the adapter here needs
  its own check first, as it has for a subject (the lead's phase 2 design, D.8.2). That check is proposed to the
  lead and is not this document's to build. (The lead's step P7b builds it: ruling R8-27, pull request 83.)
- RK28 An account whose primary calendar the adapter leaves out (6.2; added 2026-12-08). The core fails a list
  with no primary entry, or with several, as a whole (ruling R8-27 of the lead's phase 2 design). So such an
  account connects and then never lists: no calendar can be selected, and a problem stands beside the account.
  That fails closed. By Google's pages it should not happen: the primary calendar is made with the account and
  cannot be deleted while the account exists, the owner of a calendar cannot remove it from their own calendar
  list, the list is asked with `showHidden=true`, and `primary` marks the calendar of the signed-in user, so at
  most one entry has it (`developers.google.com/workspace/calendar/api/concepts/events-calendars` and the
  reference pages of `calendarList`, read 2026-12-08). The adapter leaves the primary out in three cases, none
  expected and none seen: Google gives it no `timeZone` (the reference marks that member optional) or one that
  is not of the contract's zone shape; its id is not an id of 5.3, for example an address with letters outside
  ASCII; its role is none of the five. LV19 checks the first two on real accounts. Not known from any page: what
  Google answers when the primary is removed from the list through the API.
- RK29 A late `AuthLost` on the 403 row of 6.10 (added 2026-12-09). The signal carries no generation, and the
  adapter gives it for a call whatever happened to the account since the call took its access token. A call
  that is under way across a whole reconnect and is then answered 403 `insufficientPermissions` signals after
  the new sign-in. The core then makes the freshly connected account `reauthentication_required`, with its new
  token kept. The owner signs in again; no authority widens. The lead accepted this on 2026-12-09, and ruled that
  the core hands out no job after an `AuthLost`: a forget there would delete the token the new sign-in stored.
  The refresh has a guard of this kind: a refresh overtaken by a sign-in that stored its token ends Transient,
  with no signal (overtaken by a forget, or by a sign-in whose write failed, it signals). The same guard for a
  refused call would carry the account's generation from the read of the access token to the answer. It is not
  built: the row is not expected with the five scopes (LV12), and the window is one request long.
- RK26 A token whose delete the Keychain refuses or fails stays stored (18.8). Nothing of this run uses it,
  and the core's unlink at the next start deletes again; until then the Keychain holds a sign-in of an account
  the owner disconnected. The port's `unlink` and `forget` cannot say so.
- RK25 The delete of a stored token and the write of a sign-in's token run under the access cache's lock
  (section 4, 18.8). A Keychain call that waits for the person holds up the token lookups of every account on
  the provider's thread meanwhile. A rotated refresh token was already written under that lock, so the wait is
  not new; an order that waited past its bound starts nothing.
- RK24 No session has run `KeychainTokenStore` or `SystemBrowser`: no session may touch the Keychain or open a
  browser. Their logic that needs neither is tested (the status mapping, the item's name, the command and which
  addresses get one). The owner's ignored round-trip test and LV9 and LV10 are their first real runs. One thing
  about the browser is open until then (added 2026-12-09): the broker runs with the relay's bare environment, a
  fixed `PATH` and no `HOME`, and `/usr/bin/open` inherits it. If `open` starts no browser from there, every
  sign-in ends `Cancelled(BrowserNotOpened)`. That fails closed and shows at the first connect of the live run;
  the fix would then be the environment the adapter gives `open`, which today is the broker's own, unchanged.
- RK23 Every supersede waits while a flow writes the token store. With the Keychain store of phase 2 a write
  may wait for the person, and a quit that supersedes then waits too. The lead takes this on in the core: no
  supersede runs on the broker's main loop; each is a job of the worker that runs unlink; at quit the shell
  waits a short bound and exits, and a token written after that is removed at the next start by the unlink
  that recovery runs for every account that is not connected. Nothing changes in this crate for it.
- RK22 The read after a delete counts a 404 as "gone" (18.7 point 1). A 404 can also mean that the calendar
  became unreadable between the DELETE and the read; the delete itself was answered with a plain yes, so the
  confirmation is then right about the delete and for the wrong reason.
- RK21 An event whose evidence passes 1 048 576 bytes, or whose before-image passes 393 216 bytes (384 KiB),
  cannot be observed and so cannot be changed through Fabric (18.7 point 3). An event with some thousands of
  attendees is such an event; LV16 shows how near a real event comes to the bound.
- RK20 The local part of an address is compared exactly. If an agent proposes `bob@x.com` where Google holds
  `Bob@x.com`, the change removes one entry and invites the other; the owner's card shows a removal (CO6).
- RK19 The two bounds of a read nearly coincide: 2 500 events with ordinary ids already pass 768 KiB, so the byte
  bound is the one that usually applies.

### 18.2 Questions only the owner can answer

The code and this design run on the default after each.

- OQ1 The scope list of RUNBOOK section 5 is the candidate. It is frozen after the live run (PLAN 10.2). Default:
  the five. Narrower ones exist and do not fit: `calendar.events.owned` cannot write to a shared calendar (C13),
  and `calendar.events.freebusy` is an alternative to `calendar.freebusy`, not to `calendar.events`.
- OQ2 How long may a sign-in wait for the browser? Default: 300 s.
- OQ3 A partial grant keeps no token and asks to connect again. Or run with what was granted? Default: no token.
- OQ4 Keychain names: service `ai.paracels.fabric.calendar.google`, account `refresh-token-v1.<account id>`; for a
  debug run with its own data directory the service `ai.paracels.fabric.calendar.google.debug` (the lead's
  decision ED14). Default: these.
- OQ6 Checking the identity token's signature adds the `rsa` crate and what it needs (RK10). Google would allow
  leaving the check out; the plan asks for it. Default: check.
- OQ7 The HTTP client: `reqwest`, already in the lock file, or a smaller blocking client that adds crates. Default:
  `reqwest`.
- OQ10 The broker opens the system browser itself. Default: yes.
- OQ11 PATCH with `If-Match`, pending LV3. Default: PATCH.
- OQ13 Should an event Fabric creates forbid its guests to invite others (`guestsCanInviteOthers: false`)? It is a
  member the agent did not ask for and the owner did not see. Default: Google's default, unchanged.
- OQ15 A before-image longer than the contract's bounds is shown cut (RK8). Or refuse to change such an event?
  Default: cut.

Answered: OQ8, the client switch "Use this client for an AI-powered agent" (RUNBOOK 6.3). The owner decided on
2026-11-17, for the development client: "Yes, leave it off". A release client is not decided.

Answered on 2026-11-30 with the lead's phase 2 design (its section E.3; the record is PLAN 15.5). Each answer is
the default this design ran on:

- OQ5 (OD3): a read result that nobody fetches is held 24 hours, and it is fetched once. It never outlives its
  one release or its account's disconnect.
- OQ9 (OD7, "Yes, proven"): the calendar list at connect is a broker action that needs a proof (TH1), and so
  does every other read the broker makes on its own. The one exception stays: a change's own single read of its
  target event, under the approval it already used. An account cannot be set up while the rule prover is not
  running.
- OQ12 (OD13): a reconnect that does not succeed leaves an account that was working not connected, with its
  token deleted (fail closed). The owner accepted signing in again, and the page explains it; he was told of the
  deleted token with that decision, not asked about it on its own.
- OQ14 (OD4): no fixed number of accounts. Only the space limits it: each account reserves 96 KiB of the
  720 KiB budget of the snapshot, about 250 calendars, and past the budget `connect_google` is refused.
- OQ16 (OD22): a disconnect while a change of that account is still unconfirmed gives no warning; the change
  ends as "needs your look".

### 18.3 Not checked

- No behaviour of the real Google: every row of 14.3 and 15.3.
- The Keychain, in any form. `/usr/bin/open`. A real browser.
- TLS to Google: the client is built with it on macOS and Windows and no test makes a TLS call.
- Linux and Windows builds, until CI runs them.
- Sections 9 to 13 are proposals. Their owners have not answered them.

### 18.4 The critique

Three independent readers went through the first draft on 2026-11-17 before anything was built: one for security,
one against the plan, the contract, the theory and the code as built, one against Google's documentation. What
changed because of them: ids are checked before they reach a URL or a header (5.3); a doubtful answer is never
retried (PD17), which removed every "read before judging" rule; the own entry exists only on the primary calendar
(PD31); a failed sign-in revokes nothing (PD34); a cut attendee list fails a read (PD23); two reads before any
change counts as absent (PD20); read times are in the calendar's zone (PD33); one order reads every page (PO3);
and sections 9 to 13 were rewritten against how the core and the contract really work.

### 18.5 The lead's first answer to sections 9 to 12 (2026-11-17)

Every item of PO, ST and CO was accepted or accepted with a change; none was refused. The answer per id comes as
the lead's own design document for phase 2 (section 16 step 2); nothing is built in the lead's areas from this
document. What it changes here:

- PD17 is accepted. Google is not attached to the core before reconciliation exists there (CO8, PO4).
- PO4: the core owns the table of section 7; the adapter reports what Google holds (done in section 7).
- PO3: the `still_allowed` flag is only an early stop. The core checks authority again in the commit that stores a
  read result, and treats a stopped read as a retry, not a failure. One order reading every page is accepted.
- PO2 and CO6: the observation becomes a broker record first, and the proof reads it from the store.
- Broker calendar ids are made by the core, never while a mutation is applied.
- How a read's result reaches the agent is open and the lead's to settle together with CD-W06, which asked for the
  same: section 9 makes every release a second call, PLAN 9.2 says an allowed read returns its result. The four
  amendments of section 9 are accepted in substance.
- ST3 and ST4 keep content outside the ledger, which touches ADR-115 D1 and D7, and ST8 adds operation types,
  which touches D2. Both need the owner. ST7 changes what the theory calls a pending effect; that goes to the
  contract session.
- OQ14: answered by the owner on 2026-11-30 (OD4; 18.2).

### 18.6 The lead's phase 2 design (pull request 43, 2026-11-17)

`docs/plans/calendar-desktop-phase2-design.md` (Proposed) answers every id of sections 9 to 12; its section F has
one row per id and its section H.2 the requests to this package (W5-1 to W5-10). It wins over sections 9 to 12 of
this document. Adopted here:

- No migration is numbered in this document. Observations and the event columns of an effect go with the agent
  channel and the held results; the provider accounts and calendars follow in their own migration.
- ST5 shrinks to three columns of an effect: the event after the change, its revision, and `notification`. The
  number of reconcile reads is read from the stored observations, not from a column.
- ST4 becomes the lead's `held_results`, `held_result_payloads` and `releases`, with the operation type
  `request.release`; one design serves this package and CD-W06.
- ST7 is not built. No read follows a change that Google plainly confirmed: a confirmed `Applied` moves
  `dispatching -> applied -> reconciled` in one commit. An `Applied` that is not `confirmed` is handled as an
  unknown outcome and reconciled by reading (section 7's table, owned by the core).
- The start-before-end check of CO6 is not built in the core: made before the classification it would tell an
  agent without the `time` field where an event lies. Google's 400 stays `Rejected` `invalid_arguments`.
- CO3 changes: at a restart an account that was being connected again returns to the state it had before; only an
  account that never connected is cancelled.
- The worker's time bound is a monotonic stamp the shell takes (`until`), not a wall-clock time in the order.
  Phase 2 of this crate takes its deadlines as that stamp; the clock stays for token ends and the identity token.
- A calendar list fails as a whole past 250 entries or 20 pages. A read answer also carries the start and end of
  each event, so that the core can check the window itself.
- `reconcile::decide` stays in this crate as the table's test oracle.

Five points were open between this package and the lead when this was written. The lead ruled on them the same
day: 18.7.

### 18.7 The lead's rulings on five points (2026-11-17), for phase 2 of this crate

Each point was analysed by a reader of its own against this crate's code and the phase 2 design. Points 1, 2, 4
and 5(a), and the 20-page bound of a calendar list, need no type of the broker's port and are built (15.5);
sections 3.3, 6.2, 6.4, 6.8 and 6.12 describe them. Point 3 (returning the raw event as evidence), point 5(b)
(`unlink`), the port mapping, the Keychain token store and the browser waited for the lead's port step and are
built in phase 2 of the crate (18.8).

1. **A delete is confirmed by a read in the same order.** Only after a 200 or 204 to its DELETE, the adapter
   makes one GET of the same event, with the access token the DELETE used, inside what is left of the order's
   bound, with no retry. `confirmed` is true only for 404, 410 or an event whose status is cancelled; it is false
   for a live event, a failed read, an unreadable body, any other status, or no time left. That GET never changes
   the outcome's class and returns nothing of the event. It runs under the agent's permit of the order. So a
   delete does not pass through "outcome unknown" when Google did what it said (PLAN 10.3 CD-Q05a), and no read
   follows an applied change (18.6).
2. **A yes with another content is applied, never unknown.** A 200 whose event has the right id (the reserved id
   for an insert, the target's for a PATCH) is `Applied` for a create, an update, an invitation and a response.
   It is never sent again, never reconciled by reading, and can never end as absent. `confirmed` says whether the
   event equals the approval after the normalisations of a closed, named list in the adapter. The list is empty
   today; an entry is added only with a live result and a test against FAKE (LV18). When `confirmed` is false the
   comparison names the member that differed, as a fixed label with no content, and the core stops the request
   for the owner, who can only resolve it as applied. Why it matters beyond noise: under the first rule a PATCH
   that Google normalised without moving the revision could have ended "absent" after two reads, and a new
   request could then have repeated a change that notifies guests. FAKE gains faults that answer a fitting 200
   with a trimmed description and with a zone alias. The contract must first carry four things for this case, so
   it is a precondition of the live run, not of this crate's code. Decided later by the lead: for such a 200 the
   port's applied answer carries one optional member, the event as Google returned it (the raw text, under the
   4 MiB bound) with the fixed labels of the members that differed; its shape is the phase 2 design's (D.2).
   The crate named the first member that differed only until phase 2 (6.12, 18.8). Ruled: in phase 2 the comparison
   returns every member that differed, because the audit row and LV18 should show every member Google
   rewrote, and a first-only label hides a second rewrite behind the first. Also ruled later: an applied create or change that names no event is
   accepted. The core handles it as applied with another content, waits for the owner, writes the label `event`
   in the audit row and records no revision; it checks the invariant of 6.12.
3. **The evidence of one observation may be 1 048 576 bytes**, its before-image 393 216 (384 KiB) or less. Past
   either the core stores no observation and ends the request with a fixed sentence for the owner: a stated
   limit of version 1, his to confirm. The adapter keeps its 4 MiB bound on what it reads, returns the event as
   Google sent it, uncut, and does the same for a reconcile read; a read-back past the 4 MiB bound during
   reconciliation stays a failed read. ST3's 256 KiB becomes these two bounds (RK21; LV16). The before-image
   bound was first ruled as 524 288 and lowered by the lead after the checkers of the phase 2 design: a request
   that Google applied with other content shows two views in one answer, the before-image and the event as
   Google returned it, and two views of 524 288 bytes already fill one frame; 393 216 each leaves the headroom
   a read result has.
4. **Spans are typed, and the core widens.** The adapter asks Google for `start(date,dateTime)` and
   `end(date,dateTime)` of every event whatever the grant, and uses them only for the span; a view shows time
   only when `time` is granted. A span is `Timed` (start and end in milliseconds from Google's `dateTime`) or
   `AllDay` (Google's two dates exactly), built from the occurrence's own start and end, never from
   `originalStartTime`, with no widening and no zone arithmetic. The core widens an all-day span by 14 hours each
   way for its overlap check only. Exact bounds wait for a zone database, which is CD-W09's (LV17).
5. **The account link.** (a) The link keeps a clone of the flow handle. `Flow::supersede(generation)` ends one flow
   only, and `PendingFlow::generation()` names it; it takes the lock under which the token is written, so a flow
   never writes the token store once a supersede has returned, and a connect that was superseded while it waited in
   the queue answers `Cancelled(Superseded)` without starting. Agreed for the build of phase 2: the core names a flow
   by the order's account and its own generation, and the link maps that pair to `PendingFlow::generation()`. Ruled
   later: the shell never calls `Flow::supersede_latest()`; a new connect and a quit are supersedes by generation,
   each a job of the worker that runs unlink (RK23). The method stays in the crate for a caller that runs one flow at
   a time, and for the tests. (b) Revoke and forget become one job, `unlink`, on a worker of its own: it drops the
   cached access token, makes the one revocation attempt with the token still in the store (30 s at most), then
   forgets at once. A disconnected account's token then lives in the store for that attempt at most, and a broker
   that dies in between finds the token at the next start and revokes then. Deleting a token that is not there is
   `Ok` (section 4), so an unlink can be repeated. Agreed for the build: `unlink` takes whether to revoke, since a
   disconnect without `revoke_provider_token` only forgets. (c) Asked by the lead after the checkers of the phase 2
   design, for phase 2: the account link gives two handles, one for the sign-in worker and one for the unlink worker.
   They share the token store and the cached access token, and each is safe on its own thread. The in-memory store
   already shares one map under a mutex between its clones; the Keychain store must do the same.

Also ruled: the missing permissions of a partial grant are stored as a list of named permissions (`address`,
`calendar_list`, `availability`, `events`); for a new account the core sets "already an account" itself.
(Changed on 2026-12-08 by ruling R7-7 of the lead's phase 2 design: the port carries the list of labels, and the
store keeps one Google scope name; section 11, "ST1 and ST2 as built".)

---------------------------------------------------------------------------------------------------------------------

### 18.8 Phase 2 of the crate: how the adapter sits on the port (2026-12-07)

The lead's step P4 merged the port (`crates/fabric-broker-core/src/ports.rs`; phase 2 design D.2). Phase 2 of
this crate implements its two traits. The port is the lead's and is not changed here. Ids such as W5-12 are the
lead's requests to this session (phase 2 design H.2).

**The dependency.** The adapter depends on the core for the port, and so on the store crate through it (2.1).
Only the modules `provider` and `link` name the core.

**The bound of an order.** The port gives every order a monotonic bound, `until`, because a wall clock that goes
back would move a bound in Unix milliseconds. Turning `until` into Unix milliseconds once would bring that
weakness back. So the adapter's bound is `Deadline`: `At(Unix milliseconds on the transport's clock)`, which the
sign-in and the tests use, or `Until(a monotonic instant)`, which the port's orders use. The transport asks the
deadline what is left each time it sends, so with `Until` every HTTP call of an order is bounded by
`until - Instant::now()`. The 10 s rule before a changing request (6.10) and the rule that the read after a
delete needs time left (6.8) ask the same question.

**`GoogleProvider`.** Each of `dispatch`, `observe`, `read`, `reconcile` and `list` makes three checks in this
order before anything is sent, as the practice provider does (phase 2 design E.1.4):

| # | Check | Answer when it fails |
|---|---|---|
| C1 | the bound has not passed (`Instant::now() < until`) | a dispatch `Transient`; the others `Failed(Transient)` |
| C2 | the order holds together: its proof is of the right kind and binds this order, and the action fits the target | a dispatch `Rejected` `provider_rejected`; the others `Failed(Rejected provider_rejected)` |
| C3 | every target's Google calendar id has the form of 5.3 | as C2 |

- C2 for a dispatch and a read: an agent's authorization that is consumed, names the order's request, and whose
  digest is the digest of the order's action. For a dispatch the action is a changing tool on the target's
  calendar, and a create carries a reserved id of the form of 5.3. For a read the action is an availability or
  an events read, and the targets are exactly the calendars it names.
- C2 for an observe, a reconcile and a list: a system proof whose digest is the core's `system_action_digest` of
  the system action the order stands for (`Refresh` of the target's calendar; `Reconcile` of the target's
  calendar and the order's event; `ListCalendars` of the order's account). The adapter calls the core's
  function and never rebuilds the digest.
- For a reconcile the adapter also checks that the event it will read is the order's: for every tool but a
  create, the action's event id (for an answer to one occurrence, its instance id) is the order's `event_id`.
  The proof binds the order's event, and the read uses the action's, so the two must be one. For a create the
  order's `event_id` is the reserved id. This check is the session's addition; the core always sends such an
  order. The lead accepted it on 2026-12-07 and gave the practice provider the same check.
- A refused dispatch carries one of two fixed sentences: "The order does not match its proof." when the proof
  fails, and "The order does not fit its calendar." for the rest of C2 and for C3.

After the checks the order is carried out with `Deadline::Until(until)` and the answer is mapped as D.2 says:

| Order | The adapter's answer | The port's answer |
|---|---|---|
| dispatch | `ChangeOutcome::Applied { event, confirmed, differs, notification, returned }` | `Applied { event, confirmed, notification, returned }`, with `returned` the body as received and every label when the answer is not confirmed; a delete and a confirmed answer return none |
| dispatch | `Transient`, `Rejected`, `NoAnswer` | the same |
| observe | `Found` with the observation, the before-image and the raw event; `Absent` | `Found { event, before, evidence }`; `Absent` |
| read | availability: the result; events: the result and one span per event | `Done { result, spans }` (no spans for availability); `Stopped` when the flag was false before a page, or before the one request of an availability read |
| reconcile | `Found { revision, matches, evidence }`, `Cancelled`, `NotFound` | `Found { revision, matches_approved, evidence }`, `Cancelled`, `NotFound` |
| list | `CalendarListing::Listed` or `TooMany` | `Listed` with each entry's access as the contract's text; `TooMany` |
| any read kind | `ReadFailure::Transient` or `Rejected` | `Failed(Transient)` or `Failed(Rejected { code })`; the fixed sentence is not carried |

A read uses the action's own window and fields. `GoogleProvider::read_while` is `read` with the order's flag
given as a function, so that a test can answer "allowed" before one page and "not allowed" before the next.
Every answer carries the account's signal when the call learned
one: `AuthLost(GrantEnded)`, `AuthLost(ClientRejected)` or `AccessChanged` (3.8, 6.10). `finished_at_ms` is the
transport's clock.

The labels of an applied answer that is not confirmed (6.12; a cancelled event is `status`, plus every content
member that differs, plus `event` when no revision can be held) were accepted by the lead on 2026-12-07. The
core reads only the label `event`; the others are text for the audit.

**The view of a returned event** (added 2026-12-08; the lead's ruling R5-55). The port's `Provider` has a sixth
method, `view(target, raw) -> Option<EventView>`, whose default gives none. The shell calls it on the provider's
worker right after an answer, in two cases only: a dispatch answered `Applied`, not confirmed, with a returned
event (`raw` is `ReturnedEvent.raw`); and a reconcile of a create answered `Found` with `matches_approved` false
(`raw` is the evidence). The core shows a view it keeps to the owner as the event as returned (`private.after`
of the request's details). Without a view the owner sees the reason and the event as it was, and no event as
returned.

- `GoogleProvider::view` checks the target (C3) and reads `raw` as an event with the code of the before-image
  (6.5): every field, the target's calendar and zone, `fabric_created` false, as the bytes do not say. The core
  overwrites the calendar and `fabric_created`. It keeps the view only when its event id is the order's target
  event, its revision is the answer's when the answer names one, and its canonical form is at most the core's
  `MAX_BEFORE_VIEW_BYTES`.
- It has no order, so no bound and no proof, and it sends nothing. The bytes are whole events: an insert, a
  PATCH and the GET of an observe or a reconcile send no `fields=`; only the events list does.
- There is no view for bytes that are not an event; for a cancelled event; for an attendee list that is cut or
  longer than 2 000; for a target whose calendar id has not the form of 5.3. A view has no member for the
  status, so the view of a cancelled event would show it as a live one; the label `status` says what happened.
  A cancelled read-back is `Cancelled` and never comes to `view`. A missing view never changes the answer.
- An attendee whose address the contract cannot hold is left out of the view, as in a read (PD25). The
  before-image of an observe fails in that case (6.5). The view does not: the change has happened, and the
  owner should see what can be shown.
- The adapter does not measure the view. The core does, and a test of the adapter checks the core's three
  conditions with the bound written as a number, because the bound is not in `ports` (2.1). A test through the
  real core belongs to the third pull request of the lead's step P7b, the binary (ruling R8-1).

**`GoogleLink`.** `GoogleLink::handles` gives two handles, one for the sign-in worker (it has the browser) and
one for the unlink worker. They share the token store, the access cache, one `Flow` and a registry of the core's
names: the flow running now (the order's account, the core's generation, the adapter's `Supersede` handle) and,
for each account, the newest generation a supersede named.

- `connect`, under the registry's lock, answers `Cancelled(Superseded)` without starting when the quit mark is
  set or the order's generation is not newer than the account's superseded generation. Otherwise it starts the
  flow and registers it, releases the lock and waits, with the browser reading the quit mark once more (below).
  The unlink handle has no browser and answers `Cancelled(BrowserNotOpened)` without starting.
- `supersede`, under the same lock, raises the account's superseded generation and takes the handle of a running
  flow of that account at that generation or older. It releases the lock and then supersedes through the
  handle, which takes the lock of the token write (RK23). Its answer is the adapter's: true only when that flow
  then ends `Cancelled(Superseded)` and never writes.
- `unlink(account, revoke)` drops the cached access token; when asked, makes the one revocation attempt with the
  token still in the store (30 s at most); then forgets. `forget` only forgets.
- The quit mark stops a sign-in that has not opened its browser yet. `connect` reads the mark under the
  registry's lock before it starts a flow. The flow's browser reads it again at the moment the flow asks for the
  address to be opened (added 2026-12-10; the lead's ruling R8-85). The broker's shell sets the mark at a quit
  and at the start of every stop, and without the second read a `Connect` that the sign-in worker took just
  before would still open the browser. With the mark set at the second read nothing is opened, the flow is
  superseded and ends `Cancelled(Superseded)`. It must not end `Cancelled(BrowserNotOpened)`: that end makes a
  reconnect forget the account's token (3.7), and a stop must not cost a connected account its sign-in. What
  stays: the few instructions between that read and the browser's start; and a sign-in whose browser is already
  open, which the mark does not end. The core supersedes that one, by its generation, and a stop after a fault
  leaves it to end with the process.
- `GoogleProvider::over` builds the provider over the same token store and access cache, so an unlink reaches
  the provider's cached token: a call after it finds no stored token and answers `AuthLost(GrantEnded)` with
  nothing sent.

**Windows that two workers opened.** On one thread nothing could come between two steps of the adapter. The
port puts the sign-in, the unlink and the Calendar calls on three threads over one token store and one access
cache, and the independent readers of this build found three places where a refresh on the provider's thread
could come between:

- `forget` dropped the cached access token and then deleted the stored refresh token. A refresh could start
  after the drop and before the delete, and then keep its new access token, or write a rotated refresh token
  into the store after the delete. The delete now runs under the cache's lock, in the step that drops the
  token and raises the account's generation.
- A sign-in wrote its refresh token and then cached its access token, and the account's generation stayed as
  it was. A refresh of the old token, under way while a connected account was being connected again, could
  then be refused by Google and forget the account, deleting the token the sign-in had just stored; or succeed
  with a rotated token and write it over the sign-in's. The sign-in now raises the generation, writes the
  token and caches the access token in one step under the cache's lock.
- A refresh that finds its generation changed now tells why. If the account was forgotten, it answers as before
  (`account_authentication_required`, with the signal `AuthLost`). If a sign-in holds the account since, it
  answers Transient with no signal: it knows nothing about the new sign-in, nothing was sent to the Calendar
  host, and an `AuthLost` would have moved a freshly connected account to "sign in again". The same holds for a
  refresh that finds no stored token: it forgets the account in the cache only at the generation it read.

One limit stays (RK26): when the Keychain refuses or fails a delete, the token is still stored. The cached token
is dropped and the generation raised, so no call of this run uses it by accident, but a refresh that reads the
store afterwards would find it. The adapter relies on the core here: it sends no order for an account it
disconnected, and it unlinks every account that is not connected at its next start (phase 2 design D.8.3,
D.8.4). The port's `unlink` and `forget` carry no error of the store.

Two smaller points of the same review: a read asks its flag before its first request, so a read that is no
longer allowed does not even refresh a token; and the one revocation attempt of an unlink is bounded on the
monotonic clock.

**Texts the core stores or compares**, as the adapter gives them:

- The granted scopes of a connected account, always these five, in this order: `openid`, `email`,
  `https://www.googleapis.com/auth/calendar.calendarlist.readonly`,
  `https://www.googleapis.com/auth/calendar.freebusy`, `https://www.googleapis.com/auth/calendar.events`. The
  address scope is always written `email`, also when Google's answer wrote it as its long name (3.6).
- The missing permissions of a partial grant, never empty, in this order: `address`, `calendar_list`,
  `availability`, `events`. A missing `openid` is `Cancelled(identity_check_failed)`.
- The token reference: `refresh-token-v1.<account id>`, from one function, which the Keychain store also uses
  for its item's account name.
- The access of a listed calendar: `owner`, `writer`, `writer_without_private_access`, `reader` or
  `free_busy_reader`, written from the contract's value, never from Google's text.
- The ten sign-in problems the adapter can give; it never gives `already_an_account`.

**The Keychain store and the browser** (macOS only). `KeychainTokenStore` is built on the three status-keeping
functions of `security-framework` for a generic password (read, write or replace, delete); no session has run it,
since no session may touch the Keychain (LV9, and the one ignored test). `SystemBrowser` runs `/usr/bin/open`
with the address as its one argument, without a shell and with no output of its own; while `open` runs, the
address is in its argument list (RK12; LV10 looks at it). The address holds the state, the nonce and the
challenge, never the verifier. Since 2026-12-08 it is made with the link's endpoint set and starts nothing for an
address that is not that set's authorization endpoint followed by `?` (3.2.1, 15.9).

**As the binary attaches the adapter** (the third pull request of the lead's step P7b, pull request 101, read at
`9263572` before it was merged; added 2026-12-10). This session read it and found nothing against what the
adapter assumes (`cd-w05-p7b3-review.md` in the shared notes).

- One set of link parts serves the three workers: the provider is built over them first, then the two handles,
  and the quit mark is taken before a handle moves to its thread.
- The key source decides the token store and the browser. With a Keychain key source: `KeychainTokenStore`
  under ED14's service and `SystemBrowser`. With the test key: the memory store and an opener that opens
  nothing and says so, so a sign-in ends `browser_not_opened` at once and no run with the test key ever starts
  `/usr/bin/open`.
- A run with Google lists the capability `google_calendar` in its first answer on the owner channel (`hello`);
  a run without Google does not.
- One consequence of 3.7 that the live run should know: a reconnect whose browser cannot be opened ends
  `Cancelled(BrowserNotOpened)`, was not superseded, and so forgets the token the account had. The first check
  of the live run (LV10, RUNBOOK 12.5) connects a new account, which has nothing to lose.

**Not in phase 2 of the crate.** Attaching Google to the broker, its workers and its configuration (the third
pull request of the lead's step P7b); FAKE as a dev-dependency of the broker binary; the steps of 15.3 in
RUNBOOK; the live run.

---------------------------------------------------------------------------------------------------------------------

## Appendix A. What Google's documentation states (read 2026-11-17)

| Page (`developers.google.com/` unless marked) | Relied on for |
|---|---|
| `identity/protocols/oauth2/native-app` | Loopback redirect `http://127.0.0.1:port` for desktop apps; custom schemes and copy-paste no longer supported; "Always use PKCE"; verifier 43 to 128 characters; `S256`; the authorization and token endpoints and their parameters; `client_secret` optional; refresh tokens "always returned for installed applications"; `refresh_token_expires_in`; revocation endpoint, 200 and 400; "Incremental authorization is not supported for installed apps"; a person may grant fewer scopes, check `scope`; `error=access_denied`; desktop apps "cannot keep secrets" |
| `identity/protocols/oauth2/resources/loopback-migration` | The loopback redirect "will continue to be supported on desktop apps" |
| `identity/protocols/oauth2` | Why a refresh token stops working; `admin_policy_enforced`; seven days in testing mode except for name, address and profile scopes; 100 refresh tokens per account and client |
| `identity/openid-connect/openid-connect`, `identity/openid-connect/reference` | The identity token's checks; `sub` "never reused", at most 255 ASCII characters; `email` may change; `nonce`; `prompt`; `login_hint` as an address or a `sub`; `iss` in the authorization response, "always returned" (RFC 9207); the discovery document's endpoints; `RS256`; keys change rarely and may be cached by the HTTP cache headers |
| `support.google.com/cloud/answer/15549945` | Testing mode: 100 test users, authorizations end after seven days; the user cap of an unverified app |
| `support.google.com/cloud/answer/15549257` | A desktop client needs no further information; the secret is shown once; a client unused for six months is deleted |
| `workspace/calendar/api/auth` | The scope names and what each allows |
| `workspace/calendar/api/v3/reference/calendarList/list`, `.../calendarList` | Parameters, `showHidden`, the scopes accepted, the five access roles and what each sees of private events |
| `workspace/calendar/api/v3/reference/freebusy/query` | Body, at most 50 calendars, the scopes accepted (`calendar.freebusy`, not `calendar.events`), `busy` and `errors` |
| `workspace/calendar/api/v3/reference/events/list`, `get` | `singleEvents`, `orderBy`, `timeMin` (end) and `timeMax` (start), `timeZone` of the answer, `maxAttendees`, page size 250 by default and at most 2500, the scopes accepted |
| `workspace/calendar/api/v3/reference/events/insert` | The `id` rules (lower-case `a-v`, `0-9`, 5 to 1024); `sendUpdates` values; "some emails might still be sent"; collisions may go undetected at creation |
| `workspace/calendar/api/v3/reference/events/patch`, `update`, `delete` | PATCH semantics, arrays are replaced, three quota units; update replaces the whole event; delete answers an empty body; `sendUpdates` |
| `workspace/calendar/api/v3/reference/events` | `status` `cancelled`; `eventType` values; `recurringEventId`, `originalStartTime`; `start` and `end`, the exclusive end date; attendee members; `self` marks "the calendar on which this copy of the event appears"; `attendeesOmitted`; `organizer.self`; `guestsCanInviteOthers` defaults to true |
| `workspace/calendar/api/guides/version-resources` | `etag`; `If-Match` and 412 for update and delete; no conditional insert |
| `workspace/calendar/api/guides/performance` | `fields=` syntax; for a PATCH "you must provide the current ETag value in the If-Match HTTP header"; `If-Match: *` forces it; `null` deletes a member |
| `workspace/calendar/api/guides/errors` | The status codes and reasons of 6.10 and what Google advises for each |
| `workspace/calendar/api/guides/quota` | 600 requests a minute per person, 10 000 per project, 1 000 000 a day; 403 or 429 when exceeded; standard use "at no additional cost" |
