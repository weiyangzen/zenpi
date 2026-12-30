#!/usr/bin/env bash
# Gate: ZPP-014 — Zenterm-Parity L1 Tab & L2 Page Layered Profiles (TabPageProfileSpec v1),
# 3-State PageResidency & SubTab/Recovery Checkpointing
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib/env.sh
source "$SCRIPT_DIR/../lib/env.sh"

cd "$ZPI_ROOT"

# 1. Static safety & boundary checks on src/synergy/profile.rs
zpi_step "ZPP-014 static safety & boundary check" python3 - <<'PY'
from pathlib import Path

p = Path("src/synergy/profile.rs")
assert p.is_file(), "missing src/synergy/profile.rs"
text = p.read_text(encoding="utf-8")
assert "#![forbid(unsafe_code)]" in text, "src/synergy/profile.rs must #![forbid(unsafe_code)]"
for forbidden in ("crate::tui", "zenpi::tui", "crate::ssh", "zenpi::ssh"):
    assert forbidden not in text, f"forbidden leaf import {forbidden!r} in src/synergy/profile.rs"
for req in (
    "pub struct TabPageProfileSpec",
    "pub struct ProjectTabProfile",
    "pub struct PageProfileOverride",
    "pub struct EffectiveProfile",
    "pub enum MemoryTier",
    "pub enum PageLayoutTemplate",
    "pub enum PageResidency",
    "pub struct PageResidencyTransition",
    "pub struct EnvRefAllowlist",
):
    assert req in text, f"missing required contract symbol: {req}"

tsv = Path("../raisin/verify/conformance/slab_abi_v1.tsv")
assert tsv.is_file(), "missing shared ../raisin/verify/conformance/slab_abi_v1.tsv"
prof_lines = [l for l in tsv.read_text().splitlines() if "\tprofile_cascade_v1\t" in l]
assert len(prof_lines) >= 4, f"expected >=4 PROF-* vectors, found {len(prof_lines)}"
print(f"PASS: src/synergy/profile.rs safety/boundary + {len(prof_lines)} PROF-* vectors present")
PY

# 2. Formatting, clippy, and targeted tests
zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings
zpi_step "ZPP-014 tab_page_profile conformance & residency tests" \
  cargo test --test tab_page_profile -- --test-threads=1
zpi_step "ZPP-014 checkpoint regression (project_workspace + subtab + recovery)" \
  cargo test --test ssh_disconnect_recovery --test tui_synergy_golden -- --test-threads=1

zpi_validate_stack
zpi_ok "gate_zpp_v6_profiles.sh PASS"
