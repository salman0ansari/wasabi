# Building a Wasabi Linux bundle

The archive contains Wasabi and its opt-in WhatsApp companion. They build
from separate locked Cargo workspaces so their SQLite dependencies stay in
separate processes. The package version comes from `apps/studio/Cargo.toml`;
building does not publish or start either program.

From a clean source checkout on Linux x86-64, fetch the two locked dependency
sets with the repository’s pinned Rust toolchain, then build offline:

```sh
mkdir -p dist
cargo fetch --locked --target x86_64-unknown-linux-gnu
cargo fetch --locked --target x86_64-unknown-linux-gnu \
  --manifest-path apps/studio-whatsapp-session/Cargo.toml
./packaging/studio/build.sh dist
```

The script stages both executables, binds Studio to the staged companion’s
SHA-256, and writes the archive and its checksum without overwriting another
archive. The companion is resolved only as an owned sibling when **Link**
explicitly starts it; there is no PATH or manually configured helper lookup.
On a host that does not allow executing the verified image, linking fails
closed without starting a connection.

After extracting the archive, run `./setup.sh install` from its directory as
your user, not root. The installer tracks and updates its own two
executables, launcher and icon, and refuses to overwrite a different helper.
`./setup.sh uninstall` removes those owned package files, not Workspace data
or any linked-device authorization.

Open **Wasabi** from the app launcher to create or reopen
`~/.wasabi-workspaces/primary`. Startup is local; QR linking and reconnect
are separate explicit choices in **Link**. `wasabi-studio --local-preview`
still opens the sample app without a Workspace.

Before distributing an archive, check the release prerequisites and notices.
`packaging/studio/verify.sh ARCHIVE.tar.gz` checks the archive and installer
with disposable local data. Its checks do not establish live account linking
or message delivery.
