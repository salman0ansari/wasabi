#!/usr/bin/env bash
set -euo pipefail

package_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
prefix=${PREFIX:-"$HOME/.local"}

install -Dm755 "$package_dir/bin/wasabi-desktop" "$prefix/bin/wasabi-desktop"
install -Dm644 "$package_dir/share/applications/wasabi.desktop" \
    "$prefix/share/applications/wasabi.desktop"
install -Dm644 "$package_dir/LICENSE" "$prefix/share/licenses/wasabi/LICENSE"

echo "Installed Wasabi to $prefix"
echo "Ensure $prefix/bin is on PATH, then run: wasabi-desktop"
