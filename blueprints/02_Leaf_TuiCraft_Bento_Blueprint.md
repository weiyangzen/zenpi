```yaml
blueprint_id: zpt
role: leaf
same_name_gantt: blueprints/02_Leaf_TuiCraft_Bento_Gantt.md
stable_id_pattern: "^ZPT-[0-9]{3}$"
```

# Leaf Blueprint 1 — Zenpi TUI Craft Overhaul, Dual BentoBox & Headless Agent DAG (`src/tui/`, `src/tui.rs`)

> **Role**: `leaf` (Isolated TUI surface leaf under `src/tui/` + integration bridge in `src/tui.rs`).
> **Boundary Law**: ZERO direct imports from sibling leaf `src/ssh/` (`leaf ↛ leaf`). All remote host indicators, SSH reconnect status pills, and recovery triggers flow strictly through `src/synergy` snapshots & traits.

## Goal

Completely transform `zenpi`'s TUI visual craft and layout expressiveness to match `zenterm`'s desktop maturity inside any standard terminal (`80×24` through `300×90`, TrueColor + 256-color fallback):

1. **Craft Aesthetic & Two-Layer Chrome (`ZPT-001`)**: Replace legacy hardcoded ANSI 8-color styling (`Color::Yellow`, `Color::Cyan`, `Color::Magenta`, `Color::DarkGray`) and the 5-row ASCII banner in `src/tui.rs` (`24,312` LOC) with `DesignTokens` TrueColor/256-color surfaces, crisp Unicode box-drawing hairlines, focus-ring pane headers, and a sleek 2-row **L1 Workspace / L2 Page+Worktree** top bar (`●` OKLCH accent dots, `└` connector, `ssh` host tag, `!N` attention badges, `⎇ branch`, live CWD chip, and inline cursor/IME rename).
2. **TUI Dual BentoBox — Freeform + Preset (`ZPT-002`)**: Render and interactively control BOTH **Freeform BentoBox** (`zenterm-layout` split trees, `Place`, `Balance`, `AddRoot`, `TileGrid`, `Optimize`, keyboard & mouse divider drag with `k/n` snap, zoom/magnify, ephemeral overlay) AND **Preset Auto-Format BentoBox** (`Project`, `Goal`, `Learn`, `Review`, `Session`), with instant single-key/command mode switching and zero click-without-drag accidental reorder.
3. **TUI Headless Agent Dashboard + Unicode Relation DAG (`ZPT-003`)**: Dedicated Agent Dashboard mode where headless agents run silently in the background: **unrelated agents (`deg == 0`) render as clean independent Bento Cards ("独立方块")** and **related agents (`spawn`, `depends_on`, `handoff`, `worktree_of`, `shared_goal`) render as a crisp layered Unicode Sugiyama DAG (`╭─╮│╰─╯──▶`)**, supporting arrow/Tab/mouse selection, Enter peek/attach, approve/deny (`stale_preview` safe), steer, and cancel.
4. **Modular Monolith Integration & Ratatui Visual Goldens (`ZPT-004`)**: Wire `src/tui/{theme,chrome,bento,dashboard}.rs` cleanly into `src/tui.rs` & `src/view_model.rs`, preserve `vendor/crossterm` stability, add command palette & hot-CWD file/diff preview parity, and lock visual craft with deterministic Ratatui `TestBackend` snapshot goldens across Dark/Light, `80×24`/`140×40`/`220×60`, Freeform, Preset, and Dashboard+DAG modes.

## Checklist

