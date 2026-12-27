use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use rustlink_protocol::{
    CallLogEntry, Capability, DeviceId, DeviceTelemetry, MAX_ACTIVE_NOTIFICATIONS,
    MAX_CALL_LOG_ENTRIES, MAX_SMS_THREADS, MediaPlaybackState, MediaState, PacketPayload,
    PhoneNotification, SmsThread,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::feature::{Feature, FeatureContext, FeatureError, FeatureFuture, FeatureOutcome};
use crate::host_telemetry::collect_host_telemetry;

/// Deserializes a feature packet body directly without cloning the JSON `Value`.
fn decode_body<T: DeserializeOwned>(cap: &Capability, body: &Value) -> Result<T, FeatureError> {
    T::deserialize(body).map_err(|err| FeatureError::InvalidPayload {
        capability: cap.to_string(),
        reason: err.to_string(),
    })
}

/// Trait implemented by timestamped peer records stored in [`PeerListStore`].
pub trait TimestampedRecord {
    fn timestamp_ms(&self) -> u64;
}

impl TimestampedRecord for CallLogEntry {
    fn timestamp_ms(&self) -> u64 {
        self.timestamp_ms
    }
}

impl TimestampedRecord for SmsThread {
    fn timestamp_ms(&self) -> u64 {
        self.timestamp_ms
    }
}

/// Generic thread-safe, newest-first bounded per-peer list store.
#[derive(Debug, Clone)]
pub struct PeerListStore<T, const MAX_ITEMS: usize> {
    inner: Arc<RwLock<HashMap<DeviceId, Vec<T>>>>,
}

impl<T, const MAX_ITEMS: usize> Default for PeerListStore<T, MAX_ITEMS> {
    fn default() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

impl<T: Clone + TimestampedRecord, const MAX_ITEMS: usize> PeerListStore<T, MAX_ITEMS> {
    pub fn replace_for_peer(&self, peer: DeviceId, mut entries: Vec<T>) {
        entries.sort_by_key(|a| std::cmp::Reverse(a.timestamp_ms()));
        entries.truncate(MAX_ITEMS);
        if let Ok(mut guard) = self.inner.write() {
            guard.insert(peer, entries);
        }
    }

    pub fn clear_for_peer(&self, peer: &DeviceId) {
        if let Ok(mut guard) = self.inner.write() {
            guard.remove(peer);
        }
    }

    pub fn list(&self) -> Vec<T> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut all: Vec<T> = guard.values().flatten().cloned().collect();
        all.sort_by_key(|a| std::cmp::Reverse(a.timestamp_ms()));
        all.truncate(MAX_ITEMS);
        all
    }
}

/// Thread-safe bounded store of recent call log entries synced from companion phones.
pub type CallLogStore = PeerListStore<CallLogEntry, MAX_CALL_LOG_ENTRIES>;

/// Thread-safe bounded store of SMS conversation threads synced from companion phones.
pub type SmsStore = PeerListStore<SmsThread, MAX_SMS_THREADS>;

/// Live notification record tagged with the peer device that originated it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerNotification {
    pub device_id: DeviceId,
    #[serde(flatten)]
    pub notification: PhoneNotification,
}

/// Thread-safe store of the latest exact telemetry received from each peer.
#[derive(Debug, Default, Clone)]
pub struct TelemetryStore {
    inner: Arc<RwLock<HashMap<DeviceId, DeviceTelemetry>>>,
}

impl TelemetryStore {
    pub fn update(&self, peer: DeviceId, telemetry: DeviceTelemetry) {
        if let Ok(mut guard) = self.inner.write() {
            guard.insert(peer, telemetry);
        }
    }

    pub fn get(&self, peer: &DeviceId) -> Option<DeviceTelemetry> {
        self.inner.read().ok().and_then(|g| g.get(peer).cloned())
    }

    /// Returns the most recently reported peer telemetry across connected peers.
    pub fn latest(&self) -> Option<(DeviceId, DeviceTelemetry)> {
        self.inner.read().ok().and_then(|g| {
            g.iter()
                .max_by_key(|(_, t)| t.timestamp_ms)
                .map(|(id, t)| (*id, t.clone()))
        })
    }

    pub fn remove(&self, peer: &DeviceId) {
        if let Ok(mut guard) = self.inner.write() {
            guard.remove(peer);
        }
    }
}

