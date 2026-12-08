# Edge case catalog

Status: 2026-12-08. This is an adversarial inventory, not a claim that every row
passes. `Tested` names executable evidence. `Partial` means the mechanism exists
and is indirectly exercised but the exact failure is not injected. `Gap` is
known missing work. Every row states the invariant that must hold.

The catalog is deliberately larger than the test suite. A gap is a work item,
not a hidden limitation; the corresponding user-facing behavior is also recorded
in `docs/limitations.md`.

Legend: **Tested** = executable regression; **Partial** = implemented, not
directly injected; **Gap** = no evidence; **N/A** = out of scope with reason.

## A. Network failures

| ID | Scenario / precondition | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| NET-01 | Connection drops during TLS handshake | Truncated handshake | Typed transport error; no session | `tests/tls.rs` untrusted peer | Partial |
| NET-02 | Connection drops during protocol handshake | EOF before `Hello` | Typed error; no transaction | `tests/protocol_errors.rs` closed stream | Tested |
| NET-03 | Connection drops halfway through a batch | Truncated frame | Receiver applies nothing; sender retries | `tests/protocol_errors.rs`, `edge_cases` | Tested |
| NET-04 | Drop after receiver commits, before ack | Lost frame | Next session resends; dedupe | `edge_cases::a_crash_between_commit_and_ack...` | Tested |
| NET-05 | Ack sent but lost on the wire | Lost frame | Sender resends; dedupe | Fault stream drops sends | Partial |
| NET-06 | Duplicate ack | Repeated `Ack` | Progress never regresses | `a_regressing_acknowledgement_is_rejected` | Tested |
| NET-07 | Delayed ack beyond the read timeout | Slow peer | Transport error; reconnect | Socket timeouts | Partial |
| NET-08 | Reordered frames inside a session | Transport reorders | Not supported; session must fail or stall | Documented in protocol | Gap |
| NET-09 | Corrupted payload | Bit flips | Typed decode error; no panic | proptest arbitrary bytes | Tested |
| NET-10 | Truncated payload | Short frame | Typed `FrameTooLarge`/transport error | `truncated_stream_is_an_error` | Tested |
| NET-11 | Extremely slow connection | Low bandwidth | Read/write timeout; no partial commit | `StreamConfig` timeouts | Partial |
| NET-12 | High latency | Delayed responses | Session completes or times out; no false ack | Timeouts | Gap |
| NET-13 | Packet loss | Missing segments | TCP retransmits; stream eventually errors | — | Gap |
| NET-14 | Intermittent connectivity | Repeated drops | Each session resumes from clocks | `reconnection_catches_up_after_offline_writes` | Tested |
| NET-15 | Network interface change | Route disappears | Transport error; reconnect | — | Gap |
| NET-16 | Peer IP changes | Old address invalid | New address by application | — | Gap |
| NET-17 | DNS failure | Resolution error | Typed transport error | Closed-port test | Partial |
| NET-18 | DNS poisoning | Wrong address | TLS pinning/public CA prevents impersonation | TLS design | Partial |
| NET-19 | NAT rebinding | Mapping expires | Transport error; reconnect | — | Gap |
| NET-20 | Firewall change | Connection blocked | Typed connect/read error | — | Gap |
| NET-21 | Timeout during a database transaction | Socket error while applying | Local transaction is independent; rolls back or commits atomically | Apply transaction tests | Partial |
| NET-22 | Peer reconnects repeatedly | Retry loop | Application owns backoff; no unbounded sessions | Session bounds | Gap |
| NET-23 | Two peers dial simultaneously | Crossed connections | Independent sessions; no shared connection | — | Gap |
| NET-24 | Peer reachable by one address only | Multiple DNS answers | `connect_tcp` tries addresses within deadline | `net.rs` | Partial |
| NET-25 | Partition lasting months | No contact | Retained history or bootstrap needed | Pruning docs | Gap |
| NET-26 | Peer returns with stale metadata | Old summary | Progress capped by local history; resend | `bounded_progress` unit test | Partial |
| NET-27 | WebSocket fragmented message | FIN=0 | Typed rejection, no reassembly | `websocket.rs` tests | Tested |
| NET-28 | WebSocket message over limit | Declared length | Rejected before allocation | `websocket.rs` test | Tested |
| NET-29 | Wrong WebSocket path/token | Unauthorized upgrade | `404`/`401`; no session | `tests/websocket.rs` | Tested |
| NET-30 | Zero frame budget | Misconfiguration | Typed error before handshake | `sync.rs` test, `net.rs` test | Tested |
| NET-31 | HTTP headers exceed the handshake cap | Oversized upgrade | Typed rejection; connection closed | `websocket.rs` | Tested |
| NET-32 | WebSocket ping flood | Control frames | Answered; bounded per message | `ping_is_answered...` | Partial |
| NET-33 | Peer closes the WebSocket mid-session | Close frame | Transport error; reconnect | `close_frame_ends_the_stream` | Tested |
| NET-34 | Worker edge limit of 1 MiB | Large frame | Typed frame-too-large; lower limits | Docs + bounds | Partial |

