#!/usr/bin/env bash
# ZPT-012 Gate: Zero-Workbench `zenpi --solo` Presentation Shell.
# Verifies:
#   1. `#![forbid(unsafe_code)]` in every `src/tui/solo/*.rs` file,
#   2. Hard LOC caps: total `src/tui/solo/*.rs` <= 1,350 LOC and max single file <= 900 LOC,
#   3. Strict workbench isolation: zero imports of workbench modules (`shell`, `bento`,
#      `chrome`, `rail`, `dashboard`, `tui::dag`, `drawer`, `navigator`, `workspace`,
#      `app_workspace`, `host`, `loop_ops`, `files`, `pty`, `remote`, `project_workspace`,
#      `worktree`, `ssh`) inside `src/tui/solo/`,
#   4. Zero alternate-screen or mouse-capture tokens in `src/tui/solo/`,
#   5. Zero legacy ANSI 8-color `Color::*` literals in `src/tui/solo/`,
#   6. `cargo fmt --all -- --check`,
#   7. `cargo clippy --all-targets -- -D warnings`,
#   8. `cargo clippy --all-targets --all-features -- -D warnings`,
#   9. Integration tests `tui_solo`, `tui_solo_inline`, `tui_agents`,
#  10. b3ehive stack & boundary validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export LANG="en_US.UTF-8"

check_zpt_v5_solo_guards() {
  local total_loc=0
  for f in src/tui/solo/*.rs; do
    if ! grep -Eq '^\s*#!\[forbid\(unsafe_code\)\]' "$f"; then
      echo "missing #![forbid(unsafe_code)] in $f" >&2
      return 1
    fi
    local loc
    loc="$(wc -l < "$f" | tr -d ' ')"
    if [ "$loc" -gt 900 ]; then
      echo "solo max-file LOC cap exceeded: $f has $loc LOC (> 900)" >&2
      return 1
    fi
    total_loc=$((total_loc + loc))
  done

  if [ "$total_loc" -gt 1350 ]; then
    echo "solo total LOC cap exceeded: src/tui/solo/*.rs has $total_loc LOC (> 1350)" >&2
    return 1
  fi

  local forbidden_imports
  forbidden_imports="$(grep -rnE \
    'crate::(tui::(shell|bento|chrome|rail|dashboard|dag|drawer|navigator|workspace|app_workspace|host|loop_ops|files|pty)\b|(remote|project_workspace|worktree|ssh)\b)|super::(shell|bento|chrome|rail|dashboard|dag|drawer|navigator|workspace|app_workspace|host|loop_ops|files|pty)\b' \
    src/tui/solo/ || true)"
  if [[ -n "$forbidden_imports" ]]; then
    echo "forbidden workbench import in src/tui/solo/:" >&2
    echo "$forbidden_imports" >&2
    return 1
  fi

  local alt_mouse_hits
  alt_mouse_hits="$(grep -rnE '1049[hl]|100[0236][hl]|EnterAlternateScreen|LeaveAlternateScreen|EnableMouseCapture|DisableMouseCapture' \
    src/tui/solo/ || true)"
  if [[ -n "$alt_mouse_hits" ]]; then
    echo "forbidden alt-screen or mouse-capture token in src/tui/solo/:" >&2
    echo "$alt_mouse_hits" >&2
    return 1
  fi

  local ansi_hits
  ansi_hits="$(grep -rnE 'Color::(Yellow|Magenta|Cyan|DarkGray|Red|Green|Blue|White|Black|Gray|Light[A-Za-z]+)\b' \
    src/tui/solo/ || true)"
  if [[ -n "$ansi_hits" ]]; then
    echo "forbidden hardcoded legacy ANSI Color::* literal in src/tui/solo/:" >&2
    echo "$ansi_hits" >&2
    return 1
  fi

  echo "ZPT-012 static guards clean (src/tui/solo=${total_loc} LOC <= 1350, max file <= 900, zero workbench/alt-mouse/legacy-ANSI)"
}
zpi_step "ZPT-012 static safety, LOC, isolation, and craft guards" check_zpt_v5_solo_guards

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "integration tests: tui_solo, tui_solo_inline, tui_agents" \
  cargo test --test tui_solo --test tui_solo_inline --test tui_agents -- --test-threads=1

zpi_validate_stack

zpi_ok "gate_zpt_v5_solo_shell PASSED"
