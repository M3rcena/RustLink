use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rustlink_core::{AppPaths, DaemonConfig, DeviceRecord, FeatureRegistry, LinkEvent};
use rustlink_ipc::{DaemonStatus, IpcClient, IpcRequest, IpcResponse};
use rustlink_protocol::{DeviceId, DeviceType};
use rustlinkd::{DaemonHandle, DaemonRuntime};
use tempfile::TempDir;

#[derive(Debug, Clone)]
pub(crate) struct DaemonSnapshot {
    pub(crate) status: DaemonStatus,
    pub(crate) devices: Vec<DeviceRecord>,
}

/// Optional in-process phone peer spawned from the UI for local pairing and ping tests.
#[derive(Debug)]
pub(crate) struct PhoneSimulator {
    pub(crate) device_id: DeviceId,
    pub(crate) tcp_addr: SocketAddr,
    pub(crate) socket_path: PathBuf,
    handle: Option<DaemonHandle>,
    _temp_dir: TempDir,
}

impl PhoneSimulator {
    pub(crate) async fn start() -> Result<Self, String> {
        let temp_dir = TempDir::new().map_err(|err| format!("tempdir error: {err}"))?;
        let paths = AppPaths::from_root(temp_dir.path());
        let config = DaemonConfig {
            device_name: "Pixel Simulator".to_owned(),
            device_type: DeviceType::Phone,
            listen_addr: IpAddr::from([127, 0, 0, 1]),
            tcp_port: 0,
            discovery_enabled: false,
            bluetooth_enabled: false,
            ..DaemonConfig::default()
        };

        let handle = DaemonRuntime::start(paths, config, FeatureRegistry::with_defaults())
            .await
            .map_err(|err| format!("failed to start phone simulator: {err}"))?;

        Ok(Self {
            device_id: handle.device_id(),
            tcp_addr: handle.tcp_addr(),
            socket_path: handle.socket_path().to_path_buf(),
            handle: Some(handle),
            _temp_dir: temp_dir,
        })
    }

    pub(crate) async fn stop(mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown().await;
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SimulatorSlot {
    inner: Arc<Mutex<Option<PhoneSimulator>>>,
}

impl SimulatorSlot {
    pub(crate) fn store(&self, sim: PhoneSimulator) -> (DeviceId, SocketAddr) {
        let info = (sim.device_id, sim.tcp_addr);
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some(sim);
        }
        info
    }

    pub(crate) fn take(&self) -> Option<PhoneSimulator> {
        self.inner.lock().ok().and_then(|mut guard| guard.take())
    }

    pub(crate) fn device_id(&self) -> Option<DeviceId> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|s| s.device_id))
    }

    pub(crate) fn socket_path(&self) -> Option<PathBuf> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|s| s.socket_path.clone()))
    }
}

/// Ensures a daemon is reachable on `paths.socket_path`, starting an embedded
/// `rustlinkd` if no external daemon is currently running.
pub(crate) async fn ensure_local_daemon(
    paths: AppPaths,
) -> Result<(PathBuf, Option<DaemonHandle>), String> {
    let socket = paths.socket_path.clone();
    if IpcClient::connect(&socket).await.is_ok() {
        return Ok((socket, None));
    }

    paths.ensure_dirs().map_err(|err| err.to_string())?;
    let config =
        DaemonConfig::load_or_create(&paths.config_file()).map_err(|err| err.to_string())?;
    let handle = DaemonRuntime::start(paths, config, FeatureRegistry::with_defaults())
        .await
        .map_err(|err| format!("failed to start embedded rustlinkd: {err}"))?;

    Ok((handle.socket_path().to_path_buf(), Some(handle)))
}

pub(crate) async fn fetch_snapshot(socket_path: &Path) -> Result<DaemonSnapshot, String> {
    let mut client = IpcClient::connect(socket_path)
        .await
        .map_err(|err| format!("IPC connect failed: {err}"))?;

    let status = match client
        .request(&IpcRequest::Status)
        .await
        .map_err(|err| err.to_string())?
    {
        IpcResponse::Status(s) => s,
        IpcResponse::Error { message, .. } => return Err(message),
        other => return Err(format!("unexpected status reply: {other:?}")),
    };

    let devices = match client
        .request(&IpcRequest::ListDevices)
        .await
        .map_err(|err| err.to_string())?
    {
        IpcResponse::Devices(list) => list,
        IpcResponse::Error { message, .. } => return Err(message),
        other => return Err(format!("unexpected devices reply: {other:?}")),
    };

    Ok(DaemonSnapshot { status, devices })
}

