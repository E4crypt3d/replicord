use replicord::{PeerId, PrunePolicy, Replica, ReplicaConfig, TablePolicy, VersionVector};
use replicord_testing::sync_pair;

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

const SCHEMA: &str = r#"
CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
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

fn replica_at(path: &std::path::Path, id: PeerId) -> Replica {
    let mut replica = Replica::open(path, ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");
    replica
}

fn body(replica: &Replica, id: i64) -> String {
    replica
        .connection()
        .query_row("SELECT body FROM notes WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .expect("row")
}

#[test]
fn pruning_waits_for_peer_acknowledgement() {
    let replica = replica(peer(1), TablePolicy::report_only());
    replica
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'keep')", [])
        .expect("insert");
    let report = replica
        .prune_history(&PrunePolicy::default())
        .expect("prune");
    assert_eq!(report.deleted_ops, 0);
    assert_eq!(replica.op_count().unwrap(), 1);
}

#[test]
fn pruning_keeps_the_newest_operations_and_user_data() {
    let mut a = replica(peer(1), TablePolicy::report_only());
    let mut b = replica(peer(2), TablePolicy::report_only());
    a.connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'v0')", [])
        .expect("insert");
    for round in 1..=50 {
        a.connection()
            .execute(
                "UPDATE notes SET body = ?1 WHERE id = 1",
                [format!("v{round}")],
            )
            .expect("update");
    }
    sync_pair(&mut a, &mut b).expect("sync");
    let counters_before = a.local_counter().unwrap();
    assert_eq!(counters_before, 51);

    let report = a
        .prune_history(&PrunePolicy {
            min_retained_per_origin: 10,
        })
        .expect("prune");
    assert_eq!(report.deleted_ops, 41);
    assert_eq!(a.op_count().unwrap(), 10);
    assert_eq!(body(&a, 1), "v50");

    // A brand new operation still reaches the acknowledged peer.
    a.connection()
        .execute("INSERT INTO notes(id, body) VALUES (2, 'new')", [])
        .expect("insert");
    sync_pair(&mut a, &mut b).expect("sync after prune");
    assert_eq!(body(&b, 1), "v50");
    assert_eq!(body(&b, 2), "new");

    // Reopening runs the clock/log consistency check and must agree.
    let summary = a.summary().expect("summary");
    assert_eq!(summary.get(&a.peer_id()), 52);
}

#[test]
fn pruning_retains_lww_winners() {
    let policy = TablePolicy::lww();
    let mut a = replica(peer(1), policy.clone());
    let mut b = replica(peer(2), policy);
    a.connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'v0')", [])
        .expect("insert");
    for round in 1..=10 {
        a.connection()
            .execute(
                "UPDATE notes SET body = ?1 WHERE id = 1",
                [format!("v{round}")],
            )
            .expect("update");
    }
    sync_pair(&mut a, &mut b).expect("sync");

    let report = a
        .prune_history(&PrunePolicy {
            min_retained_per_origin: 1,
        })
        .expect("prune");
    assert!(report.deleted_ops > 0);
    assert!(a.op_count().unwrap() <= 4, "winners and the newest op stay");

    // The retained winner still decides a later conflict: B's newer write wins.
    b.connection()
        .execute("UPDATE notes SET body = 'from b' WHERE id = 1", [])
        .expect("b update");
    sync_pair(&mut a, &mut b).expect("sync after prune");
    assert_eq!(body(&a, 1), "from b");
    assert_eq!(body(&b, 1), "from b");
}

#[test]
fn a_clock_ahead_of_the_log_is_detected() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("regressed.db");
    let id = peer(1);
    {
        let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
        replica.connection().execute_batch(SCHEMA).expect("schema");
        replica.register_table("notes").expect("register");
        replica
            .connection()
            .execute("INSERT INTO notes(id, body) VALUES (1, 'x')", [])
            .expect("insert");
    }
    rusqlite::Connection::open(&path)
        .expect("plain")
        .execute(
            "UPDATE _replicord_clock SET applied = applied + 1 WHERE origin_id = ?1",
            [id.as_bytes().as_slice()],
        )
        .expect("corrupt clock");

    let error = Replica::open(&path, ReplicaConfig::new(id)).expect_err("inconsistent");
    assert!(error.to_string().contains("restored"), "{error}");
}

#[test]
fn a_log_missing_its_newest_operation_is_detected() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("truncated.db");
    let id = peer(1);
    {
        let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
        replica.connection().execute_batch(SCHEMA).expect("schema");
        replica.register_table("notes").expect("register");
        replica
            .connection()
            .execute("INSERT INTO notes(id, body) VALUES (1, 'x')", [])
            .expect("insert");
    }
    rusqlite::Connection::open(&path)
        .expect("plain")
        .execute("DELETE FROM _replicord_ops", [])
        .expect("truncate log");

    let error = Replica::open(&path, ReplicaConfig::new(id)).expect_err("inconsistent");
    assert!(error.to_string().contains("restored"), "{error}");
}

#[test]
fn peer_progress_reflects_the_last_acknowledgement() {
    let mut a = replica(peer(1), TablePolicy::report_only());
    let mut b = replica(peer(2), TablePolicy::report_only());
    a.connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'x')", [])
        .expect("insert");
    sync_pair(&mut a, &mut b).expect("sync");

    let recorded = a
        .peer_progress(b.peer_id())
        .expect("progress")
        .expect("recorded");
    let actual = b.summary().expect("summary");
    assert_eq!(recorded.get(&a.peer_id()), actual.get(&a.peer_id()));
    assert!(recorded.get(&a.peer_id()) >= 1);
}

