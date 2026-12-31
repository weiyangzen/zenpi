#!/usr/bin/env bash
# Gate: ZPP-022 — Transient Responses SSE Stream Retry Resilience (Issue #28)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

cargo fmt --all -- --check
cargo test --test responses_stream_transient_retry -- --test-threads=1
cargo test --test long_reasoning_context_bounds -- --test-threads=1
cargo test --test pi_kernel_parity -- --test-threads=1

echo "PASS: gate_zpp_v65_stream_retry.sh (Issue #28 verified)"
