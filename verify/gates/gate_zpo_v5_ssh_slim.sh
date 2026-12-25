#!/usr/bin/env bash
# Gate: ZPO-005 — Slim src/ssh/ Dead Wrappers & Relocate Inline Tests While Preserving 100% SSH Recovery & Interop
set -euo pipefail
. "$(dirname "$0")/../lib/env.sh"

# 1. Relocated unit test suite exists
test -f tests/ssh_unit_relocated.rs || zpi_fail "tests/ssh_unit_relocated.rs missing"

# 2. LOC budget: total src/ssh/ <= 5200 LOC and max prod LOC/file <= 1500
check_ssh_loc_budget() {
  python3 - <<'PY'
import pathlib, sys

ssh_dir = pathlib.Path("src/ssh")
files = sorted(ssh_dir.glob("*.rs"))
if not files:
    print("no .rs files found under src/ssh/", file=sys.stderr)
    sys.exit(1)

total_loc = 0
errors = []
for path in files:
    lines = path.read_text(encoding="utf-8").splitlines()
    loc = len(lines)
    total_loc += loc
    prod_loc = loc
    for idx, line in enumerate(lines):
        if line.strip() == "#[cfg(test)]":
            prod_loc = idx
            break
    print(f"{path.as_posix()}: total={loc}, prod={prod_loc}")
    if prod_loc > 1500:
        errors.append(f"{path.as_posix()} prod LOC {prod_loc} > 1500")

print(f"src/ssh/ total LOC = {total_loc} (limit <= 5200)")
if total_loc > 5200:
    errors.append(f"src/ssh/ total LOC {total_loc} > 5200")

if errors:
    for err in errors:
        print(f"ERROR: {err}", file=sys.stderr)
    sys.exit(1)
PY
}
zpi_step "LOC budget: src/ssh/ total <= 5200 and max prod LOC/file <= 1500" check_ssh_loc_budget

# 3. Static security & leaf boundary checks
check_security_and_boundaries() {
  grep -Fq '#![forbid(unsafe_code)]' src/ssh/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/ssh/mod.rs" >&2
    return 1
  }
  grep -Fq 'ring::hmac' src/ssh/known_hosts.rs || {
    echo "missing ring::hmac TOFU/known_hosts verification in src/ssh/known_hosts.rs" >&2
    return 1
  }
  local hits
  hits="$(grep -rnE '\bunsafe[[:space:]]*(\{|fn\b|impl\b|trait\b|extern\b)' src/ssh/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden unsafe construct in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(grep -rnE 'StrictHostKeyChecking[[:space:]]*=[[:space:]]*no|UserKnownHostsFile[[:space:]]*=[[:space:]]*/dev/null' src/ssh/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden disabled host-key checking in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(grep -rnE 'crate::tui|src/tui' src/ssh/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden sibling-leaf token in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  echo "src/ssh/ security & boundary checks clean"
}
zpi_step "static security & zero sibling-leaf refs in src/ssh/" check_security_and_boundaries

# 4. Formatting, Clippy, SSH unit/recovery/interop tests, and b3ehive validation
zpi_step "cargo fmt --check" cargo fmt --all -- --check
zpi_step "cargo clippy (default)" cargo clippy --all-targets -- -D warnings
zpi_step "unit tests: ssh" cargo test --lib ssh
zpi_step "integration tests: ssh_disconnect_recovery, synergy_interop, ssh_unit_relocated" cargo test \
  --test ssh_disconnect_recovery --test synergy_interop --test ssh_unit_relocated
zpi_validate_stack
zpi_ok "gate_zpo_v5_ssh_slim.sh PASS"
