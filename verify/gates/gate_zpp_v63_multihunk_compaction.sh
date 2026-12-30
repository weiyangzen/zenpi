#!/usr/bin/env bash
# Gate: ZPP-020 — Multi-Hunk edit_file Governance Budget & Early Auto-Compaction Resilience (Issue #26)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

cargo fmt --all -- --check
cargo test --test multihunk_edit_compaction_resilience -- --test-threads=1
cargo test --test stage1_semantic_compaction -- --test-threads=1
cargo test --test gpt_responses_tool_resilience -- --test-threads=1
cargo test --test solo_subagent_mail -- --test-threads=1
cargo test --test deepseek_chat_resilience -- --test-threads=1

echo "PASS: gate_zpp_v63_multihunk_compaction.sh (Issue #26 verified)"
