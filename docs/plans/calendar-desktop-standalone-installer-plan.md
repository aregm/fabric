# Fabric Calendar: a standalone, offline installer (plan)

Status: Proposed, for the owner to accept, change or reject. Nothing in it is built.
Amended 2026-12-13: the scripts of the first stage (items K1 to K4) are written; section 4a.7 says what they do
where it differs from this plan. Nothing else is built.
Date: 2026-12-13. Written against `main` at cfeb788.

Repository references are `file:line` at cfeb788. Anything about macOS, Apple's tools or Isabelle that was not
checked on this machine is written as an assumption and listed in section 10.

## 1. What is asked

The owner asked for a plan for a standalone installer of Fabric Calendar. Everything the application needs is packed
into one deliverable that installs and runs on an Apple Silicon Mac with no network at install time. At run time the
only network the product may use is Google itself.

"Standalone" and "offline" mean these testable statements:

- S1. Nothing is fetched at install time. Installing works on a Mac whose network is switched off.
- S2. Nothing is fetched at first start. The rule checker reaches "running" with the network off.
- S3. At run time the only remote addresses are Google's five HTTPS endpoints
  (`crates/fabric-google-calendar/src/endpoints.rs:143-154`) and the system browser for sign-in.
- S4. Without Google, the application opens, the store works, agents can be set up, and the rule checker starts and
  proves a fixed sample request (a new self-check, item I8). Calendar requests themselves need Google, because every
  answer is a fresh Google read (`docs/adr/ADR-111-calendar-authority-and-time-model.md:109`). The practice mode
  is debug only (`apps/fabric-broker/src/config.rs:206-212`), so a release has no practice calendar.
- S5. The install works on a Mac that has never been online with this software: no earlier download, no cached
  ticket, no developer checkout or toolchain.

The plan has two stages. The first stage is an offline kit made from today's debug build (section 4a). It needs no
Developer ID and can be had soon. It meets S1. By the code it meets S2 and S5, if assumptions V21, V23 and V26 hold,
which only item K5 shows. It meets S3 and S4 in part. The recommended way (sections 4 and 5) meets all five.

Terms used in this plan:

- Isabelle: the theorem prover that is the rule checker. It runs as a local server (`isabelle server`).
- Poly/ML: the ML compiler and run-time system on which Isabelle runs; its program is `poly`.
- Heap: a saved state of an Isabelle session (Pure, HOL, Fabric_Broker), so that a start need not rebuild it.
  "Isabelle session" always means such a logic session, never a person's or an agent's session.
- arm64_32: the Poly/ML build for Apple Silicon with 32-bit values, the one whose heaps ship in the distribution.
- Hardened runtime: a macOS signing option that limits what a program may do (for example writable code memory)
  unless its signature grants it by an entitlement.
- Notarization: Apple's notary service scans a signed build and issues a ticket. Stapled: the ticket is attached to
  the app or the DMG, so Gatekeeper can check it without the network.
- Translocated: macOS runs an app that was opened from where it was downloaded from a random read-only path
  (`AppTranslocation`) instead of its own folder.
- The strip: the line at the top of the application's page that says whether the rule checker runs.
- RD-8 and RD-17: open items with a set due point. RD-8 is a private byte-exact copy of the Isabelle archive, with
  no public mirror until licences are reviewed (plan:606). RD-17 is the licence and product posture, due at CD-G5
  (`docs/roadmap.md:319`).
- G4 and G5: gates of the plan. G4 is the acceptance matrix after CD-W10; G5 is the release rehearsal on a clean
  second Mac (plan:437-438).
- "An implementer": a person or AI coding assistant working in the repository without the owner's credentials.

## 2. Where the project stands today

