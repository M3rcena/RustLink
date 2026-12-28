mod backend;
mod canvas;
mod clipboard;
mod desktop_notify;
mod icon_cache;
mod lyrics;
mod qr;
mod view_model;

#[allow(
    unsafe_code,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    unreachable_pub,
    unused_qualifications,
    missing_debug_implementations
)]
mod generated {
    slint::include_modules!();
}

use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use rustlink_bluetooth::{BtAddress, BtMediaCommand};
use rustlink_core::{AppPaths, DaemonConfig, LinkEvent};
use rustlink_ipc::{IpcClient, IpcRequest, IpcResponse};
use rustlink_protocol::{
    DeviceId, MediaControlAction, MediaState, PhoneNotification, SmsMessage, SmsSendRequest,
};
use rustlinkd::DaemonHandle;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};
use tracing_subscriber::EnvFilter;

use crate::backend::{
    DaemonSnapshot, ensure_local_daemon, fetch_snapshot, format_event_parts, send_ipc,
    summarize_ipc_response,
};
use crate::canvas::{
    CANVAS_FPS, CanvasUiState, clear_negative_cache, fetch_canvas_clip, is_valid_spotify_track_id,
    parse_canvas_host, resolve_api_config,
};
use crate::generated::{EventRow, MainWindow, SplashWindow, Theme};
use crate::icon_cache::cache_slint_image_bytes;
use crate::lyrics::{cached_lyrics, fetch_hd_artwork, fetch_lyrics, lyrics_cache_key};
use crate::view_model::{
    LyricsUiState, MediaClockAnchor, SmsUiState, apply_lyrics_to_window, apply_media_state_direct,
    apply_sms_view_to_window, apply_snapshot_direct, current_unix_ms, format_media_clock,
    progress_ratio,
};

const MAX_EVENT_LOG: usize = 120;
const REFRESH_MIN_INTERVAL: Duration = Duration::from_millis(350);

/// Native Linux desktop client for RustLink.
#[derive(Debug, Parser)]
#[command(name = "rustlink-ui", version, about)]
struct Args {
    /// Target a named daemon instance (matches `rustlinkd --instance <name>`).
    #[arg(long)]
    instance: Option<String>,

    /// Explicit path to the daemon Unix socket.
    #[arg(long)]
    socket: Option<PathBuf>,
}

struct BootResult {
    socket_path: PathBuf,
    embedded_handle: Option<DaemonHandle>,
    initial_snapshot: Option<DaemonSnapshot>,
    error: Option<String>,
}

struct UiContext {
    rt: tokio::runtime::Handle,
    socket_path: PathBuf,
    config_path: PathBuf,
    show_all_bt_devices: Arc<AtomicBool>,
    scan_owned_by_ui: Arc<AtomicBool>,
    media_clock: Arc<Mutex<MediaClockAnchor>>,
    lyrics_state: Arc<Mutex<LyricsUiState>>,
    canvas_state: Arc<Mutex<CanvasUiState>>,
    sms_state: Arc<Mutex<SmsUiState>>,
    last_refresh_at: Arc<Mutex<Option<Instant>>>,
    trailing_refresh_scheduled: Arc<AtomicBool>,
    events: Arc<Mutex<VecDeque<EventRow>>>,
    main_weak: Weak<MainWindow>,
}

