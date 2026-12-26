#!/usr/bin/env bash
set -euo pipefail

# Live real-time two-daemon smoke test using the real `rustlinkd` and `rustlink` binaries.

WORKDIR="$(mktemp -d -t rustlink-smoke-XXXXXX)"
PID_DESKTOP=""
PID_PHONE=""

cleanup() {
    if [[ -n "$PID_DESKTOP" ]]; then kill "$PID_DESKTOP" 2>/dev/null || true; fi
    if [[ -n "$PID_PHONE" ]]; then kill "$PID_PHONE" 2>/dev/null || true; fi
    wait 2>/dev/null || true
    rm -rf "$WORKDIR"
}
trap cleanup EXIT

echo "==> Building rustlinkd and rustlink..."
cargo build --bins --quiet

DAEMON="./target/debug/rustlinkd"
CLI="./target/debug/rustlink"

SOCK_DESKTOP="$WORKDIR/desktop/run/daemon.sock"
SOCK_PHONE="$WORKDIR/phone/run/daemon.sock"

echo "==> Starting simulated Desktop and Phone daemons..."
"$DAEMON" \
    --data-dir "$WORKDIR/desktop" \
    --name "Fedora Desktop" \
    --device-type desktop \
    --listen 127.0.0.1 \
    --tcp-port 17261 \
    --no-discovery \
    --no-bluetooth \
    >"$WORKDIR/desktop.log" 2>&1 &
PID_DESKTOP=$!

"$DAEMON" \
    --data-dir "$WORKDIR/phone" \
    --name "Phone Simulator" \
    --device-type phone \
    --listen 127.0.0.1 \
    --tcp-port 17262 \
    --no-discovery \
    --no-bluetooth \
    >"$WORKDIR/phone.log" 2>&1 &
PID_PHONE=$!

# Wait for both IPC sockets
for _ in $(seq 1 40); do
    if [[ -S "$SOCK_DESKTOP" && -S "$SOCK_PHONE" ]]; then
        break
    fi
    sleep 0.1
done

echo "==> Desktop status:"
"$CLI" --socket "$SOCK_DESKTOP" status

DESKTOP_ID=$("$CLI" --socket "$SOCK_DESKTOP" --json status | sed -n 's/.*"device_id": "\([^"]*\)".*/\1/p' | head -n 1)
PHONE_ID=$("$CLI" --socket "$SOCK_PHONE" --json status | sed -n 's/.*"device_id": "\([^"]*\)".*/\1/p' | head -n 1)

echo "==> Connecting Desktop -> Phone over TLS 1.3..."
"$CLI" --socket "$SOCK_DESKTOP" connect 127.0.0.1:17262

echo "==> Verifying unpaired ping is rejected..."
if "$CLI" --socket "$SOCK_DESKTOP" ping "$PHONE_ID" >/dev/null 2>&1; then
    echo "FAIL: unpaired ping unexpectedly succeeded" >&2
    exit 1
fi
echo "    OK: unpaired ping rejected as expected."

echo "==> Initiating pairing (6-digit SAS)..."
"$CLI" --socket "$SOCK_DESKTOP" pair "$PHONE_ID"
sleep 0.2

echo "==> Accepting pairing on Phone..."
"$CLI" --socket "$SOCK_PHONE" accept "$DESKTOP_ID"
sleep 0.2

echo "==> Sending real-time encrypted Ping..."
"$CLI" --socket "$SOCK_DESKTOP" ping "$PHONE_ID" --message "RustLink live test!"

echo "==> Listing paired devices on Desktop:"
"$CLI" --socket "$SOCK_DESKTOP" devices

echo "==> Live two-daemon smoke test PASSED!"
