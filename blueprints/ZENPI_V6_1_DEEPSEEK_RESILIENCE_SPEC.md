# Zenpi v6.1 Specification — DeepSeek High-Concurrency Stream & Turn-Loop Resilience (`b3ehive v3.5`)

> **Canon ID**: `C-ZPI-V61-DEEPSEEK-SPEC`
> **Protocol**: `b3ehive v3.5` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification).
> **Harbor Policy (`b3ehive v3.5` Rule 0)**: `harbor_storage=off` (scoped in-repo production bug-fix wave; zero stray Harbor directories inside repo trees).
> **Baseline Commit**: `main` `d9074ab6` (`weiyangzen/zenpi`)
> **Production Bug Issues Resolved**:
> - `weiyangzen/zenpi#21` (Blocker): Empty trailing choice chunk after `finish_reason` fails with `Chat choice after finish_reason`
> - `weiyangzen/zenpi#22` (High): `MAX_REASONING_BYTES = 64 KiB` hard-aborts long DeepSeek reasoning turns (plus O(N^2) per-token serialization cliff)
> - `weiyangzen/zenpi#23` (Medium): Builtin DeepSeek catalog missing `deepseek-v4.1-flash` and `deepseek-chat`
> - `weiyangzen/zenpi#24` (80-Way Production): Malformed tool-call JSON arguments hard-abort sessions instead of returning recoverable tool errors; Turn-0 `StopReason::Length` with reasoning misclassified as `EmptyResponse`; explicit `model_overrides.max_output_tokens > 8192` clamped down to `DEFAULT_RESERVED_OUTPUT_TOKENS`

## 1. Non-Regression & Security Invariants

1. **Zero Crate Bloat**: `normal_dependencies <= 17`, zero `tokio`, zero `memmap2`, zero new external dependencies.
2. **Rust Module Boundary Law**: `0` `platform -> leaf` imports (`src/{synergy,slab,core,worktree,protocols}` never import `crate::{tui,ssh}` except `src/core/cli.rs`), `0` `src/tui <-> src/ssh` imports.
3. **Fail-Closed Wire Integrity**:
   - Post-`finish_reason` chunks carrying ANY substantive payload (`content`, `reasoning*`, `reasoning_details`, `refusal`, `tool_calls`) or a second/conflicting `finish_reason` MUST still fail closed with `BackendError::InvalidResponse`.
   - Structurally corrupt tool calls (missing/empty/control/>512B ID or name, duplicate call ID, non-string or missing `arguments` field in JSON fallback, `> 128` calls, `content_filter`, missing `finish_reason`, truncated SSE frame, invalid SSE JSON) MUST still fail closed with `BackendError::InvalidResponse`.
   - Malformed tool calls MUST NEVER be dispatched or executed (zero filesystem or shell side effects) and MUST NOT publish `ProviderEvent::ToolCallDone`.
   - Untrusted providers MUST NOT be able to spoof host-owned `malformed_tool_call` annotations.
4. **Journal & Persistence Record Bound (`MAX_SESSION_RECORD_BYTES = 1 MiB`)**:
   - Persisting an assistant turn carrying long DeepSeek reasoning MUST stay strictly under `MAX_SESSION_RECORD_BYTES` (`1,048,576` bytes) in both `.jsonl` and `.slab` stores while keeping same-provider `native_history.chat_reasoning` 100% verbatim and SHA-256 signature-verified.

## 2. Exact Contracts for Issues `#21`–`#24`

### 2.1 Issue `#21` — Post-`finish_reason` No-Op Choice Tolerance (`src/protocols/chat.rs`)

DeepSeek, LiteLLM, and OpenHands OpenAI-compatible gateways frequently emit a trailing empty choice frame between the terminal `finish_reason` chunk and the final `usage` / `[DONE]` frame:

```json
{"id":"gen-...","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"model":"deepseek-v4.1-flash"}
{"id":"gen-...","choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}],"model":"deepseek-v4.1-flash"}
{"id":"gen-...","choices":[],"model":"deepseek-v4.1-flash","usage":{"prompt_tokens":327,"completion_tokens":56,"total_tokens":383}}
```