/// Thread-safe bounded store of active phone notifications mirrored from peers.
#[derive(Debug, Default, Clone)]
pub struct NotificationStore {
    inner: Arc<RwLock<Vec<PeerNotification>>>,
}

impl NotificationStore {
    /// Inserts or updates a notification, keeping the feed newest-first and bounded.
    pub fn upsert(&self, peer: DeviceId, notification: PhoneNotification) {
        if let Ok(mut guard) = self.inner.write() {
            guard.retain(|n| !(n.device_id == peer && n.notification.id == notification.id));
            guard.insert(
                0,
                PeerNotification {
                    device_id: peer,
                    notification,
                },
            );
            guard.truncate(MAX_ACTIVE_NOTIFICATIONS);
        }
    }

    /// Replaces all active notifications belonging to `peer` with a fresh sync list.
    pub fn replace_for_peer(&self, peer: DeviceId, items: Vec<PhoneNotification>) {
        if let Ok(mut guard) = self.inner.write() {
            guard.retain(|n| n.device_id != peer);
            for notification in items.into_iter().take(MAX_ACTIVE_NOTIFICATIONS) {
                guard.push(PeerNotification {
                    device_id: peer,
                    notification,
                });
            }
            guard.sort_by(|a, b| {
                b.notification
                    .timestamp_ms
                    .cmp(&a.notification.timestamp_ms)
            });
            guard.truncate(MAX_ACTIVE_NOTIFICATIONS);
        }
    }

    /// Removes a notification by ID, returning the originating peer if found.
    pub fn remove_by_id(&self, id: &str) -> Option<DeviceId> {
        let mut guard = self.inner.write().ok()?;
        let pos = guard.iter().position(|n| n.notification.id == id)?;
        let removed = guard.remove(pos);
        Some(removed.device_id)
    }

    pub fn remove_for_peer(&self, peer: &DeviceId, id: &str) -> bool {
        self.inner.write().is_ok_and(|mut guard| {
            let before = guard.len();
            guard.retain(|n| !(n.device_id == *peer && n.notification.id == id));
            guard.len() != before
        })
    }

    pub fn clear_for_peer(&self, peer: &DeviceId) {
        if let Ok(mut guard) = self.inner.write() {
            guard.retain(|n| n.device_id != *peer);
        }
    }

    pub fn clear_all(&self) -> Vec<DeviceId> {
        let Ok(mut guard) = self.inner.write() else {
            return Vec::new();
        };
        let mut peers: Vec<DeviceId> = guard.iter().map(|n| n.device_id).collect();
        peers.sort_by_key(DeviceId::to_string);
        peers.dedup();
        guard.clear();
        peers
    }

    pub fn list(&self) -> Vec<PeerNotification> {
        self.inner.read().map_or_else(|_| Vec::new(), |g| g.clone())
    }
}

/// Built-in `rustlink.telemetry` plugin exchanging exact battery, charging, OS,
/// and memory stats bidirectionally between Linux and mobile companions.
#[derive(Debug, Clone)]
pub struct TelemetryFeature {
    store: TelemetryStore,
}

impl TelemetryFeature {
    pub const fn new(store: TelemetryStore) -> Self {
        Self { store }
    }
}

impl Feature for TelemetryFeature {
    fn capability(&self) -> Capability {
        Capability::telemetry()
    }

    fn name(&self) -> &'static str {
        "Telemetry"
    }

    fn description(&self) -> &'static str {
        "Bidirectional exact battery, charging, OS, and memory telemetry"
    }

    fn handle_packet<'a>(
        &'a self,
        ctx: &'a FeatureContext,
        peer: DeviceId,
        action: &'a str,
        body: &'a Value,
    ) -> FeatureFuture<'a> {
        Box::pin(async move {
            match action {
                "report" => {
                    let parsed: DeviceTelemetry = decode_body(&self.capability(), body)?;
                    let clean = parsed.sanitized();
                    self.store.update(peer, clean.clone());
                    let event_body = serde_json::to_value(&clean).unwrap_or_else(|_| json!({}));
                    ctx.emit_feature_event(peer, self.capability(), "report", event_body);
                    Ok(FeatureOutcome::Handled)
                }
                "request" => {
                    let host = collect_host_telemetry();
                    let reply_body = serde_json::to_value(&host).map_err(|err| {
                        FeatureError::Internal(format!("telemetry serialization failed: {err}"))
                    })?;
                    Ok(FeatureOutcome::Reply(PacketPayload::Feature {
                        capability: self.capability(),
                        action: "report".to_owned(),
                        body: reply_body,
                    }))
                }
                other => Err(FeatureError::UnsupportedAction {
                    capability: self.capability().to_string(),
                    action: other.to_owned(),
                }),
            }
        })
    }
}

