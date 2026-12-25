# Zenpi v5 — Full Occam Teardown, `--solo` Minimal Mode, Tiered Memory/Blob Offload, `pi`-Parity GPT/Codex & Visual Craft Specification

> **Authority**: Authoritative v5 refactor canon extending `blueprints/ZENPI_V4_REFACTOR_SPEC.md` and `blueprints/ZENPI_V4_PR_INTEGRATION_SPEC.md` for **`zenpi v0.5.0`**.
> **Evidence & Adversarial Grill Receipts**:
> - `Docs/learn/pi-codex-solo/PI_CODEX_SOLO_1TO1_LEARN.md` & `source_manifest.tsv` (`20` verified files across `../pi-mono @ bbb61e34a` and `../codex @ b3b3d262`).
> - `Docs/learn/v5-full-audit/V5_FULL_AUDIT_GRILL_RECEIPT.md` (2-round Lead × **Carbon (`Gemini Carbon (High)`)** adversarial grill across all `6` prior 1:1 learn projects, `154,416` `src/` LOC, `91,175` `tests/` LOC, and `frontend-antislop` `tool-dense` criteria, plus Round 3 forensic refinement covering 3-tier memory/multimodal disk offload and `pi`-equivalent GPT/Codex Responses parity).
> **Core Principle**: **One Lean Owned Rust `pi` Kernel** (`<= 1,800` prod LOC/file, `<= 290 MiB` on `240 MiB` journal, lazy `<= 5.0 MiB` idle fleet RSS with generous `16–48 MiB` on-demand active session/IPC buffers + automatic disk offload for large multimodal payloads, and first-class `pi`-parity GPT/Codex compatibility) powering **three orthogonal modes** (`--mode headless`, **`--solo`**, `--mode tui`) with **zero duplicated engines** and **`K0 = 0%` visual anti-slop**.

---

## 1. Three Orthogonal Modes on One Owned Rust `pi` Kernel

| Mode | CLI / Config Invocation | Screen Model | Runtime Host | Target Workflow |
|---|---|---|---|---|
| **Headless** | `zenpi --mode headless` / `--headless` | None (pure LF-JSONL v2 stdio) | Single `Agent` (`ApprovalMode::Always`, lazy idle `rss_mib_p99 <= 5.5 MiB` CI gate / `<= 5.0 MiB` target; active working set scales on demand) | Automation, CI, `2,000`-agent fleets, child subagents, `zenterm` bridges |
| **Solo (NEW)** | **`zenpi --solo` / `--mode solo`** (or `default_mode = "solo"` in `config.toml`) | **Pure main-screen `DECSTBM` inline viewport + native scrollback** (fail-closed TTY guard, `0` alt-screen, `0` mouse capture, OSC 133, CSI `?2026`) | Single `Agent` + `BackgroundRunner` + live v2 `SubagentSupervisor` + `SessionMailbox` (`ApprovalMode::ReadOnly`, zero `ProjectRuntimeHost`/Bento) | Fast `pi`/`codex`-grade terminal coding with 1-to-many subagents and cross-session communication |
| **Workbench TUI** | `zenpi` (default) / `--mode tui` / `--tui` | Fullscreen alt-screen (`herdr × zenterm`, `K0 = 0%`) | `ProjectRuntimeHost` (atomic B1/B2 fallback, BentoBox, live-bridged Dashboard+DAG, SSH) | Multi-project / multi-worktree workspace & `2,000`-agent visual orchestration |

**Non-Negotiable CLI & Security Contracts**:
- `tests/mode_boundary.rs` locks exact 3 modes (`tui | solo | headless`) and rejects `print | json | rpc | server | daemon | other` **before** creating any session journal.
- **Fail-closed TTY guard**: `RunMode::Solo` checks `io::stdin().is_terminal() && io::stdout().is_terminal()` before auth bootstrap and inside `TerminalGuard::enter_mode(ScreenMode::InlineMain)`; non-TTY pipes fail immediately recommending `--mode headless`.
- **Child approval non-escalation (`ZPP-007` + `OC-002`)**: Even under `--solo --auto`, spawned children default to `ChildApprovalPolicy::Inherit` (bubbling `approval_request` frames up to the parent) and inherit parent `--tools` / deny restrictions; child `--auto` is emitted **only** when `ZENPI_DAG_CHILD_APPROVAL=authorized_auto` is explicitly set.

