#!/usr/bin/env bash
set -euo pipefail

echo "==> Formatting check"
cargo fmt --all -- --check

echo "==> Clippy lints (workspace, all targets)"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> Running unit and integration tests"
cargo test --workspace --all-targets

if command -v cargo-audit >/dev/null 2>&1; then
    echo "==> Security advisory audit (cargo-audit)"
    cargo audit
else
    echo "==> Skipping cargo-audit (install with: cargo install cargo-audit)"
fi

if command -v cargo-deny >/dev/null 2>&1; then
    echo "==> Dependency & license policy check (cargo-deny)"
    cargo deny check
else
    echo "==> Skipping cargo-deny (install with: cargo install cargo-deny)"
fi

echo "==> All checks passed!"
