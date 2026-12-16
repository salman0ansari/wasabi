#!/usr/bin/env bash
# Build the Linux bundle from two independently locked workspaces.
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
companion=$repo/apps/studio-whatsapp-session
helper=wasabi-studio-whatsapp-session
triple=x86_64-unknown-linux-gnu
studio_features=()
case ${WASABI_STUDIO_VOICE_PLAYBACK:-0} in
    0) ;;
    1)
        command -v pkg-config >/dev/null && pkg-config --exists alsa \
            || fail "audio-enabled builds need pkg-config and ALSA development files (libasound2-dev / alsa-lib)"
        studio_features+=(--features voice-playback)
        ;;
    *) fail "WASABI_STUDIO_VOICE_PLAYBACK must be 0 or 1" ;;
esac
sdk_pin=e198b99849fd67638107e724153962e1a2174876
grep -Fq -- "rev = \"$sdk_pin\"" "$companion/Cargo.toml" \
    || fail "update the bundled upstream notices with the WhatsApp SDK pin"
version=$(sed -nE 's/^version *= *"([0-9][0-9a-zA-Z.+-]*)"$/\1/p' "$crate/Cargo.toml")
[[ $version =~ ^[0-9][0-9a-zA-Z.+-]*$ ]] || fail "could not determine the Studio crate version"
name=wasabi-studio-$version-linux-x86_64
[[ ! -e $out/$name.tar.gz && ! -L $out/$name.tar.gz && ! -e $out/$name.tar.gz.sha256 && ! -L $out/$name.tar.gz.sha256 ]] \
    || fail "archive or checksum already exists in $out"

stage=$(mktemp -d -- "$out/.wasabi-studio-package.XXXXXXXX")
trap 'find "$stage" -depth -delete' EXIT
target=${CARGO_TARGET_DIR:-$repo/target}
target=$(realpath -m -- "$target")

# Keep the SDK's bundled SQLite and Studio's SQLite out of the same
# dependency graph and process. Reserve these target dirs for this recipe.
mkdir -p -- "$target"
exec {build_lock}<"$target"
flock -x "$build_lock"
cd -- "$repo"
mkdir -- "$stage/$name"
worker_target=$target/whatsapp-companion-bundle
studio_target=$target/studio-bundle
cargo build --manifest-path "$companion/Cargo.toml" --locked --offline --release \
    --target "$triple" --target-dir "$worker_target" --bin "$helper"
install -m 0755 -- "$worker_target/$triple/release/$helper" "$stage/$name/$helper"
worker_bytes=$(stat -c %s -- "$stage/$name/$helper")
((worker_bytes >= 64 && worker_bytes <= 128 * 1024 * 1024)) || fail "bundled companion exceeds its accepted executable size"
hash=$(sha256sum < "$stage/$name/$helper")
WASABI_STUDIO_COMPANION_SHA256=${hash%% *} cargo build --manifest-path "$repo/Cargo.toml" --locked --offline --release \
    --target "$triple" --target-dir "$studio_target" "${studio_features[@]}" --bin wasabi-studio
install -m 0755 -- "$studio_target/$triple/release/wasabi-studio" "$stage/$name/wasabi-studio"
exec {build_lock}<&-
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
    printf '\nwhatsapp-rust SDK (https://github.com/oxidezap/whatsapp-rust, %s)\n\n' "$sdk_pin"
    cat -- "$script_dir/licenses/WHATSAPP-RUST-MIT.txt"
    printf '\nwaproto: retained Buffa notice and Apache license\n\n'
    cat -- "$script_dir/licenses/WAPROTO-NOTICE.txt" "$script_dir/licenses/BUFFA-APACHE-2.0.txt"
    printf '\nwacore/libsignal: retained curve BSD license\n\n'
    cat -- "$script_dir/licenses/CURVE-BSD-3-CLAUSE.txt"
    if (( ${#studio_features[@]} )); then
        printf '\nOptional Linux voice playback\n\n'
        cat -- "$script_dir/licenses/OPTIONAL-AUDIO-NOTICES.txt"
    fi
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
