#!/usr/bin/env bash
# This intentionally exercises only dependency-free seed scenarios. Do not
# promote these results into the application parity register.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
seed="$here/../fixtures/standalone"
work="$(mktemp -d "${TMPDIR:-/tmp}/wasabi-foundation.XXXXXXXX")"
trap 'rm -rf -- "$work"' EXIT

bash "$here/netless.sh" bash -c '
  set -euo pipefail
  seed=$1 work=$2
  rustc --version
  python3 "$seed/checks/register.py"
  rustfmt --edition 2024 --check "$seed/src/lib.rs" "$seed/tests/journeys.rs"
  rustc --edition=2024 --crate-name wasabi_testkit --crate-type=rlib \
    -D warnings "$seed/src/lib.rs" -o "$work/libwasabi_testkit.rlib"
  rustc --edition=2024 --crate-name journeys --test -D warnings \
    --extern "wasabi_testkit=$work/libwasabi_testkit.rlib" \
    "$seed/tests/journeys.rs" -o "$work/journeys"
  "$work/journeys"
  echo "Standalone synthetic messaging only; no application case was exercised."
' wasabi-foundation "$seed" "$work"
