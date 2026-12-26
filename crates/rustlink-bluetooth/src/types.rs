use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Custom 128-bit Bluetooth RFCOMM Service UUID advertised by RustLink peers.
pub const RUSTLINK_BT_SERVICE_UUID: &str = "e84a3b10-7c4d-4f2a-9a1e-526c696e6b01";

/// D-Bus object path registered with BlueZ `org.bluez.ProfileManager1`.
pub const RUSTLINK_BT_PROFILE_PATH: &str = "/io/rustlink/bt_profile";

// Standard Bluetooth SIG base UUID prefixes (lowercased).
const UUID_SPP: &str = "00001101-";
const UUID_OPP: &str = "00001105-";
const UUID_AUDIO_SOURCE: &str = "0000110a-";
const UUID_AUDIO_SINK: &str = "0000110b-";
const UUID_AVRCP_TARGET: &str = "0000110c-";
const UUID_AVRCP_CTRL: &str = "0000110e-";
const UUID_HFP_HANDSFREE: &str = "0000111e-";
const UUID_HFP_GATEWAY: &str = "0000111f-";
const UUID_PBAP_PSE: &str = "0000112f-";
const UUID_MAP_MAS: &str = "00001132-";
const UUID_MAP_MNS: &str = "00001133-";
const UUID_BATTERY_GATT: &str = "0000180f-";
const UUID_APPLE_ANCS: &str = "7905f431-b5ce-4e99-a40f-4b1e122d00d0";
const UUID_APPLE_AMS: &str = "89d3502b-0f36-433a-8ef4-c502ad55f8dc";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid Bluetooth address '{0}': expected AA:BB:CC:DD:EE:FF")]
pub struct BtAddressError(String);

/// Normalized uppercase 48-bit Bluetooth MAC address (`AA:BB:CC:DD:EE:FF`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BtAddress(String);

impl BtAddress {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Converts `AA:BB:CC:DD:EE:FF` into the BlueZ D-Bus suffix `dev_AA_BB_CC_DD_EE_FF`.
    pub fn to_bluez_dev_segment(&self) -> String {
        format!("dev_{}", self.0.replace(':', "_"))
    }

    /// Parses a BlueZ D-Bus device path ending in `dev_AA_BB_CC_DD_EE_FF`.
    pub fn from_bluez_path(path: &str) -> Option<Self> {
        for segment in path.split('/').rev() {
            if let Some(rest) = segment.strip_prefix("dev_") {
                let mac = rest.replace('_', ":");
                if let Ok(addr) = Self::from_str(&mac) {
                    return Some(addr);
                }
            }
        }
        None
    }
}

impl fmt::Display for BtAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for BtAddress {
    type Err = BtAddressError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        let parts: Vec<&str> = trimmed.split(':').collect();
        if parts.len() != 6
            || parts
                .iter()
                .any(|p| p.len() != 2 || !p.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(BtAddressError(trimmed.to_owned()));
        }
        Ok(Self(trimmed.to_ascii_uppercase()))
    }
}

impl Serialize for BtAddress {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for BtAddress {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

/// Local Linux Bluetooth controller state (`org.bluez.Adapter1`).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtAdapterInfo {
    pub object_path: String,
    pub address: String,
    pub name: String,
    pub alias: String,
    pub powered: bool,
    pub discovering: bool,
    pub discoverable: bool,
    pub pairable: bool,
}

/// High-level Bluetooth profile capabilities decoded from a remote device's
/// advertised Service UUIDs and live BlueZ interfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtProfileCapability {
    /// Custom RustLink RFCOMM encrypted data channel.
    RustLinkRfcomm,
    /// Battery percentage reporting (`org.bluez.Battery1` / GATT 0x180F).
    Battery,
    /// Hands-Free Profile (voice calls, call state, AT battery reporting).
    HandsFree,
    /// A2DP audio streaming.
    Audio,
    /// AVRCP now-playing track info and remote playback control.
    MediaControl,
    /// PBAP phonebook / contacts and call history access.
    PhonebookAccess,
    /// MAP SMS / message access over Bluetooth.
    MessageAccess,
    /// OPP direct file transfer.
    ObjectPush,
    /// Generic RFCOMM Serial Port Profile.
    SerialPort,
    /// Apple Notification Center Service (iOS BLE notifications).
    AppleNotifications,
    /// Apple Media Service (iOS BLE media control).
    AppleMedia,
}

impl BtProfileCapability {
    pub const fn label(self) -> &'static str {
        match self {
            Self::RustLinkRfcomm => "RustLink RFCOMM",
            Self::Battery => "Battery",
            Self::HandsFree => "Hands-Free (Calls)",
            Self::Audio => "Audio (A2DP)",
            Self::MediaControl => "Media (AVRCP)",
            Self::PhonebookAccess => "Contacts (PBAP)",
            Self::MessageAccess => "Messages (MAP)",
            Self::ObjectPush => "File Push (OPP)",
            Self::SerialPort => "Serial (SPP)",
            Self::AppleNotifications => "iOS Notifications (ANCS)",
            Self::AppleMedia => "iOS Media (AMS)",
        }
    }
}

