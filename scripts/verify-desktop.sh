#!/usr/bin/env sh
# Checks the desktop application (work packages CD-W02 and CD-W04).
#
#   sh scripts/verify-desktop.sh                the sources
#   sh scripts/verify-desktop.sh --packaged     the bundle that scripts/build-desktop.sh made
#   sh scripts/verify-desktop.sh --live-proofs  the broker with the real Isabelle (this Mac only)
#   sh scripts/verify-desktop.sh --installed-proofs
#                                               the bundle with an Isabelle that install-isabelle.sh
#                                               installed, and one request proved through it (this
#                                               Mac only, by hand)
#   sh scripts/verify-desktop.sh --kit-proofs <kit folder>
#                                               an offline kit that scripts/pack-offline-kit.sh
#                                               made, started through its start script (this Mac
#                                               only, by hand)
#
# scripts/verify.sh already checks the broker (apps/fabric-broker) and the host's relay
# (apps/fabric-desktop/relay) on every platform, because they are members of the Cargo workspace.
# This script checks what that one cannot: the webview's TypeScript, and the Tauri host, which is
# its own Cargo workspace, needs Node and builds only on macOS.
#
# Without a flag it checks that scripts/install-isabelle.sh and scripts/setup-demo.sh pin the same
# Isabelle archive (version, URL, size and SHA-256), installs the pinned npm development packages,
# typechecks the TypeScript, runs its tests, builds the webview files, and on macOS builds the
# debug broker and the debug MCP bridge (apps/fabric-mcp-bridge) and stages both for the host's
# build, runs the broker's two ignored tests with the real debug bridge
# (the_real_debug_bridge_enrolls_and_reaches_the_broker with no rule prover, and
# the_real_debug_bridge_is_told_practice_in_a_practice_run in a practice run with a stand-in
# Isabelle; the test key, --key-dir and a scratch home, so no Keychain), compiles and lints the
# release broker (it is not run), compiles the release bridge, runs the broker's, the authority
# core's and the bridge's library tests in release (never the ignored ones), and formats, lints
# and tests the Tauri host.
# The host's tests start the debug broker with the test key in temporary directories.
# Then, on macOS on Apple Silicon only (the kit's scripts run nowhere else), it checks the offline
# kit's scripts without a bundle and without a kit:
# sh -n over every scripts/*.sh and scripts/kit/*.sh; that scripts/pack-offline-kit.sh and
# scripts/kit/start-fabric-calendar.sh name no curl, wget, http:// or https://; the refusals of
# the pack script that need no bundle (--out missing, relative, existing or inside the checkout,
# and a bundle that does not exist); and the refusals of the start script that need no kit (no
# data folder, a relative one, one with '..', the application's own folder and a folder inside
# it, such a folder under another home, one over 81 bytes, one whose parent does not exist, one
# that holds other things than a practice run puts there, one that holds the temporary folder of
# an Isabelle installation, and a good folder outside a kit). Each must fail with its words and
# make or change nothing.
#
# With --packaged it copies the bundle to a directory whose path contains spaces, checks that the
# copy's Contents/Resources/isabelle holds the repository's two rule files and nothing else (no
# ROOTS), that the bridge fabric-mcp-bridge is in Contents/MacOS beside the broker, answers
# --version, and names the copy's own path in its configuration text, and, from there:
#   1. runs the broker's process tests and the relay round trip against the broker inside the
#      bundle; each test starts it with the test key in a temporary directory, and one of them
#      kills it and checks that its store survives, and three start practice runs with a stand-in
#      Isabelle, one of them (a_practice_run_without_the_synthetic_agent_says_so_everywhere)
#      without the synthetic agent; then runs the broker's two ignored tests with the real debug
#      bridge against the bundle's broker and the bundle's bridge
#      (the_real_debug_bridge_enrolls_and_reaches_the_broker with no rule prover, and
#      the_real_debug_bridge_is_told_practice_in_a_practice_run in a practice run with a stand-in
#      Isabelle; the test key, --key-dir and a scratch home, so no Keychain);
#   2. starts the application with a scratch data directory, the test key and the synthetic agent,
#      and reads the host's trace: the webview's hello, snapshot and subscribe are answered, a
#      request notice arrives, and the notice sequences rise by one (echo and progress);
#   3. starts the application a second time on the same directory: the second one reports a
#      conflict and starts no broker;
#   4. kills the broker: the host reports the disconnect and starts no new broker by itself;
#   5. kills the host: the broker does not outlive it.
# No step opens the real store or the Keychain: every launch here names the scratch directory and
# the test key. It opens the application's window on this Mac for a few seconds. It cannot press a
# key in the webview, so the approval in the webview, the restart button, Quit and VoiceOver are
# checked by a person (apps/fabric-desktop/README.md has the steps). The application must not be
# running. Its launches unset FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME and
# FABRIC_BROKER_RULES_DIR, so values exported in the terminal never turn them into practice runs.
# Without them the host looks for Isabelle in the scratch directory, finds none there, and each run
# stays a synthetic run without the rule checker.
#
# With --live-proofs it runs the tests that need the real Isabelle, which CI never runs: the
# broker's live tests (apps/fabric-broker/tests/live.rs) and the rule theory's corpus
# (crates/fabric-broker-policy/tests/corpus.rs). Isabelle must be installed beforehand by hand
# with sh scripts/setup-demo.sh; this script never installs it. The live tests take Isabelle's
# place from FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME and
# FABRIC_BROKER_RULES_DIR, all three or none; with none, the repository's development layout
# (.tooling/isabelle and isabelle). The test that starts Isabelle from the relay's environment
# (its variables and a fixed PATH) runs first, by name. Before the other live tests it builds the
# debug MCP bridge beside the debug broker and names it in FABRIC_BRIDGE_UNDER_TEST: one live test
# runs a real agent in a practice run through that bridge, which it starts from the broker's own
# configuration text, with --key-dir and a scratch home. Every store uses the test key in a
# temporary directory; nothing reaches the Keychain. The first run can build Isabelle's session
# heap for several minutes.
#
# With --installed-proofs, run by a person on this Mac and never in CI, it checks the installed
# layout end to end. It needs the bundle that scripts/build-desktop.sh made, the pinned archive in
# .tooling/isabelle/download (sh scripts/setup-demo.sh puts it there; this script never downloads)
# and about 4 GB free. In a new scratch directory (mode 0700) it:
#   1. installs Isabelle with sh scripts/install-isabelle.sh --support-dir <scratch> --archive
#      <the archive>;
#   2. runs the installer again and expects "already installed";
#   3. runs it with a wrong small file as --archive into a second scratch folder and expects the
#      refusal, with nothing left behind;
#   4. copies the bundle to a path with spaces, verifies its signature and its two rule files;
#   5. starts the application with FABRIC_DESKTOP_DATA_DIR=<scratch>, the test key and the
#      synthetic agent, the three variables above unset, and waits for the first request notice:
#      the practice agent proposes only while the rule checker is ready, so the notice shows that
#      the rule checker became ready in the installed layout (step 7 proves a request through it).
#      The first start builds the session heap and can take several minutes;
#   6. kills the application it started (the broker then stops Isabelle), waits until no process
#      of this run is left, and checks that a Fabric_Broker heap is in
#      <scratch>/isabelle-user-home;
#   7. runs the broker's live test a_request_is_proved_through_the_installed_layout against the
#      scratch installation and the copy's Contents/Resources (FABRIC_LIVE_INSTALLED_RESOURCES_DIR
#      and FABRIC_LIVE_INSTALLED_SUPPORT_DIR), the three variables above unset: one request is
#      proved by the installed Isabelle and applied; then no process of this run may be left, the
#      bundle's signature must verify again and nothing may have been written below its
#      Contents/Resources.
# It removes its scratch directory on every exit. It never uses the Keychain and never touches the
# real ~/Library/Application Support/ai.paracels.fabric.calendar. A Fabric Calendar that is
# already running is left alone: this run has its own directory, store and Isabelle server.
#
# With --kit-proofs <kit folder>, run by a person on this Mac and never in CI, it checks an offline
# kit that scripts/pack-offline-kit.sh made. First, without starting anything:
#   a. the kit's files are exactly those SHA256SUMS lists, and SHA256SUMS itself; it holds no
#      symbolic link and no empty folder;
#   b. shasum -a 256 -c SHA256SUMS passes;
#   c. no file carries com.apple.quarantine, and no ._ file is there;
#   d. its install-isabelle.sh, start-fabric-calendar.sh and README.md equal this checkout's;
#   e. the commit in its BUILD-INFO.txt is this checkout's HEAD: the last step proves a request
#      with this checkout's code, which would vouch wrongly for a kit of another commit; and the
#      code hashes in BUILD-INFO.txt are those of the kit's three programs;
#   f. its application's signature verifies, its host and broker are debug builds (they name
#      object files under target/debug/deps/), and it holds this checkout's two rule files;
#   g. the start script refuses a data folder too long for the agent socket and makes nothing.
# SHA256SUMS and BUILD-INFO.txt are written by the pack script and are not signed, so these
# checks find damage and mix-ups, not a deliberate change; the commit is observed, not proved.
# Then it starts the kit's application through the kit's start script, with the synthetic agent
# and the trace, and a data folder with spaces in a new scratch directory under /private/tmp (short,
# so that the agent socket fits): the start script installs Isabelle there from the kit's archive.
# It waits for the first request notice as --installed-proofs step 5 does, stops the application
# as step 6 does, checks the heap, runs step 7's live test with the kit application's
# Contents/Resources and the data folder, checks that no process of the run is left and that the
# kit's files and sums are unchanged and no entry of the kit (folders included) changed its time
# or size, then starts the application a second time on the same data folder: the earlier store
# must be in earlier-runs/, and the run connects and shows a request notice again. It needs about
# 4 GB free, never uses the Keychain or the application's real folder, signals only the process
# it started and processes whose command line holds its scratch directory, waits for the kit's
# broker to end before it removes that directory, and removes it on every exit.
set -eu

