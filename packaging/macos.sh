#!/bin/sh
# Build the macOS downloads in target/dist: wasabi.app as a .dmg and a .tar.gz,
# for the processor this runs on. Needs rsvg-convert (brew install librsvg).
# WASABI_BIN packages a program that is already built (to try the packaging).
#
# The app is signed ad hoc, which needs no account, but macOS still doesn't
# know who made it. A paid Developer ID signature with notarisation would need
# the hardened runtime, and with it these entitlements:
#   com.apple.security.device.audio-input   voice notes and calls
#   com.apple.security.device.camera        video calls
#   com.apple.security.cs.allow-jit         plugins are compiled as they load
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
case $(uname -m) in
arm64) arch=aarch64 ;;
*) arch=$(uname -m) ;;
esac
name=wasabi-$version-$arch-macos
dist=target/dist
# The oldest macOS Rune's Metal drawing runs on.
MACOSX_DEPLOYMENT_TARGET=13.0
export MACOSX_DEPLOYMENT_TARGET

sh packaging/ffmpeg.sh
if [ -z "${WASABI_BIN:-}" ]; then
    cargo build --release --locked
    WASABI_BIN=${CARGO_TARGET_DIR:-target}/release/wasabi
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app=$stage/wasabi.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/licenses" "$stage/icon.iconset"
cp "$WASABI_BIN" "$app/Contents/MacOS/wasabi"
cp target/ffmpeg/ffmpeg target/ffmpeg/ffprobe "$app/Contents/Resources/"
chmod 755 "$app/Contents/MacOS/wasabi" "$app/Contents/Resources/ffmpeg" "$app/Contents/Resources/ffprobe"
cp LICENSE-MIT LICENSE-APACHE assets/Inter-LICENSE.txt assets/Lucide-LICENSE.txt \
    target/ffmpeg/FFmpeg-LICENSE.txt "$app/Contents/Resources/licenses/"
for size in 16 32 128 256 512; do
    rsvg-convert -w $size -h $size assets/icon.svg -o "$stage/icon.iconset/icon_${size}x$size.png"
    rsvg-convert -w $((size * 2)) -h $((size * 2)) assets/icon.svg \
        -o "$stage/icon.iconset/icon_${size}x$size@2x.png"
done
iconutil -c icns "$stage/icon.iconset" -o "$app/Contents/Resources/wasabi.icns"
sed "s/@VERSION@/$version/g" packaging/Info.plist >"$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

# The programs inside first, then the app, which covers them.
codesign --force -s - "$app/Contents/Resources/ffmpeg" "$app/Contents/Resources/ffprobe"
codesign --force -s - "$app"
codesign --verify --deep --strict "$app"

mkdir -p "$dist"
tar -C "$stage" -czf "$dist/$name.tar.gz" wasabi.app
mkdir "$stage/dmg"
cp -R "$app" "$stage/dmg/"
ln -s /Applications "$stage/dmg/Applications"
# hdiutil now and then finds the folder busy.
for try in 1 2 3; do
    hdiutil create -quiet -ov -volname wasabi -srcfolder "$stage/dmg" -format UDZO "$dist/$name.dmg" && break
    [ "$try" != 3 ] || exit 1
    sleep 10
done
# FFmpeg's licence asks that its source is offered with it.
cp target/ffmpeg/ffmpeg-*.tar.xz "$dist/"
echo "$dist/$name.tar.gz"
echo "$dist/$name.dmg"
