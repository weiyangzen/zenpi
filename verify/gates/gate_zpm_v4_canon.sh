#!/usr/bin/env bash
# Gate: ZPM-004 — Zenpi v4 Refactor & Occam's Razor Canon Freeze + Herdr 1:1 Learn Verification
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VALIDATOR="${B3_VALIDATOR:-$HOME/.claude/skills/execution-cron-builder/scripts/validate_blueprint_stack.py}"

test -f "${REPO_ROOT}/blueprints/ZENPI_V4_REFACTOR_SPEC.md"
test -f "${REPO_ROOT}/Docs/learn/herdr/HERDR_TUI_1TO1_LEARN.md"
test -f "${REPO_ROOT}/Docs/learn/herdr/source_manifest.tsv"
manifest_rows=$(($(wc -l < "${REPO_ROOT}/Docs/learn/herdr/source_manifest.tsv") - 1))
if (( manifest_rows < 14 )); then
  echo "ERROR: herdr source_manifest.tsv has only ${manifest_rows} rows (expected >= 14)" >&2
  exit 1
fi

python3 "$VALIDATOR" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$VALIDATOR" boundaries "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
echo "PASS: gate_zpm_v4_canon.sh (herdr manifest rows=${manifest_rows})"
