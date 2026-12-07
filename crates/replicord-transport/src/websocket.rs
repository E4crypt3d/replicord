//! Replicord over WebSocket (RFC 6455), for browser-facing tunnels and
//! Cloudflare Workers.
//!
//! The WebSocket layer carries exactly the same length-delimited frames as
//! [`crate::FramedStream`], one binary message per frame. TLS is optional here;
//! put a `wss://` endpoint in front when the network is untrusted. The module
//! implements only what the transport needs: one binary message per frame,
//! ping/pong, and close. Fragmented messages are rejected rather than
//! reassembled, which bounds memory to one message.

use std::io::{Read, Write};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use replicord_core::{Error, MessageStream, PeerId, Result};
use sha1::{Digest, Sha1};

/// Subprotocol advertised by both sides.
pub const SUBPROTOCOL: &str = "replicord/1";

/// RFC 6455 handshake GUID.
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Largest HTTP handshake accepted, including headers.
pub const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xa;

/// WebSocket handshake options.
#[derive(Clone, Debug)]
pub struct WebSocketConfig {
    /// Request path the server accepts. The client sends it.
    pub path: String,
    /// Largest binary message accepted.
    pub max_message_bytes: usize,
    /// Exact `Authorization` value the server requires, if any.
    pub authorization: Option<String>,
    /// `Origin` sent by the client.
    pub origin: Option<String>,
    /// Subprotocol to request or require. `None` disables negotiation.
    pub subprotocol: Option<String>,
}

impl Default for WebSocketConfig {
    fn default() -> Self {
        Self {
            path: "/replicord".into(),
            max_message_bytes: crate::MAX_FRAME_BYTES,
            authorization: None,
            origin: None,
            subprotocol: Some(SUBPROTOCOL.into()),
        }
    }
}

/// A WebSocket connection that exchanges Replicord frames.
pub struct WebSocketStream<S> {
    inner: S,
    max_message_bytes: usize,
    mask_outgoing: bool,
    require_masked_incoming: bool,
    peer: Option<PeerId>,
    close_sent: bool,
}

impl<S> std::fmt::Debug for WebSocketStream<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSocketStream")
            .field("max_message_bytes", &self.max_message_bytes)
            .field("mask_outgoing", &self.mask_outgoing)
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

impl<S> WebSocketStream<S> {
    /// Peer identity established by an underlying TLS layer, if any.
    pub fn peer_id(&self) -> Option<PeerId> {
        self.peer
    }
}

impl<S: Read + Write> WebSocketStream<S> {
    /// Perform the client half of the handshake over an established stream.
    pub fn client(stream: S, host: &str, config: &WebSocketConfig) -> Result<Self> {
        Self::client_with_peer(stream, host, config, None)
    }

    /// Client handshake that records an identity proven elsewhere (TLS).
    pub fn client_with_peer(
        mut stream: S,
        host: &str,
        config: &WebSocketConfig,
        peer: Option<PeerId>,
    ) -> Result<Self> {
        validate_config(config)?;
        let mut key = [0u8; 16];
        getrandom::fill(&mut key)
            .map_err(|error| Error::RandomSource(format!("websocket key: {error}")))?;
        let encoded_key = BASE64.encode(key);

        let mut request = format!(
            "GET {} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {encoded_key}\r\nSec-WebSocket-Version: 13\r\n",
            config.path
        );
        if let Some(protocol) = &config.subprotocol {
            request.push_str(&format!("Sec-WebSocket-Protocol: {protocol}\r\n"));
        }
        if let Some(origin) = &config.origin {
            request.push_str(&format!("Origin: {origin}\r\n"));
        }
        if let Some(authorization) = &config.authorization {
            request.push_str(&format!("Authorization: {authorization}\r\n"));
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|error| Error::Transport(format!("websocket request: {error}")))?;

        let head = read_http_head(&mut stream)?;
        let (status, headers) = parse_response(&head)?;
        if status != 101 {
            return Err(Error::UnauthorizedPeer {
                peer: format!("websocket handshake rejected with status {status}"),
            });
        }
        if !header_contains(&headers, "upgrade", "websocket")
            || !header_contains(&headers, "connection", "upgrade")
        {
            return Err(Error::InvalidFrame(
                "websocket upgrade headers missing".into(),
            ));
        }
        let expected = accept_key(&encoded_key);
        let received = header(&headers, "sec-websocket-accept")
            .ok_or_else(|| Error::InvalidFrame("websocket accept key missing".into()))?;
        if received.trim() != expected {
            return Err(Error::InvalidFrame(
                "websocket accept key does not match".into(),
            ));
        }
        if let (Some(wanted), Some(received)) = (
            config.subprotocol.as_deref(),
            header(&headers, "sec-websocket-protocol"),
        ) {
            if !received.trim().eq_ignore_ascii_case(wanted) {
                return Err(Error::InvalidFrame(format!(
                    "websocket subprotocol mismatch: {received}"
                )));
            }
        }

        Ok(Self {
            inner: stream,
            max_message_bytes: config.max_message_bytes,
            mask_outgoing: true,
            require_masked_incoming: false,
            peer,
            close_sent: false,
        })
    }

