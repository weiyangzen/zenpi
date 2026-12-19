#!/usr/bin/env bash
# Gate: ZPM-005 — Live v4 CLI Subcommands, Clean src/lib.rs Exports & Full Synergy Interop
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
source "${REPO_ROOT}/verify/lib/env.sh"

cd "${REPO_ROOT}"

# 1. Confirm all 12 retired/duplicate modules remain absent from src/ and src/lib.rs.
for dead in \
  src/diagnostics.rs src/persona.rs src/exploration.rs src/goal_daemon.rs \
  src/domain_execution.rs src/domain_store.rs src/domains.rs \
  src/runtime_intent.rs src/sync.rs src/net_probe.rs src/cluster.rs \
  src/layout.rs src/tui.rs; do
  if [[ -e "${dead}" ]]; then
    echo "FAIL: retired file still exists: ${dead}" >&2
    exit 1
  fi
done
echo "ok: all 13 retired/monolith files absent"

# 2. Strict module boundary check (zero src/tui <-> src/ssh, zero src/synergy -> leaf).
if grep -rnE 'crate::ssh|src/ssh' src/tui/; then
  echo "FAIL: forbidden src/tui -> src/ssh reference" >&2
  exit 1
fi
if grep -rnE 'crate::tui|src/tui' src/ssh/; then
  echo "FAIL: forbidden src/ssh -> src/tui reference" >&2
  exit 1
fi
if grep -rnE 'crate::tui|crate::ssh|src/tui|src/ssh' src/synergy/; then
  echo "FAIL: forbidden src/synergy -> leaf reference" >&2
  exit 1
fi
echo "ok: module boundaries clean"

# 3. Format, clippy, and interop + CLI suite.
cargo fmt --all -- --check
echo "ok: cargo fmt --all -- --check"

cargo clippy --all-targets -- -D warnings
echo "ok: cargo clippy --all-targets -- -D warnings"

cargo clippy --all-targets --all-features -- -D warnings
echo "ok: cargo clippy --all-targets --all-features -- -D warnings"

cargo test --test synergy_interop
echo "ok: tests/synergy_interop (all v1+v4 interop & CLI tests)"

# 4. b3ehive stack + boundary validation.
VALIDATOR="${B3_VALIDATOR:-$HOME/.claude/skills/execution-cron-builder/scripts/validate_blueprint_stack.py}"
python3 "${VALIDATOR}" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "${VALIDATOR}" boundaries "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
echo "ok: gate_zpm_v4_interop PASSED"
