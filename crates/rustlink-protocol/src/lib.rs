//! I/O-free wire protocol definitions and bounded frame codec for RustLink.

pub mod calls;
pub mod capability;
pub mod device;
pub mod discovery;
pub mod frame;
pub mod media;
pub mod messages;
pub mod notifications;
pub mod packet;
pub(crate) mod sanitize;
pub mod telemetry;

pub use calls::{CallDirection, CallLogEntry, MAX_CALL_LOG_ENTRIES};
pub use capability::{Capability, CapabilityError};
pub use device::{DeviceId, DeviceIdError, DeviceInfo, DeviceType};
pub use discovery::{BEACON_MAGIC, DiscoveryBeacon, MAX_BEACON_SIZE};
pub use frame::{FRAME_HEADER_LEN, FrameError, MAX_FRAME_SIZE, decode_frame, encode_frame};
pub use media::{
    MAX_MEDIA_ACTION_ICON_B64_LEN, MAX_MEDIA_ARTWORK_B64_LEN, MAX_MEDIA_CUSTOM_ACTIONS,
    MAX_MEDIA_QUEUE_ITEMS, MAX_MEDIA_SESSIONS, MediaControlAction, MediaCustomAction,
    MediaPlaybackState, MediaQueueItem, MediaSessionSummary, MediaState, MediaVolumeState,
};
pub use messages::{
    MAX_SMS_ATTACHMENT_B64_LEN, MAX_SMS_AVATAR_B64_LEN, MAX_SMS_CONTACTS,
    MAX_SMS_OUTGOING_BODY_LEN, MAX_SMS_SIMS, MAX_SMS_THREAD_MESSAGES, MAX_SMS_THREADS, SimCardInfo,
    SmsContact, SmsMessage, SmsSendRequest, SmsThread, extract_otp_code,
};
pub use notifications::{MAX_ACTIVE_NOTIFICATIONS, PhoneNotification};
pub use packet::{Envelope, PacketPayload};
pub use telemetry::{DeviceTelemetry, PowerSource};

/// Current wire protocol revision. Incremented on breaking envelope changes.
pub const PROTOCOL_VERSION: u16 = 1;

/// Default TCP port for TLS 1.3 peer sessions.
pub const DEFAULT_TCP_PORT: u16 = 17160;

/// Default UDP port for LAN discovery beacons.
pub const DEFAULT_DISCOVERY_PORT: u16 = 17160;

/// Returns `true` if `remote_version` can interoperate with [`PROTOCOL_VERSION`].
pub const fn is_version_compatible(remote_version: u16) -> bool {
    remote_version == PROTOCOL_VERSION
}
