use crate::error::{Error, Result};
use crate::id::PeerId;
use crate::op::Op;
use crate::protocol::{Ack, Handshake, Message, OpsBatch, MAX_OPS_PER_MESSAGE, WIRE_VERSION};
use crate::store::{ApplyReport, MessageStream, ReplicaStore};
use crate::vv::VersionVector;

/// Which side opened the connection. Both roles run the same two-phase
/// exchange; the initiator pulls first, then pushes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Opened the connection; pulls first, then pushes.
    Initiator,
    /// Accepted the connection; pushes first, then pulls.
    Responder,
}

/// Resource bounds and batching for one session.
#[derive(Clone, Debug)]
pub struct SyncConfig {
    /// Largest accepted or sent frame.
    pub max_frame_bytes: usize,
    /// Preferred operations per batch; a hard bound still applies.
    pub max_ops_per_batch: usize,
    /// Upper bound on batches in one direction of one session, so a peer that
    /// never applies anything cannot keep a session alive forever.
    pub max_batches_per_phase: usize,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            max_frame_bytes: crate::protocol::DEFAULT_MAX_FRAME_BYTES,
            max_ops_per_batch: crate::protocol::DEFAULT_MAX_OPS_PER_BATCH,
            max_batches_per_phase: 100_000,
        }
    }
}

/// What one session did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Batches sent in either phase.
    pub batches_sent: usize,
    /// Batches received in either phase.
    pub batches_received: usize,
    /// Operations sent.
    pub ops_sent: usize,
    /// Operations received.
    pub ops_received: usize,
    /// Outcome of applying received operations.
    pub apply: ApplyReport,
    /// True when a batch made no progress because the peer is waiting on a
    /// dependency held by somebody else. The remaining operations stay
    /// pending; another sync round resolves them.
    pub stalled: bool,
}

/// Run one synchronization session and return when both peers have exchanged
/// everything the other was missing.
///
/// The peer's acknowledged state is persisted only after the receiver
/// confirmed a durable commit, so a crash between commit and acknowledgement
/// re-sends operations instead of skipping them.
pub fn synchronize(
    store: &mut dyn ReplicaStore,
    stream: &mut dyn MessageStream,
    role: Role,
    config: &SyncConfig,
) -> Result<SyncReport> {
    if config.max_frame_bytes == 0 {
        return Err(Error::InvalidFrame(
            "max_frame_bytes must be greater than zero".into(),
        ));
    }
    match run_session(store, stream, role, config) {
        Ok(report) => Ok(report),
        Err(error) => {
            // Tell the peer why, so it fails fast with the same typed reason
            // instead of blocking on a stream that will not answer.
            let _ = send(stream, &Message::abort(&error), config);
            Err(error)
        }
    }
}

fn run_session(
    store: &mut dyn ReplicaStore,
    stream: &mut dyn MessageStream,
    role: Role,
    config: &SyncConfig,
) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    let local = store.peer_id();
    let fingerprint = store.schema_fingerprint();
    let summary = store.summary()?;
    let local_summary = summary.clone();

    let remote = match role {
        Role::Initiator => {
            send(stream, &Message::hello(local, fingerprint, summary), config)?;
            let ack = match recv(stream, config)? {
                Message::HelloAck(ack) => ack,
                Message::Abort(abort) => return Err(remote_abort(abort)),
                other => return Err(Error::UnexpectedMessage(other.name())),
            };
            check_transport_identity(stream, ack.peer_id)?;
            let remote = negotiate(local, fingerprint, &ack)?;
            store.record_peer_progress(remote, &bounded_progress(&ack.summary, &local_summary))?;
            // Phase 1: pull everything the responder holds that we lack.
            let received = receive_until_done(store, stream, config, &mut report)?;
            report.apply.merge(received);
            // Phase 2: push everything the responder lacks.
            let sent = push(
                store,
                stream,
                remote,
                ack.summary.clone(),
                config,
                &mut report,
            )?;
            report.ops_sent += sent;
            remote
        }
        Role::Responder => {
            let hello = match recv(stream, config)? {
                Message::Hello(hello) => hello,
                Message::Abort(abort) => return Err(remote_abort(abort)),
                other => return Err(Error::UnexpectedMessage(other.name())),
            };
            check_transport_identity(stream, hello.peer_id)?;
            let remote = negotiate(local, fingerprint, &hello)?;
            store
                .record_peer_progress(remote, &bounded_progress(&hello.summary, &local_summary))?;
            send(
                stream,
                &Message::hello_ack(local, fingerprint, store.summary()?),
                config,
            )?;
            // Phase 1: the initiator pulls; we send.
            let sent = push(
                store,
                stream,
                remote,
                hello.summary.clone(),
                config,
                &mut report,
            )?;
            report.ops_sent += sent;
            // Phase 2: the initiator pushes; we receive.
            let received = receive_until_done(store, stream, config, &mut report)?;
            report.apply.merge(received);
            remote
        }
    };

    // Peer progress is recorded from each handshake and each acknowledgement.
    // Recording it again here would be stale: the peer's state after our push
    // is only known from its last ack, which `push` already stored.
    let _ = remote;
    Ok(report)
}

