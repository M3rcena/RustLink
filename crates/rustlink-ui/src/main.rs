mod backend;
mod desktop_notify;
mod icon_cache;
mod qr;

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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::Parser;
use rustlink_bluetooth::{
    BtAddress, BtDeviceInfo, BtMediaCommand, BtProfileCapability, RUSTLINK_BT_SERVICE_UUID,
};
use rustlink_core::{AppPaths, DeviceRecord, LinkEvent, PairingState, PeerNotification};
use rustlink_ipc::{IpcClient, IpcRequest, IpcResponse, LinkedPhoneInfo, PeerTelemetryInfo};
use rustlink_protocol::{
    CallDirection, CallLogEntry, DeviceId, MediaState, PhoneNotification, SmsThread,
};
use rustlinkd::DaemonHandle;
use slint::{ComponentHandle, Image, ModelRc, Timer, TimerMode, VecModel, Weak};
use tracing_subscriber::EnvFilter;

use crate::backend::{
    DaemonSnapshot, ensure_local_daemon, fetch_snapshot, format_event_parts, send_ipc,
    summarize_ipc_response,
};
use crate::generated::{
    BtCandidateRow, CallPreviewRow, EventRow, FeatureRow, MainWindow, MessagePreviewRow,
    NotificationRow, SplashWindow, Theme,
};
use crate::icon_cache::SlintIconCache;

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

#[derive(Debug, Clone)]
struct MediaClockAnchor {
    base_position_ms: u64,
    duration_ms: u64,
    anchored_at: Instant,
    playing: bool,
}

impl Default for MediaClockAnchor {
    fn default() -> Self {
        Self {
            base_position_ms: 0,
            duration_ms: 0,
            anchored_at: Instant::now(),
            playing: false,
        }
    }
}

struct UiContext {
    rt: tokio::runtime::Handle,
    socket_path: PathBuf,
    show_all_bt_devices: Arc<AtomicBool>,
    scan_owned_by_ui: Arc<AtomicBool>,
    last_qr_uri: Arc<Mutex<String>>,
    icon_cache: Arc<Mutex<SlintIconCache>>,
    media_clock: Arc<Mutex<MediaClockAnchor>>,
    last_refresh_at: Arc<Mutex<Option<Instant>>>,
    trailing_refresh_scheduled: Arc<AtomicBool>,
    events: Arc<Mutex<VecDeque<EventRow>>>,
    main_weak: Weak<MainWindow>,
}

