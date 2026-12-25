```yaml
blueprint_id: zpm
role: master
same_name_gantt: blueprints/00_Zenpi_Master_Gantt.md
stable_id_pattern: "^ZPM-[0-9]{3}$"
```

# Lower-Stack Master Blueprint — Zenpi v0.2.0 (`zenkit-labs-zenpi-synergy-v3`)

> **Role**: `master` (Child master blueprint for `zenpi`, coordinated under the parent federated master entry `../zenterm/blueprints/00_Master_Blueprint.md#MST-020` and `../zenterm/blueprints/federated_synergy_stack.json`).
> **Protocol**: `b3ehive v3.3` (Empirical LOC Budgets, `dag_ordered`, Zero `leaf -> leaf`, Zero `platform -> leaf`, Blocking Per-Item Oracles).
> **Status**: **v3 (`14/14 [x]`) + v4 Refactor (`12/12 [x]`) + v4.1 Linge 4-PR (`4/4 [x]`) ACCEPTED (`30/30 [x]`); v5 Full Occam Teardown, `--solo`, 3-Tier Memory/Blob Offload, `pi`-Parity GPT/Codex & Visual Anti-Slop Wave (`0/11 [ ]` — total `30/41`) PLANNED & GRILLED (2 Rounds Lead × Carbon + Round 3 Memory/GPT Audit)**.
> **Historical Authority Preserved**: `Docs/Zenpi_Execution_Blueprint_v2.md` A-block & B-block `[x]` items and receipts remain untouched; `ZPM-001` formally unfreezes §7.1 (BentoBox, Multi-Project/Worktree Tabs, PTY Shell) under v3 synergy governance.

## Goal

Elevate **Zenpi** (`zero-GPU, single-binary Rust TUI + owned Rust pi headless agent runtime`) to visual craft, BentoBox, and operational parity with **Zenterm**, while defending and sharpening Zenpi's unique advantage (an owned, clean, 1:1 learnable Rust `pi` kernel capable of `2,000` concurrent headless agents at `<= 6.5 MiB` p99 idle RSS):

1. **Full TUI Aesthetic & Chrome Overhaul (`zpt` Leaf)**: Retire hardcoded ANSI 8-color styling and the 5-row ASCII banner in `src/tui.rs` (`24,312` LOC); adopt `zenterm`'s `DesignTokens` (TrueColor + 256-color fallback, Dark/Light themes) and crisp 2-row L1 Workspace / L2 Page+Worktree chrome with inline cursor/IME rename.
2. **TUI Freeform + Preset Dual BentoBox & Headless Agent Dashboard + Relation DAG (`zpp` Platform + `zpt` Leaf)**: Simulate `zenterm`'s full Freeform BentoBox split tree AND unify `zenpi`'s 5 auto-format Presets (`Project`/`Goal`/`Learn`/`Review`/`Session`) under shared `BentoLayoutSpec` v1, plus render headless agents in a live Dashboard where isolated agents appear as clean Bento Cards ("独立方块") and related agents render as a layered Unicode Sugiyama DAG ("好看的 DAG").
3. **Hardened SSH Workspaces & Disconnect/Crash Scene Recovery (`zpp` Platform + `zpo` Leaf)**: Fix `src/pty_shell.rs` (`1,246` LOC) CLOEXEC/fork/SIGHUP defects, add a durable session supervisor (`0600` UDS/`PEERCRED` + bounded ring replay + checkpoint), upgrade `src/folder_source.rs` (`238` LOC) and `src/cluster.rs` (`1,028` LOC) into a full fail-closed SSH transport with `~/.ssh/config` + `ProxyJump` + TOFU/MITM verification + auto-reconnect and deterministic scene reattach (PTY tail + JSONL `from_sequence` replay).
4. **Owned Rust `pi` Kernel 1:1 Learn-Back Hygiene (`zpp` Platform)**: Pin upstream `../pi-mono` / `../pi-agent` (`bbb61e34a`) with an executable differential parity harness so kernel fixes remain faithful to `pi` and fast to iterate.

## Stack Topology (`4 Blueprints / 14 Items`)

