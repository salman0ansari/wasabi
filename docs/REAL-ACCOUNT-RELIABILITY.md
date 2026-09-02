# Real-account reliability checklist

This checklist is the release evidence for Wasabi's public beta. Automated tests prove deterministic local behavior; a checked live row proves that the same workflow was observed with a dedicated linked account and an official client. Do not mark a live row complete from fixture coverage alone.

Use test accounts and non-sensitive content. Never place QR payloads, pairing codes, phone numbers, message bodies, media keys, account databases, or downloaded media in issues or build logs.

## Automated gate

Run from the repository root:

```sh
cargo test --workspace --all-targets
cargo test --manifest-path apps/desktop/Cargo.toml --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo check --locked --manifest-path apps/desktop/Cargo.toml --all-targets
./scripts/check-release-metadata.sh
./scripts/check-linux-packaging.sh
```

All commands must pass for the release commit. Desktop warnings already documented by the project may be recorded separately, but new warnings block the release.

## Dedicated-account setup

- [ ] Use a disposable or dedicated WhatsApp account, not a primary personal account.
- [ ] Keep one official mobile client available as the recovery path.
- [ ] Record the Wasabi commit, package checksum, Linux distribution, display server, and official-client versions.
- [ ] Start with a new data directory; repeat recovery cases with a copy that already contains history.
- [ ] Confirm logs and screenshots contain no account identifiers or message content before retaining them.

## Account and recovery matrix

Record `pass`, `fail`, or `not run` with the date and environment. A pass requires the UI to report the true state; silent loss, duplication, or false success is a failure.

| Workflow | Fresh account | Existing history | Result / notes |
| --- | --- | --- | --- |
| QR pairing, expiry, cancellation, and retry | [ ] | [ ] | |
| Phone-number pairing code | [ ] | [ ] | |
| Cached chats visible before reconnect completes | n/a | [ ] | |
| Reconnect after network loss during idle | [ ] | [ ] | |
| Reconnect after process restart | [ ] | [ ] | |
| Logout clears the selected local account | [ ] | [ ] | |
| History sync preserves ordering and unread state | [ ] | [ ] | |
| Accounts with more than 500 chats reconcile stale pending sends | n/a | [ ] | |
| Text send survives disconnect/retry without duplication | [ ] | [ ] | |
| Attachment upload failure remains visibly retryable | [ ] | [ ] | |
| Restart during pending send resolves to sent or failed | [ ] | [ ] | |
| Reply, edit, delete, reaction, star, and retry lifecycle | [ ] | [ ] | |

## Messaging matrix

Test in both directions where applicable: Wasabi to an official client and an official client to Wasabi.

| Message type | Android | iPhone | Web / linked desktop | Result / notes |
| --- | --- | --- | --- | --- |
| Plain and multiline text | [ ] | [ ] | [ ] | |
| Reply context | [ ] | [ ] | [ ] | |
| Group mentions | [ ] | [ ] | [ ] | |
| Contact card | [ ] | [ ] | [ ] | |
| Static location | [ ] | [ ] | [ ] | |
| Poll vote, single choice | [ ] | [ ] | [ ] | |
| Poll vote, multiple choice | [ ] | [ ] | [ ] | |
| Reply button | [ ] | [ ] | [ ] | |
| List selection | [ ] | [ ] | [ ] | |
| Template or native-flow quick reply | [ ] | [ ] | [ ] | |

## Media interoperability matrix

“Interoperable” means that the payload completes upload/download and encryption/decryption, preserves the protocol metadata that official clients need, renders honestly, opens or saves verified bytes, and survives retry/restart without duplication. Merely showing a filename or thumbnail is not a pass.

For each cell, test send and receive, caption/filename where supported, open/save, retry after network loss, and restart after caching.

| Media type | Android | iPhone | Web / linked desktop | Result / notes |
| --- | --- | --- | --- | --- |
| JPEG/PNG image, including a large image | [ ] | [ ] | [ ] | |
| MP4 video with duration and dimensions | [ ] | [ ] | [ ] | |
| Audio file | [ ] | [ ] | [ ] | |
| Voice note with voice-note flag and duration | [ ] | [ ] | [ ] | |
| PDF document with filename | [ ] | [ ] | [ ] | |
| Generic document / unknown MIME type | [ ] | [ ] | [ ] | |
| Animated and static sticker | [ ] | [ ] | [ ] | |
| Media received before Wasabi reconnects | [ ] | [ ] | [ ] | |
| Media reopened after cache eviction | [ ] | [ ] | [ ] | |

## Exit criteria

The public beta may ship when the automated gate passes, known limitations are accurate, and any unrun live rows remain explicitly unverified. Promotion from beta requires recorded passes for the supported rows above across the claimed environments, with every failure either fixed or disclosed as a known limitation.