impl UiContext {
    fn refresh(&self) {
        if let Ok(mut guard) = self.last_refresh_at.lock() {
            *guard = Some(Instant::now());
        }
        let sock = self.socket_path.clone();
        let show_all = self.show_all_bt_devices.load(Ordering::Relaxed);
        let qr_cache = Arc::clone(&self.last_qr_uri);
        let icon_cache = Arc::clone(&self.icon_cache);
        let media_clock = Arc::clone(&self.media_clock);
        let weak = self.main_weak.clone();
        self.rt.spawn(async move {
            match fetch_snapshot(&sock).await {
                Ok(snap) => {
                    apply_snapshot_on_ui(weak, snap, show_all, qr_cache, icon_cache, media_clock);
                }
                Err(err) => set_notice_on_ui(weak, err, true),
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

    fn start_bt_discovery(&self) {
        let sock = self.socket_path.clone();
        let scan_flag = Arc::clone(&self.scan_owned_by_ui);
        let show_all = self.show_all_bt_devices.load(Ordering::Relaxed);
        let qr_cache = Arc::clone(&self.last_qr_uri);
        let icon_cache = Arc::clone(&self.icon_cache);
        let media_clock = Arc::clone(&self.media_clock);
        let weak = self.main_weak.clone();
        self.rt.spawn(async move {
            match send_ipc(&sock, IpcRequest::BtScan { enabled: true }).await {
                Ok(_) => {
                    scan_flag.store(true, Ordering::Relaxed);
                    if let Ok(snap) = fetch_snapshot(&sock).await {
                        apply_snapshot_on_ui(
                            weak,
                            snap,
                            show_all,
                            qr_cache,
                            icon_cache,
                            media_clock,
                        );
                    }
                }
                Err(err) => set_notice_on_ui(weak, err, true),
            }
        });
    }

    fn dispatch_ipc(&self, req: IpcRequest, silent_ok: bool) {
        let sock = self.socket_path.clone();
        let show_all = self.show_all_bt_devices.load(Ordering::Relaxed);
        let qr_cache = Arc::clone(&self.last_qr_uri);
        let icon_cache = Arc::clone(&self.icon_cache);
        let media_clock = Arc::clone(&self.media_clock);
        let weak = self.main_weak.clone();
        self.rt.spawn(async move {
            match send_ipc(&sock, req).await {
                Ok(resp) => {
                    if !silent_ok {
                        set_notice_on_ui(weak.clone(), summarize_ipc_response(&resp), false);
                    }
                    if let Ok(snap) = fetch_snapshot(&sock).await {
                        apply_snapshot_on_ui(
                            weak,
                            snap,
                            show_all,
                            qr_cache,
                            icon_cache,
                            media_clock,
                        );
                    }
                }
                Err(err) => set_notice_on_ui(weak, err, true),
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

    let boot = run_startup_splash(&rt, paths);
    let socket_path = boot.socket_path;
    let embedded_handle = boot.embedded_handle;
    let scan_owned_by_ui = Arc::new(AtomicBool::new(false));

    let exit_code = run_main_window(
        rt.handle().clone(),
        socket_path.clone(),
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

    let last_qr_uri = Arc::new(Mutex::new(String::new()));
    let icon_cache = Arc::new(Mutex::new(SlintIconCache::default()));
    let media_clock = Arc::new(Mutex::new(MediaClockAnchor::default()));
    let should_auto_scan = initial_snapshot
        .as_ref()
        .is_some_and(|s| s.linked_phone.is_none() && s.bt_status.is_some());

    main_win.set_embedded_daemon(embedded_daemon);
    main_win.set_local_socket_path(socket_path.display().to_string().into());
    if let Some(snap) = initial_snapshot {
        apply_snapshot_direct(
            &main_win,
            &snap,
            false,
            &last_qr_uri,
            &icon_cache,
            &media_clock,
        );
    }
    if let Some(err) = initial_error {
        main_win.set_notice_text(err.into());
        main_win.set_notice_is_error(true);
    }

    let ctx = Arc::new(UiContext {
        rt,
        socket_path,
        show_all_bt_devices: Arc::new(AtomicBool::new(false)),
        scan_owned_by_ui,
        last_qr_uri,
        icon_cache,
        media_clock: Arc::clone(&media_clock),
        last_refresh_at: Arc::new(Mutex::new(None)),
        trailing_refresh_scheduled: Arc::new(AtomicBool::new(false)),
        events: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_EVENT_LOG))),
        main_weak: main_win.as_weak(),
    });

    wire_shell_callbacks(&main_win, &ctx);
    wire_bluetooth_callbacks(&main_win, &ctx);
    spawn_event_subscriber(Arc::clone(&ctx));

    // Smoothly advance the live media progress bar & timestamp clock on the UI
    // thread while a track is playing (zero extra Bluetooth/IPC traffic).
    let media_timer = Timer::default();
    let timer_weak = main_win.as_weak();
    let timer_clock = Arc::clone(&media_clock);
    media_timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
        let Ok(anchor) = timer_clock.lock() else {
            return;
        };
        if !anchor.playing || anchor.duration_ms == 0 {
            return;
        }
        let elapsed_ms = u64::try_from(anchor.anchored_at.elapsed().as_millis()).unwrap_or(0);
        let current_ms = anchor
            .base_position_ms
            .saturating_add(elapsed_ms)
            .min(anchor.duration_ms);
        let ratio = progress_ratio(current_ms, anchor.duration_ms);
        if let Some(w) = timer_weak.upgrade() {
            w.set_linked_media_progress(ratio);
            w.set_linked_media_position_text(format_media_clock(current_ms).into());
            w.set_linked_media_duration_text(format_media_clock(anchor.duration_ms).into());
        }
    });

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
            set_notice_on_ui(
                c.main_weak.clone(),
                format!("Invalid Bluetooth address: {raw_addr}"),
                true,
            );
            return;
        };

        let sock = c.socket_path.clone();
        let show_all = c.show_all_bt_devices.load(Ordering::Relaxed);
        let qr_cache = Arc::clone(&c.last_qr_uri);
        let icon_cache = Arc::clone(&c.icon_cache);
        let media_clock = Arc::clone(&c.media_clock);
        let scan_flag = Arc::clone(&c.scan_owned_by_ui);
        let weak = c.main_weak.clone();

        set_linking_state_on_ui(weak.clone(), true, address.to_string());
        set_notice_on_ui(
            weak.clone(),
            format!("Linking {address} via Bluetooth..."),
            false,
        );

        c.rt.spawn(async move {
            match send_ipc(&sock, IpcRequest::BtLinkPhone { address }).await {
                Ok(resp) => {
                    scan_flag.store(false, Ordering::Relaxed);
                    set_linking_state_on_ui(weak.clone(), false, String::new());
                    set_notice_on_ui(weak.clone(), summarize_ipc_response(&resp), false);
                    if let Ok(snap) = fetch_snapshot(&sock).await {
                        apply_snapshot_on_ui(
                            weak.clone(),
                            snap,
                            show_all,
                            qr_cache,
                            icon_cache,
                            media_clock,
                        );
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak.upgrade() {
                                w.set_active_tab(0);
                            }
                        });
                    }
                }
                Err(err) => {
                    set_linking_state_on_ui(weak.clone(), false, String::new());
                    set_notice_on_ui(weak, err, true);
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
            set_notice_on_ui(
                c.main_weak.clone(),
                format!("Connecting to {addr}..."),
                false,
            );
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
        let sock = c.socket_path.clone();
        let show_all = c.show_all_bt_devices.load(Ordering::Relaxed);
        let qr_cache = Arc::clone(&c.last_qr_uri);
        let icon_cache = Arc::clone(&c.icon_cache);
        let media_clock = Arc::clone(&c.media_clock);
        let weak = c.main_weak.clone();
        let c_inner = Arc::clone(&c);
        c.rt.spawn(async move {
            match send_ipc(&sock, IpcRequest::BtUnlinkPhone).await {
                Ok(_) => {
                    set_notice_on_ui(
                        weak.clone(),
                        "Select a phone to link with RustLink.".to_owned(),
                        false,
                    );
                    if let Ok(snap) = fetch_snapshot(&sock).await {
                        apply_snapshot_on_ui(
                            weak,
                            snap,
                            show_all,
                            qr_cache,
                            icon_cache,
                            media_clock,
                        );
                    }
                    c_inner.start_bt_discovery();
                }
                Err(err) => set_notice_on_ui(weak, err, true),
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
        c.dispatch_ipc(IpcRequest::MediaCommand { command }, true);
    });
    let c = Arc::clone(ctx);
    win.on_dismiss_notification(move |id| {
        c.dispatch_ipc(IpcRequest::DismissNotification { id: id.to_string() }, true);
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
            if capability.as_str() == "rustlink.notifications"
                && action == "posted"
                && let Ok(notif) = serde_json::from_value::<PhoneNotification>(body.clone())
            {
                ctx.rt.spawn(async move {
                    desktop_notify::show_desktop_notification(&notif).await;
                });
            }
            ctx.refresh();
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

fn apply_snapshot_on_ui(
    weak: Weak<MainWindow>,
    snap: DaemonSnapshot,
    show_all_bt_devices: bool,
    last_qr_uri: Arc<Mutex<String>>,
    icon_cache: Arc<Mutex<SlintIconCache>>,
    media_clock: Arc<Mutex<MediaClockAnchor>>,
) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = weak.upgrade() {
            apply_snapshot_direct(
                &win,
                &snap,
                show_all_bt_devices,
                &last_qr_uri,
                &icon_cache,
                &media_clock,
            );
        }
    });
}

fn apply_snapshot_direct(
    win: &MainWindow,
    snap: &DaemonSnapshot,
    show_all_bt_devices: bool,
    last_qr_uri: &Arc<Mutex<String>>,
    icon_cache: &Arc<Mutex<SlintIconCache>>,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
) {
    let st = &snap.status;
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

    apply_bt_adapter_and_qr(win, snap, last_qr_uri);
    apply_bt_candidates(win, &snap.bt_devices, show_all_bt_devices);
    apply_linked_phone(
        win,
        snap.linked_phone.as_ref(),
        snap.peer_telemetry.as_ref(),
        snap.peer_media.as_ref(),
        st.connected_peers > 0,
        icon_cache,
        media_clock,
    );
    apply_notifications(win, &snap.notifications, icon_cache);
    apply_calls(win, &snap.calls);
    apply_messages(win, &snap.messages);
    apply_pending_pairing(win, &snap.devices);
}

fn apply_bt_adapter_and_qr(
    win: &MainWindow,
    snap: &DaemonSnapshot,
    last_qr_uri: &Arc<Mutex<String>>,
) {
    let st = &snap.status;
    if let Some(bt) = &snap.bt_status {
        win.set_bt_available(bt.adapter.powered);
        win.set_bt_scanning(bt.adapter.discovering);
        win.set_bt_adapter_name(bt.adapter.alias.as_str().into());
        win.set_bt_adapter_address(bt.adapter.address.as_str().into());
        win.set_bt_service_uuid(bt.service_uuid.as_str().into());

        let uri = qr::build_pairing_uri(
            &bt.adapter.address,
            &st.device_name,
            &bt.service_uuid,
            &st.device_id.to_string(),
            &st.fingerprint.to_hex(),
        );
        update_qr_if_changed(win, &uri, last_qr_uri);
    } else {
        win.set_bt_available(false);
        win.set_bt_scanning(false);
        win.set_bt_adapter_name("Bluetooth Unavailable".into());
        win.set_bt_adapter_address(String::new().into());
        win.set_bt_service_uuid(RUSTLINK_BT_SERVICE_UUID.into());

        let uri = qr::build_pairing_uri(
            "unavailable",
            &st.device_name,
            RUSTLINK_BT_SERVICE_UUID,
            &st.device_id.to_string(),
            &st.fingerprint.to_hex(),
        );
        update_qr_if_changed(win, &uri, last_qr_uri);
    }
}

fn update_qr_if_changed(win: &MainWindow, uri: &str, last_qr_uri: &Arc<Mutex<String>>) {
    let needs_render = last_qr_uri
        .lock()
        .map_or(true, |guard| guard.as_str() != uri);
    if !needs_render {
        return;
    }

    if let Some(image) = qr::render_pairing_qr(uri) {
        win.set_qr_image(image);
        win.set_has_qr_image(true);
        if let Ok(mut guard) = last_qr_uri.lock() {
            uri.clone_into(&mut guard);
        }
    }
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
    icon_cache: &Arc<Mutex<SlintIconCache>>,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
) {
    let Some(info) = linked else {
        win.set_is_phone_linked(false);
        win.set_linked_phone_name(String::new().into());
        win.set_linked_phone_address(String::new().into());
        win.set_linked_phone_connected(false);
        win.set_linked_battery_exact(false);
        win.set_linked_battery_charging(false);
        clear_linked_media(win, media_clock);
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

        apply_linked_media(
            win,
            peer_media,
            live.media.as_ref(),
            icon_cache,
            media_clock,
        );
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
        apply_linked_media(win, peer_media, None, icon_cache, media_clock);
        apply_linked_profiles(win, &[]);
    }
}

fn apply_notifications(
    win: &MainWindow,
    items: &[PeerNotification],
    icon_cache: &Arc<Mutex<SlintIconCache>>,
) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

    let mut cache_guard = icon_cache.lock().ok();

    let rows: Vec<NotificationRow> = items
        .iter()
        .map(|entry| {
            let n = &entry.notification;
            let time_text = format_relative_time(now_ms, n.timestamp_ms);
            let decoded_icon = n.app_icon_png.as_deref().and_then(|b64| {
                let key = if n.package_name.is_empty() {
                    b64
                } else {
                    n.package_name.as_str()
                };
                cache_guard
                    .as_mut()
                    .and_then(|cache| cache.image_for(key, b64))
            });

            NotificationRow {
                id: n.id.as_str().into(),
                source: n.app_name.as_str().into(),
                title: n.title.as_str().into(),
                body: n.body.as_str().into(),
                time_text: time_text.into(),
                dismissable: n.dismissable,
                has_icon: decoded_icon.is_some(),
                icon: decoded_icon.unwrap_or_else(Image::default),
                is_locked: n.is_locked,
            }
        })
        .collect();

    win.set_notifications(ModelRc::new(VecModel::from(rows)));
}

fn apply_calls(win: &MainWindow, items: &[CallLogEntry]) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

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

    let preview_rows: Vec<CallPreviewRow> = all_rows.iter().take(3).cloned().collect();
    win.set_call_previews(ModelRc::new(VecModel::from(preview_rows)));
    win.set_all_calls(ModelRc::new(VecModel::from(all_rows)));
}

fn apply_messages(win: &MainWindow, items: &[SmsThread]) {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

    let all_rows: Vec<MessagePreviewRow> = items
        .iter()
        .map(|m| MessagePreviewRow {
            sender: m.contact_name.as_str().into(),
            snippet: m.snippet.as_str().into(),
            time_text: format_relative_time(now_ms, m.timestamp_ms).into(),
        })
        .collect();

    let preview_rows: Vec<MessagePreviewRow> = all_rows.iter().take(3).cloned().collect();
    win.set_message_previews(ModelRc::new(VecModel::from(preview_rows)));
    win.set_all_messages(ModelRc::new(VecModel::from(all_rows)));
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

fn clear_linked_media(win: &MainWindow, media_clock: &Arc<Mutex<MediaClockAnchor>>) {
    if let Ok(mut anchor) = media_clock.lock() {
        *anchor = MediaClockAnchor::default();
    }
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
}

fn progress_ratio(position_ms: u64, duration_ms: u64) -> f32 {
    if duration_ms == 0 {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let ratio = (position_ms as f64 / duration_ms as f64).clamp(0.0, 1.0);
    #[allow(clippy::cast_possible_truncation)]
    let ratio_f32 = ratio as f32;
    ratio_f32
}

fn format_media_clock(ms: u64) -> String {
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

fn apply_companion_media(
    win: &MainWindow,
    pm: &MediaState,
    icon_cache: &Arc<Mutex<SlintIconCache>>,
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
    let decoded_art = pm.artwork_png.as_deref().and_then(|b64| {
        let key = format!("media:{}|{}|{}", pm.app_name, pm.title, b64.len());
        icon_cache
            .lock()
            .ok()
            .and_then(|mut cache| cache.image_for(&key, b64))
    });
    let is_playing = status == "playing";
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let live_pos = if is_playing && pm.timestamp_ms > 0 && now_ms > pm.timestamp_ms {
        let delta = now_ms.saturating_sub(pm.timestamp_ms);
        let advanced = pm.position_ms.saturating_add(delta);
        if pm.duration_ms > 0 {
            advanced.min(pm.duration_ms)
        } else {
            advanced
        }
    } else {
        pm.position_ms
    };

    if let Ok(mut anchor) = media_clock.lock() {
        *anchor = MediaClockAnchor {
            base_position_ms: live_pos,
            duration_ms: pm.duration_ms,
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
    win.set_linked_has_media_artwork(decoded_art.is_some());
    win.set_linked_media_artwork(decoded_art.unwrap_or_default());
    win.set_linked_media_progress(progress);
    win.set_linked_media_position_text(pos_text.into());
    win.set_linked_media_duration_text(dur_text.into());
}

fn apply_linked_media(
    win: &MainWindow,
    peer_media: Option<&MediaState>,
    bt_media: Option<&rustlink_bluetooth::BtMediaInfo>,
    icon_cache: &Arc<Mutex<SlintIconCache>>,
    media_clock: &Arc<Mutex<MediaClockAnchor>>,
) {
    // Prefer companion MediaSession telemetry (captures phone speaker, earbuds,
    // and Bluetooth audio), falling back to BlueZ AVRCP when companion media is absent.
    if let Some(pm) = peer_media {
        if pm.is_active() {
            apply_companion_media(win, pm, icon_cache, media_clock);
            return;
        }
        // If the companion explicitly reported idle/stopped, clear stale media unless AVRCP is playing.
        if bt_media.and_then(|b| b.status.as_deref()) != Some("playing") {
            clear_linked_media(win, media_clock);
            return;
        }
    }

    if let Some(m) = bt_media {
        let status = m.status.as_deref().unwrap_or("stopped");
        let title = clean_media_field(m.title.as_deref());
        let is_active_playback = status == "playing" || status == "paused";
        if !is_active_playback && title.is_empty() {
            clear_linked_media(win, media_clock);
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
    } else {
        clear_linked_media(win, media_clock);
    }
}

fn apply_linked_profiles(win: &MainWindow, profiles: &[BtProfileCapability]) {
    let has = |cap: BtProfileCapability| profiles.contains(&cap);
    win.set_linked_has_hfp(has(BtProfileCapability::HandsFree));
    win.set_linked_has_pbap(has(BtProfileCapability::PhonebookAccess));
    win.set_linked_has_map(has(BtProfileCapability::MessageAccess));
    win.set_linked_has_opp(has(BtProfileCapability::ObjectPush));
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
