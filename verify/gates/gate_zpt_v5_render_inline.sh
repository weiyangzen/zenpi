#!/usr/bin/env bash
# ZPT-011 Gate: Theme-Native src/render.rs, ScreenMode TerminalGuard &
# Clean-Room Main-Screen InlineTerminal / MarkdownStreamCollector.
# Verifies:
#   1. `#![forbid(unsafe_code)]` in `src/tui/inline_term.rs` and `src/tui/stream_commit.rs`,
#   2. Zero `crate::ssh` / `src/ssh` references anywhere in `src/tui/`,
#   3. Zero `crate::tui` reverse imports in `src/render.rs`,
#   4. Zero hardcoded legacy ANSI 8-color `Color::*` literals in
#      `src/tui/{theme,inline_term,stream_commit}.rs`,
#   5. Zero alternate-screen or mouse-capture escape sequences in `src/tui/inline_term.rs`,
#   6. Modularity cap (`<= 1,450` LOC) on owned `src/tui/*.rs` files,
#   7. `cargo fmt --all -- --check`,
#   8. `cargo clippy --all-targets -- -D warnings`,
#   9. `cargo clippy --all-targets --all-features -- -D warnings`,
#  10. Unit & integration suites (`render`, `tui::theme`, `tui::terminal`,
#      `render_markdown`, `tui_solo_inline`),
#  11. b3ehive stack & boundary validation.
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export LANG="en_US.UTF-8"

check_zpt_v5_render_inline_guards() {
  for f in src/tui/inline_term.rs src/tui/stream_commit.rs; do
    if ! grep -Eq '^\s*#!\[forbid\(unsafe_code\)\]' "$f"; then
      echo "missing #![forbid(unsafe_code)] in $f" >&2
      return 1
    fi
  done

  local ssh_hits
  ssh_hits="$(grep -rnE 'crate::ssh|src/ssh' src/tui/ || true)"
  if [[ -n "$ssh_hits" ]]; then
    echo "forbidden sibling-leaf SSH reference in src/tui/:" >&2
    echo "$ssh_hits" >&2
    return 1
  fi

  local reverse_dep
  reverse_dep="$(grep -rnE 'crate::tui' src/render.rs || true)"
  if [[ -n "$reverse_dep" ]]; then
    echo "forbidden crate::tui reverse import in src/render.rs:" >&2
    echo "$reverse_dep" >&2
    return 1
  fi

  local ansi_hits
  ansi_hits="$(grep -rnE 'Color::(Yellow|Magenta|Cyan|DarkGray|Red|Green|Blue|White|Black|Gray|Light[A-Za-z]+)\b' \
    src/tui/theme.rs src/tui/inline_term.rs src/tui/stream_commit.rs || true)"
  if [[ -n "$ansi_hits" ]]; then
    echo "forbidden hardcoded legacy ANSI Color::* literal in ZPT-011 TUI modules:" >&2
    echo "$ansi_hits" >&2
    return 1
  fi

  local alt_mouse_hits
  alt_mouse_hits="$(grep -rnE '1049[hl]|100[0236][hl]|EnterAlternateScreen|EnableMouseCapture' \
    src/tui/inline_term.rs || true)"
  if [[ -n "$alt_mouse_hits" ]]; then
    echo "forbidden alt-screen or mouse-capture sequence in src/tui/inline_term.rs:" >&2
    echo "$alt_mouse_hits" >&2
    return 1
  fi

  for f in src/tui/theme.rs src/tui/terminal.rs src/tui/inline_term.rs src/tui/stream_commit.rs; do
    local loc
    loc="$(wc -l < "$f" | tr -d ' ')"
    if [ "$loc" -gt 1450 ]; then
      echo "modularity cap exceeded: $f has $loc LOC (> 1450)" >&2
      return 1
    fi
  done

  echo "ZPT-011 static guards clean (forbid unsafe_code, zero ssh/tui-reverse/legacy-ANSI/alt-mouse, LOC caps ok)"
}
zpi_step "ZPT-011 static safety, boundary, and craft guards" check_zpt_v5_render_inline_guards

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "unit tests: render, tui::theme, tui::terminal" \
  bash -c 'cargo test --lib render && cargo test --lib tui::theme && cargo test --lib tui::terminal'

zpi_step "integration tests: render_markdown, tui_solo_inline" \
  cargo test --test render_markdown --test tui_solo_inline

zpi_validate_stack

zpi_ok "gate_zpt_v5_render_inline PASSED"
