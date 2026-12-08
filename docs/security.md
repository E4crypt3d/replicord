# Transport and security

## Trust model

There is no certificate authority and no central service. A peer's identity is
the SHA-256 of its DER-encoded certificate. Each replica pins the certificates
it accepts; a certificate that is not pinned fails the TLS handshake, so a
compromised or unknown peer cannot open a session.

The optional `tls` feature provides:

- TLS 1.3 over TCP with mutual authentication.
- Self-signed Ed25519 certificates, generated with `rcgen`.
- ALPN identifier `replicord/1`.
- Client and server certificate verification against the pinned set.
- The verified certificate's hash exposed as `TlsStream::peer_id()`.

`TlsStream::peer_id()` returns `Option<PeerId>`: it is `Some` only for mutual
TLS with pinned certificates. Public-CA TLS (`tls-public`) verifies a hostname,
not a replica.

The sync driver compares the identity claimed in the protocol handshake with
the identity proven by the transport. A replica that claims another peer's id
is rejected before any operation is read.

```rust
use replicord::tls::{connect, listen, TlsConfig, TlsCredentials};

let mine = TlsCredentials::generate("laptop.example")?;
let theirs = TlsCredentials::generate("desktop.example")?;
let config = TlsConfig::new(
    mine.clone(),
    vec![theirs.certificate().clone()],
    "desktop.example",
);
```

Set `ReplicaConfig::peer_id` to `mine.peer_id()` so the database identity and
the transport identity agree.

## WebSocket and relayed transports

The `websocket` feature protects nothing by itself. Use it in one of two
shapes:

- **`wss` with Replicord's own TLS.** Hand a `TlsStream` to
  `WebSocketStream::client_with_peer`/`server_with_peer` and pass
  `TlsStream::peer_id()`. The protocol handshake then checks the pinned
  certificate identity exactly as it does for bare TLS.
- **Public-CA TLS to the edge.** `tls::connect_public` uses the system trust
  store and sends no client certificate, so the Worker or proxy must
  authenticate the application another way. The peer id is self-asserted.
- **TLS terminated by a proxy.** A Cloudflare Worker or reverse proxy
  authenticates the client at the edge. Replicord cannot see a certificate, so
  configure `WebSocketConfig::authorization` with a shared bearer token and
  keep the origin listener on a private interface. The protocol peer id is then
  an assertion, not a proof; do not treat it as authorization.

The server validates the path, `Upgrade`/`Connection` headers, WebSocket
version, the 16-byte client key, the `replicord/1` subprotocol, and the
authorization value (constant-time comparison) before switching protocols.
Current Cloudflare Workers cap a WebSocket message at 32 MiB (observed
2026-12-08), so keep `max_frame_bytes` at or below that; the transport rejects
larger messages before allocating.

## What is checked before data is touched

- Frame size limit (16 MiB by default) before allocation or decoding.
- Magic prefix and wire version.
- Message structure: operation count, dependency entries, identifiers, value
  sizes, and signed 64-bit ranges.
- Protocol version and replicated-schema fingerprint.
- Transport identity versus the claimed peer id.

Only then does the store open a transaction and validate again against its own
registry (registered table, column set, primary-key arity, no primary-key
update).

## Current gaps and planned work

- No certificate revocation list. Removing a certificate from the trusted set
  is the revocation mechanism; already-established sessions stay open until
  closed.
- No automatic certificate rotation. Certificates are long-lived; webpki still
  enforces their validity period, so they need an expiry that outlives the
  deployment.
- No post-quantum key exchange (the `ring` provider is used to avoid a C
  toolchain).
- Neither `tls` nor `websocket` is enabled by default. Plain TCP, Unix-socket,
  stdio, and generic `Read + Write` carriers are available without features and
  provide no confidentiality or peer authentication.
- Applications that supply their own `MessageStream` are responsible for
  confidentiality and authentication. The driver will use
  `MessageStream::authenticated_peer` if the stream reports one.
- WebSocket relays add a trust boundary at the proxy. A bearer token protects
  the upgrade request; it does not encrypt frames after the upgrade. Terminate
  TLS at the proxy and keep the upstream leg on a private network.

## Denial-of-service bounds

- Handshake timeout (15 s default).
- Maximum frame size and per-batch byte budget.
- Maximum operations per message and per batch.
- Maximum dependency entries per operation and origins per summary.
- Bounded pending buffer by operation count and encoded bytes, with a typed
  error when either ceiling is reached.
- No panics on peer-controlled input; fuzzed by proptest in CI.
