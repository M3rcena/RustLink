use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

const LRCLIB_HOST: &str = "lrclib.net";
const ITUNES_HOST: &str = "itunes.apple.com";
const HTTPS_PORT: u16 = 443;
const MAX_RESPONSE_BYTES: usize = 768 * 1024;
const MAX_CACHE_ENTRIES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LyricLine {
    pub(crate) time_ms: Option<u64>,
    pub(crate) text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LyricsResult {
    Synced(Vec<LyricLine>),
    Plain(Vec<LyricLine>),
    NotFound,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcLibRecord {
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    synced_lyrics: Option<String>,
    #[serde(default)]
    plain_lyrics: Option<String>,
    #[serde(default)]
    instrumental: bool,
}

#[derive(Debug, Deserialize)]
struct ItunesSearchResponse {
    #[serde(default)]
    results: Vec<ItunesTrack>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItunesTrack {
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    artwork_url100: String,
}

static LYRICS_CACHE: LazyLock<Mutex<HashMap<String, LyricsResult>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static HD_ART_CACHE: LazyLock<Mutex<HashMap<String, Option<Vec<u8>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static TLS_CONNECTOR: LazyLock<Option<TlsConnector>> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .ok()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Some(TlsConnector::from(Arc::new(cfg)))
});

pub(crate) fn lyrics_cache_key(title: &str, artist: &str) -> String {
    format!(
        "{}|{}",
        title.trim().to_lowercase(),
        artist.trim().to_lowercase()
    )
}

pub(crate) fn cached_lyrics(title: &str, artist: &str) -> Option<LyricsResult> {
    let key = lyrics_cache_key(title, artist);
    LYRICS_CACHE.lock().ok()?.get(&key).cloned()
}

/// Fetches synced or plain lyrics for a track from the open-source LRCLIB API,
/// preferring exact duration matches so synced timestamps line up accurately.
pub(crate) async fn fetch_lyrics(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
) -> LyricsResult {
    let clean_title = title.trim();
    let clean_artist = artist.trim();
    if clean_title.is_empty() {
        return LyricsResult::NotFound;
    }

    let key = lyrics_cache_key(clean_title, clean_artist);
    if let Some(hit) = LYRICS_CACHE.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return hit;
    }

    let result = query_lrclib(clean_title, clean_artist, album.trim(), duration_ms).await;

    if let Ok(mut map) = LYRICS_CACHE.lock() {
        if map.len() >= MAX_CACHE_ENTRIES {
            map.clear();
        }
        map.insert(key, result.clone());
    }
    result
}

/// Fetches a crisp 600x600 JPEG album cover via iTunes Search when the phone's
/// `MediaMetadata` bitmap is low-resolution, returning `None` unless the track
/// title and primary artist match confidently.
pub(crate) async fn fetch_hd_artwork(title: &str, artist: &str) -> Option<Vec<u8>> {
    let clean_title = strip_title_suffixes(title);
    let primary_artist = primary_artist_name(artist);
    if clean_title.is_empty() || primary_artist.is_empty() {
        return None;
    }

    let key = lyrics_cache_key(title, artist);
    if let Some(hit) = HD_ART_CACHE.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return hit;
    }

    let fetched = query_itunes_hd_art(&clean_title, primary_artist).await;

    if let Ok(mut map) = HD_ART_CACHE.lock() {
        if map.len() >= MAX_CACHE_ENTRIES {
            map.clear();
        }
        map.insert(key, fetched.clone());
    }
    fetched
}

async fn query_itunes_hd_art(clean_title: &str, primary_artist: &str) -> Option<Vec<u8>> {
    let term = format!("{primary_artist} {clean_title}");
    let path = format!(
        "/search?term={}&entity=song&limit=5",
        url_encode(term.trim())
    );
    let (200, body) = https_get(ITUNES_HOST, &path).await? else {
        return None;
    };
    let parsed: ItunesSearchResponse = serde_json::from_slice(&body).ok()?;
    let norm_title = normalize_match_str(clean_title);
    let norm_artist = normalize_match_str(primary_artist);

    let matched = parsed.results.into_iter().find(|r| {
        let rt = normalize_match_str(&r.track_name);
        let ra = normalize_match_str(&r.artist_name);
        let title_ok = !norm_title.is_empty()
            && (rt == norm_title || rt.contains(&norm_title) || norm_title.contains(&rt));
        let artist_ok = !norm_artist.is_empty()
            && (ra == norm_artist || ra.contains(&norm_artist) || norm_artist.contains(&ra));
        title_ok && artist_ok && !r.artwork_url100.is_empty()
    })?;

    let hd_url = matched.artwork_url100.replace("100x100bb", "600x600bb");
    let after_scheme = hd_url.strip_prefix("https://")?;
    let (host, img_path) = after_scheme.split_once('/')?;
    let (200, bytes) = https_get(host, &format!("/{img_path}")).await? else {
        return None;
    };
    if bytes.len() >= 1024 {
        Some(bytes)
    } else {
        None
    }
}

