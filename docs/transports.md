# Transports

The replication engine talks to a `MessageStream`: two methods that send and
receive one opaque frame, plus an optional proven identity.

```rust
pub trait MessageStream {
    fn send_frame(&mut self, frame: &[u8]) -> Result<()>;
    fn recv_frame(&mut self) -> Result<Vec<u8>>;
    fn authenticated_peer(&self) -> Option<PeerId> { None }
}
```

The core never performs I/O. SQLite is synchronous and the driver is blocking,
so there is no async runtime in the dependency graph.

## Included

### Length-delimited framing

`replicord_transport::FramedStream` adapts any blocking `Read + Write`, for
example a Unix socket, a TLS stream from another library, or a test pipe.
Frames are a 32-bit little-endian length followed by the frame bytes. A length
above the configured limit is rejected before allocation.

### Mutual TLS over TCP (`tls` feature)

`replicord_transport::tls::{connect, listen}` provide an encrypted, mutually
authenticated transport with pinned self-signed Ed25519 certificates. See
[security](security.md) for the trust model and caveats.

### In-memory transport

`replicord_testing` provides a lossless channel pair for tests and for embedding
two replicas in one process.

## Writing a bridge

Any process that can carry opaque binary frames can act as a relay. Typical
shapes:

- **Reverse proxy / tunnel.** Keep the peer behind a tunnel that forwards raw
  TCP; use `FramedStream` over the forwarded socket, or the `tls` transport end
  to end.
- **WebSocket or HTTP relay.** Terminate the socket at the edge, read
  length-prefixed frames, and forward them as binary messages. The receiving
  side adapts the WebSocket message boundary back to `MessageStream` by
  buffering the length prefix and payload. Frames are small (bounded by the
  byte budget), so a Worker or edge function can relay them without parsing the
  Replicord protocol.
- **Store-and-forward mailbox.** Persist frames per peer and deliver them
  later. The protocol tolerates this because the receiver deduplicates by
  operation identity and acknowledges only after a durable commit; replayed
  frames are harmless.
- **Bluetooth / local discovery.** Only establish the byte stream; the engine is
  unchanged.

Rules for a bridge:

1. Preserve frame boundaries or make them recoverable with a length prefix.
2. Do not reorder within a stream. Reordering across streams is safe because
   the receiver buffers by dependency and deduplicates by identity.
3. Enforce the frame limit at the edge as well, before buffering.
4. Authenticate the transport and implement `authenticated_peer`, or terminate
   TLS in front of the bridge. The protocol's peer id is not a proof by itself.

## Why not QUIC/Iroh/libp2p yet

They are transports, not replication semantics. The `MessageStream` boundary
already admits them: an implementation runs the I/O loop on its own runtime and
exposes the two frame methods plus an authenticated identity. Adding a runtime
and hole-punching stack to the default build would multiply the dependency
surface without changing correctness. The feature gate is kept open for a
future `iroh` module.