---

## 2. Pillar A — Thorough Repo-Wide Occam Teardown ("彻头彻尾铲屎瘦身")

1. **Strip Dead-Code Shields & Narrow `src/lib.rs` (`ZPP-009`)**:
   - Remove `#![allow(dead_code)]` from `src/resources.rs:9` (moving `ProcessClass` `~65` LOC to `#[cfg(feature = "remote")] src/remote/subscription.rs`, fixing `tests/resources.rs` `#[path]` hack, trimming `1,757 -> ~450` LOC).
   - Prune dead Stage-1 domain-execution leftovers in `src/governance.rs` (keeping `WorkerBudgetLedger` + `BudgetLedger` + `SummaryCostBudget`, `~450` LOC saved) and `src/b3.rs` (keeping `Handoff`, historical `HandoffRecord`/`RuntimeIntent` decode, `unix_ms_to_rfc3339`, `validate_artifact_path`, `884 -> ~320` LOC).
   - Narrow non-contract `src/lib.rs` modules from `pub mod` to `pub(crate) mod` (keeping external integration-test contracts public) so `rustc` dead-code lints actively guard the entire crate.
   - Relocate standalone test files out of `src/` (`src/backend/explicit_tests.rs` `1,086` LOC -> `tests/backend_explicit.rs`; `src/synergy/bento/tests.rs` `238` LOC -> `tests/bento_unit.rs`; large inline test blocks in `durable.rs`, `project_workspace.rs`, `slash_actions.rs`, `ssh/` -> `tests/`).
2. **Eliminate Monoliths & Duplicate Subsystems (`ZPP-011`, `ZPO-005`, `ZPT-013`, `ZPM-010`)**:
   - Decompose in-place (preserving `zenpi::core::*`, `zenpi::headless::*`, and `zenpi::slash_actions::*` `pub use` paths):
     - `src/core.rs` (`9,641` LOC) -> `src/core/{mod,cli,turn_loop,compaction,selection}.rs` (`<= 1,800` prod LOC/file).
     - `src/headless.rs` (`7,378` LOC) -> `src/headless/{mod,async_loop,replay,views,dispatch}.rs` (`<= 1,600` prod LOC/file).
     - `src/slash.rs` (`2,171`) + `src/slash_actions.rs` (`2,579`) -> unified `src/slash/{mod,parse,actions,format}.rs` (typed domain results formatted as JSON in headless and clean human cards in `--solo` + `--mode tui`).
     - `src/project_workspace.rs` (`5,219`) -> `src/project_workspace/` (`<= 1,800` prod LOC/file) + `tests/project_workspace_unit.rs`.
     - `src/worktree/` (`7,280`) -> delete 18 verified 0-caller dead methods and split `worktree_host.rs` (`4,126` LOC -> `<= 1,800` prod LOC/file).
   - **Hard-Delete Redundant Leaf Files Without `leaf -> leaf` Races**:
     - `ZPP-009` adds 25-LOC pure `RemoteWorkspaceSpec` parser in `src/synergy/mod.rs` (zero sibling-leaf string tokens).
     - `ZPO-005` slims dead wrappers in `src/ssh/` while keeping `tests/ssh_disconnect_recovery.rs` and `tests/synergy_interop.rs` 100% green.
     - `ZPT-013` migrates `tui/slash.rs` to `RemoteWorkspaceSpec`, folds `directory_picker` path helpers into `navigator.rs`/`chrome.rs`, finishes `view_model.rs` slimming (`ViewMessage`/`GoalEdit`/`ViewTurnMode`/`ViewRejection`), deletes `TuiState.messages` double transcript storage (delegating `messages()` zero-copy to `TranscriptState` with `blocks: Vec<ViewBlock>`), and collapses `tui/{workspace,app_workspace,host}.rs` (`legacy_subtabs_for`/`fallback_subtabs` deleted).
     - `ZPM-010` hard-deletes `src/folder_source.rs` (`485` LOC) + `src/directory_picker.rs` (`475` LOC), removes remaining `Zone`/`ZoneModels` across `view_model.rs`/`config.rs`/`core/`, drops 1-call `httpdate` + optionalizes `rustls` under `remote` (`Cargo.toml` direct normal deps **`19 -> 17`**; `ring`, `getrandom`, `yaml_serde` retained).

