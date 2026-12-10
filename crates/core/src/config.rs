use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MIN_BITRATE_KBPS: u32 = 1_000;
pub const MAX_BITRATE_KBPS: u32 = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    H264,
    H265,
    Av1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BandwidthMode {
    Auto { min_kbps: u32, max_kbps: u32 },
    Manual { kbps: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamConfig {
    pub bandwidth: BandwidthMode,
    pub codec: VideoCodec,
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u16,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            bandwidth: BandwidthMode::Auto {
                min_kbps: 2_000,
                max_kbps: 12_000,
            },
            codec: VideoCodec::H264,
            max_width: 1920,
            max_height: 1080,
            fps: 60,
        }
    }
}

impl StreamConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        match self.bandwidth {
            BandwidthMode::Auto { min_kbps, max_kbps } => {
                validate_bitrate(min_kbps)?;
                validate_bitrate(max_kbps)?;
                if min_kbps > max_kbps {
                    return Err(ConfigError::InvalidBitrateRange);
                }
            }
            BandwidthMode::Manual { kbps } => validate_bitrate(kbps)?,
        }

        if !(16..=7680).contains(&self.max_width) || !(16..=4320).contains(&self.max_height) {
            return Err(ConfigError::InvalidResolution);
        }
        if !(1..=120).contains(&self.fps) {
            return Err(ConfigError::InvalidFrameRate);
        }
        Ok(())
    }

    pub fn set_manual_bitrate(&mut self, kbps: u32) -> Result<(), ConfigError> {
        validate_bitrate(kbps)?;
        self.bandwidth = BandwidthMode::Manual { kbps };
        Ok(())
    }

    pub fn initial_bitrate_kbps(&self) -> u32 {
        match self.bandwidth {
            BandwidthMode::Auto { max_kbps, .. } => max_kbps,
            BandwidthMode::Manual { kbps } => kbps,
        }
    }
}

fn validate_bitrate(kbps: u32) -> Result<(), ConfigError> {
    if (MIN_BITRATE_KBPS..=MAX_BITRATE_KBPS).contains(&kbps) {
        Ok(())
    } else {
        Err(ConfigError::InvalidBitrate(kbps))
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("bitrate must be between 1000 and 50000 kbps, got {0}")]
    InvalidBitrate(u32),
    #[error("automatic bitrate minimum cannot exceed its maximum")]
    InvalidBitrateRange,
    #[error("resolution must be within 16x16 and 7680x4320")]
    InvalidResolution,
    #[error("frame rate must be between 1 and 120 fps")]
    InvalidFrameRate,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_bitrate_is_validated() {
        let mut config = StreamConfig::default();
        assert!(config.set_manual_bitrate(8_000).is_ok());
        assert_eq!(config.initial_bitrate_kbps(), 8_000);
        assert_eq!(
            config.set_manual_bitrate(999),
            Err(ConfigError::InvalidBitrate(999))
        );
        assert_eq!(
            config.set_manual_bitrate(50_001),
            Err(ConfigError::InvalidBitrate(50_001))
        );
    }

    #[test]
    fn automatic_range_must_be_ordered() {
        let config = StreamConfig {
            bandwidth: BandwidthMode::Auto {
                min_kbps: 10_000,
                max_kbps: 5_000,
            },
            ..StreamConfig::default()
        };
        assert_eq!(config.validate(), Err(ConfigError::InvalidBitrateRange));
    }

    #[test]
    fn defaults_are_valid() {
        StreamConfig::default().validate().unwrap();
    }
}
