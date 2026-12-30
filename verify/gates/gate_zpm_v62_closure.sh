#!/usr/bin/env bash
# Gate: ZPM-016 — v6.2 GPT Responses Resilience Final Closure
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.elan/bin:$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

# 1. Static dependency, LOC & zero-tracked-harbor invariants
python3 - <<'PY'
import pathlib, subprocess

toml = pathlib.Path("Cargo.toml").read_text()
sec = None
normal = []
all_deps = []
for raw in toml.splitlines():
    line = raw.strip()
    if line.startswith("["):
        sec = line.strip("[]").strip()
        continue
    if "=" in line and not line.startswith("#") and sec in ("dependencies", "dev-dependencies"):
        name, val = [x.strip() for x in line.split("=", 1)]
        all_deps.append(name)
        if sec == "dependencies" and "optional = true" not in val:
            normal.append(name)

assert len(normal) <= 17, f"normal_dependencies {len(normal)} > 17: {normal}"
assert "tokio" not in all_deps, "tokio is forbidden in zenpi"
assert "memmap2" not in all_deps, "memmap2 is forbidden in zenpi"

for rel in (
    "src/protocols/responses.rs",
    "src/providers/registry.rs",
):
    lines = len(pathlib.Path(rel).read_text().splitlines())
    assert lines <= 1800, f"{rel} exceeds 1800 LOC: {lines}"

tracked = subprocess.check_output(["git", "ls-files", ".harbor"], text=True).strip()
assert tracked == "", f".harbor must never be tracked in git: {tracked}"

print(f"v6.2 static invariants OK: normal_deps={len(normal)}<=17, 0 tokio, responses.rs<=1800 LOC, 0 .harbor in git")
PY

# 2. Full G-RUST (fmt + clippy default & --all-features + full test suite)
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets -- --test-threads=1

# 3. Platform gate (Issue #25)
bash verify/gates/gate_zpp_v62_gpt_responses.sh

# 4. Canon, b3elean, Gantts & cross-repo federation gates
bash verify/gates/gate_zpm_v62_canon.sh
bash verify/gates/gate_zpm_v61_canon.sh

echo "PASS: gate_zpm_v62_closure.sh (v6.2 Issue #25 + b3ehive v3.5 closure green)"
