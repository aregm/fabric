# Fabric Calendar, the desktop application

Work packages CD-W02, CD-W04 and CD-W08 of the [Calendar Desktop plan](../../docs/plans/calendar-desktop-plan.md): the Tauri shell and the round trip to a Rust broker child (CD-W02, gate CD-G1b), the real broker behind it: the encrypted store, the authority core and the owner channel (CD-W04, gate CD-G2a), and the screens of the owner's interface (CD-W08, gate CD-G3a).

The broker ([`apps/fabric-broker`](../fabric-broker)) keeps its state in an encrypted store and survives a restart. It has no Google access (CD-W05) and no agent channel (CD-W06), and the application does not ship Isabelle: the installed application looks for it in its own folder, where `sh scripts/install-isabelle.sh` puts it (see "Installing the rule checker for the installed application"). With or without it, in the product nothing an agent asks is carried out: an approved request ends "undecided". A test build can run a synthetic agent so that a person sees requests; it runs only when asked for from a terminal, with a scratch data directory and the test key (see "The synthetic demonstration"). A test build given the paths of an Isabelle installed in the checkout also proves every request with the real rule prover and carries the approved ones out on a practice calendar held in memory (see "The practice run"). The strip at the top of the page says when the rule checker is not running, and a second line under the title (the practice line) says that a request is carried out only on practice data and that nothing changes a real calendar.

## The three parts

```
webview (static HTML, CSS, a small TypeScript layer)
   |  three Tauri commands, one channel
Tauri host (Rust, this directory's src-tauri)
   |  the broker's stdin and stdout, private pipes, fabric-desktop/1 frames
broker child (Rust, apps/fabric-broker)
```

- The webview reaches only the host, and only through `owner_attach`, `owner_send` and `broker_restart`. The capability file [`src-tauri/capabilities/owner-interface.json`](src-tauri/capabilities/owner-interface.json) allows these three and no command of Tauri itself (no window, event, path, shell or file command).
- The host starts one broker with an empty environment except the broker's variables (the allowlist in [`relay/src/config.rs`](relay/src/config.rs)): its data directory and where its store key comes from; the synthetic agent only in a test run with a scratch directory and the test key; and where the rule prover is. In a debug build with all three set, that is the three paths of the developer mode (Isabelle, Isabelle's per-user directory and the rule theory), with any store. Otherwise, in every release build and in a debug build with none of the three, it is the two folders of the installed layout: `FABRIC_BROKER_APP_RESOURCES_DIR`, the bundle's `Contents/Resources`, which holds the rule theory, and `FABRIC_BROKER_APP_SUPPORT_DIR`, the host's own folder, where the broker looks for Isabelle. The host computes these two itself and drops any it inherited; when it cannot find its resources folder it starts no broker. With the real store nothing is carried out, so an approved request ends "undecided". On Unix it adds one fixed `PATH`, `/usr/bin:/bin:/usr/sbin:/sbin`, never its own, because Isabelle's scripts call system tools such as `/usr/sbin/sysctl` by name. It validates every frame in both directions with `fabric-desktop-contracts`, and relays. It builds no frame, answers nothing for the broker, holds no credential, never opens the store, and makes no policy decision.
- The contract is [`contracts/desktop/v1`](../../contracts/desktop/v1/README.md). The webview imports its TypeScript types; it does not copy them.

| Path | What it holds |
|---|---|
| `ui/` | `index.html`, `styles.css` and `src/*.ts`: the page |
| `test/` | Tests of the page's logic, run by Node without a browser |
| `harness/` | A development server that shows the same page in an ordinary browser, with the real broker behind it. It is not shipped. |
| `build.ts` | The frontend build: Node strips the types; nothing is bundled |
| `relay/` | The crate `fabric-desktop-relay`: the host's logic without Tauri. A member of the root Cargo workspace, so every CI runner tests it. |
| `src-tauri/` | The Tauri host. Its own Cargo workspace, because Tauri builds only where its platform libraries are. |

npm packages, all for development and pinned: `@tauri-apps/cli`, `typescript`, `@types/node`. The page loads no package at run time.

## The screens

The page has seven screens (CD-W08) and, above them, a strip that says what needs the owner now: the broker stopped, a store that cannot be opened with the broker's reason, the rule checker not running (with the cause the broker names and what you can do about it), that programs of agents cannot connect (only when the broker names a cause), each account whose sign-in waits for the owner or did not end connected (with "Go to Accounts and calendars"), how many requests wait for a decision, how many requests need the owner to check the calendar (with "Go to the first such request"), and how many agents wait for the owner to compare their code (with "Go to Agents").

| Screen | What it does | Owner methods |
|---|---|---|
| Review agent actions | The open requests and those that ended while the window was open, each with its state. The approval card; a card for a calendar list also says what the agent would see and what allowing it gives. For a request that names an event, the card and the details show the event as the broker sent it, worded by the request's state now: "Now: title" and so on while the request waits for your decision, "Before: title" where its change is or may be in the calendar, and "As Fabric saw it: title" in every other state, for instance for a request that a rule blocked or that you denied. A blocked request with its failing rule, the broker's explanation and its proof. The details of a request: the decision, the proofs, the authorization, the attempts, the calendar's event and what was released to the agent; for an applied change, under "Emails about this change", whether the emails about it are known to be sent; and, under "Fabric's own reads for this request", what Fabric read itself for the request, with "Older reads are not shown." when the broker left some out. For a request the owner must check in the calendar, its details say why Fabric asked and offer the answers, recorded in two steps ("Record it" or "Go back"). "Pause all agents" and "Resume all agents", and the line "Each agent, its Pause control and the permissions you gave it are under Agents.", whose last word is a link to the Agents screen. | `decide_request`, `get_request_details`, `get_proof`, `pause_agent`, `resolve_outcome` |
| Agent permissions | The profiles (Careful, Flexible and custom ones) and the ten rows of the profile shown. Puts a profile in force. Saves a custom profile; when the save would permit more than before, shows the rows the broker lists and asks the owner to confirm them. | `save_profile` |
| Agents | "Add an agent": which program it is ("Claude Desktop", "Claude Code" or "Codex desktop") and a name, with each problem shown at its field, and "Add agent". For an agent the owner added, a button shows the text for its program, read from the broker each time, with "Copy the text". A pending agent: "Not approved yet.", its code once its program has proved a key, "What approving allows", the box "I compared the two codes and they are the same." and "Approve". An approved agent: its facts, "Pause" or "Resume", "Remove" in two steps, and under "Permissions" each permission given to it, first the one it got when it was approved (for a built-in agent, the one the test build gave it), each with "Take back the permission" while it is in force. A test build's built-in agent has no "Remove" and no text for a program, and says "This agent is built into this test build. It cannot be removed." The removed agents, in a part that is closed at first. | `add_agent`, `get_agent_configuration`, `approve_agent`, `pause_agent`, `remove_agent`, `revoke_grant` |
| Accounts and calendars | The part "Connect a Google account", with its button. Then one part per account. For an account connected through Google: the lines about its connection as the broker reports it, and the controls "Sign in again", "List the calendars again" (only while it is connected) and "Disconnect", which asks first and offers "Go back", "Disconnect on this Mac only" and "Disconnect and ask Google to end the access". An account that is not connected through Google, a test build's built-in account about whose connection the broker reports nothing, says "This account is built into this test build. It has no sign-in." and has none of these controls. Under "Calendars agents may use", a checkbox per calendar; under "Agent Drafts calendar", "None" and each ticked calendar that Fabric writes to; then "Save the selection", which sends the whole selection with the account's revision. | `connect_google`, `refresh_calendars`, `disconnect_google`, `select_calendars` |
| Contacts | Groups of exact addresses and domains: new, change, delete. | `save_group` |
| Calendar preferences | The time zone, working hours, protected times, uninterrupted time, time between events and the calendars used for warnings. They are stored, and the warnings are CD-W09. Saving a changed set of warning calendars also makes the broker check again any request it was proving, or had allowed and not yet sent, at that moment. | `save_preferences` |
| Status | The connection with "Check connection", the store, the rule checker, under "Agents' programs" whether programs of agents can connect, the accounts with what the broker knows about each connection and their calendars as the broker reports them, with a link to "Accounts and calendars", and the activity. | `hello` |

