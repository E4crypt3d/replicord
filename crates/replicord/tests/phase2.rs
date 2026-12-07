use replicord::{
    Change, ChangeKind, PeerId, Replica, ReplicaConfig, SqlValue, SyncConfig, VersionVector,
};
use replicord_testing::{memory_pair, sync_pair, sync_pair_with};

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

const SCHEMA: &str = r#"
CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL,
    done INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE items (
    id INTEGER PRIMARY KEY,
    a  TEXT,
    b  INTEGER
);
CREATE TABLE pairs (
    left_key TEXT NOT NULL,
    right_key INTEGER NOT NULL,
    value BLOB,
    PRIMARY KEY (left_key, right_key)
);
"#;

fn new_replica(id: PeerId) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    for table in ["notes", "items", "pairs"] {
        replica.register_table(table).expect("register");
    }
    replica
}

fn insert_note(replica: &Replica, body: &str) {
    replica
        .connection()
        .execute("INSERT INTO notes(body) VALUES (?1)", [body])
        .expect("insert");
}

fn insert_note_with_id(replica: &Replica, id: i64, body: &str) {
    replica
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (?1, ?2)", (id, body))
        .expect("insert");
}

fn note_bodies(replica: &Replica) -> Vec<String> {
    let mut statement = replica
        .connection()
        .prepare("SELECT body FROM notes ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect")
}

#[test]
fn insert_update_delete_are_captured_in_the_business_transaction() {
    let replica = new_replica(peer(1));
    insert_note(&replica, "first");
    replica
        .connection()
        .execute("UPDATE notes SET body = 'second' WHERE id = 1", [])
        .expect("update");
    replica
        .connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("delete");

    assert_eq!(replica.op_count().expect("count"), 3);
    assert_eq!(replica.local_counter().expect("counter"), 3);
}

#[test]
fn rollback_leaves_no_replication_rows() {
    let replica = new_replica(peer(1));
    replica
        .connection()
        .execute_batch(
            "BEGIN;
             INSERT INTO notes(body) VALUES ('rolled back');
             ROLLBACK;",
        )
        .expect("transaction");

    assert_eq!(replica.op_count().expect("count"), 0);
    assert_eq!(replica.local_counter().expect("counter"), 0);
    assert_eq!(note_bodies(&replica).len(), 0);
}

#[test]
fn assigning_a_column_to_itself_creates_no_operation() {
    let replica = new_replica(peer(1));
    insert_note(&replica, "same");
    replica
        .connection()
        .execute("UPDATE notes SET body = body, done = done WHERE id = 1", [])
        .expect("no-op update");
    assert_eq!(replica.local_counter().expect("counter"), 1);
}

