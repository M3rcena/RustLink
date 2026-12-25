use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::{Capability, PROTOCOL_VERSION};

/// Maximum UTF-8 character count retained when sanitizing peer device names.
pub const MAX_DEVICE_NAME_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid device id: {0}")]
pub struct DeviceIdError(String);

/// Persistent per-device UUIDv4 identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(Uuid);

impl DeviceId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    pub const fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    pub const fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for DeviceId {
    type Err = DeviceIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s)
            .map(Self)
            .map_err(|err| DeviceIdError(err.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceType {
    #[default]
    Desktop,
    Laptop,
    Phone,
    Tablet,
    #[serde(other)]
    Unknown,
}

impl fmt::Display for DeviceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Desktop => "desktop",
            Self::Laptop => "laptop",
            Self::Phone => "phone",
            Self::Tablet => "tablet",
            Self::Unknown => "unknown",
        };
        f.write_str(label)
    }
}

/// Public device metadata advertised in discovery beacons and `Hello` handshakes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub device_type: DeviceType,
    pub protocol_version: u16,
    /// TCP port accepting TLS 1.3 sessions on this peer.
    pub tcp_port: u16,
    pub capabilities: BTreeSet<Capability>,
}

impl DeviceInfo {
    pub fn new(
        id: DeviceId,
        name: impl AsRef<str>,
        device_type: DeviceType,
        tcp_port: u16,
        capabilities: impl IntoIterator<Item = Capability>,
    ) -> Self {
        Self {
            id,
            name: sanitize_device_name(name.as_ref()),
            device_type,
            protocol_version: PROTOCOL_VERSION,
            tcp_port,
            capabilities: capabilities.into_iter().collect(),
        }
    }

    pub fn supports(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c.as_str() == capability)
    }
}

/// Strips control characters and caps length so untrusted peer names cannot
/// inject terminal escape sequences or bloat UI/log output.
pub fn sanitize_device_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_DEVICE_NAME_LEN)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "RustLink Device".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_roundtrip() {
        let id = DeviceId::generate();
        let text = id.to_string();
        let parsed = DeviceId::from_str(&text);
        assert_eq!(parsed, Ok(id));
    }

    #[test]
    fn sanitize_strips_control_chars_and_bounds_len() {
        assert_eq!(sanitize_device_name("  My\nLinux\tPC  "), "MyLinuxPC");
        assert_eq!(sanitize_device_name("\n\t  "), "RustLink Device");
        let long = "x".repeat(200);
        assert_eq!(sanitize_device_name(&long).len(), MAX_DEVICE_NAME_LEN);
    }
}