The build makes a debug bundle only. `scripts/build-desktop.sh:56` refuses the release configuration ("release builds
are work package CD-W11") and `:45-46` refuses `--sign` and `--notarize`. Signing is ad hoc (`:21-22`). The output is
`target/debug/bundle/macos/Fabric Calendar.app` (`:64`). `tauri.conf.json:28` builds only the target `app` (no DMG),
`:29` adds the broker and the bridge as external binaries, `:30-33` adds the two rule files, and `:35-36` set macOS
15.0 and `signingIdentity` `"-"`.

The rule checker is not in the bundle. `apps/fabric-desktop/README.md:199` says "The application does not carry
Isabelle." In the installed layout, and so in every release, the broker looks for it in exactly one place,
`<support>/Isabelle2025-2`, with Isabelle's user home in `<support>/isabelle-user-home`
(`crates/fabric-broker-policy/src/gate.rs:82-93`, `:133-135`; `apps/fabric-broker/src/config.rs:526-532`). A debug
build may be given three developer variables instead (`apps/fabric-desktop/src-tauri/src/host.rs:640-670`).
The support folder is `~/Library/Application Support/ai.paracels.fabric.calendar`. `scripts/install-isabelle.sh`
puts Isabelle there: it downloads the pinned archive or takes `--archive <file>`, checks size and SHA-256
(`:51-53`), unpacks and renames it in one step, and needs no administrator rights. Without Isabelle the
application opens and carries nothing out (README.md:209); the plan forbids "a permissive fallback" (plan:415).

What a release build lacks today:

- a release configuration and its checks;
- Developer ID signing, notarization, stapling and a DMG (all CD-W11, `build-desktop.sh:21-22`);
- fixed signing identifiers for the broker and the bridge (README.md:226-227, "Proposed for CD-W11");
- Google: "The installed application has no Google access" (README.md:5); a release host drops the Google
  variables (`apps/fabric-desktop/src-tauri/src/host.rs:236`);
- an icon (`src-tauri/icons` holds only `icon.png`), third-party notices (README.md:114);
- a release counterpart of `verify-desktop.sh --packaged` and `--installed-proofs`, which accept a debug bundle only.

Inventory (sizes measured read-only on this Mac; "est." marks an estimate):

| Part | Where it comes from today | Network | Size | What the installer must do |
|---|---|---|---|---|
| Rust toolchain and rustup | `scripts/setup.sh` into `.tooling` | Build only | 690 MB | Nothing; build machine only |
| Rust crates (two lockfiles) | crates.io via `cargo fetch --locked` | Build only | 364 MB registry | Nothing; vendor for offline builds |
| npm packages (Tauri CLI, TypeScript) | `npm ci` in `build-desktop.sh:92` | Build only | 35 tarballs | Nothing; build machine only |
| Host, broker, bridge (arm64) | `build-desktop.sh`, debug | None at run time | 73 to 85 MB debug | Ship a signed release build |
| Page (HTML, CSS, JS) | Built into the host | None (CSP `tauri.conf.json:23`) | Small | Nothing |
| Rule files ROOT and .thy | Bundle `Contents/Resources/isabelle` | None | 42 KB | Ship from the same commit as the broker |
| Isabelle2025-2 archive | `install-isabelle.sh` download | Install time today | 1,730,395,791 B | Carry it, trimmed, in the deliverable |
| Isabelle unpacked, full | `<support>/Isabelle2025-2` | None | 3.3 GiB by `du`, about 3.5 GB | Replace by a trimmed arm64 tree (~0.65 GB est.) |
| HOL and Pure heaps (arm64_32) | In the distribution | None | 277 MB with logs | Keep |
| Fabric_Broker heap | Built at first start in the user home | None (CPU only) | 28 MB | Prebuild if accepted, else first start |
| Google OAuth client file | `FABRIC_BROKER_GOOGLE_CLIENT_FILE`, read by the broker in every build; the host passes it in debug builds only (README.md:5) | None | Small | Ship in Resources; release host passes it |
| Keychain items | Created at first start | None | Small | Nothing; survive upgrades |

## 3. What the approved documents decide and leave open

Decided:

- Distribution is "a stapled DMG (frozen at G0, CD-W00f)", with Developer ID signing, hardened runtime, notarization
  and stapling as release gates (`docs/plans/calendar-desktop-plan.md:413`, `:596`).
- Writable state stays outside the signed bundle (plan:417). Manual signed upgrades are enough; an automatic updater
  needs its own approval (plan:419).
- The setup text for agents works only for Fabric in `/Applications` (plan:689, OD22). A release bridge also
  accepts `~/Applications` and refuses `/Volumes` and translocated paths
  (`apps/fabric-mcp-bridge/src/config_text.rs:133-138`).
- Isabelle is release critical, upstream is not signed or notarized, nesting it does not by itself make the product
  distributable, and the app must never point at `.tooling` (plan:415).
- Q09 was answered in part: Isabelle2025-2, installed into a fixed folder; "Bundling or download is decided at
  release" (plan:626, :637).
- The installed layout (support folder, `Isabelle2025-2`, `isabelle-user-home`) is set in
  `docs/plans/calendar-desktop-prover-wiring-design.md`, section 10.1, lines 2030-2031.
- In a release the OAuth client id and secret are part of the package (CO10,
  `docs/plans/calendar-desktop-w05-design.md:1146`).

Open:

- Q09's other half: bundle against download (plan:637).
- RD-8: a private byte-exact copy of the archive, and no public mirror until licences are reviewed (plan:606).
- RD-17: licence and product posture, due at CD-G5 (`docs/roadmap.md:319`).
- The release OAuth client, OD14 (the AI-agent switch, `calendar-desktop-phase2-design.md:8228`) and Q08 (branding,
  privacy policy, verification).
- Developer ID certificates (plan, CD-W00c: "certificates at release").

Where this plan sits: inside CD-W11. Its row reads "Signing/notarization, Isabelle runtime installation, Google
production-readiness, installation docs and support export" (plan:438). It keeps the frozen DMG format. CD-W11
depends on gate G4 (plan:438), so building it now needs the owner to reorder (decision D9). Writing it does not.

## 4. The three ways considered

- A. All in the app. A stapled DMG with one app. The app carries a trimmed, Developer ID re-signed Isabelle inside
  its bundle, plus a prebuilt Fabric_Broker heap. One drag to `/Applications`.
- B. Installer package. A signed, notarized `.pkg` puts the app in `/Applications` and a trimmed, signed Isabelle in
  `/Library/Application Support/ai.paracels.fabric.calendar/Isabelle2025-2`, root-owned and read-only.
- C. First-start unpack. A stapled DMG; the app carries a pinned archive of the trimmed Isabelle and unpacks it into
  today's per-user support folder at first start. The broker does not change.

| Criterion | A. All in the app | B. Installer package | C. First-start unpack |
|---|---|---|---|
| What the person does | Drag to Applications, open | Run Installer, admin password, open | Drag to Applications, open, wait for unpack |
| Offline guarantee | Finder copy only; nothing runs at install | Static scripts; checked by grep | Unpack uses local `tar` only |
| Signing and Gatekeeper | Apple notarizes every Isabelle binary in the app | Apple notarizes the payload; files not quarantined | Notary may never see the binaries; our pin replaces Gatekeeper |
| Rule checker found by | Code change: look inside the bundle | Code change: third, system folder | Unchanged support folder |
| Size (download / disk) | ~0.3 to 0.5 GB / ~0.65 GB once | ~0.4 to 0.5 GB / ~0.65 GB once | ~0.3 to 0.5 GB / app plus 0.65 GB per user |
| Upgrade | Replace the app; runtime goes with it | Run new pkg; stale files possible | Replace app, then swap runtime folder |
| Uninstall | Trash the app, then the data steps | Root uninstall script | Trash app, then per-user data |
| Fits frozen decisions | DMG yes; layout amended | DMG no (or pkg inside DMG); admin rights | DMG yes; layout unchanged |
| Effort | Medium to large | Large | Medium to large |
| Main risk | Poly/ML under hardened runtime; writes into the sealed tree | Same, plus root scripts | Trust outside Gatekeeper, against plan:415 |

Recommendation: way A, with two parts borrowed from the others. From C: the host refuses to start from `/Volumes` or a
translocated path and says "Move Fabric Calendar to the Applications folder, then open it again." From B: a runtime
manifest pinned in the broker, and an offline self-check of the rule checker. Before the Developer ID exists, the
first stage of section 4a, an offline kit made from today's debug build, can already carry the application to a Mac
with no network.

Reasons:

1. It keeps the frozen format (a stapled DMG, plan:413) and the frozen location (`/Applications`, plan:689).
2. It is the only way in which Apple's notarization covers the programs that decide what an agent may do. Way C
   puts them on disk past Gatekeeper. plan:415 allows "A manual external-runtime installation" as an "explicitly
   accepted onboarding alternative"; way C's unpack at first start is automatic, not manual, so it would need the
   owner to accept it as a form of that alternative.
3. No root scripts, no administrator password, no writes into anyone's home by an installer.
4. Upgrade and uninstall are one replace or one trash of the app; no old runtime is left behind, unlike today
   (prover-wiring-design.md:2319-2320).
5. One copy per Mac instead of one per user account.
6. The code change is small: one line in each of two layout functions (`gate.rs:133`, `config.rs:526`).

Its weakest point: nobody has shown that Poly/ML 5.9.2 runs under the hardened runtime, that the notary service
accepts the trimmed tree, or that Isabelle never writes into its own folder. Item I1 tests two of them with ad hoc
signatures before anything else is built: Poly/ML under the hardened runtime, and no writes into the tree. How far
an ad hoc trial predicts a Developer ID signature is itself to verify (V16). No ad hoc trial can test notarization:
only a submission to Apple's notary service can, and that needs the owner's Developer ID and notary credentials
(5.4). So the owner first notarizes the trial tree early (item I1b), before I4 and I6. Decisions D1 and D2 wait for
the results of both I1 and I1b. If Poly/ML cannot run under the hardened runtime, or the notary refuses the tree,
the fallback is way C with the owner explicitly accepting it (decision D2).

## 4a. A first stage that needs no Developer ID: an offline kit

### 4a.1 What it is, and what it is not

The offline kit, proposed here, is a folder that would carry today's debug bundle, the pinned Isabelle archive and
the existing install script to an Apple Silicon Mac with no network and no checkout. There the person installs
Isabelle from the archive (V23) and starts the application from Terminal in the installed layout that the code
already has. It needs no Developer ID, no notary service, no licence review and no release OAuth client, so it can
be had long before the recommended way.

It is not the standalone installer of section 1. It is a debug build signed ad hoc (`build-desktop.sh:21-22`, `:101`):
Apple vouches for nothing, and opening it is the person's own decision against Gatekeeper (V20, V21). It has no
release configuration, no DMG from the build, no fixed identifiers for the broker and the bridge, and no self-check.
Against section 1:

- S1: met. With `--archive` the install script never calls `curl` (`scripts/install-isabelle.sh:144-155`).
- S2: met by the code: the heap is built locally (README.md:207); shown with the network off only by item K5.
- S3: in part. The kit adds no network use, but nothing checks it, and a debug build carries the loopback fake
  Google (`endpoints.rs:160`, `#[cfg(debug_assertions)]`).
- S4: in part. A practice run proves a request and carries it out on a practice calendar; there is no self-check (I8).
- S5: met by the code if Gatekeeper lets the app run (V21, V26) and upstream Isabelle runs there (V23). The page is
  built into the host (`tauri.conf.json:7-8`, no development URL), the theory is compiled in (`theory.rs:10,13`),
  and `CARGO_MANIFEST_DIR` occurs only in tests, for example `host.rs:999` below `mod tests` at `:990`,
  `shell.rs:2661,5376` below `:2080`, `apps/fabric-broker/src/prover/mod.rs:1196` below `:992-993` and
  `crates/fabric-broker-core/src/service/handshake.rs:667` below `:657-658`. The executables link only system
  libraries (`otool -L` on the bundle, read on this Mac).

### 4a.2 What the kit holds

| Part | Today | Size | Comes from |
|---|---|---|---|
| `Fabric Calendar.app`, the debug bundle | Exists; made by `scripts/build-desktop.sh` | 85 MB (one bundle measured) | `target/debug/bundle/macos` (`build-desktop.sh:64`) |
| `Isabelle2025-2_macos.tar.gz`, the pinned archive | Exists after `scripts/setup-demo.sh` | 1,730,395,791 B | `.tooling/isabelle/download` (`setup-demo.sh:34-36`) |
| `install-isabelle.sh` | Exists | 8,660 B | `scripts/`; it carries its own pin (`:48-52`) and reads no other repository file |
| A start script | New, item K2 | Small | |
| A short README for the person | New, item K3 | Small | |
| `SHA256SUMS` and the commit the bundle was built from | New, item K1 | Small | |

The kit is about 1.82 GB. The Mac needs about 3.5 GB for the unpacked Isabelle (`install-isabelle.sh:173`) and room
for the heap; `--installed-proofs` asks for 4 GB free (`scripts/verify-desktop.sh:554-556`). The kit carries no
Google client file and no other secret. The bundle measured above was built at 0f3d779, before cfeb788; a kit is made
from a bundle built at the commit it names.

### 4a.3 What a person does on a Mac with no network

Where Isabelle goes follows from the code. The host takes its folder from Tauri's application data folder
(`apps/fabric-desktop/src-tauri/src/main.rs:59`), or in a debug build from `FABRIC_DESKTOP_DATA_DIR`, and passes it
as the support folder of the installed layout when no rule-checker variable is set (`host.rs:656-662`). The broker
looks for Isabelle only at `<support>/Isabelle2025-2` and builds the heap in `<support>/isabelle-user-home`
(`gate.rs:86,90`; `config.rs:522-531`). So:

- A start from Terminal with `FABRIC_DESKTOP_DATA_DIR=D` finds Isabelle in `D`, installed with `--support-dir D`.
  `D` must be absolute (`host.rs:294`), have no `..` (`host.rs:482`), and lie outside the application's own folder
  (`host.rs:516`); the script creates `D` only if its parent exists (`install-isabelle.sh:118-121`). The kit uses
  this start.
- A start from Finder finds Isabelle in `~/Library/Application Support/ai.paracels.fabric.calendar`, the script's
  default (`install-isabelle.sh:82-85`). The kit does not use it (decision D13): with no variable a debug host uses
  the product's folder and the product's Keychain item `ai.paracels.fabric.calendar.store` (`host.rs:314`,
  `:354-356`; README.md:209), made under an ad hoc identity that a later signed release does not share (README.md:108).

The steps, for a practice run (amended 2026-12-13: steps 1, 3 and 4 are corrected, and step 2 extended, in 4a.7):

1. Copy the kit from a USB stick (V20, V24). Move the app to `/Applications` or another folder where it stays,
   because a moved app builds the heap again (README.md:207). The kit starts the app from Terminal (step 4); whether
   Gatekeeper lets a quarantined copy and its child programs run that way is V26. Translocation concerns only an app
   opened from Finder (V21).
2. In the kit folder, check `SHA256SUMS` with `shasum` and the app with `codesign --verify --deep --strict` (V22).
3. Choose a short absolute folder `D`, for example `$HOME/FabricPractice` (the agent socket path is limited to 103
   bytes, `listener.rs:65`), and run `sh install-isabelle.sh --support-dir "$D" --archive <kit archive>`. It checks
   size and SHA-256 first (`:157-165`), runs nothing from the archive (`:23`) and ends "Isabelle2025-2 is installed
   in ..." (`:194`).
4. Run the start script. It sets the environment of `--installed-proofs` step 5 (`verify-desktop.sh:628-633`),
   with the synthetic agent and the trace optional: `FABRIC_DESKTOP_DATA_DIR=D`, `FABRIC_BROKER_KEY_SOURCE=test`,
   optionally `FABRIC_BROKER_SYNTHETIC_AGENT=1` and `FABRIC_DESKTOP_TRACE=1`, the five rule-checker and layout
   variables unset; then it starts `Contents/MacOS/fabric-desktop` of the app by the app's physical path
   (`pwd -P`), since Tauri does not find the resources of an executable whose path goes through a symbolic link
   (`verify-desktop.sh:530-532`), and a host without them starts nothing (`host.rs:637`, `:664`).
5. Wait until "The rule checker is starting." (`ui/src/model.ts:90`) goes: "about half a minute; on a slower Mac it
   takes longer" (README.md:207). With the synthetic agent, approve its request; it is carried out on the
   practice calendar.

### 4a.4 What works and what does not

- Practice run: works without the checkout. A debug run with the test key, a found Isabelle and no Google is practice
  (`apps/fabric-broker/src/config.rs:209-214`), and an installed Isabelle counts (`config.rs:359-368`). It never
  touches the Keychain (README.md:128). README.md:176 asks for a new scratch folder for every practice run, so the
  start script moves an earlier `D/broker` aside, never deletes it, and keeps Isabelle and its heap in `D`. It does
  not move it while a run with `D` goes on: the host holds `D/instance.lock` while it runs (`host.rs:116`, `:781`).
- Agents: the broker gives a debug text only when the bridge lies beside it (`shell.rs:373-375`), for any absolute
  path (`config_text.rs:52-53`, `:225-227`). The text begins with the test line (`config_text.rs:16`); in a practice
  run it names `--socket D/broker/run/agent.sock` and `--key-dir D/broker/bridge-keys` (`shell.rs:450-475`).
- Google: only from Terminal, with `D`, no key source, no synthetic agent (the host refuses one without the test
  key, `host.rs:363`) and `FABRIC_BROKER_GOOGLE_CLIENT_FILE` set to an absolute file.
  The host then sends `keychain-debug` (`host.rs:313`) and passes the file (`host.rs:236-251`); the broker accepts it
  with a rule checker (`config.rs:408-410`). Its Keychain items:
  `ai.paracels.fabric.calendar.store.debug` (`shell.rs:326`), `ai.paracels.fabric.calendar.google.debug`
  (`crates/fabric-google-calendar/src/keychain.rs:56`), and `ai.paracels.fabric.calendar.bridge.debug` for a bridge
  given no `--key-dir` (README.md:233). On a new Mac each program makes its own items. The runbook says macOS
  "asks nothing" when a bridge makes the item of a new agent, and that a dialog at that moment is one to deny,
  because an item for that agent's id was already there (`calendar-desktop-google-runbook.md:22-24`, `:426-429`).
  For the store's key the documents differ: README.md:108 says macOS asks once at the first launch, the runbook
  that a dialog can appear after a rebuild (`:405-406`). The kit's README says what the manual says, and K5 records
  what a second Mac shows (V25). Google's real endpoints are used (`google.rs:250`), so on a Mac with no
  network Google is set up but cannot be reached. This start uses its own folder and its own Isabelle, apart from
  the practice store. It has never been run with the installed layout: the Google run of the runbook uses the
  three developer paths (`calendar-desktop-google-runbook.md:388-401`).
- Refused, nothing started: a Google name without `D` (`host.rs:239-242`); the test key or the synthetic agent
  without `D` (`host.rs:350`); the test key, a Google name and the three developer paths (`host.rs:244-248`); the
  test key, the client file and a found Isabelle (`config.rs:430-439`, exit 78); the test key and the client file
  without the fake server's port (`config.rs:457-463`); `keychain-debug` set by hand (`host.rs:320`).
- Not in the kit: Google on an offline Mac, the self-check, upgrades other than replacing the app, any release.

### 4a.5 Who may receive it

RD-8 allows a private byte-exact copy of the archive and "no public mirror until the bundled licences are reviewed"
(plan:606), and upstream Isabelle is not signed or notarized (plan:415). The kit carries both. It is therefore for
the owner's own Macs, or for people he hands it to privately; that is his decision (D12). It is never put in a
public place.

### 4a.6 How it is checked

Automated, on the build Mac (item K4). `--installed-proofs` already does what the kit does: it installs from the
local archive into a scratch folder with spaces (`verify-desktop.sh:565-568`), copies the bundle and verifies its
signature (`:612-616`), starts the copy with the test key (`:628-633`), waits up to 900 s (`:512`), checks the heap
and proves a request with the broker's live test (`:676-684`). Its bundle, archive and script are fixed to the
checkout (`:519-524`), so K4 lets it take them from a kit folder; the comparison with the checkout's rule files
(`:282`) and the live test stay, because the check runs on the build Mac. It never uses the Keychain (`:97`).

By hand, on a second Mac (item K5): the owner runs section 4a.3 with the network off, in an account that never ran
Fabric Calendar, and records the quarantine attributes, Gatekeeper's answer and the time to "running".

### 4a.7 Amended 2026-12-13: what the kit's scripts do, where it differs from sections 4a, 6, 9 and 10

Items K1 to K4 were written on 2026-12-13: `scripts/pack-offline-kit.sh`, `scripts/kit/start-fabric-calendar.sh`,
`scripts/kit/README.md`, and the mode `--kit-proofs` of `scripts/verify-desktop.sh`. Reading the code for them
showed that parts of this section were wrong or unwise. The text above is kept as it was written; where the two
differ, this subsection is right.

- The steps (4a.3). The person copies the whole kit folder to the internal disk, to the place where it stays, and
  checks it there. The application is not moved out of the kit: step 1 above had it moved before step 2 checked
  `SHA256SUMS`, and that check would then fail. Step 2 has two more checks in the kit's README: no file whose name
  begins with `._`, and no file with the quarantine attribute. There is one path, the start script: it installs
  Isabelle itself, so the separate installer command of step 3 is gone.
- The start script starts only the application beside it. A release application would ignore the data folder and
  the test key and use the real store and the Keychain (`apps/fabric-desktop/src-tauri/src/host.rs:256-276`). So
  the script has no option that names another application, checks the application against `SHA256SUMS`, and
  refuses one that is not a debug build.
- The data folder. Besides the host's rules, the script refuses a folder that holds anything a practice run did
  not put there, and it checks everything before Isabelle is unpacked. It moves an earlier store to
  `D/earlier-runs/`. It unsets every inherited `FABRIC_BROKER_*` and `FABRIC_DESKTOP_*` name, not five only. It
  tells that a run goes on by probing the lock with `lockf`, with `lsof` only where `lockf` is missing (the K2 row
  names `lsof` alone), and it looks for Isabelle processes that a run ended with Ctrl-C left behind. It never stops
  a process. No mode of the check script tries the refusal while a run goes on, which the K2 row promises: it was
  tried by hand only.
- The tools (V22). The start script and the README's checks call more of the system's tools than V22 names: `sh`,
  `uname`, `dirname`, `basename`, `tr`, `wc`, `grep`, `sed`, `awk`, `ls`, `find`, `sort`, `head`, `id`, `ps`, `df`,
  `env`, `date`, `mkdir`, `rmdir`, `mv`, `shasum`, `codesign`, `xattr`, and `lockf` or `lsof`. K5 shows whether a
  Mac without Apple's command line tools has them all.
- The commit (4a.2, K1). Nothing in a bundle records the commit it was built from. The pack script writes the
  commit of the checkout that held the bundle into `BUILD-INFO.txt` as observed, not stamped. It refuses a bundle
  from a checkout with modified tracked files, and one whose host is older than that checkout's HEAD.
- Who may receive it (4a.5). Only the owner's own Macs, as decision D12 proposes. The words "or for people he
  hands it to privately" above went further than D12.
- The kit's README (K3) lists no Keychain names. A practice run makes no Keychain item, and naming the debug
  items would point to the Google start, which the kit does not offer.
- The check (4a.6, K4). It is a mode of its own, `--kit-proofs <kit folder>`, and `--installed-proofs` is
  unchanged. Its scratch folder lies under `/private/tmp`: the scratch path of `--installed-proofs` gives a socket
  path of 132 bytes on the build Mac, over the 103 bytes that macOS binds
  (`apps/fabric-broker/src/listener.rs:65`), which the start script keeps by allowing a data folder of at most 81
  bytes. It refuses a kit whose recorded
  commit is not its checkout's HEAD, because its last step proves a request with the checkout's code
  (`apps/fabric-broker/tests/live.rs`, the test `a_request_is_proved_through_the_installed_layout`) and would
  vouch wrongly for a kit of another commit. Comparing the rule files, as a risk row of section 9 says, does not
  catch a stale bundle. The mode also starts the kit a second time on the same data folder.
- The manual (section 6, the paragraph on I13). It said the manual "describes no installer and no kit, since
  neither exists". The manual now points to the kit's scripts and says that no kit has been tried on a second Mac.
- Still not done: the part of `--kit-proofs` that starts the application has not been run, no bundle is built at
  the commit of the scripts, and K5 is the owner's.

## 5. Design of the recommended way

### 5.1 The deliverable

One file, `Fabric Calendar-<version>.dmg`, signed, notarized and stapled. It holds `Fabric Calendar.app` (itself
notarized and stapled, so the copy in `/Applications` checks offline), an alias to `/Applications`, a background
that says "Drag to Applications", and the manual as a PDF. A SHA-256 of the DMG is published through a separate
channel (decision D10).

### 5.2 Layout on disk

In the bundle (new items marked new):

- `Contents/MacOS/fabric-desktop`, identifier `ai.paracels.fabric.calendar`.
- `Contents/MacOS/fabric-broker`, identifier `ai.paracels.fabric.calendar.broker` (new).
- `Contents/MacOS/fabric-mcp-bridge`, identifier `ai.paracels.fabric.calendar.bridge` (new).
- `Contents/Resources/isabelle/Fabric_Broker/{ROOT,Fabric_Broker.thy}`, unchanged, no `ROOTS`.
- `Contents/Resources/Isabelle2025-2/` (new): the trimmed runtime as a plain folder, as `install-isabelle.sh:183`
  makes it today, with `etc/ISABELLE_IDENTIFIER` reading `Isabelle2025-2`. If the trial shows that codesign or the
  notary objects to Mach-O files under Resources, the place becomes `Contents/Library/Isabelle2025-2` instead.
- `Contents/Resources/google-client.json` (new): the release Desktop client (CO10).
- `Contents/Resources/Notices/` (new): every licence text listed in 5.3.
- An `.icns` icon (new).

Per user, unchanged from today (README.md:99-103, :238), under
`~/Library/Application Support/ai.paracels.fabric.calendar`: `instance.lock`, `broker/` (store, `broker.lock`,
`backups/`, `run/agent.sock`, `prover/`) and `isabelle-user-home/`.
There is no `Isabelle2025-2` folder there any more. Keychain: services `ai.paracels.fabric.calendar.store`, `.google`
and `.bridge` (README.md:228-232).

Code that changes:

- `gate.rs:133` and `config.rs:526`: `isabelle_home` becomes `<resources>/Isabelle2025-2`. The user home and the
  rules folder stay. The comments at `gate.rs:110-124` and `config.rs:20-23` follow.
- `config.rs:161`, `:176`: a missing or other Isabelle now means a damaged bundle; the text ends "Install Fabric
  Calendar again."
- `host.rs:236`: a release host passes `FABRIC_BROKER_GOOGLE_CLIENT_FILE=<Resources>/google-client.json`, a path
  it computes itself.
- `apps/fabric-desktop/src-tauri/src/main.rs:55-73`, the setup closure (new check): if the running executable is
  under `/Volumes` or its path contains `AppTranslocation`, start no broker and show the move message.
- Debug builds keep the three developer variables and today's support-folder lookup; whether a release also accepts a
  script-installed `<support>/Isabelle2025-2` is decision D6 (default: no).

These change the installed layout of prover-wiring-design.md section 10.1 and README.md:197-217. They are design
amendments that the owner sees before they are applied (decision D1).

### 5.3 The rule checker pack

What the broker uses: one command, `<isabelle_home>/bin/isabelle server -n <name>`, with `USER_HOME` set and a fixed
`PATH` (`crates/fabric-policy/src/server.rs:189-192`, `:596-598`; `apps/fabric-desktop/relay/src/config.rs:124`),
then the server's loopback protocol: `session_start` of `Fabric_Broker` and `use_theories` (`gate.rs:373-382`).

What is kept (about 650 MB by a sum of `du` with the JDK exclusions below, not yet a tested tree): `bin`, `etc`,
`lib` without `browser_info.db`, `src/Pure`, `src/HOL`, `src/Tools` without `Find_Facts/lib`, the arm64_32 Pure and
HOL heaps with their logs (277 MB), Poly/ML arm64_32 with its sources, the arm64 Zulu JDK (about 205 MB without
`jmods`, `src.zip`, `demo`, `man`; about 255 MB if `src.zip` is kept), Scala, sqlite-jdbc and zstd-jni (lib and
arm64), xz-java, isabelle_setup, bash_process, gnu-utils, the fonts, `COPYRIGHT`, `README`. `src/HOL` stays on the
assumption that the heaps' build records list the HOL sources and that Isabelle checks them (V18).

What is dropped: every component of the distribution's `etc/components` that is not in the keep list (read on this
Mac). That is vscodium (804 MB), the VS Code extension, jEdit, elm, stack, mlton, solr, naproche, pdfjs, the external
provers (cvc5, e, spass, vampire, verit, z3, zipperposition, kodkodi, nunchaku, minisat, csdp, smbc), postgresql,
jsoup, flatlaf, jsvg, javamail, jfreechart, jortho, rsync, opam, find_facts_web, prismjs, bib2xhtml and the LaTeX
styles (easychair, eptcs, foiltex, lipics, llncs). Also dropped: `doc/`, the other logics, every x86_64, Linux and
Cygwin part, the x86_64_32 heaps, the x86_64 GUI launcher and `Contents/`. Some of these jars are on Isabelle/Scala's
class path; V4 and I1 confirm that the server and the session start without them.

