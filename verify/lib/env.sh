#!/usr/bin/env bash
# Source from gates: `. "$(dirname "$0")/../lib/env.sh"`
set -euo pipefail

ZPI_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export ZPI_ROOT

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/sbin:$PATH"
export CARGO_TERM_COLOR=never

B3_SCRIPTS="$HOME/.claude/skills/execution-cron-builder/scripts"
export B3_SCRIPTS

cd "$ZPI_ROOT"

zpi_ok() {
  echo "ok: $*"
}

zpi_fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# zpi_step "label" cmd... : run command, print ok on success or log tail on failure
zpi_step() {
  local label="$1"
  shift
  local log
  log="$(mktemp)"
  if "$@" >"$log" 2>&1; then
    zpi_ok "$label"
    rm -f "$log"
  else
    tail -40 "$log" >&2
    rm -f "$log"
    zpi_fail "$label"
  fi
}

zpi_validate_stack() {
  local validator="$B3_SCRIPTS/validate_blueprint_stack.py"
  [[ -f "$validator" ]] || zpi_fail "missing validator: $validator"
  zpi_step "b3ehive validate stack (--strict-budget)" \
    python3 "$validator" stack --strict-budget blueprints/blueprint_stack.json --repo-root "$ZPI_ROOT"
  zpi_step "b3ehive validate boundaries (--strict-budget)" \
    python3 "$validator" boundaries --strict-budget blueprints/blueprint_stack.json --repo-root "$ZPI_ROOT"
}
