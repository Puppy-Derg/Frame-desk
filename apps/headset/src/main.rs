mod overlay;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use directories::ProjectDirs;
use frame_desk_core::config::{BandwidthMode, StreamConfig};
use frame_desk_core::network::ensure_local_peer;
use frame_desk_core::pairing::{pair_as_client, reconnect_as_client};
use frame_desk_core::protocol::{Packet, packet_stream, receive_packet, send_packet};
use frame_desk_core::store::{PairedHost, PairedHosts};
use frame_desk_video::VideoReceiver;
use overlay::HeadsetOverlay;
use tokio::net::TcpStream;
use uuid::Uuid;

#[derive(Debug, Parser)]
#[command(name = "frame-desk-headset", about = "Frame Desk Steam Frame client")]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: CommandKind,
}

#[derive(Debug, Subcommand)]
enum CommandKind {
    Pair {
        #[arg(long)]
        host: SocketAddr,
        #[arg(long)]
        pin: Option<String>,
        #[arg(long)]
        name: Option<String>,
    },
    Run {
        #[arg(long)]
        host: SocketAddr,
        #[arg(long)]
        device_id: Option<Uuid>,
        #[arg(long)]
        once: bool,
        #[arg(long)]
        no_openvr: bool,
    },
    SetBitrate {
        #[arg(long)]
        host: SocketAddr,
        #[arg(long)]
        device_id: Option<Uuid>,
        kbps: u32,
    },
    SetAuto {
        #[arg(long)]
        host: SocketAddr,
        #[arg(long)]
        device_id: Option<Uuid>,
        min_kbps: u32,
        max_kbps: u32,
    },
    Devices,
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
        CommandKind::Pair { host, pin, name } => {
            let pin = match pin {
                Some(pin) => pin,
                None => read_pin()?,
            };
            pair(data_dir, host, &pin, name.unwrap_or_else(device_name)).await
        }
        CommandKind::Run {
            host,
            device_id,
            once,
            no_openvr,
        } => run(data_dir, host, device_id, once, no_openvr).await,
        CommandKind::SetBitrate {
            host,
            device_id,
            kbps,
        } => set_bandwidth(data_dir, host, device_id, BandwidthMode::Manual { kbps }).await,
        CommandKind::SetAuto {
            host,
            device_id,
            min_kbps,
            max_kbps,
        } => {
            set_bandwidth(
                data_dir,
                host,
                device_id,
                BandwidthMode::Auto { min_kbps, max_kbps },
            )
            .await
        }
        CommandKind::Devices => {
            let hosts = PairedHosts::load(&data_dir.join("hosts.json"))?;
            for host in hosts.hosts {
                println!("{} {}", host.device_id, host.host_name);
            }
            Ok(())
        }
    }
}

async fn pair(data_dir: PathBuf, host: SocketAddr, pin: &str, name: String) -> Result<()> {
    let stream = connect_local(host).await?;
    let mut stream = packet_stream(stream);
    let result = pair_as_client(&mut stream, pin, &name).await?;
    let device_id = result.device_id;
    let host_name = result.peer_name.clone();
    let mut hosts = PairedHosts::load(&data_dir.join("hosts.json"))?;
    hosts.upsert(result.into_host());
    hosts.save(&data_dir.join("hosts.json"))?;
    println!("Paired with {host_name}; device ID: {device_id}");
    Ok(())
}

async fn run(
    data_dir: PathBuf,
    host_address: SocketAddr,
    device_id: Option<Uuid>,
    once: bool,
    no_openvr: bool,
) -> Result<()> {
    let host = select_host(&data_dir, device_id)?;
    let mut retry = tokio::time::interval(Duration::from_secs(3));
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = retry.tick() => {
                match connect_and_receive(&host_address, &host, once, no_openvr, &data_dir).await {
                    Ok(()) if once => return Ok(()),
                    Ok(()) => tracing::info!("connection ended; retrying"),
                    Err(error) => tracing::warn!("could not connect: {error:#}"),
                }
            }
            result = tokio::signal::ctrl_c() => {
                result.context("listen for Ctrl-C")?;
                return Ok(());
            }
        }
    }
}

