use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use font8x8::unicode::{BasicFonts, UnicodeFonts};
use frame_desk_core::config::{BandwidthMode, StreamConfig};
use frame_desk_core::protocol::Telemetry;
use frame_desk_openvr::{ApplicationType, Button, Context, Hand, Matrix34};
use frame_desk_video::VideoFrame;

const DESKTOP_WIDTH_METERS: f32 = 1.6;
const WRIST_WIDTH: u32 = 512;
const WRIST_HEIGHT: u32 = 256;
const DRAG_OFFSET: Matrix34 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, -0.1],
    [0.0, 0.0, 1.0, -0.5],
];
const WRIST_OFFSET: Matrix34 = [
    [0.7, -0.7, 0.0, 0.0],
    [0.7, 0.7, 0.0, 0.04],
    [0.0, 0.0, 1.0, 0.08],
];

pub struct HeadsetOverlay {
    context: Context,
    desktop: u64,
    wrist: u64,
    placement: Matrix34,
    data_dir: PathBuf,
    left: Option<u32>,
    right: Option<u32>,
    dragging: bool,
    reset_was_pressed: bool,
    config: StreamConfig,
}

impl HeadsetOverlay {
    pub fn new(data_dir: PathBuf, config: StreamConfig) -> Result<Self> {
        let context =
            Context::init(ApplicationType::Overlay).context("initialize OpenVR overlay")?;
        let desktop = context
            .create_overlay("frame-desk.desktop", "Frame Desk Desktop")
            .context("create desktop overlay")?;
        let wrist = context
            .create_overlay("frame-desk.wrist", "Frame Desk Statistics")
            .context("create wrist overlay")?;
        let placement = load_placement(&data_dir).unwrap_or_else(default_placement);
        context.set_overlay_width(desktop, DESKTOP_WIDTH_METERS)?;
        context.set_overlay_width(wrist, 0.16)?;
        context.set_overlay_transform_absolute(desktop, placement)?;
        context.set_overlay_visibility(desktop, true)?;
        context.set_overlay_visibility(wrist, true)?;
        let overlay = Self {
            context,
            desktop,
            wrist,
            placement,
            data_dir,
            left: None,
            right: None,
            dragging: false,
            reset_was_pressed: false,
            config,
        };
        overlay.update_wrist(None)?;
        Ok(overlay)
    }

    pub fn update_video(&mut self, mut frame: VideoFrame) -> Result<()> {
        self.context.set_overlay_rgba(
            self.desktop,
            &mut frame.pixels,
            frame.width,
            frame.height,
        )?;
        Ok(())
    }

    pub fn update_telemetry(&mut self, telemetry: &Telemetry) -> Result<()> {
        self.update_wrist(Some(telemetry))
    }

    pub fn update_config(&mut self, config: StreamConfig) {
        self.config = config;
    }

    pub fn poll_controls(&mut self) -> Result<bool> {
        if self.context.should_quit()? {
            return Ok(true);
        }
        self.left = self.context.controller_index(Hand::Left)?;
        self.right = self.context.controller_index(Hand::Right)?;
        if let Some(left) = self.left {
            self.context
                .set_overlay_transform_relative(self.wrist, left, WRIST_OFFSET)?;
        }

        let reset_pressed = match self.right {
            Some(right) => self.context.button_pressed(right, Button::A)?,
            None => false,
        };
        if reset_pressed && !self.reset_was_pressed {
            self.reset_position()?;
        }
        self.reset_was_pressed = reset_pressed;

        let grip_pressed = match self.right {
            Some(right) => self.context.button_pressed(right, Button::Grip)?,
            None => false,
        };
        if grip_pressed && !self.dragging {
            self.dragging = true;
        }
        if self.dragging && grip_pressed {
            if let Some(right) = self.right {
                self.context
                    .set_overlay_transform_relative(self.desktop, right, DRAG_OFFSET)?;
            }
        } else if self.dragging && !grip_pressed {
            self.dragging = false;
            if let Some(pose) = self
                .right
                .map(|right| self.context.device_pose(right))
                .transpose()?
                .flatten()
            {
                self.placement = multiply(pose, DRAG_OFFSET);
                self.context
                    .set_overlay_transform_absolute(self.desktop, self.placement)?;
                save_placement(&self.data_dir, self.placement)?;
            }
        }
        Ok(false)
    }

    fn reset_position(&mut self) -> Result<()> {
        self.placement = self
            .context
            .device_pose(0)?
            .map(recenter_for_hmd)
            .unwrap_or_else(default_placement);
        self.context
            .set_overlay_transform_absolute(self.desktop, self.placement)?;
        save_placement(&self.data_dir, self.placement)?;
        Ok(())
    }

    fn update_wrist(&self, telemetry: Option<&Telemetry>) -> Result<()> {
        let mut pixels = render_wrist(telemetry, &self.config);
        self.context
            .set_overlay_rgba(self.wrist, &mut pixels, WRIST_WIDTH, WRIST_HEIGHT)?;
        Ok(())
    }
}

fn default_placement() -> Matrix34 {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 1.2],
        [0.0, 0.0, 1.0, -1.5],
    ]
}

fn recenter_for_hmd(hmd: Matrix34) -> Matrix34 {
    let mut forward = [-hmd[0][2], 0.0, -hmd[2][2]];
    let length = (forward[0] * forward[0] + forward[2] * forward[2]).sqrt();
    if length < 0.001 {
        forward = [0.0, 0.0, -1.0];
    } else {
        forward[0] /= length;
        forward[2] /= length;
    }
    let right = [-forward[2], 0.0, forward[0]];
    let back = [-forward[0], 0.0, -forward[2]];
    [
        [right[0], 0.0, back[0], hmd[0][3] + forward[0] * 1.5],
        [0.0, 1.0, 0.0, hmd[1][3]],
        [right[2], 0.0, back[2], hmd[2][3] + forward[2] * 1.5],
    ]
}

