#!/usr/bin/env bash
# Gate: ZPP-025 — Zero-Crate Windows Native FFI & Cross-Repo Unix Guards
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"
test -s src/win32.rs
grep -q '0x7FFF_FFFF' src/win32.rs
grep -q 'JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE' src/win32.rs
grep -q 'ws2_32' src/win32.rs
grep -q 'lock_file_sentinel' src/session.rs
grep -q 'run_supervised_windows_pipes' src/tools.rs
grep -q 'wait_socket_ready' src/backend/transport.rs
grep -q 'exchange_extension_frame_windows' src/extension_runtime.rs
! grep -q 'windows-sys\|winapi' Cargo.toml

cargo test --test win32_and_doctor -- --nocapture
echo "PASS: gate_zpp_v67_windows.sh"