```mermaid
flowchart TD
    PARENT["Parent Master Entry\n../zenterm/blueprints/00_Master_Blueprint.md#MST-020"]
    ZPM["zpm: 00_Zenpi_Master_Blueprint\n(Canon Unfreeze, Cross-Repo Interop, v0.2.0 Release)"]
    ZPP["zpp: 01_Platform_PiCore_Contracts_Blueprint\n(BentoLayoutSpec v1, DesignTokens, AgentGraphSnapshot v1, Pi 1:1 Parity, Durable Supervisor)"]
    ZPT["zpt: 02_Leaf_TuiCraft_Bento_Blueprint\n(TUI Theme + 2-Row Chrome, Dual BentoBox Renderer, Headless Dashboard + Unicode DAG, Goldens)"]
    ZPO["zpo: 03_Leaf_SshRecovery_Ops_Blueprint\n(Hardened SSH + KnownHosts/SFTP, Disconnect Auto-Reconnect + Scene Replay, Remote Fleet)"]

    PARENT -.->|"federated_synergy_stack.json"| ZPM
    ZPM --> ZPP
    ZPP --> ZPT
    ZPP --> ZPO
    ZPT --> ZPM
    ZPO --> ZPM
```

## Canon

| id | locator | version | level | governs |
|---|---|---|---|---|
| C-ZPI-V3-SYNERGY-SPEC | `blueprints/ZENPI_V3_SYNERGY_SPEC.md` | 2026-12-19 | V | ZPM-001..003, ZPP-001..004, ZPT-001..004, ZPO-001..003 |
| C-ZT-V180-ZENPI-SYNERGY-SPEC | `../zenterm/blueprints/V180_ZENPI_SYNERGY_SPEC.md` | 2026-12-19 | V | ZPM-001, ZPM-002, ZPP-001, ZPP-002 |
| C-ZENPI-V2-BASELINE | `Docs/Zenpi_Execution_Blueprint_v2.md` | 6cbc61d9 | V | ZPM-001, ZPP-003, ZPP-004, ZPM-003 |
| C-PI-MONO-REF | `../pi-mono` | bbb61e34a | V | ZPM-001, ZPP-003 |
| C-ZPI-V4-REFACTOR-SPEC | `blueprints/ZENPI_V4_REFACTOR_SPEC.md` | 2026-12-19 | V | ZPM-004..006, ZPP-005..007, ZPT-005..009, ZPO-004 |
| C-HERDR-TUI-LEARN | `Docs/learn/herdr/HERDR_TUI_1TO1_LEARN.md` | fc0f99a5c | V | ZPM-004, ZPP-006, ZPP-007, ZPT-005..009 |
| C-ZPI-V4-PR-SPEC | `blueprints/ZENPI_V4_PR_INTEGRATION_SPEC.md` | 2026-12-20 | V | ZPM-007, ZPP-008, ZPT-010, ZPM-008 |
| C-LINGE-4PRS-LEARN | `Docs/learn/linge-prs/LINGE_4PRS_1TO1_LEARN.md` | 3808c713a | V | ZPM-007, ZPP-008, ZPT-010, ZPM-008 |
| C-ZPI-V5-REFACTOR-SPEC | `blueprints/ZENPI_V5_REFACTOR_SPEC.md` | 2026-12-25 | V | ZPM-009, ZPP-009..013, ZPO-005, ZPT-011..013, ZPM-010 |
| C-PI-CODEX-SOLO-LEARN | `Docs/learn/pi-codex-solo/PI_CODEX_SOLO_1TO1_LEARN.md` | bbb61e34a+b3b3d262 | V | ZPM-009, ZPP-012, ZPP-013, ZPT-011, ZPT-012, ZPM-010 |
| C-V5-CARBON-GRILL | `Docs/learn/v5-full-audit/V5_FULL_AUDIT_GRILL_RECEIPT.md` | 4089754f | V | ZPM-009, ZPP-009..013, ZPO-005, ZPT-011..013, ZPM-010 |

## Checklist

