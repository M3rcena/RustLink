use serde::{Deserialize, Serialize};

use crate::sanitize::{clean_text, default_true, sanitize_base64};

/// Maximum number of SMS conversation threads retained per peer.
pub const MAX_SMS_THREADS: usize = 50;
/// Maximum number of messages cached per open SMS/MMS conversation thread.
pub const MAX_SMS_THREAD_MESSAGES: usize = 80;
/// Maximum number of contacts synced for composing new SMS conversations.
pub const MAX_SMS_CONTACTS: usize = 200;
/// Maximum number of SIM card subscriptions reported per phone.
pub const MAX_SMS_SIMS: usize = 4;
/// Maximum base64 byte length accepted for a compact contact avatar (~18 KiB decoded).
pub const MAX_SMS_AVATAR_B64_LEN: usize = 24_576;
/// Maximum base64 byte length accepted for an inline MMS image attachment (~165 KiB decoded).
pub const MAX_SMS_ATTACHMENT_B64_LEN: usize = 220_000;
/// Maximum UTF-8 byte length of an outgoing SMS message body.
pub const MAX_SMS_OUTGOING_BODY_LEN: usize = 2048;

/// Latest SMS/MMS conversation summary synced from Android's SMS store over `rustlink.sms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmsThread {
    pub thread_id: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub contact_name: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub timestamp_ms: u64,
    #[serde(default)]
    pub unread: bool,
    #[serde(default)]
    pub unread_count: u16,
    #[serde(default = "default_true")]
    pub incoming: bool,
    /// Optional base64-encoded contact thumbnail (PNG/JPEG).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_png: Option<String>,
}

impl SmsThread {
    /// Returns a sanitized copy with control characters stripped and lengths bounded.
    pub fn sanitized(mut self) -> Option<Self> {
        self.thread_id = clean_text(&self.thread_id, 64, false);
        self.address = clean_text(&self.address, 64, false);
        self.contact_name = clean_text(&self.contact_name, 96, false);
        self.snippet = clean_text(&self.snippet, 512, true);
        if self.thread_id.is_empty() && self.address.is_empty() {
            return None;
        }
        if self.thread_id.is_empty() {
            self.thread_id.clone_from(&self.address);
        }
        if self.contact_name.is_empty() {
            self.contact_name = if self.address.is_empty() {
                "Unknown".to_owned()
            } else {
                self.address.clone()
            };
        }
        if self.unread && self.unread_count == 0 {
            self.unread_count = 1;
        }
        self.avatar_png = self
            .avatar_png
            .as_deref()
            .and_then(|s| sanitize_base64(s, MAX_SMS_AVATAR_B64_LEN));
        Some(self)
    }
}

/// Individual SMS or MMS message inside a conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmsMessage {
    pub id: String,
    pub thread_id: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub timestamp_ms: u64,
    #[serde(default = "default_true")]
    pub incoming: bool,
    #[serde(default)]
    pub is_mms: bool,
    #[serde(default)]
    pub status: String,
    /// Optional base64-encoded JPEG/PNG image attachment for MMS messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_b64: Option<String>,
}

impl SmsMessage {
    pub fn sanitized(mut self) -> Option<Self> {
        self.id = clean_text(&self.id, 64, false);
        self.thread_id = clean_text(&self.thread_id, 64, false);
        self.address = clean_text(&self.address, 64, false);
        self.body = clean_text(&self.body, MAX_SMS_OUTGOING_BODY_LEN, true);
        self.status = clean_text(&self.status, 32, false);
        self.image_b64 = self
            .image_b64
            .as_deref()
            .and_then(|s| sanitize_base64(s, MAX_SMS_ATTACHMENT_B64_LEN));
        if self.id.is_empty() || (self.body.is_empty() && self.image_b64.is_none()) {
            return None;
        }
        if self.status.is_empty() {
            self.status = if self.incoming {
                "received".to_owned()
            } else {
                "sent".to_owned()
            };
        }
        Some(self)
    }

    /// Extracts an OTP / 2FA verification code if this incoming message carries one.
    pub fn otp_code(&self) -> Option<String> {
        if !self.incoming {
            return None;
        }
        extract_otp_code(&self.body)
    }
}

/// Active SIM card slot reported by Android `SubscriptionManager` for dual-SIM sending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimCardInfo {
    pub subscription_id: i32,
    #[serde(default)]
    pub slot_index: u8,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub carrier_name: String,
    #[serde(default)]
    pub number: String,
}

