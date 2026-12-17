# Existing Workspace admission

Unregistered composition for the trusted local controller. It binds one
already selected existing file and its opaque vault item, account and
generation. An explicit action creates the typed key request. Lock or a
different selection cancels that request before a result can be applied.
Only an exact response can borrow its bytes into the existing SQLCipher
opener. Application admission alone recovers that same writer before it
can yield the Workspace actor, and transfers it once.

No controller or real key reader is provided; there is no filesystem
discovery, provider, create-on-missing, plaintext fallback or operational
unlock. UI code gets neither the path nor the key. The fixtures use only
owned synthetic encrypted files and the actual opener/writer/actor APIs.

## Offline fixture

This package has its own lock; it is not a member of the native launcher
or the repository root workspace. After the locked crates are available,
run the test in an isolated environment with networking disabled:

```sh
cargo test --locked --offline --manifest-path crates/local-vault/Cargo.toml \
  --test existing_workspace
```
