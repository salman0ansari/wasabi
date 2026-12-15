#!/usr/bin/env bash
# Install or remove the Studio bundle for the current user, never the system.
set -euo pipefail
umask 022

fail() { printf 'Wasabi Studio: %s\n' "$*" >&2; exit 1; }
(($# == 1)) && [[ $1 == install || $1 == uninstall ]] || fail "usage: $0 install|uninstall"
((EUID != 0)) || fail "run as your own user, not root"
[[ ${HOME:-} == /* && -d $HOME && -O $HOME && $HOME != *[[:cntrl:]]* ]] || fail "HOME must be an owned, absolute directory"
home=$(realpath -e -- "$HOME")
[[ $home != / && $home != *[[:cntrl:]]* ]] || fail "invalid HOME"

# Validate lexical and actual paths so no symlink can redirect a destination.
# A deliberate custom absolute XDG data path inside this home is supported.
bin=$home/.local/bin/wasabi-studio
data=${XDG_DATA_HOME:-$home/.local/share}
[[ $data == /* && $data != *[[:cntrl:]]* ]] || fail "XDG_DATA_HOME must be an absolute path"
data=$(realpath -ms -- "$data")
desktop=$data/applications/wasabi-studio.desktop
icon=$data/icons/hicolor/scalable/apps/wasabi-studio.svg
manifest=$data/wasabi-studio/install.sha256
targets=("$bin" "$desktop" "$icon")

for path in "${targets[@]}" "$manifest"; do
    [[ $path == "$home/"* && $path == "$(realpath -m -- "$path")" && ! -L $path ]] \
        || fail "destination leaves HOME or uses a symlink: $path"
    [[ ! -e $path || ( -f $path && -O $path ) ]] \
        || fail "destination is not a user-owned regular file: $path"
done

digest() { local output; output=$(sha256sum < "$1"); printf '%s\n' "${output%% *}"; }
existing=()
if [[ -f $manifest ]]; then
    mapfile -t existing < "$manifest"
    (("${#existing[@]}" == "${#targets[@]}")) || fail "invalid install record: $manifest"
    for i in "${!targets[@]}"; do
        [[ ${existing[i]} =~ ^[0-9a-f]{64}$ ]] || fail "invalid install record: $manifest"
    done
fi
for i in "${!targets[@]}"; do
    path=${targets[i]}
    if [[ -f $path && $(digest "$path") != "${existing[i]:-}" ]]; then
        fail "refusing to replace or remove an unowned or changed file: $path"
    fi
done

if [[ $1 == uninstall ]]; then
    for path in "${targets[@]}" "$manifest"; do
        [[ ! -f $path ]] || unlink -- "$path"
    done
    printf 'Removed the Wasabi Studio launcher, icon and executable.\n'
    exit 0
fi

bundle=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
[[ -f $bundle/wasabi-studio && -f $bundle/wasabi-studio.svg && -f $bundle/wasabi-studio.desktop ]] \
    || fail "extract the complete Studio archive before installing"

for path in "${targets[@]}" "$manifest"; do
    mkdir -p -- "${path%/*}"
done

# Stage in each destination's directory to atomically replace its own file.
# Shared application directories and other launchers are never removed.
temps=()
cleanup() {
    local path
    for path in "${temps[@]}"; do
        [[ ! -f $path ]] || unlink -- "$path"
    done
}
trap cleanup EXIT
for path in "${targets[@]}" "$manifest"; do
    temps+=("$(mktemp -- "${path%/*}/.wasabi-studio.XXXXXXXX")")
done

install -m 0755 -- "$bundle/wasabi-studio" "${temps[0]}"
install -m 0644 -- "$bundle/wasabi-studio.desktop" "${temps[1]}"
install -m 0644 -- "$bundle/wasabi-studio.svg" "${temps[2]}"
for i in "${!targets[@]}"; do
    digest "${temps[i]}"
done > "${temps[3]}"
for i in "${!targets[@]}"; do
    mv -fT -- "${temps[i]}" "${targets[i]}"
done
mv -fT -- "${temps[3]}" "$manifest"
printf 'Installed Wasabi Studio (Local Preview).\nRun %q or open it from the application launcher.\n' "$bin"
