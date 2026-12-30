# Zenpi v6.2 Specification — GPT/OpenAI Responses Tool-Schema & Malformed-Call Resilience (`b3ehive v3.5`)

> **Canon ID**: `C-ZPI-V62-GPT-RESPONSES-SPEC`
> **Protocol**: `b3ehive v3.5` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification).
> **Harbor Policy (`b3ehive v3.5` Rule 0)**: `harbor_storage=local` (standalone local project Harbor at `.harbor/zenpi_v62_gpt_responses`, strictly gitignored via `/.harbor/` and NEVER committed to Git).
> **Baseline Commit**: `main` `3bcff6fe` (`weiyangzen/zenpi`)
> **Production Bug Issue Resolved**:
> - `weiyangzen/zenpi#25` (P0 Blocker for GPT-6.2 Responses headless takeover):
>   1. `src/protocols/responses.rs`: Function tool definitions omitted `"strict": false`. Because OpenAI Responses API defaults `strict` to `true`, `gpt-6.2-sol` and `gpt-6.2-astra` constrained decoding forced all 4 `edit_file` properties (`path`, `old`, `new`, `edits`) simultaneously, causing a 100% infinite deadlock (`cannot combine edits with old/new`).
>   2. `src/tools.rs`: `parse_edit_hunks()` rejected `null` or empty-string placeholder `old: ""` / `new: ""` alongside `edits` (and empty `edits: []` alongside `old`/`new`).
>   3. `src/protocols/responses.rs`: Parity gap with `#24` — malformed/truncated JSON in Responses `function_call.arguments` hard-aborted sessions instead of returning recoverable host-annotated `MALFORMED_TOOL_CALL_ANNOTATION` -> `ToolErrorCode::InvalidArguments`.
>   4. `src/providers/registry.rs`: Missing builtin `gpt-6.2`, `gpt-6.2-sol`, and `gpt-6.2-astra` catalog entries (`272_000` ctx / `128_000` max output / `xhigh` + `max` reasoning levels).

## 1. Non-Regression & Security Invariants

1. **Zero Crate Bloat**: `normal_dependencies <= 17`, zero `tokio`, zero `memmap2`, zero new external dependencies.
2. **File Size & Boundary Law**: `src/protocols/responses.rs <= 1800` LOC, `src/providers/registry.rs <= 1800` LOC, `0` `platform -> leaf` or `tui <-> ssh` imports.
3. **Fail-Closed Wire Integrity**:
   - Structurally invalid Responses function calls (missing/empty/control/>4096B `call_id`, invalid `name`, duplicate `call_id`, missing/non-string `arguments`, `> 128` calls, `status != "completed"`, stream/terminal call conflicts) MUST still fail closed with `BackendError::InvalidResponse`.
   - Malformed tool calls MUST NEVER execute and MUST NOT emit `ProviderEvent::ToolCallDone`.
   - Provider-supplied `"type": "malformed_tool_call"` annotations MUST be rejected (anti-spoofing).
4. **Strict Conflict Preservation**: Combining genuinely non-empty `old`/`new` with non-empty `edits` in `edit_file` MUST continue failing (`tests/solo_subagent_mail.rs`).

## 2. Exact Contracts for Issue `#25`

- **Contract 2.1 (`src/protocols/responses.rs`)**: Emit `"strict": false` on every Responses API `"type": "function"` tool object so optional/union parameters (`edit_file`, `read_file`, `search_files`, `run_command`, `session_mail_*`) are never forced by OpenAI's default `strict: true` CFG grammar.
- **Contract 2.2 (`src/tools.rs::parse_edit_hunks`)**: Treat `Value::Null` on `edits`/`old`/`new` as absent; tolerate empty placeholder `old: ""` + `new: ""` alongside non-empty `edits`; tolerate empty `edits: []` alongside non-empty `old`; continue rejecting genuinely conflicting non-empty `old`/`new` + `edits` and standalone empty `edits: []`.
- **Contract 2.3 (`src/protocols/responses.rs` + `MALFORMED_TOOL_CALL_ANNOTATION`)**: Mirror `#24` into Responses SSE (`response.function_call_arguments.done`, `response.output_item.done`, `response.completed`/`response.done`/`response.incomplete`) and JSON fallback (`completion_from_responses_json`), recording malformed JSON object arguments as non-dispatched host-annotated `malformed_tool_call` entries so `turn_loop.rs` returns `ToolErrorCode::InvalidArguments`.
- **Contract 2.4 (`src/providers/registry.rs`)**: Register `"gpt-6.2"`, `"gpt-6.2-sol"`, and `"gpt-6.2-astra"` under both `"openai-codex"` (`CODEX_MAX_LEVELS = [Low, Medium, High, Xhigh, Max]`) and `"openai"` (`GPT62_LEVELS = [None, Low, Medium, High, Xhigh, Max]`) with `272_000` context / `128_000` max output and `FieldSource::Builtin`.

## 3. Execution Waves & Acceptance Oracles

| Layer | Item | Owner | Oracle | Scope |
|---|---|---|---|---|
| `L12` | `zpm#ZPM-015` | `master` | `verify/gates/gate_zpm_v62_canon.sh` | Freeze v6.2 GPT Responses Resilience Canon (`harbor_storage=local`, gitignored `/.harbor/`), validate stack/boundaries/Gantts/`b3elean`/synergy |
| `L12` | `zpp#ZPP-019` | `platform` | `verify/gates/gate_zpp_v62_gpt_responses.sh` | Implement `#25` across `src/protocols/responses.rs`, `src/tools.rs`, `src/providers/registry.rs` + `tests/gpt_responses_tool_resilience.rs` |
| `L13` | `zpm#ZPM-016` | `master` | `verify/gates/gate_zpm_v62_closure.sh` | Full `G-RUST` (fmt + clippy default & `--all-features` + full tests), `gate_zpp_v62_gpt_responses.sh`, `gate_zpm_v62_canon.sh`, `gate_zpm_v61_canon.sh`, `b3elean`, synergy federation & local Harbor validation |
