#!/usr/bin/env bash
# Gate: ZPP-031 — Zero-DOM --slim-events, Pinned-Active Multi-Session LRU Router, Redaction & Contract Doc
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"
test -s src/headless/slim.rs
test -s src/headless/session_router.rs
test -s Docs/HEADLESS_PROTOCOL_CONTRACT.md
grep -q '#!\[forbid(unsafe_code)\]' src/headless/slim.rs
grep -q '#!\[forbid(unsafe_code)\]' src/headless/session_router.rs
for f in src/headless/*.rs; do
  loc="$(wc -l < "$f" | tr -d ' ')"
  test "$loc" -le 1600 || { echo "FAIL: $f exceeds 1600 LOC ($loc)" >&2; exit 1; }
done
! grep -i 'clau''de' Docs/HEADLESS_PROTOCOL_CONTRACT.md src/headless/slim.rs src/headless/session_router.rs src/headless/host_bridge.rs src/headless/dispatch_host.rs
cargo test --test headless_zenwork_bridge -- --nocapture
echo "PASS: gate_zpp_v67_headless_bridge.sh"