---

## 3. Pillar B — 3-Tier Memory Architecture, Generous Active Buffers, Multimodal Disk Offload & Rust Performance (`ZPP-010`, `ZPP-011`, `ZPP-012`, `ZPT-013`, `ZPM-010`)

**Why the original `8 MiB` perception was too tight**: `tools/load_agents.py:445` (`idle_rss_p99_le_8MiB`) is strictly an **idle fleet ceiling** for 2,000 dormant headless agents, whereas `src/session.rs:3637` (`MAX_MAILBOX_BYTES = 8 MiB` with whole-file `read_to_end`), `src/headless.rs:49-50` (`1 MiB` async stdout queues), and `src/protocols/content.rs:382` + `src/backend.rs:1683` (in-RAM raw bytes + base64 `String` + `serde_json::Value` + `idempotency_key` `to_vec` + `send_json` `Vec<u8>` = **5–6× `~110 MiB` RAM spike on one `20 MiB` multimodal turn**) conflated idle compactness with active working-set and multimodal buffering.

v5 replaces that with a clean **3-Tier Memory & Disk-Spill Architecture**:

| Tier | Scope | RAM Budget | Disk / Offload Contract | Lifecycle |
|---|---|---|---|---|
| **Tier 1 — Idle Fleet** | Dormant `--mode headless` fleet (`2,000` procs) | **`<= 5.00 MiB` target** (`<= 5.50 MiB` CI gate; `<= 8 MiB` `G-LOAD` cap) | `0 B` active turn, mailbox, or media staging buffers allocated | Lazy `capacity = 0` until first active turn/message |
| **Tier 2 — Active Session & IPC Buffers** | Busy own-session streaming + peer/subagent comm | **Own-session**: `16–32 MiB` active working window (`MAX_ASYNC_PROVIDER_BYTES` & `MAX_ASYNC_AGENT_BYTES` **`1 -> 4 MiB`** lazy, `MAX_RESPONSE_BYTES` **`4 -> 16 MiB`**, `MAX_REPLAY_TERMINAL_BYTES = 16 MiB` lazy)<br>**Inter-session/Subagent**: **`2 MiB`/active worker (`8 MiB` host aggregate hot ring)** | **`SessionMailbox`** (`<session>.jsonl.mailbox`): **`MAX_MAILBOX_BYTES` `8 -> 32 MiB`**, `MAX_MAILBOX_MESSAGES` `256 -> 1,024`, page budget `256 KiB -> 1 MiB`, streaming `64 KiB` `BufReader` recovery (zero `read_to_end` whole-file `Vec`), auto-compact expired/terminal rows at `75%` (`24 MiB`); inline JSON control payload `<= 64 KiB` and larger peer payloads offloaded by `BlobRef` | Allocated on demand; `shrink_to(0)` / staging buffers dropped on turn completion so post-task p99 RSS returns `<= 6.50 MiB` (`<= 7.00 MiB` CI) |
| **Tier 3 — Content-Addressed Multimodal Disk Offload** | Large images, PDFs, workspace files, tool-returned screenshots, & `> 64 KiB` peer-session blobs | **`<= 4 MiB` hot media cache/session** (only items `<= 256 KiB` stay inline) + **`64 KiB` streaming base64/HTTP chunk buffer** -> `20 MiB` multimodal turn extra peak RAM **`~110 MiB -> <= 12 MiB`** | **`MediaBlobStore`** (`src/protocols/blob_store.rs`) at `<zenpi_home>/blobs/<sha256[..2]>/<sha256>.blob` (`0600`, atomic tmp+fsync+rename, `O_NOFOLLOW`, symlink-rejected, deduplicated across turns & sessions); raises **`MAX_ATTACHMENT_BYTES` `10 -> 20 MiB`**, **`MAX_TOTAL_ATTACHMENT_BYTES` `20 -> 50 MiB`** | Deterministic ref-safe GC (`MAX_BLOB_STORE_BYTES = 1 GiB` default cap, `7-day` unreferenced TTL; never deletes blobs referenced by active sessions or unretired mailboxes) |

