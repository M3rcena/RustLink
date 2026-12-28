use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::Deserialize;
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};

use crate::lyrics::https_request;

const MAX_CANVAS_VIDEO_BYTES: usize = 8 * 1024 * 1024;
const MAX_NEG_CACHE_ENTRIES: usize = 128;
const POLL_DELAYS_MS: &[u64] = &[800, 1200, 1500, 2000, 2500, 3000];

pub(crate) const CANVAS_WIDTH: u32 = 360;
pub(crate) const CANVAS_HEIGHT: u32 = 640;
pub(crate) const CANVAS_FPS: u32 = 20;
const CANVAS_MAX_FRAMES: u32 = 180;

static NO_CANVAS_CACHE: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Deserialize)]
struct CanvasMetaResponse {
    #[serde(default)]
    status: String,
    #[serde(default)]
    video: String,
}

/// Pre-decoded looping Spotify Canvas video frames ready for zero-copy O(1)
/// frame swapping on the Slint UI thread.
#[derive(Clone)]
pub(crate) struct CanvasClip {
    frames: Vec<SharedPixelBuffer<Rgb8Pixel>>,
}

impl std::fmt::Debug for CanvasClip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanvasClip")
            .field("frame_count", &self.frames.len())
            .finish()
    }
}

impl CanvasClip {
    pub(crate) const fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub(crate) const fn len(&self) -> usize {
        self.frames.len()
    }

    pub(crate) fn frame_image(&self, index: usize) -> Option<Image> {
        let buf = self.frames.get(index % self.frames.len().max(1))?;
        Some(Image::from_rgb8(buf.clone()))
    }
}

/// Live Canvas playback state owned by `UiContext`.
#[derive(Debug)]
pub(crate) struct CanvasUiState {
    pub(crate) enabled: bool,
    pub(crate) api_host: String,
    pub(crate) api_key: String,
    pub(crate) track_id: String,
    pub(crate) clip: Option<CanvasClip>,
    pub(crate) frame_idx: usize,
}

impl CanvasUiState {
    pub(crate) const fn new(api_host: String, api_key: String) -> Self {
        Self {
            enabled: true,
            api_host,
            api_key,
            track_id: String::new(),
            clip: None,
            frame_idx: 0,
        }
    }

    pub(crate) const fn is_configured(&self) -> bool {
        !self.api_host.is_empty() && !self.api_key.is_empty()
    }

    pub(crate) fn has_clip(&self) -> bool {
        self.enabled && self.clip.as_ref().is_some_and(|c| !c.is_empty())
    }

    pub(crate) fn current_frame(&self) -> Option<Image> {
        if !self.enabled {
            return None;
        }
        self.clip.as_ref()?.frame_image(self.frame_idx)
    }

    pub(crate) fn advance_frame(&mut self) -> Option<Image> {
        if !self.enabled {
            return None;
        }
        let clip = self.clip.as_ref()?;
        if clip.is_empty() {
            return None;
        }
        self.frame_idx = (self.frame_idx + 1) % clip.len();
        clip.frame_image(self.frame_idx)
    }
}

