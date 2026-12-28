use serde::{Deserialize, Serialize};

use crate::device::sanitize_device_name;
use crate::sanitize::{clean_text, sanitize_base64};

/// Maximum base64 byte length accepted for crisp 192x192 track album artwork PNG (~165 KiB decoded).
pub const MAX_MEDIA_ARTWORK_B64_LEN: usize = 220_000;
/// Maximum base64 byte length accepted for a small custom-action icon PNG (~12 KiB decoded).
pub const MAX_MEDIA_ACTION_ICON_B64_LEN: usize = 16_384;
/// Maximum active media player sessions reported simultaneously.
pub const MAX_MEDIA_SESSIONS: usize = 10;
/// Maximum custom playback actions (e.g. Like, Shuffle, Repeat) reported per session.
pub const MAX_MEDIA_CUSTOM_ACTIONS: usize = 8;
/// Maximum upcoming queue items synced from the active media session.
pub const MAX_MEDIA_QUEUE_ITEMS: usize = 25;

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

/// Phone media audio stream (`STREAM_MUSIC`) volume state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MediaVolumeState {
    #[serde(default)]
    pub level: u16,
    #[serde(default)]
    pub max: u16,
    #[serde(default)]
    pub muted: bool,
}

impl MediaVolumeState {
    #[must_use]
    pub const fn sanitized(mut self) -> Self {
        if self.max > 0 && self.level > self.max {
            self.level = self.max;
        }
        self
    }

    /// Returns volume percentage (`0..=100`).
    pub fn percent(self) -> u8 {
        if self.max == 0 || self.muted {
            return 0;
        }
        let pct = (u32::from(self.level) * 100) / u32::from(self.max);
        u8::try_from(pct.min(100)).unwrap_or(100)
    }
}

/// Summary of one active Android `MediaSession` so the desktop UI can switch
/// between multiple open media apps (e.g. Spotify, `YouTube`, Chrome).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MediaSessionSummary {
    pub session_id: String,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub status: MediaPlaybackState,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub active: bool,
}

impl MediaSessionSummary {
    pub fn sanitized(mut self) -> Option<Self> {
        self.session_id = clean_text(&self.session_id, 128, false);
        if self.session_id.is_empty() {
            return None;
        }
        self.app_name = if self.app_name.trim().is_empty() {
            String::new()
        } else {
            sanitize_device_name(&self.app_name)
        };
        self.title = clean_text(&self.title, 160, false);
        self.artist = clean_text(&self.artist, 128, false);
        Some(self)
    }
}

/// App-defined extra playback button exposed by `PlaybackState.customActions`
/// (e.g. Spotify Like/Shuffle/Repeat, podcast -15s/+30s).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MediaCustomAction {
    pub action_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png: Option<String>,
}

impl MediaCustomAction {
    pub fn sanitized(mut self) -> Option<Self> {
        self.action_id = clean_text(&self.action_id, 128, false);
        if self.action_id.is_empty() {
            return None;
        }
        self.label = clean_text(&self.label, 64, false);
        if self.label.is_empty() {
            self.label.clone_from(&self.action_id);
        }
        self.icon_png = self
            .icon_png
            .as_deref()
            .and_then(|s| sanitize_base64(s, MAX_MEDIA_ACTION_ICON_B64_LEN));
        Some(self)
    }
}

/// Upcoming track item exposed by `MediaController.queue`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MediaQueueItem {
    pub queue_id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
}

impl MediaQueueItem {
    pub fn sanitized(mut self) -> Option<Self> {
        self.title = clean_text(&self.title, 160, false);
        self.artist = clean_text(&self.artist, 128, false);
        if self.title.is_empty() && self.artist.is_empty() {
            return None;
        }
        Some(self)
    }
}

/// Strongly-typed media control command sent from Linux to Android over `rustlink.media:control`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum MediaControlAction {
    Play,
    Pause,
    Next,
    Previous,
    SeekTo { position_ms: u64 },
    SeekBy { delta_ms: i64 },
    SetVolume { level: u16 },
    ToggleMute,
    SetSpeed { speed_x100: u16 },
    SelectSession { session_id: String },
    CustomAction { action_id: String },
    SkipToQueueItem { queue_id: i64 },
}

const fn default_speed_x100() -> u16 {
    100
}

/// System-wide media playback state reported by the companion phone over `rustlink.media`
/// (covers phone speaker, wired/Bluetooth headphones, and laptop Bluetooth playback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaState {
    #[serde(default)]
    pub session_id: String,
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
    /// Optional platform track identifier (e.g. 22-char Spotify track ID for Canvas).
    #[serde(default)]
    pub track_id: String,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    /// Playback rate scaled by 100 (`100` = `1.00x`, `150` = `1.50x`).
    #[serde(default = "default_speed_x100")]
    pub playback_speed_x100: u16,
    #[serde(default)]
    pub can_seek: bool,
    #[serde(default)]
    pub can_skip_next: bool,
    #[serde(default)]
    pub can_skip_prev: bool,
    /// Active audio output route (e.g. `"Phone Speaker"`, `"Bluetooth · Buds"`).
    #[serde(default)]
    pub output_device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<MediaVolumeState>,
    #[serde(default)]
    pub sessions: Vec<MediaSessionSummary>,
    #[serde(default)]
    pub custom_actions: Vec<MediaCustomAction>,
    #[serde(default)]
    pub queue: Vec<MediaQueueItem>,
    #[serde(default)]
    pub timestamp_ms: u64,
    /// Optional base64-encoded PNG of the track's album art (or player app icon fallback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork_png: Option<String>,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            status: MediaPlaybackState::Idle,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            app_name: String::new(),
            track_id: String::new(),
            position_ms: 0,
            duration_ms: 0,
            playback_speed_x100: default_speed_x100(),
            can_seek: false,
            can_skip_next: false,
            can_skip_prev: false,
            output_device: String::new(),
            volume: None,
            sessions: Vec::new(),
            custom_actions: Vec::new(),
            queue: Vec::new(),
            timestamp_ms: 0,
            artwork_png: None,
        }
    }
}

