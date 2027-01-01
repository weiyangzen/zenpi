#!/usr/bin/env bash
# Gate: ZPM-026 — v6.7 Zenwork Headless Engine Parity (#29) & Dual Rust/Raisin Pi-v3 Usage Ledger Closure
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
RAISIN_ROOT="${RAISIN_ROOT:-$(cd "${REPO_ROOT}/../raisin" && pwd)}"
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:$HOME/.elan/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

# 1. Hard static invariants: zero new crates, LOC caps, zero unsafe leakage, zero forbidden tokens
python3 - <<'PY'
import pathlib, re

in_deps = False
normal_non_opt = []
rustls_optional = False
all_deps = set()
for raw_line in pathlib.Path("Cargo.toml").read_text().splitlines():
    line = raw_line.split("#", 1)[0].strip()
    if not line:
        continue
    if line.startswith("["):
        in_deps = (line == "[dependencies]")
        continue
    if in_deps and "=" in line:
        k, v = [p.strip() for p in line.split("=", 1)]
        all_deps.add(k)
        is_opt = bool(re.search(r'\boptional\s*=\s*true\b', v))
        if k == "rustls" and is_opt:
            rustls_optional = True
        if not is_opt:
            normal_non_opt.append(k)

assert len(normal_non_opt) <= 17, f"normal_dependencies={len(normal_non_opt)} > 17: {normal_non_opt}"
for forbidden in ("tokio", "memmap2", "windows-sys", "winapi"):
    assert forbidden not in all_deps, f"forbidden crate {forbidden} in Cargo.toml"
assert rustls_optional, "rustls must remain optional=true"

ffi_loc = len(pathlib.Path("src/slab/ffi.rs").read_text().splitlines())
uffi_loc = len(pathlib.Path("src/slab/usage_ffi.rs").read_text().splitlines())
assert ffi_loc <= 120, f"src/slab/ffi.rs={ffi_loc} > 120"
assert uffi_loc <= 60, f"src/slab/usage_ffi.rs={uffi_loc} > 60"

for p in sorted(pathlib.Path("src/headless").glob("*.rs")):
    loc = len(p.read_text().splitlines())
    assert loc <= 1600, f"{p}={loc} > 1600"

for rel in (
    "src/core/turn_loop.rs",
    "src/core/tools_exec.rs",
    "src/protocols/responses.rs",
    "src/usage_ledger.rs",
    "src/win32.rs",
    "src/core/host_config.rs",
    "src/core/history_hydrate.rs",
    "src/core/telemetry.rs",
    "src/core/bg_tasks.rs",
):
    loc = len(pathlib.Path(rel).read_text().splitlines())
    assert loc <= 1800, f"{rel}={loc} > 1800"

for rel in list(pathlib.Path("src/slab").glob("*.rs")) + [pathlib.Path("src/core/history_hydrate.rs")]:
    for idx, line in enumerate(rel.read_text().splitlines(), 1):
        code = line.split("//", 1)[0]
        assert "ftruncate" not in code, f"forbidden ftruncate call in {rel}:{idx}: {code}"

for rel in (
    "src/usage_ledger.rs",
    "src/win32.rs",
    "src/slab/usage_ffi.rs",
    "src/core/host_config.rs",
    "src/core/history_hydrate.rs",
    "src/core/telemetry.rs",
    "src/core/bg_tasks.rs",
    "src/headless/host_bridge.rs",
    "src/headless/dispatch_host.rs",
    "src/headless/slim.rs",
    "src/headless/session_router.rs",
    "Docs/HEADLESS_PROTOCOL_CONTRACT.md",
    "tests/usage_ledger_interop.rs",
    "tests/win32_and_doctor.rs",
    "tests/headless_configure_attachments.rs",
    "tests/headless_history_compact.rs",
    "tests/headless_telemetry_reasoning.rs",
    "tests/headless_zenwork_bridge.rs",
):
    txt = pathlib.Path(rel).read_text()
    assert not re.search("clau" + "de", txt, re.IGNORECASE), f"forbidden token in {rel}"

print(f"STATIC_INVARIANTS OK: deps={len(normal_non_opt)}<=17, ffi={ffi_loc}L, usage_ffi={uffi_loc}L, 0-ftruncate, all LOC caps & 0-forbidden-token clean")
PY

# 2. G-RUST: fmt, clippy (default + all-features), check_modes, all v6.7 platform gates
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings
python3 tools/check_modes.py

for g in \
  verify/gates/gate_zpp_v67_usage_ledger.sh \
  verify/gates/gate_zpp_v67_windows.sh \
  verify/gates/gate_zpp_v67_cli_doctor.sh \
  verify/gates/gate_zpp_v67_host_config.sh \
  verify/gates/gate_zpp_v67_history_compact.sh \
  verify/gates/gate_zpp_v67_telemetry.sh \
  verify/gates/gate_zpp_v67_host_bridge.sh \
  verify/gates/gate_zpp_v67_headless_bridge.sh; do
  bash "$g"
done

# 3. Full Rust regression matrix
cargo test --all-targets --locked -- --test-threads=1

# 4. Cross-repo Raisin Wave-25 closure & 3-repo synergy blueprints
if [[ -f "${RAISIN_ROOT}/verify/gates/M-029.sh" ]]; then
  bash "${RAISIN_ROOT}/verify/gates/M-029.sh"
fi
if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi

# 5. Canon stack validation (pass B3_FORMAL_VERIFIER=off only if explicitly requested)
bash verify/gates/gate_zpm_v67_canon.sh

echo "PASS: gate_zpm_v67_closure.sh (v6.7 Zenwork #29 + Dual Rust/Raisin Pi-v3 Usage Ledger Certified!)"
