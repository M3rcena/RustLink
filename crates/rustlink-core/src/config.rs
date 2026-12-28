use std::fs;
use std::net::IpAddr;
use std::path::Path;

use rustlink_protocol::{
    Capability, DEFAULT_DISCOVERY_PORT, DEFAULT_TCP_PORT, DeviceType, device::sanitize_device_name,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("configuration I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid TOML configuration: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize configuration: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Persistent TOML configuration for `rustlinkd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    pub device_name: String,
    pub device_type: DeviceType,
    pub listen_addr: IpAddr,
    /// `0` binds an ephemeral OS-assigned port.
    pub tcp_port: u16,
    pub discovery_port: u16,
    pub discovery_enabled: bool,
    pub bluetooth_enabled: bool,
    pub discovery_interval_secs: u64,
    pub heartbeat_interval_secs: u64,
    pub enabled_features: Vec<String>,
    /// Optional self-hosted Spotify Canvas API base URL (stored locally only).
    #[serde(default)]
    pub canvas_api_url: String,
    /// Optional Bearer key for the configured Canvas API (stored locally only).
    #[serde(default)]
    pub canvas_api_key: String,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            device_name: detect_hostname(),
            device_type: detect_device_type(),
            listen_addr: IpAddr::from([0, 0, 0, 0]),
            tcp_port: DEFAULT_TCP_PORT,
            discovery_port: DEFAULT_DISCOVERY_PORT,
            discovery_enabled: true,
            bluetooth_enabled: true,
            discovery_interval_secs: 5,
            heartbeat_interval_secs: 15,
            enabled_features: vec![Capability::PING.to_owned()],
            canvas_api_url: String::new(),
            canvas_api_key: String::new(),
        }
    }
}

impl DaemonConfig {
    /// Loads configuration from `path`, or writes and returns defaults if missing.
    pub fn load_or_create(path: &Path) -> Result<Self, ConfigError> {
        if path.exists() {
            let raw = fs::read_to_string(path)?;
            let mut cfg: Self = toml::from_str(&raw)?;
            cfg.device_name = sanitize_device_name(&cfg.device_name);
            Ok(cfg)
        } else {
            let cfg = Self::default();
            cfg.save(path)?;
            Ok(cfg)
        }
    }

    /// Saves configuration to `path` as readable TOML.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent()
            && !parent.exists()
        {
            fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        fs::write(path, body)?;
        Ok(())
    }

    /// Returns whether a feature capability string is enabled in config.
    pub fn is_feature_enabled(&self, capability: &str) -> bool {
        self.enabled_features.iter().any(|c| c == capability)
    }
}

fn detect_hostname() -> String {
    for path in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Ok(raw) = fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return sanitize_device_name(trimmed);
            }
        }
    }
    if let Ok(env_host) = std::env::var("HOSTNAME")
        && !env_host.trim().is_empty()
    {
        return sanitize_device_name(&env_host);
    }
    "Linux Desktop".to_owned()
}

fn detect_device_type() -> DeviceType {
    let supply = Path::new("/sys/class/power_supply");
    if let Ok(entries) = fs::read_dir(supply) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && name.starts_with("BAT")
            {
                return DeviceType::Laptop;
            }
        }
    }
    DeviceType::Desktop
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn config_roundtrip_toml() {
        let dir = tempdir();
        assert!(dir.is_ok());
        if let Ok(dir) = dir {
            let file = dir.path().join("config.toml");
            let created = DaemonConfig::load_or_create(&file);
            assert!(created.is_ok());
            let loaded = DaemonConfig::load_or_create(&file);
            assert!(loaded.is_ok());
            assert_eq!(created.ok(), loaded.ok());
        }
    }
}
