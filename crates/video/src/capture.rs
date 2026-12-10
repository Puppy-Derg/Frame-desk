use std::net::IpAddr;
use std::os::fd::IntoRawFd;

use anyhow::{Context, Result, bail};
use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
    StartCastOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode, Session};
use frame_desk_core::config::{StreamConfig, VideoCodec};
use gst::prelude::*;
use gstreamer as gst;

pub struct CaptureSession {
    pipeline: gst::Pipeline,
    encoder: gst::Element,
    encoder_kind: EncoderKind,
    _portal: Screencast,
    _session: Session<Screencast>,
    pub restore_token: Option<String>,
}

impl CaptureSession {
    pub async fn start(
        client: IpAddr,
        video_port: u16,
        config: &StreamConfig,
        restore_token: Option<&str>,
    ) -> Result<Self> {
        if config.codec != VideoCodec::H264 {
            bail!("only H.264 video output is implemented so far");
        }
        gst::init().context("initialize GStreamer")?;
        match Self::open(client, video_port, config, restore_token).await {
            Err(error) if restore_token.is_some() => {
                tracing::warn!("saved portal session was rejected: {error:#}; requesting it again");
                Self::open(client, video_port, config, None).await
            }
            result => result,
        }
    }

    async fn open(
        client: IpAddr,
        video_port: u16,
        config: &StreamConfig,
        restore_token: Option<&str>,
    ) -> Result<Self> {
        let portal = Screencast::new()
            .await
            .context("connect to ScreenCast portal")?;
        let session = portal
            .create_session(CreateSessionOptions::default())
            .await
            .context("create ScreenCast session")?;
        let options = SelectSourcesOptions::default()
            .set_sources(SourceType::MONITOR)
            .set_multiple(false)
            .set_cursor_mode(CursorMode::EMBEDDED)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(restore_token);
        portal
            .select_sources(&session, options)
            .await
            .context("select monitor source")?
            .response()
            .context("monitor selection was not completed")?;
        let streams = portal
            .start(&session, None, StartCastOptions::default())
            .await
            .context("start ScreenCast session")?
            .response()
            .context("desktop capture permission was not granted")?;
        let node_id = streams
            .streams()
            .first()
            .context("portal returned no PipeWire monitor stream")?
            .pipe_wire_node_id();
        let new_restore_token = streams.restore_token().map(ToOwned::to_owned);
        let remote = portal
            .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
            .await
            .context("open PipeWire remote")?;

        let (pipeline, encoder, encoder_kind) =
            build_pipeline(remote.into_raw_fd(), node_id, client, video_port, config)?;
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|error| anyhow::anyhow!("start video pipeline: {error}"))?;
        Ok(Self {
            pipeline,
            encoder,
            encoder_kind,
            _portal: portal,
            _session: session,
            restore_token: new_restore_token,
        })
    }

    pub fn set_bitrate(&self, kbps: u32) -> Result<()> {
        if !(1_000..=50_000).contains(&kbps) {
            bail!("encoder bitrate is outside the supported range");
        }
        match self.encoder_kind {
            EncoderKind::OpenH264 => {
                self.encoder.set_property("bitrate", kbps * 1_000);
                self.encoder.set_property("max-bitrate", kbps * 1_000);
            }
            _ => self.encoder.set_property("bitrate", kbps),
        }
        Ok(())
    }

    pub fn check_running(&self) -> Result<()> {
        let Some(bus) = self.pipeline.bus() else {
            return Ok(());
        };
        while let Some(message) = bus.timed_pop(gst::ClockTime::ZERO) {
            match message.view() {
                gst::MessageView::Error(error) => {
                    bail!(
                        "video pipeline error: {} ({})",
                        error.error(),
                        error.debug().unwrap_or_else(|| "no debug details".into())
                    );
                }
                gst::MessageView::Eos(_) => bail!("video pipeline ended unexpectedly"),
                gst::MessageView::Warning(warning) => {
                    tracing::warn!("video pipeline warning: {}", warning.error());
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn encoder_name(&self) -> &'static str {
        self.encoder_kind.name()
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn build_pipeline(
    fd: i32,
    node_id: u32,
    client: IpAddr,
    video_port: u16,
    config: &StreamConfig,
) -> Result<(gst::Pipeline, gst::Element, EncoderKind)> {
    let encoder_kind = select_encoder().context("no supported H.264 encoder is installed")?;
    let source = gst::ElementFactory::make("pipewiresrc")
        .property("fd", fd)
        .property("path", node_id.to_string())
        .property("always-copy", false)
        .property("do-timestamp", true)
        .property("keepalive-time", 1_000)
        .build()?;
    let queue = gst::ElementFactory::make("queue")
        .property("max-size-buffers", 2_u32)
        .property("max-size-time", 50_000_000_u64)
        .build()?;
    let convert = gst::ElementFactory::make("videoconvert").build()?;
    let rate = gst::ElementFactory::make("videorate").build()?;
    let scale = gst::ElementFactory::make("videoscale").build()?;
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "NV12")
        .field("width", config.max_width as i32)
        .field("height", config.max_height as i32)
        .field("framerate", gst::Fraction::new(config.fps as i32, 1))
        .build();
    let filter = gst::ElementFactory::make("capsfilter")
        .property("caps", &caps)
        .build()?;
    let encoder = encoder_kind.create(config.initial_bitrate_kbps())?;
    let parse = gst::ElementFactory::make("h264parse")
        .property("config-interval", -1_i32)
        .build()?;
    let pay = gst::ElementFactory::make("rtph264pay")
        .property("pt", 96_u32)
        .property("mtu", 1_200_u32)
        .property("config-interval", -1_i32)
        .build()?;
    let sink = gst::ElementFactory::make("udpsink")
        .property("host", client.to_string())
        .property("port", video_port as i32)
        .property("sync", false)
        .property("async", false)
        .build()?;
    let elements = [
        &source, &queue, &convert, &rate, &scale, &filter, &encoder, &parse, &pay, &sink,
    ];
    let pipeline = gst::Pipeline::default();
    for element in elements {
        pipeline.add(element)?;
    }
    gst::Element::link_many(elements)?;
    Ok((pipeline, encoder, encoder_kind))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncoderKind {
    NvEnc,
    VaApi,
    X264,
    OpenH264,
}

impl EncoderKind {
    fn name(self) -> &'static str {
        match self {
            Self::NvEnc => "nvh264enc",
            Self::VaApi => "vaapih264enc",
            Self::X264 => "x264enc",
            Self::OpenH264 => "openh264enc",
        }
    }

    fn create(self, bitrate_kbps: u32) -> Result<gst::Element> {
        let name = match self {
            Self::VaApi if gst::ElementFactory::find("vah264enc").is_some() => "vah264enc",
            _ => self.name(),
        };
        let encoder = gst::ElementFactory::make(name)
            .build()
            .with_context(|| format!("create H.264 encoder {name}"))?;
        match self {
            Self::OpenH264 => {
                encoder.set_property("bitrate", bitrate_kbps * 1_000);
                encoder.set_property("max-bitrate", bitrate_kbps * 1_000);
            }
            _ => encoder.set_property("bitrate", bitrate_kbps),
        }
        Ok(encoder)
    }
}

fn select_encoder() -> Option<EncoderKind> {
    let nvidia_available = PathExt::exists("/proc/driver/nvidia/gpus");
    let candidates: &[EncoderKind] = if nvidia_available {
        &[
            EncoderKind::NvEnc,
            EncoderKind::VaApi,
            EncoderKind::X264,
            EncoderKind::OpenH264,
        ]
    } else {
        &[EncoderKind::VaApi, EncoderKind::X264, EncoderKind::OpenH264]
    };
    candidates.iter().copied().find(|kind| {
        let name = match kind {
            EncoderKind::VaApi if gst::ElementFactory::find("vah264enc").is_some() => "vah264enc",
            _ => kind.name(),
        };
        gst::ElementFactory::find(name).is_some()
    })
}

struct PathExt;

impl PathExt {
    fn exists(path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoder_names_are_stable_for_protocol_diagnostics() {
        assert_eq!(EncoderKind::NvEnc.name(), "nvh264enc");
        assert_eq!(EncoderKind::VaApi.name(), "vaapih264enc");
        assert_eq!(EncoderKind::OpenH264.name(), "openh264enc");
    }
}
