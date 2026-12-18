# Zenpi v0.2.0 (v3 Synergy) — TUI Craft Overhaul, Dual BentoBox, Agent DAG & SSH Disconnect Recovery (`C-ZPI-V3-SYNERGY-SPEC`)

> **Canon ID**: `C-ZPI-V3-SYNERGY-SPEC`
> **Parent Master Entry**: `../zenterm/blueprints/00_Master_Blueprint.md#MST-020` (`C-ZT-V180-ZENPI-SYNERGY-SPEC`)
> **Local Stack Manifest**: `blueprints/blueprint_stack.json` (`zenkit-labs-zenpi-synergy-v3`)
> **Historical Authority Preserved**: `Docs/Zenpi_Execution_Blueprint_v2.md` (A-block & B-block `[x]` receipts remain intact; `ZPM-001` explicitly unfreezes §7.1 BentoBox, Multi-Project/Worktree Tabs, and PTY Shell under v3 synergy governance)
> **Pinned Rust `pi` 1:1 Learn-Back Reference**: `../pi-mono` / `../pi-agent` @ `bbb61e34a`
> **Blueprint Protocol**: `b3ehive v3.3` (Empirical LOC Budgets, `dag_ordered`, Zero `leaf -> leaf`, Zero `platform -> leaf`, Blocking Per-Item Oracles)
> **Status**: Normative Draft — Pending Operator Blueprint Review

---

## 1. Mission & Differentiation ("求同存异")

`zenpi` is the **zero-GPU, single-binary Rust TUI + Headless JSONL** counterpart to `zenterm`:

- **Defend `zenpi`'s Unique Strengths**:
  1. **Owned Rust `pi` Agent Kernel** (`src/core.rs`, `src/headless.rs`, `src/session.rs`): clean, auditable, 1:1 learnable back to upstream `pi-agent`/`pi-mono` (`bbb61e34a`) whenever provider/streaming/tool/compaction edge cases arise.
  2. **Ultra-Lightweight Headless Fleet**: `2,000` concurrent headless agents @ `<= 6 MiB` p99 idle RSS (`Docs/quality/load/g-load-2000.json`), strict LF-JSONL stdin/stdout protocol, bounded approvals with `stale_preview`, and `from_sequence` replay.
  3. **Works Everywhere a Terminal Exists**: Over raw SSH, tmux, Linux headless servers, macOS/Linux/Windows terminals, and Android remote pairing (`--features remote`) — zero GPU required.
- **Close `zenpi`'s Proven Gaps by Mirroring `zenterm`'s Maturity**:
  1. **Full TUI Aesthetic & Chrome Overhaul (`ZPT-001`, `ZPT-004`)**: Retire hardcoded ANSI 8-color styling (`Color::Yellow`, `Color::Cyan`, `Color::Magenta`, `Color::DarkGray` in `src/tui.rs`) and the 5-row ASCII logo. Adopt `zenterm`'s `DesignTokens` (Dark/Light/System TrueColor + 256-color fallback, OKLCH 6-accent workspace dots, sleek 2-row L1 Workspace + L2 Page/Worktree strip with `└` connector, `!N` attention badges, `⎇ branch` pill, CWD chip, clean inline rename with cursor/IME/error hints, and crisp focus-ring pane headers).
  2. **TUI Dual BentoBox (Freeform + Preset) & Agent Dashboard / Relation DAG (`ZPP-001`, `ZPP-002`, `ZPT-002`, `ZPT-003`)**:
     - **Freeform BentoBox Mode**: 1:1 port of `zenterm-layout`'s pure split-tree engine (`Add`, `Close`, `Place` 1–5 col grid, `Balance`, `AddRoot`, `TileGrid R×C`, `Optimize`, interactive keyboard & mouse divider drag with `k/n` snap, `Magnify`, ephemeral overlay) rendered natively in Ratatui.
     - **Preset Auto-Format BentoBox Mode**: Preserve and elevate `src/layout.rs`'s 5 responsive 3-column presets (`Project`, `Goal`, `Learn`, `Review`, `Session`), sharing `BentoLayoutSpec` v1 identically with `zenterm`.
     - **Headless Agent Dashboard + Relation DAG Mode**: Run sub-agents/workers purely headless in background and render **independent agents as clean Bento Cards ("独立方块")** and **related agents (`spawn`, `depends_on`, `handoff`, `worktree_of`, `shared_goal`) as a clean layered Unicode Sugiyama DAG ("好看的 DAG")**, with instant drill-down peek/attach/approve/cancel.
  3. **Hardened SSH & Disconnect/Crash Scene Recovery (`ZPP-004`, `ZPO-001..003`)**:
     - Fix `src/pty_shell.rs`'s frozen defects (master fd `CLOEXEC`, fork-safe env setup without `putenv`, full process-group `SIGHUP`/`SIGTERM`) and introduce a bounded ring-buffer durable job/session supervisor (`src/synergy/durable.rs`, `0600` UDS + `PEERCRED` local, file/journal checkpointed) modeled on `zenterm-jobd` + `goal_daemon.rs`.
     - Upgrade `src/folder_source.rs`'s one-shot `ssh ls` into a real hardened SSH transport (`src/ssh/`: `~/.ssh/config` `Include` + `ProxyJump`, fail-closed `known_hosts` TOFU/MITM verification, agent/keychain auth, zero inline passwords, SFTP browsing, remote shell + remote headless `zenpi` worker attach).
     - Add non-blocking disconnect detection, exponential-backoff auto-reconnect + 1-key Retry, and deterministic scene restoration (L1/L2 workspaces, BentoBox layout/mode, PTY scrollback tail, and headless JSONL `from_sequence` replay with zero duplicate tool execution).
  4. **1:1 `pi` Kernel Learn-Back Hygiene (`ZPP-003`)**:
     - Establish an explicit differential parity test suite (`tests/pi_learn_parity.rs`) pinned against `../pi-mono` / `../pi-agent` (`bbb61e34a`) so kernel fixes stay clean, faithful to `pi`, and regression-free.