How it is trimmed: a new script `scripts/stage-isabelle-runtime.sh --archive <file>` checks the existing pin
(`install-isabelle.sh:51-53`), unpacks into a scratch folder, keeps the paths in a committed keep list, rewrites
`etc/components` and `ROOTS` to the kept parts, and writes `etc/FABRIC_MANIFEST` (path, mode, SHA-256 of every file).
It downloads nothing. The manifest's SHA-256 is compiled into the broker, as the theory is (`theory.rs:10,13`), and
checked before "Found" counts, so a pruned or edited tree that the two-file check (`gate.rs:156-175`) would accept is
refused.

The prebuilt heap and the broker's pin:

- The broker's pin is untouched. Before each start it hashes the bundled `Fabric_Broker.thy` against the compiled
  theory, compares `ROOT` byte for byte and refuses `ROOTS` (`apps/fabric-broker/src/prover/mod.rs:963-976`).
- The heap is built in the release pipeline from the same commit's files, with the staged app at exactly
  `/Applications/Fabric Calendar.app`, into the runtime's own `heaps/` folder (assumption V5). The build record holds
  the theory by absolute path, so it matches only at that path (assumption V5). The shipped heap is therefore used
  only under `/Applications`. The setup text for agents needs that place (plan:689), but the release bridge also
  accepts `~/Applications` (`config_text.rs:133-136`), and the proposed host check refuses only `/Volumes` and
  translocated paths. An app in `~/Applications` would run and rebuild the heap in the user home.
