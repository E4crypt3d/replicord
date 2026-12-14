use replicord::{Change, Op, OpId, PeerId, Replica, ReplicaConfig, SqlValue, VersionVector};

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);
"#;

fn new_replica(id: PeerId) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register");
    replica
}

fn file_replica(path: &std::path::Path, id: PeerId) -> Replica {
    let mut replica = Replica::open(path, ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register");
    replica
}

fn insert_note(replica: &Replica, id: i64, body: &str) {
    replica
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (?1, ?2)", (id, body))
        .expect("insert");
}

fn data_version(replica: &Replica) -> i64 {
    replica
        .connection()
        .pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
        .expect("data_version")
}

fn crafted_insert(origin: PeerId, counter: u64, id: i64, body: &str, deps: VersionVector) -> Op {
    Op {
        id: OpId::new(origin, counter),
        deps,
        lamport: 10,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(id)],
        change: Change::Insert {
            row: vec![SqlValue::Integer(id), SqlValue::Text(body.into())],
        },
    }
}

fn bodies(replica: &Replica) -> Vec<String> {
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

fn chain_ops(origin: PeerId, first_id: i64, count: i64, prefix: &str) -> Vec<Op> {
    let source = new_replica(origin);
    for offset in 0..count {
        insert_note(
            &source,
            first_id + offset,
            &format!("{prefix}{}", first_id + offset),
        );
    }
    source
        .ops_after(&VersionVector::new(), count as usize + 16, usize::MAX)
        .expect("ops")
}

/// A target holding one parked operation whose only dependency is the
/// target's own next local counter. The dependency is written locally after
/// parking, so the parked operation becomes ready without any remote clock
/// advancement. Returns the target and an already-applied operation that a
/// later batch can redeliver as a duplicate.
fn locally_unblocked_target() -> (Replica, Op) {
    let seed_source = new_replica(peer(3));
    insert_note(&seed_source, 90, "seed");
    let seed_ops = seed_source
        .ops_after(&VersionVector::new(), 10, usize::MAX)
        .expect("seed ops");
    assert_eq!(seed_ops.len(), 1);

    let target = new_replica(peer(2));
    let report = target.apply_ops(&seed_ops).expect("apply seed");
    assert_eq!(report.applied, 1);
    assert_eq!(target.pending_count().expect("pending"), 0);

    let mut deps = VersionVector::new();
    deps.observe(peer(2), 1);
    let parked = Op {
        id: OpId::new(peer(1), 1),
        deps,
        lamport: 10,
        table: "notes".into(),
        pk: vec![SqlValue::Integer(91)],
        change: Change::Insert {
            row: vec![SqlValue::Integer(91), SqlValue::Text("parked".into())],
        },
    };
    let report = target.apply_ops(&[parked]).expect("park dependent op");
    assert_eq!(report.buffered, 1);
    assert_eq!(report.applied, 0);
    assert_eq!(target.pending_count().expect("pending"), 1);

    insert_note(&target, 92, "local");
    assert_eq!(target.local_counter().expect("local counter"), 1);
    assert_eq!(target.pending_count().expect("pending"), 1);

    (target, seed_ops[0].clone())
}

#[test]
fn a_local_write_unblocks_a_parked_operation_on_the_next_batch() {
    let (target, seed_op) = locally_unblocked_target();

    // The redelivered seed operation is a duplicate and advances nothing;
    // the drain must still run because the local write advanced a blocker
    // origin past the fixpoint clock.
    let report = target.apply_ops(&[seed_op]).expect("duplicate batch");
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.applied, 1);
    assert_eq!(report.drained, 1);
    assert_eq!(report.buffered, 0);
    assert_eq!(target.pending_count().expect("pending"), 0);
    assert_eq!(bodies(&target), vec!["seed", "parked", "local"]);
}

#[test]
fn an_empty_batch_does_not_drain_a_locally_unblocked_operation() {
    let (target, seed_op) = locally_unblocked_target();

    let report = target.apply_ops(&[]).expect("empty batch");
    assert_eq!(report.applied, 0);
    assert_eq!(report.drained, 0);
    assert_eq!(report.buffered, 0);
    assert_eq!(report.duplicates, 0);
    assert_eq!(target.pending_count().expect("pending"), 1);
    assert_eq!(bodies(&target), vec!["seed", "local"]);

    let report = target.apply_ops(&[seed_op]).expect("duplicate batch");
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.applied, 1);
    assert_eq!(report.drained, 1);
    assert_eq!(target.pending_count().expect("pending"), 0);
    assert_eq!(bodies(&target), vec!["seed", "parked", "local"]);
}

#[test]
fn unrelated_batches_leave_the_parked_backlog_untouched_until_unblocked() {
    let ops = chain_ops(peer(1), 1, 50, "n");
    assert_eq!(ops.len(), 50);
    let unrelated = chain_ops(peer(3), 1000, 10, "u");
    assert_eq!(unrelated.len(), 10);

    let target = new_replica(peer(2));
    let report = target.apply_ops(&ops[1..]).expect("park chain");
    assert_eq!(report.buffered, 49);
    assert_eq!(report.applied, 0);
    assert_eq!(target.pending_count().expect("pending"), 49);

    for op in &unrelated {
        let report = target
            .apply_ops(std::slice::from_ref(op))
            .expect("unrelated");
        assert_eq!(report.applied, 1);
        assert_eq!(report.drained, 0);
        assert_eq!(target.pending_count().expect("pending"), 49);
    }

    let report = target.apply_ops(&ops[..1]).expect("unblock");
    assert_eq!(report.applied, 50);
    assert_eq!(report.drained, 49);
    assert_eq!(target.pending_count().expect("pending"), 0);

    let mut expected: Vec<String> = (1..=50).map(|id| format!("n{id}")).collect();
    expected.extend((1000..1010).map(|id| format!("u{id}")));
    assert_eq!(bodies(&target), expected);
}