die() {
    echo "error: $*" >&2
    exit 1
}

USAGE="usage: sh scripts/verify-desktop.sh [--packaged | --live-proofs | --installed-proofs | --kit-proofs <kit folder>]"
mode=sources
kit_folder=
while [ "$#" -gt 0 ]; do
    [ "$mode" = sources ] || die "$USAGE"
    case "$1" in
        --packaged) mode=packaged ;;
        --live-proofs) mode=live ;;
        --installed-proofs) mode=installed ;;
        --kit-proofs)
            [ "$#" -ge 2 ] && [ -n "$2" ] || die "$USAGE"
            mode=kit
            kit_folder=$2
            shift
            ;;
        *) die "$USAGE" ;;
    esac
    shift
done

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
RUN="$ROOT/scripts/run.sh"

# The broker's store is SQLCipher with Apple's CommonCrypto; an OpenSSL left in the environment
# must not reach its build.
unset OPENSSL_DIR OPENSSL_LIB_DIR OPENSSL_INCLUDE_DIR
DESKTOP="$ROOT/apps/fabric-desktop"
HOST_MANIFEST="$DESKTOP/src-tauri/Cargo.toml"
TARGET_TRIPLE=aarch64-apple-darwin

# The live and the installed proofs need no Node.
if [ "$mode" = sources ] || [ "$mode" = packaged ]; then
    command -v node >/dev/null 2>&1 || die "node was not found; install Node 22.18 or later."
    node -e '
const [major, minor] = process.versions.node.split(".").map(Number);
if (major < 22 || (major === 22 && minor < 18)) {
    console.error("error: Node " + process.versions.node + " cannot run TypeScript files directly; install Node 22.18 or later.");
    process.exit(1);
}'
fi

# The lines of a script that pin the Isabelle archive.
archive_pin() {
    grep -E '^(ISABELLE_VERSION|ARCHIVE_BYTES|ARCHIVE_SHA256|ARCHIVE_URL)=' "$1" || true
}

# The broker's two ignored tests that run a real debug bridge against the broker: one with no
# rule prover, and one in a practice run with a stand-in Isabelle that cannot start. The first
# argument is the bridge; the second, when given, is the broker under test, and otherwise the
# tests start the broker Cargo builds, whatever the caller's environment names. Output to a file
# and no pipe: `set -e` does not see a failure inside a pipe. In the packaged mode the file is in
# WORK, which the mode's trap removes; the sources mode has no other trap, so it sets one for
# this file and clears it after. The count must be exactly two, so a name that matches no test
# cannot pass.
REAL_BRIDGE_TEST=the_real_debug_bridge_enrolls_and_reaches_the_broker
REAL_BRIDGE_PRACTICE_TEST=the_real_debug_bridge_is_told_practice_in_a_practice_run

real_bridge_test() {
    if [ "$mode" = packaged ]; then
        log="$WORK/real-bridge.log"
    else
        log=$(mktemp)
        trap 'rm -f "$log"' EXIT
        trap 'exit 130' INT
        trap 'exit 143' TERM
    fi
    status=0
    (
        if [ "$#" -ge 2 ]; then
            FABRIC_BROKER_UNDER_TEST=$2
            export FABRIC_BROKER_UNDER_TEST
        else
            unset FABRIC_BROKER_UNDER_TEST
        fi
        FABRIC_BRIDGE_UNDER_TEST=$1 sh "$RUN" cargo test --locked -p fabric-broker --test agent_socket -- \
            --ignored --exact "$REAL_BRIDGE_TEST" "$REAL_BRIDGE_PRACTICE_TEST"
    ) >"$log" 2>&1 || status=$?
    cat "$log"
    passed=0
    grep -q 'test result: ok. 2 passed' "$log" || passed=$?
    rm -f "$log"
    [ "$mode" = packaged ] || trap - EXIT INT TERM
    [ "$status" -eq 0 ] || die "the tests $REAL_BRIDGE_TEST and $REAL_BRIDGE_PRACTICE_TEST failed with the bridge $1."
    [ "$passed" -eq 0 ] || die "the tests $REAL_BRIDGE_TEST and $REAL_BRIDGE_PRACTICE_TEST did not run exactly once each."
}

sources() {
    command -v npm >/dev/null 2>&1 || die "npm was not found; it comes with Node."

    echo "[1/6] The pinned Isabelle archive"
    installer_pin=$(archive_pin "$ROOT/scripts/install-isabelle.sh")
    demo_pin=$(archive_pin "$ROOT/scripts/setup-demo.sh")
    names=$(printf '%s\n' "$installer_pin" | cut -d= -f1 | LC_ALL=C sort -u | tr '\n' ' ')
    [ "$names" = "ARCHIVE_BYTES ARCHIVE_SHA256 ARCHIVE_URL ISABELLE_VERSION " ] \
        && [ "$(printf '%s\n' "$installer_pin" | wc -l | tr -d ' ')" = 4 ] \
        || die "scripts/install-isabelle.sh must set ISABELLE_VERSION, ARCHIVE_BYTES, ARCHIVE_SHA256 and ARCHIVE_URL once each; it sets: $names"
    [ "$installer_pin" = "$demo_pin" ] \
        || die "scripts/install-isabelle.sh and scripts/setup-demo.sh pin different Isabelle archives (version, URL, size or SHA-256)."
    echo "ok: both scripts pin the same archive"

    echo "[2/6] The npm development packages"
    (cd "$DESKTOP" && npm ci --no-audit --no-fund)

    echo "[3/6] The TypeScript typecheck"
    (cd "$DESKTOP" && npm run --silent typecheck)

    echo "[4/6] The TypeScript tests"
    (cd "$DESKTOP" && npm test --silent)

    echo "[5/6] The webview files"
    (cd "$DESKTOP" && npm run --silent build)

    echo "[6/6] The Tauri host"
    if [ "$(uname -s)" != "Darwin" ]; then
        echo "skipped: the Tauri host builds only on macOS."
        return
    fi
    # The host's build step looks for every executable it will bundle, so the broker and the
    # bridge are built first. The bridge is built by its package name: the broker's dependency on
    # it builds only its library.
    sh "$RUN" cargo build --locked -p fabric-broker -p fabric-mcp-bridge
    mkdir -p "$DESKTOP/src-tauri/binaries"
    for executable in fabric-broker fabric-mcp-bridge; do
        cp "$ROOT/target/debug/$executable" "$DESKTOP/src-tauri/binaries/$executable-$TARGET_TRIPLE"
    done
    # The real debug bridge against the debug broker, through the agent channel's socket. The
    # tests start the broker with the test key, once with no rule prover and once in a practice
    # run with a stand-in Isabelle, and the bridge with --socket, --key-dir and a scratch home,
    # so nothing reaches the Keychain.
    real_bridge_test "$ROOT/target/debug/fabric-mcp-bridge"
    # The release broker, which drops the test key and the synthetic agent, must compile too, and
    # its configuration must refuse them. The library tests parse variables, build plans and run
    # the prover worker's unit tests against test doubles: they open no store, start no Isabelle
    # and never reach the Keychain. The core's library tests run in release too, so the release
    # half of its table of a ready rule checker runs (the synthetic classifier counts as ready
    # only in a debug build); they open stores in temporary directories with the public test key
    # and never reach the Keychain.
    sh "$RUN" cargo check --release --locked -p fabric-broker
    sh "$RUN" cargo clippy --release --locked -p fabric-broker --all-targets -- -D warnings
    sh "$RUN" cargo test --release --locked -p fabric-broker --lib
    sh "$RUN" cargo test --release --locked -p fabric-broker-core --lib
    # The relay's library tests in release: its release allowlist has no loopback port.
    sh "$RUN" cargo test --release --locked -p fabric-desktop-relay --lib
    # The release bridge must compile, and its library tests run in release: this shows that they
    # compile and pass in the release profile. They open no Keychain: the only test that does,
    # k06, is ignored, and the ignored tests are never run here.
    sh "$RUN" cargo check --release --locked -p fabric-mcp-bridge
    sh "$RUN" cargo test --release --locked -p fabric-mcp-bridge --lib
    sh "$RUN" cargo fmt --manifest-path "$HOST_MANIFEST" -- --check
    sh "$RUN" cargo clippy --manifest-path "$HOST_MANIFEST" --all-targets --locked -- -D warnings
    sh "$RUN" cargo test --manifest-path "$HOST_MANIFEST" --all-targets --locked
}