---

## 2. Module Boundary Architecture (Enforcing Zero `leaf -> leaf` & Zero `platform -> leaf`)

To keep `zenpi`'s single-binary Rust build fast while enforcing `b3ehive v3.3` boundary isolation inside `src/`:

| Role | Blueprint ID | Code Roots | Allowed Imports |
|---|---|---|---|
| `master` | `zpm` | `blueprints/`, `verify/`, `tests/synergy_interop.rs`, `Cargo.toml`, `README.md` | Orchestrates all layers & dual-repo interop gates |
| `platform` | `zpp` | `src/synergy/`, `src/layout.rs`, `src/dag.rs`, `src/core.rs`, `src/headless.rs`, `src/session.rs`, `src/pty_shell.rs`, `src/goal_daemon.rs` | Pure models, schemas (`BentoLayoutSpec` v1, `AgentGraphSnapshot` v1, `DesignTokens`), Rust `pi` core, durable supervisor — **NEVER imports `src/tui` or `src/ssh`** |
| `leaf` (TUI) | `zpt` | `src/tui/`, `src/tui.rs`, `tests/tui_synergy_golden.rs` | Consumes `src/synergy` + platform models — **NEVER imports `src/ssh` directly** (talks to SSH/remote state via `src/synergy` traits & snapshots) |
| `leaf` (SSH & Ops) | `zpo` | `src/ssh/`, `src/cluster.rs`, `src/folder_source.rs`, `tests/ssh_disconnect_recovery.rs` | Implements `src/synergy` remote/recovery traits — **NEVER imports `src/tui`** |

---

## 3. Shared Interop Contract Verification (`ZPM-002` ↔ `zenterm` `MST-020`)

Every shared JSON/JSONL contract is verified bidirectionally with golden fixtures mirrored between `zenterm` and `zenpi`:
1. **`BentoLayoutSpec` v1**: Layout exported from `zenterm` (`Freeform` or `Preset`) loads identically in `zenpi` TUI and vice versa (`schema_version = 1`, fail-closed on unknown fields/oversize).
2. **`AgentGraphSnapshot` v1**: `zenpi` `DagStore` + `goal_daemon` + standalone headless sessions emit `AgentGraphSnapshot` v1 consumed cleanly by `zenterm`'s GPUI DAG Canvas AND `zt dag`; isolated agents (`deg == 0`) partition cleanly into independent cards while connected components produce identical Sugiyama ranks.
3. **`HeadlessAgentBridge` v1**: `zenterm` spawns `zenpi --mode headless --session <tmp>`, streams prompt + approval + steer + simulated disconnect + `resume(from_sequence)`, proving zero duplicate tool calls and sub-250 ms cancellation.
4. **Non-Regression Guarantees**:
   - `G-RUST`: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`.
   - `G-LOAD`: `python3 tools/load_agents.py --agents 2000` maintains idle RSS p99 `<= 6.5 MiB` (baseline `5.8 MiB`) and zero regressions to headless startup/memory when TUI/SSH modules are unused!
   - `vendor/crossterm` patch preserved until upstream fixes `#1126` & `#1142`.