/// Returns the active lyric index for a synced lyric track at `position_ms`.
pub(crate) fn active_synced_line_index(lines: &[LyricLine], position_ms: u64) -> Option<usize> {
    lines
        .iter()
        .rposition(|line| line.time_ms.is_some_and(|t| t <= position_ms))
}

async fn query_lrclib(title: &str, artist: &str, album: &str, duration_ms: u64) -> LyricsResult {
    let target_secs = if duration_ms > 0 {
        #[allow(clippy::cast_precision_loss)]
        Some(duration_ms as f64 / 1000.0)
    } else {
        None
    };

    // 1. Exact metadata match via /api/get
    if !artist.is_empty() {
        let mut path = format!(
            "/api/get?track_name={}&artist_name={}",
            url_encode(title),
            url_encode(artist)
        );
        if !album.is_empty() {
            path.push_str("&album_name=");
            path.push_str(&url_encode(album));
        }
        if duration_ms > 0 {
            let secs = (duration_ms + 500) / 1000;
            let _ = write!(path, "&duration={secs}");
        }
        if let Some((200, body)) = https_get(LRCLIB_HOST, &path).await
            && let Ok(rec) = serde_json::from_slice::<LrcLibRecord>(&body)
            && let Some(parsed) = parse_record(&rec)
        {
            return parsed;
        }
    }

    // 2. Fuzzy fallback via /api/search, selecting the closest duration match
    // so synced LRC timestamps never drift against a remix or radio edit.
    let simplified_title = strip_title_suffixes(title);
    let primary_artist = primary_artist_name(artist);
    let mut search_path = format!("/api/search?track_name={}", url_encode(&simplified_title));
    if !primary_artist.is_empty() {
        search_path.push_str("&artist_name=");
        search_path.push_str(&url_encode(primary_artist));
    }

    if let Some((200, body)) = https_get(LRCLIB_HOST, &search_path).await
        && let Ok(records) = serde_json::from_slice::<Vec<LrcLibRecord>>(&body)
    {
        return pick_best_lrclib_match(&records, target_secs);
    }

    LyricsResult::NotFound
}

fn pick_best_lrclib_match(records: &[LrcLibRecord], target_secs: Option<f64>) -> LyricsResult {
    let mut best_synced: Option<(f64, LyricsResult)> = None;
    let mut plain_fallback: Option<LyricsResult> = None;

    for rec in records {
        let Some(parsed) = parse_record(rec) else {
            continue;
        };
        let diff = match (target_secs, rec.duration) {
            (Some(t), Some(d)) if d > 0.0 => (t - d).abs(),
            _ => 999.0,
        };
        match parsed {
            LyricsResult::Synced(_) => {
                // Skip wildly mismatched track lengths (> 12s off) for synced LRC.
                if target_secs.is_some() && rec.duration.is_some() && diff > 12.0 {
                    continue;
                }
                let replace = best_synced
                    .as_ref()
                    .is_none_or(|(best_d, _)| diff < *best_d);
                if replace {
                    best_synced = Some((diff, parsed));
                }
            }
            LyricsResult::Plain(_) if plain_fallback.is_none() => {
                plain_fallback = Some(parsed);
            }
            _ => {}
        }
    }

    if let Some((_, synced)) = best_synced {
        return synced;
    }
    plain_fallback.unwrap_or(LyricsResult::NotFound)
}

fn parse_record(rec: &LrcLibRecord) -> Option<LyricsResult> {
    if rec.instrumental {
        return None;
    }
    if let Some(synced) = rec.synced_lyrics.as_deref() {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            return Some(LyricsResult::Synced(lines));
        }
    }
    if let Some(plain) = rec.plain_lyrics.as_deref() {
        let lines: Vec<LyricLine> = plain
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| LyricLine {
                time_ms: None,
                text: l.to_owned(),
            })
            .collect();
        if !lines.is_empty() {
            return Some(LyricsResult::Plain(lines));
        }
    }
    None
}

async fn https_get(host: &str, path: &str) -> Option<(u16, Vec<u8>)> {
    https_request("GET", host, path, &[], MAX_RESPONSE_BYTES, 6).await
}

