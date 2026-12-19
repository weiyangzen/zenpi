#!/usr/bin/env bash
# ZPT-008 Gate: Split & Slim Headless Agent Dashboard + Viewport-Bounded 2k-Agent
# Sugiyama DAG + Real Typed-Effect Action Drawer (`src/tui/{dashboard,dag,drawer}.rs`).
# Verifies:
#   1. Zero `crate::ssh` / `src/ssh` references anywhere in `src/tui/`,
#   2. Zero hardcoded `Color::*` literals in `dashboard.rs`, `dag.rs`, `drawer.rs`,
#   3. Combined LOC of `dashboard.rs + dag.rs + drawer.rs` <= 1,950 (down from 3,182!)
#      and per-file caps (`dashboard.rs <= 800`, `dag.rs <= 680`, `drawer.rs <= 420`),
#   4. `cargo fmt --all -- --check`,
#   5. `cargo clippy --all-targets -- -D warnings`,
#   6. `cargo clippy --all-targets --all-features -- -D warnings`,
#   7. Unit tests in `tui::dag`, `tui::drawer`, `tui::dashboard` proving:
#      - 0 Sugiyama layout recomputes on heartbeats/status/step updates,
#      - Large sparse DAG in 80x24 viewport with O(vw*vh) bounded memory & Unicode boxes/arrows,
#      - Virtualized 2,000-agent Bento cards grid from AgentRegistry reaching agent #1,999,
#      - Drawer real typed DashboardEffects (Steer/Cancel/OpenApprovalInspector/AcknowledgeDone)
#        and hard-blocking stale-preview direct approval,
#      - 5-state Attention (DoneUnseen vs IdleSeen) + Dots/Symbols colorblind rendering,
#   8. Integration test `tui_synergy_golden`,
#   9. b3ehive stack & boundary validation (`--strict-budget`).
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

ZPT008_FILES=(
  src/tui/dashboard.rs
  src/tui/dag.rs
  src/tui/drawer.rs
)

check_zpt008_boundaries() {
  local ssh_hits
  ssh_hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui/ || true)"
  if [[ -n "$ssh_hits" ]]; then
    echo "forbidden direct SSH reference in src/tui/:" >&2
    echo "$ssh_hits" >&2
    return 1
  fi

  local color_hits
  color_hits="$(grep -rnE 'Color::' "${ZPT008_FILES[@]}" || true)"
  if [[ -n "$color_hits" ]]; then
    echo "forbidden hardcoded Color::* literal in ZPT-008 modules:" >&2
    echo "$color_hits" >&2
    return 1
  fi

  local f
  for f in "${ZPT008_FILES[@]}"; do
    [[ -f "$f" ]] || {
      echo "missing required ZPT-008 module: $f" >&2
      return 1
    }
  done

  local dash_loc dag_loc drw_loc total_loc
  dash_loc="$(wc -l < src/tui/dashboard.rs | tr -d ' ')"
  dag_loc="$(wc -l < src/tui/dag.rs | tr -d ' ')"
  drw_loc="$(wc -l < src/tui/drawer.rs | tr -d ' ')"
  total_loc=$((dash_loc + dag_loc + drw_loc))

  if (( dash_loc > 800 )); then
    echo "src/tui/dashboard.rs LOC ${dash_loc} exceeds 800-LOC budget" >&2
    return 1
  fi
  if (( dag_loc > 680 )); then
    echo "src/tui/dag.rs LOC ${dag_loc} exceeds 680-LOC budget" >&2
    return 1
  fi
  if (( drw_loc > 420 )); then
    echo "src/tui/drawer.rs LOC ${drw_loc} exceeds 420-LOC budget" >&2
    return 1
  fi
  if (( total_loc > 1950 )); then
    echo "combined ZPT-008 LOC ${total_loc} exceeds 1,950-LOC gate budget" >&2
    return 1
  fi

  echo "ZPT-008 boundaries clean (zero src/ssh refs, zero Color::* literals, dashboard=${dash_loc}, dag=${dag_loc}, drawer=${drw_loc}, combined=${total_loc} <= 1950)"
}
zpi_step "static boundary & LOC checks (ZPT-008 modules)" check_zpt008_boundaries

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "unit tests: tui::dag (topology cache & O(vw*vh) viewport DAG)" \
  cargo test --lib tui::dag

zpi_step "unit tests: tui::drawer (typed DashboardEffects & stale-preview hard-block)" \
  cargo test --lib tui::drawer

zpi_step "unit tests: tui::dashboard (2,000-agent virtualized cards & 5-state Attention)" \
  cargo test --lib tui::dashboard

zpi_step "integration test: tui_synergy_golden" \
  cargo test --test tui_synergy_golden

zpi_validate_stack

zpi_ok "gate_zpt_v4_dashboard PASSED"
