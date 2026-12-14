use std::collections::VecDeque;

use replicord::{
    Error, Handshake, Message, MessageStream, PeerId, Replica, ReplicaConfig, Role, SyncConfig,
    VersionVector,
};

struct Scripted {
    incoming: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
}

impl Scripted {
    fn new(incoming: Vec<Vec<u8>>) -> Self {
        Self {
            incoming: incoming.into(),
            sent: Vec::new(),
        }
    }
}

impl MessageStream for Scripted {
    fn send_frame(&mut self, frame: &[u8]) -> replicord::Result<()> {
        self.sent.push(frame.to_vec());
        Ok(())
    }

    fn recv_frame(&mut self) -> replicord::Result<Vec<u8>> {
        self.incoming
            .pop_front()
            .ok_or_else(|| Error::Transport("script exhausted".into()))
    }
}

fn replica() -> Replica {
    let mut replica =
        Replica::open_in_memory(ReplicaConfig::new(PeerId::from_bytes([1; 32]))).expect("open");
    replica
        .connection()
        .execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
        .expect("schema");
    replica.register_table("notes").expect("register");
    replica
}

fn hello(protocol_version: u16, fingerprint: [u8; 32]) -> Vec<u8> {
    Message::Hello(Handshake {
        protocol_version,
        peer_id: PeerId::from_bytes([2; 32]),
        schema_fingerprint: fingerprint,
        summary: VersionVector::new(),
    })
    .encode()
    .expect("encode")
}

fn responder_error(frames: Vec<Vec<u8>>) -> Error {
    let mut store = replica();
    let mut stream = Scripted::new(frames);
    replicord::synchronize(
        &mut store,
        &mut stream,
        Role::Responder,
        &SyncConfig::default(),
    )
    .expect_err("must fail")
}

#[test]
fn a_future_protocol_version_is_rejected() {
    let store = replica();
    let pending = hello(99, store.schema_fingerprint());
    let error = responder_error(vec![pending]);
    assert!(
        matches!(error, Error::IncompatibleProtocol { .. }),
        "{error}"
    );
}

#[test]
fn a_different_schema_fingerprint_is_rejected() {
    let pending = hello(1, [9u8; 32]);
    let error = responder_error(vec![pending]);
    assert!(matches!(error, Error::SchemaMismatch { .. }), "{error}");
}

#[test]
fn a_bad_magic_prefix_is_rejected() {
    let store = replica();
    let mut frame = hello(1, store.schema_fingerprint());
    frame[0] = b'X';
    let error = responder_error(vec![frame]);
    assert!(matches!(error, Error::InvalidFrame(_)), "{error}");
}

#[test]
fn a_future_envelope_version_is_rejected() {
    let store = replica();
    let mut frame = hello(1, store.schema_fingerprint());
    frame[4] = 2;
    frame[5] = 0;
    let error = responder_error(vec![frame]);
    assert!(
        matches!(error, Error::IncompatibleProtocol { .. }),
        "{error}"
    );
}

#[test]
fn an_oversized_frame_is_rejected_before_decoding() {
    let store = replica();
    let mut frame = hello(1, store.schema_fingerprint());
    frame.resize(17 * 1024 * 1024, 0);
    let error = responder_error(vec![frame]);
    assert!(matches!(error, Error::FrameTooLarge { .. }), "{error}");
}

#[test]
fn a_stream_that_closes_mid_session_errors_instead_of_hanging() {
    let store = replica();
    let pending = hello(1, store.schema_fingerprint());
    // The handshake passes; the next receive finds the stream closed.
    let error = responder_error(vec![pending]);
    assert!(matches!(error, Error::Transport(_)), "{error}");
}

#[test]
fn a_replica_refuses_to_synchronize_with_itself() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("self.db");
    let id = PeerId::from_bytes([7; 32]);
    let mut a = Replica::open(&path, ReplicaConfig::new(id)).expect("open");
    a.connection()
        .execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
        .expect("schema");
    a.register_table("notes").expect("register");
    let mut b = Replica::open(&path, ReplicaConfig::new(id)).expect("second handle");

    let error = replicord_testing::sync_pair(&mut a, &mut b).expect_err("self sync");
    let self_connection = match error {
        Error::SelfConnection { .. } => true,
        Error::RemoteAbort { code, .. } => code == replicord::AbortCode::Unauthorized,
        _ => false,
    };
    assert!(self_connection, "{error}");
}

/// A peer that answers every batch with an acknowledgement that advances a
/// foreign origin but never acknowledges the operations it receives. The
/// foreign claim is bounded away, so the phase reads as stalled.
struct EndlessPeer {
    peer: PeerId,
    fingerprint: [u8; 32],
    calls: usize,
    fake: PeerId,
    counter: u64,
}

