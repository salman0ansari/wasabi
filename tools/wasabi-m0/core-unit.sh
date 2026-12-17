#!/usr/bin/env bash
# Exercise only the greenfield production library code and its unit tests.
# No process-journey harness, runtime app, SDK, or parity case promotion.
set -euo pipefail
test "$#" -eq 2
mode=$1
work="$(cd -- "$2" && pwd -P)"
root="$(cd -- "$(dirname -- "$0")/../.." && pwd -P)"
manifest="$work/workspace/Cargo.toml"
rustup_home=${RUSTUP_HOME:-"$HOME/.rustup"}
toolchain=1.100.1

# Cargo never inherits a person's home, Cargo options or credentials.
# Only immutable inputs are fetched before any Rust build script executes.
clean=(
  /usr/bin/env -i "PATH=$PATH" "HOME=$work/home" "TMPDIR=$work/tmp"
  "RUSTUP_HOME=$rustup_home" "RUSTUP_TOOLCHAIN=$toolchain"
  "CARGO_HOME=$work/cargo" "CARGO_TARGET_DIR=$work/target"
  CARGO_BUILD_JOBS=2 LANG=C.UTF-8
)
case "$mode" in
  prepare)
    umask 077
    mkdir -- "$work/home" "$work/tmp" "$work/cargo" "$work/target"
    python3 "$root/tools/wasabi-m0/prepare.py" "$work/workspace"
    (
      cd -- "$work"
      "${clean[@]}" CARGO_NET_OFFLINE=true cargo metadata --no-deps --offline --locked \
        --format-version 1 --manifest-path "$manifest" |
        python3 "$root/tools/wasabi-m0/check-graph.py" "$work/workspace"
      python3 - "$work/workspace/Cargo.lock" <<'PYLOCK'
import re
import sys
import tomllib

with open(sys.argv[1], "rb") as stream:
    packages = tomllib.load(stream)["package"]
local = {"wasabi-domain", "wasabi-application", "wasabi-store", "wasabi-whatsapp"}
registry = "registry+https://github.com/rust-lang/crates.io-index"
for package in packages:
    source = package.get("source")
    if source is None and package["name"] in local:
        continue
    if source != registry or not re.fullmatch(r"[a-f0-9]{64}", package.get("checksum", "")):
        raise SystemExit("Core unit lock permits only checksummed crates.io inputs")
PYLOCK
      "${clean[@]}" "CARGO_NET_OFFLINE=${CARGO_NET_OFFLINE:-false}" cargo fetch --locked \
        --target x86_64-unknown-linux-gnu --manifest-path "$manifest"
    )
    ;;
  test)
    (
      cd -- "$work"
      "${clean[@]}" CARGO_NET_OFFLINE=true \
        "WASABI_TESTKIT_HOSTED_RUNNER=${WASABI_TESTKIT_HOSTED_RUNNER:-0}" \
        bash "$root/crates/testkit/checks/netless.sh" bash -c '
          set -euo pipefail
          rustc --version
          cargo metadata --no-deps --offline --locked --format-version 1 --manifest-path "$2" |
            python3 "$1/tools/wasabi-m0/check-graph.py" "$3"
          cargo test --workspace --lib --offline --locked --manifest-path "$2"
          echo "Core library unit tests only. No peer journey or parity case was run."
        ' wasabi-core-unit "$root" "$manifest" "$work/workspace"
    )
    ;;
  *)
    echo 'Usage: core-unit.sh prepare|test OWNED_SCRATCH_DIR' >&2
    exit 2
    ;;
esac
