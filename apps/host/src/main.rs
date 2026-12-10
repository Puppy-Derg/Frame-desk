use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use directories::ProjectDirs;
use frame_desk_core::config::{BandwidthMode, StreamConfig};
use frame_desk_core::network::ensure_local_peer;
use frame_desk_core::pairing::{PairingPin, pair_as_host_from_hello, reconnect_as_host};
use frame_desk_core::protocol::{
    Packet, ProtocolError, packet_stream, receive_packet, send_packet,
};
use frame_desk_core::store::PairedDevices;
use frame_desk_core::{DEFAULT_PORT, PROTOCOL_VERSION};
use frame_desk_stats::SystemMonitor;
use frame_desk_video::CaptureSession;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::RwLock;

#[derive(Debug, Parser)]
#[command(name = "frame-desk-host", about = "Frame Desk Wayland streaming host")]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: CommandKind,
}

#[derive(Debug, Subcommand)]
enum CommandKind {
    Serve {
        #[arg(long, default_value = "0.0.0.0")]
        bind: IpAddr,
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        pair: bool,
        #[arg(long)]
        bitrate: Option<u32>,
        #[arg(long)]
        no_video: bool,
    },
    Pair {
        #[arg(long, default_value = "0.0.0.0")]
        bind: IpAddr,
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value_t = 300)]
        timeout_seconds: u64,
    },
    Stats {
        #[arg(long)]
        watch: bool,
    },
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    Show,
    SetBitrate { kbps: u32 },
    SetAuto { min_kbps: u32, max_kbps: u32 },
}

