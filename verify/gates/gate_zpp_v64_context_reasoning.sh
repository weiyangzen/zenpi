#!/usr/bin/env bash
# Gate: ZPP-021 — Long-Reasoning Bounds, Full Model Context Windows & Accurate Token Estimation (Issue #27)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

cargo fmt --all -- --check
cargo test --test long_reasoning_context_bounds -- --test-threads=1
cargo test --test gpt_responses_parity -- --test-threads=1
cargo test --test gpt_responses_tool_resilience -- --test-threads=1
cargo test --test stage1_semantic_compaction -- --test-threads=1
cargo test --test stage1_model_registry -- --test-threads=1

echo "PASS: gate_zpp_v64_context_reasoning.sh (Issue #27 verified)"
