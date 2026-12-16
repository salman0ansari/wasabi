<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="packaging/studio/branding/wasabi-logo-dark.svg">
    <img src="packaging/studio/branding/wasabi-logo-light.svg" width="258" alt="Wasabi">
  </picture>
</h1>

<p align="center"><strong>Native messaging for Linux, written in Rust.</strong></p>

## Run Wasabi Studio

On Linux, build and install the pair of executables using the [bundle
guide](docs/RELEASING.md). Open **Wasabi** from the application launcher. It
creates or reopens your private Workspace at `~/.wasabi-workspaces/primary`
without sample data or an automatic connection.

To connect, open **Link** and choose QR linking, linking with your own phone number,
or reconnecting a saved link.
Wasabi is unofficial; WhatsApp may restrict accounts linked to unofficial
apps. See [the companion guide](apps/studio-whatsapp-session/README.md)
for supported linked actions and limitations.

For development, use `cargo run --locked -- --local-preview` for sample
conversations, or choose an existing/new owned Workspace with
`--offline-workspace ABSOLUTE_DIRECTORY`. Building the root Cargo workspace
alone does not build the separate WhatsApp companion.

| Component | Location |
| --- | --- |
| Linux desktop app | [apps/studio](apps/studio/) |
| Durable storage and local outbox | [backend](backend/) |
| Checks against pinned upstream types and client APIs | [type contract](apps/upstream-contract/) · [client contract](apps/upstream-client-contract/) |
| Build and verify a Linux bundle | [Release guide](docs/RELEASING.md) |

The previous app and its release history are preserved on the
[legacy branch](https://github.com/salman0ansari/wasabi/tree/legacy).

[MIT](LICENSE) · Independent and not affiliated with WhatsApp or Meta.