impl fmt::Display for BtProfileCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Decodes raw BlueZ UUID strings into structured [`BtProfileCapability`] flags.
pub fn decode_profile_capabilities(
    uuids: &[String],
    has_battery_iface: bool,
) -> Vec<BtProfileCapability> {
    let mut caps = Vec::new();
    let mut push_unique = |cap: BtProfileCapability| {
        if !caps.contains(&cap) {
            caps.push(cap);
        }
    };

    if has_battery_iface {
        push_unique(BtProfileCapability::Battery);
    }

    for raw in uuids {
        let lower = raw.to_ascii_lowercase();
        if lower == RUSTLINK_BT_SERVICE_UUID {
            push_unique(BtProfileCapability::RustLinkRfcomm);
        } else if lower.starts_with(UUID_BATTERY_GATT) {
            push_unique(BtProfileCapability::Battery);
        } else if lower.starts_with(UUID_HFP_HANDSFREE) || lower.starts_with(UUID_HFP_GATEWAY) {
            push_unique(BtProfileCapability::HandsFree);
        } else if lower.starts_with(UUID_AUDIO_SOURCE) || lower.starts_with(UUID_AUDIO_SINK) {
            push_unique(BtProfileCapability::Audio);
        } else if lower.starts_with(UUID_AVRCP_CTRL) || lower.starts_with(UUID_AVRCP_TARGET) {
            push_unique(BtProfileCapability::MediaControl);
        } else if lower.starts_with(UUID_PBAP_PSE) {
            push_unique(BtProfileCapability::PhonebookAccess);
        } else if lower.starts_with(UUID_MAP_MAS) || lower.starts_with(UUID_MAP_MNS) {
            push_unique(BtProfileCapability::MessageAccess);
        } else if lower.starts_with(UUID_OPP) {
            push_unique(BtProfileCapability::ObjectPush);
        } else if lower.starts_with(UUID_SPP) {
            push_unique(BtProfileCapability::SerialPort);
        } else if lower == UUID_APPLE_ANCS {
            push_unique(BtProfileCapability::AppleNotifications);
        } else if lower == UUID_APPLE_AMS {
            push_unique(BtProfileCapability::AppleMedia);
        }
    }

    caps.sort();
    caps
}

/// Live AVRCP now-playing track metadata from `org.bluez.MediaPlayer1`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BtMediaInfo {
    pub player_name: Option<String>,
    pub status: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u32>,
    pub position_ms: Option<u32>,
}

/// Remote playback command executed over `org.bluez.MediaPlayer1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BtMediaCommand {
    Play,
    Pause,
    Next,
    Previous,
}

impl BtMediaCommand {
    pub const fn dbus_method(self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::Pause => "Pause",
            Self::Next => "Next",
            Self::Previous => "Previous",
        }
    }
}

/// Combined live BlueZ snapshot for one remote Bluetooth device.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtDeviceInfo {
    pub address: BtAddress,
    pub object_path: String,
    pub name: String,
    pub alias: String,
    pub icon: Option<String>,
    pub is_phone: bool,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub blocked: bool,
    /// Live received signal strength indicator in dBm, if reported by BlueZ.
    pub rssi: Option<i16>,
    pub tx_power: Option<i16>,
    /// Live battery level (0–100%) from `org.bluez.Battery1`, if supported.
    pub battery_percent: Option<u8>,
    /// Live media metadata from `org.bluez.MediaPlayer1`, if a player is active.
    pub media: Option<BtMediaInfo>,
    pub profiles: Vec<BtProfileCapability>,
    pub uuids: Vec<String>,
    pub has_rustlink_service: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_formats_bt_address() {
        let addr = BtAddress::from_str("aa:bb:cc:dd:ee:ff");
        assert!(addr.is_ok());
        if let Ok(addr) = addr {
            assert_eq!(addr.as_str(), "AA:BB:CC:DD:EE:FF");
            assert_eq!(addr.to_bluez_dev_segment(), "dev_AA_BB_CC_DD_EE_FF");
            assert_eq!(
                BtAddress::from_bluez_path("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/player0"),
                Some(addr)
            );
        }

        assert!(BtAddress::from_str("not-a-mac").is_err());
        assert!(BtAddress::from_str("AA:BB:CC:DD:EE").is_err());
    }

    #[test]
    fn decodes_standard_phone_profiles() {
        let uuids = vec![
            "0000111f-0000-1000-8000-00805f9b34fb".to_owned(),
            "0000112f-0000-1000-8000-00805f9b34fb".to_owned(),
            "00001132-0000-1000-8000-00805f9b34fb".to_owned(),
            RUSTLINK_BT_SERVICE_UUID.to_owned(),
        ];
        let caps = decode_profile_capabilities(&uuids, true);
        assert!(caps.contains(&BtProfileCapability::RustLinkRfcomm));
        assert!(caps.contains(&BtProfileCapability::Battery));
        assert!(caps.contains(&BtProfileCapability::HandsFree));
        assert!(caps.contains(&BtProfileCapability::PhonebookAccess));
        assert!(caps.contains(&BtProfileCapability::MessageAccess));
    }
}
