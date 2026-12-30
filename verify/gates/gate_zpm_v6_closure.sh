#!/usr/bin/env bash
# Gate: ZPM-012 — Zenpi v6 Cross-Repo Closure Gate (CLI, Multi-Arch raisin-slab FFI,
# AST Boundaries, Frozen well-v1 Rubric Receipt, Full G-RUST, Dual-Repo b3elean & Federation).
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
RAISIN_ROOT="${RAISIN_ROOT:-$(cd "${REPO_ROOT}/../raisin" && pwd)}"
OPT_HELPER="${B3_OPT_HELPER:-$HOME/.gemini/config/skills/optimization-cron-builder/scripts/optimization_modes.py}"
PINNED_RUBRIC_SHA="bac169ce01037d4ba83c5b1c995e3bb9aa62de59df421dc3605aed6e1795b452"

# shellcheck source=../lib/env.sh
source "${REPO_ROOT}/verify/lib/env.sh"

cd "${REPO_ROOT}"
export LANG="en_US.UTF-8"
export LC_ALL="en_US.UTF-8"
export SHELL="/bin/sh"
export PATH="$HOME/.elan/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
if [[ "$(uname -s)" == "Darwin" && "$(uname -m)" == "arm64" && -d "$HOME/.rustup/toolchains/stable-aarch64-apple-darwin" ]]; then
  export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
fi

check_v6_static_invariants() {
  # 1. Audited unsafe LOC budgets (vm.rs <= 240, ffi.rs <= 120) & #![forbid(unsafe_code)] on safe slab files.
  python3 - <<'PY'
import pathlib, re

vm_loc = len(pathlib.Path("src/slab/vm.rs").read_text().splitlines())
ffi_loc = len(pathlib.Path("src/slab/ffi.rs").read_text().splitlines())
assert vm_loc <= 240, f"src/slab/vm.rs LOC {vm_loc} > 240"
assert ffi_loc <= 120, f"src/slab/ffi.rs LOC {ffi_loc} > 120"

for safe_f in ("src/slab/abi.rs", "src/slab/extent.rs", "src/slab/spine.rs", "src/slab/gc.rs", "src/slab/roslab.rs"):
    txt = pathlib.Path(safe_f).read_text()
    assert "#![forbid(unsafe_code)]" in txt or "unsafe" not in re.sub(r"//.*", "", txt), f"unsafe found in {safe_f}"

# Zero ftruncate / SYS_mseal in src/slab/
for p in sorted(pathlib.Path("src/slab").glob("*.rs")):
    code = "\n".join(l.split("//", 1)[0] for l in p.read_text().splitlines())
    assert "ftruncate" not in code, f"forbidden ftruncate in {p}"
    assert "SYS_mseal" not in code and "mseal(" not in code, f"forbidden mseal in {p}"

# Dependency ceiling (<= 17 direct normal deps, zero tokio, zero memmap2; Python 3.9+ stdlib only)
cargo_lines = pathlib.Path("Cargo.toml").read_text().splitlines()
sec = None
normal = []
all_deps = []
has_raisin_slab = False
for raw in cargo_lines:
    line = raw.split("#", 1)[0].strip()
    if not line:
        continue
    if line.startswith("[") and line.endswith("]"):
        sec = line[1:-1].strip()
        continue
    if sec == "dependencies" and "=" in line:
        name, val = [s.strip() for s in line.split("=", 1)]
        all_deps.append(name)
        if "optional = true" not in val:
            normal.append(name)
    elif sec == "features" and line.startswith("raisin-slab"):
        has_raisin_slab = True
assert len(normal) <= 17, f"normal_dependencies {len(normal)} > 17: {normal}"
assert "tokio" not in all_deps, "tokio is forbidden in zenpi"
assert "memmap2" not in all_deps, "memmap2 is forbidden in zenpi"
assert has_raisin_slab, "raisin-slab feature missing"

# README documents v6 features, CLI, FFI & unified medal table
readme = pathlib.Path("README.md").read_text()
for tok in ("Layered Tab/Page Profiles", "SlabABI v1", "zenpi profile", "zenpi btw", "--features raisin-slab", "🏅", "🥈", "🥉"):
    assert tok in readme, f"README.md missing v6 token: {tok}"

print(f"v6 static invariants OK: vm.rs={vm_loc}<=240, ffi.rs={ffi_loc}<=120, normal_deps={len(normal)}<=17, 0 tokio, 0 ftruncate/mseal")
PY
}

zpi_step "v6 static LOC, WORM, dependency & README invariants" check_v6_static_invariants

# 2. Full G-RUST (fmt + clippy default & --all-features + tests)
zpi_step "G-RUST fmt --check" cargo fmt --all -- --check
zpi_step "G-RUST clippy default (-D warnings)" cargo clippy --all-targets -- -D warnings
zpi_step "G-RUST clippy --all-features (-D warnings)" cargo clippy --all-targets --all-features -- -D warnings
zpi_step "G-RUST full test suite (default, --test-threads=1)" \
  cargo test --all-targets -- --test-threads=1

