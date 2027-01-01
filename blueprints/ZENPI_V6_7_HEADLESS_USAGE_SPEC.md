# Zenpi v6.7 Specification — Zenwork Headless Engine Parity (`#29`) & Rust/RaisinLang Dual Pi-v3 Usage Ledger (`b3ehive v3.5`)

> **Canon ID**: `C-ZPI-V67-HEADLESS-USAGE-SPEC`
> **Protocol**: `b3ehive v3.5` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification, `harbor_storage=off`).
> **Carbon Grill Receipt**: `Docs/learn/v67-carbon-grill/V67_CARBON_GRILL_RECEIPT.md` (`8/8` `[P0-TRAP]` locked).
> **Baseline**: `zenpi` `main` @ `df16e1de` (`v6.6`) + `raisin` `main` @ `99ee4d5` (`v1.3-arm64`, Wave-25 partner `../raisin/docs/V14_USAGE_LEDGER_PI_V3_BLUEPRINT.md`).

## 1. Hard Non-Regression & Resource Invariants

1. **Zero New External Crates**: `normal_dependencies <= 17` (`16` current), `0` `tokio`, `0` `memmap2`, `0` `windows-sys`/`winapi`, `rustls` stays `optional = true` under `remote`.
2. **Idle Memory & FD Ceiling**: `UsageLedger` adds `<= 16 B` inline on `Agent`, `+0 B` idle heap, `+0` persistent FDs (`G-LOAD(2000)` `idle <= 5.50 MiB`, `after <= 7.50 MiB`).
3. **File LOC & Module Boundary Caps**:
   - `src/slab/ffi.rs` stays untouched (`96 <= 120` LOC); usage FFI lives in `src/slab/usage_ffi.rs` (`<= 60` LOC).
   - Every `src/headless/*.rs` stays `<= 1,600` prod LOC (`gate_zpm_v5_closure.sh`).
   - `src/core/turn_loop.rs`, `src/core/tools_exec.rs`, `src/protocols/responses.rs`, and all newly added modules stay `<= 1,800` total LOC.
   - `0` `platform -> leaf` (`crate::{tui,ssh}` except `src/core/cli.rs`), `0` `src/tui <-> src/ssh`, `0` `ftruncate` in `src/slab/*.rs`, `0` forbidden-vendor tokens in any added/modified file.

## 2. Pillar A — Usage-Only Pi-v3 Ledger & Native Aggregator (Rust + RaisinLang Dual Implementation)

- **Path**: `$ZENPI_HOME/usage/sessions/YYYY-MM-DD/<sanitized_session_id>.jsonl` (`0600` + `O_NOFOLLOW`, 1 file per session, zero cross-session contention under 80-way concurrency).
- **Zero-FD Stateless Append**:
  - Attempt `OpenOptions::new().write(true).create_new(true)` (`0600` + `O_NOFOLLOW`): emit Pi-v3 session header + `user` + `assistant` lines in one stack-buffered write and close.
  - On `AlreadyExists`: open `.append(true)` (`O_NOFOLLOW`), write `user` + `assistant` pair in one `write_all` and close. Best-effort: ledger I/O errors never fail an agent turn.
- **Exact Pi-v3 Token Normalization (Conservation-Verified in Lean 4 `V25UsageLedgerSoundness`)**:
  - `input = input_tokens.saturating_sub(cache_read_tokens).saturating_sub(cache_write_tokens)` (prevents Anthropic `cacheWrite` double-billing!)
  - `output = output_tokens.max(reasoning_tokens)`
  - `cacheRead = cache_read_tokens`, `cacheWrite = cache_write_tokens`, `reasoning = reasoning_tokens`
  - `totalTokens = input + output + cacheRead + cacheWrite`, zeroed `cost` object, zero prompts/content/tool args/secrets; `"cwd"` holds sanitized project basename (`projectFromCwd` exact match with zero full-path leak).
- **Wiring**: `src/core/turn_loop.rs`, `src/core/btw.rs`, `src/core/compaction.rs`.
- **Config/CLI**: `config.toml` `usage_ledger = "pi_v3" | "off"` (default `"pi_v3"`), `ZENPI_USAGE_LEDGER=off|pi_v3`, `--no-usage-ledger`, and native zero-JS CLI `zenpi usage [--json] [--since YYYY-MM-DD] [--until YYYY-MM-DD] [--root PATH]`.
- **RaisinLang Dual Kernel (`--features raisin-slab`)**:
  - `src/slab/usage_ffi.rs` (`<= 60` LOC) binds `raisin_usage_normalize` (2 GPRs), `raisin_usage_encode_turn` (5 GPRs), and `raisin_usage_scan_jsonl` (3 GPRs) from `../raisin/verify/artifacts/raisin_slab_kernel*.o` with clean pure-Rust fallback and `0`-byte parity verified across `10,000+` records (`tests/usage_ledger_interop.rs`).

## 3. Pillar B — GitHub Issue `#29` (Zenwork Default Headless Engine Full Parity, P0–P2)

