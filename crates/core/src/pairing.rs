use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use thiserror::Error;
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::config::StreamConfig;
use crate::protocol::{
    Packet, PacketStream, PairHello, ReconnectHello, ensure_protocol_version, packet_name,
    receive_packet, send_packet,
};
use crate::store::{PairedDevice, PairedHost};

const PIN_DIGITS: u32 = 6;
const PIN_MODULUS: u32 = 1_000_000;
const MAX_PIN_FAILURES: u8 = 5;
const CLIENT_IDENTITY: &[u8] = b"frame-desk/headset/v1";
const HOST_IDENTITY: &[u8] = b"frame-desk/host/v1";

type HmacSha256 = Hmac<Sha256>;

pub struct PairingPin {
    value: Zeroizing<String>,
    expires_at: Instant,
    failures: u8,
}

impl PairingPin {
    pub fn generate(ttl: Duration) -> Self {
        let value = rand::rng().next_u32() % PIN_MODULUS;
        Self::from_value(format!("{value:06}"), ttl)
    }

    fn from_value(value: String, ttl: Duration) -> Self {
        Self {
            value: Zeroizing::new(value),
            expires_at: Instant::now() + ttl,
            failures: 0,
        }
    }

    pub fn as_str(&self) -> &str {
        self.value.as_str()
    }

    pub fn is_active(&self) -> bool {
        self.failures < MAX_PIN_FAILURES && Instant::now() < self.expires_at
    }

    pub fn record_failure(&mut self) {
        self.failures = self.failures.saturating_add(1);
    }

    pub fn invalidate(&mut self) {
        self.failures = MAX_PIN_FAILURES;
        self.value.zeroize();
    }
}

impl fmt::Debug for PairingPin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PairingPin")
            .field("value", &"[redacted]")
            .field("is_active", &self.is_active())
            .finish()
    }
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SessionToken([u8; 32]);

impl SessionToken {
    pub fn generate() -> Self {
        let mut token = [0; 32];
        rand::rng().fill_bytes(&mut token);
        Self(token)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SessionToken([redacted])")
    }
}

impl Serialize for SessionToken {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&BASE64.encode(self.0))
    }
}

impl<'de> Deserialize<'de> for SessionToken {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        let bytes = BASE64.decode(encoded).map_err(serde::de::Error::custom)?;
        let token: [u8; 32] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("session token must contain 32 bytes"))?;
        Ok(Self(token))
    }
}

#[derive(Debug)]
pub struct PairingResult {
    pub device_id: Uuid,
    pub peer_name: String,
    pub token: SessionToken,
}

impl PairingResult {
    pub fn into_device(self) -> PairedDevice {
        PairedDevice {
            device_id: self.device_id,
            device_name: self.peer_name,
            token: self.token,
        }
    }

    pub fn into_host(self) -> PairedHost {
        PairedHost {
            device_id: self.device_id,
            host_name: self.peer_name,
            token: self.token,
        }
    }
}

pub async fn pair_as_host(
    stream: &mut PacketStream,
    pin: &str,
    host_name: &str,
) -> Result<PairingResult, PairingError> {
    validate_pin(pin)?;
    let hello = match receive_packet(stream).await? {
        Packet::PairHello(hello) => hello,
        packet => return Err(unexpected("pair_hello", &packet).into()),
    };
    pair_as_host_from_hello(stream, pin, host_name, hello).await
}

