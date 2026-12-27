mod dev_api;

use std::fmt::Write as _;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use rustlink_bluetooth::{BtAddress, BtDeviceInfo, BtMediaCommand};
use rustlink_core::{AppPaths, DeviceStatus, LinkEvent, PairingState};
use rustlink_ipc::{BtStatusInfo, DaemonStatus, IpcClient, IpcRequest, IpcResponse};
use rustlink_protocol::{Capability, DeviceId};
use serde_json::Value;

/// RustLink CLI client for inspecting, pairing, and testing connected devices in real time.
#[derive(Debug, Parser)]
#[command(name = "rustlink", version, about)]
struct Cli {
    /// Target a named daemon instance (matches `rustlinkd --instance <name>`).
    #[arg(long, global = true)]
    instance: Option<String>,

    /// Explicit path to the daemon Unix socket.
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    /// Output raw JSON responses for scripting or automation.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show daemon status, local identity, endpoints, and enabled features.
    Status,
    /// Show local device ID and TLS certificate SHA-256 fingerprint.
    Identity,
    /// List discovered, connected, and paired RustLink peer devices.
    Devices,
    /// Directly connect to a peer over TLS 1.3 (`<ip>:<port>`).
    Connect { address: SocketAddr },
    /// Initiate cryptographic pairing with a peer and display the 6-digit SAS code.
    Pair { device_id: DeviceId },
    /// Accept an incoming pairing request after verifying the 6-digit SAS code.
    Accept { device_id: DeviceId },
    /// Reject an incoming pairing request.
    Reject {
        device_id: DeviceId,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Revoke trust and unpair a device.
    Unpair { device_id: DeviceId },
    /// Send a real-time encrypted ping and measure round-trip latency.
    Ping {
        device_id: DeviceId,
        #[arg(short, long)]
        message: Option<String>,
    },
    /// Send a raw feature action packet to a paired peer (for live feature testing).
    Feature {
        device_id: DeviceId,
        capability: String,
        action: String,
        #[arg(long, default_value = "{}")]
        body: String,
    },
    /// Stream live daemon events (Wi-Fi + Bluetooth) in real time.
    Watch,
    /// Show live Linux host telemetry (battery, OS, model, RAM) shared with mobile.
    HostTelemetry,
    /// Show exact live telemetry reported by a connected companion phone.
    PeerTelemetry,
    /// List active mirrored phone notifications.
    Notifications,
    /// Show full live phone media state (track, speed, volume, output, sessions, actions, queue).
    Media,
    /// Launch a localhost HTTP + SSE Dev API and interactive web JSON playground.
    DevApi {
        /// Localhost TCP port to bind on 127.0.0.1.
        #[arg(short, long, default_value_t = 8765)]
        port: u16,
    },
    /// Manage Bluetooth connections, scanning, live telemetry, and RFCOMM links.
    Bt {
        #[command(subcommand)]
        action: BtCommand,
    },
}

#[derive(Debug, Subcommand)]
enum BtCommand {
    /// Show local Bluetooth adapter status and RustLink RFCOMM service UUID.
    Status,
    /// Scan for nearby Bluetooth phones and devices for N seconds.
    Scan {
        /// Scan duration in seconds before automatically stopping discovery.
        #[arg(short, long, default_value_t = 8)]
        seconds: u64,
    },
    /// List all Bluetooth devices with live battery, RSSI, and decoded profiles.
    Devices,
    /// Inspect full live telemetry (battery, RSSI, AVRCP media, profiles) for one MAC.
    Inspect { address: BtAddress },
    /// Pair and trust a Bluetooth phone/device via BlueZ.
    Pair { address: BtAddress },
    /// Connect standard Bluetooth profiles (Battery, HFP, A2DP, AVRCP) to a device.
    Connect { address: BtAddress },
    /// Disconnect a Bluetooth device.
    Disconnect { address: BtAddress },
    /// Open an encrypted RustLink TLS 1.3 session over Bluetooth RFCOMM.
    Link { address: BtAddress },
    /// Pair/connect (if needed) and save this phone as RustLink's active linked phone.
    LinkPhone { address: BtAddress },
    /// Show the currently linked phone and its live Bluetooth telemetry.
    Linked,
    /// Unlink the currently selected phone from RustLink.
    UnlinkPhone,
    /// Send a live AVRCP media control command to a connected Bluetooth phone.
    Media {
        address: BtAddress,
        #[arg(value_enum)]
        command: CliMediaCommand,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMediaCommand {
    Play,
    Pause,
    Next,
    Previous,
}

impl From<CliMediaCommand> for BtMediaCommand {
    fn from(value: CliMediaCommand) -> Self {
        match value {
            CliMediaCommand::Play => Self::Play,
            CliMediaCommand::Pause => Self::Pause,
            CliMediaCommand::Next => Self::Next,
            CliMediaCommand::Previous => Self::Previous,
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            let _ = writeln!(io::stderr().lock(), "error: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), String> {
    let socket_path = match cli.socket {
        Some(path) => path,
        None => {
            AppPaths::resolve(cli.instance.as_deref())
                .map_err(|err| err.to_string())?
                .socket_path
        }
    };

    if let Command::DevApi { port } = cli.command {
        return dev_api::serve(&socket_path, port).await;
    }

    let mut client = IpcClient::connect(&socket_path).await.map_err(|err| {
        format!(
            "could not connect to rustlinkd at {}: {err}\n(hint: start the daemon with `rustlinkd`)",
            socket_path.display()
        )
    })?;

    match cli.command {
        Command::Watch => run_watch(&mut client, cli.json).await,
        Command::Bt {
            action: BtCommand::Scan { seconds },
        } => run_bt_scan(&mut client, seconds, cli.json).await,
        other => run_single_request(&mut client, other, cli.json).await,
    }
}

async fn run_bt_scan(client: &mut IpcClient, seconds: u64, as_json: bool) -> Result<(), String> {
    let start = client
        .request(&IpcRequest::BtScan { enabled: true })
        .await
        .map_err(|err| err.to_string())?;
    if let IpcResponse::Error { code, message } = start {
        return Err(format!("[{code}] {message}"));
    }

    if !as_json {
        write_stdout(&format!("Scanning Bluetooth for {seconds}s..."))?;
    }
    tokio::time::sleep(Duration::from_secs(seconds.clamp(1, 60))).await;

    let _ = client.request(&IpcRequest::BtScan { enabled: false }).await;
    let resp = client
        .request(&IpcRequest::BtDevices)
        .await
        .map_err(|err| err.to_string())?;

    if as_json {
        let rendered = serde_json::to_string_pretty(&resp).map_err(|err| err.to_string())?;
        return write_stdout(&rendered);
    }
    render_response(&resp, false)
}

async fn run_single_request(
    client: &mut IpcClient,
    cmd: Command,
    as_json: bool,
) -> Result<(), String> {
    let is_identity_cmd = matches!(cmd, Command::Identity);
    let request = command_to_request(cmd)?;

    let response = client
        .request(&request)
        .await
        .map_err(|err| err.to_string())?;

    if as_json {
        let rendered = serde_json::to_string_pretty(&response).map_err(|err| err.to_string())?;
        write_stdout(&rendered)?;
        if matches!(response, IpcResponse::Error { .. }) {
            return Err("daemon returned error".to_owned());
        }
        return Ok(());
    }

    render_response(&response, is_identity_cmd)
}

fn command_to_request(cmd: Command) -> Result<IpcRequest, String> {
    let req = match cmd {
        Command::Status | Command::Identity => IpcRequest::Status,
        Command::Devices => IpcRequest::ListDevices,
        Command::Connect { address } => IpcRequest::Connect { address },
        Command::Pair { device_id } => IpcRequest::Pair { device_id },
        Command::Accept { device_id } => IpcRequest::AcceptPair { device_id },
        Command::Reject { device_id, reason } => IpcRequest::RejectPair { device_id, reason },
        Command::Unpair { device_id } => IpcRequest::Unpair { device_id },
        Command::Ping { device_id, message } => IpcRequest::Ping { device_id, message },
        Command::Feature {
            device_id,
            capability,
            action,
            body,
        } => {
            let cap = Capability::new(capability).map_err(|err| err.to_string())?;
            let parsed_body: Value =
                serde_json::from_str(&body).map_err(|err| format!("invalid JSON body: {err}"))?;
            IpcRequest::FeatureAction {
                device_id,
                capability: cap,
                action,
                body: parsed_body,
            }
        }
        Command::HostTelemetry => IpcRequest::GetHostTelemetry,
        Command::PeerTelemetry => IpcRequest::GetPeerTelemetry,
        Command::Notifications => IpcRequest::ListNotifications,
        Command::Media => IpcRequest::GetPeerMedia,
        Command::Bt { action } => match action {
            BtCommand::Status => IpcRequest::BtStatus,
            BtCommand::Devices => IpcRequest::BtDevices,
            BtCommand::Inspect { address } => IpcRequest::BtInspect { address },
            BtCommand::Pair { address } => IpcRequest::BtPair { address },
            BtCommand::Connect { address } => IpcRequest::BtConnect { address },
            BtCommand::Disconnect { address } => IpcRequest::BtDisconnect { address },
            BtCommand::Link { address } => IpcRequest::BtConnectRustLink { address },
            BtCommand::LinkPhone { address } => IpcRequest::BtLinkPhone { address },
            BtCommand::Linked => IpcRequest::BtGetLinkedPhone,
            BtCommand::UnlinkPhone => IpcRequest::BtUnlinkPhone,
            BtCommand::Media { address, command } => IpcRequest::BtMedia {
                address,
                command: command.into(),
            },
            BtCommand::Scan { .. } => unreachable!("handled above"),
        },
        Command::Watch | Command::DevApi { .. } => unreachable!("handled above"),
    };
    Ok(req)
}

async fn run_watch(client: &mut IpcClient, as_json: bool) -> Result<(), String> {
    let ack = client
        .subscribe_events()
        .await
        .map_err(|err| err.to_string())?;
    if !matches!(ack, IpcResponse::Subscribed) {
        return Err(format!("unexpected subscription response: {ack:?}"));
    }

    if !as_json {
        write_stdout("Watching live RustLink events (Ctrl+C to stop)...")?;
    }

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            next = client.next_event() => {
                match next {
                    Ok(Some(IpcResponse::Event(ev))) => {
                        if as_json {
                            let line = serde_json::to_string(&ev).map_err(|e| e.to_string())?;
                            write_stdout(&line)?;
                        } else {
                            write_stdout(&format_event(&ev))?;
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => return Err("daemon closed event stream".to_owned()),
                    Err(err) => return Err(err.to_string()),
                }
            }
        }
    }
}

fn render_response(response: &IpcResponse, identity_only: bool) -> Result<(), String> {
    match response {
        IpcResponse::Status(status) => render_status(status, identity_only),
        IpcResponse::Devices(devices) => render_devices(devices),
        IpcResponse::BtStatus(info) => render_bt_status(info),
        IpcResponse::BtDevices(devices) => render_bt_devices(devices),
        IpcResponse::BtDevice(dev) => render_bt_device_detail(dev),
        IpcResponse::BtLinkedPhone(linked) => linked.as_ref().map_or_else(
            || write_stdout("No phone linked yet. Use `rustlink bt link-phone <MAC>`."),
            |info| {
                info.live.as_ref().map_or_else(
                    || {
                        write_stdout(&format!(
                            "Linked Phone: {} ({}) [offline / not present in BlueZ]",
                            info.name, info.address
                        ))
                    },
                    render_bt_device_detail,
                )
            },
        ),
        IpcResponse::Connected {
            device_id,
            name,
            trusted,
        } => write_stdout(&format!(
            "Connected to {name} ({device_id}) [{}]",
            if *trusted { "paired" } else { "unpaired" }
        )),
        IpcResponse::PairingStarted {
            device_id,
            pairing_code,
        } => write_stdout(&format!(
            "Pairing requested with {device_id}\nVerify 6-digit code on both devices: {pairing_code}"
        )),
        IpcResponse::Pong {
            device_id,
            rtt_ms,
            message,
        } => {
            let suffix = message
                .as_deref()
                .map_or_else(String::new, |m| format!("  message=\"{m}\""));
            write_stdout(&format!("Pong from {device_id}: rtt={rtt_ms}ms{suffix}"))
        }
        IpcResponse::HostTelemetry(t) => render_telemetry("Linux Host Telemetry", t),
        IpcResponse::PeerTelemetry(peer) => peer.as_ref().map_or_else(
            || write_stdout("No exact companion telemetry received yet."),
            |info| {
                render_telemetry(
                    &format!("Companion Telemetry ({})", info.device_id),
                    &info.telemetry,
                )
            },
        ),
        IpcResponse::Notifications(list) => render_notifications(list),
        IpcResponse::Calls(list) => render_calls(list),
        IpcResponse::Messages(list) => render_messages(list),
        IpcResponse::SmsMessages {
            thread_id,
            messages,
        } => write_stdout(&format!(
            "Thread {thread_id}: {} message(s)",
            messages.len()
        )),
        IpcResponse::SmsMeta { contacts, sims } => write_stdout(&format!(
            "Synced {} contact(s) and {} SIM slot(s)",
            contacts.len(),
            sims.len()
        )),
        IpcResponse::PeerMedia(media) => render_peer_media(media.as_ref()),
        IpcResponse::Ok { message } => write_stdout(message),
        IpcResponse::Subscribed => write_stdout("Subscribed to live events."),
        IpcResponse::Event(ev) => write_stdout(&format_event(ev)),
        IpcResponse::Error { code, message } => Err(format!("[{code}] {message}")),
    }
}

fn render_notifications(list: &[rustlink_core::PeerNotification]) -> Result<(), String> {
    if list.is_empty() {
        return write_stdout("No active phone notifications.");
    }
    let mut out = String::new();
    for item in list {
        let n = &item.notification;
        let _ = writeln!(out, "[{}] {} — {}: {}", n.id, n.app_name, n.title, n.body);
    }
    write_stdout(out.trim_end())
}

fn render_calls(list: &[rustlink_protocol::CallLogEntry]) -> Result<(), String> {
    if list.is_empty() {
        return write_stdout("No synced phone calls.");
    }
    let mut out = String::new();
    for c in list {
        let _ = writeln!(
            out,
            "{} ({}) [{} · {}s]",
            c.name,
            c.number,
            c.direction.label(),
            c.duration_secs
        );
    }
    write_stdout(out.trim_end())
}

fn render_messages(list: &[rustlink_protocol::SmsThread]) -> Result<(), String> {
    if list.is_empty() {
        return write_stdout("No synced SMS messages.");
    }
    let mut out = String::new();
    for m in list {
        let _ = writeln!(out, "{} — {}", m.contact_name, m.snippet);
    }
    write_stdout(out.trim_end())
}

fn render_peer_media(media: Option<&rustlink_protocol::MediaState>) -> Result<(), String> {
    let Some(m) = media else {
        return write_stdout("No active phone media.");
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "State:    {} ({:.2}x)",
        m.status.as_str(),
        f64::from(m.playback_speed_x100) / 100.0
    );
    if !m.title.is_empty() {
        let _ = writeln!(out, "Title:    {}", m.title);
    }
    if !m.artist.is_empty() {
        let _ = writeln!(out, "Artist:   {}", m.artist);
    }
    if !m.album.is_empty() {
        let _ = writeln!(out, "Album:    {}", m.album);
    }
    if !m.app_name.is_empty() {
        let _ = writeln!(out, "App:      {} ({})", m.app_name, m.session_id);
    }
    if m.duration_ms > 0 {
        let _ = writeln!(out, "Progress: {} ms / {} ms", m.position_ms, m.duration_ms);
    }
    if !m.output_device.is_empty() {
        let _ = writeln!(out, "Output:   {}", m.output_device);
    }
    if let Some(v) = m.volume {
        let _ = writeln!(
            out,
            "Volume:   {}/{} ({}%{})",
            v.level,
            v.max,
            v.percent(),
            if v.muted { ", muted" } else { "" }
        );
    }
    let _ = writeln!(
        out,
        "Artwork:  {}",
        m.artwork_png
            .as_ref()
            .map_or_else(|| "none".to_owned(), |s| format!("{} b64 bytes", s.len()))
    );
    if !m.sessions.is_empty() {
        let _ = writeln!(out, "Sessions ({}):", m.sessions.len());
        for s in &m.sessions {
            let mark = if s.active { "*" } else { " " };
            let _ = writeln!(
                out,
                "  {mark} [{}] {} — {} ({})",
                s.status.as_str(),
                s.app_name,
                s.title,
                s.session_id
            );
        }
    }
    if !m.custom_actions.is_empty() {
        let labels: Vec<&str> = m.custom_actions.iter().map(|a| a.label.as_str()).collect();
        let _ = writeln!(out, "Actions:  {}", labels.join(", "));
    }
    if !m.queue.is_empty() {
        let _ = writeln!(out, "Queue ({} upcoming):", m.queue.len());
        for q in m.queue.iter().take(5) {
            let _ = writeln!(out, "  - [{}] {} — {}", q.queue_id, q.title, q.artist);
        }
    }
    write_stdout(out.trim_end())
}

fn render_status(status: &DaemonStatus, identity_only: bool) -> Result<(), String> {
    if identity_only {
        return write_stdout(&format!(
            "Device ID:    {}\nDevice Name:  {}\nFingerprint:  {}\nShort ID:     {}",
            status.device_id,
            status.device_name,
            status.fingerprint.to_hex(),
            status.fingerprint.short_display(),
        ));
    }

    let bt_state = if status.bluetooth_available {
        if status.bluetooth_rfcomm_registered {
            "active (BlueZ + RFCOMM ready)"
        } else {
            "active (BlueZ telemetry)"
        }
    } else {
        "disabled / unavailable"
    };

    let mut out = format!(
        "RustLink Daemon (protocol v{})\n\
         Device:       {} ({})\n\
         Device ID:    {}\n\
         Fingerprint:  {}\n\
         TLS Endpoint: {}\n\
         Discovery:    {}\n\
         Bluetooth:    {}\n\
         Peers:        {} connected, {} paired\n\
         Features:",
        status.protocol_version,
        status.device_name,
        status.device_type,
        status.device_id,
        status.fingerprint.short_display(),
        status.tcp_addr,
        status
            .discovery_port
            .map_or_else(|| "disabled".to_owned(), |p| format!("UDP :{p}")),
        bt_state,
        status.connected_peers,
        status.trusted_peers,
    );
    for feat in &status.features {
        use std::fmt::Write as _;
        let _ = write!(
            out,
            "\n  - {} ({}): {}",
            feat.capability, feat.name, feat.description
        );
    }
    write_stdout(&out)
}

fn render_bt_status(info: &BtStatusInfo) -> Result<(), String> {
    write_stdout(&format!(
        "Bluetooth Controller ({})\n\
         Address:      {}\n\
         Name / Alias: {} ({})\n\
         Powered:      {}\n\
         Discovering:  {}\n\
         Pairable:     {}\n\
         RFCOMM Link:  {} ({})",
        info.adapter.object_path,
        info.adapter.address,
        info.adapter.name,
        info.adapter.alias,
        info.adapter.powered,
        info.adapter.discovering,
        info.adapter.pairable,
        if info.rfcomm_registered {
            "registered"
        } else {
            "not registered"
        },
        info.service_uuid,
    ))
}

fn render_bt_devices(devices: &[BtDeviceInfo]) -> Result<(), String> {
    if devices.is_empty() {
        return write_stdout("No Bluetooth devices found. Try `rustlink bt scan`.");
    }
    let mut out = String::new();
    for dev in devices {
        use std::fmt::Write as _;
        let state = if dev.connected {
            "connected"
        } else if dev.paired {
            "paired"
        } else {
            "discovered"
        };
        let kind = if dev.is_phone {
            "phone"
        } else {
            dev.icon.as_deref().unwrap_or("device")
        };
        let batt = dev
            .battery_percent
            .map_or_else(|| "-".to_owned(), |b| format!("{b}%"));
        let rssi = dev
            .rssi
            .map_or_else(|| "-".to_owned(), |r| format!("{r}dBm"));
        let profiles: Vec<&str> = dev.profiles.iter().map(|p| p.label()).collect();
        let prof_str = if profiles.is_empty() {
            "-".to_owned()
        } else {
            profiles.join(", ")
        };
        let _ = writeln!(
            out,
            "{}  {:<24}  {:<12}  {:<10}  batt={:<4}  rssi={:<7}  [{}]",
            dev.address, dev.name, kind, state, batt, rssi, prof_str
        );
    }
    write_stdout(out.trim_end())
}

fn render_bt_device_detail(dev: &BtDeviceInfo) -> Result<(), String> {
    let profiles: Vec<&str> = dev.profiles.iter().map(|p| p.label()).collect();
    let media_summary = dev.media.as_ref().map_or_else(
        || "none".to_owned(),
        |m| {
            format!(
                "{} — {} / {} ({})",
                m.status.as_deref().unwrap_or("unknown"),
                m.title.as_deref().unwrap_or("-"),
                m.artist.as_deref().unwrap_or("-"),
                m.album.as_deref().unwrap_or("-"),
            )
        },
    );

    write_stdout(&format!(
        "Bluetooth Device: {} ({})\n\
         Address:         {}\n\
         BlueZ Path:      {}\n\
         Detected Phone:  {} (icon: {})\n\
         State:           connected={} paired={} trusted={} blocked={}\n\
         Live Battery:    {}\n\
         Live Signal:     RSSI={}  TxPower={}\n\
         Live Media:      {}\n\
         RustLink RFCOMM: {}\n\
         Profiles ({}):   {}",
        dev.name,
        dev.alias,
        dev.address,
        dev.object_path,
        dev.is_phone,
        dev.icon.as_deref().unwrap_or("-"),
        dev.connected,
        dev.paired,
        dev.trusted,
        dev.blocked,
        dev.battery_percent
            .map_or_else(|| "not reported".to_owned(), |b| format!("{b}%")),
        dev.rssi
            .map_or_else(|| "-".to_owned(), |r| format!("{r} dBm")),
        dev.tx_power
            .map_or_else(|| "-".to_owned(), |t| format!("{t} dBm")),
        media_summary,
        dev.has_rustlink_service,
        profiles.len(),
        if profiles.is_empty() {
            "none".to_owned()
        } else {
            profiles.join(", ")
        },
    ))
}

fn render_devices(devices: &[rustlink_core::DeviceRecord]) -> Result<(), String> {
    if devices.is_empty() {
        return write_stdout("No devices discovered or paired yet.");
    }
    let mut out = String::new();
    for dev in devices {
        use std::fmt::Write as _;
        let status = match dev.status {
            DeviceStatus::Connected => "connected",
            DeviceStatus::Discovered => "discovered",
            DeviceStatus::Offline => "offline",
        };
        let pairing = match &dev.pairing {
            PairingState::Paired => "paired".to_owned(),
            PairingState::Unpaired => "unpaired".to_owned(),
            PairingState::PendingOutgoing { pairing_code } => {
                format!("pending-out [{pairing_code}]")
            }
            PairingState::PendingIncoming { pairing_code } => {
                format!("pending-in  [{pairing_code}]")
            }
        };
        let addr = dev
            .address
            .map_or_else(|| "bluetooth".to_owned(), |a| a.to_string());
        let rtt = dev
            .last_rtt_ms
            .map_or_else(String::new, |ms| format!(" ({ms}ms)"));
        let _ = writeln!(
            out,
            "{}  {:<20}  {:<8}  {:<10}  {:<22}  {}{}",
            dev.device_id, dev.name, dev.device_type, status, pairing, addr, rtt
        );
    }
    write_stdout(out.trim_end())
}

fn format_event(event: &LinkEvent) -> String {
    match event {
        LinkEvent::DeviceDiscovered {
            device_id,
            name,
            device_type,
            address,
            fingerprint_short,
        } => format!(
            "[discovered] {name} ({device_type}) id={device_id} addr={address} fp={fingerprint_short}"
        ),
        LinkEvent::DeviceConnected {
            device_id,
            name,
            transport,
            trusted,
            ..
        } => format!("[connected]  {name} id={device_id} via={transport} trusted={trusted}"),
        LinkEvent::DeviceDisconnected { device_id, reason } => format!(
            "[disconnected] id={device_id} reason={}",
            reason.as_deref().unwrap_or("closed")
        ),
        LinkEvent::PairingRequested {
            device_id,
            name,
            pairing_code,
            incoming,
        } => {
            let dir = if *incoming { "incoming" } else { "outgoing" };
            format!("[pair:{dir}] {name} id={device_id} code={pairing_code}")
        }
        LinkEvent::PairingCompleted {
            device_id,
            name,
            accepted,
        } => format!("[pair:done]  {name} id={device_id} accepted={accepted}"),
        LinkEvent::DeviceUnpaired { device_id } => format!("[unpaired]   id={device_id}"),
        LinkEvent::PingReceived {
            device_id,
            nonce,
            message,
        } => format!(
            "[ping:rx]    id={device_id} nonce={nonce} message={}",
            message.as_deref().unwrap_or("-")
        ),
        LinkEvent::PongReceived {
            device_id,
            nonce,
            rtt_ms,
            message,
        } => format!(
            "[pong:rx]    id={device_id} nonce={nonce} rtt={}ms message={}",
            rtt_ms.map_or_else(|| "?".to_owned(), |v| v.to_string()),
            message.as_deref().unwrap_or("-")
        ),
        LinkEvent::FeatureEvent {
            device_id,
            capability,
            action,
            body,
        } => format!("[feature]    id={device_id} {capability}:{action} {body}"),
        LinkEvent::BluetoothDeviceUpdated {
            address,
            name,
            connected,
            battery_percent,
            rssi,
            media_title,
            ..
        } => {
            let batt = battery_percent.map_or_else(String::new, |b| format!(" batt={b}%"));
            let sig = rssi.map_or_else(String::new, |r| format!(" rssi={r}dBm"));
            let media = media_title
                .as_deref()
                .map_or_else(String::new, |t| format!(" media=\"{t}\""));
            format!("[bt:update]  {name} ({address}) connected={connected}{batt}{sig}{media}")
        }
        LinkEvent::BluetoothDeviceRemoved { address } => format!("[bt:removed] {address}"),
    }
}

fn render_telemetry(heading: &str, t: &rustlink_protocol::DeviceTelemetry) -> Result<(), String> {
    let mut out = format!("{heading}\n");
    let batt = t
        .battery_percent
        .map_or_else(|| "none".to_owned(), |p| format!("{p}%"));
    let charge = match t.charging {
        Some(true) => " (charging)",
        Some(false) => " (discharging)",
        None => "",
    };
    let _ = writeln!(out, "Battery:  {batt}{charge}");
    if let Some(os) = &t.os_name {
        let _ = writeln!(out, "OS:       {os}");
    }
    if let Some(model) = &t.device_model {
        let _ = writeln!(out, "Model:    {model}");
    }
    if let (Some(used), Some(total)) = (t.memory_used_mb, t.memory_total_mb) {
        let _ = writeln!(out, "Memory:   {used} MiB / {total} MiB");
    }
    write_stdout(out.trim_end())
}

fn write_stdout(text: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    writeln!(out, "{text}").map_err(|err| err.to_string())
}
