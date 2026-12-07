//! End-to-end: three file-backed replicas, repeated sessions, reopens, and a
//! full mesh convergence check.

use std::collections::BTreeMap;
use std::path::PathBuf;

use replicord::{PeerId, Replica, ReplicaConfig, TablePolicy};
use replicord_testing::sync_pair;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);
"#;

fn peer(index: usize) -> PeerId {
    PeerId::from_bytes([(index + 1) as u8; 32])
}

fn open(path: &PathBuf, index: usize) -> Replica {
    let mut replica = Replica::open(path, ReplicaConfig::new(peer(index))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");
    replica
}

fn dump(replica: &Replica) -> BTreeMap<i64, String> {
    let mut statement = replica
        .connection()
        .prepare("SELECT id, body FROM notes ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("collect")
}

fn next_random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn three_replicas_converge_through_repeated_sessions_and_reopens() {
    let directory = tempfile::tempdir().expect("tempdir");
    let paths: Vec<PathBuf> = (0..3)
        .map(|index| directory.path().join(format!("peer{index}.db")))
        .collect();
    let mut replicas: Vec<Replica> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| open(path, index))
        .collect();

    let mut expected: BTreeMap<i64, String> = BTreeMap::new();
    let mut random = 0x9e3779b97f4a7c15u64;
    const ROUNDS: usize = 30;

    for round in 0..ROUNDS {
        for (index, replica) in replicas.iter().enumerate() {
            for slot in 0..2 {
                let id = (index * 1_000_000 + round * 10 + slot) as i64;
                let body = format!("peer{index}-round{round}-slot{slot}");
                replica
                    .connection()
                    .execute(
                        "INSERT INTO notes(id, body) VALUES (?1, ?2)",
                        (id, body.clone()),
                    )
                    .expect("insert");
                expected.insert(id, body);
            }
            // Update a row this peer created in the previous round.
            if round > 0 {
                let id = (index * 1_000_000 + (round - 1) * 10) as i64;
                let body = format!("peer{index}-round{round}-updated");
                replica
                    .connection()
                    .execute("UPDATE notes SET body = ?1 WHERE id = ?2", (&body, id))
                    .expect("update");
                expected.insert(id, body);
            }
        }

        // A random pair synchronizes; full connectivity is reached by
        // repeating over rounds and by the final mesh below.
        let pairs = [(0usize, 1usize), (1, 2), (0, 2)];
        let (left, right) = pairs[(next_random(&mut random) % 3) as usize];
        let (head, tail) = replicas.split_at_mut(right.max(left));
        let (a, b) = if left < right {
            (&mut head[left], &mut tail[0])
        } else {
            (&mut tail[0], &mut head[right])
        };
        sync_pair(a, b).expect("sync");

        if round % 10 == 9 {
            drop(replicas);
            replicas = paths
                .iter()
                .enumerate()
                .map(|(index, path)| open(path, index))
                .collect();
        }
    }

    for _ in 0..3 {
        for (left, right) in [(0usize, 1usize), (1, 2), (0, 2)] {
            let (head, tail) = replicas.split_at_mut(right);
            sync_pair(&mut head[left], &mut tail[0]).expect("final sync");
        }
    }

    let reference = dump(&replicas[0]);
    assert_eq!(reference, expected);
    for replica in &replicas[1..] {
        assert_eq!(dump(replica), reference, "replicas diverged");
        assert_eq!(replica.pending_count().unwrap(), 0);
        assert!(replica.conflicts().unwrap().is_empty());
        assert_eq!(
            replica.summary().unwrap().total_ops(),
            replicas[0].summary().unwrap().total_ops()
        );
    }
}

#[test]
fn concurrent_lww_writes_converge_across_three_replicas() {
    let directory = tempfile::tempdir().expect("tempdir");
    let paths: Vec<PathBuf> = (0..3)
        .map(|index| directory.path().join(format!("lww{index}.db")))
        .collect();
    let policy = TablePolicy::lww();
    let mut replicas: Vec<Replica> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let mut replica = Replica::open(path, ReplicaConfig::new(peer(index))).expect("open");
            replica.connection().execute_batch(SCHEMA).expect("schema");
            replica
                .register_table_with_policy("notes", policy.clone())
                .expect("register");
            replica
        })
        .collect();

    // Seed the shared key space.
    for id in 0..10i64 {
        replicas[0]
            .connection()
            .execute("INSERT INTO notes(id, body) VALUES (?1, 'seed')", [id])
            .expect("seed");
    }
    for _ in 0..2 {
        for (left, right) in [(0usize, 1usize), (1, 2), (0, 2)] {
            let (head, tail) = replicas.split_at_mut(right);
            sync_pair(&mut head[left], &mut tail[0]).expect("sync");
        }
    }

    // Every replica edits every key independently.
    for (index, replica) in replicas.iter().enumerate() {
        for id in 0..10i64 {
            replica
                .connection()
                .execute(
                    "UPDATE notes SET body = ?1 WHERE id = ?2",
                    (format!("peer{index}-edit"), id),
                )
                .expect("update");
        }
    }
    for _ in 0..4 {
        for (left, right) in [(0usize, 1usize), (1, 2), (0, 2)] {
            let (head, tail) = replicas.split_at_mut(right);
            sync_pair(&mut head[left], &mut tail[0]).expect("sync");
        }
    }

    let reference = dump(&replicas[0]);
    assert_eq!(reference.len(), 10);
    for replica in &replicas[1..] {
        assert_eq!(dump(replica), reference, "LWW replicas diverged");
        assert!(replica.conflicts().unwrap().is_empty());
        assert_eq!(replica.pending_count().unwrap(), 0);
    }
}
