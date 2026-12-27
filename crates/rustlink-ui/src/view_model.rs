use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rustlink_bluetooth::{BtDeviceInfo, BtProfileCapability, RUSTLINK_BT_SERVICE_UUID};
use rustlink_core::{DeviceRecord, PairingState, PeerNotification};
use rustlink_ipc::{LinkedPhoneInfo, PeerTelemetryInfo};
use rustlink_protocol::{
    CallDirection, CallLogEntry, MediaState, SimCardInfo, SmsContact, SmsMessage, SmsThread,
};
use slint::{Image, ModelRc, VecModel};

use crate::backend::DaemonSnapshot;
use crate::generated::{
    BtCandidateRow, CallPreviewRow, FeatureRow, LyricLineRow, MainWindow, MediaQueueRow,
    MediaSessionRow, MessagePreviewRow, NotificationRow, SmsBubbleRow, SmsContactRow, SmsSimRow,
    SmsThreadRow,
};
use crate::icon_cache::{cached_slint_image, get_cached_slint_image};
use crate::lyrics::{LyricsResult, active_synced_line_index, lyrics_cache_key};
use crate::qr;

thread_local! {
    static LAST_QR_URI: RefCell<String> = const { RefCell::new(String::new()) };
    static LAST_MEDIA_ART_TRACK_KEY: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Anchor used by the 1 s Slint timer to advance track position smoothly
/// without polling the phone over Bluetooth.
#[derive(Debug, Clone)]
pub(crate) struct MediaClockAnchor {
    pub(crate) base_position_ms: u64,
    pub(crate) duration_ms: u64,
    pub(crate) speed_x100: u16,
    pub(crate) anchored_at: Instant,
    pub(crate) playing: bool,
}

impl MediaClockAnchor {
    pub(crate) fn current_position_ms(&self) -> u64 {
        let elapsed_ms = if self.playing {
            let raw = u64::try_from(self.anchored_at.elapsed().as_millis()).unwrap_or(0);
            raw.saturating_mul(u64::from(self.speed_x100)) / 100
        } else {
            0
        };
        let pos = self.base_position_ms.saturating_add(elapsed_ms);
        if self.duration_ms > 0 {
            pos.min(self.duration_ms)
        } else {
            pos
        }
    }
}

/// Live lyrics state mirrored into the top-right Lyrics card on `MediaView`.
#[derive(Debug, Clone)]
pub(crate) struct LyricsUiState {
    pub(crate) enabled: bool,
    pub(crate) track_key: String,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) duration_ms: u64,
    pub(crate) result: Option<LyricsResult>,
    pub(crate) last_rendered_idx: Option<usize>,
}

impl Default for LyricsUiState {
    fn default() -> Self {
        Self {
            enabled: true,
            track_key: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            result: None,
            last_rendered_idx: None,
        }
    }
}

/// Applies lyrics to `MainWindow`. Synced lines are mounted once per song
/// (`force = true`), and subsequent ticks only update `linked_media_active_lyric`
/// so Slint smoothly animates scrolling, color, opacity, and font size.
pub(crate) fn apply_lyrics_to_window(
    win: &MainWindow,
    state: &mut LyricsUiState,
    position_ms: u64,
    force: bool,
) {
    win.set_linked_media_lyrics_enabled(state.enabled);
    if !state.enabled {
        win.set_linked_media_lyrics_loading(false);
        win.set_linked_media_lyrics_synced(false);
        win.set_linked_media_active_lyric(-1);
        win.set_linked_media_lyrics(ModelRc::new(VecModel::from(Vec::new())));
        state.last_rendered_idx = None;
        return;
    }

    match &state.result {
        None => {
            if force {
                win.set_linked_media_lyrics_synced(false);
                win.set_linked_media_active_lyric(-1);
                win.set_linked_media_lyrics(ModelRc::new(VecModel::from(Vec::new())));
                state.last_rendered_idx = None;
            }
        }
        Some(LyricsResult::NotFound) => {
            if force {
                win.set_linked_media_lyrics_loading(false);
                win.set_linked_media_lyrics_synced(false);
                win.set_linked_media_active_lyric(-1);
                win.set_linked_media_lyrics(ModelRc::new(VecModel::from(Vec::new())));
                state.last_rendered_idx = None;
            }
        }
        Some(LyricsResult::Plain(lines)) => {
            if force {
                win.set_linked_media_lyrics_loading(false);
                win.set_linked_media_lyrics_synced(false);
                win.set_linked_media_active_lyric(-1);
                let rows: Vec<LyricLineRow> = lines
                    .iter()
                    .map(|l| LyricLineRow {
                        text: l.text.as_str().into(),
                        time_ms: 0,
                        has_time: false,
                    })
                    .collect();
                win.set_linked_media_lyrics(ModelRc::new(VecModel::from(rows)));
                state.last_rendered_idx = None;
            }
        }
        Some(LyricsResult::Synced(lines)) => {
            let active = active_synced_line_index(lines, position_ms);
            if force {
                win.set_linked_media_lyrics_loading(false);
                win.set_linked_media_lyrics_synced(true);
                let rows: Vec<LyricLineRow> = lines
                    .iter()
                    .map(|l| {
                        let time_ms = l.time_ms.and_then(|ms| i32::try_from(ms).ok()).unwrap_or(0);
                        LyricLineRow {
                            text: l.text.as_str().into(),
                            time_ms,
                            has_time: l.time_ms.is_some(),
                        }
                    })
                    .collect();
                win.set_linked_media_lyrics(ModelRc::new(VecModel::from(rows)));
            }
            if force || state.last_rendered_idx != active {
                state.last_rendered_idx = active;
                let idx_i32 = active.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1);
                win.set_linked_media_active_lyric(idx_i32);
            }
        }
    }
}

