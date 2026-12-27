use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustlink_bluetooth::{
    BluezManager, BtAddress, BtEvent, BtMediaCommand, RUSTLINK_BT_SERVICE_UUID, RfcommProfileServer,
};
use rustlink_core::{
    AppPaths, CallLogStore, CallsFeature, ConfigError, DaemonConfig, DeviceRegistry, EventBus,
    FeatureContext, FeatureOutcome, FeatureRegistry, LinkEvent, MediaFeature, MediaStore,
    MessagesFeature, NotificationStore, NotificationsFeature, PairingState, PathsError, SmsStore,
    TelemetryFeature, TelemetryStore, collect_host_telemetry,
};
use rustlink_crypto::{
    CertFingerprint, DeviceIdentity, IdentityError, TrustError, TrustStore,
    trust::VerificationOutcome,
};
use rustlink_ipc::{
    BtStatusInfo, DaemonStatus, IpcError, IpcRequest, IpcResponse, IpcServer, LinkedPhoneInfo,
    PeerTelemetryInfo, read_message, write_message,
};
use rustlink_protocol::{
    Capability, DeviceId, DeviceInfo, DiscoveryBeacon, MediaControlAction, PROTOCOL_VERSION,
    PacketPayload, SmsSendRequest,
};
use rustlink_transport::{
    DiscoveryError, LanDiscovery, PeerEndpoint, PeerSession, TlsServer, TransportError,
    accept_tls_stream, connect_tls,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::net::UnixStream;
use tokio::sync::{Mutex, RwLock, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const SESSION_CHANNEL_CAPACITY: usize = 64;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const PING_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error(transparent)]
    Paths(#[from] PathsError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error(transparent)]
    Trust(#[from] TrustError),
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Discovery(#[from] DiscoveryError),
    #[error(transparent)]
    Ipc(#[from] IpcError),
}

#[derive(Debug)]
struct PongOutcome {
    rtt_ms: u64,
    message: Option<String>,
}

type PendingPingMap = Arc<Mutex<HashMap<u64, (Instant, oneshot::Sender<PongOutcome>)>>>;

#[derive(Debug)]
struct ActiveSession {
    tx: mpsc::Sender<PacketPayload>,
    peer_info: DeviceInfo,
    peer_fingerprint: CertFingerprint,
    bt_address: Option<BtAddress>,
    trusted: Arc<AtomicBool>,
    pending_pings: PendingPingMap,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredLinkedPhone {
    address: BtAddress,
    name: String,
    linked_at_secs: u64,
    #[serde(default = "default_true")]
    was_bt_paired: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug)]
struct LinkedPhoneStore {
    path: PathBuf,
    current: std::sync::RwLock<Option<StoredLinkedPhone>>,
}

impl LinkedPhoneStore {
    fn open(path: PathBuf) -> Self {
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<StoredLinkedPhone>(&raw).ok());
        Self {
            path,
            current: std::sync::RwLock::new(loaded),
        }
    }

    fn get(&self) -> Option<StoredLinkedPhone> {
        self.current.read().ok().and_then(|g| g.clone())
    }

    fn set(&self, record: StoredLinkedPhone) -> Result<(), String> {
        if let Some(parent) = self.path.parent()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, json).map_err(|e| e.to_string())?;
        if let Ok(mut guard) = self.current.write() {
            *guard = Some(record);
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        if self.path.exists() {
            std::fs::remove_file(&self.path).map_err(|e| e.to_string())?;
        }
        if let Ok(mut guard) = self.current.write() {
            *guard = None;
        }
        Ok(())
    }
}

/// Shared state accessible to transport, discovery, and IPC tasks.
#[derive(Debug)]
struct DaemonState {
    config: DaemonConfig,
    identity: Arc<DeviceIdentity>,
    trust_store: TrustStore,
    linked_phone: LinkedPhoneStore,
    devices: DeviceRegistry,
    features: FeatureRegistry,
    telemetry_store: TelemetryStore,
    notification_store: NotificationStore,
    call_log_store: CallLogStore,
    sms_store: SmsStore,
    media_store: MediaStore,
    event_bus: EventBus,
    sessions: RwLock<HashMap<DeviceId, Arc<ActiveSession>>>,
    tcp_addr: SocketAddr,
    discovery_port: Option<u16>,
    bluetooth: Option<BluezManager>,
    bluetooth_rfcomm_registered: bool,
    ping_nonce: AtomicU64,
}

impl DaemonState {
    fn local_device_info(&self) -> DeviceInfo {
        DeviceInfo::new(
            self.identity.device_id(),
            &self.config.device_name,
            self.config.device_type,
            self.tcp_addr.port(),
            self.features.advertised_capabilities(),
        )
    }

    fn status(&self) -> DaemonStatus {
        let connected_peers = self.sessions.try_read().map_or(0, |guard| guard.len());
        let trusted_peers = self.trust_store.list().map_or(0, |list| list.len());

        DaemonStatus {
            device_id: self.identity.device_id(),
            device_name: self.config.device_name.clone(),
            device_type: self.config.device_type,
            fingerprint: self.identity.fingerprint(),
            tcp_addr: self.tcp_addr,
            discovery_port: self.discovery_port,
            protocol_version: PROTOCOL_VERSION,
            features: self.features.list_metadata(),
            connected_peers,
            trusted_peers,
            bluetooth_available: self.bluetooth.is_some(),
            bluetooth_rfcomm_registered: self.bluetooth_rfcomm_registered,
            linked_phone: self.linked_phone.get().map(|p| p.address),
        }
    }

    async fn get_session(&self, device_id: &DeviceId) -> Option<Arc<ActiveSession>> {
        let guard = self.sessions.read().await;
        guard.get(device_id).cloned()
    }

    async fn exchange_hello(
        &self,
        session: &mut PeerSession,
    ) -> Result<(DeviceInfo, bool), String> {
        let peer_fp = session.peer_fingerprint();
        session
            .send(PacketPayload::Hello {
                device: self.local_device_info(),
            })
            .await
            .map_err(|err| format!("failed to send hello: {err}"))?;

        let hello_env = timeout(HELLO_TIMEOUT, session.recv())
            .await
            .map_err(|_| "timed out waiting for peer hello".to_owned())?
            .map_err(|err| format!("error reading peer hello: {err}"))?
            .ok_or_else(|| "peer closed connection before hello".to_owned())?;

        let PacketPayload::Hello { device: peer_info } = hello_env.payload else {
            return Err("expected Hello as first wire packet".to_owned());
        };

        if peer_info.id == self.identity.device_id() {
            return Err("refusing loopback connection to self".to_owned());
        }

        let trusted = match self.trust_store.verify_peer(&peer_info.id, peer_fp) {
            Ok(VerificationOutcome::Trusted) => true,
            Ok(VerificationOutcome::Unknown) => false,
            Ok(VerificationOutcome::FingerprintMismatch { expected }) => {
                tracing::warn!(
                    device_id = %peer_info.id,
                    expected = %expected.short_display(),
                    presented = %peer_fp.short_display(),
                    "REJECTED peer with mismatched certificate fingerprint"
                );
                let _ = session
                    .send(PacketPayload::Disconnect {
                        reason: Some("certificate fingerprint mismatch".to_owned()),
                    })
                    .await;
                return Err("certificate fingerprint mismatch for paired device".to_owned());
            }
            Err(err) => return Err(format!("trust store verification failed: {err}")),
        };

        Ok((peer_info, trusted))
    }

    async fn register_session(
        self: &Arc<Self>,
        mut session: PeerSession,
    ) -> Result<Arc<ActiveSession>, String> {
        let peer_addr = session.peer_addr();
        let bt_address = match session.peer_endpoint() {
            PeerEndpoint::Bluetooth(raw) => BtAddress::from_str(raw).ok(),
            PeerEndpoint::Tcp(_) => None,
        };
        let transport_label = session.peer_endpoint().to_string();
        let peer_fp = session.peer_fingerprint();
        let (peer_info, trusted) = self.exchange_hello(&mut session).await?;

        let (mut writer, mut reader) = session.into_split();
        let (tx, mut rx) = mpsc::channel::<PacketPayload>(SESSION_CHANNEL_CAPACITY);

        let active = Arc::new(ActiveSession {
            tx,
            peer_info: peer_info.clone(),
            peer_fingerprint: peer_fp,
            bt_address,
            trusted: Arc::new(AtomicBool::new(trusted)),
            pending_pings: Arc::new(Mutex::new(HashMap::new())),
        });

        self.sessions
            .write()
            .await
            .insert(peer_info.id, Arc::clone(&active));

        self.devices
            .mark_connected(&peer_info, peer_addr, peer_fp, trusted);
        self.event_bus.publish(LinkEvent::DeviceConnected {
            device_id: peer_info.id,
            name: peer_info.name.clone(),
            address: peer_addr,
            transport: transport_label.clone(),
            trusted,
        });

        tracing::info!(
            device_id = %peer_info.id,
            name = %peer_info.name,
            transport = %transport_label,
            trusted,
            "peer TLS 1.3 session established"
        );

        if trusted {
            push_initial_telemetry(&active);
        }

        let peer_id = peer_info.id;
        let writer_task = tokio::spawn(async move {
            while let Some(payload) = rx.recv().await {
                if let Err(err) = writer.send(payload).await {
                    tracing::debug!(%peer_id, %err, "peer session write ended");
                    break;
                }
            }
            let _ = writer.close().await;
        });

        let hb_secs = self.config.heartbeat_interval_secs.max(5);
        let hb_tx = active.tx.clone();
        let hb_task = tokio::spawn(async move {
            let mut seq = 0u64;
            let mut interval = tokio::time::interval(Duration::from_secs(hb_secs));
            interval.tick().await;
            loop {
                interval.tick().await;
                seq = seq.saturating_add(1);
                if hb_tx.send(PacketPayload::Heartbeat { seq }).await.is_err() {
                    break;
                }
            }
        });

        let state = Arc::clone(self);
        let session_ref = Arc::clone(&active);
        tokio::spawn(async move {
            let mut disconnect_reason = None;
            loop {
                match reader.recv().await {
                    Ok(Some(env)) => {
                        if let Some(reason) = state
                            .handle_incoming_payload(&session_ref, env.payload)
                            .await
                        {
                            disconnect_reason = Some(reason);
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::debug!(%peer_id, %err, "peer session read error");
                        disconnect_reason = Some(err.to_string());
                        break;
                    }
                }
            }

            hb_task.abort();
            writer_task.abort();
            state
                .cleanup_session(peer_id, &session_ref, disconnect_reason)
                .await;
        });

        Ok(active)
    }

    async fn cleanup_session(
        &self,
        peer_id: DeviceId,
        session_ref: &Arc<ActiveSession>,
        disconnect_reason: Option<String>,
    ) {
        // Release the write lock before updating the device registry or emitting
        // events so callbacks never contend with session lookup readers.
        let mut sessions = self.sessions.write().await;
        if let Some(current) = sessions.get(&peer_id)
            && Arc::ptr_eq(current, session_ref)
        {
            sessions.remove(&peer_id);
            drop(sessions);
            self.devices.mark_disconnected(&peer_id);
            self.telemetry_store.remove(&peer_id);
            self.notification_store.clear_for_peer(&peer_id);
            self.call_log_store.clear_for_peer(&peer_id);
            self.sms_store.clear_for_peer(&peer_id);
            self.media_store.remove(&peer_id);
            self.event_bus.publish(LinkEvent::DeviceDisconnected {
                device_id: peer_id,
                reason: disconnect_reason,
            });
            tracing::info!(%peer_id, "peer session closed");
        }
    }

    /// Processes one wire packet. Returns `Some(reason)` if the session should terminate.
    async fn handle_incoming_payload(
        self: &Arc<Self>,
        session: &Arc<ActiveSession>,
        payload: PacketPayload,
    ) -> Option<String> {
        let peer_id = session.peer_info.id;
        let is_trusted = session.trusted.load(Ordering::Acquire);

        match payload {
            PacketPayload::Hello { .. } | PacketPayload::Heartbeat { .. } => None,
            PacketPayload::Disconnect { reason } => {
                Some(reason.unwrap_or_else(|| "peer disconnected".to_owned()))
            }
            PacketPayload::PairRequest { device } => {
                self.on_pair_request(session, device);
                None
            }
            PacketPayload::PairResponse { accepted, reason } => {
                self.on_pair_response(session, accepted, reason.as_deref());
                None
            }
            PacketPayload::Unpair { reason } => {
                let _ = self.trust_store.revoke_peer(&peer_id);
                session.trusted.store(false, Ordering::Release);
                self.devices
                    .set_pairing_state(&peer_id, PairingState::Unpaired);
                if let Some(bt_addr) = &session.bt_address
                    && self
                        .linked_phone
                        .get()
                        .is_some_and(|p| p.address == *bt_addr)
                {
                    let _ = self.linked_phone.clear();
                }
                self.event_bus
                    .publish(LinkEvent::DeviceUnpaired { device_id: peer_id });
                tracing::info!(%peer_id, ?reason, "peer revoked pairing; unlinked device");
                Some(reason.unwrap_or_else(|| "peer unpaired".to_owned()))
            }
            PacketPayload::Ping { nonce, message } => {
                self.on_ping(session, is_trusted, nonce, message).await;
                None
            }
            PacketPayload::Pong { nonce, message } => {
                self.on_pong(session, is_trusted, nonce, message).await;
                None
            }
            PacketPayload::Feature {
                capability,
                action,
                body,
            } => {
                self.on_feature_packet(session, is_trusted, capability, action, body)
                    .await;
                None
            }
        }
    }

    fn on_pair_request(&self, session: &Arc<ActiveSession>, device: DeviceInfo) {
        let peer_id = session.peer_info.id;
        let code = self
            .identity
            .fingerprint()
            .pairing_code(&session.peer_fingerprint)
            .to_string();
        self.devices.set_pairing_state(
            &peer_id,
            PairingState::PendingIncoming {
                pairing_code: code.clone(),
            },
        );
        self.event_bus.publish(LinkEvent::PairingRequested {
            device_id: peer_id,
            name: device.name,
            pairing_code: code.clone(),
            incoming: true,
        });
        tracing::info!(%peer_id, pairing_code = %code, "incoming pairing request received");
    }

    fn on_pair_response(&self, session: &Arc<ActiveSession>, accepted: bool, reason: Option<&str>) {
        let peer_id = session.peer_info.id;
        let pending = self
            .devices
            .get(&peer_id)
            .is_some_and(|rec| matches!(rec.pairing, PairingState::PendingOutgoing { .. }));
        if !pending {
            tracing::warn!(%peer_id, "ignoring unexpected PairResponse");
            return;
        }

        if accepted {
            if let Err(err) = self.trust_store.trust_peer(
                peer_id,
                &session.peer_info.name,
                session.peer_fingerprint,
            ) {
                tracing::error!(%peer_id, %err, "failed to persist trusted peer");
                return;
            }
            session.trusted.store(true, Ordering::Release);
            self.devices
                .set_pairing_state(&peer_id, PairingState::Paired);
            push_initial_telemetry(session);
            tracing::info!(%peer_id, "pairing accepted and certificate pinned");
        } else {
            self.devices
                .set_pairing_state(&peer_id, PairingState::Unpaired);
            tracing::info!(%peer_id, ?reason, "pairing rejected by remote peer");
        }

        self.event_bus.publish(LinkEvent::PairingCompleted {
            device_id: peer_id,
            name: session.peer_info.name.clone(),
            accepted,
        });
    }

    async fn on_ping(
        &self,
        session: &Arc<ActiveSession>,
        is_trusted: bool,
        nonce: u64,
        message: Option<String>,
    ) {
        let peer_id = session.peer_info.id;
        if !is_trusted {
            tracing::warn!(%peer_id, "rejected Ping from untrusted peer");
            return;
        }
        self.event_bus.publish(LinkEvent::PingReceived {
            device_id: peer_id,
            nonce,
            message: message.clone(),
        });
        let _ = session
            .tx
            .send(PacketPayload::Pong { nonce, message })
            .await;
    }

    async fn on_pong(
        &self,
        session: &Arc<ActiveSession>,
        is_trusted: bool,
        nonce: u64,
        message: Option<String>,
    ) {
        let peer_id = session.peer_info.id;
        if !is_trusted {
            tracing::warn!(%peer_id, "rejected Pong from untrusted peer");
            return;
        }
        let rtt_ms = {
            let mut pending = session.pending_pings.lock().await;
            pending.remove(&nonce).map(|(started, waiter)| {
                let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let _ = waiter.send(PongOutcome {
                    rtt_ms: elapsed,
                    message: message.clone(),
                });
                elapsed
            })
        };
        if let Some(rtt) = rtt_ms {
            self.devices.record_rtt(&peer_id, rtt);
        }
        self.event_bus.publish(LinkEvent::PongReceived {
            device_id: peer_id,
            nonce,
            rtt_ms,
            message,
        });
    }

    async fn on_feature_packet(
        &self,
        session: &Arc<ActiveSession>,
        is_trusted: bool,
        capability: Capability,
        action: String,
        body: Value,
    ) {
        let peer_id = session.peer_info.id;
        if !is_trusted {
            let mid_pairing = self.devices.get(&peer_id).is_some_and(|r| {
                matches!(
                    r.pairing,
                    PairingState::PendingIncoming { .. } | PairingState::PendingOutgoing { .. }
                )
            });
            tracing::warn!(%peer_id, %capability, "rejected Feature packet from untrusted peer");
            if !mid_pairing {
                // Notify peers that think they are still paired (e.g. unpaired on Linux
                // while offline) so they automatically unlink back to the linking screen.
                let _ = session
                    .tx
                    .send(PacketPayload::Unpair {
                        reason: Some("device was unpaired on Linux".to_owned()),
                    })
                    .await;
            }
            return;
        }
        let ctx = FeatureContext::new(self.identity.device_id(), self.event_bus.clone());
        match self
            .features
            .dispatch(&ctx, peer_id, &capability, &action, &body)
            .await
        {
            Ok(Some(FeatureOutcome::Reply(reply))) => {
                let _ = session.tx.send(reply).await;
            }
            Ok(Some(FeatureOutcome::Handled)) => {}
            Ok(None) => {
                tracing::debug!(%peer_id, %capability, "received packet for unregistered capability");
            }
            Err(err) => {
                tracing::warn!(%peer_id, %capability, %action, %err, "feature handler failed");
            }
        }
    }

    /// Ensures an active TLS 1.3 session exists for `device_id`, dialing its
    /// discovered address if needed.
    async fn ensure_session(
        self: &Arc<Self>,
        device_id: DeviceId,
    ) -> Result<Arc<ActiveSession>, String> {
        if let Some(existing) = self.get_session(&device_id).await {
            return Ok(existing);
        }

        let addr = self
            .devices
            .get(&device_id)
            .and_then(|rec| rec.address)
            .ok_or_else(|| {
                format!("device {device_id} is not connected and has no known address")
            })?;

        let tls = connect_tls(addr, &self.identity)
            .await
            .map_err(|err| format!("failed to connect to {addr}: {err}"))?;
        let session = self.register_session(tls).await?;
        if session.peer_info.id != device_id {
            return Err(format!(
                "address {addr} answered as device {}, expected {device_id}",
                session.peer_info.id
            ));
        }
        Ok(session)
    }

    async fn handle_ipc_request(self: &Arc<Self>, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::Status => IpcResponse::Status(self.status()),
            IpcRequest::ListDevices => IpcResponse::Devices(self.devices.list()),
            IpcRequest::Connect { address } => self.ipc_connect(address).await,
            IpcRequest::Pair { device_id } => self.ipc_pair(device_id).await,
            IpcRequest::AcceptPair { device_id } => self.ipc_accept_pair(device_id).await,
            IpcRequest::RejectPair { device_id, reason } => {
                self.ipc_reject_pair(device_id, reason).await
            }
            IpcRequest::Unpair { device_id } => self.ipc_unpair(device_id).await,
            IpcRequest::Ping { device_id, message } => self.ipc_ping(device_id, message).await,
            IpcRequest::FeatureAction {
                device_id,
                capability,
                action,
                body,
            } => {
                self.send_feature_action(device_id, capability, action, body)
                    .await
            }
            IpcRequest::SubscribeEvents => IpcResponse::Subscribed,
            IpcRequest::BtStatus => self.ipc_bt_status().await,
            IpcRequest::BtScan { enabled } => self.ipc_bt_scan(enabled).await,
            IpcRequest::BtDevices => self.ipc_bt_devices().await,
            IpcRequest::BtInspect { address } => self.ipc_bt_inspect(&address).await,
            IpcRequest::BtPair { address } => self.ipc_bt_pair(&address).await,
            IpcRequest::BtConnect { address } => self.ipc_bt_connect(&address).await,
            IpcRequest::BtDisconnect { address } => self.ipc_bt_disconnect(&address).await,
            IpcRequest::BtConnectRustLink { address } => {
                self.ipc_bt_connect_rustlink(&address).await
            }
            IpcRequest::BtMedia { address, command } => self.ipc_bt_media(&address, command).await,
            IpcRequest::BtGetLinkedPhone => self.ipc_bt_get_linked_phone().await,
            IpcRequest::BtLinkPhone { address } => self.ipc_bt_link_phone(&address).await,
            IpcRequest::BtUnlinkPhone => self.ipc_bt_unlink_phone().await,
            IpcRequest::GetHostTelemetry => IpcResponse::HostTelemetry(collect_host_telemetry()),
            IpcRequest::GetPeerTelemetry => {
                IpcResponse::PeerTelemetry(self.telemetry_store.latest().map(
                    |(device_id, telemetry)| PeerTelemetryInfo {
                        device_id,
                        telemetry,
                    },
                ))
            }
            IpcRequest::ListNotifications => {
                IpcResponse::Notifications(self.notification_store.list())
            }
            IpcRequest::DismissNotification { id } => self.ipc_dismiss_notification(&id).await,
            IpcRequest::ReplyNotification { id, text } => {
                self.ipc_reply_notification(&id, &text).await
            }
            IpcRequest::MarkNotificationRead { id } => self.ipc_mark_notification_read(&id).await,
            IpcRequest::ClearNotifications => self.ipc_clear_notifications().await,
            IpcRequest::ListCalls => IpcResponse::Calls(self.call_log_store.list()),
            IpcRequest::ListMessages => IpcResponse::Messages(self.sms_store.list()),
            IpcRequest::GetSmsThread {
                thread_id,
                fetch_from_phone,
            } => self.ipc_get_sms_thread(&thread_id, fetch_from_phone).await,
            IpcRequest::SendSms { request } => self.ipc_send_sms(request).await,
            IpcRequest::MarkSmsThreadRead { thread_id } => {
                self.ipc_mark_sms_thread_read(&thread_id).await
            }
            IpcRequest::GetSmsMeta => IpcResponse::SmsMeta {
                contacts: self.sms_store.contacts(),
                sims: self.sms_store.sims(),
            },
            IpcRequest::GetPeerMedia => IpcResponse::PeerMedia(self.media_store.latest()),
            IpcRequest::MediaCommand { command } => {
                let action = match command {
                    BtMediaCommand::Play => MediaControlAction::Play,
                    BtMediaCommand::Pause => MediaControlAction::Pause,
                    BtMediaCommand::Next => MediaControlAction::Next,
                    BtMediaCommand::Previous => MediaControlAction::Previous,
                };
                self.ipc_media_control(action).await
            }
            IpcRequest::MediaControl { action } => self.ipc_media_control(action).await,
        }
    }

    async fn active_trusted_session(&self) -> Option<Arc<ActiveSession>> {
        let guard = self.sessions.read().await;
        guard
            .values()
            .find(|s| s.trusted.load(Ordering::Acquire))
            .cloned()
    }

    async fn ipc_reply_notification(&self, id: &str, text: &str) -> IpcResponse {
        let trimmed = text.trim();
        if id.trim().is_empty() || trimmed.is_empty() {
            return error_resp("invalid_request", "notification id and reply text required");
        }
        let Some(session) = self.active_trusted_session().await else {
            return error_resp("not_connected", "no paired companion phone connected");
        };
        let sent = session
            .tx
            .send(PacketPayload::Feature {
                capability: Capability::notifications(),
                action: "reply".to_owned(),
                body: serde_json::json!({ "id": id, "text": trimmed }),
            })
            .await;
        match sent {
            Ok(()) => IpcResponse::Ok {
                message: "sent direct reply to phone".to_owned(),
            },
            Err(err) => error_resp("send_failed", err.to_string()),
        }
    }

    async fn ipc_mark_notification_read(&self, id: &str) -> IpcResponse {
        if id.trim().is_empty() {
            return error_resp("invalid_request", "notification id required");
        }
        let Some(session) = self.active_trusted_session().await else {
            return error_resp("not_connected", "no paired companion phone connected");
        };
        let _ = session
            .tx
            .send(PacketPayload::Feature {
                capability: Capability::notifications(),
                action: "mark_read".to_owned(),
                body: serde_json::json!({ "id": id }),
            })
            .await;
        IpcResponse::Ok {
            message: "marked notification read".to_owned(),
        }
    }

    async fn ipc_get_sms_thread(&self, thread_id: &str, fetch_from_phone: bool) -> IpcResponse {
        let tid = thread_id.trim().to_owned();
        if tid.is_empty() {
            return error_resp("invalid_request", "thread_id cannot be empty");
        }
        if fetch_from_phone && let Some(session) = self.active_trusted_session().await {
            let _ = session
                .tx
                .send(PacketPayload::Feature {
                    capability: Capability::sms(),
                    action: "thread_request".to_owned(),
                    body: serde_json::json!({ "thread_id": tid }),
                })
                .await;
        }
        let messages = self.sms_store.messages_for_thread(&tid);
        IpcResponse::SmsMessages {
            thread_id: tid,
            messages,
        }
    }

    async fn ipc_send_sms(&self, request: SmsSendRequest) -> IpcResponse {
        let Some(clean) = request.sanitized() else {
            return error_resp("invalid_request", "recipient address and body are required");
        };
        let Some(session) = self.active_trusted_session().await else {
            return error_resp("not_connected", "no paired companion phone connected");
        };
        let Ok(body) = serde_json::to_value(&clean) else {
            return error_resp("internal_error", "failed to serialize SMS send request");
        };
        match session
            .tx
            .send(PacketPayload::Feature {
                capability: Capability::sms(),
                action: "send".to_owned(),
                body,
            })
            .await
        {
            Ok(()) => IpcResponse::Ok {
                message: format!("sending SMS to {}", clean.address),
            },
            Err(err) => error_resp("send_failed", err.to_string()),
        }
    }

    async fn ipc_mark_sms_thread_read(&self, thread_id: &str) -> IpcResponse {
        let tid = thread_id.trim();
        if tid.is_empty() {
            return error_resp("invalid_request", "thread_id cannot be empty");
        }
        self.sms_store.mark_thread_read_local(tid);
        if let Some(session) = self.active_trusted_session().await {
            let _ = session
                .tx
                .send(PacketPayload::Feature {
                    capability: Capability::sms(),
                    action: "mark_read".to_owned(),
                    body: serde_json::json!({ "thread_id": tid }),
                })
                .await;
        }
        IpcResponse::Ok {
            message: format!("marked thread {tid} read"),
        }
    }

    async fn ipc_dismiss_notification(&self, id: &str) -> IpcResponse {
        let Some(peer_id) = self.notification_store.remove_by_id(id) else {
            return IpcResponse::Ok {
                message: "notification already dismissed".to_owned(),
            };
        };
        if let Some(session) = self.get_session(&peer_id).await
            && session.trusted.load(Ordering::Acquire)
        {
            let _ = session
                .tx
                .send(PacketPayload::Feature {
                    capability: Capability::notifications(),
                    action: "dismiss".to_owned(),
                    body: serde_json::json!({ "id": id }),
                })
                .await;
        }
        IpcResponse::Ok {
            message: format!("dismissed notification {id}"),
        }
    }

    async fn ipc_clear_notifications(&self) -> IpcResponse {
        let peers = self.notification_store.clear_all();
        for peer_id in peers {
            if let Some(session) = self.get_session(&peer_id).await
                && session.trusted.load(Ordering::Acquire)
            {
                let _ = session
                    .tx
                    .send(PacketPayload::Feature {
                        capability: Capability::notifications(),
                        action: "clear".to_owned(),
                        body: serde_json::json!({}),
                    })
                    .await;
            }
        }
        IpcResponse::Ok {
            message: "cleared notifications".to_owned(),
        }
    }

    async fn ipc_bt_status(&self) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp(
                "bluetooth_unavailable",
                "Bluetooth is disabled or no BlueZ adapter is available",
            );
        };
        match bt.adapter_info().await {
            Ok(adapter) => IpcResponse::BtStatus(BtStatusInfo {
                adapter,
                rfcomm_registered: self.bluetooth_rfcomm_registered,
                service_uuid: RUSTLINK_BT_SERVICE_UUID.to_owned(),
            }),
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_bt_scan(&self, enabled: bool) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };
        match bt.set_discovery(enabled).await {
            Ok(()) => IpcResponse::Ok {
                message: if enabled {
                    "Bluetooth discovery started".to_owned()
                } else {
                    "Bluetooth discovery stopped".to_owned()
                },
            },
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_bt_devices(&self) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };
        match bt.list_devices().await {
            Ok(list) => IpcResponse::BtDevices(list),
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_bt_inspect(&self, address: &BtAddress) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };
        match bt.get_device(address).await {
            Ok(Some(dev)) => IpcResponse::BtDevice(dev),
            Ok(None) => error_resp("not_found", format!("Bluetooth device {address} not found")),
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_bt_pair(&self, address: &BtAddress) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };
        match bt.pair_device(address).await {
            Ok(()) => IpcResponse::Ok {
                message: format!("paired and trusted Bluetooth device {address}"),
            },
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_bt_connect(&self, address: &BtAddress) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };
        match bt.connect_device(address).await {
            Ok(()) => IpcResponse::Ok {
                message: format!("connected Bluetooth device {address}"),
            },
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_bt_disconnect(&self, address: &BtAddress) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };
        match bt.disconnect_device(address).await {
            Ok(()) => IpcResponse::Ok {
                message: format!("disconnected Bluetooth device {address}"),
            },
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_bt_connect_rustlink(&self, address: &BtAddress) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };
        match bt.connect_rustlink_profile(address).await {
            Ok(()) => IpcResponse::Ok {
                message: format!("connected RustLink Bluetooth RFCOMM session to {address}"),
            },
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_bt_media(&self, address: &BtAddress, command: BtMediaCommand) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };
        match bt.media_command(address, command).await {
            Ok(()) => IpcResponse::Ok {
                message: format!("sent Bluetooth media command {command:?} to {address}"),
            },
            Err(err) => error_resp("bluetooth_error", err.to_string()),
        }
    }

    async fn ipc_media_control(&self, action: MediaControlAction) -> IpcResponse {
        let bt_fallback = match &action {
            MediaControlAction::Play => Some(BtMediaCommand::Play),
            MediaControlAction::Pause => Some(BtMediaCommand::Pause),
            MediaControlAction::Next => Some(BtMediaCommand::Next),
            MediaControlAction::Previous => Some(BtMediaCommand::Previous),
            _ => None,
        };

        // Prefer companion MediaSession control (works for phone speaker, earbuds,
        // and Bluetooth playback, plus seek/volume/mute/speed/sessions/queue/custom actions).
        let trusted_session = {
            let guard = self.sessions.read().await;
            guard
                .values()
                .find(|s| s.trusted.load(Ordering::Acquire))
                .cloned()
        };
        if let Some(session) = trusted_session
            && let Ok(body) = serde_json::to_value(&action)
        {
            let sent = session
                .tx
                .send(PacketPayload::Feature {
                    capability: Capability::media(),
                    action: "control".to_owned(),
                    body,
                })
                .await;
            if sent.is_ok() {
                return IpcResponse::Ok {
                    message: format!("sent media control {action:?} to phone"),
                };
            }
        }

        if let (Some(stored), Some(cmd)) = (self.linked_phone.get(), bt_fallback) {
            return self.ipc_bt_media(&stored.address, cmd).await;
        }
        error_resp(
            "not_connected",
            "companion app must be connected for this media control action",
        )
    }

    async fn handle_bt_device_unpaired(&self, address: &BtAddress) {
        let is_linked = self
            .linked_phone
            .get()
            .is_some_and(|p| p.address == *address);
        if !is_linked {
            return;
        }

        let _ = self.linked_phone.clear();

        let matching_sessions: Vec<(DeviceId, Arc<ActiveSession>)> = {
            let guard = self.sessions.read().await;
            guard
                .iter()
                .filter(|(_, s)| s.bt_address.as_ref() == Some(address))
                .map(|(id, s)| (*id, Arc::clone(s)))
                .collect()
        };

        for (peer_id, session) in matching_sessions {
            let _ = self.trust_store.revoke_peer(&peer_id);
            session.trusted.store(false, Ordering::Release);
            self.devices
                .set_pairing_state(&peer_id, PairingState::Unpaired);
            let _ = session
                .tx
                .send(PacketPayload::Unpair {
                    reason: Some("Bluetooth device was unpaired".to_owned()),
                })
                .await;
            self.event_bus
                .publish(LinkEvent::DeviceUnpaired { device_id: peer_id });
        }

        tracing::info!(%address, "unlinked phone because Bluetooth pairing was removed");
    }

    async fn ipc_bt_get_linked_phone(&self) -> IpcResponse {
        let Some(stored) = self.linked_phone.get() else {
            return IpcResponse::BtLinkedPhone(None);
        };
        let live = match &self.bluetooth {
            Some(bt) => match bt.get_device(&stored.address).await {
                Ok(dev) => {
                    // If BlueZ is powered and a previously OS-paired phone was removed
                    // or unpaired in OS Bluetooth settings, auto-unlink it here too.
                    let adapter_powered = bt.adapter_info().await.is_ok_and(|a| a.powered);
                    let bt_unpaired = dev.as_ref().is_none_or(|d| !d.paired);
                    if adapter_powered && stored.was_bt_paired && bt_unpaired {
                        self.handle_bt_device_unpaired(&stored.address).await;
                        return IpcResponse::BtLinkedPhone(None);
                    }
                    dev
                }
                Err(_) => None,
            },
            None => None,
        };
        let name = live
            .as_ref()
            .map_or_else(|| stored.name.clone(), |d| d.name.clone());
        IpcResponse::BtLinkedPhone(Some(LinkedPhoneInfo {
            address: stored.address,
            name,
            linked_at_secs: stored.linked_at_secs,
            live,
        }))
    }

    async fn ipc_bt_link_phone(&self, address: &BtAddress) -> IpcResponse {
        let Some(bt) = &self.bluetooth else {
            return error_resp("bluetooth_unavailable", "Bluetooth adapter unavailable");
        };

        let existing = match bt.get_device(address).await {
            Ok(Some(dev)) => dev,
            Ok(None) => {
                return error_resp("not_found", format!("Bluetooth device {address} not found"));
            }
            Err(err) => return error_resp("bluetooth_error", err.to_string()),
        };

        if !existing.paired
            && let Err(err) = bt.pair_device(address).await
        {
            return error_resp("pair_failed", format!("Bluetooth pairing failed: {err}"));
        }

        if !existing.trusted {
            let _ = bt.set_trusted(address, true).await;
        }

        if !existing.connected
            && let Err(err) = bt.connect_device(address).await
        {
            return error_resp(
                "connect_failed",
                format!("Bluetooth connection failed: {err}"),
            );
        }

        // Stop active scanning once the user has chosen and linked their phone.
        let _ = bt.set_discovery(false).await;

        let live = bt.get_device(address).await.ok().flatten();
        let display_name = live
            .as_ref()
            .map_or_else(|| existing.name.clone(), |d| d.name.clone());

        let linked_at_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());

        let record = StoredLinkedPhone {
            address: address.clone(),
            name: display_name.clone(),
            linked_at_secs,
            was_bt_paired: live.as_ref().is_none_or(|d| d.paired),
        };
        if let Err(err) = self.linked_phone.set(record) {
            return error_resp("storage_error", err);
        }

        IpcResponse::BtLinkedPhone(Some(LinkedPhoneInfo {
            address: address.clone(),
            name: display_name,
            linked_at_secs,
            live,
        }))
    }

    async fn ipc_bt_unlink_phone(&self) -> IpcResponse {
        if let Some(stored) = self.linked_phone.get() {
            self.handle_bt_device_unpaired(&stored.address).await;
        }
        match self.linked_phone.clear() {
            Ok(()) => IpcResponse::Ok {
                message: "unlinked phone from RustLink".to_owned(),
            },
            Err(err) => error_resp("storage_error", err),
        }
    }

    async fn ipc_connect(self: &Arc<Self>, address: SocketAddr) -> IpcResponse {
        match connect_tls(address, &self.identity).await {
            Ok(tls) => match self.register_session(tls).await {
                Ok(session) => IpcResponse::Connected {
                    device_id: session.peer_info.id,
                    name: session.peer_info.name.clone(),
                    trusted: session.trusted.load(Ordering::Acquire),
                },
                Err(msg) => error_resp("handshake_failed", msg),
            },
            Err(err) => error_resp("connect_failed", err.to_string()),
        }
    }

    async fn ipc_pair(self: &Arc<Self>, device_id: DeviceId) -> IpcResponse {
        let session = match self.ensure_session(device_id).await {
            Ok(s) => s,
            Err(msg) => return error_resp("not_reachable", msg),
        };

        if session.trusted.load(Ordering::Acquire) {
            return error_resp("already_paired", "device is already paired");
        }

        let code = self
            .identity
            .fingerprint()
            .pairing_code(&session.peer_fingerprint)
            .to_string();

        self.devices.set_pairing_state(
            &device_id,
            PairingState::PendingOutgoing {
                pairing_code: code.clone(),
            },
        );

        if let Err(err) = session
            .tx
            .send(PacketPayload::PairRequest {
                device: self.local_device_info(),
            })
            .await
        {
            return error_resp("send_failed", err.to_string());
        }

        self.event_bus.publish(LinkEvent::PairingRequested {
            device_id,
            name: session.peer_info.name.clone(),
            pairing_code: code.clone(),
            incoming: false,
        });

        IpcResponse::PairingStarted {
            device_id,
            pairing_code: code,
        }
    }

    async fn ipc_accept_pair(&self, device_id: DeviceId) -> IpcResponse {
        let Some(session) = self.get_session(&device_id).await else {
            return error_resp("not_connected", "device is not currently connected");
        };

        let is_pending = self
            .devices
            .get(&device_id)
            .is_some_and(|r| matches!(r.pairing, PairingState::PendingIncoming { .. }));
        if !is_pending {
            return error_resp(
                "no_pending_request",
                "no incoming pairing request pending for this device",
            );
        }

        if let Err(err) = self.trust_store.trust_peer(
            device_id,
            &session.peer_info.name,
            session.peer_fingerprint,
        ) {
            return error_resp("trust_store_error", err.to_string());
        }

        session.trusted.store(true, Ordering::Release);
        self.devices
            .set_pairing_state(&device_id, PairingState::Paired);

        if let Err(err) = session
            .tx
            .send(PacketPayload::PairResponse {
                accepted: true,
                reason: None,
            })
            .await
        {
            return error_resp("send_failed", err.to_string());
        }

        self.event_bus.publish(LinkEvent::PairingCompleted {
            device_id,
            name: session.peer_info.name.clone(),
            accepted: true,
        });
        push_initial_telemetry(&session);

        // If the phone paired over Bluetooth RFCOMM and no linked phone is
        // recorded yet, automatically promote it so desktop transitions straight
        // into the Home dashboard.
        if self.linked_phone.get().is_none()
            && let Some(bt_addr) = &session.bt_address
        {
            let linked_at_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let was_bt_paired = match &self.bluetooth {
                Some(bt) => bt
                    .get_device(bt_addr)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|d| d.paired),
                None => false,
            };
            let record = StoredLinkedPhone {
                address: bt_addr.clone(),
                name: session.peer_info.name.clone(),
                linked_at_secs,
                was_bt_paired,
            };
            if let Err(err) = self.linked_phone.set(record) {
                tracing::warn!(%err, "failed to persist auto-linked Bluetooth phone");
            }
            if let Some(bt) = &self.bluetooth {
                let _ = bt.set_discovery(false).await;
            }
        }

        IpcResponse::Ok {
            message: format!("paired with {} ({device_id})", session.peer_info.name),
        }
    }

    async fn ipc_reject_pair(&self, device_id: DeviceId, reason: Option<String>) -> IpcResponse {
        let session = self.get_session(&device_id).await;
        self.devices
            .set_pairing_state(&device_id, PairingState::Unpaired);

        if let Some(session) = session {
            let _ = session
                .tx
                .send(PacketPayload::PairResponse {
                    accepted: false,
                    reason,
                })
                .await;
            self.event_bus.publish(LinkEvent::PairingCompleted {
                device_id,
                name: session.peer_info.name.clone(),
                accepted: false,
            });
        }

        IpcResponse::Ok {
            message: format!("rejected pairing request from {device_id}"),
        }
    }

    async fn ipc_unpair(&self, device_id: DeviceId) -> IpcResponse {
        let revoked = match self.trust_store.revoke_peer(&device_id) {
            Ok(v) => v,
            Err(err) => return error_resp("trust_store_error", err.to_string()),
        };

        if let Some(session) = self.get_session(&device_id).await {
            session.trusted.store(false, Ordering::Release);
            let _ = session
                .tx
                .send(PacketPayload::Unpair {
                    reason: Some("unpaired by user".to_owned()),
                })
                .await;
        }

        self.devices
            .set_pairing_state(&device_id, PairingState::Unpaired);
        self.event_bus
            .publish(LinkEvent::DeviceUnpaired { device_id });

        if revoked {
            IpcResponse::Ok {
                message: format!("unpaired device {device_id}"),
            }
        } else {
            error_resp("not_paired", "device was not paired")
        }
    }

    async fn ipc_ping(
        self: &Arc<Self>,
        device_id: DeviceId,
        message: Option<String>,
    ) -> IpcResponse {
        let session = match self.ensure_session(device_id).await {
            Ok(s) => s,
            Err(msg) => return error_resp("not_reachable", msg),
        };

        if !session.trusted.load(Ordering::Acquire) {
            return error_resp(
                "not_paired",
                "device must be paired before sending ping or feature packets",
            );
        }

        let nonce = self.ping_nonce.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = session.pending_pings.lock().await;
            pending.insert(nonce, (Instant::now(), tx));
        }

        if let Err(err) = session
            .tx
            .send(PacketPayload::Ping { nonce, message })
            .await
        {
            session.pending_pings.lock().await.remove(&nonce);
            return error_resp("send_failed", err.to_string());
        }

        match timeout(PING_TIMEOUT, rx).await {
            Ok(Ok(outcome)) => IpcResponse::Pong {
                device_id,
                rtt_ms: outcome.rtt_ms,
                message: outcome.message,
            },
            Ok(Err(_)) => error_resp("disconnected", "peer disconnected before replying"),
            Err(_) => {
                session.pending_pings.lock().await.remove(&nonce);
                error_resp("timeout", "ping timed out waiting for pong")
            }
        }
    }

    async fn send_feature_action(
        self: &Arc<Self>,
        device_id: DeviceId,
        capability: Capability,
        action: String,
        body: Value,
    ) -> IpcResponse {
        let session = match self.ensure_session(device_id).await {
            Ok(s) => s,
            Err(msg) => return error_resp("not_reachable", msg),
        };

        if !session.trusted.load(Ordering::Acquire) {
            return error_resp(
                "not_paired",
                "device must be paired before invoking features",
            );
        }

        if let Err(err) = session
            .tx
            .send(PacketPayload::Feature {
                capability: capability.clone(),
                action: action.clone(),
                body,
            })
            .await
        {
            return error_resp("send_failed", err.to_string());
        }

        IpcResponse::Ok {
            message: format!("dispatched {capability}:{action} to {device_id}"),
        }
    }
}

