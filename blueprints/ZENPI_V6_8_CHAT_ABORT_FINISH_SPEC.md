# Zenpi v6.8 Specification — Chat Completions `finish_reason="abort"` Resilience (`b3ehive v3.5`)

> **Canon ID**: `C-ZPI-V68-CHAT-ABORT-SPEC`
> **Protocol**: `b3ehive v3.5` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification).
> **Harbor Policy (`b3ehive v3.5` Rule 0)**: `harbor_storage=local` (standalone local project Harbor at `.harbor/zenpi_v68_chat_abort_finish`, strictly gitignored via `/.harbor/` and NEVER committed to Git).
> **Baseline Commit**: `main` `b6d85ca0` (`weiyangzen/zenpi`)
> **Production Bug Issue Resolved**:
> - `weiyangzen/zenpi#31`: During a live 80-way headless Lean 4 proving soak on `zenkit-labs/x4s` driving `deepseek-ai/DeepSeek-V4-Flash-0731` via `192.168.50.168:18080` (`group 15`, GonkaRouter vLLM upstream), `34/180` multi-turn headless sessions aborted fatally with `backend: backend returned an invalid response: unsupported Chat finish_reason abort` when vLLM/GonkaRouter terminated generation early with `"finish_reason": "abort"` (also reproduced `4/4` on direct and proxied SSE probes).

## 1. Contract & Security Invariants

1. **Zero Crate Bloat**: `normal_dependencies <= 17`, zero `tokio`, zero `memmap2`, zero new external dependencies.
2. **Truncated `finish_reason="abort"` Handling (`src/protocols/chat.rs::is_truncated_chat_finish_reason`)**:
   - Accept `"abort"` alongside `"length"` and `"repeat"` as a valid truncated OpenAI Chat Completions terminal finish reason in both streaming SSE (`Stream::event` / `Stream::finish`) and non-streaming JSON (`validate_json` / `chat_json_completion`).
   - Map `"abort"` to `StopReason::Length` (`truncated = true`) while preserving exact `{"type": "chat_finish_reason", "finish_reason": "abort"}` in `completion.annotations`.
   - Any tool call emitted in an `"abort"`-truncated turn is NEVER dispatched: calls cut before ID/name are dropped, malformed JSON arguments become `InvalidArguments` errors, and syntactically complete calls are refused by `turn_loop.rs` under `StopReason::Length` so the agent recovers cleanly on the next turn.
   - Reasoning-only `"abort"` turns (including vLLM's `"reasoning"` delta alias) inherit `turn_loop.rs`'s `StopReason::Length` reasoning guard instead of raising `BackendError::EmptyResponse`.
3. **Strict Fail-Closed Preservation**:
   - `"content_filter"` MUST continue failing closed (`Chat output filtered (finish_reason=content_filter)`).
   - Arbitrary unknown or error finish reasons (`"network_error"`, `"error"`, `"unknown_reason"`, etc.) MUST continue failing closed (`unsupported Chat finish_reason ...` / `Chat JSON missing or incomplete finish_reason`).

## 2. Execution Waves & Acceptance Oracles

| Layer | Item | Owner | Oracle | Scope |
|---|---|---|---|---|
| `L26` | `zpm#ZPM-027` | `master` | `verify/gates/gate_zpm_v68_canon.sh` | Freeze v6.8 Chat Abort Finish Canon (`harbor_storage=local`), validate stack/boundaries/Gantts/`b3elean`/synergy |
| `L26` | `zpp#ZPP-032` | `platform` | `verify/gates/gate_zpp_v68_chat_abort.sh` | Implement `#31` in `src/protocols/chat.rs` + `tests/chat_abort_finish_resilience.rs` |
| `L27` | `zpm#ZPM-028` | `master` | `verify/gates/gate_zpm_v68_closure.sh` | Full `G-RUST` (fmt + dual clippy + tests), `gate_zpp_v68_chat_abort.sh`, `gate_zpm_v68_canon.sh`, `gate_zpm_v66_canon.sh`, `b3elean`, synergy federation & local Harbor archive |
