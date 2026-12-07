//! Plain TCP, Unix-socket, and process-stdio carriers.
//!
//! Replicord does not care what moves the bytes. These helpers cover the
//! common cases; a WireGuard interface, SSH tunnel, `socat`, `cloudflared
//! access tcp`, or a WebSocket bridge all end in one of them.

use std::net::{SocketAddr, TcpListener as StdTcpListener, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use replicord_core::{Error, Result};

use crate::{FramedStream, MAX_FRAME_BYTES};

/// Socket and framing options shared by the stream carriers.
#[derive(Clone, Debug)]
pub struct StreamConfig {
    /// Time allowed to establish a TCP connection.
    pub connect_timeout: Duration,
    /// Per-read socket timeout. `None` waits indefinitely.
    pub read_timeout: Option<Duration>,
    /// Per-write socket timeout. `None` waits indefinitely.
    pub write_timeout: Option<Duration>,
    /// Largest frame accepted or sent.
    pub max_frame_bytes: usize,
    /// Disable Nagle's algorithm (TCP only).
    pub nodelay: bool,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            read_timeout: Some(Duration::from_secs(60)),
            write_timeout: Some(Duration::from_secs(60)),
            max_frame_bytes: MAX_FRAME_BYTES,
            nodelay: true,
        }
    }
}

impl StreamConfig {
    fn validate(&self) -> Result<()> {
        if self.max_frame_bytes == 0 {
            return Err(Error::Transport(
                "max_frame_bytes must be greater than zero".into(),
            ));
        }
        Ok(())
    }
}

/// Dial a TCP peer and frame the connection.
pub fn connect_tcp(
    addr: impl ToSocketAddrs,
    config: &StreamConfig,
) -> Result<FramedStream<TcpStream, TcpStream>> {
    config.validate()?;
    let stream = connect_with_deadline(addr, config.connect_timeout)?;
    configure(&stream, config)?;
    split(stream, config)
}

fn connect_with_deadline(addr: impl ToSocketAddrs, timeout: Duration) -> Result<TcpStream> {
    let addresses: Vec<SocketAddr> = addr
        .to_socket_addrs()
        .map_err(|error| Error::Transport(format!("resolve: {error}")))?
        .collect();
    if addresses.is_empty() {
        return Err(Error::Transport("no addresses to connect to".into()));
    }
    let deadline = Instant::now() + timeout;
    let mut last = None;
    for address in addresses {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = Some(error),
        }
    }
    Err(Error::Transport(match last {
        Some(error) => format!("connect: {error}"),
        None => "connect timed out".into(),
    }))
}

fn configure(stream: &TcpStream, config: &StreamConfig) -> Result<()> {
    if config.nodelay {
        stream
            .set_nodelay(true)
            .map_err(|error| Error::Transport(format!("TCP_NODELAY: {error}")))?;
    }
    stream
        .set_read_timeout(config.read_timeout)
        .map_err(|error| Error::Transport(format!("read timeout: {error}")))?;
    stream
        .set_write_timeout(config.write_timeout)
        .map_err(|error| Error::Transport(format!("write timeout: {error}")))?;
    Ok(())
}

fn split(stream: TcpStream, config: &StreamConfig) -> Result<FramedStream<TcpStream, TcpStream>> {
    let writer = stream
        .try_clone()
        .map_err(|error| Error::Transport(format!("clone socket: {error}")))?;
    Ok(FramedStream::new(stream, writer).with_max_frame_bytes(config.max_frame_bytes))
}

/// A listening TCP socket that yields framed connections.
pub struct TcpListener {
    listener: StdTcpListener,
    config: StreamConfig,
}

impl TcpListener {
    /// Bind an address. Port 0 asks the operating system to choose.
    pub fn bind(addr: impl ToSocketAddrs, config: StreamConfig) -> Result<Self> {
        config.validate()?;
        let listener = StdTcpListener::bind(addr)
            .map_err(|error| Error::Transport(format!("bind: {error}")))?;
        Ok(Self { listener, config })
    }

