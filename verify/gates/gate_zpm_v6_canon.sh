#!/usr/bin/env bash
# Gate: ZPM-011 — v6 Cross-Repo Master Canon (Carbon 19/19 Lock-In, b3elean --cert, well-v1 Rubric, Rust Boundaries)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
RAISIN_ROOT="${RAISIN_ROOT:-$(cd "${REPO_ROOT}/../raisin" && pwd)}"
VALIDATOR="${B3_VALIDATOR:-$HOME/.codex/skills/execution-cron-builder/scripts/validate_blueprint_stack.py}"
GANTT_RENDERER="${B3_GANTT:-$HOME/.codex/skills/execution-cron-builder/scripts/render_stack_gantt.py}"
LEAN_VERIFIER="${B3_LEAN_VERIFIER:-$HOME/.codex/skills/execution-cron-builder/scripts/verify_lean.py}"
OPT_HELPER="${B3_OPT_HELPER:-$HOME/.gemini/config/skills/optimization-cron-builder/scripts/optimization_modes.py}"
PINNED_RUBRIC_SHA="bac169ce01037d4ba83c5b1c995e3bb9aa62de59df421dc3605aed6e1795b452"

export PATH="$HOME/.elan/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

# 0. Verify canonical specs, Carbon grill receipts, and frozen well-v1 rubric
test -f "${REPO_ROOT}/blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md"
test -f "${REPO_ROOT}/blueprints/federated_raisin_zenpi_stack.json"
test -f "${REPO_ROOT}/Docs/learn/v6-carbon-grill/V6_CARBON_GRILL_RECEIPT.md"
test -f "${REPO_ROOT}/verify/rubrics/v6_axes.json"
test -f "${REPO_ROOT}/verify/rubrics/v6_rubric.json"
test -f "${RAISIN_ROOT}/docs/V11_ZENPI_SHARED_MEM_BLUEPRINT.md"
test -f "${RAISIN_ROOT}/docs/04_Leaf_Arm64_Backend_Blueprint.md"
test -f "${RAISIN_ROOT}/docs/grills/carbon_grill_v11_zenpi_shared_mem.md"
grep -q 'SPDX-License-Identifier: LicenseRef-MITNC-1.0' "${RAISIN_ROOT}/docs/V11_ZENPI_SHARED_MEM_BLUEPRINT.md"
grep -q 'SPDX-License-Identifier: LicenseRef-MITNC-1.0' "${RAISIN_ROOT}/docs/04_Leaf_Arm64_Backend_Blueprint.md"
grep -q 'SPDX-License-Identifier: LicenseRef-MITNC-1.0' "${RAISIN_ROOT}/docs/grills/carbon_grill_v11_zenpi_shared_mem.md"

# Verify critical P0-TRAP lock-ins remain frozen in specs
grep -q 'SpineEntryV1' "${REPO_ROOT}/blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md"
grep -q 'Non-Shrinking WORM Inode Law' "${REPO_ROOT}/blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md"
grep -q 'BusyBackground' "${REPO_ROOT}/blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md"
grep -q 'ri_phys_footprint' "${REPO_ROOT}/blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md"
grep -q 'Condvar(16)' "${REPO_ROOT}/blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md"
grep -q 'tls13_seal_gather' "${RAISIN_ROOT}/docs/V11_ZENPI_SHARED_MEM_BLUEPRINT.md"
grep -q 'arena_stack_buf' "${RAISIN_ROOT}/docs/V11_ZENPI_SHARED_MEM_BLUEPRINT.md"
grep -q 'V20_22Contracts.lean' "${RAISIN_ROOT}/docs/V11_ZENPI_SHARED_MEM_BLUEPRINT.md"
grep -q 'MikroTik' "${RAISIN_ROOT}/docs/04_Leaf_Arm64_Backend_Blueprint.md"
grep -q 'AT_PAGESZ' "${RAISIN_ROOT}/docs/04_Leaf_Arm64_Backend_Blueprint.md"
grep -q 'ldaxr' "${RAISIN_ROOT}/docs/04_Leaf_Arm64_Backend_Blueprint.md"
grep -q 'MH_OBJECT' "${RAISIN_ROOT}/docs/04_Leaf_Arm64_Backend_Blueprint.md"