- [x] [ZPM-001] Freeze `zenpi` v3 Synergy Canon & Unfreeze §7.1 Governance (`blueprints/ZENPI_V3_SYNERGY_SPEC.md`, `Docs/Zenpi_Execution_Blueprint_v2.md`): add a non-destructive v3 Synergy Addendum to `Docs/Zenpi_Execution_Blueprint_v2.md` unfreezing §7.1 (BentoBox, Multi-Project/Worktree Tabs, PTY Shell) while preserving every accepted `[x]` receipt intact; pin `../pi-mono` (`bbb61e34a`) reference SHA and `G-LOAD(2000)` RSS baseline (`5.8 MiB` p99); scaffold `verify/lib/env.sh` + `verify/gates/gate_zpm_canon.sh` running `validate_blueprint_stack.py stack --strict-budget` & `boundaries --strict-budget`
  - layer: L0
  - owned_paths: blueprints/ZENPI_V3_SYNERGY_SPEC.md, blueprints/blueprint_stack.json, Docs/Zenpi_Execution_Blueprint_v2.md, verify/lib/, verify/gates/gate_zpm_canon.sh
  - oracle: verify/gates/gate_zpm_canon.sh
  - tier: T0
  - budget: loc<600
  - est_loc: 260
  - estimate_basis: Docs/Zenpi_Execution_Blueprint_v2.md addendum (~40) + verify/lib/env.sh (~100) + verify/gates/gate_zpm_canon.sh (~120)
  - canon: [C-ZPI-V3-SYNERGY-SPEC, C-ZENPI-V2-BASELINE, C-PI-MONO-REF]

- [x] [ZPM-002] Wire Synergy CLI/Runtime Entry Points & Bidirectional `zenterm` × `zenpi` Live Interop Gate (`src/main.rs`, `src/lib.rs`, `tests/synergy_interop.rs`): expose `zenpi layout export|import`, `zenpi dag snapshot [--json]`, and `zenpi ssh attach|recover` subcommands alongside `--mode headless`; verify round-trip golden compatibility for `BentoLayoutSpec` v1 (`Freeform` + 5 `Preset`s + `Dashboard`), `AgentGraphSnapshot` v1 (isolated Bento cards vs Sugiyama layered DAGs), and `HeadlessAgentBridge` v1 (`from_sequence` disconnect replay with zero duplicate tool invocations) against `../zenterm` schemas, plus `b3ehive` boundary check (`0` `src/tui <-> src/ssh` or `src/synergy -> leaf` references)
  - layer: L4
  - depends_on: [ZPM-001, zpp#ZPP-001, zpp#ZPP-002, zpp#ZPP-003, zpp#ZPP-004, zpt#ZPT-004, zpo#ZPO-003]
  - owned_paths: src/main.rs, src/lib.rs, tests/synergy_interop.rs, verify/gates/gate_zpm_interop.sh
  - oracle: verify/gates/gate_zpm_interop.sh
  - tier: T2
  - budget: loc<1200
  - est_loc: 560
  - estimate_basis: src/main.rs & src/lib.rs module/CLI wiring (~160) + tests/synergy_interop.rs golden round-trip & headless disconnect replay (~280) + verify/gates/gate_zpm_interop.sh (~120)
  - canon: [C-ZPI-V3-SYNERGY-SPEC, C-ZT-V180-ZENPI-SYNERGY-SPEC]

- [x] [ZPM-003] Assemble & Verify `zenpi v0.2.0` Release Readiness (`Cargo.toml`, `README.md`): bump crate version to `0.2.0`, document Dual BentoBox (Freeform + Preset), TUI Craft Theme, Headless Agent Dashboard + Unicode DAG, Hardened SSH & Disconnect Recovery, and `zenterm` interoperability in `README.md`; pass full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), `G-LOAD(2000)` non-regression (`p99 idle RSS <= 6.5 MiB`), `vendor/crossterm` patch preservation check, Ratatui visual goldens (`zpt#ZPT-004`), and SSH disconnect recovery soak (`zpo#ZPO-002`)
  - layer: L4
  - depends_on: [ZPM-002]
  - owned_paths: Cargo.toml, Cargo.lock, README.md, verify/gates/gate_zpm_release.sh
  - oracle: verify/gates/gate_zpm_release.sh
  - tier: T2
  - budget: loc<800
  - est_loc: 240
  - estimate_basis: Cargo.toml version bump + deps lock (~40) + README.md v0.2.0 guide (~100) + verify/gates/gate_zpm_release.sh running G-RUST/G-LOAD/goldens (~100)
  - canon: [C-ZPI-V3-SYNERGY-SPEC, C-ZENPI-V2-BASELINE]

