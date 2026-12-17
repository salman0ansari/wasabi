# Wasabi M0 · Media staging policy

This is a pure policy crate for the greenfield media boundary, not an app feature. The app coordinator supplies canonical account/link/chat/operation identity, a bounded attachment ordinal, an explicit reviewed origin and a monotonic policy revision/deadline. No path, media bytes, native library, cryptography, provider feature, device, network client or UI enters this crate.

- **Draft staging:** only the local selection can authorize a bounded copy. The trusted vault adapter must retain the held input's exact immutable bytes, commit an encrypted object, and report matching binding, byte count, revision and opaque commitment. A forged receipt is not a substitute for an audited adapter.
- **Preview:** an ordinary explicitly reviewed local selection or verified received original gets a transient decode limit. The restricted decoder must re-enforce actual dimensions, bytes, duration, resources and cancellation. A document gets no preview authority.
- **Export:** only the verified received original gets a one-use authorized byte ceiling for a later local no-clobber write. Paths, verified copy, and export receipts belong to the platform boundary. It grants no upload or cache authority.
- **Upload:** draft staging is never Send consent. A claim consumes a separate exact, short-lived Send review for the staged artifact; an unqualified transport cannot claim work. Even an authorized handoff remains distinct from exact upload acceptance; Unknown never reclaims the same transfer. A matching evidence report may reconcile it without replay. Upload acceptance is not message acceptance, delivery, read or even authorization to enqueue a message.

The review TTL gates copy/preview/export, not durability after the vault commits. Recheck the policy revision before using a staged attachment; a stale lock/unlock or privacy ABA cycle cannot revive old authority. A disk-backed coordinator still needs atomic ownership, persisted attempt ownership and evidence handling; this crate does not implement them. Numeric limits are intentionally conservative M0 probes, not advertised limits for WhatsApp.

No AV-01, CALL or FILE case is closed, and the pinned upload, Decline and Event blockers remain unchanged.

## Inert PNG decoder receipt

The receipt seam freezes one explicit preview plan, exact attachment binding, origin, opaque commitment and issue number against the owned bounded bytes. It cross-checks the pinned still-PNG dimensions before planning and accepts only the current scope's exact WDR1 length/geometry after a trusted broker reports clean child exit and EOF. WDR1 contains no identity; the eventual broker must bind the dedicated anonymous pipes and child lifecycle to that exact issue. A forged report is not evidence. The result exposes only inert geometry, never pixels.

No process can be authorized by this crate. The live capability stays unavailable until a separately qualified restricted launcher is available. No automatic preview, filesystem, subprocess, decoder mount, provider, playback, upload or cache effect is exposed by this seam.

## Optional media-only checks

The media policy is its own Cargo workspace. It reuses the checked-in canonical `../domain` crate and has no registry dependencies. From the repository root, run:

```sh
cargo metadata --locked --offline --manifest-path crates/media/Cargo.toml --format-version 1
cargo check --locked --offline --manifest-path crates/media/Cargo.toml
```

This does not resolve Studio or GPUI, run the decoder, load native libraries or start any provider code. The sibling `apps/decoder` and `tools/media-feasibility` remain separate opt-in synthetic feasibility tools; neither is a dependency or launcher for this policy.