#[test]
fn a_primary_key_change_is_a_delete_plus_insert() {
    let replica = new_replica(peer(1));
    insert_note(&replica, "moving");
    replica
        .connection()
        .execute("UPDATE notes SET id = 2 WHERE id = 1", [])
        .expect("pk update");

    assert_eq!(replica.local_counter().expect("counter"), 3);
    let ops = replica
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let kinds: Vec<_> = ops.iter().map(|op| op.change.kind()).collect();
    assert_eq!(
        kinds,
        vec![ChangeKind::Insert, ChangeKind::Delete, ChangeKind::Insert]
    );
    let bodies: Vec<_> = ops
        .iter()
        .filter_map(|op| match &op.change {
            Change::Insert { row } => Some(row.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(bodies[1][0], SqlValue::Integer(2));
}

#[test]
fn multi_column_update_creates_one_operation_per_changed_column() {
    let replica = new_replica(peer(1));
    replica
        .connection()
        .execute("INSERT INTO items(id, a, b) VALUES (1, 'x', 1)", [])
        .expect("insert");
    replica
        .connection()
        .execute("UPDATE items SET a = 'y', b = 2 WHERE id = 1", [])
        .expect("update");
    assert_eq!(replica.local_counter().expect("counter"), 3);

    let ops = replica
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let mut columns: Vec<_> = ops
        .iter()
        .filter_map(|op| match &op.change {
            Change::Update { column, .. } => Some(column.as_str()),
            _ => None,
        })
        .collect();
    columns.sort_unstable();
    assert_eq!(columns, vec!["a", "b"]);
    for op in &ops {
        let expected_deps = if op.id.counter == 1 { 0 } else { 1 };
        assert_eq!(
            op.deps.len(),
            expected_deps,
            "operation {} has wrong dependencies",
            op.id
        );
    }
}

#[test]
fn remote_apply_does_not_generate_local_operations() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, "from a");
    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let report = b.apply_ops(&ops).expect("apply");
    assert_eq!(report.applied, 1);
    assert_eq!(b.local_counter().expect("b counter"), 0);
    assert_eq!(b.op_count().expect("b log"), 1);
    assert_eq!(note_bodies(&b), vec!["from a"]);
    // A second delivery is a no-op.
    let report = b.apply_ops(&ops).expect("apply again");
    assert_eq!(report.applied, 0);
    assert_eq!(report.duplicates, 1);
}

#[test]
fn two_peers_converge() {
    let mut a = new_replica(peer(1));
    let mut b = new_replica(peer(2));
    insert_note_with_id(&a, 100, "from a");
    insert_note_with_id(&b, 200, "from b");

    let report = sync_pair(&mut a, &mut b).expect("sync");
    assert!(report.ops_sent >= 2, "{report:?}");
    assert_eq!(note_bodies(&a), vec!["from a", "from b"]);
    assert_eq!(note_bodies(&b), vec!["from a", "from b"]);
    assert_eq!(a.pending_count().unwrap(), 0);
    assert_eq!(b.pending_count().unwrap(), 0);
}

#[test]
fn out_of_order_operations_are_buffered_until_their_dependency_arrives() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, "one");
    insert_note(&a, "two");
    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    assert_eq!(ops.len(), 2);

    let first = b.apply_ops(&[ops[1].clone()]).expect("second first");
    assert_eq!(first.applied, 0);
    assert_eq!(first.buffered, 1);
    assert_eq!(b.pending_count().unwrap(), 1);
    assert!(note_bodies(&b).is_empty());

    let second = b.apply_ops(&[ops[0].clone()]).expect("first second");
    assert_eq!(second.applied, 2);
    assert_eq!(second.drained, 1);
    assert_eq!(b.pending_count().unwrap(), 0);
    assert_eq!(note_bodies(&b), vec!["one", "two"]);
}

#[test]
fn three_peers_converge_through_an_intermediary() {
    let mut a = new_replica(peer(1));
    let mut b = new_replica(peer(2));
    let mut c = new_replica(peer(3));

    insert_note(&a, "a1");
    sync_pair(&mut a, &mut b).expect("a-b");
    sync_pair(&mut b, &mut c).expect("b-c");
    assert_eq!(note_bodies(&c), vec!["a1"]);

    insert_note(&c, "c1");
    sync_pair(&mut b, &mut c).expect("b-c again");
    sync_pair(&mut a, &mut b).expect("a-b again");

    assert_eq!(note_bodies(&a), vec!["a1", "c1"]);
    assert_eq!(note_bodies(&b), vec!["a1", "c1"]);
    assert_eq!(note_bodies(&c), vec!["a1", "c1"]);
}

#[test]
fn large_batches_are_bounded_and_complete() {
    let mut a = new_replica(peer(1));
    let mut b = new_replica(peer(2));
    a.connection().execute_batch("BEGIN").expect("begin");
    for index in 0..2000 {
        a.connection()
            .execute("INSERT INTO notes(body) VALUES (?1)", [format!("n{index}")])
            .expect("insert");
    }
    a.connection().execute_batch("COMMIT").expect("commit");

    let config = SyncConfig {
        max_ops_per_batch: 64,
        ..SyncConfig::default()
    };
    let report = sync_pair_with(&mut a, &mut b, config).expect("sync");
    assert!(report.batches_sent > 1, "expected several batches");
    assert_eq!(note_bodies(&b).len(), 2000);
    assert_eq!(b.pending_count().unwrap(), 0);
}

