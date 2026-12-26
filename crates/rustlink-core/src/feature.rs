use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use rustlink_protocol::{Capability, DeviceId, PacketPayload};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::{EventBus, LinkEvent};

/// Boxed future returned by [`Feature::handle_packet`].
pub type FeatureFuture<'a> =
    Pin<Box<dyn Future<Output = Result<FeatureOutcome, FeatureError>> + Send + 'a>>;

#[derive(Debug, Error)]
pub enum FeatureError {
    #[error("unsupported action '{action}' for capability '{capability}'")]
    UnsupportedAction { capability: String, action: String },
    #[error("invalid payload for '{capability}': {reason}")]
    InvalidPayload { capability: String, reason: String },
    #[error("feature internal error: {0}")]
    Internal(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureOutcome {
    Handled,
    Reply(PacketPayload),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureMetadata {
    pub capability: Capability,
    pub name: String,
    pub description: String,
}

/// Context passed into feature handlers for emitting daemon events.
#[derive(Debug, Clone)]
pub struct FeatureContext {
    local_device_id: DeviceId,
    event_bus: EventBus,
}

impl FeatureContext {
    /// Constructs a new [`FeatureContext`].
    pub const fn new(local_device_id: DeviceId, event_bus: EventBus) -> Self {
        Self {
            local_device_id,
            event_bus,
        }
    }

    /// Returns the local daemon's [`DeviceId`].
    pub const fn local_device_id(&self) -> DeviceId {
        self.local_device_id
    }

    /// Publishes an event on the daemon-wide [`EventBus`].
    pub fn emit(&self, event: LinkEvent) {
        self.event_bus.publish(event);
    }

    /// Convenience helper for emitting a [`LinkEvent::FeatureEvent`].
    pub fn emit_feature_event(
        &self,
        device_id: DeviceId,
        capability: Capability,
        action: impl Into<String>,
        body: Value,
    ) {
        self.event_bus.publish(LinkEvent::FeatureEvent {
            device_id,
            capability,
            action: action.into(),
            body,
        });
    }
}

/// Extension point implemented by each RustLink feature module (ping, battery,
/// clipboard, notifications, file transfer, etc.).
pub trait Feature: Send + Sync + fmt::Debug {
    fn capability(&self) -> Capability;
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn handle_packet<'a>(
        &'a self,
        ctx: &'a FeatureContext,
        peer: DeviceId,
        action: &'a str,
        body: &'a Value,
    ) -> FeatureFuture<'a>;
}

/// Registry owning all enabled [`Feature`] plugins and dispatching incoming packets.
#[derive(Debug, Default, Clone)]
pub struct FeatureRegistry {
    features: BTreeMap<Capability, Arc<dyn Feature>>,
}

impl FeatureRegistry {
    /// Creates an empty feature registry.
    pub const fn new() -> Self {
        Self {
            features: BTreeMap::new(),
        }
    }

    /// Creates a registry populated with RustLink's built-in features (`ping`,
    /// `telemetry`, `notifications`) backed by fresh in-memory stores.
    pub fn with_defaults() -> Self {
        Self::with_stores(
            crate::live_state::TelemetryStore::default(),
            crate::live_state::NotificationStore::default(),
        )
    }

    /// Creates a registry with built-in features wired to caller-owned live stores.
    pub fn with_stores(
        telemetry: crate::live_state::TelemetryStore,
        notifications: crate::live_state::NotificationStore,
    ) -> Self {
        let mut registry = Self::new();
        registry.register(Arc::new(PingFeature));
        registry.register(Arc::new(crate::live_state::TelemetryFeature::new(
            telemetry,
        )));
        registry.register(Arc::new(crate::live_state::NotificationsFeature::new(
            notifications,
        )));
        registry
    }

    /// Registers a feature plugin, replacing any previous handler for its capability.
    pub fn register(&mut self, feature: Arc<dyn Feature>) {
        self.features.insert(feature.capability(), feature);
    }

    /// Returns the set of capabilities advertised to remote peers.
    pub fn advertised_capabilities(&self) -> BTreeSet<Capability> {
        self.features.keys().cloned().collect()
    }

    /// Lists metadata for all registered features.
    pub fn list_metadata(&self) -> Vec<FeatureMetadata> {
        self.features
            .values()
            .map(|f| FeatureMetadata {
                capability: f.capability(),
                name: f.name().to_owned(),
                description: f.description().to_owned(),
            })
            .collect()
    }

    /// Dispatches an incoming [`PacketPayload::Feature`] to the matching plugin.
    pub async fn dispatch(
        &self,
        ctx: &FeatureContext,
        peer: DeviceId,
        capability: &Capability,
        action: &str,
        body: &Value,
    ) -> Result<Option<FeatureOutcome>, FeatureError> {
        let Some(feature) = self.features.get(capability) else {
            return Ok(None);
        };
        feature
            .handle_packet(ctx, peer, action, body)
            .await
            .map(Some)
    }
}

/// Built-in reference feature (`rustlink.ping`) demonstrating the plugin contract.
///
/// While `PacketPayload::Ping`/`Pong` also exist as first-class core packets for
/// low-overhead RTT measurement, [`PingFeature`] advertises the `rustlink.ping`
/// capability and supports extensible feature-envelope echo tests.
#[derive(Debug, Default)]
pub struct PingFeature;

impl Feature for PingFeature {
    fn capability(&self) -> Capability {
        Capability::ping()
    }

    fn name(&self) -> &'static str {
        "Ping"
    }

    fn description(&self) -> &'static str {
        "Real-time connectivity check and round-trip latency verification"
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
                "echo" => {
                    ctx.emit_feature_event(peer, self.capability(), "echo_received", body.clone());
                    Ok(FeatureOutcome::Reply(PacketPayload::Feature {
                        capability: self.capability(),
                        action: "echo_reply".to_owned(),
                        body: body.clone(),
                    }))
                }
                "echo_reply" => {
                    ctx.emit_feature_event(peer, self.capability(), "echo_reply", body.clone());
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
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn registry_dispatches_ping_feature_echo() {
        let registry = FeatureRegistry::with_defaults();
        let bus = EventBus::default();
        let mut rx = bus.subscribe();
        let ctx = FeatureContext::new(DeviceId::generate(), bus);
        let peer = DeviceId::generate();

        let outcome = registry
            .dispatch(&ctx, peer, &Capability::ping(), "echo", &json!({"hi": 1}))
            .await;

        assert!(matches!(
            outcome,
            Ok(Some(FeatureOutcome::Reply(PacketPayload::Feature { ref action, .. })))
                if action == "echo_reply"
        ));

        let ev = rx.try_recv();
        assert!(matches!(
            ev,
            Ok(LinkEvent::FeatureEvent { ref action, .. }) if action == "echo_received"
        ));
    }
}