- If Isabelle finds the shipped heap out of date (a moved app, other options), it is assumed to build one in the user
  home, as it does today (`gate.rs:123-124`), and not to fail on the read-only shipped heap (V19). Today's build
  takes "about half a minute" (README.md:207), CPU only. It is never a permissive fallback.
- A release check reads the heap's build record and asserts that its theory digest and parent heaps are the bundled
  ones.

Licences and notices to carry in `Contents/Resources/Notices`: SQLCipher (BSD-3-Clause) and rusqlite (MIT)
(README.md:114); the Rust crate licences; Isabelle's `COPYRIGHT`; Poly/ML (LGPL 2.1, with its source, which the
component holds); the Zulu JDK `legal/` folder and `DISCLAIMER`; Scala and sqlite-jdbc (Apache 2.0, with NOTICE
files); zstd-jni (BSD-2-Clause); xz-java; GNU tar and coreutils from gnu-utils (GPL v3, which needs the source or a
written offer; the component holds only a pointer); bash_process (its source is included). Shipping any of this waits
for the licence review (decision D3).

### 5.4 Signing and notarization

Only the owner can sign and notarize: it needs his Developer ID Application certificate and notary credentials. The
order is from the inside out, every Mach-O with `--options runtime --timestamp` (assumptions V1 to V4):

