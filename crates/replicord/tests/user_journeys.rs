//! End-to-end journeys that follow the public documentation rather than
//! internal helpers. Each test uses only the facade API.

use replicord::{
    Change, ConflictPolicy, Op, OpId, PeerId, Replica, ReplicaConfig, Resolution, ResolveContext,
    Resolver, SqlValue, TablePolicy, VersionVector,
};
use replicord_testing::sync_pair;
use std::sync::Arc;

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);";

fn open(byte: u8, policy: TablePolicy) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(byte))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", policy)
        .expect("register");
    replica
}

fn insert(replica: &Replica, id: i64, body: &str) {
    replica
        .connection()
        .execute("INSERT INTO notes (id, body) VALUES (?1, ?2)", (id, body))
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

#[test]
fn quick_start_journey() {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(1))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register");
    insert(&replica, 1, "hello");
    assert_eq!(replica.local_counter().expect("counter"), 1);
    assert_eq!(body(&replica, 1).as_deref(), Some("hello"));
    assert_eq!(replica.summary().expect("summary").get(&peer(1)), 1);
    assert_eq!(replica.registered_tables().count(), 1);
}

#[test]
fn offline_edit_conflict_review_journey() {
    let mut a = open(2, TablePolicy::report_only());
    let mut b = open(3, TablePolicy::report_only());
    insert(&a, 1, "base");
    sync_pair(&mut a, &mut b).expect("initial sync");

    a.connection()
        .execute("UPDATE notes SET body = 'from a' WHERE id = 1", [])
        .expect("a edit");
    b.connection()
        .execute("UPDATE notes SET body = 'from b' WHERE id = 1", [])
        .expect("b edit");
    sync_pair(&mut a, &mut b).expect("sync");

    assert_eq!(body(&a, 1).as_deref(), Some("from a"));
    assert_eq!(body(&b, 1).as_deref(), Some("from b"));
    let conflicts = a.conflicts().expect("conflicts");
    assert!(!conflicts.is_empty());
    let first = conflicts[0].id;
    assert!(a.dismiss_conflict(first).expect("dismiss"));
    assert!(a.conflicts().expect("conflicts").is_empty());
    assert!(b.clear_conflicts().expect("clear") >= 1);
    assert!(b.conflicts().expect("conflicts").is_empty());
}

struct Longer;

impl Resolver for Longer {
    fn resolve(&self, context: &ResolveContext<'_>) -> Resolution {
        let local = match context.local {
            SqlValue::Text(value) => value.len(),
            _ => 0,
        };
        let remote = match context.remote {
            SqlValue::Text(value) => value.len(),
            _ => 0,
        };
        if remote >= local {
            Resolution::TakeRemote
        } else {
            Resolution::KeepLocal
        }
    }
}

#[test]
fn custom_resolver_journey() {
    let policy = TablePolicy::lww().with_column("body", ConflictPolicy::Custom("longer".into()));
    let mut a = Replica::open_in_memory(ReplicaConfig::new(peer(4))).expect("open");
    a.connection().execute_batch(SCHEMA).expect("schema");
    a.register_resolver("longer", Arc::new(Longer));
    a.register_table_with_policy("notes", policy.clone())
        .expect("a policy");

    let mut b = Replica::open_in_memory(ReplicaConfig::new(peer(5))).expect("open");
    b.connection().execute_batch(SCHEMA).expect("schema");
    b.register_resolver("longer", Arc::new(Longer));
    b.register_table_with_policy("notes", policy)
        .expect("b policy");

    insert(&a, 1, "short");
    sync_pair(&mut a, &mut b).expect("sync");
    a.connection()
        .execute(
            "UPDATE notes SET body = 'much longer from a' WHERE id = 1",
            [],
        )
        .expect("a edit");
    b.connection()
        .execute("UPDATE notes SET body = 'tiny' WHERE id = 1", [])
        .expect("b edit");
    sync_pair(&mut a, &mut b).expect("sync");
    assert_eq!(body(&a, 1), body(&b, 1));
    assert_eq!(body(&a, 1).as_deref(), Some("much longer from a"));
}

#[test]
fn maintenance_unregister_recreate_journey() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("app.db");
    {
        let mut replica = Replica::open(&path, ReplicaConfig::new(peer(6))).expect("open");
        replica.connection().execute_batch(SCHEMA).expect("schema");
        replica.register_table("notes").expect("register");
        insert(&replica, 1, "before");
        assert!(replica.unregister_table("NOTES").expect("unregister"));
        replica
            .connection()
            .execute_batch("DROP TABLE notes; CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL, extra TEXT NOT NULL DEFAULT '')")
            .expect("recreate");
        replica
            .register_table_migrated("notes", TablePolicy::report_only())
            .expect("register migrated");
        insert(&replica, 2, "after");
    }
    let reopened =
        Replica::open_for_migration(&path, ReplicaConfig::new(peer(6))).expect("open migration");
    reopened
        .connection()
        .execute_batch(SCHEMA)
        .expect("noop schema");
    let count: i64 = reopened
        .connection()
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 1);
}

#[test]
fn error_journey_for_invalid_public_calls() {
    let replica = open(7, TablePolicy::report_only());
    let foreign = Op {
        id: OpId::new(peer(8), 1),
        deps: VersionVector::new(),
        lamport: 1,
        table: "missing".into(),
        pk: vec![SqlValue::Integer(1)],
        change: Change::Insert {
            row: vec![SqlValue::Integer(1), SqlValue::Text("x".into())],
        },
    };
    let error = replica.apply_ops(&[foreign]).expect_err("unknown table");
    assert!(error.to_string().contains("missing"), "{error}");

    replica
        .connection()
        .execute_batch("BEGIN IMMEDIATE")
        .expect("begin");
    let error = replica
        .apply_ops(&[])
        .expect("empty batch is a no-op before the transaction check");
    assert_eq!(error.applied, 0);
    let error = replica
        .apply_ops(&[Op {
            id: OpId::new(peer(8), 1),
            deps: VersionVector::new(),
            lamport: 1,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(1)],
            change: Change::Insert {
                row: vec![SqlValue::Integer(1), SqlValue::Text("x".into())],
            },
        }])
        .expect_err("nested transaction");
    assert!(error.to_string().contains("transaction"), "{error}");
    replica
        .connection()
        .execute_batch("ROLLBACK")
        .expect("rollback");
}

#[test]
fn opening_a_database_with_the_wrong_identity_is_refused() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("identity.db");
    {
        let replica = Replica::open(&path, ReplicaConfig::new(peer(9))).expect("open");
        drop(replica);
    }
    let error = Replica::open(&path, ReplicaConfig::new(peer(10))).expect_err("identity");
    assert!(error.to_string().contains("identity"), "{error}");
}