- [x] [ZPT-001] Build `src/tui/theme.rs` & `src/tui/chrome.rs` (Visual Craft Overhaul & 2-Row Workspace/Page Chrome): render `zpp#ZPP-001` `DesignTokens` with automatic `COLORTERM=truecolor` detection + 256-color fallback and Dark/Light toggle; replace legacy ANSI 8-color styling & 5-row ASCII logo with a refined 2-row Chrome header (`Row 1`: L1 Workspace pills with accent dots, `ssh` badge, `!N` attention counters, `[+]` action; `Row 2`: `└` connected L2 Page/Worktree tabs with `⎇ branch`, active mode chip `[FREEFORM | PRESET | DAG]`, live CWD chip, and inline rename editor supporting cursor movement, CJK/IME width, `Esc` cancel, and validation hints); enforce explicit mouse press+drag threshold (`>= 2` cells + button held) so single-clicks NEVER initiate drag
  - layer: L2
  - depends_on: [zpm#ZPM-001, zpp#ZPP-001]
  - owned_paths: src/tui/theme.rs, src/tui/chrome.rs, verify/gates/gate_zpt_chrome_theme.sh
  - oracle: verify/gates/gate_zpt_chrome_theme.sh
  - tier: T1
  - budget: loc<2000
  - est_loc: 1240
  - estimate_basis: src/tui/theme.rs TrueColor/256 token adapter & focus-ring/border helpers (~380) + src/tui/chrome.rs 2-row L1/L2 bar, inline rename, mouse hit-map & press/drag guard (~680) + unit/TestBackend tests & gate (~180)
  - capability: [synergy-bento-tokens, tui-craft-chrome]
  - canon: [C-ZPI-V3-SYNERGY-SPEC]

- [x] [ZPT-002] Build `src/tui/bento.rs` (Dual BentoBox TUI Renderer & Controller — Freeform + Preset): render `BentoLayoutSpec` v1 trees natively in Ratatui (`Freeform` arbitrary binary splits + `Preset(Project|Goal|Learn|Review|Session)` auto-format columns); support interactive splits (`H`/`V`), `Place`, `Balance`, `AddRoot`, `TileGrid`, `Optimize`, keyboard divider resize & mouse divider drag with `k/n` ratio snap and live dimension tooltip, pane `Magnify`/zoom, ephemeral overlay, active-pane accent border + dimmed inactive titles, and instant `Freeform <-> Preset` switching preserving running PTY/agent slots
  - layer: L3
  - depends_on: [ZPT-001, zpp#ZPP-001]
  - owned_paths: src/tui/bento.rs, verify/gates/gate_zpt_bento.sh
  - oracle: verify/gates/gate_zpt_bento.sh
  - tier: T2
  - budget: loc<2400
  - est_loc: 1580
  - estimate_basis: src/tui/bento.rs recursive Freeform + Preset Ratatui layout renderer, mouse divider drag hit-testing, magnify/overlay, and interactive ops (~1320) + TestBackend layout/drag tests & gate (~260)
  - capability: [synergy-bento-tokens, tui-dual-bento]
  - canon: [C-ZPI-V3-SYNERGY-SPEC]

- [x] [ZPT-003] Build `src/tui/dashboard.rs` (Headless Agent Dashboard & Unicode Relation DAG): consume `zpp#ZPP-002` `AgentGraphSnapshot` v1 and render a zero-PTY-chatter executive overview in TUI — top summary bar (total/running/blocked/waiting-approval/remote-disconnected counts + total token/RSS telemetry), **Independent Agents Grid** (`deg == 0` nodes rendered as crisp equal-height Bento Cards with status dot, role, CWD/host tag, live step, and pending approval badge), and **Connected Relation DAG Canvas** (`|V| >= 2` components rendered with Unicode `╭─╮│╰─╯──▶` Sugiyama layers, orthogonal edge routing, edge-kind labels, pan/scroll, keyboard/mouse node selection, and inline action drawer for Peek Output, Attach Interactive, Approve/Deny, Steer, Retry, and Cancel)
  - layer: L3
  - depends_on: [ZPT-001, zpp#ZPP-002, zpp#ZPP-004]
  - owned_paths: src/tui/dashboard.rs, verify/gates/gate_zpt_dashboard.sh
  - oracle: verify/gates/gate_zpt_dashboard.sh
  - tier: T2
  - budget: loc<2000
  - est_loc: 1260
  - estimate_basis: src/tui/dashboard.rs summary header + Independent Bento Cards grid + Unicode Sugiyama DAG canvas + interactive peek/approve/steer/cancel drawer (~1020) + TestBackend mixed-graph tests & gate (~240)
  - capability: [agent-relation-dag, tui-agent-dashboard]
  - canon: [C-ZPI-V3-SYNERGY-SPEC]

- [x] [ZPT-004] Wire `src/tui/{mod,theme,chrome,bento,dashboard}.rs` into `src/tui.rs` & `src/view_model.rs` + Ratatui Craft Golden Suite (`tests/tui_synergy_golden.rs`): progressively delegate chrome, theme, dual BentoBox, and Dashboard/DAG rendering out of `src/tui.rs` (`24,312` LOC) without regressing existing slash commands, approvals, or `vendor/crossterm` key/paste/CJK handling; surface reconnect/recovery banners from `src/synergy` snapshots (zero `src/ssh` imports); lock visual craft with deterministic Ratatui `TestBackend` golden renders across Dark/Light, `80×24`/`140×40`/`220×60`, Freeform Bento, 5 Presets, and Mixed Independent+DAG Dashboard
  - layer: L3
  - depends_on: [ZPT-002, ZPT-003, zpp#ZPP-004]
  - owned_paths: src/tui/mod.rs, src/tui.rs, src/view_model.rs, tests/tui_synergy_golden.rs, verify/gates/gate_zpt_closure.sh
  - oracle: verify/gates/gate_zpt_closure.sh
  - tier: T2
  - budget: loc<2400
  - est_loc: 1420
  - estimate_basis: src/tui/mod.rs exports (~60) + targeted wiring & legacy ANSI/banner replacement in src/tui.rs & src/view_model.rs (~680) + tests/tui_synergy_golden.rs across 3 sizes × 3 modes × Dark/Light (~520) + closure gate (~160)
  - capability: [tui-synergy-closure]
  - canon: [C-ZPI-V3-SYNERGY-SPEC]

- [x] [ZPT-005] Build `herdr`-Grade Host-Adaptive Theme, `LineCell` Shared Border Lattice, Slim Scrollbar, Ephemeral Overlays & Slim `src/view_model.rs` (`src/tui/{theme.rs,probe.rs,cells.rs,overlay.rs}`, `src/view_model.rs`): add `OSC 10/11/4` + `CSI ?996n/?2031h` probing with `750ms` polarity hold, WCAG 2.1 contrast repair (`active_row >= 1.3 bg / >= 4.5 fg`, `accent_fg` vs `fill_fg` split, muted `>= 3.0`, native `Color::Reset` canvas, 28%-blend selection), and unified 5-state calm `Attention` (`Blocked > DoneUnseen > Working > IdleSeen > Unknown`, `Dots` & `Symbols`); implement global `LineCell` single-line border lattice (`┼├┤┬┴`) with `PaneBordersConfig::Auto` (borderless lone pane) and slim `▕`/`▐` alt-screen-aware scrollbar in `src/tui/cells.rs`; implement dual-unit `PopupSize`, `modal_stack_areas`, collision-aware toasts, and Ephemeral 1-Row Mode Bar (`0` rows in normal Chat/Terminal) in `src/tui/overlay.rs`; slim `src/view_model.rs` (drop `Zone`/`ZoneModels`, `GoalEdit`, dead `ViewEventBuffer`, resource-bus projections)
  - layer: L3
  - depends_on: [zpm#ZPM-004, ZPT-004, zpp#ZPP-006]
  - owned_paths: src/tui/theme.rs, src/tui/probe.rs, src/tui/cells.rs, src/tui/overlay.rs, src/view_model.rs, verify/gates/gate_zpt_v4_theme_cells.sh
  - oracle: verify/gates/gate_zpt_v4_theme_cells.sh
  - tier: T2
  - budget: loc<2800
  - est_loc: 1860
  - estimate_basis: theme.rs WCAG repair + 5-state Attention (~520) + probe.rs OSC/CSI parser & 750ms hold (~260) + cells.rs LineCell lattice + slim scrollbar (~440) + overlay.rs PopupSize/mode-bar/toasts (~360) + view_model.rs slimming (~140) + gate (~140)
  - capability: [herdr-adaptive-tui]
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-HERDR-TUI-LEARN]

- [x] [ZPT-006] Slim 2-Row Chrome & Build Collapsible Left Rail + Unified `"Go to"` Navigator (`src/tui/{chrome.rs,rail.rs,navigator.rs}`, `src/directory_picker.rs`): refactor `src/tui/chrome.rs` (`1,428` -> `~600` LOC) into a pure projection renderer over authoritative workspace state (max 2 rows, auto-hide single L2 tab, centered overflow scroll, quiet-online remote hosts, `mouse_capture`-aware affordance hiding, inline rename emitting typed effects with zero 3rd-row error expansion); build optional responsive left sidebar `src/tui/rail.rs` (`0` hidden / `4` compact / `26` expanded, `[18..=36]` drag + `350ms` reset, fair round-robin width-budgeted tokenized rows, worktree `├─`/`└─` tree with collapsed attention bubbling + active-child pinning); build non-dimmed fuzzy `"Go to"` navigator `src/tui/navigator.rs` subsuming `src/directory_picker.rs` modal UI
  - layer: L3
  - depends_on: [ZPT-005, zpp#ZPP-006]
  - owned_paths: src/tui/chrome.rs, src/tui/rail.rs, src/tui/navigator.rs, src/directory_picker.rs, verify/gates/gate_zpt_v4_chrome_rail.sh
  - oracle: verify/gates/gate_zpt_v4_chrome_rail.sh
  - tier: T2
  - budget: loc<2600
  - est_loc: 1620
  - estimate_basis: slim chrome.rs (~600) + rail.rs fair-budget sidebar & worktree tree (~420) + navigator.rs fuzzy Go-to overlay (~360) + slim directory_picker.rs path core (~100) + gate (~140)
  - capability: [herdr-adaptive-tui, tui-craft-chrome]
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-HERDR-TUI-LEARN]

- [x] [ZPT-007] Slim Dual BentoBox Interaction & Build Modular Live Coding Panes (`teardown`, `src/tui/{bento,panes,transcript,composer,palette,approvals,files,sessions,pty}.rs`): slim `src/tui/bento.rs` (`2,691` -> `~800` LOC) to consume `src/synergy/bento/` pure geometry + `src/tui/cells.rs` shared borders/scrollbars with `33ms` throttled topology-guarded drags, `grab_offset`, and zero render-time layout mutation; extract and modernize all live coding panes into focused modules (`< 1,500` LOC each): typed pane registry (`panes.rs`), incremental `src/render.rs`-backed streaming conversation (`transcript.rs`), multiline IME/paste/history-search composer docked inside active Chat (`composer.rs`), unified slash + `@` file palette (`palette.rs`), single authoritative approval review component enforcing `stale_preview` (`approvals.rs`), live files/diff viewer (`files.rs`), session picker/replay (`sessions.rs`), and per-pane `?1049h`-aware live PTY presentation (`pty.rs`)
  - layer: L3
  - teardown: true
  - depends_on: [ZPT-005, ZPT-006, zpp#ZPP-006, zpp#ZPP-007]
  - owned_paths: src/tui/bento.rs, src/tui/panes.rs, src/tui/transcript.rs, src/tui/composer.rs, src/tui/palette.rs, src/tui/approvals.rs, src/tui/files.rs, src/tui/sessions.rs, src/tui/pty.rs, verify/gates/gate_zpt_v4_live_panes.sh
  - oracle: verify/gates/gate_zpt_v4_live_panes.sh
  - tier: T2
  - budget: loc<5000
  - est_loc: 4650
  - estimate_basis: slim bento.rs (~800) + panes.rs (~300) + transcript.rs (~900) + composer.rs (~950) + palette.rs (~420) + approvals.rs (~520) + files.rs (~320) + sessions.rs (~260) + pty.rs (~180)
  - capability: [tui-dual-bento, herdr-adaptive-tui]
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-HERDR-TUI-LEARN]

- [x] [ZPT-008] Refactor Headless Agent Dashboard + Viewport-Bounded 2k-Agent Sugiyama DAG + Real Action Drawer (`src/tui/{dashboard.rs,dag.rs,drawer.rs}`): split and slim `src/tui/dashboard.rs` (`3,182` -> `~1,650` LOC across 3 files); replace full-cluster DAG canvas allocation with `O(nodes + edges + vw * vh)` viewport-clipped `dag.rs` + structural topology cache (heartbeats never re-run Sugiyama); add virtualized scrollable Independent Bento Cards reaching all `2,000+` agents from `AgentRegistry` using unified 5-state `Attention` (`Dots`/`Symbols`) and bounded filter AST; wire `drawer.rs` (`Peek / Attach / Approve / Deny / Steer / Cancel`) to emit typed `Effect`s routed to `HeadlessAgentBridge` and the single approval inspector (zero boolean swallowing!)
  - layer: L3
  - depends_on: [ZPT-005, ZPT-007, zpp#ZPP-007]
  - owned_paths: src/tui/dashboard.rs, src/tui/dag.rs, src/tui/drawer.rs, verify/gates/gate_zpt_v4_dashboard.sh
  - oracle: verify/gates/gate_zpt_v4_dashboard.sh
  - tier: T2
  - budget: loc<2400
  - est_loc: 1740
  - estimate_basis: dashboard.rs virtualized cards/filters (~700) + dag.rs viewport-bounded canvas & topology cache (~600) + drawer.rs real Effect actions (~320) + gate (~120)
  - capability: [tui-agent-dashboard, herdr-adaptive-tui]
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-HERDR-TUI-LEARN]

- [x] [ZPT-009] Complete Default TUI Cutover, Teardown 24.9k `src/tui.rs` Monolith & Visual Anti-Slop Golden Verification (`teardown`): delete the 24,973-LOC `src/tui.rs` monolith, `synergy_mode_active` dual flag, `/synergy` command, 5-row legacy header, permanent footer, `Arch` console, `GoalConversation` duplicate lane, `Gantt`, `ResourcesZoom`, concurrency `[↑][↓]` spinners, and all 8 stub `"-"` renderers; assemble clean modular `src/tui/{mod,app,host,terminal,keys,mouse,shell,workspace,remote}.rs` (`<= 1,200` LOC each) with contextual keyboard routing (`Composer / PTY / Navigate / Resize / Copy / Approval / Dashboard / Modal`) resolving all `Alt-*` conflicts and guarding `Ctrl-W`; launch directly into the calm `herdr x zenterm` live TUI by default; replace `include_str!("../src/tui.rs")` in `tests/tui_task.rs` with behavioral coverage and lock live default/multi-pane/dashboard goldens in `tests/tui_synergy_golden.rs`
  - layer: L3
  - teardown: true
  - depends_on: [ZPT-007, ZPT-008, zpp#ZPP-007]
  - owned_paths: src/tui.rs, src/tui/mod.rs, src/tui/app.rs, src/tui/host.rs, src/tui/terminal.rs, src/tui/keys.rs, src/tui/mouse.rs, src/tui/shell.rs, src/tui/workspace.rs, src/tui/remote.rs, tests/tui_synergy_golden.rs, tests/tui_task.rs, verify/gates/gate_zpt_v4_default_cutover.sh
  - oracle: verify/gates/gate_zpt_v4_default_cutover.sh
  - tier: T2
  - budget: loc<4800
  - est_loc: 4300
  - estimate_basis: net deletion of 24973-LOC src/tui.rs replaced by modular app/host/terminal/keys/mouse/shell/workspace/remote/mod (~3600) + live golden & behavioral harness tests (~560) + gate (~140)
  - capability: [tui-synergy-closure, herdr-adaptive-tui]
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-HERDR-TUI-LEARN]

- [x] [ZPT-010] Integrate v4-Adapted Trajectory Viewer, Hardened Claude-Code Approvals, `/new` Pending-Input Choice & Status/DAG Wiring (`teardown`): propagate cache/reasoning counters on `ViewEventKind::Usage` (`src/view_model.rs`, `src/tui/app.rs`); port 3-level `src/tui/trajectory.rs` (`Alt-T` / `/trajectory`, `<= 1,150` LOC) 100% onto `TuiTheme` + `overlay.rs` + `cells.rs` (zero hardcoded ANSI `Color::*` or `Modifier::REVERSED`, lazy open, `<= 4 MiB` bounded worker journal load, `00984ff1` idle timeline horizon fix); add `BusyState::waiting_approval()`, safe bare `y`/`n` composer intercept, and Claude Code numbered `1/2/3` approval choice list + plain `run_command` / `+N -M` diff summary in `src/tui/approvals.rs` while strictly preserving `stale_preview` hard-disable and 2-step `ConfirmRemember`; port `/new` pending-input discard modal with fail-closed default and synchronous locked cancel-or-abort; surface `state.set_status(...)` via ephemeral `ToastStack` and wire mtime-cached 4 MiB-bounded `.zenpi/dag.json` refresh into Dashboard & Trajectory L1; lock coverage in `tests/tui_trajectory.rs`, `tests/tui_approval_focus.rs`, and `tests/tui_agents.rs`
  - layer: L3
  - teardown: true
  - depends_on: [zpm#ZPM-007, zpp#ZPP-008, ZPT-009]
  - owned_paths: src/view_model.rs, src/tui/mod.rs, src/tui/trajectory.rs, src/tui/trajectory_view.rs, src/tui/approvals.rs, src/tui/composer.rs, src/tui/app.rs, src/tui/app_workspace.rs, src/tui/keys.rs, src/tui/mouse.rs, src/tui/overlay.rs, src/tui/sessions.rs, src/tui/shell.rs, src/tui/slash.rs, src/tui/host.rs, src/tui/loop_ops.rs, src/tui/terminal.rs, tests/tui_trajectory.rs, tests/tui_approval_focus.rs, tests/tui_agents.rs, verify/gates/gate_zpt_v4_pr_tui.sh
  - oracle: verify/gates/gate_zpt_v4_pr_tui.sh
  - tier: T2
  - budget: loc<3000
  - est_loc: 2150
  - estimate_basis: src/tui/trajectory.rs v4-themed (~950) + approvals/composer/keys/app/shell/host/loop_ops/terminal/view_model (~420) + tests/tui_trajectory.rs + tests/tui_agents.rs + tests/tui_approval_focus.rs (~660) + gate (~120)
  - capability: [trajectory-kv-cache, herdr-adaptive-tui]
  - canon: [C-ZPI-V4-PR-SPEC, C-LINGE-4PRS-LEARN]

- [x] [ZPT-011] Theme-Native `src/render.rs` (Code/Diff/GFM Tables, Zero ANSI), Shared `TerminalGuard(ScreenMode)` & Codex/Pi Main-Screen `InlineTerminal` (`src/render.rs`, `src/tui/{theme,mod,terminal,inline_term,stream_commit}.rs`): define pure `Copy` `RenderStyleSheet` in `src/render.rs` (zero `tui` import) constructed via `TuiTheme::render_style_sheet(&self, unicode)` in `src/tui/theme.rs`, eliminating hardcoded ANSI 8-color `Color::*` literals and ASCII `| `/`---` in themed paths; add Unicode `▎`/`─`/`•` typography, `surface0` inline/block code tinting, zero-dep `+`/`-`/`@@` unified-diff coloring + lightweight lexical syntax tinting (Rust/TS/JS/Python/Shell/JSON/TOML), and CJK-aware GFM pipe table layout; parameterize `TerminalGuard(ScreenMode::AltScreen | InlineMain)` in `src/tui/terminal.rs` with fail-closed TTY check for `InlineMain`, `ScreenMode`-aware panic restore & `suspend_editor`/`resume_editor` (zero alt-screen/mouse-capture escapes in `InlineMain`, always resetting `\x1b[r\x1b[?2026l`); build clean-room `src/tui/inline_term.rs` (`~420` LOC, `#![forbid(unsafe_code)]`, `DECSTBM` + Reverse Index + unbroken-URL wrap + OSC 133 `A`/`B`/`C` + CSI `?2026h/l` + `TestInlineBackend`) and `src/tui/stream_commit.rs` (`~185` LOC, newline/fence-gated `MarkdownStreamCollector` over `render_markdown_with_theme` + User/Assistant/Tool/Trajectory/Subagent cards); lock coverage in `tests/tui_solo_inline.rs`
  - layer: L3
  - depends_on: [zpm#ZPM-009, zpp#ZPP-009, ZPT-010]
  - owned_paths: src/render.rs, src/tui/theme.rs, src/tui/mod.rs, src/tui/terminal.rs, src/tui/inline_term.rs, src/tui/stream_commit.rs, tests/tui_solo_inline.rs, verify/gates/gate_zpt_v5_render_inline.sh
  - oracle: verify/gates/gate_zpt_v5_render_inline.sh
  - tier: T2
  - budget: loc<2400
  - est_loc: 1620
  - estimate_basis: src/render.rs RenderStyleSheet + zero-dep diff/lexical highlighter + GFM tables (~460) + src/tui/theme.rs adapter (~55) + src/tui/terminal.rs ScreenMode/TTY/panic/editor refactor (~130) + inline_term.rs (~430) + stream_commit.rs (~185) + tests/tui_solo_inline.rs (~280) + gate (~80)
  - capability: [solo-minimal-tui, antislop-theme-render]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-PI-CODEX-SOLO-LEARN, C-V5-CARBON-GRILL]

- [x] [ZPT-012] Build Zero-Workbench `zenpi --solo` Presentation Shell, 1-to-Many Thread Switcher, `/rewind` & Inter-Session Mail UX (`src/tui/solo/`, `src/tui/composer.rs`, `src/tui/mod.rs`): add tiny `BusyState::with_hint` override (~15 LOC) on existing `src/tui/composer.rs` top-hairline renderer (0-row vertical jitter, unchanged in `--mode tui`); build `src/tui/solo/{mod,view,runtime}.rs` (`<= 1,350` LOC total, max file `<= 900` LOC, ZERO alt-screen, ZERO mouse-capture, ZERO imports of workbench modules `shell`/`bento`/`chrome`/`rail`/`dashboard`/`tui::dag`/`drawer`/`navigator`/`workspace`/`app_workspace`/`host`/`loop_ops`/`files`/`pty`/`remote`/`project_workspace`/`worktree`/`ssh`) directly over `Arc<Mutex<Agent>>` + `BackgroundRunner` + `SubagentSupervisor` + stack RAII `SubagentShutdownGuard` + `LiveSessionRegistry` + `InlineTerminal` + reused `ComposerState`, `ApprovalInspectorState` (via full `ApprovalItem::from_request`), `PaletteState`, `TuiTheme(native_canvas=true)`, `complete_file_query`, and direct `crate::external_editor` `Ctrl-G`; reserve explicit viewport height for `PaletteState` (`>= items + 2`) and inline `ApprovalInspectorState` (`>= 10` rows); enforce 0-row agent strip when `threads == 1 && unread_mail == 0`, Row 1 dim footer `~/cwd (branch*) · ↑in ↓out Rcache $cost ctx% · model • effort`, conditional Row 2 `[main] · worker-1 ◐ · !1 | mail: N`, pre-composer key intercepts (`Alt+Enter`, `Alt+Up`, `Alt+←/→` & macOS `Alt+b/f`), `Esc Esc` / `/rewind` turn-tree picker, `/agent` + `/mail` + `/cost` + `/trajectory` scrollback cards + workbench-only notices, and 1-stat/s `<session>.jsonl.mailbox` unread poll; lock behavioral & golden tests in `tests/tui_solo.rs`
  - layer: L3
  - depends_on: [zpm#ZPM-009, zpp#ZPP-012, ZPT-011]
  - owned_paths: src/tui/mod.rs, src/tui/composer.rs, src/tui/solo/, tests/tui_solo.rs, verify/gates/gate_zpt_v5_solo_shell.sh
  - oracle: verify/gates/gate_zpt_v5_solo_shell.sh
  - tier: T2
  - budget: loc<2600
  - est_loc: 1950
  - estimate_basis: src/tui/composer.rs BusyState::with_hint (~15) + src/tui/mod.rs export (~10) + src/tui/solo/{mod,view,runtime}.rs incl. /rewind & git branch (~1245) + tests/tui_solo.rs (~570) + gate (~110)
  - capability: [solo-minimal-tui, subagent-session-bus, antislop-theme-render]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-PI-CODEX-SOLO-LEARN, C-V5-CARBON-GRILL]

- [x] [ZPT-013] Full `--mode tui` Anti-Slop Overhaul (`K0 = 0%`), Double-Storage/Clone Elimination, B1/B2 Fix & Live `HeadlessAgentBridge` Wiring (`teardown`): finish `src/view_model.rs` slimming (`ViewMessage`/`GoalEdit`/`ViewTurnMode`/`ViewRejection` removed + `tests/view_model.rs`); delete `TuiState.messages: VecDeque<TuiMessage>` double storage by storing `blocks: Vec<ViewBlock>` on `TranscriptMessage` and delegating `TuiState::messages()` zero-copy to `TranscriptState`; delete `retint_spans` + redundant `parse_markdown` (`transcript.rs:698`) + per-frame clones (`shell.rs:492,525,601`); collapse `tui/{workspace,app_workspace,host}.rs` (`3,864 -> <= 2,300` LOC, removing `legacy_subtabs_for`/`fallback_subtabs`), migrate `tui/slash.rs` to `crate::synergy::RemoteWorkspaceSpec`, and fold `directory_picker` path helpers into `navigator.rs`/`chrome.rs`; eliminate all 12+ `push_view_json` raw JSON chat dumps via `src/slash/format.rs`; purge `K0` slop across `approvals.rs` (`K3` target header, `K1` IDs under `v`), `chrome.rs` (quiet lowercase mode pill + live git branch/dirty), `sessions.rs` (relative age + prompt title + async O(1) load), `dashboard.rs`/`dag.rs`, and `transcript.rs` (inline `› ` user prompt, compact `▸ Thought (N lines)`); fix **B1/B2** deleted-workspace atomic `cwd` fallback + `SessionStore` reopen; fix sequential approval auto-focus (`dismissed_request_id`); wire live `SubagentSupervisor`/`HeadlessAgentBridge` into `loop_ops.rs:501` + `Esc Esc` `/rewind`; update `tests/tui_synergy_golden.rs`, `tests/tui_transcript_ux.rs`, `tests/tui_approval_focus.rs`
  - layer: L3
  - teardown: true
  - depends_on: [zpp#ZPP-012, ZPT-012]
  - owned_paths: src/view_model.rs, src/tui/, tests/view_model.rs, tests/tui_synergy_golden.rs, tests/tui_transcript_ux.rs, tests/tui_approval_focus.rs, verify/gates/gate_zpt_v5_antislop_tui.sh
  - oracle: verify/gates/gate_zpt_v5_antislop_tui.sh
  - tier: T2
  - budget: loc<3600
  - est_loc: 2550
  - estimate_basis: view_model slim + zero-copy messages/render/shell perf fixes (~620) + workspace/app_workspace/host collapse & B1/B2 + auto-focus + live bridge (~780) + K0=0% slash/approvals/chrome/sessions/dashboard/transcript anti-slop (~640) + updated golden/UX/approval tests (~390) + gate (~120)
  - capability: [antislop-theme-render, v5-occam-teardown, herdr-adaptive-tui]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-V5-CARBON-GRILL]

- [x] [ZPT-014] TUI L1 Tab & L2 Page Profile Chrome (`V182`-Aligned), 3-State Hibernation Indicator, Profile Switcher & Zero-Tokio `/btw` UX (`src/tui/{chrome,workspace,palette,slash,solo/}.rs`, `tests/tui_v6_profiles_btw.rs`): render Zenterm-parity L1 Tab accent + compact profile pill (`codex·xhigh`) and L2 Page strip showing inherited vs overridden profile badge (`⚡flash`) and calm `◌` (`Hibernated`) / `●` (`BusyBackground`) residency indicators (strict `K0 = 0%` anti-slop discipline, zero floating canvas top-right occlusion per `zenterm` `V182` `Q3`); add `/profile tab <name>` and `/profile page <name|inherit>` slash commands + fuzzy palette switcher triggering live `EffectiveProfile` & 3-state `PageResidency` transitions on Tab/Page switch (never dropping active streams, approvals, or pinned `/btw` state!); wire zero-Tokio `/btw <question>` into `--solo` (compact inline side-question card with `Esc` instant cancel & `/copy btw`) and `--mode tui` (instant side-pane Bento split over parent `Arc<LineageSnapshot>`, zero file copy); lock visual golden, 50-hibernated-page dirty RAM (`<= 128 KiB`, `< 2 ms` wake), and interaction tests in `tests/tui_v6_profiles_btw.rs`
  - layer: L8
  - depends_on: [zpm#ZPM-011, zpp#ZPP-014, zpp#ZPP-017, ZPT-013]
  - owned_paths: src/tui/chrome.rs, src/tui/workspace.rs, src/tui/palette.rs, src/tui/slash.rs, src/tui/solo/, tests/tui_v6_profiles_btw.rs, verify/gates/gate_zpt_v6_profiles_btw.sh
  - oracle: verify/gates/gate_zpt_v6_profiles_btw.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 980
  - estimate_basis: chrome.rs/workspace.rs L1/L2 profile badges & 3-state PageResidency wiring (~330) + palette.rs/slash.rs /profile & /btw routing (~240) + tui/solo/ inline /btw card (~190) + tests/tui_v6_profiles_btw.rs & gate (~220)
  - capability: [tab-page-layered-profiles, two-tier-btw-roslab, antislop-theme-render]
  - canon: [C-ZPI-V6-MEM-PROFILE-SPEC, C-V6-CARBON-GRILL]

## Decisions

- DECIDE extract_new_tui_modules_under_src_tui_dir=true because `src/tui.rs` is already `24,312` LOC; building `theme.rs`, `chrome.rs`, `bento.rs`, and `dashboard.rs` as focused submodules under `src/tui/` keeps every item well under empirical LOC budgets and allows `ZPT-002` (Dual BentoBox) and `ZPT-003` (Dashboard + DAG) to execute in parallel after `ZPT-001`.
- DECIDE preserve_vendor_crossterm_patch=true because `zenpi` carries a pinned `vendor/crossterm` fix for upstream issues `#1126` & `#1142`; `ZPT-001..004` build strictly on top of it and verify key/mouse/IME non-regression in `ZPT-004`.
- DECIDE solo_uses_codex_decstbm_inline_and_reuses_pure_widgets=true because `pi`'s full-history line-array diff triggers full-screen clears on resize/scrollback mutation whereas Codex's `DECSTBM` `insert_history_lines` + bottom live viewport + CSI `?2026` sync output achieves O(viewport height) framing with native terminal scrollback/copy-paste, and directly reusing `composer.rs`/`approvals.rs`/`palette.rs`/`theme.rs`/`render.rs` eliminates widget & security duplication while keeping `src/tui/solo/` 100% isolated from workbench modules.
- DECIDE render_stylesheet_owned_by_render_rs=true because `src/render.rs` is shared across `view_model`, `--mode tui`, and `--solo`; keeping a `Copy` `RenderStyleSheet` in `src/render.rs` (zero `tui` import) built by `TuiTheme::render_style_sheet` eliminates 1990s ANSI literals and `retint_spans` flattening across both TUI modes without creating a reverse dependency.
