#!/bin/bash
# Tests the disk image on a Mac of the CI: test.sh DMG OUT. It puts the app in /Applications, converts a clip with
# Homebrew's ffmpeg, mkvtoolnix and x264, opens the window (the picture goes to OUT) and quits it.
set -euo pipefail
dmg=$(readlink -f "$1")
mkdir -p "$2"
out=$(cd "$2" && pwd)
work=$(mktemp -d)
app=/Applications/Synmux.app
cli=$app/Contents/MacOS/synmux-cli
settings="$HOME/Library/Application Support/Synmux/settings.txt"
fail() { echo "$*" >&2; exit 1; }

mkdir "$work/dmg"
hdiutil attach "$dmg" -nobrowse -readonly -mountpoint "$work/dmg"
ditto "$work/dmg/Synmux.app" "$app"
hdiutil detach "$work/dmg"

codesign --verify --deep --strict "$app"
for program in "$app/Contents/MacOS/synmux" "$cli"; do
    [ "$(lipo -archs "$program")" = arm64 ] || fail "$program is not arm64"
    [ "$(vtool -show-build "$program" | awk '$1 == "minos" { print $2 }')" = 15.0 ] || fail "$program is not for macOS 15.0"
    otool -L "$program"
    if otool -L "$program" | tail -n +2 | awk '{ print $1 }' | grep -vE '^(/usr/lib/|/System/)'; then
        fail "$program needs more than the system has"
    fi
done

# the PATH of a program the Finder starts: Synmux has to find Homebrew's tools itself
finder=/usr/bin:/bin:/usr/sbin:/sbin
env PATH=$finder "$cli" --version
cd "$work"
printf 'video=x264\naudio=copy\n' > settings.txt
ffmpeg -v error -f lavfi -i testsrc2=s=320x240:d=2 -f lavfi -i sine=d=2 -c:v ffv1 -c:a flac clip.mkv
env PATH=$finder SYNMUX_SETTINGS="$work/settings.txt" "$cli" -q -o "$work/out" clip.mkv
ffmpeg -hide_banner -i "$(find out -name '*.mkv')" -f null - 2>&1 | grep -E 'Video: h264|frame= *50' | sort -u

open "$app"
pid=
for _ in $(seq 30); do
    sleep 1
    pid=$(pgrep -x synmux) && break
done
[ -n "$pid" ] || fail "the app did not start"
trap 'pkill -x synmux || true' EXIT

# prints how many windows are on screen, how many of them are the app's, and the number of its first one
cat > windows.swift <<'EOF'
import CoreGraphics
import Foundation
let pid = Int(CommandLine.arguments[1])!
let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
let mine = list.filter { $0[kCGWindowOwnerPID as String] as? Int == pid && $0[kCGWindowLayer as String] as? Int == 0 }
print(list.count, mine.count, mine.first?[kCGWindowNumber as String] as? Int ?? 0)
EOF
all=0 mine=0 id=0
for _ in $(seq 30); do
    windows=$(swift windows.swift "$pid") || fail "windows.swift failed"
    read -r all mine id <<< "$windows"
    [ "$mine" = 0 ] || break
    sleep 1
done

# the app's window alone: the desktop around it is never black
only=()
if [ "$all" = 0 ]; then
    echo "the windows cannot be listed here: not checked that the app has one"
else
    [ "$mine" != 0 ] || fail "the app has no window"
    only=(-o -l "$id")
fi
light=0
for _ in $(seq 30); do
    sleep 1
    screencapture -x ${only[@]+"${only[@]}"} "$out/window.png" || continue
    light=$(ffmpeg -v error -i "$out/window.png" -vf scale=1:1:flags=area,format=gray -f rawvideo - | od -An -tu1)
    [ "${light:-0}" -lt 20 ] || break
done
[ "${light:-0}" -ge 20 ] || fail "the window stayed black"
kill -0 "$pid" || fail "the app ended by itself"

if ! osascript -e 'tell application id "io.github.trick230.synmux" to quit'; then
    echo "Apple events are not allowed here: quitting with SIGTERM"
    kill "$pid"
fi
for _ in $(seq 15); do
    pgrep -x synmux >/dev/null || break
    sleep 1
done
if pgrep -x synmux >/dev/null; then
    fail "the app did not quit"
fi

# nothing was written into the app
codesign --verify --deep --strict "$app"
[ -f "$settings" ] || fail "no settings in $settings"
echo "== passed"
