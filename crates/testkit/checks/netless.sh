#!/usr/bin/env bash
# Keep test execution offline at the OS boundary, not just Cargo resolution.
set -euo pipefail
test "$#" -gt 0
uid="$(id -u)"
gid="$(id -g)"
test "$uid" -ne 0
parent="$(readlink /proc/self/ns/net)"
check=(
  /bin/bash -c '
    set -euo pipefail
    parent=$1 uid=$2; shift 2
    test "$(id -u)" = "$uid"
    test "$(readlink /proc/self/ns/net)" != "$parent"
    awk -F: "NR > 2 { gsub(/[[:space:]]/, \"\", \$1); if (\$1 != \"lo\") exit 1 }" /proc/net/dev
    export CARGO_NET_OFFLINE=true
    exec "$@"
  ' wasabi-netless "$parent" "$uid" "$@"
)
ns=(/usr/bin/unshare --user --map-user="$uid" --map-group="$gid" --net)
if "${ns[@]}" -- /bin/true >/dev/null 2>&1; then
  exec "${ns[@]}" -- "${check[@]}"
fi
# Ubuntu hosted runners may disable unprivileged user namespaces. Use
# runner sudo only to create a namespace, then drop identity and privileges
# before any repository code receives control. No inherited credentials.
if [[ "${WASABI_TESTKIT_HOSTED_RUNNER:-}" == 1 ]]; then
  exec /usr/bin/sudo -n /usr/bin/unshare --net -- \
    /usr/bin/setpriv --reuid="$uid" --regid="$gid" --clear-groups \
      --no-new-privs --bounding-set=-all --inh-caps=-all --ambient-caps=-all \
    /usr/bin/env -i HOME="$HOME" PATH="$PATH" TMPDIR="${TMPDIR:-/tmp}" \
      RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" \
      RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-}" \
      CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" \
      CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}" \
      CARGO_NET_OFFLINE=true LANG=C.UTF-8 "${check[@]}"
fi
echo 'Wasabi offline checks need a Linux network namespace; no check was run.' >&2
exit 2
