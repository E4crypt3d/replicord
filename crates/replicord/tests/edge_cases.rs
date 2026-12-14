use replicord::{
    Change, ChangeKind, Op, OpId, PeerId, Replica, ReplicaConfig, SqlValue, TablePolicy,
    VersionVector,
};
use replicord_testing::{memory_pair, sync_pair, FailingSendStream};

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
"#;

fn new_replica(id: PeerId) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register notes");
    replica.register_table("items").expect("register items");
    replica
}

fn insert_note(replica: &Replica, id: i64, body: &str) {
    replica
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (?1, ?2)", (id, body))
        .expect("insert");
}

fn bodies(replica: &Replica) -> Vec<(i64, String)> {
    let mut statement = replica
        .connection()
        .prepare("SELECT id, body FROM notes ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect")
}

fn winner_index_present(replica: &Replica) -> bool {
    let count: i64 = replica
        .connection()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = '_replicord_ops_winner'",
            [],
            |row| row.get(0),
        )
        .expect("query");
    count == 1
}

#[test]
fn multi_row_statements_capture_each_row() {
    let replica = new_replica(peer(1));
    replica
        .connection()
        .execute_batch(
            "INSERT INTO notes(id, body) VALUES (1, 'a'), (2, 'b'), (3, 'c');
             UPDATE notes SET body = body || '!' WHERE id <= 2;
             DELETE FROM notes WHERE id >= 2;",
        )
        .expect("statements");

    // 3 inserts + 2 updates + 2 deletes.
    assert_eq!(replica.local_counter().expect("counter"), 7);
    assert_eq!(replica.op_count().expect("ops"), 7);
}

#[test]
fn a_transaction_spanning_tables_is_captured_together() {
    let replica = new_replica(peer(1));
    replica
        .connection()
        .execute_batch(
            "BEGIN;
             INSERT INTO notes(id, body) VALUES (1, 'n');
             INSERT INTO items(id, a, b) VALUES (1, 'i', 2);
             COMMIT;",
        )
        .expect("transaction");
    assert_eq!(replica.local_counter().expect("counter"), 2);

    replica
        .connection()
        .execute_batch(
            "BEGIN;
             INSERT INTO notes(id, body) VALUES (2, 'rolled back');
             ROLLBACK;",
        )
        .expect("rollback");
    assert_eq!(replica.local_counter().expect("counter"), 2);
}

