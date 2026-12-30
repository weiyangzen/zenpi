#!/usr/bin/env bash
# Gate: ZPP-017 — Zero-Tokio Two-Tier /btw Engine, Lazy CatalogROSlab v1 (+ SPKI Pins)
# & Rootless Cross-OS Empirical Rust Memory Ceiling Gate
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib/env.sh
source "$SCRIPT_DIR/../lib/env.sh"

cd "$ZPI_ROOT"

# 1. Static zero-Tokio, dependency count, unsafe-forbid & boundary audit
zpi_step "ZPP-017 static zero-Tokio, dependency & safety audit" python3 - <<'PY'
from pathlib import Path
import re

lines = Path("Cargo.toml").read_text(encoding="utf-8").splitlines()
in_deps = False
normal_non_optional = []
for raw in lines:
    line = raw.split("#", 1)[0].strip()
    if not line:
        continue
    if line.startswith("["):
        in_deps = (line == "[dependencies]")
        continue
    if in_deps and "=" in line:
        name, val = [s.strip() for s in line.split("=", 1)]
        if re.search(r"\boptional\s*=\s*true\b", val):
            continue
        normal_non_optional.append(name)

assert len(normal_non_optional) <= 17, (
    f"normal_dependencies_max violated: {len(normal_non_optional)} > 17 ({normal_non_optional})"
)
for forbidden in ("tokio", "memmap2", "rcgen", "qrcode", "httpdate"):
    assert forbidden not in normal_non_optional, f"forbidden default dependency: {forbidden}"

for rel in (
    "src/synergy/roslab_abi.rs",
    "src/synergy/btw_contract.rs",
    "src/core/btw.rs",
    "src/slab/roslab.rs",
):
    p = Path(rel)
    assert p.is_file(), f"missing {rel}"
    txt = p.read_text(encoding="utf-8")
    assert "#![forbid(unsafe_code)]" in txt, f"{rel} must #![forbid(unsafe_code)]"
    for bad_leaf in ("crate::tui", "zenpi::tui", "crate::ssh", "zenpi::ssh"):
        assert bad_leaf not in txt, f"forbidden leaf import {bad_leaf} in {rel}"

assert Path("tools/bench_memory_ceiling.py").is_file(), "missing tools/bench_memory_ceiling.py"
print(f"PASS: normal_deps={len(normal_non_optional)} (<=17), 0 tokio, 0 memmap2, all ZPP-017 files #![forbid(unsafe_code)]")
PY

# 2. Build binary (release if present, else debug) and run rootless empirical ceiling probe
zpi_step "cargo build --bin zenpi" cargo build --bin zenpi
zpi_step "ZPP-017 btw_two_tier_memory tests" \
  cargo test --test btw_two_tier_memory -- --test-threads=1
zpi_step "ZPP-017 empirical rootless memory ceiling probe" \
  python3 tools/bench_memory_ceiling.py --quick --output Docs/quality/load/v6-rust-memory-ceiling.json

# 3. Validate emitted ceiling receipt schema & G-LOAD(2000) <= 5.50 MiB non-regression
zpi_step "ZPP-017 validate v6-rust-memory-ceiling.json receipt" python3 - <<'PY'
import json
from pathlib import Path

receipt = json.loads(Path("Docs/quality/load/v6-rust-memory-ceiling.json").read_text(encoding="utf-8"))
assert receipt["schema_version"] == 1, receipt
assert receipt["measurement_backend"] in (
    "darwin_libproc_rusage_info_v4",
    "linux_proc_smaps_rollup",
), receipt
assert receipt["g_load_2000_non_regression_pass"] is True, receipt
assert receipt["g_load_idle_median_phys_mib"] <= 5.50, receipt
assert isinstance(receipt["stage2_raisin_escalation_triggered"], bool), receipt
assert receipt["stage2_raisin_escalation_triggered"] == (
    receipt["multi_proc_private_dirty_kib"] > 512.0
), receipt
print(
    f"PASS: ceiling receipt valid ({receipt['measurement_backend']}, "
    f"idle_phys={receipt['g_load_idle_median_phys_mib']} MiB <= 5.50 MiB, "
    f"multi_proc_dirty={receipt['multi_proc_private_dirty_kib']} KiB, "
    f"stage2_escalation={receipt['stage2_raisin_escalation_triggered']})"
)
PY

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings
zpi_validate_stack
zpi_ok "gate_zpp_v6_btw_ceiling.sh PASS"
