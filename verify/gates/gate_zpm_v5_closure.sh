#!/usr/bin/env bash
# Gate: ZPM-010 — Zenpi v5 Full Occam Teardown, `--solo`, 3-Tier Memory/Blob Offload,
# pi-Parity GPT/Codex & Visual Anti-Slop Final Closure.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# shellcheck source=../lib/env.sh
source "${REPO_ROOT}/verify/lib/env.sh"

cd "${REPO_ROOT}"
export LANG="en_US.UTF-8"
export LC_ALL="en_US.UTF-8"
export SHELL="/bin/sh"
if [[ "$(uname -s)" == "Darwin" && "$(uname -m)" == "arm64" && -d "$HOME/.rustup/toolchains/stable-aarch64-apple-darwin" ]]; then
  export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
  export PATH="$HOME/.cargo/bin:$PATH"
fi

check_v5_static_closure() {
  # 1. Retired modules & symbols hard-deleted.
  for f in src/tui.rs src/layout.rs src/tui/agents.rs BLUEPRINT.md \
           src/net_probe.rs src/cluster.rs src/persona.rs src/diagnostics.rs \
           src/folder_source.rs src/directory_picker.rs; do
    if [[ -e "$f" ]]; then
      echo "retired file still present: $f" >&2
      return 1
    fi
  done

  local hits
  hits="$(grep -rnE '\b(Zone|ZoneModels|ViewMessage|GoalEdit|ViewTurnMode|ViewRejection)\b' src/view_model.rs src/config.rs src/core/ || true)"
  if [[ -n "$hits" ]]; then
    echo "retired Zone/view_model symbol still present:" >&2
    echo "$hits" >&2
    return 1
  fi

  if grep -q 'httpdate' Cargo.toml; then
    echo "httpdate must be removed from Cargo.toml" >&2
    return 1
  fi
  if ! grep -q 'crossterm = { path = "vendor/crossterm" }' Cargo.toml; then
    echo "vendor/crossterm patch must remain preserved" >&2
    return 1
  fi
  if ! grep -q 'remote = \["dep:rcgen", "dep:qrcode", "dep:rustls"\]' Cargo.toml; then
    echo "rustls must be optional under the remote feature" >&2
    return 1
  fi

  # 2. Anti-slop K0 = 0% & solo workbench isolation.
  hits="$(grep -rnE '\b(push_view_json|retint_spans|legacy_subtabs_for|fallback_subtabs)\b' src/tui/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden anti-slop/legacy token in src/tui/:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(grep -rnE 'execute_dashboard_effect\([^)]*,\s*None\s*\)' src/tui/loop_ops.rs || true)"
  if [[ -n "$hits" ]]; then
    echo "execute_dashboard_effect must not pass None bridge:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(grep -rnE 'crate::(tui::(shell|bento|chrome|rail|dashboard|dag|drawer|navigator|workspace|app_workspace|host|loop_ops|files|pty)\b|(remote|project_workspace|worktree|ssh)\b)|1049[hl]|100[0236][hl]|EnterAlternateScreen|EnableMouseCapture' src/tui/solo/ || true)"
  if [[ -n "$hits" ]]; then
    echo "solo workbench/alt-screen isolation violation:" >&2
    echo "$hits" >&2
    return 1
  fi

  # 3. Per-file prod LOC caps + workspace/solo caps.
  python3 - <<'PY'
import os, sys

def prod_loc(path):
    lines = open(path).readlines()
    idx = next((i for i, l in enumerate(lines) if "#[cfg(test)]" in l), len(lines))
    return idx, len(lines)

caps = [
    ("src/core", 1800),
    ("src/headless", 1600),
    ("src/slash", 1800),
    ("src/project_workspace", 1800),
    ("src/worktree", 1800),
    ("src/ssh", 1500),
    ("src/tui/solo", 900),
]
for directory, cap in caps:
    for r, _, fs in os.walk(directory):
        for f in sorted(fs):
            if f.endswith(".rs") and "test" not in f:
                p = os.path.join(r, f)
                pr, tot = prod_loc(p)
                if pr > cap:
                    sys.exit(f"LOC cap exceeded: {p} has {pr} prod LOC (> {cap})")

solo_total = sum(len(open(os.path.join("src/tui/solo", f)).readlines())
                 for f in os.listdir("src/tui/solo") if f.endswith(".rs"))
if solo_total > 1350:
    sys.exit(f"src/tui/solo total LOC exceeded: {solo_total} > 1350")

ws_total = sum(len(open(p).readlines()) for p in (
    "src/tui/workspace.rs", "src/tui/app_workspace.rs", "src/tui/host.rs"
))
if ws_total > 2300:
    sys.exit(f"workspace+app_workspace+host LOC exceeded: {ws_total} > 2300")
print(f"LOC caps clean (solo={solo_total}<=1350, workspace_triad={ws_total}<=2300)")
PY

  # 4. README documents --solo, 3-tier memory/MediaBlobStore, and GPT/Codex parity.
  grep -q '\-\-solo' README.md && grep -q 'MediaBlobStore' README.md && grep -q 'Responses' README.md
}

zpi_step "v5 static teardown, anti-slop, isolation & LOC guards" check_v5_static_closure

# Full G-RUST (fmt + clippy + test default and --all-features).
zpi_step "G-RUST fmt --check" cargo fmt --all -- --check
zpi_step "G-RUST clippy default (-D warnings)" cargo clippy --all-targets -- -D warnings
zpi_step "G-RUST clippy --all-features (-D warnings)" cargo clippy --all-targets --all-features -- -D warnings
zpi_step "G-RUST full test suite (default, --test-threads=1)" \
  cargo test --all-targets -- --test-threads=1
