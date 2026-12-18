#!/usr/bin/env bash
# ZPP-007 Gate: HeadlessAgentBridge v1, 2,000-Agent Registry Index + Bounded
# Filter/Sort AST, Durable Cursor Separation, Policy-Safe DAG Child Spawn,
# and PTY Alt-Screen / Combining Marks / Lazy Job-Control Tracker.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

check_synergy_boundaries() {
  local hits
  hits="$(grep -rnE 'crate::tui|src/tui|crate::ssh|src/ssh|\bratatui\b|\bunsafe\b' src/synergy/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden leaf/UI/unsafe reference in src/synergy/:" >&2
    echo "$hits" >&2
    return 1
  fi
  grep -Fq '#![forbid(unsafe_code)]' src/synergy/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/synergy/mod.rs" >&2
    return 1
  }
  echo "src/synergy/ static boundary check clean (0 tui/ssh/ratatui/unsafe refs)"
}
zpi_step "static boundary check on src/synergy/" check_synergy_boundaries

check_owned_fmt() {
  rustfmt --edition 2024 --check \
    src/synergy/mod.rs \
    src/synergy/bridge.rs \
    src/synergy/agent_graph.rs \
    src/synergy/durable.rs \
    src/dag.rs \
    src/pty_shell.rs
}
zpi_step "rustfmt --check on ZPP-007 owned files" check_owned_fmt

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "unit tests: synergy::bridge" \
  cargo test --lib synergy::bridge

zpi_step "unit tests: synergy::durable" \
  cargo test --lib synergy::durable

zpi_step "unit tests: synergy::agent_graph" \
  cargo test --lib synergy::agent_graph

zpi_step "unit tests: dag" \
  cargo test --lib dag

zpi_step "unit tests: pty_shell" \
  cargo test --lib pty_shell

zpi_step "integration tests: dag, dag_idle_cost, synergy_interop, ssh_disconnect_recovery" \
  cargo test \
    --test dag \
    --test dag_idle_cost \
    --test synergy_interop \
    --test ssh_disconnect_recovery

zpi_validate_stack

zpi_ok "gate_zpp_v4_bridge_durable PASSED"
