#!/bin/bash
# Closes the window while it converts, on a Mac of the CI: test-close.sh SYNMUX OUT, with a build that has the
# "drive" feature and Homebrew's ffmpeg, mkvtoolnix and x264. The app must end by itself and leave no encoder and no
# temporary folder behind. The log and a picture of the run go to OUT.
set -euo pipefail
synmux=$(readlink -f "$1")
mkdir -p "$2"
out=$(cd "$2" && pwd)
work=$(mktemp -d)
fail() { echo "$*" >&2; exit 1; }
# a job's temporary folder, beside its result or in TMPDIR
temps() { find "$work" -name '.synmux-*'; }

cd "$work"
mkdir tmp
# slow enough to be far from its end when the window is closed
printf 'video=x264\naudio=copy\nx264.preset=placebo\n' > settings.txt
ffmpeg -v error -f lavfi -i testsrc2=s=1280x720:d=120 -f lavfi -i sine=d=120 -c:v ffv1 -c:a flac clip.mkv

TMPDIR=$work/tmp SYNMUX_SETTINGS=$work/settings.txt SYNMUX_ADD=$work/clip.mkv SYNMUX_AUTOSTART=1 \
    SYNMUX_DRIVE='wait:30000;close' "$synmux" >"$out/close.log" 2>&1 &
pid=$!
start=$SECONDS
trap 'kill "$pid" 2>/dev/null || true; cat "$out/close.log"' EXIT

encoding=
for _ in $(seq 25); do
    sleep 1
    # both: the window also asks x264 for its version
    if pgrep -x x264 >/dev/null && [ -n "$(temps)" ]; then
        encoding=1
        break
    fi
done
[ -n "$encoding" ] || fail "no encoder with a temporary folder seen"
screencapture -x "$out/encoding.png" || true
while [ $((SECONDS - start)) -lt 26 ]; do
    pgrep -x x264 >/dev/null || fail "the run ended before the close"
    sleep 1
done

# the close comes 30 s after the start; the app then waits up to 10 s for the run
for _ in $(seq 60); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 1
done
if kill -0 "$pid" 2>/dev/null; then
    fail "the app did not end after the close"
fi
wait "$pid" || fail "the app ended with an error"
for program in x264 ffmpeg; do
    if pgrep -x "$program" >/dev/null; then
        fail "$program is still running"
    fi
done
[ -z "$(temps)" ] || fail "left behind: $(temps)"
echo "== passed"