impl UiContext {
    fn apply_snapshot(&self, snap: DaemonSnapshot) {
        let maybe_media = snap.peer_media.clone();
        let weak = self.main_weak.clone();
        let show_all = self.show_all_bt_devices.load(Ordering::Relaxed);
        let media_clock = Arc::clone(&self.media_clock);
        let sms_state = Arc::clone(&self.sms_state);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = weak.upgrade() {
                apply_snapshot_direct(&win, &snap, show_all, &media_clock, &sms_state);
            }
        });
        if let Some(pm) = maybe_media {
            self.sync_lyrics_for_media(&pm);
            self.sync_canvas_for_media(&pm);
        }
    }

    fn sync_canvas_for_media(&self, pm: &MediaState) {
        let active = pm.is_active();
        let tid = pm.track_id.trim();

        let target_tid = if active && is_valid_spotify_track_id(tid) {
            tid.to_owned()
        } else {
            String::new()
        };

        let fetch_args: Option<(String, String, String)> = {
            let Ok(mut st) = self.canvas_state.lock() else {
                return;
            };
            if st.track_id == target_tid {
                return;
            }
            st.track_id.clone_from(&target_tid);
            st.clip = None;
            st.frame_idx = 0;

            if target_tid.is_empty() || !st.is_configured() {
                None
            } else {
                Some((st.api_host.clone(), target_tid, st.api_key.clone()))
            }
        };

        let weak = self.main_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                w.set_linked_media_canvas_available(false);
                w.set_linked_media_has_canvas(false);
                w.set_linked_media_canvas_frame(slint::Image::default());
            }
        });

        if let Some((host, expected_tid, api_key)) = fetch_args {
            self.spawn_canvas_fetch(host, expected_tid, api_key);
        }
    }

    fn spawn_canvas_fetch(&self, host: String, expected_tid: String, api_key: String) {
        let weak = self.main_weak.clone();
        let canvas_arc = Arc::clone(&self.canvas_state);
        self.rt.spawn(async move {
            let clip = fetch_canvas_clip(&host, &expected_tid, &api_key, &canvas_arc).await;
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = weak.upgrade() else {
                    return;
                };
                if let Ok(mut st) = canvas_arc.lock()
                    && st.track_id == expected_tid
                    && let Some(loaded) = clip
                {
                    st.clip = Some(loaded);
                    st.frame_idx = 0;
                    w.set_linked_media_canvas_available(true);
                    if let Some(img) = st.current_frame() {
                        w.set_linked_media_canvas_frame(img);
                        w.set_linked_media_has_canvas(true);
                    } else {
                        w.set_linked_media_has_canvas(false);
                    }
                }
            });
        });
    }

    fn sync_lyrics_for_media(&self, pm: &MediaState) {
        let active = pm.is_active() && !pm.title.trim().is_empty();
        let new_key = if active {
            lyrics_cache_key(&pm.title, &pm.artist)
        } else {
            String::new()
        };

        let fetch_needed = {
            let Ok(mut st) = self.lyrics_state.lock() else {
                return;
            };
            if st.track_key == new_key {
                // Same song — refresh highlighted lyric line immediately on seek/state change.
                let pos = self
                    .media_clock
                    .lock()
                    .map_or(pm.position_ms, |c| c.current_position_ms());
                let weak = self.main_weak.clone();
                let lyrics_arc = Arc::clone(&self.lyrics_state);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade()
                        && let Ok(mut guard) = lyrics_arc.lock()
                    {
                        apply_lyrics_to_window(&w, &mut guard, pos, false);
                    }
                });
                return;
            }
            st.track_key.clone_from(&new_key);
            st.title.clone_from(&pm.title);
            st.artist.clone_from(&pm.artist);
            st.album.clone_from(&pm.album);
            st.duration_ms = pm.duration_ms;
            st.last_rendered_idx = None;

            if !active || !st.enabled {
                st.result = None;
                false
            } else if let Some(hit) = cached_lyrics(&pm.title, &pm.artist) {
                st.result = Some(hit);
                false
            } else {
                st.result = None;
                true
            }
        };

        let weak = self.main_weak.clone();
        let lyrics_arc = Arc::clone(&self.lyrics_state);
        let clock_arc = Arc::clone(&self.media_clock);
        let loading = fetch_needed;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                w.set_linked_media_lyrics_loading(loading);
                if let Ok(mut st) = lyrics_arc.lock() {
                    let pos = clock_arc.lock().map_or(0, |c| c.current_position_ms());
                    apply_lyrics_to_window(&w, &mut st, pos, true);
                }
            }
        });

        if fetch_needed {
            self.spawn_lyrics_fetch(
                new_key.clone(),
                pm.title.clone(),
                pm.artist.clone(),
                pm.album.clone(),
                pm.duration_ms,
            );
        }

        if active && !pm.artist.trim().is_empty() {
            self.spawn_hd_artwork_fetch(pm.title.clone(), pm.artist.clone(), new_key);
        }
    }

    fn spawn_lyrics_fetch(
        &self,
        expected_key: String,
        title: String,
        artist: String,
        album: String,
        duration_ms: u64,
    ) {
        let weak = self.main_weak.clone();
        let lyrics_arc = Arc::clone(&self.lyrics_state);
        let clock_arc = Arc::clone(&self.media_clock);
        self.rt.spawn(async move {
            let fetched = fetch_lyrics(&title, &artist, &album, duration_ms).await;
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade()
                    && let Ok(mut st) = lyrics_arc.lock()
                    && st.track_key == expected_key
                {
                    st.result = Some(fetched);
                    let pos = clock_arc.lock().map_or(0, |c| c.current_position_ms());
                    apply_lyrics_to_window(&w, &mut st, pos, true);
                }
            });
        });
    }

    fn spawn_hd_artwork_fetch(&self, title: String, artist: String, expected_key: String) {
        let weak = self.main_weak.clone();
        let lyrics_arc = Arc::clone(&self.lyrics_state);
        self.rt.spawn(async move {
            if let Some(hd_bytes) = fetch_hd_artwork(&title, &artist).await {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade()
                        && let Ok(st) = lyrics_arc.lock()
                        && st.track_key == expected_key
                        && let Some(img) =
                            cache_slint_image_bytes(&format!("hd:{expected_key}"), &hd_bytes)
                    {
                        w.set_linked_has_media_artwork(true);
                        w.set_linked_media_artwork(img);
                    }
                });
            }
        });
    }

    fn set_notice(&self, text: String, is_error: bool) {
        set_notice_on_ui(self.main_weak.clone(), text, is_error);
    }

    fn refresh(self: &Arc<Self>) {
        if let Ok(mut guard) = self.last_refresh_at.lock() {
            *guard = Some(Instant::now());
        }
        let ctx = Arc::clone(self);
        self.rt.spawn(async move {
            match fetch_snapshot(&ctx.socket_path).await {
                Ok(snap) => ctx.apply_snapshot(snap),
                Err(err) => ctx.set_notice(err, true),
            }
        });
    }

    fn refresh_throttled(self: &Arc<Self>) {
        let now = Instant::now();
        let remaining = self.last_refresh_at.lock().ok().and_then(|mut guard| {
            if let Some(prev) = *guard {
                let elapsed = now.duration_since(prev);
                if let Some(wait) = REFRESH_MIN_INTERVAL.checked_sub(elapsed)
                    && !wait.is_zero()
                {
                    return Some(wait);
                }
            }
            *guard = Some(now);
            None
        });

        match remaining {
            None => self.refresh(),
            Some(wait) => {
                // Guarantee a trailing-edge refresh so rapid event bursts never drop state updates.
                if !self.trailing_refresh_scheduled.swap(true, Ordering::AcqRel) {
                    let ctx = Arc::clone(self);
                    self.rt.spawn(async move {
                        tokio::time::sleep(wait).await;
                        ctx.trailing_refresh_scheduled
                            .store(false, Ordering::Release);
                        ctx.refresh();
                    });
                }
            }
        }
    }

    fn start_bt_discovery(self: &Arc<Self>) {
        let ctx = Arc::clone(self);
        self.rt.spawn(async move {
            match send_ipc(&ctx.socket_path, IpcRequest::BtScan { enabled: true }).await {
                Ok(_) => {
                    ctx.scan_owned_by_ui.store(true, Ordering::Relaxed);
                    if let Ok(snap) = fetch_snapshot(&ctx.socket_path).await {
                        ctx.apply_snapshot(snap);
                    }
                }
                Err(err) => ctx.set_notice(err, true),
            }
        });
    }

    fn dispatch_ipc(self: &Arc<Self>, req: IpcRequest, silent_ok: bool) {
        let ctx = Arc::clone(self);
        self.rt.spawn(async move {
            match send_ipc(&ctx.socket_path, req).await {
                Ok(resp) => {
                    if !silent_ok {
                        ctx.set_notice(summarize_ipc_response(&resp), false);
                    }
                    if let Ok(snap) = fetch_snapshot(&ctx.socket_path).await {
                        ctx.apply_snapshot(snap);
                    }
                }
                Err(err) => ctx.set_notice(err, true),
            }
        });
    }

    /// Sends a low-latency IPC command without triggering a full 10-call
    /// snapshot fetch afterward (used for media controls where the phone pushes
    /// back a lightweight delta `rustlink.media:report` immediately).
    fn load_sms_thread(self: &Arc<Self>, thread_id: &str, fetch_from_phone: bool) {
        let tid = thread_id.trim().to_owned();
        if tid.is_empty() {
            return;
        }
        if let Ok(mut sms) = self.sms_state.lock()
            && sms.active_thread_id != tid
        {
            sms.active_thread_id.clone_from(&tid);
            sms.active_messages.clear();
        }
        let weak = self.main_weak.clone();
        let sms_arc = Arc::clone(&self.sms_state);
        let show_loading = fetch_from_phone;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                if show_loading {
                    w.set_sms_thread_loading(true);
                }
                if let Ok(sms) = sms_arc.lock() {
                    apply_sms_view_to_window(&w, &sms, current_unix_ms());
                }
            }
        });

        let ctx = Arc::clone(self);
        self.rt.spawn(async move {
            match send_ipc(
                &ctx.socket_path,
                IpcRequest::GetSmsThread {
                    thread_id: tid.clone(),
                    fetch_from_phone,
                },
            )
            .await
            {
                Ok(IpcResponse::SmsMessages {
                    thread_id: resp_tid,
                    messages,
                }) => {
                    let weak = ctx.main_weak.clone();
                    let sms_arc = Arc::clone(&ctx.sms_state);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade()
                            && let Ok(mut sms) = sms_arc.lock()
                            && sms.active_thread_id == resp_tid
                        {
                            sms.active_messages = messages;
                            if !fetch_from_phone || !sms.active_messages.is_empty() {
                                w.set_sms_thread_loading(false);
                            }
                            apply_sms_view_to_window(&w, &sms, current_unix_ms());
                        }
                    });
                }
                Ok(_) => {}
                Err(err) => ctx.set_notice(err, true),
            }
        });
    }

    fn dispatch_ipc_fire_and_forget(self: &Arc<Self>, req: IpcRequest) {
        let ctx = Arc::clone(self);
        self.rt.spawn(async move {
            if let Err(err) = send_ipc(&ctx.socket_path, req).await {
                ctx.set_notice(err, true);
            }
        });
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    init_logging();

    let mut paths = match AppPaths::resolve(args.instance.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "error: {err}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(socket) = args.socket {
        paths.socket_path = socket;
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("rustlink-ui-rt")
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "error: failed to build runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let config_path = paths.config_file();
    let boot = run_startup_splash(&rt, paths);
    let socket_path = boot.socket_path;
    let embedded_handle = boot.embedded_handle;
    let scan_owned_by_ui = Arc::new(AtomicBool::new(false));

    let exit_code = run_main_window(
        rt.handle().clone(),
        socket_path.clone(),
        config_path,
        embedded_handle.is_some(),
        boot.initial_snapshot,
        boot.error,
        Arc::clone(&scan_owned_by_ui),
    );

    // Stop Bluetooth discovery if this UI started it, then shut down any embedded daemon.
    rt.block_on(async {
        if scan_owned_by_ui.load(Ordering::Relaxed) {
            let _ = send_ipc(&socket_path, IpcRequest::BtScan { enabled: false }).await;
        }
        if let Some(handle) = embedded_handle {
            handle.shutdown().await;
        }
    });

    exit_code
}

/// Runs the frameless startup splash while booting/connecting `rustlinkd`.
fn run_startup_splash(rt: &tokio::runtime::Runtime, paths: AppPaths) -> BootResult {
    let fallback_socket = paths.socket_path.clone();
    let result_slot: Arc<Mutex<Option<BootResult>>> = Arc::new(Mutex::new(None));

    let Ok(splash) = SplashWindow::new() else {
        return rt.block_on(boot_daemon_direct(paths));
    };

    splash.set_version_text(format!("v{}", env!("CARGO_PKG_VERSION")).into());
    splash.set_status_text("Loading Ed25519 identity...".into());
    splash.set_progress(0.22);

    let splash_weak = splash.as_weak();
    let slot_clone = Arc::clone(&result_slot);

    rt.spawn(async move {
        tokio::time::sleep(Duration::from_millis(550)).await;
        update_splash(&splash_weak, 0.52, "Starting Bluetooth & TLS 1.3 daemon...");

        let boot = match ensure_local_daemon(paths).await {
            Ok((sock, handle)) => {
                tokio::time::sleep(Duration::from_millis(700)).await;
                update_splash(&splash_weak, 0.85, "Inspecting BlueZ adapter...");

                let snap = fetch_snapshot(&sock).await;
                tokio::time::sleep(Duration::from_millis(650)).await;
                update_splash(&splash_weak, 1.0, "Ready");
                tokio::time::sleep(Duration::from_millis(600)).await;

                match snap {
                    Ok(snapshot) => BootResult {
                        socket_path: sock,
                        embedded_handle: handle,
                        initial_snapshot: Some(snapshot),
                        error: None,
                    },
                    Err(err) => BootResult {
                        socket_path: sock,
                        embedded_handle: handle,
                        initial_snapshot: None,
                        error: Some(err),
                    },
                }
            }
            Err(err) => {
                update_splash(&splash_weak, 1.0, "Daemon startup issue");
                tokio::time::sleep(Duration::from_millis(320)).await;
                BootResult {
                    socket_path: fallback_socket,
                    embedded_handle: None,
                    initial_snapshot: None,
                    error: Some(err),
                }
            }
        };

        if let Ok(mut guard) = slot_clone.lock() {
            *guard = Some(boot);
        }
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = splash_weak.upgrade() {
                let _ = win.hide();
            }
        });
    });

    let _ = splash.run();

    result_slot
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .unwrap_or(BootResult {
            socket_path: PathBuf::new(),
            embedded_handle: None,
            initial_snapshot: None,
            error: Some("startup cancelled".to_owned()),
        })
}

