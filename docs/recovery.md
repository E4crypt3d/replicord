# Recovery

## The database was restored from a backup

Replicord checks on every open that the applied clock and the operation log
agree: for each origin, the clock's applied prefix must be the newest operation
in the log. A database restored from a different point in time than its data
fails with:

```
replication metadata is inconsistent for <peer>: clock says 42, log says 17;
the database was likely restored from an older backup
```

What to do:

1. **Preferred:** restore every replica from the same coordinated backup, then
   resume. No history is lost and no counters regress.
2. **Or** reset only the restored replica's replication metadata:

   ```rust
   replicord::reset_replication_metadata("/path/app.db")?;
   ```

   This clears operations, dependencies, parked operations, conflicts, and peer
   progress, and resets the local counter to zero. User data, registered
   tables, triggers, and the peer identity are kept. After reopening, the
   replica pulls history from its peers.

   Consequences: peers must still hold the operations this replica needs. Any
   row that already exists locally and whose insert arrives again is reported
   as a conflict rather than overwritten. Dismiss or resolve those through the
   normal conflict API.

3. **Or** create a fresh database with a new peer identity and let the
   application copy or re-enter its data.

Never edit counters in `_replicord_clock` by hand. Two replicas using the same
identity with different counters can produce operations that look like
duplicates but carry different data.

## A peer is far behind

Nothing needs to happen while its history is still present. A session sends
only what the peer lacks. If the peer's needed operations were pruned,
`ops_after` returns `Error::HistoryPruned` naming the origin, the needed
counter, and the first retained counter. The sending side cannot reconstruct
the prefix; seed the peer or restore a replica that still has it. The error is
preferred to sending a suffix that can never apply.

Pruning consults every known peer's last acknowledged prefix and only removes
operations below the minimum. A peer with no recorded progress blocks pruning
entirely (the safe prefix is zero). This is deliberate.

Pruning is not compatible with history-free onboarding. A replica that has never
synchronized is not in `_replicord_peers`, so it does not lower the safe prefix:
if every known peer is caught up, pruning can discard operations that a new
replica would need to build the current state. Bootstrap new replicas before
pruning, keep a retention window large enough for expected onboarding, or seed a
new replica from a consistent copy as described below.

## Seeding a new replica from a snapshot

`Replica::snapshot` exports a logical snapshot with row and column provenance.
Encode it with `Snapshot::encode`, transfer it by any channel, and import it into
a fresh replica with `import_snapshot`. The target must have no operations,
peer progress, conflicts, pruning boundaries, or rows. A snapshot target cannot
serve operations below the snapshot's base vector; another peer that needs them
must be snapshotted separately.

## Seeding a new replica from a copy

This is a manual bootstrap, not ordinary synchronization. It is the only
supported way to start from a database copy.

1. Quiesce writes to the source, or take a point-in-time copy with SQLite's
   backup API or `VACUUM INTO`. Do not copy a database file that another
   connection is writing.
2. Open the copy with the source identity, call `replica.rekey(new_identity)`,
   and close it. `rekey` keeps the copied history and gives new writes a fresh
   origin counter.
3. Open the copy with the new identity, then synchronize normally. The new
   replica can serve the copied history and receives later writes.

`rekey` does not merge identities or invent history. It refuses an identity
that already authored operations or snapshot provenance, and an identity
recorded as a known peer, a parked origin, or a pruning boundary. Two replicas
must never share an identity; a cloned identity makes counters and
acknowledgements ambiguous.

## Pruning history

```rust
let report = replica.prune_history(&replicord::PrunePolicy {
    min_retained_per_origin: 1_000,
})?;
```

- Runs only when at least one peer has acknowledged progress.
- For each origin, keeps the newest `min_retained_per_origin` operations and
  everything a peer has not yet acknowledged.
- For tables with a resolved policy (LWW or custom), also keeps the winning
  operation for every row and column, because future conflict decisions need
  it.
- Removes dependency rows for deleted operations.

The open-time clock/log check still passes after pruning because the newest
operation of every origin is always retained.

## Crash behavior

- A crash during a business transaction rolls back the business change and its
  log rows together.
- A crash during apply rolls back the batch; the sender did not receive an
  `Ack` and resends.
- A crash after the receiver's commit but before the `Ack` causes a resend.
  The receiver deduplicates by `(origin, counter)`, so nothing is applied
  twice.
- The capture flag is connection-local and never persisted, so a crash cannot
  leave capture disabled.

## Corrupt replication metadata

Unreadable blobs, wrong fingerprint lengths, unknown change kinds, and counters
outside SQLite's integer range produce typed `CorruptMetadata` errors. They are
never "repaired" silently. If the corruption is isolated to replication history
and user data is intact, `reset_replication_metadata` is the controlled path.

## Conflicts after recovery

A recovered replica may report conflicts for rows that were created
independently while it was offline or restored. Inspect them with
`Replica::conflicts()`, keep or overwrite the local value as the application
requires, then `dismiss_conflict(id)` (or `clear_conflicts()`) so the table does
not grow without bound.
