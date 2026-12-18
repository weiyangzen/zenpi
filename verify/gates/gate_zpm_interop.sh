#!/usr/bin/env bash
# ZPM-002 oracle: Synergy CLI entry points, cross-repo schema interop & boundary checks.
set -euo pipefail
source "$(dirname "$0")/../lib/env.sh"
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable-aarch64-apple-darwin}"

zpi_step "rustfmt --check on ZPM-002 files" rustfmt --edition 2024 --check src/main.rs tests/synergy_interop.rs
zpi_step "cargo clippy --bin zenpi --test synergy_interop -- -D warnings" cargo clippy --bin zenpi --test synergy_interop -- -D warnings
zpi_step "cargo test --test synergy_interop" cargo test --test synergy_interop
zpi_step "zpi_validate_stack" zpi_validate_stack

# Strict leaf isolation check
if grep -rnE 'crate::ssh|src/ssh' src/tui src/tui.rs; then
  zpi_fail "src/tui must never import src/ssh"
fi
if grep -rnE 'crate::tui|src/tui' src/ssh; then
  zpi_fail "src/ssh must never import src/tui"
fi
if grep -rnE 'crate::tui|crate::ssh|src/tui|src/ssh' src/synergy; then
  zpi_fail "src/synergy must never import leaf modules"
fi
zpi_ok "zero leaf->leaf / platform->leaf leakage"
echo "PASS gate_zpm_interop"
