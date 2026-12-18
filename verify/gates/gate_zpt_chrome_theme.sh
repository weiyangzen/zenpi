#!/usr/bin/env bash
# ZPT-001 Gate: verify src/tui/theme.rs & src/tui/chrome.rs formatting,
# clippy cleanliness, unit & TestBackend tests, absence of legacy hardcoded
# ANSI Color literals in theme/chrome, strict TUI -> SSH isolation, and
# b3ehive stack/boundary validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

# (1) Formatting check on owned Rust modules
check_fmt() {
  rustfmt --edition 2024 --check \
    src/tui/theme.rs \
    src/tui/chrome.rs
}
zpi_step "rustfmt --check on src/tui/{theme,chrome}.rs" check_fmt

# (2) Clippy on library with -D warnings
zpi_step "cargo clippy --lib -- -D warnings" \
  cargo clippy --lib -- -D warnings

# (3) Unit & TestBackend tests for tui::theme and tui::chrome
zpi_step "unit tests: tui::theme" cargo test --lib tui::theme
zpi_step "unit tests: tui::chrome" cargo test --lib tui::chrome

# (4) Static check: zero hardcoded legacy ANSI Color literals in theme/chrome
check_no_legacy_ansi_colors() {
  local hits
  hits="$(grep -rnE 'Color::(Yellow|Magenta|Cyan|DarkGray|Red|Green|Blue|White|Black|Gray|Light[A-Za-z]+)\b' src/tui/theme.rs src/tui/chrome.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden hardcoded Color::* literal in src/tui/{theme,chrome}.rs:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/tui/{theme,chrome}.rs free of hardcoded legacy Color::* literals"
}
zpi_step "static check: zero legacy Color::* literals in theme/chrome" check_no_legacy_ansi_colors

# (5) Static boundary check: src/tui/ must never import crate::ssh or src/ssh
check_tui_ssh_boundary() {
  local hits
  hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden direct SSH import/reference in src/tui/:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/tui/ SSH boundary check clean"
}
zpi_step "static boundary check: zero crate::ssh/src/ssh in src/tui/" check_tui_ssh_boundary

# (6) b3ehive stack & boundary validation
zpi_validate_stack

zpi_ok "gate_zpt_chrome_theme PASSED"
