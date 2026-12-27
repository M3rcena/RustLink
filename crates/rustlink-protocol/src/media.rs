use serde::{Deserialize, Serialize};

use crate::device::sanitize_device_name;

/// Maximum base64 byte length accepted for track album artwork PNG (~72 KiB decoded).
pub const MAX_MEDIA_ARTWORK_B64_LEN: usize = 98_304;

/// Playback status reported by the phone's active Android `MediaSession`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaPlaybackState {
    Playing,
    Paused,
    Stopped,
    #[default]
    Idle,
}

impl MediaPlaybackState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Idle => "idle",
        }
    }
}

/// System-wide media playback state reported by the companion phone over `rustlink.media`
/// (covers phone speaker, wired/Bluetooth headphones, and laptop Bluetooth playback).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MediaState {
    #[serde(default)]
    pub status: MediaPlaybackState,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub timestamp_ms: u64,
    /// Optional base64-encoded PNG of the track's album art (or player app icon fallback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork_png: Option<String>,
}

impl MediaState {
    /// Strips control characters and bounds field lengths for untrusted wire payloads.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.title = clean_optional(&self.title, 160);
        self.artist = clean_optional(&self.artist, 128);
        self.album = clean_optional(&self.album, 128);
        self.app_name = if self.app_name.trim().is_empty() {
            String::new()
        } else {
            sanitize_device_name(&self.app_name)
        };
        if self.duration_ms > 0 && self.position_ms > self.duration_ms {
            self.position_ms = self.duration_ms;
        }
        self.artwork_png = self.artwork_png.as_deref().and_then(sanitize_artwork_b64);
        self
    }

    pub const fn is_active(&self) -> bool {
        matches!(
            self.status,
            MediaPlaybackState::Playing | MediaPlaybackState::Paused
        ) || !self.title.is_empty()
    }
}

fn sanitize_artwork_b64(raw: &str) -> Option<String> {
    let compact: String = raw.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
    if compact.is_empty() || compact.len() > MAX_MEDIA_ARTWORK_B64_LEN {
        return None;
    }
    let valid = compact
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'));
    valid.then_some(compact)
}

fn clean_optional(raw: &str, max_bytes: usize) -> String {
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
    fn media_state_sanitizes_and_clamps_position() {
        let raw = MediaState {
            status: MediaPlaybackState::Playing,
            title: "Bohemian Rhapsody\n".to_owned(),
            artist: "Queen\0".to_owned(),
            album: "A Night at the Opera".to_owned(),
            app_name: "Spotify".to_owned(),
            position_ms: 400_000,
            duration_ms: 354_000,
            timestamp_ms: 1_700_000_000_000,
            artwork_png: Some("iVBORw0KGgo=".to_owned()),
        };
        let clean = raw.sanitized();
        assert_eq!(clean.title, "Bohemian Rhapsody");
        assert_eq!(clean.artist, "Queen");
        assert_eq!(clean.position_ms, 354_000);
        assert_eq!(clean.artwork_png.as_deref(), Some("iVBORw0KGgo="));
        assert!(clean.is_active());
    }
}