impl Default for MediaClockAnchor {
    fn default() -> Self {
        Self {
            base_position_ms: 0,
            duration_ms: 0,
            speed_x100: 100,
            anchored_at: Instant::now(),
            playing: false,
        }
    }
}

/// Cached SMS/MMS messaging state powering instant client-side search,
/// `All`/`Unread`/`Contacts` filtering, dual-SIM selection, and active thread rendering.
#[derive(Debug, Default, Clone)]
pub(crate) struct SmsUiState {
    pub(crate) threads: Vec<SmsThread>,
    pub(crate) contacts: Vec<SmsContact>,
    pub(crate) sims: Vec<SimCardInfo>,
    pub(crate) active_thread_id: String,
    pub(crate) active_messages: Vec<SmsMessage>,
    pub(crate) search_query: String,
    pub(crate) filter_mode: i32,
    pub(crate) selected_sim_idx: usize,
}

impl SmsUiState {
    pub(crate) fn selected_subscription_id(&self) -> Option<i32> {
        self.sims
            .get(self.selected_sim_idx)
            .or_else(|| self.sims.first())
            .map(|s| s.subscription_id)
    }
}

pub(crate) fn apply_snapshot_direct(
    win: &MainWindow,
    snap: &DaemonSnapshot,
    show_all_bt_devices: bool,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
    sms_state: &Arc<Mutex<SmsUiState>>,
) {
    let st = &snap.status;
    let now_ms = now_unix_ms();

    win.set_daemon_online(true);
    win.set_local_name(st.device_name.as_str().into());
    win.set_local_device_type(st.device_type.to_string().into());
    win.set_local_device_id(st.device_id.to_string().into());
    win.set_local_fingerprint_full(st.fingerprint.to_hex().into());
    win.set_local_fingerprint_short(st.fingerprint.short_display().into());
    win.set_local_tcp_addr(st.tcp_addr.to_string().into());
    win.set_local_discovery_text(
        st.discovery_port
            .map_or_else(|| "disabled".to_owned(), |p| format!("UDP :{p}"))
            .into(),
    );

    let feat_rows: Vec<FeatureRow> = st
        .features
        .iter()
        .map(|f| FeatureRow {
            name: f.name.as_str().into(),
            capability: f.capability.as_str().into(),
            description: f.description.as_str().into(),
        })
        .collect();
    win.set_features(ModelRc::new(VecModel::from(feat_rows)));

    apply_bt_adapter_and_qr(win, snap);
    apply_bt_candidates(win, &snap.bt_devices, show_all_bt_devices);
    apply_linked_phone(
        win,
        snap.linked_phone.as_ref(),
        snap.peer_telemetry.as_ref(),
        snap.peer_media.as_ref(),
        st.connected_peers > 0,
        now_ms,
        media_clock,
    );
    apply_notifications(win, &snap.notifications, now_ms);
    apply_calls(win, &snap.calls, now_ms);
    if let Ok(mut sms) = sms_state.lock() {
        sms.threads.clone_from(&snap.messages);
        sms.contacts.clone_from(&snap.contacts);
        sms.sims.clone_from(&snap.sims);
        if sms.selected_sim_idx >= sms.sims.len() {
            sms.selected_sim_idx = 0;
        }
        apply_sms_view_to_window(win, &sms, now_ms);
    }
    apply_pending_pairing(win, &snap.devices);
}