#[test]
fn storage_classes_survive_a_round_trip() {
    let mut a = Replica::open_in_memory(ReplicaConfig::new(peer(1))).expect("open");
    a.connection()
        .execute_batch(
            "CREATE TABLE vals (
                 id INTEGER PRIMARY KEY,
                 t  TEXT,
                 b  BLOB,
                 r  REAL,
                 n  INTEGER,
                 z  TEXT
             )",
        )
        .expect("schema");
    a.register_table("vals").expect("register");

    a.connection()
        .execute(
            "INSERT INTO vals(id, t, b, r, n, z) VALUES (1, ?1, ?2, ?3, ?4, NULL)",
            rusqlite::params!["héllo \u{1F600}", vec![0u8, 1, 2, 255], 1.5f64, -9i64],
        )
        .expect("insert");
    a.connection()
        .execute(
            "INSERT INTO vals(id, t, b, r, n, z) VALUES (2, '', x'', 0.0, 0, '')",
            [],
        )
        .expect("insert");

    let mut b = Replica::open_in_memory(ReplicaConfig::new(peer(2))).expect("open");
    b.connection()
        .execute_batch(
            "CREATE TABLE vals (
                 id INTEGER PRIMARY KEY,
                 t  TEXT,
                 b  BLOB,
                 r  REAL,
                 n  INTEGER,
                 z  TEXT
             )",
        )
        .expect("schema");
    b.register_table("vals").expect("register");

    sync_pair(&mut a, &mut b).expect("sync");

    let row: (String, Vec<u8>, f64, i64) = b
        .connection()
        .query_row("SELECT t, b, r, n FROM vals WHERE id = 1", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("row");
    assert_eq!(row.0, "héllo \u{1F600}");
    assert_eq!(row.1, vec![0u8, 1, 2, 255]);
    assert_eq!(row.2, 1.5);
    assert_eq!(row.3, -9);

    let kinds: (String, String, String, String) = b
        .connection()
        .query_row(
            "SELECT typeof(z), typeof(t), typeof(r), typeof(n) FROM vals WHERE id = 2",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("row");
    assert_eq!(
        kinds,
        (
            "text".into(),
            "text".into(),
            "real".into(),
            "integer".into()
        )
    );
}

#[test]
fn without_rowid_and_text_primary_keys_work() {
    let mut a = Replica::open_in_memory(ReplicaConfig::new(peer(1))).expect("open");
    a.connection()
        .execute_batch("CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT) WITHOUT ROWID")
        .expect("schema");
    a.register_table("kv").expect("register");
    a.connection()
        .execute("INSERT INTO kv(k, v) VALUES ('alpha', 'one')", [])
        .expect("insert");

    let mut b = Replica::open_in_memory(ReplicaConfig::new(peer(2))).expect("open");
    b.connection()
        .execute_batch("CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT) WITHOUT ROWID")
        .expect("schema");
    b.register_table("kv").expect("register");

    sync_pair(&mut a, &mut b).expect("sync");
    let value: String = b
        .connection()
        .query_row("SELECT v FROM kv WHERE k = 'alpha'", [], |row| row.get(0))
        .expect("row");
    assert_eq!(value, "one");
}

#[test]
fn generated_columns_are_excluded_and_still_computed() {
    let mut a = Replica::open_in_memory(ReplicaConfig::new(peer(1))).expect("open");
    a.connection()
        .execute_batch(
            "CREATE TABLE gen (
                 id     INTEGER PRIMARY KEY,
                 value  INTEGER NOT NULL,
                 doubled INTEGER GENERATED ALWAYS AS (value * 2) STORED
             )",
        )
        .expect("schema");
    let meta = a.register_table("gen").expect("register");
    assert_eq!(meta.columns, vec!["id".to_owned(), "value".to_owned()]);
    a.connection()
        .execute("INSERT INTO gen(id, value) VALUES (1, 21)", [])
        .expect("insert");

    let mut b = Replica::open_in_memory(ReplicaConfig::new(peer(2))).expect("open");
    b.connection()
        .execute_batch(
            "CREATE TABLE gen (
                 id     INTEGER PRIMARY KEY,
                 value  INTEGER NOT NULL,
                 doubled INTEGER GENERATED ALWAYS AS (value * 2) STORED
             )",
        )
        .expect("schema");
    b.register_table("gen").expect("register");
    sync_pair(&mut a, &mut b).expect("sync");

    let doubled: i64 = b
        .connection()
        .query_row("SELECT doubled FROM gen WHERE id = 1", [], |row| row.get(0))
        .expect("row");
    assert_eq!(doubled, 42);
}

#[test]
fn nullable_primary_keys_and_virtual_tables_are_rejected() {
    let mut replica = new_replica(peer(1));
    replica
        .connection()
        .execute_batch("CREATE TABLE bad_pk(k TEXT PRIMARY KEY, v TEXT)")
        .expect("schema");
    let error = replica.register_table("bad_pk").expect_err("rejected");
    assert!(error.to_string().contains("nullable"), "{error}");

    replica
        .connection()
        .execute_batch("CREATE VIRTUAL TABLE docs USING fts5(body)")
        .expect("schema");
    let error = replica.register_table("docs").expect_err("rejected");
    assert!(error.to_string().contains("virtual"), "{error}");
}

#[test]
fn a_newer_metadata_version_is_rejected_instead_of_modified() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("future.db");
    let id = peer(1);
    {
        let replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
        replica
            .connection()
            .execute("UPDATE _replicord_state SET schema_version = 99", [])
            .expect("bump");
    }
    let error = Replica::open(&path, ReplicaConfig::new(id)).expect_err("rejected");
    assert!(error.to_string().contains("newer"), "{error}");
    let reset = replicord::reset_replication_metadata(&path)
        .expect_err("reset must not modify a newer metadata version");
    assert!(reset.to_string().contains("newer"), "{reset}");
}

