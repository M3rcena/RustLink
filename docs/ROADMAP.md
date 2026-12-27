# RustLink Roadmap

RustLink is built **one feature at a time**, with live hardware testing on Linux + Android and automated checks before advancing to the next milestone.

## Phase 0 — Core Foundation (Done)
- [x] Cargo workspace (Rust 2024 edition), strict lints (`forbid(unsafe_code)` in core crates, zero `unwrap`/`expect`/`panic`), release LTO optimizations, and `deny.toml`.
- [x] `rustlink-protocol`: versioned wire envelopes, bounded `1 MiB` length-prefixed frames, capability registry, UDP discovery beacons.
- [x] `rustlink-crypto`: Ed25519 self-signed X.509 identity (`0600`), constant-time SHA-256 fingerprints, symmetric 6-digit SAS pairing codes, TOFU `TrustStore`, post-quantum TLS 1.3-only mTLS (`rustls` + `aws-lc-rs`).
- [x] `rustlink-core`: XDG paths, `--instance` isolation, TOML config, `EventBus`, `DeviceRegistry`, and extensible `Feature` plugin trait + `PingFeature`.
- [x] `rustlink-transport`, `rustlink-ipc`, `rustlinkd`, and `rustlink` CLI with `watch`, `pair`, `accept`, `ping`, and `feature` commands.
- [x] Automated end-to-end integration tests + live CLI smoke test.

## Phase 1 — Bluetooth Transport, Desktop UI & Android Companion (Done)
- [x] **`rustlink-bluetooth`:** Pure-Rust `zbus` BlueZ controller management, device discovery, pairing/connecting, AVRCP media control, HFP battery fallback, and RFCOMM channel 22 + SDP XML profile server.
- [x] **`rustlink-ui` (Slint 1.19):** Frameless startup splash, maximized window, custom brand emblem, 5 accent themes + dark/light mode, minimalist QR + Bluetooth linking screen, full-width Bento Home dashboard, and dedicated Media / Calls / SMS Messages / Events / Settings tabs.
- [x] **Android Companion (`android/`):** Native Kotlin 2.3 + Jetpack Compose app speaking mutual TLS 1.3 (BouncyCastle 1.80) over Bluetooth RFCOMM, CameraX + pure-Java ZXing QR scanner, circular splash, linking screen, live PC dashboard, and `./scripts/install-android-release.sh` production build script.

## Phase 2 — Live Telemetry, Notifications, Calls & SMS Sync (Done)
- [x] **Bidirectional Telemetry (`rustlink.telemetry`):** Exact 1% phone battery & charging status on Linux + live Linux laptop battery, OS, model, and RAM on Android.
- [x] **Notification Mirroring (`rustlink.notifications`):** Real Android app names & 48×48 PNG icons, lock-screen & App Lock content redaction (`Locked` / `"Content hidden"`), two-way remote dismiss/clear, and native Linux D-Bus desktop popups (`org.freedesktop.Notifications` with `image-data` icons).
- [x] **Recent Call Log Sync (`rustlink.calls`):** Real Android call history with contact name lookup, live `ContentObserver` updates, Home **Latest Calls** preview card, and full **Calls** tab.
- [x] **SMS Thread Sync (`rustlink.sms`):** Real Android SMS inbox threads with contact name lookup, live `ContentObserver` updates, Home **Latest Messages** preview card, and full **SMS Messages** tab.
- [x] **Media Control:** Live Bluetooth AVRCP playback metadata & controls on Home and dedicated **Media** tab.

## Phase 3 — Interactive Features & Polish (Next, One at a Time)
- [ ] **Interactive SMS Messaging (`rustlink.sms`):** Open full SMS conversation history and send SMS replies directly from Linux.
- [ ] **Live Call Controls & Audio (`rustlink.calls` + HFP/PipeWire):** Dial numbers, answer/reject incoming calls, and route call audio through Linux.
- [ ] **Contacts Sync (`rustlink.contacts`):** Browse and search phone contacts in the **Contacts** tab for quick calling & texting.
- [ ] **Clipboard Sync (`rustlink.clipboard`):** Bidirectional Wayland/X11 clipboard sharing with size caps and sensitive-content guards.
- [ ] **Encrypted File & Photo Transfer (`rustlink.files`):** Chunked, resumable, SHA-256 verified file transfer over the TLS 1.3 link.
- [ ] **Find My Device (`rustlink.find_device`):** Ring/vibrate paired phone from desktop even on silent.
- [ ] **Desktop Polish & Packaging:** System tray icon, `systemd --user` service (`rustlinkd.service`), autostart, and Fedora RPM / Flatpak packages.