## B. Concurrent replication

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| CON-01 | Same row, same column, both peers | Concurrent values | LWW converges; report-only records conflict and keeps local | `convergence.rs` | Tested |
| CON-02 | Same column updated in both directions | Arrival order differs | Same LWW winner | `lww_same_column...` | Tested |
| CON-03 | Different columns concurrently | Column updates | Both survive | `lww_keeps_concurrent_updates...` | Tested |
| CON-04 | Delete vs update | Concurrent | Delete wins under LWW; report-only conflict | `lww_delete_wins...` | Tested |
| CON-05 | Delete vs insert same PK | Reinsert | Later insert can resurrect | `lww_reinsert...` | Tested |
| CON-06 | Same logical entity, different PKs | No identity link | Two rows; application identity problem | — | Gap (by design) |
| CON-07 | Duplicate PK from two replicas | Insert conflict | Constraint conflict recorded; no overwrite | `conflicting_concurrent_inserts...` | Tested |
| CON-08 | Concurrent unique-index violation | Constraint | Conflict recorded; batch continues | Conflict test | Partial |
| CON-09 | Parent deleted while child inserted | FK constraint | Conflict, not corruption | — | Gap |
| CON-10 | Cyclic dependencies between ops | Both wait | Both pending; bounded; no deadlock | Pending bound | Gap (no cycle detection) |
| CON-11 | Concurrent schema migrations | Fingerprint differs | Session aborts before data | `differing_policies...` | Partial |
| CON-12 | Different operation arrival orders | Reordering | Convergence for convergent policies | `property.rs` | Tested |
| CON-13 | Three or more peers modify one row | Multi-way LWW | One deterministic winner | `e2e.rs` | Tested |
| CON-14 | Own operation returns through a relay | Loop | Dedupe by `(origin, counter)` | Duplicate tests | Tested |
| CON-15 | Operations circulate repeatedly | Replay | Idempotent; no duplicate rows | Duplicate tests | Partial |
| CON-16 | Two sessions on one connection | Concurrent access | Second apply sees a transaction and fails | `nested transaction` test | Partial |

## C. Crash and recovery

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| CRS-01 | Killed before commit | Process death | Business + log rows absent | `crash.rs` SIGKILL test | Tested |
| CRS-02 | Killed during commit | Atomicity | Both or neither; SQLite journal | — | Gap |
| CRS-03 | Killed after commit, before ack | Lost ack | Resend; dedupe | `crash.rs` + fault stream | Tested |
| CRS-04 | Power loss during WAL checkpoint | Partial WAL | Cold-start copy with committed WAL replays; truncated WAL stays consistent | `crash.rs` WAL tests | Tested (simulated) |
| CRS-05 | Power loss during log update | Transaction | Whole batch rollback | `crash.rs` cold-start journal test | Tested (simulated) |
| CRS-06 | Power loss after apply, before cursor | Same transaction | No cursor advance | — | Gap |
| CRS-07 | Power loss after cursor, before commit | Same transaction | No commit | — | Gap |
| CRS-08 | Disk full during transaction | `SQLITE_FULL` | Statement rollback; typed error | Page-limit test | Tested |
| CRS-09 | Disk full during WAL growth | `SQLITE_FULL` | Transaction fails; no partial state | Page-limit test | Partial |
| CRS-10 | Read-only filesystem | Write denied | Typed error; no corruption | `query_only` test | Partial |
| CRS-11 | Database locked by another process | `SQLITE_BUSY` | Timeout, then typed error | `crash`/`sqlite_failures` process test | Tested |
| CRS-12 | Restore older backup | Clock/log mismatch | `CounterRegression`; explicit recovery | `maintenance.rs` | Tested |
| CRS-13 | Copy database while open | Torn copy | Detect or restore; not guaranteed | — | Gap |
| CRS-14 | Corrupt WAL | Recovery failure | Open fails or stays consistent; no partial business/log state | `crash.rs` truncated WAL test | Tested (simulated) |
| CRS-15 | Missing WAL file | Recovery failure | Open fails or data lost; restore backup | — | Gap |
| CRS-16 | Corrupt metadata | Decode/consistency | Typed `CorruptMetadata` | `edge_cases`, `maintenance` | Tested |
| CRS-17 | Incomplete migration | Failure mid-migration | Transaction rollback; old version | — | Partial |
| CRS-18 | Failed rollback | SQLite failure | Undefined; restore backup | — | Gap |
| CRS-19 | Restart during prune | Transaction | Prune rolled back; no lost ops | — | Gap |
| CRS-20 | Restart while peer mid-sync | Lost session | Pending survives; next session continues | `pending_operations_survive_a_restart` | Tested |
| CRS-21 | Duplicate operation with extreme Lamport | Malicious replay | Clock unchanged | `a_duplicate_with_a_huge_lamport...` | Tested (fixed) |
| CRS-22 | Parked op also arrives in the batch | Stale pending row | Duplicate removed; batch applies | `bounds.rs` | Tested (fixed) |
| CRS-23 | Capture trigger missing | Manual drop/edit | Reinstalled on open | `capture_edges.rs` | Tested (fixed) |

