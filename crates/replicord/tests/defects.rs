use std::sync::Arc;

use replicord::{
    Change, ConflictPolicy, Op, OpId, PeerId, Replica, ReplicaConfig, Resolution, ResolveContext,
    SqlValue, TablePolicy, VersionVector,
};
use rusqlite::OptionalExtension;

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

const SCHEMA: &str = "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL);";

fn bare_replica(id: PeerId) -> Replica {
    let replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
}

fn replica(id: PeerId, policy: TablePolicy) -> Replica {
    let mut replica = bare_replica(id);
    replica
        .register_table_with_policy("notes", policy)
        .expect("register");
    replica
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

fn row_op(origin: PeerId, counter: u64, lamport: u64, row: Vec<SqlValue>) -> Op {
    Op {
        id: OpId::new(origin, counter),
        deps: VersionVector::new(),
        lamport,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert { row },
    }
}

fn chained_update_op(origin: PeerId, counter: u64, lamport: u64, after: &str) -> Op {
    let mut op = update_op(origin, counter, lamport, after);
    if counter > 1 {
        op.deps.observe(origin, counter - 1);
    }
    op
}

fn update_op(origin: PeerId, counter: u64, lamport: u64, after: &str) -> Op {
    Op {
        id: OpId::new(origin, counter),
        deps: VersionVector::new(),
        lamport,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Update {
            column: "body".into(),
            before: SqlValue::Text("base".into()),
            after: SqlValue::Text(after.into()),
        },
    }
}

#[test]
fn a_winning_insert_does_not_discard_a_newer_column_update() {
    let base = row_op(
        peer(2),
        1,
        10,
        vec![SqlValue::Integer(1), SqlValue::Text("base".into())],
    );
    let newer_update = update_op(peer(3), 1, 30, "newer");
    let older_insert = row_op(
        peer(4),
        1,
        20,
        vec![SqlValue::Integer(1), SqlValue::Text("older insert".into())],
    );

    let update_then_insert = replica(peer(1), TablePolicy::lww());
    update_then_insert
        .apply_ops(&[base.clone(), newer_update.clone(), older_insert.clone()])
        .expect("apply");

    let insert_then_update = replica(peer(5), TablePolicy::lww());
    insert_then_update
        .apply_ops(&[base, older_insert, newer_update])
        .expect("apply");

    assert_eq!(
        body(&update_then_insert, 1).as_deref(),
        Some("newer"),
        "an insert with an older stamp must not replace a newer column update"
    );
    assert_eq!(
        body(&update_then_insert, 1),
        body(&insert_then_update, 1),
        "delivery order changed the merged value"
    );
}

#[test]
fn lww_does_not_overwrite_a_row_without_captured_provenance() {
    let mut fresh = bare_replica(peer(9));
    fresh
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'local only')", [])
        .expect("untracked insert");
    fresh
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");

    let report = fresh
        .apply_ops(&[update_op(peer(2), 1, 50, "remote")])
        .expect("apply");
    assert_eq!(
        body(&fresh, 1).as_deref(),
        Some("local only"),
        "an update must not overwrite a row outside the replication log"
    );
    assert_eq!(report.conflicts, 1);
}

#[test]
fn lww_does_not_delete_a_row_without_captured_provenance() {
    let mut fresh = bare_replica(peer(9));
    fresh
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'local only')", [])
        .expect("untracked insert");
    fresh
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");

    let report = fresh
        .apply_ops(&[Op {
            id: OpId::new(peer(2), 1),
            deps: VersionVector::new(),
            lamport: 50,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(1)],
            change: Change::Delete {
                row: vec![SqlValue::Integer(1), SqlValue::Text("local only".into())],
            },
        }])
        .expect("apply");
    assert_eq!(
        body(&fresh, 1).as_deref(),
        Some("local only"),
        "a delete must not remove a row outside the replication log"
    );
    assert_eq!(report.conflicts, 1);
}

#[test]
fn a_rejected_update_does_not_become_provenance() {
    let mut fresh = bare_replica(peer(9));
    fresh
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'local only')", [])
        .expect("untracked insert");
    fresh
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");

    for (counter, lamport, value) in [(1, 50, "first"), (2, 60, "second")] {
        let report = fresh
            .apply_ops(&[chained_update_op(peer(2), counter, lamport, value)])
            .expect("apply");
        assert_eq!(report.conflicts, 1, "every update must conflict");
        assert_eq!(
            body(&fresh, 1).as_deref(),
            Some("local only"),
            "a conflict must not make the row look replicated"
        );
    }
}

#[test]
fn a_rejected_delete_does_not_become_provenance() {
    let mut fresh = bare_replica(peer(9));
    fresh
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'local only')", [])
        .expect("untracked insert");
    fresh
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");

    let report = fresh
        .apply_ops(&[Op {
            id: OpId::new(peer(2), 1),
            deps: VersionVector::new(),
            lamport: 50,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(1)],
            change: Change::Delete {
                row: vec![SqlValue::Integer(1), SqlValue::Text("local only".into())],
            },
        }])
        .expect("apply");
    assert_eq!(report.conflicts, 1);

    let report = fresh
        .apply_ops(&[chained_update_op(peer(2), 2, 60, "remote")])
        .expect("apply");
    assert_eq!(report.conflicts, 1);
    assert_eq!(body(&fresh, 1).as_deref(), Some("local only"));
}