/// Built-in `rustlink.notifications` plugin receiving live notifications from
/// connected companion phones and forwarding dismissals back to the phone.
#[derive(Debug, Clone)]
pub struct NotificationsFeature {
    store: NotificationStore,
}

impl NotificationsFeature {
    pub const fn new(store: NotificationStore) -> Self {
        Self { store }
    }
}

#[derive(Debug, Deserialize)]
struct SyncPayload {
    notifications: Vec<PhoneNotification>,
}

#[derive(Debug, Deserialize)]
struct IdPayload {
    id: String,
}

impl Feature for NotificationsFeature {
    fn capability(&self) -> Capability {
        Capability::notifications()
    }

    fn name(&self) -> &'static str {
        "Notifications"
    }

    fn description(&self) -> &'static str {
        "Real-time phone notification mirroring and remote dismiss"
    }

    fn handle_packet<'a>(
        &'a self,
        ctx: &'a FeatureContext,
        peer: DeviceId,
        action: &'a str,
        body: &'a Value,
    ) -> FeatureFuture<'a> {
        Box::pin(async move {
            match action {
                "posted" => {
                    let raw: PhoneNotification = decode_body(&self.capability(), body)?;
                    let clean = raw
                        .sanitized()
                        .ok_or_else(|| FeatureError::InvalidPayload {
                            capability: self.capability().to_string(),
                            reason: "notification id cannot be empty".to_owned(),
                        })?;
                    self.store.upsert(peer, clean.clone());
                    let ev = serde_json::to_value(&clean).unwrap_or_else(|_| json!({}));
                    ctx.emit_feature_event(peer, self.capability(), "posted", ev);
                    Ok(FeatureOutcome::Handled)
                }
                "sync" => {
                    let payload: SyncPayload = decode_body(&self.capability(), body)?;
                    let cleaned: Vec<PhoneNotification> = payload
                        .notifications
                        .into_iter()
                        .filter_map(PhoneNotification::sanitized)
                        .collect();
                    let count = cleaned.len();
                    self.store.replace_for_peer(peer, cleaned);
                    ctx.emit_feature_event(
                        peer,
                        self.capability(),
                        "sync",
                        json!({ "count": count }),
                    );
                    Ok(FeatureOutcome::Handled)
                }
                "removed" => {
                    let payload: IdPayload = decode_body(&self.capability(), body)?;
                    self.store.remove_for_peer(&peer, payload.id.trim());
                    ctx.emit_feature_event(
                        peer,
                        self.capability(),
                        "removed",
                        json!({ "id": payload.id.trim() }),
                    );
                    Ok(FeatureOutcome::Handled)
                }
                other => Err(FeatureError::UnsupportedAction {
                    capability: self.capability().to_string(),
                    action: other.to_owned(),
                }),
            }
        })
    }
}

#[derive(Debug, Deserialize)]
struct CallsSyncPayload {
    calls: Vec<CallLogEntry>,
}

/// Built-in `rustlink.calls` plugin receiving recent call log entries from phones.
#[derive(Debug, Clone)]
pub struct CallsFeature {
    store: CallLogStore,
}

impl CallsFeature {
    pub const fn new(store: CallLogStore) -> Self {
        Self { store }
    }
}

impl Feature for CallsFeature {
    fn capability(&self) -> Capability {
        Capability::calls()
    }

