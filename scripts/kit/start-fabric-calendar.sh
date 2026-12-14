#!/usr/bin/env sh
# Starts Fabric Calendar from an offline kit for a practice run, with its own data folder and the
# test key, so that it never uses the Keychain or the application's real folder. It runs only
# inside a kit made by scripts/pack-offline-kit.sh and starts only the "Fabric Calendar.app"
# beside it (README.md in the kit says what you see).
#
#   sh start-fabric-calendar.sh <data folder> [--synthetic-agent] [--trace]
#
#   <data folder>        the run's own folder, a new folder used only for these runs, as an
#                        absolute path of at most 81 bytes (for example $HOME/FabricPractice),
#                        outside the kit; it is made when missing, and its parent must exist
#   --synthetic-agent    the test build's practice agent makes requests by itself
#   --trace              the application writes its trace to the Terminal
#   --help               print this text
#
# What it does, in order:
#   1. checks the data folder as the application checks it: absolute, no "..", not the
#      application's own folder (~/Library/Application Support/ai.paracels.fabric.calendar) or a
#      folder inside it, not such a folder under any home, not the top folder (/), at most 81
#      bytes (the agent socket <data folder>/broker/run/agent.sock may be at most 103), its parent
#      exists; and, a rule of this script only: if it exists it holds nothing but what a practice
#      run puts there, and no folder that an interrupted Isabelle installation left;
#   2. checks that it runs in a kit, that the data folder lies outside the kit, and that the
#      application beside it is the kit's own: its files match SHA256SUMS, it holds no other file,
#      its signature verifies, and it is a debug build;
#   3. refuses while a run with this data folder goes on, or an Isabelle process of an earlier run
#      in it is left; it never stops a process itself;
#   4. installs Isabelle into the data folder with the kit's install-isabelle.sh and the kit's
#      archive (the first time needs about 4 GB free; later it says "already installed");
#   5. moves an earlier run's broker/ folder to earlier-runs/, so that each run starts with a new
#      store; it deletes nothing;
#   6. unsets every FABRIC_BROKER_* and FABRIC_DESKTOP_* variable, sets FABRIC_DESKTOP_DATA_DIR and
#      FABRIC_BROKER_KEY_SOURCE=test (and FABRIC_BROKER_SYNTHETIC_AGENT=1, FABRIC_DESKTOP_TRACE=1
#      when asked), and becomes the application (exec).
#
# Quit the application with Command+Q in its window. Ctrl-C or closing Terminal leaves Isabelle
# running. Every refusal of steps 1 to 3, and the one for too little free space, happens before
# anything is made or started; a failure after that says that Fabric Calendar was not started.
#
# Needs macOS on Apple Silicon. It uses no network.
set -eu

# printf, not echo: sh's echo reads a backslash in a path as an escape and would cut the message.
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

USAGE="usage: sh start-fabric-calendar.sh <data folder> [--synthetic-agent] [--trace]"

data=
synthetic=
trace=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --synthetic-agent) synthetic=1 ;;
        --trace) trace=1 ;;
        --help | -h)
            sed -n '2,/^set -eu$/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'
            exit 0
            ;;
        -*) die "$USAGE. Nothing was started or changed." ;;
        *)
            [ -z "$data" ] || die "$USAGE. Nothing was started or changed."
            data=$1
            ;;
    esac
    shift
done

[ "$(uname -s)" = Darwin ] || die "Fabric Calendar runs only on macOS; nothing was started or changed."
[ "$(uname -m)" = arm64 ] || die "this kit's Fabric Calendar runs only on Apple Silicon (arm64); nothing was started or changed."

# 1. The data folder.
refuse() {
    die "$* Nothing was started or changed."
}
[ -n "$data" ] || refuse "name the run's data folder, as an absolute path, for example \$HOME/FabricPractice. $USAGE."
D=$data
while [ "${D%/}" != "$D" ] && [ "$D" != / ]; do
    D=${D%/}
