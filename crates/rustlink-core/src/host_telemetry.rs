use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rustlink_protocol::{DeviceTelemetry, PowerSource};

/// Collects live Linux host telemetry (battery, charging state, OS, model, RAM)
/// directly from sysfs/procfs so RustLink Mobile can display PC status live.
pub fn collect_host_telemetry() -> DeviceTelemetry {
    let (battery_percent, charging, power_source) =
        read_linux_battery(Path::new("/sys/class/power_supply"));
    let (memory_used_mb, memory_total_mb) = read_meminfo(Path::new("/proc/meminfo"));
    let os_name = read_os_pretty_name(Path::new("/etc/os-release"));
    let device_model = read_dmi_model(Path::new("/sys/devices/virtual/dmi/id"));
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

    DeviceTelemetry {
        battery_percent,
        charging,
        power_source,
        os_name,
        device_model,
        memory_used_mb,
        memory_total_mb,
        timestamp_ms,
    }
    .sanitized()
}

fn read_linux_battery(power_supply_dir: &Path) -> (Option<u8>, Option<bool>, Option<PowerSource>) {
    let Ok(entries) = fs::read_dir(power_supply_dir) else {
        return (None, None, None);
    };

    let mut battery_pct: Option<u8> = None;
    let mut charging: Option<bool> = None;
    let mut ac_online = false;

    for entry in entries.flatten() {
        let dir = entry.path();
        let kind = read_trimmed(&dir.join("type")).unwrap_or_default();
        match kind.as_str() {
            "Battery" if battery_pct.is_none() => {
                // Skip peripheral batteries (Bluetooth keyboards/mice exposed as hidpp/bluez).
                let scope = read_trimmed(&dir.join("scope")).unwrap_or_default();
                if scope.eq_ignore_ascii_case("Device") {
                    continue;
                }
                if let Some(cap) =
                    read_trimmed(&dir.join("capacity")).and_then(|s| s.parse::<u8>().ok())
                {
                    battery_pct = Some(cap.min(100));
                }
                if let Some(status) = read_trimmed(&dir.join("status")) {
                    charging = Some(status.eq_ignore_ascii_case("Charging"));
                }
            }
            "Mains" if read_trimmed(&dir.join("online")).as_deref() == Some("1") => {
                ac_online = true;
            }
            _ => {}
        }
    }

    let power_source = if ac_online || charging == Some(true) {
        Some(PowerSource::Ac)
    } else if battery_pct.is_some() {
        Some(PowerSource::Battery)
    } else {
        None
    };

    (battery_pct, charging, power_source)
}

fn read_meminfo(path: &Path) -> (Option<u64>, Option<u64>) {
    let Ok(contents) = fs::read_to_string(path) else {
        return (None, None);
    };
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;

    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = parse_kb_field(rest);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = parse_kb_field(rest);
        }
    }

    match (total_kb, avail_kb) {
        (Some(total), Some(avail)) => {
            let used_kb = total.saturating_sub(avail);
            (Some(used_kb / 1024), Some(total / 1024))
        }
        (Some(total), None) => (None, Some(total / 1024)),
        _ => (None, None),
    }
}

fn parse_kb_field(raw: &str) -> Option<u64> {
    raw.split_whitespace().next()?.parse::<u64>().ok()
}

fn read_os_pretty_name(path: &Path) -> Option<String> {
    let contents = fs::read_to_string(path).ok()?;
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
            let cleaned = rest.trim().trim_matches('"').trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn read_dmi_model(dmi_dir: &Path) -> Option<String> {
    let product = read_trimmed(&dmi_dir.join("product_name"))
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("System Product Name"))
        .filter(|s| !s.eq_ignore_ascii_case("Default string"));
    if product.is_some() {
        return product;
    }
    read_trimmed(&dmi_dir.join("board_name"))
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("Default string"))
}

fn read_trimmed(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_telemetry_collects_linux_memory_and_os() {
        let info = collect_host_telemetry();
        assert!(info.timestamp_ms > 0);
        assert!(info.memory_total_mb.is_some_and(|mb| mb > 0));
    }
}
