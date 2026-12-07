//! Capture edge cases: unusual identifiers, primary-key changes, no-op writes,
//! and boundary values.

use replicord::{PeerId, Replica, ReplicaConfig, TablePolicy};
use replicord_testing::sync_pair;

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

fn open(policy: TablePolicy, schema: &str, table: &str, index: u8) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(index))).expect("open");
    replica.connection().execute_batch(schema).expect("schema");
    replica
        .register_table_with_policy(table, policy)
        .expect("register");
    replica
}

#[test]
fn quoted_and_unicode_identifiers_are_replicated() {
    let schema = r#"
CREATE TABLE "weird ""table" (
    "select"   INTEGER PRIMARY KEY,
    "col name" TEXT,
    "naïve"    TEXT
);
"#;
    let mut a = open(TablePolicy::report_only(), schema, "weird \"table", 1);
    let mut b = open(TablePolicy::report_only(), schema, "weird \"table", 2);
    a.connection()
        .execute(
            r#"INSERT INTO "weird ""table" ("select", "col name", "naïve") VALUES (1, 'x', 'ü')"#,
            [],
        )
        .expect("insert");
    sync_pair(&mut a, &mut b).expect("sync");
    let row: (String, String) = b
        .connection()
        .query_row(
            r#"SELECT "col name", "naïve" FROM "weird ""table" WHERE "select" = 1"#,
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("row");
    assert_eq!(row, ("x".into(), "ü".into()));
}

#[test]
fn a_primary_key_change_is_captured_as_delete_plus_insert() {
    let schema = "CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT NOT NULL)";
    let mut a = open(TablePolicy::report_only(), schema, "items", 3);
    let mut b = open(TablePolicy::report_only(), schema, "items", 4);
    a.connection()
        .execute("INSERT INTO items (id, body) VALUES (1, 'one')", [])
        .expect("insert");
    sync_pair(&mut a, &mut b).expect("initial");

    a.connection()
        .execute("UPDATE items SET id = 2, body = 'two' WHERE id = 1", [])
        .expect("move key");
    sync_pair(&mut a, &mut b).expect("after move");

    let rows: Vec<(i64, String)> = b
        .connection()
        .prepare("SELECT id, body FROM items ORDER BY id")
        .expect("prepare")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("collect");
    assert_eq!(rows, vec![(2, "two".to_string())]);
}

#[test]
fn updates_that_change_no_replicated_value_emit_no_operation() {
    let schema = "CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT NOT NULL)";
    let a = open(TablePolicy::report_only(), schema, "items", 5);
    a.connection()
        .execute("INSERT INTO items (id, body) VALUES (1, 'same')", [])
        .expect("insert");
    let before = a.local_counter().expect("counter");
    a.connection()
        .execute("UPDATE items SET body = 'same' WHERE id = 1", [])
        .expect("no-op update");
    assert_eq!(a.local_counter().expect("counter"), before);

    a.connection()
        .execute("DELETE FROM items WHERE id = 99", [])
        .expect("delete absent");
    assert_eq!(a.local_counter().expect("counter"), before);
}

#[test]
fn boundary_values_survive_capture_and_apply() {
    let schema = "CREATE TABLE vals (
        id INTEGER PRIMARY KEY,
        i  INTEGER,
        r  REAL,
        t  TEXT,
        b  BLOB
    )";
    let mut a = open(TablePolicy::report_only(), schema, "vals", 6);
    let mut b = open(TablePolicy::report_only(), schema, "vals", 7);
    let rows: Vec<(i64, i64, f64, String, Vec<u8>)> = vec![
        (1, i64::MIN, f64::NEG_INFINITY, String::new(), Vec::new()),
        (2, i64::MAX, f64::INFINITY, "text".into(), vec![0, 255, 1]),
        (3, 0, 0.0, "ünïcode".into(), vec![0; 64]),
    ];
    for (id, i, r, t, b) in &rows {
        a.connection()
            .execute(
                "INSERT INTO vals (id, i, r, t, b) VALUES (?1, ?2, ?3, ?4, ?5)",
                (id, i, r, t, b),
            )
            .expect("insert");
    }
    a.connection()
        .execute("INSERT INTO vals (id) VALUES (4)", [])
        .expect("all null");
    sync_pair(&mut a, &mut b).expect("sync");

    let mut statement = b
        .connection()
        .prepare("SELECT id, i, r, t, b FROM vals ORDER BY id")
        .expect("prepare");
    type Row = (
        i64,
        Option<i64>,
        Option<f64>,
        Option<String>,
        Option<Vec<u8>>,
    );
    let got: Vec<Row> = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("collect");
    assert_eq!(got.len(), 4);
    assert_eq!(got[0].1, Some(i64::MIN));
    assert_eq!(got[1].1, Some(i64::MAX));
    assert_eq!(got[0].2, Some(f64::NEG_INFINITY));
    assert_eq!(got[1].2, Some(f64::INFINITY));
    assert_eq!(got[0].3.as_deref(), Some(""));
    assert_eq!(got[0].4.as_deref(), Some(&[][..]));
    assert_eq!(got[2].3.as_deref(), Some("ünïcode"));
    assert_eq!(got[3], (4, None, None, None, None));
}

