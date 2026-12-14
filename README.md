# Replicord

**Peer-to-peer replication for SQLite, with no central service.**

Each replica keeps its own ordinary SQLite database. Writes are captured in the
same transaction as the change itself. Two replicas connect, exchange only the
operations the other is missing, and apply them idempotently. Conflicts are
never applied silently: they are merged by a rule you choose, or recorded for
you to review.

Replicord is a synchronous Rust library. Your application owns the SQLite
connection and the network connection. Replicord owns the operation log, the
sync protocol, and the apply engine.

- **Version:** 0.1.0 (first public release)
- **License:** MIT
- **MSRV:** Rust 1.89
- **Wire protocol:** v1 · **Stored metadata:** v5

## Contents

- [What it is, and what it is not](#what-it-is-and-what-it-is-not)
- [Why](#why)
- [How it works](#how-it-works)
- [At a glance](#at-a-glance)
- [Install](#install)
- [Quick start](#quick-start)
- [Run the examples](#run-the-examples)
- [Guarantees](#guarantees)
- [Boundaries](#boundaries)
- [Documentation](#documentation)
- [Prompt for AI agents](#prompt-for-ai-agents)
- [Development](#development)

## What it is, and what it is not

| Replicord is | Replicord is not |
|---|---|
| Replication between independent SQLite files | A server, a cloud sync service, or a hosted database |
| Schema-preserving: your tables stay ordinary SQL tables | A rewrite of your tables into CRDT document tables |
| Transport-independent: any ordered byte stream works | A network stack: it does no discovery, NAT traversal, or relaying |
| Offline-first: every replica writes locally, syncs later | A system that needs every peer online at once |
| Explicit about conflicts: report, last-writer-wins, or your resolver | Silent overwriting of concurrent changes |

## Why

Copying a SQLite file is not replication. A copy is stale the moment it is made,
WAL files do not travel with it, and two diverging copies cannot be merged.

Replicord instead replicates the *changes*:

- A write and its replication-log entries commit together, or not at all.
  A rolled-back write leaves no log rows behind.
- Each operation has a stable identity `(origin peer, counter)`. Replicas
  exchange version vectors, so each side can state exactly what it holds and
  send only what the peer lacks.
- Applying an operation twice is a no-op. A crash between the receiver's
  commit and its acknowledgement causes a resend, not data loss and not a
  duplicate.
- Concurrent writes to the same value are surfaced, not hidden. The default
  keeps your local value and records the conflict. You opt in to automatic
  last-writer-wins, per table or per column, when that is the rule you want.

## How it works

```text
  replica A                                   replica B
  ─────────                                   ─────────
  INSERT INTO notes … ──┐
                        ├─ same transaction ─► _replicord_ops
  triggers capture      │                      (origin, counter)
  the change            ┘

  sync session:
    Hello { version vector, schema fingerprint } ──►
    ◄── Ops (only what A is missing)
    (apply in one transaction, then) Ack ──►
    ──► Ops (only what B is missing) ──► Ack (after commit)
```

Three crates do the work, behind one facade:

| Crate | Job |
|---|---|
| `replicord-core` | Operation model, version vectors, wire messages, sync state machine. No I/O, no SQLite. |
| `replicord-sqlite` | Capture triggers, operation log, pending buffer, apply engine. |
| `replicord-transport` | Framing over any blocking byte stream: TCP, Unix socket, stdio, mutual TLS, WebSocket. |
| `replicord` | The facade most applications depend on. |
| `replicord-testing` | In-memory transport and test helpers. |

Because the core performs no I/O, the same engine runs over a loopback socket,
a WireGuard tunnel, a WebSocket relay, or an in-memory pipe in a test, without
change. See [Architecture](docs/architecture.md) for the full picture.

## At a glance

| | |
|---|---|
| **Model** | Per-row operation log, exact version vectors, per-origin counters |
| **Schema** | Ordinary tables with a `NOT NULL` primary key; no table rewrite |
| **Capture** | Triggers inside your business transaction |
| **Conflicts** | Report-only by default; opt-in LWW or custom resolver, per table/column |
| **Durability** | Business row and log rows commit or roll back together |
| **Transports** | Any blocking `Read + Write`: TCP, Unix socket, stdio, mutual TLS, WebSocket/`wss`, byte relays |
| **Onboarding** | Logical snapshot import or LWW merge; no database-file copy during sync |
| **Change classes** | NULL, INTEGER, REAL, TEXT (valid UTF-8), BLOB |
| **License** | MIT |

Every limit that matters is documented, with the defaults, in
[Limitations](docs/limitations.md) and the [Protocol](docs/protocol.md).

## Install

From the release tag:

```toml
[dependencies]
replicord = { git = "https://github.com/E4crypt3d/replicord", tag = "v0.1.0" }
```

The default `bundled` feature compiles SQLite from source, so no system SQLite
is needed. To link a system SQLite instead (3.45.3 or newer; see
[Compatibility](COMPATIBILITY_MATRIX.md) for the exact rules):

```toml
replicord = { git = "https://github.com/E4crypt3d/replicord", tag = "v0.1.0", default-features = false }
```

For a local checkout, use a path dependency to `crates/replicord`.

### Optional features

| Feature | What it adds |
|---|---|
| `bundled` (default) | Compiles SQLite from source |
| `tls` | TCP + mutual TLS with pinned Ed25519 certificates; the certificate proves peer identity |
| `tls-public` | TLS client using system roots (public-CA servers; no pinned replica identity) |
| `websocket` | WebSocket client and server (`wss` when combined with `tls`) |

Plain TCP, Unix sockets, and stdio need no feature. Nothing is enabled by
default except `bundled`, so plain configurations carry no TLS or WebSocket
code and no encryption. Choose the carrier that matches your trust boundary;
see [Transports](docs/transports.md) and [Security](docs/security.md).

## Quick start

Open a replica, create your normal table, register it, and write through the
Replicord connection:

```rust
use replicord::{PeerId, Replica, ReplicaConfig};

let mut replica = Replica::open("/path/app.db", ReplicaConfig::new(PeerId::random()?))?;
replica.connection().execute_batch(
    "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)",
)?;
replica.register_table("notes")?;

replica.connection()
    .execute("INSERT INTO notes(body) VALUES (?1)", ["hello"])?;
```

That insert is now in the operation log, in the same transaction. Sync runs
over any `MessageStream`:

```rust
use replicord::{synchronize, Role, SyncConfig};

let report = synchronize(&mut replica, &mut stream, Role::Initiator, &SyncConfig::default())?;
```

`Role::Initiator` pulls and pushes in one session; a second replica runs the
same call with `Role::Responder` on its end of the stream. A complete,
runnable two-peer program over a real TCP socket is
[`crates/replicord/examples/tcp_two_peers.rs`](crates/replicord/examples/tcp_two_peers.rs).

Two requirements are worth knowing before you start. Both are in the
[Limitations](docs/limitations.md) with the reason for each:

- **Write through the Replicord connection.** Capture triggers call a
  connection-scoped function, so a write from another connection fails loudly
  instead of being silently missed.
- **Rows created on several replicas need globally unique primary keys.**
  Locally generated `INTEGER PRIMARY KEY` values collide across replicas; use
  UUIDs, ULIDs, or peer-scoped ids for rows created in more than one place.

## Run the examples

```sh
cargo run -p replicord --example two_peers                 # in-memory, two replicas
cargo run -p replicord --example tcp_two_peers             # real TCP socket, file-backed
cargo run -p replicord --example offline_reconnection      # edit offline, reconnect, converge
cargo run -p replicord --example custom_conflict_resolution
cargo run -p replicord --example snapshot_onboarding       # seed a fresh replica
cargo run -p replicord --features websocket --example websocket_two_peers
```

Benchmark and diagnostic examples (`perf`, `perf_file`, `query_plans`,
`soak`, `alloc_profile`) live in the same directory. The browser-facing relay
example is a complete Cloudflare Worker in
[`crates/replicord/examples/cloudflare-worker/`](crates/replicord/examples/cloudflare-worker/).

## Guarantees

- A business write and its replication-log rows commit in one SQLite
  transaction, or neither does.
- Operation identity is `(origin peer, per-origin counter)` with no gaps in
  the applied log, so a version vector is exact: it states precisely what a
  replica holds.
- Applying is idempotent. Duplicates are recognised after validation and
  ignored.
- An operation whose dependencies have not arrived is parked in a bounded
  pending buffer: never applied out of order, never dropped, and restored
  across restarts.
- A peer acknowledgement is recorded only after the receiver's transaction
  commits. A crash in between re-sends; it never skips.
- Remote data never overwrites or deletes local data silently. Concurrent
  writes that cannot be merged are persisted with their reason and returned
  by `Replica::conflicts()`.
- Opt-in policies converge regardless of delivery order: deterministic
  last-writer-wins per table or column, or a custom resolver you register by
  name. The default stays report-only.
- Peers negotiate protocol version and a replicated-schema fingerprint
  (table shapes *and* merge policies) and reject mismatches with typed errors
  before any data is touched.
- Every received frame is size-limited and validated before a transaction
  starts. Hostile input produces typed errors, not panics.
- History pruning is peer-aware: it removes only what every known peer has
  acknowledged, keeps LWW winners, and answers a peer that needs pruned
  history with a typed `HistoryPruned` error plus the snapshot path, never a
  silent reset.

## Boundaries

Read these before you build on Replicord. Each one is deliberate, and each
names what to do instead in [Limitations](docs/limitations.md).

- **Not a server.** No peer discovery, NAT traversal, or relay service.
  Connect peers yourself: TCP, TLS, a VPN, an SSH tunnel, `socat`, or a byte
  relay you operate.
- **Report-only does not merge.** The default records concurrent writes as
  conflicts and keeps the local value. Choose LWW or a resolver per table or
  column if you want automatic merging.
- **Plain transports are unauthenticated.** TCP, Unix sockets, and stdio
  provide no confidentiality or peer proof. Enable mutual TLS, or terminate
  TLS in front of your carrier and report the proven identity.
- **No at-rest encryption.** TLS protects data in transit. The database file
  itself is plain; use an encrypted filesystem or volume if you need more.
- **Snapshots are trusted input.** They are integrity-checked, not signed.
  Only import snapshots from a source you trust, and move the bytes yourself.
- **No CRDT column types.** There are no built-in counter, set, text, list, or
  fractional-index types. Use an append-only table, a custom resolver, or
  store large blobs outside replicated rows.
- **No QUIC, Iroh, or libp2p transport yet.** The `MessageStream` boundary
  admits them; see [Transports](docs/transports.md) for why they are not in
  this release.
- **Not independently audited.** 0.1.0 has an internal security review, not a
  third-party audit. See [SECURITY.md](SECURITY.md) before reporting or
  relying on anything.

## Documentation

Start with the three guides, then follow the topic you need.

### Start here

- [Architecture](docs/architecture.md). crates, capture, causality, sync
  session, storage layout, failure behaviour.
- [Limitations](docs/limitations.md). every boundary above, itemised, with
  the required application behaviour for each.
- [Transports](docs/transports.md). choosing a carrier, timeouts and frame
  budgets, tunnels, the Cloudflare Worker relay, and bridge rules.

### Core behaviour

- [Conflicts](docs/conflicts.md). report-only, last-writer-wins, custom
  resolvers, and how to choose a policy per table or column.
- [Protocol](docs/protocol.md). framing, messages, session flow, validation
  order, versioning, and default limits.
- [Recovery](docs/recovery.md). backup restores, far-behind peers, snapshot
  and copy seeding, pruning, and crash behaviour.
- [Snapshots](docs/snapshot.md). onboarding a fresh replica, and merging a
  snapshot into a replica that already has LWW rows.

### Security and evidence

- [Security guide](docs/security.md). trust model, what is checked before
  data is touched, and denial-of-service bounds.
- [SECURITY.md](SECURITY.md) · [Threat model](THREAT_MODEL.md) ·
  [Security audit](SECURITY_AUDIT.md) (internal review) ·
  [Unsafe-code audit](UNSAFE_CODE_AUDIT.md)
- [Performance](docs/performance.md) and
  [benchmark results](BENCHMARK_RESULTS.md). measured numbers, with the
  hardware, workload, and exact commands. Nothing is extrapolated.
- [Compatibility matrix](COMPATIBILITY_MATRIX.md).
  what is *verified* versus *unverified* for each Rust/SQLite/protocol
  combination.
- [Failure recovery matrix](FAILURE_RECOVERY_MATRIX.md) ·
  [Edge case catalog](EDGE_CASE_CATALOG.md) ·
  [Test coverage report](TEST_COVERAGE_REPORT.md) ·
  [Production readiness](PRODUCTION_READINESS.md)

### Project records

- [Changelog](CHANGELOG.md) · [Roadmap](ROADMAP.md) ·
  [Release procedure](RELEASING.md)
- [Architecture decisions](ARCHITECTURE_DECISIONS.md) ·
  [Distributed systems design](DISTRIBUTED_SYSTEMS_DESIGN.md)
- [Research](research.md) · [Plan](plan.md) · [Checklist](todo.md) ·
  [Development log](DEVELOPMENT_LOG.md) ·
  [Engineering standards](RUST_ENGINEERING_STANDARDS.md)

## Prompt for AI agents

Working with an AI coding agent? Paste this prompt, then your task. It encodes
the rules in [AGENTS.md](AGENTS.md), so the agent follows them even when it
does not open that file first.

### Integrating Replicord into an application

```text
Integrate Replicord (Rust, v0.1.0) into this application for peer-to-peer
SQLite replication. Follow these rules:

1. Read first: README.md, docs/limitations.md, docs/architecture.md, and the
   guide for your topic (docs/conflicts.md, docs/transports.md,
   docs/security.md, docs/recovery.md, docs/snapshot.md). Do not guess API
   behaviour that these documents state.
2. Keep the core generic. Do not put this application's table names, field
   names, or business rules into replicord or replicord-core. Express
   application rules through TablePolicy and named custom resolvers.
3. Open each database once through Replica and write only through that
   connection. Writes from other connections to registered tables fail by
   design; do not work around this.
4. Register every replicated table (NOT NULL primary key, BINARY collation).
   For rows created on multiple replicas, generate globally unique primary
   keys (UUID/ULID/peer-scoped ids). never rely on SQLite-assigned
   INTEGER PRIMARY KEY values.
5. Choose a conflict policy per table or column explicitly. Default to
   report-only unless the application has a stated merge rule. Any custom
   resolver must be deterministic: same input, same output, on every replica.
6. Pick a transport deliberately. Plain TCP/Unix/stdio is unauthenticated;
   use mutual TLS (feature `tls`) or a TLS-terminating tunnel with a proven
   identity, and set peer_id from the verified certificate. Keep frame-size
   limits consistent on both ends; set timeouts.
7. Sync with synchronize() and check the SyncReport (including `stalled`).
   Surface Replica::conflicts() in the application; never discard a conflict
   silently. Dismiss conflicts only after the application has handled them.
8. Never copy a live database file as a sync mechanism, never edit
   _replicord_* tables by hand, and never reuse a peer identity. New replicas
   join by snapshot import (Replica::snapshot / import_snapshot) or by
   incremental sync.
9. Prune history only with prune_history() and a deliberate PrunePolicy, and
   only after new replicas are bootstrapped. Handle Error::HistoryPruned by
   seeding the peer from a snapshot.
10. Add tests that two file-backed replicas converge for your schema,
    including an offline-edit/reconnect case and a concurrent-edit case.
    Run: cargo test --workspace --all-features
        cargo clippy --workspace --all-targets --all-features -- -D warnings
        cargo fmt --all -- --check
    Report which commands you ran and their results. Do not claim a check
    passed that you did not run.
11. Document any limitation you hit in docs/limitations.md terms: what
    happens, and what the application must do instead. Do not stub behaviour
    with todo!(), unimplemented!(), or silently wrong return values.
```

### Contributing to the Replicord repository

```text
Work on the Replicord repository. Follow AGENTS.md exactly; in particular:

1. Research before design: verify dependencies, versions, and behaviour
   against primary sources (upstream source, official docs, crates.io
   metadata). Record URLs and the observation date. Never invent a version,
   capability, benchmark, or security guarantee.
2. Reproduce before fixing: write the failing test or minimal reproducer,
   run it, and confirm the failure before changing code.
3. Implement the smallest correct change. Preserve every invariant in
   plan.md section 1 (atomic business+log commit, cursors advance only after
   durable apply, no silent discard, no clock-based causality, LWW opt-in and
   deterministic, transport independent of the storage engine).
4. No placeholders, no unwrap/expect on peer-controlled input, no panics from
   library code, no todo numbers or checklist references in source comments.
   Typed errors for every failure path.
5. Tests are part of the change: positive, negative, boundary, and
   failure-injection cases for every behaviour change.
6. Run and report exact results for:
       cargo test --workspace --all-features
       cargo clippy --workspace --all-targets --all-features -- -D warnings
       cargo fmt --all -- --check
       cargo doc --workspace --no-deps --all-features
7. Update docs and CHANGELOG.md in the same change as any behaviour or
   compatibility change. Mark todo.md items only with evidence.
8. Finish with the AGENTS.md end-of-phase report: what was implemented, files
   touched, tests run with results, known limitations, remaining risks, next
   steps. State plainly what you could not verify.
```

## Development

```sh
cargo test --workspace --all-features
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo doc --workspace --no-deps --all-features
```

The workspace holds five crates: `replicord` (facade), `replicord-core`
(protocol and sync state machine), `replicord-sqlite` (capture and apply),
`replicord-transport` (TCP, TLS, WebSocket), and `replicord-testing` (test
harness). Contributions follow [AGENTS.md](AGENTS.md); the release gate is in
[RELEASING.md](RELEASING.md).

## License

MIT. See [LICENSE](LICENSE).
