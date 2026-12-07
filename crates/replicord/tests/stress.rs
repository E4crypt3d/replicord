//! Randomized four-peer mesh: each replica owns a disjoint key range, so the
//! final state is known exactly even though sessions, restarts, inserts,
//! updates, and deletes happen in a random order.

use std::collections::BTreeMap;
use std::path::PathBuf;

use replicord::{PeerId, Replica, ReplicaConfig, TablePolicy};
use replicord_testing::sync_pair;

const PEERS: usize = 4;
const ROUNDS: usize = 120;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS items (
    id    INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    note  TEXT NOT NULL
);";

fn open(path: &PathBuf, index: usize) -> Replica {
    let mut replica = Replica::open(
        path,
        ReplicaConfig::new(PeerId::from_bytes([(index + 1) as u8; 32])),
    )
    .expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("items", TablePolicy::report_only())
        .expect("register");
    replica
}

fn dump(replica: &Replica) -> BTreeMap<i64, (String, String)> {
    let mut statement = replica
        .connection()
        .prepare("SELECT id, title, note FROM items ORDER BY id")
        .expect("prepare");
    statement
        .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("collect")
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn four_peers_converge_after_random_sessions_edits_and_restarts() {
    let directory = tempfile::tempdir().expect("tempdir");
    let paths: Vec<PathBuf> = (0..PEERS)
        .map(|index| directory.path().join(format!("peer{index}.db")))
        .collect();
    let mut replicas: Vec<Option<Replica>> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| Some(open(path, index)))
        .collect();

    let mut expected: BTreeMap<i64, (String, String)> = BTreeMap::new();
    let mut live: Vec<Vec<i64>> = vec![Vec::new(); PEERS];
    let mut counters = [0u64; PEERS];
    let mut state = 0x2026_1207_dead_beefu64;

    for round in 0..ROUNDS {
        let peer = (next(&mut state) % PEERS as u64) as usize;
        let replica = replicas[peer].as_ref().expect("replica is open");
        let roll = next(&mut state) % 100;
        if roll < 55 || live[peer].is_empty() {
            let id = (peer as i64) * 1_000_000 + counters[peer] as i64;
            counters[peer] += 1;
            let title = format!("item {id}");
            let note = format!("created in round {round}");
            replica
                .connection()
                .execute(
                    "INSERT INTO items (id, title, note) VALUES (?1, ?2, ?3)",
                    (&id, &title, &note),
                )
                .expect("insert");
            live[peer].push(id);
            expected.insert(id, (title, note));
        } else if roll < 90 {
            let index = (next(&mut state) as usize) % live[peer].len();
            let id = live[peer][index];
            let note = format!("edited in round {round}");
            replica
                .connection()
                .execute("UPDATE items SET note = ?1 WHERE id = ?2", (&note, id))
                .expect("update");
            expected.get_mut(&id).expect("known id").1 = note;
        } else {
            let index = (next(&mut state) as usize) % live[peer].len();
            let id = live[peer].swap_remove(index);
            replica
                .connection()
                .execute("DELETE FROM items WHERE id = ?1", [id])
                .expect("delete");
            expected.remove(&id);
        }

        if next(&mut state) % 100 < 45 {
            let other = (next(&mut state) % PEERS as u64) as usize;
            if other != peer {
                let (left, right) = if peer < other {
                    let (a, b) = replicas.split_at_mut(other);
                    (&mut a[peer], &mut b[0])
                } else {
                    let (a, b) = replicas.split_at_mut(peer);
                    (&mut b[0], &mut a[other])
                };
                sync_pair(
                    left.as_mut().expect("left open"),
                    right.as_mut().expect("right open"),
                )
                .expect("sync");
            }
        }

        if next(&mut state) % 100 < 8 {
            let target = (next(&mut state) % PEERS as u64) as usize;
            let reopened = open(&paths[target], target);
            replicas[target] = Some(reopened);
        }
    }

    // Settle the mesh: three passes over every pair are enough for full
    // propagation regardless of the order the sessions ran in.
    for _ in 0..3 {
        for left in 0..PEERS {
            for right in (left + 1)..PEERS {
                let (a, b) = replicas.split_at_mut(right);
                sync_pair(
                    a[left].as_mut().expect("left open"),
                    b[0].as_mut().expect("right open"),
                )
                .expect("mesh sync");
            }
        }
    }

    let reference = dump(replicas[0].as_ref().expect("open"));
    assert_eq!(reference, expected);
    for replica in replicas.iter().skip(1) {
        assert_eq!(
            dump(replica.as_ref().expect("open")),
            reference,
            "replica diverged"
        );
    }

    // Every replica shares one exact version vector after settling.
    let summary = replicas[0]
        .as_ref()
        .expect("open")
        .summary()
        .expect("summary");
    for (origin, counter) in summary.iter() {
        assert!(*counter > 0, "origin {origin} has no operations");
    }
    for (index, replica) in replicas.iter().enumerate() {
        assert_eq!(
            replica.as_ref().expect("open").summary().expect("summary"),
            summary,
            "peer {index} summary differs"
        );
    }
}