/// Renders the cached `SmsUiState` (home previews, filtered threads, contacts,
/// dual-SIM pill, and active thread SMS/MMS bubbles with 2FA OTP buttons) to `MainWindow`.
pub(crate) fn apply_sms_view_to_window(win: &MainWindow, sms: &SmsUiState, now_ms: u64) {
    let preview_rows: Vec<MessagePreviewRow> = sms
        .threads
        .iter()
        .take(4)
        .map(|m| MessagePreviewRow {
            thread_id: m.thread_id.as_str().into(),
            sender: m.contact_name.as_str().into(),
            snippet: m.snippet.as_str().into(),
            time_text: format_relative_time(now_ms, m.timestamp_ms).into(),
            unread: m.unread,
        })
        .collect();
    win.set_message_previews(ModelRc::new(VecModel::from(preview_rows)));

    let unread_total: i32 = sms
        .threads
        .iter()
        .filter(|t| t.unread)
        .map(|t| i32::from(t.unread_count.max(1)))
        .sum();
    win.set_sms_unread_total(unread_total);
    win.set_sms_filter_mode(sms.filter_mode);

    let q = sms.search_query.trim().to_lowercase();
    let thread_rows: Vec<SmsThreadRow> = sms
        .threads
        .iter()
        .filter(|t| sms.filter_mode != 1 || t.unread)
        .filter(|t| {
            q.is_empty()
                || t.contact_name.to_lowercase().contains(&q)
                || t.address.to_lowercase().contains(&q)
                || t.snippet.to_lowercase().contains(&q)
        })
        .map(|t| {
            let decoded_avatar = t.avatar_png.as_deref().and_then(|b64| {
                let key = format!("avatar:{}:{}", t.thread_id, b64.len());
                cached_slint_image(&key, b64)
            });
            SmsThreadRow {
                thread_id: t.thread_id.as_str().into(),
                address: t.address.as_str().into(),
                contact_name: t.contact_name.as_str().into(),
                initials: contact_initials(&t.contact_name).into(),
                snippet: t.snippet.as_str().into(),
                time_text: format_relative_time(now_ms, t.timestamp_ms).into(),
                unread: t.unread,
                unread_count: i32::from(t.unread_count),
                incoming: t.incoming,
                has_avatar: decoded_avatar.is_some(),
                avatar: decoded_avatar.unwrap_or_default(),
            }
        })
        .collect();
    win.set_sms_threads(ModelRc::new(VecModel::from(thread_rows)));

    let contact_rows: Vec<SmsContactRow> = sms
        .contacts
        .iter()
        .filter(|c| {
            q.is_empty()
                || c.name.to_lowercase().contains(&q)
                || c.number.to_lowercase().contains(&q)
        })
        .map(|c| SmsContactRow {
            name: c.name.as_str().into(),
            initials: contact_initials(&c.name).into(),
            number: c.number.as_str().into(),
        })
        .collect();
    win.set_sms_contacts(ModelRc::new(VecModel::from(contact_rows)));

    let sim_rows: Vec<SmsSimRow> = sms
        .sims
        .iter()
        .map(|s| SmsSimRow {
            subscription_id: s.subscription_id,
            label: format!(
                "SIM {} · {}",
                s.slot_index.saturating_add(1),
                s.display_name
            )
            .into(),
            carrier: s.carrier_name.as_str().into(),
        })
        .collect();
    let active_sim_label = sms
        .sims
        .get(sms.selected_sim_idx)
        .or_else(|| sms.sims.first())
        .map_or_else(String::new, |s| {
            format!(
                "SIM {} · {}",
                s.slot_index.saturating_add(1),
                s.display_name
            )
        });
    win.set_sms_sims(ModelRc::new(VecModel::from(sim_rows)));
    win.set_sms_active_sim_label(active_sim_label.into());

    apply_active_sms_thread(win, sms, now_ms);
}

fn apply_active_sms_thread(win: &MainWindow, sms: &SmsUiState, now_ms: u64) {
    win.set_sms_active_thread_id(sms.active_thread_id.as_str().into());
    if sms.active_thread_id.is_empty() {
        win.set_sms_active_contact_name(String::new().into());
        win.set_sms_active_address(String::new().into());
        win.set_sms_active_initials("?".into());
        win.set_sms_active_has_avatar(false);
        win.set_sms_active_avatar(Image::default());
        win.set_sms_active_unread(false);
        win.set_sms_bubbles(ModelRc::new(VecModel::from(Vec::new())));
        return;
    }

    if let Some(thread) = sms
        .threads
        .iter()
        .find(|t| t.thread_id == sms.active_thread_id)
    {
        let decoded_avatar = thread.avatar_png.as_deref().and_then(|b64| {
            let key = format!("avatar:{}:{}", thread.thread_id, b64.len());
            cached_slint_image(&key, b64)
        });
        win.set_sms_active_contact_name(thread.contact_name.as_str().into());
        win.set_sms_active_address(thread.address.as_str().into());
        win.set_sms_active_initials(contact_initials(&thread.contact_name).into());
        win.set_sms_active_has_avatar(decoded_avatar.is_some());
        win.set_sms_active_avatar(decoded_avatar.unwrap_or_default());
        win.set_sms_active_unread(thread.unread);
    }

    let bubbles: Vec<SmsBubbleRow> = sms
        .active_messages
        .iter()
        .map(|m| {
            let otp = m.otp_code().unwrap_or_default();
            let decoded_img = m.image_b64.as_deref().and_then(|b64| {
                let key = format!("mms:{}:{}", m.id, b64.len());
                cached_slint_image(&key, b64)
            });
            SmsBubbleRow {
                id: m.id.as_str().into(),
                body: m.body.as_str().into(),
                time_text: format_relative_time(now_ms, m.timestamp_ms).into(),
                incoming: m.incoming,
                is_mms: m.is_mms,
                status: m.status.as_str().into(),
                otp_code: otp.into(),
                has_image: decoded_img.is_some(),
                image: decoded_img.unwrap_or_default(),
            }
        })
        .collect();
    win.set_sms_bubbles(ModelRc::new(VecModel::from(bubbles)));
}

