# Wasabi M0 development workspace

The greenfield application contracts and encrypted app store use the actual
source in `crates/`. They are not connected to Studio, a real account, or a
runtime WhatsApp adapter. Studio remains the repository default. This separate
locked workspace prevents its SQLite features and the candidate SQLCipher
build from unifying until the native dependency decision is qualified.

From the repository root, using the pinned stable Rust 1.100.1 toolchain:

```bash
set -euo pipefail
build="$(mktemp -d)"
python3 tools/wasabi-m0/prepare.py "$build/workspace"
# Dependency acquisition is separate from execution. Use a fresh Cargo home.
export CARGO_HOME="$build/cargo"
export CARGO_TARGET_DIR="$build/target"
cargo +1.100.1 fetch --locked --manifest-path "$build/workspace/Cargo.toml"
bash crates/testkit/checks/netless.sh bash -c '
  set -euo pipefail
  cargo +1.100.1 metadata --no-deps --offline --locked --format-version 1 --manifest-path "$1/Cargo.toml" |
    python3 tools/wasabi-m0/check-graph.py "$1"
  cargo +1.100.1 test --workspace --lib --offline --locked --manifest-path "$1/Cargo.toml"
' wasabi-m0 "$build/workspace"
```

The exact app-store implementation uses SQLCipher. The device protocol
store, keyring, GPUI package and live peer remain unqualified. This workspace
contains the production-use-case boundary but no peer journey or production
transport. The separate parity register is not changed.
