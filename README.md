# RustLink

**RustLink** is a fast, memory-safe, native Linux equivalent of Phone Link written in Rust.

It is built around a clean, modular daemon + IPC architecture so we can add **one feature at a time** (Battery, Notifications, Clipboard, File Transfer, Media Control, SMS, Find Phone, Desktop UI) and test each feature **in real time** from day one.

## Architecture at a Glance

```text
+-----------------------+        Unix Domain Socket (0600)        +------------------------+
|  Frontends / Clients  | <=====================================> |       rustlinkd        |
|  - rustlink CLI       |   Length-prefixed JSON IPC + live       |  Background Daemon     |
|  - Future Desktop UI  |   real-time LinkEvent streaming         |  - FeatureRegistry     |
|  - Tray / Extensions  |                                         |  - DeviceRegistry      |
+-----------------------+                                         |  - EventBus            |
                                                                  |  - TrustStore (TOFU)   |
                                                                  +-----------+------------+
                                                                              |
                                               TLS 1.3 Mutual-Auth (Ed25519)  |  UDP LAN Discovery
                                               + Bounded Length-Prefixed Wire |  (RLNK Beacons)
                                                                              v
                                                                  +------------------------+
                                                                  |   Phone / Linux Peer   |
                                                                  +------------------------+
```

### Workspace Crates

| Crate | Purpose |
| --- | --- |
| [`rustlink-protocol`](crates/rustlink-protocol) | Pure, I/O-free wire types, `Capability` registry, `DeviceInfo`, UDP beacons, and bounded length-prefixed framing (1 MiB max). |
| [`rustlink-crypto`](crates/rustlink-crypto) | Ed25519 self-signed X.509 identity (`0600` keys, zeroized in memory), constant-time SHA-256 fingerprints, symmetric 6-digit SAS pairing codes, disk-backed TOFU `TrustStore`, and post-quantum TLS 1.3-only mTLS (`rustls` + `aws-lc-rs`, zero OpenSSL). |
| [`rustlink-core`](crates/rustlink-core) | XDG directory resolution (`--instance` isolation), TOML config, `EventBus`, `DeviceRegistry`, and the extensible `Feature` plugin trait + built-in `PingFeature`. |
| [`rustlink-transport`](crates/rustlink-transport) | Async TLS 1.3 mTLS server/client (`TCP_NODELAY`, handshake timeouts, split reader/writer) and LAN UDP discovery. |
| [`rustlink-ipc`](crates/rustlink-ipc) | Owner-only (`0600`) Unix domain socket IPC server/client supporting request/response and live `SubscribeEvents` streams. |
| [`rustlinkd`](crates/rustlinkd) | Background Linux daemon binary (`rustlinkd`) + embeddable `DaemonRuntime` library. |
| [`rustlink-cli`](crates/rustlink-cli) | Ergonomic CLI (`rustlink`) for status, pairing, live event watching (`rustlink watch`), RTT ping, and raw feature testing. |
| [`rustlink-ui`](crates/rustlink-ui) | Native Linux desktop UI (`rustlink-ui`, built with Slint) featuring a frameless startup splash, welcome screen, 5 accent themes + dark/light modes, collapsible rounded sidebar, live pairing, and built-in local phone simulator. |

## Security & Code Quality Baseline

- **`#![forbid(unsafe_code)]`** enforced across every crate in the workspace.
- **Zero `unwrap()` / `expect()` / `panic!()`** in production code (denied at workspace Clippy level alongside `pedantic` and `nursery`).
- **TLS 1.3 only, mutual authentication** (`rustls` + `aws-lc-rs` with hybrid post-quantum key exchange, no legacy TLS 1.2, no OpenSSL).
- **TOFU certificate pinning + 6-digit SAS pairing**: untrusted peers cannot invoke `Ping` or any `Feature` until explicitly paired; certificate mismatches on paired devices are immediately rejected.
- **Release optimizations**: `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "abort"`, with `overflow-checks = true` retained for arithmetic safety.

## Quick Start: Launch the Desktop UI

Run the native Linux desktop window directly (automatically starts an embedded `rustlinkd` if none is running):

```bash
./scripts/run-ui.sh
# or:
cargo run --bin rustlink-ui
```

Inside the window, click **Start Phone Simulator** to spin up a local simulated phone peer over TLS 1.3, verify the 6-digit SAS pairing code, send live encrypted pings, and inspect the live event stream.

## Quick Start: Real-Time Two-Instance CLI Test

You can run two isolated daemons on your Linux machine right now to simulate a **Desktop + Phone** link in real time:

```bash
# Build workspace
cargo build

# Terminal 1: start the "desktop" daemon
cargo run --bin rustlinkd -- --instance desktop --name "Fedora Desktop" --listen 127.0.0.1 --tcp-port 17161 --no-discovery

# Terminal 2: start a simulated "phone" daemon
cargo run --bin rustlinkd -- --instance phone --name "Phone Sim" --device-type phone --listen 127.0.0.1 --tcp-port 17162 --no-discovery

# Terminal 3: watch live events on desktop in real time
cargo run --bin rustlink -- --instance desktop watch

# Terminal 4: connect, pair with 6-digit SAS verification, and ping!
cargo run --bin rustlink -- --instance desktop connect 127.0.0.1:17162
cargo run --bin rustlink -- --instance desktop devices
# Copy <PHONE_ID> and <DESKTOP_ID> from `status` / `devices`:
cargo run --bin rustlink -- --instance desktop pair <PHONE_ID>
cargo run --bin rustlink -- --instance phone accept <DESKTOP_ID>
cargo run --bin rustlink -- --instance desktop ping <PHONE_ID> --message "hello from Linux!"
```

Or run the automated live smoke test script:

```bash
./scripts/smoke-test.sh
```

## Development Checks

```bash
./scripts/check.sh
```

Runs `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --all-targets`, and checks `cargo-audit` / `cargo-deny` when installed.

## Documentation

- [Architecture & Security Model](docs/ARCHITECTURE.md)
- [Feature Roadmap (One Feature at a Time)](docs/ROADMAP.md)
