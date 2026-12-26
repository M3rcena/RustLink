use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use rustlink_core::{AppPaths, DaemonConfig, FeatureRegistry};
use rustlink_protocol::DeviceType;
use rustlinkd::DaemonRuntime;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliDeviceType {
    Desktop,
    Laptop,
    Phone,
    Tablet,
}

impl From<CliDeviceType> for DeviceType {
    fn from(value: CliDeviceType) -> Self {
        match value {
            CliDeviceType::Desktop => Self::Desktop,
            CliDeviceType::Laptop => Self::Laptop,
            CliDeviceType::Phone => Self::Phone,
            CliDeviceType::Tablet => Self::Tablet,
        }
    }
}

/// RustLink Linux background daemon (`rustlinkd`).
#[derive(Debug, Parser)]
#[command(name = "rustlinkd", version, about)]
struct Args {
    /// Optional isolated instance name (allows running multiple daemons side-by-side).
    #[arg(long)]
    instance: Option<String>,

    /// Explicit root directory for config, identity, trust store, and IPC socket.
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Override advertised device name.
    #[arg(long)]
    name: Option<String>,

    /// Override advertised device form factor.
    #[arg(long, value_enum)]
    device_type: Option<CliDeviceType>,

    /// Override TLS TCP listen IP address (default from config.toml: 0.0.0.0).
    #[arg(long)]
    listen: Option<IpAddr>,

    /// Override TLS TCP listen port (0 = ephemeral OS-assigned port).
    #[arg(long)]
    tcp_port: Option<u16>,

    /// Override UDP discovery port.
    #[arg(long)]
    discovery_port: Option<u16>,

    /// Disable LAN UDP discovery broadcasts and listener.
    #[arg(long)]
    no_discovery: bool,

    /// Disable Linux BlueZ Bluetooth transport and telemetry.
    #[arg(long)]
    no_bluetooth: bool,

    /// Override IPC Unix socket path.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Emit structured JSON logs instead of human-readable logs.
    #[arg(long)]
    log_json: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    init_logging(args.log_json);

    let mut paths = match &args.data_dir {
        Some(root) => AppPaths::from_root(root),
        None => match AppPaths::resolve(args.instance.as_deref()) {
            Ok(p) => p,
            Err(err) => {
                tracing::error!(%err, "failed to resolve XDG paths");
                return ExitCode::FAILURE;
            }
        },
    };
    if let Some(socket) = args.socket {
        paths.socket_path = socket;
    }

    if let Err(err) = paths.ensure_dirs() {
        tracing::error!(%err, "failed to prepare daemon directories");
        return ExitCode::FAILURE;
    }

    let mut config = match DaemonConfig::load_or_create(&paths.config_file()) {
        Ok(cfg) => cfg,
        Err(err) => {
            tracing::error!(%err, path = %paths.config_file().display(), "failed to load config");
            return ExitCode::FAILURE;
        }
    };

    if let Some(name) = args.name {
        config.device_name = name;
    }
    if let Some(dt) = args.device_type {
        config.device_type = dt.into();
    }
    if let Some(listen) = args.listen {
        config.listen_addr = listen;
    }
    if let Some(port) = args.tcp_port {
        config.tcp_port = port;
    }
    if let Some(port) = args.discovery_port {
        config.discovery_port = port;
    }
    if args.no_discovery {
        config.discovery_enabled = false;
    }
    if args.no_bluetooth {
        config.bluetooth_enabled = false;
    }

    let features = FeatureRegistry::with_defaults();
    let handle = match DaemonRuntime::start(paths, config, features).await {
        Ok(h) => h,
        Err(err) => {
            tracing::error!(%err, "failed to start rustlinkd");
            return ExitCode::FAILURE;
        }
    };

    wait_for_shutdown_signal().await;
    tracing::info!("shutdown signal received; stopping rustlinkd");
    handle.shutdown().await;
    ExitCode::SUCCESS
}

fn init_logging(json: bool) {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,rustls=warn"));

    if json {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(false)
            .try_init();
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
