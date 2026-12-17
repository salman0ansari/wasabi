# Scoped vault key boundary

This crate does not unlock the app, select a key backend, read D-Bus, or create
or import keys. It defines the one-use contract for a future explicit unlock:
one existing, preselected opaque item; exact local account, generation and
Workspace-database purpose; a binary 32-byte borrow only into the existing,
owned encrypted database opener. That opener must validate the authenticated
profile's account and generation before it can confer read authority.
No protocol or attachment key is interchangeable.

The checked GPUI lock resolves `oo7 0.7.3`
(`3ec8290d90d67eebc9b4cbd26536f222c52a4ef99c449ee4d462057e70af2fc8`).
Its stable encrypted constructor rejects failed negotiation; the generic
constructor can fall back to plaintext. The default-collection helpers may
create a collection. The stable public item API cannot reopen a preselected
opaque item without a collection search, and checking search results or
metadata separately from a secret fetch does not provide an atomic
exact-item proof. We therefore wire none of those APIs as a production
fallback or claim their discoveries as trusted results from this contract.

Without a supported exact existing-item reader, vault unlock remains
unavailable. The synthetic tests cover only typed lifecycle and borrowed
authorization decisions, not an operating-system service or key memory erasure.
