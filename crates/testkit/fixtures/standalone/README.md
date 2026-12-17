# Wasabi testkit

A standalone Rust integration lab for a GPUI desktop client. It runs locally with synthetic accounts, without Bartender, Docker, a phone or WhatsApp credentials. There is no network listener. One in-process mock server owns the state of one scenario. Run multiple scenarios in parallel with a separate instance per test.

## First run

Use Linux x86-64, a C/C++ build toolchain, Python 3.11 or newer and Rust with rustfmt and Clippy. The verified Rust version is 1.100.1. Fetch once before running offline.

```sh
cargo fetch --locked --target x86_64-unknown-linux-gnu
bash checks/offline.sh
```

Cargo offline mode prevents dependency downloads during tests. The fixtures only use memory and temporary files. Cargo's offline mode itself is not an OS sandbox. This standalone crate keeps the SDK fixtures, SQLite model and GPUI harness in development dependencies. It requires no production secrets, and the default library has no external dependencies.

Run the optional codec checks separately with `python3 checks/media.py`. They require GStreamer tools plus base, good, bad and ugly plugins, with OpenH264 or libav for decoding. On Arch the typical packages are `gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-libav`. The codec job creates only temporary generated media. PipeWire and hardware are unnecessary for this job.

## What runs

| File | Exercises | Boundary |
| --- | --- | --- |
| `src/lib.rs` and `tests/journeys.rs` | Expiring approval, link isolation, text, offline delivery, lost acknowledgements, duplicate events, receipts, revocation, media redaction and group permission changes | A typed simulation of application events. One synthetic device per account. No real QR, Signal protocol, WhatsApp WebSocket or storage implementation. |
| `tests/recovery.rs` | Child process exits at five transaction boundaries. Restart twice and assert exactly what reached a separate recipient store. | The SQLite model uses synthetic data only. It establishes the recovery pattern without asserting the durability or encryption of the future app. |
| `tests/ui.rs` | A real headless GPUI window receives Enter and pointer events. A synthetic composer guard prevents sending during composition, an offline attempt preserves the draft and resize checks cover three widths. | A focused test view. Physical input methods, screen readers, desktop GPUs and the real Wasabi interface require further coverage. |
| `tests/support/visual.rs` | Exact-size PNG comparison and a changed-pixel mask. Missing baselines and layout changes fail. | The included image is synthetic. To test product screens, provide deterministic screenshots from the packaged renderer and reviewed reference images. |
| `tests/signalling.rs` | The real whatsapp-rust 0.8.0 client sends an offer to its public in-process CallFixture. The tests exercise completion and refusal of the transport send. | No live call, call audio, relay reachability or WhatsApp server. Keep the test-only SDK configuration outside release builds. |
| `checks/media.py` | Encode and decode a one-second 440 Hz Ogg Opus tone and 12 moving H.264 frames. Check duration, frequency, energy, frame count and motion. | Independent codec checks. No negotiated VoIP transport or screen-share permissions. |

## Using the test seam in Wasabi

1. Keep this testkit isolated as a test workspace. If nested in another Cargo workspace, exclude its directory from the parent workspace and keep its own lockfile. Copy the workflow to the repository root and set the job working directory to the testkit path when integrating. The supplied workflow runs as written when this package is the repository root.
2. Provide a test-only adapter between Wasabi’s application protocol interface and `ChatPort`. Translate the app's IDs to synthetic IDs at the boundary. A `Session` never crosses mock server instances. `Peer` represents an independent observer. The application being tested should keep its own projection.
3. Replace `ComposeProbe` with the production GPUI composer. Drive the same actions and inspect the peer's received messages, the visible bubble and the persisted record. Give each new intent a stable ID. Avoid matching by text alone.
4. Replace the recovery model with a test profile running the actual storage and dispatch code. Preserve the child-process interruption points and a recipient-side check independent of the sender.
5. Keep account credentials and real contact data out of PR jobs. Use a controlled device lab for actual linking, delivery, encryption, capture, permissions and two-way calls. A lab failure or missing device stays visible as a blocked check.

## Release evidence

The included `parity.toml` is the original GPUI acceptance inventory. `python3 checks/register.py` checks row structure, stable IDs, reference classification and required evidence fields. `python3 checks/register.py --release` also fails if any case remains unresolved. Add new permanent case IDs to `checks/required-ids.txt` after review. The validator checks evidence metadata only. Reviewers still verify the underlying reports, build identity and device eligibility.

The two-job workflow in `.github/workflows/wasabi-tests.yml` runs the Rust and media tests independently. It does not promote simulator successes to product passes. See `VERIFICATION.md` for the local run.

## References

[GPUI test contexts](https://gpui.rs/docs/concepts/testing/) · [Public SDK call fixture](https://github.com/oxidezap/whatsapp-rust/blob/v0.8.0/src/test_support.rs) · [GStreamer](https://gstreamer.freedesktop.org/documentation/application-development/introduction/gstreamer.html)
