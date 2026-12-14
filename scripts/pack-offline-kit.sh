#!/usr/bin/env sh
# Packs an offline kit: a new folder that carries the debug bundle of Fabric Calendar, the pinned
# Isabelle archive and the scripts that install Isabelle and start a practice run, to an Apple
# Silicon Mac with no network and no checkout (scripts/kit/README.md says what a person does there).
#
#   sh scripts/pack-offline-kit.sh --out <new folder> [--bundle <app>] [--archive <file>]
#
#   --out <new folder>  the kit folder to make: an absolute path that does not exist yet, whose
#                       parent exists, and that lies outside this checkout (target/ excepted)
#                       and outside every other git checkout unless git ignores it there
#   --bundle <app>      the bundle to pack instead of target/debug/bundle/macos/Fabric Calendar.app;
#                       it must be the debug bundle where build-desktop.sh puts it,
#                       <checkout>/target/debug/bundle/macos/Fabric Calendar.app
#   --archive <file>    the Isabelle archive to pack instead of the one in .tooling/isabelle/download
#   --help              print this text
#
# What it does, in order:
#   1. reads the Isabelle pin (ISABELLE_VERSION, ARCHIVE_BYTES, ARCHIVE_SHA256) from
#      scripts/install-isabelle.sh; it carries no copy of the pin;
#   2. checks the bundle before anything is copied: it is the debug bundle of a git checkout whose
#      tracked files are unmodified and its host executable is not older than that checkout's HEAD
#      commit; the host and the broker are debug builds (they name object files under
#      target/debug/deps/); the three executables are arm64 only; the name, the identifier and
#      the minimum macOS version are those scripts/build-desktop.sh checks; the signature is ad
#      hoc and verifies; the rule files are exactly that checkout's two (no ROOTS); it holds no
#      symbolic link and no empty folder. No program of the bundle is run;
#   3. checks that the archive has the pinned size and SHA-256;
#   4. makes the kit folder and copies into it, flat: "Fabric Calendar.app", the archive,
#      install-isabelle.sh, start-fabric-calendar.sh and README.md (from scripts/kit), and writes
#      BUILD-INFO.txt (what it observed about where the bundle comes from) and SHA256SUMS;
#   5. checks the copy: its signature verifies, no file carries com.apple.quarantine, and
#      shasum -a 256 -c SHA256SUMS passes.
#
# Nothing else ever goes into a kit: no Google client file, no key, no data folder. It downloads
# nothing, builds nothing and never uses the Keychain. On a failure or an interrupt after the kit
# folder was made it removes that folder, and only that one.
#
# Needs macOS on Apple Silicon, git, and Xcode's command line tools (codesign, lipo, PlistBuddy).
set -eu
# git reads the checkouts and never rewrites their index (one of them may be in use).
GIT_OPTIONAL_LOCKS=0
export GIT_OPTIONAL_LOCKS

# printf, not echo: sh's echo reads a backslash in a path as an escape and would cut the message.
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

USAGE="usage: sh scripts/pack-offline-kit.sh --out <new folder> [--bundle <app>] [--archive <file>]"

out=
bundle=
archive=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --out | --bundle | --archive)
            [ "$#" -ge 2 ] && [ -n "$2" ] || die "$USAGE"
            case "$1" in
                --out) out=$2 ;;
                --bundle) bundle=$2 ;;
                --archive) archive=$2 ;;
            esac
            shift 2
            ;;
        --help | -h)
            sed -n '2,/^set -eu$/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            die "$USAGE"
            ;;
    esac
done

[ "$(uname -s)" = Darwin ] || die "an offline kit carries the macOS application; pack it on macOS."
[ "$(uname -m)" = arm64 ] || die "an offline kit is packed on Apple Silicon (arm64), where its bundle is built."

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
INSTALLER="$ROOT/scripts/install-isabelle.sh"
KIT_SOURCES="$ROOT/scripts/kit"

# Lower-cased text, for comparing paths on a volume that ignores letter case.
lower() {
    printf '%s' "$1" | tr '[:upper:]' '[:lower:]'
}

