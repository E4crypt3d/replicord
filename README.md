# Replicord

Embeddable, peer-to-peer replication for SQLite databases. Independent replicas
capture their own writes, exchange only what a peer is missing, and apply
operations idempotently without a central service.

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
a WebSocket relay, a Cloudflare Worker tunnel, or an in-memory pipe all work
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

## Documentation

- [Limitations](docs/limitations.md) — read this before designing around the crate.
- [Architecture](docs/architecture.md)
- [Transports](docs/transports.md), including the
  [Cloudflare Worker example](crates/replicord/examples/cloudflare-worker/worker.js)
- [Security](docs/security.md)
- [Performance](docs/performance.md) — measured, with method and hardware.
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
