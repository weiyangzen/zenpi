#!/usr/bin/env bash
# Gate: ZPM-007 — Linge 4-PR (#14/#16/#17/#19) 1:1 Learn & Occam Deduplication Canon
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VALIDATOR="${B3_VALIDATOR:-$HOME/.claude/skills/execution-cron-builder/scripts/validate_blueprint_stack.py}"

test -f "${REPO_ROOT}/blueprints/ZENPI_V4_PR_INTEGRATION_SPEC.md"
test -f "${REPO_ROOT}/Docs/learn/linge-prs/LINGE_4PRS_1TO1_LEARN.md"
test -f "${REPO_ROOT}/Docs/learn/linge-prs/source_manifest.tsv"
manifest_rows=$(($(wc -l < "${REPO_ROOT}/Docs/learn/linge-prs/source_manifest.tsv") - 1))
if (( manifest_rows < 50 )); then
  echo "ERROR: linge-prs source_manifest.tsv has only ${manifest_rows} rows (expected >= 50)" >&2
  exit 1
fi

python3 "$VALIDATOR" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$VALIDATOR" boundaries "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
echo "PASS: gate_zpm_v4_pr_canon.sh (manifest rows=${manifest_rows})"
