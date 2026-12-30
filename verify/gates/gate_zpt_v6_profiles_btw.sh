#!/usr/bin/env bash
# Gate: ZPT-014 — TUI L1 Tab & L2 Page Profile Chrome (`V182`-Aligned), 3-State
# Hibernation Indicator, Profile Switcher & Zero-Tokio `/btw` UX
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../lib/env.sh
source "$SCRIPT_DIR/../lib/env.sh"

cd "$ZPI_ROOT"

export LANG="en_US.UTF-8"

# 1. Static leaf isolation (zero ssh in src/tui/), zero unsafe, zero workbench in src/tui/solo/
check_zpt_v6_guards() {
  local hits
  hits="$(python3 - <<'PY'
import pathlib, re
pat_ssh = re.compile(r'\b(?:crate|zenpi)::ssh\b')
pat_unsafe = re.compile(r'\bunsafe\s*(?:\{|fn\b|impl\b|trait\b|extern\b)')
errors = []
for rs in sorted(pathlib.Path("src/tui").rglob("*.rs")):
    txt = rs.read_text(encoding="utf-8")
    for idx, line in enumerate(txt.splitlines(), 1):
        code = line.split("//", 1)[0]
        if pat_ssh.search(code):
            errors.append(f"forbidden ssh import in src/tui/: {rs}:{idx}: {code.strip()}")
        if pat_unsafe.search(code):
            errors.append(f"forbidden unsafe in src/tui/: {rs}:{idx}: {code.strip()}")
if errors:
    print("\n".join(errors))
PY
)"
  if [[ -n "$hits" ]]; then
    echo "$hits" >&2
    return 1
  fi

  # Strict ZPT-012 / ZPM-010 zero-workbench isolation inside src/tui/solo/
  for f in src/tui/solo/*.rs; do
    if ! grep -Eq '^\s*#!\[forbid\(unsafe_code\)\]' "$f"; then
      echo "missing #![forbid(unsafe_code)] in $f" >&2
      return 1
    fi
  done
  hits="$(grep -rnE \
    'crate::(tui::(shell|bento|chrome|rail|dashboard|dag|drawer|navigator|workspace|app_workspace|host|loop_ops|files|pty)\b|(remote|project_workspace|worktree|ssh)\b)|super::(shell|bento|chrome|rail|dashboard|dag|drawer|navigator|workspace|app_workspace|host|loop_ops|files|pty)\b' \
    src/tui/solo/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden workbench/ssh import in src/tui/solo/:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(grep -rnE '1049[hl]|100[0236][hl]|EnterAlternateScreen|LeaveAlternateScreen|EnableMouseCapture|DisableMouseCapture' \
    src/tui/solo/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden alt-screen/mouse token in src/tui/solo/:" >&2
    echo "$hits" >&2
    return 1
  fi
  hits="$(grep -rnE 'Color::(Yellow|Magenta|Cyan|DarkGray|Red|Green|Blue|White|Black|Gray|Light[A-Za-z]+)\b' \
    src/tui/solo/ || true)"
  if [[ -n "$hits" ]]; then
    echo "forbidden hardcoded legacy ANSI Color::* literal in src/tui/solo/:" >&2
    echo "$hits" >&2
    return 1
  fi

  # Preserve workspace + app_workspace + host <= 2300 LOC cap from ZPT-013!
  local ws_loc app_ws_loc host_loc sum_loc
  ws_loc="$(wc -l < src/tui/workspace.rs | tr -d ' ')"
  app_ws_loc="$(wc -l < src/tui/app_workspace.rs | tr -d ' ')"
  host_loc="$(wc -l < src/tui/host.rs | tr -d ' ')"
  sum_loc=$((ws_loc + app_ws_loc + host_loc))
  if [ "$sum_loc" -gt 2300 ]; then
    echo "workspace+app_workspace+host LOC cap exceeded: ${sum_loc} > 2300" >&2
    return 1
  fi

  echo "ZPT-014 static isolation, zero-ssh, zero-unsafe, solo-zero-workbench & LOC checks clean (ws+app_ws+host=${sum_loc} <= 2300)"
}
zpi_step "ZPT-014 static isolation, zero-ssh, zero-unsafe & solo zero-workbench guards" check_zpt_v6_guards

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "ZPT-014 integration & visual golden tests: tui_v6_profiles_btw" \
  cargo test --test tui_v6_profiles_btw -- --test-threads=1

zpi_step "ZPT-014 regression suite: tui_synergy_golden, tui_transcript_ux, tui_approval_focus" \
  cargo test \
    --test tui_synergy_golden \
    --test tui_transcript_ux \
    --test tui_approval_focus \
    -- --test-threads=1

zpi_validate_stack

zpi_ok "gate_zpt_v6_profiles_btw.sh PASS"