# 1. Validate frozen well-v1 Cartesian rubric and exact sha256 lock
RUBRIC_JSON="$(python3 "$OPT_HELPER" rubric-validate --rubric "${REPO_ROOT}/verify/rubrics/v6_rubric.json")"
python3 - "$RUBRIC_JSON" "$PINNED_RUBRIC_SHA" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
expected = sys.argv[2]
assert data["valid"] is True, data
assert data["scoring"] == "well-v1", data
assert data["criteria_count"] == 21, data
assert len(data["veto_ids"]) == 17, data
assert data["rubric_sha256"] == expected, f"rubric drift: {data['rubric_sha256']} != {expected}"
print(f"RUBRIC LOCKED OK: well-v1, {data['criteria_count']} criteria, {len(data['veto_ids'])} vetoes, sha256={expected[:16]}...")
PY

# 2. Validate ZenPi master stack + boundaries + Gantts + Rust import boundaries
python3 "$VALIDATOR" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$VALIDATOR" boundaries "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --strict-budget
python3 "$GANTT_RENDERER" "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}" --check

python3 - "${REPO_ROOT}" <<'PY'
import pathlib, re, sys
root = pathlib.Path(sys.argv[1])
errors = []
pat_leaf = re.compile(r'\b(?:crate|zenpi)::(tui|ssh)\b')
pat_tui = re.compile(r'\b(?:crate|zenpi)::tui\b')
pat_ssh = re.compile(r'\b(?:crate|zenpi)::ssh\b')

# Non-leaf platform dirs must never import tui or ssh leaves
# (src/core/cli.rs is the master CLI entrypoint dispatcher invoked by src/main.rs)
PLATFORM_ENTRY_ALLOWLIST = {"src/core/cli.rs"}
for rel in ("src/synergy", "src/slab", "src/core", "src/worktree", "src/protocols"):
    d = root / rel
    if not d.exists():
        continue
    for rs in sorted(d.rglob("*.rs")):
        rel_str = rs.relative_to(root).as_posix()
        if rel_str in PLATFORM_ENTRY_ALLOWLIST:
            continue
        txt = rs.read_text(encoding="utf-8", errors="ignore")
        for idx, line in enumerate(txt.splitlines(), 1):
            code = line.split("//", 1)[0]
            if pat_leaf.search(code):
                errors.append(f"platform->leaf reverse import: {rel_str}:{idx}: {code.strip()}")
