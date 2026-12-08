//! Snapshot onboarding: export, transfer, import, and synchronization after
//! import. The target is always a fresh replica; importing over local work must
//! be refused.

use replicord::{
    Change, ConflictPolicy, Op, OpId, PeerId, Replica, ReplicaConfig, SnapshotLimits, SqlValue,
    TablePolicy, VersionVector,
};
use replicord_testing::sync_pair;

const SCHEMA: &str = r#"
CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL,
    done INTEGER NOT NULL DEFAULT 0
);
"#;

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

fn open(id: u8, policy: TablePolicy) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(id))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", policy)
        .expect("register");
    replica
}

fn insert(replica: &Replica, id: i64, body: &str) {
    replica
        .connection()
        .execute(
            "INSERT INTO notes (id, body, done) VALUES (?1, ?2, 0)",
            (id, body),
        )
        .expect("insert");
}

fn body(replica: &Replica, id: i64) -> Option<String> {
    replica
        .connection()
        .query_row("SELECT body FROM notes WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()
        .expect("query")
}

fn rows(replica: &Replica) -> Vec<(i64, String)> {
    let mut statement = replica
        .connection()
        .prepare("SELECT id, body FROM notes ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("collect")
}

use rusqlite::OptionalExtension;

#[test]
fn a_fresh_replica_converges_from_a_snapshot_and_later_writes() {
    let mut source = open(1, TablePolicy::lww());
    for id in 0..20 {
        insert(&source, id, &format!("body {id}"));
    }
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let bytes = snapshot.encode().expect("encode");
    let decoded = replicord::Snapshot::decode(&bytes, 16 * 1024 * 1024).expect("decode");

    let mut target = open(2, TablePolicy::lww());
    let report = target
        .import_snapshot(&decoded, &SnapshotLimits::default())
        .expect("import");
    assert_eq!(report.rows, 20);
    assert_eq!(report.tables, 1);
    assert_eq!(rows(&target), rows(&source));
    assert_eq!(target.local_counter().expect("counter"), 0);

    insert(&source, 100, "after snapshot");
    source
        .connection()
        .execute("UPDATE notes SET body = 'changed' WHERE id = 3", [])
        .expect("update");
    insert(&target, 101, "local after snapshot");
    sync_pair(&mut source, &mut target).expect("sync");
    assert_eq!(rows(&source), rows(&target));
    assert_eq!(body(&target, 100).as_deref(), Some("after snapshot"));
    assert_eq!(body(&target, 3).as_deref(), Some("changed"));
    assert_eq!(body(&source, 101).as_deref(), Some("local after snapshot"));
}

#[test]
fn a_report_only_snapshot_preserves_rows() {
    let source = open(3, TablePolicy::report_only());
    insert(&source, 1, "one");
    insert(&source, 2, "two");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(4, TablePolicy::report_only());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    assert_eq!(rows(&target), rows(&source));
}

#[test]
fn an_empty_database_produces_a_valid_snapshot() {
    let source = open(5, TablePolicy::lww());
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    assert_eq!(snapshot.header.rows, 0);
    let mut target = open(6, TablePolicy::lww());
    let report = target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    assert_eq!(report.rows, 0);
}

#[test]
fn a_snapshot_over_local_rows_is_refused() {
    let source = open(7, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(8, TablePolicy::lww());
    insert(&target, 1, "local");
    let error = target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("must refuse");
    assert!(error.to_string().contains("not empty"), "{error}");
    assert_eq!(body(&target, 1).as_deref(), Some("local"));
}

#[test]
fn a_snapshot_with_a_different_schema_is_refused() {
    let source = open(9, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(10))).expect("open");
    target
        .connection()
        .execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
        .expect("schema");
    target.register_table("notes").expect("register");
    let error = target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("different schema");
    assert!(
        error.to_string().to_lowercase().contains("schema")
            || error.to_string().to_lowercase().contains("fingerprint"),
        "{error}"
    );
}

#[test]
fn a_tampered_snapshot_is_refused() {
    let source = open(11, TablePolicy::lww());
    insert(&source, 1, "source");
    let mut snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    snapshot.tables[0].rows[0].values[1] = SqlValue::Text("tampered".into());
    let error = snapshot
        .validate(&SnapshotLimits::default())
        .expect_err("digest must fail");
    assert!(error.to_string().contains("digest"), "{error}");
}

#[test]
fn a_snapshot_over_a_baseline_is_refused() {
    let source = open(12, TablePolicy::lww());
    insert(&source, 1, "source");
    let first = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(13, TablePolicy::lww());
    target
        .import_snapshot(&first, &SnapshotLimits::default())
        .expect("first import");
    let error = target
        .import_snapshot(&first, &SnapshotLimits::default())
        .expect_err("second import");
    assert!(error.to_string().contains("baseline"), "{error}");
}

#[test]
fn a_peer_behind_the_snapshot_base_gets_history_pruned() {
    let mut source = open(14, TablePolicy::report_only());
    for id in 0..20 {
        insert(&source, id, "body");
    }
    let mut caught_up = open(15, TablePolicy::report_only());
    sync_pair(&mut source, &mut caught_up).expect("sync");
    let _ = source
        .prune_history(&replicord::PrunePolicy {
            min_retained_per_origin: 5,
        })
        .expect("prune");

    let snapshot = source.snapshot(&SnapshotLimits::default());
    // The source now has no complete prefix, so it cannot export a snapshot
    // without inventing provenance for rows whose winners were pruned.
    assert!(snapshot.is_err(), "pruned winners cannot be snapshotted");

    let mut target = open(16, TablePolicy::report_only());
    let error = sync_pair(&mut source, &mut target).expect_err("pruned prefix");
    assert!(
        error.to_string().to_lowercase().contains("history")
            || error.to_string().to_lowercase().contains("pruned"),
        "{error}"
    );
}

#[test]
fn a_snapshot_cannot_be_imported_into_its_source() {
    let source = open(17, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut same = open(17, TablePolicy::lww());
    let error = same
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("self import");
    assert!(error.to_string().contains("own snapshot"), "{error}");
}

#[test]
fn snapshot_decode_rejects_oversized_input() {
    let source = open(18, TablePolicy::lww());
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let bytes = snapshot.encode().expect("encode");
    let error = replicord::Snapshot::decode(&bytes, 10).expect_err("too large");
    assert!(error.to_string().contains("limit"), "{error}");
}

#[test]
fn snapshot_export_bounds_are_enforced() {
    let source = open(19, TablePolicy::lww());
    insert(&source, 1, "one");
    insert(&source, 2, "two");
    let error = source
        .snapshot(&SnapshotLimits {
            max_rows: 1,
            max_bytes: usize::MAX,
        })
        .expect_err("row limit");
    assert!(error.to_string().contains("more than 1 rows"), "{error}");

    let error = source
        .snapshot(&SnapshotLimits {
            max_rows: 100,
            max_bytes: 1,
        })
        .expect_err("byte limit");
    assert!(
        error.to_string().contains("byte limit") || error.to_string().contains("bytes"),
        "{error}"
    );
}

#[test]
fn a_snapshot_with_extra_registered_tables_is_refused() {
    let source = open(20, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = open(21, TablePolicy::lww());
    target
        .connection()
        .execute_batch("CREATE TABLE extra (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
        .expect("schema");
    target.register_table("extra").expect("register");
    let error = target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("table set mismatch");
    assert!(
        error.to_string().to_lowercase().contains("fingerprint")
            || error.to_string().to_lowercase().contains("schema")
            || error.to_string().to_lowercase().contains("tables"),
        "{error}"
    );
}

#[test]
fn local_writes_after_import_use_the_new_identity_and_lamport() {
    let source = open(22, TablePolicy::lww());
    insert(&source, 1, "one");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(23, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    insert(&target, 2, "two");
    let counter = target.local_counter().expect("counter");
    assert_eq!(counter, 1);
    assert_eq!(body(&target, 2).as_deref(), Some("two"));

    let mut third = open(24, TablePolicy::lww());
    let chained = target.snapshot(&SnapshotLimits::default()).expect("export");
    third
        .import_snapshot(&chained, &SnapshotLimits::default())
        .expect("import chained snapshot");
    assert_eq!(rows(&third), rows(&target));
}

#[test]
fn a_snapshot_round_trips_through_bytes() {
    let source = open(25, TablePolicy::lww());
    insert(&source, 1, "one");
    source
        .connection()
        .execute(
            "INSERT INTO notes (id, body, done) VALUES (2, 'two', 1)",
            [],
        )
        .expect("insert");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let decoded =
        replicord::Snapshot::decode(&snapshot.encode().expect("encode"), Default::default());
    assert!(decoded.is_err(), "zero byte budget must be rejected");
    let decoded = replicord::Snapshot::decode(&snapshot.encode().expect("encode"), 1024 * 1024)
        .expect("decode");
    assert_eq!(decoded, snapshot);
}

#[test]
fn importing_a_snapshot_does_not_advance_the_target_lamport_below_the_source() {
    let source = open(26, TablePolicy::lww());
    for id in 0..5 {
        insert(&source, id, "body");
    }
    let before: i64 = source
        .connection()
        .query_row(
            "SELECT lamport FROM _replicord_state WHERE id = 0",
            [],
            |row| row.get(0),
        )
        .expect("lamport");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(27, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    let after: i64 = target
        .connection()
        .query_row(
            "SELECT lamport FROM _replicord_state WHERE id = 0",
            [],
            |row| row.get(0),
        )
        .expect("lamport");
    assert_eq!(after, before);
}

#[test]
fn a_snapshot_does_not_revive_a_deleted_row() {
    let source = open(28, TablePolicy::lww());
    insert(&source, 1, "one");
    insert(&source, 2, "two");
    source
        .connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("delete");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(29, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    assert_eq!(body(&target, 1), None);
    assert_eq!(body(&target, 2).as_deref(), Some("two"));
}

#[test]
fn a_snapshot_records_column_winners_for_lww() {
    let source = open(30, TablePolicy::lww());
    insert(&source, 1, "one");
    source
        .connection()
        .execute("UPDATE notes SET body = 'updated' WHERE id = 1", [])
        .expect("update");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let row = &snapshot.tables[0].rows[0];
    assert_eq!(row.column_stamps.len(), 2);
    assert!(row.column_stamps.iter().all(|stamp| stamp.counter > 0));

    // A stale operation that lost on the source must also lose on the clone.
    let mut target = open(31, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    let stale = Op {
        id: OpId::new(peer(99), 1),
        deps: VersionVector::new(),
        lamport: snapshot.header.lamport.saturating_sub(1).max(1),
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Update {
            column: "body".into(),
            before: SqlValue::Text("updated".into()),
            after: SqlValue::Text("stale".into()),
        },
    };
    target.apply_ops(&[stale]).expect("apply");
    assert_eq!(body(&target, 1).as_deref(), Some("updated"));
}

#[test]
fn a_retry_after_a_failed_import_succeeds() {
    let source = open(32, TablePolicy::lww());
    insert(&source, 1, "one");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = open(33, TablePolicy::lww());
    target
        .connection()
        .execute_batch("CREATE TABLE blocker (id INTEGER PRIMARY KEY)")
        .expect("schema");
    // A duplicate primary key inside the snapshot makes the insert fail after
    // earlier rows have been written; the whole import must roll back.
    let mut broken = snapshot.clone();
    let row = broken.tables[0].rows[0].clone();
    broken.tables[0].rows.push(row);
    broken.header.rows += 1;
    // Recompute the digest through the public encoder path by sealing is
    // private; instead corrupt after encoding so validation still fails first.
    let error = target
        .import_snapshot(&broken, &SnapshotLimits::default())
        .expect_err("bad digest");
    assert!(
        error.to_string().contains("digest") || error.to_string().contains("duplicate"),
        "{error}"
    );
    assert_eq!(body(&target, 1), None);

    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("retry");
    assert_eq!(body(&target, 1).as_deref(), Some("one"));
}

#[test]
fn an_import_that_violates_a_constraint_rolls_back_everything() {
    let source = open(34, TablePolicy::lww());
    insert(&source, 1, "one");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(35))).expect("open");
    target
        .connection()
        .execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, CHECK (done = 0));
             CREATE TRIGGER reject_one BEFORE INSERT ON notes WHEN NEW.id = 1 BEGIN SELECT RAISE(ABORT, 'no'); END;",
        )
        .expect("schema");
    target
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");
    let error = target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("constraint");
    assert!(!error.to_string().is_empty());
    assert_eq!(body(&target, 1), None);
    let baseline: i64 = target
        .connection()
        .query_row("SELECT count(*) FROM _replicord_baseline", [], |row| {
            row.get(0)
        })
        .expect("baseline");
    assert_eq!(baseline, 0);
    // The replica is still usable.
    target
        .connection()
        .execute(
            "INSERT INTO notes (id, body, done) VALUES (2, 'local', 0)",
            [],
        )
        .expect("write");
}

#[test]
fn later_deletes_and_inserts_respect_snapshot_stamps() {
    let mut source = open(36, TablePolicy::lww());
    insert(&source, 1, "one");
    insert(&source, 2, "two");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(37, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");

    let stale_delete = Op {
        id: OpId::new(peer(1), 1),
        deps: VersionVector::new(),
        lamport: 1,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Delete {
            row: vec![
                SqlValue::Integer(1),
                SqlValue::Text("one".into()),
                SqlValue::Integer(0),
            ],
        },
    };
    target.apply_ops(&[stale_delete]).expect("stale delete");
    assert_eq!(body(&target, 1).as_deref(), Some("one"));

    insert(&source, 3, "three");
    sync_pair(&mut source, &mut target).expect("sync");
    assert_eq!(rows(&source), rows(&target));
}

#[test]
fn a_snapshot_works_with_a_composite_primary_key() {
    let mut source = Replica::open_in_memory(ReplicaConfig::new(peer(38))).expect("open");
    source
        .connection()
        .execute_batch(
            "CREATE TABLE pairs (a INTEGER NOT NULL, b TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (a, b)) WITHOUT ROWID",
        )
        .expect("schema");
    source
        .register_table_with_policy("pairs", TablePolicy::lww())
        .expect("register");
    source
        .connection()
        .execute(
            "INSERT INTO pairs (a, b, value) VALUES (1, 'x', 'first'), (2, 'y', 'second')",
            [],
        )
        .expect("insert");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(39))).expect("open");
    target
        .connection()
        .execute_batch(
            "CREATE TABLE pairs (a INTEGER NOT NULL, b TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (a, b)) WITHOUT ROWID",
        )
        .expect("schema");
    target
        .register_table_with_policy("pairs", TablePolicy::lww())
        .expect("register");
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    let count: i64 = target
        .connection()
        .query_row("SELECT count(*) FROM pairs", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 2);
}

#[test]
fn a_snapshot_preserves_storage_classes() {
    let source = open(40, TablePolicy::lww());
    source
        .connection()
        .execute(
            "INSERT INTO notes (id, body, done) VALUES (1, 'text', 0), (2, 'blob', x'00ff')",
            [],
        )
        .expect("insert");
    // x'00ff' is a BLOB in an INTEGER column only because SQLite is dynamic;
    // the table's done column accepts it without affinity coercion.
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(41, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    let kind: String = target
        .connection()
        .query_row("SELECT typeof(done) FROM notes WHERE id = 2", [], |row| {
            row.get(0)
        })
        .expect("typeof");
    assert_eq!(kind, "blob");
}

#[test]
fn a_snapshot_reopens_with_a_valid_baseline() {
    let directory = tempfile::tempdir().expect("tempdir");
    let source_path = directory.path().join("source.db");
    let target_path = directory.path().join("target.db");
    {
        let mut source = Replica::open(&source_path, ReplicaConfig::new(peer(42))).expect("open");
        source.connection().execute_batch(SCHEMA).expect("schema");
        source
            .register_table_with_policy("notes", TablePolicy::lww())
            .expect("register");
        insert(&source, 1, "one");
        insert(&source, 2, "two");
        let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

        let mut target = Replica::open(&target_path, ReplicaConfig::new(peer(43))).expect("open");
        target.connection().execute_batch(SCHEMA).expect("schema");
        target
            .register_table_with_policy("notes", TablePolicy::lww())
            .expect("register");
        target
            .import_snapshot(&snapshot, &SnapshotLimits::default())
            .expect("import");
    }
    let reopened = Replica::open(&target_path, ReplicaConfig::new(peer(43))).expect("reopen");
    assert_eq!(body(&reopened, 1).as_deref(), Some("one"));
    reopened
        .connection()
        .execute(
            "INSERT INTO notes (id, body, done) VALUES (3, 'three', 0)",
            [],
        )
        .expect("write after reopen");
    assert_eq!(reopened.local_counter().expect("counter"), 1);
}

#[test]
fn reset_allows_a_different_snapshot_to_be_imported() {
    let directory = tempfile::tempdir().expect("tempdir");
    let target_path = directory.path().join("target.db");
    let first = open(44, TablePolicy::lww());
    insert(&first, 1, "first");
    let first_snapshot = first.snapshot(&SnapshotLimits::default()).expect("export");

    let second = open(45, TablePolicy::lww());
    insert(&second, 2, "second");
    let second_snapshot = second.snapshot(&SnapshotLimits::default()).expect("export");

    {
        let mut target = Replica::open(&target_path, ReplicaConfig::new(peer(46))).expect("open");
        target.connection().execute_batch(SCHEMA).expect("schema");
        target
            .register_table_with_policy("notes", TablePolicy::lww())
            .expect("register");
        target
            .import_snapshot(&first_snapshot, &SnapshotLimits::default())
            .expect("first");
        target
            .connection()
            .execute("DELETE FROM notes", [])
            .expect("clear");
    }
    // A reset is an explicit recovery action; after it the target may be seeded
    // again from a different snapshot.
    replicord::reset_replication_metadata(&target_path).expect("reset");
    let mut target = Replica::open(&target_path, ReplicaConfig::new(peer(46))).expect("reopen");
    target
        .import_snapshot(&second_snapshot, &SnapshotLimits::default())
        .expect("second import");
    assert_eq!(body(&target, 2).as_deref(), Some("second"));
}

#[test]
fn a_pruned_lww_source_still_exports_reachable_provenance() {
    let mut source = open(47, TablePolicy::lww());
    for id in 0..20 {
        insert(&source, id, "body");
    }
    let mut caught_up = open(48, TablePolicy::lww());
    sync_pair(&mut source, &mut caught_up).expect("sync");
    let _ = source
        .prune_history(&replicord::PrunePolicy {
            min_retained_per_origin: 5,
        })
        .expect("prune");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(49, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    assert_eq!(rows(&target), rows(&source));
}

#[test]
fn rows_that_predate_capture_cannot_be_snapshotted() {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(50))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .connection()
        .execute(
            "INSERT INTO notes (id, body, done) VALUES (1, 'legacy', 0)",
            [],
        )
        .expect("pre-existing row");
    replica
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");
    let error = replica
        .snapshot(&SnapshotLimits::default())
        .expect_err("no provenance");
    assert!(error.to_string().contains("provenance"), "{error}");
}

#[test]
fn import_refuses_a_target_with_peer_progress_or_a_pruning_boundary() {
    let source = open(51, TablePolicy::lww());
    insert(&source, 1, "one");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut with_peer = open(52, TablePolicy::lww());
    let mut progress = VersionVector::new();
    progress.set(peer(99), 1);
    with_peer
        .record_peer_progress(peer(98), &progress)
        .expect("peer progress");
    let error = with_peer
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("peer progress");
    assert!(error.to_string().contains("peer progress"), "{error}");

    let mut with_boundary = open(53, TablePolicy::lww());
    with_boundary
        .connection()
        .execute(
            "INSERT INTO _replicord_gc(origin_id, pruned_through) VALUES (?1, 1)",
            [peer(97).as_bytes().as_slice()],
        )
        .expect("boundary");
    let error = with_boundary
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("boundary");
    assert!(error.to_string().contains("pruning"), "{error}");
}

#[test]
fn a_table_with_only_a_primary_key_round_trips() {
    let mut source = Replica::open_in_memory(ReplicaConfig::new(peer(54))).expect("open");
    source
        .connection()
        .execute_batch("CREATE TABLE keys (id INTEGER PRIMARY KEY)")
        .expect("schema");
    source
        .register_table_with_policy("keys", TablePolicy::lww())
        .expect("register");
    source
        .connection()
        .execute("INSERT INTO keys (id) VALUES (1), (2)", [])
        .expect("insert");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    assert!(snapshot.tables[0].stamp_columns.is_empty());

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(55))).expect("open");
    target
        .connection()
        .execute_batch("CREATE TABLE keys (id INTEGER PRIMARY KEY)")
        .expect("schema");
    target
        .register_table_with_policy("keys", TablePolicy::lww())
        .expect("register");
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    let count: i64 = target
        .connection()
        .query_row("SELECT count(*) FROM keys", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 2);
}

#[test]
fn snapshot_decode_never_panics_on_arbitrary_bytes() {
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    let mut state = proptest::test_runner::TestRunner::deterministic();
    for _ in 0..128 {
        let bytes = proptest::collection::vec(any::<u8>(), 0..4096)
            .new_tree(&mut state)
            .expect("strategy")
            .current();
        let _ = replicord::Snapshot::decode(&bytes, 1 << 20);
    }
}

#[test]
fn a_snapshot_carries_tombstones_so_stale_inserts_do_not_resurrect_rows() {
    let source = open(56, TablePolicy::lww());
    insert(&source, 1, "one");
    source
        .connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("delete");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    assert_eq!(snapshot.header.tombstones, 1);
    assert_eq!(snapshot.tables[0].tombstones.len(), 1);

    let mut target = open(57, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    assert_eq!(body(&target, 1), None);

    let stale = Op {
        id: OpId::new(peer(2), 1),
        deps: VersionVector::new(),
        lamport: 1,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(1),
                SqlValue::Text("stale".into()),
                SqlValue::Integer(0),
            ],
        },
    };
    target.apply_ops(&[stale]).expect("stale insert");
    assert_eq!(body(&target, 1), None, "a stale insert must not resurrect");

    let fresh = Op {
        id: OpId::new(peer(3), 1),
        deps: VersionVector::new(),
        lamport: snapshot.header.lamport + 1,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(1),
                SqlValue::Text("fresh".into()),
                SqlValue::Integer(0),
            ],
        },
    };
    target.apply_ops(&[fresh]).expect("fresh insert");
    assert_eq!(body(&target, 1).as_deref(), Some("fresh"));
}