fn error_resp(code: &str, message: impl Into<String>) -> IpcResponse {
    IpcResponse::Error {
        code: code.to_owned(),
        message: message.into(),
    }
}

/// Handle controlling a running [`DaemonRuntime`].
#[derive(Debug)]
pub struct DaemonHandle {
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    tcp_addr: SocketAddr,
    discovery_port: Option<u16>,
    socket_path: PathBuf,
    device_id: DeviceId,
    fingerprint: CertFingerprint,
}

impl DaemonHandle {
    /// Bound TLS 1.3 TCP address.
    pub const fn tcp_addr(&self) -> SocketAddr {
        self.tcp_addr
    }

    /// Bound UDP discovery port, if enabled.
    pub const fn discovery_port(&self) -> Option<u16> {
        self.discovery_port
    }

    /// Bound IPC Unix socket path.
    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }

    /// Local daemon device ID.
    pub const fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// Local daemon TLS certificate fingerprint.
    pub const fn fingerprint(&self) -> CertFingerprint {
        self.fingerprint
    }

    /// Signals graceful shutdown and waits for background daemon tasks to terminate.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// Entrypoint for booting a RustLink daemon instance.
#[derive(Debug)]
pub struct DaemonRuntime;

impl DaemonRuntime {
    /// Starts all daemon subsystems (identity, trust store, TLS 1.3 listener,
    /// optional LAN discovery, and local IPC server).
    pub async fn start(
        paths: AppPaths,
        config: DaemonConfig,
        mut features: FeatureRegistry,
    ) -> Result<DaemonHandle, DaemonError> {
        paths.ensure_dirs()?;

        let identity = Arc::new(DeviceIdentity::load_or_generate(&paths.identity_dir())?);
        let trust_store = TrustStore::open(paths.trust_store_file())?;
        let linked_phone = LinkedPhoneStore::open(paths.linked_phone_file());
        let devices = DeviceRegistry::new();
        devices.seed_trusted(trust_store.list()?);

        let telemetry_store = TelemetryStore::default();
        let notification_store = NotificationStore::default();
        let call_log_store = CallLogStore::default();
        let sms_store = SmsStore::default();
        let media_store = MediaStore::default();
        features.register(Arc::new(TelemetryFeature::new(telemetry_store.clone())));
        features.register(Arc::new(NotificationsFeature::new(
            notification_store.clone(),
        )));
        features.register(Arc::new(CallsFeature::new(call_log_store.clone())));
        features.register(Arc::new(MessagesFeature::new(sms_store.clone())));
        features.register(Arc::new(MediaFeature::new(media_store.clone())));

        let bind_addr = SocketAddr::new(config.listen_addr, config.tcp_port);
        let tls_server = TlsServer::bind(bind_addr, &identity).await?;
        let tcp_addr = tls_server.local_addr()?;

        let discovery = init_discovery(
            config.discovery_enabled,
            config.discovery_port,
            identity.device_id(),
        );
        let discovery_port = discovery.as_ref().map(|d| d.port());

        let ipc_server = IpcServer::bind(&paths.socket_path)?;
        let (bluetooth, rfcomm_server) = init_bluetooth(config.bluetooth_enabled).await;
        let bluetooth_rfcomm_registered = rfcomm_server.is_some();

        let state = Arc::new(DaemonState {
            config,
            identity: Arc::clone(&identity),
            trust_store,
            linked_phone,
            devices,
            features,
            telemetry_store,
            notification_store,
            call_log_store,
            sms_store,
            media_store,
            event_bus: EventBus::default(),
            sessions: RwLock::new(HashMap::new()),
            tcp_addr,
            discovery_port,
            bluetooth: bluetooth.clone(),
            bluetooth_rfcomm_registered,
            ping_nonce: AtomicU64::new(0),
        });

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let tasks = spawn_background_tasks(
            Arc::clone(&state),
            tls_server,
            ipc_server,
            rfcomm_server,
            bluetooth,
            discovery,
            shutdown_rx,
        )
        .await;

        tracing::info!(
            device_id = %identity.device_id(),
            fingerprint = %identity.fingerprint().short_display(),
            %tcp_addr,
            ?discovery_port,
            socket = %paths.socket_path.display(),
            "rustlinkd started"
        );

        Ok(DaemonHandle {
            shutdown_tx,
            tasks,
            tcp_addr,
            discovery_port,
            socket_path: paths.socket_path,
            device_id: identity.device_id(),
            fingerprint: identity.fingerprint(),
        })
    }
}