#[test]
fn the_replica_identity_is_pinned_to_the_database() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("identity.db");
    {
        Replica::open(&path, ReplicaConfig::new(peer(1))).expect("open");
    }
    let error = Replica::open(&path, ReplicaConfig::new(peer(2))).expect_err("rejected");
    assert!(error.to_string().contains("identity"), "{error}");
}

#[test]
fn schema_drift_is_detected_when_reopening() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("drift.db");
    let id = peer(1);
    {
        let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
        replica.connection().execute_batch(SCHEMA).expect("schema");
        replica.register_table("notes").expect("register");
    }
    rusqlite::Connection::open(&path)
        .expect("plain")
        .execute("ALTER TABLE notes ADD COLUMN surprise TEXT", [])
        .expect("alter");
    let error = Replica::open(&path, ReplicaConfig::new(id)).expect_err("rejected");
    assert!(error.to_string().contains("changed definition"), "{error}");
}

#[test]
fn pending_operations_survive_a_restart() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("pending.db");
    let id = peer(2);
    {
        let mut b = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
        b.connection().execute_batch(SCHEMA).expect("schema");
        b.register_table("notes").expect("register");
    }

    let a = new_replica(peer(1));
    insert_note(&a, 1, "one");
    insert_note(&a, 2, "two");
    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");

    {
        let b = Replica::open(&path, ReplicaConfig::new(id)).expect("reopen");
        let report = b.apply_ops(&[ops[1].clone()]).expect("buffer");
        assert_eq!(report.buffered, 1);
        assert_eq!(b.pending_count().unwrap(), 1);
    }

    let b = Replica::open(&path, ReplicaConfig::new(id)).expect("reopen");
    let report = b.apply_ops(&[ops[0].clone()]).expect("drain");
    assert_eq!(report.applied, 2);
    assert_eq!(report.drained, 1);
    assert_eq!(b.pending_count().unwrap(), 0);
    assert_eq!(bodies(&b), vec![(1, "one".into()), (2, "two".into())]);
}

#[test]
fn applying_inside_an_application_transaction_is_rejected() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, 1, "x");
    let ops = a
        .ops_after(&VersionVector::new(), 1, usize::MAX)
        .expect("ops");

    b.connection().execute_batch("BEGIN").expect("begin");
    let error = b.apply_ops(&ops).expect_err("nested");
    assert!(error.to_string().contains("already inside"), "{error}");
    b.connection().execute_batch("ROLLBACK").expect("rollback");
}

#[test]
fn an_operation_claiming_our_identity_is_rejected() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, 1, "x");
    let mut forged = a
        .ops_after(&VersionVector::new(), 1, usize::MAX)
        .expect("ops")
        .remove(0);
    forged.id = OpId::new(b.peer_id(), 1);

    let error = b.apply_ops(&[forged]).expect_err("forged");
    assert!(error.to_string().contains("identity"), "{error}");
}

#[test]
fn an_operation_for_an_unregistered_table_is_rejected() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, 1, "x");
    let mut op = a
        .ops_after(&VersionVector::new(), 1, usize::MAX)
        .expect("ops")
        .remove(0);
    op.table = "ghost".into();

    let error = b.apply_ops(&[op]).expect_err("unknown table");
    assert!(error.to_string().contains("not registered"), "{error}");
    assert_eq!(b.pending_count().unwrap(), 0);
}

#[test]
fn a_primary_key_change_sent_as_an_update_is_rejected() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, 1, "x");
    let mut op = a
        .ops_after(&VersionVector::new(), 1, usize::MAX)
        .expect("ops")
        .remove(0);
    op.change = Change::Update {
        column: "id".into(),
        before: SqlValue::Integer(1),
        after: SqlValue::Integer(2),
    };

    let error = b.apply_ops(&[op]).expect_err("pk update");
    assert!(error.to_string().contains("delete plus insert"), "{error}");
}

