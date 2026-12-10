use anyhow::{Context, Result, bail};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub struct VideoReceiver {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
}

impl VideoReceiver {
    pub fn start(port: u16) -> Result<Self> {
        gst::init().context("initialize GStreamer")?;
        let description = format!(
            "udpsrc port={port} caps=\"application/x-rtp,media=video,encoding-name=H264,payload=96,clock-rate=90000\" ! \
             rtpjitterbuffer latency=20 drop-on-latency=true ! rtph264depay ! h264parse ! \
             decodebin ! videoconvert ! videoscale ! \
             appsink name=desktop_frames sync=false max-buffers=1 drop=true emit-signals=false"
        );
        let pipeline = gst::parse::launch(&description)
            .context("create H.264 receive pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow::anyhow!("receive pipeline has an invalid type"))?;
        let sink = pipeline
            .by_name("desktop_frames")
            .context("find decoded frame sink")?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| anyhow::anyhow!("decoded frame sink has an invalid type"))?;
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "RGBA")
            .build();
        sink.set_caps(Some(&caps));
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|error| anyhow::anyhow!("start video receiver: {error}"))?;
        Ok(Self { pipeline, sink })
    }

    pub fn try_pull_rgba(&self) -> Result<Option<VideoFrame>> {
        self.check_running()?;
        let Some(sample) = self.sink.try_pull_sample(gst::ClockTime::ZERO) else {
            return Ok(None);
        };
        let caps = sample.caps().context("decoded sample has no caps")?;
        let info = gst_video::VideoInfo::from_caps(caps).context("parse decoded video format")?;
        if info.format() != gst_video::VideoFormat::Rgba {
            bail!("decoded sample is not RGBA");
        }
        let buffer = sample.buffer().context("decoded sample has no buffer")?;
        let map = buffer.map_readable().context("map decoded video buffer")?;
        let width = info.width() as usize;
        let height = info.height() as usize;
        let stride = info.stride()[0] as usize;
        let offset = info.offset()[0];
        let row_bytes = width * 4;
        if stride < row_bytes
            || map.size() < offset + stride.saturating_mul(height.saturating_sub(1)) + row_bytes
        {
            bail!("decoded RGBA buffer is smaller than its advertised dimensions");
        }
        let mut pixels = vec![0; row_bytes * height];
        for row in 0..height {
            let source = offset + row * stride;
            pixels[row * row_bytes..(row + 1) * row_bytes]
                .copy_from_slice(&map.as_slice()[source..source + row_bytes]);
        }
        Ok(Some(VideoFrame {
            width: info.width(),
            height: info.height(),
            pixels,
        }))
    }

    fn check_running(&self) -> Result<()> {
        let Some(bus) = self.pipeline.bus() else {
            return Ok(());
        };
        while let Some(message) = bus.timed_pop(gst::ClockTime::ZERO) {
            if let gst::MessageView::Error(error) = message.view() {
                bail!(
                    "video receiver error: {} ({})",
                    error.error(),
                    error.debug().unwrap_or_else(|| "no debug details".into())
                );
            }
        }
        Ok(())
    }
}

impl Drop for VideoReceiver {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_synthetic_h264_rtp_stream() -> Result<()> {
        let reservation = std::net::UdpSocket::bind(("127.0.0.1", 0))?;
        let port = reservation.local_addr()?.port();
        drop(reservation);
        let receiver = VideoReceiver::start(port)?;
        let description = format!(
            "videotestsrc is-live=true num-buffers=90 pattern=smpte ! \
             video/x-raw,width=320,height=180,framerate=30/1 ! \
             openh264enc rate-control=bitrate bitrate=500000 gop-size=15 ! \
             rtph264pay pt=96 config-interval=1 ! \
             udpsink host=127.0.0.1 port={port}"
        );
        let sender = gst::parse::launch(&description)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow::anyhow!("test sender has an invalid type"))?;
        sender.set_state(gst::State::Playing)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let frame = loop {
            if let Some(frame) = receiver.try_pull_rgba()? {
                break frame;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no H.264 frame decoded"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        sender.set_state(gst::State::Null)?;
        assert_eq!((frame.width, frame.height), (320, 180));
        assert_eq!(frame.pixels.len(), 320 * 180 * 4);
        assert!(frame.pixels.iter().any(|value| *value != 0));
        Ok(())
    }

    #[test]
    fn rgba_frames_have_debuggable_dimensions() {
        let frame = VideoFrame {
            width: 2,
            height: 1,
            pixels: vec![0; 8],
        };
        assert_eq!(frame.width, 2);
        assert_eq!(frame.pixels.len(), 8);
    }
}
