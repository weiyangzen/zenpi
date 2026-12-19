# Zenpi v4 Refactor & Occam's Razor Specification (`zenkit-labs-zenpi-refactor-v4`)

> **Authority**: Companion refactor canon extending `blueprints/ZENPI_V3_SYNERGY_SPEC.md` (`v0.2.0`) for **`zenpi v0.3.0`**.  
> **Inputs Fused**:
> 1. **1:1 Clean-Room Learn of `herdr`** (`Docs/learn/herdr/HERDR_TUI_1TO1_LEARN.md`, pinned commit `fc0f99a5c54e40e60270c4f91c20ebaef03bb924`, Apache-2.0, 29 verified files in `Docs/learn/herdr/source_manifest.tsv`).
> 2. **Internal Self-Grill & Coupling Audit** (`169,233` LOC `src/` + `97,720` LOC `tests/` = `266,953` LOC).
> 3. **Independent Business Occam's Razor Audit (`gpt-6.3-astra`, `xhigh`, read-only repo inspection)** focused strictly on `zenpi` product scope, TUI UX, and Rust architecture.
> 4. **Visual Anti-Slop Discipline**: zero permanent keybind/telemetry noise (`K0 = 0%`), native canvas breathing room, focus-tiered contrast, and live populated panes by default.

---

## 1. Core Product Identity (The Six Non-Negotiable Jobs)

Everything inside `zenpi` MUST serve one of six product workflows:
1. **Talk to an owned Rust `pi` coding agent** (1:1 faithful to `../pi-mono` `bbb61e34a`, multi-provider streaming, tools, sessions, branching, compaction, skills/extensions).
2. **Inspect and approve sensitive workspace mutations** (`stale_preview` digest verification, default-deny focus, diff review, denial feedback).
3. **Work fluidly across projects, git worktrees, files/diffs, and live embedded PTY shells** inside a calm, `herdr × zenterm` default TUI (Freeform + Preset dual BentoBox).
4. **Orchestrate and observe up to 2,000 lightweight headless agents** (`--mode headless` LF-JSONL at `idle rss_mib_p99 <= 6.5 MiB`) via a responsive Dashboard + Unicode Sugiyama Relation DAG.
5. **Connect to explicit SSH hosts and recover interrupted sessions** (`~/.ssh/config`, `ProxyJump`, fail-closed `known_hosts` TOFU/MITM, non-blocking reconnect, durable UDS/ring + `from_sequence` lossless resume).
6. **Interop seamlessly with `zenterm`** (`BentoLayoutSpec` v1, `AgentGraphSnapshot` v1, `HeadlessAgentBridge` v1) and optional `--features remote` Android/desktop host.

Everything that competes with or dilutes these six jobs is **pruned aggressively**.

---

## 2. Maximum Business Occam's Razor ("最大化铲屎") Cut List

### 2.1 Hard-Delete Disposable & Competing-Product Modules (11 Files, `-9,769` Gross `src/` LOC + `-4,511` Obsolete Test LOC)

| Module | Current LOC | Disposition | Compatibility Guardrail |
|---|---:|---|---|
| `src/diagnostics.rs` | 155 | **HARD DELETE** | Zero `src/` callers; delete `tests/diagnostics.rs` (63 LOC) |
| `src/persona.rs` | 87 | **HARD DELETE** | Stop silent MBTI `INTJ` system-prompt injection (`src/core.rs:5134`); keep historical `persona_selected` session event decoding |
| `src/net_probe.rs` | 1,047 | **HARD DELETE** | Stop unsolicited startup/120s LAN ARP scanning; delete `tests/net_probe.rs` (333 LOC); keep `src/remote/lan.rs` untouched |
| `src/cluster.rs` | 1,516 | **HARD DELETE** | Retire duplicate LAN capacity scheduler in favor of explicit `src/ssh/fleet.rs`; delete `tests/cluster.rs` (678 LOC) |
| `src/exploration.rs` | 527 | **HARD DELETE** | Retire specialized Lean-goal batch explorer & `--goal-explore` CLI |
| `src/goal_daemon.rs` | 876 | **HARD DELETE** | Retire detached goal supervisor & `--goal-*` CLI flags; keep historical `goal_daemons` decode in `src/synergy/durable.rs` without re-executing retired `goal:<target>` keys |
| `src/domain_execution.rs` | 3,040 | **HARD DELETE** | Retire parallel execution receipts & `restore_workspace_snapshot` backdoor file copy in `src/headless.rs`; delete `tests/domain_execution_*.rs`, `tests/stage1_external_evidence.rs` |
| `src/domain_store.rs` | 951 | **HARD DELETE** | Move `DOMAIN_STORE_FILE_NAME = "domains.jsonl"` exclusion constant into `src/session.rs` (used by `src/session.rs` & `src/remote/sessions.rs`) so historical files are never mistaken for sessions |
| `src/domains.rs` | 752 | **HARD DELETE** | Delete `tests/domains.rs`, `tests/domain_store.rs`, `tests/learn_owner.rs` |
| `src/runtime_intent.rs` | 552 | **HARD DELETE** | Retire fake `"delivery": "journal_only"` intent submitter; preserve historical session-event decoding & headless `request_fingerprint` normalization so committed replays stay deterministic |
| `src/sync.rs` | 266 | **HARD DELETE** | Retire specialized workspace document mutator; delete `tests/stage1_sync.rs` |