## D. Peer identity and membership

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| ID-01 | Peer loses its identity key | New id configured | Open fails with `PeerIdentityMismatch` | `edge_cases` identity test | Tested |
| ID-02 | Identity restored from backup | Same id | Works if data/log consistent | Identity pinning test | Partial |
| ID-03 | Two machines share an identity | Counter collision | Not detectable; must be prevented | Docs | Gap |
| ID-04 | Peer cloned from a disk image | Duplicate id/counters | Same as ID-03 | Docs | Gap |
| ID-05 | Peer reinstalled | New id, empty history | Appears as new peer; syncs retained history | — | Partial |
| ID-06 | Removed peer returns | Stale progress row | Progress blocks pruning until removed | No removal API | Gap |
| ID-07 | Peer permanently retired | Stale row | Operator must remove/retain deliberately | `docs/recovery.md` | Gap |
| ID-08 | New peer after pruning | Missing history | Needs seed/snapshot or retention | Docs | Gap |
| ID-09 | Unauthorized peer | No pinned cert/token | Handshake rejected | `tls.rs`, `websocket.rs` | Tested |
| ID-10 | Old credential | Revoked cert | Rejected if removed from pinned set | TLS tests | Partial |
| ID-11 | Same identity, different history | Counters/log conflict | Detected by clock/log checks or conflicts | — | Gap |
| ID-12 | Replica connects to itself | Same peer id | `SelfConnection` | `protocol_errors.rs` | Tested |

## E. Clocks and causal ordering

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| CLK-01 | Wall clock moves backwards | NTP/manual | No effect; time is never read for ordering | Design | Tested by design |
| CLK-02 | Clock jumps forward | NTP/manual | No effect | Design | Tested by design |
| CLK-03 | DST change | Local time | No effect | Design | N/A |
| CLK-04 | Different time zones | Hosts | No effect | Design | N/A |
| CLK-05 | Clock drift | Hardware | No effect | Design | N/A |
| CLK-06 | Identical timestamps | Concurrent ops | Deterministic tie-break | LWW tests | Tested |
| CLK-07 | Timestamp overflow | `MAX_COUNTER` | Op rejected at validation | Unit validation | Partial |
| CLK-08 | Counter overflow | `MAX_COUNTER` | Op rejected; no wrap | — | Gap at boundary |
| CLK-09 | Lamport restored from backup | Migration/reset | Recomputed from log or reset | Migration/reset tests | Tested |
| CLK-10 | Identical ordering metadata | Same lamport/origin | Counter breaks tie | LWW tests | Tested |
| CLK-11 | Op before dependency | Reordering | Parked, then applied | `out_of_order...` | Tested |
| CLK-12 | Dependency permanently missing | No holder | Stall reported; no false progress | Stall test | Tested |
| CLK-13 | New op with extreme Lamport | Malicious peer | Accepted; later writes may exhaust clock | Threat model R-01 | Gap (accepted) |
| CLK-14 | Duplicate with extreme Lamport | Malicious replay | Clock unchanged | Regression test | Tested (fixed) |
| CLK-15 | Lamport state behind the log | Corruption/migration | Migration backfills; no automatic repair | Migration test | Partial |

