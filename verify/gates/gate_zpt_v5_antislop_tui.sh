#!/usr/bin/env bash
# ZPT-013 Gate: Full `--mode tui` Anti-Slop Overhaul (`K0 = 0%`), Double-Storage/Clone
# Elimination, Workspace Collapse, B1/B2 Recovery, Sequential Approval Auto-Focus & Live Bridge.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export LANG="en_US.UTF-8"

check_zpt_v5_antislop_guards() {
  local hits

  hits="$(grep -rnE '\bpush_view_json\b' src/tui/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden push_view_json raw JSON dump in src/tui/:" >&2
    echo "$hits" >&2
    return 1
  fi

  hits="$(grep -rnE '\bretint_spans\b' src/tui/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden retint_spans flattening helper in src/tui/:" >&2
    echo "$hits" >&2
    return 1
  fi

  hits="$(grep -rnE '\b(folder_source|directory_picker)\b' src/tui/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden legacy folder_source/directory_picker reference in src/tui/:" >&2
    echo "$hits" >&2
    return 1
  fi

  hits="$(grep -rnE '\b(ViewMessage|GoalEdit|ViewTurnMode|ViewRejection)\b' src/view_model.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden retired view_model type in src/view_model.rs:" >&2
    echo "$hits" >&2
    return 1
  fi

  hits="$(grep -rnE '\b(legacy_subtabs_for|fallback_subtabs)\b' src/tui/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden legacy subtab helper in src/tui/:" >&2
    echo "$hits" >&2
    return 1
  fi

  hits="$(grep -rnE 'execute_dashboard_effect\([^)]*,\s*None\s*\)' src/tui/loop_ops.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden None bridge passed to execute_dashboard_effect in src/tui/loop_ops.rs:" >&2
    echo "$hits" >&2
    return 1
  fi

  hits="$(grep -rnE 'messages:\s*VecDeque<TuiMessage>' src/tui/app.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden TuiState.messages double storage in src/tui/app.rs:" >&2
    echo "$hits" >&2
    return 1
  fi

  local ws_loc app_ws_loc host_loc sum_loc
  ws_loc="$(wc -l < src/tui/workspace.rs | tr -d ' ')"
  app_ws_loc="$(wc -l < src/tui/app_workspace.rs | tr -d ' ')"
  host_loc="$(wc -l < src/tui/host.rs | tr -d ' ')"
  sum_loc=$((ws_loc + app_ws_loc + host_loc))
  if [ "$sum_loc" -gt 2300 ]; then
    echo "workspace/app_workspace/host LOC cap exceeded: ${sum_loc} > 2300 (${ws_loc} + ${app_ws_loc} + ${host_loc})" >&2
    return 1
  fi

  echo "ZPT-013 static anti-slop & teardown guards clean (workspace+app_workspace+host=${sum_loc} LOC <= 2300)"
}
zpi_step "ZPT-013 static anti-slop, zero-JSON, live-bridge & LOC guards" check_zpt_v5_antislop_guards

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "tui unit tests" \
  cargo test --lib tui:: -- --test-threads=1

zpi_step "ZPT-013 integration & golden tests" \
  cargo test \
    --test view_model \
    --test tui_synergy_golden \
    --test tui_transcript_ux \
    --test tui_approval_focus \
    --test tui_bentobox \
    --test tui_logs \
    --test tui_markdown \
    --test tui_project_workspace \
    --test tui_interaction \
    --test slash \
    --test resume_compact_owner \
    --test session_maintenance_owner \
    --test approval_owner \
    --test tui_goal_owner \
    --test tui_composer \
    --test tui_command_palette \
    --test tui_resize \
    --test tui_trajectory \
    --test tui_solo \
    --test tui_solo_inline \
    -- --test-threads=1

zpi_validate_stack

zpi_ok "gate_zpt_v5_antislop_tui PASSED"