/// Progress a peer can plausibly hold: it cannot have applied more of an
/// origin than this replica has produced. Understating a peer only makes
/// pruning more conservative; overstating it could discard history the peer
/// still needs.
fn bounded_progress(peer: &VersionVector, local: &VersionVector) -> VersionVector {
    let mut bounded = VersionVector::new();
    for (origin, counter) in peer.iter() {
        bounded.set(*origin, (*counter).min(local.get(origin)));
    }
    bounded
}

fn check_transport_identity(stream: &dyn MessageStream, claimed: PeerId) -> Result<()> {
    match stream.authenticated_peer() {
        Some(proven) if proven != claimed => Err(Error::UnauthorizedPeer {
            peer: claimed.to_hex(),
        }),
        _ => Ok(()),
    }
}

fn negotiate(local: PeerId, local_fingerprint: [u8; 32], handshake: &Handshake) -> Result<PeerId> {
    if handshake.protocol_version != WIRE_VERSION {
        return Err(Error::IncompatibleProtocol {
            local: WIRE_VERSION,
            remote: handshake.protocol_version,
        });
    }
    if handshake.peer_id == local {
        return Err(Error::SelfConnection {
            peer: local.to_hex(),
        });
    }
    if handshake.schema_fingerprint != local_fingerprint {
        return Err(Error::SchemaMismatch {
            local: hex32(&local_fingerprint),
            remote: hex32(&handshake.schema_fingerprint),
        });
    }
    Ok(handshake.peer_id)
}

fn push(
    store: &mut dyn ReplicaStore,
    stream: &mut dyn MessageStream,
    remote: PeerId,
    initial_peer_summary: VersionVector,
    config: &SyncConfig,
    report: &mut SyncReport,
) -> Result<usize> {
    // Bound against the current summary, refreshed per batch: an ack may
    // legitimately cover origins this replica learned during the pull phase
    // of the same session, which the session-start summary does not yet hold.
    let mut peer = bounded_progress(&initial_peer_summary, &store.summary()?);
    let mut sent_total = 0usize;
    let mut batches = 0usize;
    loop {
        batches += 1;
        if batches > config.max_batches_per_phase {
            return Err(Error::ResourceLimit(format!(
                "phase exceeded {} batches",
                config.max_batches_per_phase
            )));
        }
        let ops = store.ops_after(
            &peer,
            config.max_ops_per_batch.max(1),
            config.max_frame_bytes,
        )?;
        if ops.is_empty() {
            send(stream, &Message::Done, config)?;
            return Ok(sent_total);
        }
        let ops = fit_frame(ops, config)?;
        let count = ops.len();
        send(stream, &Message::Ops(OpsBatch { ops }), config)?;
        report.batches_sent += 1;
        sent_total += count;

        let ack = match recv(stream, config)? {
            Message::Ack(ack) => ack,
            Message::Abort(abort) => return Err(remote_abort(abort)),
            other => return Err(Error::UnexpectedMessage(other.name())),
        };
        let applied = bounded_progress(&ack.applied, &store.summary()?);
        if !applied.dominates(&peer) {
            return Err(Error::InvalidOperation(
                "peer acknowledgement regressed".into(),
            ));
        }
        store.record_peer_progress(remote, &applied)?;
        if applied == peer {
            // The peer applied nothing from this batch: it is blocked on a
            // dependency that lives on a third replica. Repeating the same
            // batch cannot help, so end the phase and leave it pending.
            report.stalled = true;
            send(stream, &Message::Done, config)?;
            return Ok(sent_total);
        }
        peer = applied;
    }
}

