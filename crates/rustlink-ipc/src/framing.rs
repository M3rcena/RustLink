use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum permitted IPC JSON frame payload size (1 MiB).
pub const MAX_IPC_FRAME_SIZE: usize = 1024 * 1024;

/// Errors occurring during IPC communication.
#[derive(Debug, Error)]
pub enum IpcError {
    /// Underlying Unix socket I/O error.
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization or deserialization failed.
    #[error("IPC codec error: {0}")]
    Json(#[from] serde_json::Error),
    /// Frame exceeded [`MAX_IPC_FRAME_SIZE`] or was empty.
    #[error("invalid IPC frame length {0}")]
    InvalidFrameLength(usize),
    /// Connection closed before a response was received.
    #[error("IPC peer closed connection unexpectedly")]
    Disconnected,
}

/// Writes one 4-byte big-endian length-prefixed JSON message to `writer`.
pub async fn write_message<W, T>(writer: &mut W, msg: &T) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin + Send,
    T: Serialize + Sync,
{
    let payload = serde_json::to_vec(msg)?;
    if payload.is_empty() || payload.len() > MAX_IPC_FRAME_SIZE {
        return Err(IpcError::InvalidFrameLength(payload.len()));
    }
    let len =
        u32::try_from(payload.len()).map_err(|_| IpcError::InvalidFrameLength(payload.len()))?;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads one length-prefixed JSON message from `reader`.
///
/// Returns `Ok(None)` on clean EOF before any header bytes are read.
pub async fn read_message<R, T>(reader: &mut R) -> Result<Option<T>, IpcError>
where
    R: AsyncRead + Unpin + Send,
    T: DeserializeOwned,
{
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(IpcError::Io(err)),
    }

    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_IPC_FRAME_SIZE {
        return Err(IpcError::InvalidFrameLength(len));
    }

    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let value = serde_json::from_slice(&buf)?;
    Ok(Some(value))
}