async fn spawn_background_tasks(
    state: Arc<DaemonState>,
    tls_server: TlsServer,
    ipc_server: IpcServer,
    rfcomm_server: Option<RfcommProfileServer>,
    bluetooth: Option<BluezManager>,
    discovery: Option<Arc<LanDiscovery>>,
    shutdown_rx: watch::Receiver<bool>,
) -> Vec<JoinHandle<()>> {
    let mut tasks = vec![
        spawn_tls_accept_loop(tls_server, Arc::clone(&state), shutdown_rx.clone()),
        spawn_ipc_loop(ipc_server, Arc::clone(&state), shutdown_rx.clone()),
    ];

    if let Some(rfcomm) = rfcomm_server {
        tasks.push(spawn_bt_rfcomm_loop(
            rfcomm,
            Arc::clone(&state),
            shutdown_rx.clone(),
        ));
    }

    if let Some(bt) = bluetooth {
        match bt.spawn_watcher().await {
            Ok(rx) => {
                tasks.push(spawn_bt_event_bridge(
                    rx,
                    Arc::clone(&state),
                    shutdown_rx.clone(),
                ));
            }
            Err(err) => {
                tracing::warn!(%err, "failed to subscribe to BlueZ D-Bus signals");
            }
        }
    }

    if let Some(disc) = discovery {
        tasks.push(spawn_discovery_recv_loop(
            Arc::clone(&disc),
            Arc::clone(&state),
            shutdown_rx.clone(),
        ));
        tasks.push(spawn_discovery_broadcast_loop(disc, state, shutdown_rx));
    }

    tasks
}

