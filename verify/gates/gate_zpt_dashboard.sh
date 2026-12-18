#!/usr/bin/env bash
# ZPT-003 Gate: verify src/tui/dashboard.rs formatting, clippy cleanliness,
# unit & TestBackend tests, absence of raw Color::* literals, strict
# TUI -> SSH isolation, and b3ehive stack/boundary validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable-aarch64-apple-darwin}"

# (1) Formatting check on owned Rust module
check_fmt() {
  rustfmt --edition 2024 --check src/tui/dashboard.rs
}
zpi_step "rustfmt --check on src/tui/dashboard.rs" check_fmt

# (2) Clippy on library with -D warnings
zpi_step "cargo clippy --lib -- -D warnings" \
  cargo clippy --lib -- -D warnings

# (3) Unit & TestBackend tests for tui::dashboard
zpi_step "unit tests: tui::dashboard" cargo test --lib tui::dashboard

# (4) Static check: zero hardcoded raw Color::* literals in src/tui/dashboard.rs
check_no_raw_colors() {
  local hits
  hits="$(grep -rnE 'Color::' src/tui/dashboard.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden hardcoded Color::* literal in src/tui/dashboard.rs:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/tui/dashboard.rs free of hardcoded Color::* literals"
}
zpi_step "static check: zero Color::* literals in src/tui/dashboard.rs" check_no_raw_colors

# (5) Static boundary check: src/tui/dashboard.rs must never import crate::ssh or src/ssh
check_dashboard_ssh_boundary() {
  local hits
  hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui/dashboard.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden direct SSH import/reference in src/tui/dashboard.rs:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/tui/dashboard.rs SSH boundary check clean"
}
zpi_step "static boundary check: zero crate::ssh/src/ssh in src/tui/dashboard.rs" check_dashboard_ssh_boundary

# (6) b3ehive stack & boundary validation
zpi_validate_stack

zpi_ok "gate_zpt_dashboard PASSED"