## F. SQLite-specific cases

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| SQL-01 | WAL mode and checkpoint | Journal mode | Triggers and transactions unchanged; no explicit test | — | Gap |
| SQL-02 | Foreign keys enabled on one peer only | Constraint asymmetry | Conflict on one side; fingerprint does not cover pragmas | — | Gap |
| SQL-03 | Different SQLite versions | Semantics/limits | Version guard; matrix in `COMPATIBILITY_MATRIX.md` | Version check | Partial |
| SQL-04 | Different compile-time features | Missing functions | Runtime errors; bundled default | `--no-default-features` check | Partial |
| SQL-05 | Generated columns | Not replicated | Recomputed locally | `generated_columns...` | Tested |
| SQL-06 | Virtual tables | No usable triggers | Rejected at registration | `nullable_primary_keys_and_virtual...` | Tested |
| SQL-07 | WITHOUT ROWID | Different storage | Supported | `without_rowid...` | Tested |
| SQL-08 | Composite primary key | Multiple key values | Supported | `composite_primary_keys...` | Tested |
| SQL-09 | Nullable unique columns | NULL semantics | SQLite handles; no special path | — | Gap |
| SQL-10 | Partial indexes | Constraint subset | SQLite handles constraint errors | — | Gap |
| SQL-11 | Expression indexes | Constraint errors | Same as normal constraints | — | Gap |
| SQL-12 | Trigger writes another replicated table | Nested trigger capture | Both ops captured in one transaction | `a_transaction_spanning_tables...` | Partial |
| SQL-13 | Recursive triggers | Implicit REPLACE delete | Enabled by config | `replace_capture_requires...` | Tested |
| SQL-14 | Cascading deletes | Child rows removed | Child triggers fire; captured | — | Gap |
| SQL-15 | Deferred foreign keys | Commit-time failure | Whole batch rollback | — | Gap |
| SQL-16 | Savepoints | Nested apply writes | Row replacement savepoint | `replace_row` | Partial |
| SQL-17 | Nested transactions | App transaction open | `NestedTransaction` | `applying_inside...` | Tested |
| SQL-18 | Bulk inserts | Multi-row statement | One op per row | `multi_row_statements...` | Tested |
| SQL-19 | UPSERT | Insert/update path | Update triggers fire; not directly tested | — | Gap |
| SQL-20 | REPLACE conflict behavior | Implicit delete | Needs recursive triggers | Tested | Tested |
| SQL-21 | AUTOINCREMENT | Sequence updates | Explicit ids; not directly tested | — | Gap |
| SQL-22 | Rowid reuse | Deleted max rowid | INTEGER PK assigned by app; not tested | — | Gap |
| SQL-23 | BLOB values | Binary data | Round-trip exact | `storage_classes...` | Tested |
| SQL-24 | Large TEXT values | Size bound | Rejected at capture above 8 MiB | `oversized_value...` | Tested |
| SQL-25 | Floating-point values | NaN/±inf/-0.0 | Stored value round-trips; NaN becomes NULL in SQLite | Boundary test | Partial |
| SQL-26 | JSON values | TEXT affinity | Treated as text | — | Gap |
| SQL-27 | Custom collations | Different ordering | Non-BINARY PK collation rejected at registration | `non_binary_primary_key...` | Tested (fixed) |
| SQL-28 | Custom SQL functions in constraints | Peer-specific behavior | Conflicts/nondeterminism possible | — | Gap |
| SQL-29 | FTS tables | Virtual table | Rejected | Registration test | Tested |
| SQL-30 | Schema change while active | Live ALTER | Undefined until reopen/migrate | — | Gap |
| SQL-31 | VACUUM | File rewrite | Log/triggers unchanged; not tested | — | Gap |
| SQL-32 | Incremental vacuum | Page movement | Same as VACUUM | — | Gap |
| SQL-33 | SQLite backup API | Consistent copy | Supported by SQLite; not tested | — | Gap |
| SQL-34 | Encryption extension | SQLCipher etc. | Unverified; outside bundled build | — | N/A |
| SQL-35 | Database created by an older app version | Schema shape | Fingerprint/drift detection | `schema_drift...` | Tested |
| SQL-36 | Table name/column with quotes | Identifier injection | Quoted safely | `quoted_and_unicode...` | Tested |
| SQL-37 | Table/column name length over 128 | Bound | Rejected at registration | `tables_beyond...` | Tested |
| SQL-38 | More than 256 columns | Bound | Rejected | Registration limits | Tested |
| SQL-39 | More than 16 PK columns | Bound | Rejected | Registration limits | Tested |

## G. Replication history and garbage collection

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| GC-01 | Peer misses an ack | Lost ack | Progress stays behind; prune blocked | `pruning_waits...` | Tested |
| GC-02 | Peer never reconnects | Permanent absence | Prune blocked until operator action | — | Gap |
| GC-03 | Peer reconnects after prune | Missing prefix | Typed `HistoryPruned`; seed/restore required | `exporting_below_the_retained_prefix...`, session abort test | Tested (fixed) |
| GC-04 | All known peers ack, forgotten peer returns | Unknown progress | Cannot be detected | Docs | Gap |
| GC-05 | New peer needs historical state | No snapshot | Requires retained history/seed | Docs | Gap |
| GC-06 | Peer restores older backup | Regression | `CounterRegression` + reset path | Tested | Tested |
| GC-07 | Tombstones removed while an old peer has the row | Pruned delete | Reinsert/update may diverge | — | Gap |
| GC-08 | Sequence gaps | Missing op | Clock/log check fails loudly | `maintenance.rs` | Tested |
| GC-09 | Duplicate sequence numbers | Unique index | Rejected/ignored | Duplicate tests | Tested |
| GC-10 | Missing operations | Gap | Pending/stall; no silent skip | Stall test | Tested |
| GC-11 | Corrupted operation record | Decode error | `CorruptMetadata` | Partial | Partial |
| GC-12 | Inconsistent checkpoint metadata | Clock/log mismatch | Open fails | Tested | Tested |
| GC-13 | History grows indefinitely | No prune call | Explicit operator action required | Docs | Documented |
| GC-14 | GC races with synchronization | Concurrent transactions | One waits; committed state wins | — | Gap |
| GC-15 | Two peers prune concurrently | Independent DBs | Safe; each prunes its own | — | Gap |
| GC-16 | Peer offline during compaction | Progress behind | Prune below its prefix blocked | `pruning_waits...` | Partial |
| GC-17 | Dependencies removed prematurely | Prune bug | Retained ops keep their deps | `pruning_keeps...` | Tested |
| GC-18 | Winner index removed while policies exist | Registration change | `ensure_winner_index` recreates it | Index test | Partial |