/// Returns `true` when `id` is a valid 22-character base62 Spotify track ID.
pub(crate) fn is_valid_spotify_track_id(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Validates and extracts the HTTPS hostname from a user-supplied Canvas API
/// base URL (accepts `https://canvas.example.com` or bare `canvas.example.com`).
pub(crate) fn parse_canvas_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = if let Some(rest) = trimmed.strip_prefix("https://") {
        rest
    } else if trimmed.contains("://") {
        // Refuse non-HTTPS schemes so bearer keys are never sent in plaintext.
        return None;
    } else {
        trimmed
    };
    let host = without_scheme.trim_end_matches('/');
    if host.is_empty()
        || host.len() > 253
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

/// Clears the negative lookup cache (e.g. when the user updates Canvas settings).
pub(crate) fn clear_negative_cache() {
    if let Ok(mut guard) = NO_CANVAS_CACHE.lock() {
        guard.clear();
    }
}

/// Resolves the Canvas HTTPS host and Bearer key from `RUSTLINK_CANVAS_URL` /
/// `RUSTLINK_CANVAS_KEY` environment variables or the local config file.
pub(crate) fn resolve_api_config(config_url: &str, config_key: &str) -> (String, String) {
    let raw_url = std::env::var("RUSTLINK_CANVAS_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| config_url.to_owned());
    let host = parse_canvas_host(&raw_url).unwrap_or_default();

    let key = std::env::var("RUSTLINK_CANVAS_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| config_key.trim().to_owned());

    (host, key)
}

/// Fetches a Spotify Canvas MP4 loop from the user-configured Canvas API:
/// 1. Checks `GET /v1/canvas/{id}`.
/// 2. If `"missing"` (`404`), requests it on demand via `POST /v1/canvas/{id}`
///    and polls briefly while `"pending"` (aborting early if the user skips tracks).
/// 3. Streams `/v1/canvas/{id}/video` and decodes to 9:16 RGB24 frames via `ffmpeg`.
pub(crate) async fn fetch_canvas_clip(
    host: &str,
    track_id: &str,
    api_key: &str,
    canvas_state: &Arc<Mutex<CanvasUiState>>,
) -> Option<CanvasClip> {
    let clean_host = parse_canvas_host(host)?;
    let tid = track_id.trim();
    let key = api_key.trim();
    if !is_valid_spotify_track_id(tid) || key.is_empty() {
        return None;
    }

    if NO_CANVAS_CACHE.lock().is_ok_and(|set| set.contains(tid)) {
        return None;
    }

    let auth = format!("Bearer {key}");
    let headers = [("Authorization", auth.as_str())];
    let meta_path = format!("/v1/canvas/{tid}");

    let ready_meta =
        resolve_ready_canvas_meta(&clean_host, tid, &meta_path, &headers, canvas_state).await?;

    let video_path = if ready_meta.video.starts_with("/v1/canvas/") {
        ready_meta.video
    } else {
        format!("/v1/canvas/{tid}/video")
    };

    let (200, mp4_bytes) = https_request(
        "GET",
        &clean_host,
        &video_path,
        &headers,
        MAX_CANVAS_VIDEO_BYTES,
        15,
    )
    .await?
    else {
        return None;
    };

    if mp4_bytes.len() < 1024 {
        return None;
    }

    let tid_owned = tid.to_owned();
    tokio::task::spawn_blocking(move || decode_mp4_to_clip(&tid_owned, &mp4_bytes))
        .await
        .ok()
        .flatten()
}

async fn resolve_ready_canvas_meta(
    host: &str,
    tid: &str,
    meta_path: &str,
    headers: &[(&str, &str)],
    canvas_state: &Arc<Mutex<CanvasUiState>>,
) -> Option<CanvasMetaResponse> {
    let (status, bytes) = https_request("GET", host, meta_path, headers, 64 * 1024, 8).await?;
    let parsed = serde_json::from_slice::<CanvasMetaResponse>(&bytes).ok();

    if status == 200 && parsed.as_ref().is_some_and(|m| m.status == "ready") {
        return parsed;
    }

    let mut is_pending = matches!(
        parsed.as_ref().map(|m| m.status.as_str()),
        Some("pending" | "queued" | "processing" | "downloading")
    );

    if status == 404 || parsed.as_ref().is_some_and(|m| m.status == "missing") {
        let (post_status, post_bytes) =
            https_request("POST", host, meta_path, headers, 64 * 1024, 8).await?;
        let post_meta = serde_json::from_slice::<CanvasMetaResponse>(&post_bytes).ok();
        if post_status == 200 && post_meta.as_ref().is_some_and(|m| m.status == "ready") {
            return post_meta;
        }
        if post_status == 202
            || matches!(
                post_meta.as_ref().map(|m| m.status.as_str()),
                Some("pending" | "queued" | "processing" | "downloading")
            )
        {
            is_pending = true;
        } else {
            remember_no_canvas(tid);
            return None;
        }
    }

    if !is_pending {
        return None;
    }

    for &delay_ms in POLL_DELAYS_MS {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        // Abort immediately if the user already skipped to a different track.
        if !canvas_state.lock().is_ok_and(|st| st.track_id == tid) {
            return None;
        }
        let Some((poll_status, poll_bytes)) =
            https_request("GET", host, meta_path, headers, 64 * 1024, 8).await
        else {
            continue;
        };
        let poll_meta = serde_json::from_slice::<CanvasMetaResponse>(&poll_bytes).ok();
        if poll_status == 200 && poll_meta.as_ref().is_some_and(|m| m.status == "ready") {
            return poll_meta;
        }
        if matches!(
            poll_meta.as_ref().map(|m| m.status.as_str()),
            Some("not_found" | "unavailable" | "failed" | "none" | "no_canvas")
        ) {
            remember_no_canvas(tid);
            return None;
        }
    }

    None
}

fn remember_no_canvas(track_id: &str) {
    if let Ok(mut set) = NO_CANVAS_CACHE.lock() {
        if set.len() >= MAX_NEG_CACHE_ENTRIES {
            set.clear();
        }
        set.insert(track_id.to_owned());
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn decode_mp4_to_clip(track_id: &str, mp4_bytes: &[u8]) -> Option<CanvasClip> {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = std::env::temp_dir().join(format!(
        "rustlink-canvas-{}-{}-{seq}.mp4",
        std::process::id(),
        track_id
    ));
    fs::write(&tmp_path, mp4_bytes).ok()?;
    let _guard = TempFileGuard(tmp_path.clone());

    let filter = format!(
        "fps={CANVAS_FPS},scale={CANVAS_WIDTH}:{CANVAS_HEIGHT}:force_original_aspect_ratio=increase,crop={CANVAS_WIDTH}:{CANVAS_HEIGHT}"
    );
    let max_frames = CANVAS_MAX_FRAMES.to_string();

    let output = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            tmp_path.to_str()?,
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &filter,
            "-frames:v",
            &max_frames,
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }

    let frames = slice_rgb24_frames(&output.stdout, CANVAS_WIDTH, CANVAS_HEIGHT);
    if frames.is_empty() {
        None
    } else {
        Some(CanvasClip { frames })
    }
}

fn slice_rgb24_frames(raw: &[u8], width: u32, height: u32) -> Vec<SharedPixelBuffer<Rgb8Pixel>> {
    let frame_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(3);
    if frame_bytes == 0 || raw.len() < frame_bytes {
        return Vec::new();
    }
    raw.chunks_exact(frame_bytes)
        .map(|chunk| SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(chunk, width, height))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_spotify_base62_track_ids() {
        assert!(is_valid_spotify_track_id("78XfOXpUShe7mFwhjBEd94"));
        assert!(!is_valid_spotify_track_id("78XfOXpUShe7mFwhjBEd9"));
        assert!(!is_valid_spotify_track_id("../etc/passwd123456789"));
        assert!(!is_valid_spotify_track_id(""));
    }

    #[test]
    fn parses_https_canvas_hosts_safely() {
        assert_eq!(
            parse_canvas_host("https://canvas.example.com/"),
            Some("canvas.example.com".to_owned())
        );
        assert_eq!(
            parse_canvas_host("canvas.example.com"),
            Some("canvas.example.com".to_owned())
        );
        assert_eq!(parse_canvas_host("http://insecure.example.com"), None);
        assert_eq!(parse_canvas_host("https://evil.com/path"), None);
        assert_eq!(parse_canvas_host(""), None);
    }

    #[test]
    fn slices_rgb24_buffer_into_exact_frames() {
        let raw = vec![128_u8; 2 * 2 * 3 * 3 + 5];
        let frames = slice_rgb24_frames(&raw, 2, 2);
        assert_eq!(frames.len(), 3);
    }
}
