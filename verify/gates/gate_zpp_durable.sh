#!/usr/bin/env bash
# ZPP-004 Gate: verify pty_shell safety fixes (FD_CLOEXEC, fork-safe execve env,
# reentrant ptsname_r/TIOCPTYGNAME, process-group teardown), synergy::durable
# (512 KiB FIFO ring, atomic 0600 checkpoint, owner-only 0700/0600 UDS with
# peer UID checks, zero unsafe), goal_daemon recovery hooks, static boundary
# isolation (zero tui/ssh/ratatui/unsafe refs in src/synergy/), and b3ehive
# stack/boundaries validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

# (1) Formatting check on owned Rust files
check_fmt() {
  rustfmt --edition 2024 --check \
    src/pty_shell.rs \
    src/synergy/durable.rs \
    src/synergy/mod.rs \
    src/goal_daemon.rs
}
zpi_step "rustfmt --check on pty_shell/durable/mod/goal_daemon" check_fmt

# (2) Clippy on library with -D warnings
zpi_step "cargo clippy --lib -- -D warnings" \
  cargo clippy --lib -- -D warnings

# (3) Unit tests for pty_shell, synergy::durable, and goal_daemon
zpi_step "unit tests: pty_shell" cargo test --lib pty_shell
zpi_step "unit tests: synergy::durable" cargo test --lib synergy::durable
zpi_step "unit tests: goal_daemon" cargo test --lib goal_daemon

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

zpi_ok "gate_zpp_durable PASSED"
