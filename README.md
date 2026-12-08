# Replicord

Embeddable, peer-to-peer replication for SQLite databases. Independent replicas
capture their own writes, exchange only what a peer is missing, and apply
operations idempotently without a central service.

## At a glance

| | |
|---|---|
| **Model** | Per-row operation log with exact version vectors and per-origin counters |
| **Schema** | Ordinary SQLite tables with a `NOT NULL` primary key; no rewrite to CRDT tables |
| **Conflict policy** | Report-only by default; opt-in deterministic LWW or a custom resolver |
| **Capture** | In the business transaction through SQLite triggers |
| **Durability** | Business row and log rows commit or roll back together |
| **Transports** | Any blocking `Read + Write`: TCP, Unix socket, stdio, mutual TLS, WebSocket/`wss`, byte relays |
| **Onboarding** | Logical snapshot import or LWW merge; no database-file copy during sync |
| **License** | MIT |
| **Status** | Pre-release; not certified production-ready. Start with [Limitations](docs/limitations.md). |

## Install

The crates are not published yet. For a local checkout, use path dependencies:

```toml
[dependencies]
replicord = { path = "../replicord/crates/replicord" }
```

The default feature compiles SQLite from source. With
`default-features = false` the crate links the system SQLite, which must be
3.45.3 or newer.

```rust
use replicord::{PeerId, Replica, ReplicaConfig};

let mut replica = Replica::open("/path/app.db", ReplicaConfig::new(PeerId::random()?))?;
replica.connection().execute_batch(
    "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)",
)?;
replica.register_table("notes")?;

replica.connection().execute("INSERT INTO notes(body) VALUES (?1)", ["hello"])?;
```

Synchronization runs over any `MessageStream` implementation, so a TCP socket,
a WebSocket relay, a Cloudflare Worker byte relay, or an in-memory pipe all work
without touching the replication engine.

```rust
replicord::synchronize(&mut replica, &mut stream, replicord::Role::Initiator, &config)?;
```

## Status

Pre-release. The SQLite engine, conflict policies, and protocol are implemented
and tested for the guarantees below. Optional features add mutual TLS over TCP (`tls`), public-CA TLS
(`tls-public`), and WebSocket/`wss` transport (`websocket`); plain TCP, Unix sockets,
stdio, and any `Read + Write` work without them, so WireGuard, SSH,
`cloudflared`, `socat`, and Cloudflare Worker relays are supported. Do not
deploy this as the only copy of data.

## Guarantees in this phase

- A business write and its replication-log rows commit in one SQLite
  transaction, or neither does.
- Operation identity is `(origin peer, per-origin counter)`, with no gaps in
  the applied log, so a version vector is an exact statement of what a replica
  holds.
- Applying is idempotent; duplicates are ignored after validation.
- An operation whose dependencies have not arrived is stored in a bounded
  pending buffer, never applied out of order.
- A peer acknowledgement is recorded only after the receiver's transaction
  commits; a crash between commit and acknowledgement re-sends, never skips.
- Remote data never overwrites local data silently. Unresolvable concurrent
  writes are persisted with their reason and surfaced through
  `Replica::conflicts()`.
- Opt-in per-table/per-column policies (deterministic last-writer-wins, custom
  resolvers) converge regardless of delivery order; the default remains
  report-only.
- Peers negotiate protocol version and replicated-schema fingerprint, and
  reject mismatches with typed errors before touching data.
- Every received frame is size-limited and validated before a transaction
  starts; hostile input produces typed errors, not panics.

## Not guaranteed

- No central service, cloud relay, or coordination server is required or
  operated. Peer discovery, NAT traversal, and relay availability are the
  application's responsibility.
- No at-rest encryption. Use an encrypted volume if the SQLite file must be
  protected; TLS protects only data in transit.
- No first-class counter, set, text, list, or fractional-index CRDT types.
  Report-only and scalar LWW are the defaults; counters can be modelled as an
  append-only log or a custom resolver.
- No automatic handling of locally generated `INTEGER PRIMARY KEY` collisions.
  Use UUID/ULID keys when several replicas insert rows.
- No certificate rotation or revocation list; a peer is revoked by removing its
  certificate from the pinned set.
- A snapshot can seed a fresh replica or merge LWW rows into one with local
  rows. A snapshot target cannot serve history below its base vector, and
  custom columns are not merged.
- No production-readiness claim. Read [Limitations](docs/limitations.md) before
  relying on the crate.

## Project status

Not production-ready. The replication core is implemented and tested; the
remaining blockers are tracked in [Production readiness](PRODUCTION_READINESS.md)
and [Roadmap](ROADMAP.md). Read [Limitations](docs/limitations.md) before
designing around the crate.

## Documentation

- [Limitations](docs/limitations.md) — read this before designing around the crate.
- [Architecture](docs/architecture.md) and
  [architecture decisions](ARCHITECTURE_DECISIONS.md).
- [Transports](docs/transports.md), including the
  [Cloudflare Worker example](crates/replicord/examples/cloudflare-worker/worker.js)
- [Security](docs/security.md), [threat model](THREAT_MODEL.md), and
  [security audit](SECURITY_AUDIT.md).
- [Performance](docs/performance.md), [benchmark results](BENCHMARK_RESULTS.md),
  and [performance plan](PERFORMANCE_PLAN.md).
- [Security policy](SECURITY.md), [Rust engineering standards](RUST_ENGINEERING_STANDARDS.md), and
  [unsafe-code audit](UNSAFE_CODE_AUDIT.md).
- [Distributed design](DISTRIBUTED_SYSTEMS_DESIGN.md), [failure recovery
  matrix](FAILURE_RECOVERY_MATRIX.md), and [compatibility matrix](COMPATIBILITY_MATRIX.md).
- [Edge case catalog](EDGE_CASE_CATALOG.md) and [test coverage](TEST_COVERAGE_REPORT.md).
- [Snapshot onboarding and merge](docs/snapshot.md).
- [Roadmap](ROADMAP.md), [development log](DEVELOPMENT_LOG.md), [production
  readiness](PRODUCTION_READINESS.md).
- [Research and decisions](research.md), [plan](plan.md), [checklist](todo.md).

## Development

```sh
cargo test --workspace
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo run --release -p replicord --example perf
cargo run -p replicord --example tcp_two_peers
cargo run -p replicord --all-features --example websocket_two_peers
```

MSRV is 1.89. SQLite is bundled by default; depend on `replicord-sqlite` with
`default-features = false` to link a system SQLite 3.45.3 or newer instead.

## License

MIT.
