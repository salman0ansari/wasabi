#!/bin/sh
# Build the release tarball: target/dist/wasabi-<version>-<arch>-linux.tar.gz
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
name=wasabi-$version-$(uname -m)-linux
dist=target/dist

sh packaging/ffmpeg.sh
cargo build --release --locked
# Put together outside target/, which may be on a drive without Unix permissions.
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
install -Dm755 target/release/wasabi "$stage/$name/bin/wasabi"
install -Dm755 -t "$stage/$name/lib/wasabi" target/ffmpeg/ffmpeg target/ffmpeg/ffprobe
install -Dm644 packaging/wasabi.desktop "$stage/$name/share/applications/wasabi.desktop"
install -Dm644 assets/icon.svg "$stage/$name/share/icons/hicolor/scalable/apps/wasabi.svg"
install -Dm644 assets/icon.png "$stage/$name/share/icons/hicolor/128x128/apps/wasabi.png"
install -m755 packaging/install.sh "$stage/$name/install.sh"
install -m644 README.md LICENSE-MIT LICENSE-APACHE "$stage/$name/"
install -Dm644 -t "$stage/$name/licenses" \
    assets/Inter-LICENSE.txt assets/Lucide-LICENSE.txt target/ffmpeg/FFmpeg-LICENSE.txt
chmod 755 "$stage/$name"
mkdir -p "$dist"
tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$dist/$name.tar.gz" "$name"
(cd "$dist" && sha256sum "$name.tar.gz" >"$name.tar.gz.sha256")
# FFmpeg's licence asks that its source is offered with it.
cp target/ffmpeg/ffmpeg-*.tar.xz "$dist/"
# The same files unpacked, to install from right away.
rm -rf "${dist:?}/$name"
cp -r "$stage/$name" "$dist/"
echo "$dist/$name.tar.gz"
