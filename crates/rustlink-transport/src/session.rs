use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rustlink_crypto::{
    CertFingerprint, DeviceIdentity, TlsError, build_client_config, build_server_config,
};
use rustlink_protocol::{Envelope, PacketPayload};
use rustls_pki_types::ServerName;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use tokio_util::codec::Framed;

use crate::codec::{CodecError, EnvelopeCodec};

/// Maximum time allowed for TCP connect + TLS 1.3 handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Marker trait for any underlying byte stream capable of carrying a RustLink
/// TLS 1.3 session (TCP socket, Bluetooth RFCOMM socket, or in-memory duplex).
pub trait PeerStream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> PeerStream for T {}

/// Transport-level peer endpoint descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerEndpoint {
    Tcp(SocketAddr),
    Bluetooth(String),
}

impl PeerEndpoint {
    pub const fn as_tcp(&self) -> Option<SocketAddr> {
        match self {
            Self::Tcp(addr) => Some(*addr),
            Self::Bluetooth(_) => None,
        }
    }
}

impl fmt::Display for PeerEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(addr) => write!(f, "tcp://{addr}"),
            Self::Bluetooth(mac) => write!(f, "bt://{mac}"),
        }
    }
}

type BoxedStream = Box<dyn PeerStream>;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("transport I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS setup error: {0}")]
    Tls(#[from] TlsError),
    #[error("codec error: {0}")]
    Codec(#[from] CodecError),
    #[error("peer presented no TLS certificate")]
    MissingPeerCertificate,
    #[error("TLS handshake timed out after {}s", HANDSHAKE_TIMEOUT.as_secs())]
    HandshakeTimeout,
    #[error("invalid TLS server name: {0}")]
    InvalidServerName(String),
}

/// TLS 1.3 mutual-authentication TCP server accepting incoming peer connections.
pub struct TlsServer {
    listener: TcpListener,
    acceptor: TlsAcceptor,
}

impl fmt::Debug for TlsServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsServer")
            .field("local_addr", &self.listener.local_addr().ok())
            .finish_non_exhaustive()
    }
}

impl TlsServer {
    /// Binds a TCP listener on `bind_addr` and prepares the TLS 1.3 mTLS acceptor.
    pub async fn bind(
        bind_addr: SocketAddr,
        identity: &DeviceIdentity,
    ) -> Result<Self, TransportError> {
        let server_cfg = build_server_config(identity)?;
        let listener = TcpListener::bind(bind_addr).await?;
        let acceptor = TlsAcceptor::from(server_cfg);
        Ok(Self { listener, acceptor })
    }

    /// Returns the actual bound local socket address (useful when binding port `0`).
    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.listener.local_addr()?)
    }

    /// Accepts one incoming TCP connection and completes the TLS 1.3 mTLS handshake.
    pub async fn accept(&self) -> Result<PeerSession, TransportError> {
        let (tcp, peer_addr) = self.listener.accept().await?;
        let _ = tcp.set_nodelay(true);
        let boxed: BoxedStream = Box::new(tcp);

        let tls = timeout(HANDSHAKE_TIMEOUT, self.acceptor.accept(boxed))
            .await
            .map_err(|_| TransportError::HandshakeTimeout)??;

        let peer_cert = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certs| certs.first())
            .ok_or(TransportError::MissingPeerCertificate)?;
        let peer_fingerprint = CertFingerprint::from_cert_der(peer_cert.as_ref());

        Ok(PeerSession::new(
            TlsStream::Server(tls),
            PeerEndpoint::Tcp(peer_addr),
            peer_fingerprint,
        ))
    }
}

/// Performs a server-side TLS 1.3 mTLS handshake over any async byte stream
/// (such as a BlueZ Bluetooth RFCOMM socket).
pub async fn accept_tls_stream<S>(
    stream: S,
    endpoint: PeerEndpoint,
    identity: &DeviceIdentity,
) -> Result<PeerSession, TransportError>
where
    S: PeerStream + 'static,
{
    let server_cfg = build_server_config(identity)?;
    let acceptor = TlsAcceptor::from(server_cfg);
    let boxed: BoxedStream = Box::new(stream);

    let tls = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(boxed))
        .await
        .map_err(|_| TransportError::HandshakeTimeout)??;

    let peer_cert = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certs| certs.first())
        .ok_or(TransportError::MissingPeerCertificate)?;
    let peer_fingerprint = CertFingerprint::from_cert_der(peer_cert.as_ref());

    Ok(PeerSession::new(
        TlsStream::Server(tls),
        endpoint,
        peer_fingerprint,
    ))
}

