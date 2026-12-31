<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img src="assets/logo.svg" width="120" alt="wasabi">
</picture>

# wasabi

**A fast WhatsApp desktop client for Linux, macOS and Windows, written in Rust.**

Native and GPU-drawn. No browser, no Electron.

![Rust 1.95+](https://img.shields.io/badge/rust-1.95%2B-dea584?logo=rust&logoColor=white)
![Systems](https://img.shields.io/badge/runs%20on-Linux%20%7C%20macOS%20%7C%20Windows-39d891)
![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue)

[Features](#features) · [Install](#install) · [Configuration](#configuration) · [Plugins](#plugins)

</div>

> [!WARNING]
> wasabi is unofficial and not affiliated with WhatsApp or Meta. Third-party
> clients can get an account restricted.

## Features

| | |
| --- | --- |
| **Chats** | Double-click a message to reply. Edits, deletes, reactions, polls, mentions, forwarding and drafts. Pin, archive, mute, and search every message. |
| **Media** | Photos, stickers, videos and documents. Voice notes recorded and played in the app. |
| **Groups** | Create, join by link, rename, and see members. |
| **Status & Channels** | Post and view Status, following your phone's privacy. Read the Channels you follow. |
| **Desktop** | Notifications you can reply from, a tray icon, a command palette, and seven colour presets alongside Light, Dark and System. |
| **Plugins** | Sandboxed WebAssembly plugins that get only the permissions you grant. |

wasabi links to your phone like WhatsApp Web does, using
[whatsapp-rust](https://crates.io/crates/whatsapp-rust) for the protocol and
[Rune](https://github.com/anomalyco/rune) for the interface.

## Install

**Linux and macOS**

```sh
curl -fsSL https://wasabi.hisalman.in/install | sh
```

**Windows** (in PowerShell)

```powershell
irm https://wasabi.hisalman.in/install.ps1 | iex
```

To update, run the same command again or open **Settings → Help → Check for updates**.
Standard per-user installs can opt into **Automatic updates** there. Wasabi checks
GitHub for stable releases at startup and daily, downloads the archive and checks
it against the release's SHA256SUMS before installing. Quit fully (including the
tray) and reopen to use the new version. On Windows the installer waits for you
to quit before replacing files. For portable, source and package-managed copies,
use your original installation method.

To remove wasabi, keeping your chats:

```sh
curl -fsSL https://wasabi.hisalman.in/install | sh -s -- --uninstall
```

```powershell
& ([scriptblock]::Create((irm https://wasabi.hisalman.in/install.ps1))) -Uninstall
```

Every download is also on the
[releases page](https://github.com/salman0ansari/wasabi/releases), with its
checksum in `SHA256SUMS`.

| System | Needs |
| --- | --- |
| Linux | x86_64 or ARM, glibc 2.35 or newer (Ubuntu 22.04 and later), a Vulkan driver |
| macOS | 13 or newer, Apple or Intel chip |
| Windows | 10 or newer, 64-bit |

The macOS and Windows programs aren't signed, because signing costs money.

- **macOS:** the command above just works. If you download the `.dmg` in a
  browser instead, macOS refuses to open the app the first time. Try to open it,
  then choose **System Settings → Privacy & Security → Open Anyway**.
- **Windows:** if you download the setup program in a browser, SmartScreen says
  "Windows protected your PC". Choose **More info → Run anyway**.

### From source

You need Rust 1.95+ and `cmake`. On Linux, also a Vulkan driver.

```sh
git clone https://github.com/salman0ansari/wasabi
cd wasabi
cargo run --release
```

On Linux, `./packaging/tarball.sh` and then
`./target/dist/wasabi-*-linux/install.sh` add it to your app menu.

Then link it from WhatsApp on your phone: **Settings → Linked devices**, and
scan the QR code (or link with your phone number instead).

## Configuration

| | |
| --- | --- |
| Data | Linux `~/.local/share/wasabi/`, macOS `~/Library/Application Support/wasabi/`, Windows `%LOCALAPPDATA%\wasabi\` (override with `$WASABI_DATA`) |
| Settings | `~/.config/wasabi/settings.toml` |
| Theme | `~/.config/wasabi/theme.toml` |
| Shortcuts | `~/.config/wasabi/keymap.toml` |
| Plugins | `~/.config/wasabi/plugins/` |

The other paths are Linux's. On macOS they are in
`~/Library/Application Support/wasabi/`, on Windows in `%APPDATA%\wasabi\`.

Unlinking deletes everything wasabi stored for that account.

### Shortcuts

| Action | Keys |
| --- | --- |
| Command palette | <kbd>Ctrl</kbd> <kbd>K</kbd> |
| Search | <kbd>Ctrl</kbd> <kbd>F</kbd> |
| Next / previous chat | <kbd>Ctrl</kbd> <kbd>Tab</kbd> / <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>Tab</kbd> |
| Archive | <kbd>Ctrl</kbd> <kbd>E</kbd> |
| Mute | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>M</kbd> |
| Mark unread | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>U</kbd> |
| Pin | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>P</kbd> |

Remap any of them in `keymap.toml`:

```toml
palette = "ctrl-p"
next_chat = ["ctrl-tab", "alt-down"]
archive_chat = []
```

### Theme

Choose **Settings → Chats → More themes** for Catppuccin, Tokyo Night, Nord, Gruvbox, Dracula, AMOLED black and High contrast. Override any colour in `theme.toml`. Changes apply live.

```toml
accent = "#e0a458"
```

## Plugins

Plugins are WebAssembly components. The interface lives in
[`wit/wasabi.wit`](wit/wasabi.wit), and [`plugins/echo`](plugins/echo) is a
complete example.

```toml
id = "echo"
name = "Echo"
version = "0.1.0"
permissions = ["messages", "ui", "send"]
network = ["example.com"]
```

A plugin gets only the permissions you approve, reaches only the hosts it
lists, and can be limited to chosen chats. Install one from the Plugins page,
or drop `plugin.toml` and `plugin.wasm` into `~/.config/wasabi/plugins/<id>/`.

```sh
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2
```

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
