//! Print `EXPLAIN QUERY PLAN` for the statements on the replication hot paths.
//!
//! This is a maintenance diagnostic: it does not assert anything, because the
//! textual plan is not a stable interface. Run it after changing an index and
//! check that the export and winner queries still use `SEARCH ... USING INDEX`.

use replicord::{PeerId, Replica, ReplicaConfig, TablePolicy, VersionVector};
use rusqlite::Connection;

const SCHEMA: &str = "CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);";

fn show(conn: &Connection, label: &str, sql: &str) {
    let mut statement = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("prepare plan");
    let rows: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(3))
        .expect("plan")
        .collect::<Result<_, _>>()
        .expect("collect");
    println!("{label}:");
    for row in rows {
        println!("  {row}");
    }
}

fn main() {
    let mut replica =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([1; 32]))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", TablePolicy::lww())
        .expect("register");
    for id in 0..1000 {
        replica
            .connection()
            .execute("INSERT INTO notes (id, body) VALUES (?1, 'body')", [id])
            .expect("insert");
    }
    let _ = replica
        .ops_after(&VersionVector::new(), 100, 1 << 20)
        .expect("export");

    let conn = replica.connection();
    show(
        conn,
        "export by origin and counter",
        "SELECT counter FROM _replicord_ops
         WHERE origin_id = x'00' AND counter > 0 AND counter <= 100
         ORDER BY counter LIMIT 100",
    );
    show(
        conn,
        "presence winner",
        "SELECT lamport FROM _replicord_ops
         WHERE table_name = 'notes' AND pk = x'00' AND kind IN (1, 3)
         ORDER BY lamport DESC, origin_id DESC, counter DESC LIMIT 1",
    );
    show(
        conn,
        "column winner",
        "SELECT lamport FROM _replicord_ops
         WHERE table_name = 'notes' AND pk = x'00'
           AND (kind = 1 OR (kind = 2 AND column_name = 'body'))
         ORDER BY lamport DESC, origin_id DESC, counter DESC LIMIT 1",
    );
    show(
        conn,
        "operation dependencies by origin",
        "SELECT dep_origin, dep_counter FROM _replicord_op_deps
         WHERE origin_id = x'00' AND counter > 0 AND counter <= 100",
    );
    show(
        conn,
        "pending usage",
        "SELECT count(*), COALESCE(SUM(length(op)), 0) FROM _replicord_pending",
    );
    show(
        conn,
        "conflicts, newest first",
        "SELECT table_name, pk FROM _replicord_conflicts ORDER BY id DESC LIMIT 50",
    );

    let mut report_only =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([2; 32]))).expect("open");
    report_only
        .connection()
        .execute_batch(SCHEMA)
        .expect("schema");
    report_only
        .register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");
    for id in 0..1000 {
        report_only
            .connection()
            .execute("INSERT INTO notes (id, body) VALUES (?1, 'body')", [id])
            .expect("insert");
    }
    let conn = report_only.connection();
    show(
        conn,
        "report-only presence winner",
        "SELECT lamport FROM _replicord_ops
         WHERE table_name = 'notes' AND pk = x'00' AND kind IN (1, 3)
         ORDER BY lamport DESC, origin_id DESC, counter DESC LIMIT 1",
    );
    show(
        conn,
        "report-only column winner",
        "SELECT lamport FROM _replicord_ops
         WHERE table_name = 'notes' AND pk = x'00'
           AND (kind = 1 OR (kind = 2 AND column_name = 'body'))
         ORDER BY lamport DESC, origin_id DESC, counter DESC LIMIT 1",
    );
}
