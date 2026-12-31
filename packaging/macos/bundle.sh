#!/bin/bash
# Builds target/Milliways.app. With --install, also copies it to /Applications.
set -euo pipefail
cd "$(dirname "$0")/../.."

case "${1-}" in
    "" | --install) ;;
    *) echo "Usage: $0 [--install]" >&2; exit 2 ;;
esac

cargo build --release --locked
target=${CARGO_TARGET_DIR:-target}
version=$(cargo pkgid | sed 's/.*[#@]//')
app=$target/Milliways.app
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$work/milliways.iconset"
cp "$target/release/milliways" "$app/Contents/MacOS/"
sed "s/@VERSION@/$version/" packaging/macos/Info.plist > "$app/Contents/Info.plist"
cp LICENSE assets/fonts/*-OFL.txt "$app/Contents/Resources/"

sips -s format png packaging/icon.svg --out "$work/icon.png" > /dev/null
for size in 16 32 128 256 512; do
    sips -z $size $size "$work/icon.png" \
        --out "$work/milliways.iconset/icon_${size}x$size.png" > /dev/null
    sips -z $((size * 2)) $((size * 2)) "$work/icon.png" \
        --out "$work/milliways.iconset/icon_${size}x$size@2x.png" > /dev/null
done
iconutil -c icns "$work/milliways.iconset" -o "$app/Contents/Resources/milliways.icns"

codesign --force --sign - "$app"
echo "Built $app"

if [ "${1-}" = --install ]; then
    rm -rf /Applications/Milliways.app
    cp -R "$app" /Applications/
    echo "Installed /Applications/Milliways.app"
fi
