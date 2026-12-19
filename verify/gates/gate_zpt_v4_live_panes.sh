#!/usr/bin/env bash
# ZPT-007 Gate: Slim Dual BentoBox & 8 Focused Live Coding Pane Modules.
# Verifies:
#   1. Zero `crate::ssh` / `src/ssh` references anywhere in `src/tui/`,
#   2. Zero hardcoded legacy ANSI `Color::*` literals across all 9 ZPT-007 modules,
#   3. `src/tui/bento.rs` LOC <= 1,200 (slimmed from 2,609!) and every new pane module <= 1,200 LOC,
#   4. `cargo fmt --all -- --check`,
#   5. `cargo clippy --all-targets -- -D warnings`,
#   6. `cargo clippy --all-targets --all-features -- -D warnings`,
#   7. Unit tests across ALL 9 modules (`tui::bento`, `tui::panes`, `tui::transcript`,
#      `tui::composer`, `tui::palette`, `tui::approvals`, `tui::files`, `tui::sessions`, `tui::pty`),
#   8. Integration test `tui_synergy_golden`,
#   9. b3ehive stack & boundary validation (`--strict-budget`).
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

ZPT007_FILES=(
  src/tui/bento.rs
  src/tui/panes.rs
  src/tui/transcript.rs
  src/tui/composer.rs
  src/tui/palette.rs
  src/tui/approvals.rs
  src/tui/files.rs
  src/tui/sessions.rs
  src/tui/pty.rs
)

check_zpt007_boundaries() {
  local ssh_hits
  ssh_hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui/ || true)"
  if [[ -n "$ssh_hits" ]]; then
    echo "forbidden direct SSH reference in src/tui/:" >&2
    echo "$ssh_hits" >&2
    return 1
  fi

  local color_hits
  color_hits="$(grep -rnE 'Color::(Yellow|Magenta|Cyan|DarkGray|Red|Green|Blue|White|Black|Gray|Light[A-Za-z]+)\b' \
    "${ZPT007_FILES[@]}" || true)"
  if [[ -n "$color_hits" ]]; then
    echo "forbidden hardcoded legacy ANSI Color::* literal in ZPT-007 modules:" >&2
    echo "$color_hits" >&2
    return 1
  fi

  local bento_raw_colors
  bento_raw_colors="$(grep -rnE 'Color::' src/tui/bento.rs || true)"
  if [[ -n "$bento_raw_colors" ]]; then
    echo "forbidden raw Color::* literal in src/tui/bento.rs:" >&2
    echo "$bento_raw_colors" >&2
    return 1
  fi

  local f loc
  for f in "${ZPT007_FILES[@]}"; do
    [[ -f "$f" ]] || {
      echo "missing required ZPT-007 module: $f" >&2
      return 1
    }
    loc="$(wc -l < "$f" | tr -d ' ')"
    if (( loc > 1200 )); then
      echo "$f LOC ${loc} exceeds 1,200-LOC budget" >&2
      return 1
    fi
  done

  local bento_loc
  bento_loc="$(wc -l < src/tui/bento.rs | tr -d ' ')"
  echo "ZPT-007 boundaries clean (zero src/ssh refs, zero legacy Color::* literals, bento.rs=${bento_loc} LOC <= 1200, all 9 modules <= 1200 LOC)"
}
zpi_step "static boundary & LOC checks (ZPT-007 modules)" check_zpt007_boundaries

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "unit tests: tui::bento" \
  cargo test --lib tui::bento

zpi_step "unit tests: tui::panes" \
  cargo test --lib tui::panes

zpi_step "unit tests: tui::transcript" \
  cargo test --lib tui::transcript

zpi_step "unit tests: tui::composer" \
  cargo test --lib tui::composer

zpi_step "unit tests: tui::palette" \
  cargo test --lib tui::palette

zpi_step "unit tests: tui::approvals" \
  cargo test --lib tui::approvals

zpi_step "unit tests: tui::files" \
  cargo test --lib tui::files

zpi_step "unit tests: tui::sessions" \
  cargo test --lib tui::sessions

zpi_step "unit tests: tui::pty" \
  cargo test --lib tui::pty

zpi_step "integration test: tui_synergy_golden" \
  cargo test --test tui_synergy_golden

zpi_validate_stack

zpi_ok "gate_zpt_v4_live_panes PASSED"
