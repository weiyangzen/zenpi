#!/usr/bin/env bash
# Gate: ZPP-016 — Lazy TurnView<'_> Consumer Migration Across Core/Headless/Trajectory
# & Zero-Copy ContentAtomV1 Scatter-Gather Wire Framing
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib/env.sh
source "$SCRIPT_DIR/../lib/env.sh"

cd "$ZPI_ROOT"

# 1. Static safety & boundary check on src/protocols/scatter.rs and lazy consumer wiring
zpi_step "ZPP-016 static scatter-gather & TurnView wiring audit" python3 - <<'PY'
from pathlib import Path

scatter = Path("src/protocols/scatter.rs")
assert scatter.is_file(), "missing src/protocols/scatter.rs"
text = scatter.read_text(encoding="utf-8")
assert "#![forbid(unsafe_code)]" in text, "src/protocols/scatter.rs must #![forbid(unsafe_code)]"
for sym in (
    "pub struct ScatterWirePlan",
    "pub struct ScatterWireReader",
    "pub fn build_anthropic_scatter_body",
    "pub fn build_openai_responses_scatter_body",
):
    assert sym in text, f"missing symbol {sym} in src/protocols/scatter.rs"
for bad_leaf in ("crate::tui", "zenpi::tui", "crate::ssh", "zenpi::ssh"):
    assert bad_leaf not in text, f"forbidden leaf import {bad_leaf} in src/protocols/scatter.rs"

assert "estimate_tokens_from_views" in Path("src/context.rs").read_text(encoding="utf-8")
assert "from_turn_views" in Path("src/trajectory.rs").read_text(encoding="utf-8")
assert "send_scatter_plan" in Path("src/backend/transport.rs").read_text(encoding="utf-8")
print("PASS: ZPP-016 scatter-gather & TurnView wiring verified")
PY

# 2. Clippy + ZPP-016 lazy wire tests + parity regression suites
zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings
zpi_step "ZPP-016 slab_lazy_wire integration tests" \
  cargo test --test slab_lazy_wire -- --test-threads=1
zpi_step "ZPP-016 parity regression (gpt_responses, session_fast_open, pi_kernel, headless_wal)" \
  cargo test --test gpt_responses_parity --test session_fast_open --test pi_kernel_parity --test headless_wal_compaction -- --test-threads=1

zpi_validate_stack
zpi_ok "gate_zpp_v6_lazy_wire.sh PASS"