done
case "$D" in
    /*) ;;
    *) refuse "the data folder must be an absolute path; this one is not: $data." ;;
esac
case "$D/" in
    */../*) refuse "the data folder $D has a '..' component; name it without one." ;;
esac
[ -n "${HOME:-}" ] || refuse "HOME is not set, so the application's own folder is not known."
lower() {
    printf '%s' "$1" | tr '[:upper:]' '[:lower:]'
}
TAIL="library/application support/ai.paracels.fabric.calendar"
APP_FOLDER="$HOME/Library/Application Support/ai.paracels.fabric.calendar"
# The application's own folder holds its real store; any folder named like it, under any home,
# is one too. Letter case does not count, as on the Mac's disk.
holds_application_folder() {
    case "$(lower "$1")/" in
        "$(lower "$APP_FOLDER")"/* | */"$TAIL"/*) return 0 ;;
    esac
    return 1
}
if holds_application_folder "$D"; then
    refuse "the data folder $D is Fabric Calendar's own folder (Library/Application Support/ai.paracels.fabric.calendar, under any home) or lies inside it; a practice run needs a folder elsewhere."
fi
if [ -e "$D" ] || [ -L "$D" ]; then
    [ -d "$D" ] || refuse "$D exists and is not a folder."
fi
# The same by the physical path of the nearest folder that exists, so that a link into the
# application's folder is seen too.
physical() {
    anchor=$1
    rest=
    while [ ! -e "$anchor" ] && [ ! -L "$anchor" ]; do
        rest="/$(basename -- "$anchor")$rest"
        anchor=$(dirname -- "$anchor")
    done
    [ -d "$anchor" ] || return 1
    anchor=$(CDPATH= cd -- "$anchor" 2>/dev/null && pwd -P) || return 1
    printf '%s%s' "${anchor%/}" "$rest"
}
D_PHYSICAL=$(physical "$D") || refuse "the data folder $D cannot be resolved: a part of it is not a folder or cannot be read."
# The top folder of the disk resolves to the empty text above; it is never a run's own folder.
[ -n "$D_PHYSICAL" ] \
    || refuse "the data folder $D is the top folder of the disk (/) or leads to it; a practice run needs a folder of its own, for example \$HOME/FabricPractice."
APP_PHYSICAL=$(physical "$APP_FOLDER") || APP_PHYSICAL=$APP_FOLDER
case "$(lower "$D_PHYSICAL")/" in
    "$(lower "$APP_PHYSICAL")"/* | */"$TAIL"/*)
        refuse "the data folder $D leads to $D_PHYSICAL, which is Fabric Calendar's own folder or lies inside it; a practice run needs a folder elsewhere."
        ;;
esac
length=$(printf '%s' "$D" | LC_ALL=C wc -c | tr -d ' ')
[ "$length" -le 81 ] \
    || refuse "the data folder $D is $length bytes long; it may be at most 81, because the agent socket $D/broker/run/agent.sock may be at most 103. Use a shorter folder, for example \$HOME/FabricPractice."
parent=$(dirname -- "$D")
[ -d "$parent" ] || refuse "the folder $parent does not exist; this script makes only the data folder itself."
# A folder that exists is one of these runs' own: it may hold only what a practice run puts there
# (the lock, the store, the earlier stores, Isabelle and its user home), and Finder's .DS_Store.
# Anything else means the folder is used for something else: Isabelle would be unpacked into it,
# and a folder named broker in it would be moved.
if [ -d "$D" ]; then
    # -q prints a newline in a name as "?", so that one odd name cannot pass as two good ones.
    entries=$(ls -Aq "$D") || refuse "the data folder $D cannot be read."
    # The installer unpacks into a temporary folder here and removes it when it ends; one that is
    # left is from an installation that was cut off, or from one that goes on in another window.
    unfinished=$(printf '%s\n' "$entries" | grep -x -e '\.install-isabelle\.[A-Za-z0-9]*' | head -n 1 || true)
    [ -z "$unfinished" ] \
        || refuse "the data folder $D holds $unfinished, the temporary folder of an Isabelle installation. If another start with this data folder is installing Isabelle right now, wait for it. Otherwise that installation was cut off: remove the folder $D/$unfinished and start again."
    other=$(printf '%s\n' "$entries" | grep -v -x -e 'instance\.lock' -e 'broker' -e 'earlier-runs' \
        -e 'isabelle-user-home' -e 'Isabelle[A-Za-z0-9._-]*' -e '\.DS_Store' -e '' | head -n 3 | tr '\n' ' ' | sed 's/ $//')
    [ -z "$other" ] \
        || refuse "the data folder $D holds other things than a practice run puts there (for example: $other); name a new or empty folder used only for these runs."
fi

# 2. The kit and its application.
KIT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
APP="$KIT/Fabric Calendar.app"
SUMS="$KIT/SHA256SUMS"
INSTALLER="$KIT/install-isabelle.sh"
if [ ! -f "$SUMS" ] || [ ! -f "$INSTALLER" ] || [ ! -d "$APP" ]; then
    refuse "this script runs only from an offline kit made by scripts/pack-offline-kit.sh, beside SHA256SUMS, install-isabelle.sh and Fabric Calendar.app; $KIT is not one."
fi
# Nothing is ever written into the kit: Isabelle and the store go into the data folder.
case "$(lower "$D_PHYSICAL")/" in
    "$(lower "$KIT")"/*)
        refuse "the data folder $D lies inside the kit $KIT; choose a folder outside it, for example \$HOME/FabricPractice."
        ;;
esac
DAMAGED="The kit's copy is damaged or changed; copy the whole kit again from its source and check it as its README says."
app_sums=$(grep '^[0-9a-f]\{64\}  Fabric Calendar\.app/' "$SUMS" || true)
[ -n "$app_sums" ] || refuse "the kit's SHA256SUMS lists no file of Fabric Calendar.app. $DAMAGED"
check=$(printf '%s\n' "$app_sums" | (CDPATH= cd -- "$KIT" && shasum -a 256 -c 2>&1)) \
    || refuse "Fabric Calendar.app is not the kit's own: these files do not match SHA256SUMS: $(printf '%s\n' "$check" | grep -v -e ': OK$' -e '^shasum: ' | tr '\n' ' ' | sed 's/ $//'). $DAMAGED"
listed=$(printf '%s\n' "$app_sums" | sed 's/^[0-9a-f]*  //' | LC_ALL=C sort)
present=$(CDPATH= cd -- "$KIT" && find "Fabric Calendar.app" ! -type d | LC_ALL=C sort)
[ "$listed" = "$present" ] \
    || refuse "Fabric Calendar.app is not the kit's own: it holds files that SHA256SUMS does not list, or lacks some it lists. $DAMAGED"
codesign --verify --deep --strict "$APP" 2>/dev/null \
    || refuse "the signature of the kit's Fabric Calendar.app does not verify. $DAMAGED"
# A release build would ignore the data folder and the test key and use the application's real
# folder and the Keychain. A debug build's programs name their object files under target/debug/deps/
# (for the debugger); a release build's never do.
for program in fabric-desktop fabric-broker; do
    LC_ALL=C grep -q -a -F '/target/debug/deps/' "$APP/Contents/MacOS/$program" \
        || refuse "the kit's Fabric Calendar.app is not a debug build ($program names no debug object file). A release build would use the application's real folder and the Keychain instead of the data folder and the test key, so this script does not start it."
done
version_lines=$(grep -c '^ISABELLE_VERSION=' "$INSTALLER" || true)
[ "$version_lines" = 1 ] || refuse "the kit's install-isabelle.sh does not name one Isabelle version."
VERSION=$(sed -n 's/^ISABELLE_VERSION=//p' "$INSTALLER" | tr -d '"')

# 3. No run with this data folder goes on. lockf exits 75 when another process holds the lock;
# -k keeps the file and -n makes none.
held() {
    [ -e "$1" ] || return 1
    if [ -x /usr/bin/lockf ]; then
        status=0
        /usr/bin/lockf -k -n -s -t 0 "$1" true || status=$?
        [ "$status" -eq 75 ]
    else
        [ -n "$(lsof -t -- "$1" 2>/dev/null)" ]
    fi
}
for lock in "$D/instance.lock" "$D/broker/broker.lock"; do
    if held "$lock"; then
        refuse "a run of Fabric Calendar with the data folder $D goes on (it holds $lock). Quit it with Command+Q in its window, then start again."
    fi
done
# The rule checker's processes of an earlier run in D: this user's processes whose command line
# names the Isabelle in D or its user home, by D as given or by its physical path (Isabelle's own
# script names the physical one), letter case ignored as on the Mac's disk. The host and the broker
# hold the locks above; an agent's program that names D/broker/ belongs to an AI client, not to a
# run. ps runs in a UTF-8 locale, so that it prints a name with an accent as it is. This script and
# its own subshells are excepted. It only reads the list; it never stops a process.
left=$(LC_ALL=en_US.UTF-8 ps -U "$(id -u)" -wwo pid=,ppid=,command= | tr '[:upper:]' '[:lower:]' \
    | P1="$(lower "$D/$VERSION/")" P2="$(lower "$D/isabelle-user-home/")" \
        P3="$(lower "$D_PHYSICAL/$VERSION/")" P4="$(lower "$D_PHYSICAL/isabelle-user-home/")" SELF=$$ \
        awk '$1 != ENVIRON["SELF"] && $2 != ENVIRON["SELF"] && (index($0, ENVIRON["P1"]) || index($0, ENVIRON["P2"]) || index($0, ENVIRON["P3"]) || index($0, ENVIRON["P4"])) { print $1 }' \
    | tr '\n' ' ' | sed 's/ $//')
[ -z "$left" ] \
    || refuse "Isabelle processes of an earlier run in $D are still running (pids $left): that run was not quit with Command+Q. They are your own and use the Isabelle in this data folder; see them with ps -o pid,command -p $(printf '%s' "$left" | tr ' ' ','), end them with kill $left, and start again."

# 4. Isabelle, with the kit's installer and archive. The version is the installer's.
ARCHIVE="$KIT/${VERSION}_macos.tar.gz"
if [ ! -e "$D/$VERSION" ] && [ ! -L "$D/$VERSION" ]; then
    [ -f "$ARCHIVE" ] || refuse "$VERSION is not installed in $D, and the kit's archive $ARCHIVE is missing."
    # D's own volume when D exists (it may be a mount point or a link to another disk).
    volume=$parent
    [ ! -d "$D" ] || volume=$D
    free_kb=$(df -Pk "$volume" | awk 'NR == 2 { print $4 }')
    [ "$free_kb" -ge $((4 * 1024 * 1024)) ] \
        || refuse "$VERSION needs about 4 GB free in $D; its volume has $((free_kb / 1024)) MB free."
fi
made_data=
if [ ! -d "$D" ]; then
    mkdir -m 700 "$D" || refuse "could not make $D."
    made_data=1
fi
printf '%s\n' "Checking Isabelle in $D; the first time it is installed there, which unpacks about 3.5 GB and takes some minutes."
if ! sh "$INSTALLER" --support-dir "$D" --archive "$ARCHIVE"; then
    if [ -n "$made_data" ]; then
        rmdir "$D" 2>/dev/null || true
    fi
    die "installing $VERSION into $D failed; Fabric Calendar was not started."
fi

# 5. A new store for every run: the earlier one is kept under earlier-runs/.
if [ -e "$D/broker" ] || [ -L "$D/broker" ]; then
    EARLIER="$D/earlier-runs"
    if [ -e "$EARLIER" ] || [ -L "$EARLIER" ]; then
        [ -d "$EARLIER" ] && [ ! -L "$EARLIER" ] || die "$EARLIER is not a folder; Fabric Calendar was not started."
    else
        mkdir -m 700 "$EARLIER" || die "could not make $EARLIER; Fabric Calendar was not started."
    fi
    name="broker-$(date -u +%Y%m%dT%H%M%SZ)"
    target="$EARLIER/$name"
    counter=1
    while [ -e "$target" ] || [ -L "$target" ]; do
        counter=$((counter + 1))
        target="$EARLIER/$name-$counter"
    done
    mv "$D/broker" "$target" || die "could not move $D/broker to $target; Fabric Calendar was not started."
    printf '%s\n' "The store of the earlier run in $D is kept in $target; this run starts with a new one."
fi

# 6. The environment of a practice run. HOME stays: the application takes its own folder from it.
for name in $(env | awk -F= '/^FABRIC_(BROKER|DESKTOP)_[A-Za-z0-9_]*=/ { print $1 }'); do
    unset "$name"
done
FABRIC_DESKTOP_DATA_DIR=$D
FABRIC_BROKER_KEY_SOURCE=test
export FABRIC_DESKTOP_DATA_DIR FABRIC_BROKER_KEY_SOURCE
if [ -n "$synthetic" ]; then
    FABRIC_BROKER_SYNTHETIC_AGENT=1
    export FABRIC_BROKER_SYNTHETIC_AGENT
fi
if [ -n "$trace" ]; then
    FABRIC_DESKTOP_TRACE=1
    export FABRIC_DESKTOP_TRACE
fi

# The application by its physical path: Tauri does not find the resources of an executable whose
# path goes through a symbolic link.
APP_PATH=$(CDPATH= cd -- "$APP" && pwd -P)
printf '%s\n' "Starting Fabric Calendar for a practice run with the data folder $D."
echo "The first start builds the rule checker's heap, which can take several minutes; later starts take seconds."
echo "Quit with Command+Q in the Fabric Calendar window. Do not press Ctrl-C here and do not close this"
echo "Terminal window while it runs: that leaves an Isabelle server running."
exec "$APP_PATH/Contents/MacOS/fabric-desktop"