    /// Perform the server half of the handshake over an accepted stream.
    pub fn server(stream: S, config: &WebSocketConfig) -> Result<Self> {
        Self::server_with_peer(stream, config, None)
    }

    /// Server handshake that records an identity proven elsewhere (TLS).
    pub fn server_with_peer(
        mut stream: S,
        config: &WebSocketConfig,
        peer: Option<PeerId>,
    ) -> Result<Self> {
        validate_config(config)?;
        let head = match read_http_head(&mut stream) {
            Ok(head) => head,
            Err(error) => {
                let _ = write_http_error(&mut stream, 400, "Bad Request");
                return Err(error);
            }
        };
        let request = match parse_request(&head) {
            Ok(request) => request,
            Err(error) => {
                let _ = write_http_error(&mut stream, 400, "Bad Request");
                return Err(error);
            }
        };
        if request.target.split('?').next().unwrap_or("") != config.path {
            let _ = write_http_error(&mut stream, 404, "Not Found");
            return Err(Error::InvalidFrame("websocket path mismatch".into()));
        }
        if let Some(expected) = &config.authorization {
            let presented = header(&request.headers, "authorization").unwrap_or("");
            if !constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
                let _ = write_http_error(&mut stream, 401, "Unauthorized");
                return Err(Error::UnauthorizedPeer {
                    peer: "websocket authorization rejected".into(),
                });
            }
        }
        if header(&request.headers, "host").is_none() {
            let _ = write_http_error(&mut stream, 400, "Bad Request");
            return Err(Error::InvalidFrame("websocket host header missing".into()));
        }
        if !header_contains(&request.headers, "upgrade", "websocket")
            || !header_contains(&request.headers, "connection", "upgrade")
        {
            let _ = write_http_error(&mut stream, 400, "Bad Request");
            return Err(Error::InvalidFrame(
                "websocket upgrade headers missing".into(),
            ));
        }
        if header(&request.headers, "sec-websocket-version") != Some("13") {
            let _ = write_http_error(&mut stream, 426, "Upgrade Required");
            return Err(Error::InvalidFrame("unsupported websocket version".into()));
        }
        let key = header(&request.headers, "sec-websocket-key")
            .ok_or_else(|| Error::InvalidFrame("websocket key missing".into()))?;
        let decoded = BASE64
            .decode(key.trim())
            .map_err(|_| Error::InvalidFrame("websocket key is not base64".into()))?;
        if decoded.len() != 16 {
            let _ = write_http_error(&mut stream, 400, "Bad Request");
            return Err(Error::InvalidFrame("websocket key is not 16 bytes".into()));
        }

        let selected = match &config.subprotocol {
            Some(wanted) => {
                if !header_contains(&request.headers, "sec-websocket-protocol", wanted) {
                    let _ = write_http_error(&mut stream, 400, "Bad Request");
                    return Err(Error::InvalidFrame(
                        "websocket subprotocol not offered".into(),
                    ));
                }
                Some(wanted.as_str())
            }
            None => None,
        };