pub(crate) async fn https_request(
    method: &str,
    host: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    max_bytes: usize,
    timeout_secs: u64,
) -> Option<(u16, Vec<u8>)> {
    let connector = TLS_CONNECTOR.as_ref()?.clone();
    let io_timeout = Duration::from_secs(timeout_secs);
    let tcp = tokio::time::timeout(io_timeout, TcpStream::connect((host, HTTPS_PORT)))
        .await
        .ok()?
        .ok()?;

    let server_name = ServerName::try_from(host.to_owned()).ok()?;
    let mut tls = tokio::time::timeout(io_timeout, connector.connect(server_name, tcp))
        .await
        .ok()?
        .ok()?;

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: RustLink/0.1.0 (https://github.com/m3rcena/RustLink)\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n"
    );
    if method == "POST" {
        req.push_str("Content-Length: 0\r\n");
    }
    for (name, value) in extra_headers {
        let _ = write!(req, "{name}: {value}\r\n");
    }
    req.push_str("\r\n");
    tls.write_all(req.as_bytes()).await.ok()?;
    tls.flush().await.ok()?;

    let mut raw = Vec::with_capacity(8192);
    let mut buf = [0_u8; 8192];
    loop {
        let n = tokio::time::timeout(io_timeout, tls.read(&mut buf))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            break;
        }
        if raw.len().saturating_add(n) > max_bytes {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
    }

    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Option<(u16, Vec<u8>)> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_str = std::str::from_utf8(&raw[..header_end]).ok()?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next()?;
    let status: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;

    let mut is_chunked = false;
    for line in lines {
        if let Some((name, val)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("transfer-encoding")
            && val.to_ascii_lowercase().contains("chunked")
        {
            is_chunked = true;
        }
    }

    let body_slice = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked_body(body_slice)?
    } else {
        body_slice.to_vec()
    };
    Some((status, body))
}

fn decode_chunked_body(mut input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    loop {
        let crlf = input.windows(2).position(|w| w == b"\r\n")?;
        let size_str = std::str::from_utf8(&input[..crlf])
            .ok()?
            .split(';')
            .next()?
            .trim();
        let size = usize::from_str_radix(size_str, 16).ok()?;
        input = &input[crlf + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
    Some(out)
}

/// Parses standard LRC timestamps (`[mm:ss.xx]` / `[mm:ss.xxx]` / `[mm:ss]`)
/// into sorted [`LyricLine`] records.
pub(crate) fn parse_lrc(lrc: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    for raw_line in lrc.lines() {
        let mut rest = raw_line.trim();
        let mut timestamps = Vec::new();
        while let Some(after_open) = rest.strip_prefix('[') {
            let Some((tag, after_close)) = after_open.split_once(']') else {
                break;
            };
            if let Some(ms) = parse_lrc_timestamp(tag) {
                timestamps.push(ms);
                rest = after_close.trim_start();
            } else {
                timestamps.clear();
                break;
            }
        }
        let text = rest.trim();
        if text.is_empty() || timestamps.is_empty() {
            continue;
        }
        for ts in timestamps {
            lines.push(LyricLine {
                time_ms: Some(ts),
                text: text.to_owned(),
            });
        }
    }
    lines.sort_by_key(|l| l.time_ms.unwrap_or(0));
    lines
}

fn parse_lrc_timestamp(tag: &str) -> Option<u64> {
    let (mins_s, secs_s) = tag.trim().split_once(':')?;
    let mins: u64 = mins_s.parse().ok()?;
    let (whole_s, frac_ms) = if let Some((w, f)) = secs_s.split_once('.') {
        let whole: u64 = w.parse().ok()?;
        let frac = match f.len() {
            1 => f.parse::<u64>().ok()?.saturating_mul(100),
            2 => f.parse::<u64>().ok()?.saturating_mul(10),
            3 => f.parse::<u64>().ok()?,
            n if n > 3 => f[..3].parse::<u64>().ok()?,
            _ => 0,
        };
        (whole, frac)
    } else {
        (secs_s.parse::<u64>().ok()?, 0)
    };
    Some(
        mins.saturating_mul(60_000)
            .saturating_add(whole_s.saturating_mul(1000))
            .saturating_add(frac_ms),
    )
}

fn primary_artist_name(artist: &str) -> &str {
    artist.split([',', '&', ';']).next().map_or("", str::trim)
}

fn strip_title_suffixes(title: &str) -> String {
    let base = title.split(" - ").next().unwrap_or(title);
    let without_parens = base.split(" (").next().unwrap_or(base);
    let without_brackets = without_parens.split(" [").next().unwrap_or(without_parens);
    without_brackets.trim().to_owned()
}

fn normalize_match_str(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(b));
            }
            b' ' => out.push_str("%20"),
            other => {
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synced_lrc_lines_and_finds_active_index() {
        let sample = "\
[ti:Formula]
[00:12.50]The lights are on but there's no one here
[00:16.20]Puffing with the dragons
[00:20.00]I'm livin' for the thrill, formula
";
        let lines = parse_lrc(sample);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].time_ms, Some(12_500));
        assert_eq!(lines[1].text, "Puffing with the dragons");
        assert_eq!(active_synced_line_index(&lines, 10_000), None);
        assert_eq!(active_synced_line_index(&lines, 16_500), Some(1));
        assert_eq!(active_synced_line_index(&lines, 25_000), Some(2));
    }

    #[test]
    fn decodes_chunked_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let parsed = parse_http_response(raw);
        assert_eq!(parsed, Some((200, b"hello world".to_vec())));
    }
}
