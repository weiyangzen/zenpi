#!/usr/bin/env bash
# Gate: ZPP-011 — In-Place Monolith Decomposition (<= 1,800 prod LOC/file),
# Lazy 4 MiB Active Own-Session Queues, MediaBlobStore Attachment Wiring,
# WAL Coalescing & Typed Slash Human Card Formatters
set -euo pipefail
. "$(dirname "$0")/../lib/env.sh"

for old in \
  src/core.rs \
  src/headless.rs \
  src/slash.rs \
  src/slash_actions.rs \
  src/project_workspace.rs \
  src/worktree/worktree_host.rs; do
  [[ ! -e "$old" ]] || zpi_fail "legacy monolith still exists: $old"
done

zpi_step "prod LOC <= 1800 across decomposed modules" python3 - <<'PY'
import os, re, sys

roots = [
    "src/core",
    "src/headless",
    "src/slash",
    "src/project_workspace",
    "src/worktree",
]
limit = 1800
failures = []
checked = 0
for root in roots:
    if not os.path.isdir(root):
        failures.append(f"missing directory: {root}")
        continue
    for dirpath, _, filenames in os.walk(root):
        for name in sorted(filenames):
            if not name.endswith(".rs"):
                continue
            path = os.path.join(dirpath, name)
            with open(path, encoding="utf-8") as fh:
                lines = fh.readlines()
            prod = len(lines)
            for idx, line in enumerate(lines, 1):
                if re.match(r"^\s*#!\[cfg\((?:all\()?\s*test\b", line):
                    prod = 0
                    break
                if re.match(r"^\s*#\[cfg\((?:all\()?\s*test\b", line):
                    prod = idx - 1
                    break
            checked += 1
            if prod > limit:
                failures.append(f"{path}: {prod} prod LOC > {limit}")

if checked == 0:
    failures.append("no .rs files found under decomposed roots")

if failures:
    for item in failures:
        print("FAIL:", item, file=sys.stderr)
    sys.exit(1)

print(f"verified {checked} .rs files; all <= {limit} prod LOC")
PY

grep -q 'MAX_ASYNC_PROVIDER_BYTES: usize = 4 \* 1024 \* 1024;' src/headless/mod.rs \
  || zpi_fail "MAX_ASYNC_PROVIDER_BYTES != 4 * 1024 * 1024 in src/headless/mod.rs"
grep -q 'MAX_ASYNC_AGENT_BYTES: usize = 4 \* 1024 \* 1024;' src/headless/mod.rs \
  || zpi_fail "MAX_ASYNC_AGENT_BYTES != 4 * 1024 * 1024 in src/headless/mod.rs"
grep -rq 'MediaBlobStore' src/core/ \
  || zpi_fail "MediaBlobStore not wired in src/core/"
[[ -f src/slash/format.rs ]] \
  || zpi_fail "src/slash/format.rs missing"
grep -q 'pub fn format_view_card' src/slash/format.rs \
  || zpi_fail "format_view_card missing in src/slash/format.rs"
grep -q 'pub use crate::slash::actions as slash_actions;' src/lib.rs \
  || zpi_fail "slash_actions re-export missing in src/lib.rs"

zpi_step "cargo fmt --check" cargo fmt --all -- --check
zpi_step "cargo clippy (default)" cargo clippy --all-targets -- -D warnings
zpi_step "cargo test (ZPP-011 suites)" cargo test \
  --test project_workspace_unit \
  --test slash_actions_unit \
  --test session_fast_open \
  --test stage1_tool_output \
  --test tasks_headless \
  -- --test-threads=1
zpi_validate_stack
zpi_ok "gate_zpp_v5_monolith_split.sh PASS"