1. **`SessionStore` Single-Pass Streaming Open + `RecordSlot` Index (`ZPP-010`: `src/session.rs`)**:
   - Eliminate the 3-pass full-file read in `open_in_workspace` -> `open_existing_writable` -> `open_with_options`: open once with a `64 KiB` `BufReader`, verify `SessionHeader` on line 1, decode with `&serde_json::value::RawValue` (zero `Value::clone()`, zero `serde_json::to_string` re-serialization), drop zero-caller `handoff_records`/`runtime_intents` vectors, and replace duplicate `SessionRecord.line: Box<str>` with compact `Vec<(u64, RecordSlot)>` materializing `SessionRecord` on demand for `/resume` (`<= 128` records).
   - **Target**: `240 MiB` near-cap journal peak RSS **`891 MiB -> <= 290 MiB`** (CI gate **`<= 340 MiB`**); open latency **`359 ms -> <= 110 ms`**.
2. **`MediaBlobStore` Disk-Spill + Zero-Amplification Streaming Base64 Upload (`ZPP-010`, `ZPP-011`)**:
   - Extend `MediaSource` (`src/protocols/content.rs:65`) with `SpilledBlob { sha256: String, size_bytes: u64 }` and replace `RequestAttachment.data: Option<Vec<u8>>` with `AttachmentPayload::{Inline(Vec<u8>), SpilledBlob { sha256, size_bytes }}`.
   - Spill automatically whenever an individual attachment/tool-image exceeds **`256 KiB`** or cumulative in-RAM media exceeds **`4 MiB`** (and whenever a peer-session `session_mail_send` payload exceeds **`64 KiB`**).
   - Replace `idempotency_key` (`src/backend.rs:1683`) full-body serialization with a streaming `Sha256` `io::Write` adapter (`HashWriter`) folding request metadata + attachment `sha256` digests, and add chunked streaming upload (`src/backend/transport.rs::send_stream`) reading `SpilledBlob`s in `64 KiB` chunks through an incremental base64 encoder directly into `ureq::Body::from_reader(...)` (zero simultaneous raw + base64 `String` + `Value` + JSON `Vec<u8>` copies!).
3. **O(1) Header+Tail `list_sessions` + Async TUI Load (`ZPP-010`, `ZPT-013`)**:
   - Read only line 1 (`SessionHeader <= 4 KiB`) + `16 KiB` tail (`session_renamed`/`next_seq` + `mtime`/`len`), cache by `(path, mtime, len)`, pre-hoist `canonicalize()`, skip corrupt `.jsonl` files cleanly, and populate TUI session lists off the frame-0 path.
   - **Target**: Cold TUI frame-0 startup with 200 sessions **`~650 ms -> < 18 ms`**.
4. **Zero-Clone TUI Render Loop & Single Markdown Parse (`ZPT-013`)**:
   - Remove redundant `parse_markdown(&msg.body)` in `src/tui/transcript.rs:698` (-50% streaming work), remove `state.messages` double clone, mutate `ChromeHitMap`/`DashboardHitMap` in place (zero per-frame `Vec` clone in `shell.rs:492,525,601`), make `RenderStyleSheet` & palette tokens `Copy`.
   - **Target**: `runtime_budget_probe` render **`630 -> <= 400 us/frame`** on arm64 Darwin (`<= 80 us/frame` for `--solo` inline viewport; cross-platform Linux CI ceiling `<= 2500 us/frame`).
5. **Zero-Alloc Hot Paths & WAL Coalescing (`ZPP-011`, `ZPP-013`)**:
   - Back `ModelRegistry` defaults with `&'static` / `OnceLock`; replace `google.rs:452` `serde_json::to_vec(&body).len()` with a 10-LOC `ByteCountWriter`; coalesce non-security WAL metadata appends per step while preserving strict pre-side-effect & approval `durable_sync` barriers.
   - **Target**: Release Mach-O binary **`5.20 -> <= 4.80 MiB`**.

---

## 4. Pillar C — First-Class `pi`-Parity GPT/OpenAI/Codex Compatibility, Provider Hardening & `--solo` Subagent/Mail Bus (`ZPP-013`, `ZPP-012`, `ZPT-012`, `ZPT-013`)

