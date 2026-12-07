# Failure recovery matrix

Status: 2026-12-08. `Tested` means an executable test exists in this repository.
`Partial` means the mechanism is implemented and indirectly exercised but the
exact failure is not injected. `Untested` is a known gap, not a claim.

## Crash and durability

| ID | Failure | Detection | State after restart | Recovery | Status |
|---|---|---|---|---|---|
| F-01 | Process killed before commit | SQLite journal/WAL | Business row and log rows absent | Retry the business write | Tested for transaction rollback; true kill not injected |
| F-02 | Process killed during commit | SQLite atomic commit | Either both business and log rows or neither | Retry after open | Untested (no power-loss rig) |
| F-03 | Killed after commit, before ack | Sender sees a closed stream | Receiver has the batch; sender did not advance | Next session resends; dedupe by identity | Tested (`phase2`, fault stream) |
| F-04 | Ack sent but lost | Sender does not receive it | Receiver applied and advanced; sender behind | Next session resends; duplicates ignored | Partial (fault injection drops sends) |
| F-05 | Power loss during WAL checkpoint | SQLite recovery | WAL replay decides | Open database normally | Untested |
| F-06 | Power loss after applying, before clock persist | Same transaction | Whole batch rolled back | Sender resends | Tested by rollback tests, not power loss |
| F-07 | Power loss after clock persist, before ack | Same transaction | Batch committed | Sender resends; dedupe | Tested as F-03 |
| F-08 | Disk full during transaction | `SQLITE_FULL` | Statement/transaction rolls back | Free space, retry | Untested |
| F-09 | Disk full during WAL growth | `SQLITE_FULL` | Transaction fails | Free space, retry | Untested |
| F-10 | Read-only filesystem | SQLite open/write error | No changes | Mount writable | Untested |
| F-11 | Database locked by another process | `SQLITE_BUSY` after `busy_timeout` | No changes | Retry after the lock is released | Partial |
| F-12 | Corrupt WAL / missing WAL | SQLite open or recovery error | Undefined without a backup | Restore a backup | Untested |
| F-13 | Corrupt replication metadata | Typed `CorruptMetadata` / `CounterRegression` | Rejected | Restore or reset metadata | Tested (clock ahead, truncated log) |
| F-14 | Incomplete metadata migration | Transaction rollback | Old schema version | Reopen and retry | Partial |
| F-15 | Failed rollback | SQLite error | Undefined; operator action | Restore backup | Untested |

## Backup, restore, and identity

| ID | Failure | Detection | State | Recovery | Status |
|---|---|---|---|---|---|
| F-20 | Database restored from an older backup | Clock/log mismatch on open | Rejected with `CounterRegression` | Restore coordinated backup or `reset_replication_metadata` | Tested |
| F-21 | Restored database has data but no log | Rows have no provenance | LWW conflicts instead of overwrite | Reset or accept conflicts | Partial |
| F-22 | Database copied while open | None | Possibly torn copy | Use SQLite backup API / stop writer | Untested |
| F-23 | Peer identity lost | New id on reopen | `PeerIdentityMismatch` | Restore the old id or start a new replica | Tested |
| F-24 | Identity cloned from a disk image | Same id and counters | Two writers share counters | Give the clone a new identity and database | Documented, untested |
| F-25 | Peer reinstalled | New id, empty log | Appears as a new peer | Sync; old peer row remains for pruning | Partial |
| F-26 | Peer removed permanently | Stale `_replicord_peers` row | Blocks pruning below its prefix | Delete the row deliberately or retain history | Untested (no removal API) |
| F-27 | New peer after pruning | Missing operations | `HistoryPruned` typed error, no silent suffix | Seed from a backup, retain history, or wait for snapshots | Tested |

## Counters, clocks, and causality

| ID | Failure | Detection | State | Recovery | Status |
|---|---|---|---|---|---|
| F-30 | Wall clock moves backwards/forwards | Not used for ordering | No effect | None | Tested by design |
| F-31 | Identical timestamps | LWW tie-break `(lamport, origin, counter)` | Deterministic order | None | Tested |
| F-32 | Counter overflow | `MAX_COUNTER` validation | Operation rejected | New identity/database | Untested at the boundary |
| F-33 | Lamport restored from an old backup | Metadata migrations set it from the log | Monotonic from the retained maximum | None | Tested (migration, reset, restart) |
| F-34 | Dependency permanently missing | Pending never drains | `SyncReport::stalled` | Session with a replica holding the dependency | Tested (stall detection) |
| F-35 | Duplicate with an extreme Lamport | Duplicate check | Clock unchanged | None | Tested |
| F-36 | New operation with an extreme Lamport | None | Clock advances; later writes may fail | Operator intervention | Accepted risk R-01 |
| F-37 | Operation arrives before dependency | Dependency gate | Parked | Applied when the dependency arrives | Tested |