## H. Security and hostile input

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| SEC-01 | Oversized network message | Length prefix | Rejected before allocation | Bounds tests | Tested |
| SEC-02 | Malformed serialization | Random bytes | Typed error, no panic | Fuzz props | Tested |
| SEC-03 | Deeply nested data | Decoder recursion | Bounded fixed structs; no recursion | Design | Partial |
| SEC-04 | Integer overflow | Counters/lamports | Range checks | `an_operation_beyond...` | Tested |
| SEC-05 | Integer underflow | Prefix arithmetic | `saturating_*`/checked math | Code review | Partial |
| SEC-06 | Invalid UTF-8 | Text value | Typed rejection and rollback | `invalid_utf8...` | Tested |
| SEC-07 | Malicious SQL identifiers | Table/column names | Quoted; only registered names | Identifier test | Tested |
| SEC-08 | SQL injection through metadata | Stored names | Quoted literals/identifiers | Code + test | Partial |
| SEC-09 | Decompression bomb | No compression implemented | N/A | — | N/A |
| SEC-10 | Hash collisions | SHA-256 fingerprints | Collision resistance; WS SHA-1 is not an auth boundary | Design | Partial |
| SEC-11 | Replay attacks | Replayed frames | Idempotent by operation id | Duplicate tests | Tested |
| SEC-12 | Unauthorized operation injection | No credentials | TLS/WS auth rejects | TLS/WS tests | Tested |
| SEC-13 | Forged peer identity | Claimed id | Must match TLS cert | `the_protocol_identity...` | Tested |
| SEC-14 | Invalid signatures | TLS | Handshake failure | TLS tests; decoder fuzzed 1.5M inputs | Tested |
| SEC-15 | Expired credentials | Cert validity | webpki rejects at handshake | `an_expired_server_certificate_is_rejected` | Tested |
| SEC-16 | Downgrade attack | Older protocol | Exact version match; no downgrade | `future_protocol...` | Tested |
| SEC-17 | Protocol-version confusion | Wrong envelope | Typed error | Protocol tests | Tested |
| SEC-18 | Resource exhaustion | Many ops/frames | Bounds and session limits | Bounds tests | Partial |
| SEC-19 | Repeated handshakes | Connection flood | Peer cap + timeouts; no rate limit | Peer cap test | Partial |
| SEC-20 | Malicious custom resolver | Panic/nondeterminism | Panic typed/rollback; nondeterminism documented | Panic test | Partial |
| SEC-21 | Malformed schema definition | Registration | Typed `UnsupportedTable` | Registration tests | Tested |
| SEC-22 | Untrusted BLOB payloads | Stored opaque | Size bound; never executed | Bounds | Partial |
| SEC-23 | Auth token timing | String comparison | Constant-time compare | `constant_time_eq` | Partial |
| SEC-24 | Path traversal in WS path | User-supplied path | Exact path match | Wrong-path test | Tested |

