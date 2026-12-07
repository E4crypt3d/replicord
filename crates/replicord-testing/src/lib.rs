//! In-memory transport and test harness for Replicord.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

use std::sync::mpsc::{self, Receiver, Sender};

use replicord_core::{Error, MessageStream, Result as CoreResult, SyncConfig, SyncReport};
use replicord_sqlite::{synchronize, Replica, Role};

/// A pair of connected in-memory streams.
pub fn memory_pair() -> (MemoryStream, MemoryStream) {
    let (a_to_b_tx, a_to_b_rx) = mpsc::channel();
    let (b_to_a_tx, b_to_a_rx) = mpsc::channel();
    (
        MemoryStream {
            tx: a_to_b_tx,
            rx: b_to_a_rx,
        },
        MemoryStream {
            tx: b_to_a_tx,
            rx: a_to_b_rx,
        },
    )
}

/// A connected, lossless, in-order duplex over channels.
pub struct MemoryStream {
    tx: Sender<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
}

impl MessageStream for MemoryStream {
    fn send_frame(&mut self, frame: &[u8]) -> CoreResult<()> {
        self.tx
            .send(frame.to_vec())
            .map_err(|_| Error::Transport("peer is gone".into()))
    }

    fn recv_frame(&mut self) -> CoreResult<Vec<u8>> {
        self.rx
            .recv()
            .map_err(|_| Error::Transport("peer is gone".into()))
    }
}

/// Wraps a stream and fails one chosen send, simulating a crash after the
/// local commit but before the acknowledgement reaches the peer.
pub struct FailingSendStream<S> {
    inner: S,
    fail_after: Option<usize>,
    sends: usize,
}

impl<S> FailingSendStream<S> {
    /// `fail_after` is the zero-based index of the send to fail.
    pub fn new(inner: S, fail_after: usize) -> Self {
        Self {
            inner,
            fail_after: Some(fail_after),
            sends: 0,
        }
    }
}

impl<S: MessageStream> MessageStream for FailingSendStream<S> {
    fn send_frame(&mut self, frame: &[u8]) -> CoreResult<()> {
        let index = self.sends;
        self.sends += 1;
        if self.fail_after == Some(index) {
            return Err(Error::Transport("simulated crash before ack".into()));
        }
        self.inner.send_frame(frame)
    }

    fn recv_frame(&mut self) -> CoreResult<Vec<u8>> {
        self.inner.recv_frame()
    }
}

/// Run one full synchronization between two stores in the calling thread's
/// scope, returning the combined report.
pub fn sync_pair(a: &mut Replica, b: &mut Replica) -> CoreResult<SyncReport> {
    sync_pair_with(a, b, SyncConfig::default())
}

/// Run one full synchronization with an explicit configuration.
pub fn sync_pair_with(
    a: &mut Replica,
    b: &mut Replica,
    config: SyncConfig,
) -> CoreResult<SyncReport> {
    let (left, right) = memory_pair();
    let config_for_right = config.clone();
    let outcome = std::thread::scope(|scope| {
        // Move each stream into its thread so a failing side closes the
        // channel and unblocks the other side instead of leaving it waiting.
        let left_task = scope.spawn(move || {
            let mut left = left;
            synchronize(a, &mut left, Role::Initiator, &config)
        });
        let right_task = scope.spawn(move || {
            let mut right = right;
            synchronize(b, &mut right, Role::Responder, &config_for_right)
        });
        let left_result = left_task.join().expect("initiator panicked");
        let right_result = right_task.join().expect("responder panicked");
        match (left_result, right_result) {
            (Ok(left), Ok(right)) => Ok(combine(left, right)),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    });
    outcome
}

fn combine(left: SyncReport, right: SyncReport) -> SyncReport {
    SyncReport {
        batches_sent: left.batches_sent.max(right.batches_sent),
        batches_received: left.batches_received.max(right.batches_received),
        ops_sent: left.ops_sent + right.ops_sent,
        ops_received: left.ops_received + right.ops_received,
        apply: {
            let mut apply = left.apply;
            apply.merge(right.apply);
            apply
        },
        stalled: left.stalled || right.stalled,
    }
}