pub async fn pair_as_host_from_hello(
    stream: &mut PacketStream,
    pin: &str,
    host_name: &str,
    hello: PairHello,
) -> Result<PairingResult, PairingError> {
    validate_pin(pin)?;
    ensure_protocol_version(hello.protocol_version)?;
    validate_device_name(&hello.device_name)?;

    let mut host_nonce = [0; 32];
    rand::rng().fill_bytes(&mut host_nonce);
    send_packet(
        stream,
        &Packet::PairHostHello {
            host_name: host_name.to_owned(),
            host_nonce,
        },
    )
    .await?;

    let client_message = match receive_packet(stream).await? {
        Packet::PairClientPake { message } => message,
        packet => return Err(unexpected("pair_client_pake", &packet).into()),
    };
    let transcript = pairing_transcript(&hello, host_name, &host_nonce);
    let (state, host_message) = Spake2::<Ed25519Group>::start_b(
        &Password::new(pin.as_bytes()),
        &Identity::new(CLIENT_IDENTITY),
        &Identity::new(HOST_IDENTITY),
    );
    let shared = Zeroizing::new(state.finish(&client_message)?);
    let keys = DerivedKeys::new(shared.as_slice(), &transcript)?;
    let confirmation = confirmation_mac(&keys.confirmation, b"host", &transcript);
    send_packet(
        stream,
        &Packet::PairHostPake {
            message: host_message,
            confirmation,
        },
    )
    .await?;

    match receive_packet(stream).await? {
        Packet::PairClientConfirmation { confirmation } => {
            verify_confirmation(&keys.confirmation, b"client", &transcript, &confirmation)?;
        }
        packet => return Err(unexpected("pair_client_confirmation", &packet).into()),
    }

    let token = SessionToken::generate();
    let mut nonce_bytes = [0; 12];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let cipher = ChaCha20Poly1305::new_from_slice(&keys.encryption[..])
        .map_err(|_| PairingError::Cryptography)?;
    let encrypted_token = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: token.as_bytes(),
                aad: &transcript,
            },
        )
        .map_err(|_| PairingError::Cryptography)?;
    send_packet(
        stream,
        &Packet::PairComplete {
            device_id: hello.device_id,
            nonce: nonce_bytes,
            encrypted_token,
        },
    )
    .await?;

    Ok(PairingResult {
        device_id: hello.device_id,
        peer_name: hello.device_name,
        token,
    })
}

pub async fn pair_as_client(
    stream: &mut PacketStream,
    pin: &str,
    device_name: &str,
) -> Result<PairingResult, PairingError> {
    validate_pin(pin)?;
    validate_device_name(device_name)?;
    let device_id = Uuid::new_v4();
    let mut client_nonce = [0; 32];
    rand::rng().fill_bytes(&mut client_nonce);
    let hello = PairHello {
        protocol_version: crate::PROTOCOL_VERSION,
        device_id,
        device_name: device_name.to_owned(),
        client_nonce,
    };
    send_packet(stream, &Packet::PairHello(hello.clone())).await?;

    let (host_name, host_nonce) = match receive_packet(stream).await? {
        Packet::PairHostHello {
            host_name,
            host_nonce,
        } => {
            validate_device_name(&host_name)?;
            (host_name, host_nonce)
        }
        Packet::PairingRejected { reason } => return Err(PairingError::Rejected(reason)),
        packet => return Err(unexpected("pair_host_hello", &packet).into()),
    };
    let transcript = pairing_transcript(&hello, &host_name, &host_nonce);
    let (state, client_message) = Spake2::<Ed25519Group>::start_a(
        &Password::new(pin.as_bytes()),
        &Identity::new(CLIENT_IDENTITY),
        &Identity::new(HOST_IDENTITY),
    );
    send_packet(
        stream,
        &Packet::PairClientPake {
            message: client_message,
        },
    )
    .await?;

    let (host_message, host_confirmation) = match receive_packet(stream).await? {
        Packet::PairHostPake {
            message,
            confirmation,
        } => (message, confirmation),
        Packet::PairingRejected { reason } => return Err(PairingError::Rejected(reason)),
        packet => return Err(unexpected("pair_host_pake", &packet).into()),
    };
    let shared = Zeroizing::new(state.finish(&host_message)?);
    let keys = DerivedKeys::new(shared.as_slice(), &transcript)?;
    verify_confirmation(&keys.confirmation, b"host", &transcript, &host_confirmation)?;
    let client_confirmation = confirmation_mac(&keys.confirmation, b"client", &transcript);
    send_packet(
        stream,
        &Packet::PairClientConfirmation {
            confirmation: client_confirmation,
        },
    )
    .await?;

    match receive_packet(stream).await? {
        Packet::PairComplete {
            device_id: paired_id,
            nonce,
            encrypted_token,
        } => {
            if paired_id != device_id {
                return Err(PairingError::DeviceIdMismatch);
            }
            let cipher = ChaCha20Poly1305::new_from_slice(&keys.encryption[..])
                .map_err(|_| PairingError::Cryptography)?;
            let token = cipher
                .decrypt(
                    Nonce::from_slice(&nonce),
                    Payload {
                        msg: &encrypted_token,
                        aad: &transcript,
                    },
                )
                .map_err(|_| PairingError::AuthenticationFailed)?;
            let token: [u8; 32] = token.try_into().map_err(|_| PairingError::Cryptography)?;
            Ok(PairingResult {
                device_id,
                peer_name: host_name,
                token: SessionToken(token),
            })
        }
        packet => Err(unexpected("pair_complete", &packet).into()),
    }
}

