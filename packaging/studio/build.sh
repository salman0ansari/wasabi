#!/usr/bin/env bash
# Build a deterministic Linux bundle from the isolated, locked Studio workspace.
set -euo pipefail
umask 022

fail() { printf 'Wasabi Studio: %s\n' "$*" >&2; exit 1; }
(($# == 1)) || fail "usage: $0 OUTPUT_DIRECTORY"
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || fail "this bundle requires a Linux x86_64 build host"
[[ -d $1 ]] || fail "output directory does not exist"
out=$(realpath -e -- "$1")
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(cd -- "$script_dir/../.." && pwd -P)
crate=$repo/apps/studio
version=$(sed -nE 's/^version *= *"([0-9][0-9a-zA-Z.+-]*)"$/\1/p' "$crate/Cargo.toml")
[[ $version =~ ^[0-9][0-9a-zA-Z.+-]*$ ]] || fail "could not determine the Studio crate version"
name=wasabi-studio-$version-linux-x86_64
[[ ! -e $out/$name.tar.gz && ! -L $out/$name.tar.gz && ! -e $out/$name.tar.gz.sha256 && ! -L $out/$name.tar.gz.sha256 ]] \
    || fail "archive or checksum already exists in $out"

stage=$(mktemp -d -- "$out/.wasabi-studio-package.XXXXXXXX")
trap 'find "$stage" -depth -delete' EXIT
target=${CARGO_TARGET_DIR:-$repo/target}
target=$(realpath -m -- "$target")

cd -- "$repo"
cargo build --manifest-path "$repo/Cargo.toml" --locked --offline --release \
    --target x86_64-unknown-linux-gnu --target-dir "$target" --bin wasabi-studio
binary=$target/x86_64-unknown-linux-gnu/release/wasabi-studio
mkdir -- "$stage/$name"
install -m 0755 -- "$binary" "$stage/$name/wasabi-studio"
install -m 0755 -- "$script_dir/setup.sh" "$stage/$name/setup.sh"
install -m 0644 -- "$script_dir/wasabi-studio.desktop" "$script_dir/wasabi-studio.svg" "$repo/LICENSE" "$stage/$name/"

# Distribute the complete licenses alongside the fonts and icons embedded
# in the binary; the root application license does not replace them.
ui_assets="$crate/assets/ui"
(
    printf 'Wasabi Studio bundled UI asset notices\n\n'
    cat -- "$ui_assets/SOURCES.tsv"
    printf '\nInter font license\n\n'
    cat -- "$ui_assets/fonts/LICENSE.txt"
    printf '\nLucide icon license and notices\n\n'
    cat -- "$ui_assets/icons/LICENSE.txt"
) > "$stage/$name/THIRD-PARTY-NOTICES.txt"

(
    cd -- "$stage"
    LC_ALL=C tar --sort=name --format=gnu --mtime='@0' --owner=0 --group=0 --numeric-owner \
        -cf - -- "$name" | gzip -n > "$name.tar.gz"
    sha256sum -- "$name.tar.gz" > "$name.tar.gz.sha256"
)
# Use hard links (same filesystem) to keep raced pre-existing outputs intact.
ln -T -- "$stage/$name.tar.gz" "$out/$name.tar.gz"
if ! ln -T -- "$stage/$name.tar.gz.sha256" "$out/$name.tar.gz.sha256"; then
    unlink -- "$out/$name.tar.gz"
    exit 1
fi
printf '%s\n%s\n' "$out/$name.tar.gz" "$out/$name.tar.gz.sha256"
