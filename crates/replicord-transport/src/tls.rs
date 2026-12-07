//! Transport security: TCP with mutual TLS using pinned, self-signed Ed25519
//! certificates.
//!
//! Each replica owns a certificate and private key. Peers pin the certificates
//! they accept; there is no certificate authority and no name-based public
//! trust. The transport exposes the SHA-256 of the verified peer certificate as
//! the peer identity, which the sync driver compares with the identity claimed
//! in the protocol handshake.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use replicord_core::{Error, MessageStream, PeerId, Result};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
use sha2::{Digest, Sha256};

use crate::{read_frame, write_frame, MAX_FRAME_BYTES};

/// ALPN identifier for this protocol generation.
pub const ALPN: &[u8] = b"replicord/1";
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(60);

fn transport_error(error: impl std::fmt::Display) -> Error {
    Error::Transport(error.to_string())
}

// The ring provider is used because it needs no C toolchain; the deprecation
// note is about post-quantum key exchange, which this transport does not use.
// Applications may install a different provider before the first connection.
#[allow(deprecated)]
fn install_provider() {
    // Safe to call repeatedly; only the first installation wins.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Identity of the holder of a certificate: SHA-256 over the DER encoding.
pub fn peer_id_for_certificate(certificate: &CertificateDer<'_>) -> PeerId {
    let digest = Sha256::digest(certificate.as_ref());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&digest);
    PeerId::from_bytes(bytes)
}

/// A replica's certificate and private key.
pub struct TlsCredentials {
    certificate: CertificateDer<'static>,
    private_key: PrivateKeyDer<'static>,
    peer_id: PeerId,
}

impl Clone for TlsCredentials {
    fn clone(&self) -> Self {
        Self {
            certificate: self.certificate.clone(),
            private_key: self.private_key.clone_key(),
            peer_id: self.peer_id,
        }
    }
}

impl std::fmt::Debug for TlsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsCredentials")
            .field("peer_id", &self.peer_id)
            .finish_non_exhaustive()
    }
}

impl TlsCredentials {
    /// Generate a self-signed Ed25519 certificate with a DNS SAN.
    ///
    /// `name` must be the name the remote side uses as its TLS server name, and
    /// is what the `ServerName` in the peer's configuration must match.
    pub fn generate(name: &str) -> Result<Self> {
        install_provider();
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)
            .map_err(|error| transport_error(format!("generate key: {error}")))?;
        let params = rcgen::CertificateParams::new(vec![name.to_owned()])
            .map_err(|error| transport_error(format!("certificate parameters: {error}")))?;
        let certificate = params
            .self_signed(&key)
            .map_err(|error| transport_error(format!("self-sign certificate: {error}")))?;
        let der = certificate.der().clone();
        let peer_id = peer_id_for_certificate(&der);
        Ok(Self {
            certificate: der,
            private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            peer_id,
        })
    }

    /// Build credentials from a DER certificate and a PKCS#8 DER private key.
    pub fn from_der(certificate: Vec<u8>, private_key: Vec<u8>) -> Result<Self> {
        let certificate = CertificateDer::from(certificate);
        let peer_id = peer_id_for_certificate(&certificate);
        Ok(Self {
            certificate,
            private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key)),
            peer_id,
        })
    }

    /// The replica identity bound to this certificate.
    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    /// DER certificate to pin on peers.
    pub fn certificate(&self) -> &CertificateDer<'static> {
        &self.certificate
    }

    /// DER private key; never share it.
    pub fn private_key(&self) -> &PrivateKeyDer<'static> {
        &self.private_key
    }
}

/// Configuration shared by dialing and listening peers.
#[derive(Clone, Debug)]
pub struct TlsConfig {
    /// This peer's certificate and key.
    pub credentials: TlsCredentials,
    /// Certificates accepted as peers. Pinning is exact: a certificate that is
    /// not in this list is rejected during the handshake.
    pub trusted_peers: Vec<CertificateDer<'static>>,
    /// Expected DNS name of the listening peer (the SAN in its certificate).
    pub server_name: String,
    /// Largest accepted or sent frame.
    pub max_frame_bytes: usize,
    /// Handshake deadline; `None` waits indefinitely.
    pub handshake_timeout: Option<Duration>,
    /// Applied to the socket after the handshake; `None` blocks indefinitely.
    pub io_timeout: Option<Duration>,
}