# The kit folder. Nothing is made before every check of the bundle and the archive has passed.
[ -n "$out" ] || die "--out is required: name the new kit folder, as an absolute path. $USAGE"
case "$out" in
    /*) ;;
    *) die "--out must be an absolute path; this one is not: $out" ;;
esac
while [ "${out%/}" != "$out" ] && [ "$out" != / ]; do
    out=${out%/}
done
if [ -e "$out" ] || [ -L "$out" ]; then
    die "$out exists; --out names a new folder, and this script never writes into an existing one."
fi
out_parent=$(dirname -- "$out")
[ -d "$out_parent" ] || die "the folder $out_parent does not exist; this script makes only the kit folder itself."
out_parent=$(CDPATH= cd -- "$out_parent" && pwd -P)
OUT="$out_parent/$(basename -- "$out")"
# A kit holds a private copy of the 1.7 GB Isabelle archive: inside a checkout it could be staged
# by accident. target/ is ignored by git, so a kit may lie there.
inside_checkout() {
    case "$(lower "$OUT")" in
        "$(lower "$1")"/target/*) return 1 ;;
        "$(lower "$1")" | "$(lower "$1")"/*) return 0 ;;
    esac
    return 1
}
if inside_checkout "$ROOT"; then
    die "$out lies inside this checkout ($ROOT); a kit must lie outside it, or under its target/ folder."
fi
# The same for any other checkout, such as the main checkout around a worktree: there the kit
# may lie only where git ignores it.
if git -C "$out_parent" rev-parse --show-toplevel >/dev/null 2>&1 \
    && ! git -C "$out_parent" check-ignore -q -- "$OUT" 2>/dev/null; then
    die "$out lies inside the git checkout $(git -C "$out_parent" rev-parse --show-toplevel), where git does not ignore it; a kit must lie outside every checkout, or where git ignores it."
fi

for tool in git codesign lipo shasum /usr/libexec/PlistBuddy; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool was not found; install Xcode's command line tools."
done

# 1. The pin, read from the installer at run time.
pin() {
    count=$(grep -c "^$1=" "$INSTALLER" || true)
    [ "$count" = 1 ] || die "scripts/install-isabelle.sh must set $1 exactly once; it sets it $count times."
    sed -n "s/^$1=//p" "$INSTALLER" | tr -d '"'
}
ISABELLE_VERSION=$(pin ISABELLE_VERSION)
ARCHIVE_BYTES=$(pin ARCHIVE_BYTES)
ARCHIVE_SHA256=$(pin ARCHIVE_SHA256)
ARCHIVE_NAME="${ISABELLE_VERSION}_macos.tar.gz"
for name in start-fabric-calendar.sh README.md; do
    [ -f "$KIT_SOURCES/$name" ] || die "scripts/kit/$name is missing from this checkout."
done

# 2. The bundle.
[ -n "$bundle" ] || bundle="$ROOT/target/debug/bundle/macos/Fabric Calendar.app"
[ -d "$bundle" ] || die "there is no bundle at $bundle; build one with sh scripts/build-desktop.sh --configuration debug, or name one with --bundle."
[ ! -L "$bundle" ] || die "the bundle $bundle is a symbolic link; name the bundle itself."
APP=$(CDPATH= cd -- "$bundle" && pwd -P)
printf '%s\n' "[1/4] The bundle: $APP"
case "$(lower "$OUT")/" in
    "$(lower "$APP")"/*) die "$out lies inside the bundle $APP; a kit must lie outside it." ;;
esac
checkout=$(git -C "$APP" rev-parse --show-toplevel 2>/dev/null) \
    || die "the bundle $APP lies in no git checkout, so nothing says which commit it was built from; pack a bundle where scripts/build-desktop.sh made it."
checkout=$(CDPATH= cd -- "$checkout" && pwd -P)
# A release bundle would ignore the data folder and the test key and use the application's real
# folder and the Keychain, so a kit carries only the debug bundle where build-desktop.sh puts it.
[ "$APP" = "$checkout/target/debug/bundle/macos/Fabric Calendar.app" ] \
    || die "the bundle $APP is not the debug bundle of its checkout, $checkout/target/debug/bundle/macos/Fabric Calendar.app; build it with sh scripts/build-desktop.sh --configuration debug and pack that one."
if inside_checkout "$checkout"; then
    die "$out lies inside the bundle's checkout ($checkout); a kit must lie outside it, or under its target/ folder."
fi
modified=$(git -C "$checkout" status --porcelain --untracked-files=no)
[ -z "$modified" ] \
    || die "the bundle's checkout has modified tracked files, so the bundle may hold code of no commit; commit or undo them, build again, then pack: $(printf '%s\n' "$modified" | tr '\n' ' ')"
commit=$(git -C "$checkout" rev-parse HEAD)
commit_time=$(git -C "$checkout" log -1 --format=%ct HEAD)
HOST="$APP/Contents/MacOS/fabric-desktop"
[ -f "$HOST" ] || die "the bundle has no host executable Contents/MacOS/fabric-desktop."
host_time=$(stat -f %m "$HOST")
[ "$host_time" -ge "$commit_time" ] \
    || die "the bundle's host executable is older than its checkout's HEAD commit $commit, so it was built from an earlier commit; build it again, then pack."

for executable in fabric-desktop fabric-broker fabric-mcp-bridge; do
    path="$APP/Contents/MacOS/$executable"
    [ -f "$path" ] && [ -x "$path" ] || die "the bundle has no executable $executable."
    architectures=$(lipo -archs "$path")
    [ "$architectures" = arm64 ] || die "$executable is built for '$architectures', not for arm64 only."
done
# A debug build's programs name their object files under target/debug/deps/ (for the debugger); a
# release build's never do. The start script and --kit-proofs check the same.
for executable in fabric-desktop fabric-broker; do
    LC_ALL=C grep -q -a -F '/target/debug/deps/' "$APP/Contents/MacOS/$executable" \
        || die "$executable names no object file under target/debug/deps/, so it is not a debug build; a kit carries the debug build only."
done
plist() {
    /usr/libexec/PlistBuddy -c "Print :$1" "$APP/Contents/Info.plist"
}
[ "$(plist CFBundleName)" = "Fabric Calendar" ] || die "the bundle's name is '$(plist CFBundleName)'."
[ "$(plist CFBundleIdentifier)" = "ai.paracels.fabric.calendar" ] || die "the bundle's identifier is '$(plist CFBundleIdentifier)'."
[ "$(plist LSMinimumSystemVersion)" = "15.0" ] || die "the bundle's minimum macOS version is '$(plist LSMinimumSystemVersion)'."
codesign --verify --deep --strict "$APP" || die "the bundle's signature does not verify."
signature=$(codesign -dv "$APP" 2>&1)
echo "$signature" | grep -q '^Signature=adhoc$' || die "the bundle is not signed ad hoc."
echo "$signature" | grep -q '^TeamIdentifier=not set$' || die "the bundle carries a team identifier; a kit carries an ad hoc debug build only."
# The rule files, by the listing rule of scripts/build-desktop.sh, against the bundle's checkout.
rules="$APP/Contents/Resources/isabelle"
for name in ROOT Fabric_Broker.thy; do
    [ -f "$rules/Fabric_Broker/$name" ] || die "the bundle has no rule file Contents/Resources/isabelle/Fabric_Broker/$name."
    cmp -s "$checkout/isabelle/Fabric_Broker/$name" "$rules/Fabric_Broker/$name" \
        || die "the bundle's Contents/Resources/isabelle/Fabric_Broker/$name differs from its checkout's isabelle/Fabric_Broker/$name."
done
for roots in "$rules/ROOTS" "$rules/Fabric_Broker/ROOTS"; do
    [ ! -e "$roots" ] || die "the bundle has a ROOTS file beside the rule files: $roots"
done
listing=$(CDPATH= cd -- "$rules" && find . -mindepth 1 | LC_ALL=C sort | tr '\n' ' ')
[ "$listing" = "./Fabric_Broker ./Fabric_Broker/Fabric_Broker.thy ./Fabric_Broker/ROOT " ] \
    || die "the bundle's Contents/Resources/isabelle must hold only Fabric_Broker/ROOT and Fabric_Broker/Fabric_Broker.thy; it holds: $listing"
links=$(find "$APP" -type l)
[ -z "$links" ] || die "the bundle holds symbolic links, which a kit does not carry: $(printf '%s\n' "$links" | tr '\n' ' ')"
empty=$(find "$APP" -type d -empty)
[ -z "$empty" ] || die "the bundle holds empty folders, which SHA256SUMS cannot list: $(printf '%s\n' "$empty" | tr '\n' ' ')"
cdhash() {
    codesign -dvvv "$APP/Contents/MacOS/$1" 2>&1 | sed -n 's/^CDHash=//p'
}
cdhash_host=$(cdhash fabric-desktop)
cdhash_broker=$(cdhash fabric-broker)
cdhash_bridge=$(cdhash fabric-mcp-bridge)
for value in "$cdhash_host" "$cdhash_broker" "$cdhash_bridge"; do
    [ -n "$value" ] || die "codesign -dvvv named no CDHash for one of the bundle's executables."
done
echo "ok: a debug build, built after commit $commit of a checkout with unmodified tracked files; arm64, ad hoc, the checkout's rule files"
# The kit's scripts and README come from this checkout, which may be at another commit.
scripts_commit=$(git -C "$ROOT" rev-parse HEAD)
scripts_state=unmodified
[ -z "$(git -C "$ROOT" status --porcelain --untracked-files=all -- scripts/install-isabelle.sh scripts/kit)" ] \
    || scripts_state="modified or untracked"

# 3. The archive.
[ -n "$archive" ] || archive="$ROOT/.tooling/isabelle/download/$ARCHIVE_NAME"
printf '%s\n' "[2/4] The Isabelle archive: $archive"
[ -f "$archive" ] || die "the archive $archive is not a file; name the pinned $ARCHIVE_NAME with --archive (this script never downloads)."
actual_bytes=$(wc -c <"$archive" | tr -d ' ')
[ "$actual_bytes" = "$ARCHIVE_BYTES" ] \
    || die "the archive $archive does not match the pinned $ISABELLE_VERSION archive: expected $ARCHIVE_BYTES bytes, found $actual_bytes."
actual_hash=$(shasum -a 256 "$archive" | awk '{print $1}')
[ "$actual_hash" = "$ARCHIVE_SHA256" ] \
    || die "the archive $archive does not match the pinned $ISABELLE_VERSION archive: expected SHA-256 $ARCHIVE_SHA256, found $actual_hash."
echo "ok: $ARCHIVE_BYTES bytes, SHA-256 $actual_hash"

# 4. The copy. From here on, a failure removes the kit folder this run made.
made=
finished=
cleanup() {
    if [ -n "$made" ] && [ -z "$finished" ]; then
        rm -rf "$OUT"
        printf '%s\n' "The unfinished kit folder $OUT was removed." >&2
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

printf '%s\n' "[3/4] The copy into $OUT"
mkdir "$OUT" || die "could not make $OUT."
made=1
cp -R "$APP" "$OUT/Fabric Calendar.app"
cp "$archive" "$OUT/$ARCHIVE_NAME"
cp "$INSTALLER" "$OUT/install-isabelle.sh"
cp "$KIT_SOURCES/start-fabric-calendar.sh" "$OUT/start-fabric-calendar.sh"
cp "$KIT_SOURCES/README.md" "$OUT/README.md"

utc() {
    date -u -r "$1" +%Y-%m-%dT%H:%M:%SZ
}
bundle_kb=$(du -sk "$OUT/Fabric Calendar.app" | awk '{print $1}')
cat >"$OUT/BUILD-INFO.txt" <<EOF
Fabric Calendar offline kit, made by scripts/pack-offline-kit.sh

Where the bundle comes from: observed, not stamped. Nothing in a bundle records the commit it was
built from. When this kit was packed, the bundle lay in a git checkout whose tracked files were
unmodified, at the commit below, and its host executable was not older than that commit. That is
all this file can say about it.

commit: $commit
commit time: $(utc "$commit_time")
host executable modified: $(utc "$host_time")
build: debug (the host and the broker name object files under target/debug/deps/)
cdhash fabric-desktop: $cdhash_host
cdhash fabric-broker: $cdhash_broker
cdhash fabric-mcp-bridge: $cdhash_bridge
packed: $(date -u +%Y-%m-%dT%H:%M:%SZ)
packed on: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion))
size of Fabric Calendar.app: $bundle_kb KB on disk
size of $ARCHIVE_NAME: $ARCHIVE_BYTES bytes
isabelle: $ISABELLE_VERSION
archive sha256: $ARCHIVE_SHA256
install-isabelle.sh, start-fabric-calendar.sh and README.md taken from a checkout at: $scripts_commit ($scripts_state there)

The build is a debug build with an ad hoc signature: Apple vouches for nothing in it. SHA256SUMS
lists every file of the kit but itself; check them with: shasum -a 256 -c SHA256SUMS
This file and SHA256SUMS are not signed: they show damage and mix-ups, not a deliberate change.
EOF

echo "[4/4] The checks of the copy"
codesign --verify --deep --strict "$OUT/Fabric Calendar.app" || die "the copied bundle's signature does not verify."
links=$(find "$OUT" -type l)
[ -z "$links" ] || die "the kit holds symbolic links: $(printf '%s\n' "$links" | tr '\n' ' ')"
quarantined=$(find "$OUT" -exec sh -c 'for f in "$@"; do if xattr -p com.apple.quarantine "$f" >/dev/null 2>&1; then printf "%s\n" "$f"; fi; done' sh {} +)
[ -z "$quarantined" ] \
    || die "these files of the kit carry the attribute com.apple.quarantine, which a kit must not carry from this Mac; remove it from the sources and pack again: $(printf '%s\n' "$quarantined" | tr '\n' ' ')"
# Every file but SHA256SUMS, relative to the kit folder, sorted bytewise. The archive's line takes
# the hash computed above, so the 1.7 GB are read once here and once by the check below.
files=$(CDPATH= cd -- "$OUT" && find . -type f ! -path ./SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort)
case "$files" in
    *\\*) die "a file name of the kit holds a backslash, which SHA256SUMS cannot list plainly." ;;
esac
while IFS= read -r file; do
    if [ "$file" = "$ARCHIVE_NAME" ]; then
        echo "$ARCHIVE_SHA256  $file"
    else
        (CDPATH= cd -- "$OUT" && shasum -a 256 "$file")
    fi
done >"$OUT/SHA256SUMS" <<EOF
$files
EOF
check=$(CDPATH= cd -- "$OUT" && shasum -a 256 -c SHA256SUMS 2>&1) \
    || die "the kit's files do not match SHA256SUMS: $(printf '%s\n' "$check" | grep -v ': OK$' | tr '\n' ' ')"
echo "ok: the signature verifies, no file carries com.apple.quarantine, and shasum -a 256 -c SHA256SUMS passes"

# A bundle copied through a FAT or exFAT volume can fail its signature check.
# The mount point is the rest of df's line after the capacity, so that one with a space is whole.
mount_point=$(df -P "$OUT" | sed -n '2s/^[^%]*%[[:space:]]*//p')
volume_type=$(mount | MOUNT_POINT="$mount_point" awk '{ key = " on " ENVIRON["MOUNT_POINT"] " ("; i = index($0, key); if (i) { rest = substr($0, i + length(key)); sub(/[,)].*/, "", rest); print rest } }' | head -n 1)
case "$volume_type" in
    msdos | exfat)
        printf '%s\n' "warning: $OUT is on a volume of type $volume_type; a bundle copied through such a volume can fail its signature check. Copy the kit to an APFS or HFS+ disk." >&2
        ;;
esac

finished=1
printf '%s\n' "The kit: $OUT"
echo "Its size: $(du -sh "$OUT" | awk '{print $1}')"
echo "Check it, here or on the other Mac, from the kit folder: shasum -a 256 -c SHA256SUMS"
echo "The full check, on this Mac only (it starts the application with practice data), from the checkout's"
echo "top folder: sh scripts/verify-desktop.sh --kit-proofs <the kit folder named above>"
