use std::fs;
use std::path::{Path, PathBuf};

use tokio::net::{UnixListener, UnixStream};

use crate::IpcError;

/// Local Unix domain socket server for `rustlinkd`.
///
/// Automatically binds with owner-only `0600` socket permissions and cleans up
/// the socket file on drop.
#[derive(Debug)]
pub struct IpcServer {
    listener: UnixListener,
    socket_path: PathBuf,
}

impl IpcServer {
    /// Binds a fresh Unix socket at `socket_path`, removing any stale socket file first.
    pub fn bind(socket_path: impl Into<PathBuf>) -> Result<Self, IpcError> {
        let socket_path = socket_path.into();
        if let Some(parent) = socket_path.parent()
            && !parent.exists()
        {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
        }

        if socket_path.exists() {
            fs::remove_file(&socket_path)?;
        }

        let listener = UnixListener::bind(&socket_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))?;
        }

        Ok(Self {
            listener,
            socket_path,
        })
    }

    /// Returns the filesystem path of the bound Unix socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Accepts the next incoming local client connection.
    pub async fn accept(&self) -> Result<UnixStream, IpcError> {
        let (stream, _) = self.listener.accept().await?;
        Ok(stream)
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use crate::{IpcClient, IpcRequest, IpcResponse, read_message, write_message};

    use super::*;

    #[tokio::test]
    async fn unix_ipc_request_response_roundtrip() {
        let dir = tempdir();
        assert!(dir.is_ok());
        if let Ok(dir) = dir {
            let sock = dir.path().join("daemon.sock");
            let server = IpcServer::bind(&sock);
            assert!(server.is_ok());

            if let Ok(server) = server {
                let task = tokio::spawn(async move {
                    let mut stream = server.accept().await?;
                    let req: Option<IpcRequest> = read_message(&mut stream).await?;
                    assert_eq!(req, Some(IpcRequest::ListDevices));
                    write_message(&mut stream, &IpcResponse::Devices(Vec::new())).await?;
                    Ok::<_, IpcError>(())
                });

                let client = IpcClient::connect(&sock).await;
                assert!(client.is_ok());
                if let Ok(mut client) = client {
                    let resp = client.request(&IpcRequest::ListDevices).await;
                    assert!(matches!(resp, Ok(IpcResponse::Devices(ref list)) if list.is_empty()));
                }

                assert!(matches!(task.await, Ok(Ok(()))));
            }
        }
    }
}
