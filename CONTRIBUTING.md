# Contributing to Wasabi

Use the repository-pinned toolchain. Check the root Studio workspace and the independently locked backend separately:

```sh
cargo fmt --all -- --check
cargo fmt --manifest-path backend/Cargo.toml --all -- --check
cargo test --locked --all-targets
cargo test --locked --manifest-path backend/Cargo.toml --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --manifest-path backend/Cargo.toml --all-targets -- -D warnings
```

Use deterministic fixtures for tests. Never add actual account databases,
pairing codes, phone numbers, message contents, or media keys to test data or
logs. Keep upstream types and connection details out of the UI and storage
contracts. Visible workflows should show truthful loading, empty, and error
states and work with keyboard focus.

Use focused conventional commits. Note user-visible changes under
**Unreleased** in [CHANGELOG.md](CHANGELOG.md). Contributions use the
repository’s [MIT license](LICENSE).
