# Local verification · 17 December 2026

Linux x86-64 · Rust 1.100.1 · GPUI 0.3.0 · whatsapp-rust 0.8.0 · GStreamer 1.26.2

| Local check | Result |
| --- | --- |
| Rust formatting and Clippy with warnings denied | Passed |
| Messaging simulator | 11 passed |
| SQLite recovery | 1 passed across five interruption points and two restarts per point |
| SDK signalling | 2 passed |
| Headless GPUI and PNG comparator | 2 passed |
| Synthetic GStreamer audio and video | 2 passed |
| Acceptance register | All 107 cases valid and unrun |
| Negative validation | Missing evidence, duplicate or deleted IDs and invalid exclusion were rejected |
| Release check | Correctly refused qualification with outstanding product cases |

The 18 automated tests cover this testkit. No test was run against the actual desktop app, a live account or hardware. The GitHub Actions workflow was checked locally for YAML structure. It has not run on a GitHub-hosted runner.
