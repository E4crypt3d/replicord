//! File-backed measurement with full durability. The in-memory example hides
//! fsync cost; this one commits a real database on disk.
//!
//! ```sh
//! cargo run --release -p replicord --example perf_file
//! ```

use std::time::Instant;

use replicord::{PeerId, Replica, ReplicaConfig, Synchronous, TablePolicy};

const BULK: usize = 20_000;
const PER_TRANSACTION: usize = 500;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);";

fn open(path: &std::path::Path) -> Replica {
    let mut replica = Replica::open(
        path,
        ReplicaConfig {
            synchronous: Synchronous::Full,
            ..ReplicaConfig::new(PeerId::from_bytes([1; 32]))
        },
    )
    .expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");
    replica
}

fn main() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("perf.db");
    let replica = open(&path);

    let started = Instant::now();
    replica.connection().execute_batch("BEGIN").expect("begin");
    for id in 0..BULK {
        replica
            .connection()
            .execute(
                "INSERT INTO notes (id, body) VALUES (?1, ?2)",
                rusqlite::params![id as i64, "body"],
            )
            .expect("insert");
    }
    replica
        .connection()
        .execute_batch("COMMIT")
        .expect("commit");
    let bulk = started.elapsed().as_secs_f64();
    println!(
        "file bulk: {BULK} rows, one transaction, FULL in {bulk:.3}s ({:.0} rows/s)",
        BULK as f64 / bulk
    );

    let started = Instant::now();
    for id in 0..PER_TRANSACTION {
        replica
            .connection()
            .execute(
                "INSERT INTO notes (id, body) VALUES (?1, ?2)",
                rusqlite::params![(BULK + id) as i64, "body"],
            )
            .expect("insert");
    }
    let per = started.elapsed().as_secs_f64();
    println!(
        "file per-row: {PER_TRANSACTION} transactions, FULL in {per:.3}s ({:.2} ms/commit, {:.0} rows/s)",
        per * 1_000.0 / PER_TRANSACTION as f64,
        PER_TRANSACTION as f64 / per
    );

    drop(replica);
    let reopened = open(&path);
    let rows: i64 = reopened
        .connection()
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .expect("count");
    assert_eq!(rows as usize, BULK + PER_TRANSACTION);
    let log: i64 = reopened
        .connection()
        .query_row("SELECT count(*) FROM _replicord_ops", [], |row| row.get(0))
        .expect("log count");
    assert_eq!(log as usize, BULK + PER_TRANSACTION);

    let database = std::fs::metadata(&path).expect("metadata").len();
    let wal_path = std::path::PathBuf::from(format!("{}-wal", path.display()));
    let wal = std::fs::metadata(wal_path).map_or(0, |meta| meta.len());
    println!(
        "reopened ok: {rows} rows, {log} logged ops, {:.1} MiB database, {:.1} MiB WAL",
        database as f64 / (1024.0 * 1024.0),
        wal as f64 / (1024.0 * 1024.0)
    );
}