#[test]
fn a_crash_between_commit_and_ack_does_not_advance_the_sender_cursor() {
    let mut a = new_replica(peer(1));
    let mut b = new_replica(peer(2));
    insert_note(&a, 1, "durable");

    let (left, right) = memory_pair();
    // Responder sends: hello_ack (0), done (1), ack after apply (2).
    let mut failing = FailingSendStream::new(right, 2);
    let a_id = a.peer_id();
    let outcome = std::thread::scope(|scope| {
        let a_ref = &mut a;
        let b_ref = &mut b;
        let initiator = scope.spawn(move || {
            let mut left = left;
            replicord::synchronize(
                a_ref,
                &mut left,
                replicord::Role::Initiator,
                &replicord::SyncConfig::default(),
            )
        });
        let responder = scope.spawn(move || {
            replicord::synchronize(
                b_ref,
                &mut failing,
                replicord::Role::Responder,
                &replicord::SyncConfig::default(),
            )
        });
        (initiator.join().unwrap(), responder.join().unwrap())
    });
    assert!(outcome.0.is_err(), "initiator must observe the failure");
    assert!(outcome.1.is_err(), "responder must observe the failure");

    // The responder committed, but the initiator never saw an ack.
    let progress = a
        .peer_progress(b.peer_id())
        .expect("progress")
        .expect("recorded");
    assert_eq!(
        progress.get(&a_id),
        0,
        "sender must not treat unacknowledged ops as delivered"
    );
    assert_eq!(bodies(&b), vec![(1, "durable".into())]);

    // A later session converges without duplicating rows.
    sync_pair(&mut a, &mut b).expect("recovery sync");
    assert_eq!(bodies(&b), vec![(1, "durable".into())]);
    assert_eq!(b.op_count().unwrap(), 1);
}

#[test]
fn three_peer_relay_resolves_an_initially_stalled_operation() {
    let mut a = new_replica(peer(1));
    let mut b = new_replica(peer(2));
    let mut c = new_replica(peer(3));

    insert_note(&a, 100, "from a");
    insert_note(&c, 300, "from c");

    // A and C each hold only their own operation, so a direct A<->B sync
    // leaves B missing the other dependency until both sides have synced.
    sync_pair(&mut a, &mut b).expect("a-b");
    sync_pair(&mut b, &mut c).expect("b-c");
    assert_eq!(bodies(&c).len(), 2);
    sync_pair(&mut a, &mut b).expect("a-b again");
    assert_eq!(bodies(&a).len(), 2);
    assert_eq!(bodies(&b).len(), 2);
    assert_eq!(bodies(&c).len(), 2);
}

#[test]
fn a_duplicate_insert_is_idempotent_even_when_the_row_matches() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, 1, "same");
    let ops = a
        .ops_after(&VersionVector::new(), 1, usize::MAX)
        .expect("ops");
    assert_eq!(b.apply_ops(&ops).expect("first").applied, 1);
    assert_eq!(b.apply_ops(&ops).expect("duplicate").duplicates, 1);
    assert!(b.conflicts().expect("conflicts").is_empty());
}

#[test]
fn conflicting_concurrent_inserts_are_reported_and_never_overwrite() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    // Both replicas use the same key for different content: the classic
    // locally-generated-rowid collision.
    insert_note(&a, 1, "from a");
    insert_note(&b, 1, "from b");

    let ops_a = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let ops_b = b
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let report_a = a.apply_ops(&ops_b).expect("apply b");
    let report_b = b.apply_ops(&ops_a).expect("apply a");
    assert_eq!(report_a.conflicts, 1);
    assert_eq!(report_b.conflicts, 1);
    assert_eq!(bodies(&a), vec![(1, "from a".into())]);
    assert_eq!(bodies(&b), vec![(1, "from b".into())]);
    assert_eq!(a.conflicts().expect("conflicts").len(), 1);
    assert_eq!(b.conflicts().expect("conflicts").len(), 1);
}

#[test]
fn update_of_a_missing_row_is_reported_not_created() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&a, 1, "x");
    a.connection()
        .execute("UPDATE notes SET body = 'y' WHERE id = 1", [])
        .expect("update");
    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let update = ops
        .into_iter()
        .find(|op| op.change.kind() == ChangeKind::Update)
        .expect("update op");

    // Apply the insert so the update's dependency is satisfied, then remove
    // the row locally and deliver the update.
    let all = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    b.apply_ops(&all[..1]).expect("insert");
    b.connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("local delete");

    let report = b.apply_ops(&[update]).expect("apply");
    assert_eq!(report.conflicts, 1);
    assert_eq!(bodies(&b), Vec::<(i64, String)>::new());
    assert_eq!(b.conflicts().expect("conflicts").len(), 1);
}

