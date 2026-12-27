use std::net::SocketAddr;

use rustlink_bluetooth::{BtAdapterInfo, BtAddress, BtDeviceInfo, BtMediaCommand};
use rustlink_core::{DeviceRecord, FeatureMetadata, LinkEvent, PeerNotification};
use rustlink_crypto::CertFingerprint;
use rustlink_protocol::{
    CallLogEntry, Capability, DeviceId, DeviceTelemetry, DeviceType, MediaControlAction,
    MediaState, SimCardInfo, SmsContact, SmsMessage, SmsSendRequest, SmsThread,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Local daemon status returned by [`IpcRequest::Status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub device_id: DeviceId,
    pub device_name: String,
    pub device_type: DeviceType,
    pub fingerprint: CertFingerprint,
    pub tcp_addr: SocketAddr,
    pub discovery_port: Option<u16>,
    pub protocol_version: u16,
    pub features: Vec<FeatureMetadata>,
    pub connected_peers: usize,
    pub trusted_peers: usize,
    pub bluetooth_available: bool,
    pub bluetooth_rfcomm_registered: bool,
    pub linked_phone: Option<BtAddress>,
}

/// Persisted phone selection combined with live BlueZ telemetry when available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedPhoneInfo {
    pub address: BtAddress,
    pub name: String,
    pub linked_at_secs: u64,
    pub live: Option<BtDeviceInfo>,
}

/// Exact telemetry received from a connected RustLink companion peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerTelemetryInfo {
    pub device_id: DeviceId,
    pub telemetry: DeviceTelemetry,
}

/// Live Bluetooth controller and RustLink RFCOMM service status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtStatusInfo {
    pub adapter: BtAdapterInfo,
    pub rfcomm_registered: bool,
    pub service_uuid: String,
}

/// Control request sent from a local client (CLI or GUI) to `rustlinkd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    ListDevices,
    Connect {
        address: SocketAddr,
    },
    Pair {
        device_id: DeviceId,
    },
    AcceptPair {
        device_id: DeviceId,
    },
    RejectPair {
        device_id: DeviceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Unpair {
        device_id: DeviceId,
    },
    Ping {
        device_id: DeviceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    FeatureAction {
        device_id: DeviceId,
        capability: Capability,
        action: String,
        body: Value,
    },
    /// Switches the IPC connection into a push stream of [`IpcResponse::Event`] frames.
    SubscribeEvents,
    BtStatus,
    BtScan {
        enabled: bool,
    },
    BtDevices,
    BtInspect {
        address: BtAddress,
    },
    BtPair {
        address: BtAddress,
    },
    BtConnect {
        address: BtAddress,
    },
    BtDisconnect {
        address: BtAddress,
    },
    BtConnectRustLink {
        address: BtAddress,
    },
    BtMedia {
        address: BtAddress,
        command: BtMediaCommand,
    },
    BtGetLinkedPhone,
    BtLinkPhone {
        address: BtAddress,
    },
    BtUnlinkPhone,
    /// Returns live Linux host telemetry (battery, charging, OS, model, RAM).
    GetHostTelemetry,
    /// Returns the latest exact telemetry received from a connected companion peer.
    GetPeerTelemetry,
    /// Lists active mirrored phone notifications.
    ListNotifications,
    /// Dismisses a single phone notification locally and on the originating phone.
    DismissNotification {
        id: String,
    },
    /// Sends a direct reply to an Android notification that supports `RemoteInput`
    /// (e.g. `WhatsApp`, Messenger, Discord, Viber, Google Messages RCS).
    ReplyNotification {
        id: String,
        text: String,
    },
    /// Triggers a notification's built-in "Mark as read" action on Android when supported.
    MarkNotificationRead {
        id: String,
    },
    /// Clears all active notifications locally and requests clear on connected peers.
    ClearNotifications,
    /// Lists recent call log entries synced from connected companion phones.
    ListCalls,
    /// Lists recent SMS conversation threads synced from connected companion phones.
    ListMessages,
    /// Returns cached messages for one SMS/MMS thread, optionally requesting a fresh sync from the phone.
    GetSmsThread {
        thread_id: String,
        #[serde(default)]
        fetch_from_phone: bool,
    },
    /// Sends an SMS reply or new SMS message through the connected companion phone.
    SendSms {
        request: SmsSendRequest,
    },
    /// Marks an SMS thread read locally and triggers any matching phone notification read action.
    MarkSmsThreadRead {
        thread_id: String,
    },
    /// Returns synced phone contacts and SIM card slots for composing SMS.
    GetSmsMeta,
    /// Returns the latest system-wide media playback state reported by a companion phone.
    GetPeerMedia,
    /// Sends a playback command (play/pause/next/previous) to the active companion phone
    /// with automatic fallback to BlueZ AVRCP.
    MediaCommand {
        command: BtMediaCommand,
    },
    /// Sends any rich media control action (seek, volume, mute, speed, session switch,
    /// custom action, queue jump) to the connected companion phone.
    MediaControl {
        action: MediaControlAction,
    },
}

/// Reply or pushed event sent from `rustlinkd` over the IPC socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum IpcResponse {
    Status(DaemonStatus),
    Devices(Vec<DeviceRecord>),
    Connected {
        device_id: DeviceId,
        name: String,
        trusted: bool,
    },
    PairingStarted {
        device_id: DeviceId,
        pairing_code: String,
    },
    Pong {
        device_id: DeviceId,
        rtt_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Ok {
        message: String,
    },
    Subscribed,
    Event(LinkEvent),
    BtStatus(BtStatusInfo),
    BtDevices(Vec<BtDeviceInfo>),
    BtDevice(BtDeviceInfo),
    BtLinkedPhone(Option<LinkedPhoneInfo>),
    HostTelemetry(DeviceTelemetry),
    PeerTelemetry(Option<PeerTelemetryInfo>),
    Notifications(Vec<PeerNotification>),
    Calls(Vec<CallLogEntry>),
    Messages(Vec<SmsThread>),
    SmsMessages {
        thread_id: String,
        messages: Vec<SmsMessage>,
    },
    SmsMeta {
        contacts: Vec<SmsContact>,
        sims: Vec<SimCardInfo>,
    },
    PeerMedia(Option<MediaState>),
    Error {
        code: String,
        message: String,
    },
}
