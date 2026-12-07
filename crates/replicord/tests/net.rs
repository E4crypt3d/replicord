//! End-to-end synchronization over real sockets, with two independent file
//! databases playing two people.

use std::path::PathBuf;
use std::time::Duration;

use replicord::net::{StreamConfig, TcpListener};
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

fn write(replica: &Replica, id: i64, body: &str) {
    replica
        .connection()
        .execute("INSERT INTO notes (id, body) VALUES (?1, ?2)", (id, body))
        .expect("insert");
}

fn config() -> StreamConfig {
    StreamConfig {
        read_timeout: Some(Duration::from_secs(10)),
        write_timeout: Some(Duration::from_secs(10)),
        ..StreamConfig::default()
    }
}

#[test]
fn two_people_sync_over_loopback_tcp() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut alice = open(&directory.path().join("alice.db"), 1);
    let mut bob = open(&directory.path().join("bob.db"), 2);

    write(&alice, 1, "alice's first note");
    write(&bob, 2, "bob's first note");

    let listener = TcpListener::bind(("127.0.0.1", 0), config()).expect("bind");
    let address = listener.local_addr().expect("addr");

    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut stream = listener.accept().expect("accept");
            synchronize(
                &mut bob,
                &mut stream,
                Role::Responder,
                &SyncConfig::default(),
            )
        });
        let mut stream = replicord::net::connect_tcp(address, &config()).expect("connect");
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
    assert_eq!(dump(&alice).len(), 2);
}

#[cfg(unix)]
#[test]
fn two_people_sync_over_a_unix_socket() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut alice = open(&directory.path().join("alice.db"), 3);
    let mut bob = open(&directory.path().join("bob.db"), 4);
    write(&bob, 7, "written before the tunnel opened");

    let socket = directory.path().join("replicord.sock");
    let listener = replicord::net::UnixListener::bind(&socket, config()).expect("bind");

    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            let mut stream = listener.accept().expect("accept");
            synchronize(
                &mut bob,
                &mut stream,
                Role::Responder,
                &SyncConfig::default(),
            )
        });
        let mut stream = replicord::net::connect_unix(&socket, &config()).expect("connect");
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
    assert_eq!(
        dump(&alice),
        vec![(7, "written before the tunnel opened".into())]
    );
}

#[test]
fn a_zero_frame_limit_is_rejected_before_connecting() {
    let config = StreamConfig {
        max_frame_bytes: 0,
        ..config()
    };
    match replicord::net::connect_tcp(("127.0.0.1", 9), &config) {
        Err(replicord::Error::Transport(message)) => {
            assert!(message.contains("max_frame_bytes"), "{message}")
        }
        Ok(_) => panic!("connected with an invalid limit"),
        Err(other) => panic!("unexpected error: {other}"),
    }
}

#[test]
fn a_tcp_dead_peer_fails_instead_of_hanging() {
    // The listener is dropped before the connection attempt, so connect fails
    // promptly with a transport error rather than blocking forever.
    let listener = TcpListener::bind(("127.0.0.1", 0), config()).expect("bind");
    let address = listener.local_addr().expect("addr");
    drop(listener);
    match replicord::net::connect_tcp(address, &config()) {
        Ok(_) => panic!("connected to a closed listener"),
        // Either refused or a stale connection that the first frame reports.
        Err(replicord::Error::Transport(_)) => {}
        Err(other) => panic!("unexpected error: {other}"),
    }
}
