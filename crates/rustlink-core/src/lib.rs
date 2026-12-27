//! Core runtime primitives for RustLink: configuration, XDG directory layout,
//! live event bus, peer state registry, and the extensible feature plugin trait.

pub mod config;
pub mod device_state;
pub mod events;
pub mod feature;
pub mod host_telemetry;
pub mod live_state;
pub mod paths;

pub use config::{ConfigError, DaemonConfig};
pub use device_state::{DeviceRecord, DeviceRegistry, DeviceStatus, PairingState};
pub use events::{EventBus, LinkEvent};
pub use feature::{
    Feature, FeatureContext, FeatureError, FeatureFuture, FeatureMetadata, FeatureOutcome,
    FeatureRegistry, PingFeature,
};
pub use host_telemetry::collect_host_telemetry;
pub use live_state::{
    CallLogStore, CallsFeature, MediaFeature, MediaStore, MessagesFeature, NotificationStore,
    NotificationsFeature, PeerNotification, SmsStore, TelemetryFeature, TelemetryStore,
};
pub use paths::{AppPaths, PathsError};
