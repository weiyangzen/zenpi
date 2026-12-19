#!/usr/bin/env bash
# ZPP-005 Gate: Business Occam's Razor Prune verification.
# Verifies:
#   1. None of the 9 hard-deleted disposable/domain modules exist in src/,
#   2. cargo clippy --all-targets -- -D warnings passes,
#   3. cargo clippy --all-targets --all-features -- -D warnings passes,
#   4. Core, headless, slash, resources, b3, governance, project_workspace,
#      synergy_interop, ssh_disconnect_recovery, and remote suites pass.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"

check_deleted_modules() {
  local removed=(
    src/diagnostics.rs
    src/persona.rs
    src/exploration.rs
    src/goal_daemon.rs
    src/domain_execution.rs
    src/domain_store.rs
    src/domains.rs
    src/runtime_intent.rs
    src/sync.rs
  )
  local path
  for path in "${removed[@]}"; do
    if [[ -e "$path" ]]; then
      echo "retired module still present: $path" >&2
      return 1
    fi
  done
  echo "all 9 retired modules are absent"
}
zpi_step "verify 9 retired modules are deleted" check_deleted_modules

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "key surviving test suites (default features)" \
  cargo test \
    --test pi_kernel_parity \
    --test headless_protocol \
    --test slash \
    --test resources \
    --test b3 \
    --test governance \
    --test core_session \
    --test project_workspace \
    --test synergy_interop \
    --test ssh_disconnect_recovery

zpi_step "key surviving test suites (remote feature)" \
  cargo test --features remote \
    --test remote_auth \
    --test remote_workspace

zpi_ok "gate_zpp_v4_occam_prune PASSED"