1. The runtime's own binaries: `poly`, `polyc`, `polyimport`, `libgmp.10.dylib`, `libsha1.so`, `bash_process`,
   `printenv`, `tar`, the sqlite and zstd dylibs. `poly` gets entitlements found by the trial (likely `allow-jit` or
   `allow-unsigned-executable-memory`). `libgmp` is loaded through `@executable_path`, so it carries the same team
   (library validation between `poly` and `libgmp`: V15).
2. The JDK: keep Azul's Developer ID signature, or re-sign with Azul's entitlements (decision D4). With Azul's
   signature kept, `java` would load sqlite and zstd dylibs signed by Fabric's team; whether library validation
   allows that mix is assumption V15.
3. Mac native libraries inside the sqlite-jdbc and zstd-jni jars: removed, on the assumption that Isabelle loads them
   from the component folder (V17), or signed and repacked.
4. Broker and bridge with their fixed identifiers; then the host and the app.
5. Notarize the app (zip, `notarytool submit --wait`), staple the app; build the DMG, sign it, notarize it, staple it.

With a stable team and fixed identifiers, the Keychain items keep working across upgrades (assumption V8). The first
signed release asks once for items that ad hoc builds created (README.md:108 explains the ad hoc case).

### 5.5 The first start with no network

1. The person drags the app to `/Applications` and opens it. Gatekeeper checks the stapled ticket locally (V6).
2. The host creates the support folder and the store. README.md:108 says macOS asks once about the Keychain item;
   whether it asks about an item the application makes itself is V25. If it asks, the person allows it.
3. The strip says "The rule checker is starting." (`ui/src/model.ts:90`). With the prebuilt heap this takes
   seconds; otherwise "about half a minute" (README.md:207); the gate allows 600 s (`gate.rs:26`).
4. The rule checker runs. Agents can be set up: "Copy the text" gives an MCP entry named `fabric-calendar`
   (`calendar-desktop-w06-design.md:739`) for `/Applications/Fabric Calendar.app/Contents/MacOS/fabric-mcp-bridge`.
5. Linking Google is the first step that needs the network.

### 5.6 Upgrade

