# 01_Platform_PiCore_Contracts — Read-Only Gantt Projection

> **READ-ONLY PROJECTION** generated from `blueprints/01_Platform_PiCore_Contracts_Blueprint.md` (`blueprint_id: zpp`, `sha256: b8477875fa9d0b59`).
> Do not edit manually or parse back as authority (b3ehive Law 1).

- Items: **4** | Accepted `[x]`: **4** | Submitted `[_]`: **0** | Open `[ ]`: **0** | Total Est LOC: **5,090**

| Layer | Mark | ID | Title | Est / Budget | Depends On | Oracle |
|:---:|:---:|:---:|---|:---:|---|---|
| `L1` | `[x]` | `ZPP-001` | Build `src/synergy/{mod.rs,bento.rs,tokens.rs}` & unify `src/layout.rs`: implement `BentoLayoutSpec` v1 (`Freeform` | `Preset(Project|Goal|Learn|Review|Session)` | `Dashboard`, strict `schema_version = 1` fail-closed serde matching `zenterm` `PLT-019`); port `zenterm-layout`'s pure Freeform split-tree solver (`Add`, `Close`, `Place`, `Balance`, `AddRoot`, `TileGrid`, `Optimize`, ratio `k/n` snap, `Magnify`, ephemeral overlay) alongside `src/layout.rs`'s 5 responsive presets (`Compact 80`, `Standard 100`, `Wide 160`); define `DesignTokens` (Dark/Light TrueColor RGB + 256-color fallback, OKLCH 6-accent workspace palette, semantic borders/badges/focus rings) and abstract `RemoteSessionPort` / `SessionRecoverySnapshot` traits for leaf decoupling | `1,520 / loc<2400` | `[zpm#ZPM-001]` | `verify/gates/gate_zpp_bento_tokens.sh` |
| `L1` | `[x]` | `ZPP-002` | Build `src/synergy/agent_graph.rs` & extend `src/dag.rs`: emit `AgentGraphSnapshot` v1 aggregating `DagStore` (`<cwd>/.zenpi/dag.json`), `goal_daemon` supervisors, active worktree agents, standalone headless sessions, and remote host status envelopes; implement deterministic connected-component partitioning (`deg == 0` -> `independent_cards`, `|V| >= 2` -> `dag_clusters` with edge kinds `spawn`, `depends_on`, `handoff`, `worktree_of`, `shared_goal`, Sugiyama rank + barycenter crossing reduction, cycle-safe back-edge tagging) matching `zenterm` `PLT-019` byte-for-byte on shared fixtures | `1,080 / loc<1800` | `[ZPP-001]` | `verify/gates/gate_zpp_agent_graph.sh` |
| `L1` | `[x]` | `ZPP-003` | Rust `pi` Kernel 1:1 Learn-Back Parity Audit & Repair (`src/core.rs`, `src/headless.rs`, `src/session.rs`, `tests/pi_kernel_parity.rs`): cross-check `zenpi`'s owned Rust `pi` runtime against pinned `../pi-mono` / `../pi-agent` (`bbb61e34a`) across streaming SSE/provider deltas, tool-call argument accumulation & error framing, auto-compaction boundaries, session tree branching, headless LF-JSONL v2 `from_sequence` replay, `stale_preview` approval hashing, and `cancel` latency (`<= 250 ms`); repair every discovered parity defect cleanly in Rust and lock them with deterministic mock-transport parity tests (zero real LLM calls, zero idle RSS regression) | `1,150 / loc<2200` | `[zpm#ZPM-001]` | `verify/gates/gate_zpp_pi_parity.sh` |
| `L2` | `[x]` | `ZPP-004` | Fix `src/pty_shell.rs` Frozen Safety Defects & Build Durable Session Supervisor (`src/synergy/durable.rs`, `src/goal_daemon.rs`): fix `src/pty_shell.rs` (`1,246` LOC) master fd `FD_CLOEXEC`, eliminate post-`fork` `putenv` UB using pre-built env arrays / `CommandExt`, and signal full process groups (`-pgid`) on teardown; implement `src/synergy/durable.rs` modeled on `zenterm-jobd` (bounded `512 KiB` per-pane ring buffer, `0600` UDS + `PEERCRED` local reattach socket, atomic `0600` scene checkpoint storing L1/L2 workspaces + `BentoLayoutSpec` + active pane PTY IDs + headless `last_sequence` watermarks, and `goal_daemon.rs` supervisor integration so local crashes or disconnects recover cleanly without duplicating agent turns) | `1,340 / loc<2200` | `[ZPP-002, ZPP-003]` | `verify/gates/gate_zpp_durable.sh` |

```mermaid
flowchart LR
    ZPP_001["ZPP-001 [x]"]
    ZPP_002["ZPP-002 [x]"]
    ZPP_003["ZPP-003 [x]"]
    ZPP_004["ZPP-004 [x]"]
    ZPP_001 --> ZPP_002
    ZPP_002 --> ZPP_004
    ZPP_003 --> ZPP_004
```
