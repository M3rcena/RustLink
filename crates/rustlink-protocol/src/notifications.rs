use serde::{Deserialize, Serialize};

/// Maximum UTF-8 byte length for a notification identifier.
pub const MAX_NOTIFICATION_ID_LEN: usize = 128;
/// Maximum UTF-8 byte length for an app name or package identifier.
pub const MAX_NOTIFICATION_APP_LEN: usize = 96;
/// Maximum UTF-8 byte length for a notification title.
pub const MAX_NOTIFICATION_TITLE_LEN: usize = 200;
/// Maximum UTF-8 byte length for a notification body.
pub const MAX_NOTIFICATION_BODY_LEN: usize = 1024;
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
        Some(self)
    }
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
        };
        let clean = valid.sanitized();
        assert!(clean.is_some());
        if let Some(n) = clean {
            assert_eq!(n.id, "notif-1");
            assert_eq!(n.title, "Alex");
            assert_eq!(n.body, "Line 1\nLine 2");
        }
    }
}
