#!/usr/bin/env bash
# ZPP-001 Gate: verify BentoLayoutSpec v1, Freeform Bento tree engine,
# DesignTokens TrueColor/256 palette, layout.rs bridge, strict platform
# boundary isolation (zero tui/ssh/ratatui/unsafe refs in src/synergy/),
# and b3ehive stack/boundaries validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

# (1) Formatting check on owned Rust files
check_fmt() {
  rustfmt --edition 2024 --check \
    src/synergy/mod.rs \
    src/synergy/bento.rs \
    src/synergy/tokens.rs \
    src/layout.rs \
    src/lib.rs
}
zpi_step "rustfmt --check on synergy/layout/lib" check_fmt

# (2) Clippy on library with -D warnings
zpi_step "cargo clippy --lib -- -D warnings" \
  cargo clippy --lib -- -D warnings

# (3) Unit & integration tests for synergy::bento, synergy::tokens, and layout
zpi_step "unit tests: synergy::bento" cargo test --lib synergy::bento
zpi_step "unit tests: synergy::tokens" cargo test --lib synergy::tokens
zpi_step "unit tests: layout" cargo test --lib layout
zpi_step "integration tests: layout & layout_persistence" \
  cargo test --test layout --test layout_persistence

# (4) Static boundary check: src/synergy/ must not reference tui, ssh, ratatui, or unsafe
check_synergy_boundaries() {
  local hits
  hits="$(grep -rnE 'crate::tui|src/tui|crate::ssh|src/ssh|\bratatui\b' src/synergy/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden leaf/UI reference in src/synergy/:" >&2
    echo "$hits" >&2
    return 1
  fi
  local unsafe_hits
  unsafe_hits="$(grep -rnE '\bunsafe\b' src/synergy/ || true)"
  if [[ -n "$unsafe_hits" ]]; then
    echo "forbidden unsafe token in src/synergy/:" >&2
    echo "$unsafe_hits" >&2
    return 1
  fi
  grep -Fq '#![forbid(unsafe_code)]' src/synergy/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/synergy/mod.rs" >&2
    return 1
  }
  echo "src/synergy/ boundary check clean"
}
zpi_step "static boundary check on src/synergy/" check_synergy_boundaries

# (5) b3ehive stack & boundary validation
zpi_validate_stack

zpi_ok "gate_zpp_bento_tokens PASSED"
