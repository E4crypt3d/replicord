use replicord::{
    Change, ConflictPolicy, Op, OpId, PeerId, Replica, ReplicaConfig, Resolution, ResolveContext,
    SqlValue, TablePolicy, VersionVector,
};

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

const SCHEMA: &str = r#"
CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL,
    tag  TEXT
);
"#;

fn replica(id: PeerId, policy: TablePolicy) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", policy)
        .expect("register");
    replica
}

fn insert_note(replica: &Replica, id: i64, body: &str) {
    replica
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (?1, ?2)", (id, body))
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

use rusqlite::OptionalExtension;

fn ops(replica: &Replica) -> Vec<replicord::Op> {
    replica
        .ops_after(&VersionVector::new(), 10_000, usize::MAX)
        .expect("ops")
}

fn sync(a: &mut Replica, b: &mut Replica) {
    replicord_testing::sync_pair(a, b).expect("sync");
}

#[test]
fn lww_same_column_converges_regardless_of_direction() {
    let policy = TablePolicy::lww();
    let mut a = replica(peer(1), policy.clone());
    let mut b = replica(peer(2), policy);
    insert_note(&a, 1, "base");
    sync(&mut a, &mut b);

    a.connection()
        .execute("UPDATE notes SET body = 'from a' WHERE id = 1", [])
        .expect("a update");
    b.connection()
        .execute("UPDATE notes SET body = 'from b' WHERE id = 1", [])
        .expect("b update");

    // Deliver in both directions, in both orders, including duplicates.
    let a_ops = ops(&a);
    let b_ops = ops(&b);
    a.apply_ops(&b_ops).expect("a applies b");
    b.apply_ops(&a_ops).expect("b applies a");
    a.apply_ops(&b_ops).expect("a applies b again");

    let winner = body(&a, 1);
    assert_eq!(winner, Some("from b".to_owned()), "origin 2 wins the tie");
    assert_eq!(body(&b, 1), winner);
    assert!(a.conflicts().expect("conflicts").is_empty());
    assert!(b.conflicts().expect("conflicts").is_empty());
}

#[test]
fn lww_keeps_concurrent_updates_to_different_columns() {
    let policy = TablePolicy::lww();
    let mut a = replica(peer(1), policy.clone());
    let mut b = replica(peer(2), policy);
    insert_note(&a, 1, "base");
    sync(&mut a, &mut b);

    a.connection()
        .execute("UPDATE notes SET body = 'body a' WHERE id = 1", [])
        .expect("a update");
    b.connection()
        .execute("UPDATE notes SET tag = 'tag b' WHERE id = 1", [])
        .expect("b update");
    sync(&mut a, &mut b);
    sync(&mut a, &mut b);

    let row: (String, Option<String>) = a
        .connection()
        .query_row("SELECT body, tag FROM notes WHERE id = 1", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .expect("row");
    assert_eq!(row, ("body a".to_owned(), Some("tag b".to_owned())));
    assert_eq!(body(&b, 1), Some("body a".to_owned()));
}

#[test]
fn lww_concurrent_inserts_converge_on_one_row() {
    let policy = TablePolicy::lww();
    let a = replica(peer(1), policy.clone());
    let b = replica(peer(2), policy);
    insert_note(&a, 1, "from a");
    insert_note(&b, 1, "from b");

    let a_ops = ops(&a);
    let b_ops = ops(&b);
    a.apply_ops(&b_ops).expect("a applies b");
    b.apply_ops(&a_ops).expect("b applies a");

    assert_eq!(body(&a, 1), Some("from b".to_owned()));
    assert_eq!(body(&b, 1), Some("from b".to_owned()));
    assert_eq!(a.op_count().unwrap(), b.op_count().unwrap());
}

#[test]
fn lww_delete_wins_over_a_concurrent_update() {
    let policy = TablePolicy::lww();
    let mut a = replica(peer(1), policy.clone());
    let mut b = replica(peer(2), policy);
    insert_note(&a, 1, "base");
    sync(&mut a, &mut b);

    a.connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("a delete");
    b.connection()
        .execute("UPDATE notes SET body = 'b edit' WHERE id = 1", [])
        .expect("b update");
    sync(&mut a, &mut b);
    sync(&mut a, &mut b);

    assert_eq!(body(&a, 1), None);
    assert_eq!(body(&b, 1), None);
    // The update could not be applied to a deleted row and is reported.
    assert!(a
        .conflicts()
        .expect("conflicts")
        .iter()
        .any(|conflict| conflict.reason.contains("deleted row")));
}

#[test]
fn lww_reinsert_after_delete_resurrects_the_row() {
    let policy = TablePolicy::lww();
    let mut a = replica(peer(1), policy.clone());
    let mut b = replica(peer(2), policy);
    insert_note(&a, 1, "base");
    sync(&mut a, &mut b);

    a.connection()
        .execute("DELETE FROM notes WHERE id = 1", [])
        .expect("delete");
    insert_note(&a, 1, "reborn");
    sync(&mut a, &mut b);
    sync(&mut a, &mut b);

    assert_eq!(body(&a, 1), Some("reborn".to_owned()));
    assert_eq!(body(&b, 1), Some("reborn".to_owned()));
}

#[test]
fn a_custom_resolver_runs_on_every_replica() {
    let policy =
        TablePolicy::lww().with_column("body", ConflictPolicy::Custom("prefer_longer".into()));
    let resolver = |context: &ResolveContext<'_>| match (context.local, context.remote) {
        (SqlValue::Text(local), SqlValue::Text(remote)) if remote.len() >= local.len() => {
            Resolution::TakeRemote
        }
        _ => Resolution::KeepLocal,
    };

    let mut a = Replica::open_in_memory(ReplicaConfig::new(peer(1))).expect("open");
    a.connection().execute_batch(SCHEMA).expect("schema");
    a.register_resolver("prefer_longer", std::sync::Arc::new(resolver));
    a.register_table_with_policy("notes", policy.clone())
        .expect("register");

    let mut b = Replica::open_in_memory(ReplicaConfig::new(peer(2))).expect("open");
    b.connection().execute_batch(SCHEMA).expect("schema");
    b.register_resolver("prefer_longer", std::sync::Arc::new(resolver));
    b.register_table_with_policy("notes", policy)
        .expect("register");

    insert_note(&a, 1, "base");
    sync(&mut a, &mut b);
    a.connection()
        .execute(
            "UPDATE notes SET body = 'a much longer value' WHERE id = 1",
            [],
        )
        .expect("a");
    b.connection()
        .execute("UPDATE notes SET body = 'b' WHERE id = 1", [])
        .expect("b");
    sync(&mut a, &mut b);
    sync(&mut a, &mut b);

    assert_eq!(body(&a, 1), Some("a much longer value".to_owned()));
    assert_eq!(body(&b, 1), Some("a much longer value".to_owned()));
}

#[test]
fn differing_policies_refuse_to_synchronize() {
    let mut a = replica(peer(1), TablePolicy::lww());
    let mut b = replica(peer(2), TablePolicy::report_only());
    insert_note(&a, 1, "x");
    let error = replicord_testing::sync_pair(&mut a, &mut b).expect_err("must reject");
    let mismatch = match error {
        replicord::Error::SchemaMismatch { .. } => true,
        replicord::Error::RemoteAbort { code, .. } => code == replicord::AbortCode::SchemaMismatch,
        _ => false,
    };
    assert!(mismatch, "{error}");
}

#[test]
fn a_policy_naming_an_unregistered_resolver_is_rejected() {
    let mut a = Replica::open_in_memory(ReplicaConfig::new(peer(1))).expect("open");
    a.connection().execute_batch(SCHEMA).expect("schema");
    let error = a
        .register_table_with_policy(
            "notes",
            TablePolicy::lww().with_column("body", ConflictPolicy::Custom("nope".into())),
        )
        .expect_err("unknown resolver");
    assert!(error.to_string().contains("no resolver"), "{error}");
}

#[test]
fn metadata_version_one_is_migrated_forward() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("v1.db");
    let id = peer(7);
    {
        let conn = rusqlite::Connection::open(&path).expect("open");
        conn.execute_batch(
            r#"
            CREATE TABLE _replicord_state (
                id INTEGER PRIMARY KEY CHECK (id = 0),
                peer_id BLOB NOT NULL CHECK (length(peer_id) = 32),
                schema_version INTEGER NOT NULL,
                protocol_version INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE _replicord_clock (
                origin_id BLOB PRIMARY KEY CHECK (length(origin_id) = 32),
                applied INTEGER NOT NULL CHECK (applied >= 0)
            ) STRICT;
            CREATE TABLE _replicord_ops (
                local_seq INTEGER PRIMARY KEY AUTOINCREMENT,
                origin_id BLOB NOT NULL CHECK (length(origin_id) = 32),
                counter INTEGER NOT NULL CHECK (counter > 0),
                lamport INTEGER NOT NULL CHECK (lamport > 0),
                table_name TEXT NOT NULL,
                pk BLOB NOT NULL,
                kind INTEGER NOT NULL CHECK (kind IN (1, 2, 3)),
                column_name TEXT,
                before_val BLOB,
                after_val BLOB,
                status INTEGER NOT NULL CHECK (status IN (0, 1, 2)),
                UNIQUE (origin_id, counter)
            ) STRICT;
            CREATE TABLE _replicord_op_deps (
                origin_id BLOB NOT NULL,
                counter INTEGER NOT NULL,
                dep_origin BLOB NOT NULL,
                dep_counter INTEGER NOT NULL,
                PRIMARY KEY (origin_id, counter, dep_origin)
            ) STRICT;
            CREATE TABLE _replicord_pending (
                origin_id BLOB NOT NULL,
                counter INTEGER NOT NULL,
                op BLOB NOT NULL,
                PRIMARY KEY (origin_id, counter)
            ) STRICT;
            CREATE TABLE _replicord_conflicts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                op_origin BLOB NOT NULL,
                op_counter INTEGER NOT NULL,
                table_name TEXT NOT NULL,
                pk BLOB NOT NULL,
                column_name TEXT,
                reason TEXT NOT NULL
            ) STRICT;
            CREATE TABLE _replicord_tables (
                table_name TEXT PRIMARY KEY,
                columns BLOB NOT NULL,
                pk_columns BLOB NOT NULL,
                fingerprint BLOB NOT NULL
            ) STRICT;
            CREATE TABLE _replicord_peers (
                peer_id BLOB PRIMARY KEY CHECK (length(peer_id) = 32),
                applied BLOB NOT NULL,
                updated_at INTEGER NOT NULL
            ) STRICT;
            "#,
        )
        .expect("v1 schema");
        conn.execute(
            "INSERT INTO _replicord_state(id, peer_id, schema_version, protocol_version)
             VALUES (0, ?1, 1, 1)",
            [id.as_bytes().as_slice()],
        )
        .expect("state");
        conn.execute(
            "INSERT INTO _replicord_clock(origin_id, applied) VALUES (?1, 0)",
            [id.as_bytes().as_slice()],
        )
        .expect("clock");
    }

    let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("migrated open");
    let version: i64 = replica
        .connection()
        .query_row(
            "SELECT schema_version FROM _replicord_state WHERE id = 0",
            [],
            |row| row.get(0),
        )
        .expect("version");
    assert_eq!(version, 5);

    replica.connection().execute_batch(SCHEMA).expect("schema");
    let meta = replica.register_table("notes").expect("register");
    assert_eq!(meta.policy, TablePolicy::report_only());
    insert_note(&replica, 1, "after migration");
    assert_eq!(body(&replica, 1), Some("after migration".to_owned()));
}