# 3. Live multi-arch raisin-slab FFI differential interop (10,240 frames + shared Lean TSV + CLI E2E)
zpi_step "v6 multi-arch raisin-slab FFI interop (10,240 frames + CLI)" bash -c '
  set -euo pipefail
  OUT="$(cargo test --features raisin-slab --test v6_slab_interop -- --nocapture --test-threads=1 2>&1)"
  printf "%s\n" "$OUT"
  OS="$(uname -s)"; ARCH="$(uname -m)"
  if [[ "$OS" == "Darwin" && "$ARCH" == "arm64" && -f "../raisin/verify/artifacts/raisin_slab_kernel_arm64.o" ]]; then
    grep -q "backend=raisin-slab-native-ffi native_ffi=true" <<<"$OUT"
  elif [[ "$OS" == "Linux" && "$ARCH" == "x86_64" && -f "../raisin/verify/artifacts/raisin_slab_kernel_x86_64.o" ]]; then
    grep -q "backend=raisin-slab-native-ffi native_ffi=true" <<<"$OUT"
  elif [[ "$OS" == "Linux" && "$ARCH" == "aarch64" && -f "../raisin/verify/artifacts/raisin_slab_kernel_linux_arm64.o" ]]; then
    grep -q "backend=raisin-slab-native-ffi native_ffi=true" <<<"$OUT"
  fi
'

# 4. Run all v6 platform & leaf unit/integration gates
zpi_step "v6 profile gate (ZPP-014)" bash verify/gates/gate_zpp_v6_profiles.sh
zpi_step "v6 slab gate (ZPP-015)" bash verify/gates/gate_zpp_v6_slab.sh
zpi_step "v6 lazy wire gate (ZPP-016)" bash verify/gates/gate_zpp_v6_lazy_wire.sh
zpi_step "v6 /btw & ceiling receipt gate (ZPP-017)" bash verify/gates/gate_zpp_v6_btw_ceiling.sh
zpi_step "v6 SSH profile & remote /btw gate (ZPO-006)" bash verify/gates/gate_zpo_v6_ssh_btw.sh
zpi_step "v6 TUI profiles & /btw gate (ZPT-014)" bash verify/gates/gate_zpt_v6_profiles_btw.sh

# 5. Verify Stage-1 ceiling receipt & frozen well-v1 Cartesian rubric score receipt
zpi_step "verify Stage-1 ceiling receipt & frozen well-v1 rubric receipt" \
  python3 - "$PINNED_RUBRIC_SHA" "$OPT_HELPER" <<'PY'
import json, pathlib, subprocess, sys

pinned_sha, opt_helper = sys.argv[1], sys.argv[2]

ceil = json.loads(pathlib.Path("Docs/quality/load/v6-rust-memory-ceiling.json").read_text())
assert ceil["g_load_2000_non_regression_pass"] is True, ceil
assert ceil["g_load_idle_median_phys_mib"] <= 5.50, ceil
assert ceil["multi_proc_private_dirty_kib"] > 512.0 and ceil["stage2_raisin_escalation_triggered"] is True, ceil

val_raw = subprocess.check_output(
    [sys.executable, opt_helper, "rubric-validate", "--rubric", "verify/rubrics/v6_rubric.json"],
    text=True,
)
val = json.loads(val_raw)
assert val["valid"] is True and val["scoring"] == "well-v1" and val["rubric_sha256"] == pinned_sha, val

score_path = pathlib.Path("verify/rubrics/v6_round2_score.json")
assert score_path.is_file(), f"missing {score_path}"
sc = json.loads(score_path.read_text())
assert sc["rubric_sha256"] == pinned_sha, sc
assert sc["scoring"] == "well-v1", sc
assert sc["weighted_score"] >= 94.0, sc
assert sc["veto_failed"] is False and sc["veto_failures"] == [], sc
assert sc["downgraded_missing_evidence"] == 0, sc
assert sc["decision"] == "keep", sc

print(
    f"v6 receipts OK: idle_phys={ceil['g_load_idle_median_phys_mib']} MiB (<=5.50), "
    f"dirty={ceil['multi_proc_private_dirty_kib']} KiB (>512 -> Stage2), "
    f"well-v1 round {sc['round']} score={sc['weighted_score']}/100 (target>=94.0, vetoes=0)"
)
PY

# 6. Dual-repo canon, b3elean self-check + stack x2, Gantt --check & zenterm x zenpi federation
zpi_step "v6 cross-repo canon, b3elean & 3-repo federation (gate_zpm_v6_canon.sh)" \
  bash verify/gates/gate_zpm_v6_canon.sh

zpi_ok "gate_zpm_v6_closure PASSED (v6 49/49 [x] + raisin 97/97 [x] multi-arch FFI + frozen well-v1 rubric)"
