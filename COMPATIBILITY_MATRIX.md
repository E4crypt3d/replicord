# Compatibility matrix

Status: 2026-12-08. `Verified` means a command was run in this environment.
`Unverified` means no evidence exists; it is not a claim of support.

## Toolchains

| Toolchain | Scope | Result |
|---|---|---|
| rustc 1.99.1 (stable, aarch64-unknown-linux-gnu) | workspace, all features | Verified: tests, clippy, docs |
| rustc 1.89.0 (declared MSRV) | workspace, all features | Verified: full test suite |
| rustc 1.102.0-nightly | `replicord-core` under Miri | Verified: 19 lib tests; SQLite FFI is unsupported by Miri |
| 1.90–1.98 stable | workspace | Unverified; dependency MSRVs permit 1.89, CI will cover selected versions |
| Older than 1.89 | — | Unsupported |

## Platforms

| Platform | Result |
|---|---|
| Linux aarch64 (Ubuntu 26.04, kernel 7.0.0-1017-oracle) | Verified, including TCP, Unix sockets, TLS, WebSocket |
| Linux x86_64 | Unverified (same std APIs; no local runner) |
| macOS / iOS | Unverified |
| Windows | Unverified; `net::unix` is `cfg(unix)`, WebSocket/TCP code is portable |
| Android | Unverified |
| WASM | Unsupported and unverified; SQLite and threads are not wired |

## SQLite

| Engine | Version | Result |
|---|---|---|
| Bundled via `libsqlite3-sys` 0.40.0 | 3.54.1 | Verified: default build and all tests |
| System library | 3.46.1 on this host | Verified: `cargo test --workspace --no-default-features` |
| Minimum supported | 3.45.0 | Runtime guard; lower versions are rejected |
| 3.54.0 session advisory | Not applicable | `changeset_apply`/session extension is not used |

## Protocol and metadata

| Item | Version | Compatibility |
|---|---|---|
| Wire envelope | `RPLD`, version 1 | Version mismatch is a typed `IncompatibleProtocol`; no downgrade |
| Handshake protocol | 1 | Must match exactly |
| Metadata schema | 5 | v1 → v2 → v3 → v4 → v5 migration verified from a fixture; newer versions are rejected |
| Replicated-schema fingerprint | SHA-256 over table shapes and policies | Must match exactly; no automatic negotiation |
| Old peer ↔ new peer | None released | No fixture exists; requires a published previous protocol version |

## Features

| Combination | Result |
|---|---|
| Default (`bundled`) | Verified: tests, examples |
| `--no-default-features` (system SQLite) | Verified: full test suite |
| `tls` | Verified: mutual TLS, pinned identity, WebSocket over TLS |
| `tls-public` | Verified: local rustls server, explicit root store |
| `websocket` | Verified: handshake vectors, loopback TCP, Unix pair, TLS |
| All features | Verified: tests, clippy, doc, MSRV |

## Schema shapes

| Feature | Status |
|---|---|
| Rowid tables with `INTEGER PRIMARY KEY` | Supported, tested |
| Single or composite text/integer primary key | Supported, tested |
| `WITHOUT ROWID` | Supported, tested |
| Generated columns | Not replicated; recomputed locally, tested |
| Virtual tables (FTS, etc.) | Rejected at registration |
| Tables without a primary key | Rejected |
| Nullable primary-key columns | Rejected (SQLite TEXT PRIMARY KEY quirk) |
| Non-binary PK collation | Rejected at registration; `BINARY` required, tested |
| `INSERT OR REPLACE` | Supported with `recursive_triggers`; tested |
| PK updates | Captured as delete + insert; tested |
| Foreign keys | Applied through SQLite; constraint failures become conflicts; not exhaustively tested |
| Triggers that write other replicated tables | Captured through SQLite; not exhaustively tested |
| Custom collations / functions in constraints | Allowed by SQLite; not tested. Non-BINARY primary-key collation is rejected at registration. |
| Database encryption extensions | Unverified; not tested with SQLCipher |

## Transports

| Transport | Verified path |
|---|---|
| In-memory channels | All tests |
| TCP | Two file replicas over loopback |
| Unix socket | Two file replicas over a socket |
| stdio | API only; no subprocess tunnel test |
| Mutual TLS | Two replicas over loopback with pinned certificates |
| Public-CA TLS | Client handshake and framing against a local rustls server |
| WebSocket | Loopback TCP and Unix pair, ping/close/fragment rejection |
| WebSocket over mutual TLS | Two replicas over loopback |
| Cloudflare Worker | Worker script syntax checked; no live deployment |
| WireGuard / SSH / socat / cloudflared | Design supported; not exercised |

## CI configuration

The workflow runs fmt, clippy (default and all features), tests (default and all
features), MSRV, and cargo-deny licenses/bans/sources. Known gaps:

- MSRV job does not yet run `--all-features`.
- No Windows/macOS runner.
- No Miri, sanitizer, or fuzz job.
- No old-peer/new-peer fixture.
- No live transport interop test.

## CI matrix

| Job | Local evidence | CI |
|---|---|---|
| Linux stable, all features | Full suite | Ubuntu |
| MSRV 1.89, all features | Full suite | Ubuntu |
| Linux stable, no default features | Full suite against system SQLite 3.46.1 | Ubuntu |
| Miri, core library | 19 tests on nightly | Ubuntu nightly |
| Fuzzing | 1.53M executions in 60 s | Ubuntu nightly, 60 s |
| Docs with `-D warnings` | `cargo doc --all-features` | Ubuntu |
| Licenses, bans, sources, advisories | `cargo deny` pass | Ubuntu |
| macOS, Windows | Not run locally | Build/test jobs added, unverified |