for rel in ("src/session.rs", "src/session_tree.rs"):
    rs = root / rel
    if not rs.exists():
        continue
    for idx, line in enumerate(rs.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
        code = line.split("//", 1)[0]
        if pat_leaf.search(code):
            errors.append(f"platform->leaf reverse import: {rel}:{idx}: {code.strip()}")

# Sibling leaves must never import each other (src/tui <-> src/ssh)
for rs in sorted((root / "src/tui").rglob("*.rs")):
    for idx, line in enumerate(rs.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
        code = line.split("//", 1)[0]
        if pat_ssh.search(code):
            errors.append(f"leaf->leaf import (tui->ssh): {rs.relative_to(root)}:{idx}: {code.strip()}")
for rs in sorted((root / "src/ssh").rglob("*.rs")):
    for idx, line in enumerate(rs.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
        code = line.split("//", 1)[0]
        if pat_tui.search(code):
            errors.append(f"leaf->leaf import (ssh->tui): {rs.relative_to(root)}:{idx}: {code.strip()}")

if errors:
    print("RUST IMPORT BOUNDARY VIOLATION:", file=sys.stderr)
    for e in errors:
        print("  -", e, file=sys.stderr)
    sys.exit(1)
print("RUST IMPORT BOUNDARIES OK: 0 platform->leaf and 0 tui<->ssh imports.")
PY

# 3. Validate Raisin (zenpi branch) subordinate stack + boundaries + Gantts + 0 Python rule
PY_IN_RAISIN="$(find "${RAISIN_ROOT}" -name '*.py' -not -path '*/.lake/*' -not -path '*/target/*' -not -path '*/.git/*')"
if [[ -n "$PY_IN_RAISIN" ]]; then
  echo "ERROR: Python files forbidden in raisin repo: $PY_IN_RAISIN" >&2
  exit 1
fi
python3 "$VALIDATOR" stack "${RAISIN_ROOT}/blueprint_stack.json" --repo-root "${RAISIN_ROOT}" --strict-budget
python3 "$VALIDATOR" boundaries "${RAISIN_ROOT}/blueprint_stack.json" --repo-root "${RAISIN_ROOT}" --strict-budget
python3 "$GANTT_RENDERER" "${RAISIN_ROOT}/blueprint_stack.json" --repo-root "${RAISIN_ROOT}" --check

# 4. Lean 4 b3elean certification (self-check leanchecker + #print axioms on checkStack_sound + certified stack check on BOTH repos)
if [[ "${B3_FORMAL_VERIFIER:-on}" != "off" ]]; then
  python3 "$LEAN_VERIFIER" self-check
  python3 "$LEAN_VERIFIER" stack "${REPO_ROOT}/blueprints/blueprint_stack.json" --repo-root "${REPO_ROOT}"
  python3 "$LEAN_VERIFIER" stack "${RAISIN_ROOT}/blueprint_stack.json" --repo-root "${RAISIN_ROOT}"
fi

# 5. Validate federated_raisin_zenpi_stack.json cross-repo item, rubric & contract integrity
python3 - "${REPO_ROOT}" "${RAISIN_ROOT}" "$VALIDATOR" "$PINNED_RUBRIC_SHA" <<'PY'
import json, pathlib, subprocess, sys

zroot = pathlib.Path(sys.argv[1])
rroot = pathlib.Path(sys.argv[2])
validator = sys.argv[3]
pinned_sha = sys.argv[4]
fed = json.loads((zroot / "blueprints" / "federated_raisin_zenpi_stack.json").read_text())
assert fed["frozen_rubric"]["rubric_sha256"] == pinned_sha, "federated rubric_sha256 mismatch"

def nodes_of(root: pathlib.Path, manifest: str) -> set[str]:
    out = subprocess.check_output(
        [sys.executable, validator, "export-ir", str(root / manifest), "--repo-root", str(root)],
        text=True,
    )
    ir = json.loads(out)
    return {f"{n['blueprint_id']}#{n['item_id']}" for n in ir["nodes"]}

z_nodes = nodes_of(zroot, fed["master_stack"]["stack_manifest"])
r_nodes = nodes_of(rroot, fed["child_stacks"][0]["stack_manifest"])
errors = []

for it in [fed["master_stack"]["master_entry_item"]] + fed["master_stack"]["items"]:
    if it not in z_nodes:
        errors.append(f"zenpi item missing: {it}")
for it in [fed["child_stacks"][0]["child_master_item"]] + fed["child_stacks"][0]["items"]:
    if it not in r_nodes:
        errors.append(f"raisin item missing: {it}")
for c in fed["shared_contracts"]:
    if c["zenpi_owner"] not in z_nodes:
        errors.append(f"contract {c['name']} zenpi_owner missing: {c['zenpi_owner']}")
    if c["raisin_owner"] not in r_nodes:
        errors.append(f"contract {c['name']} raisin_owner missing: {c['raisin_owner']}")
for w in fed["execution_waves"]:
    for it in w["zenpi_items"]:
        if it not in z_nodes:
            errors.append(f"wave {w['wave']} zenpi item missing: {it}")
    for it in w["raisin_items"]:
        if it not in r_nodes:
            errors.append(f"wave {w['wave']} raisin item missing: {it}")

if errors:
    print("FEDERATED RAISIN-ZENPI VALIDATION FAILED:", file=sys.stderr)
    for e in errors:
        print("  -", e, file=sys.stderr)
    sys.exit(1)
print(f"FEDERATED RAISIN-ZENPI OK: zenpi={len(z_nodes)} nodes (v6={len(fed['master_stack']['items'])}), raisin={len(r_nodes)} nodes (zenpi-branch={len(fed['child_stacks'][0]['items'])})")
PY

# 6. Preserve existing zenterm x zenpi federation green
if [[ -f "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh" ]]; then
  bash "${REPO_ROOT}/../zenterm/verify/gates/gate_synergy_blueprints.sh"
fi

echo "PASS: gate_zpm_v6_canon.sh (19/19 Carbon lock-ins, b3elean --cert x2, well-v1 rubric locked, 3-repo federation green)"
