#!/bin/bash
# Tests one package in a clean container, as root: test.sh FILE TOOLS OUT. It installs the package, opens the window on
# a virtual screen (the picture goes to OUT), converts a clip as a normal user with the tools of the archive TOOLS, and
# uninstalls it. A package's own needs are left to the package.
set -euo pipefail
file=$(readlink -f "$1") tools=$(readlink -f "$2") out=$(readlink -f "$3")
# shellcheck disable=SC1091
. /etc/os-release
echo "== $PRETTY_NAME: $(basename "$file")"
quiet() { "$@" >/tmp/log 2>&1 || { tail -40 /tmp/log; return 1; }; }

# the portable ones say what they need; the AppImage has keyboard libraries of its own for systems without them
portable='' folder=''
case $file in *.AppImage) portable=1 ;; *.tar.gz) portable=1 folder=1 ;; esac
case $ID in
    ubuntu | debian)
        export DEBIAN_FRONTEND=noninteractive
        quiet apt-get update
        [ -n "$portable" ] || quiet apt-get install -y --no-install-recommends "$file"
        quiet apt-get install -y --no-install-recommends xvfb x11-utils mesa-vulkan-drivers libegl1 libgl1-mesa-dri fonts-dejavu-core procps \
            ${portable:+libvulkan1 libfontconfig1 curl xz-utils} ${folder:+libxkbcommon0 libxkbcommon-x11-0}
        remove=(apt-get purge -y synmux) ;;
    fedora)
        [ -n "$portable" ] || quiet dnf install -y --setopt=install_weak_deps=False "$file"
        quiet dnf install -y --setopt=install_weak_deps=False xorg-x11-server-Xvfb xwininfo mesa-vulkan-drivers dejavu-sans-fonts tar util-linux \
            procps-ng findutils ${portable:+vulkan-loader fontconfig} ${folder:+libxkbcommon libxkbcommon-x11}
        remove=(dnf remove -y synmux) ;;
    opensuse*)
        [ -n "$portable" ] || quiet zypper -n --no-gpg-checks install --no-recommends --allow-unsigned-rpm "$file"
        quiet zypper -n install --no-recommends xorg-x11-server-Xvfb xwininfo libvulkan_lvp dejavu-fonts tar gzip util-linux shadow \
            procps findutils ${portable:+libvulkan1 fontconfig} ${folder:+libxkbcommon0 libxkbcommon-x11-0}
        remove=(zypper -n remove synmux) ;;
    arch)
        quiet pacman -Syu --noconfirm
        [ -n "$portable" ] || quiet pacman -U --noconfirm "$file"
        quiet pacman -S --noconfirm --needed xorg-server-xvfb xorg-xwininfo vulkan-swrast ttf-dejavu procps-ng ${portable:+vulkan-icd-loader fontconfig}
        remove=(pacman -R --noconfirm "$(basename "$file" | grep -q -- -bin- && echo synmux-bin || echo synmux)") ;;
    *) echo "unknown system: $ID" >&2; exit 1 ;;
esac

useradd -m tester
home=/home/tester
place=$home/.local/share/synmux/tools
case $file in
    *.tar.gz)
        tar -xzf "$file" -C "$home"
        app=$(echo "$home"/Synmux-*)
        window=("$app/synmux") cli=("$app/synmux-cli") place=$app/tools ;;
    *.AppImage)
        # no FUSE in a container
        cp "$file" "$home/Synmux.AppImage"
        chmod +x "$home/Synmux.AppImage"
        window=("$home/Synmux.AppImage" --appimage-extract-and-run) cli=("${window[@]}" --cli) ;;
    *) window=(synmux) cli=(synmux-cli) ;;
esac
mkdir -p "$place" "$home/work"
tar -xf "$tools" -C "$place"
printf 'video=x264\naudio=copy\n' > "$home/work/settings.txt"
chown -R tester "$home"
as_user() { runuser -u tester -- env HOME="$home" "$@"; }
ffmpeg=$(find "$place" -name ffmpeg -type f | head -1)

as_user "${cli[@]}" --version
cd "$home/work"
as_user "$ffmpeg" -v error -f lavfi -i testsrc2=s=320x240:d=2 -f lavfi -i sine=d=2 -c:v ffv1 -c:a flac clip.mkv
as_user SYNMUX_SETTINGS="$home/work/settings.txt" "${cli[@]}" -q -o "$home/work/out" clip.mkv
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
as_user DISPLAY=:9 SYNMUX_SCHEME=light "${window[@]}" >/tmp/window.log 2>&1 &
black=
drawn /tmp/window.png as_user DISPLAY=:9 "$ffmpeg" || black=1
name=$ID-${VERSION_ID:-rolling}-$(basename "$file")
cp /tmp/window.png "$out/$name.png" || true
tail -20 /tmp/window.log
DISPLAY=:9 xwininfo -root -tree | grep '"Synmux'
[ -z "$black" ]
echo "drawn with $(as_user grep -oE 'libvulkan_lvp|libEGL_mesa' "/proc/$(pgrep -x synmux)/maps" | sort -u | tr '\n' ' ')"
[ -n "$folder" ] || [ -e "$home/.config/synmux/settings.txt" ] || echo "no settings saved yet"
pkill -x synmux
wait %2 || true

if [ -z "$portable" ]; then
    quiet "${remove[@]}"
    if ls -d /usr/bin/synmux* /usr/share/applications/synmux.desktop /usr/share/licenses/synmux* 2>/dev/null; then
        echo "left behind"
        exit 1
    fi
fi
echo "== passed"
