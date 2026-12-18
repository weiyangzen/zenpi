#!/usr/bin/env bash
# ZPO-001 Gate: verify src/ssh/{mod,known_hosts,transport}.rs formatting,
# clippy cleanliness, unit tests, strict security invariants, zero SSH -> TUI
# boundary violations, and b3ehive stack/boundary validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

# (1) Formatting check on owned Rust modules
check_fmt() {
  rustfmt --edition 2024 --check \
    src/ssh/mod.rs \
    src/ssh/known_hosts.rs \
    src/ssh/transport.rs
}
zpi_step "rustfmt --check on src/ssh/{mod,known_hosts,transport}.rs" check_fmt

# (2) Clippy on library with -D warnings
zpi_step "cargo clippy --lib -- -D warnings" \
  cargo clippy --lib -- -D warnings

# (3) Unit tests for ssh module
zpi_step "unit tests: ssh" cargo test --lib ssh

# (4) Static security & boundary checks
check_forbid_unsafe() {
  grep -Fq '#![forbid(unsafe_code)]' src/ssh/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/ssh/mod.rs" >&2
    return 1
  }
  echo "src/ssh/mod.rs forbids unsafe code"
}
zpi_step "static check: #![forbid(unsafe_code)] in src/ssh/mod.rs" check_forbid_unsafe

check_no_disabled_host_key() {
  local hits
  hits="$(grep -rnE 'StrictHostKeyChecking[[:space:]]*=[[:space:]]*no|UserKnownHostsFile[[:space:]]*=[[:space:]]*/dev/null' src/ssh/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden disabled host-key checking found in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/ssh/ free of disabled host-key checking"
}
zpi_step "static check: zero StrictHostKeyChecking=no in src/ssh/" check_no_disabled_host_key

check_ssh_tui_boundary() {
  local hits
  hits="$(grep -rnE 'crate::tui|src/tui' src/ssh/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden direct TUI import/reference in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/ssh/ TUI boundary check clean"
}
zpi_step "static boundary check: zero crate::tui/src/tui in src/ssh/" check_ssh_tui_boundary

# (5) b3ehive stack & boundary validation
zpi_validate_stack

zpi_ok "gate_zpo_ssh_transport PASSED"