# Waits until a line matching the pattern is in the file, for at most the given number of seconds.
wait_for() {
    file=$1
    pattern=$2
    seconds=$3
    tries=$((seconds * 5))
    while [ "$tries" -gt 0 ]; do
        if grep -Eq -- "$pattern" "$file" 2>/dev/null; then
            return 0
        fi
        sleep 0.2
        tries=$((tries - 1))
    done
    echo "error: no line matching '$pattern' within $seconds s in the trace:" >&2
    sed 's/^/    /' "$file" >&2 || true
    return 1
}

# The process ids of every running copy of the given executable. `comm` is the executable's
# path without its arguments, so the awk process, whose arguments hold the path, is not counted.
running() {
    ps -axo pid=,comm= | awk -v path="$1" 'index($0, path) { print $1 }'
}

# Checks that the bundle's Contents/Resources/isabelle holds exactly the repository's two rule
# files of the Fabric_Broker session and no ROOTS (scripts/build-desktop.sh checks the same).
rule_files() {
    rules="$1/Contents/Resources/isabelle"
    for name in ROOT Fabric_Broker.thy; do
        [ -f "$rules/Fabric_Broker/$name" ] || die "the bundle has no rule file Contents/Resources/isabelle/Fabric_Broker/$name."
        cmp -s "$ROOT/isabelle/Fabric_Broker/$name" "$rules/Fabric_Broker/$name" \
            || die "the bundle's Contents/Resources/isabelle/Fabric_Broker/$name differs from the repository's isabelle/Fabric_Broker/$name."
    done
    for roots in "$rules/ROOTS" "$rules/Fabric_Broker/ROOTS"; do
        [ ! -e "$roots" ] || die "the bundle has a ROOTS file beside the rule files: $roots"
    done
    listing=$(CDPATH= cd -- "$rules" && find . -mindepth 1 | LC_ALL=C sort | tr '\n' ' ')
    [ "$listing" = "./Fabric_Broker ./Fabric_Broker/Fabric_Broker.thy ./Fabric_Broker/ROOT " ] \
        || die "the bundle's Contents/Resources/isabelle must hold only Fabric_Broker/ROOT and Fabric_Broker/Fabric_Broker.thy; it holds: $listing"
    echo "ok: the bundle holds the repository's two rule files and no ROOTS"
}

packaged() {
    [ "$(uname -s)" = "Darwin" ] || die "the bundle exists only on macOS."
    APP="$ROOT/target/debug/bundle/macos/Fabric Calendar.app"
    [ -d "$APP" ] || die "there is no bundle; run sh scripts/build-desktop.sh --configuration debug first."

    WORK=$(mktemp -d)
    # The copy runs from the folder's physical path: Tauri does not resolve the resources folder
    # of an executable whose path goes through a symbolic link (on macOS /var is one).
    WORK=$(cd "$WORK" && pwd -P)
    host_pid=
    second_pid=
    cleanup() {
        for pid in $host_pid $second_pid; do
            kill -KILL "$pid" 2>/dev/null || true
        done
        rm -rf "$WORK"
    }
    trap cleanup EXIT INT TERM

    SPACED="$WORK/a path with spaces"
    mkdir -p "$SPACED"
    cp -R "$APP" "$SPACED/"
    COPY="$SPACED/Fabric Calendar.app"
    HOST="$COPY/Contents/MacOS/fabric-desktop"
    BROKER="$COPY/Contents/MacOS/fabric-broker"
    BRIDGE="$COPY/Contents/MacOS/fabric-mcp-bridge"
    codesign --verify --deep --strict "$COPY" || die "the copied bundle's signature does not verify."
    echo "The bundle under test: $COPY"
    rule_files "$COPY"

    # The bridge beside the broker: the broker names this file in the configuration text. Neither
    # --version nor config reads a key. The bundle is debug, so config with no flag gives the
    # debug text, which names the bridge's own path with links resolved; WORK is a physical path,
    # so that path is the copy's.
    [ -f "$BRIDGE" ] && [ -x "$BRIDGE" ] || die "the bundle has no executable fabric-mcp-bridge beside fabric-broker."
    bridge_version=$("$BRIDGE" --version </dev/null) || die "the bundle's fabric-mcp-bridge did not answer --version."
    case "$bridge_version" in
        "fabric-mcp-bridge "[0-9]*.[0-9]*.[0-9]*) ;;
        *) die "the bundle's fabric-mcp-bridge answered --version with: $bridge_version" ;;
    esac
    bridge_config=$("$BRIDGE" config --client claude-desktop --enrollment agent-1 </dev/null) \
        || die "the bundle's fabric-mcp-bridge did not print its configuration text, for example because it is a release bridge outside /Applications."
    # A debug bundle holds a debug bridge: only a debug bridge begins its configuration text with
    # this line, TEST_LINE in apps/fabric-mcp-bridge/src/config_text.rs.
    bridge_test_line="Test configuration from a debug build of fabric-mcp-bridge; it is not for an installed Fabric Calendar."
    newline='
'
    bridge_first_line=${bridge_config%%"$newline"*}
    [ "$bridge_first_line" = "$bridge_test_line" ] \
        || die "the bundle's fabric-mcp-bridge is not a debug build, so this debug bundle holds a release bridge; the first line of its configuration text is: $bridge_first_line"
    case "$bridge_config" in
        *"\"command\": \"$BRIDGE\""*) ;;
        *) die "the bundle's fabric-mcp-bridge does not name its own path $BRIDGE in its configuration text: $bridge_config" ;;
    esac
    echo "ok: $bridge_version is beside the broker and names its own path in the bundle"

    echo "[1/5] The packaged broker: its process tests, the relay round trip and the real bridge"
    FABRIC_BROKER_UNDER_TEST="$BROKER" sh "$RUN" cargo test --locked -p fabric-broker --tests
    real_bridge_test "$BRIDGE" "$BROKER"

    # Every launch below uses this scratch directory, the test key and the synthetic agent, so
    # none opens the real store; the same directory each time, so the second launch meets the
    # first one's lock.
    # The three prover variables are unset, so a developer's exported values never make this a
    # practice run. The subshell ends in exec, so $! is the host's own process id.
    DATA="$WORK/data"
    launch() {
        (
            unset FABRIC_BROKER_ISABELLE_HOME FABRIC_BROKER_ISABELLE_USER_HOME FABRIC_BROKER_RULES_DIR
            FABRIC_DESKTOP_DATA_DIR="$DATA" FABRIC_BROKER_KEY_SOURCE=test FABRIC_BROKER_SYNTHETIC_AGENT=1 \
                FABRIC_DESKTOP_TRACE=1 exec "$HOST"
        ) 2>"$1" &
    }

    echo "[2/5] The application: echo and progress through the webview"
    launch "$WORK/first.trace"
    host_pid=$!
    wait_for "$WORK/first.trace" ' state run=[0-9]+ (connected|conflict|configuration_error)' 30
    if grep -q ' conflict' "$WORK/first.trace"; then
        die "Fabric Calendar is already running on this Mac; quit it and run this again."
    fi
    wait_for "$WORK/first.trace" ' state run=1 connected pid=[0-9]+ ' 1
    wait_for "$WORK/first.trace" ' <- response hello id=[^ ]+ result ' 30
    wait_for "$WORK/first.trace" ' <- response get_snapshot id=[^ ]+ result ' 10
    wait_for "$WORK/first.trace" ' <- response subscribe id=[^ ]+ result ' 10
    wait_for "$WORK/first.trace" ' <- notice sequence=[0-9]+ change=request ' 20
    sequences=$(sed -n 's/.* <- notice sequence=\([0-9]*\) .*/\1/p' "$WORK/first.trace" | tr '\n' ' ')
    previous=
    for sequence in $sequences; do
        if [ -n "$previous" ] && [ "$sequence" -ne $((previous + 1)) ]; then
            die "the notice sequences do not rise by one: $sequences"
        fi
        previous=$sequence
    done
    if grep -q ' refused ' "$WORK/first.trace"; then
        die "the host refused a frame that the webview built."
    fi
    broker_pid=$(sed -n 's/.* state run=1 connected pid=\([0-9]*\) .*/\1/p' "$WORK/first.trace" | head -n 1)
    [ "$(running "$BROKER" | tr '\n' ' ')" = "$broker_pid " ] || die "expected exactly one broker, with pid $broker_pid."
    echo "ok: hello, snapshot and subscribe were answered and notices $sequences arrived in order; the broker is pid $broker_pid"

    echo "[3/5] A second launch"
    launch "$WORK/second.trace"
    second_pid=$!
    wait_for "$WORK/second.trace" ' state run=0 conflict' 30
    sleep 1
    [ "$(running "$BROKER" | tr '\n' ' ')" = "$broker_pid " ] || die "the second launch started a broker."
    kill -KILL "$second_pid" 2>/dev/null || true
    wait "$second_pid" 2>/dev/null || true
    second_pid=
    echo "ok: the second launch reported a conflict and started no broker"

    echo "[4/5] The broker dies"
    kill -KILL "$broker_pid"
    wait_for "$WORK/first.trace" ' state run=1 disconnected reason=exited ' 10
    sleep 3
    [ -z "$(running "$BROKER")" ] || die "a broker is running again; the restart must be the owner's action."
    echo "ok: the host reported the disconnect and started no broker by itself"
    kill -KILL "$host_pid" 2>/dev/null || true
    wait "$host_pid" 2>/dev/null || true
    host_pid=

    echo "[5/5] The host dies"
    launch "$WORK/third.trace"
    host_pid=$!
    wait_for "$WORK/third.trace" ' state run=1 connected pid=[0-9]+ ' 30
    broker_pid=$(sed -n 's/.* state run=1 connected pid=\([0-9]*\) .*/\1/p' "$WORK/third.trace" | head -n 1)
    kill -KILL "$host_pid"
    wait "$host_pid" 2>/dev/null || true
    host_pid=
    tries=25
    while [ -n "$(running "$BROKER")" ] && [ "$tries" -gt 0 ]; do
        sleep 0.2
        tries=$((tries - 1))
    done
    [ -z "$(running "$BROKER")" ] || die "broker $broker_pid outlived the host."
    echo "ok: the broker ended when the host was killed"

    echo "The trace of the first launch:"
    sed 's/^/    /' "$WORK/first.trace"
    echo "The packaged application passed. Still to be checked by a person: the approval in the"
    echo "webview, the restart button, Quit and VoiceOver (apps/fabric-desktop/README.md)."
}

