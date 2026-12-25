#!/usr/bin/env bash
# Oracle gate for ZPP-012: Live v2 1-to-Many Subagent Pipe Supervisor (8 MiB Comm Ring),
# BlobRef session_mail_{read,send}, edit_file Multi-Hunk & Host-Routed /agent /mail /cost /rewind.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib/env.sh
source "$SCRIPT_DIR/../lib/env.sh"

cd "$ZPI_ROOT"

# 1. Static check: src/synergy/subagent.rs forbids unsafe & stays free of sibling-leaf refs.
zpi_step "ZPP-012 static boundary & safety check" python3 - <<'PY'
from pathlib import Path
import sys

p = Path("src/synergy/subagent.rs")
assert p.is_file(), "missing src/synergy/subagent.rs"
text = p.read_text(encoding="utf-8")
assert "#![forbid(unsafe_code)]" in text, "src/synergy/subagent.rs must #![forbid(unsafe_code)]"
for forbidden in ("src/tui", "crate::tui", "src/ssh", "crate::ssh"):
    assert forbidden not in text, f"forbidden leaf token {forbidden!r} in src/synergy/subagent.rs"
print("PASS: src/synergy/subagent.rs safety & boundary check")
PY

# 2. Run targeted ZPP-012 integration & regression suites.
zpi_step "ZPP-012 solo_subagent_mail tests" \
  cargo test --test solo_subagent_mail -- --test-threads=1
zpi_step "ZPP-012 unit tests (dag + bridge + slash)" \
  cargo test --lib dag::tests -- --test-threads=1
zpi_step "ZPP-012 bridge unit tests" \
  cargo test --lib synergy::bridge::tests -- --test-threads=1
zpi_step "ZPP-012 regression (slash + tool_scope + tools_edit_paths + headless_protocol)" \
  cargo test --test slash --test tool_scope --test tools_edit_paths --test headless_protocol -- --test-threads=1

# 3. Validate blueprint stack & boundaries.
zpi_validate_stack
zpi_ok "ZPP-012 gate passed"