/// Performs a client-side TLS 1.3 mTLS handshake over any async byte stream.
pub async fn connect_tls_stream<S>(
    stream: S,
    endpoint: PeerEndpoint,
    identity: &DeviceIdentity,
) -> Result<PeerSession, TransportError>
where
    S: PeerStream + 'static,
{
    let client_cfg = build_client_config(identity)?;
    let connector = TlsConnector::from(client_cfg);
    let server_name = ServerName::try_from("peer.rustlink.local")
        .map_err(|err| TransportError::InvalidServerName(err.to_string()))?;
    let boxed: BoxedStream = Box::new(stream);

    let tls = timeout(HANDSHAKE_TIMEOUT, connector.connect(server_name, boxed))
        .await
        .map_err(|_| TransportError::HandshakeTimeout)??;

    let peer_cert = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certs| certs.first())
        .ok_or(TransportError::MissingPeerCertificate)?;
    let peer_fingerprint = CertFingerprint::from_cert_der(peer_cert.as_ref());

    Ok(PeerSession::new(
        TlsStream::Client(tls),
        endpoint,
        peer_fingerprint,
    ))
}

/// Dials a remote peer over TCP and completes a TLS 1.3 mutual-authentication handshake.
pub async fn connect_tls(
    addr: SocketAddr,
    identity: &DeviceIdentity,
) -> Result<PeerSession, TransportError> {
    let tcp = timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| TransportError::HandshakeTimeout)??;
    let _ = tcp.set_nodelay(true);
    connect_tls_stream(tcp, PeerEndpoint::Tcp(addr), identity).await
}

/// Authenticated, encrypted, length-prefixed RustLink peer session over TLS 1.3.
pub struct PeerSession {
    framed: Framed<TlsStream<BoxedStream>, EnvelopeCodec>,
    peer_endpoint: PeerEndpoint,
    peer_fingerprint: CertFingerprint,
    next_id: Arc<AtomicU64>,
}

impl fmt::Debug for PeerSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerSession")
            .field("peer_endpoint", &self.peer_endpoint)
            .field("peer_fingerprint", &self.peer_fingerprint)
            .finish_non_exhaustive()
    }
}

impl PeerSession {
    fn new(
        stream: TlsStream<BoxedStream>,
        peer_endpoint: PeerEndpoint,
        peer_fingerprint: CertFingerprint,
    ) -> Self {
        Self {
            framed: Framed::new(stream, EnvelopeCodec),
            peer_endpoint,
            peer_fingerprint,
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub const fn peer_endpoint(&self) -> &PeerEndpoint {
        &self.peer_endpoint
    }

    pub const fn peer_addr(&self) -> Option<SocketAddr> {
        self.peer_endpoint.as_tcp()
    }

    pub const fn peer_fingerprint(&self) -> CertFingerprint {
        self.peer_fingerprint
    }

    pub async fn send(&mut self, payload: PacketPayload) -> Result<u64, TransportError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let env = Envelope::new(id, payload);
        self.framed.send(env).await?;
        Ok(id)
    }

    /// Receives the next [`Envelope`], or `Ok(None)` on clean EOF.
    pub async fn recv(&mut self) -> Result<Option<Envelope>, TransportError> {
        match self.framed.next().await {
            Some(Ok(env)) => Ok(Some(env)),
            Some(Err(err)) => Err(TransportError::Codec(err)),
            None => Ok(None),
        }
    }

    /// Splits this session into independent write and read halves for concurrent I/O.
    pub fn into_split(self) -> (SessionWriter, SessionReader) {
        let (sink, stream) = self.framed.split();
        (
            SessionWriter {
                sink,
                next_id: self.next_id,
            },
            SessionReader { stream },
        )
    }
}

/// Write half of a split [`PeerSession`].
pub struct SessionWriter {
    sink: SplitSink<Framed<TlsStream<BoxedStream>, EnvelopeCodec>, Envelope>,
    next_id: Arc<AtomicU64>,
}

impl fmt::Debug for SessionWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionWriter").finish_non_exhaustive()
    }
}

impl SessionWriter {
    pub async fn send(&mut self, payload: PacketPayload) -> Result<u64, TransportError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let env = Envelope::new(id, payload);
        self.sink.send(env).await?;
        Ok(id)
    }

    pub async fn close(&mut self) -> Result<(), TransportError> {
        self.sink.close().await?;
        Ok(())
    }
}