#[test]
fn a_local_write_after_an_observed_remote_write_has_a_greater_lamport() {
    let a = replica(peer(1), TablePolicy::report_only());
    let b_id = peer(2);
    let remote = Op {
        id: OpId::new(b_id, 1),
        deps: VersionVector::new(),
        lamport: 1_000_000,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(99)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(99),
                SqlValue::Text("from a distant peer".into()),
                SqlValue::Null,
            ],
        },
    };
    a.apply_ops(&[remote]).expect("remote applies");
    insert_note(&a, 1, "written after observing it");

    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let local = ops
        .iter()
        .find(|op| op.id.origin == a.peer_id())
        .expect("local op");
    assert!(
        local.lamport > 1_000_000,
        "local lamport {} did not exceed the observed remote lamport",
        local.lamport
    );
}

#[test]
fn lamport_survives_reopen_and_resets_with_metadata() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("lamport.db");
    let id = peer(11);
    let remote = Op {
        id: OpId::new(peer(12), 1),
        deps: VersionVector::new(),
        lamport: 500_000,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(7)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(7),
                SqlValue::Text("remote".into()),
                SqlValue::Null,
            ],
        },
    };
    {
        let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open first time");
        replica.connection().execute_batch(SCHEMA).expect("schema");
        replica
            .register_table_with_policy("notes", TablePolicy::report_only())
            .expect("register");
        replica.apply_ops(&[remote]).expect("remote applies");
        insert_note(&replica, 1, "before restart");
    }

    {
        let replica = Replica::open(&path, ReplicaConfig::new(id)).expect("reopen");
        insert_note(&replica, 2, "after restart");
        let ops = replica
            .ops_after(&VersionVector::new(), 10, usize::MAX)
            .expect("ops");
        let local = ops
            .iter()
            .find(|op| op.id.origin == id && op.lamport > 500_000)
            .expect("restart preserved the Lamport ceiling");
        assert!(local.lamport > 500_000);
    }

    replicord::reset_replication_metadata(&path).expect("reset");
    let replica = Replica::open(&path, ReplicaConfig::new(id)).expect("after reset");
    insert_note(&replica, 3, "after reset");
    let ops = replica
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].lamport, 1);
}

