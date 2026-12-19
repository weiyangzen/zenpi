#!/usr/bin/env bash
# ZPT-009 Cutover Gate: Delete 23k legacy `src/tui.rs` monolith, cut over default
# live TUI to modular `herdr x zenterm` v4 shell, reconcile all integration tests,
# and lock default-startup & multi-pane/dashboard goldens.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

check_zpt009_cutover_boundaries() {
  if [[ -e src/tui.rs ]]; then
    echo "forbidden legacy monolith src/tui.rs still exists" >&2
    return 1
  fi

  local legacy_toggle
  legacy_toggle="$(grep -rnE 'synergy_mode_active' src/ || true)"
  if [[ -n "$legacy_toggle" ]]; then
    echo "forbidden synergy_mode_active toggle found in src/:" >&2
    echo "$legacy_toggle" >&2
    return 1
  fi

  local ssh_hits
  ssh_hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui/ || true)"
  if [[ -n "$ssh_hits" ]]; then
    echo "forbidden direct SSH reference in src/tui/:" >&2
    echo "$ssh_hits" >&2
    return 1
  fi

  local unsafe_hits
  unsafe_hits="$(
    for f in src/tui/*.rs; do
      sed 's|//.*||' "$f" | grep -nE '\bunsafe\b' | sed "s|^|${f}:|" || true
    done
  )"
  if [[ -n "$unsafe_hits" ]]; then
    echo "forbidden unsafe code in src/tui/:" >&2
    echo "$unsafe_hits" >&2
    return 1
  fi

  local f loc max_loc=0 max_file=""
  for f in src/tui/*.rs; do
    loc="$(wc -l < "$f" | tr -d ' ')"
    if (( loc > max_loc )); then
      max_loc=$loc
      max_file=$f
    fi
    if (( loc > 1450 )); then
      echo "$f LOC ${loc} exceeds 1,450-LOC ZPT-009 per-file cap" >&2
      return 1
    fi
  done

  echo "ZPT-009 cutover boundaries clean (no src/tui.rs, no synergy_mode_active, zero src/ssh or unsafe in src/tui/, max file ${max_file}=${max_loc} <= 1450)"
}
zpi_step "static cutover boundaries & <=1,450 LOC per-file cap" check_zpt009_cutover_boundaries

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "TUI & approval integration test suite (17 targets)" \
  cargo test \
    --test tui_synergy_golden \
    --test tui_task \
    --test tui_task_tool_order \
    --test tui_idle_cost \
    --test tui_approval_focus \
    --test tui_composer \
    --test tui_command_palette \
    --test tui_bentobox \
    --test tui_project_workspace \
    --test tui_resize \
    --test tui_transcript_ux \
    --test tui_logs \
    --test tui_markdown \
    --test tui_preview_graphemes \
    --test tui_busy_diff \
    --test tui_directory_picker \
    --test approval_cap

zpi_step "TUI interaction suite (--test-threads=1)" \
  cargo test --test tui_interaction -- --test-threads=1

zpi_step "remote & Android interop suite (--features remote)" \
  cargo test --features remote \
    --test remote_workspace \
    --test remote_worktree \
    --test remote_parity \
    --test remote_subtab \
    --test remote_android_workspace_interop \
    --test remote_android_model_interop

zpi_validate_stack

zpi_ok "gate_zpt_v4_default_cutover PASSED"
