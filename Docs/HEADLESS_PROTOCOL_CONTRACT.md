# ZenPi Headless Protocol Contract (`v6.9` / Schema v2 + Zenwork Parity `#29`)

> Machine-readable contract for desktop hosts (such as **Zenwork**) embedding `zenpi --mode headless` over newline-delimited JSON (`JSONL`) on `stdin`/`stdout`.
> Diagnostics and human notices are written strictly to `stderr`; `stdout` is strictly JSONL.
> **Diskless cold-start**: `--mode headless` starts cleanly even with an empty `HOME` and zero disk/env credentials, waiting on `stdin` for `configure` / `switch_model_config`. Sending `prompt` or `steer` before configuration returns error code `provider_not_configured`.

---

## 1. Startup, Discovery & CLI Flags

### Version & Capability Handshake
```bash
zenpi --version        # exits 0 immediately: "zenpi <semver> (<os>/<arch>)"
zenpi config doctor --json
```
`zenpi config doctor --json` always emits a JSON object containing:
- `version`: crate semver string (e.g. `"0.3.0"`)
- `platform`: `{ "os", "arch", "family", "windows_native_support": true }`
- `protocol_version`: `2`
- `supported_protocol_versions`: `[1, 2]`
- `capabilities`: object advertising `dynamic_configure`, `hydrate_history`, `worm_fork_rewind`, `rich_telemetry`, `host_tool_bridge`, `runtime_permission_mode`, `host_tool_hooks`, `host_staged_attachments`, `unified_reasoning_events`, `subagent_lifecycle`, `background_tasks`, `explicit_compact`, `slim_events`, `multi_session_router`, `usage_ledger_pi_v3`, `windows_native`.
- Legacy provider readiness fields (`profile`, `ready`, `backend`, `provider`, `base_url`, `wire_api`, `model`, `api_key_present`, etc.) remain unchanged; exit status remains non-zero when disk-configured provider credentials are missing (hosts injecting credentials dynamically via stdin `configure` can inspect `capabilities` and still launch `--mode headless` cleanly).

### Headless CLI Flags
| Flag | Purpose |
|---|---|
| `--mode headless` / `--headless` | Start strict JSONL stdin/stdout host |
| `--auto-resume` | Automatically reopen the latest session for the current workspace (or create a fresh session if none exists) |
| `--slim-events` | Omit redundant `view`/`project`/`block` envelopes on streaming deltas (`~75%` smaller frames, zero DOM allocs, skips WAL writes on deltas) |
| `--no-usage-ledger` | Disable built-in Pi-v3 usage-only ledger (`ZENPI_USAGE_LEDGER=off` or `config.toml` `usage_ledger = "off"`) |
| `--max-resident-sessions N` | LRU capacity for single-process multi-session routing (`1..=128`, default `8`; active turns are pinned and never evicted) |
| `--eof-drain-secs N` | Bounded drain window after stdin EOF |
| `--max-tool-iterations N` | Per-turn tool-call loop ceiling (`1..=10000`, default `1000`) |
| `--tools a,b\|none` | Builtin tool allowlist |

---

## 2. Dynamic Host Configuration (`configure` / `switch_model_config`)

Secrets MUST ONLY be sent over stdin JSONL — never via CLI `argv` — and are **never persisted** to `.jsonl`, `.slab`, reconnect WAL, or echoed in responses.

```json
{
  "id": "cfg-1",
  "schema_version": 2,
  "type": "configure",
  "config": {
    "provider_id": "deepseek",
    "model_id": "deepseek-v4.1-flash",
    "wire_api": "chat_completions",
    "base_url": "https://api.deepseek.com/v1",
    "auth": { "type": "api_key", "api_key": "sk-..." },
    "custom_headers": { "X-Workspace-Id": "ws-42" },
    "reasoning_level": "high",
    "max_output_tokens": 32768,
    "context_window": 131072,
    "http_proxy": "http://proxy.corp:8080",
    "no_proxy": ["localhost", "127.0.0.1"],
    "ca_cert_path": "/etc/ssl/corp-ca.pem",
    "system_prompt_override": null,
    "system_prompt_append": "Always prefer concise diffs.",
    "prompt_cache_key": "zenwork-project-42",
    "attachment_roots": ["/Users/me/Library/Application Support/Zenwork/staging"],
    "event_format": "slim"
  }
}
```
- `switch_model_config` accepts the same `config` object mid-session without restarting the process.
- Proxy schemes are restricted to `http://` and `https://` (`socks*://` is rejected).
- Custom headers reject CRLF/NUL/control bytes and forbidden hop-by-hop headers (`host`, `content-length`, `transfer-encoding`, `connection`, `keep-alive`, `proxy-connection`, `upgrade`, `te`).
- Response returns a strictly non-secret `HostConfigureReceipt` (`auth_configured`, `custom_header_keys`, `proxy_configured`, `ca_cert_configured`, etc.).

