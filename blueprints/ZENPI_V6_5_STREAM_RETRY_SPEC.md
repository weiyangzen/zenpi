# Zenpi v6.5 Specification — Transient Responses Stream Retry Resilience (`b3ehive v3.5`)

> **Canon ID**: `C-ZPI-V65-STREAM-RETRY-SPEC`
> **Protocol**: `b3ehive v3.5` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification).
> **Harbor Policy (`b3ehive v3.5` Rule 0)**: `harbor_storage=local` (standalone local project Harbor at `.harbor/zenpi_v65_stream_transient_retry`, strictly gitignored via `/.harbor/` and NEVER committed to Git).
> **Baseline Commit**: `main` `66d0d875` (`weiyangzen/zenpi`)
> **Production Bug Issue Resolved**:
> - `weiyangzen/zenpi#28`: During a 2.5-hour live production soak of `zenpi v6.4` (`2,379` HTTP 200s, `0` recurrences of `#25`/`#26`/`#27`), `10/39` (`25.6%`) long-reasoning GPT-6.2 sessions aborted fatally when OpenAI Responses SSE emitted `response.created` immediately followed (with zero visible deltas or tool calls emitted) by `response.failed: invalid_request_error: Request blocked.`. Historical Codex CLI logs (`1,152` runs, `44` hits, `5/5` sampled) prove Codex treats this exact SSE disconnect as transient retryable (`Reconnecting... 1/5`) and recovers on retry 1 with `0` fatal session deaths.

## 1. Contract & Security Invariants

1. **Zero Crate Bloat**: `normal_dependencies <= 17`, zero `tokio`, zero `memmap2`, zero new external dependencies.
2. **Targeted Transient Classification (`src/backend.rs::is_stream_transient_text` + `stream_transient_retry_after_ms`)**:
   - Extend `is_stream_transient_text()` with verified transient SSE/gateway error markers:
     `"request blocked"`, `"stream disconnected"`, `"connection reset"`, `"bad gateway"`, `"gateway timeout"`, `"too many requests"`, `"concurrency limit exceeded"`, `"timeout waiting for account"`, `"model_unavailable"`, `"no available accounts"`.
   - Attach a bounded `retry_after_ms = Some(1_000)` backoff floor for edge-block / rate-limit / concurrency / account-availability transient markers inside `BackendError::provider_error()` so retries do not hammer the same upstream edge node at `100ms`, while staying fully cancellable via `control.check_cancelled()`.
3. **Strict Fail-Closed Preservation (`OC-007`)**:
   - Genuine permanent `invalid_request_error` payloads (e.g., invalid schema, missing parameter, unknown model, `invalid_prompt` usage policy flags) MUST remain non-retryable `BackendError::InvalidResponse` (`0` retries).
   - Once any visible output (`TextDelta`, `ReasoningDelta`, `ToolCallDelta`, `Refusal`, `Completed`) has been emitted (`emitted == true`), retries MUST remain strictly disabled so output is never duplicated.

## 2. Execution Waves & Acceptance Oracles

| Layer | Item | Owner | Oracle | Scope |
|---|---|---|---|---|
| `L18` | `zpm#ZPM-021` | `master` | `verify/gates/gate_zpm_v65_canon.sh` | Freeze v6.5 Transient Stream Retry Canon (`harbor_storage=local`), validate stack/boundaries/Gantts/`b3elean`/synergy |
| `L18` | `zpp#ZPP-022` | `platform` | `verify/gates/gate_zpp_v65_stream_retry.sh` | Implement `#28` in `src/backend.rs` + `tests/responses_stream_transient_retry.rs` |
| `L19` | `zpm#ZPM-022` | `master` | `verify/gates/gate_zpm_v65_closure.sh` | Full `G-RUST` (fmt + dual clippy + tests), `gate_zpp_v65_stream_retry.sh`, `gate_zpm_v65_canon.sh`, `gate_zpm_v64_canon.sh`, `b3elean`, synergy federation & local Harbor archive |
