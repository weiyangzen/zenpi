#!/usr/bin/env bash
# Gate: ZPP-030 — CLI --version, Enriched config doctor --json, check_modes.py & Windows CI
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"
grep -q 'windows-smoke:' .github/workflows/ci.yml
grep -q 'protocol_version' src/core/cli.rs
python3 tools/check_modes.py
cargo test --test win32_and_doctor -- --nocapture
echo "PASS: gate_zpp_v67_cli_doctor.sh"
