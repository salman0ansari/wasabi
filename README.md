<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="packaging/studio/branding/wasabi-logo-dark.svg">
    <img src="packaging/studio/branding/wasabi-logo-light.svg" width="258" alt="Wasabi">
  </picture>
</h1>

<p align="center"><strong>Native messaging for Linux, in development.</strong></p>

## Studio preview

Try the independent Rust desktop app from the repo root:

```sh
cargo run --locked --manifest-path apps/studio/Cargo.toml
```

For local SQLite storage and the test outbox, use a dedicated directory:

```sh
cargo run --locked --manifest-path apps/studio/Cargo.toml -- --durable-text-preview "$(mktemp -d)"
```

This preview uses sample chats. You can search saved text, jump to older messages, and queue text locally. **The preview does not connect to WhatsApp or send messages.** Backend tests use local fixtures.

| Component | Location |
| --- | --- |
| Studio desktop preview | [apps/studio](apps/studio/) |
| Rust message storage and outbox | [backend](backend/) |
| Offline checks against pinned upstream types | [apps/upstream-contract](apps/upstream-contract/) |
| Linux Studio packaging | [packaging/studio](packaging/studio/) |

Legacy version metadata: 0.4.0-beta.1. The older implementation is still in the repository during the rewrite.

[MIT](LICENSE) · Independent and not affiliated with WhatsApp or Meta.
