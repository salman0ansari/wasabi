# WhatsApp adapter boundary

This M0 crate checks the normalized direct-send outcome against the exact
app-owned scope and prepared SDK request. It neither instantiates
`whatsapp-rust` nor selects a network or test transport. The interactive
app must only compose an explicitly approved production adapter; fixtures
belong in the independent testkit.

Pin: `e198b99849fd67638107e724153962e1a2174876`.
[The pinned send source](https://github.com/oxidezap/whatsapp-rust/blob/e198b99849fd67638107e724153962e1a2174876/src/send/mod.rs)
provides a caller-prepared message ID via `SendOptions::with_message_id`
and typed `SendResult` destination, message ID, message and DM fan-out.
A future SDK implementation should preserve exact native equality and keep
these values adapter-local. The M0 synthetic `ContentId` does not define an
SDK wire-ID codec. Prepare and persist the actual SDK ID before any send.

An exact current-scoped successful return means **HandedOff**, never
server acceptance, delivery or read. A timeout, failure or mismatch after a
possible send is **Unknown**; the caller does not retry it automatically.
Independent acknowledged or peer evidence is a different port value.

These tests exercise the app-facing projection with owned synthetic
identities only. They do not prove live pairing, device classification,
SDK runtime/storage linkage, real delivery, account recovery or parity.
