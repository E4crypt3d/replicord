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

## Non-goals and current gaps

- No certificate revocation list. Removing a certificate from the trusted set
  is the revocation mechanism; already-established sessions stay open until
  closed.
- No automatic certificate rotation. Certificates are long-lived; webpki still
  enforces their validity period, so they need an expiry that outlives the
  deployment.
- No post-quantum key exchange (the `ring` provider is used to avoid a C
  toolchain).
- The `tls` feature is not enabled by default. A build without it is fast and
  small but does no networking at all.
- Applications that supply their own `MessageStream` are responsible for
  confidentiality and authentication. The driver will use
  `MessageStream::authenticated_peer` if the stream reports one.

## Denial-of-service bounds

- Handshake timeout (15 s default).
- Maximum frame size and per-batch byte budget.
- Maximum operations per message and per batch.
- Maximum dependency entries per operation and origins per summary.
- Bounded pending buffer and a typed error when it is exhausted.
- No panics on peer-controlled input; fuzzed by proptest in CI.