fn spawn_tls_accept_loop(
    server: TlsServer,
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                accepted = server.accept() => {
                    match accepted {
                        Ok(session) => {
                            let state = Arc::clone(&state);
                            tokio::spawn(async move {
                                if let Err(msg) = state.register_session(session).await {
                                    tracing::warn!(%msg, "incoming peer session rejected");
                                }
                            });
                        }
                        Err(err) => {
                            tracing::debug!(%err, "TLS accept error");
                        }
                    }
                }
            }
        }
    })
}

fn spawn_ipc_loop(
    server: IpcServer,
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                accepted = server.accept() => {
                    match accepted {
                        Ok(stream) => {
                            let state = Arc::clone(&state);
                            let shutdown_client = shutdown.clone();
                            tokio::spawn(async move {
                                handle_ipc_client(stream, state, shutdown_client).await;
                            });
                        }
                        Err(err) => {
                            tracing::debug!(%err, "IPC accept error");
                        }
                    }
                }
            }
        }
    })
}

async fn handle_ipc_client(
    mut stream: UnixStream,
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) {
    while let Ok(Some(req)) = read_message::<_, IpcRequest>(&mut stream).await {
        if matches!(req, IpcRequest::SubscribeEvents) {
            if write_message(&mut stream, &IpcResponse::Subscribed)
                .await
                .is_err()
            {
                return;
            }
            let mut rx = state.event_bus.subscribe();
            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            return;
                        }
                    }
                    event = rx.recv() => {
                        match event {
                            Ok(ev) => {
                                if write_message(&mut stream, &IpcResponse::Event(ev)).await.is_err() {
                                    return;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::debug!(skipped, "IPC event subscriber lagged");
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        }
                    }
                }
            }
        }

        let resp = state.handle_ipc_request(req).await;
        if write_message(&mut stream, &resp).await.is_err() {
            return;
        }
    }
}