#[test]
fn the_drain_gate_after_a_reopen_keeps_and_then_drains_the_backlog() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("pending-drain.db");
    let ops = chain_ops(peer(1), 1, 10, "n");
    assert_eq!(ops.len(), 10);
    let unrelated = chain_ops(peer(3), 1000, 2, "u");
    assert_eq!(unrelated.len(), 2);

    {
        let target = file_replica(&path, peer(2));
        let report = target.apply_ops(&ops[1..]).expect("park chain");
        assert_eq!(report.buffered, 9);
        assert_eq!(target.pending_count().expect("pending"), 9);
    }

    let target = file_replica(&path, peer(2));
    assert_eq!(target.pending_count().expect("pending"), 9);

    let report = target
        .apply_ops(&unrelated[..1])
        .expect("unrelated after reopen");
    assert_eq!(report.applied, 1);
    assert_eq!(report.drained, 0);
    assert_eq!(target.pending_count().expect("pending"), 9);

    let report = target
        .apply_ops(&unrelated[..1])
        .expect("duplicate after reopen");
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.drained, 0);
    assert_eq!(target.pending_count().expect("pending"), 9);

    let report = target.apply_ops(&ops[..1]).expect("unblock after reopen");
    assert_eq!(report.applied, 10);
    assert_eq!(report.drained, 9);
    assert_eq!(target.pending_count().expect("pending"), 0);

    let mut expected: Vec<String> = (1..=10).map(|id| format!("n{id}")).collect();
    expected.push("u1000".to_string());
    assert_eq!(bodies(&target), expected);
}

/// Two simultaneous handles on one file are unsupported in general (see
/// `docs/limitations.md`), but a second handle that swaps the parked set
/// for a different set of the same size must not leave the first handle's
/// drain gate stale forever.
#[test]
fn dual_handle_parked_count_swap_does_not_permanently_stall_drain() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("pending-drain-swap.db");
    let chain = chain_ops(peer(1), 1, 3, "n");
    assert_eq!(chain.len(), 3);
    let unrelated = chain_ops(peer(3), 1000, 1, "u");
    assert_eq!(unrelated.len(), 1);

    let a = file_replica(&path, peer(2));
    let report = a.apply_ops(&chain[1..]).expect("A parks P1#2 and P1#3");
    assert_eq!(report.buffered, 2);
    assert_eq!(report.applied, 0);
    assert_eq!(a.pending_count().expect("pending"), 2);

    let dv_before_unrelated = data_version(&a);
    let report = a.apply_ops(&unrelated).expect("A applies unrelated op");
    assert_eq!(report.applied, 1);
    assert_eq!(report.drained, 0);
    assert_eq!(a.pending_count().expect("pending"), 2);
    // Own-connection commits do not change data_version; the claim made by
    // this batch must stay valid for the next batch on this handle.
    assert_eq!(data_version(&a), dv_before_unrelated);

    // Second handle on the same file and identity swaps the parked set:
    // unregistering deletes the parked operations, then two different
    // operations are parked whose only dependency is this replica's own
    // next local counter, restoring the pending count to 2.
    let mut b = file_replica(&path, peer(2));
    assert!(b.unregister_table("notes").expect("B unregister"));
    assert_eq!(b.pending_count().expect("pending"), 0);
    b.register_table("notes").expect("B re-register");

    let mut deps = VersionVector::new();
    deps.observe(peer(2), 1);
    let q1 = crafted_insert(peer(4), 1, 101, "q1", deps.clone());
    let q2 = crafted_insert(peer(5), 1, 102, "q2", deps.clone());
    let report = b.apply_ops(&[q1, q2]).expect("B parks swapped ops");
    assert_eq!(report.buffered, 2);
    assert_eq!(b.pending_count().expect("pending"), 2);

    // A local write through B advances this replica's clock to 1, which
    // satisfies the swapped operations' only dependency.
    insert_note(&b, 103, "local");
    assert_eq!(b.local_counter().expect("local counter"), 1);
    assert_eq!(a.pending_count().expect("pending"), 2);

    // A duplicate-only batch advances no origin of its own. Before the
    // fix the count-only drift check matched the swapped count and the
    // stale claim skipped the drain; the data_version guard must force it.
    let dv_before_duplicate = data_version(&a);
    let report = a.apply_ops(&unrelated).expect("A duplicate batch");
    assert_eq!(data_version(&a), dv_before_duplicate);
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.applied, 2);
    assert_eq!(report.drained, 2);
    assert_eq!(report.buffered, 0);
    assert_eq!(a.pending_count().expect("pending"), 0);
    assert_eq!(bodies(&a), vec!["q1", "q2", "local", "u1000"]);
}
