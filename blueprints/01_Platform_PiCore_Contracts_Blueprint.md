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

- [x] [ZPP-005] Execute Business Occam's Razor Prune (`teardown`): hard-delete 9 disposable/domain modules (`src/diagnostics.rs`, `src/persona.rs`, `src/exploration.rs`, `src/goal_daemon.rs`, `src/domain_execution.rs`, `src/domain_store.rs`, `src/domains.rs`, `src/runtime_intent.rs`, `src/sync.rs`) and their obsolete tests while moving `"domains.jsonl"` exclusion into `src/session.rs` (`src/remote/sessions.rs`), preserving historical `persona_selected`/runtime-intent session decode & headless `request_fingerprint` normalization, and returning deterministic retired-command errors in `src/slash.rs`/`src/headless.rs`; slim `src/resources.rs` (drop port-lease & resource-bus UI projections while keeping headless `/resources`), `src/b3.rs` (keep handoffs/digests), `src/governance.rs` (keep budgets/fail-closed controls), and remove `arch_owners`/`arch.jsonl` duplication from `src/project_workspace.rs` & `src/worktree/` plus retired `--goal-*` CLI flags from `src/core.rs`
  - layer: L2
  - teardown: true
  - depends_on: [zpm#ZPM-002, zpm#ZPM-004, ZPP-003, ZPP-004]
  - owned_paths: src/diagnostics.rs, src/persona.rs, src/exploration.rs, src/goal_daemon.rs, src/domain_execution.rs, src/domain_store.rs, src/domains.rs, src/runtime_intent.rs, src/sync.rs, src/b3.rs, src/resources.rs, src/governance.rs, src/core.rs, src/headless.rs, src/session.rs, src/slash.rs, src/project_workspace.rs, src/worktree/, src/remote/sessions.rs, verify/gates/gate_zpp_v4_occam_prune.sh
  - oracle: verify/gates/gate_zpp_v4_occam_prune.sh
  - tier: T2
  - budget: loc<4200
  - est_loc: 2400
  - estimate_basis: net deletion of ~7200 LOC across 9 removed modules + surgical caller/compat cleanup in core/headless/session/slash/resources/b3/governance/project_workspace/worktree (~2260 churn) + gate script (~140)
  - capability: [occam-pruned-platform]
  - canon: [C-ZPI-V4-REFACTOR-SPEC]

- [x] [ZPP-006] Collapse Duplicate Layout Engines (`src/layout.rs` -> `src/synergy/bento/`) & Add `herdr` BSP Ergonomics: fold `TabId`, `PaneId`, responsive breakpoints, `ColumnRatios`, `LayoutPreset`, and legacy `LayoutPreferences` migration from `src/layout.rs` (`1,767` LOC) into a single modular `src/synergy/bento/` engine and delete `src/layout.rs`; fix preset-switch `collapsed` slot normalization so `PresetLayoutSpec::validate` never rejects mode/preset switches; separate v1 wire slot IDs (100% preserved for `zenterm`) from live pane capabilities; add `herdr`-learned insulated `prev_focus` MRU history, predictive `panes_after_split` PTY sizing, overlap-first directional focus (`find_in_direction`), outer-edge fallback keyboard resize, and `topology_signature` for stale-drag safety
  - layer: L2
  - depends_on: [zpm#ZPM-004, ZPP-001, ZPP-005]
  - owned_paths: src/layout.rs, src/synergy/bento.rs, src/synergy/bento/, src/config.rs, verify/gates/gate_zpp_v4_layout_unify.sh
  - oracle: verify/gates/gate_zpp_v4_layout_unify.sh
  - tier: T2
  - budget: loc<3800
  - est_loc: 2800
  - estimate_basis: unify src/layout.rs (1767 LOC) + src/synergy/bento.rs (2541 LOC) into focused src/synergy/bento/ (~2450) + src/config.rs import update (~150) + unit tests & gate (~200)
  - capability: [synergy-bento-tokens, unified-bento-engine]
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-HERDR-TUI-LEARN, C-ZT-V180-ZENPI-SYNERGY-SPEC]

- [x] [ZPP-007] Build `HeadlessAgentBridge` v1, 2,000-Agent Registry Index, Durable Cursor Separation & PTY Alt-Screen/Job-Control Polish (`src/synergy/{mod.rs,bridge.rs,agent_graph.rs,durable.rs}`, `src/dag.rs`, `src/pty_shell.rs`): implement real `HeadlessAgentBridge` v1 (`peek`, `attach`, `steer`, `approve`, `cancel`, `resume` over LF-JSONL) and host-side `AgentRegistry` indexing `2,000+` agents with bounded filter/sort AST (`depth <= 8`, `nodes <= 64`) and bounded `AgentGraphSnapshot` window projection; separate PTY byte offsets, headless event sequences, and historical `goal_daemons` decode in `src/synergy/durable.rs` (never resuming retired `goal:<target>` keys); remove unconditional `--auto` child spawn in `src/dag.rs` (inherit explicit policy + separate stderr); add `?1049h/l` alt-screen tracking, combining-mark preservation, and `herdr`-learned `(pid, start_token)` background job-control tracking in `src/pty_shell.rs`
  - layer: L2
  - depends_on: [ZPP-002, ZPP-004, ZPP-005, ZPP-006]
  - owned_paths: src/synergy/mod.rs, src/synergy/bridge.rs, src/synergy/agent_graph.rs, src/synergy/durable.rs, src/dag.rs, src/pty_shell.rs, verify/gates/gate_zpp_v4_bridge_durable.sh
  - oracle: verify/gates/gate_zpp_v4_bridge_durable.sh
  - tier: T2
  - budget: loc<2600
  - est_loc: 1620
  - estimate_basis: src/synergy/bridge.rs HeadlessAgentBridge v1 + 2k AgentRegistry & filter AST (~680) + durable.rs cursor/goal separation (~220) + agent_graph.rs window projection (~160) + dag.rs policy-safe spawn (~160) + pty_shell.rs ?1049h/combining/job-control tracker (~260) + gate (~140)
  - capability: [agent-relation-dag, durable-session-recovery, headless-agent-bridge-v1]
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-HERDR-TUI-LEARN]