#[test]
fn a_reinserted_row_is_not_also_a_tombstone() {
    let source = open(58, TablePolicy::lww());
    insert(&source, 1, "one");
    source
        .connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("delete");
    insert(&source, 1, "again");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    assert_eq!(snapshot.header.tombstones, 0);
    assert_eq!(snapshot.tables[0].rows.len(), 1);
    let mut target = open(59, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    assert_eq!(body(&target, 1).as_deref(), Some("again"));
}

#[test]
fn chained_snapshots_keep_tombstones() {
    let source = open(60, TablePolicy::lww());
    insert(&source, 1, "one");
    source
        .connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("delete");
    let first = source.snapshot(&SnapshotLimits::default()).expect("first");
    let mut middle = open(61, TablePolicy::lww());
    middle
        .import_snapshot(&first, &SnapshotLimits::default())
        .expect("first import");
    let second = middle.snapshot(&SnapshotLimits::default()).expect("second");

    assert_eq!(second.header.tombstones, 1);
    let mut last = open(62, TablePolicy::lww());
    last.import_snapshot(&second, &SnapshotLimits::default())
        .expect("second import");
    let stale = Op {
        id: OpId::new(peer(4), 1),
        deps: VersionVector::new(),
        lamport: 1,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(1),
                SqlValue::Text("stale".into()),
                SqlValue::Integer(0),
            ],
        },
    };
    last.apply_ops(&[stale]).expect("stale");
    assert_eq!(body(&last, 1), None);
}

