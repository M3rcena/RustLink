//! Local Unix domain socket IPC contract between `rustlinkd` and frontends
//! (`rustlink` CLI, future desktop UI, status-bar applets).

pub mod client;
pub mod framing;
pub mod messages;
pub mod server;

pub use client::IpcClient;
pub use framing::{IpcError, MAX_IPC_FRAME_SIZE, read_message, write_message};
pub use messages::{
    BtStatusInfo, DaemonStatus, IpcRequest, IpcResponse, LinkedPhoneInfo, PeerTelemetryInfo,
};
pub use server::IpcServer;
