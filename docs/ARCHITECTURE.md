# RustLink Architecture

## Design Goals

1. **Bluetooth-first, zero-Wi-Fi transport:** RustLink works directly over Bluetooth RFCOMM so Linux and Android stay linked anywhere — with optional LAN TCP/UDP transport sharing the exact same TLS 1.3 session and framing layer.
2. **Incremental feature plugins:** Every capability (`rustlink.ping`, `rustlink.telemetry`, `rustlink.notifications`, `rustlink.calls`, `rustlink.sms`, and upcoming plugins) implements `rustlink_core::Feature` and communicates over `PacketPayload::Feature { capability, action, body }` without modifying transport or crypto plumbing.
3. **Real-time event bus:** Every daemon state change flows through `EventBus` (`tokio::sync::broadcast`) and is pushed over Unix IPC (`SubscribeEvents`) to `rustlink-ui` and `rustlink watch` for immediate UI updates.
4. **UI-agnostic daemon:** `rustlinkd` owns BlueZ, TLS 1.3 networking, Ed25519 identity, TOFU trust pinning, and live state stores. Any frontend (`rustlink-ui`, `rustlink` CLI, or future tray/extensions) talks over the owner-only `0600` Unix socket at `$XDG_RUNTIME_DIR/rustlink/daemon.sock`.
5. **Memory safety & minimal attack surface:** `#![forbid(unsafe_code)]` across core/daemon/protocol crates, post-quantum TLS 1.3 via `rustls` + `aws-lc-rs` (no OpenSSL, no TLS 1.2), bounded `1 MiB` frames, sanitized & length-bounded wire fields, and zero `unwrap`/`expect`/`panic` in production code.

## Transport Layer

### Bluetooth RFCOMM (`rustlink-bluetooth`)
- `rustlinkd` registers a BlueZ `org.bluez.Profile1` server at `/io/rustlink/bt_profile` under custom 128-bit UUID `e84a3b10-7c4d-4f2a-9a1e-526c696e6b01`.
- Publishes an explicit SDP XML record (`PublicBrowseRoot` + custom UUID + `0x1101`) bound to **RFCOMM channel 22** with `RequireAuthentication = false` and `RequireAuthorization = false` (authentication and encryption are enforced strictly inside the stream by mutual TLS 1.3 + Ed25519 pinning).
- BlueZ passes accepted RFCOMM file descriptors via `NewConnection`, which `RfcommStream` wraps as non-blocking Tokio `AsyncRead + AsyncWrite` streams with zero `unsafe` code.
- Android (`BtTlsClient.kt`) dials via `createInsecureRfcommSocketToServiceRecord(uuid)`, falling back to `createRfcommSocketToServiceRecord(uuid)` and direct channel 22 if Android's SDP cache is stale.
- Standard BlueZ D-Bus interfaces also provide adapter discovery, pairing, AVRCP media playback controls, and HFP battery fallback when the companion app is not connected.

### Optional LAN TCP/UDP (`rustlink-transport`)
- `TlsServer` listens on TCP (`0.0.0.0:17160` by default) and `LanDiscovery` broadcasts/receives bounded `2 KiB` `RLNK` UDP beacons. Both TCP and Bluetooth RFCOMM streams feed into the same `accept_tls_stream()` -> `PeerSession` pipeline.

## Trust, QR Pinning & Pairing Model

1. **Identity generation:** On first boot, `rustlinkd` creates `$XDG_DATA_HOME/rustlink/identity/` (`0700`), generates a UUIDv4 `DeviceId` and a self-signed Ed25519 X.509 certificate, and writes `identity.key.pem` atomically with `0600` permissions. Android generates an equivalent Ed25519 X.509 identity in app-private storage using BouncyCastle.
2. **QR code handoff:** Desktop renders a `rustlink://pair?bt=<MAC>&name=<HOST>&uuid=<UUID>&id=<DEVICE_ID>&fp=<64_HEX_SHA256>` QR code. Scanning it on Android pins the expected 64-hex SHA-256 certificate fingerprint before the TLS handshake finishes.
3. **TLS 1.3 mutual authentication:** Both Linux (`rustls` + `aws-lc-rs`) and Android (BouncyCastle 1.80 using TLS 1.3 `Certificate(certificateRequestContext, CertificateEntry[])`) present certificates and verify TLS 1.3 `CertificateVerify` signatures (`Ed25519`).
4. **TOFU verification:**
   - After TLS completes, both peers exchange `Hello` packets (`DeviceInfo` with `protocol_version = 1` and advertised capabilities).
   - `TrustStore::verify_peer(device_id, peer_cert_fingerprint)` performs a constant-time SHA-256 comparison (`subtle::ConstantTimeEq`).
   - **Matched:** Session starts `trusted = true`; desktop immediately sends host telemetry and requests peer telemetry, calls, and SMS.
   - **Mismatched:** Session sends `Disconnect` and terminates immediately.
   - **Unknown:** Session starts `trusted = false`; only `PairRequest`, `PairResponse`, `Heartbeat`, and `Disconnect` are allowed.
