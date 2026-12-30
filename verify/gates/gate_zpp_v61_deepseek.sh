#!/usr/bin/env bash
# Gate: ZPP-018 — DeepSeek High-Concurrency Resilience (#21, #22, #23, #24)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

cargo fmt --all -- --check
cargo test --test deepseek_chat_resilience -- --test-threads=1
cargo test --test stage1_chat_stream -- --test-threads=1
cargo test --test pi_kernel_parity -- --test-threads=1
cargo test --test empty_final_answer -- --test-threads=1
cargo test --test length_truncation -- --test-threads=1
cargo test --test stage1_model_registry -- --test-threads=1
cargo test --test stage1_semantic_compaction -- --test-threads=1

echo "PASS: gate_zpp_v61_deepseek.sh (Issues #21, #22, #23, #24 verified)"