    /// The bound address, including the chosen port.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.listener
            .local_addr()
            .map_err(|error| Error::Transport(format!("local_addr: {error}")))
    }

    /// Block until a peer connects.
    pub fn accept(&self) -> Result<FramedStream<TcpStream, TcpStream>> {
        let (stream, _) = self
            .listener
            .accept()
            .map_err(|error| Error::Transport(format!("accept: {error}")))?;
        configure(&stream, &self.config)?;
        split(stream, &self.config)
    }
}

/// Take over an already-connected TCP socket.
pub fn from_tcp_stream(
    stream: TcpStream,
    config: &StreamConfig,
) -> Result<FramedStream<TcpStream, TcpStream>> {
    config.validate()?;
    configure(&stream, config)?;
    split(stream, config)
}

/// Frame this process's standard input and output.
///
/// Useful when a tunnel owns the socket and runs this process as its child,
/// for example `cloudflared access tcp ... --stdio` or `ssh host replicord`.
pub fn stdio() -> FramedStream<std::io::Stdin, std::io::Stdout> {
    FramedStream::new(std::io::stdin(), std::io::stdout())
}

#[cfg(unix)]
mod unix {
    use std::os::unix::net::{UnixListener as StdUnixListener, UnixStream};
    use std::path::Path;

    use replicord_core::{Error, Result};

    use super::StreamConfig;
    use crate::FramedStream;

    fn configure(stream: &UnixStream, config: &StreamConfig) -> Result<()> {
        stream
            .set_read_timeout(config.read_timeout)
            .map_err(|error| Error::Transport(format!("read timeout: {error}")))?;
        stream
            .set_write_timeout(config.write_timeout)
            .map_err(|error| Error::Transport(format!("write timeout: {error}")))?;
        Ok(())
    }

    fn split(
        stream: UnixStream,
        config: &StreamConfig,
    ) -> Result<FramedStream<UnixStream, UnixStream>> {
        let writer = stream
            .try_clone()
            .map_err(|error| Error::Transport(format!("clone socket: {error}")))?;
        Ok(FramedStream::new(stream, writer).with_max_frame_bytes(config.max_frame_bytes))
    }

    /// Connect to a Unix-domain socket.
    pub fn connect_unix(
        path: impl AsRef<Path>,
        config: &StreamConfig,
    ) -> Result<FramedStream<UnixStream, UnixStream>> {
        if config.max_frame_bytes == 0 {
            return Err(Error::Transport(
                "max_frame_bytes must be greater than zero".into(),
            ));
        }
        let stream = UnixStream::connect(path)
            .map_err(|error| Error::Transport(format!("unix connect: {error}")))?;
        configure(&stream, config)?;
        split(stream, config)
    }

    /// A listening Unix-domain socket that yields framed connections.
    pub struct UnixListener {
        listener: StdUnixListener,
        config: StreamConfig,
    }

    impl UnixListener {
        /// Bind a filesystem path.
        pub fn bind(path: impl AsRef<Path>, config: StreamConfig) -> Result<Self> {
            if config.max_frame_bytes == 0 {
                return Err(Error::Transport(
                    "max_frame_bytes must be greater than zero".into(),
                ));
            }
            let listener = StdUnixListener::bind(path)
                .map_err(|error| Error::Transport(format!("unix bind: {error}")))?;
            Ok(Self { listener, config })
        }

        /// Block until a peer connects.
        pub fn accept(&self) -> Result<FramedStream<UnixStream, UnixStream>> {
            let (stream, _) = self
                .listener
                .accept()
                .map_err(|error| Error::Transport(format!("unix accept: {error}")))?;
            configure(&stream, &self.config)?;
            split(stream, &self.config)
        }
    }

    /// Frame an already-connected Unix-domain socket.
    pub fn from_unix_stream(
        stream: UnixStream,
        config: &StreamConfig,
    ) -> Result<FramedStream<UnixStream, UnixStream>> {
        configure(&stream, config)?;
        split(stream, config)
    }
}

#[cfg(unix)]
pub use unix::{connect_unix, from_unix_stream, UnixListener};
