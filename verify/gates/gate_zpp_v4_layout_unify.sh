#!/usr/bin/env bash
# ZPP-006 Gate: Single Layout Engine Unification + herdr BSP Ergonomics.
# Verifies:
#   1. Legacy duplicate layout files (`src/layout.rs`, `src/synergy/bento.rs`) are deleted,
#   2. `src/synergy/bento/` has zero tui/ssh/ratatui/unsafe references, inherits
#      `#![forbid(unsafe_code)]`, and stays within the <= 3400 LOC budget,
#   3. `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
#      and `cargo clippy --all-targets --all-features -- -D warnings` pass,
#   4. Unit tests (`synergy::bento`, `tui::bento`) and integration suites
#      (`layout`, `layout_persistence`, `synergy_interop`, `tui_bentobox`,
#      `tui_synergy_golden`, `headless_domain_owner`, `config`) all pass,
#   5. `validate_blueprint_stack.py` stack & boundaries validation passes.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

check_deleted_layout_files() {
  local path
  for path in src/layout.rs src/synergy/bento.rs; do
    if [[ -e "$path" ]]; then
      echo "retired layout file still present: $path" >&2
      return 1
    fi
  done
  if grep -Eq '^\s*pub\s+mod\s+layout\s*;' src/lib.rs; then
    echo "retired pub mod layout; still declared in src/lib.rs" >&2
    return 1
  fi
  echo "src/layout.rs and src/synergy/bento.rs are absent"
}
zpi_step "verify legacy layout files are deleted" check_deleted_layout_files

check_bento_boundaries_and_loc() {
  local hits
  hits="$(grep -rnE 'crate::tui|src/tui|crate::ssh|src/ssh|\bratatui\b|\bunsafe\b' src/synergy/bento/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden leaf/UI/unsafe reference in src/synergy/bento/:" >&2
    echo "$hits" >&2
    return 1
  fi
  grep -Fq '#![forbid(unsafe_code)]' src/synergy/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/synergy/mod.rs" >&2
    return 1
  }
  local total
  total="$(wc -l src/synergy/bento/*.rs | awk 'END { print $1 }')"
  if (( total > 3400 )); then
    echo "src/synergy/bento/ LOC $total exceeds budget 3400" >&2
    return 1
  fi
  echo "src/synergy/bento/ boundaries clean (${total} LOC <= 3400)"
}
zpi_step "static boundary & LOC budget check on src/synergy/bento/" check_bento_boundaries_and_loc

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "unit tests: synergy::bento" \
  cargo test --lib synergy::bento

zpi_step "unit tests: tui::bento" \
  cargo test --lib tui::bento

zpi_step "integration tests: layout, persistence, synergy, tui bento, headless, config" \
  cargo test \
    --test layout \
    --test layout_persistence \
    --test synergy_interop \
    --test tui_bentobox \
    --test tui_synergy_golden \
    --test headless_domain_owner \
    --test config

zpi_validate_stack

zpi_ok "gate_zpp_v4_layout_unify PASSED"
