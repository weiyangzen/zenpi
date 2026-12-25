#!/usr/bin/env bash
# Gate: ZPP-010 — 3-Tier Memory Foundation, SessionStore 1-Pass/RecordSlot,
# 32 MiB Streaming SessionMailbox & MediaBlobStore Multimodal Disk Offload
set -euo pipefail
. "$(dirname "$0")/../lib/env.sh"

grep -q 'pub struct MediaBlobStore' src/protocols/blob_store.rs || zpi_fail "MediaBlobStore missing"
grep -q 'SpilledBlob' src/protocols/content.rs || zpi_fail "MediaSource::SpilledBlob missing"
grep -q 'pub fn mailbox_path' src/session.rs || zpi_fail "pub fn mailbox_path missing"
grep -q 'struct RecordSlot' src/session.rs || zpi_fail "RecordSlot missing in src/session.rs"

zpi_step "cargo fmt --check" cargo fmt --all -- --check
zpi_step "cargo clippy (default)" cargo clippy --all-targets -- -D warnings
zpi_step "cargo test (ZPP-010 suites)" cargo test \
  --test session_fast_open --test session_memory --test session_recovery --test stage1_session_tree -- --test-threads=1
zpi_step "cargo test (session unit tests)" cargo test --lib session:: -- --test-threads=1
zpi_validate_stack
zpi_ok "gate_zpp_v5_memory_blobs.sh PASS"
