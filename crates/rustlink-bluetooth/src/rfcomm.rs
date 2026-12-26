use std::collections::HashMap;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream as TokioUnixStream;
use tokio::sync::mpsc;
use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue};
use zbus::{Connection, interface};

use crate::BtError;
use crate::types::{BtAddress, RUSTLINK_BT_PROFILE_PATH, RUSTLINK_BT_SERVICE_UUID};

const BLUEZ_SERVICE: &str = "org.bluez";
const PROFILE_MANAGER_PATH: &str = "/org/bluez";
const PROFILE_MANAGER_IFACE: &str = "org.bluez.ProfileManager1";
const RUSTLINK_RFCOMM_CHANNEL: u16 = 22;

/// SDP XML record published by BlueZ so Android's `createRfcommSocketToServiceRecord`
/// discovers RustLink's custom 128-bit UUID and connects on RFCOMM channel 22.
const RUSTLINK_SDP_RECORD: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001">
    <sequence>
      <uuid value="e84a3b10-7c4d-4f2a-9a1e-526c696e6b01"/>
      <uuid value="0x1101"/>
    </sequence>
  </attribute>
  <attribute id="0x0004">
    <sequence>
      <sequence>
        <uuid value="0x0100"/>
      </sequence>
      <sequence>
        <uuid value="0x0003"/>
        <uint8 value="22"/>
      </sequence>
    </sequence>
  </attribute>
  <attribute id="0x0005">
    <sequence>
      <uuid value="0x1002"/>
    </sequence>
  </attribute>
  <attribute id="0x0100">
    <text value="RustLink"/>
  </attribute>
</record>"#;

/// Async byte stream wrapping a BlueZ-delivered RFCOMM socket file descriptor.
///
/// Linux RFCOMM `SOCK_STREAM` descriptors support non-blocking `read`/`write`
/// identically to Unix stream sockets, allowing zero-`unsafe` Tokio integration.
#[derive(Debug)]
pub struct RfcommStream {
    inner: TokioUnixStream,
    peer_address: BtAddress,
}

impl RfcommStream {
    fn from_owned_fd(fd: OwnedFd, peer_address: BtAddress) -> Result<Self, std::io::Error> {
        let std_fd: std::os::fd::OwnedFd = fd.into();
        let std_stream = std::os::unix::net::UnixStream::from(std_fd);
        std_stream.set_nonblocking(true)?;
        let inner = TokioUnixStream::from_std(std_stream)?;
        Ok(Self {
            inner,
            peer_address,
        })
    }

    pub const fn peer_address(&self) -> &BtAddress {
        &self.peer_address
    }
}

impl AsyncRead for RfcommStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for RfcommStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Incoming or outbound Bluetooth RFCOMM connection handed off by BlueZ.
#[derive(Debug)]
pub struct IncomingRfcomm {
    pub peer_address: BtAddress,
    pub stream: RfcommStream,
}

struct RustLinkProfileHandler {
    tx: mpsc::Sender<IncomingRfcomm>,
}

#[allow(
    clippy::unused_self,
    clippy::needless_pass_by_value,
    clippy::used_underscore_binding
)]
#[interface(name = "org.bluez.Profile1")]
impl RustLinkProfileHandler {
    fn release(&self) {
        tracing::info!("BlueZ released RustLink RFCOMM profile");
    }

    async fn new_connection(
        &self,
        device: OwnedObjectPath,
        fd: OwnedFd,
        fd_properties: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        let _ = fd_properties;
        let Some(peer_address) = BtAddress::from_bluez_path(device.as_str()) else {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "unrecognized BlueZ device path: {device}"
            )));
        };

        let stream = RfcommStream::from_owned_fd(fd, peer_address.clone())
            .map_err(|err| zbus::fdo::Error::IOError(err.to_string()))?;

        tracing::info!(%peer_address, "accepted BlueZ RFCOMM stream");
        let _ = self
            .tx
            .send(IncomingRfcomm {
                peer_address,
                stream,
            })
            .await;
        Ok(())
    }

    fn request_disconnection(&self, device: OwnedObjectPath) {
        tracing::info!(%device, "BlueZ requested RFCOMM disconnection");
    }
}

/// Registers the RustLink RFCOMM profile with BlueZ so mobile peers can open
/// encrypted Bluetooth sessions without requiring Wi-Fi.
#[derive(Debug)]
pub struct RfcommProfileServer {
    connection: Connection,
    rx: mpsc::Receiver<IncomingRfcomm>,
}

impl RfcommProfileServer {
    /// Registers `/io/rustlink/bt_profile` under [`RUSTLINK_BT_SERVICE_UUID`] with BlueZ.
    pub async fn register(connection: Connection) -> Result<Self, BtError> {
        let (tx, rx) = mpsc::channel(16);
        let handler = RustLinkProfileHandler { tx };

        connection
            .object_server()
            .at(RUSTLINK_BT_PROFILE_PATH, handler)
            .await?;

        let proxy = zbus::Proxy::new(
            &connection,
            BLUEZ_SERVICE,
            PROFILE_MANAGER_PATH,
            PROFILE_MANAGER_IFACE,
        )
        .await?;

        let mut opts: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
        opts.insert("Name", zbus::zvariant::Value::from("RustLink"));
        opts.insert("Role", zbus::zvariant::Value::from("server"));
        opts.insert(
            "Channel",
            zbus::zvariant::Value::from(RUSTLINK_RFCOMM_CHANNEL),
        );
        opts.insert(
            "ServiceRecord",
            zbus::zvariant::Value::from(RUSTLINK_SDP_RECORD),
        );
        opts.insert("RequireAuthentication", zbus::zvariant::Value::from(false));
        opts.insert("RequireAuthorization", zbus::zvariant::Value::from(false));
        opts.insert("AutoConnect", zbus::zvariant::Value::from(false));

        let profile_path = zbus::zvariant::ObjectPath::try_from(RUSTLINK_BT_PROFILE_PATH)
            .map_err(|err| BtError::InvalidPath(err.to_string()))?;

        let _: () = proxy
            .call(
                "RegisterProfile",
                &(profile_path, RUSTLINK_BT_SERVICE_UUID, opts),
            )
            .await?;

        tracing::info!(
            uuid = RUSTLINK_BT_SERVICE_UUID,
            path = RUSTLINK_BT_PROFILE_PATH,
            "registered RustLink Bluetooth RFCOMM profile with BlueZ"
        );

        Ok(Self { connection, rx })
    }

    /// Waits for the next RFCOMM stream delivered by BlueZ.
    pub async fn accept(&mut self) -> Option<IncomingRfcomm> {
        self.rx.recv().await
    }

    /// Unregisters the profile cleanly on daemon shutdown.
    pub async fn unregister(self) {
        if let Ok(proxy) = zbus::Proxy::new(
            &self.connection,
            BLUEZ_SERVICE,
            PROFILE_MANAGER_PATH,
            PROFILE_MANAGER_IFACE,
        )
        .await
            && let Ok(profile_path) = zbus::zvariant::ObjectPath::try_from(RUSTLINK_BT_PROFILE_PATH)
        {
            let _: Result<(), _> = proxy.call("UnregisterProfile", &(profile_path,)).await;
        }
    }
}
