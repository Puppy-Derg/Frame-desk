use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::net::TcpStream;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use uuid::Uuid;

use crate::config::{BandwidthMode, StreamConfig};

pub const PROTOCOL_VERSION: u8 = 1;
pub const DEFAULT_PORT: u16 = 47_651;
pub const DEFAULT_VIDEO_PORT: u16 = 47_652;
pub const MAX_PACKET_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuTelemetry {
    pub name: String,
    pub usage_percent: Option<f32>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Telemetry {
    pub timestamp_unix_ms: u64,
    pub cpu_usage_percent: f32,
    pub gpus: Vec<GpuTelemetry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairHello {
    pub protocol_version: u8,
    pub device_id: Uuid,
    pub device_name: String,
    pub client_nonce: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectHello {
    pub protocol_version: u8,
    pub device_id: Uuid,
    pub client_nonce: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Packet {
    PairHello(PairHello),
    PairHostHello {
        host_name: String,
        host_nonce: [u8; 32],
    },
    PairClientPake {
        message: Vec<u8>,
    },
    PairHostPake {
        message: Vec<u8>,
        confirmation: [u8; 32],
    },
    PairClientConfirmation {
        confirmation: [u8; 32],
    },
    PairComplete {
        device_id: Uuid,
        nonce: [u8; 12],
        encrypted_token: Vec<u8>,
    },
    PairingRejected {
        reason: String,
    },
    ReconnectHello(ReconnectHello),
    ReconnectChallenge {
        host_nonce: [u8; 32],
    },
    ReconnectProof {
        proof: [u8; 32],
    },
    Connected {
        host_name: String,
        stream_config: StreamConfig,
    },
    SetBandwidth(BandwidthMode),
    Telemetry(Telemetry),
    Ping,
    Pong,
}

pub type PacketStream = Framed<TcpStream, LengthDelimitedCodec>;

pub fn packet_stream(stream: TcpStream) -> PacketStream {
    Framed::new(
        stream,
        LengthDelimitedCodec::builder()
            .max_frame_length(MAX_PACKET_SIZE)
            .new_codec(),
    )
}

pub async fn send_packet(stream: &mut PacketStream, packet: &Packet) -> Result<(), ProtocolError> {
    let bytes = serde_json::to_vec(packet)?;
    stream.send(Bytes::from(bytes)).await?;
    Ok(())
}

pub async fn receive_packet(stream: &mut PacketStream) -> Result<Packet, ProtocolError> {
    let frame = stream
        .next()
        .await
        .ok_or(ProtocolError::ConnectionClosed)??;
    if frame.is_empty() {
        return Err(ProtocolError::EmptyPacket);
    }
    Ok(serde_json::from_slice(&frame)?)
}

pub fn ensure_protocol_version(version: u8) -> Result<(), ProtocolError> {
    if version == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(ProtocolError::UnsupportedVersion(version))
    }
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("connection closed unexpectedly")]
    ConnectionClosed,
    #[error("received an empty packet")]
    EmptyPacket,
    #[error("unsupported protocol version {0}")]
    UnsupportedVersion(u8),
    #[error("expected {expected}, received {actual}")]
    UnexpectedPacket {
        expected: &'static str,
        actual: &'static str,
    },
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not encode protocol packet: {0}")]
    Json(#[from] serde_json::Error),
}

pub fn packet_name(packet: &Packet) -> &'static str {
    match packet {
        Packet::PairHello(_) => "pair_hello",
        Packet::PairHostHello { .. } => "pair_host_hello",
        Packet::PairClientPake { .. } => "pair_client_pake",
        Packet::PairHostPake { .. } => "pair_host_pake",
        Packet::PairClientConfirmation { .. } => "pair_client_confirmation",
        Packet::PairComplete { .. } => "pair_complete",
        Packet::PairingRejected { .. } => "pairing_rejected",
        Packet::ReconnectHello(_) => "reconnect_hello",
        Packet::ReconnectChallenge { .. } => "reconnect_challenge",
        Packet::ReconnectProof { .. } => "reconnect_proof",
        Packet::Connected { .. } => "connected",
        Packet::SetBandwidth(_) => "set_bandwidth",
        Packet::Telemetry(_) => "telemetry",
        Packet::Ping => "ping",
        Packet::Pong => "pong",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn packets_survive_network_round_trip() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let stream = TcpStream::connect(address).await.unwrap();
            let mut stream = packet_stream(stream);
            send_packet(&mut stream, &Packet::Ping).await.unwrap();
            match receive_packet(&mut stream).await.unwrap() {
                Packet::Pong => {}
                packet => panic!("unexpected packet: {}", packet_name(&packet)),
            }
        });

        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = packet_stream(stream);
        assert_eq!(receive_packet(&mut stream).await.unwrap(), Packet::Ping);
        send_packet(&mut stream, &Packet::Pong).await.unwrap();
        client.await.unwrap();
    }
}
