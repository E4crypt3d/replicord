# Transports

Replicord never opens a socket itself. The sync driver talks to a
`MessageStream`: send one opaque frame, receive one opaque frame, and optionally
report a peer identity proven by the transport.

```rust
pub trait MessageStream {
    fn send_frame(&mut self, frame: &[u8]) -> Result<()>;
    fn recv_frame(&mut self) -> Result<Vec<u8>>;
    fn authenticated_peer(&self) -> Option<PeerId> { None }
}
```

Frame boundaries matter only to the transport. A frame is a 32-bit little-endian
length followed by the encoded `Message`; the length is checked against
`max_frame_bytes` before allocation. Keep the transport limit, the listener's
`StreamConfig::max_frame_bytes`, and `SyncConfig::max_frame_bytes` consistent:
the smallest of them wins, and a mismatch fails with a typed frame-too-large
error rather than a partial write. Because the stream is length-prefixed,
tunnels may split, coalesce, or buffer bytes arbitrarily as long as they do not
reorder them.

## Choose a carrier

| Carrier | API | Feature | Notes |
|---|---|---|---|
| Any `Read + Write` | `FramedStream::new(reader, writer)` | none | Unix sockets, pipes, TLS from another crate, test doubles |
| TCP | `net::{connect_tcp, TcpListener}` | none | timeouts, `TCP_NODELAY`, multiple resolved addresses |
| Unix domain socket | `net::{connect_unix, UnixListener}` | none, Unix only | no TCP stack, filesystem permissions |
| stdin/stdout | `net::stdio()` | none | for tunnel processes that own the socket |
| Mutual TLS over TCP | `tls::{connect, listen}` | `tls` | pinned Ed25519 certificates, ALPN `replicord/1` |
| Public-CA TLS | `tls::connect_public` | `tls-public` | system roots, no client certificate, no pinned replica identity |
| WebSocket | `websocket::{WebSocketStream, WebSocketConfig}` | `websocket` | binary messages; works through browsers, proxies, Workers |
| WebSocket over TLS (`wss`) | `websocket` over `tls` | `tls`, `websocket` | terminate TLS in the transport, then handshake |
| WireGuard / Tailscale / SSH | TCP or Unix over the interface | none | no Replicord-specific code |
| `socat`, `cloudflared`, custom relay | TCP, Unix, or stdio | none | see below |

## TCP

```rust
use replicord::net::{self, StreamConfig};
use replicord::{synchronize, Role, SyncConfig};

let config = StreamConfig {
    read_timeout: Some(std::time::Duration::from_secs(30)),
    ..StreamConfig::default()
};
let mut stream = net::connect_tcp("10.0.0.7:9000", &config)?;
let report = synchronize(&mut replica, &mut stream, Role::Initiator, &SyncConfig::default())?;
```

`TcpListener::bind(("127.0.0.1", 0), config)` chooses an ephemeral port; use
`local_addr()` to publish it. Accepted connections inherit the timeouts from the
listener's config. Bind to the WireGuard, Tailscale, or loopback address you
intend to expose; Replicord adds no access control on a raw TCP socket.

## Unix sockets and stdio

```rust
let mut stream = replicord::net::connect_unix("/run/replicord.sock", &config)?;
```

```rust
// A process whose stdin/stdout are wired to a tunnel.
let mut stream = replicord::net::stdio();
synchronize(&mut replica, &mut stream, Role::Initiator, &SyncConfig::default())?;
```

`stdio()` is the simplest integration for an existing tunnel agent:
`cloudflared access tcp --hostname replicord.example.com --url 127.0.0.1:9000`
gives a local TCP port, while `socat`, `ssh`, or a supervisor can instead spawn a
Replicord bridge with its standard streams connected to the tunnel. Never mix
log output into the same stream: diagnostics belong on stderr.

## WebSocket

The server side accepts an HTTP/1.1 upgrade and then treats each binary message
as one frame.

```rust
use replicord::websocket::{WebSocketConfig, WebSocketStream};

let config = WebSocketConfig {
    path: "/replicord".into(),
    max_message_bytes: 1024 * 1024,
    authorization: Some("Bearer shared-secret".into()),
    ..WebSocketConfig::default()
};

// Server, after accepting a TCP connection:
let mut stream = WebSocketStream::server(tcp, &config)?;
// Client:
let mut stream = WebSocketStream::client(tcp, "replicord.example.com", &config)?;
```

Both sides require the `replicord/1` subprotocol when one is configured. The
server rejects a wrong path (`404`), missing or wrong `Authorization` (`401`),
and a missing upgrade or subprotocol (`400`). Ping frames are answered
automatically; close frames end the session with a transport error. Fragmented
messages and text frames are rejected rather than buffered, which keeps memory
proportional to one message.

For `wss`, hand the TLS stream to the WebSocket layer and pass the proven
identity through:

```rust
let tls = replicord::tls::connect(address, &tls_config)?;
let peer = tls.peer_id();
let mut stream =
    WebSocketStream::client_with_peer(tls, "replicord.example.com", &ws_config, peer)?;
```

### Cloudflare Workers