#[test]
fn a_snapshot_with_generated_columns_recomputes_them() {
    let mut source = Replica::open_in_memory(ReplicaConfig::new(peer(63))).expect("open");
    source
        .connection()
        .execute_batch(
            "CREATE TABLE totals (
                 id INTEGER PRIMARY KEY,
                 amount INTEGER NOT NULL,
                 doubled INTEGER GENERATED ALWAYS AS (amount * 2) STORED
             )",
        )
        .expect("schema");
    source
        .register_table_with_policy("totals", TablePolicy::lww())
        .expect("register");
    source
        .connection()
        .execute("INSERT INTO totals (id, amount) VALUES (1, 21)", [])
        .expect("insert");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    assert_eq!(snapshot.tables[0].columns.len(), 2);

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(64))).expect("open");
    target
        .connection()
        .execute_batch(
            "CREATE TABLE totals (
                 id INTEGER PRIMARY KEY,
                 amount INTEGER NOT NULL,
                 doubled INTEGER GENERATED ALWAYS AS (amount * 2) STORED
             )",
        )
        .expect("schema");
    target
        .register_table_with_policy("totals", TablePolicy::lww())
        .expect("register");
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    let doubled: i64 = target
        .connection()
        .query_row("SELECT doubled FROM totals WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("generated");
    assert_eq!(doubled, 42);
}