The person quits Fabric Calendar, opens the new DMG, drags and chooses Replace, and opens it. The single-instance lock
(acquired at `host.rs:781`) and `broker.lock` stop two copies. What must survive, and does: the support folder's
`broker/` (the store; a migration takes a backup in `broker/backups/`, README.md:100), the Keychain items (same team
and identifiers), and the path `/Applications/Fabric Calendar.app`, which every pasted agent entry names. The runtime
and its heap are replaced with the app. A change of Isabelle version changes every proof id (the version is hashed
into it, `crates/fabric-broker-policy/src/report.rs:42-49`) and needs its own ruling.
People who installed Isabelle with the script may move the old `<support>/Isabelle2025-2` (about 3.5 GB) to the Trash.

### 5.7 Uninstall

1. Quit, then move `/Applications/Fabric Calendar.app` to the Trash. This removes the rule checker too.
2. Remove `~/Library/Application Support/ai.paracels.fabric.calendar` (the store cannot be read without its key).
   WebKit, cache and saved-state folders may exist too (V12).
3. In Keychain Access, delete the generic passwords of services `ai.paracels.fabric.calendar.store`, `.google` and
   `.bridge`, and their `.debug` and `.test` variants from test builds (README.md:236).
4. Revoke Fabric Calendar's access in the Google account; deleting the token does not end it (README.md:236).
5. Remove the `fabric-calendar` entry from each AI client's MCP configuration.

### 5.8 Integrity checks a person can do without the network

The manual gives these commands; their exact output wording is to verify (V6):

- `shasum -a 256 "Fabric Calendar-<version>.dmg"`, compared with the separately published value.
- `spctl -a -vv -t open --context context:primary-signature` on the DMG, and `xcrun stapler validate` on it.
- `spctl -a -vv "/Applications/Fabric Calendar.app"`, expecting a notarized Developer ID source.
- `codesign --verify --deep --strict "/Applications/Fabric Calendar.app"`.
- `"/Applications/Fabric Calendar.app/Contents/MacOS/fabric-broker" --self-check`, which proves a fixed sample
  request and prints a proof id (item I8).

Revocation checks of the certificate need the network; offline they cannot run (V6).

## 6. The work

"Now" means an implementer without the owner's credentials can do it with ad hoc signing. "Owner" means it needs
the Developer ID, Apple's notary service, the release OAuth client, a download, or a ruling.

| Item | Delivers | Touches | Depends on | Who | Checked by | Size |
|---|---|---|---|---|---|---|
| I1 | Trial: trimmed tree, ad hoc signed with hardened runtime, read-only, server and session start, network denied per process with `sandbox-exec` (V11) as in section 7 (the Mac's own network is switched off only in the owner's acceptance run, I14). Tests Poly/ML under the hardened runtime and no writes into the tree, not notarization; how far it stands for Developer ID is V16, and library validation is V15 | Scratch copies only; notes in a scratch note that I3 takes over | D9 (permission to run Isabelle from a copy) | Now | Session opens, no "Missing component" line, an ad hoc SHA-256 list of every file equal before and after the run | Medium |
| I1b | Early notarization trial: the owner signs the I1 trial tree with his Developer ID and submits it to Apple's notary service | Scratch copy only; the notary log goes into I3 | I1; D5 (credentials) | Owner | Notary log accepted, or the list of refused files | Small |
| I2 | Prebuilt-heap trial at the `/Applications` path; behaviour after a move. That path is also where a real install sits, so the trial refuses to run if `/Applications/Fabric Calendar.app` already exists, needs a write to `/Applications` (admin group), removes its own copy afterwards, and on a shared Mac runs only with the owner's consent | Draft `scripts/prebuild-heap.sh` | I1 | Now | No heap written in the user home on start | Small |
| I3 | Design document (Proposed) and the layout amendment text for the owner | New design document under `docs/plans` | I1, I1b, I2 | Now, owner approves | Owner's answer to D1 | Small |
| I4 | Broker layout: Isabelle in the bundle, manifest pin, new messages | `gate.rs:82-138`, `config.rs:20-23,149-176,517-560`, `prover/mod.rs`, tests | I3 approved | Now | Unit tests; `gate_live.rs` with a read-only tree | Medium |
| I5 | Host: release passes the client file; refuse `/Volumes` and translocation | `host.rs:134,170-178,236`, `main.rs:55-73`, `ui/src/text.ts` | I3; D7 for the file | Now (code), owner (file) | Host tests with `release: true` | Small |
| I6 | Runtime staging script with keep list and manifest | New `scripts/stage-isabelle-runtime.sh`, keep list | I1, I1b; for development the pinned local archive (`install-isabelle.sh:51-53`); the RD-8 copy blocks only the release build | Now | Manifest reproducible from the pinned archive | Medium |
| I7 | Release configuration, icon, notices, fixed identifiers | `scripts/build-desktop.sh:45-141`, `tauri.conf.json`, `icons/` | I4, I6; D5 for the identifiers | Now | Release bundle checks; release refusals exit 78 | Medium |
| I8 | Offline self-check `fabric-broker --self-check` | `apps/fabric-broker/src` | I4 | Now | Prints a proof id with the network denied per process with `sandbox-exec` (V11), as in I1; no store, no Keychain | Medium |
| I9 | Verification modes `--release` and `--release-offline` | `scripts/verify-desktop.sh` | I7, I8 | Now | Runs on an ad hoc release bundle | Medium |
| I10 | Signing script, inside out, with entitlements | New `scripts/sign-release.sh` | I1, I7 | Now to write (ad hoc); owner to run | `codesign --verify --deep --strict` | Medium |
| I11 | Notarize, staple, DMG script | New `scripts/notarize-release.sh` | I10 | Owner runs | `stapler validate`, `spctl` | Small |
| I12 | Licence notices and review | `Notices/` via the release overlay | D3 | Owner and counsel | Review signed off | Small |
| I13 | Installation and setup manual | New manual under `docs/`, exported into the DMG | First version now; final after I11 | Now | Read through on the G5 Mac | Medium |
| I14 | G5 rehearsal offline on a clean Mac and a macOS 15.0 machine | Evidence note under `docs/plans` | I11, G4 | Owner, reviewer accepts | Section 7 steps all pass | Small |

Items I1, I2, I3 (written now, approved by the owner), I4, the code of I5, I6 to I10 and the first version of I13
can be done now with ad hoc signatures. Items I1b, I11, I12, I14, the owner's approval of I3, the real run of I10,
the client file in I5 and the final version of I13 wait for the owner. I1b comes before I4 and I6.

A first version of I13, for today's debug build from source, is proposed separately from this plan, as
`docs/calendar-desktop-installation-and-setup.md`. It describes no installer and no kit, since neither exists.

Work items of the first stage, the offline kit of section 4a (all ad hoc, debug only, no release configuration):