impl MessageStream for EndlessPeer {
    fn send_frame(&mut self, _frame: &[u8]) -> replicord::Result<()> {
        Ok(())
    }

    fn recv_frame(&mut self) -> replicord::Result<Vec<u8>> {
        self.calls += 1;
        let message = match self.calls {
            1 => Message::HelloAck(Handshake {
                protocol_version: 1,
                peer_id: self.peer,
                schema_fingerprint: self.fingerprint,
                summary: VersionVector::new(),
            }),
            2 => Message::Done,
            _ => {
                self.counter += 1;
                let mut summary = VersionVector::new();
                summary.set(self.fake, self.counter);
                Message::Ack(replicord::Ack { applied: summary })
            }
        };
        message.encode()
    }
}

fn initiator_report(stream: &mut EndlessPeer, config: SyncConfig) -> replicord::SyncReport {
    let mut store = replica();
    store
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'x')", [])
        .expect("insert");
    replicord::synchronize(&mut store, stream, Role::Initiator, &config).expect("sync")
}

#[test]
fn a_peer_that_never_accepts_anything_stalls_the_phase() {
    let store = replica();
    let mut stream = EndlessPeer {
        peer: PeerId::from_bytes([2; 32]),
        fingerprint: store.schema_fingerprint(),
        calls: 0,
        fake: PeerId::from_bytes([3; 32]),
        counter: 0,
    };
    let config = SyncConfig {
        max_batches_per_phase: 3,
        ..SyncConfig::default()
    };
    let report = initiator_report(&mut stream, config);
    assert!(report.stalled, "{report:?}");
    assert_eq!(report.batches_sent, 1);
}

#[test]
fn an_acknowledgement_claiming_ops_this_replica_never_produced_is_not_recorded() {
    let store = replica();
    let mut stream = EndlessPeer {
        peer: PeerId::from_bytes([2; 32]),
        fingerprint: store.schema_fingerprint(),
        calls: 0,
        fake: PeerId::from_bytes([3; 32]),
        counter: 0,
    };
    let mut local = replica();
    local
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'x')", [])
        .expect("insert");
    replicord::synchronize(
        &mut local,
        &mut stream,
        Role::Initiator,
        &SyncConfig::default(),
    )
    .expect("sync");
    let local_id = local.peer_id();
    let progress = local
        .peer_progress(stream.peer)
        .expect("progress")
        .expect("recorded");
    assert_eq!(
        progress.get(&local_id),
        0,
        "claimed ops must not be recorded"
    );
    assert_eq!(progress.get(&stream.fake), 0, "foreign claims dropped");
}

#[test]
fn a_regressing_acknowledgement_is_rejected() {
    struct RegressingPeer {
        peer: PeerId,
        fingerprint: [u8; 32],
        calls: usize,
        local: PeerId,
    }
    impl MessageStream for RegressingPeer {
        fn send_frame(&mut self, _frame: &[u8]) -> replicord::Result<()> {
            Ok(())
        }
        fn recv_frame(&mut self) -> replicord::Result<Vec<u8>> {
            self.calls += 1;
            let mut summary = VersionVector::new();
            let message = match self.calls {
                1 => Message::HelloAck(Handshake {
                    protocol_version: 1,
                    peer_id: self.peer,
                    schema_fingerprint: self.fingerprint,
                    summary,
                }),
                2 => Message::Done,
                3 => {
                    summary.set(self.local, 1);
                    Message::Ack(replicord::Ack { applied: summary })
                }
                _ => Message::Ack(replicord::Ack { applied: summary }),
            };
            message.encode()
        }
    }
    let store = replica();
    let mut stream = RegressingPeer {
        peer: PeerId::from_bytes([2; 32]),
        fingerprint: store.schema_fingerprint(),
        calls: 0,
        local: PeerId::from_bytes([1; 32]),
    };
    let mut local = replica();
    local
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (1, 'x')", [])
        .expect("insert");
    local
        .connection()
        .execute("INSERT INTO notes(id, body) VALUES (2, 'y')", [])
        .expect("insert");
    let error = replicord::synchronize(
        &mut local,
        &mut stream,
        Role::Initiator,
        &SyncConfig::default(),
    )
    .expect_err("must fail");
    assert!(
        error.to_string().contains("regressed"),
        "unexpected error: {error}"
    );
}

#[test]
fn an_older_protocol_version_is_rejected_with_both_versions_named() {
    let store = replica();
    let pending = hello(0, store.schema_fingerprint());
    let error = responder_error(vec![pending]);
    match error {
        Error::IncompatibleProtocol { local, remote } => {
            assert_eq!(local, 1);
            assert_eq!(remote, 0);
        }
        other => panic!("unexpected error: {other}"),
    }
}
