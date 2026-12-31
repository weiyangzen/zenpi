#!/usr/bin/env bash
# Gate: ZPM-021 — v6.5 Transient Responses Stream Retry Canon (b3ehive v3.5)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VALIDATOR="${B3_VALIDATOR:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/validate_blueprint_stack.py}"
GANTT_RENDERER="${B3_GANTT:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/render_stack_gantt.py}"
LEAN_VERIFIER="${B3_LEAN_VERIFIER:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/verify_lean.py}"

export PATH="$HOME/.elan/bin:$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

SPEC="${REPO_ROOT}/blueprints/ZENPI_V6_5_STREAM_RETRY_SPEC.md"
test -f "$SPEC"
grep -q 'C-ZPI-V65-STREAM-RETRY-SPEC' "$SPEC"
grep -q 'b3ehive v3.5' "$SPEC"
grep -q 'harbor_storage=local' "$SPEC"
grep -q 'is_stream_transient_text' "$SPEC"
grep -q 'stream_transient_retry_after_ms' "$SPEC"
grep -q '^/.harbor/$' "${REPO_ROOT}/.gitignore"

python3 "$VALIDATOR" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$VALIDATOR" boundaries "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$GANTT_RENDERER" "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --check

if [[ "${B3_FORMAL_VERIFIER:-on}" != "off" ]]; then
  python3 "$LEAN_VERIFIER" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}"
fi

if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi

echo "PASS: gate_zpm_v65_canon.sh (b3ehive v3.5 v6.5 stack, strict budgets, Gantts, b3elean, synergy federation OK)"
