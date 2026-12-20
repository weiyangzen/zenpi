# Zenpi v4.1 — Linge (`JerryLookupU`) 4-PR Occam Integration Spec

> **Authority**: Addendum to `blueprints/ZENPI_V4_REFACTOR_SPEC.md` governing the integration and deduplication of open PRs **#14** (`db483779`), **#16** (`88d72ea3`), **#17** (`d8d13d75`), and **#19** (`3808c713`) onto `zenpi v0.3.0` (`main` @ `cf16cae1`).
> **1:1 Learn Evidence**: `Docs/learn/linge-prs/LINGE_4PRS_1TO1_LEARN.md` & `Docs/learn/linge-prs/source_manifest.tsv` (`71` commit-file rows: `18 KEEP_VERBATIM`, `20 PORT_ADAPT`, `33 DEDUPLICATE_DROP`).

---

## 1. Occam's Razor Disposition Matrix

| PR | Disposition | Kept / Adapted Value | Dropped / Deduplicated (Why) |
|---|---|---|---|
| **#14** (`db483779`) | **Merged ancestry + 1 v4 regression fix** | Surface `state.set_status(...)` via ephemeral `ToastStack` in `src/tui/shell.rs` (recovering W4 status feedback without re-adding a permanent footer). | 28/29 code commits already in `main`; `56e8da2c` legacy `src/tui.rs` checklist doc obsolete after v4. |
| **#16** (`88d72ea3`) | **KEEP VERBATIM** | Sanitize terminal control chars (`is_control() && !\n\r\t` -> `?`) in `OutputProgress::canonical_kind` (`src/tool_output.rs`) + unit & async JSONL regression tests (`tests/stage1_tool_output.rs`). | None — 100% pure bugfix (`+63/-6`). |
| **#17** (`d8d13d75`) | **PORT & ADAPT (anti-regression)** | Fix leftover `BlueprintGate::compile` `1..=120_000` cap at `src/tools.rs:201` -> `MAX_COMMAND_TIMEOUT_MS` (`86_400_000`), replace literal `86400000` at `:3568`, add worker-budget ceiling tests in `tests/tools.rs`, keep README atomic-write sibling note (`.<filename>.zenpi-<pid>-<counter>`). | Drop `600_000` ms ceiling downgrade & 30 s default (`main` already landed `ZE-201`/`ZE-202` 24 h ceiling + pi optional no-default semantics!). |
| **#19** (`3808c713`) | **SELECTIVE KEEP + V4 PORT** | 1. **Core/Protocol/Trajectory (`ZPP-008`)**: `Usage.reasoning_tokens`/`new`/`reports_cache`, DeepSeek/Anthropic-proxy/OpenAI/Gemini cache+reasoning parsing, `src/trajectory.rs` KV-cache verdict engine (+ `wire_metadata` hardening for `content_refs`/`annotations`/`native_history`), `src/core.rs` per-request `RequestFingerprint` + TTFT (clearing `pending_request_metadata` on entry), **mandatory hidden `dd22b8b1` `src/context.rs` `estimate_tokens` exclusion**, headless `/trajectory`, and `src/dag.rs` 4 MiB-bounded `DagStore::snapshot` + `to_agent_graph_snapshot_bounded`.<br>2. **v4 Modular TUI (`ZPT-010`)**: `src/tui/trajectory.rs` refactored onto `TuiTheme`/`overlay`/`cells` (zero ANSI literals, lazy load, `<= 4 MiB` worker cap, `00984ff1` idle horizon fix); `BusyState::waiting_approval()`; bare `y`/`n` composer intercept; hardened Claude Code `1/2/3` choice list **strictly preserving `stale_preview` hard-disable & 2-step `ConfirmRemember`**; `/new` pending-input discard modal with synchronous locked cancel-or-abort; live mtime-cached `.zenpi/dag.json` sync into Dashboard + Trajectory L1. | Drop root `BLUEPRINT.md` & legacy `Docs/learn/ui-trajectory/*` (`blessed`/stale docs), drop `src/tui/agents.rs` & legacy Gantt/Arch/`src/layout.rs` hunks (superseded by v4 `Dashboard`+`dag.rs`+`drawer.rs`+`rail.rs`), drop `6a63959b` (5 s resource poller already deleted), drop `68c672b9` test `Usage` literal churn (`main` already uses `..Default::default()`). |

---

## 2. Hard Invariants Protected During Integration

1. **Zero Security Regressions**:
   - `ApprovalItem::can_approve()` (`!stale_preview && !preview_digest.is_empty()`) MUST gate ALL allow hotkeys (`1`, `2`, `y`, `a`, `Enter`) and bare composer `y`/`yes` interception.
   - `ApprovalStage::ConfirmRemember` MUST stay enforced before installing any permanent remember grant on option `2`.
   - `NewSessionChoice` MUST default fail-closed (`Keep` selected by default; explicit `1` or `↑+Enter` to discard) and cancel pending inputs synchronously under `owner.try_lock()`, aborting `/new` retry cleanly on `WouldBlock` or cancel error.
2. **Zero `v0.3.0` Visual / Boundary Regressions**:
   - Zero hardcoded ANSI `Color::*` literals or `Modifier::REVERSED` in `src/tui/trajectory.rs` or any touched `src/tui/*.rs`.
   - Zero `src/tui <-> src/ssh` or `src/synergy -> leaf` imports; zero `unsafe` in `src/tui/`, `src/synergy/`, `src/ssh/`.
   - Zero permanent bottom footer bar re-introduced (`state.set_status` routes to ephemeral `ToastStack`).
   - Every `src/tui/*.rs` file stays `<= 1,480` LOC (no monolith regrowth!).
3. **Zero Runtime / `G-LOAD(2000)` Regressions**:
   - `context::estimate_tokens()` excludes `"request"` bookkeeping bytes (`headless_wal_compaction` invariant).
   - `ZE-201` 24-hour `MAX_COMMAND_TIMEOUT_MS` (`86_400_000`) preserved.
   - `G-LOAD(2000)` `idle rss_mib_p99 <= 6.5 MiB` & `2000/2000` success verified on release binary.
