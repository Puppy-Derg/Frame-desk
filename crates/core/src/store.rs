use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::pairing::SessionToken;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDevice {
    pub device_id: Uuid,
    pub device_name: String,
    pub token: SessionToken,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedHost {
    pub device_id: Uuid,
    pub host_name: String,
    pub token: SessionToken,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PairedDevices {
    pub devices: Vec<PairedDevice>,
}

impl PairedDevices {
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        load_or_default(path)
    }

    pub fn save(&self, path: &Path) -> Result<(), StoreError> {
        save_private(path, self)
    }

    pub fn upsert(&mut self, device: PairedDevice) {
        if let Some(existing) = self
            .devices
            .iter_mut()
            .find(|existing| existing.device_id == device.device_id)
        {
            *existing = device;
        } else {
            self.devices.push(device);
        }
    }

    pub fn find(&self, device_id: Uuid) -> Option<&PairedDevice> {
        self.devices
            .iter()
            .find(|device| device.device_id == device_id)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PairedHosts {
    pub hosts: Vec<PairedHost>,
}

impl PairedHosts {
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        load_or_default(path)
    }

    pub fn save(&self, path: &Path) -> Result<(), StoreError> {
        save_private(path, self)
    }

    pub fn upsert(&mut self, host: PairedHost) {
        if let Some(existing) = self
            .hosts
            .iter_mut()
            .find(|existing| existing.device_id == host.device_id)
        {
            *existing = host;
        } else {
            self.hosts.push(host);
        }
    }

    pub fn find(&self, device_id: Uuid) -> Option<&PairedHost> {
        self.hosts.iter().find(|host| host.device_id == device_id)
    }
}

fn load_or_default<T>(path: &Path) -> Result<T, StoreError>
where
    T: Default + for<'de> Deserialize<'de>,
{
    if !path.exists() {
        return Ok(T::default());
    }
    let bytes = fs::read(path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn save_private<T>(path: &Path, value: &T) -> Result<(), StoreError>
where
    T: Serialize,
{
    let parent = path.parent().ok_or(StoreError::MissingParent)?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        env!("CARGO_PKG_NAME"),
        Uuid::new_v4()
    ));
    let bytes = serde_json::to_vec_pretty(value)?;
    let result = (|| -> Result<(), StoreError> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("credential path has no parent directory")]
    MissingParent,
    #[error("credential storage I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("credential storage is invalid: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn credentials_round_trip_with_private_permissions() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("devices.json");
        let device = PairedDevice {
            device_id: Uuid::new_v4(),
            device_name: "Frame".into(),
            token: SessionToken::generate(),
        };
        let mut devices = PairedDevices::default();
        devices.upsert(device.clone());
        devices.save(&path).unwrap();

        let loaded = PairedDevices::load(&path).unwrap();
        assert_eq!(loaded.devices.len(), 1);
        assert_eq!(loaded.devices[0].device_id, device.device_id);
        assert_eq!(loaded.devices[0].token.as_bytes(), device.token.as_bytes());
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn missing_credentials_start_empty() {
        let directory = tempdir().unwrap();
        let loaded = PairedHosts::load(&directory.path().join("hosts.json")).unwrap();
        assert!(loaded.hosts.is_empty());
    }
}