pub async fn reconnect_as_host(
    stream: &mut PacketStream,
    hello: ReconnectHello,
    device: &PairedDevice,
    host_name: &str,
    stream_config: &StreamConfig,
) -> Result<(), PairingError> {
    ensure_protocol_version(hello.protocol_version)?;
    if hello.device_id != device.device_id {
        return Err(PairingError::UnknownDevice);
    }
    let mut host_nonce = [0; 32];
    rand::rng().fill_bytes(&mut host_nonce);
    send_packet(stream, &Packet::ReconnectChallenge { host_nonce }).await?;
    match receive_packet(stream).await? {
        Packet::ReconnectProof { proof } => {
            verify_confirmation(
                device.token.as_bytes(),
                b"reconnect",
                &proof_message(&hello, &host_nonce),
                &proof,
            )?;
        }
        packet => return Err(unexpected("reconnect_proof", &packet).into()),
    }
    send_packet(
        stream,
        &Packet::Connected {
            host_name: host_name.to_owned(),
            stream_config: stream_config.clone(),
        },
    )
    .await?;
    Ok(())
}

pub async fn reconnect_as_client(
    stream: &mut PacketStream,
    host: &PairedHost,
) -> Result<StreamConfig, PairingError> {
    let mut client_nonce = [0; 32];
    rand::rng().fill_bytes(&mut client_nonce);
    let hello = ReconnectHello {
        protocol_version: crate::PROTOCOL_VERSION,
        device_id: host.device_id,
        client_nonce,
    };
    send_packet(stream, &Packet::ReconnectHello(hello.clone())).await?;
    let host_nonce = match receive_packet(stream).await? {
        Packet::ReconnectChallenge { host_nonce } => host_nonce,
        Packet::PairingRejected { reason } => return Err(PairingError::Rejected(reason)),
        packet => return Err(unexpected("reconnect_challenge", &packet).into()),
    };
    let proof = reconnect_proof(host, &hello, &host_nonce);
    send_packet(stream, &Packet::ReconnectProof { proof }).await?;
    match receive_packet(stream).await? {
        Packet::Connected { stream_config, .. } => Ok(stream_config),
        Packet::PairingRejected { reason } => Err(PairingError::Rejected(reason)),
        packet => Err(unexpected("connected", &packet).into()),
    }
}

fn reconnect_proof<T>(device: &T, hello: &ReconnectHello, host_nonce: &[u8; 32]) -> [u8; 32]
where
    T: ReconnectDevice,
{
    confirmation_mac(
        device.token().as_bytes(),
        b"reconnect",
        &proof_message(hello, host_nonce),
    )
}

