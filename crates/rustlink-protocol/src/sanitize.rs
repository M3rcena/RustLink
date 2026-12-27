//! Shared sanitization and serde helpers for untrusted wire payloads.

/// Strips control characters, trims whitespace, and bounds UTF-8 byte length.
pub(crate) fn clean_text(raw: &str, max_bytes: usize, allow_newlines: bool) -> String {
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

/// Validates a base64 payload (stripping ASCII whitespace and enforcing max length).
pub(crate) fn sanitize_base64(raw: &str, max_len: usize) -> Option<String> {
    let compact: String = raw.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
    if compact.is_empty() || compact.len() > max_len {
        return None;
    }
    let valid = compact
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'));
    valid.then_some(compact)
}

pub(crate) const fn default_true() -> bool {
    true
}
