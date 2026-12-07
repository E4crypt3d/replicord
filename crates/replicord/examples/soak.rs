//! Bounded soak: three file-backed replicas, random writes, sessions, and
//! restarts. The driver knows every value it wrote, so convergence is checked
//! exactly rather than by comparing replicas to each other.
//!
//! ```sh
//! cargo run --release -p replicord --example soak -- 120
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use replicord::{PeerId, Replica, ReplicaConfig, TablePolicy};
use replicord_testing::sync_pair;

const PEERS: usize = 3;
const MAX_ROWS_PER_PEER: usize = 2_000;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS items (
    id    INTEGER PRIMARY KEY,
    owner INTEGER NOT NULL,
    body  TEXT NOT NULL
);";

fn open(path: &Path, peer: usize) -> Replica {
    let mut replica = Replica::open(
        path,
        ReplicaConfig::new(PeerId::from_bytes([(peer + 1) as u8; 32])),
    )
    .expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("items", TablePolicy::report_only())
        .expect("register");
    replica
}

fn dump(replica: &Replica) -> BTreeMap<i64, (i64, String)> {
    let mut statement = replica
        .connection()
        .prepare("SELECT id, owner, body FROM items ORDER BY id")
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

fn rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find(|line| line.starts_with("VmRSS:"))
        .and_then(|line| line.split_whitespace().nth(1)?.parse().ok())
}

fn main() {
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    let directory = tempfile::tempdir().expect("tempdir");
    let paths: Vec<PathBuf> = (0..PEERS)
        .map(|index| directory.path().join(format!("peer{index}.db")))
        .collect();
    let mut replicas: Vec<Option<Replica>> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| Some(open(path, index)))
        .collect();
    let mut expected: BTreeMap<i64, (i64, String)> = BTreeMap::new();
    let mut live: Vec<Vec<i64>> = vec![Vec::new(); PEERS];
    let mut counters = [0u64; PEERS];
    let mut state = 0x5eed_2026_1208_u64;
    let mut rounds = 0u64;
    let mut sessions = 0u64;
    let started = Instant::now();

    while started.elapsed() < Duration::from_secs(seconds) {
        rounds += 1;
        let peer = (next(&mut state) % PEERS as u64) as usize;
        if next(&mut state) % 100 < 2 {
            replicas[peer] = None;
            replicas[peer] = Some(open(&paths[peer], peer));
            continue;
        }
        let replica = replicas[peer].as_ref().expect("open");
        let roll = next(&mut state) % 100;
        if roll < 50 || live[peer].is_empty() {
            if live[peer].len() >= MAX_ROWS_PER_PEER {
                continue;
            }
            counters[peer] += 1;
            let id = (peer as i64 + 1) * 1_000_000 + counters[peer] as i64;
            let body = format!("r{rounds}");
            replica
                .connection()
                .execute(
                    "INSERT INTO items (id, owner, body) VALUES (?1, ?2, ?3)",
                    rusqlite::params![id, peer as i64, body],
                )
                .expect("insert");
            expected.insert(id, (peer as i64, body));
            live[peer].push(id);
        } else if roll < 85 {
            let index = (next(&mut state) as usize) % live[peer].len();
            let id = live[peer][index];
            let body = format!("u{rounds}");
            replica
                .connection()
                .execute(
                    "UPDATE items SET body = ?1 WHERE id = ?2",
                    rusqlite::params![body, id],
                )
                .expect("update");
            expected.insert(id, (peer as i64, body));
        } else {
            let index = (next(&mut state) as usize) % live[peer].len();
            let id = live[peer].swap_remove(index);
            replica
                .connection()
                .execute("DELETE FROM items WHERE id = ?1", [id])
                .expect("delete");
            expected.remove(&id);
        }

        if next(&mut state) % 100 < 40 {
            let other = (next(&mut state) % PEERS as u64) as usize;
            if other != peer {
                let (a, b) = match (peer, other) {
                    (a, b) if a < b => (a, b),
                    (a, b) => (b, a),
                };
                let (lower, upper) = replicas.split_at_mut(b);
                if let (Some(left), Some(right)) = (lower[a].as_mut(), upper[0].as_mut()) {
                    sync_pair(left, right).expect("sync");
                    sessions += 1;
                }
            }
        }
    }

    for _ in 0..2 {
        for a in 0..PEERS {
            for b in (a + 1)..PEERS {
                let (left, right) = replicas.split_at_mut(b);
                let left = left[a].as_mut().expect("open");
                let right = right[0].as_mut().expect("open");
                sync_pair(left, right).expect("final sync");
                sessions += 1;
            }
        }
    }

    for (index, replica) in replicas.iter().enumerate() {
        let replica = replica.as_ref().expect("open");
        let actual = dump(replica);
        assert_eq!(actual, expected, "peer {index} diverged");
    }
    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "soak ok: {rounds} rounds, {sessions} sessions, {} rows, {:.0} rounds/s, rss {} KiB",
        expected.len(),
        rounds as f64 / elapsed,
        rss_kib().map_or_else(|| "?".into(), |kib| kib.to_string())
    );
}