- [x] [ZPP-008] Integrate Deduplicated Core, Protocol, Tooling & Trajectory KV-Cache Engine from PRs #16/#17/#19 (`teardown`): verify PR #16 control-char sanitization in `src/tool_output.rs` (`tests/stage1_tool_output.rs`); fix `BlueprintGate::compile` `src/tools.rs:201` hardcoded `120_000` cap to `MAX_COMMAND_TIMEOUT_MS` (`86_400_000`) without regressing `ZE-201` optional no-default semantics (`tests/tools.rs`); add `Usage.reasoning_tokens`/`new`/`reports_cache` in `src/backend.rs` and DeepSeek/Anthropic-proxy/OpenAI/Gemini breakdowns in `src/protocols/{mod,anthropic,google}.rs`; add UI-independent `src/trajectory.rs` (hardening `wire_metadata` for `content_refs`/`annotations`/`native_history`), `src/core.rs` per-request `RequestFingerprint` + TTFT (clearing `pending_request_metadata` on entry), mandatory hidden `dd22b8b1` `src/context.rs` `estimate_tokens` `"request"` exclusion, `/trajectory` in `src/slash.rs` + `src/headless.rs`, `pub mod trajectory;` in `src/lib.rs`, and 4 MiB-bounded `DagStore::snapshot` / `to_agent_graph_snapshot_bounded` in `src/dag.rs`
  - layer: L2
  - teardown: true
  - depends_on: [zpm#ZPM-005, zpm#ZPM-007, ZPP-005, ZPP-007]
  - owned_paths: src/lib.rs, src/tool_output.rs, src/tools.rs, src/backend.rs, src/protocols/, src/trajectory.rs, src/core.rs, src/context.rs, src/slash.rs, src/headless.rs, src/dag.rs, tests/stage1_tool_output.rs, tests/tools.rs, verify/gates/gate_zpp_v4_pr_core.sh
  - oracle: verify/gates/gate_zpp_v4_pr_core.sh
  - tier: T2
  - budget: loc<2200
  - est_loc: 1450
  - estimate_basis: PR #16 (+63) + PR #17 adapted BlueprintGate/tests (+60) + Usage/protocols (+105) + src/trajectory.rs (+920) + core/context/slash/headless/dag/lib (+220) + gate (~82)
  - capability: [trajectory-kv-cache, pi-core-parity]
  - canon: [C-ZPI-V4-PR-SPEC, C-LINGE-4PRS-LEARN]

- [x] [ZPP-009] Platform Dead-Code Sweep, `src/lib.rs` Visibility Narrowing, `RemoteWorkspaceSpec` & In-Src Test Relocation (`teardown`): add pure 25-LOC `RemoteWorkspaceSpec` parser to `src/synergy/mod.rs` (zero sibling-leaf string tokens); strip `#![allow(dead_code)]` from `src/resources.rs` (`1,757 -> ~450` LOC, moving `ProcessClass` `~65` LOC to `#[cfg(feature = "remote")] src/remote/subscription.rs` and switching `tests/resources.rs` off `#[path]`); prune dead Stage-1 leftovers in `src/governance.rs` (keeping `WorkerBudgetLedger` + `BudgetLedger` + `SummaryCostBudget`), `src/b3.rs` (`884 -> ~320` LOC, preserving historical `HandoffRecord`/`RuntimeIntent` decode + `tests/b3.rs`), and `src/synergy/durable.rs` (relocating inline tests to `tests/durable_unit.rs` while keeping `OutputRing`/`SceneCheckpoint`); replace 1-call `httpdate` in `src/backend.rs` with a 35-LOC RFC-7231 date parser; relocate `src/backend/explicit_tests.rs` (`1,086` LOC) & `src/synergy/bento/tests.rs` (`238` LOC) to `tests/`; narrow non-contract `src/lib.rs` modules to `pub(crate) mod` and sweep every newly surfaced `dead_code` item
  - layer: L2
  - teardown: true
  - depends_on: [zpm#ZPM-009, ZPP-008]
  - owned_paths: src/lib.rs, src/synergy/mod.rs, src/synergy/durable.rs, src/synergy/bento/mod.rs, src/synergy/bento/tests.rs, src/resources.rs, src/remote/subscription.rs, src/governance.rs, src/b3.rs, src/backend.rs, src/backend/explicit_tests.rs, tests/backend_explicit.rs, tests/bento_unit.rs, tests/durable_unit.rs, tests/resources.rs, tests/b3.rs, verify/gates/gate_zpp_v5_prune.sh
  - oracle: verify/gates/gate_zpp_v5_prune.sh
  - tier: T2
  - budget: loc<3500
  - est_loc: 2450
  - estimate_basis: resources/governance/b3/durable dead-code prune (~1050 net churn) + explicit_tests/bento/durable test relocation (~950 move) + RemoteWorkspaceSpec/RFC-7231/lib.rs narrowing (~330) + gate (~120)
  - capability: [v5-occam-teardown, pi-core-parity]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-V5-CARBON-GRILL]

- [ ] [ZPP-010] 3-Tier Memory Foundation, `SessionStore` 1-Pass/`RecordSlot`, `32 MiB` Streaming `SessionMailbox` & `MediaBlobStore` Multimodal Disk-Offload (`src/session.rs`, `src/session_tree.rs`, `src/protocols/blob_store.rs`, `src/protocols/content.rs`, `src/backend.rs`, `src/backend/transport.rs`, `tests/session_fast_open.rs`): eliminate the 3-pass open in `src/session.rs` via single-pass `64 KiB` `BufReader` + `&RawValue` decode + compact `Vec<(u64, RecordSlot)>` index (cutting `240 MiB` journal peak RSS `891 -> <= 340 MiB` CI / `<= 290 MiB` target and open time `359 -> <= 110 ms`) and upgrade `list_sessions` to O(1) line-1 header + `16 KiB` tail scan with `(path, mtime, len)` cache and corrupt-file skip (`< 18 ms` for 200 sessions); expose `pub fn mailbox_path`, add bounded `WouldBlock` retry (`20 x 5 ms`), raise `SessionMailbox` caps (`MAX_MAILBOX_BYTES` `8 -> 32 MiB`, `MAX_MAILBOX_MESSAGES` `256 -> 1024`, page `256 KiB -> 1 MiB`), and replace `SessionMailbox::recover()` whole-file `read_to_end` with streaming `BufReader` + automatic expired/terminal compaction at `75%` (`24 MiB`); build zero-dep content-addressed `MediaBlobStore` (`src/protocols/blob_store.rs` at `<zenpi_home>/blobs/<sha256[..2]>/<sha256>.blob`, `0600`, atomic tmp+fsync+rename, `O_NOFOLLOW`, ref-safe `1 GiB` / `7-day` GC), add `MediaSource::SpilledBlob` + `AttachmentPayload::SpilledBlob` (auto-spilling media `> 256 KiB` or session cache `> 4 MiB` and raising `MAX_ATTACHMENT_BYTES` `10 -> 20 MiB`, `MAX_TOTAL_ATTACHMENT_BYTES` `20 -> 50 MiB`, `MAX_RESPONSE_BYTES` `4 -> 16 MiB`), replace `idempotency_key` full-body copy with streaming `HashWriter`, and add `64 KiB` chunked base64 `transport::send_stream` cutting `20 MiB` multimodal peak RAM delta `~110 -> <= 12 MiB`; lock in `tests/session_fast_open.rs`
  - layer: L2
  - depends_on: [ZPP-009]
  - owned_paths: src/session.rs, src/session_tree.rs, src/protocols/blob_store.rs, src/protocols/content.rs, src/backend.rs, src/backend/transport.rs, tests/session_fast_open.rs, verify/gates/gate_zpp_v5_memory_blobs.sh
  - oracle: verify/gates/gate_zpp_v5_memory_blobs.sh
  - tier: T2
  - budget: loc<2800
  - est_loc: 1850
  - estimate_basis: src/session.rs 1-pass RecordSlot + O(1) list_sessions + 32 MiB streaming/compacting SessionMailbox + retry (~760) + src/protocols/blob_store.rs & content.rs SpilledBlob + ref-safe GC (~420) + backend.rs/transport.rs HashWriter idempotency + 64 KiB streaming base64 send_stream (~290) + tests/session_fast_open.rs (~280) + gate (~100)
  - capability: [v5-perf-streaming, tiered-memory-blob-offload, pi-core-parity]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-V5-CARBON-GRILL]