### 4.1 First-Class `pi`-Equivalent GPT / OpenAI / Codex Compatibility (`ZPP-013`)
Line-by-line audit of `src/protocols/{responses,mod,history}.rs`, `src/providers/{registry,openai,codex,connection}.rs`, and `src/backend.rs` against `../pi-mono/packages/ai/src/api/{openai-responses,openai-codex-responses,openai-responses-shared,openai-prompt-cache}.ts` exposed **8 concrete real-world GPT/Codex defects** closed cleanly in `ZPP-013`:

1. **Multi-Turn `reasoning.encrypted_content` Continuity (`store: false`)**: Stop rejecting `type == "reasoning"` with non-null `encrypted_content` in `src/protocols/responses.rs:272-277` and `src/protocols/mod.rs:116-135`; when reasoning is enabled on `openai` Responses / `openai-codex`, send `"reasoning": { "effort": ..., "summary": "auto" }` and `"include": ["reasoning.encrypted_content"]`; persist returned `reasoning` items in a signed `native_history` annotation (`history_digest` bound to `(provider, wire, model, identity_scope)`, matching `chat.rs:188-193`) and replay verbatim before assistant text/tool calls on same-scope turns (while `protocols/history.rs` strips opaque reasoning on cross-model/cross-account switches).
2. **Codex & Responses SSE / Forward-Compatible Output Tolerance**: Map Codex `response.done` terminal frames identically to `response.completed` (`responses.rs:784`); ignore benign trailing `data: [DONE]` after terminal (`responses.rs:662`); emit `response.reasoning_text.delta` and `response.reasoning_summary_text.delta` on both strict and non-strict streams (`responses.rs:695`); gracefully ignore unknown non-executable forward-compatible output items (`web_search_call`, `compaction`, `item_reference`) instead of failing `InvalidResponse("unsupported Responses output item")` (`responses.rs:278-282`).
3. **Exact Codex & OpenAI Request/Header Parity**: Default Codex `instructions` to `"You are a helpful assistant."` (never empty `""`, `protocols/mod.rs:443`) and hoist `TurnRole::System` turns into `instructions` on Codex instead of `input`; emit `role: "developer"` for OpenAI Responses reasoning models (`openai-responses-shared.ts:177`); clamp `prompt_cache_key` to `64` chars (`OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH`, `backend.rs:1608`); send Codex `session-id` & `x-client-request-id` headers (`backend.rs:1708`), `parallel_tool_calls: true`, and default `text: { verbosity: "low" }` on Codex; normalize `fc_*` / `<= 64`-char tool call IDs safely on Responses replay.
4. **Multimodal Tool-Result Images (`input_image`)**: Support multimodal tool outputs inside `function_call_output.output: [{type: "input_text"}, {type: "input_image", detail: "auto", image_url: ...}]` (backed by `MediaBlobStore` `SpilledBlob` chunked streaming!) and include `"detail": "auto"` on user `input_image` parts.
5. **Full Static `pi`-Parity GPT/Codex `ModelRegistry` + Dated-Snapshot Inheritance + Pricing**: Back defaults with `&'static` / `OnceLock`; fix `openai` `gpt-5.4` context window (`1_050_000` ctx / `128_000` out) vs `openai-codex` `gpt-5.4` (`272_000` ctx / `128_000` out); add missing `pi-mono` GPT/Codex IDs (`gpt-5-nano`, `gpt-5.4-nano`, `gpt-5.3-codex-spark`, `gpt-4.1-mini`, `gpt-4.1-nano`, `gpt-4o`, `o3-mini`); inherit base capabilities/window/reasoning levels for dated snapshots (`gpt-5.4-YYYY-MM-DD` -> `gpt-5.4`) instead of silently downgrading to `32k` + `no reasoning`; embed static `USD/1M` (`input`, `output`, `cached_input`) pricing metadata for `/cost`; default `openai` API-key setup to `Protocol::Responses` while preserving `ChatCompletions` for third-party gateways.
6. **`max_output_tokens >= 16` Floor & Graceful Effort Clamping**: Clamp explicit `max_output_tokens` to `>= 16` on `OpenAiWireApi::Responses` (omitting on `Dialect::Codex`), and clamp unsupported reasoning levels smoothly (`minimal -> low` on Codex, `xhigh -> high` on `gpt-5`/`o3`) when switching models mid-session.
7. **Codex Usage-Limit Parsing & `opencode` `OC-007/010/012` Hardening**: Parse ChatGPT `usage_limit_reached`/`usage_not_included` JSON (`plan_type`, `resets_at`) into crisp non-retried messages; classify HTTP `429`/`500`/`502`/`503`/`504`/`529` and zero-delta in-stream `overloaded_error`/`server_error`/`rate_limit_exceeded` as retryable `BackendError::StreamTransient` with `Retry-After` + jittered backoff; split `HeaderTimeout` (retryable) from mid-body `ResponseStreamError`; strip unpaired surrogates, repair post-tool empty assistant turns (`ZE-210`) for Gemini/Anthropic, lower custom JSON Schemas, replace `google.rs:452` `to_vec().len()` with `ByteCountWriter`, and walk `touched_file_dir -> cwd` for nested monorepo `AGENTS.md`.
8. **Deterministic Offline GPT-5 / Codex Parity Gate (`tests/gpt_responses_parity.rs`)**: Mock HTTP/SSE suite proving `openai` Responses + `openai-codex` OAuth request/header/SSE parity, multi-turn `encrypted_content` replay + cross-model stripping, `response.done`, tool-result `input_image` via `SpilledBlob`, `prompt_cache_key` 64-char clamp, dated-snapshot inheritance, `usage_limit_reached`, and `StreamTransient` retry with zero live API calls.

