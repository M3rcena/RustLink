use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Capability, DeviceInfo, PROTOCOL_VERSION};

/// Versioned wire envelope exchanged over an authenticated TLS 1.3 session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub version: u16,
    /// Monotonic per-session sequence number assigned by the sender.
    pub id: u64,
    /// Sender wall-clock timestamp in milliseconds since Unix epoch.
    pub timestamp_ms: u64,
    pub payload: PacketPayload,
}

impl Envelope {
    pub fn new(id: u64, payload: PacketPayload) -> Self {
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |dur| u64::try_from(dur.as_millis()).unwrap_or(u64::MAX));
        Self {
            version: PROTOCOL_VERSION,
            id,
            timestamp_ms,
            payload,
        }
    }
}

/// Typed wire messages carried inside [`Envelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum PacketPayload {
    /// Mandatory first message after TLS handshake; exchanges identity and capabilities.
    Hello {
        device: DeviceInfo,
    },
    PairRequest {
        device: DeviceInfo,
    },
    PairResponse {
        accepted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Unpair {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Connectivity and RTT probe. Only honored on paired sessions.
    Ping {
        nonce: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Pong {
        nonce: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Heartbeat {
        seq: u64,
    },
    /// Extension message routed by `capability` to a registered feature plugin.
    Feature {
        capability: Capability,
        action: String,
        body: Value,
    },
    Disconnect {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}
