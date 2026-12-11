use std::{
    fmt, io,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use rlbot_flat::{
    flat::{CoreMessage, CorePacket, InterfaceMessage, InterfacePacket, InterfacePacketRef},
    planus::{self, ReadAsRoot},
};
use thiserror::Error;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_hrtime::sleep;

/// The number of connection attempts that `connect_rlbot` makes.
const CONNECT_ATTEMPTS: u32 = 4;

/// The delay before the first retry. Each later retry doubles the delay.
const CONNECT_RETRY_BASE: Duration = Duration::from_millis(500);

#[derive(Error, Debug)]
pub enum PacketBuildError {
    #[error("payload is {0} bytes and does not fit in a 2-byte length prefix")]
    PayloadTooLarge(usize),
}

/// Add the 2-byte big-endian length prefix to a flatbuffer payload.
fn frame_payload(payload: &[u8]) -> Result<Vec<u8>, PacketBuildError> {
    let payload_len = u16::try_from(payload.len())
        .map_err(|_| PacketBuildError::PayloadTooLarge(payload.len()))?;

    let mut packet = Vec::with_capacity(2 + payload.len());
    packet.extend_from_slice(&payload_len.to_be_bytes());
    packet.extend_from_slice(payload);
    Ok(packet)
}

fn build_packet_payload(
    packet: CoreMessage,
    builder: &mut planus::Builder,
) -> Result<Vec<u8>, PacketBuildError> {
    builder.clear();
    let packet: CorePacket = packet.into();
    frame_payload(builder.finish(packet, None))
}

#[derive(Error, Debug)]
pub enum PacketParseError {
    #[error("cannot parse the flatbuffer: {0}")]
    InvalidFlatbuffer(#[from] planus::Error),
}

/// The operation that found a closed connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoContext {
    Read,
    Write,
}

impl fmt::Display for IoContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read => formatter.write_str("read"),
            Self::Write => formatter.write_str("write"),
        }
    }
}

#[derive(Error, Debug)]
pub enum RLBotError {
    #[error("cannot connect to RLBot Core at {addr} (attempts: {attempts}): {source}")]
    Connect {
        addr: SocketAddr,
        attempts: u32,
        #[source]
        source: io::Error,
    },
    #[error("cannot set TCP_NODELAY on the RLBot Core socket at {addr}: {source}")]
    ConfigureSocket {
        addr: SocketAddr,
        #[source]
        source: io::Error,
    },
    #[error("cannot read from RLBot Core: {source}")]
    Read {
        #[source]
        source: io::Error,
    },
    #[error("cannot write to RLBot Core: {source}")]
    Write {
        #[source]
        source: io::Error,
    },
    #[error("RLBot Core closed the connection during a {context}: {source}")]
    Closed {
        context: IoContext,
        #[source]
        source: io::Error,
    },
    #[error("cannot build a packet for RLBot Core: {source}")]
    PacketBuild {
        #[from]
        source: PacketBuildError,
    },
    #[error("cannot parse a packet from RLBot Core: {source}")]
    PacketParse {
        #[from]
        source: PacketParseError,
    },
}

/// Return true when an I/O error means that the peer is gone.
fn is_disconnect(kind: io::ErrorKind) -> bool {
    use io::ErrorKind::{
        BrokenPipe, ConnectionAborted, ConnectionReset, NotConnected, UnexpectedEof,
    };

    matches!(
        kind,
        UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe | NotConnected
    )
}

fn read_error(source: io::Error) -> RLBotError {
    if is_disconnect(source.kind()) {
        RLBotError::Closed {
            context: IoContext::Read,
            source,
        }
    } else {
        RLBotError::Read { source }
    }
}

fn write_error(source: io::Error) -> RLBotError {
    if is_disconnect(source.kind()) {
        RLBotError::Closed {
            context: IoContext::Write,
            source,
        }
    } else {
        RLBotError::Write { source }
    }
}