fn contact_initials(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "?".to_owned();
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() >= 2 {
        let mut out = String::with_capacity(4);
        if let Some(c) = words[0].chars().next() {
            out.extend(c.to_uppercase());
        }
        if let Some(c) = words[1].chars().next() {
            out.extend(c.to_uppercase());
        }
        if !out.is_empty() {
            return out;
        }
    }
    let mut out = String::with_capacity(4);
    for ch in trimmed.chars().filter(|c| c.is_alphanumeric()).take(2) {
        out.extend(ch.to_uppercase());
    }
    if out.is_empty() { "?".to_owned() } else { out }
}

pub(crate) fn current_unix_ms() -> u64 {
    now_unix_ms()
}

/// Applies a live `rustlink.media:report` directly on the Slint UI thread
/// without running a full 10-call daemon snapshot refresh.
pub(crate) fn apply_media_state_direct(
    win: &MainWindow,
    pm: &MediaState,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
) {
    let now_ms = now_unix_ms();
    if pm.is_active() {
        apply_companion_media(win, pm, now_ms, media_clock);
    } else {
        apply_media_environment(win, pm);
        clear_linked_media(win, media_clock, false);
    }
}

pub(crate) fn progress_ratio(position_ms: u64, duration_ms: u64) -> f32 {
    if duration_ms == 0 {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let ratio = (position_ms as f64 / duration_ms as f64).clamp(0.0, 1.0);
    #[allow(clippy::cast_possible_truncation)]
    let ratio_f32 = ratio as f32;
    ratio_f32
}

pub(crate) fn format_media_clock(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn apply_bt_adapter_and_qr(win: &MainWindow, snap: &DaemonSnapshot) {
    let st = &snap.status;
    let (bt_addr, uuid) = snap.bt_status.as_ref().map_or_else(
        || {
            win.set_bt_available(false);
            win.set_bt_scanning(false);
            win.set_bt_adapter_name("Bluetooth Unavailable".into());
            win.set_bt_adapter_address(String::new().into());
            win.set_bt_service_uuid(RUSTLINK_BT_SERVICE_UUID.into());
            ("unavailable", RUSTLINK_BT_SERVICE_UUID)
        },
        |bt| {
            win.set_bt_available(bt.adapter.powered);
            win.set_bt_scanning(bt.adapter.discovering);
            win.set_bt_adapter_name(bt.adapter.alias.as_str().into());
            win.set_bt_adapter_address(bt.adapter.address.as_str().into());
            win.set_bt_service_uuid(bt.service_uuid.as_str().into());
            (bt.adapter.address.as_str(), bt.service_uuid.as_str())
        },
    );

    let uri = qr::build_pairing_uri(
        bt_addr,
        &st.device_name,
        uuid,
        &st.device_id.to_string(),
        &st.fingerprint.to_hex(),
    );

    LAST_QR_URI.with(|cell| {
        if cell.borrow().as_str() == uri {
            return;
        }
        if let Some(image) = qr::render_pairing_qr(&uri) {
            win.set_qr_image(image);
            win.set_has_qr_image(true);
            *cell.borrow_mut() = uri;
        }
    });
}

fn apply_bt_candidates(win: &MainWindow, devices: &[BtDeviceInfo], show_all: bool) {
    win.set_show_all_bt_devices(show_all);

    let mut filtered: Vec<&BtDeviceInfo> =
        devices.iter().filter(|d| show_all || d.is_phone).collect();

    // Sort phones first, then connected, then paired, then strongest RSSI, then name.
    filtered.sort_by(|a, b| {
        b.is_phone
            .cmp(&a.is_phone)
            .then_with(|| b.connected.cmp(&a.connected))
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| b.rssi.unwrap_or(i16::MIN).cmp(&a.rssi.unwrap_or(i16::MIN)))
            .then_with(|| a.name.cmp(&b.name))
    });

    let rows: Vec<BtCandidateRow> = filtered
        .into_iter()
        .map(bt_device_to_candidate_row)
        .collect();
    win.set_bt_candidates(ModelRc::new(VecModel::from(rows)));
}

fn bt_device_to_candidate_row(dev: &BtDeviceInfo) -> BtCandidateRow {
    let device_kind = if dev.is_phone {
        "Phone"
    } else {
        dev.icon.as_deref().unwrap_or("Bluetooth Device")
    };

    let battery_text = dev
        .battery_percent
        .map_or_else(String::new, |pct| format!("{pct}%"));
    let rssi_text = dev.rssi.map_or_else(String::new, |r| format!("{r} dBm"));

    let profiles_summary = dev
        .profiles
        .iter()
        .copied()
        .filter_map(short_profile_tag)
        .take(5)
        .collect::<Vec<_>>()
        .join(" · ");

    BtCandidateRow {
        address: dev.address.to_string().into(),
        name: dev.name.as_str().into(),
        device_kind: device_kind.into(),
        is_phone: dev.is_phone,
        connected: dev.connected,
        paired: dev.paired,
        battery_text: battery_text.into(),
        rssi_text: rssi_text.into(),
        profiles_summary: profiles_summary.into(),
    }
}

const fn short_profile_tag(cap: BtProfileCapability) -> Option<&'static str> {
    match cap {
        BtProfileCapability::HandsFree => Some("Calls"),
        BtProfileCapability::Audio => Some("Audio"),
        BtProfileCapability::MediaControl => Some("Media"),
        BtProfileCapability::PhonebookAccess => Some("Contacts"),
        BtProfileCapability::MessageAccess => Some("SMS"),
        BtProfileCapability::ObjectPush => Some("Files"),
        BtProfileCapability::RustLinkRfcomm => Some("RustLink"),
        BtProfileCapability::Battery
        | BtProfileCapability::SerialPort
        | BtProfileCapability::AppleNotifications
        | BtProfileCapability::AppleMedia => None,
    }
}