#[test]
fn unknown_operation_change_code_cannot_be_decoded() {
    assert!(ChangeKind::from_code(9).is_none());
    let op = Op {
        id: OpId::new(peer(1), 1),
        deps: VersionVector::new(),
        lamport: 1,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(1),
                SqlValue::Text("x".into()),
                SqlValue::Integer(0),
            ],
        },
    };
    assert!(op.validate().is_ok());
}

#[test]
fn replace_capture_requires_the_recursive_triggers_option() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("replace.db");
    let mut replica = Replica::open(
        &path,
        ReplicaConfig {
            recursive_triggers: true,
            ..ReplicaConfig::new(peer(1))
        },
    )
    .expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register");
    insert_note(&replica, 1, "old");
    replica
        .connection()
        .execute(
            "INSERT OR REPLACE INTO notes(id, body) VALUES (1, 'new')",
            [],
        )
        .expect("replace");

    let kinds: Vec<_> = replica
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops")
        .into_iter()
        .map(|op| op.change.kind())
        .collect();
    assert_eq!(
        kinds,
        vec![ChangeKind::Insert, ChangeKind::Delete, ChangeKind::Insert]
    );
}

#[test]
fn the_pending_buffer_is_bounded() {
    let a = new_replica(peer(1));
    insert_note(&a, 1, "one");
    insert_note(&a, 2, "two");
    insert_note(&a, 3, "three");
    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");

    let mut b = Replica::open_in_memory(ReplicaConfig {
        max_pending_ops: 1,
        ..ReplicaConfig::new(peer(2))
    })
    .expect("open");
    b.connection().execute_batch(SCHEMA).expect("schema");
    b.register_table("notes").expect("register");

    assert_eq!(
        b.apply_ops(&[ops[2].clone()]).expect("one parked").buffered,
        1
    );
    let error = b.apply_ops(&[ops[1].clone()]).expect_err("limit");
    assert!(error.to_string().contains("parked"), "{error}");
    assert_eq!(b.pending_count().unwrap(), 1);
}

#[test]
fn an_operation_beyond_the_sqlite_integer_range_is_rejected() {
    let a = new_replica(peer(1));
    insert_note(&a, 1, "x");
    let mut op = a
        .ops_after(&VersionVector::new(), 1, usize::MAX)
        .expect("ops")
        .remove(0);
    op.id.counter = u64::MAX;
    op.deps = VersionVector::new();
    assert!(op.validate().is_err());
}

#[test]
fn an_oversized_value_is_rejected_at_capture() {
    let replica = new_replica(peer(1));
    replica
        .connection()
        .execute_batch("CREATE TABLE blobs(id INTEGER PRIMARY KEY, payload BLOB)")
        .expect("schema");
    let mut replica = replica;
    replica.register_table("blobs").expect("register");

    let big = vec![7u8; 9 * 1024 * 1024];
    let error = replica
        .connection()
        .execute("INSERT INTO blobs(id, payload) VALUES (1, ?1)", [big])
        .expect_err("rejected");
    assert!(error.to_string().contains("replication limit"), "{error}");
    assert_eq!(replica.op_count().unwrap(), 0);
}

#[test]
fn tables_beyond_the_operation_limits_are_rejected_at_registration() {
    let mut replica = new_replica(peer(1));
    let columns = (0..300)
        .map(|index| format!("c{index} INTEGER"))
        .collect::<Vec<_>>()
        .join(", ");
    replica
        .connection()
        .execute_batch(&format!(
            "CREATE TABLE wide(id INTEGER PRIMARY KEY, {columns})"
        ))
        .expect("wide schema");
    let error = replica.register_table("wide").expect_err("too wide");
    assert!(error.to_string().contains("exceed"), "{error}");

    let pk = (0..17)
        .map(|index| format!("k{index} INTEGER NOT NULL"))
        .collect::<Vec<_>>()
        .join(", ");
    replica
        .connection()
        .execute_batch(&format!(
            "CREATE TABLE many_pk({pk}, PRIMARY KEY (k0, k1, k2, k3, k4, k5, k6, k7, k8, k9, k10, k11, k12, k13, k14, k15, k16))"
        ))
        .expect("many pk schema");
    let error = replica
        .register_table("many_pk")
        .expect_err("too many pk columns");
    assert!(error.to_string().contains("primary-key"), "{error}");

    let long_name = "t".repeat(129);
    replica
        .connection()
        .execute_batch(&format!(
            "CREATE TABLE \"{long_name}\"(id INTEGER PRIMARY KEY)"
        ))
        .expect("long name schema");
    let error = replica
        .register_table(&long_name)
        .expect_err("long identifier");
    assert!(error.to_string().contains("exceeds"), "{error}");
}

