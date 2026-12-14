# Fabric Calendar: installation and setup

This manual describes the repository's main branch at commit cfeb788, as of 2026-12-13. Today you build
Fabric Calendar from source as a debug build. There is no release build and no installer yet. Where this manual
disagrees with a README or with the Google runbook, the README or the runbook is right, and this manual has a
fault that should be reported. Its sentences on the offline kit were added later, with the kit's scripts.

## Contents

- [1. What Fabric Calendar is](#1-what-fabric-calendar-is)
- [2. What you need](#2-what-you-need)
- [3. Getting the source and the tools](#3-getting-the-source-and-the-tools)
- [4. Building the application](#4-building-the-application)
- [5. Checking the build](#5-checking-the-build)
- [6. A first start without Google](#6-a-first-start-without-google)
- [7. Running on real Google](#7-running-on-real-google)
- [8. The first setup inside the application](#8-the-first-setup-inside-the-application)
- [9. Adding an agent](#9-adding-an-agent)
- [10. Every day](#10-every-day)
- [11. Where everything lives](#11-where-everything-lives)
- [12. Updating to a newer main](#12-updating-to-a-newer-main)
- [13. Removing everything](#13-removing-everything)
- [14. Troubleshooting](#14-troubleshooting)
- [15. What is not built yet](#15-what-is-not-built-yet)
- [16. Glossary](#16-glossary)

## 1. What Fabric Calendar is

Fabric Calendar is a Mac application that stands between AI agents and your Google Calendar.
An agent does not get your Google sign-in: it asks Fabric Calendar, and Fabric Calendar acts only as your rules
and your decisions allow.
Every request goes through a rule checker that runs on your Mac (the Isabelle theorem prover), and where your
rules say so, it waits for you to approve it.
Fabric Calendar has four parts: a window (a Tauri host with a web page), a broker program that keeps an
encrypted store, a bridge program that your AI program starts, and the rule checker.
This manual takes you from a fresh copy of the repository to a running application connected to Google, with
one agent added.

### The road, on one page

| Step | What you do | Section |
|---|---|---|
| Tools | Install Apple's command line tools and Node. Run two scripts that put Rust and Isabelle inside the repository. | 2, 3 |
| Build | Run one script that builds `Fabric Calendar.app` in the repository. | 4 |
| Check (optional) | Run the project's checks. | 5 |
| Practice run | Start the application with practice data only. Nothing real changes. | 6 |
| Google | Make a Google Cloud project and a client file. Start the application for Google. Connect an account. | 7 |
| Setup | Choose calendars, a profile and, if you like, groups and preferences. | 8 |
| Agent | Add an agent, paste its text into your AI program, compare the pairing code, approve. | 9 |

Two things to know before you start:

- Through the window, only a debug build started from Terminal reaches Google today. The application opened
  from Finder has no Google access.
- The project's documents record no walked run of the Google steps yet. Those steps in this manual come from the
  runbook and the code.

Sources: apps/fabric-desktop/README.md (opening paragraphs, "The three parts", "The screens"); README.md;
apps/fabric-desktop/ui/src/agents.ts (the sign-in line).

## 2. What you need

### The Mac

- A Mac with Apple Silicon (arm64). The build script refuses any other Mac, Intel Macs included.
- macOS 15.0 or later. The bundle declares this minimum. The plan calls it a chosen target, not tested
  compatibility: the project's build evidence covers only macOS 27.0.1.
- No administrator rights. The project's scripts never use sudo, never change your shell profile or PATH, and
  install nothing system-wide.

### Apple's tools

- Xcode Command Line Tools. Full Xcode is not needed: there is no Xcode project.
- If they are missing, install them:

```sh
xcode-select --install
```

- The scripts also use `curl` and `shasum`, which macOS has.

### Node

- Node 22.18 or later, with npm. The build runs TypeScript files directly with Node, which older versions cannot
  do. The project's own automated checks use Node 26. No project script installs Node for you.
- Python 3 is optional. Only one check uses it, and it skips that step without it.

> **Not from the project's documents.** The documents do not say where to get Node. Node is published on
> nodejs.org, and package managers such as Homebrew also offer it. `git` comes with the Command Line Tools.

### Disk space and time

The documents give figures only for Isabelle, the rule checker:

| What | Size |
|---|---|
| The Isabelle archive, kept in `.tooling/isabelle/download/` | about 1.7 GB |
| Isabelle unpacked | about 3.5 GB |
| Free space the installed-layout check needs | about 4 GB |

They give no size for the Rust toolchain, the build output or the npm packages. They give no time for the
toolchain setup or the build. For the rule checker they say: its first start builds a "session heap", which takes
about half a minute in the prover's own tests, longer on a slower Mac, and "several minutes" in other places.
Later starts take seconds.

### A network connection, for these steps

| Step | What is downloaded, and from where |
|---|---|
| `sh scripts/setup.sh` | rustup and the Rust toolchain from static.rust-lang.org, crates from crates.io |
| `sh scripts/setup-demo.sh` | Isabelle, about 1.7 GB, from isabelle.in.tum.de |
| `sh scripts/install-isabelle.sh` without `--archive` | the same Isabelle archive |
| `sh scripts/build-desktop.sh` and `sh scripts/verify-desktop.sh` | npm packages from registry.npmjs.org (`npm ci`) |
| Connecting a Google account | Google's sign-in and Calendar API |

The Tauri host in `apps/fabric-desktop/src-tauri` is its own Cargo workspace, so its crates are not fetched by
`setup.sh`. The documents do not say that the build downloads them, but it follows from that layout.

### A Google account and Google Cloud

For section 7 you need a Google account to own a Google Cloud project, and the accounts you will connect. The
runbook uses one admin account and two new Gmail test accounts. Nothing in it costs money.

### Optionally, an AI program

For section 9: Claude Desktop, Claude Code or Codex desktop. The page offers these three.

Sources: scripts/build-desktop.sh (header, checks); apps/fabric-desktop/src-tauri/tauri.conf.json
(minimumSystemVersion); docs/plans/calendar-desktop-plan.md (selected OS target); README.md (setup sections);
scripts/setup.sh; scripts/setup-demo.sh; scripts/install-isabelle.sh; scripts/verify-desktop.sh;
scripts/verify-contracts.sh; .github/workflows/ci.yml; apps/fabric-desktop/README.md ("Installing the rule
checker for the installed application"); docs/plans/calendar-desktop-google-runbook.md (section 0).

## 3. Getting the source and the tools

In this manual, placeholders in capitals inside angle brackets stand for your own values:

| Placeholder | Means |
|---|---|
| `<REPO>` | the folder of your copy of the repository |
| `<DATA>` | a data folder for one run, which you choose, written out in full (see 7.9) |
| `<PRACTICE_DATA>` | the temporary folder of one practice run, as `echo "$D"` printed it (6.1, 6.3) |
| `<CLIENT_FILE>` | the full path of your Google client file |
| `<BRIDGE_PATH>` | the bridge's full path, as the agent's text names it |
| `<AGENT_ID>` | the agent's id, as the page shows it |

Run every command from `<REPO>`, the checkout's root. The scripts find the root by themselves, but the start
commands use paths relative to where you are. "Open Terminal in `<REPO>`" means: open Terminal and run:

```sh
cd "<REPO>"
```

### 3.1 Get the repository

1. Get a copy of the repository.
2. Open Terminal in its folder, `<REPO>`.

The project's documents do not say more about this step: they give no address to clone from.

> **Not from the project's documents.** If you were given a Git address, `git clone <ADDRESS>` makes a copy,
> and `git -C <REPO> log --oneline -1` shows which commit you have.

### 3.2 Install the Rust toolchain into the repository

Note: this step downloads rustup and the Rust compiler and the project's crates.

1. Run:

```sh
sh scripts/setup.sh
```

What it does:

- It downloads rustup's installer, version 1.29.0, from static.rust-lang.org over HTTPS, and checks its SHA-256
  against a value committed in the script.
- It installs Rust 1.97.1 with clippy, rustfmt, rust-analyzer and rust-src into `.tooling/rustup` and
  `.tooling/cargo` inside `<REPO>`. Your own Rust, if you have one, is not touched.
- It fetches the crates (`cargo fetch --locked`) into `.tooling/cargo`.
- It then runs all checks of the Rust workspace: format, check, clippy, tests and docs. Build output goes to
  `target/`.

To skip the checks, which is what the project's own desktop job does:

```sh
sh scripts/setup.sh --skip-verify
```

The script is safe to run again. It reuses what it already downloaded.

You should now see, as the last lines:

```text
Fabric Rust environment is ready.
  rustup: ...
  channel: 1.97.1
  RUSTUP_HOME: <REPO>/.tooling/rustup
  CARGO_HOME: <REPO>/.tooling/cargo

Run commands without changing your global shell:
  sh scripts/run.sh cargo test --workspace --locked
```

If not: see [14. Troubleshooting](#14-troubleshooting), rows for `setup.sh`.

Later, run any cargo command through the wrapper, never through a cargo of your own:

```sh
sh scripts/run.sh cargo test --workspace --locked
```

Note: if the toolchain is missing, the wrapper runs `setup.sh --skip-verify` by itself, which downloads.

### 3.3 Install the rule checker into the repository

You need this for the practice run (section 6) and for the run on real Google (section 7).

Note: this step downloads about 1.7 GB from the Isabelle site.

1. Run:

```sh
sh scripts/setup-demo.sh
```

What it does:

- It downloads `Isabelle2025-2_macos.tar.gz` into `.tooling/isabelle/download/`. If the download breaks, run
  the script again: it resumes.
- It checks the archive's byte size and its SHA-256 against values pinned in the script.
- It unpacks Isabelle into `.tooling/isabelle/` and makes the link `.tooling/isabelle/Isabelle2025-2`.
- It runs `isabelle version`, which also creates `.tooling/isabelle/home`.

You should now see:

```text
Isabelle for the Fabric demo is ready.
  version: Isabelle2025-2
```

2. Check it at any time:

```sh
sh scripts/isabelle.sh version
```

You should now see `Isabelle2025-2`.

If not: see [14. Troubleshooting](#14-troubleshooting), rows for `setup-demo.sh`.

### 3.4 Optional: install the rule checker for the application opened from Finder

The application opened from Finder looks for Isabelle only in its own folder,
`~/Library/Application Support/ai.paracels.fabric.calendar/Isabelle2025-2`. You need this only if you open the
application that way. That way has no Google access (section 7), so for this manual's road you can skip it.

Note: without `--archive` this downloads about 1.7 GB. Either way it writes about 3.5 GB.

1. To reuse the archive from 3.3, with no download, run:

```sh
sh scripts/install-isabelle.sh --archive .tooling/isabelle/download/Isabelle2025-2_macos.tar.gz
```

Or, to download it again:

```sh
sh scripts/install-isabelle.sh
```

The script checks the archive before it unpacks anything. It creates the application's folder (mode 0700) only
if it is missing. It never touches the store in `broker/`. It builds no heap: the application's first start does.

You should now see:

```text
Isabelle2025-2 is installed in <folder>/Isabelle2025-2. Quit Fabric Calendar and open it again to use it.
```

Sources: README.md (rustup and Cargo isolation, setup, run wrappers); scripts/setup.sh; scripts/run.sh;
scripts/setup-demo.sh; scripts/isabelle.sh; scripts/install-isabelle.sh; apps/fabric-desktop/README.md
("The practice run", "Installing the rule checker for the installed application").

## 4. Building the application

### 4.1 Build

Note: this step downloads npm packages, and may download Rust crates for the Tauri host.

1. Run:

```sh
sh scripts/build-desktop.sh --configuration debug
```

It works in four stages, and prints a header for each:

| Stage | What happens |
|---|---|
| `[1/4] The broker and the bridge` | builds `fabric-broker` and `fabric-mcp-bridge` and stages them in `apps/fabric-desktop/src-tauri/binaries/` |
| `[2/4] The npm development packages` | `npm ci` in `apps/fabric-desktop`, which creates `node_modules/` |
| `[3/4] The webview, the Tauri host and the bundle` | removes the previous bundle, builds the page into `dist/` and the bundle |
| `[4/4] The bundle` | checks the bundle: arm64 only, its name and identifier, macOS 15.0, the ad hoc signature, the rule files |

You should now see, as the last lines:

```text
Built: <REPO>/target/debug/bundle/macos/Fabric Calendar.app
Check it with: sh scripts/verify-desktop.sh --packaged
```

If not: see [14. Troubleshooting](#14-troubleshooting), rows for `build-desktop.sh`.

### 4.2 What you get

The bundle is `<REPO>/target/debug/bundle/macos/Fabric Calendar.app`. Inside it:

| Path in the bundle | What it is |
|---|---|
| `Contents/MacOS/fabric-desktop` | the window (the Tauri host); you start this from Terminal |
| `Contents/MacOS/fabric-broker` | the broker, which the window starts |
| `Contents/MacOS/fabric-mcp-bridge` | the bridge, which your AI program starts |
| `Contents/Resources/isabelle/Fabric_Broker/` | the rule theory: `ROOT` and `Fabric_Broker.thy` |

Isabelle itself is not in the bundle.

### 4.3 What "debug build" and "ad hoc signed" mean for you

- **Debug build.** The script accepts only `--configuration debug`. It refuses `release`, `--sign` and
  `--notarize`. A debug build reads extra variables from Terminal: a data folder of its own, a test key, the
  rule checker's paths and Google's client file. Sections 6 and 7 use them.
- **Ad hoc signed.** The bundle has no Apple Developer identity, no team and no notarization. Each build is a new
  code identity for macOS. So macOS asks again about a Keychain item that an earlier build made. Section 7 says
  which dialogs to expect.
- Run the bundle where it was built, from Terminal. The documents do not describe copying the debug bundle to
  `/Applications`. For a practice run on another Mac with no network there is the offline kit
  (`apps/fabric-desktop/README.md`, "The offline kit"). No kit has been tried on a second Mac yet.

Sources: scripts/build-desktop.sh; apps/fabric-desktop/src-tauri/tauri.conf.json;
apps/fabric-desktop/README.md ("Build and check", "The store", "Installing the rule checker for the installed
application", "The offline kit").

## 5. Checking the build

These checks are optional. None of them opens a Keychain dialog: they use a test key in temporary folders.

Note: `verify-desktop.sh` and `verify-contracts.sh --typecheck` download npm packages.

| Command | What it covers | Needs | Opens a window |
|---|---|---|---|
| `sh scripts/verify.sh` | format, check, clippy, tests and docs of the Rust workspace (the same set `setup.sh` runs) | the toolchain | no |
| `sh scripts/verify-contracts.sh --typecheck` | the contract tests in Rust and TypeScript, and Python if you have it | the toolchain; Node; downloads two npm packages | no |
| `sh scripts/verify-desktop.sh` | the page's typecheck and tests, the broker and bridge with a stand-in rule checker, the host's tests, and on Apple Silicon the refusals of the offline kit's scripts | Node; downloads npm packages | no |
| `sh scripts/verify-desktop.sh --packaged` | the built bundle, copied to a path with spaces | the bundle; Node 22.18 or later; Fabric Calendar must not be running | yes, for a few seconds |
| `sh scripts/verify-desktop.sh --live-proofs` | the broker with the real rule checker | Isabelle from 3.3; an otherwise idle Mac | no |
| `sh scripts/verify-desktop.sh --installed-proofs` | the bundle with Isabelle installed as the Finder layout expects, in a scratch folder | the bundle, the archive from 3.3, about 4 GB free | yes |
| `sh scripts/verify-desktop.sh --kit-proofs <kit folder>` | an offline kit that `scripts/pack-offline-kit.sh` made: its files, then a practice run started through its start script | a kit packed from a bundle built at the checkout's HEAD; the toolchain; about 4 GB free; the kit's application must not be running | yes |

What the documents say about time:

- `--live-proofs` can take several minutes the first time, while Isabelle builds its session heap. Some of its
  tests time a stop within 1.5 seconds, so run it on an idle Mac.
- `--installed-proofs` waits up to 15 minutes for the rule checker's first start.
- No time is given for the other checks.

The project's own automated desktop job runs, in this order: `setup.sh --skip-verify`, `verify-desktop.sh`,
`build-desktop.sh --configuration debug`, `verify-desktop.sh --packaged`.

You should now see, at the end of each `verify-desktop.sh` mode:

```text
All desktop checks of this mode passed.
```

`verify.sh` ends with "All Fabric verification checks passed." and `verify-contracts.sh` with "The contract
suite passed."

After `--packaged` the script also says what only a person can check: the approval in the window, the restart
button, Quit and VoiceOver. Those steps are in `apps/fabric-desktop/README.md`, "What a person has to check".

If not: see [14. Troubleshooting](#14-troubleshooting).

Sources: scripts/verify.sh; scripts/verify-contracts.sh; scripts/verify-desktop.sh; .github/workflows/ci.yml;
apps/fabric-desktop/README.md ("Build and check", "What a person has to check").

## 6. A first start without Google

The practice run shows the whole path of a request with practice data only. Changes go to a practice calendar
that exists only in the broker's memory. Nothing reaches Google and no Keychain item is used.

Before you start: you have done 3.2, 3.3 and 4.1.

### 6.1 Start a practice run with the built-in practice agent

1. Open Terminal in `<REPO>`.
2. Run, as one command block:

```sh
D="$(mktemp -d)"
echo "$D"
FABRIC_DESKTOP_DATA_DIR="$D" FABRIC_BROKER_KEY_SOURCE=test FABRIC_BROKER_SYNTHETIC_AGENT=1 \
FABRIC_BROKER_ISABELLE_HOME="$PWD/.tooling/isabelle/Isabelle2025-2" \
FABRIC_BROKER_ISABELLE_USER_HOME="$PWD/.tooling/isabelle/home" \
FABRIC_BROKER_RULES_DIR="$PWD/isabelle" \
  "target/debug/bundle/macos/Fabric Calendar.app/Contents/MacOS/fabric-desktop"
```

What the variables do:

| Variable | Effect |
|---|---|
| `FABRIC_DESKTOP_DATA_DIR` | puts this run's lock and store in a new temporary folder, away from the real store |
| `FABRIC_BROKER_KEY_SOURCE=test` | opens the store with a public test key, so no Keychain item is used |
| `FABRIC_BROKER_SYNTHETIC_AGENT=1` | adds a built-in practice agent that makes requests by itself |
| the three `FABRIC_BROKER_ISABELLE_HOME`, `..._USER_HOME`, `FABRIC_BROKER_RULES_DIR` | where the rule checker is; all three or none |

Use a new folder for every practice run: the command above makes one each time. The line `echo "$D"` prints
the folder's full path, `<PRACTICE_DATA>`. Note it: you need it later and to delete the folder.

This Terminal window stays busy while the application runs. Keep it open until you quit with Command+Q (6.4);
the documents do not say what closing it does. For any other command while the application runs, open a
second Terminal window with Command+N and run `cd "<REPO>"` in it. `$D` is not set in that second window;
write `<PRACTICE_DATA>` out in full there.

You should now see:

- In Terminal: `fabric-broker: practice run: approved changes go to a practice calendar in memory; nothing real
  changes`.
- A window titled "Fabric Calendar". The build line under the title starts "Development build. Broker:
  fabric-broker" and ends in "synthetic practice.". Below it, a line says that nothing here changes a real
  calendar.
- The strip says "The rule checker is starting." The first start builds the heap: about half a minute in the
  prover's own tests, several minutes on a slower Mac. Wait.
- Then that entry goes away, and on "Status" the rule checker reads Running.

If not: see [14. Troubleshooting](#14-troubleshooting).

### 6.2 What the screens show in a practice run

The navigation lists seven screens: "Review agent actions", "Agent permissions", "Agents", "Accounts and
calendars", "Contacts", "Calendar preferences", "Status". The application opens on "Review agent actions".

1. Open "Status". You should see the parts "Broker", "Store", "Rule checker", "Agents' programs", "Accounts"
   and "Activity". The connection reads "Running and up to date" and the store "Open".
2. Open "Accounts and calendars". The account "synthetic@example.invalid" has one calendar, "Practice calendar
   (test build)". It says "This account is built into this test build. It has no sign-in." "Connect a Google
   account" is dimmed, with "This run of Fabric Calendar is not set up for Google, so no account can be
   connected in it."
3. Open "Agents". "Synthetic agent (test build)" shows "Connected.".
4. Open "Review agent actions". About a second after the rule checker is ready, the practice agent proposes an
   event: "Create an event, from Synthetic agent (test build)". It goes through "Received, checking" to "Waiting
   for your decision".
5. On the card, read "Why you are asked". Press "Show the proof" if you want to see the rule checker's proof.
6. Under "How long this approval lasts", leave "Only this request" and press "Allow".
7. Watch the state change, through "Being sent to the calendar", to "Done and confirmed".
8. The practice agent then asks to delete an event that Fabric did not make. That request ends "Blocked by a
   rule" without asking you.
9. Two more cards follow: a move and a delete of the event from step 4. Allow each one.

You should now see all four requests in their end states, and each step listed under "Activity" on "Status".

### 6.3 A practice run for your own AI program

The same run without `FABRIC_BROKER_SYNTHETIC_AGENT=1` is for an agent that you add yourself. The project says
that no person has yet walked it with the page and a real AI program. Section 9 describes adding the agent.

```sh
D="$(mktemp -d)"
echo "$D"
FABRIC_DESKTOP_DATA_DIR="$D" FABRIC_BROKER_KEY_SOURCE=test \
FABRIC_BROKER_ISABELLE_HOME="$PWD/.tooling/isabelle/Isabelle2025-2" \
FABRIC_BROKER_ISABELLE_USER_HOME="$PWD/.tooling/isabelle/home" \
FABRIC_BROKER_RULES_DIR="$PWD/isabelle" \
  "target/debug/bundle/macos/Fabric Calendar.app/Contents/MacOS/fabric-desktop"
```

In this run the build line ends in "practice.", and every answer your AI program gets begins "Practice run:
changes go to a practice calendar in memory; nothing real changes." A move or a delete must ask with
`send_updates` set to `none`, or the practice calendar refuses it.

As in 6.1, note the printed `<PRACTICE_DATA>` and keep this Terminal open. The agent's text names this run's
folder. A new practice run has a new folder, so it needs a new agent (9.2) and a fresh paste of its text (9.3).

### 6.4 Quit

1. Press Command+Q in the window.

You should now see the window close. The broker stops within about two seconds. To check, this prints nothing:

```sh
pgrep -x fabric-broker
```

The practice calendar is gone. The temporary folder `<PRACTICE_DATA>` stays until you delete it (section 13).

Sources: apps/fabric-desktop/README.md ("The practice run", "The synthetic demonstration", "What a person has to
check" part C); apps/fabric-broker/src/main.rs (the practice line); apps/fabric-desktop/ui/index.html;
apps/fabric-desktop/ui/src/nav.ts, shell.ts, status.ts, accounts.ts, text.ts.

## 7. Running on real Google

This section follows `docs/plans/calendar-desktop-google-runbook.md`. The runbook was written for the project
owner's own tests. Where a label on Google's screen differs, the runbook says to trust the screen.

### 7.1 What you will make at Google

- One Google Cloud project with only the Google Calendar API enabled.
- A consent screen named Fabric Calendar, audience External, publishing status Testing, with test users.
- Five scopes.
- One OAuth client of type Desktop app, and its client file.

Nothing here costs money. If any page asks for billing, stop: the runbook says not to add a billing account.

### 7.2 Accounts (runbook section 1)

Note: these steps happen at Google, in your browser.

1. Choose or create one Google account that only owns the project, the admin account.
2. Turn on 2-Step Verification for it. Google requires it for the Cloud console.
3. Decide which accounts you will connect. The runbook uses two new Gmail accounts used for nothing else.

### 7.3 The project (runbook section 2)

1. Sign in to the Google Cloud console, `https://console.cloud.google.com/`, as the admin account.
2. Go to Menu > IAM & Admin > Create a Project.
3. In Project Name enter a name, for example `Fabric Calendar Dev`. The project ID cannot be changed later.
4. Keep the proposed Location and click Create.
5. Do not add a billing account.
6. Make sure the new project is selected in the project picker before every later step.

### 7.4 The Calendar API (runbook section 3)

1. Go to Menu > APIs & Services > Library > Google Workspace.
2. Click Google Calendar API.
3. Click Enable. Enable nothing else.

### 7.5 The consent screen (runbook section 4)

1. Go to Menu > Google Auth platform > Branding. If it says it is not configured yet, click Get Started.
2. App name: `Fabric Calendar`. User support email: an address of yours.
3. Under Audience choose External. Internal refuses Gmail accounts.
4. Enter a developer contact email.
5. Tick "I agree to the Google API Services: User Data Policy" and click Create.
6. Open the Audience page. Check that Publishing status says Testing. Do not click Publish app.
7. Under Test users click Add users, enter every account you will connect, and click Save.

Only listed test users can connect while the status is Testing, at most 100.

### 7.6 The scopes (runbook section 5)

1. Go to Data Access > Add or Remove Scopes.
2. Add exactly these five scopes, then click Save:

```text
openid
https://www.googleapis.com/auth/userinfo.email
https://www.googleapis.com/auth/calendar.calendarlist.readonly
https://www.googleapis.com/auth/calendar.freebusy
https://www.googleapis.com/auth/calendar.events
```

Never add the blanket scope `https://www.googleapis.com/auth/calendar`, nor `calendar.acls`, nor anything of
Gmail, Drive or People. Fabric Calendar asks for exactly these five and refuses a sign-in that gives more.

### 7.7 The OAuth client and the client file (runbook section 6)

1. Go to Menu > Google Auth platform > Clients and click Create Client.
2. Application type: Desktop app. Name: for example `Fabric Calendar desktop (dev)`. No redirect address is needed.
3. Leave "Use this client for an AI-powered agent" off. Google does not let you change it later.
4. Click Create.

Note: Google shows and lets you download the full secret only once, in this dialog.

5. Download the client file (JSON) in that dialog, now. If you miss it, open the client, click Add Secret,
   download the new one, and disable the old one.
6. Save the file outside every repository and outside any folder that syncs to a cloud drive. The runbook
   suggests:

```sh
mkdir -p "$HOME/.fabric-calendar-dev" && chmod 700 "$HOME/.fabric-calendar-dev"
mv "$HOME/Downloads/client_secret_<...>.json" "$HOME/.fabric-calendar-dev/google-oauth-client.json"
chmod 600 "$HOME/.fabric-calendar-dev/google-oauth-client.json"
```

Here `client_secret_<...>.json` is the name of the file you downloaded.

7. Never paste the file's content into a chat, an issue or a commit. Only its path is ever needed.

What Fabric Calendar checks in the file: that it is a JSON file of at most 64 KiB whose member `installed` holds
`client_id` and `client_secret`. A Web client file has no `installed` member and is refused. Fabric Calendar does
not check the file's permissions; modes 700 and 600 are the runbook's advice.

### 7.8 What testing mode means for you (runbook section 7)

- A test user's sign-in expires seven days after consent. Expect to sign in again each week. The account then
  says "Needs you to sign in again".
- Google shows a warning that the app is not verified before the consent screen. On your own test accounts you
  continue past it.
- Google deletes an OAuth client unused for six months.

> **Not from the project's documents.** The runbook does not describe Google's warning page or its buttons.
> Google's pages change; follow what the screen says.

The runbook asks for its sections 1 to 8 to be done before the run. Section 8 makes test calendars and events
for the project's own checks. The documents do not say whether you may skip it when you only want to connect
your own account.

### 7.9 Choose a data folder

Choose a new, empty folder for this run's data, `<DATA>`, for example `$HOME/fabric-calendar-data`:

- Write it out in full, starting with `/` or `$HOME`. Never write `~` inside quotes: it is not expanded there,
  and the application refuses a path that is not absolute.
- It is new. A folder an earlier build used can hold a store locked with another key. Every Google run of a
  debug build shares one store key in the Keychain (section 11), so a folder from another key does not open.
- Its full path is at most 81 bytes long. A longer one leaves no room for the agent socket's path.
- It is not inside `~/Library/Application Support/ai.paracels.fabric.calendar`. The debug build refuses that.

### 7.10 Start the application for Google

Before you start: Isabelle is installed in the repository (3.3), the bundle is built (4.1), and the client file
from 7.7 is at `<CLIENT_FILE>`.

Note: this run creates Keychain items under debug names, and it talks to Google.

1. Open Terminal in `<REPO>`.
2. Make sure `FABRIC_BROKER_KEY_SOURCE` and `FABRIC_BROKER_SYNTHETIC_AGENT` are not set in this Terminal. This
   prints the Fabric variables that are set, and should print nothing:

```sh
env | grep '^FABRIC_'
```

   If it prints either variable, clear both:

```sh
unset FABRIC_BROKER_KEY_SOURCE FABRIC_BROKER_SYNTHETIC_AGENT
```

3. Run, with your own `<DATA>` and `<CLIENT_FILE>`:

```sh
D="<DATA>" && mkdir -p "$D"
FABRIC_DESKTOP_DATA_DIR="$D" \
FABRIC_BROKER_ISABELLE_HOME="$PWD/.tooling/isabelle/Isabelle2025-2" \
FABRIC_BROKER_ISABELLE_USER_HOME="$PWD/.tooling/isabelle/home" \
FABRIC_BROKER_RULES_DIR="$PWD/isabelle" \
FABRIC_BROKER_GOOGLE_CLIENT_FILE="<CLIENT_FILE>" \
  "target/debug/bundle/macos/Fabric Calendar.app/Contents/MacOS/fabric-desktop"
```

This is the command form in runbook section 12.3. The runbook says it was to be confirmed against the README
before a run; the desktop README describes this run only in words.

This Terminal window stays busy while the application runs. Keep it open until you quit with Command+Q (10.3).
For any other command while the application runs (7.11, 9.3, 9.4), open a second Terminal window with
Command+N and run `cd "<REPO>"` in it.

Rules for this start:

- Start it through the application, as above. Never start the broker program by hand: only the application
  gives the broker the debug Keychain names.
- The data folder is required. Without it the debug build refuses the client file.
- No test key. A run with the test key never reaches Google.

What the run uses in the Keychain:

| Keychain service | Holds |
|---|---|
| `ai.paracels.fabric.calendar.store.debug` | the key of the run's encrypted store |
| `ai.paracels.fabric.calendar.google.debug` | the sign-in of each connected Google account, one item per account |
| `ai.paracels.fabric.calendar.bridge.debug` | the key of the AI program's bridge |

What to answer in Keychain dialogs:

- A dialog about the store's key: allow it. The runbook says it can appear when the debug build was rebuilt
  since it made the key. The desktop README says macOS asks once on the first launch and again after every
  rebuild. The documents do not settle which of the two you will see on a first start.
- If you deny it, the store stays closed. See section 14.

> **Not from the project's documents.** macOS Keychain dialogs offer buttons such as "Allow", "Always Allow" and
> "Deny". The documents say only "allow it" and do not say which of the two allow buttons to choose.

You should now see:

- The build line starts "Development build." and does not end in "practice.".
- On "Status", the rule checker goes from Starting to Running.
- On "Accounts and calendars", "Connect a Google account" is not dimmed.

If not: see [14. Troubleshooting](#14-troubleshooting), rows "Fabric Calendar is not installed correctly." and
"The broker stopped.".

### 7.11 Connect a Google account

Note: this opens your default browser at Google's sign-in.

1. Open "Accounts and calendars".
2. Press "Connect a Google account".
3. Within a few seconds your default browser should come to the front on a Google page (`accounts.google.com`)
   that asks you to choose an account.
4. Choose or sign in to the account. It must be a test user of your project.
5. Continue past Google's warning that the app is not verified.
6. On the consent page, leave every permission ticked. Fabric keeps nothing from a sign-in that lacks one.
7. When the browser shows "You can close this window and return to Fabric Calendar.", close it.

While you sign in, the account's entry says "Waiting for you to finish the sign-in in your browser". The sign-in
must finish within 300 seconds, the limit of the local listener; the page says only "in time".

You should now see the account's state "Connected". Its calendars are listed, none of them ticked.

If no Google page appears within about ten seconds, do not start the sign-in again. Run this in a second
Terminal window (Command+N), not in the one that runs the application, and see whether a browser page opens:

```sh
env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin /usr/bin/open "https://www.google.com/"
```

If not: see [14. Troubleshooting](#14-troubleshooting), the Google rows.

### 7.12 Choose calendars

Connecting gives no agent anything. You choose what agents may use.

1. Under "Calendars agents may use", tick each calendar agents may use.
2. Under "Agent Drafts calendar", choose "None" or one ticked calendar that Fabric writes to. Fabric never creates
   a calendar: to use a new one as Agent Drafts, create it in Google Calendar first, then press "List the
   calendars again".
3. Press "Save the selection".

Saving changes nothing at Google.

You should now see "Saved." under the button.

If not: see [14. Troubleshooting](#14-troubleshooting), the Google rows.

Sources: docs/plans/calendar-desktop-google-runbook.md (sections 0 to 7 and 12); apps/fabric-desktop/README.md
(opening paragraphs, "The store", "Identifiers"); crates/fabric-google-calendar/src/client.rs,
oauth/scopes.rs, oauth/listener.rs; apps/fabric-desktop/src-tauri/src/host.rs; apps/fabric-desktop/ui/src/
accounts.ts, calendars.ts, text.ts.

## 8. The first setup inside the application

The page has no setup screen: it opens on "Review agent actions". This order works, because each step needs only
what comes before it.

### 8.1 Check the status

1. Open "Status".
2. Check: the connection reads "Running and up to date", the store "Open", the rule checker Running, and "Agents'
   programs" reads "Programs of agents can connect".

While the rule checker is Starting or Not running, nothing an agent asks for is done, and calendars are not
listed.

### 8.2 Choose a profile

A profile is a set of ten rows, each set to "Allow", "Ask" or "Block". One profile is in force for every agent.
There are two built-in profiles, Careful and Flexible. A new store starts with Careful in force (the broker's
tests show this; the page shows it by the tag "in force").

| Row | Careful | Flexible |
|---|---|---|
| See calendar names and when you are free or busy | Allow | Allow |
| Read the details of events | Ask | Allow |
| Create events in the Agent Drafts calendar | Allow | Allow |
| Create events in your other selected calendars | Ask | Allow |
| Change events that Fabric created | Ask | Allow |
| Change events that were already in your calendar | Ask | Ask |
| Send or change invitations | Ask | Allow |
| Answer invitations | Ask | Ask |
| Delete events | always Ask | always Ask |
| Delete a calendar or change who it is shared with | always blocked | always blocked |

What the modes mean on the page: "Allow" is allowed only inside a permission you gave that lasts longer than one
request, and otherwise needs your approval; "Ask" needs your approval each time; "Block" is never allowed.

1. Open "Agent permissions".
2. Under "Profile shown below", choose a profile.
3. To use it, press "Put <name> in force", where the button names the profile.
4. To make your own, change rows and press "Save as a custom profile". If the change permits more than before,
   the page lists the rows and asks "Confirm and save".

Putting another profile in force does not widen a permission you already gave. The part "Email" says that rules
for email are planned for a later version.

### 8.3 Calendars

You did this in 7.12. Come back to "Accounts and calendars" whenever you want to change the selection.

### 8.4 Groups (optional)

1. Open "Contacts".
2. Press "New group".
3. Fill in "Name", "Addresses, one per line" and "Domains, one per line".
4. Press "Save the new group".

A group holds at most 2000 addresses and 50 domains. In this build a group cannot yet be tied to a permission:
the broker builds a request's scope from exact addresses only. Groups are stored for later.

### 8.5 Calendar preferences (optional)

On "Calendar preferences" you can set a time zone, working hours, protected times, uninterrupted time, time
between events and the calendars used for warnings, then press "Save preferences". The page says that this build
only stores them; the warnings come later.

### 8.6 Permissions

Permissions are not made on a form. You give them in two ways:

- Approving an agent gives it one permission, to list calendars, until you take it back (section 9).
- Pressing "Allow" on a request's card, with one of the durations "Only this request", "Until this agent's
  current session ends" or "Until I take it back". Fabric offers a longer duration only where it would also serve
  later requests.

Each permission then shows under the agent's "Permissions" on "Agents", with "Take back the permission".

You should now see a profile marked "in force", your calendars ticked and saved, and no agent yet.

If not: see [14. Troubleshooting](#14-troubleshooting).

Sources: apps/fabric-desktop/ui/src/profiles.ts, profiles-view.ts, groups.ts, groups-view.ts,
preferences-view.ts, text.ts, nav.ts; crates/fabric-desktop-contracts/src/owner.rs (built-in profiles);
crates/fabric-broker-core/src/service/requests.rs (exact recipients); apps/fabric-broker/tests/process.rs;
apps/fabric-desktop/README.md ("The screens").

## 9. Adding an agent

An agent is your AI program, connected through Fabric's bridge. Each AI program should get its own agent.

### 9.1 Which programs

The page offers three programs: "Claude Desktop", "Claude Code" and "Codex desktop". The page tells you where
each normally sends what it reads: Anthropic for the first two, OpenAI for Codex desktop.

Any other program: the repository does not say that other programs are supported. It only follows from how the
bridge works that a program which starts a tool server (MCP over standard input and output) from a command and
its arguments could run the same command line. You would still have to choose one of the three kinds on the page,
and the page's note about where data goes would then be wrong. The page says that Fabric Calendar cannot check
which program uses an agent.

### 9.2 Add the agent in Fabric Calendar

1. Open "Agents".
2. Under "Add an agent", choose the program under "Which program is it?".
3. Enter a "Name", a name you will recognize.
4. Press "Add agent". The agent's text opens under it by itself, and the button above the text then reads "Hide
   the text for <program>". Press "Show the text for <program>" only if you closed the text.
5. Press "Copy the text".

You should now see the agent listed under its name with "Not approved yet.", its text shown, and "Copied." after
the copy. The sentence "<name> was added. It waits for its program to connect." is not shown on the page: only
VoiceOver reads it.

If not: see [14. Troubleshooting](#14-troubleshooting), the Agent rows.

The text holds the bridge's path and the agent's id, and nothing secret. A debug build's text begins "Test
configuration from a debug build of fabric-mcp-bridge; it is not for an installed Fabric Calendar." It names the
bridge inside `<REPO>/target/debug/bundle/macos/Fabric Calendar.app`, so it stops working if you move or delete
that bundle. It also names `--socket` with this run's `<DATA>/broker/run/agent.sock`. In a practice run it also
names `--key-dir`; in the Google run it does not, and the bridge keeps its key in the Keychain.

### 9.3 Paste the text into your AI program

Do what the text itself says. In short:

- **Claude Code.** Make a folder used only for calendar work, not the Fabric repository and not a folder above
  it. Save the text's JSON there as `.mcp.json`, or run the `claude mcp add --scope project ...` line the text
  gives, from that folder. Never add it with `--scope user`. Start Claude Code in that folder, from a second
  Terminal window if the application runs in the first; it asks once before it uses the server.
- **Claude Desktop.** In Settings, Developer, Edit Config, add the `fabric-calendar` entry to `mcpServers` in
  `~/Library/Application Support/Claude/claude_desktop_config.json`, beside the servers already there. Then quit
  Claude Desktop and open it again.
- **Codex desktop.** Add the entry only to `.codex/config.toml` in a folder of its own, used only for calendar
  work, not the Fabric repository and not a folder above it. Codex reads it for a trusted project. Do not use
  `~/.codex/config.toml`: the bridge's text says the ChatGPT desktop application, the Codex command line and the
  editor extension "all share it, so the folder is the safer place."

The project's documents do not say more about this step: they do not show what each program displays, how to
mark a Codex folder as trusted, or what to do when Claude Desktop's file has no `mcpServers` yet.

> **Not from the project's documents.** On one Mac in December 2026, an entry in Claude Desktop's file was also
> offered to the coding sessions of the same Claude application. Each of them starts its own bridge with the
> same agent id, so to Fabric Calendar they are all this one agent. The broker keeps one connection for an
> agent: a new one ends the older one (crates/fabric-broker-core/src/service/sessions.rs), and a call under way
> on the older one fails. If only one program should be the agent, use a folder entry for Claude Code instead,
> and keep the entry out of Claude Desktop's file.

### 9.4 Compare the pairing code and approve

Note: in the Google run, at the first tool call macOS should ask nothing. If a Keychain dialog appears at that
moment, deny it and stop: an item for that agent's id already existed. A later dialog for an approved agent,
after a rebuild, is expected, and you can allow it.

1. Ask your AI program to use Fabric Calendar once, for example to list your calendars.
2. The agent answers that it waits for the owner's approval in Fabric Calendar, Agents, and gives its code.
3. On "Agents", the agent shows "<program> connected and proved a key at <time>. Its code:" and a code in three
   groups of four, like `AB12-CD34-EF56`. The strip says "1 agent waits for you to compare its code.".
4. Compare the two codes. To read the code without the AI model, run the bridge in a second Terminal window
   (Command+N), as the page shows. In the Google run, add the `--socket` path from the text:

```sh
"<BRIDGE_PATH>" code --enrollment <AGENT_ID> --socket "<DATA>/broker/run/agent.sock"
```

   In a practice run, use the key folder instead, with the full path that `echo "$D"` printed (`$D` is empty in
   the second window, and the bridge takes only absolute paths):

```sh
"<BRIDGE_PATH>" code --enrollment <AGENT_ID> --key-dir "<PRACTICE_DATA>/broker/bridge-keys"
```

5. If the two codes differ, do not approve. Press "Remove" on the agent, then "Remove <name>". Check that you
   pasted the text into the right program. Add a new agent (9.2): it has a new id, so replace the old
   `fabric-calendar` entry in your AI program with the new text (9.3). Otherwise the program keeps calling the
   removed agent and gets "Fabric Calendar does not accept this agent."
6. Read "What approving allows".
7. Tick "I compared the two codes and they are the same." Approve only if they are the same.
8. Press "Approve".

You should now see the agent's state change from "Not approved yet." to "Not connected.", and then to
"Connected." when its program calls again. VoiceOver reads "<name> is approved. Its program can connect now.";
the page does not show that sentence.

If not: see [14. Troubleshooting](#14-troubleshooting), the Agent rows.

### 9.5 What approving gives

Approving gives exactly one permission: the agent's calendar lists need no approval each time, while your
profile allows "See calendar names and when you are free or busy". A list holds each selected calendar's account,
id, name, whether you can write to it and whether it is the Agent Drafts calendar. It holds no events. Every read,
availability check and change still goes through your profile and the cards.

### 9.6 The agent's ten tools

| Tool | Title | What it does |
|---|---|---|
| `fabric_calendar_list` | List calendars | the accounts and calendars this agent may use |
| `fabric_calendar_availability` | Check availability | busy times over a date window, no details |
| `fabric_calendar_read` | Read events | events over a date window, only the fields granted |
| `fabric_calendar_propose_create` | Propose a new event | a new timed event with no attendees |
| `fabric_calendar_propose_update` | Propose changes to an event | title, time, description or location of one event |
| `fabric_calendar_propose_invitation` | Propose an attendee list | the full attendee list and who is notified |
| `fabric_calendar_propose_response` | Propose an answer to an invitation | accept or decline |
| `fabric_calendar_propose_delete` | Propose deleting an event | only events that Fabric created; always asks you |
| `fabric_request_status` | Show a request's state | the state only, never calendar content |
| `fabric_request_result` | Get a request's result | the result of an applied request, itself checked |

The bridge tells the agent: an answer of `pending_approval` means you must approve in Fabric Calendar, and it must
never repeat a proposal, because every call makes a new card.

### 9.7 Review its requests

1. Open "Review agent actions". Each request is a card headed "<operation>, from <agent>", with "State: ...".
2. On a waiting card, read the facts and "Why you are asked".
3. Choose a duration under "How long this approval lasts".
4. Press "Allow" or "Deny". Escape never decides.

A card shows "This card expires" with a time; if nobody decides by then, nothing is done. A read's result is held
for the agent for at most 24 hours, until it asks for it with `fabric_request_result`.

### 9.8 Pause and remove

- "Pause" on the agent, or "Pause all agents" on "Review agent actions": a paused agent can do nothing. "Resume"
  undoes it, but does not bring back a permission that ended.
- "Take back the permission" ends one permission. It cannot undo what the calendar already accepted.
- "Remove" asks first, with "Keep it" and "Remove <name>".

Note: removing an agent cannot be undone. Its id and key are never accepted again; to use the program again, add
a new agent. Removing does not delete the bridge's key in the Keychain or in the key folder, and does not remove
the entry from your AI program. Section 13 covers both.

Sources: apps/fabric-desktop/ui/src/agents.ts, agents-view.ts, review.ts, review-view.ts, text.ts;
apps/fabric-mcp-bridge/src/config_text.rs, cli.rs, mcp/server.rs, mcp/render.rs, mcp/tools.rs;
contracts/desktop/v1/data/tool-catalog.json; apps/fabric-broker/src/shell.rs;
docs/plans/calendar-desktop-w06-design.md; docs/plans/calendar-desktop-google-runbook.md (section 12.4);
apps/fabric-desktop/README.md ("The practice run").

## 10. Every day

### 10.1 Start

1. Open Terminal in `<REPO>`.
2. Run the same command as in 7.10, with the same `<DATA>` and `<CLIENT_FILE>`.

Use the same `<DATA>` each time to keep your store, your agents and your accounts. The store opens with the same
debug Keychain item. The documents describe reusing a folder only in passing: the runbook speaks of one run.

You should now see your accounts on "Accounts and calendars" and your agents on "Agents". Wait until the rule
checker reads Running before you expect anything to be done.

### 10.2 Where to look

- The strip above every screen says what needs you now: waiting requests ("Review the waiting requests"), agents
  waiting for a code comparison, accounts whose sign-in waits or failed, a stopped broker.
- "Review agent actions" lists the open requests and those that ended while the window was open. Requests that
  ended before the window opened are not listed.
- "Status", "Activity", lists what the broker reported, newest first.

### 10.3 Quit

1. Press Command+Q.

The broker answers the agents' waiting calls, stops the rule checker and closes the store. The documents describe
only Command+Q; they do not say what closing Terminal does.

### 10.4 While the application is closed

- An agent's call is answered: "Fabric Calendar is not running, or its connection ended. Ask the owner to open
  Fabric Calendar, then call again. If a proposal was in flight it may have been recorded: do not repeat it
  before the owner has looked."
- The store keeps everything it had answered for: pending requests, approvals, and permissions "until I take it
  back". At the next start, the sessions of the previous run end, and with them the session permissions.
- A request's card still expires at its time.
- In testing mode a Google sign-in expires seven days after consent, whether or not the application runs.

Sources: apps/fabric-desktop/README.md ("The store", "What a person has to check"); apps/fabric-desktop/ui/src/
status.ts, text.ts, review.ts, shell.ts; apps/fabric-broker/src/main.rs; apps/fabric-mcp-bridge/src/mcp/
render.rs; docs/plans/calendar-desktop-google-runbook.md (sections 7 and 12).

## 11. Where everything lives

`<DATA>` is the folder of a run started with `FABRIC_DESKTOP_DATA_DIR`. Without that variable, the folder is
`~/Library/Application Support/ai.paracels.fabric.calendar`.

| Where | What it holds | Safe to delete? |
|---|---|---|
| `<REPO>/.tooling/rustup`, `<REPO>/.tooling/cargo`, `<REPO>/.tooling/bootstrap` | the Rust toolchain and crate cache | yes; `setup.sh` downloads them again |
| `<REPO>/.tooling/isabelle/download/` | the Isabelle archive | yes, but `--installed-proofs` and `install-isabelle.sh --archive` need it |
| `<REPO>/.tooling/isabelle/` (the rest) | Isabelle for practice and Google runs, and its heap in `home/` | only when no run uses it |
| `<REPO>/target/` | build output, the bundle included | yes, when the application is not running; the agents' texts name the bridge here |
| `<REPO>/apps/fabric-desktop/node_modules/`, `dist/`, `src-tauri/binaries/`, `src-tauri/gen/` | npm packages and build output | yes; the build makes them again |
| `<DATA>/instance.lock` | the lock that allows one window per folder | with the folder |
| `<DATA>/broker/broker.db` with `-wal` and `-shm` | the encrypted store: requests, approvals, permissions, the ledger | no, unless you want to lose all of it |
| `<DATA>/broker/broker.lock` | the store's lock | with the folder |
| `<DATA>/broker/backups/` | backups taken before a migration | with the folder |
| `<DATA>/broker/prover/` | the rule checker's work folder | removed at quit |
| `<DATA>/broker/run/agent.sock` | the socket agents connect through | removed at a clean quit |
| `<DATA>/broker/bridge-keys/` | agents' keys, test-key runs only | with the folder; agents must then be added again |
| `<DATA>/Isabelle2025-2` and `<DATA>/isabelle-user-home` | Isabelle and its heap, only for a run with a data folder that sets none of the three Isabelle variables; `install-isabelle.sh --support-dir <DATA>` puts Isabelle there; this manual's runs set the variables and do not use it | yes, if no run uses that layout |
| `~/Library/Application Support/ai.paracels.fabric.calendar/Isabelle2025-2` and `isabelle-user-home` | Isabelle for the Finder layout (3.4) and its heap | yes, if you do not use that layout |
| Keychain `ai.paracels.fabric.calendar.store.debug`, account `database-key-v1` | the one store key that every debug run with a data folder and no test key shares | see 13; without it none of those stores opens again |
| Keychain `ai.paracels.fabric.calendar.google.debug`, account `refresh-token-v1.<account id>` | a Google sign-in of a debug run | after disconnecting; the access at Google stays until revoked there |
| Keychain `ai.paracels.fabric.calendar.bridge.debug`, account the agent's id | a debug bridge's key, in every run whose text names no key folder, the application opened from Finder included | after removing the agent |
| Keychain `ai.paracels.fabric.calendar.store`, account `database-key-v1` | the store key of the application opened from Finder | only if you remove that store too |
| Keychain `ai.paracels.fabric.calendar.google` and `ai.paracels.fabric.calendar.bridge` | names of a release build or of a broker started by hand; no build on main makes them through the application | nothing of yours should be there |
| `<CLIENT_FILE>`, for example `$HOME/.fabric-calendar-dev/google-oauth-client.json` | Google's client file | yes; you would need a new one from Google |
| Your AI program's configuration | the `fabric-calendar` entry you pasted | yes, after removing the agent |

Keychain items ending in `.test` come from tests run by hand and may be deleted.

Sources: apps/fabric-desktop/README.md ("The store", "Identifiers"); docs/plans/calendar-desktop-google-runbook.md
(section 12.1); crates/fabric-storage/src/lib.rs; apps/fabric-broker/src/shell.rs; relay/src/instance.rs;
apps/fabric-mcp-bridge/src/main.rs, broker/keychain.rs; apps/fabric-desktop/src-tauri/src/host.rs;
.gitignore; apps/fabric-desktop/.gitignore; scripts/setup.sh; scripts/setup-demo.sh.

## 12. Updating to a newer main

> **Not from the project's documents.** The documents give no update procedure, and no way to get a newer
> main. With Git you would run `git -C <REPO> pull` on the main branch, after Fabric Calendar is quit (step 1).
> Check the README and this manual's commit after updating.

Note: steps 2 to 5 can download, as in sections 3 and 4.

The documents do not describe these steps as an update procedure; they follow from what each script does.

1. Quit Fabric Calendar.
2. Get the newer main, for example with Git as the box above says.
3. Run `sh scripts/setup.sh`. It is safe to run again, and brings the toolchain to the version the repository pins.
4. Run `sh scripts/setup-demo.sh` again. It is safe: it downloads only when neither the unpacked Isabelle of the
   version it pins nor its archive is there. The version is the line `ISABELLE_VERSION=` in the script. If that
   name is no longer `Isabelle2025-2`, write the new name in its place in the start commands of 6.1, 6.3 and
   7.10.
5. Rebuild:

```sh
sh scripts/build-desktop.sh --configuration debug
```

6. Start as in 10.1.

What to expect:

- The build removes the old bundle and makes a new one at the same path, so the agents' texts still name the
  right bridge.
- The new build is a new code identity. macOS may ask again about the store's Keychain item: allow it. A bridge
  dialog for an approved agent may appear too: you can allow it.
- If the store's format changed, the store takes a backup into `broker/backups/` before it migrates. The
  documents do not describe the migration further.
- An older build cannot open a store that a newer one wrote. It says "The store was written by a newer Fabric
  Calendar". The documents give no way back.
- For a practice run, use a new folder as always.

Sources: scripts/setup.sh; scripts/build-desktop.sh; apps/fabric-desktop/README.md ("The store");
docs/plans/calendar-desktop-google-runbook.md (sections 12.3, 12.4); crates/fabric-storage/src/backup.rs,
migrate.rs, store.rs.

## 13. Removing everything

Do these steps in this order. The order is from runbook section 12.6: the Google sign-ins live in the Keychain,
not in the data folder, so the folder goes last.

### 13.1 In the application

1. Start the run as in 10.1.
2. On "Accounts and calendars", press "Disconnect" on each account.

Note: "Disconnect and ask Google to end the access" talks to Google: Google ends Fabric Calendar's access to the
account everywhere, also on another Mac. Either option ends for good every permission that names the account
and removes the account's sign-in from the Keychain. The account itself can come back only by signing in again
("Sign in again").

3. Choose "Disconnect and ask Google to end the access" (the runbook suggests this), or "Disconnect on this Mac
   only". Either way Fabric deletes the account's sign-in from the Keychain.
4. On "Agents", press "Remove" on each agent, then "Remove <name>".

Note: a removed agent cannot be brought back.

5. Press Command+Q.

You should now see each account "Disconnected" before you quit, and no `fabric-broker` process after:

```sh
pgrep -x fabric-broker
```

### 13.2 In Keychain Access

Note: deleting a store key cannot be undone. One debug store key serves every Google-run data folder, so
deleting it makes all of them unreadable for good, not only the one you remove.

Note: the `ai.paracels.fabric.calendar.bridge.debug` items also hold the keys of agents of the application opened
from Finder, because it is a debug build too. Deleting them means those agents must pair again.

1. Open Keychain Access.
2. Search for `ai.paracels.fabric.calendar`.
3. Delete every item of `ai.paracels.fabric.calendar.store.debug`, `ai.paracels.fabric.calendar.google.debug`
   and `ai.paracels.fabric.calendar.bridge.debug`.
4. Check that nothing appeared under `ai.paracels.fabric.calendar.google` or `ai.paracels.fabric.calendar.bridge`.
   If you opened the application from Finder, its store key is under `ai.paracels.fabric.calendar.store`; leave
   it unless you remove that store too.

### 13.3 The data folders

Note: this cannot be undone. It deletes the store: every request, approval, permission and record.

> **Not from the project's documents.** The runbook says only "Remove the data folder last." A command that
> does it is `rm -rf "<DATA>"`. Do the same for practice folders made with `mktemp -d`, if you know their paths.

If you opened the application from Finder or installed Isabelle with 3.4, its folder is
`~/Library/Application Support/ai.paracels.fabric.calendar`. The documents give no procedure for removing it.

### 13.4 Your AI programs

1. Remove the `fabric-calendar` entry from each AI program where you pasted it.

The project's documents do not say more about this step.

### 13.5 At Google

1. Remove Fabric Calendar's access in each Google account, if Google did not confirm it in 13.1.
2. Optionally delete the client, the project and the client file `<CLIENT_FILE>`.

The project's documents do not say more about this step: they name no Google page for it.

### 13.6 The repository

> **Not from the project's documents.** The build output and tools are in git-ignored folders. Commands that
> remove them, from `<REPO>`: `rm -rf target apps/fabric-desktop/node_modules apps/fabric-desktop/dist` and
> `rm -rf .tooling`. To build again, `setup.sh` and `setup-demo.sh` must download everything again, about
> 1.7 GB for Isabelle alone. Then delete `<REPO>` itself if you want.

Sources: docs/plans/calendar-desktop-google-runbook.md (section 12.6); apps/fabric-desktop/README.md ("The
store", "Identifiers"); apps/fabric-desktop/ui/src/accounts.ts, agents.ts; .gitignore;
apps/fabric-desktop/.gitignore.

## 14. Troubleshooting

When the application is started from Terminal, the broker's one-line reasons appear in that Terminal. For the
broker's own refusals the window shows only the exit code under "Details"; for the window's own refusals it shows
the reason. There are two kinds of refusal at start:

- The window refuses its settings before any broker starts: the strip says "Fabric Calendar is not installed
  correctly." with the reason after "Details:". There is no restart button. Correct the variables and start again.
- The broker refuses: the strip says "The broker stopped." with "exit code 78" under "Details", and Terminal shows
  a line starting `fabric-broker:` that names the variable. "Restart broker" repeats the same settings, so fix
  the variable, quit and start again.

### 14.1 The table

| What you see, exactly | Why | What to do |
|---|---|---|
| `error: Xcode Command Line Tools are required. Run: xcode-select --install` | Apple's tools are missing | run `xcode-select --install`, then `setup.sh` again |
| `error: rustup-init checksum mismatch: expected ...` | the download is not the pinned file | do not delete it before you look into why; ask the project |
| `error: the Rust toolchain is missing; run sh scripts/setup.sh first.` | `build-desktop.sh` before `setup.sh` | run `sh scripts/setup.sh` |
| `error: Node <version> cannot run TypeScript files directly; install Node 22.18 or later.` | Node is too old | install Node 22.18 or later |
| `error: node was not found; install Node 22.18 or later.` | no Node | install Node |
| `error: the release configuration is not implemented: ...` | only debug builds exist | use `--configuration debug` |
| `error: downloading Isabelle2025-2 failed. Rerun this script to resume.` | the download broke | run `sh scripts/setup-demo.sh` again |
| `error: Isabelle2025-2 archive mismatch. ...` | the archive is not the pinned one | do not delete it before you look into why |
| `error: Isabelle is not installed. Run: sh scripts/setup-demo.sh` | Isabelle is missing from the repository | run `sh scripts/setup-demo.sh` |
| `error: Fabric Calendar is already running on this Mac; quit it and run this again.` | `--packaged` with the application open | quit it, run the check again |
| "Fabric Calendar is not installed correctly." with Details naming `FABRIC_BROKER_GOOGLE_CLIENT_FILE is set without FABRIC_DESKTOP_DATA_DIR` | client file without a data folder | set `FABRIC_DESKTOP_DATA_DIR` |
| same, with Details `FABRIC_BROKER_GOOGLE_CLIENT_FILE is set with FABRIC_BROKER_KEY_SOURCE=test and the three rule prover paths` | the test key was left set in the Google run | unset `FABRIC_BROKER_KEY_SOURCE` and start again |
| same, with Details `the rule prover needs FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME and FABRIC_BROKER_RULES_DIR together, or none` | one or two of the three set | set all three |
| same, with Details `FABRIC_DESKTOP_DATA_DIR is "...", which is not an absolute path` | a relative data folder | give a full path |
| same, with Details `... which is the application's data directory ... or lies inside it` | the data folder is inside the application's folder | choose a folder elsewhere |
| same, with Details `the test key and the synthetic agent need FABRIC_DESKTOP_DATA_DIR` | test key without a data folder | add `FABRIC_DESKTOP_DATA_DIR` |
| same, with Details `FABRIC_BROKER_KEY_SOURCE is keychain-debug, which only the host sends` | `keychain-debug` set by hand | unset it |
| "The broker stopped.", Terminal `fabric-broker: FABRIC_BROKER_ISABELLE_HOME is "...", which holds no file bin/isabelle` | wrong Isabelle path | run from `<REPO>`; run `setup-demo.sh` |
| "The broker stopped.", Terminal `... FABRIC_BROKER_ISABELLE_USER_HOME is "...", which is not an existing directory` | `.tooling/isabelle/home` is missing | run `sh scripts/isabelle.sh version` |
| "The broker stopped.", Terminal `... FABRIC_BROKER_RULES_DIR is "...", which holds no file Fabric_Broker/ROOT` | wrong rules path, often not started from `<REPO>` | start from `<REPO>` |
| "The broker stopped.", Terminal `... FABRIC_BROKER_GOOGLE_CLIENT_FILE is not an absolute path` | relative client file path | give a full path |
| "The broker stopped.", Terminal `... FABRIC_BROKER_GOOGLE_CLIENT_FILE names a file that cannot be read` | no file is at the path you gave, or it cannot be read; the broker stops before it opens the store | check `<CLIENT_FILE>`: the folder and the file must exist before the start (7.7, step 6) |
| "The broker stopped.", Terminal `... names a file that is not JSON` (or `is too large to be a client file`, `is not a JSON object`, ``holds no Desktop app client (`installed`)``, `has no client id`, `has no client secret`) | the file is not a Desktop app client file | download a Desktop app client file again (7.7) |
| "Fabric Calendar is already open." | another window uses the same data folder | use that window, or quit it |
| "The rule checker is starting." | the first start builds the heap | wait; it can take minutes |
| "The rule checker is not running." with "This run has no rule checker. ..." | no Isabelle paths and no Isabelle in the data folder | start with the three variables (6.1, 7.10) |
| "The rule checker is not running." with "... will not try again in this run. ..." | it failed three times | quit and start again; read the Terminal line |
| "The broker cannot open its store." with "Another Fabric Calendar broker is using the store. ..." | a second broker holds the store | quit the other one; it tries again |
| "macOS did not let the broker use the store key in the Keychain." | you denied the Keychain dialog | quit, start again and allow it |
| "The store exists but its key is missing from the Keychain. ..." | the debug store item was deleted, or the folder was made with another key | use a new data folder |
| "The store key does not open the store. ..." | the folder was made with another key, and another run has already made the one shared debug store item | use a new data folder |
| "The store was created with the test key and this broker uses another. ..." | a practice folder reused for a Google run | use a new data folder |
| "The path of the file agents connect through is too long." | the data folder path is over 81 bytes | use a shorter folder |
| "Connect a Google account" dimmed with "This run of Fabric Calendar is not set up for Google, ..." | started without the client file, or a practice run | start as in 7.10 |
| "Fabric could not open your browser for Google's sign-in, so the sign-in did not start." | the broker could not open the browser | do not retry; run the `env -i ... open` check (7.11) |
| "Not connected: the sign-in gave less access than Fabric needs" | a permission was unticked | press "Sign in again" and leave every box ticked |
| "Not connected: access was refused at the sign-in" | you refused, or the account is not a test user | add it as a test user (7.5) and sign in again |
| "Google does not accept Fabric Calendar as an app that may sign you in. ..." | the client was deleted or its secret disabled | make a new client file (7.7) |
| "Needs you to sign in again" | the seven-day test limit, or the access was removed | press "Sign in again" |
| An account is "Connected" but says Fabric has not listed its calendars | the rule checker is not running yet | wait for Running |
| Agent: "Fabric Calendar is not running, or its connection ended. ..." | the application is closed, or the text names an old data folder | start it; add the agent again for a new folder |
| Agent: "Fabric Calendar does not accept this agent. ..." | the agent was removed, or its key changed | add a new agent |
| Agent: "Fabric Calendar's rule checker is not ready. ..." | the rule checker is starting | wait, then ask again |
| Agent: "A rule blocked the request: agent_not_paused. ..." | the agent is paused | press "Resume" |

### 14.2 Longer cases

**The browser does not open for Google.** The broker runs with a bare environment and opens the browser with
`/usr/bin/open`. The runbook says nobody had yet seen this work from such a process. Run the `env -i` command in
7.11. If that opens a browser, the bare environment alone is not the cause. Do not open a sign-in address by hand.

**The test key left set in the Google run.** The runbook says the broker then stops with exit code 78. With the
three Isabelle variables set, as in 7.10, the window refuses first, so you see "Fabric Calendar is not installed
correctly." instead. Both mean the same: unset `FABRIC_BROKER_KEY_SOURCE`.

**The Status screen says the store is held by another broker, but none is running.** The Status screen shows
"Cannot be opened: another broker process holds it" for every store problem except a refused Keychain. Read the
message in the strip: it gives the real reason.

**A store problem that names a backup or "move the store aside".** The documents give no procedure for restoring
a backup or moving a store aside. For a Google run, starting with a new `<DATA>` works, but you then connect your
accounts and add your agents again.

**Nothing restarts after the broker stopped.** That is on purpose. Press "Restart broker", or quit and start
again from Terminal.

Sources: apps/fabric-broker/src/config.rs, main.rs, google.rs, shell.rs, prover/mod.rs;
apps/fabric-desktop/src-tauri/src/host.rs; apps/fabric-desktop/relay/src/config.rs, session.rs;
crates/fabric-storage/src/store.rs; crates/fabric-google-calendar/src/client.rs; apps/fabric-desktop/ui/src/
text.ts, status.ts, accounts.ts; apps/fabric-mcp-bridge/src/mcp/render.rs; scripts/setup.sh, setup-demo.sh,
isabelle.sh, build-desktop.sh, verify-desktop.sh; docs/plans/calendar-desktop-google-runbook.md (sections 12.3,
12.5); apps/fabric-desktop/README.md ("The store").

## 15. What is not built yet

This manual therefore cannot tell you about these:

- A release build: the build script refuses it.
- A signed package: there is no Developer ID signature and no notarization.
- An installer or a disk image: none exists. A plan for one is in
  `docs/plans/calendar-desktop-standalone-installer-plan.md`; it is Proposed. Of it only the scripts of the
  offline kit exist, its first stage. No kit has been tried on a second Mac.
- Automatic updates: none exist.
- Google in the application opened from Finder: it passes no Google variable.
- Windows and Linux: the application builds only on macOS on Apple Silicon.
- A first-run setup screen: the page opens on "Review agent actions".
- Narrowing a request on its card, cancelling a request, deleting a custom profile, importing Google contacts.
- Groups as part of a permission: groups are stored but not used.
- Warnings from calendar preferences: preferences are stored only.
- Rules for email: planned for a later version.

Sources: scripts/build-desktop.sh; apps/fabric-desktop/README.md (opening paragraphs, "Build and check", "The
screens"); apps/fabric-desktop/ui/src/profiles.ts, preferences-view.ts; README.md.

## 16. Glossary

| Word | Meaning |
|---|---|
| broker | the program that keeps the encrypted store, decides with the rule checker and talks to Google; the window starts it |
| bridge | `fabric-mcp-bridge`, the program your AI program starts; it connects the agent to the broker |
| rule checker | Isabelle, the theorem prover that checks each request against the rules, on your Mac |
| profile | a set of ten rows, each "Allow", "Ask" or "Block"; one is in force for every agent |
| group | a named list of addresses and domains on "Contacts"; not yet used by permissions |
| permission | what you gave an agent: by approving it, or by "Allow" on a card with a duration |
| pairing code | twelve characters in three groups that the agent and the page both show; equal codes mean the right program holds the key |
| practice run | a debug run with the test key and the rule checker; changes go to a practice calendar in memory |
| held | a read's result that Fabric keeps for at most 24 hours until the agent asks for it |

Sources: apps/fabric-desktop/README.md; apps/fabric-desktop/ui/src/profiles.ts, groups-view.ts, agents.ts,
text.ts; docs/plans/calendar-desktop-w06-design.md (section 5).
