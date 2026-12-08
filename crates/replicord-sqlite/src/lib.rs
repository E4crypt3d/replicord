//! SQLite implementation of Replicord: durable change capture, operation log,
//! idempotent apply, and the storage side of the sync state machine.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod capture;
mod error;
mod meta;
mod policy;
mod schema;
mod snapshot;
mod store;
mod values;

pub use error::{Error, Result};
pub use meta::{TableMeta, TableRegistry};
pub use policy::{ConflictPolicy, Resolution, ResolveContext, Resolver, TablePolicy};
pub use schema::reset_replication_metadata;
pub use snapshot::{
    Snapshot, SnapshotHeader, SnapshotLimits, SnapshotMergeReport, SnapshotReport, SnapshotRow,
    SnapshotStamp, SnapshotTable, DEFAULT_MAX_SNAPSHOT_BYTES, DEFAULT_MAX_SNAPSHOT_ROWS,
    SNAPSHOT_FORMAT_VERSION,
};
pub use store::{ConflictRecord, PrunePolicy, PruneReport, Replica, ReplicaConfig, Synchronous};

pub use replicord_core::{
    synchronize, ApplyReport, Change, MessageStream, PeerId, Role, SyncConfig, SyncReport,
    VersionVector,
};
