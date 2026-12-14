//! Local performance measurement. No numbers are asserted here; run it and
//! record the output with the hardware and command in `docs/performance.md`.

use std::time::Instant;

use replicord::{
    Change, Op, OpId, PeerId, Replica, ReplicaConfig, SqlValue, TablePolicy, VersionVector,
};
use rusqlite::Connection;

const ROWS: usize = 20_000;

fn peer(byte: u8) -> PeerId {
    PeerId::from_bytes([byte; 32])
}

const SCHEMA: &str = r#"
CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL,
    done INTEGER NOT NULL DEFAULT 0
);
"#;

fn open(id: u8) -> Replica {
    open_with(id, TablePolicy::report_only())
}

fn open_with(id: u8, policy: TablePolicy) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer(id))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", policy)
        .expect("register");
    replica
}

fn baseline_inserts() -> f64 {
    let conn = Connection::open_in_memory().expect("sqlite");
    conn.execute_batch(SCHEMA).expect("schema");
    let started = Instant::now();
    conn.execute_batch("BEGIN").expect("begin");
    for id in 0..ROWS {
        conn.execute(
            "INSERT INTO notes(id, body) VALUES (?1, ?2)",
            rusqlite::params![id as i64, "body"],
        )
        .expect("insert");
    }
    conn.execute_batch("COMMIT").expect("commit");
    started.elapsed().as_secs_f64()
}

fn captured_inserts() -> f64 {
    let replica = open(1);
    let started = Instant::now();
    replica.connection().execute_batch("BEGIN").expect("begin");
    for id in 0..ROWS {
        replica
            .connection()
            .execute(
                "INSERT INTO notes(id, body) VALUES (?1, ?2)",
                rusqlite::params![id as i64, "body"],
            )
            .expect("insert");
    }
    replica
        .connection()
        .execute_batch("COMMIT")
        .expect("commit");
    started.elapsed().as_secs_f64()
}

/// Capture cost as the number of known origins grows. Every captured
/// operation stores one dependency row per origin with applied work, so this
/// measures the design's per-write dependency footprint.
fn captured_with_origins(origins: usize) -> f64 {
    let replica = open(1);
    for index in 0..origins {
        let origin = peer((index + 2) as u8);
        let id = -(index as i64) - 1;
        let op = Op {
            id: OpId::new(origin, 1),
            deps: VersionVector::new(),
            lamport: 1,
            table: "notes".into(),
            pk: vec![SqlValue::Integer(id)],
            change: Change::Insert {
                row: vec![
                    SqlValue::Integer(id),
                    SqlValue::Text("remote".into()),
                    SqlValue::Integer(0),
                ],
            },
        };
        replica.apply_ops(&[op]).expect("seed origin");
    }
    let rows = 2_000;
    let started = Instant::now();
    replica.connection().execute_batch("BEGIN").expect("begin");
    for id in 0..rows {
        replica
            .connection()
            .execute(
                "INSERT INTO notes(id, body) VALUES (?1, ?2)",
                rusqlite::params![id as i64, "body"],
            )
            .expect("insert");
    }
    replica
        .connection()
        .execute_batch("COMMIT")
        .expect("commit");
    rows as f64 / started.elapsed().as_secs_f64()
}