### 4.2 Unified Live v2 Subagent Pipe Supervisor, Inter-Session Mail & Production Bug Closures (`ZPP-012`, `ZPT-013`)
1. **Thin Subagent Supervision & `BlobRef`-Aware Peer Session Mail (`ZPP-012`)**:
   - Thin `src/synergy/subagent.rs` (`~160` LOC, `#![forbid(unsafe_code)]`, wrapping `HeadlessAgentBridge` v1 `AgentPreviewSnapshot` + full `Option<ApprovalRequest>` + `spawn_order`); fix `src/synergy/bridge.rs` to emit `"schema_version": 2` and `digest`, and add optional `digest`/`message` verification on `Command::Approve` in `src/protocol.rs` & `src/headless/`.
   - Upgrade `src/dag.rs::SpawnedWorker` to `.process_group(0)` + `Stdio::piped()` stdout reader thread teeing LF-JSONL to `.zenpi/workers/<node>.log` with a lazy **`2 MiB`/worker (`8 MiB` host aggregate) hot comm ring**, emitting `"schema_version": 2` + monotonic `"id"` on stdin, parsing real headless v2 frames (`text_delta`, `reasoning_delta`, `tool_call`, `tool_result`, `approval_request` deserializing full `ApprovalRequest` + `req.digest()`, `usage`, `completed`, `error`, `failed`, `response`), inheriting parent `--tools`/deny scope (`OC-002`), and exposing `approve_worker`, `cancel_worker`, and `shutdown_all_workers(grace)` (called by RAII `SubagentShutdownGuard`).
   - Bind `session_path`/`session_id`/`default_dag_node` on `ToolContext` in **both** `Agent::set_tools` and `Agent::replace_session_with_commit`; register side-effect-split `session_mail_read` (`ReadOnly`: bounded `<= 256` same-`cwd` `list_sessions` | `inbox`, auto-resolving `BlobRef` summaries/paths) and `session_mail_send` (`WorkspaceWrite`: `send` | `reply` with correlated `in_reply_to`, auto-spilling `> 64 KiB` payloads into `MediaBlobStore` as `BlobRef`); add optional atomic multi-hunk `edits?: [{old, new}]` + closest-line mismatch hint on `edit_file` (**reject** `apply_patch` V4A DSL); expose host-routed `slash::agent_control` (`/agent`, alias `/subagents` — preserving `/agents` for `SESSION_ALIASES`), `slash::mail_control` (`/mail`), `/cost`, and `/rewind`.
