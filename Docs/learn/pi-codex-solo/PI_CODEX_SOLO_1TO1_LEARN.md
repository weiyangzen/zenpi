# 1:1 Clean-Room Learn Canon — `pi` TUI (`pi-mono`) × `codex` TUI (`codex-rs/tui`) for `zenpi --solo`

> **Pinned Sources** (verified locally on 2026-12-25):
> - `../pi-mono` @ `bbb61e34a` (`12` verified files in `source_manifest.tsv`)
> - `../codex` @ `b3b3d262` (`8` verified files in `source_manifest.tsv`)
> **Governs**: `blueprints/ZENPI_V5_REFACTOR_SPEC.md` (`ZPM-009`, `ZPP-009..012`, `ZPO-005`, `ZPT-011..013`, `ZPM-010`).

---

## 1. What Makes `pi` Feel Like `pi` (and `codex` Feel Like `codex`)

Both `pi` (`pi-mono/packages/tui`) and `codex` (`codex-rs/tui`) converge on **five non-negotiable invariants** that distinguish a fast, low-cognitive-load terminal coding harness from an IDE/workbench:

1. **Main-Screen Native Scrollback by Default (Zero Alt-Screen Prison)**:
   - `pi` defaults to `TuiMainScreen` (`packages/tui/src/tui-main-screen.ts:124-655`) with **zero mouse capture**, so native terminal scrollback, drag-select, copy/paste, terminal find, and clickable URLs work natively.
   - `codex` elevates this to **`O(viewport height)` per frame** via two-zone separation (`codex-rs/tui/src/custom_terminal.rs` + `insert_history.rs` + `markdown_stream.rs`): completed turns, tool cards, and newline-gated markdown lines are written **once** into native terminal scrollback using `DECSTBM` (`\x1b[t;br`) + Reverse Index (`\x1bM`), while the bottom live viewport redraws only the active 5–15 rows inside atomic Synchronized Output (`\x1b[?2026h`…`\x1b[?2026l`).
   - **Occam's Verdict**: Use **Codex's `DECSTBM` inline-viewport writer** over `pi`'s full-history `previousLines` diff (which triggers `\x1b[2J\x1b[H\x1b[3J` full-history replays on resize or old-line edits), paired with **`pi`'s OSC 133 (`A`/`B`/`C`) semantic prompt marks** and `\x1b[0m\x1b]8;;\x07` line resets.

2. **Zero-Jitter 3-Element Live Bottom Viewport**:
   - `pi`'s `CustomEditor.renderTopBorder` (`components/custom-editor.ts:36-79`) embeds the working/retry/approval spinner directly into the **top horizontal rule of the composer** (`── ◐ thinking 4s · esc interrupt ────`), giving **0 rows of vertical jitter** when transitioning idle ↔ working.
   - Below the composer sits **1 compact dim footer line** (`~/cwd (branch) · ↑in ↓out Rcache ctx% · model • effort`, deterministic right-to-left truncation).
   - No permanent sidebar rail, no workspace tab strip, no Bento split borders, no Dashboard canvas.

3. **Zero-Chrome Single-Agent Invariant + Single-Column 1-to-Many Thread Switcher**:
   - `codex`'s `AgentNavigationState` (`app/agent_navigation.rs:187-194`) enforces `active_agent_label() == None` whenever `threads.len() <= 1`: single-agent sessions pay **zero visual tax** for multi-agent support.
   - When subagents spawn (`threads.len() > 1`), `codex` avoids split panes entirely: parent scrollback receives compact 1-line lifecycle entries (`spawned`, `finished`, `waiting approval`), a 1-line compact thread indicator appears, and **`Alt+←`/`Alt+→` (only when composer is empty, with macOS `Option+b/f` fallback) or `/agent`** switches the active viewed/steered thread in stable spawn order.
   - `pi`'s reference subagent extension (`examples/extensions/subagent/index.ts:300-371`) spawns isolated headless child subprocesses (`stdio` piped) and streams child JSONL events live into the parent UI.

4. **One Shared Core Driving Both Headless and Interactive Modes**:
   - `pi` runs interactive TUI, headless RPC, and JSON streaming over the exact same `AgentSession` + append-only JSONL tree `SessionManager` (`core/agent-session.ts`, `core/session-manager.ts`).
   - In `zenpi`, `crate::core::Agent`, `crate::session::SessionStore` (+ `SessionMailbox`), `crate::dag::DagStore`, and `crate::protocol` v2 LF-JSONL **already exist** — `--solo` MUST sit directly on this headless kernel without instantiating `ProjectRuntimeHost`, `ProjectOwnerPool`, `ProjectWorkspace`, `WorktreeHost`, `SynergyTuiShell`, or `TuiLayoutPersistence`.

5. **High-Leverage Keyboard Ergonomics**:
   - `Enter` submits (or **steers** mid-turn), `Alt+Enter` queues follow-up, `Alt+Up` dequeues back to composer, `Esc` aborts active turn (double-`Esc` opens `/tree` rewind), `!cmd` runs inline shell, `Ctrl-O` toggles verbose tool preview (`<= 10` lines default), `Ctrl-G` opens `$EDITOR`, `Ctrl-C` clears draft (2× exits), `Ctrl-D` exits on empty draft, `/` opens slash completion, `@` opens file completion.

---

## 2. Explicit Anti-Bloat Rejection List (What `--solo` MUST NOT Port)

| Rejected Source Feature | Origin | Why Dropped under Occam's Razor |
|---|---|---|
| Fullscreen `TuiAltScreen` re-implementing mouse selection & scrollbars | `pi-mono/packages/tui/src/tui-alt-screen.ts` (1,721 LOC) | `zenpi --mode tui` already exists as the fullscreen workbench; `--solo` is strictly main-screen native scrollback. |
| Kitty/iTerm2 inline image protocol cache & Mermaid renderer | `pi-mono` | Unneeded for minimal coding harness; bloats renderer and terminal state. |
| Unix-socket multi-process coordinator daemon (`experimental/mini`) | `pi-mono` | `zenpi` already has zero-daemon file-locked `DagStore` + piped headless child stdio + durable `SessionMailbox` sidecars. |
| Monolithic 300 KB+ widget files (`chatwidget.rs`, `chat_composer.rs`) | `codex` | `zenpi` already has modular pure widgets (`composer.rs`, `approvals.rs`, `palette.rs`, `theme.rs`, `render.rs`) to reuse directly. |
| Background commit-animation smoothing thread (`chunking.rs`) | `codex` | Direct newline-gated flush on `MarkdownStreamCollector` is simpler, deterministic, and lower-latency. |
| Voice/realtime audio, MCP app-links, `/statusline` GUI editor, paste-burst heuristics | `codex` | Competes with minimal surface; `EnableBracketedPaste` + existing `PasteFold` in `src/tui/composer.rs` already solves large pastes cleanly. |
| Workbench host objects (`ProjectRuntimeHost`, `SynergyTuiShell`, `BentoController`, `DashboardState`, `RailState`, `PtyPaneState`, `FilesPaneState`, `TuiLayoutPersistence`) | `zenpi` `--mode tui` | Violates `--solo`'s minimum-display invariant; `--solo` must never import or allocate any workbench module. |
