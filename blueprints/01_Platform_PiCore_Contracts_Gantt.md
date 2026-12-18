# 01_Platform_PiCore_Contracts — Read-Only Gantt Projection

> **READ-ONLY PROJECTION** generated from `blueprints/01_Platform_PiCore_Contracts_Blueprint.md` (`blueprint_id: zpp`, `sha256: b331804c2362f9d4`).
> Do not edit manually or parse back as authority (b3ehive Law 1).

- Items: **7** | Accepted `[x]`: **4** | Submitted `[_]`: **0** | Open `[ ]`: **3** | Total Est LOC: **11,910**

| Layer | Mark | ID | Title | Est / Budget | Depends On | Oracle |
|:---:|:---:|:---:|---|:---:|---|---|
| `L1` | `[x]` | `ZPP-001` | Build `src/synergy/{mod.rs,bento.rs,tokens.rs}` & unify `src/layout.rs`: implement `BentoLayoutSpec` v1 (`Freeform` | `Preset(Project|Goal|Learn|Review|Session)` | `Dashboard`, strict `schema_version = 1` fail-closed serde matching `zenterm` `PLT-019`); port `zenterm-layout`'s pure Freeform split-tree solver (`Add`, `Close`, `Place`, `Balance`, `AddRoot`, `TileGrid`, `Optimize`, ratio `k/n` snap, `Magnify`, ephemeral overlay) alongside `src/layout.rs`'s 5 responsive presets (`Compact 80`, `Standard 100`, `Wide 160`); define `DesignTokens` (Dark/Light TrueColor RGB + 256-color fallback, OKLCH 6-accent workspace palette, semantic borders/badges/focus rings) and abstract `RemoteSessionPort` / `SessionRecoverySnapshot` traits for leaf decoupling | `1,520 / loc<2400` | `[zpm#ZPM-001]` | `verify/gates/gate_zpp_bento_tokens.sh` |
| `L1` | `[x]` | `ZPP-002` | Build `src/synergy/agent_graph.rs` & extend `src/dag.rs`: emit `AgentGraphSnapshot` v1 aggregating `DagStore` (`<cwd>/.zenpi/dag.json`), `goal_daemon` supervisors, active worktree agents, standalone headless sessions, and remote host status envelopes; implement deterministic connected-component partitioning (`deg == 0` -> `independent_cards`, `|V| >= 2` -> `dag_clusters` with edge kinds `spawn`, `depends_on`, `handoff`, `worktree_of`, `shared_goal`, Sugiyama rank + barycenter crossing reduction, cycle-safe back-edge tagging) matching `zenterm` `PLT-019` byte-for-byte on shared fixtures | `1,080 / loc<1800` | `[ZPP-001]` | `verify/gates/gate_zpp_agent_graph.sh` |
| `L1` | `[x]` | `ZPP-003` | Rust `pi` Kernel 1:1 Learn-Back Parity Audit & Repair (`src/core.rs`, `src/headless.rs`, `src/session.rs`, `tests/pi_kernel_parity.rs`): cross-check `zenpi`'s owned Rust `pi` runtime against pinned `../pi-mono` / `../pi-agent` (`bbb61e34a`) across streaming SSE/provider deltas, tool-call argument accumulation & error framing, auto-compaction boundaries, session tree branching, headless LF-JSONL v2 `from_sequence` replay, `stale_preview` approval hashing, and `cancel` latency (`<= 250 ms`); repair every discovered parity defect cleanly in Rust and lock them with deterministic mock-transport parity tests (zero real LLM calls, zero idle RSS regression) | `1,150 / loc<2200` | `[zpm#ZPM-001]` | `verify/gates/gate_zpp_pi_parity.sh` |
| `L2` | `[x]` | `ZPP-004` | Fix `src/pty_shell.rs` Frozen Safety Defects & Build Durable Session Supervisor (`src/synergy/durable.rs`, `src/goal_daemon.rs`): fix `src/pty_shell.rs` (`1,246` LOC) master fd `FD_CLOEXEC`, eliminate post-`fork` `putenv` UB using pre-built env arrays / `CommandExt`, and signal full process groups (`-pgid`) on teardown; implement `src/synergy/durable.rs` modeled on `zenterm-jobd` (bounded `512 KiB` per-pane ring buffer, `0600` UDS + `PEERCRED` local reattach socket, atomic `0600` scene checkpoint storing L1/L2 workspaces + `BentoLayoutSpec` + active pane PTY IDs + headless `last_sequence` watermarks, and `goal_daemon.rs` supervisor integration so local crashes or disconnects recover cleanly without duplicating agent turns) | `1,340 / loc<2200` | `[ZPP-002, ZPP-003]` | `verify/gates/gate_zpp_durable.sh` |
| `L2` | `[ ]` | `ZPP-005` | Execute Business Occam's Razor Prune (`teardown`): hard-delete 9 disposable/domain modules (`src/diagnostics.rs`, `src/persona.rs`, `src/exploration.rs`, `src/goal_daemon.rs`, `src/domain_execution.rs`, `src/domain_store.rs`, `src/domains.rs`, `src/runtime_intent.rs`, `src/sync.rs`) and their obsolete tests while moving `"domains.jsonl"` exclusion into `src/session.rs` (`src/remote/sessions.rs`), preserving historical `persona_selected`/runtime-intent session decode & headless `request_fingerprint` normalization, and returning deterministic retired-command errors in `src/slash.rs`/`src/headless.rs`; slim `src/resources.rs` (drop port-lease & resource-bus UI projections while keeping headless `/resources`), `src/b3.rs` (keep handoffs/digests), `src/governance.rs` (keep budgets/fail-closed controls), and remove `arch_owners`/`arch.jsonl` duplication from `src/project_workspace.rs` & `src/worktree/` plus retired `--goal-*` CLI flags from `src/core.rs` | `2,400 / loc<4200` | `[zpm#ZPM-002, zpm#ZPM-004, ZPP-003, ZPP-004]` | `verify/gates/gate_zpp_v4_occam_prune.sh` |
| `L2` | `[ ]` | `ZPP-006` | Collapse Duplicate Layout Engines (`src/layout.rs` -> `src/synergy/bento/`) & Add `herdr` BSP Ergonomics: fold `TabId`, `PaneId`, responsive breakpoints, `ColumnRatios`, `LayoutPreset`, and legacy `LayoutPreferences` migration from `src/layout.rs` (`1,767` LOC) into a single modular `src/synergy/bento/` engine and delete `src/layout.rs`; fix preset-switch `collapsed` slot normalization so `PresetLayoutSpec::validate` never rejects mode/preset switches; separate v1 wire slot IDs (100% preserved for `zenterm`) from live pane capabilities; add `herdr`-learned insulated `prev_focus` MRU history, predictive `panes_after_split` PTY sizing, overlap-first directional focus (`find_in_direction`), outer-edge fallback keyboard resize, and `topology_signature` for stale-drag safety | `2,800 / loc<3800` | `[zpm#ZPM-004, ZPP-001, ZPP-005]` | `verify/gates/gate_zpp_v4_layout_unify.sh` |
| `L2` | `[ ]` | `ZPP-007` | Build `HeadlessAgentBridge` v1, 2,000-Agent Registry Index, Durable Cursor Separation & PTY Alt-Screen/Job-Control Polish (`src/synergy/{mod.rs,bridge.rs,agent_graph.rs,durable.rs}`, `src/dag.rs`, `src/pty_shell.rs`): implement real `HeadlessAgentBridge` v1 (`peek`, `attach`, `steer`, `approve`, `cancel`, `resume` over LF-JSONL) and host-side `AgentRegistry` indexing `2,000+` agents with bounded filter/sort AST (`depth <= 8`, `nodes <= 64`) and bounded `AgentGraphSnapshot` window projection; separate PTY byte offsets, headless event sequences, and historical `goal_daemons` decode in `src/synergy/durable.rs` (never resuming retired `goal:<target>` keys); remove unconditional `--auto` child spawn in `src/dag.rs` (inherit explicit policy + separate stderr); add `?1049h/l` alt-screen tracking, combining-mark preservation, and `herdr`-learned `(pid, start_token)` background job-control tracking in `src/pty_shell.rs` | `1,620 / loc<2600` | `[ZPP-002, ZPP-004, ZPP-005, ZPP-006]` | `verify/gates/gate_zpp_v4_bridge_durable.sh` |

```mermaid
flowchart LR
    ZPP_001["ZPP-001 [x]"]
    ZPP_002["ZPP-002 [x]"]
    ZPP_003["ZPP-003 [x]"]
    ZPP_004["ZPP-004 [x]"]
    ZPP_005["ZPP-005 [ ]"]
    ZPP_006["ZPP-006 [ ]"]
    ZPP_007["ZPP-007 [ ]"]
    ZPP_001 --> ZPP_002
    ZPP_002 --> ZPP_004
    ZPP_003 --> ZPP_004
    ZPP_003 --> ZPP_005
    ZPP_004 --> ZPP_005
    ZPP_001 --> ZPP_006
    ZPP_005 --> ZPP_006
    ZPP_002 --> ZPP_007
    ZPP_004 --> ZPP_007
    ZPP_005 --> ZPP_007
    ZPP_006 --> ZPP_007
```