- [ ] [ZPP-011] In-Place Monolith Decomposition (`core/`, `headless/`, `slash/`, `project_workspace/`, `worktree/`), Lazy `4 MiB` Active Own-Session Buffers, `MediaBlobStore` Attachment Wiring & WAL Coalescing (`teardown`): decompose giant monoliths in-place (`<= 1,800` prod LOC/file) while preserving 100% `zenpi::core::*`, `zenpi::headless::*`, and `zenpi::slash_actions::*` `pub use` source compatibility: split `src/core.rs` (`9,641` LOC) into `src/core/{mod,cli,turn_loop,compaction,selection}.rs`, wiring `materialize_attachments` through `MediaBlobStore` (`> 256 KiB` / `> 4 MiB` disk offload + post-turn staging `shrink_to(0)` release) and coalescing non-security WAL metadata appends per step while preserving strict pre-side-effect & approval `durable_sync` barriers; split `src/headless.rs` (`7,378` LOC) into `src/headless/{mod,async_loop,replay,views,dispatch}.rs`, raising lazy on-demand own-session async queues (`MAX_ASYNC_PROVIDER_BYTES` & `MAX_ASYNC_AGENT_BYTES` `1 -> 4 MiB`, `0 B` when idle) and shrinking idle buffers cleanly; unify `src/slash.rs` + `src/slash_actions.rs` + headless slash views into `src/slash/{mod,parse,actions,format}.rs` returning typed domain structs (JSON for headless, clean 1–6 line human cards for `--solo` & `--mode tui`); split `src/project_workspace.rs` (`5,219` LOC, relocating `1,736` inline test LOC to `tests/project_workspace_unit.rs`); prune 18 verified 0-caller dead methods in `src/worktree/` and split `worktree_host.rs` (`4,126` LOC -> `<= 1,800` prod LOC/file)
  - layer: L2
  - teardown: true
  - depends_on: [ZPP-010]
  - owned_paths: src/lib.rs, src/core.rs, src/core/, src/headless.rs, src/headless/, src/slash.rs, src/slash_actions.rs, src/slash/, src/project_workspace.rs, src/project_workspace/, src/worktree/, tests/project_workspace_unit.rs, tests/slash_actions_unit.rs, verify/gates/gate_zpp_v5_monolith_split.sh
  - oracle: verify/gates/gate_zpp_v5_monolith_split.sh
  - tier: T2
  - budget: loc<4800
  - est_loc: 3650
  - estimate_basis: structural in-place split of core/headless/slash/project_workspace/worktree + typed slash formatters (~2450) + MediaBlobStore materialize_attachments & lazy 4 MiB own-session buffers/shrink (~150) + relocated unit tests (~900) + gate checking <=1800 prod LOC/file (~150)
  - capability: [v5-occam-teardown, v5-perf-streaming, tiered-memory-blob-offload]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-V5-CARBON-GRILL]