#[test]
fn a_duplicate_with_a_huge_lamport_cannot_move_the_local_clock() {
    let a = replica(peer(13), TablePolicy::report_only());
    insert_note(&a, 1, "local");
    let mut ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    ops[0].lamport = 9_000_000_000_000_000_000;
    let report = a.apply_ops(&ops).expect("duplicate accepted");
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.applied, 0);

    insert_note(&a, 2, "still writable");
    let ops = a
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    let local = ops
        .iter()
        .find(|op| op.id.counter == 2)
        .expect("second local op");
    assert!(
        local.lamport < 1_000_000,
        "duplicate moved the Lamport clock to {}",
        local.lamport
    );
}

struct PanickingResolver;

impl replicord::Resolver for PanickingResolver {
    fn resolve(&self, _context: &ResolveContext<'_>) -> Resolution {
        panic!("resolver exploded");
    }
}

#[test]
fn a_panicking_resolver_aborts_cleanly_without_changing_data() {
    let id = peer(20);
    let mut replica = replica(id, TablePolicy::report_only());
    replica.unregister_table("notes").expect("unregister");
    replica.register_resolver("panics", std::sync::Arc::new(PanickingResolver));
    replica
        .register_table_with_policy(
            "notes",
            TablePolicy::lww().with_column("body", ConflictPolicy::Custom("panics".into())),
        )
        .expect("register custom");
    insert_note(&replica, 1, "original");

    let origin = peer(21);
    let op = Op {
        id: OpId::new(origin, 1),
        deps: VersionVector::new(),
        lamport: 1,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Update {
            column: "body".into(),
            before: SqlValue::Text("original".into()),
            after: SqlValue::Text("remote".into()),
        },
    };
    let error = replica.apply_ops(&[op]).expect_err("resolver panic");
    assert!(error.to_string().contains("panicked"), "{error}");
    assert_eq!(body(&replica, 1), Some("original".to_owned()));
    let summary = replica.summary().expect("summary");
    assert_eq!(summary.get(&origin), 0);
}

