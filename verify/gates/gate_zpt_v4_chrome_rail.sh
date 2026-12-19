#!/usr/bin/env bash
# ZPT-006 Gate: Lean 2-Row Chrome, Collapsible Left Rail & Unified "Go to" Navigator.
# Verifies:
#   1. Zero `crate::ssh` / `src/ssh` references anywhere in `src/tui/`,
#   2. Zero legacy hardcoded ANSI `Color::*` literals in `src/tui/{chrome,rail,navigator}.rs`,
#   3. `src/tui/chrome.rs` LOC <= 900 (slimmed from 1,428),
#   4. `cargo fmt --all -- --check`,
#   5. `cargo clippy --all-targets -- -D warnings`,
#   6. `cargo clippy --all-targets --all-features -- -D warnings`,
#   7. Unit tests in `tui::chrome`, `tui::rail`, `tui::navigator`, `directory_picker`,
#   8. Integration tests (`tui_synergy_golden`, `tui_directory_picker`),
#   9. b3ehive stack & boundary validation (`--strict-budget`).
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

check_zpt006_boundaries() {
  local ssh_hits
  ssh_hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui/ || true)"
  if [[ -n "$ssh_hits" ]]; then
    echo "forbidden direct SSH reference in src/tui/:" >&2
    echo "$ssh_hits" >&2
    return 1
  fi

  local ansi_hits
  ansi_hits="$(grep -rnE 'Color::(Yellow|Magenta|Cyan|DarkGray|Red|Green|Blue|White|Black|Gray|Light[A-Za-z]+)\b' \
    src/tui/chrome.rs src/tui/rail.rs src/tui/navigator.rs || true)"
  if [[ -n "$ansi_hits" ]]; then
    echo "forbidden hardcoded legacy ANSI Color::* literal in ZPT-006 modules:" >&2
    echo "$ansi_hits" >&2
    return 1
  fi

  local chrome_loc
  chrome_loc="$(wc -l < src/tui/chrome.rs | tr -d ' ')"
  if (( chrome_loc > 900 )); then
    echo "src/tui/chrome.rs LOC ${chrome_loc} exceeds 900-LOC budget (must be slimmed from 1,428)" >&2
    return 1
  fi

  echo "ZPT-006 boundaries clean (zero src/ssh refs, zero legacy Color::* literals, chrome.rs=${chrome_loc} LOC <= 900)"
}
zpi_step "static boundary & LOC checks (src/tui/)" check_zpt006_boundaries

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "unit tests: tui::chrome" \
  cargo test --lib tui::chrome

zpi_step "unit tests: tui::rail" \
  cargo test --lib tui::rail

zpi_step "unit tests: tui::navigator" \
  cargo test --lib tui::navigator

zpi_step "unit tests: directory_picker" \
  cargo test --lib directory_picker

zpi_step "integration tests: tui_synergy_golden, tui_directory_picker" \
  cargo test --test tui_synergy_golden --test tui_directory_picker

zpi_validate_stack

zpi_ok "gate_zpt_v4_chrome_rail PASSED"
