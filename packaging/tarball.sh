#!/bin/sh
# Build the release tarball: target/dist/wasabi-<version>-<arch>-linux.tar.gz
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
name=wasabi-$version-$(uname -m)-linux
dist=target/dist

cargo build --release --locked
rm -rf "${dist:?}/$name"
install -Dm755 target/release/wasabi "$dist/$name/bin/wasabi"
install -Dm644 packaging/wasabi.desktop "$dist/$name/share/applications/wasabi.desktop"
install -Dm644 assets/icon.svg "$dist/$name/share/icons/hicolor/scalable/apps/wasabi.svg"
install -Dm644 assets/icon.png "$dist/$name/share/icons/hicolor/128x128/apps/wasabi.png"
install -m755 packaging/install.sh "$dist/$name/install.sh"
install -m644 README.md LICENSE-MIT LICENSE-APACHE "$dist/$name/"
install -Dm644 -t "$dist/$name/licenses" assets/Inter-LICENSE.txt assets/Lucide-LICENSE.txt
tar -C "$dist" --owner=0 --group=0 --numeric-owner -czf "$dist/$name.tar.gz" "$name"
(cd "$dist" && sha256sum "$name.tar.gz" >"$name.tar.gz.sha256")
echo "$dist/$name.tar.gz"
