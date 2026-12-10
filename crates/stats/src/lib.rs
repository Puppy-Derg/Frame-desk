use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use frame_desk_core::protocol::{GpuTelemetry, Telemetry};
use sysinfo::System;

pub struct SystemMonitor {
    system: System,
    #[cfg(feature = "nvidia")]
    nvml: Option<nvml_wrapper::Nvml>,
}

impl SystemMonitor {
    pub fn new() -> Self {
        let mut system = System::new();
        system.refresh_cpu_all();
        #[cfg(feature = "nvidia")]
        let nvml = nvml_wrapper::Nvml::init().ok();
        Self {
            system,
            #[cfg(feature = "nvidia")]
            nvml,
        }
    }

    pub fn sample(&mut self) -> Telemetry {
        self.system.refresh_cpu_usage();
        let mut gpus = collect_sysfs_gpus(Path::new("/sys/class/drm")).unwrap_or_default();
        #[cfg(feature = "nvidia")]
        if let Some(nvml) = &self.nvml {
            gpus.extend(collect_nvidia_gpus(nvml));
        }
        Telemetry {
            timestamp_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            cpu_usage_percent: self.system.global_cpu_usage(),
            gpus,
        }
    }
}

impl Default for SystemMonitor {
    fn default() -> Self {
        Self::new()
    }
}

fn collect_sysfs_gpus(root: &Path) -> std::io::Result<Vec<GpuTelemetry>> {
    let mut gpus = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let device = entry.path().join("device");
        if read_hex(&device.join("vendor")) == Some(0x10de) {
            continue;
        }
        let usage_percent = read_value::<u8>(&device.join("gpu_busy_percent"));
        let vram_used_bytes = read_value::<u64>(&device.join("mem_info_vram_used"));
        let vram_total_bytes = read_value::<u64>(&device.join("mem_info_vram_total"));
        if usage_percent.is_none() && vram_used_bytes.is_none() && vram_total_bytes.is_none() {
            continue;
        }
        let vendor = match read_hex(&device.join("vendor")) {
            Some(0x1002) => "AMD",
            Some(0x8086) => "Intel",
            _ => "DRM",
        };
        gpus.push(GpuTelemetry {
            name: format!("{vendor} GPU ({name})"),
            usage_percent: usage_percent.map(|usage| usage as f32),
            vram_used_bytes,
            vram_total_bytes,
        });
    }
    gpus.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(gpus)
}

fn read_value<T>(path: &Path) -> Option<T>
where
    T: std::str::FromStr,
{
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_hex(path: &Path) -> Option<u32> {
    let value = fs::read_to_string(path).ok()?;
    u32::from_str_radix(value.trim().trim_start_matches("0x"), 16).ok()
}

#[cfg(feature = "nvidia")]
fn collect_nvidia_gpus(nvml: &nvml_wrapper::Nvml) -> Vec<GpuTelemetry> {
    let count = nvml.device_count().unwrap_or(0);
    (0..count)
        .filter_map(|index| {
            let device = nvml.device_by_index(index).ok()?;
            let name = device
                .name()
                .unwrap_or_else(|_| format!("NVIDIA GPU {index}"));
            let usage_percent = device
                .utilization_rates()
                .ok()
                .map(|usage| usage.gpu as f32);
            let memory = device.memory_info().ok();
            Some(GpuTelemetry {
                name,
                usage_percent,
                vram_used_bytes: memory.as_ref().map(|memory| memory.used),
                vram_total_bytes: memory.map(|memory| memory.total),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn reads_amd_usage_and_vram_without_root_access() {
        let directory = tempdir().unwrap();
        let device = directory.path().join("card0/device");
        fs::create_dir_all(&device).unwrap();
        fs::write(device.join("vendor"), "0x1002\n").unwrap();
        fs::write(device.join("gpu_busy_percent"), "42\n").unwrap();
        fs::write(device.join("mem_info_vram_used"), "1024\n").unwrap();
        fs::write(device.join("mem_info_vram_total"), "8192\n").unwrap();

        let gpus = collect_sysfs_gpus(directory.path()).unwrap();
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].usage_percent, Some(42.0));
        assert_eq!(gpus[0].vram_used_bytes, Some(1024));
        assert_eq!(gpus[0].vram_total_bytes, Some(8192));
    }

    #[test]
    fn ignores_render_nodes_and_nvidia_sysfs_duplicates() {
        let directory = tempdir().unwrap();
        for name in ["card0-DP-1", "renderD128"] {
            fs::create_dir_all(directory.path().join(name)).unwrap();
        }
        let nvidia = directory.path().join("card1/device");
        fs::create_dir_all(&nvidia).unwrap();
        fs::write(nvidia.join("vendor"), "0x10de").unwrap();
        fs::write(nvidia.join("gpu_busy_percent"), "55").unwrap();
        assert!(collect_sysfs_gpus(directory.path()).unwrap().is_empty());
    }

    #[test]
    fn live_cpu_sample_is_bounded() {
        let mut monitor = SystemMonitor::new();
        let sample = monitor.sample();
        assert!((0.0..=100.0).contains(&sample.cpu_usage_percent));
    }
}
