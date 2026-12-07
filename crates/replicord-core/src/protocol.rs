use serde::{Deserialize, Serialize};

use crate::error::{AbortCode, Error, Result};
use crate::id::PeerId;
use crate::op::{Op, MAX_COUNTER};
use crate::vv::VersionVector;

/// Magic prefix of every frame: "RPLD".
pub const MAGIC: [u8; 4] = *b"RPLD";
/// Framing/protocol generation understood by this build.
pub const WIRE_VERSION: u16 = 1;
/// Default hard limit for a single encoded frame.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Default number of operations in one batch.
pub const DEFAULT_MAX_OPS_PER_BATCH: usize = 512;
const MAX_ABORT_DETAIL: usize = 256;
/// Hard ceiling on origins in a summary or acknowledgement.
pub const MAX_SUMMARY_ENTRIES: usize = 4096;
/// Hard ceiling on operations in one message, independent of local batching.
pub const MAX_OPS_PER_MESSAGE: usize = 65_536;

/// Messages exchanged by two replicas.
///
/// New variants may only be appended; existing variants and field order are
/// part of the wire format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Message {
    /// Proposed protocol, identity, schema, and summary.
    Hello(Handshake),
    /// Accepted protocol, identity, schema, and summary.
    HelloAck(Handshake),
    /// A batch of operations.
    Ops(OpsBatch),
    /// Receiver's durable applied prefix.
    Ack(Ack),
    /// End of a phase.
    Done,
    /// Typed failure reason.
    Abort(Abort),
}

/// Opening message of a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handshake {
    /// Protocol generation the sender speaks.
    pub protocol_version: u16,
    /// Sender's replica identity.
    pub peer_id: PeerId,
    /// Hash over registered table shapes and policies.
    pub schema_fingerprint: [u8; 32],
    /// Everything the sender holds, as a version vector.
    pub summary: VersionVector,
}

/// A batch of operations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsBatch {
    /// Operations, ordered by origin and counter.
    pub ops: Vec<Op>,
}

/// A receiver's durable applied prefix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    /// Everything the receiver holds after its commit.
    pub applied: VersionVector,
}

/// A typed failure reason sent before closing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Abort {
    /// Coarse failure category.
    pub code: AbortCode,
    /// Short human-readable detail.
    pub detail: String,
}

impl Message {
    /// Build a `Hello` for this protocol generation.
    pub fn hello(peer_id: PeerId, schema_fingerprint: [u8; 32], summary: VersionVector) -> Self {
        Message::Hello(Handshake {
            protocol_version: WIRE_VERSION,
            peer_id,
            schema_fingerprint,
            summary,
        })
    }

    /// Build a `HelloAck` for this protocol generation.
    pub fn hello_ack(
        peer_id: PeerId,
        schema_fingerprint: [u8; 32],
        summary: VersionVector,
    ) -> Self {
        Message::HelloAck(Handshake {
            protocol_version: WIRE_VERSION,
            peer_id,
            schema_fingerprint,
            summary,
        })
    }

    /// Build an abort frame from an error, truncating the detail to a bounded
    /// length on a character boundary.
    pub fn abort(error: &Error) -> Self {
        let mut detail = error.to_string();
        if detail.len() > MAX_ABORT_DETAIL {
            let mut boundary = MAX_ABORT_DETAIL;
            while boundary > 0 && !detail.is_char_boundary(boundary) {
                boundary -= 1;
            }
            detail.truncate(boundary);
        }
        Message::Abort(Abort {
            code: error.code(),
            detail,
        })
    }