fn spawn_discovery_recv_loop(
    discovery: Arc<LanDiscovery>,
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                received = discovery.recv_peer() => {
                    match received {
                        Ok(peer) => {
                            let fp = CertFingerprint::from_str(&peer.beacon.cert_fingerprint).ok();
                            let fp_short = fp.map_or_else(
                                || "unknown".to_owned(),
                                |f| f.short_display(),
                            );
                            state.devices.record_discovery(
                                &peer.beacon.device,
                                peer.tcp_addr,
                                fp,
                            );
                            state.event_bus.publish(LinkEvent::DeviceDiscovered {
                                device_id: peer.beacon.device.id,
                                name: peer.beacon.device.name,
                                device_type: peer.beacon.device.device_type,
                                address: peer.tcp_addr,
                                fingerprint_short: fp_short,
                            });
                        }
                        Err(err) => {
                            tracing::debug!(%err, "discovery recv error");
                        }
                    }
                }
            }
        }
    })
}

fn spawn_discovery_broadcast_loop(
    discovery: Arc<LanDiscovery>,
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let secs = state.config.discovery_interval_secs.max(2);
        let mut interval = tokio::time::interval(Duration::from_secs(secs));
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    let beacon = DiscoveryBeacon::new(
                        state.local_device_info(),
                        state.identity.fingerprint().to_hex(),
                    );
                    if let Err(err) = discovery.broadcast(&beacon).await {
                        tracing::debug!(%err, "UDP discovery broadcast skipped");
                    }
                }
            }
        }
    })
}