async fn boot_daemon_direct(paths: AppPaths) -> BootResult {
    let fallback = paths.socket_path.clone();
    match ensure_local_daemon(paths).await {
        Ok((sock, handle)) => match fetch_snapshot(&sock).await {
            Ok(snap) => BootResult {
                socket_path: sock,
                embedded_handle: handle,
                initial_snapshot: Some(snap),
                error: None,
            },
            Err(err) => BootResult {
                socket_path: sock,
                embedded_handle: handle,
                initial_snapshot: None,
                error: Some(err),
            },
        },
        Err(err) => BootResult {
            socket_path: fallback,
            embedded_handle: None,
            initial_snapshot: None,
            error: Some(err),
        },
    }
}

fn update_splash(weak: &Weak<SplashWindow>, progress: f32, text: &str) {
    let weak = weak.clone();
    let msg = text.to_owned();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = weak.upgrade() {
            win.set_progress(progress);
            win.set_status_text(msg.into());
        }
    });
}

fn run_main_window(
    rt: tokio::runtime::Handle,
    socket_path: PathBuf,
    config_path: PathBuf,
    embedded_daemon: bool,
    initial_snapshot: Option<DaemonSnapshot>,
    initial_error: Option<String>,
    scan_owned_by_ui: Arc<AtomicBool>,
) -> ExitCode {
    let main_win = match MainWindow::new() {
        Ok(w) => w,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "error: failed to create window: {err}");
            return ExitCode::FAILURE;
        }
    };

    let loaded_cfg = DaemonConfig::load_or_create(&config_path).unwrap_or_default();
    let (active_canvas_host, active_canvas_key) =
        resolve_api_config(&loaded_cfg.canvas_api_url, &loaded_cfg.canvas_api_key);
    let canvas_configured = !active_canvas_host.is_empty() && !active_canvas_key.is_empty();

    let media_clock = Arc::new(Mutex::new(MediaClockAnchor::default()));
    let lyrics_state = Arc::new(Mutex::new(LyricsUiState::default()));
    let canvas_state = Arc::new(Mutex::new(CanvasUiState::new(
        active_canvas_host,
        active_canvas_key,
    )));
    let sms_state = Arc::new(Mutex::new(SmsUiState::default()));
    let should_auto_scan = initial_snapshot
        .as_ref()
        .is_some_and(|s| s.linked_phone.is_none() && s.bt_status.is_some());

    main_win.set_embedded_daemon(embedded_daemon);
    main_win.set_local_socket_path(socket_path.display().to_string().into());
    main_win.set_canvas_configured(canvas_configured);
    let initial_media = initial_snapshot.as_ref().and_then(|s| s.peer_media.clone());
    if let Some(snap) = initial_snapshot {
        apply_snapshot_direct(&main_win, &snap, false, &media_clock, &sms_state);
    }
    if let Some(err) = initial_error {
        main_win.set_notice_text(err.into());
        main_win.set_notice_is_error(true);
    }

    let ctx = Arc::new(UiContext {
        rt,
        socket_path,
        config_path,
        show_all_bt_devices: Arc::new(AtomicBool::new(false)),
        scan_owned_by_ui,
        media_clock: Arc::clone(&media_clock),
        lyrics_state: Arc::clone(&lyrics_state),
        canvas_state: Arc::clone(&canvas_state),
        sms_state: Arc::clone(&sms_state),
        last_refresh_at: Arc::new(Mutex::new(None)),
        trailing_refresh_scheduled: Arc::new(AtomicBool::new(false)),
        events: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_EVENT_LOG))),
        main_weak: main_win.as_weak(),
    });

    if let Some(pm) = initial_media {
        ctx.sync_lyrics_for_media(&pm);
        ctx.sync_canvas_for_media(&pm);
    }

    wire_shell_callbacks(&main_win, &ctx);
    wire_bluetooth_callbacks(&main_win, &ctx);
    wire_messages_and_reply_callbacks(&main_win, &ctx);
    spawn_event_subscriber(Arc::clone(&ctx));

    let _canvas_timer = start_canvas_timer(
        &main_win,
        Arc::clone(&media_clock),
        Arc::clone(&canvas_state),
    );
    let _media_timer = start_media_clock_timer(&main_win, media_clock, lyrics_state);

    // Automatically begin Bluetooth discovery on first start until a phone is chosen.
    if should_auto_scan {
        ctx.start_bt_discovery();
    }

    // Launch maximized on both Wayland (after surface map) and X11.
    main_win.window().set_maximized(true);
    let max_weak = main_win.as_weak();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = max_weak.upgrade() {
            w.window().set_maximized(true);
        }
    });

    match main_win.run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "error: UI exited with error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn start_canvas_timer(
    main_win: &MainWindow,
    media_clock: Arc<Mutex<MediaClockAnchor>>,
    canvas_state: Arc<Mutex<CanvasUiState>>,
) -> Timer {
    let canvas_timer = Timer::default();
    let canvas_weak = main_win.as_weak();
    let frame_interval_ms = u64::from(1000 / CANVAS_FPS.max(1));
    canvas_timer.start(
        TimerMode::Repeated,
        Duration::from_millis(frame_interval_ms),
        move || {
            let Some(w) = canvas_weak.upgrade() else {
                return;
            };
            if w.get_active_tab() != 1 || !w.get_linked_media_has_canvas() {
                return;
            }
            if !media_clock.lock().is_ok_and(|c| c.playing) {
                return;
            }
            if let Ok(mut st) = canvas_state.lock()
                && let Some(img) = st.advance_frame()
            {
                w.set_linked_media_canvas_frame(img);
            }
        },
    );
    canvas_timer
}

