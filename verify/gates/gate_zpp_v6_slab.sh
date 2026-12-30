#!/usr/bin/env bash
# Gate: ZPP-015 — Asymmetric Non-Shrinking WORM PROT_READ Engine (SlabABI v1),
# Exact 32B SpineEntryV1, Hard-Link Lineage GC & Blob/Legacy Compatibility
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib/env.sh
source "$SCRIPT_DIR/../lib/env.sh"

cd "$ZPI_ROOT"

# 1. Static VM, unsafe-isolation, Non-Shrinking WORM & zero-mseal audit
zpi_step "ZPP-015 static VM LOC, unsafe-isolation & WORM law audit" python3 - <<'PY'
from pathlib import Path
import re

vm_path = Path("src/slab/vm.rs")
assert vm_path.is_file(), "missing src/slab/vm.rs"
vm_lines = len(vm_path.read_text(encoding="utf-8").splitlines())
assert vm_lines <= 240, f"src/slab/vm.rs has {vm_lines} LOC (must be <= 240)"

for sub in ("abi.rs", "extent.rs", "spine.rs", "gc.rs", "roslab.rs"):
    p = Path("src/slab") / sub
    if not p.exists():
        assert sub == "roslab.rs", f"missing src/slab/{sub}"
        continue
    txt = p.read_text(encoding="utf-8")
    assert "#![forbid(unsafe_code)]" in txt, f"{p} must #![forbid(unsafe_code)]"

for rs in sorted(Path("src/slab").rglob("*.rs")):
    txt = rs.read_text(encoding="utf-8")
    for idx, line in enumerate(txt.splitlines(), 1):
        code = line.split("//", 1)[0]
        assert not re.search(r"\bftruncate\b", code), f"FORBIDDEN ftruncate in {rs}:{idx}: {code}"
        assert not re.search(r"\bSYS_mseal\b|\bmseal\b", code), f"FORBIDDEN mseal in {rs}:{idx}: {code}"
        for bad_leaf in ("crate::tui", "zenpi::tui", "crate::ssh", "zenpi::ssh"):
            assert bad_leaf not in code, f"FORBIDDEN leaf import {bad_leaf} in {rs}:{idx}"

print(f"PASS: src/slab/vm.rs={vm_lines} LOC (<=240), 0 ftruncate, 0 SYS_mseal, #![forbid(unsafe_code)] outside vm.rs")
PY

# 2. Clippy + ZPP-015 slab tests + existing session/blob regression tests
zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings
zpi_step "ZPP-015 slab_prefix_cache (28 TSV vectors, WORM, depth-64, GC, blobs)" \
  cargo test --test slab_prefix_cache -- --test-threads=1
zpi_step "ZPP-015 session & blob regression suites" \
  cargo test --test session_fast_open --test session_memory --test session_recovery --test stage1_session_tree -- --test-threads=1

zpi_validate_stack
zpi_ok "gate_zpp_v6_slab.sh PASS"
