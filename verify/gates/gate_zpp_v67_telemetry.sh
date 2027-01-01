#!/usr/bin/env bash
# Gate: ZPP-028 — Full-Dimension Usage Telemetry, 8-Cat Breakdown, Unified Reasoning & Turn-Loop UsageLedger
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"
test -s src/core/telemetry.rs
grep -q '#!\[forbid(unsafe_code)\]' src/core/telemetry.rs
test "$(wc -l < src/core/turn_loop.rs | tr -d ' ')" -le 1800
test "$(wc -l < src/core/tools_exec.rs | tr -d ' ')" -le 1800
cargo test --test headless_telemetry_reasoning -- --nocapture
echo "PASS: gate_zpp_v67_telemetry.sh"
