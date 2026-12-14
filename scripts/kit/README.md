# Fabric Calendar offline kit

This folder carries Fabric Calendar to a Mac with no network, for a practice run there. Read it before you start.

## What the kit is and is not

The kit holds a debug build of Fabric Calendar, the Isabelle2025-2 archive that its rule checker needs, the script
that installs Isabelle from that archive, a start script, this README, BUILD-INFO.txt and SHA256SUMS.

The build is a debug build with an ad hoc signature. Apple vouches for nothing in it: it is not signed with a
Developer ID and not notarized. Starting it is your own decision. The kit is not an installer: nothing is put into
the Applications folder, and the application runs from this folder, started from Terminal.

The rule checker is Isabelle: it proves every request of an agent against Fabric's rules before anything is done.
On its first start it builds its heap, a prepared state of the rules that it keeps in the data folder, which takes
some minutes. The data folder is the run's own folder outside the kit: it holds Isabelle, the heap and the run's
store, the encrypted record of the requests. A practice run locks the store with the test key, a fixed key that
needs no Keychain.

## For whom

For your own Macs only. Do not pass the kit on to anyone else. It holds a private copy of the Isabelle archive, and
the licences of the programs inside that archive have not been reviewed yet.

## What you need

- A Mac with Apple Silicon (M1 or later) and macOS 15 or later.
- About 6 GB free on its internal disk: about 1.8 GB for the kit and about 4 GB for Isabelle and its heap.
- No network. The kit downloads nothing.

## The steps

1. Copy the WHOLE kit folder to the internal disk of the Mac, to the place where it stays, for example your home
   folder. Copy it from a disk or a stick with Finder or `cp -R`, not with AirDrop and not as a download: those can
   mark every file as quarantined. Do not run it from a USB stick, and do not move the application out of the kit
   folder: the start script starts only the application that lies beside it.

2. Check the copy there. Open Terminal, type `cd` and a space, drag the kit folder onto the Terminal window and press
   Return. Steps 2 and 3 are typed in that same window. Run these two commands:

   ```sh
   shasum -a 256 -c SHA256SUMS
   codesign --verify --deep --strict "Fabric Calendar.app"
   ```

   The first must end with every line "OK"; the second must print nothing. Then look for files whose names begin
   with `._`, which a copy through a stick formatted for Windows can leave:

   ```sh
   find . -name '._*'
   ```

   It must print nothing. Then check that no file is quarantined; this must print 0:

   ```sh
   xattr -r -l . | grep -c com.apple.quarantine
   ```

   If any of these checks fails, copy the kit again from its source.

3. Start the practice run with the start script and a data folder: a new or empty folder outside the kit, used
   only for these runs. It must be an absolute path of at most 81 bytes (a letter with an accent counts as two), for
   example `$HOME/FabricPractice`; it is made if it is missing, and its parent folder must exist. The script
   refuses a folder that holds anything else than a practice run puts there:

   ```sh
   sh start-fabric-calendar.sh "$HOME/FabricPractice" --synthetic-agent
   ```

   `--synthetic-agent` turns on the test build's practice agent, which makes requests by itself. Without it no
   request appears unless you add an agent's program yourself. `--trace` would write the application's trace into
   Terminal; you do not need it.

   If the script refuses, it prints one line that begins with `error:`, says what is wrong, and says that nothing
   was started or changed. Fix what it names and run the same command again. If it says that the copy is damaged or
   changed, copy the whole kit again and repeat step 2.

   Steps 4 and 5 describe what the same build shows when it is started from the project's own checkout. Nobody
   has started a kit with this script and the real application yet, so something may differ.

4. What you see. The first time, the script installs Isabelle into the data folder: it checks the archive and
   unpacks about 3.5 GB, which takes some minutes. The installer's last line says to quit Fabric Calendar and open it
   again; that does not apply here, because the script starts it next. Then the window of Fabric Calendar opens.
   Under the title, the build line ends in "practice", and a second line says that a request is carried out only on
   practice data. The strip at the top says "The rule checker is starting." The first start builds the rule
   checker's heap, which can take several minutes; later starts take seconds. When the strip entry goes away, the
   rule checker runs.

5. Approve the practice request. The practice agent asks to create an event; the request waits for your decision
   under "Review agent actions". Allow it for "Only this request". It goes on to "Done and confirmed": the event
   was made on a practice calendar that exists only in memory. Then the agent tries to delete an event that Fabric
   did not make, which the rule checker blocks without asking you ("Blocked by a rule"). Then it asks to move its
   own event and to delete it: allow each once, and each ends "Done and confirmed". That ends the agent's script.

6. Quit with Command+Q in the Fabric Calendar window. Do not press Ctrl-C in Terminal and do not close the Terminal
   window while the application runs: that leaves an Isabelle server running in the background. If that happened,
   the next start refuses and names the Isabelle processes that are left in this data folder, with the command that
   ends them.

## What works and what does not

- Practice only. Every request is proved by the real rule checker and carried out on a practice calendar in
  memory. No real calendar changes.
- No Google. The kit gives no way to connect a Google account.
- No start from Finder. Opened from Finder, the application would use its real folder and the Keychain instead of
  your data folder and the test key, so this kit never starts it that way. Always start it with the start script.
- Every start is a fresh practice run. The script moves the store of the earlier run to `earlier-runs/` in the data
  folder; it deletes nothing. Isabelle and its heap stay in the data folder and are used again.
- An agent's program can be added on the Agents screen of a run. It must be added again for each start, because
  each start has a new store.

A practice run makes no Keychain item: the start script always sets the test key.

## Gatekeeper

Nobody has run a kit on a second Mac yet. What macOS shows when this application is started from Terminal on a Mac
that did not build it is not known. If macOS refuses to start it, the kit cannot be used on that Mac as it is.

## Removing it

Quit the application, then delete the data folder and the kit folder. That removes the store, Isabelle and the
application.

Not checked: whether macOS itself keeps anything under the application's identifier
`ai.paracels.fabric.calendar`, for example in `~/Library/Caches` or `~/Library/WebKit`.

## BUILD-INFO.txt

BUILD-INFO.txt says what was observed when the kit was packed: the commit of the checkout that held the bundle, the
time of that commit, the time the application's host program was last modified (close to when it was built), that it
is a debug build, the code hashes of the application's three programs, the macOS version and date of packing, the
sizes, the Isabelle version and the archive's SHA-256, and the commit of the checkout that gave the kit's scripts
and this README (and whether they were modified there). Nothing in the application itself records the commit it was
built from, so this is observed, not stamped. BUILD-INFO.txt and SHA256SUMS are not signed: they show damage and
mix-ups, not a deliberate change.