#[test]
fn a_primary_key_only_table_replicates() {
    let mut a = Replica::open_in_memory(ReplicaConfig::new(peer(1))).expect("open");
    a.connection()
        .execute_batch("CREATE TABLE tags(id INTEGER PRIMARY KEY)")
        .expect("schema");
    a.register_table("tags").expect("register");
    a.connection()
        .execute("INSERT INTO tags(id) VALUES (7)", [])
        .expect("insert");

    let mut b = Replica::open_in_memory(ReplicaConfig::new(peer(2))).expect("open");
    b.connection()
        .execute_batch("CREATE TABLE tags(id INTEGER PRIMARY KEY)")
        .expect("schema");
    b.register_table("tags").expect("register");
    sync_pair(&mut a, &mut b).expect("sync");

    let count: i64 = b
        .connection()
        .query_row("SELECT count(*) FROM tags", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 1);
}

#[test]
fn quoted_and_unicoded_identifiers_replicate() {
    let schema = r#"
        CREATE TABLE "odd table" (
            "odd ""key""" TEXT NOT NULL PRIMARY KEY,
            "välue col" TEXT
        )
    "#;
    let mut a = Replica::open_in_memory(ReplicaConfig::new(peer(1))).expect("open");
    a.connection().execute_batch(schema).expect("schema");
    a.register_table("odd table").expect("register");
    a.connection()
        .execute(
            "INSERT INTO \"odd table\"(\"odd \"\"key\"\"\", \"välue col\") VALUES ('k', 'v')",
            [],
        )
        .expect("insert");

    let mut b = Replica::open_in_memory(ReplicaConfig::new(peer(2))).expect("open");
    b.connection().execute_batch(schema).expect("schema");
    b.register_table("odd table").expect("register");
    sync_pair(&mut a, &mut b).expect("sync");

    let value: String = b
        .connection()
        .query_row(
            "SELECT \"välue col\" FROM \"odd table\" WHERE \"odd \"\"key\"\"\" = 'k'",
            [],
            |row| row.get(0),
        )
        .expect("row");
    assert_eq!(value, "v");
}

#[test]
fn an_invalid_operation_rolls_back_the_whole_batch() {
    let a = new_replica(peer(1));
    insert_note(&a, 1, "valid");
    let mut ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let mut invalid = ops[0].clone();
    invalid.id.counter = 0;
    invalid.deps = VersionVector::new();
    ops.push(invalid);

    let b = new_replica(peer(2));
    let error = b.apply_ops(&ops).expect_err("invalid");
    assert!(error.to_string().contains("counter"), "{error}");
    assert_eq!(b.op_count().unwrap(), 0);
    assert!(bodies(&b).is_empty());
    assert_eq!(b.pending_count().unwrap(), 0);
}

#[test]
fn a_conflict_does_not_abort_the_rest_of_the_batch() {
    let a = new_replica(peer(1));
    let b = new_replica(peer(2));
    insert_note(&b, 1, "local");
    a.connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'remote')", [])
        .expect("conflicting insert");
    a.connection()
        .execute("INSERT INTO notes(id, body) VALUES (2, 'second')", [])
        .expect("second insert");
    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");

    let report = b.apply_ops(&ops).expect("apply");
    assert_eq!(report.conflicts, 1);
    assert_eq!(report.applied, 2);
    assert_eq!(bodies(&b), vec![(1, "local".into()), (2, "second".into())]);
    assert_eq!(b.conflicts().expect("conflicts").len(), 1);
}

