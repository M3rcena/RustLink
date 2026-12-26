use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use rustlink_core::{AppPaths, DaemonConfig, FeatureRegistry, LinkEvent};
use rustlink_ipc::{IpcClient, IpcRequest, IpcResponse};
use rustlink_protocol::{Capability, DeviceId, DeviceType};
use rustlinkd::{DaemonHandle, DaemonRuntime};
use serde_json::json;
use tempfile::tempdir;
use tokio::time::timeout;

async fn spawn_test_daemon(
    root: &Path,
    name: &str,
    device_type: DeviceType,
) -> Option<DaemonHandle> {
    let cfg = DaemonConfig {
        device_name: name.to_owned(),
        device_type,
        listen_addr: IpAddr::from([127, 0, 0, 1]),
        tcp_port: 0,
        discovery_enabled: false,
        bluetooth_enabled: false,
        ..DaemonConfig::default()
    };
    DaemonRuntime::start(
        AppPaths::from_root(root),
        cfg,
        FeatureRegistry::with_defaults(),
    )
    .await
    .ok()
}

async fn wait_for_event<F>(watcher: &mut IpcClient, mut predicate: F) -> bool
where
    F: FnMut(&LinkEvent) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(IpcResponse::Event(ev)))) =
            timeout(Duration::from_millis(200), watcher.next_event()).await
            && predicate(&ev)
        {
            return true;
        }
    }
    false
}