        let mut response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n",
            accept_key(key.trim())
        );
        if let Some(protocol) = selected {
            response.push_str(&format!("Sec-WebSocket-Protocol: {protocol}\r\n"));
        }
        response.push_str("\r\n");
        stream
            .write_all(response.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|error| Error::Transport(format!("websocket response: {error}")))?;

        Ok(Self {
            inner: stream,
            max_message_bytes: config.max_message_bytes,
            mask_outgoing: false,
            require_masked_incoming: true,
            peer,
            close_sent: false,
        })
    }

    /// Send one binary message.
    pub fn send_binary(&mut self, payload: &[u8]) -> Result<()> {
        if payload.len() > self.max_message_bytes {
            return Err(Error::FrameTooLarge {
                len: payload.len(),
                max: self.max_message_bytes,
            });
        }
        let mut header = Vec::with_capacity(14);
        header.push(0x80 | OP_BINARY);
        let mask_bit = if self.mask_outgoing { 0x80 } else { 0 };
        match payload.len() {
            len if len < 126 => header.push(mask_bit | len as u8),
            len if len <= u16::MAX as usize => {
                header.push(mask_bit | 126);
                header.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                header.push(mask_bit | 127);
                header.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }

        let mask = if self.mask_outgoing {
            let mut mask = [0u8; 4];
            getrandom::fill(&mut mask)
                .map_err(|error| Error::RandomSource(format!("websocket mask: {error}")))?;
            header.extend_from_slice(&mask);
            Some(mask)
        } else {
            None
        };
        self.inner
            .write_all(&header)
            .map_err(|error| Error::Transport(format!("websocket write: {error}")))?;
        match mask {
            None => self
                .inner
                .write_all(payload)
                .map_err(|error| Error::Transport(format!("websocket write: {error}")))?,
            Some(mask) => {
                let mut buffer = [0u8; 8192];
                for (index, chunk) in payload.chunks(buffer.len()).enumerate() {
                    let offset = index * buffer.len();
                    buffer[..chunk.len()].copy_from_slice(chunk);
                    apply_mask(&mut buffer[..chunk.len()], mask, offset);
                    self.inner
                        .write_all(&buffer[..chunk.len()])
                        .map_err(|error| Error::Transport(format!("websocket write: {error}")))?;
                }
            }
        }
        self.inner
            .flush()
            .map_err(|error| Error::Transport(format!("websocket flush: {error}")))
    }

    /// Receive one binary message, answering ping and close frames.
    pub fn recv_binary(&mut self) -> Result<Vec<u8>> {
        loop {
            let mut head = [0u8; 2];
            self.inner
                .read_exact(&mut head)
                .map_err(|error| Error::Transport(format!("websocket read: {error}")))?;
            let fin = head[0] & 0x80 != 0;
            let rsv = head[0] & 0x70;
            let opcode = head[0] & 0x0f;
            let masked = head[1] & 0x80 != 0;
            let short_len = head[1] & 0x7f;

            if rsv != 0 {
                return Err(Error::InvalidFrame(
                    "websocket reserved bits are set".into(),
                ));
            }
            if !fin && opcode >= OP_CLOSE {
                return Err(Error::InvalidFrame(
                    "fragmented websocket control frame".into(),
                ));
            }
            let len = match short_len {
                126 => {
                    let mut bytes = [0u8; 2];
                    self.read_exact(&mut bytes)?;
                    u16::from_be_bytes(bytes) as u64
                }
                127 => {
                    let mut bytes = [0u8; 8];
                    self.read_exact(&mut bytes)?;
                    let len = u64::from_be_bytes(bytes);
                    if len & (1 << 63) != 0 {
                        return Err(Error::InvalidFrame(
                            "websocket length has the high bit set".into(),
                        ));
                    }
                    len
                }
                len => len as u64,
            };
            if opcode >= OP_CLOSE && len > 125 {
                return Err(Error::InvalidFrame(
                    "websocket control frame is too long".into(),
                ));
            }
            if len > self.max_message_bytes as u64 {
                return Err(Error::FrameTooLarge {
                    len: usize::try_from(len).unwrap_or(usize::MAX),
                    max: self.max_message_bytes,
                });
            }
            if self.require_masked_incoming && !masked {
                return Err(Error::InvalidFrame(
                    "client websocket frame is not masked".into(),
                ));
            }
            if !self.require_masked_incoming && masked {
                return Err(Error::InvalidFrame(
                    "server websocket frame is masked".into(),
                ));
            }
            let mask = if masked {
                let mut mask = [0u8; 4];
                self.read_exact(&mut mask)?;
                Some(mask)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            self.inner
                .read_exact(&mut payload)
                .map_err(|error| Error::Transport(format!("websocket read: {error}")))?;
            if let Some(mask) = mask {
                apply_mask(&mut payload, mask, 0);
            }

            match opcode {
                OP_BINARY => {
                    if !fin {
                        return Err(Error::InvalidFrame(
                            "fragmented websocket messages are unsupported".into(),
                        ));
                    }
                    return Ok(payload);
                }
                OP_TEXT => {
                    return Err(Error::InvalidFrame(
                        "websocket text frame is not valid Replicord".into(),
                    ))
                }
                OP_CONTINUATION => {
                    return Err(Error::InvalidFrame(
                        "fragmented websocket messages are unsupported".into(),
                    ))
                }
                OP_PING => {
                    self.send_control(OP_PONG, &payload)?;
                }
                OP_PONG => {}
                OP_CLOSE => {
                    if !self.close_sent {
                        let _ = self.send_control(OP_CLOSE, &[]);
                    }
                    return Err(Error::Transport("websocket peer closed".into()));
                }
                other => {
                    return Err(Error::InvalidFrame(format!(
                        "unsupported websocket opcode {other}"
                    )))
                }
            }
        }
    }

    fn read_exact(&mut self, buffer: &mut [u8]) -> Result<()> {
        self.inner
            .read_exact(buffer)
            .map_err(|error| Error::Transport(format!("websocket read: {error}")))
    }

    fn send_control(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        if payload.len() > 125 {
            return Err(Error::InvalidFrame(
                "websocket control payload is too long".into(),
            ));
        }
        let mut header = Vec::with_capacity(10);
        header.push(0x80 | opcode);
        let mask_bit = if self.mask_outgoing { 0x80 } else { 0 };
        header.push(mask_bit | payload.len() as u8);
        let mask = if self.mask_outgoing {
            let mut mask = [0u8; 4];
            getrandom::fill(&mut mask)
                .map_err(|error| Error::RandomSource(format!("websocket mask: {error}")))?;
            header.extend_from_slice(&mask);
            Some(mask)
        } else {
            None
        };
        self.inner
            .write_all(&header)
            .map_err(|error| Error::Transport(format!("websocket write: {error}")))?;
        let mut payload = payload.to_vec();
        if let Some(mask) = mask {
            apply_mask(&mut payload, mask, 0);
        }
        self.inner
            .write_all(&payload)
            .and_then(|()| self.inner.flush())
            .map_err(|error| Error::Transport(format!("websocket write: {error}")))?;
        if opcode == OP_CLOSE {
            self.close_sent = true;
        }
        Ok(())
    }
}

impl<S: Read + Write> MessageStream for WebSocketStream<S> {
    fn send_frame(&mut self, frame: &[u8]) -> Result<()> {
        self.send_binary(frame)
    }

    fn recv_frame(&mut self) -> Result<Vec<u8>> {
        self.recv_binary()
    }

    fn authenticated_peer(&self) -> Option<PeerId> {
        self.peer
    }
}

fn apply_mask(payload: &mut [u8], mask: [u8; 4], offset: usize) {
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[(offset + index) & 3];
    }
}