#[test]
fn the_winner_index_is_always_present() {
    let replica = new_replica(peer(1));
    assert!(winner_index_present(&replica));

    let mut lww = Replica::open_in_memory(ReplicaConfig::new(peer(2))).expect("open");
    lww.connection().execute_batch(SCHEMA).expect("schema");
    lww.register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");
    assert!(winner_index_present(&lww));

    lww.unregister_table("notes").expect("unregister");
    assert!(winner_index_present(&lww));
}

#[test]
fn a_dropped_winner_index_is_recreated_on_reopen() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("winner.db");
    let target_id = peer(2);

    let source = new_replica(peer(1));
    insert_note(&source, 1, "one");
    insert_note(&source, 2, "two");
    insert_note(&source, 3, "three");
    let insert_ops = source
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("insert ops");
    assert_eq!(insert_ops.len(), 3);

    {
        let mut target = Replica::open(&path, ReplicaConfig::new(target_id)).expect("open");
        target.connection().execute_batch(SCHEMA).expect("schema");
        target.register_table("notes").expect("register");
        target.apply_ops(&insert_ops).expect("apply inserts");
        target
            .connection()
            .execute_batch("DROP INDEX _replicord_ops_winner")
            .expect("drop index");
        assert!(!winner_index_present(&target));
    }

    source
        .connection()
        .execute("UPDATE notes SET body = 'updated' WHERE id = 1", [])
        .expect("update");
    source
        .connection()
        .execute("DELETE FROM notes WHERE id = 2", [])
        .expect("delete");
    let all_ops = source
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let later_ops = &all_ops[insert_ops.len()..];
    assert_eq!(later_ops.len(), 2);

    let target = Replica::open(&path, ReplicaConfig::new(target_id)).expect("reopen");
    assert!(winner_index_present(&target));
    let report = target
        .apply_ops(later_ops)
        .expect("apply update and delete");
    assert_eq!(report.applied, 2);
    assert_eq!(report.conflicts, 0);
    assert_eq!(
        bodies(&target),
        vec![(1, "updated".into()), (3, "three".into())]
    );
}

#[test]
fn an_intentional_schema_migration_can_re_register() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("migrate.db");
    let id = peer(1);
    {
        let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
        replica
            .connection()
            .execute_batch("CREATE TABLE things(id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
            .expect("schema");
        replica.register_table("things").expect("register");
        replica
            .connection()
            .execute("INSERT INTO things(id, name) VALUES (1, 'first')", [])
            .expect("insert");
    }
    rusqlite::Connection::open(&path)
        .expect("plain")
        .execute("ALTER TABLE things ADD COLUMN note TEXT", [])
        .expect("alter");

    // A normal open refuses the changed shape.
    assert!(Replica::open(&path, ReplicaConfig::new(id)).is_err());

    let mut replica =
        Replica::open_for_migration(&path, ReplicaConfig::new(id)).expect("migration open");
    replica
        .register_table_migrated("things", TablePolicy::report_only())
        .expect("re-register");
    let meta = replica
        .registered_tables()
        .find(|meta| meta.name == "things")
        .expect("registered");
    assert_eq!(
        meta.columns,
        vec!["id".to_owned(), "name".to_owned(), "note".to_owned()]
    );

    replica
        .connection()
        .execute(
            "INSERT INTO things(id, name, note) VALUES (2, 'second', 'after migration')",
            [],
        )
        .expect("insert");
    drop(replica);

    let replica =
        Replica::open(&path, ReplicaConfig::new(id)).expect("normal open after migration");
    let note: String = replica
        .connection()
        .query_row("SELECT note FROM things WHERE id = 2", [], |row| row.get(0))
        .expect("row");
    assert_eq!(note, "after migration");
}

#[test]
fn a_reused_operation_id_with_different_payload_is_ignored() {
    use replicord::{Change, Op, OpId, SqlValue, VersionVector};

    let b = new_replica(peer(11));
    let origin = PeerId::from_bytes([90; 32]);
    let mut first = Op {
        id: OpId::new(origin, 1),
        deps: VersionVector::new(),
        lamport: 1,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(1),
                SqlValue::Text("first".into()),
                SqlValue::Integer(0),
            ],
        },
    };
    b.apply_ops(&[first.clone()]).expect("apply");
    assert_eq!(bodies(&b), vec![(1, "first".to_owned())]);

    first.change = Change::Insert {
        row: vec![
            SqlValue::Integer(1),
            SqlValue::Text("second".into()),
            SqlValue::Integer(0),
        ],
    };
    first.lamport = 99;
    let report = b.apply_ops(&[first]).expect("duplicate");
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.applied, 0);
    assert_eq!(bodies(&b), vec![(1, "first".to_owned())]);
}

