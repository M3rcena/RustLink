use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use rustlink_core::{AppPaths, DeviceStatus, LinkEvent, PairingState};
use rustlink_ipc::{IpcClient, IpcRequest, IpcResponse};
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
    /// List discovered, connected, and paired devices.
    Devices,
    /// Directly connect to a peer over TLS 1.3 (`<ip>:<port>`).
    Connect {
        /// Peer TCP socket address (e.g. `127.0.0.1:17162`).
        address: SocketAddr,
    },
    /// Initiate cryptographic pairing with a peer and display the 6-digit SAS code.
    Pair {
        /// Target peer device ID.
        device_id: DeviceId,
    },
    /// Accept an incoming pairing request after verifying the 6-digit SAS code.
    Accept {
        /// Requesting peer device ID.
        device_id: DeviceId,
    },
    /// Reject an incoming pairing request.
    Reject {
        /// Requesting peer device ID.
        device_id: DeviceId,
        /// Optional reason sent to the peer.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Revoke trust and unpair a device.
    Unpair {
        /// Peer device ID.
        device_id: DeviceId,
    },
    /// Send a real-time encrypted ping and measure round-trip latency.
    Ping {
        /// Target paired peer device ID.
        device_id: DeviceId,
        /// Optional message carried in the ping.
        #[arg(short, long)]
        message: Option<String>,
    },
    /// Send a raw feature action packet to a paired peer (for live feature testing).
    Feature {
        /// Target paired peer device ID.
        device_id: DeviceId,
        /// Capability identifier (e.g. `rustlink.ping`).
        capability: String,
        /// Feature action name (e.g. `echo`).
        action: String,
        /// JSON payload body (defaults to `{}`).
        #[arg(long, default_value = "{}")]
        body: String,
    },
    /// Stream live daemon events in real time (Ctrl+C to stop).
    Watch,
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

    let mut client = IpcClient::connect(&socket_path).await.map_err(|err| {
        format!(
            "could not connect to rustlinkd at {}: {err}\n(hint: start the daemon with `rustlinkd`)",
            socket_path.display()
        )
    })?;

    if matches!(cli.command, Command::Watch) {
        return run_watch(&mut client, cli.json).await;
    }

    let is_identity_cmd = matches!(cli.command, Command::Identity);

    let request = match cli.command {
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
        Command::Watch => unreachable!("handled above"),
    };

    let response = client
        .request(&request)
        .await
        .map_err(|err| err.to_string())?;

    if cli.json {
        let rendered = serde_json::to_string_pretty(&response).map_err(|err| err.to_string())?;
        write_stdout(&rendered)?;
        if matches!(response, IpcResponse::Error { .. }) {
            return Err("daemon returned error".to_owned());
        }
        return Ok(());
    }

    render_response(&response, is_identity_cmd)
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
        IpcResponse::Ok { message } => write_stdout(message),
        IpcResponse::Subscribed => write_stdout("Subscribed to live events."),
        IpcResponse::Event(ev) => write_stdout(&format_event(ev)),
        IpcResponse::Error { code, message } => Err(format!("[{code}] {message}")),
    }
}

fn render_status(status: &rustlink_ipc::DaemonStatus, identity_only: bool) -> Result<(), String> {
    if identity_only {
        return write_stdout(&format!(
            "Device ID:    {}\nDevice Name:  {}\nFingerprint:  {}\nShort ID:     {}",
            status.device_id,
            status.device_name,
            status.fingerprint.to_hex(),
            status.fingerprint.short_display(),
        ));
    }

    let mut out = format!(
        "RustLink Daemon (protocol v{})\n\
         Device:       {} ({})\n\
         Device ID:    {}\n\
         Fingerprint:  {}\n\
         TLS Endpoint: {}\n\
         Discovery:    {}\n\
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
            .map_or_else(|| "-".to_owned(), |a| a.to_string());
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
            address,
            trusted,
        } => format!("[connected]  {name} id={device_id} addr={address} trusted={trusted}"),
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
    }
}

fn write_stdout(text: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    writeln!(out, "{text}").map_err(|err| err.to_string())
}
