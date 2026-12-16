<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="packaging/studio/branding/wasabi-logo-dark.svg">
    <img src="packaging/studio/branding/wasabi-logo-light.svg" width="258" alt="Wasabi">
  </picture>
</h1>

<p align="center"><strong>Native messaging for Linux, written in Rust.</strong></p>

## Run Wasabi Studio

The current app works with local conversations. It does not link to a WhatsApp
account or send messages to WhatsApp.

Create an empty SQLite workspace under an owned directory:

```sh
workspace_parent="$(mktemp -d)"
cargo run --locked -- --offline-workspace "$workspace_parent/workspace"
```

Reuse the same workspace path to reopen it. Run `cargo run --locked` with
no app arguments to explore sample conversations instead.

| Component | Location |
| --- | --- |
| Linux desktop app | [apps/studio](apps/studio/) |
| Durable storage and local outbox | [backend](backend/) |
| Checks against pinned upstream types and client APIs | [type contract](apps/upstream-contract/) · [client contract](apps/upstream-client-contract/) |
| Build and verify a Linux bundle | [Release guide](docs/RELEASING.md) |

The previous app and its release history are preserved on the
[legacy branch](https://github.com/salman0ansari/wasabi/tree/legacy).

[MIT](LICENSE) · Independent and not affiliated with WhatsApp or Meta.

Optional Linux WhatsApp linking is available as separate source in
[the Studio companion workspace](apps/studio-whatsapp-session/README.md).
Studio never starts it automatically. Wasabi is unofficial.
