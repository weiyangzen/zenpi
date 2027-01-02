#!/usr/bin/env bash
# Gate: ZPM-030 — zenpi v6.9 Zenwork #29 E2E Fixes, Win32/Clippy/CI/Release Hardening & Local Harbor Closure
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.elan/bin:$HOME/.cargo/bin:$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

# 1. Hard static invariants: zero new crates, LOC caps, zero ftruncate, zero .harbor in git, zero forbidden tokens
python3 - <<'PY'
import pathlib, re, subprocess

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

tracked = subprocess.check_output(["git", "ls-files", ".harbor"], text=True).strip()
assert tracked == "", f".harbor must never be tracked in git: {tracked}"

for rel in (
    "blueprints/ZENPI_V6_9_ZENWORK_FIX_RELEASE_SPEC.md",
    "Docs/HEADLESS_PROTOCOL_CONTRACT.md",
    "tests/headless_zenwork_v69_fixes.rs",
    "src/win32.rs",
    "src/headless/host_bridge.rs",
    "src/headless/dispatch_host.rs",
    "verify/gates/gate_zpm_v69_canon.sh",
    "verify/gates/gate_zpp_v69_headless_fixes.sh",
    "verify/gates/gate_zpp_v69_win_ci_release.sh",
    "verify/gates/gate_zpm_v69_closure.sh",
):
    txt = pathlib.Path(rel).read_text()
    assert not re.search("clau" + "de", txt, re.IGNORECASE), f"forbidden token in {rel}"

print(f"v6.9 STATIC_INVARIANTS OK: deps={len(normal_non_opt)}<=17, 0-ftruncate, 0-.harbor, all LOC caps & 0-forbidden-token clean")
PY

# 2. G-RUST & mode boundary checks
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings
python3 tools/check_modes.py

# 3. Pillar gates & prior canon gates
bash verify/gates/gate_zpp_v69_headless_fixes.sh
bash verify/gates/gate_zpp_v69_win_ci_release.sh
bash verify/gates/gate_zpm_v69_canon.sh
bash verify/gates/gate_zpm_v68_canon.sh

# 4. Full Rust regression matrix
cargo test --all-targets --locked -- --test-threads=1

# 5. Release dry-run packaging + SHA-256 + SBOM + zero-credential audit
TMP_DIST="$(mktemp -d)"
trap 'rm -rf "$TMP_DIST"' EXIT
OUT="$TMP_DIST" tools/release.sh
(cd "$TMP_DIST" && shasum -a 256 -c *.sha256)
"$TMP_DIST"/zenpi-*/zenpi --help >/dev/null
tar -tzf "$TMP_DIST"/*.tar.gz | grep -F 'SBOM.cdx.json' >/dev/null
if tar -tzf "$TMP_DIST"/*.tar.gz | grep -Eiq '(auth\.json|\.codex|\.zenpi|fixture|\.env)'; then
  echo "FAIL: forbidden credential/fixture path found in release archive" >&2
  exit 1
fi

echo "PASS: gate_zpm_v69_closure.sh (v6.9 Zenwork #29 E2E fixes, Win32/CI/Release hardening & dry-run archive green)"
