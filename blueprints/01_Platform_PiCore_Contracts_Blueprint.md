```yaml
blueprint_id: zpp
role: platform
same_name_gantt: blueprints/01_Platform_PiCore_Contracts_Gantt.md
stable_id_pattern: "^ZPP-[0-9]{3}$"
```

# Platform Blueprint — Shared Synergy Schemas, Rust `pi` 1:1 Kernel Parity & Durable Session Core (`src/synergy/`, `src/core.rs`, `src/pty_shell.rs`)

> **Role**: `platform` (Shared contracts, pure layout & graph solvers, owned Rust `pi` kernel parity, and durable PTY/session supervision).
> **Boundary Law**: `src/synergy/` and platform modules MUST NEVER import `src/tui/` or `src/ssh/` (`platform ↛ leaf`). Leaves (`zpt`, `zpo`) communicate strictly through traits, snapshots, and events defined in `src/synergy/`.

## Goal

Establish the zero-coupling platform foundation that lets both `zpt` (TUI Craft & BentoBox) and `zpo` (Hardened SSH & Disconnect Recovery) execute in parallel while remaining schema-identical to `zenterm`:

1. **`BentoLayoutSpec` v1 + Freeform Bento Tree + `DesignTokens` (`ZPP-001`)**: Port `zenterm-layout`'s pure split-tree operations (`Add`, `Close`, `Place` 1–5 col grid, `Balance`, `AddRoot`, `TileGrid R×C`, `Optimize`, divider drag with `k/n` snap, `Magnify`, ephemeral overlay) and unify with `src/layout.rs`'s (`1,617` LOC) 5 responsive presets (`Project`, `Goal`, `Learn`, `Review`, `Session`), plus `zenterm`'s `DesignTokens` mapped to TrueColor RGB + 256-color terminal palettes.
2. **`AgentGraphSnapshot` v1 + Pure Sugiyama DAG Solver (`ZPP-002`)**: Aggregate `src/dag.rs` (`982` LOC), `src/goal_daemon.rs`, git worktrees, and standalone headless agents into `AgentGraphSnapshot` v1, partitioning isolated nodes (`deg == 0`) into Independent Bento Cards and connected components (`|V| >= 2`) into deterministic layered Sugiyama coordinates.
3. **Owned Rust `pi` Kernel 1:1 Learn-Back Parity (`ZPP-003`)**: Audit and repair any protocol, streaming, tool-call, compaction, or cancellation drift across `src/core.rs` (`9,954` LOC), `src/headless.rs` (`10,240` LOC), and `src/session.rs` against pinned `../pi-mono` (`bbb61e34a`), backed by a repeatable differential test harness (`tests/pi_kernel_parity.rs`).
4. **Hardened PTY & Durable Session Supervisor (`ZPP-004`)**: Fix all three documented defects in `src/pty_shell.rs` (`1,246` LOC: master fd `CLOEXEC`, fork-safe env without `putenv`, full process-group `SIGHUP`/`SIGTERM`) and add `src/synergy/durable.rs` (bounded ring buffer, `0600` UDS + `PEERCRED` local reattach, atomic checkpoint integrated with `src/goal_daemon.rs` (`643` LOC) so neither local crashes nor SSH drops lose active sessions or replay duplicate turns).

## Checklist

