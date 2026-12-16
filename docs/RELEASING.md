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

## Optional Linux voice playback

The usual build and bundle keep voice playback disabled. To make an
audio-enabled bundle, supply `WASABI_STUDIO_VOICE_PLAYBACK=1` to
`packaging/studio/build.sh` after fetching the locked dependencies. The
equivalent Studio Cargo feature is `voice-playback`. Audio-enabled builds
need `pkg-config` and the system ALSA development package (`libasound2-dev`
on Debian/Ubuntu or `alsa-lib` on Arch). An audio-enabled desktop needs a
configured ALSA default playback endpoint and its distro runtime library.
The bundle does not install or provide ALSA, or start an audio service.

In a linked chat, **Shared media & files → Audio → Play voice note**
checks whether the currently connected companion still has an authorized
one-use original. Confirm **Download and play voice note** to fetch into
memory. Only ordinary received mono Ogg Opus notes up to 2 MiB and two
minutes are eligible. **Stop playback** or closing the panel stops output;
there is no automatic playback, file export or played receipt. A note
saved earlier as a file is not reopened for playback.

**Pause** and **Resume** are available when the default ALSA endpoint
supports native pause. They use the same local output and never download
again. Paused time counts against the original playback limit. The
progress bar shows audio submitted to ALSA, not what has reached the
speakers. If the endpoint cannot pause, **Stop playback** is still
available.

In an ordinary group, the note must arrive after an explicit **Group Details**
review in the same connection. The sender and the linked account must both
match that review’s complete roster of up to 256 members. Older notes and
notes from an expired or invalidated review cannot be played. Playback stops
when that review is lost, and Wasabi does not refresh the roster in the
background.

Before distributing an archive, check the release prerequisites and notices.
`packaging/studio/verify.sh ARCHIVE.tar.gz` checks the archive and installer
with disposable local data. Its checks do not establish live account linking
or message delivery.