#[test]
fn apply_converges_after_unregister_alter_table_and_reregister() {
    let mut a = replica(peer(31), TablePolicy::lww());
    let mut b = replica(peer(32), TablePolicy::lww());
    let extra = |replica: &Replica, id: i64| -> Option<String> {
        replica
            .connection()
            .query_row("SELECT extra FROM notes WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .expect("query")
    };

    insert_note(&a, 1, "base");
    sync(&mut a, &mut b);
    a.connection()
        .execute("UPDATE notes SET body = 'v2', tag = 't2' WHERE id = 1", [])
        .expect("update before schema change");
    sync(&mut a, &mut b);
    assert_eq!(body(&b, 1), Some("v2".to_owned()));

    for peer_replica in [&mut a, &mut b] {
        peer_replica.unregister_table("notes").expect("unregister");
        peer_replica
            .connection()
            .execute("ALTER TABLE notes ADD COLUMN extra TEXT", [])
            .expect("alter");
        peer_replica
            .register_table_with_policy("notes", TablePolicy::lww())
            .expect("re-register");
    }

    a.connection()
        .execute(
            "INSERT INTO notes(id, body, tag, extra) VALUES (2, 'new', 'tag2', 'extra2')",
            [],
        )
        .expect("insert after schema change");
    a.connection()
        .execute(
            "UPDATE notes SET body = 'v3', extra = 'e3' WHERE id = 1",
            [],
        )
        .expect("update after schema change");
    sync(&mut a, &mut b);
    sync(&mut a, &mut b);

    assert_eq!(body(&b, 1), Some("v3".to_owned()));
    assert_eq!(extra(&b, 1), Some("e3".to_owned()));
    assert_eq!(body(&b, 2), Some("new".to_owned()));
    assert_eq!(extra(&b, 2), Some("extra2".to_owned()));

    a.connection()
        .execute("DELETE FROM notes WHERE id = 2", [])
        .expect("delete after schema change");
    sync(&mut a, &mut b);
    assert_eq!(body(&a, 2), None);
    assert_eq!(body(&b, 2), None);

    b.connection()
        .execute("UPDATE notes SET extra = 'from b' WHERE id = 1", [])
        .expect("b update after schema change");
    sync(&mut a, &mut b);
    assert_eq!(extra(&a, 1), Some("from b".to_owned()));
    assert_eq!(body(&a, 1), body(&b, 1));
    assert!(a.conflicts().expect("conflicts").is_empty());
    assert!(b.conflicts().expect("conflicts").is_empty());
}

#[test]
fn wide_schema_apply_succeeds_across_tables_and_columns() {
    const TABLES: usize = 4;
    const COLUMNS: usize = 10;
    let column_names = (0..COLUMNS)
        .map(|column| format!("c{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    let schema = (0..TABLES)
        .map(|table| {
            let columns = (0..COLUMNS)
                .map(|column| format!("c{column} TEXT"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("CREATE TABLE wide{table} (id INTEGER PRIMARY KEY, {columns});")
        })
        .collect::<String>();
    let open = |byte: u8| {
        let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(byte))).expect("open");
        replica.connection().execute_batch(&schema).expect("schema");
        for table in 0..TABLES {
            replica
                .register_table_with_policy(&format!("wide{table}"), TablePolicy::lww())
                .expect("register");
        }
        replica
    };
    let mut a = open(41);
    let mut b = open(42);
    let cell = |replica: &Replica, table: usize, column: usize| -> Option<String> {
        let sql = format!("SELECT c{column} FROM wide{table} WHERE id = 1");
        replica
            .connection()
            .query_row(&sql, [], |row| row.get(0))
            .optional()
            .expect("query")
    };

    for table in 0..TABLES {
        let values = (0..COLUMNS)
            .map(|column| format!("'t{table}c{column}-v1'"))
            .collect::<Vec<_>>()
            .join(", ");
        a.connection()
            .execute(
                &format!("INSERT INTO wide{table}(id, {column_names}) VALUES (1, {values})"),
                [],
            )
            .expect("insert");
    }
    sync(&mut a, &mut b);

    for table in 0..TABLES {
        for column in 0..COLUMNS {
            a.connection()
                .execute(
                    &format!(
                        "UPDATE wide{table} SET c{column} = 't{table}c{column}-v2' WHERE id = 1"
                    ),
                    [],
                )
                .expect("update");
        }
    }
    sync(&mut a, &mut b);
    sync(&mut a, &mut b);

    for table in 0..TABLES {
        for column in 0..COLUMNS {
            let expected = Some(format!("t{table}c{column}-v2"));
            assert_eq!(cell(&a, table, column), expected);
            assert_eq!(cell(&b, table, column), expected);
        }
    }

    for table in [1usize, 3] {
        a.connection()
            .execute(&format!("DELETE FROM wide{table} WHERE id = 1"), [])
            .expect("delete");
    }
    sync(&mut a, &mut b);

    for table in 0..TABLES {
        let expected = if table % 2 == 0 {
            Some(format!("t{table}c0-v2"))
        } else {
            None
        };
        assert_eq!(cell(&a, table, 0), expected);
        assert_eq!(cell(&b, table, 0), expected);
    }
    assert!(a.conflicts().expect("conflicts").is_empty());
    assert!(b.conflicts().expect("conflicts").is_empty());
    assert_eq!(a.pending_count().expect("pending"), 0);
    assert_eq!(b.pending_count().expect("pending"), 0);
}

#[test]
fn report_only_updates_and_deletes_converge_across_multiple_batches() {
    let a = replica(peer(51), TablePolicy::report_only());
    let b = replica(peer(52), TablePolicy::report_only());
    let apply_new = |source: &Replica, dest: &Replica| {
        let peer = dest.summary().expect("summary");
        let batch = source.ops_after(&peer, 10_000, usize::MAX).expect("batch");
        let report = dest.apply_ops(&batch).expect("apply");
        assert_eq!(report.conflicts, 0);
        assert_eq!(report.superseded, 0);
        assert_eq!(report.buffered, 0);
        assert_eq!(report.drained, 0);
        assert_eq!(report.duplicates, 0);
        report
    };
    let tag = |replica: &Replica, id: i64| -> Option<String> {
        replica
            .connection()
            .query_row("SELECT tag FROM notes WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .expect("query")
    };

    insert_note(&a, 1, "one");
    insert_note(&a, 2, "two");
    insert_note(&a, 3, "three");
    assert_eq!(apply_new(&a, &b).applied, 3);

    a.connection()
        .execute("UPDATE notes SET body = 'one-v2' WHERE id = 1", [])
        .expect("update");
    assert_eq!(apply_new(&a, &b).applied, 1);
    assert_eq!(body(&b, 1), Some("one-v2".to_owned()));

    a.connection()
        .execute(
            "UPDATE notes SET body = 'one-v3', tag = 'tag1' WHERE id = 1",
            [],
        )
        .expect("update");
    a.connection()
        .execute("UPDATE notes SET body = 'two-v2' WHERE id = 2", [])
        .expect("update");
    assert_eq!(apply_new(&a, &b).applied, 3);

    a.connection()
        .execute("DELETE FROM notes WHERE id = 3", [])
        .expect("delete");
    assert_eq!(apply_new(&a, &b).applied, 1);

    a.connection()
        .execute("UPDATE notes SET body = 'two-v3' WHERE id = 2", [])
        .expect("update");
    assert_eq!(apply_new(&a, &b).applied, 1);

    assert_eq!(body(&b, 1), Some("one-v3".to_owned()));
    assert_eq!(tag(&b, 1), Some("tag1".to_owned()));
    assert_eq!(body(&b, 2), Some("two-v3".to_owned()));
    assert_eq!(body(&b, 3), None);

    b.connection()
        .execute("UPDATE notes SET body = 'from b' WHERE id = 1", [])
        .expect("b update");
    assert_eq!(apply_new(&b, &a).applied, 1);
    assert_eq!(body(&a, 1), Some("from b".to_owned()));

    a.connection()
        .execute("DELETE FROM notes WHERE id = 2", [])
        .expect("delete");
    assert_eq!(apply_new(&a, &b).applied, 1);

    assert_eq!(body(&a, 1), body(&b, 1));
    assert_eq!(body(&a, 2), None);
    assert_eq!(body(&b, 2), None);
    assert_eq!(body(&a, 3), None);
    assert_eq!(body(&b, 3), None);
    assert!(a.conflicts().expect("conflicts").is_empty());
    assert!(b.conflicts().expect("conflicts").is_empty());
}

#[test]
fn many_origin_deps_survive_apply_and_export() {
    const SEED_ORIGINS: usize = 6;
    let hub = replica(peer(1), TablePolicy::report_only());
    let target = replica(peer(2), TablePolicy::report_only());

    let mut seed_ops = Vec::new();
    let mut seed_frontier = VersionVector::new();
    for index in 0..SEED_ORIGINS {
        let origin = peer((20 + index) as u8);
        let id = -(index as i64) - 1;
        seed_frontier.set(origin, 1);
        seed_ops.push(Op {
            id: OpId::new(origin, 1),
            deps: VersionVector::new(),
            lamport: 1,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(id)],
            change: Change::Insert {
                row: vec![
                    SqlValue::Integer(id),
                    SqlValue::Text(format!("seed{index}")),
                    SqlValue::Null,
                ],
            },
        });
    }
    hub.apply_ops(&seed_ops).expect("hub applies seeds");

    for id in 1..=8 {
        insert_note(&hub, id, &format!("hub row {id}"));
    }
    let hub_ops = hub
        .ops_after(&seed_frontier, 10_000, usize::MAX)
        .expect("hub ops");
    assert_eq!(hub_ops.len(), 8);
    assert!(
        hub_ops.iter().all(|op| op.deps.len() >= SEED_ORIGINS),
        "hub ops must carry dependencies on every seed origin"
    );

    let mut all_ops = seed_ops;
    all_ops.extend(hub_ops.iter().cloned());
    target.apply_ops(&all_ops).expect("target applies");

    let exported = target
        .ops_after(&VersionVector::new(), 10_000, usize::MAX)
        .expect("target ops");
    assert_eq!(exported.len(), all_ops.len());
    for original in &all_ops {
        let round_tripped = exported
            .iter()
            .find(|op| op.id == original.id)
            .expect("op present after round trip");
        assert_eq!(
            round_tripped.deps, original.deps,
            "deps for {:?}",
            original.id
        );
    }

    assert_eq!(
        target.summary().expect("summary"),
        hub.summary().expect("summary")
    );
    for index in 0..SEED_ORIGINS {
        let id = -(index as i64) - 1;
        assert_eq!(body(&target, id), Some(format!("seed{index}")));
    }
    for id in 1..=8 {
        assert_eq!(body(&target, id), body(&hub, id));
    }
    assert!(target.conflicts().expect("conflicts").is_empty());
}