---

## 3. Chat History Compatibility (`hydrate_history`, `fork`, `rewind`, `truncate_after`)

### `hydrate_history` / `import_history`
```json
{
  "id": "hyd-1",
  "schema_version": 2,
  "type": "hydrate_history",
  "hydrate": {
    "replace_existing": false,
    "compaction_summary": "Prior decisions...",
    "messages": [
      { "id": "u-1", "role": "user", "content": "Hello" },
      {
        "id": "a-1",
        "role": "assistant",
        "content": "Hi!",
        "reasoning": "Greeting user",
        "reasoning_signature": "opaque-sig",
        "tool_calls": [{ "call_id": "c-1", "name": "read_file", "arguments": { "path": "README.md" } }]
      },
      { "id": "t-1", "role": "tool", "tool_call_id": "c-1", "tool_name": "read_file", "tool_success": true, "content": "..." }
    ]
  }
}
```

### WORM-Safe `rewind` / `truncate_after` / `fork`
```json
{ "id": "rw-1", "schema_version": 2, "type": "rewind", "target_id": "u-1" }
{ "id": "fk-1", "schema_version": 2, "type": "fork", "target_id": "u-1", "destination": "/tmp/forked.jsonl" }
```
- `rewind` / `truncate_after` (and `fork` without `destination`/`new_session`) switch `SessionTree`'s active leaf pointer in place — **zero `ftruncate`** on immutable `.jsonl` or `.slab` extents (`worm_preserved: true`).
- `fork` with `destination` (or `new_session: true`) creates an independent forked session file rewound to `target_id` while leaving the source session untouched (`forked_independent: true`) and registers the new session in `SessionRouter`.
- `hydrate_history.compaction_summary` is persisted as `compaction_hydrated` and automatically injected into model prompt context until superseded by a newer `semantic_checkpoint`.

---

## 4. Full-Dimension Usage & Telemetry Events

### `model_usage`
Emitted after each provider request attempt (both success and error/context-overflow):
- Attribution: `turn_id`, `provider_id`, `model_id`, `reasoning_level`, `query_source` (`"primary" | "compaction" | "btw" | "subagent"`), `attempt_index`, `retry_count`, `finish_reason`, `context_exceeded`, `error_code`, `retryable`.
- Explicit accounting contract flags:
  - `input_tokens_include_cache_read: true`
  - `input_tokens_include_cache_write: true`
  - `output_tokens_include_reasoning: true`
- `usage`: raw `Usage` (`input_tokens`, `output_tokens`, `total_tokens`, `cache_read_tokens`, `cache_write_tokens`, `reasoning_tokens`).
- `normalized_usage`: Pi-v3 conservation-verified non-cached breakdown (`input_non_cached`, `output_total`, `cache_read`, `cache_write`, `reasoning`, `output_non_reasoning`).
- `timing`: `started_ms`, `first_token_ms`, `completed_ms`, `ttft_ms`, `total_duration_ms`, `reasoning_duration_ms`, `reasoning_blocks`, `text_duration_ms`, `text_blocks`, `tool_input_duration_ms`, `tool_input_blocks`.
- `input_breakdown`: 8-category `O(1)` incremental breakdown (`system_prompt`, `tool_definition`, `user_message`, `injected_context`, `skill_injection`, `tool_io`, `history_reasoning`, `history_reply`).

### `tool_usage`
Emitted per tool execution:
- `turn_id`, `call_id`, `tool`, `side_effect`, `approval_status`, `duration_ms`, `success`, `exit_code`, `stdout_bytes`, `stderr_bytes`, `output_bytes`, `truncated`, `error_code`, `additions`, `deletions`, `command_program`, `skill_name`, `host_metadata`.

---