fn apply_linked_phone(
    win: &MainWindow,
    linked: Option<&LinkedPhoneInfo>,
    peer_telemetry: Option<&PeerTelemetryInfo>,
    peer_media: Option<&MediaState>,
    companion_connected: bool,
    now_ms: u64,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
) {
    let Some(info) = linked else {
        win.set_is_phone_linked(false);
        win.set_linked_phone_name(String::new().into());
        win.set_linked_phone_address(String::new().into());
        win.set_linked_phone_connected(false);
        win.set_linked_battery_exact(false);
        win.set_linked_battery_charging(false);
        clear_linked_media(win, media_clock, true);
        return;
    };

    win.set_is_phone_linked(true);
    win.set_linked_phone_address(info.address.to_string().into());

    let exact_pct = peer_telemetry.and_then(|p| p.telemetry.battery_percent);
    let exact_charging = peer_telemetry.and_then(|p| p.telemetry.charging);

    if let Some(live) = &info.live {
        win.set_linked_phone_name(live.name.as_str().into());
        win.set_linked_phone_connected(live.connected || companion_connected);
        win.set_linked_phone_paired(live.paired);
        win.set_linked_phone_trusted(live.trusted);
        // Avoid flashing a stale/coarse BlueZ HFP battery value while the
        // companion app's exact telemetry packet is arriving.
        let pct = if companion_connected {
            exact_pct
        } else {
            exact_pct.or(live.battery_percent)
        };
        win.set_linked_has_battery(pct.is_some());
        win.set_linked_battery_percent(i32::from(pct.unwrap_or(0)));
        win.set_linked_battery_exact(exact_pct.is_some());
        win.set_linked_battery_charging(exact_charging.unwrap_or(false));
        win.set_linked_rssi_text(
            live.rssi
                .map_or_else(String::new, |r| format!("{r} dBm"))
                .into(),
        );

        apply_linked_media(win, peer_media, live.media.as_ref(), now_ms, media_clock);
        apply_linked_profiles(win, &live.profiles);
    } else {
        win.set_linked_phone_name(info.name.as_str().into());
        win.set_linked_phone_connected(companion_connected);
        win.set_linked_phone_paired(false);
        win.set_linked_phone_trusted(false);
        win.set_linked_has_battery(exact_pct.is_some());
        win.set_linked_battery_percent(i32::from(exact_pct.unwrap_or(0)));
        win.set_linked_battery_exact(exact_pct.is_some());
        win.set_linked_battery_charging(exact_charging.unwrap_or(false));
        win.set_linked_rssi_text(String::new().into());
        apply_linked_media(win, peer_media, None, now_ms, media_clock);
        apply_linked_profiles(win, &[]);
    }
}