A Worker can terminate the client's WebSocket and open a TCP connection to a
Replicord listener with `cloudflare:sockets`. The repository contains a complete
example in `crates/replicord/examples/cloudflare-worker/` (`worker.js`, `wrangler.toml`). It
forwards bytes unchanged, checks an optional bearer token, applies backpressure
with `bufferedAmount`, and closes both sides when either ends. The Worker is a
byte relay: it does not compile Replicord, SQLite, or WASM, so the crate's
dependency footprint and binary size do not affect it. The example is about
4 KB of JavaScript (under 2 KB gzipped) and uses only free-plan APIs.

Client side, set `WebSocketConfig::max_message_bytes` and
`SyncConfig::max_frame_bytes` to at most **32 MiB**, the Workers WebSocket
message limit observed on 2026-12-08; the default 16 MiB already fits. A single
operation larger than the limit cannot cross the edge, so store large blobs
outside replicated rows or use a TCP tunnel instead. Also set
`SyncConfig::max_ops_per_batch` low enough that a batch fits the same limit; the
sender already trims batches with `fit_frame`.

The Worker must echo `Sec-WebSocket-Protocol: replicord/1`; the example checks
the request and returns it on the upgrade response. Without that header the
client rejects the handshake.

Free-plan limits that matter for this relay (Cloudflare Workers limits page,
observed 2026-12-08): 100,000 requests/day, 10 ms CPU per request, 128 MB
memory, six simultaneous outgoing connections per request, and no duration limit
for an HTTP-triggered Worker while the client stays connected. One WebSocket
session is one request and one outbound TCP socket. Waiting on I/O does not count
as CPU time; the relay performs one byte copy per message and no parsing. The
10 ms CPU limit is still the binding constraint for multi-megabyte frames,
because the bytes have to be copied; the 16 MiB default frame budget is an
upper bound, not a throughput target. Lower `max_frame_bytes` if sessions are
terminated under load. No benchmark of the relay on a free-plan Worker was run
for this change.

The Worker's TCP `connect()` must reach a plaintext listener or a TLS endpoint
with a publicly trusted certificate. Replicord's `tls` listener requires a
client certificate, which a Worker cannot present, so `secureTransport: "on"`
cannot terminate at Replicord itself. Put a TLS terminator (nginx, HAProxy,
Caddy) with a public certificate in front of a plaintext Replicord listener if
the Worker-to-origin hop needs encryption. The terminator does not authenticate
the Worker; the Worker's bearer token is the only application-level gate, so
restrict the origin's firewall as well. Without that restriction, anyone who
finds the origin address can bypass the Worker and speak to the listener
directly.

Workers cannot open outbound TCP connections to `localhost`, private network
addresses, or any Cloudflare IP range. A hostname proxied by Cloudflare (orange
cloud), including a Cloudflare Tunnel public hostname, resolves to a Cloudflare
IP and is refused: `connect()` opens raw TCP, it cannot carry a connection
through Cloudflare's HTTP tunnel. `ORIGIN_HOST` must resolve to the origin's own
public address, typically a DNS-only record. A listener on a private machine
needs a non-Cloudflare TCP forwarder, or a Workers VPC binding, whose
`connect()` reaches a Tunnel; check that product's plan requirements separately.
A Worker cannot reach a listener bound only to `127.0.0.1` on the same host.

On compatibility dates from 2026-03-17, binary WebSocket messages default to
`Blob`; the example sets `binaryType = "arraybuffer"` before `accept()` so the
message handler stays synchronous and preserves ordering.

## Any tunnel

The engine is transport agnostic, so these need no code changes:

- **WireGuard.** Bind the listener to the WireGuard address, or connect to the
  peer's address. Restrict the listener to the tunnel interface with firewall
  rules; WireGuard authenticates packets, not Replicord peers.
- **Tailscale/ZeroTier.** Same as WireGuard: use the overlay address and leave
  the socket loopback-only otherwise.
- **SSH.** `ssh -L 9000:127.0.0.1:9000 host` and connect to `127.0.0.1:9000`, or
  run a bridge command with `stdio()`.
- **Cloudflare Tunnel.** `cloudflared access tcp` exposes a local TCP port for a
  public hostname; connect to that port. The tunnel terminates TLS at the edge,
  so either put Replicord's mutual TLS inside it or accept the tunnel's access
  policy as the authentication boundary.
- **`socat`.** `socat TCP-LISTEN:9000,fork UNIX-CONNECT:/run/replicord.sock`
  bridges a TCP port to a Unix socket. Any byte-preserving pipe works.

## Rules for a bridge

1. Preserve order. Reordering inside one session is not supported.
2. Preserve bytes. Do not compress, transcode, or scan for newlines; the stream
   is binary and length-delimited.
3. Bound buffering. Enforce a maximum frame or message size at the edge, before
   allocating.
4. Set timeouts. A stalled relay must surface as `Error::Transport`, not a hung
   application thread. `StreamConfig` defaults to 60-second read and write
   timeouts.
5. Establish identity. Use `tls` (and `_with_peer` for WebSocket) so
   `authenticated_peer` is populated. Without a proving transport, the peer id
   in the handshake is self-asserted and only useful for routing.

## Why not QUIC/Iroh/libp2p yet

They are transports, not replication semantics. The `MessageStream` boundary
admits them: an adapter runs their I/O loop and exposes two frame methods plus
an authenticated identity. Adding an async runtime and a hole-punching stack to
the default build would multiply the dependency and attack surface without
changing correctness. `replicord-core` remains runtime-free and blocking.
