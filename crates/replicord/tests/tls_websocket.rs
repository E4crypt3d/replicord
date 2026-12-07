#![cfg(all(feature = "tls", feature = "websocket"))]

use replicord::tls::{connect, listen, TlsConfig, TlsCredentials};
use replicord::websocket::{WebSocketConfig, WebSocketStream};
use replicord::{synchronize, PeerId, Replica, ReplicaConfig, Role, SyncConfig};

const SCHEMA: &str = "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL);";

fn replica(id: PeerId) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register");
    replica
}

#[test]
fn sync_over_websocket_inside_mutual_tls() {
    let a_creds = TlsCredentials::generate("a.replicord.test").expect("a credentials");
    let b_creds = TlsCredentials::generate("b.replicord.test").expect("b credentials");
    let a_config = TlsConfig::new(
        a_creds.clone(),
        vec![b_creds.certificate().clone()],
        "b.replicord.test",
    );
    let b_config = TlsConfig::new(
        b_creds.clone(),
        vec![a_creds.certificate().clone()],
        "b.replicord.test",
    );

    let mut a = replica(a_creds.peer_id());
    let mut b = replica(b_creds.peer_id());
    a.connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'wss')", [])
        .expect("insert");

    let listener = listen("127.0.0.1:0", &b_config).expect("listen");
    let address = listener.local_addr().expect("addr");
    let ws = WebSocketConfig {
        path: "/replicord".into(),
        ..WebSocketConfig::default()
    };
    let server_ws = ws.clone();

    std::thread::scope(|scope| {
        let responder = scope.spawn(|| {
            let tls = listener.accept().expect("accept TLS");
            let peer = tls.peer_id();
            let mut stream =
                WebSocketStream::server_with_peer(tls, &server_ws, Some(peer)).expect("ws");
            synchronize(&mut b, &mut stream, Role::Responder, &SyncConfig::default())
        });
        let tls = connect(address, &a_config).expect("TLS connect");
        let peer = tls.peer_id();
        let mut stream =
            WebSocketStream::client_with_peer(tls, "b.replicord.test", &ws, Some(peer))
                .expect("ws");
        assert_eq!(stream.peer_id(), Some(b_creds.peer_id()));
        synchronize(&mut a, &mut stream, Role::Initiator, &SyncConfig::default())
            .expect("initiator");
        responder
            .join()
            .expect("responder thread")
            .expect("responder");
    });

    let body: String = b
        .connection()
        .query_row("SELECT body FROM notes WHERE id = 1", [], |row| row.get(0))
        .expect("row");
    assert_eq!(body, "wss");
}
