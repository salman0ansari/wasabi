<p align="center">
  <img src="packaging/studio/wasabi-studio.svg" width="76" height="76" alt="">
</p>

<h1 align="center">wasabi</h1>

<p align="center">A native Linux messenger, rebuilt in Rust.</p>
<p align="center"><code>LOCAL PREVIEW</code> · <code>LINUX / X11</code> · <code>MIT</code></p>

## Try it

From the repo root, with Rust and a Linux desktop:

```sh
cargo run --locked --manifest-path apps/studio/Cargo.toml
```

To try the SQLite outbox, pass an absolute path to a dedicated preview directory. Messages are queued locally and **never sent**.

```sh
cargo run --locked --manifest-path apps/studio/Cargo.toml -- \
  --durable-text-preview "$HOME/.local/share/wasabi-sqlite-preview"
```

## What works

- **Studio:** light and dark themes, compact layouts, grouped search, drafts, replies, reactions, and local edit/delete.
- **Rust backend:** restart-safe SQLite storage, a durable outbox, incoming replay protection, text search, read state, and fixture group roles.
- **Upstream contract:** a separate compile-only check against pinned `whatsapp-rust` types. No accounts or transport.

Live WhatsApp messaging isn't connected. Local actions and simulated receipts don't establish feature parity.

## Workspaces

| Path | Purpose |
| --- | --- |
| [backend](backend/) | Durable messages, search, migrations, and commands |
| [apps/studio](apps/studio/) | Native desktop preview |
| [apps/upstream-contract](apps/upstream-contract/) | Pinned upstream type checks |
| [packaging/studio](packaging/studio/) | Linux archive and user-local installer |

```sh
cargo test --locked --manifest-path backend/Cargo.toml
cargo test --locked --manifest-path apps/studio/Cargo.toml
(cd apps/upstream-contract && cargo test --locked)
```

[MIT](LICENSE). Wasabi is independent and is not affiliated with WhatsApp or Meta.
