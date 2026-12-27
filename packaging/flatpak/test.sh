#!/bin/bash
# Tests the installed Flatpak as a normal user: test.sh TOOLS OUT. It converts a clip with the tools of the archive
# TOOLS and opens the window on a virtual screen; its picture goes to OUT.
set -euo pipefail
id=io.github.trick230.synmux
place=$HOME/.var/app/$id/data/synmux/tools
mkdir -p "$place" work
tar -xf "$1" -C "$place"
out=$(readlink -f "$2")
cd work
ffmpeg=$(find "$place" -name ffmpeg -type f | head -1)
printf 'video=x264\naudio=copy\n' > settings.txt

# shellcheck disable=SC2016
flatpak run --command=sh "$id" -c 'for p in curl tar gzip xz unzip; do command -v $p || echo "no $p"; done'
"$ffmpeg" -v error -f lavfi -i testsrc2=s=320x240:d=2 -f lavfi -i sine=d=2 -c:v ffv1 -c:a flac clip.mkv
flatpak run --command=synmux-cli --env=SYNMUX_SETTINGS="$PWD/settings.txt" "$id" -q -o "$PWD/out" "$PWD/clip.mkv"
"$ffmpeg" -hide_banner -i "$(find out -name '*.mkv')" -f null - 2>&1 | grep -E 'Video: h264|frame= *50' | sort -u

# drawn PICTURE COMMAND...: waits until the screen of :9, taken with ffmpeg by COMMAND, is not black.
drawn() {
    local picture=$1 light; shift
    for _ in $(seq 30); do
        sleep 1
        "$@" -v error -f x11grab -video_size 1280x900 -i :9 -frames:v 1 -y "$picture" || continue
        light=$("$@" -v error -i "$picture" -vf scale=1:1:flags=area,format=gray -f rawvideo - | od -An -tu1)
        [ "${light:-0}" -lt 20 ] || return 0
    done
    echo "the window stayed black"
    return 1
}
Xvfb :9 -screen 0 1280x900x24 -ac >/dev/null 2>&1 &
sleep 2
export DISPLAY=:9
dbus-run-session flatpak run --env=SYNMUX_SCHEME=light "$id" >window.log 2>&1 &
black=
drawn "$out/flatpak.png" "$ffmpeg" || black=1
tail -20 window.log
xwininfo -root -tree | grep '"Synmux'
[ -z "$black" ]
flatpak kill "$id"
echo "== passed"