5. **Symmetric 6-digit SAS:**
   - Both sides independently compute `SHA-256("rustlink-sas-v1" || min(fp_a, fp_b) || max(fp_a, fp_b)) mod 1_000_000`, formatted as `XXX-XXX`.
   - Accepting on desktop pins the exact `CertFingerprint` atomically in `trusted_peers.json` (`0600`), promotes the phone's Bluetooth address into `linked_phone.json` (if not already linked), stops Bluetooth discovery, and transitions both Linux and Android straight into their connected dashboards.

## Built-In Capabilities & Data Flow

| Capability | Actions | Purpose |
| --- | --- | --- |
| `rustlink.ping` | `echo` | Round-trip latency & connectivity verification. |
| `rustlink.telemetry` | `report`, `request` | Bidirectional exact 1% battery, charging, power source, OS, hardware model, and Linux RAM (`sysfs`/`procfs`). |
| `rustlink.notifications` | `posted`, `sync`, `removed`, `dismiss`, `clear` | Real-time phone notification mirroring (with base64 48×48 PNG app icons, lock-screen/App Lock `is_locked` privacy redaction, and PC-to-phone dismiss/clear). |
| `rustlink.calls` | `sync`, `request` | Syncs recent incoming/outgoing/missed call history from Android `CallLog.Calls` with contact name resolution. |
| `rustlink.sms` | `sync`, `request` | Syncs recent SMS conversation threads from Android `Telephony.Sms` with contact name resolution. |

### Desktop Notification & Privacy Pipeline
- **Android Privacy Redaction:** Because `NotificationListenerService` receives private extras even while locked, `RustLinkNotificationService` explicitly checks `KeyguardManager.isKeyguardLocked` / `isDeviceLocked`, `lock_screen_allow_private_notifications`, `Ranking.lockscreenVisibilityOverride`, channel lock-screen visibility, `VISIBILITY_PRIVATE`/`SECRET`, `publicVersion`, and MIUI hidden flags. When hidden or locked, private text is **never transmitted** — only the app name, app icon, `is_locked = true`, and `"Content hidden"`. Lock/unlock broadcasts (`ACTION_USER_PRESENT` / `ACTION_SCREEN_OFF`) trigger an automatic re-sync.
- **Linux Native Popups (`desktop_notify.rs`):** When `rustlink-ui` receives a `rustlink.notifications:posted` event, it sends a native `org.freedesktop.Notifications.Notify` D-Bus call (Spec 1.2) including the decoded Android app icon via the `image-data` `(iiibiiay)` RGBA hint. Reconnect `sync` dumps update the UI list without spamming desktop popups.

## How to Add a New Feature Plugin

1. Add or reuse a capability constant in `rustlink-protocol::Capability` and add sanitized payload structs in `crates/rustlink-protocol/src/`.
2. Implement `rustlink_core::Feature` (with a bounded thread-safe store in `crates/rustlink-core/src/live_state.rs` or a dedicated crate).
3. Register the feature in `DaemonRuntime::start()` (`crates/rustlinkd/src/daemon.rs`) and expose any needed IPC requests/responses in `crates/rustlink-ipc`.
4. Add matching wire models & handlers in `android/app/src/main/java/io/rustlink/android/` and bind to `crates/rustlink-ui`.
5. Test live with `rustlink watch`, unit tests, and E2E integration tests in `crates/rustlinkd/tests/`, then verify with `./scripts/check.sh`.
