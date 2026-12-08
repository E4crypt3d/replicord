# Snapshot onboarding

Status: **implemented for fresh targets and for safe LWW merges.**
`Replica::snapshot`, `import_snapshot`, `merge_snapshot`, and
`Snapshot::encode/decode` exist.

- `import_snapshot` requires a target with no operations, peer progress,
  conflicts, pruning boundaries, baseline, or rows.
- `merge_snapshot` accepts a target with local rows. It inserts missing rows,
  updates only LWW columns whose snapshot stamp is greater, honors deleted-row
  tombstones, and never deletes local rows that are absent from the snapshot.
  It refuses a target with pending operations, a pruning boundary, an existing
  baseline, or an overlapping local row with no captured provenance. Report-only
  tables only receive missing rows; custom columns keep their local value.

In 0.1.0 the application moves the encoded snapshot bytes. A wire-protocol
message for transfer is planned for 0.2.

## Problem

Pruning is peer-aware: it never removes operations below a known peer's
acknowledged prefix. A replica that has never synchronized is not known, so it
cannot lower that prefix. After pruning, such a replica can no longer build the
current state from the log; `ops_after` returns `HistoryPruned`.

A snapshot lets a new replica start from the current logical state instead of
the whole history, without copying the SQLite file and without a central
service.

## Implemented behavior

- Export is one immediate transaction over all registered tables.
- Each row carries its full values, its presence stamp, and a stamp for every
  non-primary-key column. Deleted rows are carried as tombstones with their
  delete stamps, so a stale insert cannot resurrect them. Export refuses rows
  that predate capture instead of inventing provenance.
- Import validates the format, digest, schema fingerprint, limits, table set,
  column order, primary-key consistency, and target emptiness.
- Import writes rows with capture suppressed, records baseline presence and
  column stamps, sets the clock to the base vector, records pruning boundaries,
  and raises the Lamport clock. One transaction covers all of it.
- Later LWW decisions compare the logged winner and the baseline stamp and take
  the greater one. A concurrent operation older than the baseline loses; a
  newer one wins.
- A snapshot target can be reopened, can accept later incremental operations,
  and can export a chained snapshot.
- A peer that needs history below the base gets `HistoryPruned`; the target
  cannot serve history it never held.

## Not implemented

- Import into a replica that already has rows or a baseline. It is refused.
  Use `merge_snapshot` for a target with LWW rows and no baseline. (Deleted
  rows from the source are represented by tombstones; local rows not in the
  snapshot are never deleted.)
- Garbage-collecting baseline stamps after a logged winner supersedes them.
  They stay until the metadata is reset. Their count is bounded by the
  imported snapshot, not by later write volume.
- A snapshot message in the wire protocol. Applications transfer the encoded
  bytes themselves.
- Snapshot of rows whose winning operation was pruned from a report-only table.
  LWW winners are retained by `prune_history` and can be snapshotted.

## Scope

In scope:

- A fresh replica with no replicated rows and no log of its own.
- A replica that has rows but no history for them (for example, a database
  created before Replicord was added), where the application explicitly accepts
  a snapshot as the baseline.
- Carrying enough provenance that later LWW decisions against snapshot rows are
  deterministic and do not silently overwrite newer local writes.

Out of scope:

- Repairing a replica that has diverged and has its own newer writes. That needs
  a diff, not a snapshot.
- Using a snapshot as a backup or as a replacement for normal incremental sync.
- Deleting local rows that are absent from the snapshot. For a target that
  already has rows, absence is not a tombstone; treating it as one could destroy
  a concurrent local insert. Import refuses such a target instead.
- Snapshotting unregistered tables, virtual tables, or tables with generated
  columns.

## Safety conditions

A snapshot may be applied only if all of these hold:

1. The wire protocol and metadata versions are negotiated and supported.
2. The schema fingerprint matches exactly, including policies.
3. The receiver's applied clock has no origin above the snapshot's base vector
   for an origin the snapshot includes, unless the receiver explicitly chooses
   "merge" semantics.
4. The snapshot is transferred and applied atomically; a partial import is
   rolled back.
5. Every imported row gets a baseline winner stamp, so a later operation with a
   greater `(lamport, origin, counter)` can win and a smaller one is superseded
   rather than compared to a missing log entry.
