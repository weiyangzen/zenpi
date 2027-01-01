#!/usr/bin/env bash
# Gate: ZPP-029 — Lock-Free HostToolBridge, Runtime Permissions, Opt-In Hooks, Subagent Cancel & BG Tasks
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"
test -s src/headless/host_bridge.rs
test -s src/headless/dispatch_host.rs
test -s src/core/bg_tasks.rs
grep -q '#!\[forbid(unsafe_code)\]' src/headless/host_bridge.rs
grep -q '#!\[forbid(unsafe_code)\]' src/headless/dispatch_host.rs
cargo test --test headless_zenwork_bridge -- --nocapture
echo "PASS: gate_zpp_v67_host_bridge.sh"