- [x] [ZPM-004] Freeze `zenpi` v4 Refactor & Business Occam's Razor Canon (`blueprints/ZENPI_V4_REFACTOR_SPEC.md`, `Docs/learn/herdr/HERDR_TUI_1TO1_LEARN.md`, `Docs/learn/herdr/source_manifest.tsv`): lock the 1:1 clean-room `herdr` learn canon (`fc0f99a5c54e40e60270c4f91c20ebaef03bb924`, 29 verified files), internal self-grill, and independent `gpt-6.3-astra` business Occam's Razor cut list (`11` hard-deleted modules, single layout engine, `src/tui.rs` monolith teardown, 100% default live `herdr x zenterm` TUI cutover, and P0 SSH/bridge/recovery defect closures); validate the extended 26-item stack with `verify/gates/gate_zpm_v4_canon.sh`
  - layer: L0
  - learn_shard: false
  - depends_on: [ZPM-001]
  - owned_paths: blueprints/ZENPI_V4_REFACTOR_SPEC.md, blueprints/blueprint_stack.json, Docs/learn/herdr/, verify/gates/gate_zpm_v4_canon.sh
  - oracle: verify/gates/gate_zpm_v4_canon.sh
  - tier: T0
  - budget: loc<1200
  - est_loc: 620
  - estimate_basis: blueprints/ZENPI_V4_REFACTOR_SPEC.md (~150) + Docs/learn/herdr/HERDR_TUI_1TO1_LEARN.md & source_manifest.tsv (~335) + blueprint_stack.json & gate_zpm_v4_canon.sh (~135)
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-HERDR-TUI-LEARN]

- [x] [ZPM-005] Wire v4 Live CLI Subcommands (`layout`/`dag`/`ssh`), Clean `src/lib.rs` Exports & Full `HeadlessAgentBridge` Interop Gate (`src/main.rs`, `src/lib.rs`, `tests/synergy_interop.rs`): remove deleted module exports from `src/lib.rs`; upgrade `zenpi ssh attach|recover`, `zenpi layout import`, and `zenpi dag snapshot` in `src/main.rs` to resolve real `~/.ssh/config` hosts and support live execution alongside `--dry-run` JSON plans; expand `tests/synergy_interop.rs` to verify `HeadlessAgentBridge` v1 lifecycle, `BentoLayoutSpec` v1 round-trip with live capability filtering, 2,000-agent registry slicing, and zero boundary violations
  - layer: L4
  - depends_on: [ZPM-002, ZPM-004, zpp#ZPP-007, zpo#ZPO-004, zpt#ZPT-009]
  - owned_paths: src/main.rs, src/lib.rs, tests/synergy_interop.rs, verify/gates/gate_zpm_v4_interop.sh
  - oracle: verify/gates/gate_zpm_v4_interop.sh
  - tier: T2
  - budget: loc<1400
  - est_loc: 680
  - estimate_basis: src/main.rs live ssh/layout/dag subcommands (~240) + src/lib.rs export cleanup (~40) + tests/synergy_interop.rs HeadlessAgentBridge & 2k-agent coverage (~280) + verify/gates/gate_zpm_v4_interop.sh (~120)
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-ZT-V180-ZENPI-SYNERGY-SPEC]

