# Threat model

Status: 2026-12-08. Scope: the Replicord crates, the SQLite database they own,
and the transports in `replicord-transport`. It does not cover the host
application, its authorization rules, or the network edge.

## Assets

1. **Business data integrity.** Rows must not be silently overwritten or lost.
2. **Replication metadata integrity.** The operation log, clock, pending queue,
   conflict records, and schema registrations.
3. **Peer identity.** The configured replica id and, with mutual TLS, the
   certificate binding.
4. **Availability.** The local database must remain writable and recoverable.
5. **Confidentiality of data in transit.** Provided only when TLS is enabled.

## Adversaries

| Adversary | Capability | In scope |
|---|---|---|
| Unauthenticated network client | Connect to a listener, send arbitrary bytes, replay frames | Yes |
| Authenticated peer | Follow or violate the protocol, send forged operations within its identity, lie about progress | Partially; a peer is trusted not to be Byzantine after authentication |
| Malicious local process | Read or write the database file, open the same database | Partially; file permissions are the operator's responsibility |
| Operator error | Restore an old backup, clone a disk, edit metadata by hand | Yes, as a recovery problem |
| Supply-chain attacker | Compromise a dependency | Out of scope except for dependency auditing |

There is no protection against a peer that has both valid credentials and write
access to the database, nor against an attacker who can read the SQLite file.
At-rest encryption is not implemented.

## Trust boundaries

1. **Frame decoding** (`Message::decode`). Untrusted bytes become typed messages.
   Checks: frame size before allocation, magic, wire version, exact envelope
   consumption, bounded operation/dependency/summary counts, signed integer
   ranges.
2. **Protocol handshake.** Version, schema fingerprint, self-connection, and
   transport identity are checked before any store transaction.
3. **SQLite registration.** Only locally registered table and column names are
   used to build SQL; identifiers are quoted. Peer-supplied names are never
   interpolated into SQL.
4. **Apply.** Every operation is validated against the local registry, the
   primary-key arity, and the column set before the data statement runs.
5. **Transport.** Mutual TLS pins certificates; public-CA TLS proves the host
   only; WebSocket bearer tokens authenticate an upgrade request; plain TCP and
   stdio provide no authentication.
6. **Custom resolver.** Application code called during apply. It is trusted to be
   deterministic and non-panicking; a panic is being converted to a typed error
   (see residual risk R-03).

## Controls

| Threat | Control | Where |
|---|---|---|
| Oversized frame / message | 16 MiB default cap checked before allocation | `protocol.rs`, `FramedStream`, WebSocket |
| Malformed serialization | Bounded postcard decoding, full-envelope consumption, typed errors | `Message::decode`, `Op::validate` |
| Integer overflow | `u64`/`i64` range checks, `try_from`, saturating arithmetic on budgets | `value.rs`, `op.rs`, budgets |
| Forged peer identity | TLS certificate hash must equal the handshake id | `sync.rs::check_transport_identity` |
| Unauthorized peer | Pinned certificate set; WebSocket `Authorization` | `tls.rs`, `websocket.rs` |
| Replay | Idempotent apply by `(origin, counter)` | `store.rs::consider` |
| Duplicate operation | Version-vector check; pending dedupe | `store.rs` |
| Operation injection by an authenticated peer | It can only write its own origin/counter; it cannot claim another peer's counter because counters are per-origin, and the local identity is rejected when claiming future local counters | `validate`, `consider` |
| Schema confusion | Fingerprint over table shapes and policies; per-operation column checks | `schema.rs`, `meta.rs` |
| SQL injection via identifiers | `quote_ident` doubles quotes; only registered identifiers reach SQL | `capture.rs` |
| Resource exhaustion by a peer | Frame, batch, pending, peer, dependency, value, and summary bounds | `ReplicaConfig`, `SyncConfig`, `MAX_*` |
| DoS by repeated handshakes | Peer-progress table capped; TLS handshake timeout | `max_known_peers`, `TlsConfig` |
| Hash collision | SHA-256 for certificate identity and schema fingerprint; SHA-1 only for the WebSocket handshake, where it is not a security boundary | `tls.rs`, `websocket.rs` |
| Credential downgrade | Protocol and metadata versions are negotiated; a newer peer is rejected, not downgraded | `negotiate`, `initialize` |
| Custom resolver panic | Unwinds through apply; transaction and capture flag are restored by `Drop` | `ImmediateTx`, `CaptureOff` |

## Residual risks

| ID | Risk | Impact | Mitigation / status |
|---|---|---|---|
| R-01 | An authenticated peer can send a **new** operation with an extreme Lamport value, exhausting the local clock. | Future local writes fail loudly; remote data is otherwise unaffected. | Accepted for trusted peers; a plausibility bound would reject legitimately old histories. Documented. |
| R-02 | A peer can lie about its acknowledged prefix and cause history to be pruned. | Data the liar still needs may be deleted; honest peers are unaffected. | Pruning requires explicit operator action and is documented as trusting peers' acks. |
| R-03 | A custom resolver can panic or be nondeterministic. | Panic unwinds through apply (rollback); nondeterminism breaks convergence. | Panic is being converted to a typed error. Determinism cannot be enforced. |
| R-04 | WebSocket bearer tokens protect the upgrade but do not encrypt frames. | Frames are readable on the upstream leg if it is plaintext. | Terminate TLS at the edge and keep the origin private. |
| R-05 | Public-CA TLS provides no replica identity. | Any holder of the bearer token / edge policy can act as a peer. | Use mutual TLS or a strong edge policy. |
| R-06 | Metadata leaks table names, peer ids, and operation sizes to anyone with the database file or a peer. | Schema disclosure. | No metadata encryption; out of scope. |
| R-07 | No rate limiting on an authenticated peer. | Log and disk growth, CPU use. | Bounds limit per-message size; retention is operator-controlled. |
| R-08 | No at-rest encryption. | Database theft exposes all data. | Use an encrypted volume. |
| R-09 | Timing side channels in comparisons or conflict handling. | Not evaluated. | No secret-dependent table lookups by design; not audited. |
| R-10 | Miri cannot verify the SQLite FFI path. | Unsoundness in rusqlite/SQLite would not be caught. | Rely on the dependency; run Miri on the pure-Rust core. |

## Security invariants that tests attempt to break

- A peer cannot claim another peer's identity when the transport proves one.
- A peer cannot claim the local replica's future counters.
- A duplicate operation cannot change data or the Lamport clock.
- A frame one byte over the limit, or with trailing bytes, is rejected.
- A malformed dependency vector or oversized value is rejected before a write.
- A schema/policy mismatch aborts before the first operation applies.
- A captured write and its log rows commit or roll back together.

Evidence for each invariant is listed in `TEST_COVERAGE_REPORT.md` and
`EDGE_CASE_CATALOG.md`.

## Snapshot trust

A snapshot is an application-supplied object, not a peer message. Its source is
trusted to describe the state it claims. Replicord validates the format, digest,
schema fingerprint, limits, primary-key consistency, and that the target is
empty, but it cannot prove the source did not omit rows or invent a base vector.
A target that accepts a snapshot adopts the source's base as its own applied
prefix and cannot serve that history to others. Obtain snapshots only from a
replica the application trusts, and keep another backup.