fn start_media_clock_timer(
    main_win: &MainWindow,
    media_clock: Arc<Mutex<MediaClockAnchor>>,
    lyrics_state: Arc<Mutex<LyricsUiState>>,
) -> Timer {
    let media_timer = Timer::default();
    let timer_weak = main_win.as_weak();
    let last_clock_sec = Arc::new(Mutex::new(u64::MAX));
    media_timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
        let Ok(anchor) = media_clock.lock() else {
            return;
        };
        if !anchor.playing || anchor.duration_ms == 0 {
            return;
        }
        let current_ms = anchor.current_position_ms();
        let current_sec = current_ms / 1000;
        let sec_changed = last_clock_sec.lock().is_ok_and(|mut prev| {
            if *prev == current_sec {
                false
            } else {
                *prev = current_sec;
                true
            }
        });
        if let Some(w) = timer_weak.upgrade() {
            if sec_changed {
                let ratio = progress_ratio(current_ms, anchor.duration_ms);
                w.set_linked_media_progress(ratio);
                w.set_linked_media_position_text(format_media_clock(current_ms).into());
                w.set_linked_media_duration_text(format_media_clock(anchor.duration_ms).into());
            }
            if let Ok(mut lyr) = lyrics_state.lock() {
                apply_lyrics_to_window(&w, &mut lyr, current_ms, false);
            }
        }
    });
    media_timer
}

