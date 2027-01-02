# Zenpi v6.9 Specification — Zenwork `#29` E2E Parity Fixes, Windows Native & CI/Release Hardening (`b3ehive v3.5.1`)

> **Canon ID**: `C-ZPI-V69-ZENWORK-FIX-RELEASE-SPEC`
> **Protocol**: `b3ehive v3.5.1` (`core v2` + `loop v2`, empirical LOC budgets, `dag_ordered`, zero `leaf -> leaf`, zero `platform -> leaf`, blocking per-item oracles, Lean 4 `b3elean` stack certification, lossless `ATIF v2` + `--strict-posttrain` Harbor 1.0 capsules).
> **Harbor Policy (`b3ehive v3.5.1` Rule 0)**: `harbor_storage=local` (standalone local project Harbor at `.harbor/zenpi_v69_zenwork_fix_release`, archived to `.harbor/archive/`, strictly gitignored via `/.harbor/` and NEVER committed to Git).
> **Baseline Commit**: `main` `78340cb9` (`weiyangzen/zenpi`, `v6.8`)
> **Handoff Reference**: `weiyangzen/zenpi#29` (`issuecomment-8307962577`, end-to-end macOS arm64 black-box test + CI run `53298189206` audit).

## 1. Hard Non-Regression & Resource Invariants

1. **Zero New External Crates**: `normal_dependencies <= 17`, `0` `tokio`, `0` `memmap2`, `0` `windows-sys`/`winapi`, `rustls` remains `optional = true` under `remote`.
2. **Module & File LOC Caps**:
   - Every `src/headless/*.rs` stays `<= 1,600` prod LOC.
   - `src/core/turn_loop.rs`, `src/core/tools_exec.rs`, `src/protocols/responses.rs`, `src/win32.rs`, `src/core/host_config.rs`, `src/core/history_hydrate.rs`, `src/core/telemetry.rs`, `src/core/bg_tasks.rs` stay `<= 1,800` LOC.
   - `0` `ftruncate` in `src/slab/*.rs` and `src/core/history_hydrate.rs`.
   - `0` `.harbor/` tracked in Git (`git ls-files .harbor` empty).
   - `0` forbidden-vendor tokens in any added or modified file.
   - Public `RunMode` remains strictly `{Tui, Solo, Headless}` (`tools/check_modes.py`).

## 2. Pillar A — Zenwork Headless P0/P1 E2E Fixes (`ZPP-033`)

1. **P0-1 Diskless Cold-Start `--mode headless` (`src/core/cli.rs`, `src/core/cli_auth.rs`, `src/backend.rs`)**:
   - In `--mode headless`, when no disk config or static env credentials exist (e.g., empty `HOME`), start cleanly with an `UnconfiguredBackend` placeholder instead of exiting `1` before reading `stdin`.
   - Wait for stdin `configure` / `switch_model_config` to install the live backend in memory.
   - If `prompt` or `steer` arrives before `configure`, return a deterministic machine-readable error code `provider_not_configured` (never hang or fabricate a reply).
   - `--mode tui` and `--mode solo` remain strictly fail-closed on missing credentials.
2. **P0-2 Dual Wire-Format Compatibility & Contract Sync (`src/protocol.rs`, `Docs/HEADLESS_PROTOCOL_CONTRACT.md`)**:
   - **`set_permission_mode`**: accept BOTH `"permission_mode": "plan"` AND `"mode": "plan"` (preserving strict `TurnMode` validation on `prompt`/`steer`).
   - **`tool_delegate_response`**: accept BOTH nested `"delegate": { ... }` AND flat top-level fields (`call_id`, `success`, `output`, `error_code`, `content_parts`, `telemetry`).
   - **`tool_hook_response`**: accept BOTH nested `"hook": { ... }` AND flat top-level fields (`hook_id`, `allow`, `reason`, `modified_arguments`, `telemetry`).
   - **`session_router`**: accept BOTH nested `"router": { ... }` AND flat top-level fields (`action`, `session_id`, `session_path`, `workspace_root`).
   - Sync `Docs/HEADLESS_PROTOCOL_CONTRACT.md` so canonical schemas and compatibility aliases match `src/protocol.rs` 1:1.
3. **P0-4 `hydrate_history` `compaction_summary` Enters Real Model Context (`src/core/history_hydrate.rs`, `src/core/turn_loop.rs`, `src/session.rs`)**:
   - Consume the latest `compaction_hydrated` event when constructing provider context in `context_source_for_provider()` (when no newer `semantic_checkpoint` supersedes it), prepending a deterministic `TurnRole::System` hydrated compaction summary turn so `COMPACT_MARK` is verifiably sent in subsequent LLM requests while keeping `.jsonl` / `.slab` 100% WORM-preserved.
4. **P1-1 Multi-Session Router End-to-End Wiring (`src/headless/dispatch_host.rs`, `src/headless/dispatch.rs`, `src/headless/session_router.rs`)**:
   - Support `session_router` `action: "register"` (opening/registering an additional resident `Agent` by `session_id` + `session_path` sharing the host control plane & config overrides) alongside `list` and `evict`, and honor top-level `session_id` on headless requests to resolve and switch the active routed `Agent`.
5. **P1-2 Subagent Lifecycle Events & Cancellation Wiring (`src/tools.rs`, `src/core/tools_exec.rs`, `src/core/mod.rs`)**:
   - Register spawned subagents in `Agent.subagent_cancels`, check cancellation tokens, and emit unified `subagent_started`, `subagent_progress`, and `subagent_completed` events carrying `parent_tool_call_id` and `agent_id`.
