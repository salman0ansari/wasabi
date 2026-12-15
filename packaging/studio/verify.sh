#!/usr/bin/env bash
# Test a locally built Studio archive without using a real profile or display.
set -euo pipefail

fail() { printf 'Wasabi Studio verification: %s\n' "$*" >&2; exit 1; }
(($# == 1)) || fail "usage: $0 ARCHIVE.tar.gz"
archive=$(realpath -e -- "$1")
name=${archive##*/}
bundle=${name%.tar.gz}
[[ $bundle =~ ^wasabi-studio-[0-9][0-9A-Za-z.+-]*-linux-x86_64$ ]] || fail "unexpected archive name"
expected=$(cd -- "${archive%/*}" && sha256sum -- "$name")
[[ $(cat -- "$archive.sha256") == "$expected" ]] || fail "archive checksum mismatch"

# Accept only the exact package contents, without special files or links.
expected_members=("$bundle/" "$bundle/LICENSE" "$bundle/setup.sh" "$bundle/wasabi-studio" "$bundle/wasabi-studio.desktop" "$bundle/wasabi-studio.svg")
expected_list=$(printf '%s\n' "${expected_members[@]}")
[[ $(tar -tzf "$archive") == "$expected_list" ]] || fail "unexpected archive entries"
tar -tvzf "$archive" | awk 'NR == 1 { if (substr($1,1,1) != "d") exit 1; next } { if (substr($1,1,1) != "-") exit 1 }' \
    || fail "archive has a non-regular member"

test_root=$(mktemp -d -- "${TMPDIR:-/tmp}/wasabi-studio-test.XXXXXXXX")
trap 'find "$test_root" -depth -delete' EXIT
tar --no-same-owner -xzf "$archive" -C "$test_root"
src=$test_root/$bundle

# Includes shell and Desktop Entry metacharacters, not only spaces.
special=$(printf ' %b' '\x24\x60\x22\x25\x27\x20\x5c')
home="$test_root/test home$special"
data=$home/Custom\ Data
xconfig=$home/.config
bin=$home/.local/bin
entry=$data/applications/wasabi-studio.desktop
icon=$data/icons/hicolor/scalable/apps/wasabi-studio.svg
record=$data/wasabi-studio/install.sha256
mkdir -p -- "$bin" "$data/applications" "$xconfig/wasabi" "$home/.local/share/wasabi"
printf 'keep incumbent executable' > "$bin/wasabi"
printf 'keep incumbent launcher' > "$data/applications/wasabi.desktop"
printf 'keep incumbent data' > "$home/.local/share/wasabi/control"
printf 'keep incumbent settings' > "$xconfig/wasabi/control"
incumbent=("$bin/wasabi" "$data/applications/wasabi.desktop" "$home/.local/share/wasabi/control" "$xconfig/wasabi/control")
before=$(sha256sum -- "${incumbent[@]}")
clean=(env -i PATH=/usr/bin:/bin "HOME=$home" "XDG_DATA_HOME=$data" "XDG_CONFIG_HOME=$xconfig" "XDG_CACHE_HOME=$home/.cache")

refuses() {
    if "$@" > "$test_root/expected-error" 2>&1; then
        fail "operation should have been refused"
    fi
}
refuses "${clean[@]}" XDG_DATA_HOME=relative "$src/setup.sh" install
refuses "${clean[@]}" "XDG_DATA_HOME=$test_root/outside-home" "$src/setup.sh" install
[[ ! -e $test_root/outside-home ]] || fail "wrote outside the synthetic profile"
ln -s -- "$test_root" "$home/redirect"
refuses "${clean[@]}" "XDG_DATA_HOME=$home/redirect" "$src/setup.sh" install
unlink -- "$home/redirect"
ln -s -- "$bin/wasabi" "$bin/wasabi-studio"
refuses "${clean[@]}" "$src/setup.sh" install
[[ -L $bin/wasabi-studio ]] || fail "replaced a foreign symlink"
unlink -- "$bin/wasabi-studio"
printf 'unowned executable' > "$bin/wasabi-studio"
refuses "${clean[@]}" "$src/setup.sh" install
[[ $(cat -- "$bin/wasabi-studio") == 'unowned executable' ]] || fail "overwrote another executable"
unlink -- "$bin/wasabi-studio"

"${clean[@]}" "$src/setup.sh" install
[[ -x $bin/wasabi-studio && -f $entry && -f $icon && -f $record ]] || fail "install incomplete"
cmp -- "$src/wasabi-studio" "$bin/wasabi-studio"
studio=("$bin/wasabi-studio" "$entry" "$icon" "$record")
first=$(sha256sum -- "${studio[@]}")
"${clean[@]}" "$src/setup.sh" install
[[ $(sha256sum -- "${studio[@]}") == "$first" ]] || fail "reinstall changed payload content"

if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$entry"
fi

# Run the actual packaged entry point. A display-less run must reach the
# native backend's expected window-system error, not a loader/link failure.
profile_contents() {
    (
        cd -- "$home"
        find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum --
        find . -type d -print0 | LC_ALL=C sort -z | sha256sum
    )
}
contents=$(profile_contents)
status=0
"${clean[@]}" timeout 10s "$bin/wasabi-studio" > "$test_root/no-display" 2>&1 || status=$?
if ((status == 0 || status == 124)) || ! grep -Eiq 'neither .*DISPLAY|DISPLAY .*not set|failed to connect to (an? )?(x11|wayland)' "$test_root/no-display"; then
    cat -- "$test_root/no-display" >&2
    fail "did not reach the expected display-less native backend"
fi
[[ $(profile_contents) == "$contents" ]] || fail "offline startup changed the synthetic profile"

# Check actual Desktop Entry command execution/quoting separately using a
# probe executable in this same disposable home, never an existing launcher.
if command -v gio >/dev/null; then
    cp -- "$bin/wasabi-studio" "$test_root/original-bin"
    cat > "$bin/wasabi-studio" <<'PROBE'
#!/bin/sh
printf 'launched\n' > "$HOME/wasabi-studio-launcher-probe"
PROBE
    "${clean[@]}" gio launch "$entry"
    for _ in {1..50}; do
        [[ ! -f $home/wasabi-studio-launcher-probe ]] || break
        sleep 0.03
    done
    [[ -f $home/wasabi-studio-launcher-probe ]] || fail "launcher did not resolve the quoted home path"
    refuses "${clean[@]}" "$src/setup.sh" uninstall
    [[ -f $bin/wasabi-studio && -f $entry ]] || fail "a changed file was removed"
    install -m 0755 -- "$test_root/original-bin" "$bin/wasabi-studio"
fi

"${clean[@]}" "$src/setup.sh" uninstall
"${clean[@]}" "$src/setup.sh" uninstall
for path in "${studio[@]}"; do
    [[ ! -e $path ]] || fail "uninstall left $path"
done
"${clean[@]}" "$src/setup.sh" install
[[ $(sha256sum -- "${studio[@]}") == "$first" ]] || fail "uninstall-then-install changed payload content"
"${clean[@]}" "$src/setup.sh" uninstall
# Also exercise the usual path with no XDG setting.
"${clean[@]}" XDG_DATA_HOME= "$src/setup.sh" install
default_launcher=$home/.local/share/applications/wasabi-studio.desktop
[[ -f $default_launcher && ! -e $entry ]] || fail "default launcher not installed at the standard path"
"${clean[@]}" XDG_DATA_HOME= "$src/setup.sh" uninstall
[[ ! -e $default_launcher && ! -e $bin/wasabi-studio ]] || fail "default uninstall was incomplete"
[[ $(sha256sum -- "${incumbent[@]}") == "$before" ]] || fail "incumbent client files changed"
printf 'Verified archive integrity, offline binary startup, launcher, and install/remove in a synthetic profile.\n'