## Schema and application

| ID | Failure | Detection | State | Recovery | Status |
|---|---|---|---|---|---|
| F-40 | Registered table shape changed | Fingerprint on open | `SchemaDrift` | `open_for_migration` + `register_table_migrated` | Tested |
| F-41 | Peer has a different shape/policy | Handshake fingerprint | Session aborts before data | Align migrations/policies | Tested |
| F-42 | Table dropped without unregistration | Open fails on missing table | Rejected | `unregister_table` before drop | Tested |
| F-43 | Capture triggers dropped | Trigger check on open | Triggers reinstalled | None | Tested |
| F-44 | Custom resolver panics | Panic unwinds | Transaction rolls back via `Drop` | Fix the resolver; typed conversion pending | Untested (gap RES-09) |
| F-45 | Custom resolver is nondeterministic | Not detectable | Replicas diverge | Fix the resolver or use a deterministic policy | Documented, untested |
| F-46 | Incoming operation violates a UNIQUE/CHECK/FK constraint | SQLite constraint error | Conflict recorded, local data kept | Application resolves | Tested for UNIQUE/CHECK; FK partial |
| F-47 | Constraint declared `ON CONFLICT ROLLBACK` | Whole apply transaction aborts | Batch rolled back | Change the constraint or policy | Documented, untested |
| F-48 | Generated column expression is nondeterministic | Not detectable | Replicas diverge | Use deterministic expressions | Documented |
| F-49 | Schema change while replication is active | Write may fail or drift | Undefined until reopen | Stop writers, migrate, reopen | Untested |
| F-50 | User edits the database manually | No provenance for new rows | LWW conflict, not overwrite | Accept or reconcile | Partial |

## History and garbage collection

| ID | Failure | Detection | State | Recovery | Status |
|---|---|---|---|---|---|
| F-60 | Peer misses an ack | Progress stays behind | Pruning blocked below it | Next session acks | Tested |
| F-61 | Peer never reconnects | Progress stays at the old prefix | Pruning blocked below it | Operator removes it deliberately | Untested |
| F-62 | GC races with sync | `BEGIN IMMEDIATE` on both | One waits, then sees committed state | Retry | Untested |
| F-63 | Two peers prune concurrently | Local transactions only | Each prunes its own database | None | Untested |
| F-64 | Dependencies removed prematurely | Prune keeps deps of retained ops | No stale deps | None | Tested |
| F-65 | Peer reconnects after pruning | Missing operations | Session stalls at the first missing prefix | Restore/seed or accept | Untested |
| F-66 | Corrupt operation record | Decode error | `CorruptMetadata` | Restore from backup | Partial |
| F-67 | Sequence gap in the log | Clock/log check on open | `CorruptMetadata` | Restore or reset | Tested |

## Network and transports

| ID | Failure | Detection | State | Recovery | Status |
|---|---|---|---|---|---|
| F-70 | Drop during TLS handshake | TLS error | No session | Reconnect | Tested (untrusted peer, truncated handshake) |
| F-71 | Drop during protocol handshake | Transport error | No session | Reconnect | Tested |
| F-72 | Drop mid-batch | Transport error | Receiver rolls back or commits whole batch | New session | Tested (frame truncation, fault stream) |
| F-73 | Duplicate/reordered frames inside a session | Not tolerated | Session fails or stalls | Reconnect | Partially documented |
| F-74 | DNS failure | Connect error | No session | Retry with backoff (application) | Tested for closed port; DNS not injected |
| F-75 | Slow connection | Read/write timeout | Transport error | Reconnect | Tested by socket timeouts |
| F-76 | NAT rebinding / IP change | Existing stream breaks | No session | Reconnect | Untested |
| F-77 | Two peers dial simultaneously | Independent sessions | Safe | None | Untested |
| F-78 | WebSocket message over the edge limit | `FrameTooLarge` | Session aborts | Lower frame limits or use TCP | Tested |
| F-79 | WebSocket unfragmented text/ping/close | Protocol checks | Typed error or handled | Reconnect | Tested |
