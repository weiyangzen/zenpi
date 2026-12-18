#!/usr/bin/env bash
# ZPT-005 Gate: herdr-Grade Host-Adaptive Theme, Probe, LineCell Lattice,
# Slim Scrollbar, Ephemeral Overlays & Slim view_model.rs.
# Verifies:
#   1. Zero `crate::ssh` / `src/ssh` references anywhere in `src/tui/`,
#   2. Zero legacy hardcoded ANSI `Color::*` literals in `src/tui/{probe,theme,cells,overlay}.rs`,
#   3. Dead `ViewEventBuffer` removed from `src/view_model.rs`,
#   4. `cargo fmt --all -- --check`,
#   5. `cargo clippy --all-targets -- -D warnings`,
#   6. `cargo clippy --all-targets --all-features -- -D warnings`,
#   7. Unit tests in `tui::probe`, `tui::theme`, `tui::cells`, `tui::overlay`,
#   8. Integration tests (`view_model`, `tui_synergy_golden`, `config`),
#   9. b3ehive stack & boundary validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

check_tui_boundaries() {
  local ssh_hits
  ssh_hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui/ || true)"
  if [[ -n "$ssh_hits" ]]; then
    echo "forbidden direct SSH reference in src/tui/:" >&2
    echo "$ssh_hits" >&2
    return 1
  fi

  local ansi_hits
  ansi_hits="$(grep -rnE 'Color::(Yellow|Magenta|Cyan|DarkGray|Red|Green|Blue|White|Black|Gray|Light[A-Za-z]+)\b' \
    src/tui/probe.rs src/tui/theme.rs src/tui/cells.rs src/tui/overlay.rs || true)"
  if [[ -n "$ansi_hits" ]]; then
    echo "forbidden hardcoded legacy ANSI Color::* literal in ZPT-005 modules:" >&2
    echo "$ansi_hits" >&2
    return 1
  fi

  if grep -Eq '\bstruct\s+ViewEventBuffer\b' src/view_model.rs; then
    echo "dead ViewEventBuffer still present in src/view_model.rs" >&2
    return 1
  fi

  echo "ZPT-005 boundaries clean (zero src/ssh refs, zero legacy Color::* literals, ViewEventBuffer removed)"
}
zpi_step "static boundary & cleanup checks (src/tui/, src/view_model.rs)" check_tui_boundaries

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "unit tests: tui::probe" \
  cargo test --lib tui::probe

zpi_step "unit tests: tui::theme" \
  cargo test --lib tui::theme

zpi_step "unit tests: tui::cells" \
  cargo test --lib tui::cells

zpi_step "unit tests: tui::overlay" \
  cargo test --lib tui::overlay

zpi_step "integration tests: view_model, tui_synergy_golden, config" \
  cargo test --test view_model --test tui_synergy_golden --test config

zpi_validate_stack

zpi_ok "gate_zpt_v4_theme_cells PASSED"
