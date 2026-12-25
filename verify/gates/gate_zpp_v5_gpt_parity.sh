#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/sbin:$PATH"

cd "$REPO_ROOT"

# Static checks for ZPP-013 contract invariants
python3 - <<'PY'
from pathlib import Path
import sys

reg = Path("src/providers/registry.rs").read_text()
assert "OnceLock<ModelRegistry>" in reg, "ModelRegistry must use OnceLock static cache"
assert "1_050_000" in reg, "openai gpt-5.4 must declare 1_050_000 context window"
for mid in ("gpt-5-nano", "gpt-5.4-nano", "gpt-5.3-codex-spark", "gpt-4.1-mini", "gpt-4.1-nano", "gpt-4o", "o3-mini"):
    assert mid in reg, f"missing pi-mono GPT/Codex catalog entry: {mid}"
assert "strip_dated_snapshot_suffix" in reg, "dated-snapshot inheritance helper missing"
assert "clamp_reasoning_effort" in reg, "reasoning effort clamping helper missing"

resp = Path("src/protocols/responses.rs").read_text()
assert "reasoning.encrypted_content" in resp, "include reasoning.encrypted_content missing"
assert "response.done" in resp, "Codex response.done handler missing"
assert "web_search_call" in resp and "compaction" in resp, "forward-compat output items missing"
assert "parallel_tool_calls" in resp, "parallel_tool_calls missing"

backend = Path("src/backend.rs").read_text()
assert "StreamTransient" in backend, "OC-007 StreamTransient missing"
assert "HeaderTimeout" in backend and "ResponseStreamError" in backend, "HeaderTimeout/ResponseStreamError split missing"
assert "usage_limit_reached" in backend, "Codex usage_limit_reached parser missing"
assert "OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH" in backend, "64-char prompt_cache_key clamp missing"
assert "x-client-request-id" in backend and "session-id" in backend, "Codex session-id/x-client-request-id headers missing"

google = Path("src/protocols/google.rs").read_text()
assert "ByteCountWriter" in google, "google.rs must use ByteCountWriter instead of to_vec().len()"

sp = Path("src/system_prompt.rs").read_text()
assert "discover_context_files_for_path" in sp, "OC-012 monorepo AGENTS.md walk-up missing"
print("ok: ZPP-013 static parity invariants")
PY

cargo fmt --all -- --check
echo "ok: cargo fmt --check"

cargo clippy --all-targets -- -D warnings
echo "ok: cargo clippy (default)"

cargo test --lib providers::registry -- --test-threads=1
cargo test --lib providers::connection -- --test-threads=1
cargo test --lib protocols:: -- --test-threads=1
cargo test --lib backend:: -- --test-threads=1
echo "ok: unit tests (providers, protocols, backend)"

cargo test --test gpt_responses_parity -- --test-threads=1
cargo test --test provider_replay -- --test-threads=1
cargo test --test stage1_model_registry -- --test-threads=1
cargo test --test cross_model_history -- --test-threads=1
cargo test --test backend_explicit -- --test-threads=1
echo "ok: integration tests (gpt_responses_parity, provider_replay, stage1_model_registry, cross_model_history, backend_explicit)"

python3 "$HOME/.codex/skills/execution-cron-builder/scripts/validate_blueprint_stack.py" stack blueprints/blueprint_stack.json --repo-root . --strict-budget
echo "ok: b3ehive validate stack (--strict-budget)"

python3 "$HOME/.codex/skills/execution-cron-builder/scripts/validate_blueprint_stack.py" boundaries blueprints/blueprint_stack.json --repo-root . --strict-budget
echo "ok: b3ehive validate boundaries (--strict-budget)"

echo "ok: gate_zpp_v5_gpt_parity.sh PASS"