- [ ] [ZPP-013] First-Class `pi`-Parity GPT/OpenAI/Codex Engine, Static `ModelRegistry` & `opencode` Provider Hardening (`src/providers/`, `src/backend.rs`, `src/backend/transport.rs`, `src/protocols/`, `src/system_prompt.rs`, `tests/gpt_responses_parity.rs`): back `ModelRegistry` defaults with `&'static`/`OnceLock`, align `openai` `gpt-5.4` (`1_050_000` ctx) vs `openai-codex` `gpt-5.4` (`272_000` ctx), add missing `pi-mono` GPT/Codex entries (`gpt-5-nano`, `gpt-5.4-nano`, `gpt-5.3-codex-spark`, `gpt-4.1-mini`, `gpt-4.1-nano`, `gpt-4o`, `o3-mini`), inherit dated snapshots (`gpt-5.4-YYYY-MM-DD` -> `gpt-5.4`), embed static `USD/1M` pricing for `/cost`, and default `openai` API-key routes to `Protocol::Responses` (preserving `ChatCompletions` for gateways); close all 8 GPT/Codex `responses.rs`/`mod.rs`/`backend.rs` gaps vs `pi-mono` (send `reasoning: { effort, summary: "auto" }` + `include: ["reasoning.encrypted_content"]`, accept & replay signed same-scope `encrypted_content` reasoning items via `native_history` while `history.rs` strips cross-model/account opaque items, map Codex `response.done` to `response.completed`, ignore benign trailing `data: [DONE]`, emit reasoning deltas on strict & non-strict streams, tolerate forward-compat output items like `web_search_call`/`compaction`, default non-empty Codex `instructions` & hoist `TurnRole::System` on Codex / `developer` role on OpenAI reasoning, clamp `prompt_cache_key <= 64`, send Codex `session-id`/`x-client-request-id` + `parallel_tool_calls: true` + default `text.verbosity: "low"`, support tool-result `input_image` via `SpilledBlob` + `"detail": "auto"`, clamp `max_output_tokens >= 16` & smooth cross-model reasoning effort clamping, parse ChatGPT `usage_limit_reached`/`resets_at` errors); close `opencode` `OC-007/010/012` gaps (retryable zero-delta `StreamTransient` for `overloaded_error`/`server_error`/`rate_limit_exceeded`/HTTP 529, `HeaderTimeout` vs `ResponseStreamError`, surrogate/empty-turn/JSON-Schema sanitization, `google.rs:452` `ByteCountWriter`, nested monorepo `AGENTS.md` walk-up); lock offline deterministic coverage in `tests/gpt_responses_parity.rs`
  - layer: L2
  - depends_on: [ZPP-010]
  - owned_paths: src/providers/, src/backend.rs, src/backend/transport.rs, src/protocols/, src/system_prompt.rs, tests/gpt_responses_parity.rs, verify/gates/gate_zpp_v5_gpt_parity.sh
  - oracle: verify/gates/gate_zpp_v5_gpt_parity.sh
  - tier: T2
  - budget: loc<2600
  - est_loc: 1680
  - estimate_basis: static ModelRegistry + GPT/Codex catalog/snapshot-inheritance/pricing (~260) + responses.rs/protocols/mod.rs/history.rs encrypted_content signed replay, response.done, tool input_image, Codex instructions/headers/clamping (~580) + backend/transport/google OC-007/010/012 StreamTransient/HeaderTimeout/sanitizer/ByteCountWriter/AGENTS.md (~360) + tests/gpt_responses_parity.rs offline suite (~380) + gate (~100)
  - capability: [pi-gpt-responses-parity, v5-perf-streaming, pi-core-parity]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-PI-CODEX-SOLO-LEARN, C-V5-CARBON-GRILL]

