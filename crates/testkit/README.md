# Wasabi offline testkit

This testkit is development-only. Production Studio has no dependency on it, no test endpoint override and no fake transport.

`bash crates/testkit/checks/foundation.sh` runs the dependency-free messaging simulator and validates all 107 acceptance rows in an isolated Linux network namespace. It needs Rust 1.100.1, rustfmt and Python 3.11 or newer. It does not start Studio, execute a WhatsApp request or assert an application pass. An unavailable namespace fails the check.

The [standalone seed](fixtures/standalone/) is the synthetic lab from the planning phase. The original archive SHA-256 is `adabcc664e29232d47e0fc477f4c78e3e65edfb2864c73a976480c0f74f7fa94`. Its Cargo workspace is isolated from Studio; the import adds an explicit workspace declaration and removes one trailing blank line. Its seed lockfile and scenario sources are unchanged. Its recorded 18 local checks are historical seed evidence. The PR foundation does not run the seed’s SQLite crash model, GPUI probe, SDK signalling or codec checks. Their dependencies are not consulted during the foundation run.

The product parity register starts with every case unrun. Store genuine app-boundary evidence separately from model results, and keep real peer, graphics, audio and hardware requirements visible.