### 2.2 Engine Unification & Subsystem Slimming

| Area | Current LOC | Target LOC | Action |
|---|---:|---:|---|
| **Duplicate Layout Engines** (`src/layout.rs` 1,767 + `src/synergy/bento.rs` 2,541) | 4,308 | ~3,100 | **DELETE `src/layout.rs`**; unify Freeform + 5 Presets + responsive breakpoints + legacy preference migration inside `src/synergy/bento/`; fix preset-switch `collapsed` normalization bug; add `herdr` `prev_focus`, predictive `panes_after_split`, overlap-first focus, edge-fallback resize, and `topology_signature` |
| **TUI Monolith + Sidecar** (`src/tui.rs` 24,973 + `src/tui/` 8,105) | 33,078 | <= 16,000 | **DELETE `src/tui.rs` monolith**, `synergy_mode_active` dual flag, `/synergy` command, 5-row header, permanent bottom footer, `Arch` console, `GoalConversation` duplicate lane, `Gantt`, `ResourcesZoom`, `[↑]1[↓]` spinners, and 8 dead `"-"` placeholder renderers; replace with clean modular `src/tui/*.rs` (`<= 1,500` LOC per file) |
| `src/resources.rs` | 2,398 | ~1,650 | Delete port-lease registry & LAN/cluster/host resource-bus UI projections (`L1762-2362`); keep bounded headless `/resources` inspection |
| `src/b3.rs` | 1,421 | ~900 | Keep handoff records, digest validation, and historical record decoding; drop unused domain result manifests/estimators |
| `src/view_model.rs` | 1,911 | ~1,150 | Delete `Zone`/`ZoneModels` (Arch), `GoalEdit`, dead `ViewEventBuffer`, and resource-bus projections; keep canonical `ViewEvent` / `StreamingBlock` |
| `src/project_workspace.rs` & `src/worktree/` | 12,725 | ~12,200 | Delete `arch_owners` / `arch.jsonl` coupling; keep `ProjectOwnerPool` and make `src/worktree/subtab.rs` the single authoritative subtab owner (removing TUI round-trip conversion) |
| `src/directory_picker.rs` | 473 | ~200 | Keep bounded directory path validation/completion; fold modal rendering into unified `"Go to"` Navigator |
| `src/core.rs` + `src/headless.rs` + `src/slash.rs` | 22,928 | ~19,200 | Remove retired domain/goal/explore/persona/sync/intent handlers & CLI flags; return deterministic retired-command errors so retired slash commands never fall through to skills or prompts |

### 2.3 Quantified Refactor Target Scoreboard

| Metric | v0.2.0 Baseline | v0.3.0 Target | Delta |
|---|---:|---:|---:|
| Total `src/` Rust LOC | `169,233` | `<= 142,000` (stretch `~136,000`) | **`-27,000` to `-33,000` LOC** |
| Combined TUI (`src/tui*`) LOC | `33,078` | `<= 16,000` | **`-17,000+` LOC (-52%)** |
| Max single file in `src/tui/` | `24,973` (`src/tui.rs`) | `<= 1,800` | **Monolith eliminated** |
| Normal-mode vertical chrome | `6` rows (5 header + 1 footer) | `1–2` rows (0 permanent footer) | **`+4 to +5` rows of content** |
| Duplicate layout engines | `2` (`layout.rs` + `synergy/bento.rs`) | `1` (`src/synergy/bento/`) | **Single source of truth** |
| `G-LOAD(2000)` p99 idle RSS | `6.16 MiB` | `<= 6.5 MiB` (target `<= 6.0 MiB`) | **Non-regression locked** |

---

## 3. Target Default TUI Craft Contract (`herdr × zenterm × zenpi`)

1. **Zero Flag / 100% Default Cutover**: Launching `zenpi` opens the unified modern shell immediately with editable live **Chat + Composer** ready on frame 0 — zero `/synergy` toggle, zero legacy fallback.
2. **Host-Adaptive Theme & WCAG Contrast (`src/tui/theme.rs`, `src/tui/probe.rs`)**:
   - `OSC 10/11/4` host FG/BG/256-palette probing + `CSI ?996n/?2031h` dark/light appearance subscription + `750 ms` anti-flicker transition hold.
   - Native `Color::Reset` canvas option + hue-preserving active-row tint (`contrast(bg) >= 1.3`, `contrast(fg) >= 4.5`), decoupled `accent_foreground()` vs `fill_foreground()`, muted text rescue (`>= 3.0`), and 28%-blend selection highlight.