#[test]
fn a_regressed_database_can_be_reset_for_recovery() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("repair.db");
    let id = peer(1);
    {
        let mut replica = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
        replica.connection().execute_batch(SCHEMA).expect("schema");
        replica.register_table("notes").expect("register");
        replica
            .connection()
            .execute("INSERT INTO notes(id, body) VALUES (1, 'kept')", [])
            .expect("insert");
    }
    rusqlite::Connection::open(&path)
        .expect("plain")
        .execute("UPDATE _replicord_clock SET applied = applied + 5", [])
        .expect("corrupt");
    assert!(Replica::open(&path, ReplicaConfig::new(id)).is_err());

    replicord::reset_replication_metadata(&path).expect("reset");
    let replica = Replica::open(&path, ReplicaConfig::new(id)).expect("reopen");
    assert_eq!(replica.op_count().unwrap(), 0);
    assert_eq!(replica.local_counter().unwrap(), 0);
    assert_eq!(body(&replica, 1), "kept");
}

#[test]
fn exporting_below_the_retained_prefix_is_a_typed_error() {
    let id = PeerId::from_bytes([9; 32]);
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
        .expect("schema");
    replica.register_table("notes").expect("register");
    for id in 0..20i64 {
        replica
            .connection()
            .execute("INSERT INTO notes (id, body) VALUES (?1, 'body')", [id])
            .expect("insert");
    }
    let complete = replica.summary().expect("summary");
    replica
        .record_peer_progress(PeerId::from_bytes([42; 32]), &complete)
        .expect("peer progress");
    let report = replica
        .prune_history(&PrunePolicy {
            min_retained_per_origin: 5,
        })
        .expect("prune");
    assert!(report.deleted_ops > 0, "{report:?}");

    let error = replica
        .ops_after(&VersionVector::new(), 100, usize::MAX)
        .expect_err("the prefix is gone");
    match error {
        replicord::SqliteError::HistoryPruned {
            needed,
            retained_from,
            ..
        } => {
            assert_eq!(needed, 1);
            assert!(retained_from > needed, "{retained_from}");
        }
        other => panic!("unexpected error: {other}"),
    }

    let mut caught_up = VersionVector::new();
    caught_up.set(id, 15);
    replica
        .ops_after(&caught_up, 100, usize::MAX)
        .expect("the retained suffix is available");
}

#[test]
fn a_session_with_a_peer_behind_the_pruned_prefix_aborts_both_sides() {
    let (mut a, mut b) = (
        replica(peer(31), TablePolicy::report_only()),
        replica(peer(32), TablePolicy::report_only()),
    );
    for id in 0..20i64 {
        a.connection()
            .execute("INSERT INTO notes (id, body) VALUES (?1, 'body')", [id])
            .expect("insert");
    }
    sync_pair(&mut a, &mut b).expect("initial sync");
    let _ = a
        .prune_history(&PrunePolicy {
            min_retained_per_origin: 5,
        })
        .expect("prune");

    let mut fresh = replica(peer(33), TablePolicy::report_only());
    let outcome = sync_pair(&mut a, &mut fresh);
    let error = outcome.expect_err("the fresh peer needs the pruned prefix");
    let message = error.to_string();
    assert!(
        message.to_lowercase().contains("history") || message.to_lowercase().contains("pruned"),
        "{message}"
    );
    assert_eq!(
        fresh
            .connection()
            .query_row("SELECT count(*) FROM notes", [], |row| row.get::<_, i64>(0))
            .expect("count"),
        0
    );
}

#[test]
fn a_consistent_copy_can_be_rekeyed_as_a_new_replica() {
    let directory = tempfile::tempdir().expect("tempdir");
    let original = directory.path().join("original.db");
    let copy = directory.path().join("copy.db");
    {
        let replica = replica_at(&original, peer(41));
        for id in 0..2i64 {
            replica
                .connection()
                .execute("INSERT INTO notes (id, body) VALUES (?1, 'body')", [id])
                .expect("insert");
        }
    }
    std::fs::copy(&original, &copy).expect("copy");
    {
        let mut clone = Replica::open(&copy, ReplicaConfig::new(peer(41))).expect("open copy");
        assert_eq!(clone.local_counter().expect("counter"), 2);
        clone.rekey(peer(42)).expect("rekey");
        assert_eq!(clone.peer_id(), peer(42));
        assert_eq!(clone.local_counter().expect("counter"), 0);
        clone
            .connection()
            .execute("INSERT INTO notes (id, body) VALUES (3, 'from clone')", [])
            .expect("insert");
    }

    let mut source = Replica::open(&original, ReplicaConfig::new(peer(41))).expect("source");
    let mut clone = Replica::open(&copy, ReplicaConfig::new(peer(42))).expect("clone");
    sync_pair(&mut source, &mut clone).expect("sync");
    for replica in [&source, &clone] {
        assert_eq!(
            replica
                .connection()
                .query_row("SELECT count(*) FROM notes", [], |row| row.get::<_, i64>(0))
                .expect("count"),
            3
        );
    }
}

#[test]
fn rekey_refuses_an_identity_that_already_authored_history() {
    use replicord::{Change, Op, OpId, SqlValue, VersionVector};

    let replica = replica(peer(51), TablePolicy::report_only());
    let author = peer(52);
    replica
        .apply_ops(&[Op {
            id: OpId::new(author, 1),
            deps: VersionVector::new(),
            lamport: 1,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(1)],
            change: Change::Insert {
                row: vec![SqlValue::Integer(1), SqlValue::Text("body".into())],
            },
        }])
        .expect("apply");
    let mut copy = replica;
    let error = copy.rekey(author).expect_err("identity is in use");
    assert!(error.to_string().contains("already authored"), "{error}");
    assert_eq!(copy.peer_id(), peer(51));
}