## I. Resource exhaustion and extreme scale

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| RES-01 | Millions of queued ops | Unbounded log | Log is explicit; prune required | Docs | Documented |
| RES-02 | Extremely large transaction | Many ops | Batch bound, rollback on limit | Bounds | Tested |
| RES-03 | Very large record | Value/row size | Typed rejection at capture | Oversized test | Tested |
| RES-04 | Huge numbers of peers | Summary entries | 4,096 origin cap | `Message::validate` | Partial |
| RES-05 | Huge numbers of tables | Registration | Per-table limits; no global table cap | — | Gap |
| RES-06 | Huge indexes | SQLite | SQLite handles; not tested | — | Gap |
| RES-07 | Long-lived connection | Idle timeouts | Transport timeouts | `StreamConfig` | Partial |
| RES-08 | Memory pressure | Allocation failure | No custom handling; process aborts | — | Gap |
| RES-09 | Custom resolver panics | Unwind through apply | Typed error, rollback, no corrupt state | `a_panicking_resolver...` | Tested (fixed) |
| RES-10 | CPU saturation | Slow peer | Timeouts; no busy wait | Session bounds | Partial |
| RES-11 | Disk exhaustion | Full disk | Transaction fails; no partial state | `a_full_database...` (`max_page_count` simulation) | Tested |
| RES-12 | File descriptor exhaustion | Socket open fails | Typed transport error | — | Gap |
| RES-13 | Thread exhaustion | Caller creates threads | Application concern | — | N/A |
| RES-14 | Channel saturation | Unbounded test channel | Test harness only; not production | `replicord-testing` | Partial |
| RES-15 | Slow consumer | Backpressure | Blocking writes / WS bufferedAmount | WebSocket/Worker | Partial |
| RES-16 | Repeated retries | No backoff in library | Application owns backoff | — | N/A |
| RES-17 | Retry storm | Many peers retry | Application/edge policy | — | Gap |
| RES-18 | Exponential backoff overflow | Application code | Application concern | — | N/A |
| RES-19 | Queue starvation | Single-threaded per session | No starvation within a session | — | N/A |
| RES-20 | Priority inversion | No priorities | N/A | — | N/A |
| RES-21 | Deadlock | Two sessions, one connection | Nested tx rejected; one session at a time | `ImmediateTx` | Partial |
| RES-22 | Livelock | Batch never progresses | Stall detection ends the phase | Stall test | Tested |
| RES-23 | Pending queue scan cost | Count/sum per batch | Once per batch, not per op | Code | Partial |
| RES-24 | Conflict table growth | No automatic cleanup | Paged reads; explicit clear | `conflicts_page` | Tested |
| RES-25 | Export of large blobs | Materialize whole batch | Byte budget | `export_stops...` | Tested |

## J. Application-level behavior

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| APP-01 | App changes data during a session | Same connection | One connection; writes interleave between sessions only | Design | Partial |
| APP-02 | Multiple application connections | Unmanaged write | Fails loudly: missing capture function | `unmanaged_connections...` | Tested |
| APP-03 | Multiple processes open the same DB | Lock contention | `SQLITE_BUSY`; one writer | Second-connection lock test; no process test | Partial |
| APP-04 | Developer modifies a registered table | Schema drift | Typed error on open/migration path | `schema_drift` | Tested |
| APP-05 | Disable and re-enable a table | Unregister/register | Triggers removed/reinstalled; history kept | `a_table_can_be_unregistered...` | Tested |
| APP-06 | Rename a column | Shape change | `SchemaDrift`; explicit migration | `schema_drift` | Tested |
| APP-07 | Change a primary key | Shape change | `SchemaDrift`; explicit migration | Registration | Tested |
| APP-08 | Change a conflict policy | Fingerprint change | Peers refuse until aligned | `differing_policies...` | Tested |
| APP-09 | Resolver panics | Bug | Typed error, rollback | Panic test | Tested |
| APP-10 | Resolver nondeterministic | Bug | Replicas diverge; undetectable | Docs | Gap |
| APP-11 | Resolver returns invalid data | Constraint/type mismatch | Conflict or typed error; no corruption | — | Gap |
| APP-12 | Peers have different validation rules | Asymmetric constraints | Conflict on one side | — | Gap |
| APP-13 | Operation violates a business rule | Constraint | Conflict recorded; local data kept | Conflict tests | Partial |
| APP-14 | Valid locally, invalid remotely | Constraints | Conflict | — | Gap |
| APP-15 | Migration partially succeeds | Failure | Transaction rollback | Migration test | Partial |
| APP-16 | User edits the DB manually | No provenance | LWW conflicts; no silent overwrite | Docs | Partial |
| APP-17 | DB copied to another machine | Clone identity | Same as ID-03 | Docs | Gap |
| APP-18 | Old app writes while new version connects | Protocol/metadata | Version mismatch rejected | Compatibility | Gap |
| APP-19 | Update a deleted row | Concurrent delete | No resurrection under LWW | Test | Tested |
| APP-20 | Operation for an unregistered table | Unknown table | `TableNotRegistered`; batch aborts | `an_operation_for_an_unregistered...` | Tested |
| APP-21 | Unregister while ops are parked | Pending rows | Parked rows removed in the same transaction | `unregistering...pending` | Tested (fixed) |
| APP-22 | Capture triggers removed by hand | Silent loss | Reinstalled on open | Trigger test | Tested (fixed) |
| APP-23 | Duplicate parked op in batch | Counter mismatch | Recognized as duplicate | Bounds test | Tested (fixed) |
| APP-24 | Duplicate with extreme Lamport | Clock exhaustion | Clock unchanged | Convergence test | Tested (fixed) |

## Additional cases discovered during this work

