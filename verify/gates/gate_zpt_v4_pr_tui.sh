#!/usr/bin/env bash
# ZPT-010 Gate: v4-Themed Trajectory Viewer, Hardened Approval UX, /new Choice Modal,
# Ephemeral Status Toast & Live Bounded DAG Dashboard Refresh.
# Verifies:
#   1. Static craft, modularity & safety guards:
#      - Zero hardcoded ANSI Color:: literals and zero Modifier::REVERSED in
#        src/tui/trajectory.rs & src/tui/trajectory_view.rs;
#      - Zero crate::ssh / src/ssh / unsafe anywhere in src/tui/;
#      - Zero legacy src/tui/agents.rs / src/layout.rs resurrection;
#      - src/tui/trajectory.rs <= 1,150 LOC and EVERY src/tui/*.rs <= 1,450 LOC (strict <= 1,500);
#   2. cargo fmt --all -- --check;
#   3. cargo clippy --all-targets -- -D warnings;
#   4. cargo clippy --all-targets --all-features -- -D warnings;
#   5. Core TUI & view_model integration suites (tui_trajectory, tui_approval_focus,
#      tui_agents, tui_synergy_golden, tui_task, tui_composer, tui_command_palette,
#      tui_project_workspace, tui_transcript_ux, tui_idle_cost, view_model);
#   6. Serialized interaction suite: tui_interaction -- --test-threads=1;
#   7. Remote feature parity suites: remote_workspace, remote_parity;
#   8. validate_blueprint_stack.py stack & boundaries (--strict-budget).
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export PATH="/Users/wangweiyang/.rustup/toolchains/stable-aarch64-apple-darwin/bin:/usr/local/bin:$PATH"
export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

check_v4_tui_guards() {
  # 1. Zero hardcoded ANSI Color:: literals or Modifier::REVERSED in trajectory viewer modules.
  for f in src/tui/trajectory.rs src/tui/trajectory_view.rs; do
    if grep -nE 'Color::|Modifier::REVERSED' "$f"; then
      echo "theme regression: hardcoded Color:: or Modifier::REVERSED in $f" >&2
      return 1
    fi
  done

  # 2. Zero sibling-leaf SSH imports or unsafe code anywhere in src/tui/.
  if grep -rnE 'crate::ssh|src/ssh' src/tui/; then
    echo "boundary regression: ssh import found in src/tui/" >&2
    return 1
  fi
  local unsafe_hits
  unsafe_hits="$(
    for f in src/tui/*.rs; do
      sed 's|//.*||' "$f" | grep -nE '\bunsafe\b' | sed "s|^|${f}:|" || true
    done
  )"
  if [[ -n "$unsafe_hits" ]]; then
    echo "safety regression: unsafe code found in src/tui/:" >&2
    echo "$unsafe_hits" >&2
    return 1
  fi

  # 3. Zero legacy monolith / agents.rs / layout.rs resurrection.
  for forbidden in src/tui/agents.rs src/layout.rs; do
    if [ -e "$forbidden" ]; then
      echo "legacy resurrection forbidden: $forbidden exists" >&2
      return 1
    fi
  done

  # 4. Strict per-file modularity caps (trajectory.rs <= 1,150; every src/tui/*.rs <= 1,450).
  local traj_loc
  traj_loc=$(wc -l < src/tui/trajectory.rs | tr -d ' ')
  if [ "$traj_loc" -gt 1150 ]; then
    echo "modularity cap exceeded: src/tui/trajectory.rs has $traj_loc LOC (> 1150)" >&2
    return 1
  fi
  for f in src/tui/*.rs; do
    local loc
    loc=$(wc -l < "$f" | tr -d ' ')
    if [ "$loc" -gt 1450 ]; then
      echo "modularity cap exceeded: $f has $loc LOC (> 1450)" >&2
      return 1
    fi
  done

  echo "all ZPT-010 static theme, safety, and modularity guards clean (trajectory.rs=${traj_loc} LOC)"
}
zpi_step "v4 TUI theme, safety, boundary, and LOC guards" check_v4_tui_guards

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "TUI & view_model test suites" \
  cargo test \
    --test tui_trajectory \
    --test tui_approval_focus \
    --test tui_agents \
    --test tui_synergy_golden \
    --test tui_task \
    --test tui_composer \
    --test tui_command_palette \
    --test tui_project_workspace \
    --test tui_transcript_ux \
    --test tui_idle_cost \
    --test view_model

zpi_step "serialized tui_interaction suite" \
  cargo test --test tui_interaction -- --test-threads=1

zpi_step "remote workspace & parity suites" \
  cargo test --features remote --test remote_workspace --test remote_parity

zpi_validate_stack

zpi_ok "gate_zpt_v4_pr_tui PASSED"