async fn connect_and_receive(
    host_address: &SocketAddr,
    host: &PairedHost,
    once: bool,
    no_openvr: bool,
    data_dir: &std::path::Path,
) -> Result<()> {
    let stream = connect_local(*host_address).await?;
    let mut stream = packet_stream(stream);
    let config = reconnect_as_client(&mut stream, host).await?;
    println!(
        "Connected to {}: {}",
        host.host_name,
        describe_config(&config)
    );
    let (mut overlay, receiver) = if no_openvr {
        (None, None)
    } else {
        let overlay = HeadsetOverlay::new(data_dir.to_path_buf(), config.clone())?;
        let receiver = VideoReceiver::start(frame_desk_core::DEFAULT_VIDEO_PORT)?;
        (Some(overlay), Some(receiver))
    };
    let mut frame_interval = tokio::time::interval(Duration::from_millis(5));
    frame_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            packet = receive_packet(&mut stream) => {
                match packet? {
                    Packet::Telemetry(telemetry) => {
                        if no_openvr {
                            println!("{}", serde_json::to_string(&telemetry)?);
                        }
                        if let Some(overlay) = &mut overlay {
                            overlay.update_telemetry(&telemetry)?;
                        }
                        if once {
                            return Ok(());
                        }
                    }
                    Packet::Connected { stream_config, .. } => {
                        println!("Stream settings: {}", describe_config(&stream_config));
                        if let Some(overlay) = &mut overlay {
                            overlay.update_config(stream_config);
                        }
                    }
                    Packet::Ping => send_packet(&mut stream, &Packet::Pong).await?,
                    Packet::Pong => {}
                    packet => bail!("unexpected host packet: {}", frame_desk_core::protocol::packet_name(&packet)),
                }
            }
            _ = frame_interval.tick(), if overlay.is_some() => {
                if let Some(overlay) = &mut overlay {
                    if overlay.poll_controls()? {
                        return Ok(());
                    }
                    if let Some(receiver) = &receiver
                        && let Some(frame) = receiver.try_pull_rgba()?
                    {
                        overlay.update_video(frame)?;
                    }
                }
            }
        }
    }
}

async fn set_bandwidth(
    data_dir: PathBuf,
    host_address: SocketAddr,
    device_id: Option<Uuid>,
    bandwidth: BandwidthMode,
) -> Result<()> {
    let host = select_host(&data_dir, device_id)?;
    let stream = connect_local(host_address).await?;
    let mut stream = packet_stream(stream);
    reconnect_as_client(&mut stream, &host).await?;
    send_packet(&mut stream, &Packet::SetBandwidth(bandwidth)).await?;
    match receive_packet(&mut stream).await? {
        Packet::Connected { stream_config, .. } => {
            println!(
                "Updated stream settings: {}",
                describe_config(&stream_config)
            );
            Ok(())
        }
        Packet::Telemetry(_) => match receive_packet(&mut stream).await? {
            Packet::Connected { stream_config, .. } => {
                println!(
                    "Updated stream settings: {}",
                    describe_config(&stream_config)
                );
                Ok(())
            }
            packet => bail!(
                "expected settings acknowledgement, received {}",
                frame_desk_core::protocol::packet_name(&packet)
            ),
        },
        packet => bail!(
            "expected settings acknowledgement, received {}",
            frame_desk_core::protocol::packet_name(&packet)
        ),
    }
}

async fn connect_local(address: SocketAddr) -> Result<TcpStream> {
    ensure_local_peer(address)?;
    let stream = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(address))
        .await
        .context("connection timeout")??;
    ensure_local_peer(stream.peer_addr()?)?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

fn select_host(data_dir: &std::path::Path, device_id: Option<Uuid>) -> Result<PairedHost> {
    let hosts = PairedHosts::load(&data_dir.join("hosts.json"))?;
    match device_id {
        Some(device_id) => hosts
            .find(device_id)
            .cloned()
            .context("paired host not found"),
        None if hosts.hosts.len() == 1 => Ok(hosts.hosts[0].clone()),
        None if hosts.hosts.is_empty() => bail!("no paired hosts; run the pair command first"),
        None => bail!("multiple paired hosts; specify --device-id"),
    }
}

fn describe_config(config: &StreamConfig) -> String {
    let bandwidth = match config.bandwidth {
        BandwidthMode::Manual { kbps } => format!("{kbps} kbps"),
        BandwidthMode::Auto { min_kbps, max_kbps } => format!("auto {min_kbps}–{max_kbps} kbps"),
    };
    format!(
        "{bandwidth}, {}x{} at {} fps, {:?}",
        config.max_width, config.max_height, config.fps, config.codec
    )
}

fn read_pin() -> Result<String> {
    use std::io::Write;
    print!("Pairing PIN: ");
    std::io::stdout().flush()?;
    let mut pin = String::new();
    std::io::stdin().read_line(&mut pin)?;
    Ok(pin.trim().to_owned())
}

fn default_data_dir() -> Result<PathBuf> {
    let directories = ProjectDirs::from("org", "FrameDesk", "FrameDesk")
        .context("locate user configuration directory")?;
    Ok(directories.config_dir().join("headset"))
}

fn device_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Steam Frame".into())
}