fn wire_shell_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let weak = win.as_weak();
    win.on_select_theme_preset(move |idx| {
        if let Some(w) = weak.upgrade() {
            w.global::<Theme>().set_preset(idx);
        }
    });

    let weak = win.as_weak();
    win.on_toggle_theme(move || {
        if let Some(w) = weak.upgrade() {
            let cur = w.global::<Theme>().get_is_dark();
            w.global::<Theme>().set_is_dark(!cur);
        }
    });

    let c = Arc::clone(ctx);
    win.on_refresh_requested(move || c.refresh());

    let weak = win.as_weak();
    win.on_dismiss_notice(move || {
        if let Some(w) = weak.upgrade() {
            w.set_notice_text(String::new().into());
        }
    });

    let weak = win.as_weak();
    let evs = Arc::clone(&ctx.events);
    win.on_clear_events(move || {
        if let Ok(mut guard) = evs.lock() {
            guard.clear();
        }
        if let Some(w) = weak.upgrade() {
            w.set_events(ModelRc::new(VecModel::<EventRow>::default()));
        }
    });
}

fn wire_bluetooth_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    win.on_rescan_bluetooth(move || c.start_bt_discovery());

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_toggle_show_all_devices(move || {
        let next = !c.show_all_bt_devices.load(Ordering::Relaxed);
        c.show_all_bt_devices.store(next, Ordering::Relaxed);
        if let Some(w) = weak.upgrade() {
            w.set_show_all_bt_devices(next);
        }
        c.refresh();
    });

    wire_link_phone_callback(win, ctx);
    wire_linked_phone_actions(win, ctx);
}

fn wire_link_phone_callback(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    win.on_link_phone(move |raw_addr| {
        let Ok(address) = BtAddress::from_str(raw_addr.trim()) else {
            c.set_notice(format!("Invalid Bluetooth address: {raw_addr}"), true);
            return;
        };

        set_linking_state_on_ui(c.main_weak.clone(), true, address.to_string());
        c.set_notice(format!("Linking {address} via Bluetooth..."), false);

        let ctx_inner = Arc::clone(&c);
        c.rt.spawn(async move {
            match send_ipc(&ctx_inner.socket_path, IpcRequest::BtLinkPhone { address }).await {
                Ok(resp) => {
                    ctx_inner.scan_owned_by_ui.store(false, Ordering::Relaxed);
                    set_linking_state_on_ui(ctx_inner.main_weak.clone(), false, String::new());
                    ctx_inner.set_notice(summarize_ipc_response(&resp), false);
                    if let Ok(snap) = fetch_snapshot(&ctx_inner.socket_path).await {
                        ctx_inner.apply_snapshot(snap);
                        let weak = ctx_inner.main_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak.upgrade() {
                                w.set_active_tab(0);
                            }
                        });
                    }
                }
                Err(err) => {
                    set_linking_state_on_ui(ctx_inner.main_weak.clone(), false, String::new());
                    ctx_inner.set_notice(err, true);
                }
            }
        });
    });
}