fn apply_notifications(win: &MainWindow, items: &[PeerNotification], now_ms: u64) {
    let rows: Vec<NotificationRow> = items
        .iter()
        .map(|entry| {
            let n = &entry.notification;
            let decoded_icon = n.app_icon_png.as_deref().and_then(|b64| {
                let key = if n.package_name.is_empty() {
                    b64
                } else {
                    n.package_name.as_str()
                };
                cached_slint_image(key, b64)
            });

            NotificationRow {
                id: n.id.as_str().into(),
                source: n.app_name.as_str().into(),
                title: n.title.as_str().into(),
                body: n.body.as_str().into(),
                time_text: format_relative_time(now_ms, n.timestamp_ms).into(),
                dismissable: n.dismissable,
                has_icon: decoded_icon.is_some(),
                icon: decoded_icon.unwrap_or_default(),
                is_locked: n.is_locked,
                can_reply: n.can_reply,
                can_mark_read: n.can_mark_read,
            }
        })
        .collect();

    win.set_notifications(ModelRc::new(VecModel::from(rows)));
}

fn apply_calls(win: &MainWindow, items: &[CallLogEntry], now_ms: u64) {
    let all_rows: Vec<CallPreviewRow> = items
        .iter()
        .map(|c| {
            let dur = format_call_duration(c.duration_secs);
            let detail = if dur.is_empty() {
                c.direction.label().to_owned()
            } else {
                format!("{} · {dur}", c.direction.label())
            };
            CallPreviewRow {
                name: c.name.as_str().into(),
                detail: detail.into(),
                time_text: format_relative_time(now_ms, c.timestamp_ms).into(),
                missed: matches!(c.direction, CallDirection::Missed | CallDirection::Rejected),
            }
        })
        .collect();

    let preview_rows: Vec<CallPreviewRow> = all_rows.iter().take(4).cloned().collect();
    win.set_call_previews(ModelRc::new(VecModel::from(preview_rows)));
    win.set_all_calls(ModelRc::new(VecModel::from(all_rows)));
}

fn format_call_duration(secs: u64) -> String {
    if secs == 0 {
        String::new()
    } else if secs < 60 {
        format!("{secs}s")
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        }
    }
}

fn apply_pending_pairing(win: &MainWindow, devices: &[DeviceRecord]) {
    let incoming = devices.iter().find_map(|d| match &d.pairing {
        PairingState::PendingIncoming { pairing_code } => Some((d, pairing_code.as_str())),
        _ => None,
    });
    if let Some((dev, code)) = incoming {
        win.set_pending_pair_device_id(dev.device_id.to_string().into());
        win.set_pending_pair_name(dev.name.as_str().into());
        win.set_pending_pair_code(code.into());
    } else {
        win.set_pending_pair_device_id(String::new().into());
        win.set_pending_pair_name(String::new().into());
        win.set_pending_pair_code(String::new().into());
    }
}

