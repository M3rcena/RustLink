use serde::{Deserialize, Serialize};

/// Maximum number of recent call log entries retained per peer.
pub const MAX_CALL_LOG_ENTRIES: usize = 50;

/// Direction/outcome of a phone call log entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallDirection {
    Incoming,
    Outgoing,
    Missed,
    Rejected,
    Voicemail,
    #[default]
    Unknown,
}

impl CallDirection {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Incoming => "Incoming",
            Self::Outgoing => "Outgoing",
            Self::Missed => "Missed",
            Self::Rejected => "Rejected",
            Self::Voicemail => "Voicemail",
            Self::Unknown => "Call",
        }
    }
}

/// Recent phone call record synced from the companion device over `rustlink.calls`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLogEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub number: String,
    #[serde(default)]
    pub direction: CallDirection,
    #[serde(default)]
    pub duration_secs: u64,
    #[serde(default)]
    pub timestamp_ms: u64,
}

impl CallLogEntry {
    /// Returns a sanitized copy with control characters stripped and lengths bounded.
    pub fn sanitized(mut self) -> Option<Self> {
        self.id = clean_field(&self.id, 96);
        self.name = clean_field(&self.name, 96);
        self.number = clean_field(&self.number, 48);
        if self.id.is_empty() && self.number.is_empty() && self.name.is_empty() {
            return None;
        }
        if self.id.is_empty() {
            self.id = format!("{}-{}", self.number, self.timestamp_ms);
        }
        if self.name.is_empty() {
            self.name = if self.number.is_empty() {
                "Unknown".to_owned()
            } else {
                self.number.clone()
            };
        }
        Some(self)
    }
}

fn clean_field(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.trim().chars() {
        if ch.is_control() {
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
    fn call_entry_sanitizes_and_falls_back_to_number() {
        let entry = CallLogEntry {
            id: "42".to_owned(),
            name: String::new(),
            number: "+30 691 234 5678\r".to_owned(),
            direction: CallDirection::Missed,
            duration_secs: 0,
            timestamp_ms: 1_700_000_000_000,
        };
        let clean = entry.sanitized();
        assert!(clean.is_some());
        if let Some(c) = clean {
            assert_eq!(c.name, "+30 691 234 5678");
            assert_eq!(c.direction, CallDirection::Missed);
        }
    }
}
