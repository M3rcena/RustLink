# RustLink

**RustLink** is a fast, memory-safe, native Linux equivalent of Phone Link written in Rust, paired with a native Android companion app (Kotlin + Jetpack Compose).

It connects directly over **Bluetooth RFCOMM + mutual TLS 1.3** — **no Wi-Fi required** — and is built around a clean, modular daemon + IPC architecture so features can be added and tested in real time one at a time.

## Current Features

- **Bluetooth-First Encrypted Link (No Wi-Fi Needed):** BlueZ RFCOMM profile (channel 22 + SDP record, UUID `e84a3b10-7c4d-4f2a-9a1e-526c696e6b01`) carrying mutual TLS 1.3 with Ed25519 certificates and symmetric 6-digit SAS pairing verification (plus optional LAN TCP/UDP transport).
- **QR Code & Bluetooth Device Linking:** Scan the desktop pairing QR code (`rustlink://pair?...`) from the Android app using CameraX + ZXing, verify the 6-digit code, and click **Accept** on Linux.
- **Exact Bidirectional Telemetry:** Live 1% phone battery, charging status, and power source on Linux (replacing coarse 20% Bluetooth HFP steps), plus live Linux laptop battery, OS, model, and RAM usage on Android.
- **Live Notifications + Native Linux Popups:**
  - Mirrors phone notifications with real Android app names and launcher icons.
  - Sends native Linux desktop popups (`org.freedesktop.Notifications` over D-Bus with Freedesktop `image-data` icon hints) so you see alerts even when RustLink is minimized.
  - **Privacy-respecting Lock / App Lock Redaction:** Never leaks private notification contents while the phone is locked or when an app hides sensitive content — displays the app icon, `Locked` badge, and `"Content hidden"` instead.
  - **Two-Way Dismiss:** Dismissing or clearing notifications on Linux dismisses them on your phone.
- **Recent Calls & SMS Sync:** Syncs recent incoming/outgoing/missed call history (`rustlink.calls`) and SMS conversations (`rustlink.sms`) with contact name resolution into Home preview cards and dedicated **Calls** & **Messages** tabs.
- **Bluetooth Media Control:** Live AVRCP track metadata and play/pause/next/previous controls on the Home widget and dedicated **Media** tab.
- **Native Desktop UI (`rustlink-ui`):** Built with Slint 1.19 for Wayland/X11, featuring a frameless startup splash, maximized workspace, 5 accent themes + dark/light mode, and collapsible sidebar.

## Architecture at a Glance

```text
+---------------------------+     Unix Domain Socket (0600)      +----------------------------+
|   Linux Frontends         | <================================> |         rustlinkd          |
|  - rustlink-ui (Slint)    |   Length-prefixed JSON IPC +       |  Background Linux Daemon   |
|  - rustlink CLI           |   real-time LinkEvent streaming    |  - FeatureRegistry         |
|  - D-Bus Desktop Notifs   |                                    |  - DeviceRegistry / Events |
+---------------------------+                                    |  - TrustStore (TOFU)       |
                                                                 |  - BlueZ Manager + RFCOMM  |
                                                                 +-------------+--------------+
                                                                               |
                                          Bluetooth RFCOMM (Ch 22 / SDP)       |  Optional LAN TCP/UDP
                                          + Mutual TLS 1.3 (Ed25519)           |  (RLNK Discovery)
                                          + Bounded 1 MiB JSON Frames          v
                                                                 +----------------------------+
                                                                 |  RustLink Android App      |
                                                                 |  Kotlin + Jetpack Compose  |
                                                                 |  BouncyCastle TLS 1.3      |
                                                                 +----------------------------+
```

### Workspace Crates & Companion App

