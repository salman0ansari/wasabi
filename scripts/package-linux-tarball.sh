#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repository_dir=$(cd -- "$script_dir/.." && pwd)
version=$(tr -d '[:space:]' < "$repository_dir/VERSION")
target=${WASABI_TARGET:-x86_64-unknown-linux-gnu}

if [[ "$target" != "x86_64-unknown-linux-gnu" ]]; then
    echo "unsupported release target: $target" >&2
    exit 1
fi

binary=${WASABI_BINARY:-"$repository_dir/apps/desktop/target/$target/release/wasabi-desktop"}
if [[ ! -x "$binary" ]]; then
    cargo build \
        --locked \
        --release \
        --target "$target" \
        --manifest-path "$repository_dir/apps/desktop/Cargo.toml"
fi

dist_dir="$repository_dir/dist"
archive_name="wasabi-$version-linux-x86_64"
temporary_dir=$(mktemp -d)
trap 'rm -rf -- "$temporary_dir"' EXIT
stage="$temporary_dir/$archive_name"

install -Dm755 "$binary" "$stage/bin/wasabi-desktop"
install -Dm644 "$repository_dir/packaging/linux/wasabi.desktop" \
    "$stage/share/applications/wasabi.desktop"
install -Dm755 "$repository_dir/packaging/linux/install.sh" "$stage/install.sh"
install -Dm644 "$repository_dir/LICENSE" "$stage/LICENSE"
install -Dm644 "$repository_dir/README.md" "$stage/README.md"
install -Dm644 "$repository_dir/docs/BETA.md" "$stage/BETA.md"

mkdir -p -- "$dist_dir"
tar -C "$temporary_dir" -czf "$dist_dir/$archive_name.tar.gz" "$archive_name"
(
    cd -- "$dist_dir"
    sha256sum "$archive_name.tar.gz" > "$archive_name.tar.gz.sha256"
)

echo "Created dist/$archive_name.tar.gz"
echo "Created dist/$archive_name.tar.gz.sha256"
