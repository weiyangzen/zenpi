#!/usr/bin/env bash
# Gate: ZPM-008 — Linge 4-PR (#14/#16/#17/#19) Occam Integration Final Closure
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
source "${REPO_ROOT}/verify/lib/env.sh"

cd "${REPO_ROOT}"

# 1. Verify PR #17 sandbox & /trajectory docs in README.md + vendor/crossterm preserved.
zpi_step "README documents atomic sibling temp file & /trajectory" \
  bash -c "grep -q 'zenpi-<pid>-<counter>' README.md && grep -q '/trajectory' README.md"
zpi_step "vendor/crossterm patch preserved" grep -q 'crossterm = { path = "vendor/crossterm" }' Cargo.toml
zpi_step "legacy monolith & retired modules remain absent" \
  bash -c 'for f in src/tui.rs src/layout.rs src/tui/agents.rs BLUEPRINT.md src/net_probe.rs src/cluster.rs src/persona.rs src/diagnostics.rs; do test ! -e "$f"; done'

# 2. Full G-RUST (fmt + clippy default & --all-features).
zpi_step "G-RUST fmt --check" cargo fmt --all -- --check
zpi_step "G-RUST clippy default (-D warnings)" cargo clippy --all-targets -- -D warnings
zpi_step "G-RUST clippy --all-features (-D warnings)" cargo clippy --all-targets --all-features -- -D warnings

# 3. Full PR #14/#16/#17/#19 + Core + TUI + SSH + Synergy + Remote regression suites.
zpi_step "PR #16/#17/#19 core, compaction, tools & trajectory suites" \
  cargo test --test stage1_tool_output --test tools --test headless_wal_compaction --test headless_protocol --test slash --test dag --test dag_idle_cost --test view_model
zpi_step "PR #19 v4 TUI trajectory, approvals, agents & golden suites" \
  cargo test --test tui_trajectory --test tui_approval_focus --test tui_agents --test tui_synergy_golden --test tui_task --test tui_task_tool_order --test tui_idle_cost --test tui_composer --test tui_command_palette --test tui_project_workspace --test tui_transcript_ux
zpi_step "serialized TUI interaction suite" cargo test --test tui_interaction -- --test-threads=1
zpi_step "pi parity, SSH recovery & synergy interop suites" \
  cargo test --test pi_kernel_parity --test ssh_disconnect_recovery --test synergy_interop
zpi_step "remote feature suites" \
  cargo test --features remote --test remote_auth --test remote_workspace --test remote_parity

# 4. Release binary & real G-LOAD(2000) RSS non-regression check.
zpi_step "cargo build --release --bin zenpi" cargo build --release --bin zenpi
REPORT="/Users/wangweiyang/.gemini/antigravity/brain/24312430-279f-4a34-920f-05f95072deb9/scratch/zenpi_g_load_v030_prs.json"
mkdir -p "$(dirname "$REPORT")"
zpi_step "G-LOAD(2000) release binary" \
  python3 tools/load_agents.py --agents 2000 --binary target/release/zenpi --report "$REPORT"
zpi_step "G-LOAD(2000) idle RSS <= 6.5 MiB & pass == true" \
  python3 -c "import json; d=json.load(open('$REPORT')); r=d['idle']['rss_mib_p99']; s=d['tasks']['succeeded']; p=d['pass']; print(f'G-LOAD(2000): idle rss_mib_p99={r:.2f} MiB, succeeded={s}/2000, pass={p}'); assert p is True and s == 2000 and r <= 6.5, f'G-LOAD failed: r={r}, s={s}, p={p}'"

# 5. Dual-repo b3ehive v3.3 stack & boundary validation.
zpi_step "zpi_validate_stack" zpi_validate_stack
if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  zpi_step "dual-repo zenterm federated blueprint gate" \
    bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi
echo "PASS gate_zpm_v4_pr_closure"
