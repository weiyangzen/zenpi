#!/usr/bin/env bash
# Gate: ZPP-019 — GPT/OpenAI Responses Tool-Schema & Malformed-Call Resilience (Issue #25)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

cargo fmt --all -- --check
cargo test --test gpt_responses_tool_resilience -- --test-threads=1
cargo test --test gpt_responses_parity -- --test-threads=1
cargo test --test solo_subagent_mail -- --test-threads=1
cargo test --test deepseek_chat_resilience -- --test-threads=1
cargo test --test stage1_model_registry -- --test-threads=1

echo "PASS: gate_zpp_v62_gpt_responses.sh (Issue #25 verified)"