The page decides nothing about permissions and keeps no state of the broker: after `hello`, `get_snapshot` and `subscribe` it shows what the snapshot and the notices carry. Every command carries a command id and the revision it was written against. A form of Agent permissions, Contacts or Calendar preferences whose stored version changed while the owner was editing keeps the owner's text, shows the stored values beside it, and can be saved only after the owner pressed "I have seen the current version"; a `conflict` answer leads to the same. On Accounts and calendars the owner's unsaved choices stay when the account changes, and the page says "This account changed while you were choosing. The list shows the current calendars; check your choice before you save." A command that got no answer is sent again with the same command id.

The broker of this build does not answer two commands the page sends: `connect_google` and `refresh_calendars`. It answers `unknown_method`, and the page shows "The broker of this build does not know this command yet, so nothing was done." So in this build no Google account can be connected and no list of calendars can be asked for again. It answers `disconnect_google`, but the page offers "Disconnect" only for an account connected through Google, and this broker never reports one. It answers `add_agent`, `approve_agent`, `remove_agent` and `get_agent_configuration`. An agent can be added: it is listed under "Agents" with "Not approved yet." and waits for its program to connect. It can be removed. No agent can be approved in this build: the owner approves an agent by the code of a key that its program proves when it connects, and no program can connect to this broker. The application holds no bridge program beside its broker, so the broker has no text for an agent's program, and the page shows "Fabric Calendar cannot find its bridge program, which the agent's program starts. Move Fabric Calendar into the Applications folder and open it from there." That advice does not apply to this build: moving the application does not give it a bridge program. With this broker the only approved agent is a test build's built-in one.

Not built: an agent's program connecting to Fabric Calendar (CD-W06), the local task entry (CD-W07), narrowing a request on the approval card, importing from Google contacts, listing requests that ended before the window opened, cancelling a request, and deleting a custom profile. The contract has commands for listing ended requests (`list_ended_requests`) and for deleting a custom profile (`delete_custom` in `save_profile`); the page does not send them. The page's part of connecting a Google account is built; the broker's part (CD-W05) is not in this build, so the Google parts of the screens were seen only through the replay stand-in ("Build and check").

In `ui/src` each screen has a model without the DOM and a view (`review`, `profiles`, `agents`, `calendars`, `groups`, `preferences`). `model.ts` is the core: the connection, the snapshot, the notices and the commands. `commands.ts` keeps one command of a screen in flight and in words, for the Review, Agents and Accounts and calendars screens. `nav.ts`, `status.ts` and `shell.ts` are the frame around the screens, and `text.ts` holds the words about requests. `accounts.ts` is the model of an account's connection to Google; its view is part of `calendars-view.ts`. The tests in `test/` drive the models against a fake host and judge every frame, sent or fed, with the contract's own checker.

## Build and check

```sh
sh scripts/verify-desktop.sh                      # typecheck, tests, host lint and tests
sh scripts/build-desktop.sh --configuration debug # target/debug/bundle/macos/Fabric Calendar.app
sh scripts/verify-desktop.sh --packaged           # the bundle, from a path with spaces
sh scripts/verify-desktop.sh --live-proofs        # the broker with the real Isabelle, never in CI
sh scripts/verify-desktop.sh --installed-proofs   # the bundle with an installed Isabelle, by hand, never in CI
```

`--live-proofs` runs the tests that need the real rule prover: the broker's live tests ([`apps/fabric-broker/tests/live.rs`](../fabric-broker/tests/live.rs)), the first of them alone and by name, and the rule theory's corpus. Install Isabelle first, by hand, with `sh scripts/setup-demo.sh`; the script never installs it and stops if it is missing. It takes Isabelle's place from the three variables of "The practice run", all three or none; with none, from the checkout (`.tooling/isabelle` and `isabelle`). Every test uses the test key in a temporary directory. The first run can take several minutes while Isabelle builds its session heap. The live proofs assert that the in-process stop of the prover is acknowledged within 1.5 s (the prover gives Isabelle at most 1.2 s to stop and then ends it), so run them on an otherwise idle Mac.

The bundle is arm64, for macOS 15.0 or later, and signed ad hoc. It holds the rule theory's two files in `Contents/Resources/isabelle/Fabric_Broker` (`ROOT` and `Fabric_Broker.thy`); `build-desktop.sh` and `--packaged` check that they equal the repository's and that nothing else, no `ROOTS` either, is beside them. `--installed-proofs` is described in "Installing the rule checker for the installed application". Developer ID signing, notarization and the DMG are CD-W11.

`verify-desktop.sh` also compiles the release broker, which has neither the test key nor the synthetic agent; it does not run it.

To see the page in a browser with the real broker behind it:

```sh
sh scripts/run.sh cargo build -p fabric-broker
cd apps/fabric-desktop && npm ci && npm run build
npm run harness -- --broker ../../target/debug/fabric-broker
```

The harness always starts the broker with the test key and the synthetic agent, in a new temporary data directory that it removes when it stops. It never opens the real store. Started with the three variables of "The practice run" set, it passes them to the broker, which then proves requests and uses the practice calendar; with one or two of them set it starts nothing. It never passes the two folders of the installed layout (`FABRIC_BROKER_APP_RESOURCES_DIR` and `FABRIC_BROKER_APP_SUPPORT_DIR`), which only the host sets, so without the three the broker it starts has no rule checker. On Unix it gives the broker the host's fixed `PATH` ("The three parts").

The harness has switches for states that are hard to reach by hand:

```sh
curl -X POST http://127.0.0.1:4317/harness/kill-broker     # the broker dies; the page shows "The broker stopped."
curl -X POST http://127.0.0.1:4317/harness/hold-store      # while no broker runs: another process holds the store's lock
curl -X POST http://127.0.0.1:4317/harness/release-store   # that process ends
npm run harness -- --broker harness/replay-broker.ts --port 4319
```

With the store held, "Restart broker" in the page starts a broker that cannot open its store, and the strip shows the broker's reason and "Read the current state again"; after the release the broker opens the store at the next request that comes five seconds or more after its last try. The last line runs a stand-in in place of the broker. It replays the contract's fixtures and changes nothing, to look at what this broker cannot show yet, or shows only in the practice run: a blocked request with its proof, a request that was carried out, a failure, requests that no proof decided (each with the reason the broker recorded), several agents, an account that needs a new sign-in, the causes of a rule checker that is not running, one after the other, and a card that offers three durations (made in the stand-in, since no fixture proposes more than one request). It is for looking at the page and never evidence for a gate.