#[test]
fn a_table_can_be_unregistered_before_being_dropped() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("unregister.db");
    let id = peer(8);
    let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE tmp (id INTEGER PRIMARY KEY, body TEXT)")
        .expect("schema");
    replica.register_table("tmp").expect("register");
    replica
        .connection()
        .execute("INSERT INTO tmp (id, body) VALUES (1, 'captured')", [])
        .expect("insert");
    let counter = replica.local_counter().expect("counter");

    assert!(replica.unregister_table("tmp").expect("unregister"));
    replica
        .connection()
        .execute("INSERT INTO tmp (id, body) VALUES (2, 'not captured')", [])
        .expect("insert after unregister");
    assert_eq!(replica.local_counter().expect("counter"), counter);
    replica
        .connection()
        .execute("DROP TABLE tmp", [])
        .expect("drop");
    drop(replica);

    // Opening a database whose registered table no longer exists fails only if
    // the registration was left behind.
    let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("reopen");
    replica
        .connection()
        .execute_batch("CREATE TABLE tmp (id INTEGER PRIMARY KEY, body TEXT)")
        .expect("recreate");
    replica.register_table("tmp").expect("re-register");
    replica
        .connection()
        .execute(
            "INSERT INTO tmp (id, body) VALUES (3, 'captured again')",
            [],
        )
        .expect("insert");
    assert_eq!(replica.local_counter().expect("counter"), counter + 1);
    assert!(!replica.unregister_table("missing").expect("missing"));
}

#[test]
fn invalid_utf8_text_is_rejected_and_rolled_back() {
    let schema = "CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT NOT NULL)";
    let a = open(TablePolicy::report_only(), schema, "docs", 9);
    let error = a
        .connection()
        .execute(
            "INSERT INTO docs (id, body) VALUES (1, CAST(x'80' AS TEXT))",
            [],
        )
        .expect_err("invalid UTF-8 must not be captured");
    assert!(error.to_string().contains("UTF-8"), "{error}");
    let count: i64 = a
        .connection()
        .query_row("SELECT count(*) FROM docs", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 0, "the business write must roll back");
}

#[test]
fn missing_capture_triggers_are_reinstalled_on_open() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("triggers.db");
    let id = peer(10);
    {
        let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
        replica
            .connection()
            .execute_batch("CREATE TABLE tmp (id INTEGER PRIMARY KEY, body TEXT)")
            .expect("schema");
        replica.register_table("tmp").expect("register");
        replica
            .connection()
            .execute_batch(
                "DROP TRIGGER _replicord_cap_tmp_ins;
                 DROP TRIGGER _replicord_cap_tmp_del;",
            )
            .expect("drop triggers");
    }
    let replica = Replica::open(&path, ReplicaConfig::new(id)).expect("reopen");
    replica
        .connection()
        .execute("INSERT INTO tmp (id, body) VALUES (1, 'captured')", [])
        .expect("insert");
    assert_eq!(replica.local_counter().expect("counter"), 1);
}

#[test]
fn unregistering_a_table_drops_its_parked_operations() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("unregister-pending.db");
    let id = peer(11);
    let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE tmp (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)")
        .expect("schema");
    replica.register_table("tmp").expect("register");

    let origin = peer(12);
    let mut deps = replicord::VersionVector::new();
    deps.observe(origin, 1);
    let parked = replicord::Op {
        id: replicord::OpId::new(origin, 2),
        deps,
        lamport: 2,
        table: "tmp".into(),
        pk: vec![replicord::SqlValue::Integer(1)],
        change: replicord::Change::Insert {
            row: vec![
                replicord::SqlValue::Integer(1),
                replicord::SqlValue::Blob(vec![1, 2, 3]),
            ],
        },
    };
    replica.apply_ops(&[parked]).expect("park");
    assert_eq!(replica.pending_count().expect("pending"), 1);
    replica.unregister_table("tmp").expect("unregister");
    assert_eq!(replica.pending_count().expect("pending"), 0);
}

#[test]
fn non_binary_primary_key_collations_are_rejected() {
    let schema = r#"
CREATE TABLE bad (id TEXT PRIMARY KEY NOT NULL COLLATE NOCASE, body TEXT);
"#;
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(13))).expect("open");
    replica.connection().execute_batch(schema).expect("schema");
    let error = replica
        .register_table("bad")
        .expect_err("non-binary collation must be rejected");
    assert!(error.to_string().contains("BINARY"), "{error}");

    replica
        .connection()
        .execute_batch(
            "CREATE TABLE good (id TEXT PRIMARY KEY NOT NULL COLLATE BINARY, body TEXT);
             CREATE TABLE auto (id INTEGER PRIMARY KEY, body TEXT);",
        )
        .expect("schema");
    replica.register_table("good").expect("binary collation");
    replica.register_table("auto").expect("rowid alias");
}

#[test]
fn a_saturated_lamport_does_not_block_local_writes() {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(14))).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
        .expect("schema");
    replica.register_table("notes").expect("register");
    replica
        .connection()
        .execute(
            "UPDATE _replicord_state SET lamport = ?1 WHERE id = 0",
            [i64::MAX],
        )
        .expect("saturate");
    replica
        .connection()
        .execute(
            "INSERT INTO notes (id, body) VALUES (1, 'still writable')",
            [],
        )
        .expect("a saturated clock must not block local writes");
    let lamport: i64 = replica
        .connection()
        .query_row(
            "SELECT lamport FROM _replicord_state WHERE id = 0",
            [],
            |row| row.get(0),
        )
        .expect("lamport");
    assert_eq!(lamport, i64::MAX);
}
