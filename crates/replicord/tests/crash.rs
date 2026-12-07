//! Abrupt process death, not simulated power loss. The child is killed with
//! `SIGKILL` while a write is uncommitted or immediately after a commit; the
//! parent then reopens the database and checks what SQLite recovered.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use replicord::{PeerId, Replica, ReplicaConfig, TablePolicy};

const PEER: u8 = 21;

fn open(path: &Path) -> Replica {
    let mut replica =
        Replica::open(path, ReplicaConfig::new(PeerId::from_bytes([PEER; 32]))).expect("open");
    replica
        .connection()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, body TEXT NOT NULL)",
        )
        .expect("schema");
    replica
        .register_table_with_policy("items", TablePolicy::report_only())
        .expect("register");
    replica
}

fn child(command: &str, path: &Path, ready: &Path) {
    let replica = open(path);
    match command {
        "uncommitted" => {
            replica
                .connection()
                .execute_batch("BEGIN IMMEDIATE")
                .expect("begin");
            replica
                .connection()
                .execute("INSERT INTO items (id, body) VALUES (1, 'uncommitted')", [])
                .expect("insert");
        }
        "committed" => {
            replica
                .connection()
                .execute("INSERT INTO items (id, body) VALUES (1, 'committed')", [])
                .expect("insert");
        }
        other => panic!("unknown child command {other}"),
    }
    std::fs::write(ready, b"ready").expect("ready marker");
    std::thread::sleep(Duration::from_secs(60));
}

/// Child entry point. Inert unless `REPLICORD_CRASH_DB` is set.
#[test]
fn crash_child() {
    let Ok(path) = std::env::var("REPLICORD_CRASH_DB") else {
        return;
    };
    let ready = std::env::var("REPLICORD_CRASH_READY").expect("ready path");
    let command = std::env::var("REPLICORD_CRASH_COMMAND").expect("command");
    child(&command, Path::new(&path), Path::new(&ready));
}

fn run_and_kill(command: &str) -> (PathBuf, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("crash.db");
    let ready = directory.path().join("ready");
    {
        let replica = open(&path);
        drop(replica);
    }
    let mut process = std::process::Command::new(std::env::current_exe().expect("binary"))
        .args(["--exact", "crash_child", "--nocapture"])
        .env("REPLICORD_CRASH_DB", &path)
        .env("REPLICORD_CRASH_READY", &ready)
        .env("REPLICORD_CRASH_COMMAND", command)
        .spawn()
        .expect("spawn child");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "child did not reach the marker");
        std::thread::sleep(Duration::from_millis(5));
    }
    process.kill().expect("kill child");
    let status = process.wait().expect("wait");
    assert!(!status.success(), "child exited before being killed");
    (path, directory)
}

#[test]
fn an_uncommitted_write_is_rolled_back_after_process_death() {
    let (path, _directory) = run_and_kill("uncommitted");
    let replica = open(&path);
    let rows: i64 = replica
        .connection()
        .query_row("SELECT count(*) FROM items", [], |row| row.get(0))
        .expect("count");
    let log: i64 = replica
        .connection()
        .query_row("SELECT count(*) FROM _replicord_ops", [], |row| row.get(0))
        .expect("log");
    assert_eq!(rows, 0, "an uncommitted row survived process death");
    assert_eq!(log, 0, "an uncommitted operation survived process death");
    assert_eq!(replica.local_counter().expect("counter"), 0);
}

#[test]
fn a_committed_write_survives_process_death() {
    let (path, _directory) = run_and_kill("committed");
    let replica = open(&path);
    let body: String = replica
        .connection()
        .query_row("SELECT body FROM items WHERE id = 1", [], |row| row.get(0))
        .expect("row");
    assert_eq!(body, "committed");
    let log: i64 = replica
        .connection()
        .query_row("SELECT count(*) FROM _replicord_ops", [], |row| row.get(0))
        .expect("log");
    assert_eq!(log, 1);
    assert_eq!(replica.local_counter().expect("counter"), 1);
}
