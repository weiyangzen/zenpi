#!/usr/bin/env bash
# Gate: ZPP-033 — Zenwork #29 E2E Headless P0/P1 Parity Closure (v6.9)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

cargo fmt --all -- --check
cargo test --test headless_zenwork_v69_fixes -- --test-threads=1
cargo test --test headless_configure_attachments -- --test-threads=1
cargo test --test headless_history_compact -- --test-threads=1
cargo test --test headless_telemetry_reasoning -- --test-threads=1
cargo test --test headless_zenwork_bridge -- --test-threads=1

echo "PASS: gate_zpp_v69_headless_fixes.sh (Zenwork #29 P0/P1 E2E fixes verified)"
