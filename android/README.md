# RustLink Android Companion

Native Android companion app (Kotlin + Jetpack Compose) for **RustLink**.

## Features
- **QR Pairing:** Scans the `rustlink://pair?...` QR code from RustLink Desktop (welcome screen or Settings) to extract the PC's Bluetooth MAC, RFCOMM UUID, and pinned SHA-256 certificate fingerprint.
- **Direct Bluetooth RFCOMM + Mutual TLS 1.3:** Connects straight to `rustlinkd` over Bluetooth (`e84a3b10-7c4d-4f2a-9a1e-526c696e6b01`) using BouncyCastle TLS 1.3 with Ed25519 X.509 certificates and symmetric 6-digit SAS verification — no Wi-Fi required.
- **Exact 1% Battery & Charging Telemetry:** Streams live `BatteryManager` readings (`level`, `charging`, `ac`/`usb`/`wireless`) to replace coarse 20% HFP steps.
- **Live Notification Mirroring & Remote Dismiss:** Mirrors Android notifications via `NotificationListenerService` and honors dismiss/clear actions from Linux.
- **Live Linux PC Dashboard:** Displays your Linux laptop's battery ring, charging state, OS, model, and RAM usage directly on your phone.

## Building & Installing on Your Phone
Open the `android/` directory in **Android Studio** (or build on a machine with sufficient RAM using Gradle 8.11 / JDK 17):
1. Pair your Android phone with your Linux PC via Bluetooth (already done if linked in RustLink Desktop).
2. Open `android/` in Android Studio and click **Run** on your Android device (Android 10 / API 29+).
3. On the phone, tap **Scan QR Code** and scan the QR code shown in RustLink Desktop (Welcome screen or **Settings → Pair Android Companion App**).
4. Verify the 6-digit code and click **Accept** on Linux.
5. Tap **Enable** next to **Notification Sync** on Android to grant notification mirroring access.
