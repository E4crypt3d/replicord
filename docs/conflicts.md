# Conflicts

Applying an operation never silently overwrites or deletes a different local
value. What happens instead is chosen per table and, optionally, per column.

## Policies

```rust
use replicord::{ConflictPolicy, TablePolicy};

// Report everything (default).
let strict = TablePolicy::report_only();

// Last writer wins for the whole table.
let lww = TablePolicy::lww();

// Last writer wins, except one column uses an application resolver.
let mixed = TablePolicy::lww()
    .with_column("status", ConflictPolicy::Custom("monotonic_status".into()));
```

The policy is stored with the table and included in the replicated-schema
fingerprint. Replicas with different policies refuse to synchronize: merging
the same history with two different rules would diverge.

## Report-only (default)

An update is applied only if the local value still equals the operation's
`before` value. A delete is applied only if the local row still equals the
delete's before image. A row with no logged or baseline provenance is refused by
both. Otherwise the operation is logged with status `conflict` and a row is
written to `_replicord_conflicts` with the reason:

- `local value changed since the operation was created`
- `row changed since the operation was created` (delete)
- `row already exists with different values`
- `row does not exist for update`
- `row exists outside the replication log`
- `constraint violation: ...`

The local value is kept. Nothing is discarded: the operation remains in the
history and the conflict is visible through `Replica::conflicts()`.

```rust
for conflict in replica.conflicts()? {
    println!("{:?} on {:?}: {}", conflict.op_id, conflict.pk, conflict.reason);
    replica.dismiss_conflict(conflict.id)?;
}
```

## Last writer wins

The total order is `(lamport, origin peer id, counter)`. Lamport values are
strictly increasing in causal order and intrinsic to each operation, so the
winner does not depend on arrival order.

- **Columns are independent.** Concurrent edits to different columns both
  survive. The winner is computed per column from the operation log. When an
  insert replaces an existing row, a column whose logged winner is newer than
  the insert keeps its local value; the insert supplies only the columns it
  actually outranks. This is what makes an insert and a concurrent column
  update converge regardless of which arrives first.
- **Presence is separate.** Inserts and deletes compete for row existence.
  A concurrent delete beats an update; an update cannot resurrect a deleted
  row, but a later insert can.
- **Rows without provenance are untouchable.** A row that exists in the
  database but has no insert, update, or baseline stamp (for example, a row
  written before Replicord was added) is not overwritten or deleted by LWW.
  The operation is recorded as `row exists outside the replication log`.
  Seed such a database from a snapshot, or write the row after registration.
  A custom resolver follows the same rule; it only runs when the row has
  provenance.
- **Losers are kept** in the log with status `superseded`, not reported as
  conflicts. They still participate in future comparisons, so a replica that
  receives history in a different order reaches the same result.
- **Rejected operations are not winners.** An operation recorded as a conflict
  did not write the row, so it is excluded from presence and column
  comparisons. Otherwise the first refused overwrite would make an untracked
  row look replicated and let the next one through.
- **Local writes participate** without extra work; they are already in the log
  with their Lamport value.

## Custom resolvers

A custom resolver runs for column updates under a `Custom(name)` policy. It
receives the local value, the remote value, the primary key, and the remote
operation's metadata, and returns one of:

```rust
Resolution::KeepLocal    // supersede the remote operation
Resolution::TakeRemote   // write the remote value
Resolution::Replace(v)   // write an application-chosen value
```

Resolvers are registered by name on each replica:

```rust
replica.register_resolver("monotonic_status", Arc::new(|ctx| {
    // Order states never regress: compare stage indices.
    ...
}));
```

Determinism is required. The same context must produce the same resolution on
every replica, and the resolution must be stable regardless of how many times
it runs. A resolver that reads the wall clock, randomness, or mutable external
state breaks convergence.

Presence decisions (insert vs delete) do not call custom resolvers because
there is no single column to inspect; tables with a custom default use the LWW
presence rule for that part.

## Choosing a policy

| Data | Policy |
|---|---|
| User-editable fields with a clear "latest edit wins" rule | `Lww` |
| Append-only history (measurements, versions, audit rows) | insert-only; no updates, so no conflict arises |
| Monotonic state machines (order stages) | `Custom` with an index comparison |
| Financial counters or anything where merging is not acceptable | `ReportOnly`; require coordination |
| Unknown | `ReportOnly` — it is visible and safe |

Per-column LWW is usually the right choice: it keeps edits to independent
fields instead of throwing one column's change away with the row.
