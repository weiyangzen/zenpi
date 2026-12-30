#!/usr/bin/env bash
# Gate: ZPM-013 — v6.1 DeepSeek High-Concurrency Resilience Canon (b3ehive v3.5)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VALIDATOR="${B3_VALIDATOR:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/validate_blueprint_stack.py}"
GANTT_RENDERER="${B3_GANTT:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/render_stack_gantt.py}"
LEAN_VERIFIER="${B3_LEAN_VERIFIER:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/verify_lean.py}"

export PATH="$HOME/.elan/bin:$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

# 1. Verify v6.1 specification and key contract lock-ins
SPEC="${REPO_ROOT}/blueprints/ZENPI_V6_1_DEEPSEEK_RESILIENCE_SPEC.md"
test -f "$SPEC"
grep -q 'C-ZPI-V61-DEEPSEEK-SPEC' "$SPEC"
grep -q 'b3ehive v3.5' "$SPEC"
grep -q 'harbor_storage=off' "$SPEC"
grep -q 'MAX_REASONING_BYTES' "$SPEC"
grep -q 'MAX_DISPLAY_REASONING_BYTES' "$SPEC"
grep -q 'MALFORMED_TOOL_CALL_ANNOTATION' "$SPEC"
grep -q 'deepseek-v4.1-flash' "$SPEC"

# 2. Validate zenpi stack + boundaries + fresh Gantts
python3 "$VALIDATOR" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$VALIDATOR" boundaries "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$GANTT_RENDERER" "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --check

# 3. Lean 4 b3elean certification on zenpi stack
if [[ "${B3_FORMAL_VERIFIER:-on}" != "off" ]]; then
  python3 "$LEAN_VERIFIER" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}"
fi

# 4. Preserve zenterm x zenpi federation green
if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi

echo "PASS: gate_zpm_v61_canon.sh (b3ehive v3.5 stack, strict budgets, Gantts, b3elean, synergy federation OK)"