**Contract**:
- In `Stream::event()`, when `self.finish_reason.is_some()` and `choices` has a single index-0 entry:
  1. `usage` on the outer envelope is still parsed as before.
  2. Validate `choice["delta"]` is present and is a JSON object, and type-check every recognized delta field (`role`, `content`, `reasoning_content`, `reasoning`, `reasoning_text`, `reasoning_details`, `refusal`, `tool_calls`) and `choice["finish_reason"]`.
  3. Ignore the chunk (`Ok(())`) if and only if `finish_reason` is absent/`null` AND every substantive field is absent/`null`/empty (`""` or `[]`).
  4. Reject (`Err(BackendError::InvalidResponse("Chat choice after finish_reason"))`) if `finish_reason` is present OR any substantive field is non-empty.

### 2.2 Issue `#22` — Long Reasoning Cap (`512 KiB`), O(N) Incremental Fold & Safe Persistence (`src/protocols/chat.rs`)

**Root Causes**:
1. `MAX_REASONING_BYTES = 64 * 1024` (~16K reasoning tokens) hard-aborted valid DeepSeek formal-math turns well within DeepSeek's `65,536` `max_output_tokens`.
2. `Reasoning::fold()` invoked `self.validate()?` (which ran `serde_json::to_vec(self)`) on every SSE delta chunk — O(N^2) allocation blowup across 80 concurrent workers.
3. `Reasoning::annotate()` duplicated full `self.text` into both `{"type":"reasoning","text":...}` and `{"type":"native_history",...,"chat_reasoning":...}`, risking `MAX_SESSION_RECORD_BYTES` (`1 MiB`) overflow once `MAX_REASONING_BYTES` is raised.

**Contract**:
- Raise `MAX_REASONING_BYTES` from `64 * 1024` to **`512 * 1024`** (`524_288` bytes, 8x headroom covering >128K reasoning tokens), and align `history()` envelope limit (`MAX_REASONING_BYTES + 4096`).
- Check text-length growth incrementally in O(1) inside `Reasoning::fold()` (`self.text.len().saturating_add(text.len()) <= MAX_REASONING_BYTES`), running full `serde_json::to_vec(self)` validation only when `reasoning_details` is mutated and at `annotate()` / `history()`.
- Keep `native_history.chat_reasoning` 100% verbatim and SHA-256 signed up to `MAX_REASONING_BYTES` (`512 KiB`) for lossless same-provider tool-continuation replay; cap the display-only `{"type":"reasoning","text":...}` annotation at `MAX_DISPLAY_REASONING_BYTES = 64 * 1024` (UTF-8 char-boundary truncation with explicit display-truncation marker only when `self.text.len() > 64 KiB`), ensuring persisted assistant turns stay safely below `MAX_SESSION_RECORD_BYTES` (`1 MiB`).
- Keep rejecting reasoning exceeding `MAX_REASONING_BYTES` without publishing `ToolCallDone` or `Completed`.

### 2.3 Issue `#23` — Builtin DeepSeek Model Catalog (`src/providers/registry.rs`)

**Contract**:
- Register `["deepseek-chat", "deepseek-flash", "deepseek-v4.1-flash", "deepseek-reasoner"]` in `ModelRegistry::default_static()` with:
  - `context_window = 131_072`
  - `max_output_tokens = 65_536`
  - `capabilities.reasoning = true`
  - `reasoning_levels = {None, Low, Medium, High}`
  - `tools = true`, `streaming = true`, `text = true`
  - `FieldSource::Builtin` on all cataloged fields so `deepseek-v4.1-flash` and `deepseek-chat` never silently degrade to conservative `unknown()` (`32K / 4K / reasoning=false`).

### 2.4 Issue `#24` — Recoverable Malformed Tool-Call JSON, Turn-0 Length-Reasoning & Override Output Limit

