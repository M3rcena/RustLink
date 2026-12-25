# RustLink Architecture

## Design Goals

1. **Incremental feature development**: Every Phone Link capability (Battery, Clipboard, Notifications, Media, File Transfer, SMS, Find Phone) implements the `rustlink_core::Feature` trait and communicates over `PacketPayload::Feature { capability, action, body }` without altering core framing or TLS plumbing.
2. **Real-time testability**: Every daemon event flows through `EventBus` (`tokio::sync::broadcast`) and is exposed over Unix IPC (`rustlink watch`) so developers and UIs observe every state transition live.
3. **UI-agnostic daemon**: `rustlinkd` owns networking, crypto, trust, and Linux integrations. Any UI (GTK4/libadwaita, Iced, Slint, COSMIC, Waybar, or CLI) connects over the local `0600` Unix socket at `$XDG_RUNTIME_DIR/rustlink/daemon.sock` (and later optionally D-Bus via pure-Rust `zbus`).
4. **Memory safety & minimal attack surface**: `#![forbid(unsafe_code)]`, post-quantum TLS 1.3 via `rustls` + `aws-lc-rs` (no OpenSSL, no TLS 1.2), bounded 1 MiB frames, bounded 2 KiB UDP beacons, and zero `unwrap`/`expect`/`panic` in production code.

## Trust & Pairing Model

1. **First boot**: `rustlinkd` creates `$XDG_DATA_HOME/rustlink/identity/` (`0700`), generates a UUIDv4 `DeviceId` and a self-signed Ed25519 X.509 certificate, and writes `identity.key.pem` atomically with `0600` permissions.
2. **TLS 1.3 mutual authentication**: Both server and client present certificates and verify TLS 1.3 `CertificateVerify` signatures (`verify_tls13_signature`), proving private-key ownership on every connection.
3. **TOFU verification**:
   - After TLS handshake, peers exchange `Hello` packets.
   - `TrustStore::verify_peer(device_id, peer_cert_fingerprint)` runs a constant-time SHA-256 comparison (`subtle::ConstantTimeEq`).
   - **Matched**: Session starts `trusted = true`; all capabilities are available.
   - **Mismatched**: Session immediately sends `Disconnect` and terminates (blocks key substitution / MITM).
   - **Unknown**: Session starts `trusted = false`; only `PairRequest`, `PairResponse`, `Heartbeat`, and `Disconnect` are accepted. All `Ping` and `Feature` packets are rejected.
4. **Symmetric 6-digit SAS**:
   - Both sides independently compute `SHA-256("rustlink-sas-v1" || min(fp_a, fp_b) || max(fp_a, fp_b))` mod `1_000_000`, displayed as `XXX-XXX`.
   - Accepting pairing pins the exact `CertFingerprint` atomically in `trusted_peers.json` (`0600`) and upgrades the active session to `trusted = true`.

## How to Add a New Feature Plugin

1. Add or use a capability constant in `rustlink-protocol::Capability` (e.g. `Capability::BATTERY`).
2. Create a new module or crate (e.g. `crates/rustlink-feature-battery` or module under `rustlink-core`) implementing `rustlink_core::Feature`:
   - `capability(&self) -> Capability`
   - `handle_packet(&self, ctx, peer, action, body) -> FeatureFuture`
3. Register the feature in `FeatureRegistry` when booting `rustlinkd`.
4. Test it immediately in real time using:
   - `rustlink watch`
   - `rustlink feature <device-id> rustlink.<name> <action> --body '{...}'`
5. Add unit tests + an end-to-end two-daemon test in `crates/rustlinkd/tests/`.