fn init_discovery(enabled: bool, port: u16, device_id: DeviceId) -> Option<Arc<LanDiscovery>> {
    if !enabled {
        return None;
    }
    match LanDiscovery::bind(port, device_id) {
        Ok(disc) => Some(Arc::new(disc)),
        Err(err) => {
            tracing::warn!(
                port,
                %err,
                "UDP discovery bind failed; continuing without LAN discovery"
            );
            None
        }
    }
}

async fn init_bluetooth(enabled: bool) -> (Option<BluezManager>, Option<RfcommProfileServer>) {
    if !enabled {
        return (None, None);
    }
    match BluezManager::connect().await {
        Ok(bt) => {
            let rfcomm = match RfcommProfileServer::register(bt.connection().clone()).await {
                Ok(srv) => Some(srv),
                Err(err) => {
                    tracing::warn!(
                        %err,
                        "failed to register BlueZ RFCOMM profile; standard Bluetooth telemetry remains active"
                    );
                    None
                }
            };
            (Some(bt), rfcomm)
        }
        Err(err) => {
            tracing::warn!(%err, "BlueZ unavailable; running without Bluetooth transport");
            (None, None)
        }
    }
}

fn spawn_bt_rfcomm_loop(
    mut server: RfcommProfileServer,
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                incoming = server.accept() => {
                    let Some(conn) = incoming else {
                        break;
                    };
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        let endpoint = PeerEndpoint::Bluetooth(conn.peer_address.to_string());
                        match accept_tls_stream(conn.stream, endpoint, &state.identity).await {
                            Ok(session) => {
                                if let Err(msg) = state.register_session(session).await {
                                    tracing::warn!(%msg, "Bluetooth RFCOMM session rejected");
                                }
                            }
                            Err(err) => {
                                tracing::warn!(
                                    peer = %conn.peer_address,
                                    %err,
                                    "TLS 1.3 handshake over Bluetooth RFCOMM failed"
                                );
                            }
                        }
                    });
                }
            }
        }
        server.unregister().await;
    })
}

