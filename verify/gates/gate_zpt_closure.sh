#!/usr/bin/env bash
# ZPT-004 Closure Gate: verify src/tui.rs, src/view_model.rs, and
# tests/tui_synergy_golden.rs formatting, clippy cleanliness, golden suite,
# existing tui/view_model/layout tests, module root discipline (no src/tui/mod.rs),
# removal of bulky 5-row ASCII banner, strict TUI -> SSH isolation, and
# b3ehive stack/boundary validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable-aarch64-apple-darwin}"

# (1) Formatting check on owned Rust files
check_fmt() {
  rustfmt --edition 2024 --check \
    src/tui.rs \
    src/view_model.rs \
    tests/tui_synergy_golden.rs
}
zpi_step "rustfmt --check on owned files" check_fmt

# (2) Clippy on library and golden test target with -D warnings
zpi_step "cargo clippy --lib --test tui_synergy_golden -- -D warnings" \
  cargo clippy --lib --test tui_synergy_golden -- -D warnings

# (3) Golden TestBackend suite
zpi_step "integration test: tui_synergy_golden" \
  cargo test --test tui_synergy_golden

# (4) Existing unit tests for tui, view_model, and layout
zpi_step "lib tests: tui::" cargo test --lib tui::
zpi_step "lib tests: view_model" cargo test --lib view_model
zpi_step "lib tests: layout" cargo test --lib layout

# (5) Existing integration tests covering view_model, bentobox, palette, interaction, transcript UX
zpi_step "integration tests: view_model & tui regressions" \
  cargo test \
    --test view_model \
    --test tui_bentobox \
    --test tui_command_palette \
    --test tui_transcript_ux
# Run tui_interaction serially to avoid forkpty contention across parallel tests.
zpi_step "integration test: tui_interaction (serial)" \
  cargo test --test tui_interaction -- --test-threads=1

# (6) Static boundary & hygiene checks
check_boundaries() {
  if [[ -e src/tui/mod.rs ]]; then
    echo "forbidden coexistence: src/tui/mod.rs must not exist alongside src/tui.rs" >&2
    return 1
  fi
  local ssh_hits
  ssh_hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui.rs src/tui/ src/view_model.rs || true)"
  if [[ -n "$ssh_hits" ]]; then
    echo "forbidden direct SSH import/reference in TUI/view_model:" >&2
    echo "$ssh_hits" >&2
    return 1
  fi
  local banner_hits
  banner_hits="$(grep -rnE 'ZENPI_LETTERS|fn zenpi_banner' src/tui.rs || true)"
  if [[ -n "$banner_hits" ]]; then
    echo "legacy 5-row ASCII logo still present in src/tui.rs:" >&2
    echo "$banner_hits" >&2
    return 1
  fi
  echo "TUI/view_model SSH boundary, module root, and banner checks clean"
}
zpi_step "static boundary check: zero crate::ssh/src/ssh + no tui/mod.rs + no ASCII banner" check_boundaries

# (7) b3ehive stack & boundary validation
zpi_validate_stack

zpi_ok "gate_zpt_closure PASSED"