#[test]
fn duplicate_delivery_is_idempotent() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, "once");
    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");

    assert_eq!(b.apply_ops(&ops).expect("first").applied, 1);
    let second = b.apply_ops(&ops).expect("second");
    assert_eq!(second.applied, 0);
    assert_eq!(second.duplicates, 1);
    assert_eq!(note_bodies(&b), vec!["once"]);
    assert_eq!(b.op_count().unwrap(), 1);
}

#[test]
fn stale_update_is_reported_not_silently_applied() {
    let mut a = new_replica(peer(1));
    let mut b = new_replica(peer(2));
    insert_note(&a, "base");
    sync_pair(&mut a, &mut b).expect("initial sync");

    // Concurrent edits from both sides to the same column.
    a.connection()
        .execute("UPDATE notes SET body = 'a wins' WHERE id = 1", [])
        .expect("a update");
    sync_pair(&mut a, &mut b).expect("converge base+update");

    b.connection()
        .execute("UPDATE notes SET body = 'b edit' WHERE id = 1", [])
        .expect("b update");
    a.connection()
        .execute("UPDATE notes SET body = 'a edit' WHERE id = 1", [])
        .expect("a second update");
    let conflicting = a
        .ops_after(&VersionVector::new(), 100, usize::MAX)
        .expect("ops")
        .into_iter()
        .rev()
        .find(|op| matches!(op.change, Change::Update { .. }))
        .expect("a second update op");
    let report = b.apply_ops(&[conflicting]).expect("apply stale");

    assert_eq!(report.conflicts, 1, "{report:?}");
    let conflicts = b.conflicts().expect("conflicts");
    assert_eq!(conflicts.len(), 1);
    assert!(conflicts[0].reason.contains("changed"));
    // Nothing is discarded: the local edit and the rejected remote op are both kept.
    assert_eq!(note_bodies(&b), vec!["b edit"]);
    // Both local edits, the replicated insert, and the rejected update (kept
    // for inspection) are all in the log: nothing was silently dropped.
    assert_eq!(b.op_count().unwrap(), 4);
}

#[test]
fn reconnection_catches_up_after_offline_writes() {
    let directory = tempfile::tempdir().expect("tempdir");
    let database = directory.path().join("replica.db");
    let id_a = peer(1);
    let id_b = peer(2);

    let mut a = Replica::open(&database, ReplicaConfig::new(id_a)).expect("a");
    a.connection().execute_batch(SCHEMA).expect("schema");
    for table in ["notes", "items", "pairs"] {
        a.register_table(table).expect("register");
    }

    let mut b = Replica::open(directory.path().join("b.db"), ReplicaConfig::new(id_b)).expect("b");
    b.connection().execute_batch(SCHEMA).expect("schema");
    for table in ["notes", "items", "pairs"] {
        b.register_table(table).expect("register");
    }

    insert_note_with_id(&a, 100, "online");
    sync_pair(&mut a, &mut b).expect("first sync");

    drop(a);
    drop(b);

    // Both sides write while disconnected.
    let a = Replica::open(&database, ReplicaConfig::new(id_a)).expect("reopen a");
    insert_note_with_id(&a, 200, "a offline");
    drop(a);

    let mut b =
        Replica::open(directory.path().join("b.db"), ReplicaConfig::new(id_b)).expect("reopen b");
    insert_note_with_id(&b, 300, "b offline");

    let mut a = Replica::open(&database, ReplicaConfig::new(id_a)).expect("reopen a again");
    let report = sync_pair(&mut a, &mut b).expect("catch-up sync");
    assert!(!report.stalled);
    assert_eq!(note_bodies(&a), vec!["online", "a offline", "b offline"]);
    assert_eq!(note_bodies(&b), note_bodies(&a));
}

