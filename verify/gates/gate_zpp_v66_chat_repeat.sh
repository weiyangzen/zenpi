#!/usr/bin/env bash
# Gate: ZPP-023 — Chat Completions finish_reason="repeat" Resilience (Issue #30)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

cargo fmt --all -- --check
cargo test --test chat_repeat_finish_resilience -- --test-threads=1
cargo test --test deepseek_chat_resilience -- --test-threads=1
cargo test --test pi_kernel_parity -- --test-threads=1

echo "PASS: gate_zpp_v66_chat_repeat.sh (Issue #30 verified)"