    fn name(&self) -> &'static str {
        "Calls"
    }

    fn description(&self) -> &'static str {
        "Recent incoming, outgoing, and missed call history sync"
    }

    fn handle_packet<'a>(
        &'a self,
        ctx: &'a FeatureContext,
        peer: DeviceId,
        action: &'a str,
        body: &'a Value,
    ) -> FeatureFuture<'a> {
        Box::pin(async move {
            match action {
                "sync" => {
                    let payload: CallsSyncPayload = decode_body(&self.capability(), body)?;
                    let cleaned: Vec<CallLogEntry> = payload
                        .calls
                        .into_iter()
                        .filter_map(CallLogEntry::sanitized)
                        .collect();
                    let count = cleaned.len();
                    self.store.replace_for_peer(peer, cleaned);
                    ctx.emit_feature_event(
                        peer,
                        self.capability(),
                        "sync",
                        json!({ "count": count }),
                    );
                    Ok(FeatureOutcome::Handled)
                }
                other => Err(FeatureError::UnsupportedAction {
                    capability: self.capability().to_string(),
                    action: other.to_owned(),
                }),
            }
        })
    }
}

#[derive(Debug, Deserialize)]
struct SmsSyncPayload {
    threads: Vec<SmsThread>,
}

/// Built-in `rustlink.sms` plugin receiving SMS conversations from phones.
#[derive(Debug, Clone)]
pub struct MessagesFeature {
    store: SmsStore,
}

impl MessagesFeature {
    pub const fn new(store: SmsStore) -> Self {
        Self { store }
    }
}

impl Feature for MessagesFeature {
    fn capability(&self) -> Capability {
        Capability::sms()
    }

    fn name(&self) -> &'static str {
        "SMS Messages"
    }

    fn description(&self) -> &'static str {
        "Real-time SMS inbox thread synchronization"
    }

    fn handle_packet<'a>(
        &'a self,
        ctx: &'a FeatureContext,
        peer: DeviceId,
        action: &'a str,
        body: &'a Value,
    ) -> FeatureFuture<'a> {
        Box::pin(async move {
            match action {
                "sync" => {
                    let payload: SmsSyncPayload = decode_body(&self.capability(), body)?;
                    let cleaned: Vec<SmsThread> = payload
                        .threads
                        .into_iter()
                        .filter_map(SmsThread::sanitized)
                        .collect();
                    let count = cleaned.len();
                    self.store.replace_for_peer(peer, cleaned);
                    ctx.emit_feature_event(
                        peer,
                        self.capability(),
                        "sync",
                        json!({ "count": count }),
                    );
                    Ok(FeatureOutcome::Handled)
                }
                other => Err(FeatureError::UnsupportedAction {
                    capability: self.capability().to_string(),
                    action: other.to_owned(),
                }),
            }
        })
    }
}

#[derive(Debug, Clone)]
struct StoredMediaState {
    state: MediaState,
    received_at: Instant,
}

/// Thread-safe store of the latest system-wide media playback state reported by peers.
#[derive(Debug, Default, Clone)]
pub struct MediaStore {
    inner: Arc<RwLock<HashMap<DeviceId, StoredMediaState>>>,
}

impl MediaStore {
    pub fn update(&self, peer: DeviceId, mut state: MediaState) {
        if let Ok(mut guard) = self.inner.write() {
            // Preserve the cached track artwork when the phone sends a lightweight
            // delta update (play/pause/seek/volume) for the same track without
            // re-transmitting the cover over Bluetooth RFCOMM.
            if state.artwork_png.is_none()
                && state.is_active()
                && let Some(prev) = guard.get(&peer)
                && prev.state.session_id == state.session_id
                && prev.state.title == state.title
                && prev.state.artist == state.artist
                && prev.state.album == state.album
                && prev.state.artwork_png.is_some()
            {
                state.artwork_png.clone_from(&prev.state.artwork_png);
            }
            guard.insert(
                peer,
                StoredMediaState {
                    state,
                    received_at: Instant::now(),
                },
            );
        }
    }

    pub fn remove(&self, peer: &DeviceId) {
        if let Ok(mut guard) = self.inner.write() {
            guard.remove(peer);
        }
    }

    /// Returns the most recent peer media state with `position_ms` advanced
    /// using Linux's monotonic clock whenever playback is active, so snapshot
    /// fetches never snap progress or synced lyrics back to an old timestamp.
    pub fn latest(&self) -> Option<MediaState> {
        let stored = self
            .inner
            .read()
            .ok()
            .and_then(|g| g.values().max_by_key(|m| m.received_at).cloned())?;
        let mut out = stored.state;
        if out.status == MediaPlaybackState::Playing {
            let elapsed_ms = u64::try_from(stored.received_at.elapsed().as_millis()).unwrap_or(0);
            let speed_x100 = out.playback_speed_x100.clamp(25, 400);
            let scaled = elapsed_ms.saturating_mul(u64::from(speed_x100)) / 100;
            let advanced = out.position_ms.saturating_add(scaled);
            out.position_ms = if out.duration_ms > 0 {
                advanced.min(out.duration_ms)
            } else {
                advanced
            };
        }
        Some(out)
    }
}

