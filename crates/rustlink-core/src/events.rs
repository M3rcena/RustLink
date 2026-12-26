use std::net::SocketAddr;

use rustlink_protocol::{Capability, DeviceId, DeviceType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;

/// Default capacity for the daemon-wide broadcast event bus.
pub const DEFAULT_EVENT_BUS_CAPACITY: usize = 256;

/// Broadcast events consumed by IPC subscribers, frontends, and plugins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum LinkEvent {
    DeviceDiscovered {
        device_id: DeviceId,
        name: String,
        device_type: DeviceType,
        address: SocketAddr,
        fingerprint_short: String,
    },
    DeviceConnected {
        device_id: DeviceId,
        name: String,
        address: Option<SocketAddr>,
        transport: String,
        trusted: bool,
    },
    DeviceDisconnected {
        device_id: DeviceId,
        reason: Option<String>,
    },
    /// Emitted on both outgoing and incoming pair requests so UIs can show the
    /// 6-digit SAS code for out-of-band confirmation.
    PairingRequested {
        device_id: DeviceId,
        name: String,
        pairing_code: String,
        incoming: bool,
    },
    PairingCompleted {
        device_id: DeviceId,
        name: String,
        accepted: bool,
    },
    DeviceUnpaired {
        device_id: DeviceId,
    },
    PingReceived {
        device_id: DeviceId,
        nonce: u64,
        message: Option<String>,
    },
    PongReceived {
        device_id: DeviceId,
        nonce: u64,
        rtt_ms: Option<u64>,
        message: Option<String>,
    },
    FeatureEvent {
        device_id: DeviceId,
        capability: Capability,
        action: String,
        body: Value,
    },
    BluetoothDeviceUpdated {
        address: String,
        name: String,
        is_phone: bool,
        connected: bool,
        paired: bool,
        battery_percent: Option<u8>,
        rssi: Option<i16>,
        media_status: Option<String>,
        media_title: Option<String>,
    },
    BluetoothDeviceRemoved {
        address: String,
    },
}

/// Non-blocking pub/sub event bus backed by a bounded broadcast ring buffer.
#[derive(Debug, Clone)]
pub struct EventBus {
    sender: broadcast::Sender<LinkEvent>,
}

impl EventBus {
    /// Creates a new event bus with the given ring buffer capacity.
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(16));
        Self { sender }
    }

    /// Publishes an event to all active subscribers.
    ///
    /// Never blocks; if no subscribers are listening, the event is silently dropped.
    pub fn publish(&self, event: LinkEvent) {
        let _ = self.sender.send(event);
    }

    /// Creates a new receiver subscribed to future events.
    pub fn subscribe(&self) -> broadcast::Receiver<LinkEvent> {
        self.sender.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(DEFAULT_EVENT_BUS_CAPACITY)
    }
}
