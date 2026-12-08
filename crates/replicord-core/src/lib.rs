//! Replicord core: operation model, causal metadata, wire protocol and the
//! transport-independent sync state machine.
//!
//! This crate performs no I/O and knows nothing about SQLite, TCP, or TLS.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod error;
mod id;
mod op;
mod protocol;
mod store;
mod sync;
mod value;
mod vv;

pub use error::{AbortCode, Error, Result};
pub use id::{OpId, PeerId};
pub use op::{
    Change, ChangeKind, LocalOrigin, Op, MAX_COUNTER, MAX_IDENTIFIER_LEN, MAX_PK_VALUES,
    MAX_ROW_BYTES, MAX_ROW_VALUES, MAX_VALUE_BYTES,
};
pub use protocol::{
    Abort, Ack, Handshake, Message, OpsBatch, DEFAULT_MAX_FRAME_BYTES, DEFAULT_MAX_OPS_PER_BATCH,
    MAGIC, MAX_OPS_PER_MESSAGE, MAX_SUMMARY_ENTRIES, WIRE_VERSION,
};
pub use store::{ApplyReport, MessageStream, ReplicaStore};
pub use sync::{synchronize, Role, SyncConfig, SyncReport};
pub use value::SqlValue;
pub use vv::VersionVector;
