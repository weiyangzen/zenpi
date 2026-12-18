#!/usr/bin/env bash
# ZPM-003 oracle: zenpi v0.2.0 release readiness (G-RUST default + --all-features,
# vendor/crossterm check, synergy goldens, SSH disconnect soak, pi parity, and G-LOAD).
set -euo pipefail
source "$(dirname "$0")/../lib/env.sh"
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable-aarch64-apple-darwin}"

zpi_step "crate version == 0.2.0" grep -q '^version = "0.2.0"$' Cargo.toml
zpi_step "vendor/crossterm patch preserved" grep -q 'crossterm = { path = "vendor/crossterm" }' Cargo.toml
zpi_step "G-RUST clippy default (-D warnings)" cargo clippy --all-targets -- -D warnings
zpi_step "G-RUST clippy --all-features (-D warnings)" cargo clippy --all-targets --all-features -- -D warnings
zpi_step "synergy interop suite" cargo test --test synergy_interop
zpi_step "TUI synergy goldens" cargo test --test tui_synergy_golden
zpi_step "SSH disconnect recovery suite" cargo test --test ssh_disconnect_recovery
zpi_step "pi kernel 1:1 parity suite" cargo test --test pi_kernel_parity
zpi_step "cargo build --release --bin zenpi" cargo build --release --bin zenpi

REPORT="/Users/wangweiyang/.gemini/antigravity/brain/24312430-279f-4a34-920f-05f95072deb9/scratch/zenpi_g_load_v020.json"
mkdir -p "$(dirname "$REPORT")"
zpi_step "G-LOAD(2000) release binary" \
  python3 tools/load_agents.py --agents 2000 --binary target/release/zenpi --report "$REPORT"
zpi_step "G-LOAD(2000) idle RSS <= 6.5 MiB" \
  python3 -c "import json; d=json.load(open('$REPORT')); r=d['idle']['rss_mib_p99']; print(f'G-LOAD(2000) idle rss_mib_p99={r}'); assert r <= 6.5, f'RSS {r} > 6.5 MiB'"

zpi_step "zpi_validate_stack" zpi_validate_stack
echo "PASS gate_zpm_release"
