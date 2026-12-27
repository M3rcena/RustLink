use std::collections::HashMap;
use std::str::FromStr;

use futures_util::StreamExt;
use thiserror::Error;
use tokio::sync::mpsc;
use zbus::fdo::{ObjectManagerProxy, PropertiesProxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

use crate::types::{
    BtAdapterInfo, BtAddress, BtDeviceInfo, BtMediaCommand, BtMediaInfo, BtProfileCapability,
    RUSTLINK_BT_SERVICE_UUID, decode_profile_capabilities,
};

const BLUEZ_SERVICE: &str = "org.bluez";
const ADAPTER_IFACE: &str = "org.bluez.Adapter1";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const BATTERY_IFACE: &str = "org.bluez.Battery1";
const MEDIA_PLAYER_IFACE: &str = "org.bluez.MediaPlayer1";

#[derive(Debug, Error)]
pub enum BtError {
    #[error("D-Bus error: {0}")]
    Dbus(#[from] zbus::Error),
    #[error("BlueZ D-Bus method error: {0}")]
    Fdo(#[from] zbus::fdo::Error),
    #[error("no powered Bluetooth adapter found on this system")]
    NoAdapter,
    #[error("Bluetooth device {0} not found in BlueZ")]
    DeviceNotFound(BtAddress),
    #[error("device {0} has no active Bluetooth media player")]
    NoMediaPlayer(BtAddress),
    #[error("invalid D-Bus object path: {0}")]
    InvalidPath(String),
}

/// Live events emitted when BlueZ reports property or device changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtEvent {
    DeviceUpdated(Box<BtDeviceInfo>),
    DeviceRemoved { address: BtAddress },
}

/// Async BlueZ controller backed by the Linux system D-Bus.
#[derive(Debug, Clone)]
pub struct BluezManager {
    connection: Connection,
}

impl BluezManager {
    /// Connects to the system D-Bus and verifies BlueZ is reachable.
    pub async fn connect() -> Result<Self, BtError> {
        let connection = Connection::system().await?;
        let mgr = Self { connection };
        // Probe at least one adapter to verify BlueZ is running.
        let _ = mgr.adapter_info().await?;
        Ok(mgr)
    }

    pub const fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Returns metadata for the default Bluetooth controller (`hci0` or first available).
    pub async fn adapter_info(&self) -> Result<BtAdapterInfo, BtError> {
        let objects = self.managed_objects().await?;
        let mut adapters: Vec<BtAdapterInfo> = objects
            .iter()
            .filter_map(|(path, ifaces)| {
                let props = ifaces.get(ADAPTER_IFACE)?;
                Some(BtAdapterInfo {
                    object_path: path.as_str().to_owned(),
                    address: prop_string(props, "Address").unwrap_or_default(),
                    name: prop_string(props, "Name").unwrap_or_else(|| "hci0".to_owned()),
                    alias: prop_string(props, "Alias").unwrap_or_else(|| "Bluetooth".to_owned()),
                    powered: prop_bool(props, "Powered").unwrap_or(false),
                    discovering: prop_bool(props, "Discovering").unwrap_or(false),
                    discoverable: prop_bool(props, "Discoverable").unwrap_or(false),
                    pairable: prop_bool(props, "Pairable").unwrap_or(false),
                })
            })
            .collect();

        adapters.sort_by(|a, b| a.object_path.cmp(&b.object_path));
        adapters.into_iter().next().ok_or(BtError::NoAdapter)
    }

    /// Lists all Bluetooth devices known to BlueZ along with live battery,
    /// RSSI, decoded profile capabilities, and AVRCP media metadata.
    pub async fn list_devices(&self) -> Result<Vec<BtDeviceInfo>, BtError> {
        let objects = self.managed_objects().await?;
        Ok(extract_devices(&objects))
    }

    /// Fetches live telemetry for one specific Bluetooth device by MAC address.
    pub async fn get_device(&self, address: &BtAddress) -> Result<Option<BtDeviceInfo>, BtError> {
        let devices = self.list_devices().await?;
        Ok(devices.into_iter().find(|d| &d.address == address))
    }

    /// Starts or stops active Bluetooth device discovery on the default adapter.
    pub async fn set_discovery(&self, enabled: bool) -> Result<(), BtError> {
        let adapter = self.adapter_info().await?;
        let proxy = zbus::Proxy::new(
            &self.connection,
            BLUEZ_SERVICE,
            adapter.object_path.as_str(),
            ADAPTER_IFACE,
        )
        .await?;

        if enabled {
            if !adapter.discovering {
                let _: () = proxy.call("StartDiscovery", &()).await?;
            }
        } else if adapter.discovering {
            let _: () = proxy.call("StopDiscovery", &()).await?;
        }
        Ok(())
    }

    /// Initiates Bluetooth pairing and marks the device trusted on success.
    pub async fn pair_device(&self, address: &BtAddress) -> Result<(), BtError> {
        let path = self.resolve_device_path(address).await?;
        let proxy =
            zbus::Proxy::new(&self.connection, BLUEZ_SERVICE, path.as_str(), DEVICE_IFACE).await?;
        let _: () = proxy.call("Pair", &()).await?;
        self.set_trusted(address, true).await?;
        Ok(())
    }

    /// Sets the BlueZ `Trusted` property so paired phones can reconnect automatically.
    pub async fn set_trusted(&self, address: &BtAddress, trusted: bool) -> Result<(), BtError> {
        let path = self.resolve_device_path(address).await?;
        let props = PropertiesProxy::builder(&self.connection)
            .destination(BLUEZ_SERVICE)?
            .path(path.as_str())?
            .build()
            .await?;
        let iface = zbus::names::InterfaceName::from_static_str_unchecked(DEVICE_IFACE);
        props.set(iface, "Trusted", Value::from(trusted)).await?;
        Ok(())
    }

    /// Connects all standard Bluetooth profiles for `address` (HFP, A2DP, AVRCP, Battery, etc.).
    ///
    /// Gracefully tolerates BlueZ `AlreadyConnected` and transient
    /// `InProgress` (`br-connection-busy`) races when the phone initiates an ACL
    /// connection at the same time as the desktop.
    pub async fn connect_device(&self, address: &BtAddress) -> Result<(), BtError> {
        let path = self.resolve_device_path(address).await?;
        let proxy =
            zbus::Proxy::new(&self.connection, BLUEZ_SERVICE, path.as_str(), DEVICE_IFACE).await?;
        match proxy.call::<_, _, ()>("Connect", &()).await {
            Ok(()) => Ok(()),
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("AlreadyConnected") {
                    return Ok(());
                }
                if msg.contains("InProgress") || msg.contains("br-connection-busy") {
                    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                    if self.get_device(address).await?.is_some_and(|d| d.connected) {
                        return Ok(());
                    }
                    return match proxy.call::<_, _, ()>("Connect", &()).await {
                        Ok(()) => Ok(()),
                        Err(retry_err)
                            if retry_err.to_string().contains("AlreadyConnected")
                                || self
                                    .get_device(address)
                                    .await
                                    .ok()
                                    .flatten()
                                    .is_some_and(|d| d.connected) =>
                        {
                            Ok(())
                        }
                        Err(retry_err) => Err(BtError::Dbus(retry_err)),
                    };
                }
                Err(BtError::Dbus(err))
            }
        }
    }

    /// Disconnects `address` from BlueZ.
    pub async fn disconnect_device(&self, address: &BtAddress) -> Result<(), BtError> {
        let path = self.resolve_device_path(address).await?;
        let proxy =
            zbus::Proxy::new(&self.connection, BLUEZ_SERVICE, path.as_str(), DEVICE_IFACE).await?;
        let _: () = proxy.call("Disconnect", &()).await?;
        Ok(())
    }

    /// Connects specifically to the remote peer's RustLink RFCOMM service UUID.
    ///
    /// BlueZ will deliver the resulting stream socket to [`crate::RfcommProfileServer::accept`].
    pub async fn connect_rustlink_profile(&self, address: &BtAddress) -> Result<(), BtError> {
        let path = self.resolve_device_path(address).await?;
        let proxy =
            zbus::Proxy::new(&self.connection, BLUEZ_SERVICE, path.as_str(), DEVICE_IFACE).await?;
        let _: () = proxy
            .call("ConnectProfile", &(RUSTLINK_BT_SERVICE_UUID,))
            .await?;
        Ok(())
    }

    /// Sends a live AVRCP playback command (`Play`, `Pause`, `Next`, `Previous`)
    /// to a connected phone's active Bluetooth media player.
    pub async fn media_command(
        &self,
        address: &BtAddress,
        command: BtMediaCommand,
    ) -> Result<(), BtError> {
        let objects = self.managed_objects().await?;
        let dev_segment = address.to_bluez_dev_segment();

        let player_path = objects
            .iter()
            .find_map(|(path, ifaces)| {
                if ifaces.contains_key(MEDIA_PLAYER_IFACE) && path.as_str().contains(&dev_segment) {
                    Some(path.as_str().to_owned())
                } else {
                    None
                }
            })
            .ok_or_else(|| BtError::NoMediaPlayer(address.clone()))?;

        let proxy = zbus::Proxy::new(
            &self.connection,
            BLUEZ_SERVICE,
            player_path.as_str(),
            MEDIA_PLAYER_IFACE,
        )
        .await?;
        let _: () = proxy.call(command.dbus_method(), &()).await?;
        Ok(())
    }

    /// Spawns a background D-Bus signal listener pushing real-time Bluetooth
    /// updates (connections, battery changes, RSSI, AVRCP media changes).
    pub async fn spawn_watcher(&self) -> Result<mpsc::Receiver<BtEvent>, BtError> {
        let (tx, rx) = mpsc::channel(64);
        let conn = self.connection.clone();
        let mgr = self.clone();

        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(BLUEZ_SERVICE)?
            .build();
        let mut stream = MessageStream::for_match_rule(rule, &conn, Some(64)).await?;

        tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                let header = msg.header();
                let member = header.member().map(zbus::names::MemberName::as_str);
                let path = header.path().map(zbus::zvariant::ObjectPath::as_str);

                match member {
                    Some("PropertiesChanged") => {
                        if let Some(p) = path
                            && let Some(addr) = BtAddress::from_bluez_path(p)
                            && let Ok(Some(dev)) = mgr.get_device(&addr).await
                            && tx
                                .send(BtEvent::DeviceUpdated(Box::new(dev)))
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                    Some("InterfacesAdded") => {
                        if let Ok((obj_path, _)) = msg.body().deserialize::<(
                            OwnedObjectPath,
                            HashMap<String, HashMap<String, OwnedValue>>,
                        )>() && let Some(addr) = BtAddress::from_bluez_path(obj_path.as_str())
                            && let Ok(Some(dev)) = mgr.get_device(&addr).await
                            && tx
                                .send(BtEvent::DeviceUpdated(Box::new(dev)))
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                    Some("InterfacesRemoved") => {
                        if let Ok((obj_path, ifaces)) =
                            msg.body().deserialize::<(OwnedObjectPath, Vec<String>)>()
                            && ifaces.iter().any(|i| i == DEVICE_IFACE)
                            && let Some(addr) = BtAddress::from_bluez_path(obj_path.as_str())
                            && tx
                                .send(BtEvent::DeviceRemoved { address: addr })
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        });

        Ok(rx)
    }

    async fn resolve_device_path(&self, address: &BtAddress) -> Result<String, BtError> {
        self.get_device(address)
            .await?
            .map(|d| d.object_path)
            .ok_or_else(|| BtError::DeviceNotFound(address.clone()))
    }

    async fn managed_objects(&self) -> Result<ManagedObjects, BtError> {
        let proxy = ObjectManagerProxy::builder(&self.connection)
            .destination(BLUEZ_SERVICE)?
            .path("/")?
            .build()
            .await?;
        let raw = proxy.get_managed_objects().await?;
        let mut out = HashMap::with_capacity(raw.len());
        for (path, ifaces) in raw {
            let mut iface_map = HashMap::with_capacity(ifaces.len());
            for (iface_name, props) in ifaces {
                iface_map.insert(iface_name.as_str().to_owned(), props);
            }
            out.insert(path, iface_map);
        }
        Ok(out)
    }
}

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

fn extract_devices(objects: &ManagedObjects) -> Vec<BtDeviceInfo> {
    // Collect active MediaPlayer1 objects keyed by their parent device path prefix.
    let mut media_by_dev: HashMap<String, BtMediaInfo> = HashMap::new();
    for (path, ifaces) in objects {
        if let Some(player_props) = ifaces.get(MEDIA_PLAYER_IFACE)
            && let Some(addr) = BtAddress::from_bluez_path(path.as_str())
        {
            media_by_dev.insert(addr.as_str().to_owned(), extract_media_info(player_props));
        }
    }

    let mut devices = Vec::new();
    for (path, ifaces) in objects {
        let Some(dev_props) = ifaces.get(DEVICE_IFACE) else {
            continue;
        };
        let Some(raw_addr) = prop_string(dev_props, "Address") else {
            continue;
        };
        let Ok(address) = BtAddress::from_str(&raw_addr) else {
            continue;
        };

        let alias = prop_string(dev_props, "Alias").unwrap_or_else(|| address.to_string());
        let name = prop_string(dev_props, "Name").unwrap_or_else(|| alias.clone());
        let icon = prop_string(dev_props, "Icon");
        let paired = prop_bool(dev_props, "Paired").unwrap_or(false);
        let trusted = prop_bool(dev_props, "Trusted").unwrap_or(false);
        let connected = prop_bool(dev_props, "Connected").unwrap_or(false);
        let blocked = prop_bool(dev_props, "Blocked").unwrap_or(false);
        let rssi = prop_i16(dev_props, "RSSI");
        let tx_power = prop_i16(dev_props, "TxPower");
        let uuids = prop_string_vec(dev_props, "UUIDs");

        let battery_percent = ifaces
            .get(BATTERY_IFACE)
            .and_then(|p| prop_u8(p, "Percentage"));

        let profiles = decode_profile_capabilities(&uuids, battery_percent.is_some());
        let has_rustlink_service = profiles.contains(&BtProfileCapability::RustLinkRfcomm);
        let is_phone = detect_is_phone(icon.as_deref(), &profiles);
        let media = media_by_dev.remove(address.as_str());

        devices.push(BtDeviceInfo {
            address,
            object_path: path.as_str().to_owned(),
            name,
            alias,
            icon,
            is_phone,
            paired,
            trusted,
            connected,
            blocked,
            rssi,
            tx_power,
            battery_percent,
            media,
            profiles,
            uuids,
            has_rustlink_service,
        });
    }

    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(b.is_phone.cmp(&a.is_phone))
            .then(b.paired.cmp(&a.paired))
            .then(a.name.cmp(&b.name))
    });
    devices
}

fn detect_is_phone(icon: Option<&str>, profiles: &[BtProfileCapability]) -> bool {
    if matches!(icon, Some("phone" | "smartphone")) {
        return true;
    }
    profiles.iter().any(|p| {
        matches!(
            p,
            BtProfileCapability::PhonebookAccess
                | BtProfileCapability::MessageAccess
                | BtProfileCapability::AppleNotifications
        )
    })
}

fn extract_media_info(props: &HashMap<String, OwnedValue>) -> BtMediaInfo {
    let mut info = BtMediaInfo {
        player_name: prop_string(props, "Name"),
        status: prop_string(props, "Status"),
        position_ms: prop_u32(props, "Position"),
        ..BtMediaInfo::default()
    };

    if let Some(track_val) = props.get("Track")
        && let Ok(cloned) = track_val.try_clone()
        && let Ok(track_map) = HashMap::<String, OwnedValue>::try_from(cloned)
    {
        info.title = prop_string(&track_map, "Title");
        info.artist = prop_string(&track_map, "Artist");
        info.album = prop_string(&track_map, "Album");
        info.duration_ms = prop_u32(&track_map, "Duration");
    }

    info
}

fn prop_string(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = props.get(key)?;
    <&str>::try_from(&**val).ok().map(ToOwned::to_owned)
}

fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    let val = props.get(key)?;
    bool::try_from(&**val).ok()
}

fn prop_u8(props: &HashMap<String, OwnedValue>, key: &str) -> Option<u8> {
    let val = props.get(key)?;
    u8::try_from(&**val).ok()
}

fn prop_i16(props: &HashMap<String, OwnedValue>, key: &str) -> Option<i16> {
    let val = props.get(key)?;
    i16::try_from(&**val).ok()
}

fn prop_u32(props: &HashMap<String, OwnedValue>, key: &str) -> Option<u32> {
    let val = props.get(key)?;
    u32::try_from(&**val).ok()
}

fn prop_string_vec(props: &HashMap<String, OwnedValue>, key: &str) -> Vec<String> {
    let Some(val) = props.get(key) else {
        return Vec::new();
    };
    let Ok(arr) = <&zbus::zvariant::Array<'_>>::try_from(&**val) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| <&str>::try_from(item).ok().map(ToOwned::to_owned))
        .collect()
}
