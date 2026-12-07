use std::fmt;

/// Errors produced by protocol handling, validation, and the sync state machine.
///
/// The variants are part of the public contract: callers match on them to
/// distinguish a recoverable transport hiccup from a permanent incompatibility.
// Variants are documented by their display messages, which state the local and
// remote values involved.
#[allow(missing_docs)]
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("wire protocol mismatch: local version {local}, remote version {remote}")]
    IncompatibleProtocol { local: u16, remote: u16 },

    #[error("replicated schema mismatch: local fingerprint {local}, remote fingerprint {remote}")]
    SchemaMismatch { local: String, remote: String },

    #[error("peer {peer} is not authorized")]
    UnauthorizedPeer { peer: String },

    #[error("peer identified itself as this replica ({peer})")]
    SelfConnection { peer: String },

    #[error("invalid frame: {0}")]
    InvalidFrame(String),

    #[error("frame too large: {len} bytes exceeds limit of {max} bytes")]
    FrameTooLarge { len: usize, max: usize },

    #[error("invalid operation: {0}")]
    InvalidOperation(String),

    #[error("resource limit exceeded: {0}")]
    ResourceLimit(String),

    #[error("unexpected protocol message: {0}")]
    UnexpectedMessage(&'static str),

    #[error("remote peer aborted the session ({code:?}): {detail}")]
    RemoteAbort { code: AbortCode, detail: String },

    #[error("message encoding failed: {0}")]
    Encode(#[from] postcard::Error),

    #[error("transport failure: {0}")]
    Transport(String),

    #[error("system random source unavailable: {0}")]
    RandomSource(String),

    #[error("store failure: {0}")]
    Store(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
}

impl Error {
    /// Stable machine-readable error code for logging and wire aborts.
    pub fn code(&self) -> AbortCode {
        match self {
            Error::IncompatibleProtocol { .. } => AbortCode::IncompatibleProtocol,
            Error::SchemaMismatch { .. } => AbortCode::SchemaMismatch,
            Error::UnauthorizedPeer { .. } => AbortCode::Unauthorized,
            Error::SelfConnection { .. } => AbortCode::Unauthorized,
            Error::InvalidFrame(_)
            | Error::InvalidOperation(_)
            | Error::UnexpectedMessage(_)
            | Error::Encode(_) => AbortCode::InvalidMessage,
            Error::FrameTooLarge { .. } | Error::ResourceLimit(_) => AbortCode::ResourceLimit,
            Error::RemoteAbort { code, .. } => *code,
            Error::Transport(_) | Error::Store(_) | Error::RandomSource(_) => AbortCode::Internal,
        }
    }
}

/// Coarse failure reason exchanged in an abort frame.
#[allow(missing_docs)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum AbortCode {
    IncompatibleProtocol,
    SchemaMismatch,
    Unauthorized,
    InvalidMessage,
    ResourceLimit,
    Internal,
}

impl fmt::Display for AbortCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AbortCode::IncompatibleProtocol => "incompatible protocol",
            AbortCode::SchemaMismatch => "schema mismatch",
            AbortCode::Unauthorized => "unauthorized",
            AbortCode::InvalidMessage => "invalid message",
            AbortCode::ResourceLimit => "resource limit",
            AbortCode::Internal => "internal error",
        })
    }
}

/// Result alias for fallible replication operations.
pub type Result<T, E = Error> = std::result::Result<T, E>;
