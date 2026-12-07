//! Randomized delivery-order convergence for non-conflicting writers.

use proptest::prelude::*;

use replicord::{PeerId, Replica, ReplicaConfig, VersionVector};

const SCHEMA: &str = r#"
CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);
"#;

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

fn replica(id: PeerId) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register");
    replica
}

/// Deterministic shuffle so a failing seed is reproducible.
fn shuffle(items: &mut [replicord::Op], mut state: u64) {
    for index in (1..items.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let swap = (state as usize) % (index + 1);
        items.swap(index, swap);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn shuffled_delivery_converges_for_disjoint_writers(seed in any::<u64>(), rows in 1usize..5) {
        let peers = 3usize;
        let replicas: Vec<Replica> = (0..peers)
            .map(|index| replica(peer((index + 1) as u8)))
            .collect();

        // Each replica owns its key range, so no two replicas ever write the
        // same row and no conflict policy is required for convergence.
        for (index, replica) in replicas.iter().enumerate() {
            for row in 0..rows {
                let id = (index * 1000 + row) as i64;
                replica
                    .connection()
                    .execute(
                        "INSERT INTO notes(id, body) VALUES (?1, ?2)",
                        (id, format!("p{index}-{row}-v0")),
                    )
                    .expect("insert");
                for version in 1..=2 {
                    replica
                        .connection()
                        .execute(
                            "UPDATE notes SET body = ?1 WHERE id = ?2",
                            (format!("p{index}-{row}-v{version}"), id),
                        )
                        .expect("update");
                }
            }
        }

        let mut ops: Vec<replicord::Op> = Vec::new();
        for replica in &replicas {
            ops.extend(
                replica
                    .ops_after(&VersionVector::new(), 10_000, usize::MAX)
                    .expect("export"),
            );
        }
        shuffle(&mut ops, seed);

        let target = replica(peer(200));
        for batch in ops.chunks(3) {
            target.apply_ops(batch).expect("apply");
        }

        let mut expected: Vec<(i64, String)> = Vec::new();
        for index in 0..peers {
            for row in 0..rows {
                expected.push(((index * 1000 + row) as i64, format!("p{index}-{row}-v2")));
            }
        }
        expected.sort();

        let mut statement = target
            .connection()
            .prepare("SELECT id, body FROM notes ORDER BY id")
            .expect("prepare");
        let actual: Vec<(i64, String)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect");

        prop_assert_eq!(actual, expected);
        prop_assert_eq!(target.pending_count().expect("pending"), 0);
        prop_assert!(target.conflicts().expect("conflicts").is_empty());

        // Every operation is held exactly once, and the summary matches.
        let expected_ops = peers * rows * 3;
        prop_assert_eq!(target.op_count().expect("ops"), expected_ops);
        let summary = target.summary().expect("summary");
        for peer_replica in &replicas {
            prop_assert_eq!(
                summary.get(&peer_replica.peer_id()),
                (rows * 3) as u64
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Under LWW the final visible state is a function of the operation set,
    /// not of the order in which operations arrive.
    #[test]
    fn lww_is_order_independent(seed_a in any::<u64>(), seed_b in any::<u64>(), writes in 1usize..4) {
        use replicord::TablePolicy;

        let policy = TablePolicy::lww();
        let mut peers: Vec<Replica> = (0..3)
            .map(|index| {
                let mut replica = replicord::Replica::open_in_memory(
                    replicord::ReplicaConfig::new(peer((index + 1) as u8)),
                )
                .expect("open");
                replica.connection().execute_batch(SCHEMA).expect("schema");
                replica
                    .register_table_with_policy("notes", policy.clone())
                    .expect("register");
                replica
            })
            .collect();

        // Everyone writes to the same small key space, including deletes and
        // re-inserts, so the merge policy is actually exercised.
        for (index, replica) in peers.iter_mut().enumerate() {
            for round in 0..writes {
                let id = (round % 3) as i64 + 1;
                replica
                    .connection()
                    .execute(
                        "INSERT INTO notes(id, body) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET body = excluded.body",
                        (id, format!("p{index}-r{round}")),
                    )
                    .expect("write");
                if round == writes - 1 && round % 2 == 0 {
                    replica
                        .connection()
                        .execute("DELETE FROM notes WHERE id = ?1", [id])
                        .expect("delete");
                }
            }
        }

        let mut ops: Vec<replicord::Op> = Vec::new();
        for replica in &peers {
            ops.extend(replica.ops_after(&VersionVector::new(), 10_000, usize::MAX).expect("ops"));
        }

        let mut first = ops.clone();
        shuffle(&mut first, seed_a);
        let mut second = ops.clone();
        shuffle(&mut second, seed_b);

        let lww_replica = |id: PeerId| {
            let mut target =
                Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
            target.connection().execute_batch(SCHEMA).expect("schema");
            target
                .register_table_with_policy("notes", TablePolicy::lww())
                .expect("register");
            target
        };
        let left = lww_replica(peer(101));
        let right = lww_replica(peer(102));
        for op in first {
            left.apply_ops(&[op]).expect("apply left");
        }
        for op in second {
            right.apply_ops(&[op]).expect("apply right");
        }

        let dump = |replica: &Replica| -> Vec<(i64, String)> {
            let mut statement = replica
                .connection()
                .prepare("SELECT id, body FROM notes ORDER BY id")
                .expect("prepare");
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .expect("query")
                .collect::<Result<Vec<_>, _>>()
                .expect("collect")
        };

        prop_assert_eq!(dump(&left), dump(&right));
        prop_assert_eq!(left.pending_count().expect("pending"), 0);
        prop_assert_eq!(right.pending_count().expect("pending"), 0);
        prop_assert!(left.conflicts().expect("conflicts").is_empty());
        prop_assert!(right.conflicts().expect("conflicts").is_empty());
    }
}
