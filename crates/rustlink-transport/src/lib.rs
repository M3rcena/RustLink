//! Encrypted TLS 1.3 peer transport (TCP/Wi-Fi and Bluetooth RFCOMM) and LAN UDP discovery.

pub mod codec;
pub mod discovery;
pub mod session;

pub use codec::EnvelopeCodec;
pub use discovery::{DiscoveredPeer, DiscoveryError, LanDiscovery};
pub use session::{
    PeerEndpoint, PeerSession, PeerStream, SessionReader, SessionWriter, TlsServer, TransportError,
    accept_tls_stream, connect_tls, connect_tls_stream,
};
