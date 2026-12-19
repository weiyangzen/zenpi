#!/usr/bin/env bash
# ZPO-004 Gate: Retire LAN ARP/Cluster Bloat & Close P0 SSH Live Recovery Defects.
# Verifies:
#   1. Hard-deleted modules (src/net_probe.rs, src/cluster.rs, tests/net_probe.rs,
#      tests/cluster.rs) do NOT exist and zero crate::net_probe / crate::cluster
#      references remain,
#   2. Static security & leaf boundary checks: #![forbid(unsafe_code)] in src/ssh/mod.rs,
#      zero unsafe tokens in src/ssh/ & src/folder_source.rs, zero StrictHostKeyChecking=no,
#      zero crate::tui / src/tui refs in src/ssh/,
#   3. cargo fmt --all -- --check,
#   4. cargo clippy --all-targets -- -D warnings,
#   5. cargo clippy --all-targets --all-features -- -D warnings,
#   6. cargo test --lib ssh, --lib folder_source, --test ssh_disconnect_recovery, --test synergy_interop,
#   7. b3ehive stack & boundary validation (--strict-budget).
set -euo pipefail

export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable-aarch64-apple-darwin}"
export LANG="${LANG:-en_US.UTF-8}"

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

check_deleted_bloat() {
  local removed=(
    src/net_probe.rs
    src/cluster.rs
    tests/net_probe.rs
    tests/cluster.rs
  )
  local path
  for path in "${removed[@]}"; do
    if [[ -e "$path" ]]; then
      echo "retired file still present: $path" >&2
      return 1
    fi
  done
  local refs
  refs="$(grep -rnE 'crate::(net_probe|cluster)|zenpi::(net_probe|cluster)|pub mod (net_probe|cluster)' src/ tests/ || true)"
  if [[ -n "$refs" ]]; then
    echo "stale net_probe/cluster reference found:" >&2
    echo "$refs" >&2
    return 1
  fi
  if [[ ! -f src/remote/lan.rs ]]; then
    echo "expected src/remote/lan.rs to remain intact" >&2
    return 1
  fi
  echo "net_probe & cluster hard-deleted; src/remote/lan.rs preserved"
}
zpi_step "verify net_probe & cluster deleted (and src/remote/lan.rs kept)" check_deleted_bloat

check_forbid_unsafe() {
  grep -Fq '#![forbid(unsafe_code)]' src/ssh/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/ssh/mod.rs" >&2
    return 1
  }
  local hits
  hits="$(grep -rnE '\bunsafe[[:space:]]*(\{|fn\b|impl\b|trait\b|extern\b)' src/ssh/ src/folder_source.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden unsafe construct in src/ssh/ or src/folder_source.rs:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/ssh/ forbids unsafe code (#![forbid(unsafe_code)]) and folder_source.rs has zero unsafe blocks"
}
zpi_step "static check: #![forbid(unsafe_code)] in src/ssh/mod.rs & zero unsafe" check_forbid_unsafe

check_no_disabled_host_key() {
  local hits
  hits="$(grep -rnE 'StrictHostKeyChecking[[:space:]]*=[[:space:]]*no|UserKnownHostsFile[[:space:]]*=[[:space:]]*/dev/null' src/ssh/ src/folder_source.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden disabled host-key checking found:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/ssh/ and src/folder_source.rs free of disabled host-key checking"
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
  echo "src/ssh/ TUI boundary check clean (0 crate::tui/src/tui refs)"
}
zpi_step "static boundary check: zero crate::tui/src/tui in src/ssh/" check_ssh_tui_boundary

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "unit tests: ssh" \
  cargo test --lib ssh

zpi_step "unit tests: folder_source" \
  cargo test --lib folder_source

zpi_step "integration tests: ssh_disconnect_recovery & synergy_interop" \
  cargo test --test ssh_disconnect_recovery --test synergy_interop

zpi_validate_stack

zpi_ok "gate_zpo_v4_ssh_recovery PASSED"
