use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use directories::ProjectDirs;
use frame_desk_core::DEFAULT_PORT;
use frame_desk_core::protocol::{Packet, packet_stream, receive_packet, send_packet};
use frame_desk_openvr::{APP_KEY, ApplicationType, Context, application_manifest};
use tokio::net::TcpStream;

#[derive(Debug, Parser)]
#[command(name = "frame-desk-steamvr", about = "Frame Desk SteamVR companion")]
struct Cli {
    #[command(subcommand)]
    command: CommandKind,
}

#[derive(Debug, Subcommand)]
enum CommandKind {
    Install {
        #[arg(long)]
        binary: Option<PathBuf>,
        #[arg(long)]
        register: bool,
        #[arg(long)]
        disable_auto_launch: bool,
    },
    Run {
        #[arg(long, default_value = "127.0.0.1:47651")]
        host: SocketAddr,
    },
    ManifestPath,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let cli = Cli::parse();
    match cli.command {
        CommandKind::Install {
            binary,
            register,
            disable_auto_launch,
        } => install(binary.as_deref(), register, !disable_auto_launch),
        CommandKind::Run { mut host } => {
            if host.port() == 0 {
                host.set_port(DEFAULT_PORT);
            }
            run(host).await
        }
        CommandKind::ManifestPath => {
            println!("{}", manifest_path()?.display());
            Ok(())
        }
    }
}

fn install(binary: Option<&Path>, register: bool, auto_launch: bool) -> Result<()> {
    let binary = match binary {
        Some(binary) => binary.canonicalize().context("resolve companion binary")?,
        None => std::env::current_exe()
            .context("locate companion executable")?
            .canonicalize()
            .context("resolve companion executable")?,
    };
    let path = manifest_path()?;
    let directory = path.parent().context("manifest directory")?;
    std::fs::create_dir_all(directory).context("create SteamVR data directory")?;
    let manifest = application_manifest(&binary, "run");
    let bytes = serde_json::to_vec_pretty(&manifest).context("encode application manifest")?;
    std::fs::write(&path, bytes).context("write application manifest")?;
    write_icon(&directory.join("desktop.png"), false)?;
    write_icon(&directory.join("thumbnail.png"), true)?;
    println!("Installed manifest: {}", path.display());

    if register {
        let context = Context::init(ApplicationType::Utility)
            .context("connect to a running SteamVR instance")?;
        context
            .register_application(&path, auto_launch)
            .context("register Frame Desk with SteamVR")?;
        println!("Registered {APP_KEY}; automatic launch: {auto_launch}");
    } else {
        println!("Run with --register while SteamVR is running to enable automatic launch.");
    }
    Ok(())
}

async fn run(host: SocketAddr) -> Result<()> {
    let context = Context::init(ApplicationType::Overlay)
        .context("initialize SteamVR overlay; start SteamVR first")?;
    context
        .identify_application()
        .context("identify companion")?;
    let overlay = context
        .create_dashboard_overlay()
        .context("create dashboard tab")?;
    let directory = manifest_path()?;
    let directory = directory.parent().context("manifest directory")?;
    std::fs::create_dir_all(directory)?;
    let desktop_icon = directory.join("desktop.png");
    let thumbnail_icon = directory.join("thumbnail.png");
    write_icon(&desktop_icon, false)?;
    write_icon(&thumbnail_icon, true)?;
    context.set_overlay_image(overlay.main, &desktop_icon)?;
    context.set_overlay_image(overlay.thumbnail, &thumbnail_icon)?;
    context.set_overlay_width(overlay.main, 0.9)?;

    let _host = ensure_host(host).await?;
    tracing::info!("Frame Desk companion connected to SteamVR");
    let mut interval = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            _ = interval.tick() => {
                if context.should_quit().context("poll SteamVR events")? {
                    break;
                }
            }
            result = tokio::signal::ctrl_c() => {
                result.context("listen for Ctrl-C")?;
                break;
            }
        }
    }
    Ok(())
}

struct HostChild(Option<Child>);

impl Drop for HostChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn ensure_host(host: SocketAddr) -> Result<HostChild> {
    if ping_host(host).await.is_ok() {
        return Ok(HostChild(None));
    }

    let executable = std::env::current_exe()
        .context("locate SteamVR companion")?
        .with_file_name("frame-desk-host");
    if !executable.is_file() {
        bail!(
            "PC host is not running and {} was not found",
            executable.display()
        );
    }
    let child = Command::new(&executable)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("start {}", executable.display()))?;
    let child = HostChild(Some(child));
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if ping_host(host).await.is_ok() {
            return Ok(child);
        }
    }
    bail!("PC host did not become ready");
}

async fn ping_host(host: SocketAddr) -> Result<()> {
    let stream = tokio::time::timeout(Duration::from_millis(250), TcpStream::connect(host))
        .await
        .context("host connection timeout")??;
    let mut stream = packet_stream(stream);
    send_packet(&mut stream, &Packet::Ping).await?;
    match receive_packet(&mut stream).await? {
        Packet::Pong => Ok(()),
        packet => bail!(
            "expected pong, received {}",
            frame_desk_core::protocol::packet_name(&packet)
        ),
    }
}

fn manifest_path() -> Result<PathBuf> {
    let directories = ProjectDirs::from("org", "FrameDesk", "FrameDesk")
        .context("locate user configuration directory")?;
    Ok(directories.config_dir().join("steamvr/app.vrmanifest"))
}

fn write_icon(path: &Path, thumbnail: bool) -> Result<()> {
    let size = if thumbnail { 128 } else { 512 };
    let mut pixels = vec![0; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let offset = (y * size + x) * 4;
            let border = (8..size - 8).contains(&x) && (8..size - 8).contains(&y);
            let screen = x > size / 8 && x < size * 7 / 8 && y > size / 5 && y < size * 3 / 5;
            let stand =
                x > size * 7 / 16 && x < size * 9 / 16 && y >= size * 3 / 5 && y < size * 4 / 5;
            let base = x > size / 3 && x < size * 2 / 3 && y >= size * 4 / 5 && y < size * 5 / 6;
            let color = if screen && border {
                [48, 190, 190, 255]
            } else if stand || base {
                [220, 230, 235, 255]
            } else {
                [20, 25, 35, 255]
            };
            pixels[offset..offset + 4].copy_from_slice(&color);
        }
    }
    let file = std::fs::File::create(path).context("create overlay icon")?;
    let mut encoder = png::Encoder::new(file, size as u32, size as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().context("encode overlay icon")?;
    writer
        .write_image_data(&pixels)
        .context("write overlay icon")?;
    Ok(())
}