# The live test that must run first and alone: whether the broker, started by the relay with the
# relay's environment (its variables and a fixed PATH), can start Isabelle at all.
FIRST_LIVE_TEST=the_built_broker_starts_isabelle_with_an_empty_environment

live() {
    [ "$(uname -s)" = "Darwin" ] || die "the live proofs run only on macOS."
    set_count=0
    for name in FABRIC_BROKER_ISABELLE_HOME FABRIC_BROKER_ISABELLE_USER_HOME FABRIC_BROKER_RULES_DIR; do
        eval "value=\${$name+set}"
        [ -z "$value" ] || set_count=$((set_count + 1))
    done
    case "$set_count" in
        0)
            # The repository's development layout, the one scripts/setup-demo.sh installs.
            FABRIC_BROKER_ISABELLE_HOME="$ROOT/.tooling/isabelle/Isabelle2025-2"
            FABRIC_BROKER_ISABELLE_USER_HOME="$ROOT/.tooling/isabelle/home"
            FABRIC_BROKER_RULES_DIR="$ROOT/isabelle"
            export FABRIC_BROKER_ISABELLE_HOME FABRIC_BROKER_ISABELLE_USER_HOME FABRIC_BROKER_RULES_DIR
            ;;
        3)
            for value in "$FABRIC_BROKER_ISABELLE_HOME" "$FABRIC_BROKER_ISABELLE_USER_HOME" "$FABRIC_BROKER_RULES_DIR"; do
                case "$value" in
                    /*) ;;
                    *) die "the three FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME and FABRIC_BROKER_RULES_DIR must be absolute paths; this one is not: $value" ;;
                esac
            done
            ;;
        *) die "the rule prover needs FABRIC_BROKER_ISABELLE_HOME, FABRIC_BROKER_ISABELLE_USER_HOME and FABRIC_BROKER_RULES_DIR together, or none" ;;
    esac
    # The corpus always uses the repository's layout, so it must be installed in every case.
    [ -x "$ROOT/.tooling/isabelle/Isabelle2025-2/bin/isabelle" ] \
        || die "Isabelle is not installed in $ROOT/.tooling/isabelle; run sh scripts/setup-demo.sh by hand (this script never installs it)."
    [ -x "$FABRIC_BROKER_ISABELLE_HOME/bin/isabelle" ] \
        || die "there is no Isabelle at FABRIC_BROKER_ISABELLE_HOME=$FABRIC_BROKER_ISABELLE_HOME; run sh scripts/setup-demo.sh by hand, or fix the variable."
    [ -d "$FABRIC_BROKER_ISABELLE_USER_HOME" ] \
        || die "FABRIC_BROKER_ISABELLE_USER_HOME=$FABRIC_BROKER_ISABELLE_USER_HOME is not a directory; run sh scripts/setup-demo.sh by hand, or fix the variable."
    [ -f "$FABRIC_BROKER_RULES_DIR/Fabric_Broker/Fabric_Broker.thy" ] \
        || die "FABRIC_BROKER_RULES_DIR=$FABRIC_BROKER_RULES_DIR holds no Fabric_Broker/Fabric_Broker.thy."

    WORK=$(mktemp -d)
    trap 'rm -rf "$WORK"' EXIT INT TERM

    echo "[1/4] The Isabelle version"
    version=$(sh "$ROOT/scripts/isabelle.sh" version) \
        || die "Isabelle did not run; run sh scripts/setup-demo.sh by hand."
    [ "$version" = Isabelle2025-2 ] || die "expected Isabelle2025-2, found: $version"
    echo "ok: $version"

    # Output to a file and no pipe: `set -e` does not see a failure inside a pipe. The count must be
    # exactly one, so a name that matches no test cannot pass.
    echo "[2/4] The broker starts Isabelle with the relay's environment (its variables and a fixed PATH) ($FIRST_LIVE_TEST)"
    status=0
    sh "$RUN" cargo test --locked -p fabric-broker --test live -- \
        --ignored --exact "$FIRST_LIVE_TEST" >"$WORK/first.log" 2>&1 || status=$?
    cat "$WORK/first.log"
    [ "$status" -eq 0 ] || die "the live test $FIRST_LIVE_TEST failed; the other live tests were not run."
    grep -q 'test result: ok. 1 passed' "$WORK/first.log" \
        || die "the live test $FIRST_LIVE_TEST did not run exactly once."

    echo "[3/4] The rule theory's corpus"
    sh "$RUN" cargo test --locked -p fabric-broker-policy --test corpus -- --ignored --test-threads=1

    echo "[4/4] The broker's live tests, with the debug MCP bridge"
    # The bridge sits beside the debug broker, so the broker's configuration text names it, and
    # the live test of a real agent in a practice run starts it from that text.
    sh "$RUN" cargo build --locked -p fabric-mcp-bridge
    FABRIC_BRIDGE_UNDER_TEST="$ROOT/target/debug/fabric-mcp-bridge"
    export FABRIC_BRIDGE_UNDER_TEST
    sh "$RUN" cargo test --locked -p fabric-broker --test live -- --ignored --test-threads=1 --nocapture
}

# How long the first start may take before its first request notice: the server's start, the
# build of the Fabric_Broker session heap on a slow Mac (the server allows 600 s for it), and a
# check.
FIRST_START_SECONDS=900

# The live test that proves a request through the installed layout (step 7 of --installed-proofs).
INSTALLED_LIVE_TEST=a_request_is_proved_through_the_installed_layout

installed() {
    [ "$(uname -s)" = "Darwin" ] || die "the installed proofs run only on macOS."
    APP="$ROOT/target/debug/bundle/macos/Fabric Calendar.app"
    [ -d "$APP" ] || die "there is no bundle; run sh scripts/build-desktop.sh --configuration debug first."
    ARCHIVE="$ROOT/.tooling/isabelle/download/Isabelle2025-2_macos.tar.gz"
    [ -f "$ARCHIVE" ] \
        || die "the pinned archive $ARCHIVE is missing; run sh scripts/setup-demo.sh by hand (this script never downloads)."
    INSTALLER="$ROOT/scripts/install-isabelle.sh"

    # mktemp makes the scratch directory with mode 0700. Every process this run starts has a path
    # below it in its command line: the copied bundle's host and broker, and the Isabelle that the
    # broker starts from the scratch installation.
    WORK=$(mktemp -d)
    # The copy runs from the folder's physical path: Tauri does not resolve the resources folder
    # of an executable whose path goes through a symbolic link (on macOS /var is one).
    WORK=$(cd "$WORK" && pwd -P)
    host_pid=
    started_here() {
        ps -axwwo pid=,command= | WORK_PATH="$WORK" awk 'index($0, ENVIRON["WORK_PATH"]) { print $1 }'
    }
    cleanup() {
        if [ -n "$host_pid" ]; then
            kill -KILL "$host_pid" 2>/dev/null || true
        fi
        for pass in 1 2; do
            for pid in $(started_here); do
                kill -KILL "$pid" 2>/dev/null || true
            done
            [ "$pass" = 2 ] || sleep 1
        done
        rm -rf "$WORK"
    }
    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    trap 'exit 129' HUP

    free_kb=$(df -Pk "$WORK" | awk 'NR == 2 { print $4 }')
    [ "$free_kb" -ge $((4 * 1024 * 1024)) ] \
        || die "Isabelle needs about 4 GB in $WORK; its volume has $((free_kb / 1024)) MB free."

    SPACED="$WORK/a path with spaces"
    mkdir "$SPACED"
    # The host's own folder in this run: Isabelle is installed into it, and the broker's store is
    # its broker/ folder.
    SUPPORT="$SPACED/Application Support"
    ISABELLE="$SUPPORT/Isabelle2025-2"

    echo "[1/7] The installer"
    sh "$INSTALLER" --support-dir "$SUPPORT" --archive "$ARCHIVE" >"$WORK/install.log" 2>&1 \
        || { sed 's/^/    /' "$WORK/install.log" >&2; die "the installer failed."; }
    sed 's/^/    /' "$WORK/install.log"
    [ "$(tail -n 1 "$WORK/install.log")" = "Isabelle2025-2 is installed in $ISABELLE. Quit Fabric Calendar and open it again to use it." ] \
        || die "the installer did not end with the line that names $ISABELLE."
    [ "$(stat -f %Lp "$SUPPORT")" = 700 ] || die "the installer created $SUPPORT with mode $(stat -f %Lp "$SUPPORT"), not 700."
    [ "$(ls -A "$SUPPORT")" = Isabelle2025-2 ] || die "the installer left more than Isabelle2025-2 in $SUPPORT: $(ls -A "$SUPPORT" | tr '\n' ' ')"
    [ -f "$ISABELLE/bin/isabelle" ] || die "the installation has no bin/isabelle."
    [ "$(cat "$ISABELLE/etc/ISABELLE_IDENTIFIER")" = Isabelle2025-2 ] || die "the installation's etc/ISABELLE_IDENTIFIER is not Isabelle2025-2."
    echo "ok: Isabelle2025-2 is in $ISABELLE"

    echo "[2/7] The installer again"
    output=$(sh "$INSTALLER" --support-dir "$SUPPORT" --archive "$ARCHIVE" 2>&1) \
        || die "the second run of the installer failed: $output"
    [ "$output" = "Isabelle2025-2 is already installed in $ISABELLE; nothing to do." ] \
        || die "the second run of the installer did not say that Isabelle is already installed: $output"
    echo "ok: $output"

    echo "[3/7] The installer with a wrong archive"
    printf 'not the Isabelle archive\n' >"$WORK/wrong.tar.gz"
    mkdir "$WORK/second"
    status=0
    output=$(sh "$INSTALLER" --support-dir "$WORK/second/Application Support" --archive "$WORK/wrong.tar.gz" 2>&1) || status=$?
    [ "$status" -ne 0 ] || die "the installer accepted a wrong archive: $output"
    case "$output" in
        *"does not match the pinned Isabelle2025-2 archive"*"bytes, received 25."*"Nothing was unpacked."*) ;;
        *) die "the installer refused the wrong archive with another message: $output" ;;
    esac
    [ -z "$(ls -A "$WORK/second")" ] || die "the refused installation left something behind: $(ls -A "$WORK/second" | tr '\n' ' ')"
    # A wrong archive of exactly the pinned size, so that the SHA-256 refuses it. The file is
    # sparse and takes almost no room.
    rm -f "$WORK/wrong.tar.gz"
    dd if=/dev/null of="$WORK/wrong.tar.gz" bs=1 seek="$(wc -c <"$ARCHIVE" | tr -d ' ')" 2>/dev/null \
        || die "could not make a wrong archive of the pinned size."
    status=0
    output=$(sh "$INSTALLER" --support-dir "$WORK/second/Application Support" --archive "$WORK/wrong.tar.gz" 2>&1) || status=$?
    [ "$status" -ne 0 ] || die "the installer accepted a wrong archive of the pinned size: $output"
    case "$output" in
        *"does not match the pinned Isabelle2025-2 archive: expected SHA-256"*"Nothing was unpacked."*) ;;
        *) die "the installer refused the wrong archive of the pinned size with another message: $output" ;;
    esac
    [ -z "$(ls -A "$WORK/second")" ] || die "the refused installation left something behind: $(ls -A "$WORK/second" | tr '\n' ' ')"
    rm -f "$WORK/wrong.tar.gz"
    echo "ok: the installer refused a small wrong archive and one of the pinned size, and left nothing behind"

    echo "[4/7] The bundle"
    cp -R "$APP" "$SPACED/"
    COPY="$SPACED/Fabric Calendar.app"
    HOST="$COPY/Contents/MacOS/fabric-desktop"
    BROKER="$COPY/Contents/MacOS/fabric-broker"
    codesign --verify --deep --strict "$COPY" || die "the copied bundle's signature does not verify."
    echo "The bundle under test: $COPY"
    rule_files "$COPY"
    resources_state() {
        find "$COPY/Contents/Resources" -exec stat -f '%m %z %N' {} + | LC_ALL=C sort
    }
    resources_state >"$WORK/resources.before"

    echo "[5/7] The application with the installed Isabelle"
    # The developer variables are unset, so the host passes the installed layout: the bundle's
    # resources and its own folder, which FABRIC_DESKTOP_DATA_DIR moves to the scratch directory.
    # The subshell ends in exec, so $! is the host's own process id.
    (
        unset FABRIC_BROKER_ISABELLE_HOME FABRIC_BROKER_ISABELLE_USER_HOME FABRIC_BROKER_RULES_DIR
        unset FABRIC_BROKER_APP_RESOURCES_DIR FABRIC_BROKER_APP_SUPPORT_DIR
        FABRIC_DESKTOP_DATA_DIR="$SUPPORT" FABRIC_BROKER_KEY_SOURCE=test FABRIC_BROKER_SYNTHETIC_AGENT=1 \
            FABRIC_DESKTOP_TRACE=1 exec "$HOST"
    ) 2>"$WORK/app.trace" &
    host_pid=$!
    wait_for "$WORK/app.trace" ' state run=[0-9]+ (connected|conflict|configuration_error)' 30
    if grep -Eq ' (conflict|configuration_error)' "$WORK/app.trace"; then
        sed 's/^/    /' "$WORK/app.trace" >&2
        die "the application did not start its broker."
    fi
    wait_for "$WORK/app.trace" ' state run=1 connected pid=[0-9]+ ' 1
    broker_pid=$(sed -n 's/.* state run=1 connected pid=\([0-9]*\) .*/\1/p' "$WORK/app.trace" | head -n 1)
    echo "Waiting up to $((FIRST_START_SECONDS / 60)) minutes for the first change=request notice. The practice agent proposes only"
    echo "once the rule checker is ready, and this first start builds Isabelle's Fabric_Broker session heap"
    echo "in $SUPPORT/isabelle-user-home."
    wait_for "$WORK/app.trace" ' <- notice sequence=[0-9]+ change=request ' "$FIRST_START_SECONDS"
    # A run that found no Isabelle is a synthetic run whose classifier also proposes, so the
    # notice shows a live Isabelle only together with these two: the host passed the installed
    # layout, and the broker, which writes to the host's stderr, did not say it found none.
    grep -Eq ' state run=1 connected pid=[0-9]+ .* installed$' "$WORK/app.trace" \
        || die "the host did not pass the installed layout to its broker."
    if grep -Eq 'fabric-broker: Isabelle2025-2 is (not installed|taken as not installed)' "$WORK/app.trace"; then
        sed 's/^/    /' "$WORK/app.trace" >&2
        die "the broker did not find the installed Isabelle."
    fi
    echo "ok: a request notice arrived from broker $broker_pid with the rule checker of the installed layout"

    echo "[6/7] Quit, then the heap"
    kill -KILL "$host_pid" 2>/dev/null || true
    wait "$host_pid" 2>/dev/null || true
    host_pid=
    # The broker stops Isabelle when its input closes; both end within half a minute.
    tries=150
    while [ -n "$(started_here)" ] && [ "$tries" -gt 0 ]; do
        sleep 0.2
        tries=$((tries - 1))
    done
    [ -z "$(started_here)" ] \
        || die "processes of this run still run 30 s after the application ended: $(started_here | tr '\n' ' ')"
    heap=$(find "$SUPPORT/isabelle-user-home" -type f -path '*/heaps/*' -name Fabric_Broker 2>/dev/null | head -n 1)
    [ -n "$heap" ] || die "there is no Fabric_Broker heap below $SUPPORT/isabelle-user-home."
    echo "ok: the application ended, no process of this run is left, and the heap is $heap"

    # The flags of the first live test of --live-proofs. The count must be exactly one, so a name
    # that matches no test cannot pass. The test's Isabelle runs from the scratch installation, so
    # the check of leftover processes below covers it too.
    echo "[7/7] A request proved through the installed Isabelle ($INSTALLED_LIVE_TEST), then the bundle and the resources"
    status=0
    (
        unset FABRIC_BROKER_ISABELLE_HOME FABRIC_BROKER_ISABELLE_USER_HOME FABRIC_BROKER_RULES_DIR
        FABRIC_LIVE_INSTALLED_RESOURCES_DIR="$COPY/Contents/Resources" \
            FABRIC_LIVE_INSTALLED_SUPPORT_DIR="$SUPPORT" \
            sh "$RUN" cargo test --locked -p fabric-broker --test live -- \
            --ignored --exact "$INSTALLED_LIVE_TEST"
    ) >"$WORK/installed-test.log" 2>&1 || status=$?
    cat "$WORK/installed-test.log"
    [ "$status" -eq 0 ] || die "the live test $INSTALLED_LIVE_TEST failed."
    grep -q 'test result: ok. 1 passed' "$WORK/installed-test.log" \
        || die "the live test $INSTALLED_LIVE_TEST did not run exactly once."
    tries=150
    while [ -n "$(started_here)" ] && [ "$tries" -gt 0 ]; do
        sleep 0.2
        tries=$((tries - 1))
    done
    [ -z "$(started_here)" ] \
        || die "processes of this run still run 30 s after the live test ended: $(started_here | tr '\n' ' ')"
    codesign --verify --deep --strict "$COPY" || die "the bundle's signature no longer verifies after the run."
    resources_state >"$WORK/resources.after"
    cmp -s "$WORK/resources.before" "$WORK/resources.after" || {
        diff "$WORK/resources.before" "$WORK/resources.after" | sed 's/^/    /' >&2 || true
        die "something was written below the bundle's Contents/Resources."
    }
    echo "ok: a request was proved through the installed Isabelle; no process of this run is left, the signature verifies and nothing changed below Contents/Resources"

    echo "The trace of the run:"
    sed 's/^/    /' "$WORK/app.trace"
}

