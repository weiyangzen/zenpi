# Zenpi v6.3 Specification — Multi-Hunk `edit_file` Governance Budget & Early Auto-Compaction Resilience (`b3ehive v3.5`)

> **Canon ID**: `C-ZPI-V63-MULTIHUNK-COMPACTION-SPEC`
> **Protocol**: `b3ehive v3.5` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification).
> **Harbor Policy (`b3ehive v3.5` Rule 0)**: `harbor_storage=local` (standalone local project Harbor at `.harbor/zenpi_v63_multihunk_compaction`, strictly gitignored via `/.harbor/` and NEVER committed to Git).
> **Baseline Commit**: `main` `6d8b4e5f` (`weiyangzen/zenpi`)
> **Production Bug Issue Resolved**:
> - `weiyangzen/zenpi#26` (P0/P1 Blocker caught during 95-slot live headless rollout):
>   1. **P0 (`src/core/tools_exec.rs`)**: `workspace_write_budget_bytes()` only inspected top-level `arguments["new"]` on `edit_file` and ignored multi-hunk `arguments["edits"][i]["new"]`. Every valid multi-hunk `edit_file` call in governed/headless sessions returned `None` and hard-aborted the session with `AgentError::InvalidTurn("workspace write arguments are not an object")` (killed both 28-turn `gpt-6.2-sol` and 15-turn `deepseek-v4.1-flash` sessions). Additionally, malformed built-in `write_file`/`edit_file` arguments hard-aborted the session instead of returning recoverable `ToolErrorCode::InvalidArguments`.
>   2. **P1 (`src/core/compaction.rs`)**: Early threshold auto-compaction (`!required`) during an active turn clamped summary output limits at `DEFAULT_RESERVED_OUTPUT_TOKENS` (`8192`) even when explicit `model_overrides.max_output_tokens` was higher for reasoning models, and hard-aborted the active turn when an optional (`!required`) summary failed validation instead of retaining the previous checkpoint and continuing with `unchanged` (while `unchanged` still fits within the context budget).

## 1. Non-Regression & Security Invariants

1. **Zero Crate Bloat**: `normal_dependencies <= 17`, zero `tokio`, zero `memmap2`, zero new external dependencies.
2. **File Size & Boundary Law**: `src/core/tools_exec.rs <= 1800` LOC, `src/core/compaction.rs <= 1800` LOC, `0` `platform -> leaf` or `tui <-> ssh` imports.
3. **Durable Disk Governance Integrity**:
   - Multi-hunk `edit_file` MUST charge the exact conservative sum of UTF-8 byte lengths of every `edits[i]["new"]` (plus top-level `"new"` if present) against `ResourceKind::Disk` before execution; exceeding `ResourceLimits.max_disk_bytes` MUST still fail with `AgentError::Governance` before touching disk.
   - Unknown third-party `WorkspaceWrite` tools without a known budget extractor MUST still fail closed with `AgentError::InvalidTurn("workspace write arguments are not an object")`.
   - Built-in `write_file`/`edit_file` calls with malformed arguments MUST never execute and MUST return recoverable `ToolErrorCode::InvalidArguments`.
4. **Compaction Fail-Closed Preservation**:
   - Manual `/compact` (`compact_context()` / `active_turn_id.is_none()`) and required over-budget or overflow-forced compaction (`required == true`) MUST remain strictly fail-closed on invalid/truncated/empty summaries (`tests/stage1_semantic_compaction.rs`).
   - Only optional early threshold auto-compaction during an active turn (`active_turn_id.is_some() && !required`, where `unchanged` fits inside `budget.max_tokens - budget.reserved_output_tokens`) may retain the previous checkpoint, record `context_compaction_skipped`, and proceed with `unchanged`.

## 2. Execution Waves & Acceptance Oracles

| Layer | Item | Owner | Oracle | Scope |
|---|---|---|---|---|
| `L14` | `zpm#ZPM-017` | `master` | `verify/gates/gate_zpm_v63_canon.sh` | Freeze v6.3 Multi-Hunk & Compaction Resilience Canon (`harbor_storage=local`), validate stack/boundaries/Gantts/`b3elean`/synergy |
| `L14` | `zpp#ZPP-020` | `platform` | `verify/gates/gate_zpp_v63_multihunk_compaction.sh` | Implement `#26` in `src/core/tools_exec.rs` & `src/core/compaction.rs` + `tests/multihunk_edit_compaction_resilience.rs` |
| `L15` | `zpm#ZPM-018` | `master` | `verify/gates/gate_zpm_v63_closure.sh` | Full `G-RUST` (fmt + clippy default & `--all-features` + full tests), `gate_zpp_v63_multihunk_compaction.sh`, `gate_zpm_v63_canon.sh`, `gate_zpm_v62_canon.sh`, `b3elean`, synergy federation & local Harbor validation |