| Item | Delivers | Touches | Depends on | Who | Checked by | Size |
|---|---|---|---|---|---|---|
| K1 | Pack script: copies a built debug bundle, the pinned archive (it checks the pin; downloads nothing) and the kit's scripts and README into a new folder; writes `SHA256SUMS` and the commit; refuses a missing bundle or archive and builds nothing | New `scripts/pack-offline-kit.sh` | K2, K3; a bundle that `build-desktop.sh` made at the named commit (built only on the owner's word); D11 | Now (write); runs once a bundle exists | Run into a scratch folder; `shasum -c` passes; the script holds no `curl`, `wget` or `https://` | Small |
| K2 | Start script for the practice run of 4a.3: checks `D` as the host does, refuses a `D` whose agent socket path would exceed 103 bytes (`listener.rs:65`), installs Isabelle with `--archive` if it is missing, refuses while a run with `D` goes on (a process holds `D/instance.lock`, `host.rs:781`, seen with `lsof`) and otherwise moves an earlier `D/broker` aside, then ends in `exec` of the host by the app's physical path (`pwd -P`, `verify-desktop.sh:530-532`) with the environment of `verify-desktop.sh:628-633`; it passes `FABRIC_DESKTOP_TRACE` through and turns the synthetic agent on when asked, so that K4 can use it | New `scripts/kit/start-fabric-calendar.sh` | D11, D13 | Now | K4 starts the kit through it, with the trace and the synthetic agent on, and the started pid is the host's; refusals for a relative `D`, a `..`, a `D` inside the application's folder, a `D` too long for the socket, and a `D` whose run goes on | Small |
| K3 | The kit's README: steps of 4a.3, what works (4a.4), its Keychain names, removal of `D` and of `.debug` items, the private-copy note of 4a.5 | New `scripts/kit/README.md` | K2; D12, D13 | Now | Read through in K5 | Small |
| K4 | Automated check of a kit folder: `--installed-proofs` takes the bundle, archive and install script from the kit, starts through K2, and also checks `SHA256SUMS` and that no kit file carries a quarantine attribute | `scripts/verify-desktop.sh` (`:517-706`) | K1, K2 | Now (write); runs once a bundle exists | Passes on a packed kit on the build Mac; fails on a kit with one file changed | Medium |
| K5 | Trial on a second Apple Silicon Mac, network off, a new account: 4a.3 by hand, Gatekeeper's answer, quarantine, time to "running", one practice request | Evidence note under `docs/plans` | K4; D11, D12 | Owner | The practice request is carried out; `codesign --verify` passes after the run | Small |

Amended 2026-12-13: K1 to K4 are written. Section 4a.7 says where they differ from the rows above.

K1 to K4 can be written now by an implementer, with no Keychain, no download, no Developer ID and no notary service;
running K1 and K4 waits for a debug bundle built on the owner's word, and K5 is the owner's.

## 7. How "offline" is proven

Acceptance run (by hand, on a clean Apple Silicon Mac and then on a macOS 15.0 machine; plan:526 and
`docs/roadmap.md:293`):

1. Switch Wi-Fi off and unplug Ethernet. Use an account that never ran Fabric Calendar.
2. Copy the DMG from a USB stick. Run the checks of 5.8 on it.
3. Open the DMG, drag to Applications, eject, open the app. Record the time to the first window.
4. If a Keychain prompt for the store's key appears, allow it, and record whether one appeared (V25). Record the
   time until the rule checker is running, and whether a heap appeared in `isabelle-user-home`.
5. Run `lsof -nP -i` for the host, broker, Java and Poly/ML processes: only `127.0.0.1` lines may appear.
6. Run the self-check. Copy an agent's text and check it names the `/Applications` bridge.
7. Run `codesign --verify --deep --strict` on the app again: Isabelle wrote nothing into the bundle.
8. Only now switch the network on and link a Google account.
9. Repeat with an upgrade over an encrypted fixture store (plan:527), then the uninstall steps of 5.7.

Automated checks for `scripts/verify-desktop.sh`, which need no Keychain (the test key works in a debug broker; the
release checks below use the self-check, which opens no store):

- Release refusals: the test key, `keychain-debug` and the synthetic agent exit 78 (`EXIT_CONFIG`, `config.rs:47`;
  `:699-740`).
- The broker's endpoint table (`endpoints.rs:143-154`) holds only Google's five endpoints. The strings of the three
  release executables are not checked for URLs as a whole, because Rust release programs may carry crate URLs; a
  check on them looks only for the loopback fake Google (next line).
- The release broker contains no loopback fake Google (`endpoints.rs`, `#[cfg(debug_assertions)]`).
- The runtime's manifest equals the compiled pin; the bundle's rule files equal the repository's
  (as `build-desktop.sh:128-141` checks today).
- On a scratch copy at `/Applications`: the self-check under `sandbox-exec` with outbound network denied except
  loopback (V11), a byte manifest of the whole bundle unchanged afterwards, and no heap built in a scratch user home.
  The check refuses to run if `/Applications/Fabric Calendar.app` already exists, needs a write to `/Applications`
  (admin group), and removes its own copy afterwards. On a shared Mac it runs only with the owner's consent.
- Fabric's own packed scripts and build output contain no `curl`, `wget` or `https://`. The Isabelle tree is not
  checked for `https://`: its `etc/settings:74` sets `ISABELLE_COMPONENT_REPOSITORY` to Isabelle's component site
  (read on this Mac), and its sources hold many other URLs. For it, the check is that no kept script runs `curl` or
  `wget`, and that the component repository is never contacted while the server runs under `sandbox-exec` (V9, V11).

## 8. Decisions for the owner

| # | Decision | Recommended default | Blocks |
|---|---|---|---|
| D1 | Q09's open half: bundle Isabelle inside the app, and amend the installed layout (prover-wiring-design.md 10.1, README.md:197-217) | Bundle, in the app; decide after the results of I1 and I1b | I3, I4 and everything after |
| D2 | If Poly/ML cannot run under the hardened runtime, or the notary refuses the tree: accept way C (unpack at first start) as a form of the "explicitly accepted onboarding alternative" of plan:415, which names "A manual external-runtime installation"; way C's unpack is automatic, so it is not that alternative itself | Decide after the results of I1 and I1b | Fallback path only |
| D3 | Licences (RD-8, RD-17): may a trimmed, re-signed Isabelle be redistributed, with the GPL v3 source offer | Yes after counsel; else ship the untrimmed tree | I12, any distribution |
| D4 | Keep Azul's signature on the JDK, or re-sign with Fabric's team | Keep Azul's if the notary accepts it (I1b) and library validation allows Azul's `java` to load Fabric-signed dylibs (V15, tried in I1 within the limits of V16) | I10 |
| D5 | Developer ID certificates and notary credentials; fix the identifiers `.broker` and `.bridge` for good | Owner holds both; identifiers as in README.md:226-227 | I1b (credentials), I7 (identifiers), I10, I11 |
| D6 | Whether a release also uses a script-installed `<support>/Isabelle2025-2` | No; debug only | I4 |
| D7 | The release OAuth client, OD14 (AI-agent switch) and Q08 (branding, privacy, verification) | OD14 Off, as for the development client | Google in a release (I5) |
| D8 | Stay on Isabelle2025-2 (a newer version changes every proof id) | Stay | I6 |
| D9 | Run CD-W11 work before gate G4 (plan:438, plan:616); allow trials with a copy of Isabelle | Allow I1 to I9 now | I1 onwards |
| D10 | Who publishes the DMG and its SHA-256, and where | The owner only (plan:549) | Release |
| D11 | Make the offline kit of section 4a at all | Yes, as the fast path to an installation on a Mac with no network, while I1 and I1b test the real way | K1 to K5 |
| D12 | Who may receive the kit, which carries the private Isabelle archive (RD-8, plan:606) | Only the owner's own Macs until the licence review (D3) | K3, K5, any copy of a kit |
| D13 | Whether the kit offers a start from Finder, which uses the product's folder and Keychain item under an ad hoc identity (README.md:209, `host.rs:314`) | No; the kit starts from Terminal with a scratch folder only | K2, K3 |

## 9. Risks

