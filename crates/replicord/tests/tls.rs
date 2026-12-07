#![cfg(feature = "tls")]

use replicord::tls::{connect, listen, peer_id_for_certificate, TlsConfig, TlsCredentials};
use replicord::{PeerId, Replica, ReplicaConfig, Role, SyncConfig};

const SCHEMA: &str = r#"
CREATE TABLE notes (
    id   INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);
"#;

fn replica(id: PeerId) -> Replica {
    let mut replica = Replica::open_in_memory(ReplicaConfig::new(id)).expect("open");
    replica.connection().execute_batch(SCHEMA).expect("schema");
    replica.register_table("notes").expect("register");
    replica
}

#[test]
fn peers_synchronize_over_mutual_tls() {
    let a_creds = TlsCredentials::generate("a.replicord.test").expect("a credentials");
    let b_creds = TlsCredentials::generate("b.replicord.test").expect("b credentials");
    assert_eq!(
        peer_id_for_certificate(a_creds.certificate()),
        a_creds.peer_id()
    );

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
        .execute("INSERT INTO notes(id, body) VALUES (1, 'over tls')", [])
        .expect("insert");

    let listener = listen("127.0.0.1:0", &b_config).expect("listen");
    let address = listener.local_addr().expect("addr");

    let outcome = std::thread::scope(|scope| {
        let responder = scope.spawn(|| {
            let mut stream = listener.accept().expect("accept");
            assert_eq!(stream.peer_id(), Some(a_creds.peer_id()));
            replicord::synchronize(&mut b, &mut stream, Role::Responder, &SyncConfig::default())
        });
        let mut stream = connect(address, &a_config).expect("connect");
        assert_eq!(stream.peer_id(), Some(b_creds.peer_id()));
        let initiator =
            replicord::synchronize(&mut a, &mut stream, Role::Initiator, &SyncConfig::default());
        (initiator, responder.join().expect("responder"))
    });

    assert!(outcome.0.is_ok(), "{:?}", outcome.0.err());
    assert!(outcome.1.is_ok(), "{:?}", outcome.1.err());
    let body: String = b
        .connection()
        .query_row("SELECT body FROM notes WHERE id = 1", [], |row| row.get(0))
        .expect("row");
    assert_eq!(body, "over tls");
}

#[test]
fn a_client_certificate_outside_the_pinned_set_is_rejected() {
    let good = TlsCredentials::generate("good.replicord.test").expect("good");
    let intruder = TlsCredentials::generate("intruder.replicord.test").expect("intruder");
    let server_config = TlsConfig::new(
        good.clone(),
        vec![good.certificate().clone()],
        "good.replicord.test",
    );
    // The intruder can verify the server but is not trusted by it.
    let client_config = TlsConfig::new(
        intruder,
        vec![good.certificate().clone()],
        "good.replicord.test",
    );

    let listener = listen("127.0.0.1:0", &server_config).expect("listen");
    let address = listener.local_addr().expect("addr");
    let accepted = std::thread::scope(|scope| {
        let server = scope.spawn(|| listener.accept().map(|_| ()));
        let client = connect(address, &client_config).map(|_| ());
        (server.join().expect("server"), client)
    });
    assert!(
        accepted.0.is_err(),
        "server accepted an untrusted client certificate"
    );
}

#[test]
fn a_server_certificate_outside_the_pinned_set_is_rejected() {
    let good = TlsCredentials::generate("good.replicord.test").expect("good");
    let other = TlsCredentials::generate("other.replicord.test").expect("other");
    let server_config = TlsConfig::new(
        good.clone(),
        vec![good.certificate().clone()],
        "good.replicord.test",
    );
    // The client uses the right certificate for itself but pins a different
    // server certificate.
    let client_config = TlsConfig::new(
        good.clone(),
        vec![other.certificate().clone()],
        "good.replicord.test",
    );

    let listener = listen("127.0.0.1:0", &server_config).expect("listen");
    let address = listener.local_addr().expect("addr");
    let outcome = std::thread::scope(|scope| {
        let server = scope.spawn(|| listener.accept().map(|_| ()));
        let client = connect(address, &client_config);
        (server.join().expect("server"), client)
    });
    assert!(
        outcome.1.is_err(),
        "client accepted a server certificate it did not pin"
    );
    drop(outcome.0);
}

#[test]
fn the_protocol_identity_must_match_the_certificate() {
    let a_creds = TlsCredentials::generate("a.replicord.test").expect("a");
    let b_creds = TlsCredentials::generate("b.replicord.test").expect("b");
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

    // The replica claims an identity the certificate does not prove.
    let mut a = replica(PeerId::from_bytes([9; 32]));
    let mut b = replica(b_creds.peer_id());

    let listener = listen("127.0.0.1:0", &b_config).expect("listen");
    let address = listener.local_addr().expect("addr");
    let outcome = std::thread::scope(|scope| {
        let responder = scope.spawn(|| {
            let mut stream = listener.accept().expect("accept");
            replicord::synchronize(&mut b, &mut stream, Role::Responder, &SyncConfig::default())
        });
        let mut stream = connect(address, &a_config).expect("connect");
        let initiator =
            replicord::synchronize(&mut a, &mut stream, Role::Initiator, &SyncConfig::default());
        (initiator, responder.join().expect("responder"))
    });
    let mismatch = match &outcome.1 {
        Err(replicord::Error::UnauthorizedPeer { .. }) => true,
        Err(replicord::Error::RemoteAbort { code, .. }) => {
            *code == replicord::AbortCode::Unauthorized
        }
        _ => false,
    };
    assert!(mismatch, "responder outcome: {:?}", outcome.1);
}

#[test]
fn an_expired_server_certificate_is_rejected() {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).expect("key");
    let mut params =
        rcgen::CertificateParams::new(vec!["expired.replicord.test".to_owned()]).expect("params");
    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
    params.not_after = rcgen::date_time_ymd(2021, 1, 1);
    let certificate = params.self_signed(&key).expect("certificate");
    let expired = TlsCredentials::from_der(certificate.der().to_vec(), key.serialize_der())
        .expect("expired credentials");
    let client = TlsCredentials::generate("client.replicord.test").expect("client");

    let server_config = TlsConfig::new(
        expired.clone(),
        vec![client.certificate().clone()],
        "expired.replicord.test",
    );
    let client_config = TlsConfig::new(
        client.clone(),
        vec![expired.certificate().clone()],
        "expired.replicord.test",
    );

    let listener = listen("127.0.0.1:0", &server_config).expect("listen");
    let address = listener.local_addr().expect("addr");
    let (accepted, connected) = std::thread::scope(|scope| {
        let server = scope.spawn(|| listener.accept().map(|_| ()));
        let client = connect(address, &client_config).map(|_| ());
        (server.join().expect("server"), client)
    });
    assert!(connected.is_err(), "client accepted an expired certificate");
    assert!(
        accepted.is_err(),
        "server completed a session with an expired certificate"
    );
}