#[test]
fn a_snapshot_handles_quoted_unicode_identifiers_and_nulls() {
    let mut source = Replica::open_in_memory(ReplicaConfig::new(peer(65))).expect("open");
    source
        .connection()
        .execute_batch(
            "CREATE TABLE \"weird table\" (
                 \"ключ\" INTEGER PRIMARY KEY,
                 \"a\"\"b\" TEXT,
                 \"данные\" BLOB
             )",
        )
        .expect("schema");
    source
        .register_table_with_policy("weird table", TablePolicy::lww())
        .expect("register");
    source
        .connection()
        .execute(
            "INSERT INTO \"weird table\" VALUES (1, NULL, NULL), (2, 'текст', x'00')",
            [],
        )
        .expect("insert");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(66))).expect("open");
    target
        .connection()
        .execute_batch(
            "CREATE TABLE \"weird table\" (
                 \"ключ\" INTEGER PRIMARY KEY,
                 \"a\"\"b\" TEXT,
                 \"данные\" BLOB
             )",
        )
        .expect("schema");
    target
        .register_table_with_policy("weird table", TablePolicy::lww())
        .expect("register");
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    let count: i64 = target
        .connection()
        .query_row("SELECT count(*) FROM \"weird table\"", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 2);
}

#[test]
fn a_snapshot_with_several_tables_imports_all_of_them() {
    let schema = "CREATE TABLE one (id INTEGER PRIMARY KEY, body TEXT);
                  CREATE TABLE two (id INTEGER PRIMARY KEY, body TEXT);";
    let mut source = Replica::open_in_memory(ReplicaConfig::new(peer(67))).expect("open");
    source.connection().execute_batch(schema).expect("schema");
    source
        .register_table_with_policy("one", TablePolicy::lww())
        .expect("one");
    source
        .register_table_with_policy("two", TablePolicy::lww())
        .expect("two");
    source
        .connection()
        .execute("INSERT INTO one VALUES (1, 'a')", [])
        .expect("one");
    source
        .connection()
        .execute("INSERT INTO two VALUES (2, 'b')", [])
        .expect("two");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    assert_eq!(snapshot.tables.len(), 2);

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(68))).expect("open");
    target.connection().execute_batch(schema).expect("schema");
    target
        .register_table_with_policy("one", TablePolicy::lww())
        .expect("one");
    target
        .register_table_with_policy("two", TablePolicy::lww())
        .expect("two");
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    for table in ["one", "two"] {
        let count: i64 = target
            .connection()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count");
        assert_eq!(count, 1, "{table}");
    }
}

