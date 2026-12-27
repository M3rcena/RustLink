# RustLink Android Companion

Native Android companion app (**Kotlin 2.3 + Jetpack Compose + Material 3**) for **RustLink** (Android 10 / API 29+).

## Features

- **QR Code & Bluetooth Pairing:** Scans the `rustlink://pair?...` QR code from RustLink Desktop (Welcome screen or Settings) using CameraX + pure-Java ZXing Core to extract the PC's Bluetooth MAC, RFCOMM UUID, and pinned SHA-256 certificate fingerprint — or links directly from your paired Bluetooth devices list.
- **Direct Bluetooth RFCOMM + Mutual TLS 1.3:** Connects straight to `rustlinkd` over Bluetooth (`e84a3b10-7c4d-4f2a-9a1e-526c696e6b01`, RFCOMM channel 22 fallback) using BouncyCastle 1.80 mutual TLS 1.3 with Ed25519 X.509 certificates and symmetric 6-digit SAS verification — no Wi-Fi required.
- **Exact 1% Battery & Charging Telemetry:** Streams live `BatteryManager` readings (`level`, `charging`, `ac`/`usb`/`wireless`) to replace coarse 20% Bluetooth HFP steps.
- **Live Notification Mirroring with App Icons & Lock Redaction:**
  - Resolves real app display names and caches 48×48 PNG launcher icons.
  - Respects Android lock screen and App Lock hidden-content settings (`KeyguardManager`, `lock_screen_allow_private_notifications`, `Ranking.lockscreenVisibilityOverride`, `VISIBILITY_PRIVATE`/`SECRET`, and MIUI flags) so hidden content is never leaked to PC while locked, and automatically re-syncs on lock/unlock.
  - Honors individual dismiss and clear-all commands sent from Linux.
- **Live Call Log & SMS Sync:** Reads recent calls (`CallLog.Calls`) and SMS threads (`Telephony.Sms`) with contact name resolution and pushes live updates via `ContentObserver`s.
- **Live Linux PC Dashboard:** Displays your Linux PC's battery ring, charging state, OS, model, and RAM usage on your phone.

## Building & Installing from Terminal (No Android Studio Required)

Connect your Android phone over USB with **USB Debugging** enabled and run from the repository root:

```bash
./scripts/install-android-release.sh
```

What the script does:
1. Detects a full JDK (`bin/javac`, e.g. JDK 21), Gradle 9.7+, Android SDK, and `adb`.
2. Creates a persistent local release signing keystore once at `~/.config/rustlink/android-release.jks`.
3. Builds a signed, R8-minified production release APK (`android/app/build/outputs/apk/release/app-release.apk`).
4. Installs it over USB (`adb install -r`) and launches RustLink on your phone.

## Permissions Requested

| Permission | Purpose |
| --- | --- |
| `BLUETOOTH_CONNECT`, `BLUETOOTH_SCAN` | List paired Linux PCs and open the encrypted Bluetooth RFCOMM channel. |
| `CAMERA` | Scan the pairing QR code displayed by RustLink Desktop. |
| `POST_NOTIFICATIONS` | Display the persistent foreground-service notification keeping the Bluetooth link alive. |
| `QUERY_ALL_PACKAGES` | Resolve real human-readable app names and launcher icons for mirrored notifications on Android 11+. |
| `READ_CALL_LOG`, `READ_SMS`, `READ_CONTACTS` | Sync recent call history and SMS threads with contact display names to Linux. |
| **Notification Access** *(System Settings)* | Enable `RustLinkNotificationService` to mirror notifications and honor remote dismissals. |

## First-Time Pairing Steps

1. Launch RustLink on Linux (`./scripts/run-ui.sh`).
2. Launch RustLink on Android and grant the requested permissions.
3. Tap **Scan QR Code** and point your phone at the QR code on Linux.
4. Confirm the matching **6-digit SAS code** and click **Accept** on Linux.
5. On Android's connected dashboard, tap **Enable** next to **Notification Sync** to grant Notification Access (on MIUI/HyperOS, also disable battery restrictions / enable Autostart for reliable background delivery).