With `FABRIC_DESKTOP_TRACE=1` the host writes one line per relayed frame to stderr: the method, the id, the sequence and the size, never the content.

## The store

The broker keeps everything it decides in one SQLite database encrypted with SQLCipher (Apple's CommonCrypto, a raw 256-bit key): requests, approvals, grants, sessions, the command table, a hash-chained ledger of every change, and an access audit. One broker writes it at a time (`broker.lock`); a second one answers `store_unavailable`. A killed broker loses nothing it had answered for: the next start checks the file, the ledger and the invariants, ends every session of the previous run and its session grants (`broker_restart`), voids unused authorizations, and keeps pending requests, until-revoked grants, approvals and the command table, so deciding the same way again after a restart gets the same answer.

| What | Where |
|---|---|
| The store | `~/Library/Application Support/ai.paracels.fabric.calendar/broker/broker.db` (with `-wal` and `-shm`), the directory mode 0700 and the files 0600 |
| Its lock | `.../broker/broker.lock`; the backups taken before a migration: `.../broker/backups/` |
| The store key | The login Keychain, a generic password: service `ai.paracels.fabric.calendar.store`, account `database-key-v1` |
| The store key of a scratch run | In a debug build given `FABRIC_DESKTOP_DATA_DIR` and no test key: the login Keychain, a generic password: service `ai.paracels.fabric.calendar.store.debug`, account `database-key-v1`; the store and its lock are then in `broker/` of that directory |

The first launch creates the key and the store. macOS asks once whether Fabric Calendar may use the Keychain item, and again after every rebuild, because an ad-hoc signed build is a new code identity. If the Keychain refuses, the page shows the store as refused and nothing is written in plain text.

All scratch runs of a debug build without the test key share the one debug item, and none of them reads or makes the product's item. To see this by hand, which is optional: start the debug build from Terminal with `FABRIC_DESKTOP_DATA_DIR` set to a new directory and no other variable; in Keychain Access the service `ai.paracels.fabric.calendar.store.debug` has one item, made by the first such run, and no new item of the service `ai.paracels.fabric.calendar.store` appears. Then quit, delete that item and remove the directory. A scratch store made by an earlier build with the product's key no longer opens from the host, and nothing in it is changed: the strip says "The broker cannot open its store." with "The store exists but its key is missing from the Keychain. Nothing was changed; restore the key or move the store aside.", or, when another scratch run has already made the debug item, with "The store key does not open the store. Nothing was changed; restore the right key or move the store aside." Use a new scratch directory instead.

A one-request grant of a change or a list stays live until its request is terminal, also while the request is `applied` or `outcome_unknown`: retries of the same change need it, and no other request can use it. A read's one-request grant stays live after the read ends with its result held, until that result is released to the agent through a second request, `fabric_request_result`, or purged after 24 hours or when its account is disconnected; only a request for that result can use it then. No agent of this build makes a read. No request rests in `applied`: a confirmed change that fits the approval is settled to `reconciled` in the same commit. In the product nothing reaches `outcome_unknown` before CD-W05, because no calendar is attached.

The bundle will ship SQLCipher (BSD-3-Clause) and rusqlite (MIT); their notices go into the bundle with CD-W11.

## The synthetic demonstration

A debug build can show requests before an agent can connect. Start it from Terminal, never against the real store:

```sh
sh scripts/build-desktop.sh --configuration debug
FABRIC_DESKTOP_DATA_DIR="$(mktemp -d)" FABRIC_BROKER_KEY_SOURCE=test FABRIC_BROKER_SYNTHETIC_AGENT=1 \
  "target/debug/bundle/macos/Fabric Calendar.app/Contents/MacOS/fabric-desktop"
```

`FABRIC_DESKTOP_DATA_DIR` moves the single-instance lock and the store to that scratch directory; the store opens with the public test key, so it never touches the Keychain. Once the window has subscribed, "Synthetic agent (test build)" and a synthetic account appear, and about a second later the agent proposes an event; the request waits for your decision. Without the rule prover's variables ("The practice run") and with no Isabelle installed in the scratch directory, its classifier is a stand-in that always asks you and never permits, so an approval creates a grant and the request ends "undecided". For a card of this run the broker proposes "Only this request" and refuses a longer choice: a run without the rule prover cannot carry out a change, so a lasting permission would serve nothing. The agent proposes once more after the first request ends, two requests per run. Quit and start again with the same directory (write it down instead of `$(mktemp -d)`): pending requests and decisions are still there.

Alone, with no `FABRIC_BROKER_KEY_SOURCE` or with the value `keychain`, `FABRIC_DESKTOP_DATA_DIR` moves the lock and the store too, and the host sends the broker the key source `keychain-debug`: the store's key is kept in the Keychain under the service `ai.paracels.fabric.calendar.store.debug`, never under the product's ("The store"). With the test key the broker never touches the Keychain. The host refuses the test key or the synthetic agent without `FABRIC_DESKTOP_DATA_DIR`, and the synthetic agent without the test key. With any key source it refuses a `FABRIC_DESKTOP_DATA_DIR` that is the application's data directory or lies inside it, without regard to letter case, also through a link; it refuses a path with a `..` component, and one it cannot resolve. It also refuses, in any letter case and also through a link, a path that holds the folders `Library`, `Application Support` and `ai.paracels.fabric.calendar` one inside the other, which is an application data directory of Fabric Calendar under any home folder, and a scratch directory whose `broker` entry is a link into the application's data directory. It refuses `FABRIC_BROKER_KEY_SOURCE=keychain-debug` set by hand: only the host sends that value. After each of these refusals the strip says "Fabric Calendar is not installed correctly." with the host's reason under "Details", and nothing is locked or started. A release host ignores all of these variables, the rule prover's three too, and always passes the installed layout ("Installing the rule checker for the installed application"); it never sends the test key, the key source `keychain-debug` or the synthetic agent. A release broker started by hand refuses all three with exit code 78.

## The practice run

A debug build can show the whole path of a request: the agent asks, you approve, the real rule prover (Isabelle) proves it, Fabric authorizes it once, carries it out and records it. It is carried out on a practice calendar that exists only in the broker's memory, in debug builds, with the synthetic agent and the test key. **Everything in this run is practice data.** No real calendar changes, nothing reaches Google, and the practice calendar is gone when the broker stops.

Prepare once, by hand: `sh scripts/setup-demo.sh` installs Isabelle in `.tooling/isabelle` of the checkout. Then build the debug application and start it from the checkout's root, with a new scratch directory each time:

```sh
sh scripts/build-desktop.sh --configuration debug
D="$(mktemp -d)"
FABRIC_DESKTOP_DATA_DIR="$D" FABRIC_BROKER_KEY_SOURCE=test FABRIC_BROKER_SYNTHETIC_AGENT=1 \
FABRIC_BROKER_ISABELLE_HOME="$PWD/.tooling/isabelle/Isabelle2025-2" \
FABRIC_BROKER_ISABELLE_USER_HOME="$PWD/.tooling/isabelle/home" \
FABRIC_BROKER_RULES_DIR="$PWD/isabelle" \
  "target/debug/bundle/macos/Fabric Calendar.app/Contents/MacOS/fabric-desktop"
```

The three `FABRIC_BROKER_ISABELLE_HOME`, `FABRIC_BROKER_ISABELLE_USER_HOME` and `FABRIC_BROKER_RULES_DIR` go together, as absolute paths: with one or two of them the host starts no broker. Without any of them the host passes the two folders of the installed layout instead, `FABRIC_BROKER_APP_RESOURCES_DIR` and `FABRIC_BROKER_APP_SUPPORT_DIR`, which it computes itself and never takes from its environment; the broker then looks for Isabelle only in `Isabelle2025-2` of the host's folder, here the scratch directory, and never anywhere else. The host gives the broker no `PATH` of its own: on Unix the broker gets the fixed `/usr/bin:/bin:/usr/sbin:/sbin`, where Isabelle's scripts find the system tools they call ("The three parts"). The same run in a browser, once "Build and check" has built the broker and the page: from the checkout's root, keep the root in a variable before `cd`, because a `$PWD` written after it would point into `apps/fabric-desktop` and the broker would refuse the paths.

```sh
R="$PWD"
cd apps/fabric-desktop
FABRIC_BROKER_ISABELLE_HOME="$R/.tooling/isabelle/Isabelle2025-2" \
FABRIC_BROKER_ISABELLE_USER_HOME="$R/.tooling/isabelle/home" \
FABRIC_BROKER_RULES_DIR="$R/isabelle" \
  npm run harness -- --broker ../../target/debug/fabric-broker
```

The words "the calendar" in the request states mean the practice calendar in this run, as the practice line under the page's title says. What you see:

1. The build line under the title reads "Development build. Broker: fabric-broker, build 0.1.0 CD-W04 synthetic practice."; below it the practice line says that a request is carried out only on practice data and that nothing changes a real calendar. The strip says "The rule checker is starting." with "Until it is ready, nothing an agent asks for is done. A request that Fabric does not list was refused at once. One that is listed ends as not done if you allow it now." The first start can take several minutes while Isabelle builds its session heap; later starts take seconds.
2. That entry of the strip goes away. The Status screen says "Running." under "Rule checker", and its activity has "Rule checker: Running. Store: Open". The Agents screen says "Connected." under "Synthetic agent (test build)". The agent proposes only once the rule checker is ready.
3. Request A, "Create an event, from Synthetic agent (test build)": "Received, checking", then "Waiting for your decision", with the approval card. "Why you are asked" names "Rule: authority", and "Show the proof" opens the Isabelle proof of that ruling. Allow it for "Only this request", the only duration the broker proposes here: the Careful profile asks before a create in this calendar, and the broker proposes a lasting permission only where the profile allows the create.
4. Request A goes on: "You allowed it; Fabric checks it once more before it is done", "Fabric checks it once more before it is done", "Allowed; waiting to be sent to the calendar", "Being sent to the calendar", then "Done and confirmed". Some of these pass quickly; the activity on the Status screen lists each. The event was made on the practice calendar, whose answer confirmed it, so the request is finished. Its details list the decision, both proofs (the ruling and the check before carrying it out), the authorization and the attempt; under "In the calendar", "Event in the calendar" with the event's id and "Its version in the calendar" "1"; and "Emails about this change" with "No email was asked for with this change."
5. Request B, "Delete an event", of an event on the practice calendar that Fabric did not make: "Blocked by a rule", with "Rule fabric_created: Only events that Fabric created may be deleted." and the proof's id. Nothing asks you; the rule prover blocked it. "Show the proof" shows the proof: outcome "Blocked", failing rule `fabric_created`.
6. Request C, "Change an event", moves A's event by 30 minutes and notifies nobody: a card. Allow once; it ends "Done and confirmed".
7. Request D, "Delete an event", deletes A's event and notifies nobody: a card (a delete always asks). Allow once; it ends the same way. The agent's script is finished.

If request A ends any other way, C and D are skipped and B still runs. When something fails, nothing is carried out:

- Without the three variables (and with no Isabelle installed in the scratch directory) the synthetic agent works as in "The synthetic demonstration": a card, then "Not done: Fabric could not prove that it is allowed".
- One or two of the variables, or a path that is not absolute: the strip says "Fabric Calendar is not installed correctly." with the host's reason under "Details", and no broker starts.
- A path that holds no Isabelle or no rule theory stops the broker at start: the strip says "The broker stopped." with its exit code under "Details", and the Terminal shows the broker's one line naming the variable and the path.
- A rule theory that is not the one the broker was built with leaves the rule checker not running for the run: the strip says "The rule checker is not running."
- If Isabelle stops, or does not answer within a check's limit and a few seconds more, the request ends "Not done: Fabric could not prove that it is allowed". The strip says the rule checker is not running, then that it is starting, and the entry goes away when it is ready again.
- A check that reaches its limit (30 s, or less for a request that waited behind other checks: its time ends at the request's deadline) ends the request the same way, and the rule checker keeps running. With the full 30 s the request has an undecided proof and the strip shows nothing. A request that waited ends at its deadline without a proof, since Isabelle's answer comes after it, and the strip may say for a moment, until Isabelle answers, that the rule checker is not running.

Use a new scratch directory for every practice run. A restart of the broker starts a fresh practice calendar, while the store keeps the requests that were done: on a reused directory those requests show done for events the practice calendar no longer has. A change that was being sent to the calendar when the broker stopped, or whose outcome Fabric did not know yet, is read back from the fresh practice calendar after the restart, and that calendar does not hold A's event: a create ends "Not done, as far as Fabric saw: it read the calendar again and did not find the change" after a second read about a minute later, a delete of A's event ends "Done and confirmed", and a change of A's event waits for you as "Needs you to check the calendar: Fabric could not confirm that this was done as allowed", with "When Fabric checked, the calendar showed the event as deleted or did not find it." under "Why Fabric asked you".

## Installing the rule checker for the installed application

The application does not carry Isabelle. Opened from Finder, or from Terminal without the three variables of "The practice run", it looks for Isabelle2025-2 in its own folder, `~/Library/Application Support/ai.paracels.fabric.calendar/Isabelle2025-2`, once each time it starts. Install it there once, from the checkout's root:

```sh
sh scripts/install-isabelle.sh
```

The script downloads the pinned Isabelle2025-2 archive for macOS (about 1.7 GB) from the Isabelle site with curl, checks its size and SHA-256 (the same pin as `scripts/setup-demo.sh`) before it unpacks anything, unpacks it (about 3.5 GB) and moves it into place in one step. It creates the application's folder, with mode 0700, only when that folder is missing; it never touches the store in `broker/`, needs no administrator rights and runs nothing from the archive. `--archive <file>` takes an archive already on disk instead, for example `.tooling/isabelle/download/Isabelle2025-2_macos.tar.gz` after `sh scripts/setup-demo.sh`; `--url <url>` downloads from another place; `--support-dir <dir>` installs into another folder, given as an absolute path, for tests. When Isabelle2025-2 is already there it says so and changes nothing. When the folder `Isabelle2025-2` holds something else it stops and asks you to move that away; it deletes nothing it did not create. Its last line is "Isabelle2025-2 is installed in <folder>/Isabelle2025-2. Quit Fabric Calendar and open it again to use it.": the application looks for Isabelle only when it starts, so quit it and open it again.

The first start after the installation builds Isabelle's session heap in `isabelle-user-home` beside it. Meanwhile the strip says "The rule checker is starting.", and the broker refuses an agent's new request and records nothing; no agent's program can connect yet (CD-W06), and a test build's practice agent proposes only once the rule checker is ready. The rule prover's own tests say that this build takes about half a minute; on a slower Mac it takes longer. Later starts take seconds. When the application has been moved to another folder, its first start builds the heap again.

Without Isabelle in that folder, or with another version there, the application still opens, and nothing is carried out. The strip says "The rule checker is not running." and its text begins "This run has no rule checker. Nothing can be done about it in this run." That is the sentence for a run without a rule checker; here the remedy is the script above, and a sentence of its own comes with the next version of the contract. Started from Terminal, the broker writes one line that says why, for example `fabric-broker: Isabelle2025-2 is not installed: "<folder>/Isabelle2025-2" holds no file bin/isabelle; the rule prover does not run in this run`. A test build opened without the variables uses the same folder and the real store: with Isabelle installed it proves requests, and an approved request still ends "undecided", because nothing can carry it out before CD-W05.

To check all of this by hand, never in CI:

```sh
sh scripts/verify-desktop.sh --installed-proofs
```

It needs the debug bundle ("Build and check"), the archive in `.tooling/isabelle/download/` (it never downloads) and about 4 GB free. It installs Isabelle with the script into a scratch folder, runs the script again and twice with a wrong archive (a small file, and one of the pinned size), then starts a copy of the bundle with that scratch folder, the test key and the synthetic agent, and waits up to 15 minutes for the first request, which the practice agent makes only once the rule checker is ready, so that request shows that the rule checker became ready in the installed layout; it also checks that the host passed the installed layout and that the broker did not report Isabelle as not installed, since a run without Isabelle is a synthetic run that proposes too. After it kills the application it started, it checks that the heap was built in the scratch folder. Its last step runs the broker's live test `a_request_is_proved_through_the_installed_layout` against the scratch installation and the copy's `Contents/Resources`, which proves one request through the installed Isabelle, and then checks that no process of the run is left, that the bundle's signature still verifies and that nothing was written into the bundle. It never uses the Keychain or the application's real folder.

## Identifiers

The owner's prefix is `ai.paracels.fabric`.

| What | Identifier | State |
|---|---|---|
| The application bundle | `ai.paracels.fabric.calendar` | In `src-tauri/tauri.conf.json` |
| The broker executable | `ai.paracels.fabric.calendar.broker` | Proposed for CD-W11; today the bundler signs it under its file name |
| The MCP bridge | `ai.paracels.fabric.calendar.bridge` | Proposed for CD-W06 and CD-W11 |
| The store key in the Keychain | service `ai.paracels.fabric.calendar.store`, account `database-key-v1` | Confirmed by the owner (CD-W04, question Q2) |
| The store key of a scratch run | service `ai.paracels.fabric.calendar.store.debug`, account `database-key-v1` | Used by a debug build given `FABRIC_DESKTOP_DATA_DIR` and no test key; a release build never uses it |

Fabric Calendar's Keychain items whose service ends in `.debug` come from developer runs with a scratch directory, and those whose service ends in `.test` come from tests the owner runs by hand. Both may be deleted: a scratch store then no longer opens, and an agent of a debug build must pair again. Only the services with neither ending belong to the product.

Outside the bundle the host keeps `~/Library/Application Support/ai.paracels.fabric.calendar/instance.lock`, the single-instance lock, and the broker keeps its store in `broker/` beside it ("The store"); once the rule checker is installed, `Isabelle2025-2` and `isabelle-user-home` are there too ("Installing the rule checker for the installed application").

## What a person has to check

`scripts/verify-desktop.sh --packaged` cannot press a key in the application's window, so these checks need a person at the Mac. They are part of gates CD-G1b and CD-G3a and are not done until the owner has run them. The steps of parts A, B and E were walked by keyboard in a browser with the same broker behind the page (the harness, "Build and check"); the packaged window uses another web engine, and VoiceOver was not run. In part A, step 2 and the steps touching the Agents screen and the Accounts and calendars screen were changed with the screens for schema version 3 and have not been walked since. Part G has not been walked by anyone yet; its steps 6 and 9 were changed again with the screens for Google. Its steps 7 to 9 were changed again when the broker began to save a selection of calendars, and its step 3 when the broker began to add and remove agents. Part H has not been walked either. Part I was seen in a browser with the real broker of a practice run behind the page, with a script pressing the controls; nobody has walked it.

Prepare. Parts A, B, D and E need requests, and part G the synthetic agent and account, so they run the synthetic demonstration in a scratch directory; part C also checks the real store.

```sh
sh scripts/build-desktop.sh --configuration debug
mkdir -p "$HOME/Desktop/Fabric test folder"
rm -rf "$HOME/Desktop/Fabric test folder/Fabric Calendar.app"
cp -R "target/debug/bundle/macos/Fabric Calendar.app" "$HOME/Desktop/Fabric test folder/"
SCRATCH="$(mktemp -d)"; echo "$SCRATCH"
fabric_demo() {
  FABRIC_DESKTOP_DATA_DIR="$SCRATCH" FABRIC_BROKER_KEY_SOURCE=test FABRIC_BROKER_SYNTHETIC_AGENT=1 \
    "$HOME/Desktop/Fabric test folder/Fabric Calendar.app/Contents/MacOS/fabric-desktop"
}
fabric_demo
```

"Open the application" below means `fabric_demo` in that Terminal window; quit with Command+Q.

On macOS the Tab key reaches buttons and radio buttons only when **System Settings, Keyboard, Keyboard navigation** is on. This is the rule for every Mac application, and a person who works by keyboard has it on. Turn it on for parts A, E, G and H. Without it, Option+Tab does the same in the webview.

### A. Keyboard only: the requests

Do not touch the mouse or the trackpad after the window is in front.

1. Wait about two seconds. The strip at the top says "The rule checker is not running." and "1 request waits for your decision." The screen "Review agent actions" lists "Create an event, from Synthetic agent (test build)" as "Waiting for your decision", with the approval card. The synthetic classifier answers at once, so "Received, checking" may be on the page only briefly. A line under the state says how many milliseconds after receipt the request was on the page. Expected: at most 500 ms.
2. Press Tab eight times: the seven screens of the navigation, then "Review the waiting requests" in the strip, each with a visible outline. Press Return. Expected: focus is on the request's heading.
3. Read the card. Under "How long this approval lasts" it says "Only this request." and offers no choice: in this run no card offers a longer permission. Press Tab. Expected: focus is on "Show the proof".
4. Press Tab twice. Focus is on "Deny", then on "Allow". Press Escape. Expected: the state still says "Waiting for your decision".
5. With focus on "Allow", press Return. Expected: the card closes with "You allowed this, for this one request.", focus is on the request's heading, and the state changes to "Fabric checks it once more before it is done" and then to "Not done: Fabric could not prove that it is allowed". If the broker recorded why, a line under it says so; in this run it would read "Reason: The rule checker was starting or not running." That state is correct here: this run has no rule prover.
6. One or two seconds after the first request ended a second request arrived, another "Create an event", listed after the first. Press Tab until focus is on "Deny" of its card, and press Space. Expected: "You denied this."
7. Go to "Agents" in the navigation and press Return. Expected: only the Agents screen is shown and focus is on its heading. Under "Synthetic agent (test build)", under "Permissions", "See the names of your calendars, until you take it back" is listed first as "In force.": the built-in agent has it from its first start. The permission of step 5 is listed as "Ended while this window was open.", with "The one request it was given for has ended." in its last line, and it has no "Take back the permission" button, because it has ended. Taking a permission back is in part F.
8. Press Tab until focus is on "Pause Synthetic agent (test build)", and press Return. Expected: the agent's state says "Paused.", and the button now reads "Resume" and still has the focus. Press Return again. Expected: "Connected."
9. Go to "Status" in the navigation and press Return. Expected: only the Status screen is shown and focus is on its heading. Press Tab to "Check connection" and press Space. "Last check" shows a round-trip time. This is the echo.

### B. The broker dies and is restarted

1. Quit, run `SCRATCH="$(mktemp -d)"` for a fresh directory, and open the application again. Wait for the first card; do not decide.
2. In Terminal: `pkill -KILL -x fabric-broker`.
3. Expected in the window: the strip says "The broker stopped." with "Details: killed by signal 9" and a "Restart broker" button, and the card's two buttons are disabled with the text that the request is read again after the restart.
4. Wait ten seconds. Expected: nothing restarts by itself. `pgrep -x fabric-broker` prints nothing.
5. Tab to "Restart broker" and press Return. Expected: that entry of the strip goes away. The same request is back from the store, still waiting for your decision; the card is usable again after the page reads it once more, and "Allow" works. The synthetic agent of the new run proposes its own requests after that; the restarted broker does not make the old request again.
6. Quit and open the application again with the same `$SCRATCH`. Expected: the decision of step 5 is still there (the request is no longer listed as waiting), and no request is listed twice.

### C. A second launch and Quit

1. With the application open, open a second Terminal window. `fabric_demo` is defined only in the first window, so give the whole command there, with the directory that the first window printed:

   ```sh
   SCRATCH=<the same directory>
   FABRIC_DESKTOP_DATA_DIR="$SCRATCH" FABRIC_BROKER_KEY_SOURCE=test FABRIC_BROKER_SYNTHETIC_AGENT=1 \
     "$HOME/Desktop/Fabric test folder/Fabric Calendar.app/Contents/MacOS/fabric-desktop"
   ```

   Expected: a second window whose strip says "Fabric Calendar is already open." and has no restart button. `pgrep -x fabric-broker` prints one process id. Close the second window.
2. Press Command+Q in the first window. Expected: `pgrep -x fabric-broker` prints nothing within two seconds.
3. Open the copied application from Finder, without the variables: this is the product's store. Expected: on the first launch macOS asks whether Fabric Calendar may use its Keychain item; allow it. The strip says "The rule checker is not running." and nothing else (if Isabelle was installed with `sh scripts/install-isabelle.sh`, it says "The rule checker is starting." instead, and then nothing); the Status screen says "Running and up to date", the store "Open." and "No account is connected."; no request, permission or agent is listed. `ls -l "$HOME/Library/Application Support/ai.paracels.fabric.calendar/broker"` lists `broker.db` and `broker.lock`, owner-only. Quit.

### D. VoiceOver

Turn VoiceOver on with Command+F5. Open the application as in "Prepare" (`fabric_demo`, with a fresh `$SCRATCH`).

1. Press VO+U (VO is Control+Option), choose Headings. Expected: "Fabric Calendar" at level 1; "Review agent actions" at level 2; "Requests" and "Agents" at level 3; at level 4 one heading per request, named after what the agent wants and who asks. The agents and their permissions are on the Agents screen, not here. Choose Landmarks. Expected: a banner, the navigation "Screens", the region "Needs your attention", main, and the region "Review agent actions".
2. Do nothing for four seconds after opening. Expected: VoiceOver says "A request needs your decision: Create an event, from Synthetic agent (test build)." without the VoiceOver cursor moving.
3. Move to the request's heading and read on with VO+Right arrow. Expected order: the state; the line about milliseconds; then the card: Who asks; Where its data goes; In the agent's own words (not checked by Fabric); What it wants to do; Account; Calendar; Title; Starts; Ends; Place; Description; Who is notified; the group "How long this approval lasts" with "Only this request." and the sentence that Fabric offers a longer permission only where it would also serve later requests; Why you are asked, with the rule; This card expires; the proof's id; "Show the proof" with the proof's id, a collapsed button; "Deny, button"; "Allow, button"; "Details of Create an event, from Synthetic agent (test build)", a collapsed button. Each value is read after its term.
4. On "Allow" press VO+Space. Expected: VoiceOver says "You allowed this, for this one request." and the cursor is on the request's heading, not lost at the top of the window.
5. Run `pkill -KILL -x fabric-broker` in Terminal and return to the window. Expected: VoiceOver says "The broker stopped. Nothing can be decided until you restart it." Move to "Deny" in an open card: VoiceOver says it is dimmed and reads the text beside it that explains why.
6. Move to "Restart broker" and press VO+Space. Expected: "The broker is running." and, when the card is usable again, "You can decide again: …".
7. Press Escape with the VoiceOver cursor on "Allow" of an open card. Expected: "Nothing was decided. The request is still waiting for you."
8. Open "Agent permissions" from the navigation. Expected: VoiceOver reads the heading "Agent permissions". The group "Profile shown below" has the radio buttons "Careful, built in, in force" and "Flexible, built in". Each of the eight rows is a group named after what it covers, with the radio buttons Allow, Ask and Block and one sentence that says what the chosen one means; "Delete events" and "Delete a calendar or change who it is shared with" have no buttons and say why.
9. Choose "Ask" in the first row, move to "Save as a custom profile" and press VO+Space while the name is empty. Expected: VoiceOver says "Give the profile a name." and the cursor is in the field "Name of the new profile".

Write down what VoiceOver said where it differs from these lines, and the macOS version.

### E. Keyboard only: the other screens

Open the application as in "Prepare", with a fresh `$SCRATCH`. Do not touch the mouse or the trackpad. The screens "Agents" and "Accounts and calendars" are in part G.

1. Open "Agent permissions". Expected: "Careful" is chosen in "Profile shown below" and tagged "built in" and "in force"; "Put Careful in force" is dimmed with "Careful is in force already." beside it.
2. Press the Right arrow in the profile list. Expected: the rows show Flexible. Tab to "Put Flexible in force" and press Return. Expected: Flexible is tagged "in force". Choose Careful again and put it in force.
3. With Careful shown, Tab to the row "Read the details of events" and press the Left arrow: "Allow". Expected: under the row "Now in Careful: Ask"; Careful is tagged "unsaved changes"; a field "Name of the new profile" is there, after the rows. Type a name. Tab to "Save as a custom profile" and press Return. Expected: a box "This profile permits more than before:" with "Read the details of events: from Ask to Allow"; focus is on its heading. Tab to "Confirm and save" and press Return. Expected: the new profile is in the list, chosen, tagged "custom, version 1"; Careful is still "in force".
4. Open "Contacts". Tab to "New group" and press Return. Expected: focus is on the heading "New group". Type a name; in "Addresses, one per line" type `Ana.B@Example.COM` and, on a second line, `not an address`. Expected: "Line 2 is not an address: not an address" under the field, and the same beside the dimmed save button. Remove the second line, Tab to "Save the new group" and press Return. Expected: the group is listed with "1 address and 0 domains." and focus is on its heading.
5. Tab to "Edit the group" of that group and press Return. Expected: the address reads `Ana.B@example.com`: its part before the @ as typed, its domain in lower case. Tab to "Discard changes" and press Return. Tab to "Delete the group" and press Return. Expected: the question "Delete …? Permissions that name it end.", with focus on "Keep it". Tab to "Yes, delete the group" and press Return. Expected: "No group yet."
6. Open "Calendar preferences". Expected on a first run: the time zone is empty, "Set my working hours", "Keep a block of free time" and "Leave time between events" are off, there is no protected time, and "Save preferences" is dimmed with "Nothing has changed." Tab to "Use this computer's zone" and press Return. Tab to "Set my working hours" and press Space. Expected: no day is chosen and both times are empty, and the save button's text names what is missing. Choose days with Space, type the two times, Tab to "Save preferences" and press Return. Quit and open the application again with the same `$SCRATCH`. Expected: the values are still there.
7. A store that cannot be opened. Quit. In a second Terminal window start the broker of the bundle by hand on the same store; it waits for input and holds the store's lock:

   ```sh
   SCRATCH=<the same directory>
   FABRIC_BROKER_DATA_DIR="$SCRATCH/broker" FABRIC_BROKER_KEY_SOURCE=test \
     "$HOME/Desktop/Fabric test folder/Fabric Calendar.app/Contents/MacOS/fabric-broker"
   ```

   Open the application in the first window. Expected: the strip says "The broker cannot open its store." with the broker's reason ("Another Fabric Calendar broker is using the store. …") and a button "Read the current state again"; no screen can save anything, and each save button says why. Press Control+D in the second window, wait five seconds, Tab to "Read the current state again" and press Return. Expected: the entry goes away and the screens show the stored state.

### F. A card with three durations

This part needs the practice run: in the synthetic demonstration without the rule checker no card ever offers more than "Only this request". In the practice run a card offers more only for a "Create an event" that the profile in force allows: that is request A, and only if Flexible was in force when its card opened. Its steps were walked in a browser with the duration rule's broker behind the page (the harness, "Build and check"), before that rule was merged, by keyboard but for step 1: the rule checker was ready within seconds, so a script put Flexible in force. The way out at the end of step 1 was walked with the harness's kill switch and "Restart broker" in place of quitting. Not walked in the packaged window. Steps 2 to 5, which touch the Agents screen and the card's note about sessions, were changed with the screens for schema version 3 and have not been walked since.

1. Start the practice run ("The practice run") with a fresh scratch directory and write the directory down. While the strip says "The rule checker is starting.", open "Agent permissions", choose Flexible and put it in force (part E, step 2). Expected: Flexible is tagged "in force" before the first request arrives. The first start leaves minutes for this, a later start only seconds. A card keeps the durations it had when it opened: if request A's card was there before Flexible was in force, it says "Only this request." and stays so. Then quit and start the practice run again with the same directory. Flexible is still in force. A request of the first start that still waits is listed again and its card still says "Only this request."; use the "Create an event" that the new start adds, the last request in the list.
2. Go back to "Review agent actions" and use the card of request A, "Create an event, from Synthetic agent (test build)". Expected: "How long this approval lasts" has three radio buttons, "Only this request", "Until this agent's current session ends" and "Until I take it back", and "Only this request" is selected. Under the choices a note begins "A session ends when the agent's program closes or quits".
3. Press Tab to the radio buttons and press the Down arrow twice. Expected: "Until I take it back" is selected, and a sentence under the choices says that the permission covers more than the request shown: every new event this agent creates in the calendar shown above, for as long as the permission lasts. Press the Up arrow twice. Expected: "Only this request" is selected and the sentence is gone; the note about sessions stays.
4. Choose "Until I take it back" again, press Tab to "Allow" and press Return. Expected: the card closes with "You allowed this. The permission lasts until you take it back." Go to "Agents" in the navigation and press Return. Expected: under "Synthetic agent (test build)", under "Permissions", the new permission, "Create an event, until you take it back", is listed as "In force." after the permission to see the names of your calendars, with "Until you take it back. It has no end date." and the profile it was given under.
5. Both permissions have a button "Take back the permission", and the one of "See the names of your calendars, until you take it back" comes first. Press Tab past it until focus is on the one under "Create an event, until you take it back", and press Return. If you take back the other one, the test build never gives it back in this scratch directory, and each list of the agent then waits for a card. Expected: the permission stays on the page as "Ended while this window was open.", with "You took it back." in its last line, and focus is on its heading.

### G. Keyboard only: the Agents screen and the Accounts and calendars screen

Nobody has walked this part by keyboard yet: not in a browser, not in the packaged window, and not with VoiceOver. The texts expected in steps 1 to 4 and 6 to 8, and in step 9 before the restart, were seen once in a browser with the same broker behind the page (the harness, "Build and check"), with a script pressing the controls: the save of step 7 and what steps 8 and 9 show after it when the broker began to save a selection of calendars, what the screens for Google added to steps 6 and 9 with those screens, the permission of step 4 when the test build began to give its built-in agent one, what step 3 shows after "Add agent" and after "Remove" when the broker began to add and remove agents, the rest before them. The link of step 5 and the restart of step 9 were not seen. Open the application as in "Prepare", with a fresh `$SCRATCH`, and do not decide its requests. Do not touch the mouse or the trackpad. The broker of this build adds and removes an agent, but no agent's program can connect to it and it has no text for an agent's program ("The screens"), so an added agent can be seen waiting and removed here, but not its code, its approval or the text for its program. Nor does it connect a Google account, so of the parts for Google only "Connect a Google account" and the built-in account's line can be seen here; the rest is in part H.

1. Open "Agents". Expected: under the heading the line "The sign-in to your calendar accounts stays with Fabric Calendar. An agent never receives it: it asks Fabric Calendar, which acts only as your rules and your decisions allow."; the parts "Add an agent" and "Agents"; no part for removed agents.
2. Without choosing a program or typing a name, Tab to "Add agent" and press Return. Expected: "Choose which program it is." under the choice "Which program is it?" and "Give the agent a name of 1 to 200 characters." under the field "Name"; focus is on "Claude Desktop", the first program.
3. Press Space. Expected: "Claude Desktop" is chosen and "Choose which program it is." goes away. Tab to "Name" and type a name. Expected: "Give the agent a name of 1 to 200 characters." goes away. Tab to "Add agent" and press Return. Expected: no program is chosen and "Name" is empty again; under "Agents" a new agent is listed with the name you typed as its heading, which has the focus. Under the heading: "Not approved yet.", "Waiting for Claude Desktop to connect." and "Paste the text for Claude Desktop into it and use Fabric Calendar from there once. A code then appears here."; the button "Hide the text for Claude Desktop", with "Fabric Calendar cannot find its bridge program, which the agent's program starts. Move Fabric Calendar into the Applications folder and open it from there." under it in place of a text (this build has no bridge program, and moving the application does not give it one); "What approving allows" with its list; no box to tick and no code; "Approve", dimmed, and "Remove", with "Compare the codes first." beside them. The agent has no facts and no "Permissions". Press Tab until focus is on "Remove" and the agent's name, and press Return. Expected: a question that begins with "Remove" and the agent's name and ends "A removed agent cannot be brought back; its record stays.", with focus on "Keep it". Tab to the button "Remove" with the agent's name and press Return. Expected: the agent is no longer listed under "Agents", and focus is on the button "Removed agents: 1", which opens the part of removed agents.
4. Read the agent under "Agents". Expected: the heading "Synthetic agent (test build)", "Connected.", the line "This agent is built into this test build. It cannot be removed.", its facts with "Where its data goes" and "Paused" "No", and under "Permissions" one permission, "See the names of your calendars, until you take it back", "In force.", with "How long it lasts" "Until you take it back. It has no end date.", "Given" with the time and "By this test build, to its built-in agent", and no "Given for request". It has no "Remove" and no button for the text of a program. Press Tab until focus is on "Pause Synthetic agent (test build)", and press Return. Expected: "Paused.", the fact "Paused" says "Yes: it can do nothing until you resume it", and the button now reads "Resume" and still has the focus. Press Return again. Expected: "Connected." and "Paused" "No".
5. Go to "Review agent actions" in the navigation and press Return. Expected: under "Agents" the line "Each agent, its Pause control and the permissions you gave it are under Agents.", then "Pause all agents" and "Resume all agents"; no agent and no permission is listed on this screen. Press Tab until focus is on the link "Agents" in that line, and press Return. Expected: the Agents screen is shown and focus is on its heading.
6. Open "Accounts and calendars". Expected: the line "For each account, choose which calendars agents may use and which one is the Agent Drafts calendar. Some rules of a profile apply only to the Agent Drafts calendar."; the part "Connect a Google account" with its button "Connect a Google account"; one part headed "synthetic@example.invalid" with "Connected." and the line "This account is built into this test build. It has no sign-in.", and no "Sign in again", "List the calendars again" or "Disconnect"; under "Calendars agents may use" the checkbox "Synthetic calendar (test build): you own it", ticked; under "Agent Drafts calendar" the radio buttons "None", chosen, and "Synthetic calendar (test build)"; "Save the selection" is dimmed with "Nothing has changed." beside it. Tab to "Connect a Google account" and press Return. Expected: "The broker of this build does not know this command yet, so nothing was done." under the button, which keeps the focus; no account is added.
7. Tab to "None" under "Agent Drafts calendar" and press the Down arrow. Expected: "Synthetic calendar (test build)" is chosen and "Save the selection" is no longer dimmed. Tab to "Save the selection" and press Return. Expected: "Saved." under the button; "Synthetic calendar (test build)" stays chosen, and "Save the selection" is dimmed again with "Nothing has changed." beside it. On "Review agent actions" the request that waited for your decision is now "Not done: something changed after the request was made, so it is out of date", because its calendar became the Agent Drafts calendar; a second or two later the agent proposes its second request, which waits for your decision.
8. Press Shift+Tab until focus is on the checkbox "Synthetic calendar (test build): you own it", and press Space. Expected: it is not ticked; under "Agent Drafts calendar" only "None" is left, chosen, with "The Agent Drafts calendar was taken out of the selection, so none is named now."
9. Go to "Status" in the navigation and press Return. Expected: under "Agents' programs" "Programs of agents cannot connect in this run."; under "Accounts" the calendar is "Synthetic calendar (test build): you own it; agents may use it; this is the Agent Drafts calendar": the save of step 7 is stored, and the untick of step 8 was not saved. Quit and open the application again with the same `$SCRATCH`. Expected: on "Accounts and calendars" the checkbox is ticked again and "Synthetic calendar (test build)" is chosen under "Agent Drafts calendar": the selection saved in step 7 was kept.

### H. The parts for Google

Nobody has walked this part, and the broker of this build cannot show it: it connects no Google account ("The screens"). Its parts were seen only in a browser with the replay stand-in behind the page ("Build and check"), with a script pressing the controls. Once a broker connects a Google account, check by keyboard on "Accounts and calendars":

1. Tab to "Connect a Google account" and press Return. Expected: the browser opens Google's sign-in; the window itself opens nothing. The account is listed with "Waiting for you to finish the sign-in in your browser.", and the strip names it with the same words and "Go to Accounts and calendars". Finish the sign-in. Expected: the account says "Connected.", and none of its calendars is ticked.
2. Read the note before "Sign in again" of the connected account. Expected: it begins "While you sign in again, no agent can use this account." Press the button and finish the sign-in again. Expected: "Connected." again.
3. Add a calendar at Google. Tab to "List the calendars again" and press Return. Expected: "Asked." under the button, and the new calendar is listed, not ticked.
4. Tab to "Disconnect" and press Return. Expected: the question "Disconnect …?" with the account's name opens, with focus on "Go back". Press Return. Expected: the question closes, nothing is disconnected, and focus is back on "Disconnect".
5. Open the question again, Tab to "Disconnect on this Mac only" and press Return. Expected: focus is on the account's heading, the account says "Disconnected." and a line begins "Fabric keeps no access to this account. Google was not asked to end the access on its side". Press "Sign in again" of that account and finish the sign-in, so that it says "Connected." again.
6. Open the question again, Tab to "Disconnect and ask Google to end the access" and press Return. Expected: the account says "Disconnected." and a line says whether Google confirmed the end of the access: "Fabric is asking Google to end its access to this account." while it asks, then a line that begins "Google confirmed that" or "Google did not confirm that".
7. With VoiceOver (part D), move to "Sign in again" and "List the calendars again". Expected: each is read with its account's name and its note. Move to "Disconnect". Expected: it is read with its account's name; it has no note of its own, and the question says what each answer does.

### I. The event of a request, by the request's state

This part needs the practice run ("The practice run"): its requests B, C and D name an event, and the broker sends that event as it saw it. The texts below were seen once in a browser with the real broker of a practice run behind the page (the harness, "Build and check"), with a script pressing the controls. Nobody has walked this part by keyboard, in the packaged window or with VoiceOver. Start the practice run with a fresh scratch directory and allow request A.

1. Request B, "Delete an event", says "Blocked by a rule". Open its details. Expected: under "What was asked", "As Fabric saw it: title" with "Practice: dentist (not made by Fabric)", then "As Fabric saw it: starts" and "As Fabric saw it: ends"; no term begins "Now:" or "Before:". Under "Fabric's own reads for this request" one line begins "Fabric's own read of the event, to check the request against it".
2. Request C, "Change an event", waits with its card. Expected: "Now: title", "Now: starts" and "Now: ends" with the event as request A made it, then "New start" and "New end", half an hour later. Allow it and do not open its details. Expected: once the state says "Done and confirmed", the closed card's terms begin "Before:", with the times the event had before the change. On the way, while the state says "Fabric checks it once more before it is done", they begin "As Fabric saw it:"; that state passes quickly.
3. Request D, "Delete an event", waits with its card. Expected: "Now: starts" and "Now: ends" are the times request C asked for. Deny it. Expected: the state says "You denied it", the card closes with "You denied this.", and its terms now begin "As Fabric saw it:", with the same title and times.
