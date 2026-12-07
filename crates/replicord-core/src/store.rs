use crate::error::Result;
use crate::id::PeerId;
use crate::op::Op;
use crate::vv::VersionVector;

/// Outcome of applying one batch of remote operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApplyReport {
    /// Operations applied to user tables in this call.
    pub applied: usize,
    /// Operations buffered because a dependency is missing.
    pub buffered: usize,
    /// Operations that were already known and skipped.
    pub duplicates: usize,
    /// Operations persisted as conflicts instead of overwriting local data.
    pub conflicts: usize,
    /// Operations that lost a deterministic policy comparison.
    pub superseded: usize,
    /// Pending operations that became applicable and were applied.
    pub drained: usize,
}

impl ApplyReport {
    /// Accumulate another report into this one.
    pub fn merge(&mut self, other: ApplyReport) {
        self.applied += other.applied;
        self.buffered += other.buffered;
        self.duplicates += other.duplicates;
        self.conflicts += other.conflicts;
        self.superseded += other.superseded;
        self.drained += other.drained;
    }

    /// True when data or the applied prefix advanced.
    pub fn changed_anything(&self) -> bool {
        self.applied > 0 || self.drained > 0
    }
}

/// Storage operations the sync state machine needs. Implementations own all
/// SQLite access; the state machine performs no I/O of its own.
pub trait ReplicaStore {
    /// This replica's identity.
    fn peer_id(&self) -> PeerId;

    /// SHA-256 fingerprint over the replicated schema.
    fn schema_fingerprint(&self) -> [u8; 32];

    /// Everything this replica holds, as a contiguous prefix per origin.
    fn summary(&self) -> Result<VersionVector>;

    /// Up to `limit` operations that `peer` does not hold yet, ordered by
    /// origin and counter, and at most roughly `max_bytes` of encoded data.
    fn ops_after(&self, peer: &VersionVector, limit: usize, max_bytes: usize) -> Result<Vec<Op>>;

    /// Validate and apply operations idempotently. Operations whose
    /// dependencies are missing are buffered, never applied out of order.
    fn apply(&mut self, ops: &[Op]) -> Result<ApplyReport>;

    /// Remember what a peer reported holding. Used for retention decisions.
    fn record_peer_progress(&mut self, peer: PeerId, applied: &VersionVector) -> Result<()>;

    /// Last acknowledged prefix reported by `peer`, if any.
    fn peer_progress(&self, peer: PeerId) -> Result<Option<VersionVector>>;
}

/// Byte-level duplex used by the sync driver.
///
/// Framing belongs to the transport. The in-memory transport in
/// `replicord-testing` and the length-delimited adapter in
/// `replicord-transport` both implement this trait.
pub trait MessageStream {
    /// Send one whole frame.
    fn send_frame(&mut self, frame: &[u8]) -> Result<()>;
    /// Receive one whole frame.
    fn recv_frame(&mut self) -> Result<Vec<u8>>;

    /// Identity proven by the transport (for example, a pinned TLS
    /// certificate). The sync driver rejects a peer whose handshake identity
    /// does not match this value.
    fn authenticated_peer(&self) -> Option<PeerId> {
        None
    }
}