struct ServerState {
    data_dir: PathBuf,
    host_name: String,
    config: RwLock<StreamConfig>,
    pin: Mutex<Option<PairingPin>>,
    pair_lock: tokio::sync::Mutex<()>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let cli = Cli::parse();
    let data_dir = match cli.data_dir {
        Some(path) => path,
        None => default_data_dir()?,
    };
    match cli.command {
        CommandKind::Serve {
            bind,
            port,
            name,
            pair,
            bitrate,
            no_video,
        } => {
            let mut config = load_config(&data_dir)?;
            if let Some(kbps) = bitrate {
                config.set_manual_bitrate(kbps)?;
                save_config(&data_dir, &config)?;
            }
            let state = server_state(data_dir, name, config, pair)?;
            println!("Listening on {}:{}", bind, port);
            print_pairing_pin(&state);
            run_server(bind, port, state, false, no_video).await
        }
        CommandKind::Pair {
            bind,
            port,
            name,
            timeout_seconds,
        } => {
            let state = server_state(data_dir, name, StreamConfig::default(), true)?;
            println!("Listening for one headset on {}:{}", bind, port);
            print_pairing_pin(&state);
            tokio::time::timeout(
                Duration::from_secs(timeout_seconds),
                run_server(bind, port, state, true, false),
            )
            .await
            .context("pairing window expired")?
        }
        CommandKind::Stats { watch } => {
            let mut monitor = SystemMonitor::new();
            loop {
                let sample = monitor.sample();
                println!("{}", serde_json::to_string(&sample)?);
                if !watch {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        CommandKind::Config { command } => {
            let mut config = load_config(&data_dir)?;
            match command {
                ConfigCommand::Show => {}
                ConfigCommand::SetBitrate { kbps } => config.set_manual_bitrate(kbps)?,
                ConfigCommand::SetAuto { min_kbps, max_kbps } => {
                    config.bandwidth = BandwidthMode::Auto { min_kbps, max_kbps };
                    config.validate()?;
                }
            }
            save_config(&data_dir, &config)?;
            println!("{}", toml::to_string_pretty(&config)?);
            Ok(())
        }
    }
}

fn server_state(
    data_dir: PathBuf,
    name: Option<String>,
    config: StreamConfig,
    pair: bool,
) -> Result<Arc<ServerState>> {
    config.validate()?;
    std::fs::create_dir_all(&data_dir).context("create Frame Desk data directory")?;
    Ok(Arc::new(ServerState {
        data_dir,
        host_name: name.unwrap_or_else(host_name),
        config: RwLock::new(config),
        pin: Mutex::new(pair.then(|| PairingPin::generate(Duration::from_secs(300)))),
        pair_lock: tokio::sync::Mutex::new(()),
    }))
}

fn print_pairing_pin(state: &ServerState) {
    if let Some(pin) = state.pin.lock().unwrap().as_ref() {
        println!("Pairing PIN: {}", pin.as_str());
        println!("The PIN expires after five minutes or five failed attempts.");
    }
}

async fn run_server(
    bind: IpAddr,
    port: u16,
    state: Arc<ServerState>,
    stop_after_pair: bool,
    no_video: bool,
) -> Result<()> {
    let listener = TcpListener::bind((bind, port))
        .await
        .with_context(|| format!("bind to {bind}:{port}"))?;
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            result = tokio::signal::ctrl_c() => {
                result.context("listen for Ctrl-C")?;
                return Ok(());
            }
        };
        let (stream, peer) = accepted.context("accept headset connection")?;
        let state = state.clone();
        if stop_after_pair {
            if handle_connection(stream, peer, state, no_video).await? {
                println!("Headset paired successfully.");
                return Ok(());
            }
        } else {
            tokio::spawn(async move {
                if let Err(error) = handle_connection(stream, peer, state, no_video).await {
                    tracing::debug!(%peer, "connection ended: {error:#}");
                }
            });
        }
    }
}

async fn handle_connection(
    stream: TcpStream,
    peer: SocketAddr,
    state: Arc<ServerState>,
    no_video: bool,
) -> Result<bool> {
    ensure_local_peer(peer)?;
    stream.set_nodelay(true)?;
    let mut stream = packet_stream(stream);
    let first = tokio::time::timeout(Duration::from_secs(10), receive_packet(&mut stream))
        .await
        .context("initial packet timeout")??;
    match first {
        Packet::Ping => {
            send_packet(&mut stream, &Packet::Pong).await?;
            Ok(false)
        }
        Packet::PairHello(hello) => {
            ensure_protocol(hello.protocol_version)?;
            let _pair_guard = state.pair_lock.lock().await;
            let pin = {
                let guard = state.pin.lock().unwrap();
                match guard.as_ref().filter(|pin| pin.is_active()) {
                    Some(pin) => pin.as_str().to_owned(),
                    None => bail!("pairing is disabled or the PIN has expired"),
                }
            };
            let result = tokio::time::timeout(
                Duration::from_secs(15),
                pair_as_host_from_hello(&mut stream, &pin, &state.host_name, hello),
            )
            .await
            .context("pairing exchange timeout")?;
            match result {
                Ok(result) => {
                    let device = result.into_device();
                    let path = state.data_dir.join("devices.json");
                    let mut devices = PairedDevices::load(&path)?;
                    devices.upsert(device);
                    devices.save(&path)?;
                    state.pin.lock().unwrap().as_mut().unwrap().invalidate();
                    Ok(true)
                }
                Err(error) => {
                    if let Some(pin) = state.pin.lock().unwrap().as_mut() {
                        pin.record_failure();
                    }
                    let _ = send_packet(
                        &mut stream,
                        &Packet::PairingRejected {
                            reason: "pairing failed".into(),
                        },
                    )
                    .await;
                    Err(error.into())
                }
            }
        }
        Packet::ReconnectHello(hello) => {
            ensure_protocol(hello.protocol_version)?;
            let devices = PairedDevices::load(&state.data_dir.join("devices.json"))?;
            let device = match devices.find(hello.device_id).cloned() {
                Some(device) => device,
                None => {
                    send_packet(
                        &mut stream,
                        &Packet::PairingRejected {
                            reason: "device is not paired".into(),
                        },
                    )
                    .await?;
                    bail!("unknown paired device");
                }
            };
            let config = state.config.read().await.clone();
            tokio::time::timeout(
                Duration::from_secs(10),
                reconnect_as_host(&mut stream, hello, &device, &state.host_name, &config),
            )
            .await
            .context("reconnect timeout")??;
            tracing::info!(%peer, device = %device.device_name, "headset connected");
            telemetry_loop(&mut stream, state, peer.ip(), no_video).await?;
            Ok(false)
        }
        packet => bail!(
            "expected pairing, reconnect, or ping packet; received {}",
            frame_desk_core::protocol::packet_name(&packet)
        ),
    }
}

async fn telemetry_loop(
    stream: &mut frame_desk_core::protocol::PacketStream,
    state: Arc<ServerState>,
    client: IpAddr,
    no_video: bool,
) -> Result<()> {
    let restore_token_path = state.data_dir.join("portal-token");
    let restore_token = std::fs::read_to_string(&restore_token_path).ok();
    let config = state.config.read().await.clone();
    let mut capture = if no_video {
        None
    } else {
        match CaptureSession::start(
            client,
            frame_desk_core::DEFAULT_VIDEO_PORT,
            &config,
            restore_token.as_deref(),
        )
        .await
        {
            Ok(session) => {
                tracing::info!(encoder = session.encoder_name(), "Wayland capture started");
                if let Some(token) = &session.restore_token {
                    std::fs::write(&restore_token_path, token)?;
                }
                Some(session)
            }
            Err(error) => {
                tracing::warn!("Wayland capture did not start: {error:#}");
                None
            }
        }
    };
    let mut monitor = SystemMonitor::new();
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                if let Some(session) = &capture
                    && let Err(error) = session.check_running()
                {
                    tracing::warn!("stopping failed capture session: {error:#}");
                    capture = None;
                }
                let telemetry = monitor.sample();
                send_packet(stream, &Packet::Telemetry(telemetry)).await?;
            }
            packet = receive_packet(stream) => {
                match packet {
                    Ok(Packet::SetBandwidth(bandwidth)) => {
                        let mut config = state.config.write().await;
                        config.bandwidth = bandwidth;
                        config.validate()?;
                        save_config(&state.data_dir, &config)?;
                        if let Some(session) = &capture {
                            session.set_bitrate(config.initial_bitrate_kbps())?;
                        }
                        send_packet(stream, &Packet::Connected {
                            host_name: state.host_name.clone(),
                            stream_config: config.clone(),
                        }).await?;
                    }
                    Ok(Packet::Ping) => send_packet(stream, &Packet::Pong).await?,
                    Ok(Packet::Telemetry(_)) => bail!("headset cannot send host telemetry"),
                    Ok(_) => bail!("unexpected packet on telemetry connection"),
                    Err(ProtocolError::ConnectionClosed) => return Ok(()),
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
}

fn ensure_protocol(version: u8) -> Result<()> {
    if version == PROTOCOL_VERSION {
        Ok(())
    } else {
        bail!("unsupported protocol version {version}")
    }
}

fn default_data_dir() -> Result<PathBuf> {
    let directories = ProjectDirs::from("org", "FrameDesk", "FrameDesk")
        .context("locate user configuration directory")?;
    Ok(directories.config_dir().to_path_buf())
}

fn load_config(data_dir: &Path) -> Result<StreamConfig> {
    let path = data_dir.join("config.toml");
    if !path.exists() {
        return Ok(StreamConfig::default());
    }
    let config: StreamConfig = toml::from_str(&std::fs::read_to_string(path)?)?;
    config.validate()?;
    Ok(config)
}

fn save_config(data_dir: &Path, config: &StreamConfig) -> Result<()> {
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(
        data_dir.join("config.toml"),
        toml::to_string_pretty(config)?,
    )?;
    Ok(())
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Frame Desk PC".into())
}