# The offline kit's scripts, without a bundle and without a kit (the default mode, macOS only).
# Every refusal must fail with its words and make nothing.
kit_scripts() {
    echo "The offline kit's scripts"
    if [ "$(uname -s)" != "Darwin" ] || [ "$(uname -m)" != arm64 ]; then
        echo "skipped: the offline kit is made and started only on macOS on Apple Silicon."
        return
    fi
    PACK="$ROOT/scripts/pack-offline-kit.sh"
    START_SCRIPT="$ROOT/scripts/kit/start-fabric-calendar.sh"
    for script in "$ROOT"/scripts/*.sh "$ROOT"/scripts/kit/*.sh; do
        sh -n "$script" || die "$script does not parse (sh -n)."
    done
    echo "ok: sh -n passes on every scripts/*.sh and scripts/kit/*.sh"
    for script in "$PACK" "$START_SCRIPT"; do
        if grep -nE 'curl|wget|http://|https://' "$script"; then
            die "$script names a way to download; the kit's scripts download nothing."
        fi
    done
    echo "ok: the pack script and the start script name no curl, wget, http:// or https://"

    # Short and physical, so that the good data folders below stay within the start script's 81
    # bytes and only the long one is refused for its length.
    SCRATCH=$(mktemp -d /private/tmp/fk-verify.XXXXXX)
    SCRATCH=$(cd "$SCRATCH" && pwd -P)
    trap 'rm -rf "$SCRATCH"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    # Runs the command, which must fail with a message that holds the given words.
    refused() {
        what=$1
        words=$2
        shift 2
        status=0
        output=$("$@" 2>&1) || status=$?
        [ "$status" -ne 0 ] || die "the kit's scripts accepted $what: $output"
        case "$output" in
            *"$words"*) ;;
            *) die "the kit's scripts refused $what with other words than '$words': $output" ;;
        esac
        echo "ok: refused $what (exit $status): $output"
    }
    nothing_in_scratch() {
        [ -z "$(ls -A "$SCRATCH")" ] || die "a refusal left something in $SCRATCH: $(ls -A "$SCRATCH" | tr '\n' ' ')"
    }

    refused "a pack without --out" "--out is required" sh "$PACK"
    refused "a relative --out" "must be an absolute path" sh "$PACK" --out kit
    refused "an existing --out" "exists" sh "$PACK" --out "$SCRATCH"
    inside="$ROOT/.verify-desktop-kit-$$"
    [ ! -e "$inside" ] || die "$inside exists already; remove it and run this again."
    refused "an --out inside the checkout" "inside this checkout" sh "$PACK" --out "$inside"
    [ ! -e "$inside" ] || die "the refused pack made $inside."
    refused "a bundle that does not exist" "there is no bundle" \
        sh "$PACK" --out "$SCRATCH/kit" --bundle "$SCRATCH/Fabric Calendar.app"
    nothing_in_scratch

    APP_FOLDER="$HOME/Library/Application Support/ai.paracels.fabric.calendar"
    app_folder_before=absent
    [ ! -e "$APP_FOLDER" ] || app_folder_before=present
    refused "a start without a data folder" "name the run's data folder" sh "$START_SCRIPT"
    refused "a relative data folder" "must be an absolute path" sh "$START_SCRIPT" practice
    refused "a data folder with '..'" "'..' component" sh "$START_SCRIPT" "$SCRATCH/a/../b"
    refused "the application's own folder" "Fabric Calendar's own folder" sh "$START_SCRIPT" "$APP_FOLDER"
    refused "a folder inside the application's own folder" "Fabric Calendar's own folder" \
        sh "$START_SCRIPT" "$APP_FOLDER/practice-$$"
    refused "the application's folder under another home" "Fabric Calendar's own folder" \
        sh "$START_SCRIPT" "$SCRATCH/Library/Application Support/ai.paracels.fabric.calendar/practice"
    long="$SCRATCH/"
    while [ "$(printf '%s' "$long" | LC_ALL=C wc -c | tr -d ' ')" -lt 82 ]; do
        long="${long}x"
    done
    refused "a data folder of 82 bytes" "it may be at most 81" sh "$START_SCRIPT" "$long"
    refused "a data folder whose parent does not exist" "does not exist" \
        sh "$START_SCRIPT" "$SCRATCH/missing/practice"
    refused "a good data folder outside a kit" "runs only from an offline kit" \
        sh "$START_SCRIPT" "$SCRATCH/practice"
    nothing_in_scratch
    # A folder that holds something else is refused and left as it is; one that holds only what a
    # practice run puts there passes that check and is refused later, for not being in a kit.
    mkdir "$SCRATCH/used" "$SCRATCH/used/broker" "$SCRATCH/own" "$SCRATCH/own/broker" "$SCRATCH/own/Isabelle2025-2"
    echo note >"$SCRATCH/used/notes.txt"
    refused "a data folder that holds other things" "holds other things than a practice run" \
        sh "$START_SCRIPT" "$SCRATCH/used"
    # The temporary folder that an Isabelle installation leaves when it is cut off is named as that,
    # with what to do, and the folder is left where it is.
    mkdir "$SCRATCH/cut" "$SCRATCH/cut/.install-isabelle.Ab12Cd"
    refused "a data folder with a cut-off Isabelle installation" "the temporary folder of an Isabelle installation" \
        sh "$START_SCRIPT" "$SCRATCH/cut"
    [ -d "$SCRATCH/cut/.install-isabelle.Ab12Cd" ] || die "a refusal of the start script removed a folder in the data folder."
    rm -rf "$SCRATCH/cut"
    refused "a practice run's own data folder outside a kit" "runs only from an offline kit" \
        sh "$START_SCRIPT" "$SCRATCH/own"
    [ "$(LC_ALL=C ls -A "$SCRATCH/used" | tr '\n' ' ')" = "broker notes.txt " ] \
        && [ "$(LC_ALL=C ls -A "$SCRATCH/own" | tr '\n' ' ')" = "Isabelle2025-2 broker " ] \
        || die "a refusal of the start script changed a data folder: $(ls -A "$SCRATCH/used" "$SCRATCH/own" | tr '\n' ' ')"
    rm -rf "$SCRATCH/used" "$SCRATCH/own"
    nothing_in_scratch
    app_folder_after=absent
    [ ! -e "$APP_FOLDER" ] || app_folder_after=present
    [ "$app_folder_before" = "$app_folder_after" ] || die "a refusal of the start script made $APP_FOLDER."
    [ ! -e "$APP_FOLDER/practice-$$" ] || die "a refusal of the start script made $APP_FOLDER/practice-$$."

    rm -rf "$SCRATCH"
    trap - EXIT INT TERM
    echo "ok: the pack script and the start script refused each wrong call and made nothing"
}

# How long the start script may take to install Isabelle before it starts the application: the
# SHA-256 of the 1.7 GB archive and the unpacking of about 3.5 GB.
KIT_INSTALL_SECONDS=900

# --kit-proofs. The function installed above is left as it is: nobody can run it in this work, so
# this mode repeats the lines it needs, and each repeated block names the lines of installed it
# follows.
kit() {
    [ "$(uname -s)" = "Darwin" ] || die "the kit proofs run only on macOS."
    [ -d "$kit_folder" ] || die "the kit folder $kit_folder is not a folder."
    KIT=$(CDPATH= cd -- "$kit_folder" && pwd -P)
    KIT_APP="$KIT/Fabric Calendar.app"
    START="$KIT/start-fabric-calendar.sh"

    # Under /private/tmp, so that the data folder with spaces below stays within the start
    # script's 81 bytes; that path is already physical. The Isabelle processes that the broker
    # starts from the scratch installation have WORK in their command lines. The kit's host and
    # broker run from the kit folder with no argument that names WORK: they are found by their
    # paths (kit_running below).
    WORK=$(mktemp -d /private/tmp/fk.XXXXXX)
    WORK=$(cd "$WORK" && pwd -P)
    # As installed, its lines "host_pid=" to "trap 'exit 129' HUP".
    host_pid=
    started_here() {
        ps -axwwo pid=,command= | WORK_PATH="$WORK" awk 'index($0, ENVIRON["WORK_PATH"]) { print $1 }'
    }
    # As running above, with ps in a UTF-8 locale, so that a kit path with an accent is printed as
    # it is (in the C locale ps prints such bytes in another form, and nothing would be found).
    kit_running() {
        LC_ALL=en_US.UTF-8 ps -axo pid=,comm= | awk -v path="$1" 'index($0, path) { print $1 }'
    }
    cleanup() {
        if [ -n "$host_pid" ]; then
            kill -KILL "$host_pid" 2>/dev/null || true
        fi
        # The kit's broker writes its store below WORK until it sees its input close: wait for it
        # (it is never signalled here) before WORK is removed.
        tries=150
        while [ -n "$(kit_running "$KIT_APP/Contents/MacOS/fabric-broker")" ] && [ "$tries" -gt 0 ]; do
            sleep 0.2
            tries=$((tries - 1))
        done
        for pass in 1 2; do
            for pid in $(started_here); do
                kill -KILL "$pid" 2>/dev/null || true
            done
            [ "$pass" = 2 ] || sleep 1
        done
        rm -rf "$WORK"
    }
    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    trap 'exit 129' HUP

    # The kit's own host and broker run from the kit folder, outside WORK: they are looked for by
    # their paths, and never signalled except the host's pid.
    kit_processes() {
        kit_running "$KIT_APP/Contents/MacOS/fabric-desktop"
        kit_running "$KIT_APP/Contents/MacOS/fabric-broker"
        started_here
    }

    # a and b: the file list and the sums, again after the run.
    kit_files() {
        [ -f "$KIT/SHA256SUMS" ] || die "the kit has no SHA256SUMS."
        malformed=$(grep -cv '^[0-9a-f]\{64\}  .' "$KIT/SHA256SUMS" || true)
        [ "$malformed" = 0 ] || die "the kit's SHA256SUMS has $malformed lines that are not '<SHA-256>  <file>'."
        listed=$({ sed 's/^[0-9a-f]\{64\}  //' "$KIT/SHA256SUMS"; echo SHA256SUMS; } | LC_ALL=C sort)
        present=$(CDPATH= cd -- "$KIT" && find . ! -type d | sed 's|^\./||' | LC_ALL=C sort)
        if [ "$listed" != "$present" ]; then
            unlisted=$(printf '%s\n' "$present" | LIST="$listed" awk 'BEGIN { n = split(ENVIRON["LIST"], a, "\n"); for (i = 1; i <= n; i++) s[a[i]] = 1 } !($0 in s)' | tr '\n' ' ')
            missing=$(printf '%s\n' "$listed" | LIST="$present" awk 'BEGIN { n = split(ENVIRON["LIST"], a, "\n"); for (i = 1; i <= n; i++) s[a[i]] = 1 } !($0 in s)' | tr '\n' ' ')
            die "the kit's files are not those SHA256SUMS lists; not listed: ${unlisted:-none}; missing: ${missing:-none}"
        fi
        check=$(CDPATH= cd -- "$KIT" && shasum -a 256 -c SHA256SUMS 2>&1) \
            || die "the kit's files do not match SHA256SUMS: $(printf '%s\n' "$check" | grep -v ': OK$' | tr '\n' ' ')"
    }

    echo "[1/9] The kit's files, without a start: $KIT"
    kit_files
    links=$(find "$KIT" -type l)
    [ -z "$links" ] || die "the kit holds symbolic links: $(printf '%s\n' "$links" | tr '\n' ' ')"
    empty=$(find "$KIT" -mindepth 1 -type d -empty)
    [ -z "$empty" ] || die "the kit holds empty folders, which SHA256SUMS does not list: $(printf '%s\n' "$empty" | tr '\n' ' ')"
    echo "ok: the kit holds exactly the files SHA256SUMS lists, and they match it; no symbolic link, no empty folder"
    quarantined=$(find "$KIT" -exec sh -c 'for f in "$@"; do if xattr -p com.apple.quarantine "$f" >/dev/null 2>&1; then echo "$f"; fi; done' sh {} +)
    [ -z "$quarantined" ] || die "these files of the kit carry com.apple.quarantine: $(printf '%s\n' "$quarantined" | tr '\n' ' ')"
    dot_underscore=$(find "$KIT" -name '._*')
    [ -z "$dot_underscore" ] || die "the kit holds ._ files, left by a copy through a disk that keeps no attributes: $(printf '%s\n' "$dot_underscore" | tr '\n' ' ')"
    echo "ok: no file carries com.apple.quarantine, and there is no ._ file"
    for pair in "install-isabelle.sh scripts/install-isabelle.sh" \
        "start-fabric-calendar.sh scripts/kit/start-fabric-calendar.sh" "README.md scripts/kit/README.md"; do
        cmp -s "$KIT/${pair%% *}" "$ROOT/${pair#* }" || die "the kit's ${pair%% *} differs from this checkout's ${pair#* }."
    done
    echo "ok: the kit's install-isabelle.sh, start-fabric-calendar.sh and README.md equal this checkout's"
    [ -f "$KIT/BUILD-INFO.txt" ] || die "the kit has no BUILD-INFO.txt."
    [ "$(grep -c '^commit: ' "$KIT/BUILD-INFO.txt" || true)" = 1 ] || die "the kit's BUILD-INFO.txt does not name one commit."
    kit_commit=$(sed -n 's/^commit: //p' "$KIT/BUILD-INFO.txt")
    head_commit=$(git -C "$ROOT" rev-parse HEAD)
    [ "$kit_commit" = "$head_commit" ] \
        || die "the kit's bundle comes from commit $kit_commit, and this checkout is at $head_commit. The last step proves a request with this checkout's code, so it would vouch wrongly for this kit; check the kit from a checkout at $kit_commit. Nothing was started."
    for program in fabric-desktop fabric-broker fabric-mcp-bridge; do
        recorded=$(sed -n "s/^cdhash $program: //p" "$KIT/BUILD-INFO.txt")
        actual=$(codesign -dvvv "$KIT_APP/Contents/MacOS/$program" 2>&1 | sed -n 's/^CDHash=//p')
        [ -n "$recorded" ] && [ "$recorded" = "$actual" ] \
            || die "the kit's $program has the code hash '$actual', and BUILD-INFO.txt records '$recorded'; the kit's application is not the one that was packed. Nothing was started."
    done
    echo "ok: the kit's bundle comes from this checkout's commit $head_commit, and its programs' code hashes are those BUILD-INFO.txt records"
    # As installed, its lines "codesign --verify --deep --strict "$COPY"" and "rule_files "$COPY"".
    codesign --verify --deep --strict "$KIT_APP" || die "the kit's bundle's signature does not verify."
    # A release build would ignore the data folder and the test key; the start script refuses one too.
    for program in fabric-desktop fabric-broker; do
        LC_ALL=C grep -q -a -F '/target/debug/deps/' "$KIT_APP/Contents/MacOS/$program" \
            || die "the kit's $program names no object file under target/debug/deps/, so it is not a debug build. Nothing was started."
    done
    echo "ok: the kit's host and broker are debug builds"
    echo "The bundle under test: $KIT_APP"
    rule_files "$KIT_APP"
    mkdir "$WORK/refused"
    long="$WORK/refused/"
    while [ "$(printf '%s' "$long" | LC_ALL=C wc -c | tr -d ' ')" -lt 82 ]; do
        long="${long}x"
    done
    status=0
    output=$(sh "$START" "$long" 2>&1) || status=$?
    [ "$status" -ne 0 ] || die "the kit's start script accepted a data folder of 82 bytes: $output"
    case "$output" in
        *"it may be at most 81"*"Nothing was started or changed."*) ;;
        *) die "the kit's start script refused a data folder of 82 bytes with other words: $output" ;;
    esac
    [ -z "$(ls -A "$WORK/refused")" ] || die "the refused start left something behind: $(ls -A "$WORK/refused" | tr '\n' ' ')"
    echo "ok: the start script refused a data folder too long for the agent socket and made nothing"

    # As installed, its lines "free_kb=" to "die "Isabelle needs about 4 GB"".
    free_kb=$(df -Pk "$WORK" | awk 'NR == 2 { print $4 }')
    [ "$free_kb" -ge $((4 * 1024 * 1024)) ] \
        || die "Isabelle needs about 4 GB in $WORK; its volume has $((free_kb / 1024)) MB free."
    SPACED="$WORK/a path with spaces"
    mkdir "$SPACED"
    # The run's data folder (61 bytes): the start script installs Isabelle into it, and the
    # broker's store is its broker/ folder.
    SUPPORT="$SPACED/Application Support"
    ISABELLE="$SUPPORT/Isabelle2025-2"

    # Starts the kit through its start script. The subshell ends in exec, and the start script
    # ends in exec of the host, so $! is the host's own process id once the script has started it.
    start_kit() {
        (
            exec sh "$START" "$SUPPORT" --synthetic-agent --trace
        ) >"$WORK/$1.log" 2>"$WORK/$1.trace" &
        host_pid=$!
        tries=$((KIT_INSTALL_SECONDS * 5))
        while ! grep -q '^Starting Fabric Calendar for a practice run' "$WORK/$1.log" 2>/dev/null; do
            # kill -0 sends no signal: it only asks whether the start script still runs.
            if grep -q '^error: ' "$WORK/$1.trace" 2>/dev/null || [ "$tries" -le 0 ] \
                || ! kill -0 "$host_pid" 2>/dev/null; then
                sed 's/^/    /' "$WORK/$1.log" "$WORK/$1.trace" >&2 || true
                die "the start script did not start the application."
            fi
            sleep 0.2
            tries=$((tries - 1))
        done
        sed 's/^/    /' "$WORK/$1.log"
    }

    # As installed, its lines "wait_for "$WORK/app.trace" ' state run=" to "echo "ok: a request
    # notice arrived"", with the trace of this start.
    wait_for_request() {
        wait_for "$WORK/$1.trace" ' state run=[0-9]+ (connected|conflict|configuration_error)' 30
        if grep -Eq ' (conflict|configuration_error)' "$WORK/$1.trace"; then
            sed 's/^/    /' "$WORK/$1.trace" >&2
            die "the application did not start its broker."
        fi
        wait_for "$WORK/$1.trace" ' state run=1 connected pid=[0-9]+ ' 1
        broker_pid=$(sed -n 's/.* state run=1 connected pid=\([0-9]*\) .*/\1/p' "$WORK/$1.trace" | head -n 1)
        echo "Waiting up to $((FIRST_START_SECONDS / 60)) minutes for the first change=request notice. The practice agent proposes only"
        echo "once the rule checker is ready, and the first start builds Isabelle's Fabric_Broker session heap"
        echo "in $SUPPORT/isabelle-user-home."
        wait_for "$WORK/$1.trace" ' <- notice sequence=[0-9]+ change=request ' "$FIRST_START_SECONDS"
        grep -Eq ' state run=1 connected pid=[0-9]+ .* installed$' "$WORK/$1.trace" \
            || die "the host did not pass the installed layout to its broker."
        if grep -Eq 'fabric-broker: Isabelle2025-2 is (not installed|taken as not installed)' "$WORK/$1.trace"; then
            sed 's/^/    /' "$WORK/$1.trace" >&2
            die "the broker did not find the installed Isabelle."
        fi
        echo "ok: a request notice arrived from broker $broker_pid with the rule checker of the installed layout"
    }

    # As installed, its lines "kill -KILL "$host_pid"" to "die "processes of this run still run 30 s
    # after the application ended"", with the kit's own host and broker looked for too.
    stop_kit() {
        kill -KILL "$host_pid" 2>/dev/null || true
        wait "$host_pid" 2>/dev/null || true
        host_pid=
        tries=150
        while [ -n "$(kit_processes)" ] && [ "$tries" -gt 0 ]; do
            sleep 0.2
            tries=$((tries - 1))
        done
        [ -z "$(kit_processes)" ] \
            || die "processes of this run still run 30 s after the application ended: $(kit_processes | tr '\n' ' ')"
    }

    [ -z "$(kit_processes)" ] \
        || die "the kit's application already runs (pids $(kit_processes | tr '\n' ' ')); quit it and run this again."

    # Every entry of the kit, folders included, with its time and size, as --installed-proofs
    # takes the state of the bundle's Resources: nothing may be written into the kit.
    kit_state() {
        find "$KIT" -exec stat -f '%m %z %N' {} + | LC_ALL=C sort
    }
    kit_state >"$WORK/kit.before"
    kit_unchanged() {
        kit_state >"$WORK/kit.after"
        cmp -s "$WORK/kit.before" "$WORK/kit.after" \
            || die "something was written into the kit: $(diff "$WORK/kit.before" "$WORK/kit.after" | tr '\n' ' ')"
    }

    echo "[2/9] The start script installs Isabelle and starts the application"
    start_kit first
    grep -qF "Isabelle2025-2 is installed in $ISABELLE." "$WORK/first.log" \
        || die "the start script's installer did not say that it installed Isabelle2025-2 in $ISABELLE."
    [ -f "$ISABELLE/bin/isabelle" ] || die "the start script did not install Isabelle into $ISABELLE."
    [ "$(stat -f %Lp "$SUPPORT")" = 700 ] || die "the start script made $SUPPORT with mode $(stat -f %Lp "$SUPPORT"), not 700."
    [ ! -e "$SUPPORT/earlier-runs" ] || die "the first start found an earlier run in a new data folder."

    echo "[3/9] The application with the installed Isabelle"
    wait_for_request first

    echo "[4/9] Quit, then the heap"
    stop_kit
    # As installed, its lines "heap=" to "echo "ok: the application ended"".
    heap=$(find "$SUPPORT/isabelle-user-home" -type f -path '*/heaps/*' -name Fabric_Broker 2>/dev/null | head -n 1)
    [ -n "$heap" ] || die "there is no Fabric_Broker heap below $SUPPORT/isabelle-user-home."
    echo "ok: the application ended, no process of this run is left, and the heap is $heap"

    # As installed, its lines "echo "[7/7] A request proved"" to "die "processes of this run still
    # run 30 s after the live test ended"", with the kit application's Contents/Resources.
    echo "[5/9] A request proved through the installed Isabelle ($INSTALLED_LIVE_TEST)"
    status=0
    (
        unset FABRIC_BROKER_ISABELLE_HOME FABRIC_BROKER_ISABELLE_USER_HOME FABRIC_BROKER_RULES_DIR
        FABRIC_LIVE_INSTALLED_RESOURCES_DIR="$KIT_APP/Contents/Resources" \
            FABRIC_LIVE_INSTALLED_SUPPORT_DIR="$SUPPORT" \
            sh "$RUN" cargo test --locked -p fabric-broker --test live -- \
            --ignored --exact "$INSTALLED_LIVE_TEST"
    ) >"$WORK/installed-test.log" 2>&1 || status=$?
    cat "$WORK/installed-test.log"
    [ "$status" -eq 0 ] || die "the live test $INSTALLED_LIVE_TEST failed."
    grep -q 'test result: ok. 1 passed' "$WORK/installed-test.log" \
        || die "the live test $INSTALLED_LIVE_TEST did not run exactly once."
    tries=150
    while [ -n "$(kit_processes)" ] && [ "$tries" -gt 0 ]; do
        sleep 0.2
        tries=$((tries - 1))
    done
    [ -z "$(kit_processes)" ] \
        || die "processes of this run still run 30 s after the live test ended: $(kit_processes | tr '\n' ' ')"
    echo "ok: a request was proved through the installed Isabelle, and no process of this run is left"

    echo "[6/9] The kit is unchanged"
    codesign --verify --deep --strict "$KIT_APP" || die "the kit's bundle's signature no longer verifies after the run."
    kit_files
    kit_unchanged
    echo "ok: the signature verifies, and the kit's files, sums and folders are as before: nothing was written into the kit"

    echo "[7/9] A second start on the same data folder"
    start_kit second
    grep -q "is already installed in $ISABELLE; nothing to do\.$" "$WORK/second.log" \
        || die "the second start did not find Isabelle already installed."
    earlier=$(ls -A "$SUPPORT/earlier-runs" 2>/dev/null || true)
    case "$earlier" in
        broker-*) ;;
        *) die "the second start did not move the earlier store to $SUPPORT/earlier-runs; it holds: $earlier" ;;
    esac
    [ "$(printf '%s\n' "$earlier" | wc -l | tr -d ' ')" = 1 ] || die "$SUPPORT/earlier-runs holds more than one store: $earlier"
    [ -d "$SUPPORT/earlier-runs/$earlier" ] \
        || die "$SUPPORT/earlier-runs/$earlier is not the earlier store."
    echo "ok: Isabelle was already installed and the earlier store is in $SUPPORT/earlier-runs/$earlier"

    echo "[8/9] The second run"
    wait_for_request second

    echo "[9/9] Quit the second run"
    stop_kit
    kit_files
    kit_unchanged
    echo "ok: the application ended, no process of this run is left, and the kit is unchanged"

    echo "The trace of the first run:"
    sed 's/^/    /' "$WORK/first.trace"
}

case "$mode" in
    sources)
        sources
        kit_scripts
        ;;
    packaged) packaged ;;
    live) live ;;
    installed) installed ;;
    kit) kit ;;
esac

echo "All desktop checks of this mode passed."