pub struct RLBotConnection {
    pub(crate) stream: TcpStream,
    builder: planus::Builder,
    recv_buf: Box<[u8]>,
    recv_pos: usize,
}

impl RLBotConnection {
    const LOCALHOST: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);
    const RECV_BUF_LEN: usize = 2 + u16::MAX as usize;

    async fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), RLBotError> {
        self.stream.write_all(bytes).await.map_err(write_error)?;
        self.stream.flush().await.map_err(write_error)?;
        Ok(())
    }

    /// Send a packet to RLBot Core.
    pub async fn send_packet(&mut self, packet: impl Into<CoreMessage>) -> Result<(), RLBotError> {
        let message: CoreMessage = packet.into();
        let framed = build_packet_payload(message, &mut self.builder)?;
        self.write_bytes(&framed).await
    }

    /// Send a pre-encoded flatbuffer payload to RLBot Core.
    ///
    /// This function adds the 2-byte big-endian length prefix.
    /// It does not change the internal flatbuffer builder.
    /// The match layer can use this hook for a protocol reply that
    /// `send_packet` cannot express.
    pub async fn send_payload(&mut self, payload: &[u8]) -> Result<(), RLBotError> {
        let framed = frame_payload(payload)?;
        self.write_bytes(&framed).await
    }

    /// Receive one packet from RLBot Core.
    ///
    /// A cancelled call keeps the partial packet in `recv_pos`.
    pub async fn recv_packet(&mut self) -> Result<InterfaceMessage, RLBotError> {
        // Keep partial packets when a simulation tick interrupts this read.
        loop {
            let end = self.packet_end();
            if self.recv_pos == end {
                self.recv_pos = 0;
                let packet_ref = InterfacePacketRef::read_as_root(&self.recv_buf[2..end])
                    .map_err(PacketParseError::InvalidFlatbuffer)?;
                let packet =
                    InterfacePacket::try_from(packet_ref).map_err(PacketParseError::from)?;
                return Ok(packet.message);
            }

            let read = self
                .stream
                .read(&mut self.recv_buf[self.recv_pos..end])
                .await
                .map_err(read_error)?;
            if read == 0 {
                return Err(RLBotError::Closed {
                    context: IoContext::Read,
                    source: io::Error::from(io::ErrorKind::UnexpectedEof),
                });
            }
            self.recv_pos += read;
        }
    }

    /// The offset of the last byte of the current packet in `recv_buf`.
    fn packet_end(&self) -> usize {
        if self.recv_pos < 2 {
            2
        } else {
            let payload_len = u16::from_be_bytes([self.recv_buf[0], self.recv_buf[1]]);
            2 + usize::from(payload_len)
        }
    }

    /// Establish a new connection to RLBot Core.
    pub async fn new(rlbot_port: u16) -> Result<Self, RLBotError> {
        let addr = SocketAddr::new(Self::LOCALHOST, rlbot_port);
        let stream = TcpStream::connect(addr)
            .await
            .map_err(|source| RLBotError::Connect {
                addr,
                attempts: 1,
                source,
            })?;
        stream
            .set_nodelay(true)
            .map_err(|source| RLBotError::ConfigureSocket { addr, source })?;

        Ok(Self {
            stream,
            builder: planus::Builder::with_capacity(1024),
            recv_buf: vec![0; Self::RECV_BUF_LEN].into_boxed_slice(),
            recv_pos: 0,
        })
    }
}

/// Connect to RLBot Core and retry a limited number of times.
///
/// This function returns an error after the last attempt.
/// It does not print retry messages.
pub async fn connect_rlbot(rlbot_port: u16) -> Result<RLBotConnection, RLBotError> {
    connect_rlbot_with(rlbot_port, CONNECT_ATTEMPTS, CONNECT_RETRY_BASE).await
}