fn wire_linked_phone_actions(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_reconnect_linked_phone(move || {
        if let Some(addr) = current_linked_bt_address(&weak) {
            c.set_notice(format!("Connecting to {addr}..."), false);
            c.dispatch_ipc(IpcRequest::BtConnect { address: addr }, false);
        }
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_disconnect_linked_phone(move || {
        if let Some(addr) = current_linked_bt_address(&weak) {
            c.dispatch_ipc(IpcRequest::BtDisconnect { address: addr }, false);
        }
    });

    let c = Arc::clone(ctx);
    win.on_switch_linked_phone(move || {
        let ctx_inner = Arc::clone(&c);
        c.rt.spawn(async move {
            match send_ipc(&ctx_inner.socket_path, IpcRequest::BtUnlinkPhone).await {
                Ok(_) => {
                    ctx_inner.set_notice("Select a phone to link with RustLink.".to_owned(), false);
                    if let Ok(snap) = fetch_snapshot(&ctx_inner.socket_path).await {
                        ctx_inner.apply_snapshot(snap);
                    }
                    ctx_inner.start_bt_discovery();
                }
                Err(err) => ctx_inner.set_notice(err, true),
            }
        });
    });

    let c = Arc::clone(ctx);
    win.on_linked_media_command(move |cmd_str| {
        let command = match cmd_str.as_str() {
            "play" => BtMediaCommand::Play,
            "pause" => BtMediaCommand::Pause,
            "next" => BtMediaCommand::Next,
            "previous" => BtMediaCommand::Previous,
            _ => return,
        };
        c.dispatch_ipc_fire_and_forget(IpcRequest::MediaCommand { command });
    });

    wire_rich_media_callbacks(win, ctx);

    let c = Arc::clone(ctx);
    win.on_dismiss_notification(move |id| {
        c.dispatch_ipc(IpcRequest::DismissNotification { id: id.to_string() }, true);
    });

    let c = Arc::clone(ctx);
    win.on_reply_notification(move |id, text| {
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        c.dispatch_ipc(
            IpcRequest::ReplyNotification {
                id: id.to_string(),
                text: trimmed,
            },
            false,
        );
    });

    let c = Arc::clone(ctx);
    win.on_mark_notification_read(move |id| {
        c.dispatch_ipc(
            IpcRequest::MarkNotificationRead { id: id.to_string() },
            true,
        );
    });

    let c = Arc::clone(ctx);
    win.on_clear_notifications(move || {
        c.dispatch_ipc(IpcRequest::ClearNotifications, true);
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_accept_pending_pair(move || {
        if let Some(id) = current_pending_pair_id(&weak) {
            c.dispatch_ipc(IpcRequest::AcceptPair { device_id: id }, false);
        }
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_reject_pending_pair(move || {
        if let Some(id) = current_pending_pair_id(&weak) {
            c.dispatch_ipc(
                IpcRequest::RejectPair {
                    device_id: id,
                    reason: Some("declined in desktop UI".to_owned()),
                },
                false,
            );
        }
    });
}

fn wire_rich_media_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    wire_media_seek_callbacks(win, ctx);
    wire_media_deck_callbacks(win, ctx);
    wire_media_lyrics_callbacks(win, ctx);
}

fn optimistic_seek_ui(ctx: &UiContext, weak: &Weak<MainWindow>, position_ms: u64) -> Option<u64> {
    let mut anchor = ctx.media_clock.lock().ok()?;
    let clamped = if anchor.duration_ms > 0 {
        position_ms.min(anchor.duration_ms)
    } else {
        position_ms
    };
    anchor.base_position_ms = clamped;
    anchor.anchored_at = Instant::now();
    if let Some(w) = weak.upgrade() {
        if anchor.duration_ms > 0 {
            w.set_linked_media_progress(progress_ratio(clamped, anchor.duration_ms));
            w.set_linked_media_position_text(format_media_clock(clamped).into());
        }
        if let Ok(mut lyr) = ctx.lyrics_state.lock() {
            apply_lyrics_to_window(&w, &mut lyr, clamped, false);
        }
    }
    Some(clamped)
}

fn wire_media_seek_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_linked_media_seek_ratio(move |ratio| {
        let clamped_ratio = f64::from(ratio.clamp(0.0, 1.0));
        let duration_ms = c.media_clock.lock().map_or(0, |a| a.duration_ms);
        if duration_ms == 0 {
            return;
        }
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let pos = ((duration_ms as f64) * clamped_ratio).round() as u64;
        if let Some(position_ms) = optimistic_seek_ui(&c, &weak, pos) {
            c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
                action: MediaControlAction::SeekTo { position_ms },
            });
        }
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_linked_media_seek_by_ms(move |delta| {
        let delta_ms = i64::from(delta);
        if let Ok((current, duration)) = c
            .media_clock
            .lock()
            .map(|a| (a.current_position_ms(), a.duration_ms))
            && duration > 0
        {
            let next = if delta_ms >= 0 {
                current
                    .saturating_add(delta_ms.unsigned_abs())
                    .min(duration)
            } else {
                current.saturating_sub(delta_ms.unsigned_abs())
            };
            let _ = optimistic_seek_ui(&c, &weak, next);
        }
        c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
            action: MediaControlAction::SeekBy { delta_ms },
        });
    });
}

fn wire_media_deck_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    win.on_linked_media_set_volume(move |level| {
        let level = u16::try_from(level.max(0)).unwrap_or(u16::MAX);
        c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
            action: MediaControlAction::SetVolume { level },
        });
    });

    let c = Arc::clone(ctx);
    win.on_linked_media_toggle_mute(move || {
        c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
            action: MediaControlAction::ToggleMute,
        });
    });

    let c = Arc::clone(ctx);
    win.on_linked_media_set_speed(move |speed| {
        let speed_x100 = u16::try_from(speed.clamp(25, 400)).unwrap_or(100);
        c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
            action: MediaControlAction::SetSpeed { speed_x100 },
        });
    });

    let c = Arc::clone(ctx);
    win.on_linked_media_select_session(move |session_id| {
        c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
            action: MediaControlAction::SelectSession {
                session_id: session_id.to_string(),
            },
        });
    });

    let c = Arc::clone(ctx);
    win.on_linked_media_custom_action(move |action_id| {
        c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
            action: MediaControlAction::CustomAction {
                action_id: action_id.to_string(),
            },
        });
    });

    let c = Arc::clone(ctx);
    win.on_linked_media_skip_to_queue_item(move |raw_id| {
        if let Ok(queue_id) = raw_id.trim().parse::<i64>() {
            c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
                action: MediaControlAction::SkipToQueueItem { queue_id },
            });
        }
    });
}

fn wire_media_lyrics_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_linked_media_seek_to_ms(move |ms| {
        let position_ms = u64::try_from(ms.max(0)).unwrap_or(0);
        let _ = optimistic_seek_ui(&c, &weak, position_ms);
        c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
            action: MediaControlAction::SeekTo { position_ms },
        });
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_linked_media_toggle_lyrics(move || {
        let refetch = {
            let Ok(mut st) = c.lyrics_state.lock() else {
                return;
            };
            st.enabled = !st.enabled;
            st.last_rendered_idx = None;
            let need_fetch = st.enabled && !st.title.trim().is_empty() && st.result.is_none();
            if let Some(w) = weak.upgrade() {
                w.set_linked_media_lyrics_loading(need_fetch);
                let pos = c.media_clock.lock().map_or(0, |a| a.current_position_ms());
                apply_lyrics_to_window(&w, &mut st, pos, true);
            }
            need_fetch.then(|| {
                (
                    st.track_key.clone(),
                    st.title.clone(),
                    st.artist.clone(),
                    st.album.clone(),
                    st.duration_ms,
                )
            })
        };

        if let Some((expected_key, title, artist, album, duration_ms)) = refetch {
            c.spawn_lyrics_fetch(expected_key, title, artist, album, duration_ms);
        }
    });

    wire_media_canvas_callbacks(win, ctx);
}