| ID | Scenario | Finding | Resolution |
|---|---|---|---|
| X-01 | A local write immediately after applying a remote write received the same Lamport value | The older write could win the LWW tie-break | Stored Lamport in metadata v3; regression test |
| X-02 | A duplicate op with a huge Lamport advanced the local clock | Remote denial of service against future writes | Only logged ops advance the clock; regression test |
| X-03 | A parked op also present in the incoming batch aborted the batch | Stale pending row caused a counter mismatch | Drain treats an already-applied parked row as a duplicate; regression test |
| X-04 | Capture triggers could be dropped without detection | Silent data loss | Reinstalled on open; regression test |
| X-05 | A frame with trailing bytes was accepted | Ambiguous envelope | Strict full-envelope decode; regression test |
| X-06 | `max_frame_bytes = 0` failed late and unclearly | Misconfiguration confusion | Typed early rejection; tests |
| X-07 | New peer after pruning loses history | No snapshot/bootstrap | Documented; snapshot on roadmap |
| X-08 | Authorization token comparison was a normal string compare | Timing side channel | Constant-time comparison |
| X-09 | WebSocket FIN=0 binary frame reported "unsupported opcode" | Wrong error classification | Explicit fragmented-message rejection; test |
| X-10 | Pending usage rescanned the table per buffered op | Quadratic behavior | Cached usage per apply transaction |
| X-11 | Export loaded a batch before the frame budget was applied | Memory spike for large blobs | Byte budget in `ops_after`; test |
| X-12 | A peer could claim progress beyond local history | Pruning decisions based on inflated numbers | Progress capped per origin; unit test |
| X-13 | `unregister_table` left parked rows that could abort a later batch | Failure after maintenance | Removed in the unregister transaction; test |
| X-14 | `reset_replication_metadata` did not reset the Lamport counter | Post-reset timestamps wrong | Reset added; test |
| X-15 | `reset_replication_metadata` did not migrate old metadata | v1 database reset failed | Migration before reset; test |
| X-16 | `reset_replication_metadata` could modify newer metadata | Forward compatibility risk | Refuses newer versions; test |
| X-17 | A panicking resolver unwound through apply | Cleanup relied on unwinding; no typed error | `catch_unwind`, typed error, rollback test |
| X-18 | A Lamport value at `i64::MAX` made the next local write fail | A remote operation could permanently block local writes | Capture and the counter update saturate; regression test |
| X-19 | A reused operation id could carry a different payload | Silent confusion about which value is authoritative | First accepted payload is kept; regression test |
| X-20 | Registering the same table under a different case | Duplicate triggers and ambiguous identity | Rejected; regression test |
| X-21 | Registering a reserved or temporary table | Metadata recursion or unusable registration | Rejected; regression test |
| X-22 | Unregistering with a different case silently left the registration | User believed capture stopped | Resolved case-insensitively; regression test |
| X-23 | A chained snapshot lost delete tombstones | A stale insert could resurrect a deleted row | Export reads baseline tombstones; regression test |
| X-24 | Import captured the imported rows as local operations | Local counter advanced and the clone re-authored source history | Capture suppressed during import; regression test |
| X-25 | Snapshot import inserted a child table before its foreign-key parent | Constraint failure and rollback | Foreign-key checks deferred inside the import transaction; regression test |
| X-26 | A batch with a valid operation followed by an invalid table rolled back unexpectedly | Whole-batch atomicity was not directly asserted | Regression test confirms neither the row nor the log entry survives |
| X-27 | Rekey could choose an identity already used by snapshot provenance | Two replicas could claim the same identity | Rekey checks ops, clock, and baseline provenance; regression test |

## How this catalog is used

- A `Gap` that can cause silent data loss or corruption is production-blocking.
- A `Gap` that is an application responsibility is documented in
  `docs/limitations.md` and does not block the library, but must not be
  described as supported.
- A fixed finding keeps its regression test forever.
- The catalog is updated whenever a bug, a new failure mode, or a new test is
  found. It is not a marketing artifact.

## K. Snapshot onboarding

