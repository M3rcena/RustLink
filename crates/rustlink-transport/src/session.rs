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
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use tokio_util::codec::Framed;

use crate::codec::{CodecError, EnvelopeCodec};

/// Maximum time allowed for TCP connect + TLS 1.3 handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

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

        let tls = timeout(HANDSHAKE_TIMEOUT, self.acceptor.accept(tcp))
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
            peer_addr,
            peer_fingerprint,
        ))
    }
}

/// Dials a remote peer over TCP and completes a TLS 1.3 mutual-authentication handshake.
pub async fn connect_tls(
    addr: SocketAddr,
    identity: &DeviceIdentity,
) -> Result<PeerSession, TransportError> {
    let client_cfg = build_client_config(identity)?;
    let connector = TlsConnector::from(client_cfg);
    let server_name = ServerName::try_from("peer.rustlink.local")
        .map_err(|err| TransportError::InvalidServerName(err.to_string()))?;

    let tcp = timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| TransportError::HandshakeTimeout)??;
    let _ = tcp.set_nodelay(true);

    let tls = timeout(HANDSHAKE_TIMEOUT, connector.connect(server_name, tcp))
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
        addr,
        peer_fingerprint,
    ))
}

/// Authenticated, encrypted, length-prefixed RustLink peer session over TLS 1.3.
#[derive(Debug)]
pub struct PeerSession {
    framed: Framed<TlsStream<TcpStream>, EnvelopeCodec>,
    peer_addr: SocketAddr,
    peer_fingerprint: CertFingerprint,
    next_id: Arc<AtomicU64>,
}

impl PeerSession {
    fn new(
        stream: TlsStream<TcpStream>,
        peer_addr: SocketAddr,
        peer_fingerprint: CertFingerprint,
    ) -> Self {
        Self {
            framed: Framed::new(stream, EnvelopeCodec),
            peer_addr,
            peer_fingerprint,
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub const fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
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
#[derive(Debug)]
pub struct SessionWriter {
    sink: SplitSink<Framed<TlsStream<TcpStream>, EnvelopeCodec>, Envelope>,
    next_id: Arc<AtomicU64>,
}

impl SessionWriter {
    /// Sends a typed payload wrapped in a fresh [`Envelope`].
    pub async fn send(&mut self, payload: PacketPayload) -> Result<u64, TransportError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let env = Envelope::new(id, payload);
        self.sink.send(env).await?;
        Ok(id)
    }

    /// Closes the underlying TLS write half gracefully.
    pub async fn close(&mut self) -> Result<(), TransportError> {
        self.sink.close().await?;
        Ok(())
    }
}

/// Read half of a split [`PeerSession`].
#[derive(Debug)]
pub struct SessionReader {
    stream: SplitStream<Framed<TlsStream<TcpStream>, EnvelopeCodec>>,
}

impl SessionReader {
    /// Reads the next [`Envelope`], or `Ok(None)` on clean EOF.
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
}
