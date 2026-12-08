/// Errors raised by the SQLite replication layer.
// Variants are documented by their display messages, which name the table,
// operation, or value involved.
#[allow(missing_docs)]
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),

    #[error(transparent)]
    Core(#[from] replicord_core::Error),

    #[error("replication metadata codec error: {0}")]
    Codec(#[from] postcard::Error),

    #[error(
        "replication metadata schema version {found} is newer than this build supports ({supported})"
    )]
    MetadataTooNew { found: i64, supported: i64 },

    #[error("replication metadata schema version {found} is not supported by this build")]
    MetadataUnsupported { found: i64 },

    #[error(
        "database replica identity is {stored}, but this replica was configured as {configured}"
    )]
    PeerIdentityMismatch { stored: String, configured: String },

    #[error("table `{table}` is not registered for replication")]
    TableNotRegistered { table: String },

    #[error("table `{table}` cannot be replicated: {reason}")]
    UnsupportedTable { table: String, reason: String },

    #[error("table `{table}` changed definition after registration; migrate or re-register it")]
    SchemaDrift { table: String },

    #[error("operation {op} is invalid for table `{table}`: {reason}")]
    InvalidOperation {
        op: String,
        table: String,
        reason: String,
    },

    #[error("replication log contains an unreadable value: {0}")]
    CorruptMetadata(String),

    #[error("cannot replicate a table whose primary key is NULL")]
    NullPrimaryKey,

    #[error("replica connection is already inside a transaction")]
    NestedTransaction,

    #[error(
        "linked SQLite {found} is too old; Replicord requires 3.45.0 or newer (enable the `bundled` feature to compile a current engine)"
    )]
    UnsupportedSqlite { found: String },

    #[error("resource limit exceeded: {0}")]
    ResourceLimit(String),

    #[error(
        "history for origin {origin} begins at counter {retained_from}, but the peer needs {needed}; seed the peer from a snapshot or a replica that still has the prefix"
    )]
    HistoryPruned {
        origin: String,
        needed: u64,
        retained_from: u64,
    },

    #[error("replica identity {0} already authored history in this database")]
    IdentityInUse(String),

    #[error("replica identity {0} is already recorded as a peer of this database")]
    IdentityAlreadyPeer(String),

    #[error("snapshot schema fingerprint does not match this replica")]
    SnapshotSchemaMismatch,

    #[error("snapshot cannot be used: {0}")]
    SnapshotUnsupported(String),

    #[error("snapshot target is not empty: {0}")]
    SnapshotTargetNotEmpty(String),

    #[error("no resolver registered under the name `{0}`")]
    UnknownResolver(String),

    #[error("conflict resolver `{name}` panicked; the apply transaction was rolled back")]
    ResolverPanicked { name: String },

    #[error(
        "replication metadata is inconsistent for {origin}: clock says {clock}, log says {logged}; the database was likely restored from an older backup"
    )]
    CounterRegression {
        origin: String,
        clock: u64,
        logged: u64,
    },
}

impl From<Error> for replicord_core::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::ResourceLimit(message) => replicord_core::Error::ResourceLimit(message),
            other => replicord_core::Error::Store(Box::new(other)),
        }
    }
}

/// Result alias for SQLite replication operations.
pub type Result<T, E = Error> = std::result::Result<T, E>;
