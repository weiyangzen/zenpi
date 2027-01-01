#!/usr/bin/env bash
# Gate: ZPP-027 — Zenwork History Hydration, WORM-Safe Fork/Rewind & Explicit Compaction
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"
test -s src/core/history_hydrate.rs
grep -q '#!\[forbid(unsafe_code)\]' src/core/history_hydrate.rs
! grep -rn 'ftruncate' src/slab/ src/core/history_hydrate.rs
cargo test --test headless_history_compact -- --nocapture
echo "PASS: gate_zpp_v67_history_compact.sh"
