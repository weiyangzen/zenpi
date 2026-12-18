#!/usr/bin/env bash
# ZPP-003 Gate: verify pinned ../pi-mono SHA (bbb61e34a), rustfmt, clippy,
# offline deterministic pi kernel parity suite, and core/headless/session tests.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
EXPECTED_PI_SHA="bbb61e34a"

check_pi_sha() {
  local checked=0
  local repo
  for repo in "../pi-mono" "../pi-agent"; do
    if [[ -d "$repo/.git" || -f "$repo/.git" ]]; then
      local sha
      sha="$(git -C "$repo" rev-parse --short=9 HEAD)"
      if [[ "$sha" != "$EXPECTED_PI_SHA" ]]; then
        echo "$repo HEAD is $sha (expected $EXPECTED_PI_SHA)"
        return 1
      fi
      echo "$repo @ $sha"
      checked=1
    else
      echo "$repo not present (skipped)"
    fi
  done
  [[ "$checked" -eq 1 ]] || { echo "missing pinned ../pi-mono reference"; return 1; }
}
zpi_step "pinned pi reference SHA ($EXPECTED_PI_SHA)" check_pi_sha

zpi_step "cargo fmt --check" cargo fmt --check

zpi_step "cargo clippy --test pi_kernel_parity -- -D warnings" \
  cargo clippy --test pi_kernel_parity -- -D warnings

zpi_step "cargo test --test pi_kernel_parity" \
  cargo test --test pi_kernel_parity

zpi_step "existing headless/core unit tests" \
  cargo test --lib -- replay_session_tests async_event_buffer_tests compaction_report_tests

zpi_step "existing session/core/headless integration tests" \
  cargo test --test core_session repair_transcript_gaps

zpi_step "existing session tree integration tests" \
  cargo test --test stage1_session_tree

zpi_step "existing semantic compaction integration tests" \
  cargo test --test stage1_semantic_compaction

zpi_step "existing headless protocol reconnect replay test" \
  cargo test --test headless_protocol reconnect_restores_terminal_events_ack_and_monotonic_sequence

zpi_ok "gate_zpp_pi_parity PASSED"