async fn connect_rlbot_with(
    rlbot_port: u16,
    attempts: u32,
    retry_base: Duration,
) -> Result<RLBotConnection, RLBotError> {
    let addr = SocketAddr::new(RLBotConnection::LOCALHOST, rlbot_port);
    let attempts = attempts.max(1);
    let mut last_source = None;

    for attempt in 1..=attempts {
        match RLBotConnection::new(rlbot_port).await {
            Ok(connection) => return Ok(connection),
            Err(RLBotError::Connect { source, .. }) => {
                last_source = Some(source);
                if attempt < attempts {
                    let factor = 1_u32.checked_shl(attempt - 1).unwrap_or(u32::MAX);
                    sleep(retry_base.saturating_mul(factor)).await;
                }
            }
            Err(error) => return Err(error),
        }
    }

    let source = last_source.unwrap_or_else(|| io::Error::other("no connection attempt was made"));
    Err(RLBotError::Connect {
        addr,
        attempts,
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use rlbot_flat::flat;
    use tokio::net::TcpListener;

    use super::*;

    async fn listener() -> (TcpListener, u16) {
        let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0);
        let listener = TcpListener::bind(addr).await.expect("bind IPv6 loopback");
        let port = listener.local_addr().expect("listener address").port();
        (listener, port)
    }

    fn interface_frame(message: InterfaceMessage) -> Vec<u8> {
        let mut builder = planus::Builder::new();
        let payload = builder.finish(InterfacePacket::from(message), None);
        frame_payload(payload).expect("frame the interface message")
    }

    async fn read_frame(stream: &mut TcpStream) -> Vec<u8> {
        let len = stream.read_u16().await.expect("length prefix");
        let mut payload = vec![0; usize::from(len)];
        stream.read_exact(&mut payload).await.expect("payload");
        payload
    }

    #[tokio::test]
    async fn send_packet_and_recv_packet_use_the_length_prefix() {
        let (listener, port) = listener().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let payload = read_frame(&mut stream).await;
            let packet = CorePacket::try_from(
                flat::CorePacketRef::read_as_root(&payload).expect("core packet root"),
            )
            .expect("core packet");
            assert!(matches!(packet.message, CoreMessage::GamePacket(_)));

            let reply = interface_frame(InterfaceMessage::StartCommand(Box::default()));
            stream.write_all(&reply).await.expect("write reply");
        });

        let mut connection = RLBotConnection::new(port).await.expect("connect");
        connection
            .send_packet(flat::CoreMessage::GamePacket(Box::default()))
            .await
            .expect("send packet");
        let message = connection.recv_packet().await.expect("recv packet");
        assert!(matches!(message, InterfaceMessage::StartCommand(_)));
        server.await.expect("server task");
    }

    #[tokio::test]
    async fn send_payload_adds_the_length_prefix_and_rejects_oversized_payloads() {
        let (listener, port) = listener().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            read_frame(&mut stream).await
        });

        let mut connection = RLBotConnection::new(port).await.expect("connect");
        let oversized = vec![0u8; u16::MAX as usize + 1];
        let error = connection
            .send_payload(&oversized)
            .await
            .expect_err("oversized payload");
        assert!(matches!(
            error,
            RLBotError::PacketBuild {
                source: PacketBuildError::PayloadTooLarge(len)
            } if len == oversized.len()
        ));

        connection
            .send_payload(b"ok")
            .await
            .expect("send raw payload");
        assert_eq!(server.await.expect("server task"), b"ok");
    }

    #[tokio::test]
    async fn recv_packet_keeps_partial_frames_across_cancellation() {
        for split in [1, 5] {
            let (listener, port) = listener().await;
            let frame = interface_frame(InterfaceMessage::StartCommand(Box::default()));
            assert!(
                frame.len() > split,
                "split {split}: frame has {} bytes",
                frame.len()
            );
            let server_frame = frame.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.expect("accept");
                stream
                    .write_all(&server_frame[..split])
                    .await
                    .expect("partial frame");
                // Wait until the client has read and kept the partial bytes.
                read_frame(&mut stream).await;
                stream
                    .write_all(&server_frame[split..])
                    .await
                    .expect("rest of frame");
            });

            let mut connection = RLBotConnection::new(port).await.expect("connect");
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                tokio::select! {
                    biased;
                    result = connection.recv_packet() => {
                        panic!("split {split}: packet completed before the rest arrived: {result:?}");
                    }
                    _ = sleep(Duration::from_millis(1)) => {}
                }
                if connection.recv_pos >= split {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "split {split}: timed out waiting for the partial frame"
                );
            }

            assert_eq!(
                connection.recv_pos, split,
                "split {split}: partial bytes were kept"
            );
            assert_eq!(
                &connection.recv_buf[..split],
                &frame[..split],
                "split {split}: partial bytes match"
            );

            connection
                .send_payload(b"a")
                .await
                .expect("send the acknowledgement");
            let received = connection.recv_packet().await.expect("recv the rest");
            assert!(
                matches!(received, InterfaceMessage::StartCommand(_)),
                "split {split}: unexpected message"
            );
            assert_eq!(connection.recv_pos, 0, "split {split}: buffer was consumed");
            server.await.expect("server task");
        }
    }

    #[tokio::test]
    async fn recv_packet_reports_closed_on_eof() {
        let (listener, port) = listener().await;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            drop(stream);
        });

        let mut connection = RLBotConnection::new(port).await.expect("connect");
        server.await.expect("server task");
        let error = connection.recv_packet().await.expect_err("recv after EOF");
        assert!(
            matches!(
                error,
                RLBotError::Closed {
                    context: IoContext::Read,
                    ..
                }
            ),
            "unexpected error: {error:?}"
        );
    }

    #[tokio::test]
    async fn send_reports_closed_when_the_peer_resets() {
        let (listener, port) = listener().await;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            stream.set_zero_linger().expect("set zero linger");
            drop(stream);
        });

        let mut connection = RLBotConnection::new(port).await.expect("connect");
        server.await.expect("server task");

        // Only write. A write can succeed before the reset reaches this
        // socket, so retry with a bound until the reset is reported.
        let deadline = Instant::now() + Duration::from_secs(5);
        let error = loop {
            match connection.send_payload(b"reset").await {
                Ok(()) => {
                    assert!(
                        Instant::now() < deadline,
                        "write did not report the peer reset"
                    );
                    sleep(Duration::from_millis(1)).await;
                }
                Err(error) => break error,
            }
        };

        assert!(
            matches!(
                error,
                RLBotError::Closed {
                    context: IoContext::Write,
                    ..
                }
            ),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn disconnect_errors_map_to_closed() {
        for kind in [
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::NotConnected,
        ] {
            assert!(matches!(
                read_error(io::Error::from(kind)),
                RLBotError::Closed {
                    context: IoContext::Read,
                    ..
                }
            ));
            assert!(matches!(
                write_error(io::Error::from(kind)),
                RLBotError::Closed {
                    context: IoContext::Write,
                    ..
                }
            ));
        }

        assert!(matches!(
            read_error(io::Error::from(io::ErrorKind::WouldBlock)),
            RLBotError::Read { .. }
        ));
        assert!(matches!(
            write_error(io::Error::from(io::ErrorKind::PermissionDenied)),
            RLBotError::Write { .. }
        ));
    }

    #[tokio::test]
    async fn connect_rlbot_returns_error_after_retries() {
        let port = {
            let (listener, port) = listener().await;
            drop(listener);
            port
        };

        let error = match connect_rlbot_with(port, 2, Duration::from_millis(1)).await {
            Ok(_) => panic!("connected to a closed port"),
            Err(error) => error,
        };
        match error {
            RLBotError::Connect { attempts, .. } => assert_eq!(attempts, 2),
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