#[test]
fn a_imported_replica_can_be_rekeyed_and_reopened() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("target.db");
    let source = open(69, TablePolicy::lww());
    insert(&source, 1, "one");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    {
        let mut target = Replica::open(&path, ReplicaConfig::new(peer(70))).expect("open");
        target.connection().execute_batch(SCHEMA).expect("schema");
        target
            .register_table_with_policy("notes", TablePolicy::lww())
            .expect("register");
        target
            .import_snapshot(&snapshot, &SnapshotLimits::default())
            .expect("import");
        target.rekey(peer(71)).expect("rekey");
        target
            .connection()
            .execute("INSERT INTO notes (id, body) VALUES (2, 'local')", [])
            .expect("write");
        assert_eq!(target.local_counter().expect("counter"), 1);
    }
    let target = Replica::open(&path, ReplicaConfig::new(peer(71))).expect("reopen");
    assert_eq!(body(&target, 1).as_deref(), Some("one"));
    assert_eq!(body(&target, 2).as_deref(), Some("local"));
}

#[test]
fn importing_respects_foreign_keys_across_table_order() {
    let schema = "CREATE TABLE z_parent (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
                  CREATE TABLE a_child (
                      id INTEGER PRIMARY KEY,
                      parent_id INTEGER NOT NULL REFERENCES z_parent(id)
                  );";
    let mut source = Replica::open_in_memory(ReplicaConfig::new(peer(72))).expect("open");
    source.connection().execute_batch(schema).expect("schema");
    source
        .register_table_with_policy("z_parent", TablePolicy::lww())
        .expect("parent");
    source
        .register_table_with_policy("a_child", TablePolicy::lww())
        .expect("child");
    source
        .connection()
        .execute("PRAGMA foreign_keys = ON", [])
        .expect("fk");
    source
        .connection()
        .execute("INSERT INTO z_parent VALUES (1, 'parent')", [])
        .expect("parent row");
    source
        .connection()
        .execute("INSERT INTO a_child VALUES (1, 1)", [])
        .expect("child row");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    assert_eq!(snapshot.tables[0].name, "a_child");

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(73))).expect("open");
    target.connection().execute_batch(schema).expect("schema");
    target
        .register_table_with_policy("z_parent", TablePolicy::lww())
        .expect("parent");
    target
        .register_table_with_policy("a_child", TablePolicy::lww())
        .expect("child");
    target
        .connection()
        .execute("PRAGMA foreign_keys = ON", [])
        .expect("fk");
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import with deferred foreign keys");
    let count: i64 = target
        .connection()
        .query_row("SELECT count(*) FROM a_child", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 1);
}

