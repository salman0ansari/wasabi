# Wasabi native desktop

This is the initial Linux GPUI composition root, separate from Studio. It opens
an unlinked workspace without initializing a store, credential service,
WhatsApp, notifications, or media. There is no demonstration account, fake
chat or endpoint override. Ctrl+Q and the native close control quit the app.

The renderer lives in the desktop crate. It reads an application projection,
uses the window's light/dark theme, and collapses its sidebar at narrower
widths. The application model rejects late revisions and different account or
link-generation updates within a subscription. No production subscription is
connected in this slice. The desktop uses the domain's existing account and
link-generation types through the application crate.

## M0 qualification boundary

The matching [official GPUI and platform crates](https://github.com/zed-industries/gpui/tree/v0.3.0) are pinned to 0.3.0, with X11
and Wayland enabled and no screen-capture feature requested. Native startup accepts Unix X11 displays in the form `:0` or `:0.0` and local Wayland sockets, not TCP X11 forwarding. This source slice
does not change the repository's default Studio workspace or its lockfile.
The opt-in out-of-tree GPUI workspace is prepared separately from Core.
From the repository root, with pinned Rust 1.100.1 and Linux GPU/window/font
build dependencies already available:

```bash
set -euo pipefail
build="$(mktemp -d)"
python3 tools/wasabi-m0/prepare.py --desktop "$build/workspace"
export CARGO_HOME="$build/cargo" CARGO_TARGET_DIR="$build/target"
cargo +1.100.1 fetch --locked --manifest-path "$build/workspace/Cargo.toml"
bash crates/testkit/checks/netless.sh bash -c '
  set -euo pipefail
  cargo +1.100.1 metadata --offline --locked --no-deps --format-version 1 --manifest-path "$1/Cargo.toml" |
    python3 tools/wasabi-m0/gpui/check-graph.py "$1"
  cargo +1.100.1 test --workspace --offline --locked --manifest-path "$1/Cargo.toml"
' wasabi-gpui "$build/workspace"
```

On a suitably configured local Linux desktop, run the unlinked shell with
`cargo +1.100.1 run --offline --locked --manifest-path "$build/workspace/Cargo.toml" -p wasabi`.
The source foundation does not qualify distribution graphics, compositor,
native font setup, assistive input, or integration with a real linked account.

A headless GPUI test opens the real root view in GPUI's test platform, applies
a lock projection, and rejects older state. It does not exercise a GPU, system
IME, image capture, Orca, packaged launch, or a real conversation. UI-01 and
REL-01 remain unrun. Startup does not start a WhatsApp connection or open audio/video devices.