6. The base vector and snapshot id are recorded durably; reopening verifies
   them.
7. Bounds apply to row count, bytes per row, total bytes, tables, and time.
8. The snapshot is trusted input. The digest detects accidental corruption,
   not forgery; a crafted snapshot can choose values and stamps, including a
   stamp from an identity it does not own. Do not accept snapshots from an
   untrusted source. The base vector is checked so a snapshot that already
   contains the receiver's identity is refused, but row-level stamps are not
   verified against a log.

## Wire representation (planned)

Header:

- `format_version`
- `source_peer`
- `base: VersionVector` (what the source had applied)
- `lamport: u64` (source clock at the snapshot)
- `schema_fingerprint: [u8; 32]`
- `snapshot_id: [u8; 32]` (hash of the canonical header and row digest)
- table list with row counts

Rows are sent in canonical order: table name, then primary-key values in
registered order. Each row carries the registered column values in order. Values
use the same `SqlValue` encoding as operations, with the same size limits.

Chunks are bounded by the existing frame budget. The receiver writes each chunk
into a temporary table keyed by `snapshot_id`, then applies all chunks in one
`BEGIN IMMEDIATE` transaction after the final chunk and digest check. Rows are
inserted into the target table only if the receiver's rule allows it:

- report-only table: insert when the PK is absent; otherwise record a conflict
  and keep the local row;
- LWW/custom table: compare the baseline stamp with any existing winner; a
  strictly greater stamp replaces, an equal or smaller stamp is superseded.

Baseline stamps are rows in a new metadata table keyed by table, encoded PK,
and column (or a presence marker), not fabricated operations in
`_replicord_ops`. Fabricating operations would require inventing counters for
other origins and would make the log lie about history.

## Clock and log after import

The receiver's `_replicord_clock` gets the snapshot's base vector, and its
lamport becomes at least the header lamport. Its own origin counter must be
above any counter it already used; a fresh replica starts at zero and continues
normally.

This creates a state where the clock can be ahead of the local log. The current
`verify_clock_against_log` requires them to agree, so it must gain a baseline
concept:

- a `_replicord_baseline` table stores the snapshot id, base vector, lamport,
  and import time;
- verification accepts `clock[origin] >= log_max(origin)` when a baseline
  covers the difference;
- operations after the baseline remain contiguous and are checked normally;
- a peer behind the baseline gets `HistoryPruned`, never a silent suffix.

The receiver can serve only operations it actually holds. It cannot serve the
pruned prefix; another snapshot is required.

## Digest and failure handling

The header digest covers the canonical table list, row count, and the hash of
each row in order. A mismatch aborts and deletes the temporary rows. A sender
crash leaves no applied rows. A receiver crash mid-transfer leaves temporary
rows that a later import with the same `snapshot_id` replaces; a different id
clears them first.

## Rejected alternatives

- **Copy the SQLite file.** Prohibited by the project rules, incompatible with
  an open connection, and not incrementally verifiable.
- **Replay the whole log forever.** Does not scale and cannot work after
  pruning.
- **Snapshot as a sequence of ordinary insert operations.** Requires fabricating
  counters and dependencies, breaks `verify_clock_against_log`, and would let a
  snapshot peer claim history it never had.
- **Snapshot without provenance.** Later LWW lookups find no winner and either
  treat the row as untouchable or overwrite it; both are wrong.
- **Snapshot that deletes absent rows.** A concurrent local insert would be
  silently lost.

## Tests for wire transfer (planned)

1. Snapshot into an empty replica converges with the source.
2. Snapshot into a replica with a conflicting local row: report-only keeps the
   local row and records a conflict; LWW applies the deterministic stamp order.
3. A later operation from a third peer with a smaller stamp is superseded; with
   a greater stamp it wins.
4. Truncated chunk, bad digest, wrong schema fingerprint, wrong protocol
   version, and wrong base vector each abort with a typed error and no rows.
5. Crash between chunks leaves no applied rows.
6. Reopen after import passes clock/log verification.
7. A peer behind the baseline gets `HistoryPruned`.
8. Bounds: too many rows, row too large, total too large, and zero budget.
9. Snapshot id reuse is idempotent; a partial import is replaced, not merged.
10. Pruning after import does not remove baseline provenance needed for LWW.
