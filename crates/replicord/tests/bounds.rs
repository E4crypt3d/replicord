//! Resource bounds: export byte budgets, parked-operation ceilings, and
//! multi-batch synchronization of values larger than a comfortable frame.

use std::path::PathBuf;

use replicord::{
    Change, Op, OpId, PeerId, Replica, ReplicaConfig, SqlValue, SyncConfig, TablePolicy,
    VersionVector,
};
use replicord_testing::sync_pair_with;

fn replica(index: u8) -> Replica {
    let mut replica =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([index; 32]))).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE blobs (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)")
        .expect("schema");
    replica
        .register_table_with_policy("blobs", TablePolicy::report_only())
        .expect("register");
    replica
}

fn insert_blobs(replica: &Replica, count: usize, bytes: usize) {
    for id in 0..count {
        replica
            .connection()
            .execute(
                "INSERT INTO blobs (id, payload) VALUES (?1, ?2)",
                (id as i64, vec![id as u8; bytes]),
            )
            .expect("insert");
    }
}

fn total_size(ops: &[Op]) -> usize {
    ops.iter()
        .map(|op| op.approximate_size() + 64)
        .sum::<usize>()
}

#[test]
fn export_stops_at_the_byte_budget() {
    let replica = replica(1);
    insert_blobs(&replica, 4, 512 * 1024);

    let all = replica
        .ops_after(&VersionVector::new(), 100, usize::MAX)
        .expect("all ops");
    assert_eq!(all.len(), 4);

    let bounded = replica
        .ops_after(&VersionVector::new(), 100, 700 * 1024)
        .expect("bounded");
    assert_eq!(
        bounded.len(),
        1,
        "one 512 KiB op already exceeds the budget"
    );
    assert!(total_size(&bounded) < 700 * 1024 + 512 * 1024);

    let two = replica
        .ops_after(&VersionVector::new(), 100, 1200 * 1024)
        .expect("two");
    assert_eq!(two.len(), 2);
}

#[test]
fn a_zero_budget_still_makes_progress() {
    let replica = replica(2);
    insert_blobs(&replica, 3, 4096);
    let ops = replica
        .ops_after(&VersionVector::new(), 100, 0)
        .expect("ops");
    assert_eq!(ops.len(), 1);
}

#[test]
fn large_values_cross_a_small_frame_in_several_batches() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut a = reopen(&directory.path().join("a.db"), 3, 4);
    let mut b = reopen(&directory.path().join("b.db"), 4, 0);

    let config = SyncConfig {
        max_frame_bytes: 3 * 1024 * 1024,
        max_ops_per_batch: 16,
        ..SyncConfig::default()
    };
    let report = sync_pair_with(&mut a, &mut b, config).expect("sync");
    assert!(
        report.batches_sent >= 2,
        "expected several batches, got {report:?}"
    );
    assert_eq!(count(&a), 4);
    assert_eq!(count(&b), 4);
}

fn reopen(path: &PathBuf, index: u8, blobs: usize) -> Replica {
    let mut replica =
        Replica::open(path, ReplicaConfig::new(PeerId::from_bytes([index; 32]))).expect("open");
    replica
        .connection()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS blobs (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)",
        )
        .expect("schema");
    replica
        .register_table_with_policy("blobs", TablePolicy::report_only())
        .expect("register");
    if blobs > 0 {
        insert_blobs(&replica, blobs, 2 * 1024 * 1024);
    }
    replica
}

fn count(replica: &Replica) -> i64 {
    replica
        .connection()
        .query_row("SELECT count(*) FROM blobs", [], |row| row.get(0))
        .expect("count")
}

fn buffered_op(origin: PeerId, counter: u64, payload_bytes: usize) -> Op {
    let mut deps = VersionVector::new();
    deps.observe(origin, counter - 1);
    Op {
        id: OpId::new(origin, counter),
        deps,
        lamport: counter,
        table: "blobs".into(),
        pk: vec![SqlValue::Integer(counter as i64)],
        change: Change::Insert {
            row: vec![
                SqlValue::Integer(counter as i64),
                SqlValue::Blob(vec![7u8; payload_bytes]),
            ],
        },
    }
}

#[test]
fn parked_bytes_are_bounded() {
    let replica = Replica::open_in_memory(ReplicaConfig {
        max_pending_bytes: 512,
        max_pending_ops: 1000,
        ..ReplicaConfig::new(PeerId::from_bytes([9; 32]))
    })
    .expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE blobs (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)")
        .expect("schema");
    let mut replica = replica;
    replica
        .register_table_with_policy("blobs", TablePolicy::report_only())
        .expect("register");

    let origin = PeerId::from_bytes([5; 32]);
    let error = replica
        .apply_ops(&[buffered_op(origin, 2, 4096)])
        .expect_err("payload exceeds the parked byte ceiling");
    let message = error.to_string();
    assert!(
        message.contains("park") && message.contains("512"),
        "{message}"
    );
}