/// Read half of a split [`PeerSession`].
pub struct SessionReader {
    stream: SplitStream<Framed<TlsStream<BoxedStream>, EnvelopeCodec>>,
}

impl fmt::Debug for SessionReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionReader").finish_non_exhaustive()
    }
}

impl SessionReader {
    pub async fn recv(&mut self) -> Result<Option<Envelope>, TransportError> {
        match self.stream.next().await {
            Some(Ok(env)) => Ok(Some(env)),
            Some(Err(err)) => Err(TransportError::Codec(err)),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use rustlink_protocol::DeviceId;

    use super::*;

    #[tokio::test]
    async fn mutual_tls13_ping_pong_exchange() {
        let server_id = DeviceIdentity::generate(DeviceId::generate());
        let client_id = DeviceIdentity::generate(DeviceId::generate());
        assert!(server_id.is_ok() && client_id.is_ok());

        if let (Ok(server_id), Ok(client_id)) = (server_id, client_id) {
            let bind_addr = SocketAddr::from(([127, 0, 0, 1], 0));
            let server = TlsServer::bind(bind_addr, &server_id).await;
            assert!(server.is_ok());

            if let Ok(server) = server {
                let addr = server.local_addr();
                assert!(addr.is_ok());
                if let Ok(addr) = addr {
                    let expected_client_fp = client_id.fingerprint();
                    let expected_server_fp = server_id.fingerprint();

                    let server_task = tokio::spawn(async move {
                        let mut session = server.accept().await?;
                        assert_eq!(session.peer_fingerprint(), expected_client_fp);
                        if let Some(env) = session.recv().await?
                            && let PacketPayload::Ping { nonce, message } = env.payload
                        {
                            session.send(PacketPayload::Pong { nonce, message }).await?;
                        }
                        Ok::<_, TransportError>(())
                    });

                    let client = connect_tls(addr, &client_id).await;
                    assert!(client.is_ok());
                    if let Ok(mut client) = client {
                        assert_eq!(client.peer_fingerprint(), expected_server_fp);
                        let sent = client
                            .send(PacketPayload::Ping {
                                nonce: 777,
                                message: Some("real-time!".to_owned()),
                            })
                            .await;
                        assert!(sent.is_ok());

                        let reply = client.recv().await;
                        assert!(matches!(
                            reply,
                            Ok(Some(Envelope {
                                payload: PacketPayload::Pong {
                                    nonce: 777,
                                    ref message,
                                },
                                ..
                            })) if message.as_deref() == Some("real-time!")
                        ));
                    }

                    let join = server_task.await;
                    assert!(matches!(join, Ok(Ok(()))));
                }
            }
        }
    }

    #[tokio::test]
    async fn mutual_tls13_over_generic_duplex_stream() {
        let server_id = DeviceIdentity::generate(DeviceId::generate());
        let client_id = DeviceIdentity::generate(DeviceId::generate());
        assert!(server_id.is_ok() && client_id.is_ok());

        if let (Ok(server_id), Ok(client_id)) = (server_id, client_id) {
            let (srv_pipe, cli_pipe) = tokio::io::duplex(16 * 1024);

            let srv = tokio::spawn(async move {
                let mut session = accept_tls_stream(
                    srv_pipe,
                    PeerEndpoint::Bluetooth("AA:BB:CC:DD:EE:FF".to_owned()),
                    &server_id,
                )
                .await?;
                if let Some(env) = session.recv().await?
                    && let PacketPayload::Ping { nonce, message } = env.payload
                {
                    session.send(PacketPayload::Pong { nonce, message }).await?;
                }
                Ok::<_, TransportError>(())
            });

            let cli = connect_tls_stream(
                cli_pipe,
                PeerEndpoint::Bluetooth("11:22:33:44:55:66".to_owned()),
                &client_id,
            )
            .await;
            assert!(cli.is_ok());
            if let Ok(mut cli) = cli {
                assert!(
                    cli.send(PacketPayload::Ping {
                        nonce: 42,
                        message: Some("over-bluetooth".to_owned()),
                    })
                    .await
                    .is_ok()
                );
                let reply = cli.recv().await;
                assert!(matches!(
                    reply,
                    Ok(Some(Envelope {
                        payload: PacketPayload::Pong {
                            nonce: 42,
                            ref message,
                        },
                        ..
                    })) if message.as_deref() == Some("over-bluetooth")
                ));
            }
            assert!(matches!(srv.await, Ok(Ok(()))));
        }
    }
}
