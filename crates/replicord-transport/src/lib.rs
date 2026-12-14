//! Byte-stream framing for Replicord.
//!
//! The sync driver exchanges whole frames; a stream transport needs to delimit
//! them. Frames are prefixed with a 32-bit little-endian length. This crate
//! provides TCP, Unix sockets, stdio, mutual TLS, and WebSocket carriers
//! behind the `tls` and `websocket` features. QUIC is not implemented; see
//! `docs/limitations.md` before choosing a carrier.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

use std::io::{Read, Write};

use replicord_core::{Error, MessageStream, Result};

pub mod net;

#[cfg(feature = "tls")]
pub mod tls;

#[cfg(feature = "websocket")]
pub mod websocket;

/// Frames larger than this are rejected before allocation.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Adapts a blocking byte stream to the `MessageStream` contract.
pub struct FramedStream<R, W> {
    reader: R,
    writer: W,
    max_frame_bytes: usize,
}

impl<R: Read, W: Write> FramedStream<R, W> {
    /// Wrap a reader and writer with the default frame limit.
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }

    /// Use a different frame limit.
    pub fn with_max_frame_bytes(mut self, max_frame_bytes: usize) -> Self {
        self.max_frame_bytes = max_frame_bytes;
        self
    }

    /// Recover the underlying reader and writer.
    pub fn into_inner(self) -> (R, W) {
        (self.reader, self.writer)
    }
}

impl<R: Read, W: Write> MessageStream for FramedStream<R, W> {
    fn send_frame(&mut self, frame: &[u8]) -> Result<()> {
        write_frame(&mut self.writer, frame, self.max_frame_bytes)
    }

    fn recv_frame(&mut self) -> Result<Vec<u8>> {
        read_frame(&mut self.reader, self.max_frame_bytes)
    }
}

/// Write one length-prefixed frame.
pub fn write_frame<W: Write>(writer: &mut W, frame: &[u8], max_frame_bytes: usize) -> Result<()> {
    if frame.len() > max_frame_bytes {
        return Err(Error::FrameTooLarge {
            len: frame.len(),
            max: max_frame_bytes,
        });
    }
    let len = u32::try_from(frame.len())
        .map_err(|_| Error::Transport("frame length does not fit in u32".into()))?;
    writer
        .write_all(&len.to_le_bytes())
        .and_then(|()| writer.write_all(frame))
        .and_then(|()| writer.flush())
        .map_err(|error| Error::Transport(error.to_string()))
}

/// Read one length-prefixed frame, rejecting an oversized prefix before
/// allocating.
pub fn read_frame<R: Read>(reader: &mut R, max_frame_bytes: usize) -> Result<Vec<u8>> {
    let mut len_bytes = [0u8; 4];
    reader
        .read_exact(&mut len_bytes)
        .map_err(|error| Error::Transport(error.to_string()))?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len > max_frame_bytes {
        return Err(Error::FrameTooLarge {
            len,
            max: max_frame_bytes,
        });
    }
    let mut frame = vec![0u8; len];
    reader
        .read_exact(&mut frame)
        .map_err(|error| Error::Transport(error.to_string()))?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frames_round_trip_through_a_stream() {
        let first = FramedStream::new(Cursor::new(Vec::new()), Vec::new());
        // Build a two-way pair over an in-memory buffer to exercise framing.
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut writer = FramedStream::new(Cursor::new(Vec::new()), &mut buffer);
            writer.send_frame(b"hello").expect("write");
            writer.send_frame(b"world").expect("write");
        }
        drop(first);
        buffer.set_position(0);
        let mut reader = FramedStream::new(buffer, Vec::new());
        assert_eq!(reader.recv_frame().expect("read"), b"hello");
        assert_eq!(reader.recv_frame().expect("read"), b"world");
    }

    #[test]
    fn oversize_length_prefix_is_rejected() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(MAX_FRAME_BYTES as u32 + 1).to_le_bytes());
        let mut stream = FramedStream::new(Cursor::new(bytes), Vec::new());
        assert!(matches!(
            stream.recv_frame(),
            Err(Error::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn truncated_stream_is_an_error() {
        let mut stream = FramedStream::new(Cursor::new(vec![1, 0, 0, 0]), Vec::new());
        assert!(matches!(stream.recv_frame(), Err(Error::Transport(_))));
    }
}
