use std::path::{Path, PathBuf};

use rustlink_bluetooth::BtDeviceInfo;
use rustlink_core::{
    AppPaths, DaemonConfig, DeviceRecord, FeatureRegistry, LinkEvent, PeerNotification,
};
use rustlink_ipc::{
    BtStatusInfo, DaemonStatus, IpcClient, IpcRequest, IpcResponse, LinkedPhoneInfo,
    PeerTelemetryInfo,
};
use rustlink_protocol::{CallLogEntry, MediaState, SimCardInfo, SmsContact, SmsThread};
use rustlinkd::{DaemonHandle, DaemonRuntime};

#[derive(Debug, Clone)]
pub(crate) struct DaemonSnapshot {
    pub(crate) status: DaemonStatus,
    pub(crate) devices: Vec<DeviceRecord>,
    pub(crate) bt_status: Option<BtStatusInfo>,
    pub(crate) bt_devices: Vec<BtDeviceInfo>,
    pub(crate) linked_phone: Option<LinkedPhoneInfo>,
    pub(crate) peer_telemetry: Option<PeerTelemetryInfo>,
    pub(crate) peer_media: Option<MediaState>,
    pub(crate) notifications: Vec<PeerNotification>,
    pub(crate) calls: Vec<CallLogEntry>,
    pub(crate) messages: Vec<SmsThread>,
    pub(crate) contacts: Vec<SmsContact>,
    pub(crate) sims: Vec<SimCardInfo>,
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

    let devices = match client.request(&IpcRequest::ListDevices).await {
        Ok(IpcResponse::Devices(list)) => list,
        _ => Vec::new(),
    };

    // Bluetooth queries tolerate controllers being absent or disabled.
    let bt_status = match client.request(&IpcRequest::BtStatus).await {
        Ok(IpcResponse::BtStatus(info)) => Some(info),
        _ => None,
    };

    let bt_devices = match client.request(&IpcRequest::BtDevices).await {
        Ok(IpcResponse::BtDevices(list)) => list,
        _ => Vec::new(),
    };

    let linked_phone = match client.request(&IpcRequest::BtGetLinkedPhone).await {
        Ok(IpcResponse::BtLinkedPhone(info)) => info,
        _ => None,
    };

    let peer_telemetry = match client.request(&IpcRequest::GetPeerTelemetry).await {
        Ok(IpcResponse::PeerTelemetry(info)) => info,
        _ => None,
    };

    let peer_media = match client.request(&IpcRequest::GetPeerMedia).await {
        Ok(IpcResponse::PeerMedia(info)) => info,
        _ => None,
    };

    let notifications = match client.request(&IpcRequest::ListNotifications).await {
        Ok(IpcResponse::Notifications(list)) => list,
        _ => Vec::new(),
    };

    let calls = match client.request(&IpcRequest::ListCalls).await {
        Ok(IpcResponse::Calls(list)) => list,
        _ => Vec::new(),
    };

    let messages = match client.request(&IpcRequest::ListMessages).await {
        Ok(IpcResponse::Messages(list)) => list,
        _ => Vec::new(),
    };

    let (contacts, sims) = match client.request(&IpcRequest::GetSmsMeta).await {
        Ok(IpcResponse::SmsMeta { contacts, sims }) => (contacts, sims),
        _ => (Vec::new(), Vec::new()),
    };

    Ok(DaemonSnapshot {
        status,
        devices,
        bt_status,
        bt_devices,
        linked_phone,
        peer_telemetry,
        peer_media,
        notifications,
        calls,
        messages,
        contacts,
        sims,
    })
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
        IpcResponse::BtLinkedPhone(Some(info)) => {
            format!("Linked phone: {} ({})", info.name, info.address)
        }
        IpcResponse::BtLinkedPhone(None) => "Phone unlinked.".to_owned(),
        IpcResponse::BtDevice(dev) => {
            let state = if dev.connected {
                "connected"
            } else if dev.paired {
                "paired"
            } else {
                "available"
            };
            format!("{} ({}) — {state}", dev.name, dev.address)
        }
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
        } => format_feature_event_parts(*device_id, capability.as_str(), action, body),
        LinkEvent::BluetoothDeviceUpdated { .. } | LinkEvent::BluetoothDeviceRemoved { .. } => {
            format_bt_event_parts(event)
        }
    }
}

fn format_feature_event_parts(
    device_id: rustlink_protocol::DeviceId,
    capability: &str,
    action: &str,
    body: &serde_json::Value,
) -> (&'static str, &'static str, String) {
    if capability == "rustlink.notifications" && action == "posted" {
        let app = body
            .get("app_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Phone");
        let title = body
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let locked = body
            .get("is_locked")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let detail = if locked {
            format!("{app} (locked — content hidden)")
        } else if title.is_empty() || title == app {
            app.to_owned()
        } else {
            format!("{app}: {title}")
        };
        return ("NOTIFY", "info", detail);
    }
    if capability == "rustlink.calls" && action == "sync" {
        let count = body
            .get("count")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        return ("CALLS", "info", format!("Synced {count} recent calls"));
    }
    if capability == "rustlink.sms" && action == "sync" {
        let count = body
            .get("count")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        return ("SMS", "info", format!("Synced {count} SMS conversations"));
    }
    if capability == "rustlink.media" && action == "report" {
        let status = body
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("idle");
        let title = body
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let detail = if title.is_empty() {
            format!("Media: {status}")
        } else {
            format!("Media [{status}]: {title}")
        };
        return ("MEDIA", "info", detail);
    }
    (
        "PLUGIN",
        "info",
        format!("{capability}:{action} from {device_id} -> {body}"),
    )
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
