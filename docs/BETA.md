# Wasabi public beta

Wasabi `0.4.0-beta.1` is an unofficial Linux desktop client for deliberate testing with a linked WhatsApp account. Beta means the documented core workflows are implemented and fixture-tested; it does not mean Meta supports the client or that every server-side account configuration has been certified.

## Supported release surface

| Area | Beta support |
| --- | --- |
| Operating system | Linux x86_64; release artifact built on Ubuntu 24.04 |
| Display | X11; Wayland may work through XWayland but is not a certified target |
| Distribution | Versioned tarball with a user-local installer; source build on distributions with the documented native libraries |
| Account | One linked account per data directory |
| Updates | Manual download; no in-app updater |
| Support | GitHub issues for reproducible non-sensitive defects; private security advisories for vulnerabilities |

Release assets are named `wasabi-VERSION-linux-x86_64.tar.gz` and include the native binary, desktop entry, license, install script, and release documentation. Every asset has a sibling SHA-256 checksum. The GitHub release workflow builds from the signed version tag and refuses inconsistent repository metadata.

The tarball is dynamically linked and needs the distribution runtime equivalents of ALSA, Fontconfig/FreeType, GTK 3, Vulkan, X11/XCB, and xkbcommon. Because it is built on Ubuntu 24.04, older glibc distributions may need a source build. This beta does not claim a distribution-independent binary ABI.

## What “media interoperability” means

Media interoperability means more than displaying a file extension. A media message must complete the whole trip with another official client:

1. preserve the correct message type, MIME type, caption, duration, dimensions, filename, and voice/video-note flags;
2. encrypt, upload, download, decrypt, and verify the payload without loading an unbounded file into memory;
3. produce honest thumbnails or fallback cards and open/save only verified cached bytes;
4. survive reconnect, retry, restart, and cache eviction without duplication or false success;
5. remain readable on Android, iPhone, Web, and other linked devices, and correctly consume media sent by those clients.

Wasabi has deterministic coverage for encryption/upload/download plumbing, durable transfer state, cache verification, rendering projections, and retry behavior. Cross-client live-account cases are recorded with the checklist in [REAL-ACCOUNT-RELIABILITY.md](REAL-ACCOUNT-RELIABILITY.md); an unchecked device combination is unverified, not implied to work.

## Known beta limitations

- Calls, Status, Channels, and Communities are not exposed.
- Poll creation and result aggregation are not exposed; voting is available when the stored poll contains its required voting secret.
- Static locations can be entered manually. Wasabi does not request device location or send/track live locations.
- Contacts are shared from the linked account’s cached address book; there is no operating-system address-book integration.
- Videos use a verified still in the timeline and the system player for playback.
- Wayland-native behavior, ARM64 binaries, sandboxed Flatpak/AppImage packaging, automatic updates, and multiple simultaneous accounts are outside this beta artifact.
- WhatsApp protocol changes can temporarily break an unofficial client. Use a dedicated test account and retain an official client as the recovery path.

## Reporting

Use a public issue only for content-free reproduction steps. Never attach account databases, QR payloads, pairing codes, message bodies, phone numbers, media keys, or downloaded media. Report vulnerabilities through the private process in [SECURITY.md](../SECURITY.md).