impl MediaState {
    /// Strips control characters and bounds field lengths for untrusted wire payloads.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.session_id = clean_text(&self.session_id, 128, false);
        self.title = clean_text(&self.title, 160, false);
        self.artist = clean_text(&self.artist, 128, false);
        self.album = clean_text(&self.album, 128, false);
        self.app_name = if self.app_name.trim().is_empty() {
            String::new()
        } else {
            sanitize_device_name(&self.app_name)
        };
        self.track_id = clean_text(&self.track_id, 64, false);
        self.output_device = clean_text(&self.output_device, 96, false);
        if self.duration_ms > 0 && self.position_ms > self.duration_ms {
            self.position_ms = self.duration_ms;
        }
        self.playback_speed_x100 = if self.playback_speed_x100 == 0 {
            100
        } else {
            self.playback_speed_x100.clamp(25, 400)
        };
        self.volume = self.volume.map(MediaVolumeState::sanitized);
        self.sessions = self
            .sessions
            .into_iter()
            .filter_map(MediaSessionSummary::sanitized)
            .take(MAX_MEDIA_SESSIONS)
            .collect();
        self.custom_actions = self
            .custom_actions
            .into_iter()
            .filter_map(MediaCustomAction::sanitized)
            .take(MAX_MEDIA_CUSTOM_ACTIONS)
            .collect();
        self.queue = self
            .queue
            .into_iter()
            .filter_map(MediaQueueItem::sanitized)
            .take(MAX_MEDIA_QUEUE_ITEMS)
            .collect();
        self.artwork_png = self
            .artwork_png
            .as_deref()
            .and_then(|s| sanitize_base64(s, MAX_MEDIA_ARTWORK_B64_LEN));
        self
    }

    pub const fn is_active(&self) -> bool {
        matches!(
            self.status,
            MediaPlaybackState::Playing | MediaPlaybackState::Paused
        ) || !self.title.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_state_sanitizes_and_clamps_fields() {
        let raw = MediaState {
            session_id: "com.spotify.music\0".to_owned(),
            status: MediaPlaybackState::Playing,
            title: "Bohemian Rhapsody\n".to_owned(),
            artist: "Queen\0".to_owned(),
            album: "A Night at the Opera".to_owned(),
            app_name: "Spotify".to_owned(),
            track_id: "78XfOXpUShe7mFwhjBEd94".to_owned(),
            position_ms: 400_000,
            duration_ms: 354_000,
            playback_speed_x100: 150,
            can_seek: true,
            can_skip_next: true,
            can_skip_prev: true,
            output_device: "Bluetooth · Buds\r".to_owned(),
            volume: Some(MediaVolumeState {
                level: 20,
                max: 15,
                muted: false,
            }),
            sessions: vec![MediaSessionSummary {
                session_id: "com.spotify.music".to_owned(),
                app_name: "Spotify".to_owned(),
                status: MediaPlaybackState::Playing,
                title: "Bohemian Rhapsody".to_owned(),
                artist: "Queen".to_owned(),
                active: true,
            }],
            custom_actions: vec![MediaCustomAction {
                action_id: "com.spotify.like".to_owned(),
                label: "Like".to_owned(),
                icon_png: Some("iVBORw0KGgo=".to_owned()),
            }],
            queue: vec![MediaQueueItem {
                queue_id: 7,
                title: "Don't Stop Me Now".to_owned(),
                artist: "Queen".to_owned(),
            }],
            timestamp_ms: 1_700_000_000_000,
            artwork_png: Some("iVBORw0KGgo=".to_owned()),
        };
        let clean = raw.sanitized();
        assert_eq!(clean.session_id, "com.spotify.music");
        assert_eq!(clean.title, "Bohemian Rhapsody");
        assert_eq!(clean.artist, "Queen");
        assert_eq!(clean.position_ms, 354_000);
        assert_eq!(clean.playback_speed_x100, 150);
        assert_eq!(clean.output_device, "Bluetooth · Buds");
        assert_eq!(clean.volume.map(|v| v.level), Some(15));
        assert_eq!(clean.volume.map(MediaVolumeState::percent), Some(100));
        assert_eq!(clean.sessions.len(), 1);
        assert_eq!(clean.custom_actions.len(), 1);
        assert_eq!(clean.queue.len(), 1);
        assert_eq!(clean.artwork_png.as_deref(), Some("iVBORw0KGgo="));
        assert!(clean.is_active());
    }

    #[test]
    fn media_control_action_roundtrips_json() {
        let action = MediaControlAction::SeekTo {
            position_ms: 92_500,
        };
        let val = serde_json::to_value(&action);
        assert!(val.is_ok());
        if let Ok(json) = val {
            assert_eq!(json["command"], "seek_to");
            assert_eq!(json["position_ms"], 92_500);
            let parsed: Result<MediaControlAction, _> = serde_json::from_value(json);
            assert_eq!(parsed.ok(), Some(action));
        }
    }
}
