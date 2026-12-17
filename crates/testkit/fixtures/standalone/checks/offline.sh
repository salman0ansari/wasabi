#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_NET_OFFLINE=true
python3 checks/register.py
cargo fmt --all --check
cargo test --locked --offline
cargo clippy --locked --offline --all-targets -- -D warnings