/// `Sec-WebSocket-Accept` for a client key.
pub fn accept_key(key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(GUID.as_bytes());
    BASE64.encode(hasher.finalize())
}

fn validate_config(config: &WebSocketConfig) -> Result<()> {
    if config.max_message_bytes == 0 {
        return Err(Error::InvalidFrame(
            "websocket max_message_bytes must be greater than zero".into(),
        ));
    }
    if !config.path.starts_with('/') {
        return Err(Error::InvalidFrame(
            "websocket path must start with /".into(),
        ));
    }
    if config.path.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return Err(Error::InvalidFrame(
            "websocket path contains a control character".into(),
        ));
    }
    Ok(())
}

fn read_http_head<S: Read>(stream: &mut S) -> Result<String> {
    let mut bytes = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while !bytes.ends_with(b"\r\n\r\n") {
        if bytes.len() >= MAX_HANDSHAKE_BYTES {
            return Err(Error::InvalidFrame(
                "websocket handshake headers are too large".into(),
            ));
        }
        stream
            .read_exact(&mut byte)
            .map_err(|error| Error::Transport(format!("websocket handshake: {error}")))?;
        bytes.push(byte[0]);
    }
    String::from_utf8(bytes)
        .map_err(|_| Error::InvalidFrame("websocket handshake is not UTF-8".into()))
}

