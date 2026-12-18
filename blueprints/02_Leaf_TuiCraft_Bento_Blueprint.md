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

## Decisions

- DECIDE extract_new_tui_modules_under_src_tui_dir=true because `src/tui.rs` is already `24,312` LOC; building `theme.rs`, `chrome.rs`, `bento.rs`, and `dashboard.rs` as focused submodules under `src/tui/` keeps every item well under empirical LOC budgets and allows `ZPT-002` (Dual BentoBox) and `ZPT-003` (Dashboard + DAG) to execute in parallel after `ZPT-001`.
- DECIDE preserve_vendor_crossterm_patch=true because `zenpi` carries a pinned `vendor/crossterm` fix for upstream issues `#1126` & `#1142`; `ZPT-001..004` build strictly on top of it and verify key/mouse/IME non-regression in `ZPT-004`.