pub(crate) async fn send_ipc(socket_path: &Path, req: IpcRequest) -> Result<IpcResponse, String> {
    let mut client = IpcClient::connect(socket_path)
        .await
        .map_err(|err| format!("IPC connect failed: {err}"))?;
    let resp = client.request(&req).await.map_err(|err| err.to_string())?;
    if let IpcResponse::Error { code, message } = resp {
        return Err(format!("[{code}] {message}"));
    }
    Ok(resp)
}

pub(crate) fn summarize_ipc_response(resp: &IpcResponse) -> String {
    match resp {
        IpcResponse::Connected { name, trusted, .. } => {
            let state = if *trusted { "paired" } else { "unpaired" };
            format!("Connected to {name} [{state}]")
        }
        IpcResponse::PairingStarted { pairing_code, .. } => {
            format!("Pairing requested — verify 6-digit SAS code: {pairing_code}")
        }
        IpcResponse::Pong {
            rtt_ms, message, ..
        } => {
            let suffix = message
                .as_deref()
                .map_or_else(String::new, |m| format!(" — \"{m}\""));
            format!("Pong received in {rtt_ms}ms{suffix}")
        }
        IpcResponse::Ok { message } => message.clone(),
        IpcResponse::Error { code, message } => format!("[{code}] {message}"),
        other => format!("{other:?}"),
    }
}

pub(crate) fn format_event_parts(event: &LinkEvent) -> (&'static str, &'static str, String) {
    match event {
        LinkEvent::DeviceDiscovered {
            name,
            device_type,
            address,
            ..
        } => (
            "DISCOVER",
            "info",
            format!("Discovered {name} ({device_type}) at {address}"),
        ),
        LinkEvent::DeviceConnected {
            name,
            transport,
            trusted,
            ..
        } => (
            "CONNECT",
            if *trusted { "success" } else { "info" },
            format!(
                "Connected to {name} ({transport}) [{}]",
                if *trusted { "paired" } else { "unpaired" }
            ),
        ),
        LinkEvent::DeviceDisconnected { device_id, reason } => (
            "OFFLINE",
            "warning",
            format!(
                "Disconnected {device_id} ({})",
                reason.as_deref().unwrap_or("closed")
            ),
        ),
        LinkEvent::PairingRequested {
            name,
            pairing_code,
            incoming,
            ..
        } => (
            "PAIR",
            "warning",
            format!(
                "{} pairing request with {name} — SAS code {pairing_code}",
                if *incoming { "Incoming" } else { "Outgoing" }
            ),
        ),
        LinkEvent::PairingCompleted { name, accepted, .. } => (
            "PAIR",
            if *accepted { "success" } else { "error" },
            if *accepted {
                format!("Pairing accepted and pinned for {name}")
            } else {
                format!("Pairing rejected with {name}")
            },
        ),
        LinkEvent::DeviceUnpaired { device_id } => (
            "UNPAIR",
            "warning",
            format!("Revoked trust for {device_id}"),
        ),
        LinkEvent::PingReceived {
            device_id, message, ..
        } => (
            "PING",
            "info",
            format!(
                "Ping received from {device_id}{}",
                opt_quote(message.as_deref())
            ),
        ),
        LinkEvent::PongReceived {
            device_id,
            rtt_ms,
            message,
            ..
        } => (
            "PONG",
            "success",
            format!(
                "Pong from {device_id} ({}ms){}",
                rtt_ms.map_or_else(|| "?".to_owned(), |v| v.to_string()),
                opt_quote(message.as_deref()),
            ),
        ),
        LinkEvent::FeatureEvent {
            device_id,
            capability,
            action,
            body,
        } => (
            "PLUGIN",
            "info",
            format!("{capability}:{action} from {device_id} -> {body}"),
        ),
        LinkEvent::BluetoothDeviceUpdated { .. } | LinkEvent::BluetoothDeviceRemoved { .. } => {
            format_bt_event_parts(event)
        }
    }
}

fn opt_quote(msg: Option<&str>) -> String {
    msg.map_or_else(String::new, |m| format!(": \"{m}\""))
}

fn format_bt_event_parts(event: &LinkEvent) -> (&'static str, &'static str, String) {
    match event {
        LinkEvent::BluetoothDeviceUpdated {
            address,
            name,
            connected,
            battery_percent,
            rssi,
            ..
        } => {
            let state = if *connected { "connected" } else { "seen" };
            let batt = battery_percent.map_or_else(String::new, |b| format!(" · {b}%"));
            let sig = rssi.map_or_else(String::new, |r| format!(" · {r} dBm"));
            (
                "BT",
                if *connected { "success" } else { "info" },
                format!("{name} ({address}) [{state}]{batt}{sig}"),
            )
        }
        LinkEvent::BluetoothDeviceRemoved { address } => (
            "BT",
            "warning",
            format!("Removed Bluetooth device {address}"),
        ),
        _ => ("BT", "info", String::new()),
    }
}
