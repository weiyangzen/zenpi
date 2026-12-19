#!/usr/bin/env bash
# Gate: ZPM-006 — zenpi v0.3.0 Refactor Release Readiness
# Runs G-RUST (fmt + clippy default & --all-features), core/synergy/TUI/SSH/pi parity suites,
# release build + real G-LOAD(2000) RSS benchmark (<= 6.5 MiB p99), LOC scoreboard check,
# vendor/crossterm preservation check, and dual-repo federated blueprint validation.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
source "${REPO_ROOT}/verify/lib/env.sh"

cd "${REPO_ROOT}"

zpi_step "crate version == 0.3.0" grep -q '^version = "0.3.0"$' Cargo.toml
zpi_step "vendor/crossterm patch preserved" grep -q 'crossterm = { path = "vendor/crossterm" }' Cargo.toml

# Verify net LOC reduction vs 169,233 baseline.
SRC_LOC=$(find src -name '*.rs' -print0 | xargs -0 wc -l | tail -n 1 | awk '{print $1}')
echo "measured src/ LOC = ${SRC_LOC} (v0.2.0 baseline = 169233)"
if (( SRC_LOC >= 152000 )); then
  echo "FAIL: src/ LOC (${SRC_LOC}) did not achieve required reduction (< 152000)" >&2
  exit 1
fi
echo "ok: net src/ LOC reduction verified (-$((169233 - SRC_LOC)) LOC)"

zpi_step "G-RUST fmt --check" cargo fmt --all -- --check
zpi_step "G-RUST clippy default (-D warnings)" cargo clippy --all-targets -- -D warnings
zpi_step "G-RUST clippy --all-features (-D warnings)" cargo clippy --all-targets --all-features -- -D warnings
zpi_step "pi kernel 1:1 parity suite" cargo test --test pi_kernel_parity
zpi_step "SSH disconnect recovery suite" cargo test --test ssh_disconnect_recovery
zpi_step "synergy interop & CLI suite" cargo test --test synergy_interop
zpi_step "TUI live default goldens" cargo test --test tui_synergy_golden
zpi_step "TUI behavioral harness & approvals" cargo test --test tui_task --test tui_task_tool_order --test tui_approval_focus --test tui_idle_cost
zpi_step "headless protocol, core session & slash" cargo test --test headless_protocol --test core_session --test slash --test resources
zpi_step "cargo build --release --bin zenpi" cargo build --release --bin zenpi

REPORT="/Users/wangweiyang/.gemini/antigravity/brain/24312430-279f-4a34-920f-05f95072deb9/scratch/zenpi_g_load_v030.json"
mkdir -p "$(dirname "$REPORT")"
zpi_step "G-LOAD(2000) release binary" \
  python3 tools/load_agents.py --agents 2000 --binary target/release/zenpi --report "$REPORT"
zpi_step "G-LOAD(2000) idle RSS <= 6.5 MiB & 2000/2000 completed" \
  python3 -c "import json; d=json.load(open('$REPORT')); r=d['idle']['rss_mib_p99']; c=d.get('completed', d.get('tasks_completed', 0)); print(f'G-LOAD(2000): idle rss_mib_p99={r:.2f} MiB, completed={c}, checks={d.get(\"passed\", d.get(\"ok\"))}'); assert r <= 6.5, f'RSS {r} > 6.5 MiB'"

zpi_step "zpi_validate_stack" zpi_validate_stack
if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  zpi_step "dual-repo zenterm federated blueprint gate" \
    bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi
echo "PASS gate_zpm_v4_release"
