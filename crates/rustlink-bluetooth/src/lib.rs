//! Linux BlueZ integration for RustLink.
//!
//! Provides two complementary Bluetooth capabilities over pure-Rust D-Bus (`zbus`):
//! 1. Standard BlueZ profile telemetry & control (device discovery, pairing,
//!    live battery level via `org.bluez.Battery1`, live signal strength/RSSI,
//!    AVRCP now-playing track metadata & playback control, and profile detection
//!    for HFP/PBAP/MAP/OPP/ANCS).
//! 2. Native RustLink RFCOMM Serial Port Profile (`RUSTLINK_BT_SERVICE_UUID`)
//!    via `org.bluez.ProfileManager1`, delivering async stream sockets suitable
//!    for running RustLink's TLS 1.3 mTLS wire protocol without Wi-Fi.

pub mod bluez;
pub mod rfcomm;
pub mod types;

pub use bluez::{BluezManager, BtError, BtEvent};
pub use rfcomm::{IncomingRfcomm, RfcommProfileServer, RfcommStream};
pub use types::{
    BtAdapterInfo, BtAddress, BtAddressError, BtDeviceInfo, BtMediaCommand, BtMediaInfo,
    BtProfileCapability, RUSTLINK_BT_PROFILE_PATH, RUSTLINK_BT_SERVICE_UUID,
};
