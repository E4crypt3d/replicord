//! SQLite failure injection: disk full, write lock, and a read-only
//! connection. These are the closest local equivalents to a full disk, a
//! concurrent writer, and a read-only filesystem.

use std::time::Duration;

use replicord::{PeerId, Replica, ReplicaConfig, TablePolicy};

fn open_in_memory(byte: u8) -> Replica {
    let mut replica =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([byte; 32]))).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)")
        .expect("schema");
    replica
        .register_table_with_policy("items", TablePolicy::report_only())
        .expect("register");
    replica
}

fn count(replica: &Replica) -> i64 {
    replica
        .connection()
        .query_row("SELECT count(*) FROM items", [], |row| row.get(0))
        .expect("count")
}

#[test]
fn a_full_database_rolls_back_and_recovers_after_space_is_freed() {
    let replica = open_in_memory(1);
    replica
        .connection()
        .execute(
            "INSERT INTO items (id, payload) VALUES (1, zeroblob(0))",
            [],
        )
        .expect("seed");
    let pages: i64 = replica
        .connection()
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .expect("page count");
    replica
        .connection()
        .execute_batch(&format!("PRAGMA max_page_count = {pages}"))
        .expect("limit pages");
    let before = count(&replica);
    let counter = replica.local_counter().expect("counter");

    let error = replica
        .connection()
        .execute(
            "INSERT INTO items (id, payload) VALUES (2, zeroblob(200000))",
            [],
        )
        .expect_err("the database cannot grow");
    assert!(error.to_string().to_lowercase().contains("full"), "{error}");
    assert_eq!(count(&replica), before);
    assert_eq!(replica.local_counter().expect("counter"), counter);

    replica
        .connection()
        .execute_batch("PRAGMA max_page_count = 100000")
        .expect("raise limit");
    replica
        .connection()
        .execute(
            "INSERT INTO items (id, payload) VALUES (3, zeroblob(200000))",
            [],
        )
        .expect("insert after space is available");
    assert_eq!(count(&replica), before + 1);
}

#[test]
fn a_write_lock_times_out_without_corrupting_state() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("locked.db");
    let config = ReplicaConfig {
        busy_timeout: Duration::from_millis(100),
        ..ReplicaConfig::new(PeerId::from_bytes([2; 32]))
    };
    let mut replica = Replica::open(&path, config).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)")
        .expect("schema");
    replica
        .register_table_with_policy("items", TablePolicy::report_only())
        .expect("register");

    let blocker = rusqlite::Connection::open(&path).expect("blocker");
    blocker.execute_batch("BEGIN IMMEDIATE").expect("lock");
    let error = replica
        .connection()
        .execute("INSERT INTO items (id, payload) VALUES (1, x'00')", [])
        .expect_err("writer is locked out");
    assert!(
        error.to_string().to_lowercase().contains("locked"),
        "{error}"
    );
    assert_eq!(count(&replica), 0);
    blocker.execute_batch("ROLLBACK").expect("unlock");

    replica
        .connection()
        .execute("INSERT INTO items (id, payload) VALUES (1, x'00')", [])
        .expect("insert after unlock");
    assert_eq!(count(&replica), 1);
}

#[test]
fn a_read_only_connection_rejects_writes_cleanly() {
    let replica = open_in_memory(3);
    replica
        .connection()
        .execute_batch("PRAGMA query_only = ON")
        .expect("read only");
    let error = replica
        .connection()
        .execute("INSERT INTO items (id, payload) VALUES (1, x'00')", [])
        .expect_err("read-only connection");
    assert!(
        error.to_string().to_lowercase().contains("readonly"),
        "{error}"
    );
    replica
        .connection()
        .execute_batch("PRAGMA query_only = OFF")
        .expect("writable");
    replica
        .connection()
        .execute("INSERT INTO items (id, payload) VALUES (1, x'00')", [])
        .expect("insert after re-enabling writes");
    assert_eq!(replica.local_counter().expect("counter"), 1);
}
