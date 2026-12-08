//! Replicord: embeddable, peer-to-peer replication for SQLite.
//!
//! Each replica captures its writes in the same transaction as the business
//! change, exchanges only what a peer is missing, and applies operations
//! idempotently after validating them.
//!
//! ```
//! use replicord::{PeerId, Replica, ReplicaConfig};
//!
//! let peer = PeerId::from_bytes([1; 32]);
//! let mut replica = Replica::open_in_memory(ReplicaConfig::new(peer)).unwrap();
//! replica
//!     .connection()
//!     .execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
//!     .unwrap();
//! replica.register_table("notes").unwrap();
//! replica
//!     .connection()
//!     .execute("INSERT INTO notes(body) VALUES (?1)", ["hello"])
//!     .unwrap();
//! assert_eq!(replica.local_counter().unwrap(), 1);
//! ```

#![warn(missing_docs)]
#![forbid(unsafe_code)]

pub use replicord_core::{
    synchronize, AbortCode, Ack, ApplyReport, Change, ChangeKind, Error, Handshake, Message,
    MessageStream, Op, OpId, PeerId, Result, Role, SqlValue, SyncConfig, SyncReport, VersionVector,
};
pub use replicord_sqlite::{
    reset_replication_metadata, ConflictPolicy, ConflictRecord, Error as SqliteError, PrunePolicy,
    PruneReport, Replica, ReplicaConfig, Resolution, ResolveContext, Resolver,
    Result as SqliteResult, Snapshot, SnapshotHeader, SnapshotLimits, SnapshotMergeReport,
    SnapshotReport, SnapshotRow, SnapshotStamp, SnapshotTable, Synchronous, TableMeta, TablePolicy,
    DEFAULT_MAX_SNAPSHOT_BYTES, DEFAULT_MAX_SNAPSHOT_ROWS, SNAPSHOT_FORMAT_VERSION,
};
pub use replicord_transport::{net, FramedStream, MAX_FRAME_BYTES};

#[cfg(feature = "websocket")]
pub mod websocket {
    //! WebSocket transport for browser-facing and tunneled peers.
    pub use replicord_transport::websocket::*;
}

#[cfg(feature = "tls")]
pub mod tls {
    //! Optional TCP + mutual TLS transport with pinned peer certificates.
    pub use replicord_transport::tls::*;
}

/// Run one synchronization session for a store over any message stream.
pub fn sync(store: &mut Replica, stream: &mut dyn MessageStream, role: Role) -> Result<SyncReport> {
    synchronize(store, stream, role, &SyncConfig::default())
}