fn main() {
    let baseline = baseline_inserts();
    let captured = captured_inserts();
    println!(
        "baseline insert: {ROWS} rows in {baseline:.3}s ({:.0} rows/s)",
        ROWS as f64 / baseline
    );
    println!(
        "captured insert: {ROWS} rows in {captured:.3}s ({:.0} rows/s, {:.2}x baseline)",
        ROWS as f64 / captured,
        captured / baseline
    );

    let source = open(1);
    let target = open(2);
    source.connection().execute_batch("BEGIN").expect("begin");
    for id in 0..ROWS {
        source
            .connection()
            .execute(
                "INSERT INTO notes(id, body) VALUES (?1, ?2)",
                rusqlite::params![id as i64, "body"],
            )
            .expect("insert");
    }
    source.connection().execute_batch("COMMIT").expect("commit");

    let export_started = Instant::now();
    let exported = source
        .ops_after(&VersionVector::new(), ROWS, usize::MAX)
        .expect("export");
    let export_time = export_started.elapsed().as_secs_f64();
    println!(
        "export: {} ops in {export_time:.3}s ({:.0} ops/s)",
        exported.len(),
        exported.len() as f64 / export_time
    );

    let apply_started = Instant::now();
    for batch in exported.chunks(512) {
        target.apply_ops(batch).expect("apply");
    }
    let apply_time = apply_started.elapsed().as_secs_f64();
    println!(
        "apply: {} ops in {apply_time:.3}s ({:.0} ops/s)",
        exported.len(),
        exported.len() as f64 / apply_time
    );

    for origins in [1usize, 5, 20] {
        let rate = captured_with_origins(origins);
        println!("captured insert with {origins} known origins: {rate:.0} rows/s");
    }

    let lww_source = open_with(3, TablePolicy::lww());
    lww_source
        .connection()
        .execute_batch("BEGIN")
        .expect("begin");
    for id in 0..ROWS {
        lww_source
            .connection()
            .execute(
                "INSERT INTO notes(id, body) VALUES (?1, ?2)",
                rusqlite::params![id as i64, "body"],
            )
            .expect("insert");
    }
    lww_source
        .connection()
        .execute_batch("COMMIT")
        .expect("commit");
    let lww_target = open_with(4, TablePolicy::lww());
    let lww_ops = lww_source
        .ops_after(&VersionVector::new(), ROWS, usize::MAX)
        .expect("export");
    let lww_started = Instant::now();
    for batch in lww_ops.chunks(512) {
        lww_target.apply_ops(batch).expect("apply");
    }
    let lww_time = lww_started.elapsed().as_secs_f64();
    println!(
        "apply LWW: {} ops in {lww_time:.3}s ({:.0} ops/s)",
        lww_ops.len(),
        lww_ops.len() as f64 / lww_time
    );

    let synced: i64 = target
        .connection()
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .expect("count");
    assert_eq!(synced as usize, ROWS);

    let update_rows = 1_000usize;
    let update_source = open_with(5, TablePolicy::report_only());
    update_source
        .connection()
        .execute_batch("BEGIN")
        .expect("begin");
    for id in 0..update_rows {
        update_source
            .connection()
            .execute(
                "INSERT INTO notes(id, body) VALUES (?1, ?2)",
                rusqlite::params![id as i64, "body"],
            )
            .expect("insert");
    }
    update_source
        .connection()
        .execute_batch("COMMIT")
        .expect("commit");
    update_source
        .connection()
        .execute_batch("BEGIN")
        .expect("begin");
    for id in 0..update_rows {
        update_source
            .connection()
            .execute(
                "UPDATE notes SET body = 'updated-body', done = 1 WHERE id = ?1",
                [id as i64],
            )
            .expect("update");
    }
    update_source
        .connection()
        .execute_batch("COMMIT")
        .expect("commit");
    let exported_updates = update_source
        .ops_after(&VersionVector::new(), update_rows * 3, usize::MAX)
        .expect("export");
    assert_eq!(exported_updates.len(), update_rows * 3);
    let (update_insert_ops, update_ops) = exported_updates.split_at(update_rows);
    assert_eq!(update_ops.len(), update_rows * 2);

    let update_target = open_with(6, TablePolicy::report_only());
    for batch in update_insert_ops.chunks(512) {
        update_target.apply_ops(batch).expect("apply inserts");
    }
    let update_started = Instant::now();
    for batch in update_ops.chunks(512) {
        update_target.apply_ops(batch).expect("apply updates");
    }
    let update_time = update_started.elapsed().as_secs_f64();
    println!(
        "apply report-only updates: {} ops in {update_time:.3}s ({:.0} ops/s, {:.1} us/op)",
        update_ops.len(),
        update_ops.len() as f64 / update_time,
        update_time * 1_000_000.0 / update_ops.len() as f64
    );
    let updated: i64 = update_target
        .connection()
        .query_row(
            "SELECT count(*) FROM notes WHERE body = 'updated-body' AND done = 1",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(updated as usize, update_rows);
}
