#!/usr/bin/env bash
# Gate: ZPP-026 — Dynamic Host Configure, Proxy/CA, Redaction & Host-Staged Attachments
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"
test -s src/core/host_config.rs
grep -q '#!\[forbid(unsafe_code)\]' src/core/host_config.rs
grep -q 'client_with_network' src/backend/transport.rs
grep -q 'open_host_staged_attachment' src/core/attachments.rs
cargo test --test headless_configure_attachments -- --nocapture
echo "PASS: gate_zpp_v67_host_config.sh"