fn format_relative_time(now_ms: u64, ts_ms: u64) -> String {
    if ts_ms == 0 || now_ms <= ts_ms {
        return "Just now".to_owned();
    }
    let secs = (now_ms - ts_ms) / 1000;
    if secs < 60 {
        "Just now".to_owned()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn clean_media_field(v: Option<&str>) -> &str {
    match v.map(str::trim) {
        Some(s) if !s.is_empty() && !s.eq_ignore_ascii_case("not provided") => s,
        _ => "",
    }
}

fn clear_linked_media(
    win: &MainWindow,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
    clear_environment: bool,
) {
    if let Ok(mut anchor) = media_clock.lock() {
        *anchor = MediaClockAnchor::default();
    }
    LAST_MEDIA_ART_TRACK_KEY.with(|cell| cell.borrow_mut().clear());
    win.set_linked_has_media(false);
    win.set_linked_media_status("idle".into());
    win.set_linked_media_title(String::new().into());
    win.set_linked_media_artist(String::new().into());
    win.set_linked_media_album(String::new().into());
    win.set_linked_media_app(String::new().into());
    win.set_linked_has_media_artwork(false);
    win.set_linked_media_artwork(Image::default());
    win.set_linked_media_progress(0.0);
    win.set_linked_media_position_text(String::new().into());
    win.set_linked_media_duration_text(String::new().into());
    win.set_linked_media_speed_x100(100);
    win.set_linked_media_can_seek(false);
    win.set_linked_media_can_skip_next(false);
    win.set_linked_media_can_skip_prev(false);
    win.set_linked_media_shuffle_action_id(String::new().into());
    win.set_linked_media_queue(ModelRc::new(VecModel::from(Vec::new())));
    if clear_environment {
        win.set_linked_media_output_device(String::new().into());
        win.set_linked_media_has_volume(false);
        win.set_linked_media_volume_level(0);
        win.set_linked_media_volume_max(15);
        win.set_linked_media_volume_percent(0);
        win.set_linked_media_volume_muted(false);
        win.set_linked_media_sessions(ModelRc::new(VecModel::from(Vec::new())));
    }
}

fn apply_media_environment(win: &MainWindow, pm: &MediaState) {
    win.set_linked_media_output_device(pm.output_device.as_str().into());
    if let Some(vol) = pm.volume {
        win.set_linked_media_has_volume(vol.max > 0);
        win.set_linked_media_volume_level(i32::from(vol.level));
        win.set_linked_media_volume_max(i32::from(vol.max));
        win.set_linked_media_volume_percent(i32::from(vol.percent()));
        win.set_linked_media_volume_muted(vol.muted);
    } else {
        win.set_linked_media_has_volume(false);
        win.set_linked_media_volume_level(0);
        win.set_linked_media_volume_max(15);
        win.set_linked_media_volume_percent(0);
        win.set_linked_media_volume_muted(false);
    }

    let session_rows: Vec<MediaSessionRow> = pm
        .sessions
        .iter()
        // Filter out non-media idle OS telecom sessions (e.g. "Manage calls").
        .filter(|s| {
            s.active
                || !s.title.is_empty()
                || matches!(
                    s.status,
                    rustlink_protocol::MediaPlaybackState::Playing
                        | rustlink_protocol::MediaPlaybackState::Paused
                )
        })
        .map(|s| MediaSessionRow {
            session_id: s.session_id.as_str().into(),
            app_name: s.app_name.as_str().into(),
            status: s.status.as_str().into(),
            title: s.title.as_str().into(),
            artist: s.artist.as_str().into(),
            active: s.active,
        })
        .collect();
    win.set_linked_media_sessions(ModelRc::new(VecModel::from(session_rows)));
}

fn apply_companion_media(
    win: &MainWindow,
    pm: &MediaState,
    now_ms: u64,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
) {
    let status = pm.status.as_str();
    let display_title = if pm.title.is_empty() && status == "playing" {
        if pm.app_name.is_empty() {
            "Phone Media"
        } else {
            pm.app_name.as_str()
        }
    } else {
        pm.title.as_str()
    };
    let artist = if pm.artist.is_empty() {
        pm.app_name.as_str()
    } else {
        pm.artist.as_str()
    };
    let track_key = format!("{}|{}|{}|{}", pm.session_id, pm.title, pm.artist, pm.album);
    let same_track = LAST_MEDIA_ART_TRACK_KEY.with(|cell| cell.borrow().as_str() == track_key);
    let hd_key = format!("hd:{}", lyrics_cache_key(&pm.title, &pm.artist));
    let hd_cached = get_cached_slint_image(&hd_key);
    let update_artwork = hd_cached.is_some() || pm.artwork_png.is_some() || !same_track;
    let decoded_art = hd_cached.or_else(|| {
        pm.artwork_png.as_deref().and_then(|b64| {
            let key = format!("media:{track_key}|{}", b64.len());
            cached_slint_image(&key, b64)
        })
    });
    if update_artwork {
        LAST_MEDIA_ART_TRACK_KEY.with(|cell| {
            let mut slot = cell.borrow_mut();
            slot.clear();
            slot.push_str(&track_key);
        });
    }
    let is_playing = status == "playing";
    let speed_x100 = pm.playback_speed_x100.clamp(25, 400);
    // Do NOT subtract phone wall-clock (`pm.timestamp_ms`) from laptop wall-clock
    // (`now_ms`): even a 2-second NTP drift between Android and Linux would shift
    // lyrics and progress permanently out of sync. Android already extrapolates
    // `pm.position_ms` using its own monotonic clock right before sending.
    let live_pos = if pm.duration_ms > 0 {
        pm.position_ms.min(pm.duration_ms)
    } else {
        pm.position_ms
    };
    let _ = now_ms;

    if let Ok(mut anchor) = media_clock.lock() {
        *anchor = MediaClockAnchor {
            base_position_ms: live_pos,
            duration_ms: pm.duration_ms,
            speed_x100,
            anchored_at: Instant::now(),
            playing: is_playing,
        };
    }

    let (progress, pos_text, dur_text) = if pm.duration_ms > 0 {
        (
            progress_ratio(live_pos, pm.duration_ms),
            format_media_clock(live_pos),
            format_media_clock(pm.duration_ms),
        )
    } else {
        (0.0, String::new(), String::new())
    };

    win.set_linked_has_media(true);
    win.set_linked_media_status(status.into());
    win.set_linked_media_title(display_title.into());
    win.set_linked_media_artist(artist.into());
    win.set_linked_media_album(pm.album.as_str().into());
    win.set_linked_media_app(pm.app_name.as_str().into());
    if update_artwork {
        win.set_linked_has_media_artwork(decoded_art.is_some());
        win.set_linked_media_artwork(decoded_art.unwrap_or_default());
    }
    win.set_linked_media_progress(progress);
    win.set_linked_media_position_text(pos_text.into());
    win.set_linked_media_duration_text(dur_text.into());
    win.set_linked_media_speed_x100(i32::from(speed_x100));
    win.set_linked_media_can_seek(pm.can_seek);
    win.set_linked_media_can_skip_next(pm.can_skip_next);
    win.set_linked_media_can_skip_prev(pm.can_skip_prev);

    apply_media_actions_and_queue(win, pm);
    apply_media_environment(win, pm);
}

fn apply_media_actions_and_queue(win: &MainWindow, pm: &MediaState) {
    // Surface only Shuffle if the player exposes it; ignore collection/radio clutter.
    let shuffle_id = pm
        .custom_actions
        .iter()
        .find(|a| {
            a.action_id.to_ascii_lowercase().contains("shuffle")
                || a.label.to_ascii_lowercase().contains("shuffle")
        })
        .map_or("", |a| a.action_id.as_str());
    win.set_linked_media_shuffle_action_id(shuffle_id.into());

    let current_title_lower = pm.title.trim().to_lowercase();
    let queue_rows: Vec<MediaQueueRow> = pm
        .queue
        .iter()
        // Spotify places the currently playing song at queue[0]; skip it so the
        // Next pill displays the actual upcoming song.
        .skip_while(|q| {
            !current_title_lower.is_empty() && q.title.trim().to_lowercase() == current_title_lower
        })
        .enumerate()
        .map(|(idx, q)| MediaQueueRow {
            queue_id: q.queue_id.to_string().into(),
            index_text: (idx + 1).to_string().into(),
            title: q.title.as_str().into(),
            artist: q.artist.as_str().into(),
        })
        .collect();
    win.set_linked_media_queue(ModelRc::new(VecModel::from(queue_rows)));
}

fn apply_linked_media(
    win: &MainWindow,
    peer_media: Option<&MediaState>,
    bt_media: Option<&rustlink_bluetooth::BtMediaInfo>,
    now_ms: u64,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
) {
    // Prefer companion MediaSession telemetry (captures phone speaker, earbuds,
    // and Bluetooth audio), falling back to BlueZ AVRCP when companion media is absent.
    if let Some(pm) = peer_media {
        if pm.is_active() {
            apply_companion_media(win, pm, now_ms, media_clock);
            return;
        }
        apply_media_environment(win, pm);
        if bt_media.and_then(|b| b.status.as_deref()) != Some("playing") {
            clear_linked_media(win, media_clock, false);
            return;
        }
    }

    if let Some(m) = bt_media {
        let status = m.status.as_deref().unwrap_or("stopped");
        let title = clean_media_field(m.title.as_deref());
        let is_active_playback = status == "playing" || status == "paused";
        if !is_active_playback && title.is_empty() {
            clear_linked_media(win, media_clock, peer_media.is_none());
            return;
        }
        let display_title = if title.is_empty() && status == "playing" {
            "Phone Media"
        } else {
            title
        };
        if let Ok(mut anchor) = media_clock.lock() {
            *anchor = MediaClockAnchor::default();
        }
        win.set_linked_has_media(true);
        win.set_linked_media_status(status.into());
        win.set_linked_media_title(display_title.into());
        win.set_linked_media_artist(clean_media_field(m.artist.as_deref()).into());
        win.set_linked_media_album(clean_media_field(m.album.as_deref()).into());
        win.set_linked_media_app(String::new().into());
        win.set_linked_has_media_artwork(false);
        win.set_linked_media_artwork(Image::default());
        win.set_linked_media_progress(0.0);
        win.set_linked_media_position_text(String::new().into());
        win.set_linked_media_duration_text(String::new().into());
        win.set_linked_media_speed_x100(100);
        win.set_linked_media_can_seek(false);
        win.set_linked_media_can_skip_next(true);
        win.set_linked_media_can_skip_prev(true);
        win.set_linked_media_shuffle_action_id(String::new().into());
        win.set_linked_media_queue(ModelRc::new(VecModel::from(Vec::new())));
    } else {
        clear_linked_media(win, media_clock, true);
    }
}

fn apply_linked_profiles(win: &MainWindow, profiles: &[BtProfileCapability]) {
    let has = |cap: BtProfileCapability| profiles.contains(&cap);
    win.set_linked_has_hfp(has(BtProfileCapability::HandsFree));
    win.set_linked_has_pbap(has(BtProfileCapability::PhonebookAccess));
    win.set_linked_has_map(has(BtProfileCapability::MessageAccess));
    win.set_linked_has_opp(has(BtProfileCapability::ObjectPush));
}
