# Wire protocol

Version 1. The protocol is small on purpose: a bridge only has to move opaque
frames.

## Framing

A frame is:

| Bytes | Content |
|---|---|
| 4 | ASCII `RPLD` |
| 2 | wire version, little endian (currently 1) |
| rest | `postcard`-encoded `Message` |

Stream transports prefix each frame with a 32-bit little-endian length. The
length is checked against the configured maximum before allocation. A frame
with a different magic or wire version is a typed `IncompatibleProtocol` /
`InvalidFrame` error.

## Messages

| Message | Fields |
|---|---|
| `Hello` | protocol version, peer id, replicated-schema fingerprint (32 bytes), version vector |
| `HelloAck` | same |
| `Ops` | vector of operations |
| `Ack` | the receiver's version vector after a durable commit |
| `Done` | end of a phase |
| `Abort` | typed code and a short detail string |

Messages are a serde enum; postcard encodes the variant index. New variants and
fields may only be appended. Untagged enums are never used.

## Session

```
initiator                                  responder
  Hello  ------------------------------->
         <-------------------------------  HelloAck
  <----------- Ops (repeated) -----------   phase 1: initiator pulls
  -------- Ack (after commit) ----------->  
  <---------------------------- Done ----
  ----------- Ops (repeated) ----------->   phase 2: initiator pushes
  <-------- Ack (after commit) -----------
  ---------------------------- Done ---->
```

- Both handshakes carry the sender's complete version vector.
- The responder sends operations from its own log, oldest counter first per
  origin, capped by operation count and a byte budget.
- The receiver validates and applies each batch in one `BEGIN IMMEDIATE`
  transaction, then answers with `Ack` carrying its new vector.
- The sender records the peer's acknowledged vector from each `Ack` only. A
  crash between the receiver's commit and the `Ack` therefore causes a resend,
  never a skip.
- A batch that produces no advance in the peer's vector ends the phase with
  `Done` and sets `stalled`: the peer is blocked on a dependency that a third
  replica holds. It is retried in a later session.
- Any error is reported as `Abort` before closing, so both sides fail with the
  same typed reason.

## Validation order

1. Frame size, magic, wire version, and no trailing bytes after the envelope.
2. Message structure: operation count, operation fields, identifier lengths,
   value sizes, counters and Lamport values within signed 64-bit range,
   dependency entries bounded, summary entries bounded.
3. Handshake protocol version, schema fingerprint, self-connection, transport
   identity against the claimed peer id.
4. Per operation against the receiver's registry: table registered, column
   exists, primary-key arity, values in range, no primary-key update.
5. Dependency satisfaction; otherwise the operation is parked.
6. Data write, then log write and clock advance in the same transaction.

No transaction starts before steps 1–3 pass.

## Versioning

- The envelope version and the handshake protocol version are separate. A
  changed envelope is detectable before decoding; a changed message semantics
  is negotiated in the handshake.
- The replicated-schema fingerprint covers the registered tables' shape and
  their merge policies. A mismatch aborts before data is read.
- The stored metadata has its own version with forward-only migrations, tested
  from the previous version.

## Limits (defaults)

| Limit | Default |
|---|---|
| Frame size | 16 MiB |
| Operations per message | 65,536 hard cap |
| Operations per batch | 512 |
| Dependency entries per operation | 4,096 |
| Summary origins | 4,096 |
| Parked operations | 100,000 |
| Parked bytes | 64 MiB |
| Remembered peers | 4,096 |
| Conflicts per page | 1,000 |
| Identifier length | 128 bytes |
| Single value size | 8 MiB |