3. **Calm Chrome & Shared Borders (`src/tui/chrome.rs`, `src/tui/cells.rs`, `src/tui/overlay.rs`)**:
   - Max **2 rows** top chrome (`L1 Workspaces` + auto-hiding `L2 Pages/Worktrees` when single tab); quiet-online remote hosts (`! auth` / `◐` only on error/reconnect); no 3rd-row error expansion.
   - **Zero permanent bottom footer bar**: ephemeral 1-row Mode Bar renders *only* in `Navigate / Resize / Copy / Error`.
   - **Global `LineCell` single-line border lattice** (`┼├┤┬┴│─┌┐└┘`) with **`PaneBordersConfig::Auto`** (lone single-pane Chat renders **borderless edge-to-edge**; multi-pane renders crisp shared dividers with focused edge in `accent`).
   - **Slim right-edge scrollbar (`▕`/`▐`)** hidden when `max_offset == 0`, with pre-reserved primary gutter reclaimed on alt-screen `?1049h`.
4. **Optional Collapsible Rail & `"Go to"` Navigator (`src/tui/rail.rs`, `src/tui/navigator.rs`)**:
   - Toggleable left sidebar (`0` hidden / `4` compact / `26` expanded, `[18..=36]` drag with `350 ms` double-click reset), fair round-robin width-budgeted tokenized rows, worktree tree (`├─`/`└─`) with collapsed attention bubbling + active-child pinning.
   - Non-dimmed fuzzy `"Go to"` overlay jumping across workspaces, worktrees, panes, agents, and directories (`Ctrl-T`).
5. **Contextual Keyboard Ownership (`src/tui/keys.rs`)**:
   - Explicit modes (`Composer / PTY / Navigate / Resize / Copy / Approval / Dashboard / Modal`) eliminate all `Alt-Arrows`/`Alt-B`/`Alt-G`/`Alt-M` composer vs Bento conflicts and guard destructive close (`Ctrl-W` never accidentally quits on empty draft).
6. **Live Wired Panes (`src/tui/{panes,transcript,composer,palette,approvals,files,sessions,pty}.rs`)**:
   - All live panes connect to real `pi` runtime owners via typed `Effect`s; zero `"-"` placeholders; v1 serialized `BentoLayoutSpec` slot names stay 100% wire-compatible with `zenterm` while unavailable legacy slots omit cleanly from visible geometry.
7. **2,000-Agent Viewport-Bounded Dashboard & Real Action Drawer (`src/tui/{dashboard,dag,drawer}.rs`, `src/synergy/bridge.rs`)**:
   - Unified 5-state calm `Attention` (`Blocked=4 red > DoneUnseen=3 teal > Working=2 yellow > IdleSeen=1 green > Unknown=0 muted`) with `Dots` (`●/○/·`) and colorblind `Symbols` (`×/✓/◐/○/·`).
   - `O(nodes + edges + vw × vh)` viewport-clipped `DagCanvas` + structural topology cache + virtualized card scrolling over a `2,000+` host `AgentRegistry`.
   - `Peek / Attach / Approve / Deny / Steer / Cancel` dispatch typed `Effect`s through `HeadlessAgentBridge` v1 and the single authoritative approval inspector (enforcing `stale_preview`!).

---

## 4. P0 Protocol, SSH & Recovery Defect Closures Included in v4

1. **Remove Non-Existent `--from-sequence` Flag (`src/ssh/transport.rs`)**: establish remote `zenpi --mode headless` stream and send JSONL `{"type":"resume","from_sequence":N}` instead of an unsupported CLI flag; align `ProxyJump` host-key verification with connection argv.
2. **Contiguous Sequence Advancement (`src/ssh/recovery.rs`)**: replace permissive `SeenSequenceTracker` with strict contiguous check (`seq <= last` dedup, `seq == last + 1` apply+advance, `seq > last + 1` report gap + request missing suffix/snapshot — never skip lost events or replay tools).
3. **Separate Durable Cursor Domains (`src/synergy/durable.rs`)**: isolate PTY byte offsets, headless event sequences, and historical `goal_daemons` decode (never issuing resume for retired `goal:<target>` keys).
4. **Non-Blocking Per-Host Reconnect (`src/ssh/reconnect.rs`)**: isolate slow/hanging dials so one unreachable SSH host never blocks healthy hosts or local panes.
5. **Policy-Safe DAG Child Spawn (`src/dag.rs`)**: stop unconditionally hardcoding `--auto` for spawned workers; inherit explicit authorized approval posture and keep stderr separate from LF-JSONL stdout.
6. **Behavioral Harness Proof (`tests/tui_task.rs`)**: replace brittle `include_str!("../src/tui.rs")` assertion with real shared-entrypoint behavioral test coverage.