struct Request {
    target: String,
    headers: Vec<(String, String)>,
}

fn parse_request(head: &str) -> Result<Request> {
    let mut lines = head.split("\r\n");
    let line = lines
        .next()
        .ok_or_else(|| Error::InvalidFrame("empty websocket request".into()))?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method != "GET" || version != "HTTP/1.1" || target.is_empty() {
        return Err(Error::InvalidFrame(
            "malformed websocket request line".into(),
        ));
    }
    Ok(Request {
        target: target.into(),
        headers: parse_headers(lines)?,
    })
}

fn parse_response(head: &str) -> Result<(u16, Vec<(String, String)>)> {
    let mut lines = head.split("\r\n");
    let line = lines
        .next()
        .ok_or_else(|| Error::InvalidFrame("empty websocket response".into()))?;
    let mut parts = line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let status = parts
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| Error::InvalidFrame("malformed websocket status".into()))?;
    if version != "HTTP/1.1" {
        return Err(Error::InvalidFrame(
            "websocket response is not HTTP/1.1".into(),
        ));
    }
    Ok((status, parse_headers(lines)?))
}

fn parse_headers<'a>(lines: impl Iterator<Item = &'a str>) -> Result<Vec<(String, String)>> {
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| Error::InvalidFrame("malformed websocket header".into()))?;
        if name.is_empty() || name.bytes().any(|byte| byte <= b' ' || byte == b':') {
            return Err(Error::InvalidFrame(
                "malformed websocket header name".into(),
            ));
        }
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    Ok(headers)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header, _)| header == name)
        .map(|(_, value)| value.as_str())
}

fn header_contains(headers: &[(String, String)], name: &str, token: &str) -> bool {
    headers
        .iter()
        .filter(|(header, _)| header == name)
        .flat_map(|(_, value)| value.split(','))
        .any(|candidate| candidate.trim().eq_ignore_ascii_case(token))
}