async fn accept_pairing_eventually(client_b: &mut IpcClient, peer_a: DeviceId) -> bool {
    for _ in 0..20 {
        if let Ok(IpcResponse::Ok { .. }) = client_b
            .request(&IpcRequest::AcceptPair { device_id: peer_a })
            .await
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

async fn verify_pair_and_ping(
    daemon_a: &DaemonHandle,
    daemon_b: &DaemonHandle,
    client_a: &mut IpcClient,
    client_b: &mut IpcClient,
    watcher_a: &mut IpcClient,
) {
    // 1. Connect A -> B over TLS 1.3 mTLS
    let connected = client_a
        .request(&IpcRequest::Connect {
            address: daemon_b.tcp_addr(),
        })
        .await;
    assert!(matches!(
        connected,
        Ok(IpcResponse::Connected {
            device_id,
            trusted: false,
            ..
        }) if device_id == daemon_b.device_id()
    ));

    // 2. Security check: Ping MUST fail before pairing
    let unpaired_ping = client_a
        .request(&IpcRequest::Ping {
            device_id: daemon_b.device_id(),
            message: Some("should-fail".to_owned()),
        })
        .await;
    assert!(matches!(
        unpaired_ping,
        Ok(IpcResponse::Error { ref code, .. }) if code == "not_paired"
    ));

    // 3. Pair A -> B, verify symmetric 6-digit SAS code, and accept on B
    let pair_resp = client_a
        .request(&IpcRequest::Pair {
            device_id: daemon_b.device_id(),
        })
        .await;
    let expected_sas = daemon_a
        .fingerprint()
        .pairing_code(&daemon_b.fingerprint())
        .to_string();
    assert!(matches!(
        pair_resp,
        Ok(IpcResponse::PairingStarted { ref pairing_code, .. }) if pairing_code == &expected_sas
    ));
    assert!(accept_pairing_eventually(client_b, daemon_a.device_id()).await);

    let saw_paired = wait_for_event(watcher_a, |ev| {
        matches!(
            ev,
            LinkEvent::PairingCompleted {
                device_id,
                accepted: true,
                ..
            } if *device_id == daemon_b.device_id()
        )
    })
    .await;
    assert!(saw_paired, "watcher A should observe PairingCompleted");

    // 4. Real-time Ping -> Pong over TLS 1.3 now succeeds
    let pong = client_a
        .request(&IpcRequest::Ping {
            device_id: daemon_b.device_id(),
            message: Some("hello from fedora".to_owned()),
        })
        .await;
    assert!(matches!(
        pong,
        Ok(IpcResponse::Pong {
            device_id,
            ref message,
            ..
        }) if device_id == daemon_b.device_id() && message.as_deref() == Some("hello from fedora")
    ));
}

#[tokio::test]
async fn two_daemons_connect_pair_ping_dispatch_feature_and_unpair() {
    let dir_a = tempdir();
    let dir_b = tempdir();
    assert!(dir_a.is_ok() && dir_b.is_ok());
    let (Ok(dir_a), Ok(dir_b)) = (dir_a, dir_b) else {
        return;
    };

    let daemon_a = spawn_test_daemon(dir_a.path(), "Linux Desktop", DeviceType::Desktop).await;
    let daemon_b = spawn_test_daemon(dir_b.path(), "Phone Simulator", DeviceType::Phone).await;
    assert!(daemon_a.is_some() && daemon_b.is_some());
    let (Some(daemon_a), Some(daemon_b)) = (daemon_a, daemon_b) else {
        return;
    };

    let client_a = IpcClient::connect(daemon_a.socket_path()).await;
    let client_b = IpcClient::connect(daemon_b.socket_path()).await;
    let watcher_a = IpcClient::connect(daemon_a.socket_path()).await;
    assert!(client_a.is_ok() && client_b.is_ok() && watcher_a.is_ok());
    let (Ok(mut client_a), Ok(mut client_b), Ok(mut watcher_a)) = (client_a, client_b, watcher_a)
    else {
        daemon_a.shutdown().await;
        daemon_b.shutdown().await;
        return;
    };

    assert_eq!(
        watcher_a.subscribe_events().await.ok(),
        Some(IpcResponse::Subscribed)
    );

    verify_pair_and_ping(
        &daemon_a,
        &daemon_b,
        &mut client_a,
        &mut client_b,
        &mut watcher_a,
    )
    .await;

    // 5. Extensible Feature Plugin dispatch (`rustlink.ping` echo -> echo_reply)
    let feat_resp = client_a
        .request(&IpcRequest::FeatureAction {
            device_id: daemon_b.device_id(),
            capability: Capability::ping(),
            action: "echo".to_owned(),
            body: json!({"payload": "modular-plugin-test"}),
        })
        .await;
    assert!(matches!(feat_resp, Ok(IpcResponse::Ok { .. })));

    let saw_feature_reply = wait_for_event(&mut watcher_a, |ev| {
        matches!(
            ev,
            LinkEvent::FeatureEvent {
                device_id,
                action,
                body,
                ..
            } if *device_id == daemon_b.device_id()
                && action == "echo_reply"
                && body["payload"] == "modular-plugin-test"
        )
    })
    .await;
    assert!(saw_feature_reply, "watcher A should observe echo_reply");

    // 6. Unpair revokes trust and blocks subsequent pings
    let unpair_resp = client_a
        .request(&IpcRequest::Unpair {
            device_id: daemon_b.device_id(),
        })
        .await;
    assert!(matches!(unpair_resp, Ok(IpcResponse::Ok { .. })));

    let post_unpair_ping = client_a
        .request(&IpcRequest::Ping {
            device_id: daemon_b.device_id(),
            message: None,
        })
        .await;
    assert!(matches!(
        post_unpair_ping,
        Ok(IpcResponse::Error { ref code, .. }) if code == "not_paired"
    ));

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
}

#[tokio::test]
async fn rejects_paired_peer_presenting_mismatched_certificate() {
    let (Ok(dir_a), Ok(dir_b)) = (tempdir(), tempdir()) else {
        return;
    };

    let (Some(daemon_a), Some(daemon_b)) = (
        spawn_test_daemon(dir_a.path(), "Desktop", DeviceType::Desktop).await,
        spawn_test_daemon(dir_b.path(), "Phone", DeviceType::Phone).await,
    ) else {
        return;
    };

    let (Ok(mut client_a), Ok(mut client_b), Ok(mut watcher_a)) = (
        IpcClient::connect(daemon_a.socket_path()).await,
        IpcClient::connect(daemon_b.socket_path()).await,
        IpcClient::connect(daemon_a.socket_path()).await,
    ) else {
        daemon_a.shutdown().await;
        daemon_b.shutdown().await;
        return;
    };

    assert_eq!(
        watcher_a.subscribe_events().await.ok(),
        Some(IpcResponse::Subscribed)
    );

    verify_pair_and_ping(
        &daemon_a,
        &daemon_b,
        &mut client_a,
        &mut client_b,
        &mut watcher_a,
    )
    .await;

    let pinned_phone_id = daemon_b.device_id();
    daemon_b.shutdown().await;

    // Simulate a MITM / impersonator claiming the SAME DeviceId but with a DIFFERENT Ed25519 key.
    let identity_dir = AppPaths::from_root(dir_b.path()).identity_dir();
    let forged = rustlink_crypto::DeviceIdentity::generate(pinned_phone_id);
    assert!(forged.is_ok());
    if let Ok(forged) = forged {
        assert!(forged.save_to_dir(&identity_dir).is_ok());
    }

    let Some(impersonator) =
        spawn_test_daemon(dir_b.path(), "Phone Impersonator", DeviceType::Phone).await
    else {
        daemon_a.shutdown().await;
        return;
    };

    let attempt = client_a
        .request(&IpcRequest::Connect {
            address: impersonator.tcp_addr(),
        })
        .await;
    assert!(matches!(
        attempt,
        Ok(IpcResponse::Error {
            ref code,
            ref message,
        }) if code == "handshake_failed" && message.contains("fingerprint mismatch")
    ));

    daemon_a.shutdown().await;
    impersonator.shutdown().await;
}

#[tokio::test]
async fn exchanges_bidirectional_telemetry_and_live_notifications() {
    let (Ok(dir_pc), Ok(dir_phone)) = (tempdir(), tempdir()) else {
        return;
    };
    let (Some(daemon_pc), Some(daemon_phone)) = (
        spawn_test_daemon(dir_pc.path(), "Fedora Laptop", DeviceType::Laptop).await,
        spawn_test_daemon(dir_phone.path(), "Redmi Note 12", DeviceType::Phone).await,
    ) else {
        return;
    };

    let (Ok(mut cli_pc), Ok(mut cli_phone), Ok(mut watch_pc)) = (
        IpcClient::connect(daemon_pc.socket_path()).await,
        IpcClient::connect(daemon_phone.socket_path()).await,
        IpcClient::connect(daemon_pc.socket_path()).await,
    ) else {
        daemon_pc.shutdown().await;
        daemon_phone.shutdown().await;
        return;
    };

    assert_eq!(
        watch_pc.subscribe_events().await.ok(),
        Some(IpcResponse::Subscribed)
    );

    verify_pair_and_ping(
        &daemon_pc,
        &daemon_phone,
        &mut cli_pc,
        &mut cli_phone,
        &mut watch_pc,
    )
    .await;

    // 1. Live Linux host telemetry should be available via IPC and synced to the phone.
    let host_t = cli_pc.request(&IpcRequest::GetHostTelemetry).await;
    assert!(matches!(
        host_t,
        Ok(IpcResponse::HostTelemetry(ref t)) if t.memory_total_mb.is_some_and(|m| m > 0)
    ));

    // 2. Phone pushes exact 53% charging telemetry -> PC stores & exposes it live.
    let push_t = cli_phone
        .request(&IpcRequest::FeatureAction {
            device_id: daemon_pc.device_id(),
            capability: Capability::telemetry(),
            action: "report".to_owned(),
            body: json!({
                "battery_percent": 53,
                "charging": true,
                "power_source": "usb",
                "os_name": "Android 14",
                "device_model": "Redmi Note 12",
                "timestamp_ms": 1_798_310_000_000u64
            }),
        })
        .await;
    assert!(matches!(push_t, Ok(IpcResponse::Ok { .. })));

    assert!(
        wait_for_event(&mut watch_pc, |ev| {
            matches!(
                ev,
                LinkEvent::FeatureEvent { capability, action, .. }
                    if capability.as_str() == Capability::TELEMETRY && action == "report"
            )
        })
        .await
    );

    let peer_t = cli_pc.request(&IpcRequest::GetPeerTelemetry).await;
    assert!(matches!(
        peer_t,
        Ok(IpcResponse::PeerTelemetry(Some(ref info)))
            if info.telemetry.battery_percent == Some(53)
                && info.telemetry.charging == Some(true)
    ));

    // 3. Phone mirrors a live notification -> PC lists it and can dismiss it.
    verify_notification_flow(&daemon_pc, &mut cli_pc, &mut cli_phone, &mut watch_pc).await;

    daemon_pc.shutdown().await;
    daemon_phone.shutdown().await;
}

async fn verify_notification_flow(
    daemon_pc: &DaemonHandle,
    cli_pc: &mut IpcClient,
    cli_phone: &mut IpcClient,
    watch_pc: &mut IpcClient,
) {
    let push_notif = cli_phone
        .request(&IpcRequest::FeatureAction {
            device_id: daemon_pc.device_id(),
            capability: Capability::notifications(),
            action: "posted".to_owned(),
            body: json!({
                "id": "wa-42",
                "package_name": "com.whatsapp",
                "app_name": "WhatsApp",
                "title": "Nikos",
                "body": "See you at 8!",
                "timestamp_ms": 1_798_310_000_500u64,
                "dismissable": true
            }),
        })
        .await;
    assert!(matches!(push_notif, Ok(IpcResponse::Ok { .. })));

    assert!(
        wait_for_event(watch_pc, |ev| {
            matches!(
                ev,
                LinkEvent::FeatureEvent { capability, action, .. }
                    if capability.as_str() == Capability::NOTIFICATIONS && action == "posted"
            )
        })
        .await
    );

    let list_before = cli_pc.request(&IpcRequest::ListNotifications).await;
    assert!(matches!(
        list_before,
        Ok(IpcResponse::Notifications(ref list))
            if list.len() == 1
                && list[0].notification.id == "wa-42"
                && list[0].notification.app_name == "WhatsApp"
    ));

    let dismissed = cli_pc
        .request(&IpcRequest::DismissNotification {
            id: "wa-42".to_owned(),
        })
        .await;
    assert!(matches!(dismissed, Ok(IpcResponse::Ok { .. })));

    let list_after = cli_pc.request(&IpcRequest::ListNotifications).await;
    assert!(matches!(
        list_after,
        Ok(IpcResponse::Notifications(ref list)) if list.is_empty()
    ));
}