- [x] [ZPM-006] Assemble & Verify `zenpi v0.3.0` Refactor Release, Real `G-LOAD(2000)` & Main Merge Gate (`Cargo.toml`, `README.md`): bump crate version to `0.3.0`; update `README.md` for the refactored default `herdr x zenterm` TUI, unified BentoBox, 2,000-agent Dashboard+DAG, hardened SSH recovery, and pruned surface; pass full `G-RUST` (default + `--all-features`), `tests/pi_kernel_parity.rs`, `tests/ssh_disconnect_recovery.rs`, `tests/synergy_interop.rs`, `tests/tui_synergy_golden.rs`, real `G-LOAD(2000)` (`idle rss_mib_p99 <= 6.5 MiB`), `vendor/crossterm` preservation, net LOC reduction verification (`src/` substantially below `169,233` baseline), and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L4
  - depends_on: [ZPM-003, ZPM-005]
  - owned_paths: Cargo.toml, Cargo.lock, README.md, verify/gates/gate_zpm_v4_release.sh
  - oracle: verify/gates/gate_zpm_v4_release.sh
  - tier: T2
  - budget: loc<1000
  - est_loc: 320
  - estimate_basis: Cargo.toml v0.3.0 bump (~20) + README.md v0.3.0 update (~140) + verify/gates/gate_zpm_v4_release.sh running G-RUST/G-LOAD(2000)/LOC/dual-repo gates (~160)
  - canon: [C-ZPI-V4-REFACTOR-SPEC, C-ZENPI-V2-BASELINE]

- [x] [ZPM-007] Freeze Linge 4-PR (`#14/#16/#17/#19`) 1:1 Learn & Occam Deduplication Canon (`blueprints/ZENPI_V4_PR_INTEGRATION_SPEC.md`, `Docs/learn/linge-prs/LINGE_4PRS_1TO1_LEARN.md`, `Docs/learn/linge-prs/source_manifest.tsv`): record 1:1 audit of all 71 commit-file rows (`18 KEEP_VERBATIM`, `20 PORT_ADAPT`, `33 DEDUPLICATE_DROP`) after merging all 4 PR tips onto `feat/merge-linge-4prs`; lock anti-regression guards (`ZE-201` 24 h timeout ceiling, hidden `dd22b8b1` `estimate_tokens` compaction invariance, `stale_preview` + `ConfirmRemember` approval safety, zero ANSI literals) and validate the 30-item stack via `verify/gates/gate_zpm_v4_pr_canon.sh`
  - layer: L0
  - learn_shard: false
  - depends_on: [ZPM-004]
  - owned_paths: blueprints/ZENPI_V4_PR_INTEGRATION_SPEC.md, blueprints/blueprint_stack.json, Docs/learn/linge-prs/, verify/gates/gate_zpm_v4_pr_canon.sh
  - oracle: verify/gates/gate_zpm_v4_pr_canon.sh
  - tier: T0
  - budget: loc<1000
  - est_loc: 460
  - estimate_basis: ZENPI_V4_PR_INTEGRATION_SPEC.md (~70) + Docs/learn/linge-prs/LINGE_4PRS_1TO1_LEARN.md & source_manifest.tsv (~340) + gate_zpm_v4_pr_canon.sh (~50)
  - canon: [C-ZPI-V4-PR-SPEC, C-LINGE-4PRS-LEARN]

