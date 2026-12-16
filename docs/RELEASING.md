# Building a Studio Linux bundle

The bundle contains the new native Studio app. The version comes from
`apps/studio/Cargo.toml`. This build does not publish anything or include a
live WhatsApp session worker.

On Linux x86-64, from the repository root:

```sh
mkdir -p dist
cargo fetch --locked --target x86_64-unknown-linux-gnu
./packaging/studio/build.sh dist
```

The script builds offline from the root lockfile and writes the archive and its
SHA-256 checksum to `dist/`. Run `packaging/studio/verify.sh` with the
archive path to check its contents and installer using disposable local data.

Verify the Studio and backend suites before distributing a bundle. Do not
present local fixture results as proof of account linking or message delivery.