| # | Priority | Capability | Owner Module(s) |
|---|---|---|---|
| 1 | P0 | Windows Native Support (`LockFileEx` high sentinel `0x7FFF_FFFF_FFFF_FFFE`, Win32 Job Object `KILL_ON_JOB_CLOSE \| BREAKAWAY_OK`, `PeekNamedPipe`, `ws2_32::select`, PowerShell/`cmd.exe`/Git Bash, unguarded Unix fixes, `--version`, enriched `config doctor --json`, Windows CI smoke) | `src/win32.rs`, `src/session.rs`, `src/tools.rs`, `src/backend/transport.rs`, `src/extension_runtime.rs`, `src/external_editor.rs`, `src/worktree/worker.rs`, `src/auth/resolve.rs`, `src/core/{cli,cli_auth}.rs`, `tools/check_modes.py`, `.github/workflows/ci.yml` (`ZPP-025`) |
| 2 | P0 | Dynamic Host Configuration (`configure` / `switch_model_config` over stdin only; in-memory `auth` + custom headers + `ureq::Proxy::builder` `http_proxy`/`no_proxy` + `ureq::tls::RootCerts` PEM `ca_cert_path` + `ModelOverride` + `system_prompt` override/append + `prompt_cache_key`; zero secrets in WAL/disk/responses) | `src/core/host_config.rs`, `src/backend.rs`, `src/backend/transport.rs`, `src/providers/connection.rs`, `src/headless/replay.rs` (`ZPP-026`) |
| 3 | P0 | Zenwork History Compatibility (`hydrate_history`/`import_history`, WORM-safe `fork` & `rewind`/`truncate_after` via `SessionTree`, `--auto-resume`) | `src/core/history_hydrate.rs`, `src/core/session_ops.rs`, `src/session_tree.rs`, `src/core/cli.rs` (`ZPP-027`) |
| 4 | P0 | Full-Dimension Usage & Telemetry (`model_usage`/`turn_usage`/`tool_usage`: attribution, timing/TTFT, reasoning/text/tool_input phase durations & block counts, explicit token inclusion flags, `O(1)` 8-category input token breakdown, tool timing/exit/bytes/truncated/side_effect/approval_status/`additions`/`deletions`/program/skill/passthrough) | `src/core/telemetry.rs`, `src/core/turn_loop.rs`, `src/core/tools_exec.rs`, `src/core/mod.rs` (`ZPP-028`) |
| 5 | P1 | Host-Delegated Tool Bridge (`HostToolBridge` outside `Mutex<Agent>`: dynamic host tool registration, builtin allow/deny filter, `tool_delegate_request`/`tool_delegate_response` with `content_parts`/`telemetry`/`tool_delegate_cancel`, parallel-safe) | `src/headless/host_bridge.rs`, `src/tool_runtime.rs`, `src/protocol.rs` (`ZPP-029`) |
| 6 | P1 | Runtime Permission Mode (`plan`/`build`/`edit`/`yolo` mid-turn via `Arc<RuntimePermissionState>`), `approve` denial `reason` & `remember_scope` (`once`/`session`/`rule`), `approval_cancelled`, opt-in `before_tool`/`after_tool` host hooks | `src/approval.rs`, `src/headless/host_bridge.rs`, `src/core/tools_exec.rs` (`ZPP-029`) |
| 7 | P1 | Host-Staged Multimodal Paths & Inline Base64/Blob Refs (`attachment_roots` canonicalized + `O_NOFOLLOW`, inline `base64`/`blob_sha256` for `image/*`, `application/pdf`, `text/*`, spilled to `MediaBlobStore` > 256 KiB; model paths stay fail-closed) | `src/core/attachments.rs`, `src/backend.rs`, `src/protocols/blob_store.rs` (`ZPP-026`) |
| 8 | P1 | Unified Reasoning Streaming Events (`reasoning_start`, `reasoning_delta`, `reasoning_done` with text + optional opaque signature/history across Chat/DeepSeek, Responses, Anthropic, Google; `ProviderEvent` golden traces preserved) | `src/core/turn_loop.rs`, `src/core/mod.rs`, `src/headless/event_buffer.rs` (`ZPP-028`) |
| 9 | P1 | Subagent Lifecycle Events & Background Shell Tasks (`subagent_*` with `parent_tool_call_id` + `agent_id`, `cancel_subagent`, `run_command` `run_in_background: true` -> `task_id` + `task_output` + `task_stop` with process-group/Job cleanup) | `src/core/bg_tasks.rs`, `src/dag.rs`, `src/tools.rs`, `src/headless/dispatch_host.rs` (`ZPP-029`) |
| 10 | P1 | Explicit `compact { instructions? }` Headless Command + Unified `compaction_started` / `compaction_completed { before_tokens, after_tokens, summary, boundary_seq }` | `src/core/compaction.rs`, `src/headless/dispatch_host.rs` (`ZPP-027`, `ZPP-029`) |
| 11 | P2 | Zero-DOM `--slim-events` / `event_format: "slim"` (`~75%` wire reduction, `0` delta DOM allocs, skip delta WAL writes), Multi-Session Pinned-Active LRU Router (`session_id` routing + `trim_allocator_heaps()` on evict inside `--mode headless`), Standalone Contract Doc | `src/headless/slim.rs`, `src/headless/session_router.rs`, `Docs/HEADLESS_PROTOCOL_CONTRACT.md` (`ZPP-029`) |
