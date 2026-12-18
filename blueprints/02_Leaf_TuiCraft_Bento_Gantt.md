# 02_Leaf_TuiCraft_Bento — Read-Only Gantt Projection

> **READ-ONLY PROJECTION** generated from `blueprints/02_Leaf_TuiCraft_Bento_Blueprint.md` (`blueprint_id: zpt`, `sha256: 723b75ea98f7e944`).
> Do not edit manually or parse back as authority (b3ehive Law 1).

- Items: **4** | Accepted `[x]`: **4** | Submitted `[_]`: **0** | Open `[ ]`: **0** | Total Est LOC: **5,500**

| Layer | Mark | ID | Title | Est / Budget | Depends On | Oracle |
|:---:|:---:|:---:|---|:---:|---|---|
| `L2` | `[x]` | `ZPT-001` | Build `src/tui/theme.rs` & `src/tui/chrome.rs` (Visual Craft Overhaul & 2-Row Workspace/Page Chrome): render `zpp#ZPP-001` `DesignTokens` with automatic `COLORTERM=truecolor` detection + 256-color fallback and Dark/Light toggle; replace legacy ANSI 8-color styling & 5-row ASCII logo with a refined 2-row Chrome header (`Row 1`: L1 Workspace pills with accent dots, `ssh` badge, `!N` attention counters, `[+]` action; `Row 2`: `└` connected L2 Page/Worktree tabs with `⎇ branch`, active mode chip `[FREEFORM | PRESET | DAG]`, live CWD chip, and inline rename editor supporting cursor movement, CJK/IME width, `Esc` cancel, and validation hints); enforce explicit mouse press+drag threshold (`>= 2` cells + button held) so single-clicks NEVER initiate drag | `1,240 / loc<2000` | `[zpm#ZPM-001, zpp#ZPP-001]` | `verify/gates/gate_zpt_chrome_theme.sh` |
| `L3` | `[x]` | `ZPT-002` | Build `src/tui/bento.rs` (Dual BentoBox TUI Renderer & Controller — Freeform + Preset): render `BentoLayoutSpec` v1 trees natively in Ratatui (`Freeform` arbitrary binary splits + `Preset(Project|Goal|Learn|Review|Session)` auto-format columns); support interactive splits (`H`/`V`), `Place`, `Balance`, `AddRoot`, `TileGrid`, `Optimize`, keyboard divider resize & mouse divider drag with `k/n` ratio snap and live dimension tooltip, pane `Magnify`/zoom, ephemeral overlay, active-pane accent border + dimmed inactive titles, and instant `Freeform <-> Preset` switching preserving running PTY/agent slots | `1,580 / loc<2400` | `[ZPT-001, zpp#ZPP-001]` | `verify/gates/gate_zpt_bento.sh` |
| `L3` | `[x]` | `ZPT-003` | Build `src/tui/dashboard.rs` (Headless Agent Dashboard & Unicode Relation DAG): consume `zpp#ZPP-002` `AgentGraphSnapshot` v1 and render a zero-PTY-chatter executive overview in TUI — top summary bar (total/running/blocked/waiting-approval/remote-disconnected counts + total token/RSS telemetry), **Independent Agents Grid** (`deg == 0` nodes rendered as crisp equal-height Bento Cards with status dot, role, CWD/host tag, live step, and pending approval badge), and **Connected Relation DAG Canvas** (`|V| >= 2` components rendered with Unicode `╭─╮│╰─╯──▶` Sugiyama layers, orthogonal edge routing, edge-kind labels, pan/scroll, keyboard/mouse node selection, and inline action drawer for Peek Output, Attach Interactive, Approve/Deny, Steer, Retry, and Cancel) | `1,260 / loc<2000` | `[ZPT-001, zpp#ZPP-002, zpp#ZPP-004]` | `verify/gates/gate_zpt_dashboard.sh` |
| `L3` | `[x]` | `ZPT-004` | Wire `src/tui/{mod,theme,chrome,bento,dashboard}.rs` into `src/tui.rs` & `src/view_model.rs` + Ratatui Craft Golden Suite (`tests/tui_synergy_golden.rs`): progressively delegate chrome, theme, dual BentoBox, and Dashboard/DAG rendering out of `src/tui.rs` (`24,312` LOC) without regressing existing slash commands, approvals, or `vendor/crossterm` key/paste/CJK handling; surface reconnect/recovery banners from `src/synergy` snapshots (zero `src/ssh` imports); lock visual craft with deterministic Ratatui `TestBackend` golden renders across Dark/Light, `80×24`/`140×40`/`220×60`, Freeform Bento, 5 Presets, and Mixed Independent+DAG Dashboard | `1,420 / loc<2400` | `[ZPT-002, ZPT-003, zpp#ZPP-004]` | `verify/gates/gate_zpt_closure.sh` |

```mermaid
flowchart LR
    ZPT_001["ZPT-001 [x]"]
    ZPT_002["ZPT-002 [x]"]
    ZPT_003["ZPT-003 [x]"]
    ZPT_004["ZPT-004 [x]"]
    ZPT_001 --> ZPT_002
    ZPT_001 --> ZPT_003
    ZPT_002 --> ZPT_004
    ZPT_003 --> ZPT_004
```