- [x] [ZPM-008] Finalize Linge 4-PR Occam Closure, README Sandbox/Trajectory Docs & Full Release Verification (`README.md`, `verify/gates/gate_zpm_v4_pr_closure.sh`): document atomic-write sibling temp files (`.<filename>.zenpi-<pid>-<counter>`) and `/trajectory` (`Alt-T`) KV-cache inspection in `README.md`; prove full `G-RUST` (fmt + clippy default & `--all-features`), `headless_wal_compaction`, `stage1_tool_output`, `tools`, `tui_trajectory`, `tui_approval_focus`, `tui_agents`, `tui_synergy_golden`, `pi_kernel_parity`, `ssh_disconnect_recovery`, `synergy_interop`, `--features remote`, real `G-LOAD(2000)` (`idle rss_mib_p99 <= 6.5 MiB`), and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L4
  - depends_on: [ZPM-006, ZPM-007, zpp#ZPP-008, zpt#ZPT-010]
  - owned_paths: README.md, verify/gates/gate_zpm_v4_pr_closure.sh
  - oracle: verify/gates/gate_zpm_v4_pr_closure.sh
  - tier: T2
  - budget: loc<400
  - est_loc: 160
  - estimate_basis: README.md sandbox & trajectory addendum (~35) + verify/gates/gate_zpm_v4_pr_closure.sh (~125)
  - canon: [C-ZPI-V4-PR-SPEC, C-LINGE-4PRS-LEARN]

- [x] [ZPM-009] Freeze v5 Complete Occam Teardown, `--solo`, 3-Tier Memory/Blob Offload, `pi`-Parity GPT/Codex & Visual Anti-Slop Canon (`blueprints/ZENPI_V5_REFACTOR_SPEC.md`, `Docs/learn/pi-codex-solo/`, `Docs/learn/v5-full-audit/V5_FULL_AUDIT_GRILL_RECEIPT.md`): pin 2-round Lead × Carbon (`Gemini Carbon (High)`) grill receipts + Round 3 forensic memory/GPT audit, 6-project 1:1 learn completeness/rejection audit (`pi-mono`, `codex`, `opencode_runtime`, `agent_comms`, `herdr`, `zenterm`/`linge-prs`), `20`-row `source_manifest.tsv`, 3-tier idle-vs-active memory + `MediaBlobStore` multimodal disk-offload contract, 8-point `pi`-equivalent GPT/OpenAI/Codex parity contract, `K0 = 0%` visual anti-slop contract, `SessionStore` 1-pass/`RecordSlot` perf targets, and zero-workbench `--solo` architecture; validate the 41-item stack, fresh Gantts, and dual-repo federation via `verify/gates/gate_zpm_v5_canon.sh`
  - layer: L0
  - learn_shard: false
  - depends_on: [ZPM-007]
  - owned_paths: blueprints/ZENPI_V5_REFACTOR_SPEC.md, blueprints/blueprint_stack.json, Docs/learn/pi-codex-solo/, Docs/learn/v5-full-audit/, verify/gates/gate_zpm_v5_canon.sh
  - oracle: verify/gates/gate_zpm_v5_canon.sh
  - tier: T0
  - budget: loc<1400
  - est_loc: 780
  - estimate_basis: blueprints/ZENPI_V5_REFACTOR_SPEC.md (~260) + Docs/learn/v5-full-audit/V5_FULL_AUDIT_GRILL_RECEIPT.md (~145) + Docs/learn/pi-codex-solo/ (~305) + verify/gates/gate_zpm_v5_canon.sh (~70)
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-PI-CODEX-SOLO-LEARN, C-V5-CARBON-GRILL]

