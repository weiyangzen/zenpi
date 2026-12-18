#!/usr/bin/env bash
# ZPM-001 Canon Gate: verify v3 Synergy Addendum, pinned refs, crossterm patch,
# b3ehive strict-budget stack/boundary validation, and G-LOAD(2000) baseline.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

V2_BP="Docs/Zenpi_Execution_Blueprint_v2.md"
CARGO_TOML="Cargo.toml"
GLOAD_JSON="Docs/quality/load/g-load-2000.json"
EXPECTED_PI_SHA="bbb61e34a"

# (1) Docs/Zenpi_Execution_Blueprint_v2.md v3 Synergy Addendum & §7.1 unfreeze recorded
check_v2_addendum() {
  [[ -f "$V2_BP" ]] || { echo "missing $V2_BP"; return 1; }
  grep -Fq "## v3 Synergy Addendum (Unfreezing §7.1)" "$V2_BP" || { echo "missing v3 Synergy Addendum heading"; return 1; }
  grep -Fq "blueprints/ZENPI_V3_SYNERGY_SPEC.md" "$V2_BP" || { echo "missing ZENPI_V3_SYNERGY_SPEC.md ref"; return 1; }
  grep -Fq "blueprints/blueprint_stack.json" "$V2_BP" || { echo "missing blueprint_stack.json ref"; return 1; }
  grep -Fq "../zenterm/blueprints/00_Master_Blueprint.md#MST-020" "$V2_BP" || { echo "missing MST-020 ref"; return 1; }
  grep -Fq "$EXPECTED_PI_SHA" "$V2_BP" || { echo "missing pinned pi SHA $EXPECTED_PI_SHA"; return 1; }
  grep -Fq "BentoBox" "$V2_BP" && grep -Fq "Worktree" "$V2_BP" && grep -Fq "PTY Shell" "$V2_BP" || {
    echo "missing unfrozen §7.1 module list"
    return 1
  }
  python3 tools/validate_blueprint_v2.py
}
zpi_step "v2 blueprint v3 Synergy Addendum & §7.1 unfreeze" check_v2_addendum

# (2) ../pi-mono (and ../pi-agent if present) pinned SHA == bbb61e34a
check_pi_sha() {
  local checked=0
  local repo
  for repo in "../pi-mono" "../pi-agent"; do
    if [[ -d "$repo/.git" || -f "$repo/.git" ]]; then
      local sha
      sha="$(git -C "$repo" rev-parse --short=9 HEAD)"
      if [[ "$sha" != "$EXPECTED_PI_SHA" ]]; then
        echo "$repo HEAD is $sha (expected $EXPECTED_PI_SHA)"
        return 1
      fi
      echo "$repo @ $sha"
      checked=1
    else
      echo "$repo not present (skipped)"
    fi
  done
  [[ "$checked" -eq 1 || ! -e "../pi-mono" ]]
}
zpi_step "pinned pi reference SHA ($EXPECTED_PI_SHA)" check_pi_sha

# (3) vendor/crossterm patch intact in Cargo.toml
check_crossterm_patch() {
  [[ -f "$CARGO_TOML" ]] || { echo "missing $CARGO_TOML"; return 1; }
  grep -Fq "[patch.crates-io]" "$CARGO_TOML" || { echo "missing [patch.crates-io]"; return 1; }
  grep -Fq 'crossterm = { path = "vendor/crossterm" }' "$CARGO_TOML" || {
    echo "missing vendor/crossterm patch entry in Cargo.toml"
    return 1
  }
  [[ -d "vendor/crossterm" && -f "vendor/crossterm/Cargo.toml" ]] || {
    echo "missing vendor/crossterm directory"
    return 1
  }
}
zpi_step "vendor/crossterm patch intact" check_crossterm_patch

# (4) validate_blueprint_stack.py stack & boundaries (--strict-budget)
zpi_validate_stack

# (5) G-LOAD(2000) baseline doc exists and passes idle RSS ceiling
check_gload_baseline() {
  [[ -f "$GLOAD_JSON" ]] || { echo "missing $GLOAD_JSON"; return 1; }
  python3 - "$GLOAD_JSON" <<'PY'
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as fh:
    data = json.load(fh)
assert data.get("pass") is True, f"g-load pass != True: {data.get('pass')}"
assert data.get("agents") == 2000, f"agents != 2000: {data.get('agents')}"
rss = data["idle"]["rss_mib_p99"]
assert isinstance(rss, (int, float)) and rss <= 6.5, f"idle rss_mib_p99={rss} > 6.5"
print(f"g-load-2000 baseline ok: idle rss_mib_p99={rss}")
PY
}
zpi_step "G-LOAD(2000) baseline doc present and valid" check_gload_baseline

zpi_ok "gate_zpm_canon PASSED"
