use std::{
    net::{AddrParseError, IpAddr, Ipv6Addr, SocketAddr},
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

enum GenericMessage {
    InterfaceMessage(InterfaceMessage),
    CoreMessage(CoreMessage),
}

impl From<InterfaceMessage> for GenericMessage {
    fn from(value: InterfaceMessage) -> Self {
        Self::InterfaceMessage(value)
    }
}
impl From<CoreMessage> for GenericMessage {
    fn from(value: CoreMessage) -> Self {
        Self::CoreMessage(value)
    }
}

#[derive(Error, Debug)]
pub enum PacketBuildError {
    #[error("Payload too large {0}, couldn't fit in u16")]
    PayloadTooLarge(usize),
}

fn build_packet_payload(
    packet: impl Into<GenericMessage>,
    builder: &mut planus::Builder,
) -> Result<Vec<u8>, PacketBuildError> {
    builder.clear();
    let payload = match packet.into() {
        GenericMessage::InterfaceMessage(x) => {
            let packet: InterfacePacket = x.into();
            builder.finish(packet, None)
        }
        GenericMessage::CoreMessage(x) => {
            let packet: CorePacket = x.into();
            builder.finish(packet, None)
        }
    };

    let data_len_bin = u16::try_from(payload.len())
        .map_err(|_| PacketBuildError::PayloadTooLarge(payload.len()))?
        .to_be_bytes()
        .to_vec();
    Ok([data_len_bin, payload.to_vec()].concat())
}

#[derive(Error, Debug)]
pub enum PacketParseError {
    #[error("Unpacking flatbuffer failed")]
    InvalidFlatbuffer(#[from] planus::Error),
}

#[derive(Error, Debug)]
pub enum RLBotError {
    #[error("Failed to connect to RLBot on given port")]
    Connection(#[from] std::io::Error),
    #[error("Parsing packet failed")]
    PacketParseError(#[from] PacketParseError),
    #[error("Building packet failed")]
    PacketBuildError(#[from] PacketBuildError),
    #[error("Invalid address, cannot parse")]
    InvalidAddrError(#[from] AddrParseError),
}

pub struct RLBotConnection {
    pub(crate) stream: TcpStream,
    builder: planus::Builder,
    recv_buf: Box<[u8]>,
    recv_pos: usize,
}

impl RLBotConnection {
    const LOCALHOST: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

    async fn send_packet_enum(&mut self, packet: CoreMessage) -> Result<(), RLBotError> {
        self.stream
            .write_all(&build_packet_payload(packet, &mut self.builder)?)
            .await?;
        self.stream.flush().await?;
        Ok(())
    }

    pub async fn send_packet(&mut self, packet: impl Into<CoreMessage>) -> Result<(), RLBotError> {
        self.send_packet_enum(packet.into()).await
    }

    pub async fn recv_packet(&mut self) -> Result<InterfaceMessage, RLBotError> {
        // Keep partial packets when a simulation tick interrupts this read.
        loop {
            let end = if self.recv_pos < 2 {
                2
            } else {
                let len = u16::from_be_bytes([self.recv_buf[0], self.recv_buf[1]]);
                2 + usize::from(len)
            };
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
                .await?;
            if read == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
            }
            self.recv_pos += read;
        }
    }

    /// Establish a new connection to core
    pub async fn new(rlbot_port: u16) -> Result<Self, RLBotError> {
        let stream = TcpStream::connect(SocketAddr::new(Self::LOCALHOST, rlbot_port)).await?;
        stream.set_nodelay(true)?;

        Ok(Self {
            stream,
            builder: planus::Builder::with_capacity(1024),
            recv_buf: vec![0u8; 2 + u16::MAX as usize].into_boxed_slice(),
            recv_pos: 0,
        })
    }
}

pub async fn connect_rlbot(rlbot_port: u16) -> RLBotConnection {
    const NUM_REATTEMPTS: u32 = 4;

    println!("Connecting to RLBot on port {rlbot_port}.");

    let mut attempts = 0;

    loop {
        match RLBotConnection::new(rlbot_port).await {
            Ok(conn) => break conn,
            Err(err) => {
                attempts += 1;
                if attempts >= NUM_REATTEMPTS {
                    panic!(
                        "Failed to connect to RLBot (attempt {attempts}/{NUM_REATTEMPTS}): {err}"
                    );
                } else {
                    eprintln!(
                        "Failed to connect to RLBot (attempt {attempts}/{NUM_REATTEMPTS}): {err}"
                    );
                }

                sleep(Duration::from_millis(250 * 2u64.pow(attempts))).await;
            }
        }
    }
}
