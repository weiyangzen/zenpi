# Zenpi v6.4 Specification — Long-Reasoning Bounds, Full Model Context Windows & Accurate Token Estimation (`b3ehive v3.5`)

> **Canon ID**: `C-ZPI-V64-CONTEXT-REASONING-SPEC`
> **Protocol**: `b3ehive v3.5` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification).
> **Harbor Policy (`b3ehive v3.5` Rule 0)**: `harbor_storage=local` (standalone local project Harbor at `.harbor/zenpi_v64_context_reasoning_bounds`, strictly gitignored via `/.harbor/` and NEVER committed to Git).
> **Baseline Commit**: `main` `c2f5e616` (`weiyangzen/zenpi`)
> **Production Bug Issue Resolved**:
> - `weiyangzen/zenpi#27` (3 interacting P0 bugs caught on minute 28–34 `gpt-6.2-astra [max]` sessions):
>   1. **`src/protocols/responses.rs`**: `MAX_RESPONSES_REASONING_ITEMS = 32` (and missing value dedup for `id`-less reasoning items) aborted 34-minute `gpt-6.2-astra [max]` turns with `Responses reasoning history exceeds item bound`. Raised to `256` items / `768 KiB` (with `64 KiB` display-only summary cap and graceful omission of oversized opaque replay blobs when a valid turn exceeds session-record ceilings, keeping replay validation strictly fail-closed).
>   2. **`src/core/{mod,session_ops,selection,compaction,turn_loop}.rs` + `src/providers/registry.rs` + `src/governance.rs` (Adaptive 1M+ Context Window Engine)**: `Agent::context_budget()` previously clamped all models (`272K`, `400K`, `1M`, `1.05M`) to `DEFAULT_CONTEXT_TOKEN_BUDGET = 128_000`. Added `context_budget_explicit` + durable `adaptive_context_window` (model-scoped, reset on `set_model`) with automatic **scale-up** across standard tiers up to `16M` when real provider `usage.input_tokens` exceeds the local window, automatic **scale-down** parsing exact upstream limits from `ContextOverflow` errors before forced compaction retry, proportional compaction reserve/keep-recent scaling on `>=256K` / `1M+` windows (`64K` reserve / `80K` verbatim tail), `1_050_000` (`1.05M`) builtin windows for `gpt-6.2`/`gpt-6.2-sol`/`gpt-6.2-astra`, and `100M` default session cumulative input token governance cap.
>   3. **`src/context.rs`**: `estimate_single_turn_bytes()` serialized entire `turn.metadata` (including 20–80 KB/turn of base64 `reasoning.encrypted_content` and duplicate `TurnRole::Tool` `model_text` + `execution` audit fields), inflating a real `26K`-token GPT-6.2-Astra session to `122K+` phantom tokens and aborting with `semantic checkpoint rejected: context needs approximately 122269 tokens`.

## 1. Non-Regression & Security Invariants

1. **Zero Crate Bloat**: `normal_dependencies <= 17`, zero `tokio`, zero `memmap2`, zero new external dependencies.
2. **File Size & Boundary Law**: `src/protocols/responses.rs <= 1800` LOC, `src/context.rs <= 1800` LOC, `src/core/compaction.rs <= 1800` LOC, `0` `platform -> leaf` or `tui <-> ssh` imports.
3. **Fail-Closed Replay Integrity**:
   - Non-`"reasoning"` items inside Responses `reasoning_items` MUST continue failing closed (`BackendError::InvalidResponse`).
   - Saved/untrusted `native_history` replay validation (`validate_and_extract_reasoning_history`) MUST remain strictly bounded (`<= 256` items, `<= 768 KiB`), scope-signed, and fail-closed on tampering.
   - Explicit `Agent::set_context_budget(...)` callers and unlisted models (`UNKNOWN_CONTEXT_WINDOW = 32_768`, `UNKNOWN_MAX_OUTPUT = 4_096`) MUST retain exact prior semantics.

## 2. Execution Waves & Acceptance Oracles

| Layer | Item | Owner | Oracle | Scope |
|---|---|---|---|---|
| `L16` | `zpm#ZPM-019` | `master` | `verify/gates/gate_zpm_v64_canon.sh` | Freeze v6.4 Context & Long-Reasoning Canon (`harbor_storage=local`), validate stack/boundaries/Gantts/`b3elean`/synergy |
| `L16` | `zpp#ZPP-021` | `platform` | `verify/gates/gate_zpp_v64_context_reasoning.sh` | Implement `#27` across `src/protocols/responses.rs`, `src/context.rs`, `src/core/{mod,session_ops,compaction}.rs` + `tests/long_reasoning_context_bounds.rs` |
| `L17` | `zpm#ZPM-020` | `master` | `verify/gates/gate_zpm_v64_closure.sh` | Full `G-RUST` (fmt + clippy default & `--all-features` + full tests), `gate_zpp_v64_context_reasoning.sh`, `gate_zpm_v64_canon.sh`, `gate_zpm_v63_canon.sh`, `b3elean`, synergy federation & local Harbor validation |