if [[ -n "${ANDROID_HOME:-}" || -n "${ZENPI_ANDROID_INTEROP_CLASSPATH:-}" || -f "${REPO_ROOT}/android/local.properties" ]]; then
  zpi_step "G-RUST full test suite (--all-features, --test-threads=1)" \
    cargo test --all-targets --all-features -- --test-threads=1
else
  zpi_step "G-RUST full test suite (--all-features, no host ANDROID_HOME, --test-threads=1)" \
    cargo test --all-targets --all-features -- --test-threads=1 --skip production_serve_and_kotlin_client_pair_prompt_stream_approve_disconnect_replay
fi

# Runtime / size / near-cap 240 MiB journal / Darwin render benchmark gate.
BENCH_REPORT="${ZENPI_V5_BENCH_REPORT:-/tmp/zenpi_bench_v050.json}"
BENCH_EVIDENCE_DIR="$(dirname "$BENCH_REPORT")/startup-evidence-$$-$(date +%s)"
mkdir -p "$(dirname "$BENCH_REPORT")"
zpi_step "bench_runtime.py --samples 3 --near-cap" \
  python3 tools/bench_runtime.py --samples 3 --near-cap \
    --startup-evidence-dir "$BENCH_EVIDENCE_DIR" \
    --output "$BENCH_REPORT"

zpi_step "verify v5 bench_runtime ceilings (deps<=17, 240MiB RSS<=340MiB, render, binary)" \
  python3 - "$BENCH_REPORT" <<'PY'
import json, os, sys, platform
d = json.load(open(sys.argv[1]))
deps = d["dependencies"]["normal_count"]
bin_bytes = d["release_binary_bytes"]
render_us = d["runtime_probe"]["per_operation_us"]["render"]
near_rss = d["near_cap_journal"]["process_peak_rss_bytes"]
near_ms = d["near_cap_journal"]["elapsed_ms"]
is_darwin = platform.system() == "Darwin"
render_cap = float(os.environ.get("ZENPI_V5_RENDER_CAP_US", "400.0" if is_darwin else "2500.0"))
bin_cap = int(5.75 * 1024 * 1024) if is_darwin else 10 * 1024 * 1024
near_cap = 340 * 1024 * 1024
print(
    f"v5 bench: deps={deps} (<=17), bin={bin_bytes/1048576:.2f} MiB (<={bin_cap/1048576:.2f}), "
    f"render={render_us:.2f} us/frame (<={render_cap}), "
    f"240MiB_rss={near_rss/1048576:.2f} MiB (<=340.00), open={near_ms:.1f} ms"
)
assert d["ok"] is True, f"bench_runtime.py did not pass: gates={d.get('gates')}"
assert deps <= 17, f"direct normal deps {deps} > 17"
assert near_rss <= near_cap, f"240 MiB journal peak RSS {near_rss/1048576:.2f} MiB > 340 MiB"
assert render_us <= render_cap, f"render {render_us:.2f} us/frame > {render_cap}"
assert bin_bytes <= bin_cap, f"release binary {bin_bytes/1048576:.2f} MiB > {bin_cap/1048576:.2f} MiB"
PY

# Real G-LOAD(2000) idle & post-task RSS gate.
LOAD_REPORT="${ZENPI_V5_LOAD_REPORT:-/tmp/zenpi_g_load_v050.json}"
mkdir -p "$(dirname "$LOAD_REPORT")"
LOAD_ARGS=(--agents 2000 --binary target/release/zenpi --report "$LOAD_REPORT")
if [[ -n "${ZENPI_LOAD_RAMP:-}" ]]; then
  LOAD_ARGS+=(--ramp "$ZENPI_LOAD_RAMP")
fi
if [[ -n "${ZENPI_LOAD_OVERHEAD_MS:-}" ]]; then
  LOAD_ARGS+=(--round-overhead-budget-ms "$ZENPI_LOAD_OVERHEAD_MS")
fi
zpi_step "G-LOAD(2000) release binary" \
  python3 tools/load_agents.py "${LOAD_ARGS[@]}"
zpi_step "verify G-LOAD(2000) idle<=5.50 MiB, after<=7.50 MiB, pass==true" \
  python3 - "$LOAD_REPORT" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
idle = d["idle"]["rss_mib_p99"]
after = d["after"]["rss_mib_p99"]
succ = d["tasks"]["succeeded"]
passed = d["pass"]
print(f"G-LOAD(2000): idle_p99={idle:.2f} MiB (<=5.50), after_p99={after:.2f} MiB (<=7.50), succeeded={succ}/2000, pass={passed}")
assert passed is True and succ == 2000, f"G-LOAD failed: pass={passed}, succ={succ}"
assert idle <= 5.50, f"idle rss_mib_p99 {idle:.2f} > 5.50 MiB"
assert after <= 7.50, f"after rss_mib_p99 {after:.2f} > 7.50 MiB"
PY

# Dual-repo b3ehive v3.3 stack, boundaries, Gantt --check & zenterm federation.
zpi_validate_stack
zpi_step "b3ehive render_stack_gantt --check" \
  python3 "$B3_SCRIPTS/render_stack_gantt.py" --repo-root "$ZPI_ROOT" --check blueprints/blueprint_stack.json
if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  zpi_step "dual-repo zenterm federated blueprint gate" \
    bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi

zpi_ok "gate_zpm_v5_closure PASSED"
