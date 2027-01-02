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
  - depends_on: [zpm#ZPM-002, zpm#ZPM-004]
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
  - depends_on: [ZPP-005]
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
  - depends_on: [ZPP-006]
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
  - depends_on: [zpm#ZPM-005, zpm#ZPM-007]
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

- [x] [ZPP-010] 3-Tier Memory Foundation, `SessionStore` 1-Pass/`RecordSlot`, `32 MiB` Streaming `SessionMailbox` & `MediaBlobStore` Multimodal Disk-Offload (`src/session.rs`, `src/session_tree.rs`, `src/protocols/blob_store.rs`, `src/protocols/content.rs`, `src/backend.rs`, `src/backend/transport.rs`, `tests/session_fast_open.rs`): eliminate the 3-pass open in `src/session.rs` via single-pass `64 KiB` `BufReader` + `&RawValue` decode + compact `Vec<(u64, RecordSlot)>` index (cutting `240 MiB` journal peak RSS `891 -> <= 340 MiB` CI / `<= 290 MiB` target and open time `359 -> <= 110 ms`) and upgrade `list_sessions` to O(1) line-1 header + `16 KiB` tail scan with `(path, mtime, len)` cache and corrupt-file skip (`< 18 ms` for 200 sessions); expose `pub fn mailbox_path`, add bounded `WouldBlock` retry (`20 x 5 ms`), raise `SessionMailbox` caps (`MAX_MAILBOX_BYTES` `8 -> 32 MiB`, `MAX_MAILBOX_MESSAGES` `256 -> 1024`, page `256 KiB -> 1 MiB`), and replace `SessionMailbox::recover()` whole-file `read_to_end` with streaming `BufReader` + automatic expired/terminal compaction at `75%` (`24 MiB`); build zero-dep content-addressed `MediaBlobStore` (`src/protocols/blob_store.rs` at `<zenpi_home>/blobs/<sha256[..2]>/<sha256>.blob`, `0600`, atomic tmp+fsync+rename, `O_NOFOLLOW`, ref-safe `1 GiB` / `7-day` GC), add `MediaSource::SpilledBlob` + `AttachmentPayload::SpilledBlob` (auto-spilling media `> 256 KiB` or session cache `> 4 MiB` and raising `MAX_ATTACHMENT_BYTES` `10 -> 20 MiB`, `MAX_TOTAL_ATTACHMENT_BYTES` `20 -> 50 MiB`, `MAX_RESPONSE_BYTES` `4 -> 16 MiB`), replace `idempotency_key` full-body copy with streaming `HashWriter`, and add `64 KiB` chunked base64 `transport::send_stream` cutting `20 MiB` multimodal peak RAM delta `~110 -> <= 12 MiB`; lock in `tests/session_fast_open.rs`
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

- [x] [ZPP-011] In-Place Monolith Decomposition (`core/`, `headless/`, `slash/`, `project_workspace/`, `worktree/`), Lazy `4 MiB` Active Own-Session Buffers, `MediaBlobStore` Attachment Wiring & WAL Coalescing (`teardown`): decompose giant monoliths in-place (`<= 1,800` prod LOC/file) while preserving 100% `zenpi::core::*`, `zenpi::headless::*`, and `zenpi::slash_actions::*` `pub use` source compatibility: split `src/core.rs` (`9,641` LOC) into `src/core/{mod,cli,turn_loop,compaction,selection}.rs`, wiring `materialize_attachments` through `MediaBlobStore` (`> 256 KiB` / `> 4 MiB` disk offload + post-turn staging `shrink_to(0)` release) and coalescing non-security WAL metadata appends per step while preserving strict pre-side-effect & approval `durable_sync` barriers; split `src/headless.rs` (`7,378` LOC) into `src/headless/{mod,async_loop,replay,views,dispatch}.rs`, raising lazy on-demand own-session async queues (`MAX_ASYNC_PROVIDER_BYTES` & `MAX_ASYNC_AGENT_BYTES` `1 -> 4 MiB`, `0 B` when idle) and shrinking idle buffers cleanly; unify `src/slash.rs` + `src/slash_actions.rs` + headless slash views into `src/slash/{mod,parse,actions,format}.rs` returning typed domain structs (JSON for headless, clean 1–6 line human cards for `--solo` & `--mode tui`); split `src/project_workspace.rs` (`5,219` LOC, relocating `1,736` inline test LOC to `tests/project_workspace_unit.rs`); prune 18 verified 0-caller dead methods in `src/worktree/` and split `worktree_host.rs` (`4,126` LOC -> `<= 1,800` prod LOC/file)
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

- [x] [ZPP-013] First-Class `pi`-Parity GPT/OpenAI/Codex Engine, Static `ModelRegistry` & `opencode` Provider Hardening (`src/providers/`, `src/backend.rs`, `src/backend/transport.rs`, `src/protocols/`, `src/system_prompt.rs`, `tests/gpt_responses_parity.rs`): back `ModelRegistry` defaults with `&'static`/`OnceLock`, align `openai` `gpt-5.4` (`1_050_000` ctx) vs `openai-codex` `gpt-5.4` (`272_000` ctx), add missing `pi-mono` GPT/Codex entries (`gpt-5-nano`, `gpt-5.4-nano`, `gpt-5.3-codex-spark`, `gpt-4.1-mini`, `gpt-4.1-nano`, `gpt-4o`, `o3-mini`), inherit dated snapshots (`gpt-5.4-YYYY-MM-DD` -> `gpt-5.4`), embed static `USD/1M` pricing for `/cost`, and default `openai` API-key routes to `Protocol::Responses` (preserving `ChatCompletions` for gateways); close all 8 GPT/Codex `responses.rs`/`mod.rs`/`backend.rs` gaps vs `pi-mono` (send `reasoning: { effort, summary: "auto" }` + `include: ["reasoning.encrypted_content"]`, accept & replay signed same-scope `encrypted_content` reasoning items via `native_history` while `history.rs` strips cross-model/account opaque items, map Codex `response.done` to `response.completed`, ignore benign trailing `data: [DONE]`, emit reasoning deltas on strict & non-strict streams, tolerate forward-compat output items like `web_search_call`/`compaction`, default non-empty Codex `instructions` & hoist `TurnRole::System` on Codex / `developer` role on OpenAI reasoning, clamp `prompt_cache_key <= 64`, send Codex `session-id`/`x-client-request-id` + `parallel_tool_calls: true` + default `text.verbosity: "low"`, support tool-result `input_image` via `SpilledBlob` + `"detail": "auto"`, clamp `max_output_tokens >= 16` & smooth cross-model reasoning effort clamping, parse ChatGPT `usage_limit_reached`/`resets_at` errors); close `opencode` `OC-007/010/012` gaps (retryable zero-delta `StreamTransient` for `overloaded_error`/`server_error`/`rate_limit_exceeded`/HTTP 529, `HeaderTimeout` vs `ResponseStreamError`, surrogate/empty-turn/JSON-Schema sanitization, `google.rs:452` `ByteCountWriter`, nested monorepo `AGENTS.md` walk-up); lock offline deterministic coverage in `tests/gpt_responses_parity.rs`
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

- [x] [ZPP-012] Live v2 1-to-Many Subagent Pipe Supervisor (`8 MiB` Comm Ring), `BlobRef` `session_mail_{read,send}`, `edit_file` Multi-Hunk & Host-Routed `/agent`/`/mail`/`/cost`/`/rewind` (`src/synergy/{mod,subagent,bridge}.rs`, `src/protocol.rs`, `src/dag.rs`, `src/tools.rs`, `src/core/`, `src/slash/`, `src/headless/`): add thin `src/synergy/subagent.rs` (`~160` LOC, `#![forbid(unsafe_code)]`, wrapping `HeadlessAgentBridge` v1 `AgentPreviewSnapshot` + full `Option<ApprovalRequest>` + `spawn_order`); fix `src/synergy/bridge.rs` to emit `"schema_version": 2` + `digest` and enforce optional `digest`/`message` child-side on `Command::Approve` in `src/protocol.rs` & `src/headless/`; upgrade `src/dag.rs::SpawnedWorker` to `.process_group(0)` + `Stdio::piped()` stdout reader teeing LF-JSONL to `.zenpi/workers/<node>.log` backed by a lazy `2 MiB`/worker (`8 MiB` host aggregate) inter-session comm ring, emitting `"schema_version": 2` + monotonic `"id"` on stdin, parsing real headless v2 frames (`text_delta`/`reasoning_delta`/`tool_call`/`tool_result`/`approval_request`/`usage`/`completed`/`error`/`failed`/`response`), propagating parent `--tools`/deny scope (`OC-002`), and exposing `approve_worker`, `cancel_worker`, and `shutdown_all_workers`; bind `session_path`/`session_id`/`default_dag_node` on `ToolContext` in both `Agent::set_tools` and `Agent::replace_session_with_commit`, resolve `DagStore` via `context.workspace_root()` with lazy `"main"` upsert, add side-effect-split `session_mail_read` (`ReadOnly`: bounded `<= 256` same-`cwd` `list_sessions` | `inbox`, resolving `BlobRef` descriptors) + `session_mail_send` (`WorkspaceWrite`: `send` | `reply` with `in_reply_to`, spilling `> 64 KiB` payloads into `MediaBlobStore` as `BlobRef`) to `BUILTIN_TOOL_NAMES`/`BuiltinSelection`, and add optional atomic multi-hunk `edits` + closest-line mismatch hint to `edit_file`; expose host-routed `slash::agent_control` (`/agent`, alias `/subagents`), `slash::mail_control` (`/mail`), `/cost`, and `/rewind`; lock end-to-end coverage in `tests/solo_subagent_mail.rs`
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

- [x] [ZPP-014] Zenterm-Parity L1 Tab & L2 Page Layered Profile Spec (`TabPageProfileSpec v1`), 3-State `PageResidency` & SubTab/Recovery Checkpointing (`src/synergy/profile.rs`, `src/synergy/mod.rs`, `src/config.rs`, `src/project_workspace/`, `src/worktree/subtab.rs`, `tests/tab_page_profile.rs`): implement sparse 3-layer `EffectiveProfile::resolve(global, tab_override, page_override, explicit_confirm)` in `src/synergy/profile.rs` (`#![forbid(unsafe_code)]`, zero leaf deps, mirrored cleanly to `zenterm` `Workspace/Tab.meta["agent_profile"]`) supporting `provider_profile`, `model`, `reasoning_effort`, `approval_mode` (non-escalating child/page guard matching Lean 4 `ProfileCascadeV1`, preserving `ZPP-007`+`OC-002`), `tools_policy`, `accent` (`AccentToken` 6-color parity), `env_refs` (**allowlisted variable/auth-slot names ONLY — `0` literal values, hard-rejecting `LD_*`/`DYLD_*`/`PATH`/`HOME`/`SSH_*`/`GIT_SSH*`**), `memory_tier` (`Resident | LazyHibernate | EphemeralBtw`), and `layout_template` (`Freeform | PresetTemplate(kind)` — excluding `Solo` & workspace-global `Dashboard` per `zenterm` `V182` Flaw `F1`); extend `ProjectTab`/`ProjectWorkspace`, authoritative L2 `src/worktree/subtab.rs::HostSubtab`, and `SessionRecoverySnapshot` (`src/synergy/mod.rs`) with forward-compat sparse overrides; implement **3-state `PageResidency::{Active, BusyBackground, Hibernated}`** (hibernating ONLY when `phase == Idle && pending_approvals == 0 && pinned_btw == 0`, preserving active streams/approvals/pinned `/btw` in `BusyBackground` while trimming cold pages to `<= 3 KiB` dirty RAM & `< 2 ms` wake); lock in `tests/tab_page_profile.rs`
  - layer: L6
  - depends_on: [zpm#ZPM-011]
  - owned_paths: src/synergy/profile.rs, src/synergy/mod.rs, src/config.rs, src/project_workspace/, src/worktree/subtab.rs, tests/tab_page_profile.rs, verify/gates/gate_zpp_v6_profiles.sh
  - oracle: verify/gates/gate_zpp_v6_profiles.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 1120
  - estimate_basis: src/synergy/profile.rs + SessionRecoverySnapshot (~380) + src/config.rs, src/project_workspace/ & src/worktree/subtab.rs (~390) + tests/tab_page_profile.rs (~260) + gate (~90)
  - capability: [tab-page-layered-profiles, synergy-bento-tokens]
  - canon: [C-ZPI-V6-MEM-PROFILE-SPEC, C-V6-CARBON-GRILL]

- [x] [ZPP-015] Rust Extreme Asymmetric Non-Shrinking WORM `PROT_READ` Engine (`SlabABI v1`), Exact `32B` `SpineEntryV1`, Hard-Link Lineage GC & Blob/Legacy Compat (`src/slab/`, `src/lib.rs`, `src/session.rs`, `src/session_tree.rs`, `src/protocols/blob_store.rs`, `tests/slab_prefix_cache.rs`): implement pure `#![forbid(unsafe_code)]` Little-Endian `SlabABI v1` byte codecs in `src/slab/abi.rs` (`64B` `SlabHeaderV1`, `64B` `TurnFrameHeaderV1` with all **8 `RecordKind`s**, `RelSpan32`, `blob_ref_count`, `16B` `ContentAtomV1`, `64B` `SpineHeaderV1`, **exact `32B` zero-padding `SpineEntryV1`**, `256B` `BranchManifestV1`, Castagnoli CRC32C); isolate all OS VM syscalls inside ONE audited module `src/slab/vm.rs` (`<= 240 LOC`: **Strict Non-Shrinking WORM Inode Law** — `0` `ftruncate` on live slabs eliminating macOS `flock`-on-`close` `SIGBUS`, `0` `SYS_mseal` on dynamic VMAs, `O_NOFOLLOW`/`S_IFREG`/`st_size >= len` + `mmap(PROT_READ, MAP_SHARED)` + immediate `close(fd)`, dynamic `Arc<MmapSegment>` remap on growth, runtime `4K`/`16K` page size, Linux `MADV_DONTNEED`, macOS `MADV_FREE_REUSABLE`/`MADV_FREE_REUSE`); implement crash-atomic cross-process commit (`fallocate`/`F_PREALLOCATE` with `fst_offset=0` → `pwrite(frame)` advancing `st_size` → `pwrite(32B SpineEntryV1)`), `fs::hard_link` `deps/` + `EXDEV` range-copy/`clonefile` fallback, `MAX_EXTENT_CHAIN = 8` tiny-tail coalescing, and copy-compact + `unlink(old)` GC in `src/slab/{mod,extent,spine,gc}.rs`; upgrade `SessionStore`/`fork_at_tree_leaf` (`src/session.rs`, `src/session_tree.rs`) with lazy `TurnView<'_>` API + legacy `<path>.jsonl` auto-detect; wire `HAS_BLOBS` `.slab` ref scanning into `MediaBlobStore::gc` (`src/protocols/blob_store.rs`); lock multi-process physical page sharing, torn-tail recovery, parent-delete, `EXDEV`, and shared Lean `slab_abi_v1.tsv` golden parity in `tests/slab_prefix_cache.rs`
  - layer: L6
  - depends_on: [zpm#ZPM-011]
  - owned_paths: src/slab/, src/lib.rs, src/session.rs, src/session_tree.rs, src/protocols/blob_store.rs, tests/slab_prefix_cache.rs, verify/gates/gate_zpp_v6_slab.sh
  - oracle: verify/gates/gate_zpp_v6_slab.sh
  - tier: T3
  - budget: loc<2600
  - est_loc: 1650
  - estimate_basis: src/slab/{mod,abi,vm,extent,spine,gc}.rs (~820) + src/session.rs, session_tree.rs, lib.rs & blob_store.rs (~460) + tests/slab_prefix_cache.rs incl. Lean TSV vectors (~270) + gate (~100)
  - capability: [prot-read-lineage-extent, tiered-memory-blob-offload]
  - canon: [C-ZPI-V6-MEM-PROFILE-SPEC, C-V6-CARBON-GRILL, C-RAISIN-ZENPI-SUB-SPEC]

- [x] [ZPP-016] Lazy `TurnView<'_>` Consumer Migration Across Core/Headless/Trajectory & Zero-Copy `ContentAtomV1` Scatter-Gather Wire Framing (`src/core/`, `src/context.rs`, `src/trajectory.rs`, `src/headless/`, `src/protocols/`, `src/backend.rs`, `src/backend/transport.rs`, `tests/slab_lazy_wire.rs`): eliminate eager `turns() -> &[Turn]` `Vec<Turn>` heap inflation across `src/core/turn_loop.rs`, `src/context.rs`, `src/trajectory.rs`, and `src/headless/` by migrating hot read paths to lazy `TurnView<'_>` iteration over `PROT_READ` extents (preserving 100% compatibility with `/compact`, `/rewind`, encrypted reasoning replay, and legacy `.jsonl` sessions); implement zero-copy `ContentAtomV1` scatter-gather streaming in `src/protocols/{anthropic,openai*}.rs`, `src/backend.rs`, and `src/backend/transport.rs` injecting Anthropic rolling `"cache_control":{"type":"ephemeral"}` and OpenAI Responses envelopes dynamically without mutating or duplicating slab payload bytes (`~100%` upstream LLM KV-cache hit); lock in `tests/slab_lazy_wire.rs`
  - layer: L7
  - depends_on: [ZPP-015]
  - owned_paths: src/core/, src/context.rs, src/trajectory.rs, src/headless/, src/protocols/, src/backend.rs, src/backend/transport.rs, tests/slab_lazy_wire.rs, verify/gates/gate_zpp_v6_lazy_wire.sh
  - oracle: verify/gates/gate_zpp_v6_lazy_wire.sh
  - tier: T2
  - budget: loc<2400
  - est_loc: 1480
  - estimate_basis: core/context/trajectory/headless lazy TurnView migration (~740) + protocols/backend scatter-gather ContentAtomV1 streaming (~420) + tests/slab_lazy_wire.rs & gate (~320)
  - capability: [lazy-slab-turnview-wire, prot-read-lineage-extent, pi-gpt-responses-parity]
  - canon: [C-ZPI-V6-MEM-PROFILE-SPEC, C-V6-CARBON-GRILL]

- [x] [ZPP-017] Zero-Tokio Two-Tier `/btw` Engine, Lazy `CatalogROSlab v1` (+ SPKI Pins) & Rootless Cross-OS Empirical Rust Ceiling Gate (`src/synergy/{roslab_abi,btw_contract,mod}.rs`, `src/core/{btw,mod}.rs`, `src/slab/roslab.rs`, `tools/bench_memory_ceiling.py`, `tests/btw_two_tier_memory.rs`): preserve `zenpi`'s zero-Tokio rule (`normal_dependencies_max = 17`, `0` `tokio`) by implementing read-only intra-process `/btw` in `src/core/btw.rs` over `Condvar(16)` permit limiting + bounded custom-stack OS threads (`thread::Builder::new().stack_size(128 * 1024)` -> `~24–32 KiB` faulted PSS) + `Arc<LineageSnapshot>` + shared `ureq::Agent` keep-alive pool + `transport::with_cancellation` instant socket abort on `Esc` (mutating `dag_spawn` stays process-isolated over shared `PROT_READ` parent extents); re-export pure `#![forbid(unsafe_code)]` `SlabABI v1`, `CatalogROSlab v1`, and `BtwContract v1` from `src/synergy/`; implement lazy `~/.zenpi/catalog.roslab` (`0600`, `O_NOFOLLOW`, dynamic user `config.toml` profiles + `skills/` index + pre-extracted provider SPKI SHA-256 pins shared with `raisin-pi`, while keeping static `ModelRegistry`/prompts in kernel-shared binary `.rodata` for `0` idle `VmRSS` regression on `G-LOAD(2000)` `<= 5.50 MiB`) + post-turn allocator trim (`malloc_trim` Linux / `malloc_zone_pressure_relief` macOS); add `tools/bench_memory_ceiling.py` measuring real Linux `smaps_rollup` (`Pss`/`Private_Dirty`) and macOS `libproc::proc_pid_rusage(RUSAGE_INFO_V4).ri_phys_footprint` (`0` root/SIP) across `1` Main `100 MiB` + `20` `/btw` + `50` Idle AND `100`-process fleets, writing `Docs/quality/load/v6-rust-memory-ceiling.json`; lock in `tests/btw_two_tier_memory.rs`
  - layer: L7
  - depends_on: [ZPP-014, ZPP-016]
  - owned_paths: src/synergy/roslab_abi.rs, src/synergy/btw_contract.rs, src/synergy/mod.rs, src/core/btw.rs, src/core/mod.rs, src/slab/roslab.rs, tools/bench_memory_ceiling.py, tests/btw_two_tier_memory.rs, verify/gates/gate_zpp_v6_btw_ceiling.sh
  - oracle: verify/gates/gate_zpp_v6_btw_ceiling.sh
  - tier: T2
  - budget: loc<2000
  - est_loc: 1180
  - estimate_basis: src/synergy/{roslab_abi,btw_contract,mod}.rs (~210) + src/core/btw.rs zero-Tokio 128K-stack Condvar(16) (~310) + src/slab/roslab.rs lazy catalog + SPKI pin export (~240) + tools/bench_memory_ceiling.py ri_phys_footprint/smaps_rollup (~190) + tests/btw_two_tier_memory.rs & gate (~230)
  - capability: [two-tier-btw-roslab, prot-read-lineage-extent, tab-page-layered-profiles]
  - canon: [C-ZPI-V6-MEM-PROFILE-SPEC, C-V6-CARBON-GRILL, C-RAISIN-ZENPI-SUB-SPEC]

- [x] [ZPP-018] Harden Chat SSE/JSON Streaming, Long-Reasoning Bounds, DeepSeek Builtin Catalog & Recoverable Malformed Tool-Call Turn Loop for Issues `#21`–`#24` (`src/backend.rs`, `src/protocols/chat.rs`, `src/providers/registry.rs`, `src/core/turn_loop.rs`, `src/core/compaction.rs`, `tests/deepseek_chat_resilience.rs`, `tests/stage1_chat_stream.rs`, `tests/pi_kernel_parity.rs`): tolerate strictly no-op post-`finish_reason` choice deltas (`finish_reason: null` with empty/null content, reasoning, refusal, and tool calls) while still rejecting late substantive payloads or conflicting terminal reasons (`#21`); raise `MAX_REASONING_BYTES` from `64 KiB` to `512 KiB` with O(1) incremental text-length folding in `Reasoning::fold()`, verbatim signed `native_history` replay, and `64 KiB` display-only `"reasoning"` preview capping to respect `MAX_SESSION_RECORD_BYTES = 1 MiB` (`#22`); register `"deepseek-chat"` and `"deepseek-v4.1-flash"` alongside `"deepseek-flash"` and `"deepseek-reasoner"` in `ModelRegistry` with `131_072 / 65_536 / reasoning=true / Builtin` (`#23`); convert valid-ID/name malformed or non-object Chat tool-call JSON arguments into non-dispatched host-annotated `malformed_tool_call` entries (`ToolCallDone` suppressed, provider spoofing rejected) refused in `turn_loop.rs` with `ToolErrorCode::InvalidArguments` so models self-correct instead of aborting, treat Turn-0 `StopReason::Length` with reasoning as a valid truncated completion rather than `EmptyResponse`, and honor explicit `model_overrides.max_output_tokens > 8192` in `explicit_output_limit` (`#24`); lock all four fixes and security invariants in `tests/deepseek_chat_resilience.rs`
  - layer: L10
  - depends_on: [zpm#ZPM-013]
  - owned_paths: src/backend.rs, src/protocols/chat.rs, src/providers/registry.rs, src/core/turn_loop.rs, src/core/compaction.rs, tests/deepseek_chat_resilience.rs, tests/stage1_chat_stream.rs, tests/pi_kernel_parity.rs, verify/gates/gate_zpp_v61_deepseek.sh
  - oracle: verify/gates/gate_zpp_v61_deepseek.sh
  - tier: T2
  - budget: loc<1200
  - est_loc: 690
  - estimate_basis: src/backend.rs & src/protocols/chat.rs (#21/#22/#24A ~190) + src/providers/registry.rs (#23 ~15) + src/core/{turn_loop,compaction}.rs (#24A/B/C ~95) + tests/deepseek_chat_resilience.rs (~310) + stage1_chat_stream/pi_kernel_parity updates & gate (~80)
  - capability: [deepseek-stream-resilience, pi-core-parity]
  - canon: [C-ZPI-V61-DEEPSEEK-SPEC]

- [x] [ZPP-019] Harden OpenAI/GPT Responses Function Tool Encoding (`strict: false`), `edit_file` Placeholder Parsing, Recoverable Malformed Responses Tool Calls & GPT-6.2 Builtin Catalog for Issue `#25` (`src/protocols/responses.rs`, `src/tools.rs`, `src/providers/registry.rs`, `tests/gpt_responses_tool_resilience.rs`): emit `"strict": false` on Responses API function tool definitions so OpenAI's default `strict: true` grammar never deadlocks optional-parameter tools (`edit_file`, `read_file`, `search_files`, `run_command`); harden `parse_edit_hunks()` in `src/tools.rs` to ignore `null` union fields and tolerate empty placeholder `old: ""`/`new: ""` alongside non-empty `edits` (or empty `edits: []` alongside non-empty `old`) while still rejecting genuinely conflicting non-empty `old`/`new` + `edits`; mirror `#24`'s host-owned `MALFORMED_TOOL_CALL_ANNOTATION` recovery into `src/protocols/responses.rs` (suppressing `ToolCallDone`, rejecting provider spoofing, preserving structural fail-closed checks); register `gpt-6.2`, `gpt-6.2-sol`, and `gpt-6.2-astra` in `ModelRegistry` (`openai` + `openai-codex`, `272_000` ctx / `128_000` max output / `xhigh` + `max`); lock offline coverage in `tests/gpt_responses_tool_resilience.rs`
  - layer: L12
  - depends_on: [zpm#ZPM-015]
  - owned_paths: src/protocols/responses.rs, src/protocols/mod.rs, src/tools.rs, src/providers/registry.rs, tests/gpt_responses_tool_resilience.rs, verify/gates/gate_zpp_v62_gpt_responses.sh
  - oracle: verify/gates/gate_zpp_v62_gpt_responses.sh
  - tier: T2
  - budget: loc<1000
  - est_loc: 520
  - estimate_basis: src/protocols/responses.rs (~110) + src/tools.rs (~30) + src/providers/registry.rs (~15) + tests/gpt_responses_tool_resilience.rs (~340) + gate_zpp_v62_gpt_responses.sh (~25)
  - capability: [gpt-responses-tool-resilience, pi-gpt-responses-parity]
  - canon: [C-ZPI-V62-GPT-RESPONSES-SPEC]

- [x] [ZPP-020] Fix Multi-Hunk `edit_file` Disk Budget Accounting & Optional Active-Turn Auto-Compaction Resilience for Issue `#26` (`src/core/tools_exec.rs`, `src/core/compaction.rs`, `tests/multihunk_edit_compaction_resilience.rs`, `verify/gates/gate_zpp_v63_multihunk_compaction.sh`): extend `workspace_write_budget_bytes()` to sum byte lengths across `edits[i]["new"]` (and optional top-level `"new"`) while treating `null` placeholders cleanly; convert malformed built-in `write_file`/`edit_file` arguments in `prepare_tool()` into recoverable `ToolErrorCode::InvalidArguments` tool failures (charging 0 disk bytes, never executing) while keeping unknown third-party `WorkspaceWrite` tools fail-closed; honor explicit `model_overrides.max_output_tokens` in semantic compaction when `reserved_output_tokens` is at default `8192`; on optional (`!required`) early threshold auto-compaction during an active turn (`active_turn_id.is_some()`), retain the previous checkpoint, record `context_compaction_skipped`, and continue with `unchanged` if summary validation fails (keeping manual `/compact` and required over-budget/forced compaction strictly fail-closed); lock all invariants in `tests/multihunk_edit_compaction_resilience.rs`
  - layer: L14
  - depends_on: [zpm#ZPM-017]
  - owned_paths: src/core/tools_exec.rs, src/core/compaction.rs, tests/multihunk_edit_compaction_resilience.rs, verify/gates/gate_zpp_v63_multihunk_compaction.sh
  - oracle: verify/gates/gate_zpp_v63_multihunk_compaction.sh
  - tier: T2
  - budget: loc<800
  - est_loc: 380
  - estimate_basis: src/core/tools_exec.rs (~55) + src/core/compaction.rs (~45) + tests/multihunk_edit_compaction_resilience.rs (~260) + gate_zpp_v63_multihunk_compaction.sh (~20)
  - capability: [multihunk-edit-compaction-resilience, pi-core-parity]
  - canon: [C-ZPI-V63-MULTIHUNK-COMPACTION-SPEC]

- [x] [ZPP-021] Fix Responses Reasoning Item/Byte Bounds, Default Full Model Context Windows & Ciphertext-Free Token Estimation for Issue `#27` (`src/protocols/responses.rs`, `src/context.rs`, `src/core/mod.rs`, `src/core/session_ops.rs`, `src/core/compaction.rs`, `tests/long_reasoning_context_bounds.rs`, `verify/gates/gate_zpp_v64_context_reasoning.sh`): raise `MAX_RESPONSES_REASONING_ITEMS` to `256` and `MAX_RESPONSES_REASONING_BYTES` to `768 KiB`, dedup `id`-less reasoning items by value in `push_unique_reasoning_item()`, cap display-only `"reasoning"` summaries at `64 KiB`, and gracefully omit oversized fresh `native_history` replay blobs while keeping non-reasoning checks and journal replay validation strictly fail-closed; add `context_budget_explicit` on `Agent` so default headless/TUI/solo sessions inherit full `272K`/`200K`/`1M` model windows while explicit `set_context_budget()` and unknown-model `32K/4K` caps are unchanged; strip opaque `encrypted_content`/local audit metadata and avoid `TurnRole::Tool` `model_text` double-counting in `estimate_single_turn_bytes()`; lock all fixes in `tests/long_reasoning_context_bounds.rs`
  - layer: L16
  - depends_on: [zpm#ZPM-019]
  - owned_paths: src/protocols/responses.rs, src/protocols/mod.rs, src/context.rs, src/providers/registry.rs, src/governance.rs, src/core/mod.rs, src/core/session_ops.rs, src/core/selection.rs, src/core/compaction.rs, src/core/turn_loop.rs, tests/long_reasoning_context_bounds.rs, tests/gpt_responses_tool_resilience.rs, verify/gates/gate_zpp_v64_context_reasoning.sh
  - oracle: verify/gates/gate_zpp_v64_context_reasoning.sh
  - tier: T2
  - budget: loc<1200
  - est_loc: 620
  - estimate_basis: responses.rs/mod.rs (~90) + context.rs (~150) + registry/governance (~15) + core/{mod,session_ops,selection,compaction,turn_loop}.rs (~140) + tests/long_reasoning_context_bounds.rs & gate (~225)
  - capability: [long-reasoning-context-accuracy, pi-gpt-responses-parity]
  - canon: [C-ZPI-V64-CONTEXT-REASONING-SPEC]

- [x] [ZPP-022] Classify Transient Responses SSE `Request blocked.` & Gateway Stream Errors as Retryable `StreamTransient` for Issue `#28` (`src/backend.rs`, `tests/responses_stream_transient_retry.rs`, `verify/gates/gate_zpp_v65_stream_retry.sh`): expand `is_stream_transient_text()` in `src/backend.rs` to recognize `"request blocked"`, `"stream disconnected"`, `"connection reset"`, `"bad gateway"`, `"gateway timeout"`, `"too many requests"`, `"concurrency limit exceeded"`, `"timeout waiting for account"`, `"model_unavailable"`, and `"no available accounts"`; add `stream_transient_retry_after_ms()` (`1_000ms` floor on edge-block / quota / concurrency markers, `None` on general transient markers) wired into `BackendError::provider_error()`; preserve fail-closed non-retry behavior for permanent `invalid_request_error`/`invalid_prompt` and post-delta stream failures (`emitted == true`); lock end-to-end mock-HTTP retry & multi-turn Agent recovery in `tests/responses_stream_transient_retry.rs`
  - layer: L18
  - depends_on: [zpm#ZPM-021]
  - owned_paths: src/backend.rs, tests/responses_stream_transient_retry.rs, verify/gates/gate_zpp_v65_stream_retry.sh
  - oracle: verify/gates/gate_zpp_v65_stream_retry.sh
  - tier: T2
  - budget: loc<500
  - est_loc: 280
  - estimate_basis: src/backend.rs (~40) + tests/responses_stream_transient_retry.rs (~220) + gate_zpp_v65_stream_retry.sh (~20)
  - capability: [stream-transient-retry-resilience, pi-gpt-responses-parity]
  - canon: [C-ZPI-V65-STREAM-RETRY-SPEC]

- [x] [ZPP-023] Accept Chat Completions `finish_reason="repeat"` as Truncated `StopReason::Length` for Issue `#30` (`src/protocols/chat.rs`, `tests/chat_repeat_finish_resilience.rs`, `verify/gates/gate_zpp_v66_chat_repeat.sh`): introduce `is_truncated_chat_finish_reason()` in `src/protocols/chat.rs` matching `"length" | "repeat"` across both SSE streaming (`Stream::event`, `Stream::finish`) and non-streaming JSON (`validate_json`, `chat_json_completion`); map `"repeat"` to `StopReason::Length` while preserving exact `{"type":"chat_finish_reason","finish_reason":"repeat"}` annotation, ensuring truncated/in-flight tool calls are refused rather than executed and reasoning-only turns do not trigger `EmptyResponse`, while keeping `"content_filter"` and arbitrary unknown finish reasons fail-closed; lock all streaming/JSON/multi-turn Agent invariants in `tests/chat_repeat_finish_resilience.rs`
  - layer: L20
  - depends_on: [zpm#ZPM-023]
  - owned_paths: src/protocols/chat.rs, tests/chat_repeat_finish_resilience.rs, verify/gates/gate_zpp_v66_chat_repeat.sh
  - oracle: verify/gates/gate_zpp_v66_chat_repeat.sh
  - tier: T2
  - budget: loc<500
  - est_loc: 320
  - estimate_basis: src/protocols/chat.rs (~30) + tests/chat_repeat_finish_resilience.rs (~270) + gate_zpp_v66_chat_repeat.sh (~20)
  - capability: [chat-repeat-finish-resilience, deepseek-stream-resilience]
  - canon: [C-ZPI-V66-CHAT-REPEAT-SPEC]

- [x] [ZPP-024] Dual Rust & RaisinLang Zero-JS Pi-v3 Usage-Only Ledger, Native `zenpi usage` CLI & `<= 5`-GPR FFI (`src/usage_ledger.rs`, `src/slab/usage_ffi.rs`, `src/slab/mod.rs`, `src/main.rs`, `src/config.rs`, `src/core/btw.rs`, `tests/usage_ledger_interop.rs`): implement `#![forbid(unsafe_code)]` stateless zero-FD `$ZENPI_HOME/usage/sessions/YYYY-MM-DD/<sanitized_session_id>.jsonl` (`0600` + `O_NOFOLLOW`, `create_new` atomic header+turn vs `O_APPEND` turn, `+0 B` idle RSS, zero prompts/secrets, sanitized project basename `"cwd"`, conservation-exact `input = sat_sub(sat_sub(in, cache_r), cache_w)` eliminating Anthropic `cacheWrite` double-count); bind `raisin_usage_normalize`/`raisin_usage_encode_turn`/`raisin_usage_scan_jsonl` in `src/slab/usage_ffi.rs` (`<= 60 LOC`, leaving `src/slab/ffi.rs` at `96 <= 120 LOC`) with clean pure-Rust fallback; expose `usage_ledger = "pi_v3" | "off"` in `ConfigFile`, `ZENPI_USAGE_LEDGER`, `--no-usage-ledger`, `/btw` ledger accounting, and single-pass `64 KiB`-buffered native `zenpi usage [--json] [--since] [--until] [--root]` CLI; prove `0`-byte Rust == Raisin FFI parity across `10,000+` records, 80-way concurrency, and midnight rollover in `tests/usage_ledger_interop.rs` via `verify/gates/gate_zpp_v67_usage_ledger.sh`
  - layer: L23
  - depends_on: [zpm#ZPM-025]
  - owned_paths: src/usage_ledger.rs, src/slab/usage_ffi.rs, src/slab/mod.rs, src/main.rs, src/config.rs, src/core/btw.rs, tests/usage_ledger_interop.rs, verify/gates/gate_zpp_v67_usage_ledger.sh
  - oracle: verify/gates/gate_zpp_v67_usage_ledger.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 940
  - estimate_basis: src/usage_ledger.rs (~460) + src/slab/usage_ffi.rs & mod.rs (~65) + src/config.rs, main.rs & btw.rs wiring (~95) + tests/usage_ledger_interop.rs & gate (~320)
  - capability: [usage-ledger-pi-v3-dual, raisin-slab-ffi-bridge]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL, C-RAISIN-V14-USAGE-SPEC]

- [x] [ZPP-025] Zero-Crate Windows Native Support (`LockFileEx` High Sentinel, Job Object, `PeekNamedPipe`, `ws2_32::select`) & Cross-Repo Unix Guards (`src/win32.rs`, `src/session.rs`, `src/tools.rs`, `src/extension_runtime.rs`, `src/external_editor.rs`, `src/worktree/worker.rs`, `src/auth/resolve.rs`): implement raw `kernel32`/`ws2_32` FFI in `src/win32.rs` (`LockFileEx`/`UnlockFileEx` 1-byte sentinel at `0x7FFF_FFFF_FFFF_FFFE` avoiding mandatory read-lock collision, `CreateJobObjectW`/`SetInformationJobObject` with compile-time `size_of` assertion `144`/`112` & `KILL_ON_JOB_CLOSE | BREAKAWAY_OK`, PowerShell/`cmd.exe`/Git Bash shell runner + `PeekNamedPipe`, `ws2_32::select`); guard all unguarded Unix-only imports across `external_editor.rs`, `worktree/worker.rs`, `auth/resolve.rs`, and `extension_runtime.rs` via `verify/gates/gate_zpp_v67_windows.sh`
  - layer: L23
  - depends_on: [zpm#ZPM-025]
  - owned_paths: src/win32.rs, src/session.rs, src/tools.rs, src/extension_runtime.rs, src/external_editor.rs, src/worktree/worker.rs, src/auth/resolve.rs, verify/gates/gate_zpp_v67_windows.sh
  - oracle: verify/gates/gate_zpp_v67_windows.sh
  - tier: T2
  - budget: loc<1600
  - est_loc: 760
  - estimate_basis: src/win32.rs (~420) + Windows hooks & Unix guards across session/tools/extension/editor/worker/auth (~280) + gate (~60)
  - capability: [windows-native-headless]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL]

- [x] [ZPP-030] CLI `--version`/`--auto-resume`/`--slim-events`/`--no-usage-ledger`/`--max-resident-sessions`, Enriched `config doctor --json`, `check_modes.py` & Windows CI Smoke (`src/core/{cli,cli_auth}.rs`, `tools/check_modes.py`, `.github/workflows/ci.yml`, `tests/win32_and_doctor.rs`): add `--version`/`-V` (immediate exit 0), `--auto-resume`, `--slim-events`, `--no-usage-ledger`, and `--max-resident-sessions`; enrich `config doctor --json` with `version`, `platform` (`os`, `arch`), `protocol_version`, `supported_protocol_versions`, and `capabilities` (preserving exit-code contract for `tests/config.rs`); update `tools/check_modes.py` to `src/core/cli.rs` + `[Tui, Solo, Headless]` and add `windows-smoke` CI job to `.github/workflows/ci.yml`; lock in `tests/win32_and_doctor.rs` via `verify/gates/gate_zpp_v67_cli_doctor.sh`
  - layer: L23
  - depends_on: [ZPP-025]
  - owned_paths: src/core/cli.rs, src/core/cli_auth.rs, tools/check_modes.py, .github/workflows/ci.yml, tests/win32_and_doctor.rs, verify/gates/gate_zpp_v67_cli_doctor.sh
  - oracle: verify/gates/gate_zpp_v67_cli_doctor.sh
  - tier: T2
  - budget: loc<1000
  - est_loc: 460
  - estimate_basis: cli.rs & cli_auth.rs (~190) + check_modes.py & ci.yml (~60) + tests/win32_and_doctor.rs & gate (~210)
  - capability: [windows-native-headless, zenwork-headless-v3-parity]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL]

- [x] [ZPP-026] Stdin-Only Dynamic Host `configure` / `switch_model_config`, `ureq 3.4` Proxy/NoProxy/CA & Host-Staged Multimodal Attachments (`src/core/host_config.rs`, `src/core/attachments.rs`, `src/backend.rs`, `src/backend/transport.rs`, `src/providers/connection.rs`, `src/protocols/blob_store.rs`, `tests/headless_configure_attachments.rs`): implement `HostConfigureRequest` (`provider_id`, `model_id`, `wire_api`, `base_url`, in-memory `auth` + custom CRLF-checked headers, `reasoning_level`, `max_output_tokens`, `context_window` as in-memory `FieldSource::UserOverride`, `http_proxy`/`no_proxy` via `ureq::Proxy::builder`, PEM `ca_cert_path` via `ureq::tls::{TlsConfig, RootCerts, parse_pem}` without direct `rustls`, `system_prompt` override/append, `prompt_cache_key`, `attachment_roots`) with zero disk/WAL secret persistence; wire `#[cfg(windows)]` `ws2_32::select` in `transport.rs`; extend `attachments.rs` & `backend.rs` with host-authorized canonical `attachment_roots` (`O_NOFOLLOW`, `<= 20 MiB`) and inline `base64` / `blob_sha256` sources (`image/*`, `application/pdf`, `text/*`, spilled to `MediaBlobStore` > 256 KiB); lock in `tests/headless_configure_attachments.rs` via `verify/gates/gate_zpp_v67_host_config.sh`
  - layer: L23
  - depends_on: [ZPP-025]
  - owned_paths: src/core/host_config.rs, src/core/attachments.rs, src/backend.rs, src/backend/transport.rs, src/providers/connection.rs, src/protocols/blob_store.rs, tests/headless_configure_attachments.rs, verify/gates/gate_zpp_v67_host_config.sh
  - oracle: verify/gates/gate_zpp_v67_host_config.sh
  - tier: T2
  - budget: loc<2000
  - est_loc: 1080
  - estimate_basis: src/core/host_config.rs (~360) + backend/transport/connection proxy/CA/headers/override (~290) + attachments/blob_store host roots & inline base64 (~180) + tests/headless_configure_attachments.rs & gate (~250)
  - capability: [zenwork-headless-v3-parity, tiered-memory-blob-offload]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL]

- [x] [ZPP-027] Zenwork History Hydration (`hydrate_history`/`import_history`), WORM-Safe Fork/Rewind & Unified Explicit `compact` Protocol (`src/core/history_hydrate.rs`, `src/core/compaction.rs`, `src/core/session_ops.rs`, `src/session_tree.rs`, `tests/headless_history_compact.rs`): implement standardized `hydrate_history` accepting `user`/`assistant`/`tool`/`system` messages with `text`, `reasoning`, `reasoning_signature`, `tool_calls`, `tool_call_id`, `tool_name`, `is_error`, `attachments`, `timestamp_ms`, `model`, `usage`, and `compaction_summary` checkpoints; implement WORM-safe `fork_at_turn` & `rewind_to_turn`/`truncate_after` via `SessionTree` active leaf (`0` `ftruncate` on `.slab`); extend `compaction.rs` with explicit `compact_with_instructions(instructions)` emitting unified `CompactionStarted`/`CompactionCompleted { before_tokens, after_tokens, summary, boundary_seq }` on both manual and auto compaction + recording compaction usage in `UsageLedger`; lock in `tests/headless_history_compact.rs` via `verify/gates/gate_zpp_v67_history_compact.sh`
  - layer: L23
  - depends_on: [ZPP-024]
  - owned_paths: src/core/history_hydrate.rs, src/core/compaction.rs, src/core/session_ops.rs, src/session_tree.rs, tests/headless_history_compact.rs, verify/gates/gate_zpp_v67_history_compact.sh
  - oracle: verify/gates/gate_zpp_v67_history_compact.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 880
  - estimate_basis: src/core/history_hydrate.rs (~360) + compaction.rs/session_ops.rs/session_tree.rs (~240) + tests/headless_history_compact.rs & gate (~280)
  - capability: [zenwork-headless-v3-parity, durable-session-recovery]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL]

- [x] [ZPP-028] Full-Dimension `model_usage`/`turn_usage`/`tool_usage` Telemetry, 8-Category Context Breakdown, Unified Reasoning Events & Turn-Loop UsageLedger Wiring (`src/core/telemetry.rs`, `src/core/turn_loop.rs`, `src/core/tools_exec.rs`, `src/core/mod.rs`, `tests/headless_telemetry_reasoning.rs`): implement `src/core/telemetry.rs` capturing attribution (`provider_id`, `model_id`, `reasoning_level`, `query_source`, `attempt_index`, `retry_count`, `finish_reason`, `context_exceeded`, `error_code`, `retryable`), exact streaming phase spans (`started_at_ms`, `first_token_at_ms`, `completed_at_ms`, `duration_ms`, `time_to_first_token_ms`, `reasoning`/`text`/`tool_input` durations & block counts), explicit token contract flags (`input_tokens_include_cache_read`, `output_tokens_include_reasoning`), `O(1)`-cached 8-category input breakdown (`system_prompt`, `tool_definition`, `user_message`, `injected_context`, `skill_injection`, `tool_io`, `history_reasoning`, `history_reply`), and rich tool telemetry (timing, `exit_code`, `stdout_bytes`/`stderr_bytes`/`output_bytes`, `truncated`, `side_effect`, `approval_status`, `error_code`, `write_file`/`edit_file` `additions`/`deletions`, `command_program`, `skill_name`, passthrough); synthesize `AgentEvent::ReasoningStart`/`ReasoningDone` (preserving `ProviderEvent` golden traces!) and wire `UsageLedger::record_turn` while keeping `turn_loop.rs` & `tools_exec.rs` `<= 1,800` total LOC; lock in `tests/headless_telemetry_reasoning.rs` via `verify/gates/gate_zpp_v67_telemetry.sh`
  - layer: L24
  - depends_on: [ZPP-026, ZPP-027]
  - owned_paths: src/core/telemetry.rs, src/core/turn_loop.rs, src/core/tools_exec.rs, src/core/mod.rs, tests/headless_telemetry_reasoning.rs, verify/gates/gate_zpp_v67_telemetry.sh
  - oracle: verify/gates/gate_zpp_v67_telemetry.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 960
  - estimate_basis: src/core/telemetry.rs (~460) + thin hooks in turn_loop.rs/tools_exec.rs/mod.rs (~190) + tests/headless_telemetry_reasoning.rs & gate (~310)
  - capability: [zenwork-headless-v3-parity, usage-ledger-pi-v3-dual]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL]

- [x] [ZPP-029] Host-Delegated Tool Bridge, Runtime Permissions/Hooks, Subagent Cancel & Background Shell Tasks (`src/headless/{host_bridge,dispatch_host}.rs`, `src/core/bg_tasks.rs`, `src/dag.rs`, `src/approval.rs`, `src/tool_runtime.rs`, `src/protocol.rs`): implement lock-free-of-`Mutex<Agent>` `HostToolBridge` (`tool_delegate_request`/`response`/`cancel` + opt-in `before_tool`/`after_tool` hooks + parallel-safe host tools), mid-turn `set_permission_mode` (`plan`/`build`/`edit`/`yolo`) + denial `reason` & `remember_scope` (`once`/`session`/`rule`) + `approval_cancelled`, unified subagent lifecycle events + `cancel_subagent`, `run_in_background` (`task_id`/`task_output`/`task_stop`), and new `protocol.rs` commands (`configure`, `hydrate_history`, `fork`, `rewind`, `compact`, `tool_delegate_response`, `tool_hook_response`, `set_permission_mode`, `cancel_subagent`, `task_output`, `task_stop`) via `verify/gates/gate_zpp_v67_host_bridge.sh`
  - layer: L24
  - depends_on: [ZPP-030]
  - owned_paths: src/headless/host_bridge.rs, src/headless/dispatch_host.rs, src/core/bg_tasks.rs, src/dag.rs, src/approval.rs, src/tool_runtime.rs, src/protocol.rs, verify/gates/gate_zpp_v67_host_bridge.sh
  - oracle: verify/gates/gate_zpp_v67_host_bridge.sh
  - tier: T2
  - budget: loc<2400
  - est_loc: 1380
  - estimate_basis: host_bridge.rs & dispatch_host.rs (~680) + bg_tasks.rs/dag.rs/approval.rs/tool_runtime.rs/protocol.rs (~640) + gate (~60)
  - capability: [zenwork-headless-v3-parity, headless-agent-bridge-v1, subagent-session-bus]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL]

- [x] [ZPP-031] Zero-DOM `--slim-events`, Pinned-Active Multi-Session LRU Router, Replay Secret Redaction, Wire Integration & Protocol Contract Doc (`src/headless/{slim,session_router,dispatch,async_loop,event_buffer,replay,mod}.rs`, `Docs/HEADLESS_PROTOCOL_CONTRACT.md`, `tests/headless_zenwork_bridge.rs`): implement zero-DOM `SlimDeltaEnvelope` (`--slim-events` / `event_format: "slim"` skipping delta WAL writes & `view`/`project`/`block`), single-process multi-session `session_id` routing with pinned-active LRU eviction + `trim_allocator_heaps()`, secret redaction in `replay.rs` for `configure`, thin wire hooks across `dispatch`/`async_loop`/`event_buffer`/`mod` keeping every `src/headless/*.rs <= 1,600` prod LOC, and standalone `Docs/HEADLESS_PROTOCOL_CONTRACT.md`; lock all P0–P2 end-to-end headless flows in `tests/headless_zenwork_bridge.rs` via `verify/gates/gate_zpp_v67_headless_bridge.sh`
  - layer: L24
  - depends_on: [ZPP-028, ZPP-029]
  - owned_paths: src/headless/slim.rs, src/headless/session_router.rs, src/headless/dispatch.rs, src/headless/async_loop.rs, src/headless/event_buffer.rs, src/headless/replay.rs, src/headless/mod.rs, Docs/HEADLESS_PROTOCOL_CONTRACT.md, tests/headless_zenwork_bridge.rs, verify/gates/gate_zpp_v67_headless_bridge.sh
  - oracle: verify/gates/gate_zpp_v67_headless_bridge.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 1120
  - estimate_basis: slim.rs & session_router.rs (~420) + thin hooks in dispatch/async_loop/event_buffer/replay/mod (~160) + HEADLESS_PROTOCOL_CONTRACT.md (~240) + tests/headless_zenwork_bridge.rs & gate (~300)
  - capability: [zenwork-headless-v3-parity, headless-agent-bridge-v1]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL]

- [x] [ZPP-032] Chat Completions `finish_reason="abort"` Resilience (`src/protocols/chat.rs`, `tests/chat_abort_finish_resilience.rs`, Issue `#31`): extend `is_truncated_chat_finish_reason()`, `validate_json()`, and `Stream::event()` in `src/protocols/chat.rs` to accept vLLM/GonkaRouter `"abort"` alongside `"length"` and `"repeat"` as truncated `StopReason::Length` while preserving exact `{"type":"chat_finish_reason","finish_reason":"abort"}` annotations, refusing partial/in-flight tool calls without dispatch, keeping reasoning-only `"abort"` turns alive via `turn_loop.rs`, and preserving strict fail-closed rejection for `"content_filter"` and arbitrary unknown finish reasons; lock all 5 deterministic offline SSE/JSON/multi-turn `Agent` regressions in `tests/chat_abort_finish_resilience.rs` via `verify/gates/gate_zpp_v68_chat_abort.sh`
  - layer: L26
  - depends_on: [zpm#ZPM-027, ZPP-023]
  - owned_paths: src/protocols/chat.rs, tests/chat_abort_finish_resilience.rs, verify/gates/gate_zpp_v68_chat_abort.sh
  - oracle: verify/gates/gate_zpp_v68_chat_abort.sh
  - tier: T1
  - budget: loc<550
  - est_loc: 430
  - estimate_basis: src/protocols/chat.rs (~12) + tests/chat_abort_finish_resilience.rs (~400) + verify/gates/gate_zpp_v68_chat_abort.sh (~18)
  - capability: [chat-abort-finish-resilience]
  - canon: [C-ZPI-V68-CHAT-ABORT-SPEC]

- [x] [ZPP-033] Zenwork `#29` E2E Headless P0/P1 Parity Closure (`src/backend.rs`, `src/core/{cli,cli_auth,host_config,history_hydrate,session_ops,turn_loop,tools_exec,mod}.rs`, `src/protocol.rs`, `src/headless/{host_bridge,dispatch_host,dispatch,session_router}.rs`, `src/tools.rs`, `Docs/HEADLESS_PROTOCOL_CONTRACT.md`, `tests/headless_zenwork_v69_fixes.rs`): implement diskless cold-start `UnconfiguredBackend` in `--mode headless` returning `provider_not_configured` before `configure`, dual flat/nested wire parsing for `set_permission_mode`/`tool_delegate_response`/`tool_hook_response`/`session_router`, `compaction_hydrated` summary injection in `context_source_for_provider()`, `provider_id` & `reasoning_level` propagation into `model_usage.telemetry`, instant `wake_host()` on `HostToolBridge` outbound events (<50ms loopback instead of 1006ms), `session_router` `register` + `session_id` request routing, `subagent_started`/`progress`/`completed` + `subagent_cancels` wiring, non-destructive `fork` (`destination`/`new_session`), and full `Docs/HEADLESS_PROTOCOL_CONTRACT.md` sync; lock all regressions in `tests/headless_zenwork_v69_fixes.rs` via `verify/gates/gate_zpp_v69_headless_fixes.sh`
  - layer: L28
  - depends_on: [zpm#ZPM-029, ZPP-031]
  - owned_paths: src/backend.rs, src/core/cli.rs, src/core/cli_auth.rs, src/core/host_config.rs, src/core/history_hydrate.rs, src/core/session_ops.rs, src/core/turn_loop.rs, src/core/tools_exec.rs, src/core/mod.rs, src/protocol.rs, src/headless/host_bridge.rs, src/headless/dispatch_host.rs, src/headless/dispatch.rs, src/headless/session_router.rs, src/tools.rs, Docs/HEADLESS_PROTOCOL_CONTRACT.md, tests/headless_zenwork_v69_fixes.rs, verify/gates/gate_zpp_v69_headless_fixes.sh
  - oracle: verify/gates/gate_zpp_v69_headless_fixes.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 960
  - estimate_basis: cli/backend/protocol/host_config/history_hydrate/turn_loop/bridge/router/subagent edits (~460) + contract doc (~60) + tests/headless_zenwork_v69_fixes.rs & gate (~440)
  - capability: [headless-diskless-coldstart-parity, zenwork-headless-v3-parity]
  - canon: [C-ZPI-V69-ZENWORK-FIX-RELEASE-SPEC]

- [x] [ZPP-034] Windows Native ABI/Pipes, Rust 1.101 Clippy, Android Palette & CI/Release Hardening (`src/win32.rs`, `src/tools.rs`, `src/pty_shell.rs`, `src/trajectory.rs`, `android/app/src/test/java/zenpi/PaletteTest.kt`, `android/app/src/main/java/zenpi/ui/Palette.kt`, `.github/workflows/ci.yml`, `.github/workflows/release.yml`, `tests/win32_and_doctor.rs`): add `unsafe impl Send for Win32JobObject {}`, drain Windows child stdout/stderr pipes in a loop to EOF after exit (>16 KiB safe), probe `pwsh.exe` via `discover_pwsh()` and wire streaming `ToolProgress` in Windows `run_command`, clear all 5 Rust 1.101 Clippy `-D warnings` lints (`src/pty_shell.rs:1016`, `src/tools.rs:3750`, `src/trajectory.rs:190,284,336`), fix Android `PaletteTest` (`src/slash/mod.rs` + `DesktopCommands` sync), enable `git config --system core.longpaths true` before checkout on Windows runners in `ci.yml` and `release.yml`, and replace retired `macos-13` runner in `release.yml`; verify via `verify/gates/gate_zpp_v69_win_ci_release.sh`
  - layer: L29
  - depends_on: [zpm#ZPM-029, ZPP-033, ZPP-025]
  - owned_paths: src/win32.rs, src/tools.rs, src/pty_shell.rs, src/trajectory.rs, android/app/src/test/java/zenpi/PaletteTest.kt, android/app/src/main/java/zenpi/ui/Palette.kt, .github/workflows/ci.yml, .github/workflows/release.yml, tests/win32_and_doctor.rs, verify/gates/gate_zpp_v69_win_ci_release.sh
  - oracle: verify/gates/gate_zpp_v69_win_ci_release.sh
  - tier: T1
  - budget: loc<900
  - est_loc: 320
  - estimate_basis: src/win32.rs & src/tools.rs (~120) + pty_shell/trajectory clippy (~25) + Android Palette (~25) + ci.yml/release.yml (~60) + tests & gate (~90)
  - capability: [win32-ci-release-hardening, windows-native-headless]
  - canon: [C-ZPI-V69-ZENWORK-FIX-RELEASE-SPEC]

## Decisions

- DECIDE mirror_zenterm_bento_and_tokens_in_synergy=true because placing `BentoLayoutSpec` v1, Freeform split-tree ops, `DesignTokens`, and `AgentGraphSnapshot` v1 inside `src/synergy/` guarantees byte-identical schema serialization with `zenterm` `PLT-019` while letting `zpt` (TUI) and `zpo` (SSH) share models without ever importing each other.
- DECIDE pi_parity_uses_offline_mock_harness=true because `ZPP-003` must stay deterministic, fast, and secret-free in CI; replaying recorded SSE/tool/compaction fixtures extracted from `../pi-mono` (`bbb61e34a`) proves 1:1 `pi` behavior without requiring live API keys.
- DECIDE durable_ring_512kib_and_0600_uds=true because `zenterm`'s `V170` scale audit proved unbounded rings cause RSS blowups and localhost TCP opens CSRF/hijack surfaces; capping per-PTY replay rings at `512 KiB` and restricting local reattach to `0600` UDS + `PEERCRED` preserves both security and `zenpi`'s low-memory footprint.
- DECIDE unify_subagent_pipe_and_session_mailbox_zero_daemon=true because `zenpi` already owns file-locked `DagStore` child spawning and durable `SessionMailbox` sidecars; upgrading `dag.rs` with `.process_group(0)` live v2 LF-JSONL stdout teeing + `HeadlessAgentBridge` snapshots and exposing `SessionMailbox` via side-effect-split `session_mail_{read,send}` + host-routed `/agent`/`/mail` avoids any external coordinator daemon while fixing the existing non-`--auto` child approval deadlock.
- DECIDE preserve_public_module_paths_on_monolith_split=true because `zenpi::core::*` (`160` test refs), `zenpi::headless::*` (`43` refs), and `zenpi::slash_actions::*` (`5` tests + `remote/`) are heavily imported; splitting in-place into directory modules with `pub use` re-exports eliminates 9k-LOC monoliths with zero downstream churn.
- DECIDE three_tier_memory_with_disk_blob_offload=true because `8 MiB` is strictly an idle fleet RSS ceiling (`tools/load_agents.py`), not an active session or multimodal working-set cap; lazily allocating larger active own-session (`4 MiB` async queues / `16–32 MiB` working window) and inter-session (`8 MiB` host comm ring / `32 MiB` streaming `SessionMailbox`) buffers while spilling `> 256 KiB` multimodal attachments and `> 64 KiB` peer-session payloads to `0600` content-addressed `MediaBlobStore` files with `64 KiB` streaming base64 uploads cuts `20 MiB` multimodal peak RAM spikes from `~110 MiB` to `<= 12 MiB` while keeping 2,000 idle fleet agents `<= 5.0 MiB`.
- DECIDE pi_parity_gpt_codex_signed_encrypted_reasoning=true because `openai` Responses and `openai-codex` (`store: false`) return `encrypted_content` reasoning items, `response.done` terminals, and forward-compatible output items; accepting and replaying same-scope signed `native_history` reasoning envelopes (matching `chat.rs`'s `history_digest` + `history.rs` cross-model/account stripping) achieves full `pi` GPT-5/Codex coding parity without ever leaking opaque reasoning across accounts or models.
- DECIDE single_writer_non_shrinking_worm_hardlink_nlink=true because on macOS XNU `flock(LOCK_SH)`+`close(fd)` immediately drops the lock (exposing readers to `ftruncate` `SIGBUS`) and Linux `SYS_mseal` breaks `SYS_munmap`; enforcing the Strict Non-Shrinking WORM Inode Law (`0` `ftruncate` on live slabs, `0` `SYS_mseal` on dynamic VMAs, `pwrite(frame)` before `pwrite(32B zero-pad SpineEntryV1)`, `Arc<MmapSegment>` remap, `fs::hard_link` + `EXDEV` fallback, and copy-compact + `unlink(old)` GC) guarantees `0-SIGBUS`, `0` lingering read FDs, and `MAX_EXTENT_CHAIN = 8` VMA bounds across Linux and macOS.
- DECIDE asymmetric_worm_prot_read_and_zero_tokio_btw=true because `zenpi` forbids `tokio` (`ureq 3.4` blocking HTTP/1.1) and isolates `unsafe` VM syscalls inside `src/slab/vm.rs` (`<= 240 LOC`); pairing `Condvar(16)` + `128 KiB`-stack worker threads + shared `ureq::Agent` keep-alive + `transport::with_cancellation` with lazy `TurnView<'_>` migration (`ZPP-016`) and lazy `.roslab` (static builtins kept in `.rodata`) achieves `<= 32–48 KiB` marginal `/btw` PSS while keeping `G-LOAD(2000)` `VmRSS <= 5.50 MiB`.
- DECIDE deepseek_v61_chat_resilience_preserves_wire_fail_closed=true because Issues `#21`–`#24` stem from real gateway framing (`delta:{"role":"assistant","content":""}` after `finish_reason`), DeepSeek's 64K-token reasoning budget, missing builtin IDs, and LLM-generated truncated tool JSON; handling strictly no-op post-terminal deltas, `512 KiB` O(N) reasoning fold, and non-dispatched `InvalidArguments` self-correction preserves 100% of structural fail-closed checks (duplicate IDs, missing/non-string arguments, late substantive content, conflicting `finish_reason`, `content_filter`) with zero execution of malformed calls.