| ID | Scenario | Failure mechanism | Expected / invariant | Evidence | Status |
|---|---|---|---|---|---|
| SNAP-01 | Import into a fresh replica | No local history | Rows, clock, Lamport, baseline installed atomically | `a_fresh_replica...` | Tested |
| SNAP-02 | Import into a replica with rows | Local data loss | Refused before writing | `a_snapshot_over_local_rows...` | Tested |
| SNAP-03 | Import over an existing baseline | Double baseline | Refused | `a_snapshot_over_a_baseline...` | Tested |
| SNAP-04 | Import into the source identity | Self-import | Refused | `a_snapshot_cannot_be_imported...` | Tested |
| SNAP-05 | Different schema fingerprint | Shape mismatch | Refused with `SnapshotSchemaMismatch` | `a_snapshot_with_a_different_schema...` | Tested |
| SNAP-06 | Different registered table set | Contract mismatch | Refused | `a_snapshot_with_extra_registered_tables...` | Tested |
| SNAP-07 | Tampered row value | Digest mismatch | Refused | `a_tampered_snapshot...` | Tested |
| SNAP-08 | Truncated or arbitrary bytes | Decoder | Typed error or rejection, no panic | `snapshot_decode_never_panics...` | Tested |
| SNAP-09 | Oversized input | Memory bound | Refused before deserialization | `snapshot_decode_rejects_oversized_input` | Tested |
| SNAP-10 | Row or byte limit | Resource limit | Refused during export/validate | `snapshot_export_bounds...` | Tested |
| SNAP-11 | Constraint failure during import | Partial import | Whole transaction rolls back | `an_import_that_violates_a_constraint...` | Tested |
| SNAP-12 | Retry after a failed import | Stale temporary state | No rows or baseline remain; retry succeeds | `a_retry_after_a_failed_import...` | Tested |
| SNAP-13 | Row without capture provenance | Invented history | Refused with `SnapshotUnsupported` | `rows_that_predate_capture...` | Tested |
| SNAP-14 | Table with only a primary key | Zero column stamps | Valid | `a_table_with_only_a_primary_key...` | Tested |
| SNAP-15 | Composite primary key / WITHOUT ROWID | Key handling | Valid | `a_snapshot_works_with_a_composite...` | Tested |
| SNAP-16 | BLOB/TEXT/REAL values | Storage class | Preserved | `a_snapshot_preserves_storage_classes` | Tested |
| SNAP-17 | Later LWW update | Baseline vs logged | Greater stamp wins | `a_snapshot_records_column_winners...` | Tested |
| SNAP-18 | Later LWW delete | Presence stamp | Greater stamp wins, stale delete loses | `later_deletes_and_inserts...` | Tested |
| SNAP-19 | Stale insert after a deleted row | Resurrection | Tombstone wins | `a_snapshot_carries_tombstones...` | Tested |
| SNAP-20 | Delete then reinsert | Contradictory provenance | Row is present, no tombstone | `a_reinserted_row_is_not_also...` | Tested |
| SNAP-21 | Local write after import | Counter/Lamport | New identity counter starts at 1 | `local_writes_after_import...` | Tested |
| SNAP-22 | Reopen after import | Baseline verification | Open succeeds and writes continue | `a_snapshot_reopens_with_a_valid_baseline` | Tested |
| SNAP-23 | Chained snapshot | Baseline provenance | A target can export its own snapshot | `local_writes_after_import...` | Tested |
| SNAP-24 | Source pruned, LWW winners retained | Provenance | Export still works | `a_pruned_lww_source...` | Tested |
| SNAP-25 | Source pruned, report-only rows | Winner removed | Export refuses; peer gets `HistoryPruned` | `a_peer_behind_the_snapshot_base...` | Tested |
| SNAP-26 | Target has peer progress | Ambiguous target | Refused | `import_refuses_a_target_with_peer_progress...` | Tested |
| SNAP-27 | Target has a pruning boundary | Ambiguous target | Refused | same test | Tested |
| SNAP-28 | Reset then import a different snapshot | Old baseline remains | `reset_replication_metadata` clears baseline; import works | `reset_allows_a_different_snapshot...` | Tested |
| SNAP-29 | Snapshot clone serves a peer behind its base | Missing history | `HistoryPruned`, no suffix | `a_peer_behind_the_snapshot_base...` | Tested |
| SNAP-30 | Import merges into a non-empty replica | Not implemented | Refused explicitly | Design in `docs/snapshot.md` | Documented |
| SNAP-31 | Chained snapshot of a deleted row | Tombstone only in baseline | Tombstone copied to the next snapshot | `chained_snapshots_keep_tombstones` | Tested (fixed) |

## L. Snapshot merge

| ID | Scenario | Expected / invariant | Evidence | Status |
|---|---|---|---|---|
| SNAP-32 | Merge into a replica with unrelated local rows | Snapshot rows added; local rows untouched | `merge_adds_snapshot_rows...` | Tested |
| SNAP-33 | Local LWW row is newer | Local value kept | `merge_prefers_the_newer_local_lww_edit` | Tested |
| SNAP-34 | Snapshot row is newer | Snapshot value applied | `merge_applies_a_newer_snapshot...` | Tested |
| SNAP-35 | Local delete is newer than a snapshot row | Row stays deleted | `merge_does_not_apply_an_older...` | Tested |
| SNAP-36 | Report-only local row | Local value kept | `merge_keeps_report_only_local_rows` | Tested |
| SNAP-37 | Overlapping row has no provenance | Merge refused | `merge_refuses_to_overwrite...` | Tested |
| SNAP-38 | Target has a pruning boundary | Merge refused | `merge_refuses_a_target...` | Tested |
| SNAP-39 | Target has pending operations | Merge refused | same test family | Tested |
| SNAP-40 | Merged target reopens | Baseline and rows valid | `a_merged_target_reopens...` | Tested |
| SNAP-41 | Mixed per-column policy | LWW columns merge; report-only/custom keep local | `merge_honors_per_column_policies` | Tested |
| SNAP-42 | Target has an existing baseline | Merge refused; chained merge unsupported | Documented | Documented |