fn receive_until_done(
    store: &mut dyn ReplicaStore,
    stream: &mut dyn MessageStream,
    config: &SyncConfig,
    report: &mut SyncReport,
) -> Result<ApplyReport> {
    let mut total = ApplyReport::default();
    let mut batches = 0usize;
    loop {
        batches += 1;
        if batches > config.max_batches_per_phase {
            return Err(Error::ResourceLimit(format!(
                "phase exceeded {} batches",
                config.max_batches_per_phase
            )));
        }
        match recv(stream, config)? {
            Message::Ops(batch) => {
                report.batches_received += 1;
                report.ops_received += batch.ops.len();
                total.merge(store.apply(&batch.ops)?);
                send(
                    stream,
                    &Message::Ack(Ack {
                        applied: store.summary()?,
                    }),
                    config,
                )?;
            }
            Message::Done => return Ok(total),
            Message::Abort(abort) => return Err(remote_abort(abort)),
            other => return Err(Error::UnexpectedMessage(other.name())),
        }
    }
}

/// Keep a batch under the peer's frame budget and the protocol's hard op cap.
/// A single operation that cannot fit is a typed error, never a silent drop.
fn fit_frame(mut ops: Vec<Op>, config: &SyncConfig) -> Result<Vec<Op>> {
    if ops.len() > MAX_OPS_PER_MESSAGE {
        ops.truncate(MAX_OPS_PER_MESSAGE);
    }
    let budget = config.max_frame_bytes.saturating_sub(64).max(1);
    let mut total = 0usize;
    let mut keep = ops.len();
    for (index, op) in ops.iter().enumerate() {
        total = total.saturating_add(
            op.approximate_size()
                .saturating_add(op.deps.len().saturating_mul(40)),
        );
        if total > budget {
            keep = index;
            break;
        }
    }
    if keep == 0 {
        return Err(Error::FrameTooLarge {
            len: total,
            max: config.max_frame_bytes,
        });
    }
    ops.truncate(keep);
    Ok(ops)
}

fn send(stream: &mut dyn MessageStream, message: &Message, config: &SyncConfig) -> Result<()> {
    let frame = message.encode()?;
    if frame.len() > config.max_frame_bytes {
        return Err(Error::FrameTooLarge {
            len: frame.len(),
            max: config.max_frame_bytes,
        });
    }
    stream.send_frame(&frame)
}

fn recv(stream: &mut dyn MessageStream, config: &SyncConfig) -> Result<Message> {
    let frame = stream.recv_frame()?;
    Message::decode(&frame, config.max_frame_bytes)
}

fn remote_abort(abort: crate::protocol::Abort) -> Error {
    Error::RemoteAbort {
        code: abort.code,
        detail: abort.detail,
    }
}