impl SimCardInfo {
    pub fn sanitized(mut self) -> Option<Self> {
        if self.subscription_id < 0 {
            return None;
        }
        self.display_name = clean_text(&self.display_name, 64, false);
        self.carrier_name = clean_text(&self.carrier_name, 64, false);
        self.number = clean_text(&self.number, 32, false);
        if self.display_name.is_empty() {
            self.display_name = if self.carrier_name.is_empty() {
                format!("SIM {}", self.slot_index.saturating_add(1))
            } else {
                self.carrier_name.clone()
            };
        }
        Some(self)
    }
}

/// Lightweight contact entry synced for composing new SMS conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmsContact {
    pub name: String,
    pub number: String,
}

impl SmsContact {
    pub fn sanitized(mut self) -> Option<Self> {
        self.name = clean_text(&self.name, 96, false);
        self.number = clean_text(&self.number, 48, false);
        if self.number.is_empty() {
            return None;
        }
        if self.name.is_empty() {
            self.name.clone_from(&self.number);
        }
        Some(self)
    }
}

/// Outgoing SMS payload sent from Linux to Android over `rustlink.sms:send`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmsSendRequest {
    pub address: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_id: Option<i32>,
}

impl SmsSendRequest {
    pub fn sanitized(mut self) -> Option<Self> {
        self.address = clean_text(&self.address, 64, false);
        self.body = clean_text(&self.body, MAX_SMS_OUTGOING_BODY_LEN, true);
        self.thread_id = self
            .thread_id
            .map(|t| clean_text(&t, 64, false))
            .filter(|t| !t.is_empty());
        if self.address.is_empty() || self.body.is_empty() {
            return None;
        }
        Some(self)
    }
}

const OTP_KEYWORDS: &[&str] = &[
    "code",
    "otp",
    "verify",
    "verification",
    "passcode",
    "pin",
    "security",
    "2fa",
    "auth",
    "one-time",
    "onetime",
    "login",
    "log in",
    "sign in",
    "confirm",
    "κωδικός",
    "κωδικος",
    "κωδικό",
    "κωδικο",
    "επιβεβαίωση",
    "επιβεβαιωση",
    "ταυτοποίηση",
];

/// Extracts a 4–8 digit verification / OTP code from an SMS body when the text
/// contains standard authentication keywords (English or Greek).
pub fn extract_otp_code(body: &str) -> Option<String> {
    let lower = body.to_lowercase();
    if !OTP_KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return None;
    }

    for raw_token in body.split_whitespace() {
        let trimmed = raw_token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        if trimmed.is_empty() {
            continue;
        }
        // Support both `123456` and `123-456` style OTPs.
        let compact: String = trimmed.chars().filter(|&c| c != '-').collect();
        let len = compact.len();
        if (4..=8).contains(&len) && compact.bytes().all(|b| b.is_ascii_digit()) {
            // Skip plain calendar years like 2024..=2035 when length is 4.
            if len == 4
                && let Ok(yr) = compact.parse::<u16>()
                && (2000..=2099).contains(&yr)
            {
                continue;
            }
            return Some(compact);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sms_thread_sanitizes_fields() {
        let raw = SmsThread {
            thread_id: "7".to_owned(),
            address: "+306900000000".to_owned(),
            contact_name: "Mom\0".to_owned(),
            snippet: "See you at 8!\nBring bread".to_owned(),
            timestamp_ms: 1_700_000_000_000,
            unread: true,
            unread_count: 0,
            incoming: true,
            avatar_png: None,
        };
        let clean = raw.sanitized();
        assert!(clean.is_some());
        if let Some(t) = clean {
            assert_eq!(t.contact_name, "Mom");
            assert_eq!(t.snippet, "See you at 8!\nBring bread");
            assert!(t.unread);
            assert_eq!(t.unread_count, 1);
        }
    }

    #[test]
    fn extracts_english_and_greek_otp_codes_safely() {
        assert_eq!(
            extract_otp_code("Your Google verification code is 482-910. Valid for 10 min."),
            Some("482910".to_owned())
        );
        assert_eq!(
            extract_otp_code("Ο κωδικός επιβεβαίωσης σας είναι 739104."),
            Some("739104".to_owned())
        );
        assert_eq!(extract_otp_code("Meet me at 2026 main street"), None);
    }
}
