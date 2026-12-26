use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rustlink_crypto::{CertFingerprint, TrustedPeer};
use rustlink_protocol::{Capability, DeviceId, DeviceInfo, DeviceType};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceStatus {
    Discovered,
    Connected,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PairingState {
    Unpaired,
    PendingOutgoing { pairing_code: String },
    PendingIncoming { pairing_code: String },
    Paired,
}

/// Snapshot of a peer's discovery, session, and pairing state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: DeviceId,
    pub name: String,
    pub device_type: DeviceType,
    pub address: Option<SocketAddr>,
    pub fingerprint: Option<CertFingerprint>,
    pub capabilities: BTreeSet<Capability>,
    pub status: DeviceStatus,
    pub pairing: PairingState,
    pub last_seen_ms: u64,
    pub last_rtt_ms: Option<u64>,
}

/// Thread-safe registry of discovered, connected, and paired peers.
#[derive(Debug, Clone, Default)]
pub struct DeviceRegistry {
    devices: Arc<RwLock<HashMap<DeviceId, DeviceRecord>>>,
}

impl DeviceRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds the registry with previously paired peers from the trust store.
    pub fn seed_trusted(&self, peers: impl IntoIterator<Item = TrustedPeer>) {
        if let Ok(mut guard) = self.devices.write() {
            for peer in peers {
                guard.entry(peer.device_id).or_insert_with(|| DeviceRecord {
                    device_id: peer.device_id,
                    name: peer.name,
                    device_type: DeviceType::Unknown,
                    address: None,
                    fingerprint: Some(peer.fingerprint),
                    capabilities: BTreeSet::new(),
                    status: DeviceStatus::Offline,
                    pairing: PairingState::Paired,
                    last_seen_ms: peer.paired_at_secs.saturating_mul(1000),
                    last_rtt_ms: None,
                });
            }
        }
    }

    /// Records or refreshes a LAN-discovered peer.
    pub fn record_discovery(
        &self,
        info: &DeviceInfo,
        address: SocketAddr,
        fingerprint: Option<CertFingerprint>,
    ) -> DeviceRecord {
        let now = now_ms();
        let mut guard = match self.devices.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        let entry = guard.entry(info.id).or_insert_with(|| DeviceRecord {
            device_id: info.id,
            name: info.name.clone(),
            device_type: info.device_type,
            address: Some(address),
            fingerprint,
            capabilities: info.capabilities.clone(),
            status: DeviceStatus::Discovered,
            pairing: PairingState::Unpaired,
            last_seen_ms: now,
            last_rtt_ms: None,
        });

        entry.name.clone_from(&info.name);
        entry.device_type = info.device_type;
        entry.address = Some(address);
        if fingerprint.is_some() {
            entry.fingerprint = fingerprint;
        }
        entry.capabilities.clone_from(&info.capabilities);
        if entry.status == DeviceStatus::Offline {
            entry.status = DeviceStatus::Discovered;
        }
        entry.last_seen_ms = now;

        entry.clone()
    }

    /// Marks a peer as actively connected over TLS 1.3 (TCP or Bluetooth RFCOMM).
    pub fn mark_connected(
        &self,
        info: &DeviceInfo,
        address: Option<SocketAddr>,
        fingerprint: CertFingerprint,
        trusted: bool,
    ) -> DeviceRecord {
        let now = now_ms();
        let mut guard = match self.devices.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        let entry = guard.entry(info.id).or_insert_with(|| DeviceRecord {
            device_id: info.id,
            name: info.name.clone(),
            device_type: info.device_type,
            address,
            fingerprint: Some(fingerprint),
            capabilities: info.capabilities.clone(),
            status: DeviceStatus::Connected,
            pairing: if trusted {
                PairingState::Paired
            } else {
                PairingState::Unpaired
            },
            last_seen_ms: now,
            last_rtt_ms: None,
        });

        entry.name.clone_from(&info.name);
        entry.device_type = info.device_type;
        if address.is_some() {
            entry.address = address;
        }
        entry.fingerprint = Some(fingerprint);
        entry.capabilities.clone_from(&info.capabilities);
        entry.status = DeviceStatus::Connected;
        if trusted {
            entry.pairing = PairingState::Paired;
        }
        entry.last_seen_ms = now;

        entry.clone()
    }

    /// Marks a peer as disconnected/offline.
    pub fn mark_disconnected(&self, device_id: &DeviceId) {
        if let Ok(mut guard) = self.devices.write()
            && let Some(record) = guard.get_mut(device_id)
        {
            record.status = DeviceStatus::Offline;
            record.last_seen_ms = now_ms();
        }
    }

    /// Updates a peer's pairing state.
    pub fn set_pairing_state(&self, device_id: &DeviceId, state: PairingState) {
        if let Ok(mut guard) = self.devices.write()
            && let Some(record) = guard.get_mut(device_id)
        {
            record.pairing = state;
            record.last_seen_ms = now_ms();
        }
    }

    /// Updates the last measured ping RTT for a peer.
    pub fn record_rtt(&self, device_id: &DeviceId, rtt_ms: u64) {
        if let Ok(mut guard) = self.devices.write()
            && let Some(record) = guard.get_mut(device_id)
        {
            record.last_rtt_ms = Some(rtt_ms);
            record.last_seen_ms = now_ms();
        }
    }

    /// Looks up a single device record.
    pub fn get(&self, device_id: &DeviceId) -> Option<DeviceRecord> {
        let guard = self.devices.read().ok()?;
        guard.get(device_id).cloned()
    }

    /// Returns a deterministic snapshot of all tracked devices.
    pub fn list(&self) -> Vec<DeviceRecord> {
        let Ok(guard) = self.devices.read() else {
            return Vec::new();
        };
        let mut items: Vec<DeviceRecord> = guard.values().cloned().collect();
        items.sort_by(|a, b| a.name.cmp(&b.name).then(a.device_id.cmp(&b.device_id)));
        items
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
