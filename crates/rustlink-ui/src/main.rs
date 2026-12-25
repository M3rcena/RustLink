mod backend;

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
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clap::Parser;
use rustlink_core::{AppPaths, DeviceRecord, DeviceStatus, PairingState};
use rustlink_ipc::{IpcClient, IpcRequest, IpcResponse};
use rustlink_protocol::DeviceId;
use rustlinkd::DaemonHandle;
use slint::{ComponentHandle, ModelRc, VecModel, Weak};
use tracing_subscriber::EnvFilter;

use crate::backend::{
    DaemonSnapshot, PhoneSimulator, SimulatorSlot, ensure_local_daemon, fetch_snapshot,
    format_event_parts, send_ipc, summarize_ipc_response,
};
use crate::generated::{DeviceRow, EventRow, FeatureRow, MainWindow, SplashWindow, Theme};

const MAX_EVENT_LOG: usize = 120;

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
    simulator: SimulatorSlot,
    events: Arc<Mutex<VecDeque<EventRow>>>,
    main_weak: Weak<MainWindow>,
}

impl UiContext {
    fn refresh(&self) {
        let sock = self.socket_path.clone();
        let sim = self.simulator.clone();
        let weak = self.main_weak.clone();
        self.rt.spawn(async move {
            match fetch_snapshot(&sock).await {
                Ok(snap) => apply_snapshot_on_ui(weak, snap, sim.device_id()),
                Err(err) => set_notice_on_ui(weak, err, true),
            }
        });
    }

    fn dispatch_ipc(&self, req: IpcRequest) {
        let sock = self.socket_path.clone();
        let sim = self.simulator.clone();
        let weak = self.main_weak.clone();
        self.rt.spawn(async move {
            match send_ipc(&sock, req).await {
                Ok(resp) => {
                    set_notice_on_ui(weak.clone(), summarize_ipc_response(&resp), false);
                    if let Ok(snap) = fetch_snapshot(&sock).await {
                        apply_snapshot_on_ui(weak, snap, sim.device_id());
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
    let simulator = SimulatorSlot::default();

    let exit_code = run_main_window(
        rt.handle().clone(),
        socket_path,
        embedded_handle.is_some(),
        boot.initial_snapshot,
        boot.error,
        simulator.clone(),
    );

    // Ensure background simulated peer and embedded daemon shut down cleanly.
    rt.block_on(async {
        if let Some(sim) = simulator.take() {
            sim.stop().await;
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
        // Fallback if splash window cannot be created.
        let boot = rt.block_on(boot_daemon_direct(paths));
        return boot;
    };

    splash.set_version_text(format!("v{}", env!("CARGO_PKG_VERSION")).into());
    splash.set_status_text("Loading Ed25519 identity...".into());
    splash.set_progress(0.15);

    let splash_weak = splash.as_weak();
    let slot_clone = Arc::clone(&result_slot);

    rt.spawn(async move {
        tokio::time::sleep(Duration::from_millis(260)).await;
        update_splash(
            &splash_weak,
            0.40,
            "Starting post-quantum TLS 1.3 daemon...",
        );

        let boot = match ensure_local_daemon(paths).await {
            Ok((sock, handle)) => {
                tokio::time::sleep(Duration::from_millis(240)).await;
                update_splash(&splash_weak, 0.75, "Connecting local Unix IPC...");

                let snap = fetch_snapshot(&sock).await;
                tokio::time::sleep(Duration::from_millis(260)).await;
                update_splash(&splash_weak, 1.0, "Ready");
                tokio::time::sleep(Duration::from_millis(220)).await;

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
                tokio::time::sleep(Duration::from_millis(350)).await;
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
    simulator: SimulatorSlot,
) -> ExitCode {
    let main_win = match MainWindow::new() {
        Ok(w) => w,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "error: failed to create window: {err}");
            return ExitCode::FAILURE;
        }
    };

    main_win.set_embedded_daemon(embedded_daemon);
    main_win.set_local_socket_path(socket_path.display().to_string().into());
    if let Some(snap) = initial_snapshot {
        apply_snapshot_direct(&main_win, &snap, simulator.device_id());
    }
    if let Some(err) = initial_error {
        main_win.set_notice_text(err.into());
        main_win.set_notice_is_error(true);
    }

    let ctx = Arc::new(UiContext {
        rt,
        socket_path,
        simulator,
        events: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_EVENT_LOG))),
        main_weak: main_win.as_weak(),
    });

    wire_theme_and_shell_callbacks(&main_win, &ctx);
    wire_device_callbacks(&main_win, &ctx);
    wire_simulator_callbacks(&main_win, &ctx);
    spawn_event_subscriber(Arc::clone(&ctx));

    match main_win.run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(io::stderr().lock(), "error: UI exited with error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn wire_theme_and_shell_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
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

    let weak = win.as_weak();
    win.on_replay_welcome(move || {
        if let Some(w) = weak.upgrade() {
            w.set_is_entered(false);
        }
    });
}

fn wire_device_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    win.on_connect_peer(move |raw| match raw.trim().parse::<SocketAddr>() {
        Ok(address) => c.dispatch_ipc(IpcRequest::Connect { address }),
        Err(_) => set_notice_on_ui(
            c.main_weak.clone(),
            "Enter a valid peer address in host:port format (e.g. 127.0.0.1:17162)".to_owned(),
            true,
        ),
    });

    let c = Arc::clone(ctx);
    win.on_pair_device(move |raw| {
        if let Ok(device_id) = DeviceId::from_str(&raw) {
            c.dispatch_ipc(IpcRequest::Pair { device_id });
        }
    });

    let c = Arc::clone(ctx);
    win.on_accept_pair(move |raw| {
        if let Ok(device_id) = DeviceId::from_str(&raw) {
            c.dispatch_ipc(IpcRequest::AcceptPair { device_id });
        }
    });

    let c = Arc::clone(ctx);
    win.on_reject_pair(move |raw| {
        if let Ok(device_id) = DeviceId::from_str(&raw) {
            c.dispatch_ipc(IpcRequest::RejectPair {
                device_id,
                reason: Some("declined in UI".to_owned()),
            });
        }
    });

    let c = Arc::clone(ctx);
    win.on_unpair_device(move |raw| {
        if let Ok(device_id) = DeviceId::from_str(&raw) {
            c.dispatch_ipc(IpcRequest::Unpair { device_id });
        }
    });

    let c = Arc::clone(ctx);
    win.on_ping_device(move |raw, msg| {
        if let Ok(device_id) = DeviceId::from_str(&raw) {
            let trimmed = msg.trim();
            let message = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            };
            c.dispatch_ipc(IpcRequest::Ping { device_id, message });
        }
    });
}

fn wire_simulator_callbacks(win: &MainWindow, ctx: &Arc<UiContext>) {
    let c = Arc::clone(ctx);
    win.on_start_simulator(move || {
        if c.simulator.device_id().is_some() {
            return;
        }
        let rt = c.rt.clone();
        let c = Arc::clone(&c);
        rt.spawn(async move {
            match PhoneSimulator::start().await {
                Ok(sim) => {
                    let (_sim_id, addr) = c.simulator.store(sim);
                    let port_str = addr.port().to_string();
                    let addr_str = addr.to_string();
                    let weak = c.main_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            w.set_simulator_running(true);
                            w.set_simulator_port_text(port_str.into());
                            w.set_connect_address_input(addr_str.into());
                        }
                    });
                    c.dispatch_ipc(IpcRequest::Connect { address: addr });
                }
                Err(err) => set_notice_on_ui(c.main_weak.clone(), err, true),
            }
        });
    });

    let c = Arc::clone(ctx);
    win.on_stop_simulator(move || {
        let rt = c.rt.clone();
        let c = Arc::clone(&c);
        rt.spawn(async move {
            if let Some(sim) = c.simulator.take() {
                sim.stop().await;
            }
            let weak = c.main_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = weak.upgrade() {
                    w.set_simulator_running(false);
                    w.set_simulator_port_text(String::new().into());
                }
            });
            set_notice_on_ui(
                c.main_weak.clone(),
                "Phone simulator stopped.".to_owned(),
                false,
            );
            c.refresh();
        });
    });

    let c = Arc::clone(ctx);
    win.on_simulator_accept_desktop(move || {
        let Some(sim_sock) = c.simulator.socket_path() else {
            set_notice_on_ui(
                c.main_weak.clone(),
                "Phone simulator is not running.".to_owned(),
                true,
            );
            return;
        };
        let rt = c.rt.clone();
        let c = Arc::clone(&c);
        rt.spawn(async move {
            let Ok(snap) = fetch_snapshot(&c.socket_path).await else {
                return;
            };
            let local_id = snap.status.device_id;
            match send_ipc(
                &sim_sock,
                IpcRequest::AcceptPair {
                    device_id: local_id,
                },
            )
            .await
            {
                Ok(resp) => {
                    set_notice_on_ui(c.main_weak.clone(), summarize_ipc_response(&resp), false);
                    c.refresh();
                }
                Err(err) => set_notice_on_ui(c.main_weak.clone(), err, true),
            }
        });
    });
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

                    ctx.refresh();
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

fn apply_snapshot_on_ui(weak: Weak<MainWindow>, snap: DaemonSnapshot, sim_id: Option<DeviceId>) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(win) = weak.upgrade() {
            apply_snapshot_direct(&win, &snap, sim_id);
        }
    });
}

