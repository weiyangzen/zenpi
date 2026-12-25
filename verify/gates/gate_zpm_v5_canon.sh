#!/usr/bin/env bash
# Gate: ZPM-009 — v5 Full Occam Teardown, --solo, Visual Craft & Perf Refactor Canon
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VALIDATOR="${B3_VALIDATOR:-$HOME/.codex/skills/execution-cron-builder/scripts/validate_blueprint_stack.py}"
GANTT_RENDERER="${B3_GANTT:-$HOME/.codex/skills/execution-cron-builder/scripts/render_stack_gantt.py}"

test -f "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
test -f "${REPO_ROOT}/Docs/learn/pi-codex-solo/PI_CODEX_SOLO_1TO1_LEARN.md"
test -f "${REPO_ROOT}/Docs/learn/pi-codex-solo/source_manifest.tsv"
test -f "${REPO_ROOT}/Docs/learn/v5-full-audit/V5_FULL_AUDIT_GRILL_RECEIPT.md"

manifest_rows=$(($(wc -l < "${REPO_ROOT}/Docs/learn/pi-codex-solo/source_manifest.tsv") - 1))
if (( manifest_rows < 20 )); then
  echo "ERROR: pi-codex-solo source_manifest.tsv has only ${manifest_rows} rows (expected >= 20)" >&2
  exit 1
fi

# Verify pinned SHAs and key converged v5 contracts are locked in canon.
grep -q 'bbb61e34a' "${REPO_ROOT}/Docs/learn/pi-codex-solo/source_manifest.tsv"
grep -q 'b3b3d262' "${REPO_ROOT}/Docs/learn/pi-codex-solo/source_manifest.tsv"
grep -q 'DECSTBM' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'session_mail_read' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'session_mail_send' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q '\.jsonl\.mailbox' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'RecordSlot' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'MediaBlobStore' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'SpilledBlob' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'MAX_MAILBOX_BYTES' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'reasoning\.encrypted_content' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'prompt_cache_key' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'gpt_responses_parity\.rs' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'RenderStyleSheet' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'K0 = 0%' "${REPO_ROOT}/blueprints/ZENPI_V5_REFACTOR_SPEC.md"
grep -q 'Gemini Carbon (High)' "${REPO_ROOT}/Docs/learn/v5-full-audit/V5_FULL_AUDIT_GRILL_RECEIPT.md"

python3 "$VALIDATOR" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$VALIDATOR" boundaries "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$GANTT_RENDERER" "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --check

if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi

echo "PASS: gate_zpm_v5_canon.sh (manifest rows=${manifest_rows}, 41-item stack verified)"
