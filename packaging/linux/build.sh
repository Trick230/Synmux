#!/bin/bash
# Makes the Linux packages in build/package/linux/out: tar.gz, .deb, .rpm, pacman, AppImage and the AUR's PKGBUILD.
# Run it on Ubuntu 22.04: the packages need a glibc at least as new as that of the system that built them.
# Needs Rust, a C compiler, libxkbcommon-dev, libxkbcommon-x11-dev, curl and PowerShell (pwsh, for the licences).
set -euo pipefail
cd "$(dirname "$0")/../.."
here=packaging/linux
work=build/package/linux
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
name=Synmux-${version:?}-linux-x64
export SYNMUX_VERSION=$version

# file, sha256, address
fetch() {
    mkdir -p "$work/get"
    if ! echo "$2  $work/get/$1" | sha256sum -c --status 2>/dev/null; then
        curl -fsSL --retry 3 -o "$work/get/$1" "$3"
        echo "$2  $work/get/$1" | sha256sum -c --quiet
    fi
}
fetch nfpm.tar.gz 494554fc9105c0bcea5c5e8e6cb9b4ac155ff5b22f27501c9e9e8d8803ca1c15 \
    https://github.com/goreleaser/nfpm/releases/download/v2.49.2/nfpm_2.49.2_Linux_x86_64.tar.gz
fetch appimagetool ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 \
    https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
fetch runtime 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d \
    https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
chmod +x "$work/get/appimagetool"
tar -xzf "$work/get/nfpm.tar.gz" -C "$work/get" nfpm

cargo build --release --locked
target=${CARGO_TARGET_DIR:-target}/release

# only what an earlier run made: a folder that was used as the app holds settings or tools
dir=$work/$name
if [ -e "$dir/settings.txt" ] || [ -n "$(ls -A "$dir/tools" 2>/dev/null)" ]; then
    echo "$dir was used as the app: move it away first" >&2
    exit 1
fi
rm -rf "${work:?}/root" "${work:?}/AppDir" "${work:?}/out" "${work:?}/${name:?}"
mkdir -p "$work/out"

# what the packages have in /usr
usr=$work/root/usr
install -Dm755 -t "$usr/bin" "$target/synmux" "$target/synmux-cli"
install -Dm644 -t "$usr/share/applications" "$here/synmux.desktop"
install -Dm644 -t "$usr/share/icons/hicolor/scalable/apps" "$here/synmux.svg"
install -Dm644 -t "$usr/share/metainfo" "$here/io.github.trick230.synmux.metainfo.xml"
licenses=$usr/share/licenses/synmux
install -Dm644 LICENSE "$licenses/Synmux.txt"
pwsh -NoProfile -File packaging/notices.ps1 "$licenses"
chmod 644 "$licenses"/*

# the portable folder; the empty tools folder makes the app use it and no other
mkdir -p "$dir/tools" "$dir/share"
cp "$usr/bin/"* "$here/README.txt" "$dir/"
cp -r "$licenses" "$dir/licenses"
cp -r "$usr/share/applications" "$usr/share/icons" "$usr/share/metainfo" "$dir/share/"
tar -C "$work" --owner=0 --group=0 -czf "$work/out/$name.tar.gz" "$name"

# where Debian looks for the licence
install -Dm644 LICENSE "$usr/share/doc/synmux/copyright"
for kind in deb rpm archlinux; do
    "$work/get/nfpm" package --config "$here/nfpm.yaml" --packager "$kind" --target "$work/out/"
done

app=$work/AppDir
mkdir -p "$app/usr/lib/synmux"
cp -r "$usr" "$app/"
install -m755 "$here/AppRun" "$app/AppRun"
cp "$here/synmux.desktop" "$here/synmux.svg" "$app/"
ln -s synmux.svg "$app/.DirIcon"
for lib in libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb.so.1 libxcb-xkb.so.1 libXau.so.6 libXdmcp.so.6 libbsd.so.0 libmd.so.0; do
    cp -L "/usr/lib/x86_64-linux-gnu/$lib" "$app/usr/lib/synmux/"
done
for p in libxkbcommon0 libxkbcommon-x11-0 libxcb1 libxcb-xkb1 libxau6 libxdmcp6 libbsd0 libmd0; do
    install -Dm644 "/usr/share/doc/$p/copyright" "$app/usr/share/licenses/synmux/$p.txt"
done
ARCH=x86_64 "$work/get/appimagetool" --appimage-extract-and-run --no-appstream --runtime-file "$work/get/runtime" \
    "$app" "$work/out/Synmux-$version-x86_64.AppImage"

hash=$(sha256sum "$work/out/$name.tar.gz" | cut -d' ' -f1)
sed -e "s/@VERSION@/$version/" -e "s/@SHA256@/$hash/" packaging/aur/PKGBUILD.in > "$work/out/PKGBUILD"
cd "$work/out"
sha256sum [Ss]ynmux* > SHA256SUMS
ls -l
