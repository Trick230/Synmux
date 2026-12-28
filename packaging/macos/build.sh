#!/bin/bash
# Makes Synmux.app and its disk image in build/package/macos/out, on a Mac with Apple silicon. The signature is an
# ad hoc one. Needs Rust, Xcode's command line tools, rsvg-convert (librsvg) and PowerShell (pwsh, for the licences).
set -euo pipefail
cd "$(dirname "$0")/../.."
here=packaging/macos
work=build/package/macos
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
name=Synmux-${version:?}-macos-arm64
export MACOSX_DEPLOYMENT_TARGET=15.0

cargo build --release --locked
target=${CARGO_TARGET_DIR:-target}/release

rm -rf "${work:?}/Synmux.app" "${work:?}/synmux.iconset" "${work:?}/dmg" "${work:?}/out"
mkdir -p "$work/out"

app=$work/Synmux.app
licenses=$app/Contents/Resources/licenses
mkdir -p "$app/Contents/MacOS" "$licenses"
cp "$target/synmux" "$target/synmux-cli" "$app/Contents/MacOS/"
sed "s/@VERSION@/$version/" "$here/Info.plist" > "$app/Contents/Info.plist"

icons=$work/synmux.iconset
mkdir "$icons"
for size in 16 32 128 256 512; do
    rsvg-convert -w "$size" -h "$size" -o "$icons/icon_${size}x$size.png" packaging/linux/synmux.svg
    rsvg-convert -w $((size * 2)) -h $((size * 2)) -o "$icons/icon_${size}x$size@2x.png" packaging/linux/synmux.svg
done
iconutil -c icns -o "$app/Contents/Resources/synmux.icns" "$icons"

cp LICENSE "$licenses/Synmux.txt"
pwsh -NoProfile -File packaging/notices.ps1 "$licenses" aarch64-apple-darwin

# the program inside first: the app's signature covers it
codesign --force --sign - "$app/Contents/MacOS/synmux-cli"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"

stage=$work/dmg
mkdir "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
cp "$here/README.txt" "$stage/"
# hdiutil says "Resource busy" at times
tries=0
until hdiutil create -volname Synmux -srcfolder "$stage" -ov -format ULFO "$work/out/$name.dmg"; do
    tries=$((tries + 1))
    [ "$tries" -lt 5 ] || exit 1
    sleep 5
done

cd "$work/out"
shasum -a 256 Synmux* > SHA256SUMS
ls -l