- [ ] [ZPM-010] Finalize v5 CLI (`--solo` & `config.toml` `default_mode`), Delete Retired Modules, Slim Deps (`19 -> 17`) & Prove Full Perf/Memory/GPT/Anti-Slop Closure (`teardown`): drop 1-call `httpdate` and optionalize `rustls` under `remote` (+ `[dev-dependencies]`) in `Cargo.toml`/`Cargo.lock` while preserving `ring`/`getrandom`/`yaml_serde`, tightening `tools/bench_runtime.py` `normal_dependencies_max = 17` and updating `Docs/quality/runtime-budget-v2.md` with the 3-tier idle-vs-active memory, `32 MiB` mailbox, and `<= 12 MiB` `20 MiB`-multimodal peak-delta gates; hard-delete `src/folder_source.rs` (`485` LOC) and `src/directory_picker.rs` (`475` LOC) plus remove remaining `Zone`/`ZoneModels` across `src/view_model.rs`, `src/config.rs`, `src/core/`, `tests/config.rs`, and `tests/tui_directory_picker.rs`; wire `RunMode::Solo` (`--solo`, `--mode solo`) with fail-closed TTY check, `default_mode = "tui" | "solo"` config support, `ApprovalMode::ReadOnly` (preserving `ZPP-007` + `OC-002` child non-escalation), `BuiltinSelection { dag: true, session_mail: true }` + `default_dag_node = Some("main")`, and direct `crate::tui::solo::run_solo` dispatch; update `tests/mode_boundary.rs` (exact 3 modes) and `README.md` (documenting `--solo`, 3-tier memory/blob offload, and first-class `pi`-parity GPT/Codex usage); pass full closure gate (`G-RUST` default + `--all-features`, `tests/gpt_responses_parity.rs`, `tests/session_fast_open.rs`, `bench_runtime.py --near-cap` `<= 340 MiB` RSS, real `G-LOAD(2000)` `idle <= 5.50 MiB` & `after <= 7.00 MiB`, per-file prod LOC caps, `K0 = 0%`, zero-workbench imports in `src/tui/solo/`, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`)
  - layer: L4
  - teardown: true
  - depends_on: [ZPM-008, ZPM-009, zpp#ZPP-012, zpp#ZPP-013, zpo#ZPO-005, zpt#ZPT-013]
  - owned_paths: Cargo.toml, Cargo.lock, tools/bench_runtime.py, Docs/quality/runtime-budget-v2.md, src/lib.rs, src/view_model.rs, src/config.rs, src/core/, src/folder_source.rs, src/directory_picker.rs, tests/config.rs, tests/tui_directory_picker.rs, tests/mode_boundary.rs, README.md, verify/gates/gate_zpm_v5_closure.sh
  - oracle: verify/gates/gate_zpm_v5_closure.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 960
  - estimate_basis: Cargo.toml/bench_runtime/runtime-budget-v2 (~110) + hard-delete folder_source/directory_picker & Zone/ZoneModels removal (~240) + RunMode::Solo & default_mode CLI/config wiring (~170) + tests/mode_boundary/config/directory_picker & README (~230) + closure gate (~210)
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-PI-CODEX-SOLO-LEARN, C-V5-CARBON-GRILL]

## Decisions

- DECIDE zenpi_single_crate_module_boundaries=src_synergy_tui_ssh because `zenpi` ships as a fast single-binary Rust crate (`Cargo.toml`); enforcing `platform_root = src/synergy` and `leaf_roots = { tui: src/tui, ops: src/ssh }` via `validate_blueprint_stack.py boundaries` achieves strict `b3ehive v3.3` leaf isolation without breaking existing `src/*.rs` builds or Android `--features remote` packaging; else workspace-splitting `zenpi` first adds high churn before delivering user-facing TUI and SSH fixes.
- DECIDE unfreeze_v2_section_7_1_via_addendum=true because `Docs/Zenpi_Execution_Blueprint_v2.md` §7.1 previously froze BentoBox, Multi-Project/Worktree Tabs, and PTY Shell to ship the v2 headless core; keeping all v2 `[x]` items untouched and unfreezing §7.1 via a v3 Synergy Addendum honors historical receipts while unlocking the requested TUI + SSH overhaul.
- DECIDE preserve_headless_rss_ceiling=6_5_mib because `zenpi`'s core competitive edge is running `2,000` headless Rust `pi` agents at `~5.8 MiB` p99 idle RSS; `ZPM-003` gates `G-LOAD(2000)` so TUI craft and SSH transport modules add zero idle memory regression in `--mode headless`.
- DECIDE solo_is_headless_plus_thin_main_screen_shell=true because hiding panels inside `SynergyTuiShell`/`ProjectRuntimeHost` would still force `EnterAlternateScreen`, `EnableMouseCapture`, multi-project pools, and 28k LOC of workbench state (destroying native scrollback, copy/paste, and `pi`'s minimal ethos), whereas building `src/tui/solo/` (`<= 1,450` LOC) directly over `core::Agent` + `InlineTerminal` + reused pure widgets (`composer`, `approvals`, `palette`, `theme`) achieves true `pi`/`codex` craft with zero forked engine.
- DECIDE separate_idle_fleet_from_active_and_multimodal_memory=true because keeping `G-LOAD(2000)` idle RSS `<= 5.0 MiB` via lazy `0 B` working buffers while allocating generous active own-session (`4 MiB` async / `16–32 MiB` working window) + inter-session (`8 MiB` host comm ring / `32 MiB` streaming `SessionMailbox`) buffers and offloading large multimodal/mail blobs to `0600` disk files (`MediaBlobStore`) lets `zenpi` excel at both 2,000-agent fleets AND heavy single/multi-session multimodal coding with GPT-5/Codex.
