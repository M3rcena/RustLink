use std::path::Path;

use tokio::net::UnixStream;

use crate::{IpcError, IpcRequest, IpcResponse, read_message, write_message};

/// Client connected to a running `rustlinkd` Unix domain socket.
#[derive(Debug)]
pub struct IpcClient {
    stream: UnixStream,
}

impl IpcClient {
    /// Connects to `rustlinkd` at `socket_path`.
    pub async fn connect(socket_path: &Path) -> Result<Self, IpcError> {
        let stream = UnixStream::connect(socket_path).await?;
        Ok(Self { stream })
    }

    /// Sends one request and awaits its response.
    pub async fn request(&mut self, req: &IpcRequest) -> Result<IpcResponse, IpcError> {
        write_message(&mut self.stream, req).await?;
        read_message(&mut self.stream)
            .await?
            .ok_or(IpcError::Disconnected)
    }

    /// Subscribes to the daemon's real-time event stream.
    pub async fn subscribe_events(&mut self) -> Result<IpcResponse, IpcError> {
        self.request(&IpcRequest::SubscribeEvents).await
    }

    /// Reads the next streamed [`IpcResponse`] after subscribing to events.
    pub async fn next_event(&mut self) -> Result<Option<IpcResponse>, IpcError> {
        read_message(&mut self.stream).await
    }
}
