# RustLink Roadmap

RustLink is developed **one feature at a time**, with real-time verification and tests before moving to the next milestone.

## Phase 0 — Core Foundation (Done)
- [x] Cargo workspace with Rust 2024 edition, strict lints (`forbid(unsafe_code)`, no `unwrap`/`expect`/`panic`), release LTO optimizations, and `deny.toml`.
- [x] `rustlink-protocol`: versioned wire packets, bounded length-prefixed frames, capability model, UDP discovery beacons.
- [x] `rustlink-crypto`: Ed25519 X.509 identity (`0600`), constant-time SHA-256 fingerprints, symmetric 6-digit SAS pairing codes, TOFU `TrustStore`, TLS 1.3-only mTLS.
- [x] `rustlink-core`: XDG paths, multi-instance support, TOML config, `EventBus`, `DeviceRegistry`, and `Feature` plugin trait + `PingFeature`.
- [x] `rustlink-transport`: async TLS 1.3 peer sessions + LAN UDP discovery.
- [x] `rustlink-ipc`, `rustlinkd`, and `rustlink` CLI with `watch`, `pair`, `accept`, `ping`, and `feature` commands.
- [x] Automated two-daemon integration test + live CLI smoke test.

## Phase 1 — Design & Core Linux Integrations (Next, One at a Time)
1. **Desktop UI Selection & Design** (`rustlink-ui` — e.g. GTK4/libadwaita for native GNOME/Fedora look, or Iced/Slint/COSMIC; connects to `rustlinkd` over IPC).
2. **Battery & Device Telemetry (`rustlink.battery`)** — live battery percentage, charging state, low-battery desktop alerts.
3. **Notification Sync (`rustlink.notifications`)** — mirror phone notifications onto Linux via `zbus` (`org.freedesktop.Notifications`) with dismiss/reply actions.
4. **Clipboard Sync (`rustlink.clipboard`)** — bidirectional Wayland/X11 clipboard sync with size caps and sensitive-content guards.
5. **Find My Device / Ring (`rustlink.find_device`)** — trigger audible ring / vibrate on paired phone.
6. **Media Control (`rustlink.media`)** — MPRIS2 (`org.mpris.MediaPlayer2`) bridge for play/pause/next/volume.
7. **Encrypted File & Photo Transfer (`rustlink.files`)** — chunked, resumable, SHA-256 verified streaming transfer over TLS 1.3.
8. **SMS & Messaging Relay (`rustlink.sms`)** — thread sync and replies from desktop.
9. **Mobile Companion App & Protocol Bridge** — Android companion app speaking the exact RustLink TLS 1.3 + JSON wire protocol (plus optional KDE Connect protocol adapter if desired).
10. **systemd User Service & Packaging** — `rustlinkd.service`, RPM/Flatpak packaging, and desktop autostart.
