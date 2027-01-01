# Zenpi v6.6 Specification — Chat Completions `finish_reason="repeat"` Resilience (`b3ehive v3.5`)

> **Canon ID**: `C-ZPI-V66-CHAT-REPEAT-SPEC`
> **Protocol**: `b3ehive v3.5` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification).
> **Harbor Policy (`b3ehive v3.5` Rule 0)**: `harbor_storage=local` (standalone local project Harbor at `.harbor/zenpi_v66_chat_repeat_finish`, strictly gitignored via `/.harbor/` and NEVER committed to Git).
> **Baseline Commit**: `main` `96d34a2a` (`weiyangzen/zenpi`)
> **Production Bug Issue Resolved**:
> - `weiyangzen/zenpi#30`: During a sustained 30-way headless Lean 4 proving soak on `zenkit-labs/x4s` (`44,730` HTTP 200s across `1,367` Kimi `k3.2-flash [max]` tasks), a live multi-turn session (`fc_solved__Arxiv_2606_03696_BondyLongestCycles__bondy_conjecture_variants_large_explicit`, `729.38s` elapsed, `3,897` SSE events) aborted fatally with `backend: backend returned an invalid response: unsupported Chat finish_reason repeat` when Kimi's server-side repetition detector terminated generation cleanly.

## 1. Contract & Security Invariants

1. **Zero Crate Bloat**: `normal_dependencies <= 17`, zero `tokio`, zero `memmap2`, zero new external dependencies.
2. **Truncated `finish_reason="repeat"` Handling (`src/protocols/chat.rs::is_truncated_chat_finish_reason`)**:
   - Accept `"repeat"` alongside `"length"` as a valid truncated OpenAI Chat Completions terminal finish reason in both streaming SSE (`Stream::event` / `Stream::finish`) and non-streaming JSON (`validate_json` / `chat_json_completion`).
   - Map `"repeat"` to `StopReason::Length` (`truncated = true`) while preserving exact `{"type": "chat_finish_reason", "finish_reason": "repeat"}` in `completion.annotations`.
   - Any tool call emitted in a `"repeat"`-truncated turn is NEVER dispatched: calls cut before ID/name are dropped, malformed JSON arguments become `InvalidArguments` errors, and syntactically complete calls are refused by `turn_loop.rs` under `StopReason::Length` so the agent recovers cleanly on the next turn.
   - Reasoning-only `"repeat"` turns inherit `turn_loop.rs`'s `StopReason::Length` reasoning guard instead of raising `BackendError::EmptyResponse`.
3. **Strict Fail-Closed Preservation**:
   - `"content_filter"` MUST continue failing closed (`Chat output filtered (finish_reason=content_filter)`).
   - Arbitrary unknown or error finish reasons (`"network_error"`, `"error"`, `"unknown_reason"`, etc.) MUST continue failing closed (`unsupported Chat finish_reason ...` / `Chat JSON missing or incomplete finish_reason`).

## 2. Execution Waves & Acceptance Oracles

| Layer | Item | Owner | Oracle | Scope |
|---|---|---|---|---|
| `L20` | `zpm#ZPM-023` | `master` | `verify/gates/gate_zpm_v66_canon.sh` | Freeze v6.6 Chat Repeat Finish Canon (`harbor_storage=local`), validate stack/boundaries/Gantts/`b3elean`/synergy |
| `L20` | `zpp#ZPP-023` | `platform` | `verify/gates/gate_zpp_v66_chat_repeat.sh` | Implement `#30` in `src/protocols/chat.rs` + `tests/chat_repeat_finish_resilience.rs` |
| `L21` | `zpm#ZPM-024` | `master` | `verify/gates/gate_zpm_v66_closure.sh` | Full `G-RUST` (fmt + dual clippy + tests), `gate_zpp_v66_chat_repeat.sh`, `gate_zpm_v66_canon.sh`, `gate_zpm_v65_canon.sh`, `b3elean`, synergy federation & local Harbor archive |