fn write_http_error<S: Write>(stream: &mut S, status: u16, reason: &str) -> std::io::Result<()> {
    let response =
        format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_key_matches_rfc_6455() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn masking_is_symmetric() {
        let mut data = b"replicord".to_vec();
        let mask = [1, 2, 3, 4];
        apply_mask(&mut data, mask, 0);
        assert_ne!(data, b"replicord");
        apply_mask(&mut data, mask, 0);
        assert_eq!(data, b"replicord");
    }

    #[test]
    fn oversized_declared_message_is_rejected_before_allocation() {
        let (left, mut right) = pair();
        let mut stream = WebSocketStream {
            inner: left,
            max_message_bytes: 8,
            mask_outgoing: true,
            require_masked_incoming: false,
            peer: None,
            close_sent: false,
        };
        // A server-to-client binary frame declaring 1 MiB.
        let mut frame = vec![0x82, 127];
        frame.extend_from_slice(&(1024u64 * 1024).to_be_bytes());
        right.write_all(&frame).expect("write raw");
        assert!(matches!(
            stream.recv_binary(),
            Err(Error::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn ping_is_answered_and_then_the_message_arrives() {
        let (left, mut right) = pair();
        let mut stream = WebSocketStream {
            inner: left,
            max_message_bytes: 1024,
            mask_outgoing: false,
            require_masked_incoming: true,
            peer: None,
            close_sent: false,
        };
        // Client sends an unmasked ping? Clients must mask, so mask it.
        let mut ping = vec![0x89, 0x80 | 4];
        let mask = [9u8, 8, 7, 6];
        ping.extend_from_slice(&mask);
        let mut payload = b"ping".to_vec();
        apply_mask(&mut payload, mask, 0);
        ping.extend_from_slice(&payload);
        // Then a masked binary message "ok".
        let mut binary = vec![0x82, 0x80 | 2];
        binary.extend_from_slice(&mask);
        let mut body = b"ok".to_vec();
        apply_mask(&mut body, mask, 0);
        binary.extend_from_slice(&body);
        right.write_all(&ping).expect("write ping");
        right.write_all(&binary).expect("write binary");

        assert_eq!(stream.recv_binary().expect("message"), b"ok");
        let mut pong = [0u8; 2];
        right.read_exact(&mut pong).expect("pong header");
        assert_eq!(pong[0], 0x8a);
    }

    fn masked(opcode: u8, fin: bool, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![
            (if fin { 0x80 } else { 0 }) | opcode,
            0x80 | payload.len() as u8,
        ];
        let mask = [3u8, 1, 4, 1];
        frame.extend_from_slice(&mask);
        let mut body = payload.to_vec();
        apply_mask(&mut body, mask, 0);
        frame.extend_from_slice(&body);
        frame
    }

    #[test]
    fn fragmented_and_text_frames_are_rejected() {
        let (left, mut right) = pair();
        let mut stream = WebSocketStream {
            inner: left,
            max_message_bytes: 1024,
            mask_outgoing: false,
            require_masked_incoming: true,
            peer: None,
            close_sent: false,
        };
        right
            .write_all(&masked(OP_BINARY, false, b"part"))
            .expect("write");
        assert!(matches!(
            stream.recv_binary(),
            Err(Error::InvalidFrame(message)) if message.contains("fragmented")
        ));
        right
            .write_all(&masked(OP_TEXT, true, b"text"))
            .expect("write");
        assert!(matches!(
            stream.recv_binary(),
            Err(Error::InvalidFrame(message)) if message.contains("text")
        ));
    }

    #[test]
    fn a_client_frame_must_be_masked() {
        let (left, mut right) = pair();
        let mut stream = WebSocketStream {
            inner: left,
            max_message_bytes: 1024,
            mask_outgoing: false,
            require_masked_incoming: true,
            peer: None,
            close_sent: false,
        };
        right.write_all(&[0x82, 1, b'x']).expect("write");
        assert!(matches!(
            stream.recv_binary(),
            Err(Error::InvalidFrame(message)) if message.contains("not masked")
        ));
    }

    #[test]
    fn close_frame_ends_the_stream() {
        let (left, mut right) = pair();
        let mut stream = WebSocketStream {
            inner: left,
            max_message_bytes: 1024,
            mask_outgoing: false,
            require_masked_incoming: true,
            peer: None,
            close_sent: false,
        };
        right
            .write_all(&masked(OP_CLOSE, true, &1000u16.to_be_bytes()))
            .expect("write");
        assert!(matches!(stream.recv_binary(), Err(Error::Transport(_))));
    }

    #[test]
    fn a_control_frame_cannot_carry_more_than_125_bytes() {
        let (left, mut right) = pair();
        let mut stream = WebSocketStream {
            inner: left,
            max_message_bytes: 1024,
            mask_outgoing: false,
            require_masked_incoming: true,
            peer: None,
            close_sent: false,
        };
        let mut frame = vec![0x89, 0x80 | 126, 0, 126];
        frame.extend_from_slice(&[1, 2, 3, 4]);
        frame.extend(std::iter::repeat_n(0u8, 126));
        right.write_all(&frame).expect("write");
        assert!(matches!(
            stream.recv_binary(),
            Err(Error::InvalidFrame(message)) if message.contains("control")
        ));
    }

    #[cfg(unix)]
    fn pair() -> (
        std::os::unix::net::UnixStream,
        std::os::unix::net::UnixStream,
    ) {
        std::os::unix::net::UnixStream::pair().expect("socket pair")
    }
}