- [ ] [ZPP-012] Live v2 1-to-Many Subagent Pipe Supervisor (`8 MiB` Comm Ring), `BlobRef` `session_mail_{read,send}`, `edit_file` Multi-Hunk & Host-Routed `/agent`/`/mail`/`/cost`/`/rewind` (`src/synergy/{mod,subagent,bridge}.rs`, `src/protocol.rs`, `src/dag.rs`, `src/tools.rs`, `src/core/`, `src/slash/`, `src/headless/`): add thin `src/synergy/subagent.rs` (`~160` LOC, `#![forbid(unsafe_code)]`, wrapping `HeadlessAgentBridge` v1 `AgentPreviewSnapshot` + full `Option<ApprovalRequest>` + `spawn_order`); fix `src/synergy/bridge.rs` to emit `"schema_version": 2` + `digest` and enforce optional `digest`/`message` child-side on `Command::Approve` in `src/protocol.rs` & `src/headless/`; upgrade `src/dag.rs::SpawnedWorker` to `.process_group(0)` + `Stdio::piped()` stdout reader teeing LF-JSONL to `.zenpi/workers/<node>.log` backed by a lazy `2 MiB`/worker (`8 MiB` host aggregate) inter-session comm ring, emitting `"schema_version": 2` + monotonic `"id"` on stdin, parsing real headless v2 frames (`text_delta`/`reasoning_delta`/`tool_call`/`tool_result`/`approval_request`/`usage`/`completed`/`error`/`failed`/`response`), propagating parent `--tools`/deny scope (`OC-002`), and exposing `approve_worker`, `cancel_worker`, and `shutdown_all_workers`; bind `session_path`/`session_id`/`default_dag_node` on `ToolContext` in both `Agent::set_tools` and `Agent::replace_session_with_commit`, resolve `DagStore` via `context.workspace_root()` with lazy `"main"` upsert, add side-effect-split `session_mail_read` (`ReadOnly`: bounded `<= 256` same-`cwd` `list_sessions` | `inbox`, resolving `BlobRef` descriptors) + `session_mail_send` (`WorkspaceWrite`: `send` | `reply` with `in_reply_to`, spilling `> 64 KiB` payloads into `MediaBlobStore` as `BlobRef`) to `BUILTIN_TOOL_NAMES`/`BuiltinSelection`, and add optional atomic multi-hunk `edits` + closest-line mismatch hint to `edit_file`; expose host-routed `slash::agent_control` (`/agent`, alias `/subagents`), `slash::mail_control` (`/mail`), `/cost`, and `/rewind`; lock end-to-end coverage in `tests/solo_subagent_mail.rs`
  - layer: L2
  - depends_on: [ZPP-011, ZPP-013]
  - owned_paths: src/synergy/mod.rs, src/synergy/subagent.rs, src/synergy/bridge.rs, src/protocol.rs, src/dag.rs, src/tools.rs, src/core/, src/slash/, src/headless/, tests/solo_subagent_mail.rs, verify/gates/gate_zpp_v5_subagent_mail.sh
  - oracle: verify/gates/gate_zpp_v5_subagent_mail.sh
  - tier: T2
  - budget: loc<2600
  - est_loc: 1760
  - estimate_basis: src/synergy/subagent.rs & bridge.rs v2/digest fix (~240) + protocol.rs Approve digest (~40) + dag.rs v2 pipe/8 MiB comm ring/pgroup/OC-002/shutdown (~420) + tools.rs BlobRef session_mail_{read,send} & edit_file multi-hunk (~430) + core/slash/headless binding & /agent /mail /cost /rewind (~260) + tests/solo_subagent_mail.rs (~280) + gate (~90)
  - capability: [subagent-session-bus, tiered-memory-blob-offload, headless-agent-bridge-v1, pi-core-parity]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-PI-CODEX-SOLO-LEARN, C-V5-CARBON-GRILL]

