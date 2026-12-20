# 1:1 Forensic Learn & Deduplication Audit — JerryLookupU ("林哥") 4 Open PRs vs `zenpi v0.3.0` (`main` @ `cf16cae1`)

**Audit Date**: 2026-12-20  
**Target Baseline**: `main` @ `cf16cae1` (`zenpi v0.3.0`, modular `herdr x zenterm` v4 TUI after `-27k LOC` Occam's Razor & deletion of `23k` `src/tui.rs` monolith)  
**Audited Refs**:
- **PR #14**: `origin/pr-14` (`db483779`, merge-base `e71f9684`)
- **PR #16**: `origin/pr-16` (`88d72ea3`, merge-base `e424b59f`)
- **PR #17**: `origin/pr-17` (`d8d13d75`, merge-base `e424b59f`)
- **PR #19**: `origin/pr-19` (`3808c713`, merge-base `e424b59f`, reconciled base `1cb3f669` via merge `dd22b8b1`)

**Companion Manifest**: [source_manifest.tsv](file:///Users/wangweiyang/GitHub/zenpi/Docs/learn/linge-prs/source_manifest.tsv) (71 commit-file rows across all 13 unique/effective commits of PRs #14, #16, #17, #19: 18 `KEEP_VERBATIM`, 20 `PORT_ADAPT`, 33 `DEDUPLICATE_DROP`).

---

## Executive Summary of Critical Forensic Discoveries

Before applying a single hunk, six high-impact forensic discoveries change how these 4 PRs must be integrated into `zenpi v0.3.0`:

1. **Hidden Evil-Merge Fix in PR #19 (`dd22b8b1` — `src/context.rs` +14/-1)**: Standard `git log --no-merges` hides a critical fix embedded directly inside merge commit `dd22b8b1` (`Merge origin/main into feature/trajectory-integration`). Without subtracting `"request"` bookkeeping bytes in `context::estimate_tokens()`, persisting per-request trajectory metadata shifts compaction thresholds and breaks `headless_wal_compaction`.
2. **PR #17 (`d8d13d75`) Is Mostly Superseded — Blind Merge Would REGRESS `main`!** `main` already landed `be715e7a` (`ZE-201`/`ZE-202`), which raised `MAX_COMMAND_TIMEOUT_MS` to `86_400_000` (24 h) and adopted pi's optional-no-default `timeout_ms` semantics. Applying PR #17 verbatim would **downgrade** the ceiling from 24 h to 10 min (`600_000`) and re-introduce a 30 s default. **However**, PR #17 exposes a real leftover bug in `main`: `BlueprintGate::compile()` at `src/tools.rs:201` still hardcodes `1..=120_000` instead of `MAX_COMMAND_TIMEOUT_MS` (and `RunCommandTool::definition()` at `src/tools.rs:3568` hardcodes literal `86400000`).
3. **PR #16 (`88d72ea3`) Fixes a Real Live Wire-Validation Bug in `main`**: `OutputProgress::canonical_kind()` (`src/tool_output.rs:344-347`) still passes raw ANSI escapes (`\x1b[32m`), NUL (`\0`), BEL (`\x07`), and C1 CSI (`\u{9b}`) into `ViewBlock::ToolStatus { output }`, violating `ViewEvent::validate()`. PR #16's 5-line fix + tests are 100% clean and zero-overlap.
4. **PR #19 `Usage` Overlap with `main` (`ZE-225`)**: `main` already has `Usage.cache_read_tokens` and `Usage.cache_write_tokens` (`src/backend.rs:478-482`) plus Anthropic/Google population, **but lacks**: `Usage.reasoning_tokens`, `Usage::new`/`reports_cache`, DeepSeek (`prompt_cache_hit_tokens`) & Anthropic-proxy (`cache_read_input_tokens`/`cache_creation_input_tokens`) spellings in `src/protocols/mod.rs:749-761`, and `ViewEventKind::Usage` breakdown propagation in `src/view_model.rs:804,1206` & `src/tui/app.rs:908`.
5. **Critical Security Regressions If PR #19's Approval Commits (`fe501273`, `6011341e`) Are Ported Blindly**:
   - **Missing `stale_preview` hard-disable**: PR #19 `6011341e` allows digit `'1'`/`'2'` or `Enter` to approve immediately without checking `stale_preview` or `preview_digest`. In v4 `src/tui/approvals.rs` (`ZPT-007`), `stale_preview == true` MUST hard-disable `ApproveOnce`/`ApproveRemember`.
   - **Removed 2-step `ConfirmRemember` (`ZPT-007`)**: PR #19 `6011341e` removed `ApprovalStage::ConfirmRemember`, letting a single digit `'2'` permanently approve a tool. Porting the Claude Code numbered choice list (`1/2/3`) into v4 `approvals.rs` MUST preserve `stale_preview` enforcement and keep `ConfirmRemember` on permanent grant (or require explicit contract sign-off).
6. **Real Live UX Bugs in v4 `main` Exposed by PR #14 & PR #19**:
   - `src/tui/app.rs:1101-1126` (`set_busy`/`tick`) still overwrites the composer with `BusyState::thinking(secs)` even while an approval is pending (`!self.approvals.queue().is_empty()`).
   - `src/tui/keys.rs:682` (`finish_composer_submission`) still submits bare `y`/`yes`/`n`/`no` as LLM steering messages when an approval modal was dismissed with `Esc`.
   - `src/tui/host.rs:1155-1159` (`NewSessionControl::poll`) still fails `/new` hard on `"pending input"` without offering the discard-and-retry choice (`3808c713`).
   - `src/tui/shell.rs` never renders `state.status()` (a subtle v4 regression of PR #14 `6d22c349`'s footer status feedback fix — ~40+ `set_status(...)` calls are silently stored without rendering).
   - `src/dag.rs:692` (`to_agent_graph_snapshot`) lacks PR #19's `4 MiB` `max_bytes` UI-thread guard, and `src/tui/terminal.rs` does not yet poll `.zenpi/dag.json` into v4's `Dashboard` (`set_agent_graph`).

---

## 1. Per-PR Forensic Inventory (`what / how / why`)

### 1.1 PR #14 (`origin/pr-14` @ `db483779`, merge-base `e71f9684`)

- **Historical Context**: Contains 29 non-merge commits vs `e71f9684`, of which **28 commits are already merged into `main`** (verified via `git log --no-merges --right-only --cherry-mark main...origin/pr-14` returning `=` for all 28: `8d34c02d`, `4e221122`, `08ab716a`, `12c5f9a1`, `48bfe9d2`, `199c1541`, `a4a1a317`, `96963c5b`, `06b44b24`, `fe59131f`, `11e34923`, `fd22dbbc`, `39e899b8`, `9ead2fb0`, `dc8a8168`, `6723eea9`, `6d22c349`, `90e5d2b2`, `203d28f0`, `ed68cd44`, `c98b748e`, `bd4089f8`, `1141629e`, `7bd48e2b`, `b6f055d0`, `a2ba8f70`, `aa70fe8b`, `61e0d7c6`).
- **Unique Unmerged Commit (`+ 56e8da2c`)**:
  - **What**: `docs: verify the approval-view slash escape; record why multi-request navigation cannot be built` — `Docs/Zenpi_TUI_Manual_Test_Checklist.md` (`+26/-2`).
  - **How**: Updates Round 6 manual tmux verification notes at `180x50` confirming `/` escapes from legacy approval view to prompt (`unfocus` without `retire`), and documents why single-owner turns cannot construct 2 simultaneous pending approvals (tool calls execute serially; requires two concurrent project owners / `W3b`).
  - **Why**: Close out manual test checklist rows from the legacy `src/tui.rs` TUI era.

#### Post-v4 Parity & Regression Verification of PR #14's 28 Already-Merged Commits on `main` (`cf16cae1`)

| PR #14 Area | Orig Commit(s) | Status on v0.3.0 `main` (`cf16cae1`) | Evidence |
|---|---|---|---|
| PA07/PA08/PA09/PA11/PA13 Auth & Headless Connection Control | `8d34c02d`, `4e221122`, `08ab716a`, `12c5f9a1`, `a4a1a317`, `96963c5b` | **INTACT** | `src/auth/{mod,store}.rs`, `src/config.rs`, `src/providers/connection.rs`, `src/headless.rs`, `src/protocol.rs`, `Docs/Zenpi_Provider_Auth_Debugging.md` |
| PA10 First-run Login Bootstrap (partial) | `06b44b24` | **INTACT (still partial)** | `src/tui/bootstrap.rs` wired from `src/core.rs:8544-8553`. Unfinished per author (`Docs/Zenpi_Provider_Auth_Implementation.md:557-559`): in-session `/auth`, `/login`, `/profile` slash routes & background OAuth flow still unimplemented. |
| PA12 Ordered Content Refs (partial) | `199c1541` | **INTACT (still partial)** | `src/protocols/content.rs`, `tests/provider_multimodal.rs`. |
| DeepSeek Registry Tool Admission | `ed68cd44` | **INTACT** | `src/providers/registry.rs:313-346` (`deepseek-flash`, `deepseek-reasoner`), `src/providers/deepseek.rs`. |
| Adopt Drifted Model Metadata | `a2ba8f70` | **INTACT** | `src/core.rs:341, 2058-2094, 6791` (`drifted`, `record_selection_adoption`). |
| Owner Pool Restore-Failure Resilience | `aa70fe8b` | **INTACT** | `src/project_workspace.rs:1520-1525` (`restore_checkpoint` preserves CAS baseline on publish error). |
| Arch Owner & `/new` Arch Reset | `aa70fe8b`, `61e0d7c6` | **INTENTIONALLY REMOVED IN V4** | `arch_owners` and `PaneId::Arch` deleted in v4 Occam's Razor (`41345a5d`). Minor stale doc comment remains at `src/project_workspace.rs:467` mentioning "Arch owners". |
| Approval Coordination, `authorization_decided`, `approval_consumed`, `--auto` Scope | `6d22c349` | **INTACT (core)** | `src/approval.rs`, `src/core.rs:5857, 5988`, `src/project_workspace.rs` (`auto_approve`). |
| TUI Status Feedback (`set_status` visible) | `6d22c349` | **REGRESSED IN V4!** | `state.status` is updated ~40+ times (`src/tui/app.rs:1094`) and saved per-project (`app_workspace.rs:823,856`), but `render_live_shell_to_buffer` (`src/tui/shell.rs`) never displays `state.status()` anywhere! |
| Keyboard Shortcut Isolation & Project Switch Focus | `203d28f0`, `39e899b8` | **SUPERSEDED BY V4** | Replaced cleanly by `FocusContext` + explicit `Ctrl-B`/`F6` `Navigate` mode in `src/tui/keys.rs`. |

---

### 1.2 PR #16 (`origin/pr-16` @ `88d72ea3`, merge-base `e424b59f`)

- **Unique Commit (`88d72ea3`)**: `fix(headless): sanitize controls in canonical tool progress`
- **Changed Files**: `src/tool_output.rs` (`+5/-0`), `tests/stage1_tool_output.rs` (`+58/-6`).
- **What & How**:
  - In `OutputProgress::canonical_kind(&self)` (`src/tool_output.rs:344-352`), applies `.replace(|c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t'), "?")` to the formatted canonical output string before bounding to `MAX_VIEW_TEXT_BYTES`.
  - Raw `OutputSnapshot.text`, raw artifact files on disk, and artifact SHA-256 digests remain untouched and bit-exact.
  - Adds unit test `canonical_progress_sanitizes_controls_without_changing_raw_output` covering ANSI CSI (`\x1b[32m`), NUL (`\0`), BEL (`\x07`), BS (`\x08`), DEL (`\x7f`), C1 CSI (`\u{9b}`), while preserving `\r\n\t` and UTF-8 CJK (`\u{4f60}`), and upgrades `async_jsonl_delivers_canonical_output_before_shell_exit` to send ANSI+NUL+BEL on stdout/stderr and call `view.validate().unwrap()` on every `tool_progress` event.
- **Why**: `ViewEvent::validate()` (`src/view_model.rs`) fails closed on terminal control characters in canonical blocks. Without this fix, any shell command printing colored output (`ls --color`, `cargo`, `pytest`) emits invalid `ViewEvent` payloads on the headless JSONL stream.
- **Verification vs `main`**: Confirmed STILL MISSING at `src/tool_output.rs:344-347`. `tests/stage1_tool_output.rs:1290-1350` matches the PR context cleanly.

---

### 1.3 PR #17 (`origin/pr-17` @ `d8d13d75`, merge-base `e424b59f`)

- **Unique Commit (`d8d13d75`)**: `feat(tools): allow explicit command budgets up to ten minutes`
- **Changed Files**: `src/tools.rs` (`+7/-3`), `README.md` (`+17/-0`), `tests/tools.rs` (`+84/-2`), `tests/stage1_tool_output.rs` (`+2/-1`).
- **What & How**:
  - Added `pub const MAX_COMMAND_TIMEOUT_MS: u64 = 600_000;` (10 min), keeping `DEFAULT_COMMAND_TIMEOUT_MS = 30_000`.
  - Raised `BlueprintGate::compile()` cap on `policy.max_command_timeout_ms` from `120_000` to `MAX_COMMAND_TIMEOUT_MS`.
  - Raised `RunCommandTool::run_supervised` and JSON schema `timeout_ms.maximum` from `120_000` to `MAX_COMMAND_TIMEOUT_MS`, adding schema description.
  - Documented `timeout_ms` and same-directory atomic replacement temp files (`.<filename>.zenpi-<pid>-<counter>`) for OS sandboxes in `README.md`.
  - Added tests: `command_timeout_accepts_long_validations_but_remains_bounded`, ignored 121 s real test `command_can_run_beyond_two_minutes`, `longer_host_ceiling_does_not_override_worker_timeout_budget`, and `BlueprintGate::compile` upper-bound rejection test.
- **Why**: Long builds (`cargo test`, `pnpm typecheck`) exceed 2 minutes.
- **Verification vs `main` (CRITICAL FINDING)**:
  - `main` already merged `be715e7a` (`ZE-201, ZE-202`), which set `pub const MAX_COMMAND_TIMEOUT_MS: u64 = 86_400_000;` (24 hours) at `src/tools.rs:61`, removed `DEFAULT_COMMAND_TIMEOUT_MS` entirely (pi semantics: `timeout_ms` is optional with no default on non-gated calls at `src/tools.rs:2899-2917`), and set schema maximum to `86400000` (`src/tools.rs:3568`).
  - **HOWEVER**, `be715e7a` FORGOT `BlueprintGate::compile()` at `src/tools.rs:201`:
    ```rust
    || !(1..=120_000).contains(&policy.max_command_timeout_ms)
    ```
    Blueprint workers are still artificially capped at 2 minutes (`120_000`), even though Blueprint leases allow 24 h (`src/tools.rs:196`) and `MAX_COMMAND_TIMEOUT_MS` is 24 h (`86_400_000`)!
  - Also `tests/stage1_tool_output.rs`'s `real_http_model_command_sends_capture_reference_in_next_request` was changed by `ZE-213` (plain model-facing tool result text — no JSON envelope in `message["content"]`), so PR #17's 2-line hunk on `tests/stage1_tool_output.rs` is obsolete.
  - PR #17's `README.md` sandbox note about `.<filename>.zenpi-<pid>-<counter>` is still missing from `main`'s `README.md` and is valuable documentation.

---

### 1.4 PR #19 (`origin/pr-19` @ `3808c713`, 9 unique non-merge commits + 1 critical merge commit `dd22b8b1`)

Exact total delta against reconciled `main` ancestor equivalent `1cb3f669` (`git diff --numstat 1cb3f669..3808c713`): **37 files** (+5,187 / -212).

#### Commit 1 & 2: `f34b2c66` + `b7b1fba5` — Design Docs & Root `BLUEPRINT.md`
- **Files**: `BLUEPRINT.md` (`+202`), `Docs/learn/ui-trajectory/{DESIGN_FINALIZED,INTERACTION_DESIGN,LEARNING_REPORT,PHASE_1-3_COMPLETE,architecture_overview,core_design_extraction}.md`, `source_files.txt`, `source_manifest.tsv` (~2,191 lines).
- **What & Why**: Learning notes from `deepseek-harness/packages/client/ui-trajectory` (31 TypeScript files) and early planning docs that originally proposed a `blessed`/TypeScript TUI rewrite before switching to Rust/ratatui.
- **Assessment**: Root `BLUEPRINT.md` directly conflicts with Zenpi's canonical `blueprints/` directory (`00_Zenpi_Master_Blueprint.md` etc.) and still contains stale `blessed` Phase 4–9 checklists. `Docs/learn/ui-trajectory/IMPLEMENTATION.md` describes legacy `src/tui.rs` / `Gantt` / `Arch` panes deleted in v4.

#### Commit 3 + Hidden Merge Commit: `68c672b9` + `dd22b8b1` — Trajectory Data Model, KV-Cache Verification, `Usage` Extensions, Headless `/trajectory`, and TUI Viewer
- **Core Data Capture & Wire Contracts**:
  1. **`src/backend.rs`** (`+25` reconciled in `dd22b8b1`): Extends `Usage` (which already has `cache_read_tokens` and `cache_write_tokens` on `main`) with `reasoning_tokens: u64` (`#[serde(default, skip_serializing_if = "is_zero")]`), `Usage::new(input, output, total)`, and `Usage::reports_cache(&self) -> bool`. Zero counters are omitted on wire/journal, keeping backward compatibility with old journals and headless JSONL.
  2. **`src/protocols/{mod,anthropic,google}.rs`** (`+69/-12`, `+1`, `+1` reconciled in `dd22b8b1`):
     - `anthropic.rs:841`: sets `reasoning_tokens: 0` (already populates `cache_read_tokens = self.usage[2]`, `cache_write_tokens = self.usage[3]`).
     - `google.rs:613`: populates `reasoning_tokens: thoughts` (already tracks `self.thoughts`!).
     - `mod.rs:745`: replaces narrow `prompt_tokens_details`/`input_tokens_details` lookup with multi-path `counter(...)` supporting:
       - `cache_read_tokens`: `prompt_tokens_details.cached_tokens` (OpenAI Chat), `input_tokens_details.cached_tokens` (OpenAI Responses), `prompt_cache_hit_tokens` (DeepSeek), `cache_read_input_tokens` (Anthropic-compatible proxies), clamped `.min(input)`.
       - `cache_write_tokens`: `cache_creation_input_tokens`.
       - `reasoning_tokens`: `completion_tokens_details.reasoning_tokens`, `output_tokens_details.reasoning_tokens`, clamped `.min(output)`.
     - Adds `usage_tests::cache_and_reasoning_breakdowns_are_read_for_each_wire_spelling`.
  3. **`src/trajectory.rs`** (`+904`, zero UI dependencies):
     - `REQUEST_METADATA_KEY = "request"`.
     - `RequestFingerprint { instructions: String, tools: String, chain: Vec<[u8; 32]> }`: SHA-256 digests of system `instructions` (first 6 bytes hex), `ToolDefinition` JSON array `[name, description, input_schema]` (first 6 bytes hex), and chained SHA-256 over `prepared.turns` (`previous || role || 0 || content || 0 || wire_metadata`). Computes `shared_turns(&self, previous)` by prefix zip.
     - `RequestTiming { started_ms, first_token_ms, completed_ms }` & `RequestRecord` (`duration_ms()`, `ttft_ms()`, `throughput(output_tokens)`).
     - `Trajectory::from_turns(history: &[Turn], active_root: Option<&str>)`: Groups records into `TurnGroup`s by `parent_id`, classifies `RecordKind::{User, Steer, Assistant, ToolCall, ToolResult, System}`, flags unfinished turns as `InProgress` (if `active_root`) or `Error`, computes `TrajectoryStats` (`requests`, token sums, `cache_hit_ratio()`, `avg_ttft_ms`, `warnings`, `misses`), supports case-insensitive `search(&str)`, `cache_issues()`, and `summary_json()` for headless `/trajectory`.
     - **KV-Cache Verdict Engine (`cache_verdict`)**:
       - `Warn` (`⚠`): `instructions_digest` changed, `tools_digest` changed, or `shared_turns < previous_context_turns` (without intervening compaction).
       - `Info` (`ℹ`): `shared_turns < previous_context_turns` immediately after a `RecordKind::System` (compaction) record.
       - `Miss` (`✗`): prefix stable, provider reports cache counters somewhere in trajectory (`provider_caches`), previous request's `input_tokens + output_tokens >= 1024`, and `cache_read_tokens < 0.5 * min(reusable, input_tokens)`.
       - `Ok` (`⚡n%`): prefix stable and cache read ratio healthy (or first request / provider reports no cache counters).
  4. **`src/core.rs`** (`+68/-12` reconciled in `dd22b8b1`):
     - Adds `last_request_fingerprint: Option<(String, RequestFingerprint)>` (keyed by `session_id` so switching/resetting sessions resets comparison) and `pending_request_metadata: Option<Value>` on `Agent`.
     - Tracks `total_usage.reasoning_tokens += usage.reasoning_tokens` during compaction summaries (`core.rs:3357`).
     - In `complete_with_tools`: computes `RequestFingerprint::new(&instructions, &definitions, &prepared.turns)` before send, captures `started_ms`, captures `first_token_ms` on first `TextDelta | ReasoningDelta | ToolCallDelta`, records `completed_ms`, merges `"request"` (+ `"usage"`) onto `assistant-input-boundary` and `assistant-tool-call` turns, or stashes in `pending_request_metadata` for `record_assistant_turn` (`core.rs:4936`). Only updates `last_request_fingerprint` when `completion.is_ok()`.
  5. **`src/context.rs`** (`+14/-1` **HIDDEN IN MERGE COMMIT `dd22b8b1`!**):
     - Subtracts `size(request) + REQUEST_METADATA_KEY.len() + 4` from `turn.metadata` byte count inside `estimate_tokens(turns)` so local `"request"` bookkeeping never skews compaction thresholds.
  6. **`src/view_model.rs`** (`+13`): Adds `cache_read_tokens`, `cache_write_tokens`, `reasoning_tokens` (all `skip_serializing_if = "is_zero_u64"`) to `ViewEventKind::Usage` and maps from `ProviderEvent::Usage`.
  7. **`src/slash.rs`** (`+11`), **`src/headless.rs`** (`+16`), **`src/lib.rs`** (`+1`): Adds `SlashCommand::Trajectory` (`/trajectory`, `SlashRoute::Local`) and headless JSON summary handler (returns `agent_busy` if agent is locked).
  8. **`src/tui/trajectory.rs`** (`+1,339` in `68c672b9`, `+47/-37` in `94173a60` -> 1,349 LOC total):
     - Three-level full-screen/inset modal viewer (`TrajectoryLevel::{Agents, Records, Inspector}`):
       - **L1 Agents**: master + workers table (`Agent`, `Status`, `Turns`, `Reqs`, `Tokens`, `Cache`, `KV`, `Duration`, shared `Timeline` bar), `R` reload worker journal, `Enter`/`l` drill down.
       - **L2 Records**: turn-grouped virtualized list (`Space` fold/unfold turn, `/` search + `n`/`N` match jump, `c` jump next KV issue, tail auto-follow on live `sync_master`, bottom stats bar).
       - **L3 Inspector**: `Tab`/`Shift-Tab` across `Content` / `Metrics` / `Raw` tabs, `←`/`→` prev/next record, `y` copy section via `TuiAction::Copy`.
       - Global viewer keys: `1`/`a`, `2`, `3`, `Esc` up one level (or close from L1), `q`/`Ctrl-C` close (re-emitting `Interrupt` if busy), `?` help overlay, mouse wheel scroll.
  9. **`tests/tui_trajectory.rs`** (`+412` final): Tests projection grouping, KV verdicts (miss, instructions change, rewritten turn, compaction info), unfinished turns, core persistence + `estimate_tokens` invariance, TUI keyboard walkthrough (`Alt-T`, L2->L3->L2->L1->close, search, fold, `c` jump, `/trajectory` live refresh).

#### Commit 4: `94173a60` — Multi-Agent DAG View in Gantt Pane + Approval Prompt Fixes
- **Changed Files**: `src/dag.rs` (`+51`), `src/tui/agents.rs` (`+591`), `src/tui/trajectory.rs` (`+47/-37`), `src/tui.rs` (`+290/-54`), `tests/tui_agents.rs` (`+189`), `tests/tui_trajectory.rs` (`+1/-1`), `IMPLEMENTATION.md`.
- **What & How**:
  1. **`src/dag.rs` (`+51`)**: Adds `DagSnapshot { nodes: Vec<DagNode>, mailbox: BTreeMap<String, MailboxCounts> }`, `MailboxCounts { unread, claimed, last_ms }`, and `DagStore::snapshot(&self, max_bytes: u64) -> Result<DagSnapshot, String>`. Checks `fs::metadata(&self.path).len() > max_bytes` (returns error instead of parsing >4 MiB on UI thread) before calling `self.read_locked()` (which is actually lock-free `fs::read_to_string`).
  2. **`src/tui/agents.rs` (`+591`)**: Legacy Gantt pane "Agents" section joining master + `.zenpi/dag.json` DFS tree (`├`/`└`) + headless process table (`pid:N` or journal stem match) + `.zenpi/workers/<node>.jsonl` mtime/ctime. Introduces 7 `AgentState` variants (`Running`, `Waiting`, `Idle`, `Open`, `Stale` [worker exited while open!], `Done`, `Failed`), 1-second mtime/size-cached refresh, `MAX_AGENT_ROWS = 64`, `MAX_DAG_STORE_BYTES = 4 MiB`.
  3. **Approval UX fixes in `src/tui.rs`**:
     - `approval_waiting()` prevents spinner/thinking label while blocked on approval; shows `⏸ 等待审批` instead of `思考中`.
     - Bare `y`/`yes` or `n`/`no` typed in prompt while an approval is pending (and unfocused) intercepts submission (when no paste folds) and focuses the approval with Allow/Deny preselected instead of steering the agent.
     - Removes raw `Request: <id>` / `Policy: <digest>` hashes from the chat transcript notice (kept inside the review overlay).

#### Commit 5: `00984ff1` — Left Column Reorder & Idle Gantt Timeline Horizon
- **Changed Files**: `src/layout.rs` (`+5/-3`), `src/tui/agents.rs` (`+59/-4`), `tests/{layout,tui_bentobox,tui_interaction}.rs`.
- **What & Why**:
  - Moved legacy `PaneId::Arch` to top of left column and `PaneId::ProjectConversation` to bottom above prompt (**100% obsolete** in v4).
  - Fixed `section_lines`/`bar` in `agents.rs`: when no agent is active, timeline `horizon` ends at `max(updated_ms).min(now_ms)` instead of `now_ms`, preventing completed timeline bars from collapsing into 1 cell hours after a run (**tiny reusable gem** for Trajectory L1 `timeline_bar`!).

#### Commit 6: `fe501273` — Inline Owner-Routed Approval in Prompt
- **Changed Files**: `src/tui.rs` (`+334/-71`), `tests/{approval_cap,tui_agents,tui_approval_focus,tui_transcript_ux}.rs`, `tools/{tui_composer_smoke,tui_project_workspace_smoke}.py`, `IMPLEMENTATION.md`.
- **What & How**:
  - Added `ApprovalLane::{Discussion, Arch}` and `arch_requests: BTreeSet<String>` keyed by `arch:<project>` in `approvals` map so Arch approvals appear in Arch prompt, Discussion approvals in bottom prompt.
  - Replaced default full-screen approval overlay with an inline prompt form (`expanded: bool`, toggled by `v` or scroll keys; `Esc` from expanded returns to inline form, `Esc` from inline form unfocuses for drafting).
  - Compact diff summary line: `{path} · +{added} −{removed} lines · {before_bytes} → {after_bytes} bytes · v shows the diff`.
  - Per-lane waiting indicators (`approval_waiting_in(lane)`).

#### Commit 7: `6011341e` — Claude Code Style Choice List for Approvals
- **Changed Files**: `src/tui.rs` (`+235/-148`), `tests/{tui_agents,tui_approval_focus}.rs`, `IMPLEMENTATION.md`.
- **What & How**:
  - Replaced `y`/`r`/`n` status hint line with numbered Claude Code choice list:
    ```
    Do you want to proceed?
      1. Yes
      2. Yes, and don't ask again for <tool>   (omitted for BlueprintWorker)
    ❯ 3. No, and tell zenpi what to do differently
    ```
  - Default cursor stays on `Deny` (`3. No`, preserving `ZS1-182` bare-Enter safety).
  - `↑`/`↓` (`k`/`j`) move cursor, `Enter` confirms, digits `1`–`3` pick & confirm immediately, `y`/`r` move highlight, `n` enters optional denial feedback (`RejectMessage`).
  - **Removed `ApprovalStage::ConfirmRemember`** (single-press remember via `2` or `r`+`Enter`).
  - Displays `run_command` shell command text directly (`arguments.get("command")`) instead of raw JSON.
  - Added `compact_choice_lines` fallback (<=2 rows) when full review height is cramped.

#### Commit 8: `6a63959b` — `/new` No Longer Refused by Periodic Resource Snapshot
- **Changed Files**: `src/tui.rs` (`+12/-3`).
- **What & How**: Dropped in-flight `active_resource_job` on `/new` instead of rejecting `/new` with `"active resource job"` during the legacy 5-second resource polling loop.
- **Verification vs `main`**: **100% obsolete in v4** — v4 deleted the 5-second periodic resource snapshot worker (`src/tui/host.rs:4`: *"Zero 5-second CPU/RAM auto-polling"*).

#### Commit 9: `3808c713` — `/new` Offers to Discard Pending Inputs Instead of Failing
- **Changed Files**: `src/tui.rs` (`+232/-14`), `tests/tui_agents.rs` (`+45`).
- **What & How**:
  - In `NewSessionControl::poll`, when `/new` fails with an error containing `"pending input"`, locks `job.owner.try_lock()`, recovers `InputQueue::recover(agent.session(), ...)`, collects `pending_received()` as `Vec<(id, text)>`, and opens inline `NewSessionChoice`:
    ```
    New session · N pending input(s)
    Received but never used by a turn; a new session would drop them:
      • <text>  (<id>)

    Start a new session?
    ❯ 1. Discard them and start a new session
      2. Keep them and cancel /new
    ```
  - Option `1` (`Enter` or `1`) stores `discard_before_new = Some((project, ids))` and emits `TuiAction::Submit("/new")`. Before executing `/new`, the event loop drains `take_discard_before_new(&project)` and cancels each ID via `input_controls.submit(..., InputQueueAction::Cancel { input_id })`. Option `2` / `Esc` / `Ctrl-C` keeps them and logs a system note.
  - Allows inline prompt forms up to `area.height / 2`.
- **Verification vs `main`**: Confirmed **MISSING** in `src/tui/host.rs:1155-1159` and `src/tui/loop_ops.rs:585-608`.

---

## 2. 1:1 Deduplication & Occam's Razor Verdict Table vs `zenpi v0.3.0` (`main` @ `cf16cae1`)

| PR | Commit(s) | Feature / Component | Files | Verdict | Rationale & v4 Integration Target |
|---|---|---|---|---|---|
| #14 | 28 historical commits | PA07–PA13, DeepSeek, drifted model, owner pool restore, approval coord | 40+ files | **DEDUPLICATE / DROP** | Already merged in `main` (verified via `--cherry-mark`). Note v4 regression on `set_status` visibility (`src/tui/shell.rs`) to fix separately. |
| #14 | `56e8da2c` | Legacy TUI manual test checklist Round 6 notes | `Docs/Zenpi_TUI_Manual_Test_Checklist.md` | **DEDUPLICATE / DROP** | Documents legacy deleted `src/tui.rs` (`180x50` approval card); obsolete after v4 `approvals.rs`. |
| #16 | `88d72ea3` | Sanitize control chars in canonical `ToolProgress` | `src/tool_output.rs`, `tests/stage1_tool_output.rs` | **KEEP VERBATIM** | Fixes real live `ViewEvent::validate()` failure on colored/binary shell output while preserving raw artifacts bit-exact. Zero overlap. |
| #17 | `d8d13d75` | `RunCommandTool` 600s cap & 30s default | `src/tools.rs` (RunCommandTool), `tests/stage1_tool_output.rs` | **DEDUPLICATE / DROP** | **Superseded & would REGRESS `main`!** `ZE-201`/`ZE-202` (`be715e7a`) already set `MAX_COMMAND_TIMEOUT_MS = 86_400_000` (24 h) with optional no-default `timeout_ms`. |
| #17 | `d8d13d75` | `BlueprintGate::compile` timeout cap + worker-budget tests + README sandbox note | `src/tools.rs:201,3568`, `tests/tools.rs`, `README.md` | **PORT & ADAPT** | `src/tools.rs:201` still hardcodes `1..=120_000`! Raise to `MAX_COMMAND_TIMEOUT_MS`, replace literal `86400000` at `:3568`, adapt worker-budget tests to `MAX_COMMAND_TIMEOUT_MS`, keep README atomic-write sibling note. |
| #19 | `f34b2c66`, `b7b1fba5` | Root `BLUEPRINT.md` & `Docs/learn/ui-trajectory/*` (`blessed`/legacy docs) | `BLUEPRINT.md`, `Docs/learn/ui-trajectory/*` (9 files) | **DEDUPLICATE / DROP** | Root `BLUEPRINT.md` conflicts with `blueprints/` authority & contains stale TypeScript/`blessed` tasks; `IMPLEMENTATION.md` describes deleted legacy TUI panes. |
| #19 | `68c672b9` + `dd22b8b1` | `Usage.reasoning_tokens` + `Usage::new` + `reports_cache` | `src/backend.rs` | **KEEP VERBATIM** | Reconciled form (`dd22b8b1`): layers cleanly on `main`'s existing `cache_read_tokens`/`cache_write_tokens`. Zero test literal churn (all `main` tests use `..Default::default()`). |
| #19 | `68c672b9` + `dd22b8b1` | Multi-provider cache & reasoning wire spellings (DeepSeek, Anthropic-proxy, OpenAI, Gemini) | `src/protocols/{mod,anthropic,google}.rs` | **KEEP VERBATIM** | Reconciled form (`dd22b8b1`): adds missing DeepSeek `prompt_cache_hit_tokens`, Anthropic proxy spellings, and `reasoning_tokens` across all 4 wire formats + `usage_tests`. |
| #19 | `68c672b9` | UI-independent Trajectory model & KV-cache verdict engine | `src/trajectory.rs`, `src/lib.rs` | **KEEP VERBATIM** | Clean, self-contained 904-LOC pure projection (`RequestFingerprint`, `Trajectory`, `CacheVerdict`, `summary_json`). Recommend hashing `content_refs`/`native_history` in `wire_metadata` as small follow-up hardening. |
| #19 | `68c672b9` + `dd22b8b1` | Per-request TTFT, prefix fingerprint, `request` metadata persistence | `src/core.rs` | **KEEP VERBATIM** | Reconciled form (`dd22b8b1`): cleanly attaches `request` metadata + TTFT on `complete_with_tools` and adds `reasoning_tokens` in compaction sum. Guard `pending_request_metadata = None` at start of `complete_with_tools`. |
| #19 | `dd22b8b1` (**hidden merge fix**) | Exclude `"request"` bookkeeping from `context::estimate_tokens` | `src/context.rs` | **KEEP VERBATIM (MANDATORY)** | Essential invariant: prevents `"request"` metadata from shifting compaction thresholds (`headless_wal_compaction`). |
| #19 | `68c672b9` | Propagate cache/reasoning counters on `ViewEventKind::Usage` | `src/view_model.rs` | **KEEP VERBATIM** | Adds zero-omitted fields to `ViewEventKind::Usage`; also wire into `src/tui/app.rs:908`. |
| #19 | `68c672b9` | `/trajectory` slash command & headless JSON endpoint | `src/slash.rs`, `src/headless.rs` | **KEEP VERBATIM** | Minimal 27 LOC total; exposes machine-readable trajectory stats & KV-cache findings in headless mode. |
| #19 | `68c672b9`, `94173a60` | 3-level Trajectory Viewer TUI (`Alt-T` / `/trajectory`) | `src/tui/trajectory.rs` + v4 wiring (`app,keys,mouse,shell,slash,host.rs`) | **PORT & ADAPT TO V4 MODULAR TUI** | Refactor onto `TuiTheme` (zero hardcoded `Color::*` / `Modifier::REVERSED`), `overlay.rs` (`BlockingModal` + backdrop dim), `cells.rs`, decouple from deleted `agents.rs`, add 4 MiB guard + lazy worker journal load, apply `00984ff1` idle timeline horizon gem. |
| #19 | `94173a60` | Bounded lock-free `DagStore::snapshot(max_bytes)` + mailbox unread/claimed counts | `src/dag.rs` | **PORT & ADAPT** | Add `max_bytes` (4 MiB) guard to `DagStore::snapshot` / `to_agent_graph_snapshot_bounded` and optionally wire mtime/size-cached `.zenpi/dag.json` refresh into v4 `Dashboard` (`src/tui/terminal.rs`) + Trajectory L1! |
| #19 | `94173a60`, `00984ff1` | Legacy Gantt pane `AgentsView` & `src/layout.rs` column reorder | `src/tui/agents.rs`, `src/layout.rs`, `tests/{layout,tui_bentobox,tui_interaction}.rs` | **DEDUPLICATE / DROP** | 100% superseded by v4 `Dashboard` (`dashboard.rs`, 2,000-agent virtualized grid) + Sugiyama `dag.rs` + `drawer.rs` + `rail.rs` + `bento.rs`. Keep only the 5-line idle timeline horizon formula for `tui/trajectory.rs`. |
| #19 | `94173a60`, `fe501273` | Waiting-for-approval busy state + bare `y`/`n` composer intercept + clean transcript notice | `src/tui/{app,composer,keys,terminal}.rs` | **PORT & ADAPT TO V4 MODULAR TUI** | Fixes 2 real live v4 bugs: (1) `BusyState::waiting_approval()` stops thinking spinner while approval waits; (2) bare `y`/`yes`/`n`/`no` in composer opens approval modal with safe preselection (respecting `stale_preview`!) instead of steering the agent. |
| #19 | `fe501273` | `ApprovalLane::Arch` (`arch:<id>` routing & Arch prompt) | `src/tui.rs` (Arch hunks) | **DEDUPLICATE / DROP** | v4 deleted the `Arch` pane and `ProjectOwnerPool::arch_owners`. |
| #19 | `6011341e`, `fe501273` | Claude Code choice list (`1/2/3`), plain shell cmd display, diff `+/-` stats, `v` expand | `src/tui/approvals.rs` | **PORT & ADAPT TO V4 MODULAR TUI (HARDENED)** | Upgrade v4 `ApprovalInspectorState` with numbered choice list, plain `command` extraction, `+N -M lines` diff stats, and compact fallback — **WHILE STRICTLY PRESERVING** `stale_preview` hard-disable, `preview_digest`, `BlueprintWorker` once-only, and 2-step `ConfirmRemember` (`ZPT-007`). |
| #19 | `6a63959b` | Drop periodic `active_resource_job` on `/new` | `src/tui.rs` (+12/-3) | **DEDUPLICATE / DROP** | 100% obsolete: v4 deleted the 5-second periodic resource snapshot worker (`src/tui/host.rs:4`). |
| #19 | `3808c713` | `/new` pending-input discard choice prompt | `src/tui/{app,host,keys,loop_ops,shell}.rs` | **PORT & ADAPT TO V4 MODULAR TUI** | Genuine UX improvement missing in v4 `NewSessionControl::poll`. Refactor onto `TuiTheme` + `overlay.rs` modal/composer card, fix async cancel race if owner is busy (`WouldBlock`), and evaluate fail-closed default (`Keep` vs `Discard`). |

---

## 3. Hidden Gaps, Unfinished Work & Bugs Spotted in the 4 PRs

### 3.1 Security & Safety Invariant Gaps
1. **Missing `stale_preview` guard in PR #19 `6011341e`**:
   - In `6011341e`, pressing digit `'1'`/`'2'` or `Enter` immediately emits `TuiAction::RespondApproval { allow: true, .. }` without checking `stale_preview` or `preview_digest`.
   - Even when `incomplete == true` (owner-truncated preview), digit `'1'` approves immediately without requiring `v` inspection!
   - **Mandatory fix on port**: Keep `ApprovalItem::can_approve()` (`!stale_preview && !preview_digest.is_empty()`) gating EVERY allow hotkey (`1`, `2`, `y`, `a`, `Enter`), and when `stale_preview == true`, render only `1. Refresh stale preview [R]` and `❯ 2. No, deny`.
2. **Removed 2-step `ConfirmRemember` (`ZPT-007`) in PR #19 `6011341e`**:
   - `6011341e` deleted `ApprovalStage::ConfirmRemember`, allowing a single keypress (`'2'`) to install a standing permanent approval grant.
   - **Mandatory fix on port**: Keep `ApprovalStage::ConfirmRemember` in `src/tui/approvals.rs` so selecting option `2` (`Yes, and don't ask again`) transitions to `ConfirmRemember` (one extra `Enter`/`y` commits; `Esc`/`n` returns to `Select`).
3. **Destructive default in PR #19 `3808c713` (`/new` pending inputs)**:
   - `NewSessionChoice` initializes `discard: true` (`❯ 1. Discard them and start a new session`), so a reflexive double-Enter immediately deletes queued user inputs. Consider defaulting to `discard: false` (consistent with `ZS1-182` fail-closed convention) or keeping explicit `1` / `↑+Enter`.
4. **Potential cancel-vs-`/new` race in PR #19 `3808c713`**:
   - `TuiInputControls::submit` (`src/tui/host.rs:574-595`) executes synchronously ONLY when `owner.try_lock()` succeeds. If a background/remote owner lock happens to be held (`WouldBlock`), `submit()` queues asynchronously into `self.pending`, and the immediately following `new_session_plan` + `new_sessions.start` races it and fails again. On port: cancel directly under `owner.try_lock()` and abort `/new` retry with a clear message if `WouldBlock` or any cancel returns `Err`.
   - Also `src/core.rs:6639` emits `"new session blocked by pending input or attachments: {}"` — if both inputs AND attachments exist, discarding only inputs will re-fail on attachments. Inspect/surface both cleanly.

### 3.2 Theme, Architecture & Code-Quality Issues
5. **35+ Hardcoded Raw ANSI `Color::*` & `Modifier::REVERSED` in PR #19 `src/tui/trajectory.rs` (and `3808c713`)**:
   - Uses `Color::Cyan`, `Color::DarkGray`, `Color::Green`, `Color::Red`, `Color::Yellow`, `Color::Magenta`, `Color::LightMagenta`, `Color::Blue`, `Color::Black`, `Color::White`, plus `Modifier::REVERSED` selection highlights and raw `Block::default().borders(Borders::ALL)`.
   - Breaks v4 light/dark/truecolor `TuiTheme` (`src/tui/theme.rs`), host-adaptive selection tint (`active_row_style()`), and `overlay.rs` backdrop dimming (`apply_backdrop_dim`).
   - **Mandatory fix on port**: Replace every `Color::*` with `TuiTheme` semantic methods (`canvas_style`, `elevated_style`, `border_style`, `active_row_style`, `badge_style`, `ok_style`, `warn_style`, `error_style`, `dim_style`, `focus_accent_color`, `accent_token_color`), use `overlay.rs` (`centered_popup_rect`, `apply_backdrop_dim`, `modal_stack_areas`) and `cells.rs` (`render_pane_borders`, `render_slim_scrollbar`, `truncate_end`).
6. **UI-Thread Blocking I/O Risk in PR #19 `src/tui/trajectory.rs:150`**:
   - `TrajectoryViewer::new` synchronously calls `crate::session::inspect_session(path)` on up to `EAGER_WORKER_LOADS = 16` worker journals directly on the TUI render/event thread! Each journal can be up to `256 MiB` (`README.md:71`), risking multi-second UI freezes and huge RSS spikes.
   - **Mandatory fix on port**: Add a `4 MiB` file-size pre-check before synchronous `inspect_session` (matching `MAX_DAG_STORE_BYTES`) or lazy-load worker journals on `Enter` (`EAGER_WORKER_LOADS = 0` or bounded small-file cap, e.g. `<= 512 KiB`).
7. **Unnecessary Full-History Cloning on Every Turn in PR #19 `src/tui.rs`**:
   - PR #19 cloned the full `Vec<Turn>` into `TuiState.trajectory_history` on every `reload_state_from_agent`, even when the user never opens `/trajectory`.
   - **Mandatory fix on port**: Populate `TrajectoryViewer` lazily from `shared.try_lock()?.selected_history()` when `Alt-T` / `/trajectory` opens, and refresh only while `state.trajectory.is_some()`.
8. **Missing `wire_metadata` Coverage in `src/trajectory.rs:769`**:
   - `RequestFingerprint::new` hashes `tool_calls` and `tool_call_id` from `turn.metadata`, but ignores `content_refs` (PA12 multimodal attachments) and `annotations`/`native_history` (Anthropic/Gemini thinking signatures). If an attachment or opaque provider block changes, `RequestFingerprint` won't detect the prefix break. Easy 6-line follow-up hardening.
9. **Stale `pending_request_metadata` Leak Guard in `src/core.rs`**:
   - Clear `self.pending_request_metadata = None;` at the entry of `complete_with_tools` so an early error or non-standard return path can never attach an older request's metadata to a subsequent turn.
10. **Unfinished Items Explicitly Noted by Author (Still Open)**:
    - **PA10** (`06b44b24`): In-session `/auth`, `/login`, `/profile` slash commands & background OAuth flow with cancellation listener (pre-start `src/tui/bootstrap.rs` only).
    - **PA12** (`199c1541`): Full multimodal content pipeline beyond ordered journal refs.
    - **PR #19**: Agent pause/resume primitive (runtime only has `cancel`/`steer`), cross-process `shared_turns` persistence across restart (`instructions`/`tools` digests already work cross-process), DAG node true start timestamps (currently approximated via worker journal ctime/mtime).

### 3.3 `G-LOAD(2000)` RSS, Compaction & Latency Impact Assessment
Audited directly against `tools/load_agents.py` and `Docs/quality/load/g-load-2000.json` (current baseline: `idle.rss_mib_p99 = 5.78 MiB <= 8 MiB`, `after.rss_mib_p99 = 8.30 MiB`, `round_overhead_ms_p99 = 49.9 ms <= 100 ms`, `wal_bytes_per_request_p99 = 35,105 B`):
- **Idle RSS**: `Agent` adds `last_request_fingerprint: Option<...>` (~64 B) + `pending_request_metadata: Option<Value>` (~24 B) = **+88 bytes/agent** (~0.17 MiB across 2,000 idle processes). **Zero risk** to `idle_rss_p99_le_8MiB`.
- **Active RSS & WAL Size**: 4 requests/agent x ~240 B `"request"` JSON = **+~1 KiB/agent** (~2 MiB total across 2,000 agents; +0.7% WAL bytes). **Zero risk**.
- **Compaction Threshold Invariance**: **Safe ONLY IF `dd22b8b1`'s `src/context.rs` hunk is ported!** Without it, every turn's `"request"` JSON inflates `estimate_tokens` by ~60 tokens/request and breaks `headless_wal_compaction`.
- **Per-Round CPU Overhead**: `RequestFingerprint::new` hashes `instructions` + serialized `ToolDefinition` array + `prepared.turns` (`O(T)` per request). For `G-LOAD(2000)` (`T <= 8`), cost is `< 0.1 ms/round` (negligible vs `49.9 ms` p99 / `100 ms` budget). For very long sessions (`T > 500`), consider caching the previous turn chain hash incrementally in a future pass.
- **No New Threads / FDs / Wakeups**: `src/trajectory.rs` and `src/core.rs` spawn 0 threads, open 0 fds, and add 0 timers — `idle_threads_le_3`, `active_threads_le_5`, `fds_le_16`, and `idle_wakeups_le_5_per_s` remain untouched.

---

## 4. Minimal-Diff Integration Blueprint Proposal

Target: cleanly merge all genuine value from PRs #16, #17, and #19 into `zenpi v0.3.0` (`main` @ `cf16cae1`) with **zero regressions, zero legacy bloat, zero hardcoded ANSI colors, and strict `ZPT-007` + `G-LOAD(2000)` compliance**.

### Wave 1 — Verbatim Core, Tooling & Protocol Fixes (~1,150 net LOC)

| Step | Target File(s) | Exact Change | Est. Net LOC | Source PR / Commit |
|---|---|---|---|---|
| 1.1 | `src/tool_output.rs`, `tests/stage1_tool_output.rs` | Sanitize control chars (`is_control() && !\n\r\t` -> `?`) in `OutputProgress::canonical_kind` + unit & async JSONL validation tests. | `+63 / -6` | PR #16 (`88d72ea3`) |
| 1.2 | `src/tools.rs`, `tests/tools.rs`, `README.md` | Raise `BlueprintGate::compile` `max_command_timeout_ms` cap from `120_000` -> `MAX_COMMAND_TIMEOUT_MS` (`:201`), use `MAX_COMMAND_TIMEOUT_MS` in schema (`:3568`), add adapted worker-budget ceiling tests (against `86_400_000`, keeping pi optional no-default semantics!), add atomic-write sibling sandbox note to `README.md`. | `+45 / -3` | PR #17 (`d8d13d75`, adapted to `ZE-201`) |
| 1.3 | `src/backend.rs`, `src/protocols/{mod,anthropic,google}.rs`, `src/view_model.rs` | Add `Usage.reasoning_tokens`, `Usage::new`, `Usage::reports_cache`; add DeepSeek/Anthropic-proxy cache spellings & reasoning counters in `parse_usage` + `google.rs` + `anthropic.rs` + `usage_tests`; add cache/reasoning fields to `ViewEventKind::Usage`. | `+105 / -12` | PR #19 (`68c672b9` + `dd22b8b1`) |
| 1.4 | `src/trajectory.rs`, `src/lib.rs`, `src/core.rs`, `src/context.rs`, `src/slash.rs`, `src/headless.rs` | Add UI-independent `src/trajectory.rs`, wire `RequestFingerprint` + TTFT + `request` metadata in `src/core.rs` (clearing `pending_request_metadata` at start of `complete_with_tools`), **port `dd22b8b1`'s `src/context.rs` `estimate_tokens` exclusion**, wire `/trajectory` in `src/slash.rs` & `src/headless.rs`. | `+1,015 / -13` | PR #19 (`68c672b9` + `dd22b8b1`) |
| 1.5 | `src/dag.rs` | Add `DagSnapshot`, `MailboxCounts`, and `DagStore::snapshot(max_bytes)` + `to_agent_graph_snapshot_bounded(project_root, max_bytes)` (4 MiB UI-thread safety cap). | `+60 / -0` | PR #19 (`94173a60`) |

### Wave 2 — Clean v4 Modular TUI Integration (~1,150 net LOC, vs +2,470 LOC in PR #19)

| Step | Target File(s) | Exact Change | Est. Net LOC | Source PR / Commit |
|---|---|---|---|---|
| 2.1 | `src/tui/trajectory.rs`, `src/tui/mod.rs`, `src/tui/{app,keys,mouse,shell,slash,host}.rs` | Port 3-level Trajectory Viewer refactored onto `TuiTheme` + `overlay.rs` (`BlockingModal`, backdrop dim, `modal_stack_areas`) + `cells.rs` (`render_pane_borders`, `render_slim_scrollbar`), decoupled from deleted `agents.rs` (using `AgentStatus`/`Attention`), with `4 MiB` worker-journal guard, lazy loading on open, and `00984ff1` idle timeline horizon fix. Wire `Alt-T` (`keys.rs` global shortcut), `/trajectory` (`tui/slash.rs`), `FocusContext::TrajectoryModal`, `ViewEventKind::Usage` cache/reasoning fields (`app.rs:908`). | `+900 / -10` | PR #19 (`68c672b9`, `94173a60`, `00984ff1`) |
| 2.2 | `src/tui/{approvals,composer,app,keys,terminal}.rs` | (a) Add `BusyState::waiting_approval()` so composer stops showing `thinking` spinner while an approval waits (`app.rs:1101-1126`). (b) Intercept bare `y`/`yes`/`n`/`no` in `finish_composer_submission` (`keys.rs:682`) when approval is pending & modal unfocused (respecting `can_approve()` / `stale_preview`!). (c) Enhance `ApprovalInspectorState` (`approvals.rs`) with Claude Code numbered choice list (`1. Yes`, `2. Yes, and don't ask again for <tool>`, `❯ 3. No, ...`), plain `run_command` command display, `+N -M lines` diff stats, and `1`/`2`/`3` keys **strictly preserving `stale_preview` hard-disable and 2-step `ConfirmRemember` (`ZPT-007`)**. | `+165 / -30` | PR #19 (`94173a60`, `fe501273`, `6011341e`) |
| 2.3 | `src/tui/{app,host,keys,loop_ops,shell}.rs` | Port `/new` pending-input discard choice prompt (`NewSessionChoice`) using `TuiTheme` + `overlay.rs` modal card, synchronous locked cancel-or-abort guard (fixing the `WouldBlock` async race), and clean handling of pending attachments. | `+135 / -8` | PR #19 (`3808c713`) |
| 2.4 *(Optional follow-up)* | `src/tui/shell.rs`, `src/tui/terminal.rs` | (a) Surface `state.status()` via subtle toast/status pill so v4 fixes PR #14 `6d22c349`'s regressed invisible status notices. (b) Wire mtime/size-cached `DagStore::to_agent_graph_snapshot_bounded(cwd, 4 MiB)` refresh into Dashboard (`set_agent_graph`) so v4 Dashboard & Trajectory L1 show live `.zenpi/dag.json` workers. | `+70 / -0` | PR #14 (`6d22c349`) + PR #19 (`94173a60`) |

### Wave 3 — Verification & Gate Tests (~350 net LOC)

1. **Unit & Integration Tests**:
   - `tests/stage1_tool_output.rs`: PR #16 `canonical_progress_sanitizes_controls_without_changing_raw_output` + updated `async_jsonl_delivers_canonical_output_before_shell_exit`.
   - `tests/tools.rs`: Adapted `longer_host_ceiling_does_not_override_worker_timeout_budget` & `BlueprintGate::compile` 24 h ceiling boundary check.
   - `tests/tui_trajectory.rs`: Port core trajectory/KV/compaction-invariance tests verbatim + adapt TUI viewer tests to v4 `render_live_shell_to_buffer` / `TestBackend` (asserting `Alt-T`, `/trajectory`, L1/L2/L3, search, fold, `c` jump, `y` copy, `Esc` close, zero hardcoded ANSI reliance).
   - `src/tui/approvals.rs` + `tests/tui_approval_focus.rs`: Verify Claude Code `1/2/3` choice list **AND** assert `stale_preview == true` blocks `1`/`2`/`y`/`r`/`Enter` AND `2` enters `ConfirmRemember` before committing permanent grant!
   - `tests/tui_agents.rs` *(trimmed to v4 scope — no legacy Gantt/Arch)*: Verify waiting-for-approval stops thinking spinner, bare `y`/`n` in composer focuses approval instead of steering (and never approves stale preview), and `/new` pending-input discard/keep flow.
2. **Mandatory Quality Gates**:
   - `cargo fmt --check`
   - `cargo clippy --all-targets -- -D warnings` & `cargo clippy --all-targets --all-features -- -D warnings`
   - `cargo test` (specifically verifying `headless_wal_compaction`, `stage1_tool_output`, `tools`, `tui_approval_focus`, `tui_trajectory`, `tui_synergy_golden`, `pi_kernel_parity`)
   - `python3 tools/load_agents.py --agents 200` (CI load gate) — confirm zero RSS / latency regression.