#[test]
fn unmanaged_connections_cannot_write_to_replicated_tables() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("guarded.db");
    let mut replica = Replica::open(&path, ReplicaConfig::new(peer(1))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register");
    drop(replica);

    let other = rusqlite::Connection::open(&path).expect("plain connection");
    let error = other
        .execute("INSERT INTO notes(body) VALUES ('unmanaged')", [])
        .expect_err("capture guard must be absent");
    assert!(
        error.to_string().contains("no such function"),
        "unexpected error: {error}"
    );
}

#[test]
fn schema_mismatch_is_a_typed_error() {
    let mut a = new_replica(peer(1));
    let mut b = Replica::open_in_memory(ReplicaConfig::new(peer(2))).expect("open");
    b.connection().execute_batch(SCHEMA).expect("schema");
    b.connection()
        .execute("ALTER TABLE notes ADD COLUMN extra TEXT", [])
        .expect("alter");
    for table in ["notes", "items", "pairs"] {
        b.register_table(table).expect("register");
    }

    let error = sync_pair(&mut a, &mut b).expect_err("must fail");
    let is_schema_mismatch = match error {
        replicord::Error::SchemaMismatch { .. } => true,
        replicord::Error::RemoteAbort { code, .. } => code == replicord::AbortCode::SchemaMismatch,
        _ => false,
    };
    assert!(is_schema_mismatch, "unexpected error: {error}");
}

#[test]
fn altering_a_registered_table_is_detected() {
    let mut a = new_replica(peer(1));
    a.connection()
        .execute("ALTER TABLE notes ADD COLUMN extra TEXT", [])
        .expect("alter");
    let error = a.register_table("notes").expect_err("drift");
    assert!(error.to_string().contains("changed definition"), "{error}");
}

#[test]
fn table_without_primary_key_is_rejected() {
    let mut replica = new_replica(peer(1));
    replica
        .connection()
        .execute_batch("CREATE TABLE loose(value TEXT)")
        .expect("schema");
    let error = replica.register_table("loose").expect_err("rejected");
    assert!(
        error.to_string().contains("primary key"),
        "unexpected error: {error}"
    );
}

#[test]
fn composite_primary_keys_are_replicated() {
    let mut a = new_replica(peer(1));
    let mut b = new_replica(peer(2));
    a.connection()
        .execute(
            "INSERT INTO pairs(left_key, right_key, value) VALUES ('x', 7, ?1)",
            [vec![1u8, 2, 3]],
        )
        .expect("insert");
    sync_pair(&mut a, &mut b).expect("sync");

    let value: Vec<u8> = b
        .connection()
        .query_row(
            "SELECT value FROM pairs WHERE left_key = 'x' AND right_key = 7",
            [],
            |row| row.get(0),
        )
        .expect("row");
    assert_eq!(value, vec![1u8, 2, 3]);
}

#[test]
fn message_stream_framing_round_trips_a_session() {
    // Sanity check that the in-memory harness and the sync driver agree.
    let mut a = new_replica(peer(1));
    let mut b = new_replica(peer(2));
    insert_note(&a, "one");
    let (mut left, mut right) = memory_pair();
    let left_id = a.peer_id();
    let right_id = b.peer_id();
    let outcome = std::thread::scope(|scope| {
        let left_task = scope.spawn(|| {
            replicord::synchronize(
                &mut a,
                &mut left,
                replicord::Role::Initiator,
                &SyncConfig::default(),
            )
        });
        let right_task = scope.spawn(|| {
            replicord::synchronize(
                &mut b,
                &mut right,
                replicord::Role::Responder,
                &SyncConfig::default(),
            )
        });
        (left_task.join().unwrap(), right_task.join().unwrap())
    });
    assert!(outcome.0.is_ok(), "{:?}", outcome.0.err());
    assert!(outcome.1.is_ok(), "{:?}", outcome.1.err());
    assert_ne!(left_id, right_id);
    assert_eq!(note_bodies(&b), vec!["one"]);
}