#[test]
fn reserved_and_sqlite_table_names_are_rejected() {
    let mut replica = new_replica(peer(12));
    for name in ["_replicord_ops", "sqlite_stat1"] {
        let error = replica.register_table(name).expect_err("reserved name");
        assert!(error.to_string().contains("reserved"), "{error}");
    }
}

#[test]
fn a_table_registered_under_another_case_is_rejected() {
    let mut replica = new_replica(peer(13));
    replica
        .connection()
        .execute_batch("CREATE TABLE Mixed (id INTEGER PRIMARY KEY, body TEXT)")
        .expect("schema");
    replica.register_table("Mixed").expect("first");
    let error = replica.register_table("mixed").expect_err("second case");
    assert!(error.to_string().contains("different case"), "{error}");
    assert_eq!(replica.registered_tables().count(), 3);
}

#[test]
fn unregistering_with_another_case_removes_the_registration() {
    let mut replica = new_replica(peer(14));
    replica
        .connection()
        .execute_batch("CREATE TABLE Mixed2 (id INTEGER PRIMARY KEY, body TEXT)")
        .expect("schema");
    replica.register_table("Mixed2").expect("register");
    assert!(replica.unregister_table("mixed2").expect("unregister"));
    assert!(!replica
        .registered_tables()
        .any(|meta| meta.name.eq_ignore_ascii_case("Mixed2")));
    replica
        .connection()
        .execute("INSERT INTO Mixed2 (id, body) VALUES (1, 'x')", [])
        .expect("write without capture");
}

#[test]
fn temporary_tables_are_rejected() {
    let mut replica = new_replica(peer(15));
    replica
        .connection()
        .execute_batch("CREATE TEMP TABLE scratch (id INTEGER PRIMARY KEY, body TEXT)")
        .expect("temp table");
    let error = replica.register_table("scratch").expect_err("temp");
    assert!(
        error.to_string().contains("temporary") || error.to_string().contains("survive"),
        "{error}"
    );
}

#[test]
fn attached_database_tables_are_not_silently_registered() {
    let mut replica = new_replica(peer(16));
    replica
        .connection()
        .execute_batch(
            "ATTACH DATABASE ':memory:' AS aux;
             CREATE TABLE aux.things (id INTEGER PRIMARY KEY, body TEXT);",
        )
        .expect("attach");
    let outcome = replica.register_table("aux.things");
    // Either a typed rejection or an explicit missing-table error is acceptable;
    // silently registering a table the snapshot and trigger code cannot address
    // is not.
    assert!(outcome.is_err(), "attached table was accepted");
}

#[test]
fn one_invalid_operation_rolls_back_the_whole_apply_batch() {
    let replica = new_replica(peer(17));
    let origin = peer(80);
    let valid = Op {
        id: OpId::new(origin, 1),
        deps: VersionVector::new(),
        lamport: 1,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(1),
                SqlValue::Text("valid".into()),
                SqlValue::Integer(0),
            ],
        },
    };
    let invalid = Op {
        id: OpId::new(origin, 2),
        deps: {
            let mut deps = VersionVector::new();
            deps.set(origin, 1);
            deps
        },
        lamport: 2,
        table: "not_registered".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert {
            row: vec![SqlValue::Integer(1)],
        },
    };
    let error = replica
        .apply_ops(&[valid, invalid])
        .expect_err("batch must fail");
    assert!(!error.to_string().is_empty());
    assert!(bodies(&replica).is_empty());
    assert_eq!(replica.local_counter().expect("counter"), 0);
    let logged: i64 = replica
        .connection()
        .query_row("SELECT count(*) FROM _replicord_ops", [], |row| row.get(0))
        .expect("log");
    assert_eq!(logged, 0);
}
