#!/bin/sh
# Build the Linux tarball: target/dist/wasabi-<version>-<arch>-linux.tar.gz
# WASABI_BIN packages a program that is already built (to try the packaging).
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
name=wasabi-$version-$(uname -m)-linux
dist=target/dist

sh packaging/ffmpeg.sh
if [ -z "${WASABI_BIN:-}" ]; then
    cargo build --release --locked
    WASABI_BIN=${CARGO_TARGET_DIR:-target}/release/wasabi
fi
# Put together outside target/, which may be on a drive without Unix permissions.
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
install -Dm755 "$WASABI_BIN" "$stage/$name/bin/wasabi"
install -Dm755 -t "$stage/$name/lib/wasabi" target/ffmpeg/ffmpeg target/ffmpeg/ffprobe
install -Dm755 packaging/install.sh "$stage/$name/lib/wasabi/uninstall.sh"
install -Dm644 packaging/wasabi.desktop "$stage/$name/share/applications/wasabi.desktop"
install -Dm644 assets/icon.svg "$stage/$name/share/icons/hicolor/scalable/apps/wasabi.svg"
install -Dm644 assets/icon.png "$stage/$name/share/icons/hicolor/128x128/apps/wasabi.png"
install -m755 packaging/install.sh "$stage/$name/install.sh"
install -m644 README.md LICENSE-MIT LICENSE-APACHE "$stage/$name/"
install -Dm644 -t "$stage/$name/licenses" \
    assets/Inter-LICENSE.txt assets/Lucide-LICENSE.txt target/ffmpeg/FFmpeg-LICENSE.txt
# The newest C library the programs ask for, which the installer checks.
objdump -T "$stage/$name/bin/wasabi" "$stage/$name/lib/wasabi/ffmpeg" "$stage/$name/lib/wasabi/ffprobe" |
    grep -o 'GLIBC_[0-9]*\.[0-9]*' | sed 's/GLIBC_//' | sort -t. -k1,1n -k2,2n | tail -n1 >"$stage/$name/GLIBC"
[ -s "$stage/$name/GLIBC" ] || { echo "Couldn't tell which C library is needed" >&2; exit 1; }
chmod 755 "$stage/$name"
mkdir -p "$dist"
tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$dist/$name.tar.gz" "$name"
# FFmpeg's licence asks that its source is offered with it.
cp target/ffmpeg/ffmpeg-*.tar.xz "$dist/"
# The same files unpacked, to install from right away.
rm -rf "${dist:?}/$name"
cp -R "$stage/$name" "$dist/"
echo "$dist/$name.tar.gz"