6. **P1-3 Non-Destructive `fork` vs In-Place `rewind` (`src/core/history_hydrate.rs`, `src/headless/dispatch_host.rs`, `src/protocol.rs`, `Docs/HEADLESS_PROTOCOL_CONTRACT.md`)**:
   - When `fork` specifies a `destination` / `path` (or `new_session: true`), create an independent forked session file preserving the original session leaf intact and optionally registering it in `SessionRouter`; without `destination`, keep WORM-safe in-place `SessionTree` branch switching and document both modes explicitly.
7. **P1-4 `model_usage` Attribution & Inline Attachment Parity (`src/core/host_config.rs`, `src/core/session_ops.rs`, `src/core/turn_loop.rs`, `src/backend.rs`)**:
   - Store configured `provider_id` and `reasoning_level` on `HostRuntimeOverrides` and propagate both into `ModelRequestTelemetry` (`model_usage.telemetry.provider_id` and `model_usage.telemetry.reasoning_level`).
   - Verify and document `InputAttachment` inline `base64` and `blob_sha256` wire deserialization (via `InputAttachmentWire`) + `MediaBlobStore` spill > 256 KiB.
8. **P1-5 Eliminate 1,000 ms Host Tool Bridge Latency (`src/headless/host_bridge.rs`, `src/headless/dispatch_host.rs`)**:
   - Attach `wake_host` callback to `HostToolBridge` so every `tool_delegate_request`, `tool_delegate_cancel`, and `tool_hook_request` immediately wakes `async_loop` (`< 20 ms` loopback round-trip instead of waiting on `HOST_IDLE_WAIT = 1s`).

## 3. Pillar B — Windows Native, Rust 1.101 Clippy, Android & CI/Release Hardening (`ZPP-034`)

1. **P0-3 Windows Native Compilation & Runtime Fixes (`src/win32.rs`, `src/tools.rs`)**:
   - Implement `unsafe impl Send for Win32JobObject {}` in `src/win32.rs` so `Arc<Mutex<BgTaskInner>>` compiles cleanly on Windows targets (`E0277` eliminated).
   - Drain stdout/stderr pipes in a loop (`while avail > 0`) after `child.try_wait()` until empty/EOF so outputs > 16 KiB are never silently truncated.
   - Probe `pwsh.exe` via `discover_pwsh()` (preferring UTF-8 PowerShell 7 over legacy `powershell.exe`), and invoke the streaming `ToolProgress` callback during Windows `run_command` execution.
2. **P1-6 Rust 1.101 Clippy `-D warnings` Fixes (`src/pty_shell.rs`, `src/tools.rs`, `src/trajectory.rs`)**:
   - Remove unnecessary cast on Linux `cred.uid` (`src/pty_shell.rs:1016`), refactor range loop in diff rendering (`src/tools.rs:3750`), and replace `.then(|| ...)` with `.then_some(...)` where appropriate or clean non-lazy evaluation (`src/trajectory.rs:190,284,336`).
3. **Android CI Fix (`android/app/src/test/java/zenpi/PaletteTest.kt`, `android/app/src/main/java/zenpi/ui/Palette.kt`)**:
   - Resolve `src/slash/mod.rs` (post-v5 split from `src/slash.rs`) and synchronize `DesktopCommands.names` with `COMMAND_SPECS` so `PaletteTest.desktopCommandsMirrorTheHostCommandSpecs` passes on CI.
4. **CI & Release Workflow Hardening (`.github/workflows/ci.yml`, `.github/workflows/release.yml`, `tools/release.sh`)**:
   - Enable `git config --system core.longpaths true` before `actions/checkout@v4` on Windows runners in BOTH `ci.yml` and `release.yml` to unblock `Docs/quality/stage1/ZS1-089/...` checkout.
   - Replace retired `macos-13` runner in `.github/workflows/release.yml` with supported `macos-15-intel` (or `macos-14` cross-compiling `x86_64-apple-darwin`) and verify full release packaging (`tools/release.sh` + SHA-256 + `SBOM.cdx.json` + zero-credential check) + publish verified GitHub Release.

## 4. Execution Waves & Acceptance Oracles

| Layer | Item | Owner | Oracle | Scope |
|---|---|---|---|---|
| `L28` | `zpm#ZPM-029` | `master` | `verify/gates/gate_zpm_v69_canon.sh` | Freeze `v6.9` Canon (`b3ehive v3.5.1`, `harbor_storage=local`), validate stack/boundaries/Gantts/`b3elean`/synergy |
| `L28` | `zpp#ZPP-033` | `platform` | `verify/gates/gate_zpp_v69_headless_fixes.sh` | Implement P0-1, P0-2, P0-4, P1-1..5 + `Docs/HEADLESS_PROTOCOL_CONTRACT.md` + `tests/headless_zenwork_v69_fixes.rs` |
| `L29` | `zpp#ZPP-034` | `platform` | `verify/gates/gate_zpp_v69_win_ci_release.sh` | Implement P0-3 Windows native fixes, P1-6 Clippy fixes, Android `PaletteTest` sync, CI & Release workflow fixes |
| `L30` | `zpm#ZPM-030` | `master` | `verify/gates/gate_zpm_v69_closure.sh` | Full `G-RUST`, all v6.7–v6.9 gates, `tools/release.sh` dry-run, `b3elean`, synergy federation, `b3ehive v3.5.1` local Harbor `--strict-posttrain` archive, CI green & GitHub Release |