| Component | Purpose |
| --- | --- |
| [`rustlink-protocol`](crates/rustlink-protocol) | Pure, I/O-free wire types, `Capability` registry, `DeviceInfo`, telemetry, notifications (with icons & lock flag), call logs, SMS threads, UDP beacons, and bounded length-prefixed framing (`1 MiB` max). |
| [`rustlink-crypto`](crates/rustlink-crypto) | Ed25519 self-signed X.509 identity (`0600` keys, zeroized in memory), constant-time SHA-256 fingerprints, symmetric 6-digit SAS pairing codes, disk-backed TOFU `TrustStore`, and post-quantum TLS 1.3-only mTLS (`rustls` + `aws-lc-rs`, zero OpenSSL). |
| [`rustlink-core`](crates/rustlink-core) | XDG directory resolution (`--instance` isolation), TOML config, `EventBus`, `DeviceRegistry`, pure-Rust Linux sysfs/procfs host telemetry, live state stores, and the `Feature` plugin trait (`Ping`, `Telemetry`, `Notifications`, `Calls`, `Messages`). |
| [`rustlink-bluetooth`](crates/rustlink-bluetooth) | Pure-Rust `zbus` integration with Linux BlueZ: adapter discovery, pairing/connecting, AVRCP media transport, HFP battery fallback, and RFCOMM channel 22 + SDP XML profile server. |
| [`rustlink-transport`](crates/rustlink-transport) | Async TLS 1.3 mTLS sessions over both TCP and Bluetooth RFCOMM streams (`TCP_NODELAY`, handshake timeouts, split reader/writer) plus optional LAN UDP discovery. |
| [`rustlink-ipc`](crates/rustlink-ipc) | Owner-only (`0600`) Unix domain socket IPC server/client supporting request/response and live `SubscribeEvents` push streams. |
| [`rustlinkd`](crates/rustlinkd) | Background Linux daemon binary (`rustlinkd`) + embeddable `DaemonRuntime` library. |
| [`rustlink-cli`](crates/rustlink-cli) | Ergonomic CLI (`rustlink`) for status, Bluetooth management, pairing, live event watching (`rustlink watch`), RTT ping, and raw feature testing. |
| [`rustlink-ui`](crates/rustlink-ui) | Native Linux desktop UI (`rustlink-ui`, Slint 1.19) with splash screen, QR + Bluetooth linking, Home Bento dashboard, Media/Calls/Messages/Events/Settings tabs, icon cache, and Freedesktop D-Bus desktop notifications. |
| [`android/`](android) | Native Android companion app (Kotlin 2.3 + Jetpack Compose + AGP 9 + BouncyCastle TLS 1.3 + CameraX/ZXing QR scanner). |

## Security & Code Quality Baseline

- **`#![forbid(unsafe_code)]`** enforced across all core/daemon/library crates (`rustlink-ui` restricts `unsafe_code` strictly to Slint's generated macro module).
- **Zero `unwrap()` / `expect()` / `panic!()`** in production code (denied at workspace Clippy level alongside `pedantic` and `nursery`).
- **TLS 1.3 only, mutual authentication** (`rustls` + `aws-lc-rs` with hybrid post-quantum key exchange on Linux; BouncyCastle TLS 1.3 on Android — no legacy TLS 1.2, no OpenSSL).
- **TOFU certificate pinning + 6-digit SAS pairing:** Untrusted peers cannot invoke `Ping` or any `Feature` until explicitly paired; certificate mismatches on paired devices are immediately rejected.
- **Release optimizations:** `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "abort"`, with `overflow-checks = true` retained for arithmetic safety.

## Quick Start

### 1. Launch the Linux Desktop App

Automatically starts an embedded `rustlinkd` if no standalone daemon is running:

```bash
./scripts/run-ui.sh
# or:
cargo run --bin rustlink-ui
```

### 2. Build & Install the Android Companion App (Production Release APK)

Connect your Android phone (Android 10 / API 29+) via USB with USB Debugging enabled and run:

```bash
./scripts/install-android-release.sh
```

This generates a local signing keystore once (`~/.config/rustlink/android-release.jks`), builds a signed R8-optimized release APK, installs it via `adb`, and launches it. See [android/README.md](android/README.md) for prerequisites and permissions details.

### 3. Pair & Link

1. Open **RustLink** on Linux (stays on the Linking screen with a live QR code and nearby Bluetooth devices).
2. Open **RustLink** on Android, grant the requested permissions, and tap **Scan QR Code** (or pick your paired Linux PC under **Bluetooth Devices**).
3. Verify the matching **6-digit SAS code** on both screens and click **Accept** on Linux.
4. Enable **Notification Sync** in the Android app to mirror live notifications and icons.

## Real-Time Two-Instance CLI Smoke Test

To test daemon-to-daemon pairing, telemetry, and messaging locally without a phone:

```bash
./scripts/smoke-test.sh
```

Or run two isolated daemons manually using `--instance desktop` and `--instance phone` with `rustlinkd` and `rustlink`.

## Development Checks

```bash
./scripts/check.sh
```

Runs `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --all-targets`, and `cargo-audit` / `cargo-deny` when installed.

## Documentation

- [Architecture & Security Model](docs/ARCHITECTURE.md)
- [Feature Roadmap](docs/ROADMAP.md)
- [Android Companion Guide](android/README.md)
- [Design System Master](design-system/rustlink/MASTER.md)