## 5. Host-Delegated Tool Bridge, Permissions, Hooks, Reasoning, Subagents, BG Tasks & Compaction

All interactive control messages (`tool_delegate_response`, `tool_hook_response`, `set_permission_mode`, `approve`, `cancel_subagent`, `task_output`, `task_stop`) are handled **outside `Mutex<Agent>`**, guaranteeing zero deadlock during an active turn. Both flat top-level fields and nested object fields (`delegate`, `hook`, `router`, `permission_mode`) are accepted symmetrically for backward and forward compatibility.

| Command (stdin) | Response / Event (stdout) | Notes |
|---|---|---|
| `register_tools` | `{ registered_tools, builtin_filter, hooks }` | Dynamic host tools + builtin allow/deny + opt-in `before_tool`/`after_tool` hooks |
| *(agent emits)* `tool_delegate_request` | Host replies `tool_delegate_response` (flat `{ call_id, success, output, error_code?, content_parts?, telemetry? }` or nested `{ delegate: { ... } }`) | Parallel-safe, instant condvar wakeup; cancel emits `tool_delegate_cancel` |
| *(agent emits)* `tool_hook_request` | Host replies `tool_hook_response` (flat `{ hook_id, allow, reason?, modified_arguments?, telemetry? }` or nested `{ hook: { ... } }`) | Opt-in only (default off), instant condvar wakeup |
| `set_permission_mode` | `{ previous_mode, mode }` | Accepts `{ "mode": "plan" }` or `{ "permission_mode": "plan" }` (`plan \| build \| edit \| yolo`); applies mid-turn immediately |
| `approve` | `approval_resolved` / `approval_cancelled` | Supports `reason` (returned to model without aborting turn) and `remember_scope: "once" \| "session" \| "rule"` |
| *(agent emits)* `reasoning_start` / `reasoning_delta` / `reasoning_done` | Unified reasoning events across Chat/DeepSeek, Responses, Anthropic, Google | Includes `block_index`, `text`, optional opaque `signature` |
| `cancel_subagent` | `{ agent_id, cancelled }` | Paired with unified `subagent_started` / `subagent_progress` / `subagent_completed` events carrying `parent_tool_call_id` + `agent_id` |
| `run_command { run_in_background: true }` | `{ task_id, status: "running", ... }` | Poll via `task_output { task_id, stdout_offset, stderr_offset }`, stop via `task_stop { task_id }` |
| `compact { instructions? }` | `compaction_started` -> `compaction_completed { before_tokens, after_tokens, summary, boundary_seq }` | Shared lifecycle with auto-compaction |
| `session_router` | `register \| list \| evict` (flat `{ action, session_id?, session_path? }` or nested `{ router: { ... } }`) | Single-process multi-session routing via top-level `session_id` with pinned-active LRU eviction |

---

## 6. Host-Authorized Staged Attachments & Inline Payloads

In `prompt.attachments` and `tool_delegate_response.content_parts`:
- Workspace-relative `path` remains strictly confined to the workspace root (fail-closed for model-supplied paths).
- Host-supplied absolute `path` is permitted **only** when canonicalized under an explicitly configured `attachment_roots` directory (opened with `O_NOFOLLOW`, `<= 20 MiB`).
- Inline `base64` or `blob_sha256` payloads are supported for `image/*`, `application/pdf`, and `text/*` (spilled automatically to `MediaBlobStore` above `256 KiB`).

---

## 7. Built-In Pi-v3 Usage-Only Ledger (`zenpi usage`)

- Enabled by default (`config.toml`: `usage_ledger = "pi_v3" | "off"`, env `ZENPI_USAGE_LEDGER=off`, CLI `--no-usage-ledger`).
- Stateless zero-FD append to `$ZENPI_HOME/usage/sessions/YYYY-MM-DD/<sanitized_session_id>.jsonl` (`0600` + `O_NOFOLLOW`, `+0 B` idle heap).
- Zero prompts, replies, tool arguments, secrets, or full host paths (`cwd` records only the sanitized project basename).
- Native zero-JS aggregator CLI: `zenpi usage [--json] [--since YYYY-MM-DD] [--until YYYY-MM-DD] [--root PATH]` backed by Raisin Wave-25's Lean-4-certified `raisin_usage_*` kernel (`--features raisin-slab`) with `0`-byte-diff pure-Rust parity.
