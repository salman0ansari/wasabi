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

# A deliberate custom absolute XDG data path inside this home is supported.
bin=$home/.local/bin/wasabi-studio
helper=${bin%/*}/wasabi-studio-whatsapp-session
data=${XDG_DATA_HOME:-$home/.local/share}
[[ $data == /* && $data != *[[:cntrl:]]* ]] || fail "XDG_DATA_HOME must be an absolute path"
data=$(realpath -ms -- "$data")
desktop=$data/applications/wasabi-studio.desktop
icon=$data/icons/hicolor/scalable/apps/wasabi-studio.svg
manifest=$data/wasabi-studio/install.sha256
control=$home/.local/state/wasabi-studio-package
journal=$control/pending
# Preserve the first three v1 indexes, even on interrupted upgrade.
targets=("$bin" "$desktop" "$icon" "$helper")
modes=(755 644 644 755)

# Nothing is written through a symlink, outside HOME, or under a directory
# owned by another user. Fail for unexpected file types before opening them.
safe_dirs() {
    local path=$1
    [[ $path == "$home/"* && $path == "$(realpath -m -- "$path")" ]] \
        || fail "destination leaves HOME or uses a symlink: $path"
    while [[ $path != "$home" ]]; do
        [[ ! -L $path && ( ! -e $path || ( -d $path && -O $path ) ) ]] \
            || fail "destination directory is invalid: $path"
        path=${path%/*}
    done
}
safe_file() {
    local path=$1
    safe_dirs "${path%/*}"
    [[ ! -L $path && ( ! -e $path || ( -f $path && -O $path ) ) ]] \
        || fail "destination is not a user-owned regular file: $path"
}
for path in "${targets[@]}" "$manifest" "$journal"; do
    safe_file "$path"
done

# Lock the stable, owned control-directory inode across all XDG choices.
# Do not unlink the directory: two installers could otherwise lock different
# inodes. Kernel releases the lock after the process and its children exit.
(umask 077; mkdir -p -- "$control")
safe_dirs "$control"
exec {lock_fd}<"$control"
flock -x "$lock_fd"
for path in "${targets[@]}" "$manifest" "$journal"; do
    safe_file "$path"
done

digest() { local output; output=$(sha256sum < "$1"); printf '%s\n' "${output%% *}"; }
hash_re='^[0-9a-f]{64}$'
existing=()
old=()
incoming=()
pending_id=
pending_count=0
if [[ -f $manifest ]]; then
    mapfile -t existing < "$manifest"
    ((${#existing[@]} == 3 || ${#existing[@]} == ${#targets[@]})) || fail "invalid install record: $manifest"
    for hash in "${existing[@]}"; do
        [[ $hash =~ $hash_re ]] || fail "invalid install record: $manifest"
    done
fi
if [[ -f $journal ]]; then
    mapfile -t record < "$journal"
    case ${record[0]:-} in
        studio-package-v1) pending_count=3 ;;
        studio-package-v2) pending_count=${#targets[@]} ;;
        *) fail "invalid pending install record: $journal" ;;
    esac
    [[ ${#record[@]} == $((3 + 2 * pending_count)) && ${record[2]} =~ ^[a-zA-Z0-9]{16}$ ]] \
        || fail "invalid pending install record: $journal"
    [[ ${record[1]} == "$data" ]] \
        || fail "an install was interrupted; rerun install or uninstall with XDG_DATA_HOME=${record[1]}"
    pending_id=${record[2]}
    for ((i=0; i<pending_count; i++)); do
        previous=${record[3+i]}
        expected=${record[3+pending_count+i]}
        [[ ( $previous == - || $previous =~ $hash_re ) && $expected =~ $hash_re ]] \
            || fail "invalid pending install record: $journal"
        old+=("$previous")
        incoming+=("$expected")
    done
fi

current=()
for i in "${!targets[@]}"; do
    path=${targets[i]}
    hash=-
    if [[ -f $path ]]; then
        hash=$(digest "$path")
        [[ $(stat -c %a -- "$path") == "${modes[i]}" ]] \
            || fail "refusing to replace or remove a file with changed permissions: $path"
        [[ $hash == "${existing[i]:-}" || $hash == "${old[i]:-}" || $hash == "${incoming[i]:-}" ]] \
            || fail "refusing to replace or remove an unowned or changed file: $path"
    fi
    current+=("$hash")
done

# Pending stages are reserved names recorded before they can be created. No
# wildcard cleanup of other installs, application folders or Studio data.
stage_path() { printf '%s/.wasabi-studio-%s-%s\n' "${1%/*}" "$2" "$3"; }
if [[ -n $pending_id ]]; then
    for ((i=0; i<=pending_count; i++)); do
        if ((i == pending_count)); then destination=$manifest; else destination=${targets[i]}; fi
        staged=$(stage_path "$destination" "$pending_id" "$i")
        safe_file "$staged"
        if [[ -f $staged ]]; then
            if ((i == pending_count)); then
                hash=$(printf '%s\n' "${incoming[@]}" | sha256sum)
                hash=${hash%% *}
            else
                hash=${incoming[i]}
            fi
            if [[ $(digest "$staged") == "$hash" ]]; then
                unlink -- "$staged"
            else
                printf 'Preserved an incomplete or changed staging file: %q\n' "$staged" >&2
            fi
        fi
    done
fi

check_unchanged() {
    local path=$1 expected=$2 mode=$3
    safe_file "$path"
    if [[ $expected == - ]]; then
        [[ ! -e $path ]] || fail "destination appeared during this operation: $path"
    else
        [[ -f $path && $(digest "$path") == "$expected" && $(stat -c %a -- "$path") == "$mode" ]] \
            || fail "destination changed during this operation: $path"
    fi
}

if [[ $1 == uninstall ]]; then
    for i in "${!targets[@]}"; do
        path=${targets[i]}
        check_unchanged "$path" "${current[i]}" "${modes[i]}"
        [[ ! -f $path ]] || unlink -- "$path"
    done
    for path in "$manifest" "$journal"; do
        safe_file "$path"
        [[ ! -f $path ]] || unlink -- "$path"
    done
    printf 'Removed the Wasabi launcher, icon and owned executables. Workspace and protocol data were not removed.\n'
    exit 0
fi

bundle=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
sources=("$bundle/wasabi-studio" "$bundle/wasabi-studio.desktop" "$bundle/wasabi-studio.svg" "$bundle/wasabi-studio-whatsapp-session")
new=()
for path in "${sources[@]}"; do
    [[ -f $path && ! -L $path ]] || fail "extract the complete Studio archive before installing"
    new+=("$(digest "$path")")
done
for path in "${targets[@]}"; do
    mkdir -p -- "${path%/*}"
    safe_file "$path"
done
mode=$(stat -c %a -- "${bin%/*}")
(((8#$mode & 022) == 0)) || fail "the executable directory must not be writable by group or others"
# This private directory contains installation metadata, not the Workspace.
(umask 077; mkdir -p -- "${manifest%/*}")
safe_file "$manifest"

# Journal both sets of accepted hashes before mutating any installed file.
# A later invocation can finish or remove an interrupted install/update, but
# does not take ownership of files whose bytes are outside either snapshot.
staging=$(mktemp -- "$control/.pending.XXXXXXXXXXXXXXXX")
token=${staging##*.}
trap '[[ ! -f $staging ]] || unlink -- "$staging"' EXIT
printf '%s\n' studio-package-v2 "$data" "$token" "${current[@]}" "${new[@]}" > "$staging"
mv -fT -- "$staging" "$journal"

# Expose the executable pair before the launcher. If interrupted, Studio's
# embedded companion digest rejects files from different package builds.
for i in 3 0 2 1; do
    path=${targets[i]}
    stage=$(stage_path "$path" "$token" "$i")
    safe_file "$stage"
    [[ ! -e $stage ]] || fail "unexpected file in staging: $stage"
    install -m "${modes[i]}" -- "${sources[i]}" "$stage"
    [[ $(digest "$stage") == "${new[i]}" ]] || fail "bundle file changed while being read: ${sources[i]}"
    check_unchanged "$path" "${current[i]}" "${modes[i]}"
    if [[ ${current[i]} == - ]]; then
        mv -nT -- "$stage" "$path"
        [[ ! -e $stage ]] || fail "destination appeared during install: $path"
    else
        mv -fT -- "$stage" "$path"
    fi
done
stage=$(stage_path "$manifest" "$token" "${#targets[@]}")
safe_file "$stage"
(umask 077; set -o noclobber; printf '%s\n' "${new[@]}" > "$stage")
safe_file "$manifest"
mv -fT -- "$stage" "$manifest"
unlink -- "$journal"
printf 'Installed Wasabi and its optional WhatsApp companion.\nRun %q or open Wasabi from the application launcher.\n' "$bin"
