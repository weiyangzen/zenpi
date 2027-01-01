#!/usr/bin/env bash
# Gate: ZPP-024 — Dual Rust/Raisin Pi-v3 Usage-Only Ledger & Native CLI Aggregator
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

# Hard LOC invariants: src/slab/ffi.rs untouched <= 120, src/slab/usage_ffi.rs <= 60
FFI_LOC="$(wc -l < src/slab/ffi.rs | tr -d ' ')"
UFFI_LOC="$(wc -l < src/slab/usage_ffi.rs | tr -d ' ')"
test "$FFI_LOC" -le 120
test "$UFFI_LOC" -le 60
grep -q '#!\[forbid(unsafe_code)\]' src/usage_ledger.rs

# Pure-Rust build + tests
cargo test --test usage_ledger_interop -- --nocapture

# Raisin native Mach-O/ELF FFI build + 10,000-turn 0-byte-diff parity test
cargo test --features raisin-slab --test usage_ledger_interop -- --nocapture

echo "PASS: gate_zpp_v67_usage_ledger.sh (ffi=${FFI_LOC}L, usage_ffi=${UFFI_LOC}L, pure-Rust & raisin-slab 10k 0-byte-diff parity green)"
