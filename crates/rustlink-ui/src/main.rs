mod backend;
mod desktop_notify;
mod icon_cache;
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
use rustlink_core::{AppPaths, LinkEvent};
use rustlink_ipc::{IpcClient, IpcRequest, IpcResponse};
use rustlink_protocol::{DeviceId, MediaControlAction, MediaState, PhoneNotification};
use rustlinkd::DaemonHandle;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};
use tracing_subscriber::EnvFilter;

use crate::backend::{
    DaemonSnapshot, ensure_local_daemon, fetch_snapshot, format_event_parts, send_ipc,
    summarize_ipc_response,
};
use crate::generated::{EventRow, MainWindow, SplashWindow, Theme};
use crate::view_model::{
    MediaClockAnchor, apply_media_state_direct, apply_snapshot_direct, format_media_clock,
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
    show_all_bt_devices: Arc<AtomicBool>,
    scan_owned_by_ui: Arc<AtomicBool>,
    media_clock: Arc<Mutex<MediaClockAnchor>>,
    last_refresh_at: Arc<Mutex<Option<Instant>>>,
    trailing_refresh_scheduled: Arc<AtomicBool>,
    events: Arc<Mutex<VecDeque<EventRow>>>,
    main_weak: Weak<MainWindow>,
}

impl UiContext {
    fn apply_snapshot(&self, snap: DaemonSnapshot) {
        let weak = self.main_weak.clone();
        let show_all = self.show_all_bt_devices.load(Ordering::Relaxed);
        let media_clock = Arc::clone(&self.media_clock);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = weak.upgrade() {
                apply_snapshot_direct(&win, &snap, show_all, &media_clock);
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

    let media_clock = Arc::new(Mutex::new(MediaClockAnchor::default()));
    let should_auto_scan = initial_snapshot
        .as_ref()
        .is_some_and(|s| s.linked_phone.is_none() && s.bt_status.is_some());

    main_win.set_embedded_daemon(embedded_daemon);
    main_win.set_local_socket_path(socket_path.display().to_string().into());
    if let Some(snap) = initial_snapshot {
        apply_snapshot_direct(&main_win, &snap, false, &media_clock);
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
        media_clock: Arc::clone(&media_clock),
        last_refresh_at: Arc::new(Mutex::new(None)),
        trailing_refresh_scheduled: Arc::new(AtomicBool::new(false)),
        events: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_EVENT_LOG))),
        main_weak: main_win.as_weak(),
    });

    wire_shell_callbacks(&main_win, &ctx);
    wire_bluetooth_callbacks(&main_win, &ctx);
    spawn_event_subscriber(Arc::clone(&ctx));

    // Advance the live media progress bar & timestamp clock once per second
    // on the UI thread while a track is playing (zero extra Bluetooth/IPC traffic).
    let media_timer = Timer::default();
    let timer_weak = main_win.as_weak();
    media_timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        let Ok(anchor) = media_clock.lock() else {
            return;
        };
        if !anchor.playing || anchor.duration_ms == 0 {
            return;
        }
        let elapsed_ms = u64::try_from(anchor.anchored_at.elapsed().as_millis()).unwrap_or(0);
        let scaled_elapsed = elapsed_ms.saturating_mul(u64::from(anchor.speed_x100)) / 100;
        let current_ms = anchor
            .base_position_ms
            .saturating_add(scaled_elapsed)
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
}

fn wire_media_seek_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_linked_media_seek_ratio(move |ratio| {
        let clamped = f64::from(ratio.clamp(0.0, 1.0));
        let target_ms = c.media_clock.lock().ok().and_then(|mut anchor| {
            if anchor.duration_ms == 0 {
                return None;
            }
            #[allow(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss
            )]
            let pos = ((anchor.duration_ms as f64) * clamped).round() as u64;
            let pos = pos.min(anchor.duration_ms);
            anchor.base_position_ms = pos;
            anchor.anchored_at = Instant::now();
            if let Some(w) = weak.upgrade() {
                w.set_linked_media_progress(progress_ratio(pos, anchor.duration_ms));
                w.set_linked_media_position_text(format_media_clock(pos).into());
            }
            Some(pos)
        });
        if let Some(position_ms) = target_ms {
            c.dispatch_ipc_fire_and_forget(IpcRequest::MediaControl {
                action: MediaControlAction::SeekTo { position_ms },
            });
        }
    });

    let c = Arc::clone(ctx);
    let weak = win.as_weak();
    win.on_linked_media_seek_by_ms(move |delta| {
        let delta_ms = i64::from(delta);
        if let Ok(mut anchor) = c.media_clock.lock()
            && anchor.duration_ms > 0
        {
            let elapsed_ms = if anchor.playing {
                let raw = u64::try_from(anchor.anchored_at.elapsed().as_millis()).unwrap_or(0);
                raw.saturating_mul(u64::from(anchor.speed_x100)) / 100
            } else {
                0
            };
            let current = anchor.base_position_ms.saturating_add(elapsed_ms);
            let next = if delta_ms >= 0 {
                current
                    .saturating_add(delta_ms.unsigned_abs())
                    .min(anchor.duration_ms)
            } else {
                current.saturating_sub(delta_ms.unsigned_abs())
            };
            anchor.base_position_ms = next;
            anchor.anchored_at = Instant::now();
            if let Some(w) = weak.upgrade() {
                w.set_linked_media_progress(progress_ratio(next, anchor.duration_ms));
                w.set_linked_media_position_text(format_media_clock(next).into());
            }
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
                let weak = ctx.main_weak.clone();
                let clock = Arc::clone(&ctx.media_clock);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        apply_media_state_direct(&w, &media, &clock);
                    }
                });
                return;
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