impl TlsConfig {
    /// Build a configuration with default limits.
    pub fn new(
        credentials: TlsCredentials,
        trusted_peers: Vec<CertificateDer<'static>>,
        server_name: &str,
    ) -> Self {
        Self {
            credentials,
            trusted_peers,
            server_name: server_name.to_owned(),
            max_frame_bytes: MAX_FRAME_BYTES,
            handshake_timeout: Some(DEFAULT_HANDSHAKE_TIMEOUT),
            io_timeout: Some(DEFAULT_IO_TIMEOUT),
        }
    }

    fn root_store(&self) -> Result<RootCertStore> {
        let mut roots = RootCertStore::empty();
        for certificate in &self.trusted_peers {
            roots
                .add(certificate.clone())
                .map_err(|error| transport_error(format!("trusted certificate: {error}")))?;
        }
        Ok(roots)
    }

    fn client_config(&self) -> Result<Arc<ClientConfig>> {
        install_provider();
        let roots = self.root_store()?;
        let mut config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_client_auth_cert(
                vec![self.credentials.certificate.clone()],
                self.credentials.private_key.clone_key(),
            )
            .map_err(|error| transport_error(format!("client certificate: {error}")))?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        Ok(Arc::new(config))
    }

    fn server_config(&self) -> Result<Arc<ServerConfig>> {
        install_provider();
        let roots = self.root_store()?;
        let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots))
            .build()
            .map_err(|error| transport_error(format!("client verifier: {error}")))?;
        let mut config = ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![self.credentials.certificate.clone()],
                self.credentials.private_key.clone_key(),
            )
            .map_err(|error| transport_error(format!("server certificate: {error}")))?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        Ok(Arc::new(config))
    }
}

enum Connection {
    Client(StreamOwned<ClientConnection, TcpStream>),
    Server(StreamOwned<ServerConnection, TcpStream>),
}

impl Read for Connection {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Connection::Client(stream) => stream.read(buffer),
            Connection::Server(stream) => stream.read(buffer),
        }
    }
}

impl Write for Connection {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        match self {
            Connection::Client(stream) => stream.write(buffer),
            Connection::Server(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Connection::Client(stream) => stream.flush(),
            Connection::Server(stream) => stream.flush(),
        }
    }
}

/// An authenticated, encrypted message stream.
pub struct TlsStream {
    connection: Connection,
    peer_id: PeerId,
    max_frame_bytes: usize,
}

impl TlsStream {
    /// Identity proven by the peer certificate.
    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }
}

impl std::io::Read for TlsStream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.connection.read(buffer)
    }
}

impl std::io::Write for TlsStream {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.connection.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.connection.flush()
    }
}

impl MessageStream for TlsStream {
    fn send_frame(&mut self, frame: &[u8]) -> Result<()> {
        write_frame(&mut self.connection, frame, self.max_frame_bytes)
    }

    fn recv_frame(&mut self) -> Result<Vec<u8>> {
        read_frame(&mut self.connection, self.max_frame_bytes)
    }

    fn authenticated_peer(&self) -> Option<PeerId> {
        Some(self.peer_id)
    }
}

fn negotiate_client(
    mut stream: StreamOwned<ClientConnection, TcpStream>,
    io_timeout: Option<Duration>,
) -> Result<TlsStream> {
    stream
        .conn
        .complete_io(&mut stream.sock)
        .map_err(|error| transport_error(format!("TLS handshake: {error}")))?;
    if stream.conn.alpn_protocol() != Some(ALPN) {
        return Err(transport_error("peer did not negotiate replicord/1"));
    }
    let peer_id = stream
        .conn
        .peer_certificates()
        .and_then(|certificates| certificates.first())
        .map(peer_id_for_certificate)
        .ok_or_else(|| Error::UnauthorizedPeer {
            peer: "peer presented no certificate".into(),
        })?;
    let _ = stream.sock.set_read_timeout(io_timeout);
    let _ = stream.sock.set_write_timeout(io_timeout);
    Ok(TlsStream {
        connection: Connection::Client(stream),
        peer_id,
        max_frame_bytes: MAX_FRAME_BYTES,
    })
}

