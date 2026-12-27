use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Upper bound on capability identifier length in bytes.
pub const MAX_CAPABILITY_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CapabilityError {
    #[error("capability identifier must not be empty")]
    Empty,
    #[error("capability identifier exceeds maximum length of {MAX_CAPABILITY_LEN} bytes")]
    TooLong,
    #[error("capability identifier contains invalid character '{0}'")]
    InvalidChar(char),
}

/// Validated capability name negotiated during `Hello` (e.g. `rustlink.ping`).
///
/// Restricted to lowercase ASCII alphanumerics plus `.`, `-`, and `_` so
/// capabilities remain safe to log, serialize, and use as dispatch keys.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Capability(String);

impl Capability {
    pub const PING: &'static str = "rustlink.ping";
    pub const TELEMETRY: &'static str = "rustlink.telemetry";
    pub const BATTERY: &'static str = "rustlink.battery";
    pub const CLIPBOARD: &'static str = "rustlink.clipboard";
    pub const NOTIFICATIONS: &'static str = "rustlink.notifications";
    pub const MEDIA: &'static str = "rustlink.media";
    pub const FILES: &'static str = "rustlink.files";
    pub const CALLS: &'static str = "rustlink.calls";
    pub const SMS: &'static str = "rustlink.sms";
    pub const FIND_DEVICE: &'static str = "rustlink.find_device";

    pub fn new(value: impl Into<String>) -> Result<Self, CapabilityError> {
        let value = value.into();
        if value.is_empty() {
            return Err(CapabilityError::Empty);
        }
        if value.len() > MAX_CAPABILITY_LEN {
            return Err(CapabilityError::TooLong);
        }
        for ch in value.chars() {
            let valid =
                ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '-' | '_');
            if !valid {
                return Err(CapabilityError::InvalidChar(ch));
            }
        }
        Ok(Self(value))
    }

    pub fn ping() -> Self {
        Self(Self::PING.to_owned())
    }

    pub fn telemetry() -> Self {
        Self(Self::TELEMETRY.to_owned())
    }

    pub fn notifications() -> Self {
        Self(Self::NOTIFICATIONS.to_owned())
    }

    pub fn calls() -> Self {
        Self(Self::CALLS.to_owned())
    }

    pub fn sms() -> Self {
        Self(Self::SMS.to_owned())
    }

    pub fn media() -> Self {
        Self(Self::MEDIA.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for Capability {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Capability {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_capabilities_pass() {
        let cap = Capability::new("rustlink.ping");
        assert!(cap.is_ok());
        assert_eq!(cap.as_ref().map(Capability::as_str), Ok("rustlink.ping"));

        assert!(Capability::new("rustlink.find_device-v2").is_ok());
    }

    #[test]
    fn invalid_capabilities_fail() {
        assert_eq!(Capability::new(""), Err(CapabilityError::Empty));
        assert_eq!(
            Capability::new("a".repeat(MAX_CAPABILITY_LEN + 1)),
            Err(CapabilityError::TooLong)
        );
        assert_eq!(
            Capability::new("RustLink.Ping"),
            Err(CapabilityError::InvalidChar('R'))
        );
        assert_eq!(
            Capability::new("rustlink ping"),
            Err(CapabilityError::InvalidChar(' '))
        );
    }
}