- [x] [ZPP-001] Build `src/synergy/{mod.rs,bento.rs,tokens.rs}` & unify `src/layout.rs`: implement `BentoLayoutSpec` v1 (`Freeform` | `Preset(Project|Goal|Learn|Review|Session)` | `Dashboard`, strict `schema_version = 1` fail-closed serde matching `zenterm` `PLT-019`); port `zenterm-layout`'s pure Freeform split-tree solver (`Add`, `Close`, `Place`, `Balance`, `AddRoot`, `TileGrid`, `Optimize`, ratio `k/n` snap, `Magnify`, ephemeral overlay) alongside `src/layout.rs`'s 5 responsive presets (`Compact 80`, `Standard 100`, `Wide 160`); define `DesignTokens` (Dark/Light TrueColor RGB + 256-color fallback, OKLCH 6-accent workspace palette, semantic borders/badges/focus rings) and abstract `RemoteSessionPort` / `SessionRecoverySnapshot` traits for leaf decoupling
  - layer: L1
  - depends_on: [zpm#ZPM-001]
  - owned_paths: src/synergy/mod.rs, src/synergy/bento.rs, src/synergy/tokens.rs, src/layout.rs, verify/gates/gate_zpp_bento_tokens.sh
  - oracle: verify/gates/gate_zpp_bento_tokens.sh
  - tier: T1
  - budget: loc<2400
  - est_loc: 1520
  - estimate_basis: existing src/layout.rs is 1617 LOC; port pure zenterm-layout freeform tree + BentoLayoutSpec v1 (~780) + DesignTokens TrueColor/256 palette (~260) + synergy traits/mod (~160) + layout.rs preset bridge (~180) + tests & gate (~140)
  - capability: [synergy-bento-tokens]
  - canon: [C-ZPI-V3-SYNERGY-SPEC, C-ZT-V180-ZENPI-SYNERGY-SPEC]

- [x] [ZPP-002] Build `src/synergy/agent_graph.rs` & extend `src/dag.rs`: emit `AgentGraphSnapshot` v1 aggregating `DagStore` (`<cwd>/.zenpi/dag.json`), `goal_daemon` supervisors, active worktree agents, standalone headless sessions, and remote host status envelopes; implement deterministic connected-component partitioning (`deg == 0` -> `independent_cards`, `|V| >= 2` -> `dag_clusters` with edge kinds `spawn`, `depends_on`, `handoff`, `worktree_of`, `shared_goal`, Sugiyama rank + barycenter crossing reduction, cycle-safe back-edge tagging) matching `zenterm` `PLT-019` byte-for-byte on shared fixtures
  - layer: L1
  - depends_on: [ZPP-001]
  - owned_paths: src/synergy/agent_graph.rs, src/dag.rs, verify/gates/gate_zpp_agent_graph.sh
  - oracle: verify/gates/gate_zpp_agent_graph.sh
  - tier: T1
  - budget: loc<1800
  - est_loc: 1080
  - estimate_basis: existing src/dag.rs is 982 LOC; new src/synergy/agent_graph.rs schema + Sugiyama solver + snapshot builder (~680) + src/dag.rs edge-kind & snapshot export hooks (~240) + unit/fixture tests & gate (~160)
  - capability: [agent-relation-dag]
  - canon: [C-ZPI-V3-SYNERGY-SPEC, C-ZT-V180-ZENPI-SYNERGY-SPEC]

- [x] [ZPP-003] Rust `pi` Kernel 1:1 Learn-Back Parity Audit & Repair (`src/core.rs`, `src/headless.rs`, `src/session.rs`, `tests/pi_kernel_parity.rs`): cross-check `zenpi`'s owned Rust `pi` runtime against pinned `../pi-mono` / `../pi-agent` (`bbb61e34a`) across streaming SSE/provider deltas, tool-call argument accumulation & error framing, auto-compaction boundaries, session tree branching, headless LF-JSONL v2 `from_sequence` replay, `stale_preview` approval hashing, and `cancel` latency (`<= 250 ms`); repair every discovered parity defect cleanly in Rust and lock them with deterministic mock-transport parity tests (zero real LLM calls, zero idle RSS regression)
  - layer: L1
  - depends_on: [zpm#ZPM-001]
  - owned_paths: src/core.rs, src/headless.rs, src/session.rs, tests/pi_kernel_parity.rs, verify/gates/gate_zpp_pi_parity.sh
  - oracle: verify/gates/gate_zpp_pi_parity.sh
  - tier: T2
  - budget: loc<2200
  - est_loc: 1150
  - estimate_basis: surgical parity fixes across src/core.rs (9954 LOC), src/headless.rs (10240 LOC), src/session.rs (~450) + tests/pi_kernel_parity.rs deterministic suite pinned to pi-mono bbb61e34a (~560) + gate script (~140)
  - capability: [pi-core-parity]
  - canon: [C-ZPI-V3-SYNERGY-SPEC, C-PI-MONO-REF, C-ZENPI-V2-BASELINE]

- [x] [ZPP-004] Fix `src/pty_shell.rs` Frozen Safety Defects & Build Durable Session Supervisor (`src/synergy/durable.rs`, `src/goal_daemon.rs`): fix `src/pty_shell.rs` (`1,246` LOC) master fd `FD_CLOEXEC`, eliminate post-`fork` `putenv` UB using pre-built env arrays / `CommandExt`, and signal full process groups (`-pgid`) on teardown; implement `src/synergy/durable.rs` modeled on `zenterm-jobd` (bounded `512 KiB` per-pane ring buffer, `0600` UDS + `PEERCRED` local reattach socket, atomic `0600` scene checkpoint storing L1/L2 workspaces + `BentoLayoutSpec` + active pane PTY IDs + headless `last_sequence` watermarks, and `goal_daemon.rs` supervisor integration so local crashes or disconnects recover cleanly without duplicating agent turns)
  - layer: L2
  - depends_on: [ZPP-002, ZPP-003]
  - owned_paths: src/synergy/durable.rs, src/pty_shell.rs, src/goal_daemon.rs, verify/gates/gate_zpp_durable.sh
  - oracle: verify/gates/gate_zpp_durable.sh
  - tier: T2
  - budget: loc<2200
  - est_loc: 1340
  - estimate_basis: src/pty_shell.rs (1246 LOC) CLOEXEC/fork/pgid fixes (~260) + src/synergy/durable.rs UDS/PEERCRED ring supervisor & atomic checkpoint (~740) + src/goal_daemon.rs (643 LOC) recovery bridge (~200) + tests & gate (~140)
  - capability: [durable-session-recovery]
  - canon: [C-ZPI-V3-SYNERGY-SPEC, C-ZENPI-V2-BASELINE]

## Decisions

- DECIDE mirror_zenterm_bento_and_tokens_in_synergy=true because placing `BentoLayoutSpec` v1, Freeform split-tree ops, `DesignTokens`, and `AgentGraphSnapshot` v1 inside `src/synergy/` guarantees byte-identical schema serialization with `zenterm` `PLT-019` while letting `zpt` (TUI) and `zpo` (SSH) share models without ever importing each other.
- DECIDE pi_parity_uses_offline_mock_harness=true because `ZPP-003` must stay deterministic, fast, and secret-free in CI; replaying recorded SSE/tool/compaction fixtures extracted from `../pi-mono` (`bbb61e34a`) proves 1:1 `pi` behavior without requiring live API keys.
- DECIDE durable_ring_512kib_and_0600_uds=true because `zenterm`'s `V170` scale audit proved unbounded rings cause RSS blowups and localhost TCP opens CSRF/hijack surfaces; capping per-PTY replay rings at `512 KiB` and restricting local reattach to `0600` UDS + `PEERCRED` preserves both security and `zenpi`'s low-memory footprint.