#### Part A — Recoverable Malformed Tool-Call Arguments (`src/backend.rs`, `src/protocols/chat.rs`, `src/core/turn_loop.rs`)
- Define host-owned reserved annotation type `MALFORMED_TOOL_CALL_ANNOTATION = "malformed_tool_call"` in `src/backend.rs` and helper `Completion::malformed_tool_call_errors(&self) -> BTreeMap<String, String>`.
- Reject provider-supplied annotations claiming `"type": "malformed_tool_call"` in `src/protocols/chat.rs` (same anti-spoofing rule as `"native_history"`).
- In `src/protocols/chat.rs` (both SSE `Stream::finish()` and JSON fallback `read_response()`):
  - Validate `id` (non-empty, `<= 512B`, no control chars, unique), `name` (non-empty, `<= 512B`, no control chars), and string-typed `arguments` fail-closed as before.
  - When `finish_reason == "length"` (`truncated == true`), retain existing length-truncation normalization (`"{}"` + `StopReason::Length` -> `LimitExceeded`).
  - Otherwise (`finish_reason` is `"tool_calls"` or `"stop"`), if `arguments` fails JSON parsing or parses to a non-object value (`[]`, `null`, number, string, bool):
    - Emit `ToolCall { id, name, arguments: Value::Object(Map::new()) }`.
    - Push host-owned annotation `{"type":"malformed_tool_call","call_id":id,"name":name,"error":reason}`.
    - Do **NOT** emit `ProviderEvent::ToolCallDone` for malformed calls (they are never ready/executable).
- In `src/core/turn_loop.rs`:
  - Read `malformed = completion.malformed_tool_call_errors()`.
  - Mark `metadata["arguments_omitted"] = true` and `metadata["malformed_arguments"] = true` on persisted assistant tool calls.
  - Refuse every malformed call before dispatch (zero tool execution) with `ToolErrorCode::InvalidArguments` and an actionable message (`"malformed tool call arguments JSON (<err>); this tool call was not executed. Retry with valid JSON object arguments"`).
  - Persist the `TurnRole::Tool` failure result and continue the loop so the model self-corrects on the next iteration (bounded by `max_iterations`).

#### Part B — Turn-0 `StopReason::Length` with Reasoning (`src/core/turn_loop.rs:1062`)
- On `tool_iterations == 0 && completion.content.trim().is_empty()`:
  - Recognize a valid length-truncated reasoning completion when `completion.stop_reason == StopReason::Length` AND (`usage.reasoning_tokens > 0` OR any `"reasoning"` annotation has non-whitespace text).
  - Return `Ok(completion)` cleanly (and persist `"stop_reason": "length"` in assistant turn metadata) instead of returning `BackendError::EmptyResponse`.
  - Continue returning `BackendError::EmptyResponse` for ordinary `StopReason::Stop` completions with empty text and zero tool calls (`tests/empty_final_answer.rs` remains green).

#### Part C — Honor `model_overrides.max_output_tokens > 8192` on Wire (`src/core/compaction.rs`, `src/core/turn_loop.rs`)
- When `descriptor.sources["max_output_tokens"]` is `FieldSource::UserOverride`:
  - During normal turns (`turn_loop.rs`), if the caller did not explicitly lower `agent.context_budget.reserved_output_tokens` away from `DEFAULT_RESERVED_OUTPUT_TOKENS` (`8_192`), forward `descriptor.max_output_tokens.min(turn_budget.max_tokens.saturating_sub(1))` instead of silently clamping back down to `8_192`!
  - During semantic compaction summaries (`compaction.rs`), keep clamping to the summary `output_limit.min(descriptor.max_output_tokens)`.

## 3. Execution Waves & Acceptance Oracles

| Layer | Item | Owner | Oracle | Scope |
|---|---|---|---|---|
| `L10` | `zpm#ZPM-013` | `master` | `verify/gates/gate_zpm_v61_canon.sh` | Freeze v6.1 DeepSeek Resilience Canon, upgrade stack governance to `b3ehive v3.5`, validate DAG/boundaries/Gantts/`b3elean` |
| `L10` | `zpp#ZPP-018` | `platform` | `verify/gates/gate_zpp_v61_deepseek.sh` | Implement `#21`–`#24` across `backend.rs`, `protocols/chat.rs`, `providers/registry.rs`, `core/{turn_loop,compaction}.rs` + `tests/deepseek_chat_resilience.rs` |
| `L11` | `zpm#ZPM-014` | `master` | `verify/gates/gate_zpm_v61_deepseek_closure.sh` | Full `G-RUST` (fmt + clippy default & `--all-features` + tests), `gate_zpp_v61_deepseek.sh`, `gate_zpm_v61_canon.sh`, `gate_zpm_v6_canon.sh`, `../zenterm/verify/gates/gate_synergy_blueprints.sh`, static invariants & no-forbidden-token diff check |
