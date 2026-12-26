use serde::{Deserialize, Serialize};

/// Maximum number of SMS conversation threads retained per peer.
pub const MAX_SMS_THREADS: usize = 50;

/// Latest SMS conversation summary synced from Android's SMS store over `rustlink.sms`.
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
    #[serde(default = "default_true")]
    pub incoming: bool,
}

const fn default_true() -> bool {
    true
}

impl SmsThread {
    /// Returns a sanitized copy with control characters stripped and lengths bounded.
    pub fn sanitized(mut self) -> Option<Self> {
        self.thread_id = clean_field(&self.thread_id, 64, false);
        self.address = clean_field(&self.address, 64, false);
        self.contact_name = clean_field(&self.contact_name, 96, false);
        self.snippet = clean_field(&self.snippet, 512, true);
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
        Some(self)
    }
}

fn clean_field(raw: &str, max_bytes: usize, allow_newlines: bool) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.trim().chars() {
        if ch.is_control() && !(allow_newlines && ch == '\n') {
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
    fn sms_thread_sanitizes_fields() {
        let raw = SmsThread {
            thread_id: "7".to_owned(),
            address: "+306900000000".to_owned(),
            contact_name: "Mom\0".to_owned(),
            snippet: "See you at 8!\nBring bread".to_owned(),
            timestamp_ms: 1_700_000_000_000,
            unread: true,
            incoming: true,
        };
        let clean = raw.sanitized();
        assert!(clean.is_some());
        if let Some(t) = clean {
            assert_eq!(t.contact_name, "Mom");
            assert_eq!(t.snippet, "See you at 8!\nBring bread");
            assert!(t.unread);
        }
    }
}