#[test]
fn report_only_delete_does_not_remove_a_row_without_provenance() {
    let mut fresh = bare_replica(peer(9));
    fresh
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'local only')", [])
        .expect("untracked insert");
    fresh
        .register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");

    let report = fresh
        .apply_ops(&[Op {
            id: OpId::new(peer(2), 1),
            deps: VersionVector::new(),
            lamport: 50,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(1)],
            change: Change::Delete {
                row: vec![SqlValue::Integer(1), SqlValue::Text("local only".into())],
            },
        }])
        .expect("apply");
    assert_eq!(report.conflicts, 1);
    assert_eq!(body(&fresh, 1).as_deref(), Some("local only"));
}

#[test]
fn report_only_update_does_not_overwrite_a_row_without_provenance() {
    let mut fresh = bare_replica(peer(9));
    fresh
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'local only')", [])
        .expect("untracked insert");
    fresh
        .register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");

    let report = fresh
        .apply_ops(&[Op {
            id: OpId::new(peer(2), 1),
            deps: VersionVector::new(),
            lamport: 50,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(1)],
            change: Change::Update {
                column: "body".into(),
                before: SqlValue::Text("local only".into()),
                after: SqlValue::Text("remote".into()),
            },
        }])
        .expect("apply");
    assert_eq!(report.conflicts, 1);
    assert_eq!(body(&fresh, 1).as_deref(), Some("local only"));
}

#[test]
fn a_custom_resolver_does_not_run_on_a_row_without_provenance() {
    let mut fresh = bare_replica(peer(9));
    fresh
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'local only')", [])
        .expect("untracked insert");
    fresh.register_resolver(
        "take_remote",
        Arc::new(|_: &ResolveContext<'_>| Resolution::TakeRemote),
    );
    fresh
        .register_table_with_policy(
            "notes",
            TablePolicy {
                default: ConflictPolicy::Custom("take_remote".into()),
                columns: Default::default(),
            },
        )
        .expect("register");

    let report = fresh
        .apply_ops(&[update_op(peer(2), 1, 50, "remote")])
        .expect("apply");
    assert_eq!(
        body(&fresh, 1).as_deref(),
        Some("local only"),
        "a resolver must not merge a row with no logged provenance"
    );
    assert_eq!(report.conflicts, 1);
}

#[test]
fn rekey_refuses_an_identity_this_replica_already_knows_as_a_peer() {
    let mut a = replica(peer(1), TablePolicy::report_only());
    let mut b = replica(peer(2), TablePolicy::report_only());
    replicord_testing::sync_pair(&mut a, &mut b).expect("sync");
    assert!(a.peer_progress(b.peer_id()).expect("progress").is_some());

    let error = a
        .rekey(b.peer_id())
        .expect_err("a known peer identity must not be reused");
    assert!(error.to_string().contains("peer"), "{error}");
    assert_eq!(a.peer_id(), peer(1));
}

#[test]
fn opening_with_the_wrong_identity_does_not_migrate_the_database() {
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
            CREATE TABLE _replicord_tables (
                table_name TEXT PRIMARY KEY,
                columns BLOB NOT NULL,
                pk_columns BLOB NOT NULL,
                fingerprint BLOB NOT NULL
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

    let error = Replica::open(&path, ReplicaConfig::new(peer(8)))
        .expect_err("the configured identity differs from the stored one");
    assert!(error.to_string().contains("configured"), "{error}");

    let conn = rusqlite::Connection::open(&path).expect("reopen");
    let version: i64 = conn
        .query_row(
            "SELECT schema_version FROM _replicord_state WHERE id = 0",
            [],
            |row| row.get(0),
        )
        .expect("version");
    assert_eq!(
        version, 1,
        "a rejected open must not migrate the database it refuses"
    );
}

#[test]
fn export_fills_the_batch_when_one_origin_is_short() {
    let replica = replica(peer(1), TablePolicy::report_only());
    for id in 2..=701i64 {
        replica
            .connection()
            .execute("INSERT INTO notes(id, body) VALUES (?1, 'body')", [id])
            .expect("insert");
    }
    replica
        .apply_ops(&[Op {
            id: OpId::new(peer(2), 1),
            deps: VersionVector::new(),
            lamport: 1_000,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(10_000)],
            change: Change::Insert {
                row: vec![SqlValue::Integer(10_000), SqlValue::Text("remote".into())],
            },
        }])
        .expect("apply");

    let ops = replica
        .ops_after(&VersionVector::new(), 512, usize::MAX)
        .expect("export");
    assert_eq!(
        ops.len(),
        512,
        "a short origin must not leave batch capacity unused"
    );
}