fn proof_message(hello: &ReconnectHello, host_nonce: &[u8; 32]) -> Vec<u8> {
    let mut message = Vec::with_capacity(81);
    message.extend_from_slice(b"frame-desk/reconnect/v1");
    message.extend_from_slice(hello.device_id.as_bytes());
    message.extend_from_slice(&hello.client_nonce);
    message.extend_from_slice(host_nonce);
    message
}

trait ReconnectDevice {
    fn token(&self) -> &SessionToken;
}

impl ReconnectDevice for PairedDevice {
    fn token(&self) -> &SessionToken {
        &self.token
    }
}

impl ReconnectDevice for PairedHost {
    fn token(&self) -> &SessionToken {
        &self.token
    }
}

fn pairing_transcript(hello: &PairHello, host_name: &str, host_nonce: &[u8; 32]) -> Vec<u8> {
    let mut transcript = Vec::new();
    transcript.extend_from_slice(b"frame-desk/pairing/v1");
    transcript.push(hello.protocol_version);
    transcript.extend_from_slice(hello.device_id.as_bytes());
    transcript.extend_from_slice(&hello.client_nonce);
    transcript.extend_from_slice(host_nonce);
    for value in [hello.device_name.as_str(), host_name] {
        let bytes = value.as_bytes();
        transcript.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        transcript.extend_from_slice(bytes);
    }
    transcript
}

struct DerivedKeys {
    confirmation: Zeroizing<[u8; 32]>,
    encryption: Zeroizing<[u8; 32]>,
}

impl DerivedKeys {
    fn new(shared: &[u8], transcript: &[u8]) -> Result<Self, PairingError> {
        let hkdf = Hkdf::<Sha256>::new(Some(transcript), shared);
        let mut output = Zeroizing::new([0; 64]);
        hkdf.expand(b"frame-desk/credentials/v1", output.as_mut_slice())
            .map_err(|_| PairingError::Cryptography)?;
        let mut confirmation = [0; 32];
        let mut encryption = [0; 32];
        confirmation.copy_from_slice(&output[..32]);
        encryption.copy_from_slice(&output[32..]);
        Ok(Self {
            confirmation: Zeroizing::new(confirmation),
            encryption: Zeroizing::new(encryption),
        })
    }
}

fn confirmation_mac(key: &[u8; 32], role: &[u8], transcript: &[u8]) -> [u8; 32] {
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts arbitrary key lengths");
    mac.update(role);
    mac.update(transcript);
    mac.finalize().into_bytes().into()
}

fn verify_confirmation(
    key: &[u8; 32],
    role: &[u8],
    transcript: &[u8],
    confirmation: &[u8; 32],
) -> Result<(), PairingError> {
    let mut message = Vec::with_capacity(role.len() + transcript.len());
    message.extend_from_slice(role);
    message.extend_from_slice(transcript);
    verify_hmac(key, &message, confirmation)
}

fn verify_hmac(key: &[u8], message: &[u8], expected: &[u8; 32]) -> Result<(), PairingError> {
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts arbitrary key lengths");
    mac.update(message);
    mac.verify_slice(expected)
        .map_err(|_| PairingError::AuthenticationFailed)
}

fn validate_pin(pin: &str) -> Result<(), PairingError> {
    if pin.len() == PIN_DIGITS as usize && pin.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(())
    } else {
        Err(PairingError::InvalidPin)
    }
}

fn validate_device_name(name: &str) -> Result<(), PairingError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        Err(PairingError::InvalidDeviceName)
    } else {
        Ok(())
    }
}

fn unexpected(expected: &'static str, packet: &Packet) -> crate::protocol::ProtocolError {
    crate::protocol::ProtocolError::UnexpectedPacket {
        expected,
        actual: packet_name(packet),
    }
}

