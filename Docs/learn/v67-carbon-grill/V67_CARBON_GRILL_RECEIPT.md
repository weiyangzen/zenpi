# ZenPi v6.7 Carbon Grill Receipt (`Gemini Carbon (High)`)

> **Date**: 2027-01-01
> **Baseline**: `zenpi` `main` @ `df16e1de` (`v6.6`) + `raisin` `main` @ `99ee4d5` (`v1.3-arm64`)
> **Scope**: Dual-repo Pi-v3 Usage-Only Ledger (Rust + RaisinLang, zero JS) + GitHub Issue `#29` (Zenwork Default Headless Engine Full Parity, P0–P2 items 1–11)
> **Reviewer**: `Gemini Carbon (High)` (Independent Systems, Security & `b3ehive v3.5` Auditor)

## Resolved `[P0-TRAP]` Findings (8/8 Locked Into Canon)

1. **`[P0-TRAP-01]` Raisin `@export` Flat C99 ABI & Mach-O `0 svc #0`**:
   - `MirType::Struct` is forbidden in `--emit header`, and `Slice<T>`/`MutSlice<T>` consume 2 GPRs each.
   - **Resolution**: Export `raisin_usage_normalize(raw5: [u64; 5], out6: inout [u64; 6])` (2 GPRs), `raisin_usage_encode_turn(meta16: [u64; 16], str_blob: Slice<u8>, out_buf: inout MutSlice<u8>)` (5 GPRs), and `raisin_usage_scan_jsonl(buf: Slice<u8>, out_totals: inout [u64; 6])` (3 GPRs), with **zero `arena` blocks** inside `stdlib/usage_ledger.rsn` so Mach-O emits `0` `svc #0` and `0` `x18`.
2. **`[P0-TRAP-02]` `src/slab/ffi.rs <= 120 LOC` Static Gate**:
   - `verify/gates/gate_zpm_v6_closure.sh` enforces `src/slab/ffi.rs <= 120 LOC` (currently `96 LOC`).
   - **Resolution**: Place usage FFI bindings in `src/slab/usage_ffi.rs` (`<= 60 LOC`), leaving `src/slab/ffi.rs` untouched.
3. **`[P0-TRAP-03]` Anthropic `cacheWrite` Double-Billing & FD-Free Atomic Header**:
   - `zenpi` `Usage.input_tokens` includes BOTH `cache_read_tokens` AND `cache_write_tokens` (`src/protocols/anthropic.rs:859-871`), while Pi-v3 `pi-session-jsonl.js` sums `usage.input + usage.cacheWrite`.
   - **Resolution**: Normalize `usage.input = input_tokens.saturating_sub(cache_read_tokens).saturating_sub(cache_write_tokens)`; use stateless `create_new(true)` (`0600` + `O_NOFOLLOW`) atomic `header + user + assistant` write vs `AlreadyExists -> O_APPEND` `user + assistant` write and immediate close (`+0 B` idle RSS, `+0` persistent FDs for `G-LOAD(2000)`, midnight-safe); emit sanitized project basename in `"cwd"` (`projectFromCwd` exact match without leaking full absolute filesystem paths).
4. **`[P0-TRAP-04]` `src/headless/*.rs <= 1,600` Prod LOC & `<= 1,800` Total LOC Caps**:
   - `dispatch.rs` (`1,550`), `async_loop.rs` (`1,421`), `responses.rs` (`1,678`), `turn_loop.rs` (`1,583`) are near existing gate limits.
   - **Resolution**: Keep existing file edits thin (`< 60 LOC` hooks) and place new logic in focused sibling modules (`src/win32.rs`, `src/usage_ledger.rs`, `src/slab/usage_ffi.rs`, `src/core/{host_config,history_hydrate,telemetry,bg_tasks}.rs`, `src/headless/{host_bridge,slim,session_router,dispatch_host}.rs`).
5. **`[P0-TRAP-05]` Windows FFI Soundness & Unguarded Unix Files**:
   - Guard all unguarded Unix files (`src/external_editor.rs`, `src/worktree/worker.rs`, `src/auth/resolve.rs`, `src/core/mod.rs`, test files).
   - Lock 1-byte high sentinel `0x7FFF_FFFF_FFFF_FFFE` in `LockFileEx` (avoiding mandatory lock `ERROR_LOCK_VIOLATION` on `NewSessionFile::verify` / `session inspect`), enforce compile-time `size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()` (`144` / `112`) + `KILL_ON_JOB_CLOSE | BREAKAWAY_OK`, and replace 250ms Windows socket sleep with `ws2_32::select`.
6. **`[P0-TRAP-06]` Dynamic `configure` TLS/Proxy & `ReplayState` Secret Redaction**:
   - `rustls` stays `optional = true`; configure `ca_cert_path` via `ureq::tls::{TlsConfig, RootCerts, parse_pem}` (`O_NOFOLLOW`, `<= 1 MiB`), build `ureq::Proxy::builder` with `.no_proxy(...)` (rejecting `socks*://`), register in-memory `ModelOverride` (`FieldSource::UserOverride`), and redact all auth/headers/proxy secrets before `ReplayState` WAL persistence or JSON responses.
7. **`[P0-TRAP-07]` `Mutex<Agent>` Deadlock Prevention on `HostToolBridge`**:
   - Keep `Arc<HostToolBridge>`, `Arc<RuntimePermissionState>`, `Arc<BgTaskManager>`, and `Arc<SubagentCancelRegistry>` outside `Mutex<Agent>` alongside `ApprovalCoordinator`; support parallel host tools (`parallel: true`) and per-call host hooks without forcing `concurrency = 1`.
8. **`[P0-TRAP-08]` Golden-Trace, WORM, `check_modes.py` & Zero-Forbidden-Vendor-Token Safety**:
   - Emit unified `reasoning_start` / `reasoning_done` via `AgentEvent` (preserving `ProviderEvent` golden traces); implement `rewind`/`truncate_after` via `SessionTree` active leaf (`0` `ftruncate` on `.slab`); keep multi-session LRU strictly inside `--mode headless` (updating `tools/check_modes.py` to `src/core/cli.rs` + `[Tui, Solo, Headless]`); zero `"claude"` tokens in any diff or new file.
