use serde::{Deserialize, Serialize};

/// Maximum UTF-8 byte length for a notification identifier (Android `sbn.key` values can exceed 128 bytes).
pub const MAX_NOTIFICATION_ID_LEN: usize = 512;
/// Maximum UTF-8 byte length for an app name or package identifier.
pub const MAX_NOTIFICATION_APP_LEN: usize = 96;
/// Maximum UTF-8 byte length for a notification title.
pub const MAX_NOTIFICATION_TITLE_LEN: usize = 200;
/// Maximum UTF-8 byte length for a notification body.
pub const MAX_NOTIFICATION_BODY_LEN: usize = 1024;
/// Maximum base64 byte length accepted for a compact app icon PNG (~24 KiB decoded).
pub const MAX_NOTIFICATION_ICON_B64_LEN: usize = 32_768;
/// Maximum number of active notifications retained per peer.
pub const MAX_ACTIVE_NOTIFICATIONS: usize = 100;

/// Phone notification mirrored over the `rustlink.notifications` capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneNotification {
    pub id: String,
    #[serde(default)]
    pub package_name: String,
    pub app_name: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub timestamp_ms: u64,
    #[serde(default = "default_true")]
    pub dismissable: bool,
    /// Optional base64-encoded PNG of the originating Android app icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_icon_png: Option<String>,
    /// True when the phone hid the notification contents (e.g. App Lock or private visibility).
    #[serde(default)]
    pub is_locked: bool,
}

const fn default_true() -> bool {
    true
}

impl PhoneNotification {
    /// Returns a sanitized copy with control characters removed and field sizes bounded.
    pub fn sanitized(mut self) -> Option<Self> {
        self.id = clean_bounded(&self.id, MAX_NOTIFICATION_ID_LEN, false);
        if self.id.is_empty() {
            return None;
        }
        self.package_name = clean_bounded(&self.package_name, MAX_NOTIFICATION_APP_LEN, false);
        self.app_name = clean_bounded(&self.app_name, MAX_NOTIFICATION_APP_LEN, false);
        if self.app_name.is_empty() {
            self.app_name = if self.package_name.is_empty() {
                "Phone".to_owned()
            } else {
                self.package_name.clone()
            };
        }
        self.title = clean_bounded(&self.title, MAX_NOTIFICATION_TITLE_LEN, false);
        self.body = clean_bounded(&self.body, MAX_NOTIFICATION_BODY_LEN, true);
        if self.is_locked {
            if self.title.is_empty() {
                self.title.clone_from(&self.app_name);
            }
            if self.body.is_empty() {
                "Content hidden".clone_into(&mut self.body);
            }
        }
        self.app_icon_png = self.app_icon_png.as_deref().and_then(sanitize_base64_icon);
        Some(self)
    }
}

fn sanitize_base64_icon(raw: &str) -> Option<String> {
    let compact: String = raw.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
    if compact.is_empty() || compact.len() > MAX_NOTIFICATION_ICON_B64_LEN {
        return None;
    }
    let valid_chars = compact
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'));
    valid_chars.then_some(compact)
}

fn clean_bounded(raw: &str, max_bytes: usize, allow_newlines: bool) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.trim().chars() {
        let allowed = !ch.is_control() || (allow_newlines && ch == '\n');
        if !allowed {
            continue;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_sanitizes_and_rejects_empty_id() {
        let empty = PhoneNotification {
            id: "   ".to_owned(),
            package_name: String::new(),
            app_name: "Messages".to_owned(),
            title: "Hi".to_owned(),
            body: String::new(),
            timestamp_ms: 0,
            dismissable: true,
            app_icon_png: None,
            is_locked: false,
        };
        assert!(empty.sanitized().is_none());

        let valid = PhoneNotification {
            id: "notif-1\0".to_owned(),
            package_name: "com.whatsapp".to_owned(),
            app_name: "WhatsApp".to_owned(),
            title: "Alex\r".to_owned(),
            body: "Line 1\nLine 2".to_owned(),
            timestamp_ms: 1234,
            dismissable: true,
            app_icon_png: Some("iVBORw0KGgo=\n".to_owned()),
            is_locked: false,
        };
        let clean = valid.sanitized();
        assert!(clean.is_some());
        if let Some(n) = clean {
            assert_eq!(n.id, "notif-1");
            assert_eq!(n.title, "Alex");
            assert_eq!(n.body, "Line 1\nLine 2");
            assert_eq!(n.app_icon_png.as_deref(), Some("iVBORw0KGgo="));
            assert!(!n.is_locked);
        }

        let locked = PhoneNotification {
            id: "notif-locked".to_owned(),
            package_name: "com.bank.app".to_owned(),
            app_name: "Bank App".to_owned(),
            title: String::new(),
            body: String::new(),
            timestamp_ms: 5678,
            dismissable: true,
            app_icon_png: Some("not valid $$$".to_owned()),
            is_locked: true,
        };
        let clean_locked = locked.sanitized();
        assert!(clean_locked.is_some());
        if let Some(n) = clean_locked {
            assert_eq!(n.title, "Bank App");
            assert_eq!(n.body, "Content hidden");
            assert!(n.is_locked);
            assert!(n.app_icon_png.is_none());
        }
    }
}