fn spawn_bt_event_bridge(
    mut rx: mpsc::Receiver<BtEvent>,
    state: Arc<DaemonState>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                maybe_ev = rx.recv() => {
                    let Some(ev) = maybe_ev else {
                        break;
                    };
                    match ev {
                        BtEvent::DeviceUpdated(dev) => {
                            if !dev.paired
                                && state
                                    .linked_phone
                                    .get()
                                    .is_some_and(|p| p.address == dev.address && p.was_bt_paired)
                            {
                                state.handle_bt_device_unpaired(&dev.address).await;
                            }
                            let (media_status, media_title) = dev.media.as_ref().map_or(
                                (None, None),
                                |m| (m.status.clone(), m.title.clone()),
                            );
                            state.event_bus.publish(LinkEvent::BluetoothDeviceUpdated {
                                address: dev.address.to_string(),
                                name: dev.name,
                                is_phone: dev.is_phone,
                                connected: dev.connected,
                                paired: dev.paired,
                                battery_percent: dev.battery_percent,
                                rssi: dev.rssi,
                                media_status,
                                media_title,
                            });
                        }
                        BtEvent::DeviceRemoved { address } => {
                            state.handle_bt_device_unpaired(&address).await;
                            state.event_bus.publish(LinkEvent::BluetoothDeviceRemoved {
                                address: address.to_string(),
                            });
                        }
                    }
                }
            }
        }
    })
}

/// Immediately sends live Linux host telemetry to a newly trusted companion peer
/// and requests its exact battery/device telemetry in return.
fn push_initial_telemetry(session: &Arc<ActiveSession>) {
    let tx = session.tx.clone();
    tokio::spawn(async move {
        let host = collect_host_telemetry();
        if let Ok(body) = serde_json::to_value(&host) {
            let _ = tx
                .send(PacketPayload::Feature {
                    capability: Capability::telemetry(),
                    action: "report".to_owned(),
                    body,
                })
                .await;
        }
        let _ = tx
            .send(PacketPayload::Feature {
                capability: Capability::telemetry(),
                action: "request".to_owned(),
                body: serde_json::json!({}),
            })
            .await;
        let _ = tx
            .send(PacketPayload::Feature {
                capability: Capability::calls(),
                action: "request".to_owned(),
                body: serde_json::json!({}),
            })
            .await;
        let _ = tx
            .send(PacketPayload::Feature {
                capability: Capability::sms(),
                action: "request".to_owned(),
                body: serde_json::json!({}),
            })
            .await;
        let _ = tx
            .send(PacketPayload::Feature {
                capability: Capability::media(),
                action: "request".to_owned(),
                body: serde_json::json!({}),
            })
            .await;
    });
}