2. **Production Bug Closures in `--mode tui` (`ZPT-013`)**:
   - **B1 + B2**: On deleted-workspace checkpoint restore failure, atomically fallback to `cwd` **and** reopen/rebind `SessionStore` + `Agent::set_tools` via `replace_session_with_commit` with a visible notice.
   - **Sequential Approval Auto-Focus**: Track `dismissed_request_id` so every new head `request_id` auto-focuses immediately.
   - **Live Dashboard Bridge**: Wire real `SubagentSupervisor` / `HeadlessAgentBridge` into `src/tui/loop_ops.rs:501` (replacing `None`).

---

## 5. Pillar D — TUI Visual Craft & Anti-Slop Overhaul (`ZPT-011`, `ZPT-012`, `ZPT-013`)

Applied under `frontend-antislop` `tool-dense` discipline (**`K0 = 0%`**, **`K3+K2 >= 92%`**) across **BOTH `--solo` AND `--mode tui`**:

1. **Theme-Native `src/render.rs` + Delete `retint_spans` (`ZPT-011`, `ZPT-013`)**:
   - Define `Copy` `RenderStyleSheet` inside `src/render.rs` (zero `tui` import) built by `TuiTheme::render_style_sheet(&self, unicode)` in `src/tui/theme.rs`.
   - Zero hardcoded ANSI 8-color `Color::*` literals in the themed path; Unicode `▎ ` quote/code bars, `─` hairlines, `•`/`◦` bullets, H1/H2/H3 tiered contrast, `surface0` pill tint for inline `` `code` `` and fenced code blocks, zero-dep `+`/`-`/`@@` unified-diff coloring + lightweight lexical keyword/string/comment tinting (Rust/TS/JS/Python/Shell/JSON/TOML), and CJK-aware GFM pipe tables (`─`/`│`/`┼`).
2. **Pure Main-Screen `zenpi --solo` (`ZPT-011`, `ZPT-012`)**:
   - `InlineTerminal` (`src/tui/inline_term.rs`, `DECSTBM` + Reverse Index + CSI `?2026h/l` + OSC 133 `A/B/C` + unbroken-URL wrap + `TestInlineBackend`) + `MarkdownStreamCollector` (`src/tui/stream_commit.rs` over `render_markdown_with_theme`).
   - `src/tui/solo/{mod,view,runtime}.rs` (`<= 1,350` LOC, max `<= 900` LOC, **0 forbidden workbench imports**, **0 alt-screen/mouse-capture escapes** even across `Ctrl-G` & panic): reuses `ComposerState` (`BusyState::with_hint("esc")` in top hairline = `0` vertical jitter), `ApprovalInspectorState` (full `ApprovalItem::from_request`, reserving `>= 10` rows), `PaletteState` (reserving `items + 2` rows), `TuiTheme(native_canvas=true)`, and `crate::external_editor`.
   - **0-row agent strip when single-agent** (`threads == 1 && unread_mail == 0`); Row 1 compact dim footer `~/cwd (branch*) · ↑in ↓out Rcache $cost ctx% · model • effort`; Row 2 conditional `[main] · worker-1 ◐ · !1 | mail: N`; `Alt+←/→` (`Alt+b/f`) & `/agent` thread switching; `Esc Esc` / `/rewind` turn-tree picker; `/cost` & `/trajectory` scrollback cards; 1-stat/s `<session>.jsonl.mailbox` unread poll.
3. **`K0 = 0%` Purge Across `--mode tui` (`ZPT-013`)**:
   - **Zero raw JSON dumps in chat**: eliminate all 12+ `push_view_json` calls in `src/tui/slash.rs`, replacing with concise 1–6 line human summaries from `src/slash/format.rs`.
   - **Approvals**: lead bold header with `K3` action + target (`Write · src/main.rs (+14 -3)` / `Run · cargo test`); move `id`/`turn`/`call`/`sha` into `K1` (`v` details); keep `STALE PREVIEW` red warning prominent.
   - **Chrome, Sessions, Dashboard, Transcript**: quiet lowercase mode pill (`freeform` / `project` / `agents`) + live git branch/dirty indicator; relative timestamps (`4m ago`) + first-prompt title in `Sessions`; single clean `↻ cycle` glyph in DAG; compact inline `› ` user prompts (removing standalone `"You"`/`"Agent"` header rows, `+30%` content density) and quiet `▸ Thought (14 lines)` folding.