fn multiply(left: Matrix34, right: Matrix34) -> Matrix34 {
    let mut output = [[0.0; 4]; 3];
    for (row, output_row) in output.iter_mut().enumerate() {
        for column in 0..4 {
            output_row[column] = (0..3)
                .map(|index| left[row][index] * right[index][column])
                .sum::<f32>();
        }
        output_row[3] += left[row][3];
    }
    output
}

fn load_placement(data_dir: &Path) -> Option<Matrix34> {
    let bytes = std::fs::read(data_dir.join("placement.json")).ok()?;
    let placement: Matrix34 = serde_json::from_slice(&bytes).ok()?;
    placement
        .iter()
        .flatten()
        .all(|value| value.is_finite())
        .then_some(placement)
}

fn save_placement(data_dir: &Path, placement: Matrix34) -> Result<()> {
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(
        data_dir.join("placement.json"),
        serde_json::to_vec_pretty(&placement)?,
    )?;
    Ok(())
}

fn render_wrist(telemetry: Option<&Telemetry>, config: &StreamConfig) -> Vec<u8> {
    let mut pixels = vec![0; WRIST_WIDTH as usize * WRIST_HEIGHT as usize * 4];
    fill(&mut pixels, [12, 18, 28, 245]);
    let (cpu, gpu, vram) = match telemetry {
        Some(telemetry) => {
            let gpu = telemetry.gpus.first();
            let gpu_usage = gpu.and_then(|gpu| gpu.usage_percent);
            let vram = match gpu.and_then(|gpu| gpu.vram_used_bytes.zip(gpu.vram_total_bytes)) {
                Some((used, total)) => format!(
                    "VRAM {:.1}/{:.1} GB",
                    used as f64 / 1_073_741_824.0,
                    total as f64 / 1_073_741_824.0
                ),
                None => "VRAM --".into(),
            };
            (Some(telemetry.cpu_usage_percent), gpu_usage, vram)
        }
        None => (None, None, "VRAM --".into()),
    };
    let bandwidth = match config.bandwidth {
        BandwidthMode::Manual { kbps } => format!("RATE {} KBPS", kbps),
        BandwidthMode::Auto { min_kbps, max_kbps } => {
            format!("AUTO {}-{} KBPS", min_kbps, max_kbps)
        }
    };
    let lines = [
        format_percent("CPU", cpu),
        format_percent("GPU", gpu),
        vram,
        bandwidth,
        "R GRIP  MOVE".into(),
        "R A     RESET".into(),
    ];
    let fonts = BasicFonts::new();
    for (index, line) in lines.iter().enumerate() {
        draw_text(
            &mut pixels,
            &fonts,
            18,
            16 + index as u32 * 38,
            3,
            line,
            [220, 240, 245, 255],
        );
    }
    draw_bar(&mut pixels, 300, 20, 180, cpu);
    draw_bar(&mut pixels, 300, 58, 180, gpu);
    pixels
}

fn format_percent(label: &str, value: Option<f32>) -> String {
    match value {
        Some(value) => format!("{label} {value:5.1}%"),
        None => format!("{label}    --%"),
    }
}

fn fill(pixels: &mut [u8], color: [u8; 4]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&color);
    }
}

fn draw_bar(pixels: &mut [u8], x: u32, y: u32, width: u32, value: Option<f32>) {
    let fraction = value.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
    rectangle(pixels, x, y, width, 12, [45, 55, 70, 255]);
    rectangle(
        pixels,
        x,
        y,
        (width as f32 * fraction) as u32,
        12,
        [40, 200, 190, 255],
    );
}

fn rectangle(pixels: &mut [u8], x: u32, y: u32, width: u32, height: u32, color: [u8; 4]) {
    for py in y..(y + height).min(WRIST_HEIGHT) {
        for px in x..(x + width).min(WRIST_WIDTH) {
            let offset = ((py * WRIST_WIDTH + px) * 4) as usize;
            pixels[offset..offset + 4].copy_from_slice(&color);
        }
    }
}

fn draw_text(
    pixels: &mut [u8],
    fonts: &BasicFonts,
    x: u32,
    y: u32,
    scale: u32,
    text: &str,
    color: [u8; 4],
) {
    for (character_index, character) in text.chars().enumerate() {
        let Some(glyph) = fonts.get(character) else {
            continue;
        };
        for (row, bits) in glyph.iter().enumerate() {
            for column in 0..8_u32 {
                if bits & (1 << column) == 0 {
                    continue;
                }
                rectangle(
                    pixels,
                    x + (character_index as u32 * 8 + column) * scale,
                    y + row as u32 * scale,
                    scale,
                    scale,
                    color,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recenter_places_desktop_in_front_of_hmd() {
        let placement = recenter_for_hmd(default_placement());
        assert_eq!(placement[0][3], 0.0);
        assert_eq!(placement[1][3], 1.2);
        assert_eq!(placement[2][3], -3.0);
    }

    #[test]
    fn affine_multiplication_preserves_translation() {
        let pose = [
            [1.0, 0.0, 0.0, 2.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 3.0],
        ];
        let result = multiply(pose, DRAG_OFFSET);
        assert_eq!(result[0][3], 2.0);
        assert_eq!(result[1][3], 0.9);
        assert_eq!(result[2][3], 2.5);
    }

    #[test]
    fn wrist_panel_has_expected_rgba_size() {
        let pixels = render_wrist(None, &StreamConfig::default());
        assert_eq!(pixels.len(), (WRIST_WIDTH * WRIST_HEIGHT * 4) as usize);
    }
}
