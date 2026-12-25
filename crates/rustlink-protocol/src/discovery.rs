use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{DeviceInfo, PROTOCOL_VERSION, is_version_compatible};

/// Fixed 4-byte protocol discriminator carried in UDP discovery beacons.
pub const BEACON_MAGIC: &str = "RLNK";

/// Maximum accepted UDP beacon size; fits comfortably within standard Ethernet MTU
/// with room for future capability entries without allowing amplification abuse.
pub const MAX_BEACON_SIZE: usize = 2048;

#[derive(Debug, Error)]
pub enum BeaconError {
    #[error("discovery beacon size {actual} exceeds maximum {MAX_BEACON_SIZE}")]
    TooLarge { actual: usize },
    #[error("invalid discovery beacon magic")]
    InvalidMagic,
    #[error("incompatible protocol version {remote} (expected {PROTOCOL_VERSION})")]
    IncompatibleVersion { remote: u16 },
    #[error("beacon serialization error: {0}")]
    Codec(#[from] serde_json::Error),
}

/// UDP announcement broadcast by peers on the local network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub magic: String,
    pub device: DeviceInfo,
    /// Lowercase hex SHA-256 fingerprint of the peer's TLS certificate.
    pub cert_fingerprint: String,
}

impl DiscoveryBeacon {
    pub fn new(device: DeviceInfo, cert_fingerprint: impl Into<String>) -> Self {
        Self {
            magic: BEACON_MAGIC.to_owned(),
            device,
            cert_fingerprint: cert_fingerprint.into(),
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, BeaconError> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_BEACON_SIZE {
            return Err(BeaconError::TooLarge {
                actual: bytes.len(),
            });
        }
        Ok(bytes)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, BeaconError> {
        if bytes.len() > MAX_BEACON_SIZE {
            return Err(BeaconError::TooLarge {
                actual: bytes.len(),
            });
        }
        let beacon: Self = serde_json::from_slice(bytes)?;
        if beacon.magic != BEACON_MAGIC {
            return Err(BeaconError::InvalidMagic);
        }
        if !is_version_compatible(beacon.device.protocol_version) {
            return Err(BeaconError::IncompatibleVersion {
                remote: beacon.device.protocol_version,
            });
        }
        Ok(beacon)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Capability, DeviceId, DeviceType};

    use super::*;

    #[test]
    fn beacon_roundtrip_succeeds() {
        let info = DeviceInfo::new(
            DeviceId::generate(),
            "fedora-workstation",
            DeviceType::Desktop,
            17160,
            [Capability::ping()],
        );
        let beacon = DiscoveryBeacon::new(info, "abcdef0123456789");
        let raw = beacon.to_bytes();
        assert!(raw.is_ok());

        if let Ok(bytes) = raw {
            let decoded = DiscoveryBeacon::from_bytes(&bytes);
            assert!(decoded.is_ok());
            assert_eq!(decoded.ok(), Some(beacon));
        }
    }

    #[test]
    fn rejects_invalid_magic_and_oversized_datagram() {
        let oversized = vec![b'a'; MAX_BEACON_SIZE + 1];
        assert!(matches!(
            DiscoveryBeacon::from_bytes(&oversized),
            Err(BeaconError::TooLarge { .. })
        ));

        let info = DeviceInfo::new(
            DeviceId::generate(),
            "bad-peer",
            DeviceType::Phone,
            17160,
            [Capability::ping()],
        );
        let mut beacon = DiscoveryBeacon::new(info, "00");
        beacon.magic = "NOPE".to_owned();
        if let Ok(bytes) = serde_json::to_vec(&beacon) {
            assert!(matches!(
                DiscoveryBeacon::from_bytes(&bytes),
                Err(BeaconError::InvalidMagic)
            ));
        }
    }
}