#[test]
fn parked_operations_are_bounded() {
    let mut replica = Replica::open_in_memory(ReplicaConfig {
        max_pending_ops: 1,
        ..ReplicaConfig::new(PeerId::from_bytes([10; 32]))
    })
    .expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE blobs (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)")
        .expect("schema");
    replica
        .register_table_with_policy("blobs", TablePolicy::report_only())
        .expect("register");

    let origin = PeerId::from_bytes([6; 32]);
    let report = replica
        .apply_ops(&[buffered_op(origin, 2, 8)])
        .expect("first op parks");
    assert_eq!(report.buffered, 1);
    let error = replica
        .apply_ops(&[buffered_op(origin, 3, 8)])
        .expect_err("second op exceeds the parked count ceiling");
    assert!(error.to_string().contains("parked operations"), "{error}");
}

#[test]
fn remembered_peer_progress_is_bounded() {
    let replica = Replica::open_in_memory(ReplicaConfig {
        max_known_peers: 1,
        ..ReplicaConfig::new(PeerId::from_bytes([11; 32]))
    })
    .expect("open");
    let first = PeerId::from_bytes([21; 32]);
    replica
        .record_peer_progress(first, &VersionVector::new())
        .expect("first peer");
    // Updating an already known peer does not consume another slot.
    replica
        .record_peer_progress(first, &VersionVector::new())
        .expect("same peer again");
    let error = replica
        .record_peer_progress(PeerId::from_bytes([22; 32]), &VersionVector::new())
        .expect_err("second peer exceeds the ceiling");
    assert!(error.to_string().contains("peer table"), "{error}");
}

#[test]
fn conflicts_are_paged_without_hiding_entries() {
    let schema = "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)";
    let mut a =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([31; 32]))).expect("open a");
    a.connection().execute_batch(schema).expect("schema");
    a.register_table("notes").expect("register");
    let mut b =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([32; 32]))).expect("open b");
    b.connection().execute_batch(schema).expect("schema");
    b.register_table("notes").expect("register");

    for id in 0..3 {
        a.connection()
            .execute("INSERT INTO notes (id, body) VALUES (?1, 'from a')", [id])
            .expect("insert a");
        b.connection()
            .execute("INSERT INTO notes (id, body) VALUES (?1, 'from b')", [id])
            .expect("insert b");
    }
    let ops = b
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("ops");
    a.apply_ops(&ops).expect("apply");
    assert_eq!(a.conflicts().expect("all").len(), 3);
    assert_eq!(a.conflicts_page(0, None).expect("empty").len(), 0);

    let first = a.conflicts_page(2, None).expect("first page");
    assert_eq!(first.len(), 2);
    let second = a
        .conflicts_page(2, Some(first.last().expect("last").id))
        .expect("second page");
    assert_eq!(second.len(), 1);
    assert!(second[0].id > first[1].id);
    assert_eq!(a.conflicts().expect("all again").len(), 3);
}

#[test]
fn the_export_limit_is_global_across_origins() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut a = reopen(&directory.path().join("a.db"), 12, 0);
    let mut b = reopen(&directory.path().join("b.db"), 13, 0);
    insert_blobs(&b, 2, 16);

    // Give B operations from a second origin so one export spans two origins.
    let origin = PeerId::from_bytes([14; 32]);
    for (counter, id) in [(1u64, 10i64), (2, 11)] {
        let mut deps = VersionVector::new();
        if counter > 1 {
            deps.observe(origin, counter - 1);
        }
        let op = Op {
            id: OpId::new(origin, counter),
            deps,
            lamport: counter,
            table: "blobs".into(),
            pk: vec![SqlValue::Integer(id)],
            change: Change::Insert {
                row: vec![SqlValue::Integer(id), SqlValue::Blob(vec![9u8; 16])],
            },
        };
        b.apply_ops(&[op]).expect("seed second origin");
    }
    let config = SyncConfig {
        max_ops_per_batch: 1,
        ..SyncConfig::default()
    };
    let report = sync_pair_with(&mut a, &mut b, config).expect("sync");
    assert!(
        report.batches_sent >= 4,
        "one operation per batch expected, got {report:?}"
    );
    assert_eq!(count(&a), 4);
    assert_eq!(count(&b), 4);
}

#[test]
fn a_parked_operation_that_arrives_in_the_same_batch_is_not_applied_twice() {
    let mut replica =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([15; 32]))).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE blobs (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)")
        .expect("schema");
    replica
        .register_table_with_policy("blobs", TablePolicy::report_only())
        .expect("register");

    let origin = PeerId::from_bytes([16; 32]);
    let first = buffered_op(origin, 1, 8);
    let second = buffered_op(origin, 2, 8);
    // Park the second operation, then deliver both in one batch.
    replica
        .apply_ops(std::slice::from_ref(&second))
        .expect("park");
    assert_eq!(replica.pending_count().expect("pending"), 1);
    let report = replica.apply_ops(&[first, second]).expect("apply both");
    assert_eq!(report.applied, 2, "{report:?}");
    assert_eq!(report.duplicates, 1, "{report:?}");
    assert_eq!(replica.pending_count().expect("pending"), 0);
}