    /// Serialize into a magic-prefixed, versioned frame.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let payload = postcard::to_allocvec(self)?;
        let mut frame = Vec::with_capacity(MAGIC.len() + 2 + payload.len());
        frame.extend_from_slice(&MAGIC);
        frame.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        frame.extend_from_slice(&payload);
        Ok(frame)
    }

    /// Validate the envelope and decode a frame, rejecting oversized input
    /// before deserialization.
    pub fn decode(frame: &[u8], max_frame_bytes: usize) -> Result<Self> {
        if frame.len() > max_frame_bytes {
            return Err(Error::FrameTooLarge {
                len: frame.len(),
                max: max_frame_bytes,
            });
        }
        if frame.len() < MAGIC.len() + 2 {
            return Err(Error::InvalidFrame("frame shorter than envelope".into()));
        }
        let magic = frame
            .get(..MAGIC.len())
            .ok_or_else(|| Error::InvalidFrame("frame shorter than envelope".into()))?;
        if magic != MAGIC {
            return Err(Error::InvalidFrame("bad magic prefix".into()));
        }
        let version = u16::from_le_bytes(
            frame
                .get(4..6)
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| Error::InvalidFrame("frame shorter than envelope".into()))?,
        );
        if version != WIRE_VERSION {
            return Err(Error::IncompatibleProtocol {
                local: WIRE_VERSION,
                remote: version,
            });
        }
        let body = frame
            .get(6..)
            .ok_or_else(|| Error::InvalidFrame("frame shorter than envelope".into()))?;
        let (message, trailing) = postcard::take_from_bytes::<Message>(body)?;
        if !trailing.is_empty() {
            return Err(Error::InvalidFrame(
                "trailing bytes after the message envelope".into(),
            ));
        }
        message.validate()?;
        Ok(message)
    }

    /// Structural checks applied before any store work begins.
    pub fn validate(&self) -> Result<()> {
        match self {
            Message::Hello(handshake) | Message::HelloAck(handshake) => {
                if handshake.summary.len() > MAX_SUMMARY_ENTRIES {
                    return Err(Error::InvalidOperation(format!(
                        "summary has {} entries, limit is {MAX_SUMMARY_ENTRIES}",
                        handshake.summary.len()
                    )));
                }
                check_summary(&handshake.summary)?;
            }
            Message::Ops(batch) => {
                if batch.ops.len() > MAX_OPS_PER_MESSAGE {
                    return Err(Error::InvalidOperation(format!(
                        "batch has {} operations, limit is {MAX_OPS_PER_MESSAGE}",
                        batch.ops.len()
                    )));
                }
                for op in &batch.ops {
                    op.validate()?;
                }
            }
            Message::Ack(ack) => {
                if ack.applied.len() > MAX_SUMMARY_ENTRIES {
                    return Err(Error::InvalidOperation(format!(
                        "ack has {} entries, limit is {MAX_SUMMARY_ENTRIES}",
                        ack.applied.len()
                    )));
                }
                check_summary(&ack.applied)?;
            }
            Message::Done => {}
            Message::Abort(abort) => {
                if abort.detail.len() > MAX_ABORT_DETAIL {
                    return Err(Error::InvalidOperation("abort detail too long".into()));
                }
            }
        }
        Ok(())
    }

    /// Short message name for diagnostics.
    pub fn name(&self) -> &'static str {
        match self {
            Message::Hello(_) => "hello",
            Message::HelloAck(_) => "hello_ack",
            Message::Ops(_) => "ops",
            Message::Ack(_) => "ack",
            Message::Done => "done",
            Message::Abort(_) => "abort",
        }
    }
}

fn check_summary(summary: &VersionVector) -> Result<()> {
    if summary.iter().any(|(_, counter)| *counter > MAX_COUNTER) {
        return Err(Error::InvalidOperation(format!(
            "summary counter exceeds {MAX_COUNTER}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::OpId;
    use crate::op::Change;
    use crate::value::SqlValue;

    fn peer(byte: u8) -> PeerId {
        PeerId::from_bytes([byte; 32])
    }

    #[test]
    fn frames_round_trip() {
        let op = Op {
            id: OpId::new(peer(1), 1),
            deps: VersionVector::new(),
            lamport: 1,
            table: "t".into(),
            pk: vec![SqlValue::Integer(1)],
            change: Change::Update {
                column: "c".into(),
                before: SqlValue::Null,
                after: SqlValue::Text("x".into()),
            },
        };
        let message = Message::Ops(OpsBatch { ops: vec![op] });
        let frame = message.encode().expect("encode");
        assert_eq!(
            Message::decode(&frame, 1024 * 1024).expect("decode"),
            message
        );
    }

    #[test]
    fn bad_magic_is_rejected() {
        let mut frame = Message::Done.encode().expect("encode");
        frame[0] = b'X';
        assert!(matches!(
            Message::decode(&frame, 1024),
            Err(Error::InvalidFrame(_))
        ));
    }

    #[test]
    fn future_wire_version_is_a_typed_error() {
        let mut frame = Message::Done.encode().expect("encode");
        frame[4] = 0x02;
        frame[5] = 0x00;
        assert!(matches!(
            Message::decode(&frame, 1024),
            Err(Error::IncompatibleProtocol {
                local: 1,
                remote: 2
            })
        ));
    }

    #[test]
    fn oversize_frame_is_rejected_before_decoding() {
        let frame = Message::Done.encode().expect("encode");
        assert!(matches!(
            Message::decode(&frame, 4),
            Err(Error::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn truncated_frame_is_rejected() {
        let frame = Message::Done.encode().expect("encode");
        assert!(Message::decode(&frame[..frame.len() - 1], 1024).is_err());
    }

    #[test]
    fn trailing_bytes_after_a_message_are_rejected() {
        let mut frame = Message::Done.encode().expect("encode");
        frame.push(0xff);
        assert!(matches!(
            Message::decode(&frame, 1024),
            Err(Error::InvalidFrame(message)) if message.contains("trailing")
        ));
    }
}