---

## 6. `b3ehive v3.3` Wave DAG (`11` Items: `ZPM-009`, `ZPP-009..013`, `ZPO-005`, `ZPT-011..013`, `ZPM-010`)

```mermaid
flowchart TD
    ZPM007["zpm#ZPM-007 [x]"] --> ZPM009["zpm#ZPM-009 [ ] L0\nFreeze v5 Full Refactor Canon"]
    ZPM009 --> ZPP009["zpp#ZPP-009 [ ] L2\nPrune Dead Code, Narrow lib.rs,\nRemoteWorkspaceSpec & Test Reloc"]
    ZPP008["zpp#ZPP-008 [x]"] --> ZPP009

    ZPP009 --> ZPP010["zpp#ZPP-010 [ ] L2\n3-Tier Memory, SessionStore 1-Pass,\n32 MiB Mailbox & MediaBlobStore Offload"]
    ZPP010 --> ZPP011["zpp#ZPP-011 [ ] L2\nIn-Place Monolith Split, 4 MiB Lazy\nAsync Buffers & BlobRef Materialize"]
    ZPP010 --> ZPP013["zpp#ZPP-013 [ ] L2\npi-Parity GPT/OpenAI/Codex Responses,\nStatic ModelRegistry & OC Hardening"]
    ZPP011 --> ZPP012["zpp#ZPP-012 [ ] L2\nLive v2 Subagent Pipe (8 MiB Ring) +\nBlobRef session_mail + edit_file"]
    ZPP013 --> ZPP012

    ZPM009 --> ZPO005["zpo#ZPO-005 [ ] L3\nSlim src/ssh/ & Relocate Tests\n(Preserve 100% Recovery)"]
    ZPP009 --> ZPO005
    ZPO004["zpo#ZPO-004 [x]"] --> ZPO005

    ZPM009 --> ZPT011["zpt#ZPT-011 [ ] L3\nTheme-Native render.rs (Diff/Table)\n+ ScreenMode Guard + DECSTBM Inline"]
    ZPP009 --> ZPT011
    ZPT010["zpt#ZPT-010 [x]"] --> ZPT011

    ZPM009 --> ZPT012["zpt#ZPT-012 [ ] L3\nZero-Workbench --solo Shell +\n1-to-Many Switcher, /rewind & Mail"]
    ZPP012 --> ZPT012
    ZPT011 --> ZPT012

    ZPP012 --> ZPT013["zpt#ZPT-013 [ ] L3\n--mode tui Anti-Slop (K0=0%), B1/B2,\nLive Bridge & Double-Storage Delete"]
    ZPT012 --> ZPT013

    ZPM008["zpm#ZPM-008 [x]"] --> ZPM010["zpm#ZPM-010 [ ] L4\nWire --solo CLI/Config, Delete Legacy\nMods, Deps 19->17 & Full Perf/GPT Gate"]
    ZPM009 --> ZPM010
    ZPP012 --> ZPM010
    ZPO005 --> ZPM010
    ZPT013 --> ZPM010
```

**Parallel Execution Tracks After `ZPP-009`**:
1. **Storage / Memory / Blob Offload Foundation**: `ZPP-010` -> fans out in parallel into **`ZPP-011`** (monolith split + lazy own-session buffers) AND **`ZPP-013`** (`pi`-parity GPT/OpenAI/Codex & `opencode` provider hardening) -> converges at `ZPP-012` (subagent pipe + `BlobRef` mail + `/agent`/`/mail`/`/cost`/`/rewind`).
2. **SSH Slimming Track (runs in parallel with `ZPP-010..013` & `ZPT-011..013`)**: `ZPO-005`.
3. **Render + Inline Terminal Track (runs in parallel with `ZPP-010..013` & `ZPO-005`)**: `ZPT-011` -> joins `ZPP-012` -> `ZPT-012` -> `ZPT-013`.
4. **Master Closure**: `ZPM-010` (deletes `folder_source.rs`/`directory_picker.rs`, drops `httpdate`/optionalizes `rustls`, removes `Zone`/`ZoneModels`, wires `--solo` CLI + `default_mode`, proves all perf/tiered-memory/multimodal-offload/GPT-parity/anti-slop/dual-repo gates).