fn wire_media_canvas_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_linked_media_toggle_canvas(move || {
        let Ok(mut st) = c.canvas_state.lock() else {
            return;
        };
        st.enabled = !st.enabled;
        if let Some(w) = weak.upgrade() {
            w.set_linked_media_canvas_enabled(st.enabled);
            if st.has_clip()
                && let Some(img) = st.current_frame()
            {
                w.set_linked_media_canvas_frame(img);
                w.set_linked_media_has_canvas(true);
            } else {
                w.set_linked_media_has_canvas(false);
            }
        }
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_save_canvas_config(move |raw_url, raw_key| {
        let url_trimmed = raw_url.trim().to_owned();
        let key_trimmed = raw_key.trim().to_owned();
        if !url_trimmed.is_empty() && parse_canvas_host(&url_trimmed).is_none() {
            c.set_notice(
                "Canvas URL must be a valid HTTPS hostname (e.g. https://canvas.example.com)."
                    .to_owned(),
                true,
            );
            return;
        }
        let save_res = DaemonConfig::load_or_create(&c.config_path).and_then(|mut cfg| {
            if url_trimmed.is_empty() && key_trimmed.is_empty() {
                cfg.canvas_api_url.clear();
                cfg.canvas_api_key.clear();
            } else {
                if !url_trimmed.is_empty() {
                    cfg.canvas_api_url.clone_from(&url_trimmed);
                }
                if !key_trimmed.is_empty() {
                    cfg.canvas_api_key.clone_from(&key_trimmed);
                }
            }
            let saved = (cfg.canvas_api_url.clone(), cfg.canvas_api_key.clone());
            cfg.save(&c.config_path)?;
            Ok(saved)
        });
        match save_res {
            Ok((saved_url, saved_key)) => {
                clear_negative_cache();
                let (host, key) = resolve_api_config(&saved_url, &saved_key);
                let configured = !host.is_empty() && !key.is_empty();
                if let Ok(mut st) = c.canvas_state.lock() {
                    st.api_host = host;
                    st.api_key = key;
                    st.track_id.clear();
                    st.clip = None;
                }
                if let Some(w) = weak.upgrade() {
                    w.set_canvas_configured(configured);
                    if !configured {
                        w.set_linked_media_canvas_available(false);
                        w.set_linked_media_has_canvas(false);
                        w.set_linked_media_canvas_frame(slint::Image::default());
                    }
                }
                let msg = if configured {
                    "Saved local Spotify Canvas configuration".to_owned()
                } else {
                    "Disabled Spotify Canvas (cleared local config)".to_owned()
                };
                c.set_notice(msg, false);
                c.refresh();
            }
            Err(err) => c.set_notice(format!("Failed to save config: {err}"), true),
        }
    });
}

fn wire_messages_and_reply_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    wire_sms_navigation_callbacks(win, ctx);
    wire_sms_action_callbacks(win, ctx);
}

