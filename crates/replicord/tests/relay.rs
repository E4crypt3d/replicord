//! A byte-preserving TCP relay between two replicas. This is the same shape as
//! a Cloudflare Worker, `socat`, WireGuard, or a TCP tunnel: it forwards bytes
//! and never parses Replicord frames.

use std::io::{Read, Write};
use std::net::{TcpListener as StdListener, TcpStream as StdStream};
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

fn insert(replica: &Replica, id: i64, body: &str) {
    replica
        .connection()
        .execute("INSERT INTO notes (id, body) VALUES (?1, ?2)", (id, body))
        .expect("insert");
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
fn two_replicas_sync_through_a_byte_preserving_relay() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut alice = open(&directory.path().join("alice.db"), 1);
    let mut bob = open(&directory.path().join("bob.db"), 2);
    insert(&alice, 1, "through a relay");
    insert(&bob, 2, "from bob");

    let origin = TcpListener::bind(("127.0.0.1", 0), config()).expect("origin");
    let origin_address = origin.local_addr().expect("origin addr");
    let relay = StdListener::bind(("127.0.0.1", 0)).expect("relay");
    let relay_address = relay.local_addr().expect("relay addr");

    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut stream = origin.accept().expect("accept origin");
            synchronize(
                &mut bob,
                &mut stream,
                Role::Responder,
                &SyncConfig::default(),
            )
        });
        let forwarder = scope.spawn(|| {
            let (client, _) = relay.accept().expect("accept relay");
            let upstream = StdStream::connect(origin_address).expect("connect origin");
            client
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("client timeout");
            upstream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("upstream timeout");
            let mut client_read = client.try_clone().expect("clone client");
            let mut upstream_write = upstream.try_clone().expect("clone upstream");
            let to_origin = std::thread::spawn(move || {
                let mut buffer = [0u8; 16 * 1024];
                loop {
                    let read = match client_read.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(read) => read,
                        Err(_) => break,
                    };
                    if upstream_write.write_all(&buffer[..read]).is_err() {
                        break;
                    }
                }
                let _ = upstream_write.shutdown(std::net::Shutdown::Write);
            });
            let mut client_write = client;
            let mut upstream_read = upstream;
            let mut buffer = [0u8; 16 * 1024];
            loop {
                let read = match upstream_read.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(_) => break,
                };
                if client_write.write_all(&buffer[..read]).is_err() {
                    break;
                }
            }
            let _ = client_write.shutdown(std::net::Shutdown::Write);
            to_origin.join().expect("relay thread");
        });

        let mut stream =
            replicord::net::connect_tcp(relay_address, &config()).expect("connect relay");
        let result = synchronize(
            &mut alice,
            &mut stream,
            Role::Initiator,
            &SyncConfig::default(),
        );
        assert!(result.is_ok(), "{:?}", result.err());
        assert!(server.join().expect("server").is_ok());
        forwarder.join().expect("forwarder");
    });

    assert_eq!(rows(&alice), rows(&bob));
    assert_eq!(rows(&alice).len(), 2);
}
