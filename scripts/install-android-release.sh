#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ANDROID_DIR="$ROOT_DIR/android"
SDK_DIR="${ANDROID_HOME:-$HOME/Android/Sdk}"

if [[ ! -d "$SDK_DIR" ]]; then
    echo "error: Android SDK not found at $SDK_DIR (set ANDROID_HOME)" >&2
    exit 1
fi
export ANDROID_HOME="$SDK_DIR"
export ANDROID_SDK_ROOT="$SDK_DIR"

# Locate a full JDK (with javac), preferring JAVA_HOME, then ~/.jdks, then /usr/lib/jvm.
if [[ -z "${JAVA_HOME:-}" || ! -x "${JAVA_HOME}/bin/javac" ]]; then
    JDK_CANDIDATE="$(find "$HOME/.jdks" /usr/lib/jvm -maxdepth 3 -type f -path '*/bin/javac' 2>/dev/null | sort -V | tail -n 1 || true)"
    if [[ -n "$JDK_CANDIDATE" ]]; then
        export JAVA_HOME="$(dirname "$(dirname "$JDK_CANDIDATE")")"
        export PATH="$JAVA_HOME/bin:$PATH"
    fi
fi
if [[ -z "${JAVA_HOME:-}" || ! -x "${JAVA_HOME}/bin/javac" ]]; then
    echo "error: no JDK with javac found (install java-21-openjdk-devel or set JAVA_HOME)" >&2
    exit 1
fi
echo "==> Using JDK: $JAVA_HOME"

# Ensure local.properties points to the local Android SDK (ignored by git).
printf 'sdk.dir=%s\n' "$SDK_DIR" > "$ANDROID_DIR/local.properties"

# Locate Gradle 9.x (prefer PATH, fall back to cached Gradle 9.7.1 distribution).
GRADLE_BIN="$(command -v gradle || true)"
if [[ -z "$GRADLE_BIN" ]]; then
    GRADLE_BIN="$(find "$HOME/.gradle/wrapper/dists" -maxdepth 6 -type f -path '*/bin/gradle' 2>/dev/null | sort -V | tail -n 1 || true)"
fi
if [[ -z "$GRADLE_BIN" || ! -x "$GRADLE_BIN" ]]; then
    echo "error: gradle not found in PATH or ~/.gradle/wrapper/dists" >&2
    exit 1
fi

# Verify a USB or wireless ADB device is attached before spending time compiling.
ADB_BIN="$(command -v adb || echo "$SDK_DIR/platform-tools/adb")"
if [[ ! -x "$ADB_BIN" ]]; then
    echo "error: adb not found" >&2
    exit 1
fi
if ! "$ADB_BIN" devices | awk 'NR>1 && $2=="device" {found=1} END {exit !found}'; then
    echo "error: no authorized Android device found. Plug in your phone via USB and enable USB Debugging, then re-run." >&2
    "$ADB_BIN" devices -l
    exit 1
fi

# Create a local-only release keystore outside the repo if missing so R8 release APKs install cleanly.
KEYSTORE_DIR="$HOME/.config/rustlink"
KEYSTORE_PATH="$KEYSTORE_DIR/android-release.jks"
PASS_FILE="$KEYSTORE_DIR/android-release.pass"
mkdir -p "$KEYSTORE_DIR"
chmod 700 "$KEYSTORE_DIR"

if [[ ! -f "$KEYSTORE_PATH" || ! -s "$PASS_FILE" ]]; then
    echo "==> Generating local release signing keystore at $KEYSTORE_PATH"
    rm -f "$KEYSTORE_PATH" "$PASS_FILE"
    KEY_PASS="$(openssl rand -hex 16)"
    printf '%s' "$KEY_PASS" > "$PASS_FILE"
    chmod 600 "$PASS_FILE"
    keytool -genkeypair \
        -keystore "$KEYSTORE_PATH" \
        -storetype PKCS12 \
        -alias rustlink \
        -keyalg RSA \
        -keysize 2048 \
        -validity 10000 \
        -storepass "$KEY_PASS" \
        -keypass "$KEY_PASS" \
        -dname "CN=RustLink Local Release, O=RustLink"
    chmod 600 "$KEYSTORE_PATH"
fi

KEY_PASS="$(cat "$PASS_FILE")"
export RUSTLINK_KEYSTORE_PATH="$KEYSTORE_PATH"
export RUSTLINK_KEYSTORE_PASS="$KEY_PASS"
export RUSTLINK_KEY_ALIAS="rustlink"
export RUSTLINK_KEY_PASS="$KEY_PASS"

echo "==> Building signed R8-optimized production release APK..."
(cd "$ANDROID_DIR" && "$GRADLE_BIN" :app:assembleRelease --no-daemon --max-workers=2)

APK_PATH="$ANDROID_DIR/app/build/outputs/apk/release/app-release.apk"
if [[ ! -f "$APK_PATH" ]]; then
    echo "error: expected release APK not found at $APK_PATH" >&2
    exit 1
fi

echo "==> Installing production release APK to connected Android device..."
"$ADB_BIN" install -r "$APK_PATH"

echo "==> Launching RustLink on device..."
"$ADB_BIN" shell monkey -p io.rustlink.android -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1 || true

echo "==> Done! RustLink production release is running on your phone."