## Decisions

- DECIDE mirror_zenterm_bento_and_tokens_in_synergy=true because placing `BentoLayoutSpec` v1, Freeform split-tree ops, `DesignTokens`, and `AgentGraphSnapshot` v1 inside `src/synergy/` guarantees byte-identical schema serialization with `zenterm` `PLT-019` while letting `zpt` (TUI) and `zpo` (SSH) share models without ever importing each other.
- DECIDE pi_parity_uses_offline_mock_harness=true because `ZPP-003` must stay deterministic, fast, and secret-free in CI; replaying recorded SSE/tool/compaction fixtures extracted from `../pi-mono` (`bbb61e34a`) proves 1:1 `pi` behavior without requiring live API keys.
- DECIDE durable_ring_512kib_and_0600_uds=true because `zenterm`'s `V170` scale audit proved unbounded rings cause RSS blowups and localhost TCP opens CSRF/hijack surfaces; capping per-PTY replay rings at `512 KiB` and restricting local reattach to `0600` UDS + `PEERCRED` preserves both security and `zenpi`'s low-memory footprint.
- DECIDE unify_subagent_pipe_and_session_mailbox_zero_daemon=true because `zenpi` already owns file-locked `DagStore` child spawning and durable `SessionMailbox` sidecars; upgrading `dag.rs` with `.process_group(0)` live v2 LF-JSONL stdout teeing + `HeadlessAgentBridge` snapshots and exposing `SessionMailbox` via side-effect-split `session_mail_{read,send}` + host-routed `/agent`/`/mail` avoids any external coordinator daemon while fixing the existing non-`--auto` child approval deadlock.
- DECIDE preserve_public_module_paths_on_monolith_split=true because `zenpi::core::*` (`160` test refs), `zenpi::headless::*` (`43` refs), and `zenpi::slash_actions::*` (`5` tests + `remote/`) are heavily imported; splitting in-place into directory modules with `pub use` re-exports eliminates 9k-LOC monoliths with zero downstream churn.
- DECIDE three_tier_memory_with_disk_blob_offload=true because `8 MiB` is strictly an idle fleet RSS ceiling (`tools/load_agents.py`), not an active session or multimodal working-set cap; lazily allocating larger active own-session (`4 MiB` async queues / `16–32 MiB` working window) and inter-session (`8 MiB` host comm ring / `32 MiB` streaming `SessionMailbox`) buffers while spilling `> 256 KiB` multimodal attachments and `> 64 KiB` peer-session payloads to `0600` content-addressed `MediaBlobStore` files with `64 KiB` streaming base64 uploads cuts `20 MiB` multimodal peak RAM spikes from `~110 MiB` to `<= 12 MiB` while keeping 2,000 idle fleet agents `<= 5.0 MiB`.
- DECIDE pi_parity_gpt_codex_signed_encrypted_reasoning=true because `openai` Responses and `openai-codex` (`store: false`) return `encrypted_content` reasoning items, `response.done` terminals, and forward-compatible output items; accepting and replaying same-scope signed `native_history` reasoning envelopes (matching `chat.rs`'s `history_digest` + `history.rs` cross-model/account stripping) achieves full `pi` GPT-5/Codex coding parity without ever leaking opaque reasoning across accounts or models.
