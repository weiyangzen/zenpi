#!/usr/bin/env bash
# ZPP-002 Gate: verify AgentGraphSnapshot v1 schema, Sugiyama layered DAG &
# barycenter crossing reduction, DagStore snapshot hook, strict platform
# boundary isolation (zero tui/ssh/ratatui/unsafe refs in src/synergy/),
# and b3ehive stack/boundaries validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

# (1) Formatting check on owned Rust files
check_fmt() {
  rustfmt --edition 2024 --check \
    src/synergy/agent_graph.rs \
    src/synergy/mod.rs \
    src/dag.rs
}
zpi_step "rustfmt --check on agent_graph/mod/dag" check_fmt

# (2) Clippy on library with -D warnings
zpi_step "cargo clippy --lib -- -D warnings" \
  cargo clippy --lib -- -D warnings

# (3) Unit & integration tests for synergy::agent_graph and dag
zpi_step "unit tests: synergy::agent_graph" cargo test --lib synergy::agent_graph
zpi_step "integration tests: dag" cargo test --test dag

# (4) Static boundary check: src/synergy/ must not reference tui, ssh, ratatui, or unsafe
check_synergy_boundaries() {
  local hits
  hits="$(grep -rnE 'crate::tui|src/tui|crate::ssh|src/ssh|\bratatui\b' src/synergy/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden leaf/UI reference in src/synergy/:" >&2
    echo "$hits" >&2
    return 1
  fi
  local unsafe_hits
  unsafe_hits="$(grep -rnE '\bunsafe\b' src/synergy/ || true)"
  if [[ -n "$unsafe_hits" ]]; then
    echo "forbidden unsafe token in src/synergy/:" >&2
    echo "$unsafe_hits" >&2
    return 1
  fi
  grep -Fq '#![forbid(unsafe_code)]' src/synergy/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/synergy/mod.rs" >&2
    return 1
  }
  echo "src/synergy/ boundary check clean"
}
zpi_step "static boundary check on src/synergy/" check_synergy_boundaries

# (5) b3ehive stack & boundary validation
zpi_validate_stack

zpi_ok "gate_zpp_agent_graph PASSED"
