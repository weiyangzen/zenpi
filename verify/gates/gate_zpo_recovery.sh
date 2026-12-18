#!/usr/bin/env bash
# ZPO-002 Gate: verify src/ssh/{reconnect,recovery}.rs and
# tests/ssh_disconnect_recovery.rs formatting, clippy cleanliness, fault-injection
# and ssh unit tests, static security/boundary checks, and b3ehive validation.
set -euo pipefail

export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable-aarch64-apple-darwin}"

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

# (1) Formatting check on owned Rust files
check_fmt() {
  rustfmt --edition 2024 --check \
    src/ssh/mod.rs \
    src/ssh/reconnect.rs \
    src/ssh/recovery.rs \
    tests/ssh_disconnect_recovery.rs
}
zpi_step "rustfmt --check on ssh reconnect/recovery & fault-injection tests" check_fmt

# (2) Clippy on library + integration test with -D warnings
zpi_step "cargo clippy --lib --test ssh_disconnect_recovery -- -D warnings" \
  cargo clippy --lib --test ssh_disconnect_recovery -- -D warnings

# (3) Fault-injection integration test suite
zpi_step "integration tests: ssh_disconnect_recovery" \
  cargo test --test ssh_disconnect_recovery

# (4) Unit tests for ssh module
zpi_step "unit tests: ssh" cargo test --lib ssh

# (5) Static security & boundary checks
check_forbid_unsafe() {
  grep -Fq '#![forbid(unsafe_code)]' src/ssh/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/ssh/mod.rs" >&2
    return 1
  }
  local hits
  hits="$(grep -rnE '\bunsafe\b' src/ssh/reconnect.rs src/ssh/recovery.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden unsafe token in src/ssh/{reconnect,recovery}.rs:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/ssh/ forbids unsafe code"
}
zpi_step "static check: #![forbid(unsafe_code)] & zero unsafe in reconnect/recovery" check_forbid_unsafe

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

# (6) b3ehive stack & boundary validation
zpi_validate_stack

zpi_ok "gate_zpo_recovery PASSED"