fn apply_snapshot_direct(win: &MainWindow, snap: &DaemonSnapshot, sim_id: Option<DeviceId>) {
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
    win.set_connected_peers_count(i32::try_from(st.connected_peers).unwrap_or(i32::MAX));
    win.set_trusted_peers_count(i32::try_from(st.trusted_peers).unwrap_or(i32::MAX));

    let dev_rows: Vec<DeviceRow> = snap
        .devices
        .iter()
        .map(|d| device_to_row(d, sim_id))
        .collect();
    win.set_devices(ModelRc::new(VecModel::from(dev_rows)));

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
}

fn device_to_row(dev: &DeviceRecord, sim_id: Option<DeviceId>) -> DeviceRow {
    let status = match dev.status {
        DeviceStatus::Connected => "connected",
        DeviceStatus::Discovered => "discovered",
        DeviceStatus::Offline => "offline",
    };
    let (pairing_state, pairing_code) = match &dev.pairing {
        PairingState::Paired => ("paired", String::new()),
        PairingState::Unpaired => ("unpaired", String::new()),
        PairingState::PendingOutgoing { pairing_code } => ("pending_out", pairing_code.clone()),
        PairingState::PendingIncoming { pairing_code } => ("pending_in", pairing_code.clone()),
    };

    DeviceRow {
        id: dev.device_id.to_string().into(),
        name: dev.name.as_str().into(),
        device_type: dev.device_type.to_string().into(),
        address: dev
            .address
            .map_or_else(|| "no address".to_owned(), |a| a.to_string())
            .into(),
        fingerprint_short: dev
            .fingerprint
            .map_or_else(|| "unknown".to_owned(), |f| f.short_display())
            .into(),
        status: status.into(),
        pairing_state: pairing_state.into(),
        pairing_code: pairing_code.into(),
        rtt_text: dev
            .last_rtt_ms
            .map_or_else(String::new, |ms| format!("  •  {ms}ms"))
            .into(),
        is_simulator: sim_id == Some(dev.device_id),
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

fn init_logging() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,rustlinkd=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