/// Dial a peer over TCP and complete a mutual TLS handshake.
pub fn connect(addr: impl ToSocketAddrs, config: &TlsConfig) -> Result<TlsStream> {
    install_provider();
    let socket = TcpStream::connect(addr).map_err(transport_error)?;
    socket
        .set_nodelay(true)
        .map_err(|error| transport_error(format!("TCP_NODELAY: {error}")))?;
    if let Some(timeout) = config.handshake_timeout {
        socket
            .set_read_timeout(Some(timeout))
            .map_err(transport_error)?;
        socket
            .set_write_timeout(Some(timeout))
            .map_err(transport_error)?;
    }
    let server_name = ServerName::try_from(config.server_name.clone())
        .map_err(|_| transport_error("invalid TLS server name"))?;
    let connection = ClientConnection::new(config.client_config()?, server_name)
        .map_err(|error| transport_error(format!("client connection: {error}")))?;
    let mut stream = negotiate_client(StreamOwned::new(connection, socket), config.io_timeout)?;
    stream.max_frame_bytes = config.max_frame_bytes;
    Ok(stream)
}

/// A listening socket that authenticates every accepted peer.
pub struct TlsListener {
    listener: TcpListener,
    config: Arc<ServerConfig>,
    max_frame_bytes: usize,
    handshake_timeout: Option<Duration>,
    io_timeout: Option<Duration>,
}

impl TlsListener {
    /// Bound address, useful when listening on port zero.
    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.listener.local_addr()
    }

    /// Wait for a peer and complete the authenticated handshake.
    pub fn accept(&self) -> Result<TlsStream> {
        let (socket, _) = self.listener.accept().map_err(transport_error)?;
        socket
            .set_nodelay(true)
            .map_err(|error| transport_error(format!("TCP_NODELAY: {error}")))?;
        if let Some(timeout) = self.handshake_timeout {
            socket
                .set_read_timeout(Some(timeout))
                .map_err(transport_error)?;
            socket
                .set_write_timeout(Some(timeout))
                .map_err(transport_error)?;
        }
        let connection = ServerConnection::new(Arc::clone(&self.config))
            .map_err(|error| transport_error(format!("server connection: {error}")))?;
        let mut stream = StreamOwned::new(connection, socket);
        stream
            .conn
            .complete_io(&mut stream.sock)
            .map_err(|error| transport_error(format!("TLS handshake: {error}")))?;
        if stream.conn.alpn_protocol() != Some(ALPN) {
            return Err(transport_error("peer did not negotiate replicord/1"));
        }
        let peer_id = stream
            .conn
            .peer_certificates()
            .and_then(|certificates| certificates.first())
            .map(peer_id_for_certificate)
            .ok_or_else(|| Error::UnauthorizedPeer {
                peer: "peer presented no certificate".into(),
            })?;
        let _ = stream.sock.set_read_timeout(self.io_timeout);
        let _ = stream.sock.set_write_timeout(self.io_timeout);
        Ok(TlsStream {
            connection: Connection::Server(stream),
            peer_id,
            max_frame_bytes: self.max_frame_bytes,
        })
    }
}

/// Listen for peers. Every accepted connection must present a pinned
/// certificate and is rejected otherwise.
pub fn listen(addr: impl ToSocketAddrs, config: &TlsConfig) -> Result<TlsListener> {
    let listener = TcpListener::bind(addr).map_err(transport_error)?;
    Ok(TlsListener {
        listener,
        config: config.server_config()?,
        max_frame_bytes: config.max_frame_bytes,
        handshake_timeout: config.handshake_timeout,
        io_timeout: config.io_timeout,
    })
}
