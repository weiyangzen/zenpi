# `herdr` TUI & Layout Craft — 1:1 Clean-Room Learn Dossier & `zenpi` + `zenterm` Union Spec

> **Reference Repo**: `/Users/wangweiyang/.cache/zenpi-ref/herdr` (read-only)  
> **Pinned Commit**: `fc0f99a5c54e40e60270c4f91c20ebaef03bb924` (`2026-12-05 21:06:09 +0000`, `docs: publish preview documentation`)  
> **Source License**: Apache-2.0 — **strict clean-room behavioral, visual, and architectural contract extraction** (zero verbatim code copy).  
> **Manifest**: [`source_manifest.tsv`](./source_manifest.tsv) (15 primary files + 14 companion shell/config/palette files verified 1:1).

---

## 0. Architectural Premise (`herdr`'s Two-Tier Split)

Before analyzing pixels and widgets, one structural fact explains why `herdr`'s `src/ui/*` is only ~3.5k LOC total yet feels remarkably crisp:

- **Tier 1 — Pure Layout & Surface Engine (`src/ui/*`, `src/layout.rs`, `src/terminal_theme.rs`, `src/popup_size.rs`, `src/app/{agent_view,tab_bar_status,theme_sync,state}.rs`)**: owns geometry calculation, BSP split trees, border-junction composition, adaptive color contrast repair, scrollbar math, tokenized sidebar row resolution, and stateless `TabSurfaceLayout` / `TabSurfaceView` rendering. It draws **zero** global chrome.
- **Tier 2 — Client-Local Chrome Compositor (`src/client/shell/{render,sidebar,agent_sidebar,endpoint_sidebar,endpoint_agents,tabs,composition,mouse,overlays}.rs`)**: wraps the blitted pane surface with the responsive sidebar, single-row tab strip, ephemeral mode bar, floating toasts/popups/overlays, and unified hit-test map (`ShellHitMap`).

**Why this matters**: separating pane-surface layout from shell chrome eliminates layout feedback loops, lets background tabs pre-resize cleanly, keeps hit-testing 100% synchronized with rendered rects (written during the same pass), and prevents TUI state bloat (contrast `herdr`'s modular ~12k-LOC TUI stack vs. legacy `zenpi/src/tui.rs`'s 24,973-LOC monolith).

---

## 1. Visual Grammar & Surface Hierarchy

### 1.1 Border Grammar & Global `LineCell` Junction Composition (`src/ui/panes.rs`)

- **What**: Instead of letting each Ratatui `Block` draw independent boxes (which produces double vertical bars `││`, ugly corners `┐┌`, and broken T-junctions), `herdr` computes pane chrome flags first (`apply_pane_chrome`), then runs a **single global border pass** (`render_pane_borders`) into a sparse `(x, y) -> LineCell { up, down, left, right }` grid.
- **How**:
  1. `PaneBordersConfig` has three modes: `Auto` (default), `Always`, `Off`. `shows_borders(multi_pane)` returns `false` for a **lone pane under `Auto`** — single-pane tabs get 100% edge-to-edge terminal cells with zero border waste!
  2. When `!pane_gaps` (shared dividers), each pane drops `Borders::RIGHT` if it has a right neighbor (`pane_to_right`) and drops `Borders::BOTTOM` if it has a bottom neighbor (`pane_below`). When `!pane_outer_borders`, outer screen edges are stripped too, leaving *only* interior split dividers.
  3. When `pane_gaps == true` and `PaneBordersConfig::Off`, a 1-cell empty gap is carved off the right/bottom of interior panes (`shrink_for_one_cell_gap`) so adjacent borderless panes still breathe visually.
  4. When `pane_gaps == true` and borders are enabled (the default), panes keep independent `Borders::ALL` frames, and focus coloring (`line_touches_pane`) strictly highlights **only the focused pane's own perimeter** — never bleeding onto the neighbor's adjacent wall.
  5. When `!pane_gaps`, `add_split_border_cells` stitches split lines into the `LineCell` map so every intersection resolves to an exact single-line Unicode box glyph: `┼ ┤ ├ ┴ ┬ │ ─ ┌ ┐ └ ┘`. Focused borders paint in `palette.accent`; unfocused borders paint in `palette.overlay0`.
  6. Optional top-border title (`pane_border_title`): only rendered if `Borders::TOP` is present and `pane_width > 4`; reserves 4 cells (corners + 1-space padding on each side), truncates by Unicode display width (`truncate_end` with `…`), styled bold `accent` when focused and plain `overlay0` when unfocused.
- **Why**: Single-line box drawing (`┌─┐│└─┘`) + muted `overlay0` unfocused edges + crisp `accent` focused edges create instant figure-ground hierarchy without heavy double-line or rounded-box visual noise.

### 1.2 Padding, Breathing Room & Stable Scrollbar Gutter (`src/ui/panes.rs`, `src/ui/scrollbar.rs`, `src/client/shell/{sidebar,tabs}.rs`)

| Surface | Spacing / Geometry Contract | Why |
|---|---|---|
| **Sidebar width** | Default `26` cols, drag-clamped `[18, 36]`, collapsed `4` cols (`Compact`) or `0` (`Hidden`), mobile switch `cols <= mobile_width_threshold` | Keeps left navigation lean; never starves main terminal panes on 100–120 col screens |
| **Sidebar right edge** | 1-col dim hairline `│` in `palette.surface_dim` (also the width-drag hitbox) | Separates chrome from terminal without bright vertical bars |
| **Sidebar section split** | Horizontal dim hairline `─` in `surface_dim`; default ratio clamped `[0.1, 0.9]`, min `3` rows per section when `height >= 6` | Lets users rebalance workspaces vs. agents without losing either section |
| **Sidebar row indent** | Primary row: `1`-cell leading pad; continuation rows: `3`-cell indent; worktree children: `   ├─ ` / `   └─ ` (6 cols) with `   │    ` / `        ` continuations; multi-machine workspaces: `+2`-col indent under machine header; `row_gap = 0` default | Visual hierarchy comes from alignment + typography + color weight, not blank-row bloat |
| **Tab pills** | Pill width = `display_width(label) + 4`, min `8` cols, `1`-col gap between pills, centered label | Comfortable click target and breathing room without decorative powerline arrows |
| **Stable scrollbar gutter** | Primary screen reserves right-most `1` col whenever `pane_scrollbars && inner_width > 4` **even before scrollback exists**; alt-screen (`?1049h`, e.g. vim/htop) immediately reclaims that column and restores it on `?1049l` | Eliminates the classic TUI bug where first line of scrollback triggers a PTY column shrink and full line-wrap reflow! |
| **Modals / Popups** | `centered_popup_rect` enforces `4`-col horizontal and `2`-row vertical outer screen margins (min `4×4`); `modal_stack_areas` lays out `Header / Content(Min(0)) / Footer? / Actions?` with uniform `gap` (`1` row); header text inset by `1` col left/right | Prevents modals from colliding with terminal edges or cramming headers into bodies |