fn hex32(bytes: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, Op, OpId, SqlValue};

    fn op(counter: u64, deps: usize) -> Op {
        let origin = PeerId::from_bytes([1; 32]);
        let mut dependencies = VersionVector::new();
        for index in 0..deps {
            dependencies.set(PeerId::from_bytes([(index % 250 + 2) as u8; 32]), 1);
        }
        Op {
            id: OpId::new(origin, counter),
            deps: dependencies,
            lamport: counter,
            table: "t".into(),
            pk: vec![SqlValue::Integer(counter as i64)],
            change: Change::Insert {
                row: vec![SqlValue::Integer(counter as i64)],
            },
        }
    }

    #[test]
    fn recorded_progress_cannot_exceed_local_history() {
        let a = PeerId::from_bytes([1; 32]);
        let b = PeerId::from_bytes([2; 32]);
        let mut local = VersionVector::new();
        local.set(a, 5);
        local.set(b, 2);
        let mut claimed = VersionVector::new();
        claimed.set(a, 9);
        claimed.set(b, 1);
        let bounded = bounded_progress(&claimed, &local);
        assert_eq!(bounded.get(&a), 5);
        assert_eq!(bounded.get(&b), 1);
    }

    #[test]
    fn push_bounds_an_ack_that_claims_more_than_this_replica_holds() {
        use std::collections::VecDeque;

        struct RecordingStore {
            recorded: Option<VersionVector>,
        }
        impl ReplicaStore for RecordingStore {
            fn peer_id(&self) -> PeerId {
                PeerId::from_bytes([9; 32])
            }
            fn schema_fingerprint(&self) -> [u8; 32] {
                [0; 32]
            }
            fn summary(&self) -> Result<VersionVector> {
                let mut summary = VersionVector::new();
                summary.set(PeerId::from_bytes([1; 32]), 1);
                Ok(summary)
            }
            fn ops_after(
                &self,
                peer: &VersionVector,
                _limit: usize,
                _max_bytes: usize,
            ) -> Result<Vec<Op>> {
                if peer.get(&PeerId::from_bytes([1; 32])) == 0 {
                    Ok(vec![op(1, 0)])
                } else {
                    Ok(Vec::new())
                }
            }
            fn apply(&mut self, _ops: &[Op]) -> Result<ApplyReport> {
                Ok(ApplyReport::default())
            }
            fn record_peer_progress(
                &mut self,
                _peer: PeerId,
                applied: &VersionVector,
            ) -> Result<()> {
                self.recorded = Some(applied.clone());
                Ok(())
            }
            fn peer_progress(&self, _peer: PeerId) -> Result<Option<VersionVector>> {
                Ok(self.recorded.clone())
            }
        }

        struct QueuedStream {
            incoming: VecDeque<Vec<u8>>,
        }
        impl MessageStream for QueuedStream {
            fn send_frame(&mut self, _frame: &[u8]) -> Result<()> {
                Ok(())
            }
            fn recv_frame(&mut self) -> Result<Vec<u8>> {
                Ok(self.incoming.pop_front().expect("queued ack"))
            }
        }

        let mut claimed = VersionVector::new();
        claimed.set(PeerId::from_bytes([1; 32]), 999);
        claimed.set(PeerId::from_bytes([7; 32]), 999);
        let ack_frame = Message::Ack(Ack { applied: claimed })
            .encode()
            .expect("encode ack");
        let mut store = RecordingStore { recorded: None };
        let mut stream = QueuedStream {
            incoming: VecDeque::from([ack_frame]),
        };
        let mut report = SyncReport::default();
        push(
            &mut store,
            &mut stream,
            PeerId::from_bytes([2; 32]),
            VersionVector::new(),
            &SyncConfig::default(),
            &mut report,
        )
        .expect("push");
        let recorded = store.recorded.expect("progress recorded");
        assert_eq!(recorded.get(&PeerId::from_bytes([1; 32])), 1);
        assert_eq!(recorded.get(&PeerId::from_bytes([7; 32])), 0);
    }

    #[test]
    fn a_zero_frame_budget_is_rejected_before_the_handshake() {
        struct UnusedStream;
        impl MessageStream for UnusedStream {
            fn send_frame(&mut self, _frame: &[u8]) -> Result<()> {
                panic!("must not send")
            }
            fn recv_frame(&mut self) -> Result<Vec<u8>> {
                panic!("must not receive")
            }
        }
        struct UnusedStore;
        impl ReplicaStore for UnusedStore {
            fn peer_id(&self) -> PeerId {
                PeerId::from_bytes([1; 32])
            }
            fn schema_fingerprint(&self) -> [u8; 32] {
                [0; 32]
            }
            fn summary(&self) -> Result<VersionVector> {
                Ok(VersionVector::new())
            }
            fn ops_after(
                &self,
                _peer: &VersionVector,
                _limit: usize,
                _max_bytes: usize,
            ) -> Result<Vec<Op>> {
                Ok(Vec::new())
            }
            fn apply(&mut self, _ops: &[Op]) -> Result<ApplyReport> {
                Ok(ApplyReport::default())
            }
            fn record_peer_progress(
                &mut self,
                _peer: PeerId,
                _applied: &VersionVector,
            ) -> Result<()> {
                Ok(())
            }

            fn peer_progress(&self, _peer: PeerId) -> Result<Option<VersionVector>> {
                Ok(None)
            }
        }
        let config = SyncConfig {
            max_frame_bytes: 0,
            ..SyncConfig::default()
        };
        let error = synchronize(
            &mut UnusedStore,
            &mut UnusedStream,
            Role::Initiator,
            &config,
        )
        .expect_err("zero budget must be rejected");
        assert!(matches!(error, Error::InvalidFrame(_)));
    }

    #[test]
    fn dependency_bytes_count_against_the_frame_budget() {
        let config = SyncConfig {
            max_frame_bytes: 512,
            ..SyncConfig::default()
        };
        let error = fit_frame(vec![op(1, 32)], &config).expect_err("dependencies do not fit");
        assert!(matches!(error, Error::FrameTooLarge { .. }));

        let small = SyncConfig {
            max_frame_bytes: 1 << 20,
            ..SyncConfig::default()
        };
        assert_eq!(
            fit_frame(vec![op(1, 2), op(2, 2)], &small)
                .expect("fits")
                .len(),
            2
        );
    }
}
