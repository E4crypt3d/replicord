//! Cross-process replication: a child process owns one replica, opens a TCP
//! connection, synchronizes, and exits. The parent owns the other replica.
//! This exercises process boundaries, not just threads in one test binary.

use std::path::PathBuf;
use std::time::Duration;

use replicord::net::{StreamConfig, TcpListener};
use replicord::{synchronize, PeerId, Replica, ReplicaConfig, Role, SyncConfig, TablePolicy};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);";

fn open(path: &PathBuf, id: u8) -> Replica {
    let mut replica =
        Replica::open(path, ReplicaConfig::new(PeerId::from_bytes([id; 32]))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");
    replica
}

fn rows(replica: &Replica) -> Vec<(i64, String)> {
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

fn config() -> StreamConfig {
    StreamConfig {
        read_timeout: Some(Duration::from_secs(10)),
        write_timeout: Some(Duration::from_secs(10)),
        ..StreamConfig::default()
    }
}

#[test]
fn tcp_client_child() {
    let Ok(path) = std::env::var("REPLICORD_CHILD_DB") else {
        return;
    };
    let address = std::env::var("REPLICORD_CHILD_ADDR").expect("address");
    let mut replica = open(&PathBuf::from(path), 1);
    replica
        .connection()
        .execute("INSERT INTO notes (id, body) VALUES (1, 'from child')", [])
        .expect("child insert");
    let mut stream = replicord::net::connect_tcp(address.as_str(), &config()).expect("connect");
    synchronize(
        &mut replica,
        &mut stream,
        Role::Initiator,
        &SyncConfig::default(),
    )
    .expect("child sync");
}

#[test]
fn two_processes_synchronize_over_tcp() {
    let directory = tempfile::tempdir().expect("tempdir");
    let parent_path = directory.path().join("parent.db");
    let child_path = directory.path().join("child.db");
    let mut parent = open(&parent_path, 2);
    parent
        .connection()
        .execute("INSERT INTO notes (id, body) VALUES (2, 'from parent')", [])
        .expect("parent insert");

    let listener = TcpListener::bind(("127.0.0.1", 0), config()).expect("bind");
    let address = listener.local_addr().expect("addr").to_string();
    let child = std::process::Command::new(std::env::current_exe().expect("binary"))
        .args(["--exact", "tcp_client_child", "--nocapture"])
        .env("REPLICORD_CHILD_DB", &child_path)
        .env("REPLICORD_CHILD_ADDR", &address)
        .spawn()
        .expect("spawn child");

    let mut stream = listener.accept().expect("accept");
    synchronize(
        &mut parent,
        &mut stream,
        Role::Responder,
        &SyncConfig::default(),
    )
    .expect("parent sync");
    drop(stream);
    let status = child.wait_with_output().expect("wait child");
    assert!(
        status.status.success(),
        "child failed: {}{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    assert_eq!(rows(&parent).len(), 2);
    let child_replica = open(&child_path, 1);
    assert_eq!(rows(&parent), rows(&child_replica));
}