### 1.3 Adaptive Terminal Theme & WCAG Contrast Derivation (`src/terminal_theme.rs`, `src/app/state.rs`, `src/app/theme_sync.rs`)

- **What**: `herdr` ships 18 curated Light/Dark palettes (`catppuccin`/`latte`, `tokyo-night`/`day`, `gruvbox`/`light`, `one-dark`/`light`, `solarized`/`light`, `kanagawa`/`lotus`, `rose-pine`/`dawn`, `dracula`, `nord`, `vesper`, plus `terminal`), AND a **host-adaptive `terminal_for_host` engine** that probes the real host terminal and repairs broken contrast mathematically.
- **How**:
  1. **Host Probing Protocol (`terminal_theme.rs`)**:
     - Sends `OSC 10;?` (foreground) and `OSC 11;?` (background), plus optionally `OSC 4;0..255;?` (full 256-color palette). Parses both ST (`ESC \`) and BEL (`0x07`) terminators, `rgb:r/g/b` (1–4 hex digits per channel scaled cleanly via `(v * 255 + max/2) / max`), and `#rgb`/`#rrggbb`/`#rrrrggggbbbb`.
     - Sends `CSI ?996n` (appearance query) and `CSI ?2031h`/`l` (live OS dark/light change subscription); handles `CSI ?997;1n` (`Dark`) and `CSI ?997;2n` (`Light`).
     - Fallback polarity inference from background RGB: BT.601 integer luma `299·R + 587·G + 114·B >= 128_000 => Light`, else `Dark`.
  2. **WCAG 2.1 sRGB Contrast Repair (`Palette::terminal_for_host` in `src/app/state.rs`)**:
     - **Native Canvas Inheritance**: `panel_bg = Reset`, `sidebar_bg = Reset`, `text = Reset` — every palette sets `sidebar_bg: Color::Reset` so the sidebar floats on the terminal's true background instead of creating a muddy two-tone wall!
     - **Active-Row Tint Synthesis**: checks ANSI color 8 (`host.palette[8]`, bright black / `DarkGray`). If `contrast_ratio(foreground, surface) < 3.0` (common on light themes or solarized where bright black collides with text), it sweeps blend weight `w ∈ {10%, 15%, ..., 95%}` blending `background` toward `foreground`. It selects the first candidate satisfying **`contrast(background, candidate) >= 1.3`** (visibly distinct band) AND **`contrast(foreground, candidate) >= 4.5`** (WCAG AA text readability, relaxing to `3.0` only if `4.5` is impossible). This **preserves the host background's exact hue** while guaranteeing legibility.
     - **Decoupled `accent_foreground()` vs. `fill_foreground()`**: if ANSI blue (`palette[4]`) vs. `surface` has `< 4.5` contrast, sets `accent_fg` to `background` (if `contrast(bg, accent) >= 4.5`) else whichever of `#000000` / `#ffffff` has higher contrast. Critically, non-accent semantic fills (e.g., yellow diagnostic banners in `src/ui/status.rs`) use `fill_foreground()` (`panel_bg`, or `surface_dim` if `Reset`), never `accent_fg` — preventing white-on-yellow unreadable badges!
     - **Muted-Text Rescue**: checks ANSI 7 (`overlay0`, `subtext0`, `mauve`) and ANSI 15 (`overlay1`) against `background`. Any color with `contrast(color, background) < 3.0` is reset to `Color::Reset` so muted metadata never disappears on light terminals.
  3. **Host-Adaptive Selection Highlight (`src/ui/panes.rs`)**:
     - Computes selection BG by mixing host background (falling back to `panel_bg`/`surface_dim`) **28%** toward `#ffffff` (when relative luminance `< 0.5`) or `#000000` (when `>= 0.5`).
     - Computes selection FG by picking exact `#000000` or `#ffffff` with higher WCAG ratio against the blended BG, applying `Style::reset().fg(fg).bg(bg)` — one uniform calm band that strips distracting bold/rainbow syntax inside selections.
  4. **Anti-Flicker Polarity Hold (`src/app/theme_sync.rs`)**:
     - When macOS/host flips Dark↔Light, `CSI ?997` arrives *before* the round-trip `OSC 11` new background RGB. `herdr` holds pane appearance propagation up to **750 ms** until `host_terminal_theme.background.inferred_appearance() == host_terminal_appearance` (or deadline expires), eliminating half-dark/half-light flash frames.
- **Why**: Most TUI apps hardcode dark RGB palettes that look broken on Light terminals, or use ANSI `DarkGray`/`Gray` that turns invisible on Solarized/Gruvbox Light. `herdr` guarantees readable WCAG contrast on *every* terminal emulator with zero user config.

### 1.4 Slim Scrollbar Craft (`src/ui/scrollbar.rs`)

- **What**: A 1-column minimalist Unicode bar that disappears completely when `max_offset_from_bottom == 0`.
- **How**:
  - Track glyph: `▕` (right one-eighth block, visually hugging the pane's right edge rather than sitting fat in the middle of the cell).
  - Focus-tiered weight:
    - **Focused pane**: track = `overlay0`, thumb = `overlay1`, thumb glyph = **`▐`** (right half block — crisper grip).
    - **Unfocused pane**: track = `surface_dim`, thumb = `overlay0`, thumb glyph = **`▕`** (ultra-thin whisper).
  - Exact thumb math: `thumb_len = round(viewport_rows * track_height / total_rows).clamp(1, track_height)`; `thumb_top = round(scrolled_from_top * max_thumb_top / max_offset).clamp(0, max_thumb_top)`.
  - Click-vs-Drag precision: clicking on the thumb records `grab_row_offset = row - thumb.top` so dragging never snaps/jumps; clicking on the track centers the thumb around `row`.
- **Why**: Full-block `█` / `░` scrollbars scream "1990s DOS UI" and visually compete with terminal content. Right-aligned hairline `▕` / `▐` preserves a subtle margin between text and border.

### 1.5 Anti-Slop Minimalism — What `herdr` **DELIBERATELY Omits** from Screen

| Omitted Clutter | Exact Code Evidence | Cognitive / Visual Payoff |
|---|---|---|
| **Permanent bottom status bar** | `render_mode_bar` returns `None` whenever `mode == Terminal && endpoint_error.is_none()` (`client/shell/render.rs:41`) | Reclaims 1 full row + removes permanent keybind spam during normal work |
| **Borders on a lone pane** | `PaneBordersConfig::Auto` => `Borders::NONE` when `panes.len() == 1` (`ui/panes.rs:203-204, config/model.rs:896`) | Zero wasted box chrome when only 1 pane is visible |
| **Empty scrollbars** | `should_show_scrollbar` hides bar when `max_offset_from_bottom == 0` (`ui/scrollbar.rs:27`) | Clean right edge when viewing live output |
| **Default right-side tab status widgets** | `UiConfig::default().tab_bar_right = Vec::new()` (`config/model.rs:1223`) | No unsolicited clock/CPU/hostname clutter unless opted in |
| **Machine header & labels in single-machine use** | `endpoints.len() == 1` uses `" spaces"` and passes `machine: None` (`client/shell/render.rs:271`, `agent_sidebar.rs:70`) | Zero "Local ·" noise for local-only users |
| **"online" text on healthy remote machines** | `endpoint_sidebar.rs:603` suppresses `"online"` text, showing only a subtle dot | Healthy state is quiet; only abnormal states (`! auth`, `! error`, `◐ reconnecting`) speak |
| **Duplicate git metadata on worktree children** | `suppress_git_details: indented` (`client/shell/sidebar.rs:687`, `ui/sidebar/tokens.rs:153-161`) + strips `worktree/` prefix | Avoids repeating branch & ahead/behind twice per linked worktree |
| **Redundant tab name in agent rows** | `tab_label` omitted unless `tab_count > 1 || tab.custom_label` (`agent_sidebar.rs:272-274`) | Removes `"· 1"` noise on single-tab workspaces |
| **Mouse buttons when mouse capture is off** | `mouse_capture == false` hides `new`, `menu`, ` + `, ` < `, ` > ` and clears hitboxes (`sidebar.rs:379`, `tabs.rs:32`, `render.rs:324`) | Never renders unclickable dead affordances |
| **Screen dim on fast pickers/menus** | `overlays.rs:45-57` skips `Modifier::DIM` backdrop for `Navigator`, `ContextMenu`, `GlobalMenu` | Keeps context legible while jumping or choosing quick actions |
| **Per-pane double borders / decorative badges** | Single-line `LineCell`, plain ` label `, zero emojis or corner ornaments | Terminal content stays 100% the hero |

---

## 2. Navigation, Multi-Machine / Multi-Agent Sidebar & Tab Surface

### 2.1 Responsive 3-Mode Shell Layout (`src/client/shell/config.rs`, `src/ui/sidebar.rs`)

- **What**: One unified `ClientShellConfig::layout(cols, rows, collapsed, tab_count, sidebar_width)` cleanly partitions the terminal into `{ sidebar, tab_bar, mobile_header, pane_surface }`:
  - **Narrow / Mobile (`cols <= mobile_width_threshold`)**: hides sidebar & tab bar; renders a 2-row top header + full-screen `Navigate` switcher overlay on demand.
  - **Desktop Collapsed**: either `4`-col compact rail (`SidebarCollapsedModeConfig::Compact` — displays `1 ●` workspace numbers/status dots above a `─` divider and compact agent dots below, plus `»` expand chevron at bottom) or `0`-col (`Hidden`).
  - **Desktop Expanded**: resizable left rail (`18..=36`, default `26`) split vertically by `sidebar_section_split` (`expanded_sidebar_sections`, clamped `0.1..=0.9`, minimum `3` rows each) into **Top: Spaces / Machines** + **Bottom: Agents**, with `«` collapse chevron at bottom-right and `new` / `menu` (with `● ` attention dot if updates/notices pending) in the top section's 1-row footer.
- **Why**: Compact 4-column collapsed mode keeps live agent status awareness peripheral on small laptops without sacrificing ~22 columns of code width.

### 2.2 Multi-Machine + Worktree Hierarchy (`src/client/shell/{sidebar,endpoint_sidebar,endpoint_agents}.rs`)

- **What**: Seamlessly scales from 1 local machine to a fleet of Local + SSH remote machines with Git worktrees, without adding extra chrome layers:
  - **Single Machine**: top header `" spaces"`, flat workspaces + grouped worktrees.
  - **Multi-Machine (`endpoints.len() > 1`)**: top header `" machines"`, collapsible machine rows (` ▾ Local`, ` ▾ Build   ●`, ` ▸ GPU   ! auth`), workspaces nested `+2` cols underneath. Offline/reconnecting machines dim their cached workspace/agent rows (`overlay0 + Modifier::DIM`) so the user retains situational awareness while clearly distinguishing stale state.
  - **Worktree Tree Grouping (`workspace_entries`)**:
    - Automatically groups workspaces sharing `worktree.key` whenever *both* a root (`!is_linked_worktree`) and at least one linked child (`is_linked_worktree`) exist.
    - Root displays a right-aligned accent chevron (`▾` / `▸`). Children render with clean tree prefixes (`   ├─ `, `   └─ `).
    - **Collapsed-Group Ergonomics (2 subtle masterstrokes)**:
      1. **Attention Bubbling (`displayed_workspace_status`)**: when a worktree group is collapsed, the parent row's status icon escalates to the **highest-priority status** across parent + all hidden linked children (`Blocked > Done > Working > Idle > Unknown`). Urgent child work is never silently hidden!
      2. **Active-Child Pinning**: if the currently focused workspace is a linked child inside a collapsed group, that *one* active child stays visible under the parent as `   └─ `, so the user never loses orientation.

### 2.3 Declarative Tokenized Row Engine & Fair Width Allocator (`src/ui/sidebar.rs`, `src/ui/sidebar/tokens.rs`, `src/config/sidebar.rs`)

- **What**: Both Spaces and Agents sidebar items are rendered from declarative 2D token templates (`Vec<Vec<Token>>`) rather than hardcoded `format!` strings.
- **How**:
  - **Default calm templates**:
    - Spaces: `[["state_icon", "workspace"], ["branch", "git_status"]]` (`row_gap = 0`)
    - Agents: `[["state_icon", "machine", "workspace", "tab"], ["agent"]]` (`row_gap = 0`), plus optional `rows_by_agent` overrides (e.g. bespoke row for `pi` or `claude`).
  - **Conditional Rules (`first match wins`)**: any token can declare base styling (`fg`, `bold`, `dim`) plus ordered `rules` matching `equals`, `contains`, `gt`, `lt`, etc. — including **`hide = true`** (e.g., hide `machine` when `equals = "Local"`).
  - **Auto-Elision & Smart Separators**: missing/hidden tokens vanish cleanly; rows whose tokens all resolve to `None` are dropped entirely (shrinking item height dynamically!). Separator between adjacent visible tokens is `" "` immediately after `StateIcon` or immediately before `GitStatus`, and `" · "` everywhere else (colored muted `overlay0`).
  - **Fair Width-Budget Allocator (`resolved_token_spans`)**:
    1. Partition tokens into **fixed** (`StateIcon`, `GitStatus { ahead, behind }`) and **flexible** (text tokens).
    2. If minimum required width (all fixed widths + 1 cell per flexible token + separators) exceeds `max_width`, drop flexible tokens **from left to right** (achieved by resetting flexible flags and greedily re-enabling from the **rightmost** token backwards — preserving the highest-specificity leaf token like `tab`/`agent` over `machine`).
    3. Give every surviving flexible token a 1-cell floor, then distribute remaining budget **round-robin +1 cell per pass** across flexible tokens that haven't reached their full `display_width`.
    4. Truncate each surviving flexible token via `truncate_end(text, budget)` (`unicode-width` aware, single `…`).
    5. Conditional token style patches preserve exact overrides even after truncation and can explicitly *remove* theme modifiers (`bold = false`, `dim = false`).
- **Why**: Narrow sidebars (18–26 cols) break naive concatenation catastrophically. Round-robin fair budgeting + right-biased shedding ensures neither a long machine name nor a long branch name ever obliterates the workspace or status badge.

### 2.4 Calm Agent Status Taxonomy & Attention Priority (`src/client/shell.rs`, `src/app/api_helpers.rs`, `src/app/agent_view.rs`)

| Canonical Status | Derivation `(AgentState, seen)` | Priority | Color Token | `Dots` (default) | `Symbols` (colorblind-safe) |
|---|---|---|---|---|---|
| **`blocked`** | `(Blocked, _)` | **4** (highest) | `palette.red` | `●` | `×` |
| **`done`** | `(Idle, false)` — finished unseen! | **3** | `palette.teal` | `●` | `✓` |
| **`working`** | `(Working, _)` | **2** | `palette.yellow` | `●` | `◐` |
| **`idle`** | `(Idle, true)` — seen & idle | **1** | `palette.green` | `○` | `○` |
| **`unknown`** | `(Unknown, _)` | **0** | `palette.overlay0` | `·` | `·` |

- **Key craft insight**: Splitting `Idle` by **`seen: bool`** into **`done` (unseen completion, priority 3, teal `●`)** vs **`idle` (seen, priority 1, green `○`)** solves the #1 multi-agent UX pain point — distinguishing *"finished while I was looking elsewhere, needs my review"* from *"quiet background shell I already saw"*.

### 2.5 Tab Surface & Hardened Tab-Bar Status Pipeline (`src/ui/tab_surface.rs`, `src/client/shell/tabs.rs`, `src/app/tab_bar_status.rs`)

- **Stateless `TabSurfaceLayout` / `TabSurfaceView` (`tab_surface.rs`)**:
  - `compute_tab_surface_for` outputs `{ target, pane_infos, split_borders }` without mutating view caches; `render_tab_surface`, `tab_surface_hyperlinks` (OSC-8 extraction), and `tab_surface_cursor` all consume `TabSurfaceView`.
  - **CJK IME Cursor Reveal**: `tab_surface_cursor` suppresses host cursor during synchronized output (`?2026h`) or scrollback, yet optionally overrides hidden-cursor TUIs (like agent CLIs) when `reveal_hidden_cursor_for_cjk_ime` is active so OS CJK IME candidate windows anchor at the exact cursor cell!
- **Tab Strip Ergonomics (`tabs.rs`)**:
  - `hide_tab_bar_when_single_tab` (configurable) + `Top` / `Bottom` placement.
  - Focused tab: `fg = accent_foreground()`, `bg = accent` (+ `BOLD` if custom-labeled). Unfocused tab: `fg = overlay1`/`overlay0`, `bg = surface0`. Zoomed tab appends `" Z"`.
  - Overflow handling: `centered_tab_scroll` keeps the active tab near the visual center; `max_tab_scroll` computes the **longest fully visible suffix** (never leaving an awkward truncated sliver at the end); renders ` < ` / ` > ` buttons (when `mouse_capture`) plus subtle `…` overflow hints and a `│` accent drop cursor during drag reorder.
- **Hardened Async Right-Status Pipeline (`tab_bar_status.rs`)**:
  - Segments: `Zoom`, `Hostname`, `Datetime` (1 s tick), literal `Text`, and external `Command { interval_seconds, timeout_seconds }` (capped at `MAX_TAB_BAR_RIGHT_ENTRIES`).
  - **Concurrency & Lifecycle Safety**: monotonic `tab_bar_status_generation` discards stale completions after config reload; `TabBarCommandRuntime::drop` aborts the Tokio task **and synchronously kills its OS process group** (`StatusCommandGuard::terminate`) so reloaded/timed-out shell commands never leak zombie children; in-flight commands suppress scheduling a second timer deadline.
  - **Terminal-Injection Defense**: `read_last_output_line` streams stdout in bounded `4096`-byte line buffers (draining arbitrarily huge output safely and keeping only the final line), passes it through a full ECMA-48 state-machine stripper (CSI, OSC, DCS/SOS/PM/APC ST-strings, intermediate ESC, CAN/SUB), strips Unicode Bidi overrides (`U+202A..202E`, `U+2066..2069`) and zero-width format controls (`U+200B..200F`, `FEFF`, tag chars), caps at `80` chars, and hides the entire right status cluster cleanly if remaining width `< MIN_TAB_STRIP_WIDTH`.

---

## 3. Pane Layout, Focus Framing & Interaction Craft

### 3.1 BSP Split Tree Ergonomics (`src/layout.rs`)

- **What**: Clean, pure-geometry binary space partition tree (`TileLayout { root: Node, focus: PaneId, prev_focus: Option<PaneId> }`) with zero Ratatui render coupling.
- **How**:
  - **Insulated `prev_focus` MRU History**: only real focus moves (`set_focus`) update `prev_focus`. Tree edits (`split_pane`, `close_pane`, unfocused `insert_pane_near`, `resize_pane`) take explicit target IDs and never touch `prev_focus`. Closing the focused pane (`close_focused`) returns focus to `prev_focus` if still alive (consuming it once so repeated closes fall back cleanly to preorder neighbor order). Rollback of a failed PTY spawn leaves focus & history untouched!
  - **Zero-Flicker Predictive Spawn Sizing (`panes_after_split` + `new_pane_terminal_size` + `new_layout_terminal_sizes`)**: before spawning a PTY in a new split or layout, `herdr` computes the *exact post-split inner rect minus borders & scrollbar gutter* without mutating the tree, launching the child shell/agent at its final `(rows, cols)` on frame 0 — zero startup `SIGWINCH` reflow artifacts.
  - **Overlap-First Directional Focus (`find_in_direction`)**: ranks candidate panes in direction `Left/Right/Up/Down` by tuple `(edge_distance, Reverse(overlap_amount), center_distance, layout_index)` — moving left from a tall pane adjacent to a tiny top pane + large bottom pane reliably picks the pane sharing the largest border, not an arbitrary tree-order first leaf.
  - **Smart Edge-Fallback Keyboard Resize (`resize_focused`)**: searches splits matching the target axis whose perpendicular span overlaps the focused pane and lies within `<= 1` cell of the requested edge; if the pane sits on an outer screen edge (no split on that side), transparently falls back to the **opposite edge's split** (so shrinking left from the leftmost pane shrinks its right border — matching user intuition!). Ratios sanitize `NaN`/`Inf` to `0.5` and clamp to `[0.1, 0.9]`.
  - **Background Tab Pre-Resizing (`ui.rs`)**: terminal resize propagates to inactive tabs via `resize_background_tab_panes`, respecting `direct_attach_resize_locks` so directly-attached external clients don't fight over PTY size.

### 3.2 Status Bar, Toasts & Modal/Popup Sizing (`src/ui/status.rs`, `src/ui/widgets.rs`, `src/popup_size.rs`, `src/client/shell/{render,overlays}.rs`)

- **Ephemeral Mode Bar (`client/shell/render.rs`)**:
  - Hidden in `Terminal` mode (0 rows).
  - Appears on the bottom row (reusing `tab_bar` slot if `tab_bar_position == Bottom`, else overlaying bottom row of `pane_surface` while preserving underlying cells via `restore_mode_bar`) ONLY in `PREFIX`, `NAVIGATE`, `RESIZE`, `COPY` (including inline `/` and `?` search input with `cur/total` match counter), or `ERROR`.
  - Left pill uses bold inverted `accent` (or `mauve` for `RESIZE`), followed by sparse `key` (`accent` bold) + `label` (`overlay0`) pairs; right side optionally shows `" update ready"` only in `NAVIGATE`.
- **Collision-Aware Toasts & Diagnostics (`ui/status.rs`, `ui.rs`)**:
  - Copy feedback toast: `3`-row bordered box (`green` border, `●` + bold text, `6` configurable corners/edges). `copy_feedback_offset_for_toast` checks exact rectangle overlap with active notification toast and shifts vertically by `toast_rect.height` — toasts never stack blindly on top of each other.
  - Config diagnostic banner: right-aligned 1-row per non-empty line in bold `fill_foreground()` on `palette.yellow`.
- **Dual-Unit Popup Sizing (`popup_size.rs`)**:
  - `PopupSize::{Cells(u16), Percent(u8)}` (`1%..=100%`) with strict Serde + JSON Schema (`"80%"` vs integer `120`).
  - `resolve_popup_geometry` defaults to `50% × 50%`, enforces outer min `6×4` (returns `None` if terminal is smaller), centers in `pane_surface`, subtracts 1-cell border (`outer - 2`), and reserves a 1-cell right scrollbar lane whenever `inner_width > 4`.
- **Modal Stack & Backdrop Discipline (`widgets.rs`, `overlays.rs`)**:
  - `centered_popup_rect` + `modal_stack_areas` standardize every modal into clean Header / scrollable Content (with optional `▐` scrollbar) / Footer hint strip / Action buttons (` esc close `, ` ↵ continue `).
  - Blocking dialogs dim the underlying canvas (`Modifier::DIM`); quick-jump Navigator (`max 116×42`) and Context/Global menus keep the canvas un-dimmed for speed and context retention.

### 3.3 First-Class Mouse, Resize & Click-vs-Drag Interaction (`src/client/shell/mouse.rs`, `composition.rs`)

- **Deterministic Z-Order Hit Dispatch**:
  `Onboarding/ReleaseNotes/Announcement` → `URL-click hold` → `Active pane mouse gesture` → `Popup pane` → `Ctrl+Click OSC-8 link` → `Notification toast` → `Mobile controls` → `Active ChromeDrag` → `Press-to-drag promotion` → `Selection drag/finish` → `Context menu / Right-click` → `Scroll wheel` → `Chrome controls (toggle > divider > section divider > scrollbars > sort toggle > machine > launcher > new > tabs > workspaces > agents > pane scrollbar > pane split > pane click)`.
- **Explicit Click-vs-Drag Promotion**:
  - Left-down on a workspace or tab stores `ClientWorkspacePress` / `ClientTabPress { start_column, start_row }` — it does **not** immediately drag.
  - Only when `MouseEventKind::Drag` moves `max(|dx|, |dy|) >= 1` does it promote to `ClientChromeDrag::{Workspace, Tab}` and paint live drop indicators (`─` horizontal accent line for workspaces, `│` vertical accent bar at tab midpoint for tabs). Worktree parent drags move the entire parent+children block atomically (`WorkspaceMoveBlock`); linked worktree children cannot be detached by drag.
  - Releasing without drag executes a clean click focus/select.
- **Smooth Throttled Drag & Stale-Topology Protection**:
  - Split divider drag records `grab_offset = hit.pos - pointer` so the divider never jumps by 1 cell on press; validates `pane_surface_topology_signature(surface) == hit.topology_signature` on every drag event so concurrent split/close aborts the drag cleanly instead of mutating the wrong tree path!
  - Both split drags and pane scrollbar drags throttle RPC dispatch to **33 ms (~30 Hz)** during motion and guarantee a final exact flush on `MouseUp`.
  - Sidebar width divider supports **double-click (`<= 350 ms`) to reset to configured default width**; single drag clamps `[min, max]` and persists user preference.
  - Text selection supports double-click word selection, wheel-scroll-while-selecting, **edge-drag autoscroll** (`30 ms` tick, 3–15 lines based on overshoot distance), and **16 ms (~60 FPS) repaint coalescing** (`SELECTION_REPAINT_INTERVAL`).
  - Right-click checks `right_click_passthrough` + configured passthrough modifiers before falling back to context menus (workspace / tab / pane); mouse wheel over the tab strip cycles `PreviousTab` / `NextTab`.

---

## 4. Agent View & Background Agents

### 4.1 Programmable Agent View Projection (`src/app/agent_view.rs`, `src/client/shell/agent_sidebar.rs`)

- **What**: Decouples *"which agents exist"* from *"which agents are currently surfaced and in what order"* via a bounded, safe declarative filter/sort AST (`AgentViewSetParams`) that plugins or views can install as `agent_view_override`.
- **How**:
  - **AST & Hard Safety Bounds**: `All`, `Any`, `Not`, `Eq`, `In`, `Exists` over builtins (`Status`, `WorkspaceId`, `TabId`, `PaneId`, `Agent`, `Seen`, `StateChangeSeq`) and custom `$token` fields. Validated up front against strict limits (`depth <= 8`, `nodes <= 64`, `in_values <= 32`, `sort_fields <= 8`, `source <= 120`, `label <= 32`, token `[A-Za-z0-9_-]{1,32}`).
  - **Live Context Expressions**: supports `AgentViewContext::{CurrentWorkspaceId, CurrentTabId}` — type-checked strictly against field compatibility and re-evaluated dynamically as the user switches workspaces/tabs.
  - **Canonical Fallback Sort**: when no override sort is active, `AgentPanelSort::Priority` sorts by `(Reverse(tab_attention_priority(state, seen)), Reverse(last_agent_state_change_seq))` — bubbling blocked agents first, then unseen completions (`done`), then active workers, tie-broken by most recent state transition!
  - **Visual Feedback**: when a custom view is active, the `agents` section header replaces `"grouped"`/`"priority"` on the right with the view's `label` in bold `palette.accent` and disables the manual sort click-toggle so state is never ambiguous; empty filtered views show a dim `" no matching agents"` hint instead of blank space.

### 4.2 Background / Suspended Interactive Agents (`src/pane/background_agent.rs`)

- **What**: **Crucial architectural contrast**: `herdr` does *not* have a headless non-PTY agent host like `zenpi`'s `remote/headless_host.rs` + `synergy/agent_graph.rs`. Every agent in `herdr` lives inside a PTY pane. `pane/background_agent.rs` solves the orthogonal **Unix job-control** problem: when a user presses `Ctrl-Z` to suspend an interactive agent (or runs a foreground shell command in front of it), naive foreground process detection treats the agent as exited and wipes its session ID, label, and hook authority.
- **How**:
  - Tracks `AgentProcess { pid: u32, start_token: u64 }` (`start_token` = OS process start time/generation, preventing false matches on PID reuse).
  - **Zero-Render-Cost Lazy Probing**: OS liveness (`live_group(shell_pid, pid, start_token)`) is *only* queried when the foreground probe loses the active agent (`agent_missing == true`), never on frame render.
  - **4-State Tracker (`AgentJobStatus`)**:
    - `Background`: process is alive in a process group distinct from both `shell_pid` and `foreground_group` → hold identity & hook authority intact, keep rechecking (`in_background() == true`) even when hook authority would otherwise skip polling.
    - `ExitedInBackground`: held process died while stopped/backgrounded → cleanly report exit.
    - `ReplacedInFront`: a different process of the same agent kind took the foreground (`pid` or `start_token` differs) → keep holding until old agent's exit settles.
    - `Unknown`: untracked, still foreground, or exited cleanly in front.
- **Why**: This is directly complementary to `zenpi` — `zenpi` handles headless managed agents natively, AND adopting `herdr`'s `(pid, start_token)` job-control tracker protects `zenpi`'s embedded PTY/worktree shell panes when users `Ctrl-Z` external CLIs (`claude`, `codex`, `opencode`, `pi`)!

### 4.3 Switching Between Agent Overview & Interactive Terminal / Chat

`herdr` provides **three zero-friction transitions** without jarring full-screen mode jumps:
1. **Persistent Peripheral Agent Rail (Sidebar Bottom)**: 1 click (or `Navigate` mode) jumps straight across machines/workspaces/tabs to the agent's live pane, automatically scrolling the sidebar to reveal its workspace.
2. **Instant `" Go to "` Navigator Overlay (`overlays.rs:698`)**: non-dimmed fuzzy finder (`max 116×42`) over all machines, workspaces, and agent panes with 1-key status filter (`Blocked / Working / Idle / Done`), mouse hover-preview, and single `Enter`/click focus jump.
3. **Transient Floating Popup Pane (`popup_size.rs` + `composition.rs:562`)**: opens an interactive terminal overlay centered over `pane_surface` (e.g., 80%×60%) without disturbing the active split tree, and closes straight back to the previous pane.

---

## 5. Exact Union Spec — `herdr` × `zenterm` × `zenpi` ("和当前 zenpi + zenterm TUI 并集优化")

### 5.1 Forensic Baseline of Current `zenpi` TUI Stack (Verified in `/Users/wangweiyang/GitHub/zenpi`)

| Area | Current Files & LOC | Current Reality / Pain Point |
|---|---|---|
| **Legacy Monolith** | `src/tui.rs` (**24,973 LOC**) | Still the active default (`synergy_mode_active: false` at `src/tui.rs:3163`!). Eats **5 top rows + 1 permanent bottom status row** (`src/tui.rs:10472-10480`) = 6 rows of chrome before content even starts! |
| **Duplicated Layout** | `src/layout.rs` (**1,767 LOC**) vs `src/synergy/bento.rs` (**2,541 LOC**) | Legacy `layout.rs` still owns `TabId` presets & responsive rules duplicated/bridged into `synergy/bento.rs` + `tui/bento.rs` (2,691 LOC). |
| **Modular Synergy TUI (zenterm-aligned)** | `src/tui/{chrome,bento,dashboard,theme,bootstrap}.rs` (**8,105 LOC**) + `src/synergy/{bento,agent_graph,tokens,durable,mod}.rs` (**6,490 LOC**) | Strong domain features already built (2-row L1 Workspace + L2 Page/Worktree chrome, Freeform + 5-Preset dual BentoBox, Headless Agent Dashboard + Sugiyama Relation DAG, OKLCH `DesignTokens`, hardened SSH fleet/recovery) — **but marooned behind `synergy_mode_active: false`** and lacking `herdr`'s host-adaptive theme, calm minimalism, and ergonomic sidebar/border/mouse polish! |

### 5.2 Union Decision Matrix: ADOPT / KEEP / DELETE

| Category | Decision | Concrete Scope & Target Module in `zenpi` | Why (Payoff) |
|---|---|---|---|
| **ADOPT from `herdr`** | **Host-Adaptive Terminal Theme & WCAG Contrast Repair** | Extend `src/tui/theme.rs` + `src/synergy/tokens.rs` with `OSC 10/11/4` + `CSI ?996n/?2031h` probing, `750ms` polarity hold, native `Reset` canvas option, hue-preserving active-row tint sweep (`bg >= 1.3`, `fg >= 4.5`), `accent_fg` vs `fill_fg` split, and 28%-blend selection highlight | Makes `zenpi` look native and WCAG-readable on *every* dark/light terminal automatically |
| **ADOPT from `herdr`** | **Global `LineCell` Border Lattice + `Auto` Borderless Lone Pane** | Upgrade `src/tui/bento.rs` pane renderer to compose shared/gapped single-line `LineCell` junctions (`┼├┤┬┴`) and default to `Borders::NONE` when a page has 1 pane (`PaneBordersConfig::Auto`) | Eliminates double-wall box noise and gives single-pane Chat/Term 100% edge-to-edge clarity |
| **ADOPT from `herdr`** | **Zero Permanent Bottom Status Bar (Ephemeral Mode Bar Only)** | Remove legacy 1-row footer; render a 1-row mode bar *only* in `Prefix / Navigate / Resize / Copy / Error` states; add collision-aware copy/notification toasts (`status.rs` contract) | Immediately reclaims vertical space and removes constant visual noise |
| **ADOPT from `herdr`** | **Calm 5-State Agent Status & `Dots`/`Symbols` Toggle + Attention Priority** | Align `StatusTone` & Dashboard/Chrome badges to `(Blocked=4 red, Done[unseen]=3 teal, Working=2 yellow, Idle[seen]=1 green, Unknown=0 overlay0)` with `●/○/·` default & `×/◐/✓/○/·` colorblind mode; bubble max priority onto collapsed worktree groups | Separates "done & unseen" from "already seen idle"; instantly scannable without emoji bloat |
| **ADOPT from `herdr`** | **Collapsible Compact Rail + Tokenized Fair-Width Row Engine + Quick `"Go to"` Navigator** | Add optional toggleable left sidebar rail (`26` cols expanded / `4` cols compact / `0` hidden) using fair round-robin token budgeting (`resolved_token_spans`) for multi-machine + worktree + live agents, plus non-dimmed fuzzy `"Go to"` overlay | Gives `zenpi` effortless fleet+agent switching at 1 keystroke/click without crowding L1/L2 chrome |
| **ADOPT from `herdr`** | **Slim Right-Edge Scrollbar (`▕`/`▐`) + Stable Alt-Screen Gutter** | Add 1-col right-edge scrollbar (`▕` track, `▐` focused thumb, hidden when `max_offset == 0`) with pre-reserved primary-screen gutter reclaimed on `?1049h` and grab-offset drag math | Zero PTY reflow on first scrollback line; refined modern TUI feel |
| **ADOPT from `herdr`** | **BSP Ergonomics & First-Class Mouse Polish** | Merge `prev_focus` MRU isolation, predictive `panes_after_split` PTY pre-sizing, overlap-first directional nav, edge-fallback keyboard resize, `33ms` throttled split/scrollbar drags with `topology_signature` guard, `350ms` double-click reset, and `mouse_capture`-aware chrome hiding into `src/synergy/bento.rs` + `src/tui/bento.rs` + `src/tui/chrome.rs` | Eliminates startup PTY flicker, drag-jump bugs, and unclickable chrome when mouse capture is off |
| **ADOPT from `herdr`** | **Dual-Unit `PopupSize` + `modal_stack_areas` + Hardened Async Status Segments** | Adopt `Cells(u16)/Percent(u8)` popup geometry (for ephemeral floating terminal/approval/inspector popups), standardized modal stack layout, and process-group-safe ECMA-48/Bidi-scrubbed right-header segments | Uniform, leak-proof modals and optional status pills |
| **ADOPT from `herdr`** | **PTY Job-Control Background Agent Tracker (`pid + start_token`)** | Add to `zenpi`'s interactive PTY/worktree shell layer alongside headless host | Preserves detected CLI agent identity across `Ctrl-Z` suspensions without per-frame polling |
| **KEEP from `zenterm` / `zenpi`** | **2-Layer L1 Workspace + L2 Page/Worktree Chrome (`src/tui/chrome.rs`)** | Keep `TwoLayerTabBar` (Row 1: Workspaces + SSH/env/attention badges; Row 2: Main/Term/Worktree tabs + branch/dirty + mode chip) — slimmed down with `herdr`'s centered overflow scroll, `hide_when_single_tab` option, and calm color hierarchy (**2 rows max, down from legacy 5 rows!**) | Preserves `zenterm`'s superior workspace/worktree mental model |
| **KEEP from `zenterm` / `zenpi`** | **Freeform + 5-Preset Dual BentoBox (`src/synergy/bento.rs`, `src/tui/bento.rs`)** | Keep zero-restart `Freeform <-> Preset(Project/Goal/Learn/Review/Session) <-> Dashboard` switching, `Magnify`, `Overflow Dock`, and `Ephemeral` promote-to-tree | Surpasses `herdr`'s BSP-only tiling with structured workflow presets |
| **KEEP from `zenterm` / `zenpi`** | **Headless Agent Dashboard & Sugiyama Relation DAG (`src/tui/dashboard.rs`, `src/synergy/agent_graph.rs`)** | Keep isolated cards grid + Sugiyama ranked multi-agent relation DAG (`spawn`, `depends_on`, `handoff`, `worktree_of`, `shared_goal`, `[CYCLE]`) + inline Peek/Approve/Deny/Steer drawer — upgraded with `herdr`'s bounded filter AST & `(Idle,!seen)->done` priority | Unique swarm-native superpower `herdr` lacks completely |
| **KEEP from `zenterm` / `zenpi`** | **Owned Rust `pi` Chat / Tool / Approval UX & Auth Bootstrap (`src/tui/bootstrap.rs`, `src/remote/*`)** | Keep native structured chat transcript, streaming tool cards, hash-verified approval prompts, and first-run `auth_gate` | First-class agent interaction instead of raw PTY-only scraping |
| **KEEP from `zenterm` / `zenpi`** | **Hardened SSH Fleet & Disconnect Scene Recovery (`src/ssh/*`, `src/synergy/durable.rs`)** | Keep known-hosts verification, reconnect backoff, durable scene restore, and `RemoteHostSummary` banners — styled with `herdr`'s quiet-online / dimmed-stale / `! auth` convention | Production remote reliability with calm presentation |
| **DELETE / PRUNE from legacy `zenpi`** | **24.9k-LOC `src/tui.rs` Legacy Monolith** | Promote modular Synergy shell (`src/tui/{chrome,bento,dashboard,theme,sidebar,modals,status,shell}.rs`) to be the **sole** TUI entrypoint; extract only owned `pi` chat/input/approval/transcript-browser widgets into dedicated modules, then delete the legacy renderer/event spaghetti | Eliminates ~18k+ LOC of unmaintainable duplicate UI code |
| **DELETE / PRUNE from legacy `zenpi`** | **`synergy_mode_active: false` Dead Sidecar Toggle** | Remove the dual-mode boolean (`src/tui.rs:3023, 3163, 7850, 8545, 10449, 14024-14058`) completely — one unified TUI shell | Ends split-brain maintenance and guarantees every bugfix hits production |
| **DELETE / PRUNE from legacy `zenpi`** | **Duplicated `src/layout.rs` (1,767 LOC)** | Fold remaining `TabId` / breakpoint / preset definitions into `src/synergy/bento.rs` as the single source of truth; delete `src/layout.rs` | Single geometry engine for Freeform, Preset, and headless API |
| **DELETE / PRUNE from legacy `zenpi`** | **Legacy 5-Row Header, Permanent Footer, Noisy Borders & Redundant Legacy Views** | Delete legacy `render_workspace_tabs` 5-row header, permanent bottom bar, redundant status lines, heavy box-in-box borders, and legacy duplicate pickers replaced by the unified `"Go to"` Navigator + `Dashboard` | Cuts baseline vertical chrome from **6 rows → 1–2 rows** (up to +5 rows of real content on 24–40 row terminals!) |

### 5.3 Target Unified Surface Blueprint (Visual Contract)

```text
┌─ Optional Left Rail (0 / 4 compact / 26 expanded) ─┬─ L1 Workspaces (1 row, calm pills, quiet online) ───────────┐
│  spaces / machines                                 │ [ Local ]  gpu-box  prod !auth            [+]   14:32  Z    │
│  ▾ Local                                           ├─ L2 Pages / Worktrees (1 row, auto-hide if single tab) ─────┤
│    ● zenpi          (active_row_bg, bold text)     │ [ Main · feat/tui ]  Term  wt/auth ○  [+]      [Freeform]   │
│      ├─ ● auth      (worktree child, no dup git)   ├─ Pane Surface (Auto: borderless if 1 pane; LineCell if 2+) ─┤
│      └─ ○ fix-ssh                                  │                                                            ▕│
│  ▾ gpu-box         ●                               │   Owned Rust `pi` Chat / Tool / Approval Pane              ▐│
│    ◐ train-v4                                      │   — OR — Freeform / 5-Preset BentoBox                      ▐│
│    new · Local                             ● menu  │   — OR — Headless Agent Dashboard + Sugiyama Relation DAG  ▕│
│───────────────────────── (dim surface_dim hairline)│                                                            ▕│
│  agents                                  priority  │   (Right-most 1 col: stable slim scrollbar,                ▕│
│  ● zenpi · auth          (red: blocked, prio 4)    │    reclaimed automatically on alt-screen ?1049h)           ▕│
│    pi                                              │                                                            ▕│
│  ● gpu-box · train       (teal: done unseen, 3)    ├─────────────────────────────────────────────────────────────┤
│    worker-2                                        │  [Ephemeral 1-row Mode Bar: ONLY in Prefix/Nav/Resize/Copy] │
│  ● zenpi · Main          (yellow: working, 2)    « │  (0 rows in normal Terminal / Chat typing mode!)            │
└────────────────────────────────────────────────────┴─────────────────────────────────────────────────────────────┘
```

### 5.4 Quantitative Chrome & Quality Targets for the Union Implementation

1. **Vertical Chrome Budget**: reduce normal-mode non-content rows from **6 rows** (legacy `src/tui.rs`: 5 header + 1 footer) to **2 rows** (L1 + L2) or **1 row** (when `hide_tab_bar_when_single_tab` active), with **0 rows** of permanent bottom status bar.
2. **Contrast Guarantee**: every text/surface pair in adaptive host mode meets **WCAG >= 4.5:1** (fallback `>= 3.0:1`), active-row separation `>= 1.3:1`, and muted text `>= 3.0:1` against real host BG via `OSC 10/11/4`.
3. **Zero-Flicker Invariants**: predictive `panes_after_split` PTY sizing on spawn; pre-reserved primary scrollbar gutter (zero reflow on first scrollback); `750 ms` dark/light transition hold; `33 ms` throttled mouse split/scrollbar drag with topology signature check.
4. **LOC Reduction**: consolidating `src/tui.rs` (24,973 LOC) + `src/layout.rs` (1,767 LOC) into the unified Synergy TUI shell removes >18,000 LOC of duplicated legacy TUI/layout code while raising craft above both `herdr` and `zenterm` individually.