/// Built-in `rustlink.media` plugin receiving live system-wide media state from
/// companion phones (phone speaker, headphones, or Bluetooth playback).
#[derive(Debug, Clone)]
pub struct MediaFeature {
    store: MediaStore,
}

impl MediaFeature {
    pub const fn new(store: MediaStore) -> Self {
        Self { store }
    }
}

impl Feature for MediaFeature {
    fn capability(&self) -> Capability {
        Capability::media()
    }

    fn name(&self) -> &'static str {
        "Media"
    }

    fn description(&self) -> &'static str {
        "System-wide phone media playback metadata and transport controls"
    }

    fn handle_packet<'a>(
        &'a self,
        ctx: &'a FeatureContext,
        peer: DeviceId,
        action: &'a str,
        body: &'a Value,
    ) -> FeatureFuture<'a> {
        Box::pin(async move {
            match action {
                "report" => {
                    let parsed: MediaState = decode_body(&self.capability(), body)?;
                    let clean = parsed.sanitized();
                    // Emit the incoming delta payload (without re-serializing cached
                    // artwork on every play/pause/seek tick) while MediaStore retains
                    // the full artwork for initial snapshots and CLI queries.
                    let ev = serde_json::to_value(&clean).unwrap_or_else(|_| json!({}));
                    self.store.update(peer, clean);
                    ctx.emit_feature_event(peer, self.capability(), "report", ev);
                    Ok(FeatureOutcome::Handled)
                }
                other => Err(FeatureError::UnsupportedAction {
                    capability: self.capability().to_string(),
                    action: other.to_owned(),
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use rustlink_protocol::PowerSource;

    use super::*;
    use crate::EventBus;

    #[tokio::test]
    async fn telemetry_feature_stores_reports_and_replies_with_host_info() {
        let store = TelemetryStore::default();
        let feat = TelemetryFeature::new(store.clone());
        let bus = EventBus::default();
        let ctx = FeatureContext::new(DeviceId::generate(), bus);
        let peer = DeviceId::generate();

        let incoming = json!({
            "battery_percent": 53,
            "charging": true,
            "power_source": "usb",
            "os_name": "Android 14",
            "device_model": "Redmi Note 12",
            "timestamp_ms": 1_700_000_001_000u64
        });
        let res = feat.handle_packet(&ctx, peer, "report", &incoming).await;
        assert!(matches!(res, Ok(FeatureOutcome::Handled)));

        let saved = store.get(&peer);
        assert!(saved.is_some());
        if let Some(t) = saved {
            assert_eq!(t.battery_percent, Some(53));
            assert_eq!(t.charging, Some(true));
            assert_eq!(t.power_source, Some(PowerSource::Usb));
        }

        let req_res = feat.handle_packet(&ctx, peer, "request", &json!({})).await;
        assert!(matches!(
            req_res,
            Ok(FeatureOutcome::Reply(PacketPayload::Feature { ref action, .. })) if action == "report"
        ));
    }

    #[tokio::test]
    async fn notifications_feature_posts_syncs_and_removes() {
        let store = NotificationStore::default();
        let feat = NotificationsFeature::new(store.clone());
        let bus = EventBus::default();
        let ctx = FeatureContext::new(DeviceId::generate(), bus);
        let peer = DeviceId::generate();

        let posted = json!({
            "id": "n-1",
            "package_name": "com.whatsapp",
            "app_name": "WhatsApp",
            "title": "Maria",
            "body": "Are you free?",
            "timestamp_ms": 100
        });
        assert!(matches!(
            feat.handle_packet(&ctx, peer, "posted", &posted).await,
            Ok(FeatureOutcome::Handled)
        ));
        assert_eq!(store.list().len(), 1);

        let removed = json!({ "id": "n-1" });
        assert!(matches!(
            feat.handle_packet(&ctx, peer, "removed", &removed).await,
            Ok(FeatureOutcome::Handled)
        ));
        assert_eq!(store.list().len(), 0);
    }
}
