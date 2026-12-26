use serde::{Deserialize, Serialize};

use crate::device::sanitize_device_name;

/// Power source reported alongside exact device battery telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerSource {
    Ac,
    Usb,
    Wireless,
    Battery,
    #[default]
    Unknown,
}

/// Bidirectional device telemetry exchanged between Linux host and mobile app
/// over the `rustlink.telemetry` capability.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeviceTelemetry {
    /// Exact battery charge percentage (`0..=100`), if the device has a battery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_percent: Option<u8>,
    /// Whether the battery is actively charging.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charging: Option<bool>,
    /// Current power source (`ac`, `usb`, `wireless`, `battery`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_source: Option<PowerSource>,
    /// Operating system display name (e.g. `"Fedora Linux 45"`, `"Android 14"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_name: Option<String>,
    /// Hardware model label (e.g. `"Redmi Note 12"`, `"ThinkPad"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_model: Option<String>,
    /// Used system RAM in MiB, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_used_mb: Option<u64>,
    /// Total system RAM in MiB, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_total_mb: Option<u64>,
    /// Unix epoch timestamp in milliseconds when the reading was captured.
    #[serde(default)]
    pub timestamp_ms: u64,
}

impl DeviceTelemetry {
    /// Clamps percentages and strips control characters from untrusted wire input.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.battery_percent = self.battery_percent.map(|pct| pct.min(100));
        self.os_name = self.os_name.map(|s| sanitize_device_name(&s));
        self.device_model = self.device_model.map(|s| sanitize_device_name(&s));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_sanitizes_bounds_and_control_chars() {
        let raw = DeviceTelemetry {
            battery_percent: Some(142),
            charging: Some(true),
            power_source: Some(PowerSource::Usb),
            os_name: Some("Android\n14\t".to_owned()),
            device_model: Some("Redmi\0Note 12".to_owned()),
            memory_used_mb: Some(4096),
            memory_total_mb: Some(8192),
            timestamp_ms: 1_700_000_000_000,
        };
        let clean = raw.sanitized();
        assert_eq!(clean.battery_percent, Some(100));
        assert_eq!(clean.os_name.as_deref(), Some("Android14"));
        assert_eq!(clean.device_model.as_deref(), Some("RedmiNote 12"));
    }
}