#[derive(Debug, Error)]
pub enum PairingError {
    #[error("PIN must contain exactly six digits")]
    InvalidPin,
    #[error("device name must contain 1 to 128 printable characters")]
    InvalidDeviceName,
    #[error("pairing was rejected: {0}")]
    Rejected(String),
    #[error("pairing authentication failed")]
    AuthenticationFailed,
    #[error("paired device ID does not match")]
    DeviceIdMismatch,
    #[error("unknown paired device")]
    UnknownDevice,
    #[error("cryptographic operation failed")]
    Cryptography,
    #[error("PAKE exchange failed: {0}")]
    Pake(#[from] spake2::Error),
    #[error(transparent)]
    Protocol(#[from] crate::protocol::ProtocolError),
}

pub fn credentials_path(base: &Path, client: bool) -> std::path::PathBuf {
    base.join(if client { "hosts.json" } else { "devices.json" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::packet_stream;
    use tokio::net::{TcpListener, TcpStream};

    #[test]
    fn pin_expires_and_locks_after_failures() {
        let mut pin = PairingPin::from_value("123456".into(), Duration::from_secs(60));
        assert!(pin.is_active());
        for _ in 0..MAX_PIN_FAILURES {
            pin.record_failure();
        }
        assert!(!pin.is_active());

        let expired = PairingPin::from_value("123456".into(), Duration::ZERO);
        assert!(!expired.is_active());
    }

    #[test]
    fn session_tokens_do_not_expose_secrets_in_debug() {
        let token = SessionToken([7; 32]);
        assert_eq!(format!("{token:?}"), "SessionToken([redacted])");
        let serialized = serde_json::to_string(&token).unwrap();
        let decoded: SessionToken = serde_json::from_str(&serialized).unwrap();
        assert_eq!(decoded.as_bytes(), token.as_bytes());
    }

    async fn paired_streams(pin_on_client: &'static str) -> (PairingResult, PairingResult) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let stream = TcpStream::connect(address).await.unwrap();
            let mut stream = packet_stream(stream);
            pair_as_client(&mut stream, pin_on_client, "Test Frame")
                .await
                .unwrap()
        });
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = packet_stream(stream);
        let host = pair_as_host(&mut stream, "123456", "Test PC")
            .await
            .unwrap();
        let client = client.await.unwrap();
        assert_eq!(host.device_id, client.device_id);
        assert_eq!(host.token.as_bytes(), client.token.as_bytes());
        (host, client)
    }

    #[tokio::test]
    async fn pairing_exchanges_matching_encrypted_credentials() {
        let (host, client) = paired_streams("123456").await;
        assert_eq!(host.peer_name, "Test Frame");
        assert_eq!(client.peer_name, "Test PC");
    }

    #[tokio::test]
    async fn paired_devices_can_reconnect() {
        let (host, client) = paired_streams("123456").await;
        let device = host.into_device();
        let host = client.into_host();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let config = StreamConfig::default();
        let client_task = tokio::spawn(async move {
            let stream = TcpStream::connect(address).await.unwrap();
            let mut stream = packet_stream(stream);
            reconnect_as_client(&mut stream, &host).await.unwrap()
        });
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = packet_stream(stream);
        let hello = match receive_packet(&mut stream).await.unwrap() {
            Packet::ReconnectHello(hello) => hello,
            packet => panic!("unexpected packet: {}", packet_name(&packet)),
        };
        reconnect_as_host(&mut stream, hello, &device, "Test PC", &config)
            .await
            .unwrap();
        assert_eq!(client_task.await.unwrap(), config);
    }

    #[tokio::test]
    async fn wrong_pin_fails_without_exchanging_a_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let stream = TcpStream::connect(address).await.unwrap();
            let mut stream = packet_stream(stream);
            pair_as_client(&mut stream, "654321", "Test Frame").await
        });
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = packet_stream(stream);
        let host = pair_as_host(&mut stream, "123456", "Test PC").await;
        assert!(host.is_err());
        assert!(client.await.unwrap().is_err());
    }
}
