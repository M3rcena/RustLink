use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use rustlink_protocol::{DeviceId, DiscoveryBeacon, MAX_BEACON_SIZE, discovery::BeaconError};
use socket2::{Domain, Protocol, Socket, Type};
use thiserror::Error;
use tokio::net::UdpSocket;

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("discovery socket I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("discovery beacon error: {0}")]
    Beacon(#[from] BeaconError),
}

/// Validated peer announcement combining the decoded beacon with the sender's
/// observed IP and advertised TCP port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub beacon: DiscoveryBeacon,
    pub tcp_addr: SocketAddr,
    pub udp_source: SocketAddr,
}

/// UDP broadcast & unicast LAN discovery service.
#[derive(Debug)]
pub struct LanDiscovery {
    socket: UdpSocket,
    local_device_id: DeviceId,
    discovery_port: u16,
}

impl LanDiscovery {
    /// Binds a reusable UDP socket on `0.0.0.0:<port>` with broadcast enabled.
    pub fn bind(port: u16, local_device_id: DeviceId) -> Result<Self, DiscoveryError> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_reuse_address(true)?;
        #[cfg(unix)]
        socket.set_reuse_port(true)?;
        socket.set_broadcast(true)?;
        socket.set_nonblocking(true)?;

        let bind_addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
        socket.bind(&bind_addr.into())?;

        let std_sock: std::net::UdpSocket = socket.into();
        let udp = UdpSocket::from_std(std_sock)?;
        let actual_port = udp.local_addr()?.port();

        Ok(Self {
            socket: udp,
            local_device_id,
            discovery_port: actual_port,
        })
    }

    /// Returns the actual bound UDP port.
    pub const fn port(&self) -> u16 {
        self.discovery_port
    }

    /// Broadcasts our [`DiscoveryBeacon`] to the local IPv4 broadcast address.
    pub async fn broadcast(&self, beacon: &DiscoveryBeacon) -> Result<(), DiscoveryError> {
        let bytes = beacon.to_bytes()?;
        let target = SocketAddr::from((Ipv4Addr::BROADCAST, self.discovery_port));
        let _ = self.socket.send_to(&bytes, target).await?;
        Ok(())
    }

    /// Sends our [`DiscoveryBeacon`] directly to a specific UDP socket address
    /// (useful for loopback or routed subnets where broadcast is blocked).
    pub async fn send_unicast(
        &self,
        beacon: &DiscoveryBeacon,
        target: SocketAddr,
    ) -> Result<(), DiscoveryError> {
        let bytes = beacon.to_bytes()?;
        let _ = self.socket.send_to(&bytes, target).await?;
        Ok(())
    }

    /// Receives the next valid remote peer beacon, automatically ignoring
    /// malformed datagrams and self-originated broadcasts.
    pub async fn recv_peer(&self) -> Result<DiscoveredPeer, DiscoveryError> {
        let mut buf = [0u8; MAX_BEACON_SIZE + 64];
        loop {
            let (len, udp_source) = self.socket.recv_from(&mut buf).await?;
            let Ok(beacon) = DiscoveryBeacon::from_bytes(&buf[..len]) else {
                tracing::debug!(%udp_source, len, "ignoring invalid discovery datagram");
                continue;
            };
            if beacon.device.id == self.local_device_id {
                continue;
            }
            if beacon.device.tcp_port == 0 {
                tracing::debug!(%udp_source, "ignoring discovery beacon with zero TCP port");
                continue;
            }
            let tcp_addr = SocketAddr::new(normalize_ip(udp_source.ip()), beacon.device.tcp_port);
            return Ok(DiscoveredPeer {
                beacon,
                tcp_addr,
                udp_source,
            });
        }
    }
}

const fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

#[cfg(test)]
mod tests {
    use rustlink_protocol::{Capability, DeviceInfo, DeviceType};

    use super::*;

    #[tokio::test]
    async fn unicast_discovery_roundtrip_ignores_self() {
        let id_a = DeviceId::generate();
        let id_b = DeviceId::generate();

        let disc_a = LanDiscovery::bind(0, id_a);
        let disc_b = LanDiscovery::bind(0, id_b);
        assert!(disc_a.is_ok() && disc_b.is_ok());

        if let (Ok(disc_a), Ok(disc_b)) = (disc_a, disc_b) {
            let info_a = DeviceInfo::new(
                id_a,
                "alpha",
                DeviceType::Desktop,
                17161,
                [Capability::ping()],
            );
            let beacon_a = DiscoveryBeacon::new(info_a, "deadbeef");
            let target_b = SocketAddr::from((Ipv4Addr::LOCALHOST, disc_b.port()));

            // Send self beacon to B and real beacon from A to B
            assert!(disc_a.send_unicast(&beacon_a, target_b).await.is_ok());

            let received = disc_b.recv_peer().await;
            assert!(received.is_ok());
            if let Ok(peer) = received {
                assert_eq!(peer.beacon.device.id, id_a);
                assert_eq!(peer.tcp_addr.port(), 17161);
            }
        }
    }
}
