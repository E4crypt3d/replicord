# Releasing Replicord

The workspace publishes five crates in dependency order. The facade is last:
consumers can only resolve it after every internal version exists on crates.io.

## Prerequisites

- A clean `master` at the release commit.
- `CARGO_REGISTRY_TOKEN` with publish rights for every crate, or a prior
  `cargo login`.
- The release commit passes the full gate below.
- Version numbers in `Cargo.toml` and all path dependencies match.

## Verification gate

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
cargo +1.89.0 test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
cargo deny check advisories bans licenses sources
node --check crates/replicord/examples/cloudflare-worker/worker.js
cargo publish --dry-run -p replicord-core
```

`cargo publish --dry-run` for a dependent crate needs its internal
dependencies already on crates.io; that is why the order below matters.

## Publish order

1. `replicord-core`
2. `replicord-sqlite`
3. `replicord-transport`
4. `replicord-testing`
5. `replicord`

Wait for the index to show each version before publishing the next one. A
simple loop that retries on index propagation is in
`.github/workflows/release.yml`.

```sh
for crate in replicord-core replicord-sqlite replicord-transport replicord-testing replicord; do
  cargo publish -p "$crate"
done
```

`replicord-testing` depends on `replicord-sqlite`; publishing it after the
SQLite crate avoids the dev-dependency cycle between them.

## Tag and release

```sh
git tag -a v0.1.0 -m "Replicord 0.1.0"
git push origin v0.1.0
```

Create the GitHub release from the tag with the matching `CHANGELOG.md`
section. Do not move a tag after publication; publish a patch release instead.

## If a crate is wrong

- Within 72 hours, `cargo yank --version 0.1.0 <crate>` stops new resolutions.
  Yanking does not delete the crate and does not break existing lockfiles.
- Fix forward with `0.1.1`; never reuse a published version.
- If the facade is affected, yank it first so new builds do not resolve the
  broken set.
