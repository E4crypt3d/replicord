#![cfg(feature = "websocket")]

//! End-to-end synchronization over WebSocket, the carrier a Cloudflare Worker
//! or any browser-facing proxy can relay.

use std::path::PathBuf;
use std::time::Duration;

use replicord::websocket::{WebSocketConfig, WebSocketStream};
use replicord::{synchronize, PeerId, Replica, ReplicaConfig, Role, SyncConfig, TablePolicy};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);
"#;

fn open(path: &PathBuf, index: u8) -> Replica {
    let mut replica =
        Replica::open(path, ReplicaConfig::new(PeerId::from_bytes([index; 32]))).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica
        .register_table_with_policy("notes", TablePolicy::report_only())
        .expect("register");
    replica
}

fn dump(replica: &Replica) -> Vec<(i64, String)> {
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

fn ws_config() -> WebSocketConfig {
    WebSocketConfig {
        max_message_bytes: 4 * 1024 * 1024,
        ..WebSocketConfig::default()
    }
}

#[test]
fn two_people_sync_over_websocket_on_loopback_tcp() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut alice = open(&directory.path().join("alice.db"), 1);
    let mut bob = open(&directory.path().join("bob.db"), 2);
    alice
        .connection()
        .execute(
            "INSERT INTO notes (id, body) VALUES (1, 'hello from alice')",
            [],
        )
        .expect("insert");

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let address = listener.local_addr().expect("addr");

    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            let (stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("timeout");
            let mut stream = WebSocketStream::server(stream, &ws_config()).expect("ws server");
            synchronize(
                &mut bob,
                &mut stream,
                Role::Responder,
                &SyncConfig::default(),
            )
        });
        let stream = std::net::TcpStream::connect(address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut stream =
            WebSocketStream::client(stream, "localhost", &ws_config()).expect("ws client");
        synchronize(
            &mut alice,
            &mut stream,
            Role::Initiator,
            &SyncConfig::default(),
        )
        .expect("initiator");
        server.join().expect("server thread").expect("responder");
    });

    assert_eq!(dump(&alice), dump(&bob));
    assert_eq!(dump(&alice), vec![(1, "hello from alice".into())]);
}

#[cfg(unix)]
#[test]
fn websocket_over_a_unix_socket_pair() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut alice = open(&directory.path().join("alice.db"), 3);
    let mut bob = open(&directory.path().join("bob.db"), 4);
    bob.connection()
        .execute("INSERT INTO notes (id, body) VALUES (9, 'from bob')", [])
        .expect("insert");
    let (left, right) = std::os::unix::net::UnixStream::pair().expect("pair");
    let bob_ref = &mut bob;

    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            let mut stream = WebSocketStream::server(right, &ws_config()).expect("ws server");
            synchronize(
                bob_ref,
                &mut stream,
                Role::Responder,
                &SyncConfig::default(),
            )
        });
        let mut stream = WebSocketStream::client(left, "unix", &ws_config()).expect("ws client");
        synchronize(
            &mut alice,
            &mut stream,
            Role::Initiator,
            &SyncConfig::default(),
        )
        .expect("initiator");
        server.join().expect("server thread").expect("responder");
    });

    assert_eq!(dump(&alice), dump(&bob));
}

#[test]
fn a_wrong_path_is_refused_before_synchronization() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let address = listener.local_addr().expect("addr");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let (stream, _) = listener.accept().expect("accept");
            let config = WebSocketConfig {
                path: "/only-here".into(),
                ..ws_config()
            };
            let _ = WebSocketStream::server(stream, &config);
        });
        let stream = std::net::TcpStream::connect(address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let error = WebSocketStream::client(stream, "localhost", &ws_config())
            .expect_err("wrong path must be rejected");
        match error {
            replicord::Error::UnauthorizedPeer { .. } => {}
            other => panic!("unexpected error: {other}"),
        }
    });
}

#[test]
fn authorization_is_checked() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let address = listener.local_addr().expect("addr");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let (stream, _) = listener.accept().expect("accept");
            let config = WebSocketConfig {
                authorization: Some("Bearer secret".into()),
                ..ws_config()
            };
            assert!(WebSocketStream::server(stream, &config).is_err());
        });
        let stream = std::net::TcpStream::connect(address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let error = WebSocketStream::client(stream, "localhost", &ws_config())
            .expect_err("missing authorization must be rejected");
        assert!(matches!(error, replicord::Error::UnauthorizedPeer { .. }));
    });
}
