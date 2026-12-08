//! Seed a fresh replica from a logical snapshot without copying the database
//! file. Run with:
//!
//! ```sh
//! cargo run -p replicord --example snapshot_onboarding
//! ```

use replicord::{PeerId, Replica, ReplicaConfig, Snapshot, SnapshotLimits, TablePolicy};

fn main() {
    let mut source =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([1; 32]))).expect("source");
    source
        .connection()
        .execute_batch(
            "CREATE TABLE notes (
                 id INTEGER PRIMARY KEY,
                 body TEXT NOT NULL
             )",
        )
        .expect("schema");
    source
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");
    for id in 0..10i64 {
        source
            .connection()
            .execute(
                "INSERT INTO notes (id, body) VALUES (?1, ?2)",
                (id, format!("note {id}")),
            )
            .expect("insert");
    }

    let snapshot = source.snapshot(&SnapshotLimits::default()).expect("export");
    let bytes = snapshot.encode().expect("encode");
    println!(
        "snapshot: {} rows, {} bytes, base origins {}",
        snapshot.header.rows,
        bytes.len(),
        snapshot.header.base.len()
    );

    let mut target =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([2; 32]))).expect("target");
    target
        .connection()
        .execute_batch(
            "CREATE TABLE notes (
                 id INTEGER PRIMARY KEY,
                 body TEXT NOT NULL
             )",
        )
        .expect("schema");
    target
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");

    let decoded = Snapshot::decode(&bytes, 16 * 1024 * 1024).expect("decode");
    let report = target
        .import_snapshot(&decoded, &SnapshotLimits::default())
        .expect("import");
    println!(
        "imported {} rows into {} tables",
        report.rows, report.tables
    );

    let count: i64 = target
        .connection()
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .expect("count");
    println!(
        "target rows: {count}, local counter: {}",
        target.local_counter().expect("counter")
    );
}