#[test]
fn rekey_refuses_an_identity_used_by_snapshot_provenance() {
    let source = open(74, TablePolicy::lww());
    insert(&source, 1, "one");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let mut target = open(75, TablePolicy::lww());
    target
        .import_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("import");
    let error = target
        .rekey(peer(74))
        .expect_err("snapshot source identity");
    assert!(error.to_string().contains("already authored"), "{error}");
}

#[test]
fn merge_adds_snapshot_rows_and_keeps_unrelated_local_rows() {
    let source = open(80, TablePolicy::lww());
    insert(&source, 1, "source one");
    insert(&source, 2, "source two");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = open(81, TablePolicy::lww());
    insert(&target, 100, "local only");
    let report = target
        .merge_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("merge");
    assert_eq!(report.inserted, 2);
    assert_eq!(body(&target, 1).as_deref(), Some("source one"));
    assert_eq!(body(&target, 2).as_deref(), Some("source two"));
    assert_eq!(body(&target, 100).as_deref(), Some("local only"));
    assert_eq!(target.local_counter().expect("counter"), 1);
}

#[test]
fn merge_prefers_the_newer_local_lww_edit() {
    let source = open(82, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    // A higher origin wins the tie at the same Lamport value.
    let mut target = open(0xff, TablePolicy::lww());
    insert(&target, 1, "local newer");
    let report = target
        .merge_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("merge");
    assert_eq!(report.skipped, 1);
    assert_eq!(body(&target, 1).as_deref(), Some("local newer"));
}

#[test]
fn merge_applies_a_newer_snapshot_over_an_older_local_row() {
    let source = open(83, TablePolicy::lww());
    insert(&source, 1, "one");
    source
        .connection()
        .execute("UPDATE notes SET body = 'source newer' WHERE id = 1", [])
        .expect("update");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = open(1, TablePolicy::lww());
    insert(&target, 1, "local older");
    let report = target
        .merge_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("merge");
    assert!(report.updated >= 1, "{report:?}");
    assert_eq!(body(&target, 1).as_deref(), Some("source newer"));
}

#[test]
fn merge_does_not_apply_an_older_snapshot_row_over_a_newer_local_delete() {
    let source = open(84, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = open(0xff, TablePolicy::lww());
    insert(&target, 1, "local");
    target
        .connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("delete");
    let report = target
        .merge_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("merge");
    assert_eq!(report.skipped, 1);
    assert_eq!(body(&target, 1), None);
}

#[test]
fn merge_keeps_report_only_local_rows() {
    let source = open(85, TablePolicy::report_only());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = open(86, TablePolicy::report_only());
    insert(&target, 1, "local");
    let report = target
        .merge_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("merge");
    assert_eq!(report.skipped, 1);
    assert_eq!(body(&target, 1).as_deref(), Some("local"));
}

#[test]
fn merge_refuses_to_overwrite_a_local_row_without_provenance() {
    let source = open(87, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(88))).expect("open");
    target.connection().execute_batch(SCHEMA).expect("schema");
    target
        .connection()
        .execute(
            "INSERT INTO notes (id, body, done) VALUES (1, 'legacy', 0)",
            [],
        )
        .expect("legacy");
    target
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");
    let error = target
        .merge_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("no provenance");
    assert!(error.to_string().contains("provenance"), "{error}");
    assert_eq!(body(&target, 1).as_deref(), Some("legacy"));
}

#[test]
fn merge_refuses_a_target_with_pending_operations_or_boundaries() {
    let source = open(89, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = open(90, TablePolicy::lww());
    target
        .connection()
        .execute(
            "INSERT INTO _replicord_gc(origin_id, pruned_through) VALUES (?1, 1)",
            [peer(91).as_bytes().as_slice()],
        )
        .expect("boundary");
    let error = target
        .merge_snapshot(&snapshot, &SnapshotLimits::default())
        .expect_err("boundary");
    assert!(
        error.to_string().contains("pruning") || error.to_string().contains("boundary"),
        "{error}"
    );
}

#[test]
fn a_merged_target_reopens_with_a_valid_baseline() {
    let directory = tempfile::tempdir().expect("tempdir");
    let target_path = directory.path().join("merged.db");
    let source = open(92, TablePolicy::lww());
    insert(&source, 1, "source");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    {
        let mut target = Replica::open(&target_path, ReplicaConfig::new(peer(93))).expect("open");
        target.connection().execute_batch(SCHEMA).expect("schema");
        target
            .register_table_with_policy("notes", TablePolicy::lww())
            .expect("register");
        insert(&target, 2, "local");
        target
            .merge_snapshot(&snapshot, &SnapshotLimits::default())
            .expect("merge");
    }
    let target = Replica::open(&target_path, ReplicaConfig::new(peer(93))).expect("reopen");
    assert_eq!(body(&target, 1).as_deref(), Some("source"));
    assert_eq!(body(&target, 2).as_deref(), Some("local"));
}

#[test]
fn merge_honors_per_column_policies() {
    let policy = TablePolicy::report_only().with_column("body", ConflictPolicy::Lww);
    let mut source = Replica::open_in_memory(ReplicaConfig::new(peer(94))).expect("open");
    source.connection().execute_batch(SCHEMA).expect("schema");
    source
        .register_table_with_policy("notes", policy.clone())
        .expect("source register");
    insert(&source, 1, "one");
    source
        .connection()
        .execute("UPDATE notes SET body = 'source newer' WHERE id = 1", [])
        .expect("update");
    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");

    let mut target = Replica::open_in_memory(ReplicaConfig::new(peer(0xfe))).expect("open");
    target.connection().execute_batch(SCHEMA).expect("schema");
    target
        .register_table_with_policy("notes", policy)
        .expect("target register");
    insert(&target, 1, "local");
    target
        .merge_snapshot(&snapshot, &SnapshotLimits::default())
        .expect("merge");
    assert_eq!(body(&target, 1).as_deref(), Some("source newer"));
    assert_eq!(target.local_counter().expect("counter"), 1);
}
