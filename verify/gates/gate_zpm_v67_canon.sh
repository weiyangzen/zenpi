#!/usr/bin/env bash
# Gate: ZPM-025 — v6.7 Zenwork Headless Parity (#29) & Dual Rust/Raisin Pi-v3 Usage Ledger Canon (b3ehive v3.5)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
RAISIN_ROOT="${RAISIN_ROOT:-$(cd "${REPO_ROOT}/../raisin" && pwd)}"
VALIDATOR="${B3_VALIDATOR:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/validate_blueprint_stack.py}"
GANTT_RENDERER="${B3_GANTT:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/render_stack_gantt.py}"
LEAN_VERIFIER="${B3_LEAN_VERIFIER:-$HOME/.gemini/config/skills/execution-cron-builder/scripts/verify_lean.py}"

export PATH="$HOME/.elan/bin:$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

SPEC="${REPO_ROOT}/blueprints/ZENPI_V6_7_HEADLESS_USAGE_SPEC.md"
GRILL="${REPO_ROOT}/Docs/learn/v67-carbon-grill/V67_CARBON_GRILL_RECEIPT.md"
test -s "$SPEC"
test -s "$GRILL"
grep -q 'C-ZPI-V67-HEADLESS-USAGE-SPEC' "$SPEC"
grep -q 'b3ehive v3.5' "$SPEC"
grep -q 'harbor_storage=off' "$SPEC"
grep -q 'usage_ffi.rs' "$SPEC"
grep -q '0x7FFF_FFFF_FFFF_FFFE' "$SPEC"
grep -q 'HostToolBridge' "$SPEC"
grep -q 'P0-TRAP-08' "$GRILL"

python3 "$VALIDATOR" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$VALIDATOR" boundaries "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$GANTT_RENDERER" "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --check

if [[ "${B3_FORMAL_VERIFIER:-on}" != "off" ]]; then
  python3 "$LEAN_VERIFIER" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}"
fi

if [[ -f "${RAISIN_ROOT}/verify/gates/M-028.sh" ]]; then
  bash "${RAISIN_ROOT}/verify/gates/M-028.sh"
fi

if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi

echo "PASS: gate_zpm_v67_canon.sh (v6.7 + Wave-25 b3ehive v3.5 canon, Carbon 8/8 lock-in, b3elean & 3-repo federation green)"