fn wire_sms_navigation_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_open_message_thread(move |tid| {
        if let Some(w) = weak.upgrade() {
            w.set_active_tab(3);
        }
        c.load_sms_thread(tid.as_str(), true);
    });

    let c = Arc::clone(ctx);
    win.on_select_sms_thread(move |tid| {
        c.load_sms_thread(tid.as_str(), true);
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_sms_search_changed(move |query| {
        if let Ok(mut sms) = c.sms_state.lock() {
            sms.search_query = query.to_string();
            if let Some(w) = weak.upgrade() {
                apply_sms_view_to_window(&w, &sms, current_unix_ms());
            }
        }
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_sms_filter_changed(move |mode| {
        if let Ok(mut sms) = c.sms_state.lock() {
            sms.filter_mode = mode;
            if let Some(w) = weak.upgrade() {
                apply_sms_view_to_window(&w, &sms, current_unix_ms());
            }
        }
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_sms_cycle_sim(move || {
        if let Ok(mut sms) = c.sms_state.lock()
            && !sms.sims.is_empty()
        {
            sms.selected_sim_idx = (sms.selected_sim_idx + 1) % sms.sims.len();
            if let Some(w) = weak.upgrade() {
                apply_sms_view_to_window(&w, &sms, current_unix_ms());
            }
        }
    });
}

fn wire_sms_action_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_send_sms(move |address, body, thread_id| {
        let addr = address.trim().to_owned();
        let text = body.trim().to_owned();
        if addr.is_empty() || text.is_empty() {
            return;
        }
        let tid_opt = (!thread_id.trim().is_empty()).then(|| thread_id.trim().to_owned());
        let sub_id = c
            .sms_state
            .lock()
            .ok()
            .and_then(|s| s.selected_subscription_id());

        // Optimistically render the outgoing SMS bubble while Android sends it.
        if let Some(ref tid) = tid_opt
            && let Ok(mut sms) = c.sms_state.lock()
            && sms.active_thread_id == *tid
        {
            let now = current_unix_ms();
            sms.active_messages.push(SmsMessage {
                id: format!("local-{now}"),
                thread_id: tid.clone(),
                address: addr.clone(),
                body: text.clone(),
                timestamp_ms: now,
                incoming: false,
                is_mms: false,
                status: "sending".to_owned(),
                image_b64: None,
            });
            if let Some(w) = weak.upgrade() {
                apply_sms_view_to_window(&w, &sms, now);
            }
        }

        c.dispatch_ipc(
            IpcRequest::SendSms {
                request: SmsSendRequest {
                    address: addr,
                    body: text,
                    thread_id: tid_opt,
                    subscription_id: sub_id,
                },
            },
            true,
        );
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_mark_sms_thread_read(move |tid| {
        let clean = tid.trim().to_owned();
        if clean.is_empty() {
            return;
        }
        if let Ok(mut sms) = c.sms_state.lock() {
            for t in &mut sms.threads {
                if t.thread_id == clean {
                    t.unread = false;
                    t.unread_count = 0;
                }
            }
            if let Some(w) = weak.upgrade() {
                apply_sms_view_to_window(&w, &sms, current_unix_ms());
            }
        }
        c.dispatch_ipc(IpcRequest::MarkSmsThreadRead { thread_id: clean }, true);
    });

    let c = Arc::clone(ctx);
    win.on_refresh_sms_thread(move || {
        let active = c
            .sms_state
            .lock()
            .ok()
            .map(|s| s.active_thread_id.clone())
            .unwrap_or_default();
        if !active.is_empty() {
            c.load_sms_thread(&active, true);
        }
    });

    let c = Arc::clone(ctx);
    win.on_copy_otp_code(move |code| {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return;
        }
        match clipboard::copy_text(trimmed) {
            Ok(()) => c.set_notice(format!("Copied verification code {trimmed}"), false),
            Err(err) => c.set_notice(err, true),
        }
    });
}

fn current_pending_pair_id(weak: &Weak<MainWindow>) -> Option<DeviceId> {
    let win = weak.upgrade()?;
    let raw = win.get_pending_pair_device_id();
    DeviceId::from_str(raw.trim()).ok()
}

fn current_linked_bt_address(weak: &Weak<MainWindow>) -> Option<BtAddress> {
    let win = weak.upgrade()?;
    let raw = win.get_linked_phone_address();
    BtAddress::from_str(raw.trim()).ok()
}

fn spawn_event_subscriber(ctx: Arc<UiContext>) {
    let sock = ctx.socket_path.clone();
    let rt = ctx.rt.clone();
    rt.spawn(async move {
        loop {
            if let Ok(mut client) = IpcClient::connect(&sock).await
                && matches!(client.subscribe_events().await, Ok(IpcResponse::Subscribed))
            {
                while let Ok(Some(IpcResponse::Event(ev))) = client.next_event().await {
                    let (tag, tone, summary) = format_event_parts(&ev);
                    let row = EventRow {
                        tag: tag.into(),
                        summary: summary.into(),
                        tone: tone.into(),
                    };
                    let snapshot_rows = {
                        let mut guard = match ctx.events.lock() {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        if guard.len() >= MAX_EVENT_LOG {
                            guard.pop_back();
                        }
                        guard.push_front(row);
                        guard.iter().cloned().collect::<Vec<_>>()
                    };

                    let weak = ctx.main_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            w.set_events(ModelRc::new(VecModel::from(snapshot_rows)));
                        }
                    });

                    handle_live_event_side_effects(&ctx, &ev);
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

/// Reacts immediately to high-priority daemon events (pairing requests show in
/// sub-millisecond time without waiting for throttle windows, and newly posted
/// phone notifications trigger native Linux desktop popups).
fn handle_live_event_side_effects(ctx: &Arc<UiContext>, ev: &LinkEvent) {
    match ev {
        LinkEvent::PairingRequested {
            device_id,
            name,
            pairing_code,
            incoming: true,
        } => {
            let weak = ctx.main_weak.clone();
            let id_str = device_id.to_string();
            let name_str = name.clone();
            let code_str = pairing_code.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.set_pending_pair_device_id(id_str.into());
                    w.set_pending_pair_name(name_str.into());
                    w.set_pending_pair_code(code_str.into());
                }
            });
            ctx.refresh();
        }
        LinkEvent::FeatureEvent {
            capability,
            action,
            body,
            ..
        } => {
            if capability.as_str() == "rustlink.media"
                && action == "report"
                && let Ok(media) = serde_json::from_value::<MediaState>(body.clone())
            {
                let media_for_lyrics = media.clone();
                let weak = ctx.main_weak.clone();
                let clock = Arc::clone(&ctx.media_clock);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        apply_media_state_direct(&w, &media, &clock);
                    }
                });
                ctx.sync_lyrics_for_media(&media_for_lyrics);
                ctx.sync_canvas_for_media(&media_for_lyrics);
                return;
            }
            if capability.as_str() == "rustlink.sms" {
                if action == "thread"
                    && let Some(tid) = body.get("thread_id").and_then(serde_json::Value::as_str)
                {
                    let matches_active = ctx
                        .sms_state
                        .lock()
                        .is_ok_and(|s| s.active_thread_id == tid);
                    if matches_active {
                        ctx.load_sms_thread(tid, false);
                    }
                    return;
                }
                if action == "sent" {
                    let ok = body
                        .get("ok")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    if !ok {
                        let err = body
                            .get("error")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("Failed to send SMS on phone");
                        ctx.set_notice(err.to_owned(), true);
                    }
                    return;
                }
            }
            if capability.as_str() == "rustlink.notifications" {
                if action == "posted"
                    && let Ok(notif) = serde_json::from_value::<PhoneNotification>(body.clone())
                {
                    ctx.rt.spawn(async move {
                        desktop_notify::show_desktop_notification(&notif).await;
                    });
                } else if action == "removed"
                    && let Some(id) = body.get("id").and_then(serde_json::Value::as_str)
                {
                    desktop_notify::forget_notification(id);
                }
            }
            ctx.refresh_throttled();
        }
        LinkEvent::PairingRequested { .. }
        | LinkEvent::PairingCompleted { .. }
        | LinkEvent::DeviceConnected { .. }
        | LinkEvent::DeviceDisconnected { .. }
        | LinkEvent::DeviceUnpaired { .. } => {
            ctx.refresh();
        }
        LinkEvent::DeviceDiscovered { .. }
        | LinkEvent::PingReceived { .. }
        | LinkEvent::PongReceived { .. }
        | LinkEvent::BluetoothDeviceUpdated { .. }
        | LinkEvent::BluetoothDeviceRemoved { .. } => {
            ctx.refresh_throttled();
        }
    }
}

fn set_notice_on_ui(weak: Weak<MainWindow>, text: String, is_error: bool) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = weak.upgrade() {
            win.set_notice_text(text.into());
            win.set_notice_is_error(is_error);
        }
    });
}

fn set_linking_state_on_ui(weak: Weak<MainWindow>, is_linking: bool, address: String) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = weak.upgrade() {
            win.set_is_linking(is_linking);
            win.set_linking_address(address.into());
        }
    });
}

fn init_logging() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,rustlinkd=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