| Risk | What would show it early |
|---|---|
| Poly/ML does not run under the hardened runtime | I1: the session fails to start with the ad hoc runtime signature |
| Isabelle writes into its own folder (Scala build at each `bin/isabelle` call) and breaks the seal | I1: the ad hoc SHA-256 list differs after a server start |
| Trimming breaks the server in ways the two-file check does not see | I1: "Missing Isabelle component" or a failed session; I8 self-check |
| The notary rejects Mach-O under Resources, third-party signatures or code in jars | I1b: the owner's early notarization of the trial tree; later the dry run of I10 and the first release submission |
| Quarantined scripts or helpers are blocked when the broker starts them | I14 step 4 on a clean Mac |
| The prebuilt heap is never accepted | I2: a heap appears in the user home |
| Gatekeeper's first check of a 0.65 GB app takes long | I14 step 3 timing |
| A user name longer than about 18 bytes makes the agent socket path exceed 103 bytes (`listener.rs:65`) | A test account with a long name in I14 |
| Keychain prompts at every upgrade if identifiers change | Two signed builds in a row on the G5 Mac |
| No Google in a release until the client exists | I5 cannot be finished; README.md:5 still true |
| Licence review asks for more of the distribution | D3 answer |
| Kit: Gatekeeper refuses the ad hoc app on the second Mac, or the kit arrives quarantined (V20, V21, V26) | K5: `xattr -l` on the copied kit; the first open |
| Kit: upstream Isabelle, unsigned (plan:415), does not run from the broker's cleared environment on a fresh Mac (V23) | K5: the strip never reaches "running"; the broker's line in Terminal |
| Kit: a copy through a FAT32 or exFAT stick breaks the bundle's signature (V24) | K5: `codesign --verify --deep --strict` after the copy |
| Kit: the heap build takes far longer than "about half a minute" (README.md:207) on the second Mac | K5 timing; K4 allows 900 s (`verify-desktop.sh:512`) |
| Kit: a kit reaches someone the owner did not choose, with the private archive | D12; K1 writes only to a local folder the packer names |
| Kit: the bundle is older than the commit the kit names (the one measured was built at 0f3d779) | K1 records the commit; K4 compares the rule files with the checkout (`verify-desktop.sh:282`) |
| Kit: a long `D` makes the agent socket path exceed 103 bytes (`listener.rs:65`) | K2 refuses such a `D` before it starts anything |
| Kit: the Google start with the installed layout fails, never run so far (`calendar-desktop-google-runbook.md:388-401`) | One run by the owner on the build Mac with the network on, before K3 describes it |

## 10. To verify before building

- V1. Poly/ML 5.9.2 arm64_32 runs under the hardened runtime, and which entitlements it needs.
- V2. The notary service accepts Mach-O files under `Contents/Resources` (or needs `Contents/Library`), nested
  third-party Developer ID signatures (Azul), and scans jars for native code.
- V3. Isabelle never writes into `ISABELLE_HOME` at run time when its Scala modules are unchanged.
- V4. Isabelle accepts a trimmed tree once `etc/components` and `ROOTS` are edited, and runs the server and the HOL
  session from it.
- V5. `isabelle build -o system_heaps` writes the session heap into the runtime's `heaps/`, and a later
  `session_start` with the gate's options uses it without a rebuild.
- V6. A stapled ticket lets Gatekeeper open the DMG and the app with no network; revocation checks soft-fail offline;
  `spctl` and `stapler` print the expected words.
- V7. Files dragged out of a quarantined DMG keep quarantine, and the broker can still start the quarantined,
  notarized Isabelle programs and scripts without a prompt on macOS 15 and later.
- V8. With a Developer ID identity, login Keychain items keep their access across upgrades without prompts.
- V9. `isabelle server` and `session_start` make no network access and bind loopback only.
- V10. The macOS 15.0 minimum holds for the bundled JDK 21 and Poly/ML.
- V11. `sandbox-exec` with a deny-network profile still works on the build Mac for the automated check.
- V12. Where WebKit, caches and saved state of the app live, for the uninstall list.
- V13. Tauri 2.12 builds a release `app` without signing when the Apple variables are removed, and downloads nothing
  for the `app` or `dmg` targets.
- V14. Compressed size of the trimmed tree in a DMG, and the free space needed to copy it.
- V15. Under the hardened runtime, library validation allows Azul's Developer ID signed `java` to load the sqlite and
  zstd dylibs signed by Fabric's team (or Azul's entitlements disable library validation), and allows `poly` to load
  `libgmp` signed by the same team. Used by 5.4 and D4; tried in I1.
- V16. How far an ad hoc, hardened-runtime signature (I1) predicts the behaviour of a Developer ID signature, given
  that an ad hoc signature carries no team. Used by I1 and D4.
- V17. Isabelle loads the native libraries of sqlite-jdbc and zstd-jni from their component folders, not from inside
  the jars, so that the Mac libraries inside the jars can be removed (5.4 item 3).
- V18. The build records of the shipped HOL and Pure heaps refer to the sources under `src/HOL` and `src/Pure`, and
  Isabelle checks them at `session_start`, so these sources must stay (5.3). Tried with V4 in I1.
- V19. When the shipped heap is out of date (for example after a move), Isabelle builds a new one in the user home
  and does not fail on the read-only shipped heap (5.3). Tried with V5 in I2.

Assumptions of the offline kit (section 4a), tried in K5:

- V20. A copy from a USB stick with Finder or `cp` carries no `com.apple.quarantine`; AirDrop, a browser, Mail and
  Messages set it, and files copied out of a quarantined disk image inherit it. (The archive on the build Mac carries
  only `com.apple.provenance`, read with `xattr -l`.)
- V21. An ad hoc signed app with the hardened-runtime flag and no quarantine opens on another Apple Silicon Mac with
  macOS 15 or later without a Gatekeeper prompt. With quarantine it is blocked; Control-click Open no longer bypasses
  that on macOS 15, so the person must choose Open Anyway in System Settings, Privacy & Security, as an administrator.
  A quarantined app opened where it lies runs translocated, from a path that changes between launches.
- V22. The tools that `install-isabelle.sh` calls (`sh`, `uname`, `dirname`, `awk`, `sed`, `wc`, `tr`, `mktemp`,
  `tar`, `mv`, `mkdir`, `rmdir`, `rm`, and `shasum` or `openssl`), and `codesign`, `xattr` and `lsof` used by the kit,
  are present on macOS 15 or later without Apple's command line tools; `shasum` is a Perl script and needs the
  system's Perl. `shasum -c` checks a sums file.
- V23. Upstream Isabelle unpacked by `tar` from an archive without quarantine runs on a Mac other than the build Mac,
  from the broker's cleared environment (`relay/src/config.rs:124`, `:211`); if the archive was quarantined, `tar`
  may pass the attribute to the unpacked programs, and Gatekeeper may then block Poly/ML or the JDK.
- V24. A copy of the bundle through a FAT32 or exFAT stick may add `._` files or change modes and break
  `codesign --verify --deep --strict`; an APFS or HFS+ stick, or an unsigned disk image made with `hdiutil`, keeps it.
- V25. Which Keychain dialogs a first start on a new Mac shows. macOS is assumed not to ask a program about an item
  that the same program makes, as the runbook says for the bridge (`calendar-desktop-google-runbook.md:426-429`);
  README.md:108 says it asks once at the first launch for the store's key. This matters for the Google start of
  4a.4 and for 5.5 and section 7; a practice run uses no Keychain.
- V26. An ad hoc signed executable run directly from Terminal is not translocated, since translocation comes from
  LaunchServices. If the copy is quarantined, Gatekeeper may still check it at the first run, and may check the
  broker, the bridge and the Isabelle programs it starts; what it then answers, and whether Open Anyway clears it, is
  not known. Without quarantine they run as on the build Mac.

## 11. What this plan does not cover

- Automatic updates (a separate approved mechanism, plan:419).
- Windows, Linux and Intel Macs (plan, C11: Apple Silicon only).
- The Mac App Store (deferred, plan:413).
- Google's app verification and branding (Q08) beyond naming it as a decision.
- Support export (also in CD-W11) and a login agent (none is needed, plan:419).
- A move to Isabelle2026 or any change of the rule theory.
- An offline build machine: vendoring crates and npm packages is optional and not planned here.
