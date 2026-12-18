#!/usr/bin/env bash
# ZPO-003 Gate: verify src/ssh/{mod,fleet}.rs, src/folder_source.rs, and
# src/cluster.rs formatting, clippy cleanliness, unit + integration tests,
# static security/boundary checks, and b3ehive stack validation.
set -euo pipefail

export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable-aarch64-apple-darwin}"

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

# (1) Formatting check on owned Rust files
check_fmt() {
  rustfmt --edition 2024 --check \
    src/ssh/mod.rs \
    src/ssh/fleet.rs \
    src/folder_source.rs \
    src/cluster.rs
}
zpi_step "rustfmt --check on fleet, folder_source, and cluster" check_fmt

# (2) Clippy on library with -D warnings
zpi_step "cargo clippy --lib -- -D warnings" \
  cargo clippy --lib -- -D warnings

# (3) Unit tests for ssh::fleet, cluster, and folder_source (+ existing integration suites)
zpi_step "unit tests: ssh::fleet" cargo test --lib ssh::fleet
zpi_step "unit tests: cluster" cargo test --lib cluster
zpi_step "unit tests: folder_source" cargo test --lib folder_source
zpi_step "integration tests: cluster" cargo test --test cluster
zpi_step "integration tests: tui_directory_picker" cargo test --test tui_directory_picker

# (4) Static security & boundary checks
check_forbid_unsafe() {
  grep -Fq '#![forbid(unsafe_code)]' src/ssh/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/ssh/mod.rs" >&2
    return 1
  }
  local hits
  hits="$(grep -rnE '\bunsafe\b' src/ssh/fleet.rs src/folder_source.rs src/cluster.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden unsafe token in ZPO-003 owned files:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "ZPO-003 files forbid/avoid unsafe code"
}
zpi_step "static check: #![forbid(unsafe_code)] & zero unsafe in fleet/folder_source/cluster" check_forbid_unsafe

check_no_disabled_host_key() {
  local hits
  hits="$(grep -rnE 'StrictHostKeyChecking[[:space:]]*=[[:space:]]*no|UserKnownHostsFile[[:space:]]*=[[:space:]]*/dev/null' src/ssh/ src/folder_source.rs src/cluster.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden disabled host-key checking found:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "ssh/, folder_source.rs, and cluster.rs free of disabled host-key checking"
}
zpi_step "static check: zero StrictHostKeyChecking=no" check_no_disabled_host_key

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

zpi_ok "gate_zpo_fleet PASSED"
