#!/usr/bin/env bash
# Gate: ZPO-006 — SSH Workspace L1/L2 Profile Reconnect Non-Escalation Guard &
# Remote Headless LF-JSONL `/btw` Routing
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib/env.sh
source "$SCRIPT_DIR/../lib/env.sh"

cd "$ZPI_ROOT"

# 1. Static leaf isolation, unsafe-forbid, zero host-key bypass, and zero local mmap in remote /btw
check_zpo_v6_guards() {
  grep -Fq '#![forbid(unsafe_code)]' src/ssh/mod.rs || {
    echo "missing #![forbid(unsafe_code)] in src/ssh/mod.rs" >&2
    return 1
  }
  local hits
  hits="$(grep -rnE '\bunsafe[[:space:]]*(\{|fn\b|impl\b|trait\b|extern\b)' src/ssh/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden unsafe construct in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(grep -rnE '\b(crate|zenpi)::tui\b|src/tui' src/ssh/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden sibling-leaf tui import in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(grep -rnE 'StrictHostKeyChecking[[:space:]]*=[[:space:]]*no|UserKnownHostsFile[[:space:]]*=[[:space:]]*/dev/null' src/ssh/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden disabled host-key checking in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(python3 - <<'PY'
import pathlib, re
pat = re.compile(r'\b(crate::slab|zenpi::slab|MmapSegment|LineageReader|LineageWriter|libc::mmap)\b')
for rs in sorted(pathlib.Path("src/ssh").rglob("*.rs")):
    for i, line in enumerate(rs.read_text(encoding="utf-8").splitlines(), 1):
        code = line.split("//", 1)[0]
        if pat.search(code):
            print(f"{rs}:{i}: {code.strip()}")
PY
)"
  if [[ -n "$hits" ]]; then
    echo "forbidden local mmap / slab call in src/ssh/:" >&2
    echo "$hits" >&2
    return 1
  fi
  for sym in reconcile_recovered_profile validate_recovery_snapshot_secret_free serialize_recovery_snapshot_safe; do
    grep -Fq "$sym" src/ssh/recovery.rs || {
      echo "missing required symbol $sym in src/ssh/recovery.rs" >&2
      return 1
    }
  done
  for sym in RemoteBtwRequest RemoteBtwCancel build_remote_btw_dispatch dispatch_remote_btw cancel_remote_btw; do
    grep -Fq "$sym" src/ssh/transport.rs || {
      echo "missing required symbol $sym in src/ssh/transport.rs" >&2
      return 1
    }
  done
  echo "ZPO-006 static isolation, zero-unsafe, zero-mmap & symbol checks clean"
}
zpi_step "ZPO-006 static boundary, zero-tui, zero-unsafe & zero-mmap checks" check_zpo_v6_guards

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "ZPO-006 integration tests: ssh_v6_profile_btw" \
  cargo test --test ssh_v6_profile_btw -- --test-threads=1

zpi_step "ZPO-006 regression tests: ssh_disconnect_recovery" \
  cargo test --test ssh_disconnect_recovery -- --test-threads=1

zpi_validate_stack

zpi_ok "gate_zpo_v6_ssh_btw.sh PASS"
