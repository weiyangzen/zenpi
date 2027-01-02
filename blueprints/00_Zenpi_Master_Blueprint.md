```yaml
blueprint_id: zpm
role: master
same_name_gantt: blueprints/00_Zenpi_Master_Gantt.md
stable_id_pattern: "^ZPM-[0-9]{3}$"
```

# Lower-Stack Master Blueprint — Zenpi v0.2.0 (`zenkit-labs-zenpi-synergy-v3`)

> **Role**: `master` (Child master blueprint for `zenpi`, coordinated under the parent federated master entry `../zenterm/blueprints/00_Master_Blueprint.md#MST-020` and `../zenterm/blueprints/federated_synergy_stack.json`).
> **Protocol**: `b3ehive v3.5` (Empirical LOC Budgets, `dag_ordered`, Zero `leaf -> leaf`, Zero `platform -> leaf`, Blocking Per-Item Oracles, Lean 4 `b3elean` Stack Certification, `harbor_storage=off` for in-repo bug-fix waves).
> **Status**: **v3 (`14/14 [x]`) + v4 Refactor (`12/12 [x]`) + v4.1 Linge 4-PR (`4/4 [x]`) + v5 Full Occam Teardown (`11/11 [x]`) + v6 Cross-Repo Tab/Page Profile + Asymmetric Non-Shrinking WORM `PROT_READ` Engine + Frozen `well-v1` Rubric (`100.0/100` Round 2) + Multi-Arch `raisin-slab` FFI & `raisin` ARM64/MikroTik Wave (`8/8 [x]` in `zenpi` + `22/22 [x]` in `../raisin` `97/97 [x]`, `19/19` Carbon Audit Locked) + v6.1 DeepSeek High-Concurrency Stream & Turn-Loop Resilience (`#21`–`#24`, `3/3 [x]` in `L10`–`L11`) — ALL `52/52 [x]` ACCEPTED**.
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
| C-ZPI-V6-MEM-PROFILE-SPEC | `blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md` | 2026-12-29-r2 | V | ZPM-011, ZPM-012, ZPP-014..017, ZPO-006, ZPT-014 |
| C-V6-CARBON-GRILL | `Docs/learn/v6-carbon-grill/V6_CARBON_GRILL_RECEIPT.md` | 2026-12-29 | V | ZPM-011, ZPM-012, ZPP-014..017, ZPO-006, ZPT-014 |
| C-V6-WELL-RUBRIC | `verify/rubrics/v6_rubric.json` | bac169ce01037d4b | V | ZPM-011, ZPM-012, ZPP-014..017, ZPO-006, ZPT-014 |
| C-RAISIN-ZENPI-SUB-SPEC | `../raisin/docs/V11_ZENPI_SHARED_MEM_BLUEPRINT.md` | zenpi-branch-r3-arm64 | V | ZPM-011, ZPM-012, ZPP-015, ZPP-017 |
| C-ZPI-V61-DEEPSEEK-SPEC | `blueprints/ZENPI_V6_1_DEEPSEEK_RESILIENCE_SPEC.md` | 2026-12-31 | V | ZPM-013, ZPP-018, ZPM-014 |
| C-ZPI-V62-GPT-RESPONSES-SPEC | `blueprints/ZENPI_V6_2_GPT_RESPONSES_PARITY_SPEC.md` | 2026-12-31 | V | ZPM-015, ZPP-019, ZPM-016 |
| C-ZPI-V67-HEADLESS-USAGE-SPEC | `blueprints/ZENPI_V6_7_HEADLESS_USAGE_SPEC.md` | 2027-01-01 | V | ZPM-025, ZPP-024..031, ZPM-026 |
| C-V67-CARBON-GRILL | `Docs/learn/v67-carbon-grill/V67_CARBON_GRILL_RECEIPT.md` | 2027-01-01 | V | ZPM-025, ZPP-024..031, ZPM-026 |
| C-RAISIN-V14-USAGE-SPEC | `../raisin/docs/V14_USAGE_LEDGER_PI_V3_BLUEPRINT.md` | 2027-01-01 | V | ZPM-025, ZPP-024, ZPM-026 |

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
  - depends_on: [zpt#ZPT-004, zpo#ZPO-003]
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
  - depends_on: [zpo#ZPO-004, zpt#ZPT-009]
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
  - depends_on: [ZPM-006, zpt#ZPT-010]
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

- [x] [ZPM-010] Finalize v5 CLI (`--solo` & `config.toml` `default_mode`), Delete Retired Modules, Slim Deps (`19 -> 17`) & Prove Full Perf/Memory/GPT/Anti-Slop Closure (`teardown`): drop 1-call `httpdate` and optionalize `rustls` under `remote` (+ `[dev-dependencies]`) in `Cargo.toml`/`Cargo.lock` while preserving `ring`/`getrandom`/`yaml_serde`, tightening `tools/bench_runtime.py` `normal_dependencies_max = 17` and updating `Docs/quality/runtime-budget-v2.md` with the 3-tier idle-vs-active memory, `32 MiB` mailbox, and `<= 12 MiB` `20 MiB`-multimodal peak-delta gates; hard-delete `src/folder_source.rs` (`485` LOC) and `src/directory_picker.rs` (`475` LOC) plus remove remaining `Zone`/`ZoneModels` across `src/view_model.rs`, `src/config.rs`, `src/core/`, `tests/config.rs`, and `tests/tui_directory_picker.rs`; wire `RunMode::Solo` (`--solo`, `--mode solo`) with fail-closed TTY check, `default_mode = "tui" | "solo"` config support, `ApprovalMode::ReadOnly` (preserving `ZPP-007` + `OC-002` child non-escalation), `BuiltinSelection { dag: true, session_mail: true }` + `default_dag_node = Some("main")`, and direct `crate::tui::solo::run_solo` dispatch; update `tests/mode_boundary.rs` (exact 3 modes) and `README.md` (documenting `--solo`, 3-tier memory/blob offload, and first-class `pi`-parity GPT/Codex usage); pass full closure gate (`G-RUST` default + `--all-features`, `tests/gpt_responses_parity.rs`, `tests/session_fast_open.rs`, `bench_runtime.py --near-cap` `<= 340 MiB` RSS, real `G-LOAD(2000)` `idle <= 5.50 MiB` & `after <= 7.00 MiB`, per-file prod LOC caps, `K0 = 0%`, zero-workbench imports in `src/tui/solo/`, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`)
  - layer: L4
  - teardown: true
  - depends_on: [ZPM-008, zpo#ZPO-005, zpt#ZPT-013]
  - owned_paths: Cargo.toml, Cargo.lock, tools/bench_runtime.py, Docs/quality/runtime-budget-v2.md, src/lib.rs, src/view_model.rs, src/config.rs, src/core/, src/folder_source.rs, src/directory_picker.rs, tests/config.rs, tests/tui_directory_picker.rs, tests/mode_boundary.rs, README.md, verify/gates/gate_zpm_v5_closure.sh
  - oracle: verify/gates/gate_zpm_v5_closure.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 960
  - estimate_basis: Cargo.toml/bench_runtime/runtime-budget-v2 (~110) + hard-delete folder_source/directory_picker & Zone/ZoneModels removal (~240) + RunMode::Solo & default_mode CLI/config wiring (~170) + tests/mode_boundary/config/directory_picker & README (~230) + closure gate (~210)
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-PI-CODEX-SOLO-LEARN, C-V5-CARBON-GRILL]

- [x] [ZPM-011] Freeze `zenpi` v6 Master Canon, Byte-Exact `SlabABI v1`, Frozen `well-v1` Cartesian Rubric, Carbon 19/19 Grill Lock-In, ARM64/MikroTik 128 MB Flash Addendum & Dual-Repo `b3elean` Gate (`blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md`, `blueprints/federated_raisin_zenpi_stack.json`, `Docs/learn/v6-carbon-grill/V6_CARBON_GRILL_RECEIPT.md`, `verify/rubrics/v6_{axes,rubric}.json`): freeze the 3-stage plan with all 13 `[P0-TRAP]`, 4 `[P1-ADJUST]`, and 2 `[P2-OPTIMIZE]` Carbon findings resolved plus Wave-24 Native ARM64 (`#24` -> `12/13` issues closed, freestanding `<= 256 KiB` static `aarch64` ELF64 for 128 MB MikroTik flash vs `4.5 MB` Rust, and Apple Silicon Mach-O `.o` FFI on `../raisin` branch `zenpi` leaving `main` untouched); lock the `21`-criterion / `17`-veto `well-v1` Cartesian rubric (`rubric_sha256: bac169ce01037d4ba83c5b1c995e3bb9aa62de59df421dc3605aed6e1795b452`); validate both repo stacks, boundaries (incl. `0` `x86 <-> arm` leaf imports), fresh Gantts, Rust `crate::{tui,ssh}` import boundaries, **`verify_lean.py self-check` + `verify_lean.py stack` on BOTH repos**, zero `.py` files + SPDX in `raisin`, cross-repo contract integrity, and `zenterm x zenpi` synergy via `verify/gates/gate_zpm_v6_canon.sh`
  - layer: L5
  - learn_shard: false
  - depends_on: [ZPM-010]
  - owned_paths: blueprints/ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md, blueprints/federated_raisin_zenpi_stack.json, blueprints/blueprint_stack.json, Docs/learn/v6-carbon-grill/, verify/rubrics/, verify/gates/gate_zpm_v6_canon.sh
  - oracle: verify/gates/gate_zpm_v6_canon.sh
  - tier: T0
  - budget: loc<1200
  - est_loc: 720
  - estimate_basis: ZENPI_V6_MEMORY_PROFILE_RAISIN_SPEC.md (~230) + V6_CARBON_GRILL_RECEIPT.md (~90) + v6_{axes,rubric}.json (~210) + federated_raisin_zenpi_stack.json & gate_zpm_v6_canon.sh (~190)
  - canon: [C-ZPI-V6-MEM-PROFILE-SPEC, C-V6-CARBON-GRILL, C-V6-WELL-RUBRIC, C-RAISIN-ZENPI-SUB-SPEC]

- [x] [ZPM-012] Wire v6 CLI (`zenpi profile`, `zenpi btw`), Multi-Arch `raisin-slab` FFI Bridge (`linux/x86_64` + `linux/aarch64` MikroTik + `macos/aarch64` Mach-O), AST Boundary Test, Frozen `well-v1` Rubric Scoring & Cross-Repo Closure (`teardown`): expose `zenpi profile list|show|set` and `zenpi btw --parent <session_id> <prompt>` in `src/main.rs` / `src/lib.rs`; add optional Cargo feature `raisin-slab` linking `../raisin`'s Lean-4-certified `raisin_slab_kernel.o` (`<= 6` GPRs/export) natively across **Linux `x86_64` (`x86#X86-023`), Linux `aarch64` (`arm#ARM-001`/`ARM-002`), AND macOS Apple Silicon `aarch64` Mach-O (`arm#ARM-003`)** via `build.rs` + audited `src/slab/ffi.rs` (`<= 120 LOC`) with clean zero-warning pure-Rust fallback on unsupported targets (preserving `cargo clippy/test --all-features` everywhere!) and `0`-byte differential parity across `10,000+` valid & corrupt-tail frames in `tests/v6_slab_interop.rs` + shared Lean `slab_abi_v1.tsv`; add full Rust `crate::{tui,ssh}` boundary check to `tests/mode_boundary.rs`; run `tools/bench_memory_ceiling.py` (`zpp#ZPP-017`) verifying `G-LOAD(2000)` `VmRSS <= 5.50 MiB`, `100%` clean prefix sharing, and Stage-1 ceiling receipt (`> 512 KiB/proc` multi-proc `Private_Dirty` or `128 MB` flash budget triggers Stage-2/3), score against frozen `verify/rubrics/v6_rubric.json` (`rubric-score --expected-sha bac169ce01037d4ba83c5b1c995e3bb9aa62de59df421dc3605aed6e1795b452`), emit single unified per-column medal Grand Table (`🏅 🥈 🥉`), update `README.md`, and pass `verify/gates/gate_zpm_v6_closure.sh` (full `G-RUST`, `verify_lean.py self-check` + `verify_lean.py stack`, `gate_zpm_v6_canon.sh`, and `../zenterm/verify/gates/gate_synergy_blueprints.sh`)
  - layer: L9
  - teardown: true
  - depends_on: [zpo#ZPO-006, zpt#ZPT-014]
  - owned_paths: Cargo.toml, Cargo.lock, build.rs, src/slab/ffi.rs, src/slab/mod.rs, src/main.rs, src/lib.rs, tests/mode_boundary.rs, tests/v6_slab_interop.rs, README.md, verify/gates/gate_zpm_v6_closure.sh
  - oracle: verify/gates/gate_zpm_v6_closure.sh
  - tier: T2
  - budget: loc<1600
  - est_loc: 860
  - estimate_basis: Cargo.toml/build.rs/src/slab/ffi.rs multi-arch FFI (~240) + src/main.rs/lib.rs CLI wiring (~140) + tests/{mode_boundary,v6_slab_interop}.rs (~280) + README.md & gate_zpm_v6_closure.sh (~200)
  - capability: [tab-page-layered-profiles, prot-read-lineage-extent, lazy-slab-turnview-wire, two-tier-btw-roslab, ssh-profile-remote-btw, raisin-slab-ffi-bridge]
  - canon: [C-ZPI-V6-MEM-PROFILE-SPEC, C-V6-CARBON-GRILL, C-V6-WELL-RUBRIC, C-RAISIN-ZENPI-SUB-SPEC]

- [x] [ZPM-013] Freeze v6.1 DeepSeek High-Concurrency Resilience Canon & Upgrade Stack Governance to `b3ehive v3.5` (`blueprints/ZENPI_V6_1_DEEPSEEK_RESILIENCE_SPEC.md`, `blueprints/blueprint_stack.json`, `verify/gates/gate_zpm_v61_canon.sh`): freeze exact contracts for production GitHub Issues `#21` (trailing no-op post-`finish_reason` choice chunk), `#22` (`512 KiB` `MAX_REASONING_BYTES`, O(N) incremental fold, and `64 KiB` display-preview cap preserving `MAX_SESSION_RECORD_BYTES = 1 MiB` safety), `#23` (`deepseek-chat` and `deepseek-v4.1-flash` builtin catalog entries), and `#24` (recoverable `InvalidArguments` malformed tool-call errors, Turn-0 `StopReason::Length` reasoning preservation, and `model_overrides.max_output_tokens > 8192` wire forwarding); extend `blueprint_stack.json` with `L10`/`L11` and `deepseek-stream-resilience`; validate strict budgets, Rust import boundaries, fresh Gantts, Lean 4 `b3elean` stack certification, and cross-repo synergy federation via `verify/gates/gate_zpm_v61_canon.sh`
  - layer: L10
  - learn_shard: false
  - depends_on: [ZPM-012]
  - owned_paths: blueprints/ZENPI_V6_1_DEEPSEEK_RESILIENCE_SPEC.md, blueprints/blueprint_stack.json, verify/gates/gate_zpm_v61_canon.sh
  - oracle: verify/gates/gate_zpm_v61_canon.sh
  - tier: T0
  - budget: loc<500
  - est_loc: 230
  - estimate_basis: blueprints/ZENPI_V6_1_DEEPSEEK_RESILIENCE_SPEC.md (~150) + blueprint_stack.json delta (~10) + verify/gates/gate_zpm_v61_canon.sh (~70)
  - canon: [C-ZPI-V61-DEEPSEEK-SPEC]

- [x] [ZPM-014] Finalize v6.1 DeepSeek High-Concurrency Resilience Closure & Full Verification Gate (`verify/gates/gate_zpm_v61_deepseek_closure.sh`): prove full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), execute `gate_zpp_v61_deepseek.sh` (`tests/deepseek_chat_resilience.rs`, `tests/stage1_chat_stream.rs`, `tests/pi_kernel_parity.rs`, `tests/empty_final_answer.rs`, `tests/length_truncation.rs`, `tests/stage1_model_registry.rs`, `tests/stage1_semantic_compaction.rs`), verify zero dependency bloat (`normal_dependencies <= 17`, `0` `tokio`), pass `gate_zpm_v61_canon.sh`, `gate_zpm_v6_canon.sh`, Lean 4 `b3elean` stack certification, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L11
  - teardown: true
  - depends_on: [zpp#ZPP-018]
  - owned_paths: verify/gates/gate_zpm_v61_deepseek_closure.sh
  - oracle: verify/gates/gate_zpm_v61_deepseek_closure.sh
  - tier: T2
  - budget: loc<250
  - est_loc: 95
  - estimate_basis: verify/gates/gate_zpm_v61_deepseek_closure.sh (~95)
  - capability: [deepseek-stream-resilience]
  - canon: [C-ZPI-V61-DEEPSEEK-SPEC]

- [x] [ZPM-015] Freeze v6.2 GPT/OpenAI Responses Tool-Schema & Malformed-Call Resilience Canon (`blueprints/ZENPI_V6_2_GPT_RESPONSES_PARITY_SPEC.md`, `blueprints/blueprint_stack.json`, `.gitignore`, `verify/gates/gate_zpm_v62_canon.sh`): freeze exact contracts for GitHub Issue `#25` (emit `"strict": false` on Responses function tools to eliminate GPT-6.2 `edit_file` CFG deadlock, harden `parse_edit_hunks()` against `null`/empty-placeholder union fields while preserving real conflict rejection, mirror `#24`'s host-owned `MALFORMED_TOOL_CALL_ANNOTATION` recovery into `src/protocols/responses.rs`, register `gpt-6.2`/`gpt-6.2-sol`/`gpt-6.2-astra` in `ModelRegistry`), set `harbor_storage=local` (gitignored `/.harbor/`), extend `blueprint_stack.json` with `L12`/`L13` and `gpt-responses-tool-resilience`, and validate strict budgets, boundaries, Gantts, Lean 4 `b3elean`, and cross-repo synergy via `verify/gates/gate_zpm_v62_canon.sh`
  - layer: L12
  - learn_shard: false
  - depends_on: [ZPM-014]
  - owned_paths: blueprints/ZENPI_V6_2_GPT_RESPONSES_PARITY_SPEC.md, blueprints/blueprint_stack.json, .gitignore, verify/gates/gate_zpm_v62_canon.sh
  - oracle: verify/gates/gate_zpm_v62_canon.sh
  - tier: T0
  - budget: loc<450
  - est_loc: 180
  - estimate_basis: ZENPI_V6_2_GPT_RESPONSES_PARITY_SPEC.md (~90) + blueprint_stack.json/.gitignore (~20) + gate_zpm_v62_canon.sh (~70)
  - canon: [C-ZPI-V62-GPT-RESPONSES-SPEC]

- [x] [ZPM-016] Finalize v6.2 GPT Responses Tool Resilience Closure, Full `G-RUST` & Local `b3ehive v3.5` Harbor Trace Verification (`verify/gates/gate_zpm_v62_closure.sh`): prove full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), execute `gate_zpp_v62_gpt_responses.sh` (`tests/gpt_responses_tool_resilience.rs`, `tests/gpt_responses_parity.rs`, `tests/solo_subagent_mail.rs`, `tests/deepseek_chat_resilience.rs`, `tests/stage1_model_registry.rs`), verify static invariants (`normal_dependencies <= 17`, `0` `tokio`, `src/protocols/responses.rs <= 1800` LOC, zero `.harbor/` tracked in git), and pass `gate_zpm_v62_canon.sh`, `gate_zpm_v61_canon.sh`, Lean 4 `b3elean`, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L13
  - teardown: true
  - depends_on: [zpp#ZPP-019]
  - owned_paths: verify/gates/gate_zpm_v62_closure.sh
  - oracle: verify/gates/gate_zpm_v62_closure.sh
  - tier: T2
  - budget: loc<250
  - est_loc: 95
  - estimate_basis: verify/gates/gate_zpm_v62_closure.sh (~95)
  - capability: [gpt-responses-tool-resilience]
  - canon: [C-ZPI-V62-GPT-RESPONSES-SPEC]

- [x] [ZPM-017] Freeze v6.3 Multi-Hunk `edit_file` Governance Budget & Early Auto-Compaction Resilience Canon (`blueprints/ZENPI_V6_3_MULTIHUNK_COMPACTION_SPEC.md`, `blueprints/blueprint_stack.json`, `verify/gates/gate_zpm_v63_canon.sh`): freeze exact contracts for GitHub Issue `#26` (sum multi-hunk `edits[].new` byte lengths in `workspace_write_budget_bytes()`, return recoverable `ToolErrorCode::InvalidArguments` for malformed built-in `write_file`/`edit_file` args while keeping third-party `WorkspaceWrite` tools fail-closed, honor explicit `model_overrides.max_output_tokens` in compaction, and gracefully retain the previous checkpoint on optional `!required` active-turn early compaction summary failures while preserving fail-closed manual `/compact` and required over-budget compaction), set `harbor_storage=local`, extend `blueprint_stack.json` with `L14`/`L15` and `multihunk-edit-compaction-resilience`, and validate via `verify/gates/gate_zpm_v63_canon.sh`
  - layer: L14
  - learn_shard: false
  - depends_on: [ZPM-016]
  - owned_paths: blueprints/ZENPI_V6_3_MULTIHUNK_COMPACTION_SPEC.md, blueprints/blueprint_stack.json, verify/gates/gate_zpm_v63_canon.sh
  - oracle: verify/gates/gate_zpm_v63_canon.sh
  - tier: T0
  - budget: loc<400
  - est_loc: 150
  - estimate_basis: ZENPI_V6_3_MULTIHUNK_COMPACTION_SPEC.md (~75) + blueprint_stack.json (~10) + gate_zpm_v63_canon.sh (~65)
  - canon: [C-ZPI-V63-MULTIHUNK-COMPACTION-SPEC]

- [x] [ZPM-018] Finalize v6.3 Multi-Hunk `edit_file` & Auto-Compaction Resilience Closure, Full `G-RUST` & Local `b3ehive v3.5` Harbor Trace Verification (`verify/gates/gate_zpm_v63_closure.sh`): prove full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), execute `gate_zpp_v63_multihunk_compaction.sh` (`tests/multihunk_edit_compaction_resilience.rs`, `tests/stage1_semantic_compaction.rs`, `tests/gpt_responses_tool_resilience.rs`, `tests/solo_subagent_mail.rs`, `tests/deepseek_chat_resilience.rs`), verify static invariants (`normal_dependencies <= 17`, `0` `tokio`, `tools_exec.rs`/`compaction.rs <= 1800` LOC, `0` `.harbor/` tracked in git), and pass `gate_zpm_v63_canon.sh`, `gate_zpm_v62_canon.sh`, Lean 4 `b3elean`, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L15
  - teardown: true
  - depends_on: [zpp#ZPP-020]
  - owned_paths: verify/gates/gate_zpm_v63_closure.sh
  - oracle: verify/gates/gate_zpm_v63_closure.sh
  - tier: T2
  - budget: loc<250
  - est_loc: 95
  - estimate_basis: verify/gates/gate_zpm_v63_closure.sh (~95)
  - capability: [multihunk-edit-compaction-resilience]
  - canon: [C-ZPI-V63-MULTIHUNK-COMPACTION-SPEC]

- [x] [ZPM-019] Freeze v6.4 Long-Reasoning Bounds, Full Model Context Windows & Accurate Token Estimation Canon (`blueprints/ZENPI_V6_4_CONTEXT_REASONING_SPEC.md`, `blueprints/blueprint_stack.json`, `verify/gates/gate_zpm_v64_canon.sh`): freeze exact contracts for GitHub Issue `#27` (raise Responses reasoning bounds to `256` items / `768 KiB` with `id`-less value dedup, `64 KiB` display cap, and graceful omission of oversized fresh opaque blobs while keeping replay fail-closed; track `context_budget_explicit` on `Agent` so default sessions inherit full `272K`/`200K`/`1M` model context windows; exclude opaque `encrypted_content` ciphertext and duplicate tool audit metadata from `estimate_single_turn_bytes()`), set `harbor_storage=local`, extend `blueprint_stack.json` with `L16`/`L17` and `long-reasoning-context-accuracy`, and validate via `verify/gates/gate_zpm_v64_canon.sh`
  - layer: L16
  - learn_shard: false
  - depends_on: [ZPM-018]
  - owned_paths: blueprints/ZENPI_V6_4_CONTEXT_REASONING_SPEC.md, blueprints/blueprint_stack.json, verify/gates/gate_zpm_v64_canon.sh
  - oracle: verify/gates/gate_zpm_v64_canon.sh
  - tier: T0
  - budget: loc<400
  - est_loc: 150
  - estimate_basis: ZENPI_V6_4_CONTEXT_REASONING_SPEC.md (~75) + blueprint_stack.json (~10) + gate_zpm_v64_canon.sh (~65)
  - canon: [C-ZPI-V64-CONTEXT-REASONING-SPEC]

- [x] [ZPM-020] Finalize v6.4 Long-Reasoning & Context-Budget Closure, Full `G-RUST` & Local `b3ehive v3.5` Harbor Trace Verification (`verify/gates/gate_zpm_v64_closure.sh`): prove full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), execute `gate_zpp_v64_context_reasoning.sh` (`tests/long_reasoning_context_bounds.rs`, `tests/gpt_responses_parity.rs`, `tests/gpt_responses_tool_resilience.rs`, `tests/stage1_semantic_compaction.rs`, `tests/stage1_model_registry.rs`), verify static invariants (`normal_dependencies <= 17`, `0` `tokio`, `responses.rs`/`context.rs`/`compaction.rs <= 1800` LOC, `0` `.harbor/` tracked in git), and pass `gate_zpm_v64_canon.sh`, `gate_zpm_v63_canon.sh`, Lean 4 `b3elean`, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L17
  - teardown: true
  - depends_on: [zpp#ZPP-021]
  - owned_paths: verify/gates/gate_zpm_v64_closure.sh
  - oracle: verify/gates/gate_zpm_v64_closure.sh
  - tier: T2
  - budget: loc<250
  - est_loc: 95
  - estimate_basis: verify/gates/gate_zpm_v64_closure.sh (~95)
  - capability: [long-reasoning-context-accuracy]
  - canon: [C-ZPI-V64-CONTEXT-REASONING-SPEC]

- [x] [ZPM-021] Freeze v6.5 Transient Responses Stream Retry Resilience Canon (`blueprints/ZENPI_V6_5_STREAM_RETRY_SPEC.md`, `blueprints/blueprint_stack.json`, `verify/gates/gate_zpm_v65_canon.sh`): freeze exact contracts for GitHub Issue `#28` (classify transient Responses SSE `response.failed` / `error` payloads such as `"request blocked"`, `"stream disconnected"`, `"concurrency limit exceeded"`, `"bad gateway"`, `"gateway timeout"`, `"too many requests"`, `"model_unavailable"`, `"no available accounts"` as retryable `BackendError::StreamTransient` with a bounded `1_000ms` backoff floor on edge/quota markers while keeping permanent `invalid_request_error`/`invalid_prompt` and post-delta errors strictly fail-closed), set `harbor_storage=local`, extend `blueprint_stack.json` with `L18`/`L19` and `stream-transient-retry-resilience`, and validate via `verify/gates/gate_zpm_v65_canon.sh`
  - layer: L18
  - learn_shard: false
  - depends_on: [ZPM-020]
  - owned_paths: blueprints/ZENPI_V6_5_STREAM_RETRY_SPEC.md, blueprints/blueprint_stack.json, verify/gates/gate_zpm_v65_canon.sh
  - oracle: verify/gates/gate_zpm_v65_canon.sh
  - tier: T0
  - budget: loc<400
  - est_loc: 140
  - estimate_basis: ZENPI_V6_5_STREAM_RETRY_SPEC.md (~55) + blueprint_stack.json (~10) + gate_zpm_v65_canon.sh (~35) + blueprint entries (~40)
  - canon: [C-ZPI-V65-STREAM-RETRY-SPEC]

- [x] [ZPM-022] Finalize v6.5 Transient Stream Retry Closure, Full `G-RUST` & Local `b3ehive v3.5` Harbor Trace Verification (`verify/gates/gate_zpm_v65_closure.sh`): prove full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), execute `gate_zpp_v65_stream_retry.sh` (`tests/responses_stream_transient_retry.rs`, `tests/long_reasoning_context_bounds.rs`, `tests/pi_kernel_parity.rs`), verify static invariants (`normal_dependencies <= 17`, `0` `tokio`, `0` `.harbor/` tracked in git), and pass `gate_zpm_v65_canon.sh`, `gate_zpm_v64_canon.sh`, Lean 4 `b3elean`, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L19
  - teardown: true
  - depends_on: [zpp#ZPP-022]
  - owned_paths: verify/gates/gate_zpm_v65_closure.sh
  - oracle: verify/gates/gate_zpm_v65_closure.sh
  - tier: T2
  - budget: loc<250
  - est_loc: 90
  - estimate_basis: verify/gates/gate_zpm_v65_closure.sh (~55)
  - capability: [stream-transient-retry-resilience]
  - canon: [C-ZPI-V65-STREAM-RETRY-SPEC]

- [x] [ZPM-023] Freeze v6.6 Chat Completions `finish_reason="repeat"` Resilience Canon (`blueprints/ZENPI_V6_6_CHAT_REPEAT_FINISH_SPEC.md`, `blueprints/blueprint_stack.json`, `verify/gates/gate_zpm_v66_canon.sh`): freeze exact contracts for GitHub Issue `#30` (accept Kimi / Moonshot OpenAI Chat Completions `"finish_reason": "repeat"` as a valid truncated terminal mapped to `StopReason::Length` in both SSE streaming and non-streaming JSON paths while preserving exact `chat_finish_reason` annotation, preventing execution of any tool call emitted under `"repeat"`, and keeping `"content_filter"` and arbitrary unknown finish reasons strictly fail-closed), set `harbor_storage=local`, extend `blueprint_stack.json` with `L20`/`L21` and `chat-repeat-finish-resilience`, and validate via `verify/gates/gate_zpm_v66_canon.sh`
  - layer: L20
  - learn_shard: false
  - depends_on: [ZPM-022]
  - owned_paths: blueprints/ZENPI_V6_6_CHAT_REPEAT_FINISH_SPEC.md, blueprints/blueprint_stack.json, verify/gates/gate_zpm_v66_canon.sh
  - oracle: verify/gates/gate_zpm_v66_canon.sh
  - tier: T0
  - budget: loc<400
  - est_loc: 140
  - estimate_basis: ZENPI_V6_6_CHAT_REPEAT_FINISH_SPEC.md (~40) + blueprint_stack.json (~10) + gate_zpm_v66_canon.sh (~35) + blueprint entries (~55)
  - canon: [C-ZPI-V66-CHAT-REPEAT-SPEC]

- [x] [ZPM-024] Finalize v6.6 Chat Repeat Finish Resilience Closure, Full `G-RUST` & Local `b3ehive v3.5` Harbor Trace Verification (`verify/gates/gate_zpm_v66_closure.sh`): prove full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), execute `gate_zpp_v66_chat_repeat.sh` (`tests/chat_repeat_finish_resilience.rs`, `tests/deepseek_chat_resilience.rs`, `tests/pi_kernel_parity.rs`), verify static invariants (`normal_dependencies <= 17`, `0` `tokio`, `0` `.harbor/` tracked in git), and pass `gate_zpm_v66_canon.sh`, `gate_zpm_v65_canon.sh`, Lean 4 `b3elean`, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L21
  - teardown: true
  - depends_on: [zpp#ZPP-023]
  - owned_paths: verify/gates/gate_zpm_v66_closure.sh
  - oracle: verify/gates/gate_zpm_v66_closure.sh
  - tier: T2
  - budget: loc<250
  - est_loc: 90
  - estimate_basis: verify/gates/gate_zpm_v66_closure.sh (~55)
  - capability: [chat-repeat-finish-resilience]
  - canon: [C-ZPI-V66-CHAT-REPEAT-SPEC]

- [x] [ZPM-025] Freeze v6.7 Zenwork Headless Engine Parity (`#29`) & Dual Rust/RaisinLang Pi-v3 Usage Ledger Canon (`blueprints/ZENPI_V6_7_HEADLESS_USAGE_SPEC.md`, `Docs/learn/v67-carbon-grill/V67_CARBON_GRILL_RECEIPT.md`, `blueprints/blueprint_stack.json`, `verify/gates/gate_zpm_v67_canon.sh`): freeze all `8/8` Carbon (`Gemini Carbon (High)`) `[P0-TRAP]` lock-ins, zero-crate Windows native support, stdin-only dynamic `configure`, WORM-safe history hydration/fork/rewind, full-dimension `model_usage`/`turn_usage`/`tool_usage` + 8-category input breakdown, lock-free-of-`Mutex<Agent>` `HostToolBridge`, runtime permission switching & hooks, host-staged multimodal attachments, unified reasoning/subagent/bg-task/compaction events, zero-DOM `--slim-events`, pinned-active multi-session LRU routing, and dual Rust/RaisinLang (`<= 5`-GPR C-ABI, zero-arena, zero-JS) Pi-v3 usage-only ledger (`../raisin` Wave-25 `M-028`..`M-029`); validate both repos, Gantts, Lean 4 `b3elean` x2 & 3-repo federation via `verify/gates/gate_zpm_v67_canon.sh`
  - layer: L22
  - learn_shard: false
  - depends_on: [ZPM-024]
  - owned_paths: blueprints/ZENPI_V6_7_HEADLESS_USAGE_SPEC.md, Docs/learn/v67-carbon-grill/, blueprints/blueprint_stack.json, verify/gates/gate_zpm_v67_canon.sh
  - oracle: verify/gates/gate_zpm_v67_canon.sh
  - tier: T0
  - budget: loc<600
  - est_loc: 280
  - estimate_basis: ZENPI_V6_7_HEADLESS_USAGE_SPEC.md (~110) + V67_CARBON_GRILL_RECEIPT.md (~75) + blueprint_stack.json (~15) + gate_zpm_v67_canon.sh (~80)
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL, C-RAISIN-V14-USAGE-SPEC]

- [x] [ZPM-026] Finalize v6.7 Zenwork Headless Parity (`#29`) & Dual Rust/RaisinLang Usage Ledger Closure (`README.md`, `verify/gates/gate_zpm_v67_closure.sh`, `teardown`): document `zenpi usage`, `usage_ledger`, Windows native execution, and Headless v2/v3 Zenwork engine capabilities in `README.md`; prove full `G-RUST` (`fmt`, `clippy` default & `--all-features`, full `cargo test --all-targets`), `--features raisin-slab` live native Mach-O/ELF `10,000`-record `0`-byte differential usage ledger parity, `tools/check_modes.py`, all `gate_zpp_v67_*` platform oracles, static invariants (`normal_dependencies <= 17`, `0` `tokio`/`memmap2`/`windows-sys`, `src/slab/ffi.rs <= 120`, `src/slab/usage_ffi.rs <= 60`, `src/headless/*.rs <= 1,600` prod LOC, `src/core/{turn_loop,tools_exec}.rs` & new modules `<= 1,800` LOC, `0` forbidden-vendor tokens), `gate_zpm_v67_canon.sh`, `gate_zpm_v6_canon.sh`, `../raisin/verify/gates/M-029.sh`, `b3elean` x2, and `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L25
  - teardown: true
  - depends_on: [zpp#ZPP-031]
  - owned_paths: README.md, verify/gates/gate_zpm_v67_closure.sh
  - oracle: verify/gates/gate_zpm_v67_closure.sh
  - tier: T2
  - budget: loc<350
  - est_loc: 180
  - estimate_basis: README.md v6.7 addendum (~55) + verify/gates/gate_zpm_v67_closure.sh (~125)
  - capability: [usage-ledger-pi-v3-dual, windows-native-headless, zenwork-headless-v3-parity]
  - canon: [C-ZPI-V67-HEADLESS-USAGE-SPEC, C-V67-CARBON-GRILL, C-RAISIN-V14-USAGE-SPEC]

- [x] [ZPM-027] Freeze v6.8 Chat Completions `finish_reason="abort"` Resilience Canon (`blueprints/ZENPI_V6_8_CHAT_ABORT_FINISH_SPEC.md`, `blueprints/blueprint_stack.json`, `verify/gates/gate_zpm_v68_canon.sh`): freeze exact contracts for GitHub Issue `#31` (accept vLLM/GonkaRouter `"finish_reason": "abort"` as truncated `StopReason::Length` across both SSE streaming and non-streaming Chat Completions JSON, preserve exact `{"type":"chat_finish_reason","finish_reason":"abort"}` annotation, refuse partial/in-flight tool calls without dispatch so multi-turn agents recover cleanly, keep reasoning-only `"abort"` turns alive via `StopReason::Length`, and preserve strict fail-closed rejection of `"content_filter"` and arbitrary unknown finish reasons), set `harbor_storage=local`, extend `blueprint_stack.json` with `L26`/`L27` and `chat-abort-finish-resilience`, and validate via `verify/gates/gate_zpm_v68_canon.sh`
  - layer: L26
  - learn_shard: false
  - depends_on: [ZPM-026]
  - owned_paths: blueprints/ZENPI_V6_8_CHAT_ABORT_FINISH_SPEC.md, blueprints/blueprint_stack.json, verify/gates/gate_zpm_v68_canon.sh
  - oracle: verify/gates/gate_zpm_v68_canon.sh
  - tier: T0
  - budget: loc<400
  - est_loc: 140
  - estimate_basis: ZENPI_V6_8_CHAT_ABORT_FINISH_SPEC.md (~35) + blueprint_stack.json (~10) + gate_zpm_v68_canon.sh (~35) + blueprint entries (~60)
  - canon: [C-ZPI-V68-CHAT-ABORT-SPEC]

- [x] [ZPM-028] Finalize v6.8 Chat Abort Finish Resilience Closure, Full `G-RUST` & Local `b3ehive v3.5` Harbor Trace Verification (`verify/gates/gate_zpm_v68_closure.sh`): prove full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), execute `gate_zpp_v68_chat_abort.sh` (`tests/chat_abort_finish_resilience.rs`, `tests/chat_repeat_finish_resilience.rs`, `tests/deepseek_chat_resilience.rs`, `tests/pi_kernel_parity.rs`), verify static invariants (`normal_dependencies <= 17`, `0` `tokio`, `0` `.harbor/` tracked in git), and pass `gate_zpm_v68_canon.sh`, `gate_zpm_v66_canon.sh`, Lean 4 `b3elean`, and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`
  - layer: L27
  - teardown: true
  - depends_on: [zpp#ZPP-032]
  - owned_paths: verify/gates/gate_zpm_v68_closure.sh
  - oracle: verify/gates/gate_zpm_v68_closure.sh
  - tier: T2
  - budget: loc<250
  - est_loc: 90
  - estimate_basis: verify/gates/gate_zpm_v68_closure.sh (~55)
  - capability: [chat-abort-finish-resilience]
  - canon: [C-ZPI-V68-CHAT-ABORT-SPEC]

- [x] [ZPM-029] Freeze v6.9 Zenwork `#29` E2E Parity Fixes, Windows Native & CI/Release Hardening Canon (`blueprints/ZENPI_V6_9_ZENWORK_FIX_RELEASE_SPEC.md`, `blueprints/blueprint_stack.json`, `verify/gates/gate_zpm_v69_canon.sh`): freeze exact `b3ehive v3.5.1` contracts for Issue `#29` comment `8307962577` (diskless cold-start `--mode headless` awaiting stdin `configure`, dual flat/nested wire compatibility for `set_permission_mode`/`tool_delegate_response`/`tool_hook_response`/`session_router`, `compaction_hydrated` context injection, `model_usage` `provider_id`/`reasoning_level` attribution, instant `wake_host()` eliminating 1s bridge latency, multi-session `register` + `session_id` routing, subagent lifecycle & cancel wiring, non-destructive `fork`, Windows `Win32JobObject` `Send` + EOF pipe drain + `pwsh` probe + progress callback, Rust 1.101 Clippy fixes, Android `PaletteTest` sync, Windows `core.longpaths` CI/release fix & retired `macos-13` replacement), set `harbor_storage=local`, extend `blueprint_stack.json` with `L28`/`L29`/`L30`, and validate via `verify/gates/gate_zpm_v69_canon.sh`
  - layer: L28
  - learn_shard: false
  - depends_on: [ZPM-028]
  - owned_paths: blueprints/ZENPI_V6_9_ZENWORK_FIX_RELEASE_SPEC.md, blueprints/blueprint_stack.json, verify/gates/gate_zpm_v69_canon.sh
  - oracle: verify/gates/gate_zpm_v69_canon.sh
  - tier: T0
  - budget: loc<450
  - est_loc: 210
  - estimate_basis: ZENPI_V6_9_ZENWORK_FIX_RELEASE_SPEC.md (~95) + blueprint_stack.json (~10) + gate_zpm_v69_canon.sh (~35) + blueprint entries (~70)
  - canon: [C-ZPI-V69-ZENWORK-FIX-RELEASE-SPEC]

- [x] [ZPM-030] Finalize v6.9 Zenwork Parity, Windows/CI/Release Hardening Closure & Local `b3ehive v3.5.1` Strict Harbor Archive (`verify/gates/gate_zpm_v69_closure.sh`): prove full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, `cargo test --all-targets --locked`), execute `gate_zpp_v69_headless_fixes.sh`, `gate_zpp_v69_win_ci_release.sh`, `gate_zpm_v69_canon.sh`, `gate_zpm_v68_canon.sh`, `tools/check_modes.py`, and production `tools/release.sh` archive + SHA-256 + SBOM verification, enforce static invariants (`normal_dependencies <= 17`, `0` `tokio`/`memmap2`/`windows-sys`, `src/headless/*.rs <= 1,600` LOC, `0` `.harbor/` tracked in git), pass Lean 4 `b3elean` + dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh`, seal `.harbor/zenpi_v69_zenwork_fix_release` (`validate --strict-posttrain`), verify GitHub CI green, and cut verified GitHub Release
  - layer: L30
  - teardown: true
  - depends_on: [zpp#ZPP-034]
  - owned_paths: verify/gates/gate_zpm_v69_closure.sh
  - oracle: verify/gates/gate_zpm_v69_closure.sh
  - tier: T2
  - budget: loc<300
  - est_loc: 110
  - estimate_basis: verify/gates/gate_zpm_v69_closure.sh (~110)
  - capability: [headless-diskless-coldstart-parity, win32-ci-release-hardening]
  - canon: [C-ZPI-V69-ZENWORK-FIX-RELEASE-SPEC]

## Decisions

- DECIDE zenpi_v69_diskless_headless_and_dual_wire_compat=true because desktop hosts like Zenwork launch `zenpi --mode headless` with empty `HOME` and inject credentials strictly over stdin `configure`, and existing contract consumers may send either flat or nested payloads for `set_permission_mode`, `tool_delegate_response`, `tool_hook_response`, and `session_router`; starting `--mode headless` with an `UnconfiguredBackend` (returning `provider_not_configured` if prompted before `configure` while keeping TUI/Solo fail-closed) and accepting both flat and nested wire forms preserves 100% backward compatibility while unblocking Zenwork E2E integration (`#29`).
- DECIDE harbor_storage_local_for_v69_zenwork_fix_release=true because operator policy for `v6.9` mandates `b3ehive v3.5.1` local Harbor recording at `.harbor/zenpi_v69_zenwork_fix_release` with lossless `ATIF v2` and `--strict-posttrain` capsule validation (strictly gitignored via `/.harbor/`).

- DECIDE zenpi_single_crate_module_boundaries=src_synergy_tui_ssh because `zenpi` ships as a fast single-binary Rust crate (`Cargo.toml`); enforcing `platform_root = src/synergy` and `leaf_roots = { tui: src/tui, ops: src/ssh }` via `validate_blueprint_stack.py boundaries` achieves strict `b3ehive v3.3` leaf isolation without breaking existing `src/*.rs` builds or Android `--features remote` packaging; else workspace-splitting `zenpi` first adds high churn before delivering user-facing TUI and SSH fixes.
- DECIDE unfreeze_v2_section_7_1_via_addendum=true because `Docs/Zenpi_Execution_Blueprint_v2.md` §7.1 previously froze BentoBox, Multi-Project/Worktree Tabs, and PTY Shell to ship the v2 headless core; keeping all v2 `[x]` items untouched and unfreezing §7.1 via a v3 Synergy Addendum honors historical receipts while unlocking the requested TUI + SSH overhaul.
- DECIDE preserve_headless_rss_ceiling=6_5_mib because `zenpi`'s core competitive edge is running `2,000` headless Rust `pi` agents at `~5.8 MiB` p99 idle RSS; `ZPM-003` gates `G-LOAD(2000)` so TUI craft and SSH transport modules add zero idle memory regression in `--mode headless`.
- DECIDE solo_is_headless_plus_thin_main_screen_shell=true because hiding panels inside `SynergyTuiShell`/`ProjectRuntimeHost` would still force `EnterAlternateScreen`, `EnableMouseCapture`, multi-project pools, and 28k LOC of workbench state (destroying native scrollback, copy/paste, and `pi`'s minimal ethos), whereas building `src/tui/solo/` (`<= 1,450` LOC) directly over `core::Agent` + `InlineTerminal` + reused pure widgets (`composer`, `approvals`, `palette`, `theme`) achieves true `pi`/`codex` craft with zero forked engine.
- DECIDE separate_idle_fleet_from_active_and_multimodal_memory=true because keeping `G-LOAD(2000)` idle RSS `<= 5.0 MiB` via lazy `0 B` working buffers while allocating generous active own-session (`4 MiB` async / `16–32 MiB` working window) + inter-session (`8 MiB` host comm ring / `32 MiB` streaming `SessionMailbox`) buffers and offloading large multimodal/mail blobs to `0600` disk files (`MediaBlobStore`) lets `zenpi` excel at both 2,000-agent fleets AND heavy single/multi-session multimodal coding with GPT-5/Codex.
- DECIDE push_rust_prot_read_to_limit_before_raisin_escalation=true because Stage 1 (`ZPP-014..016`, `ZPT-014`) delivers immediate zero-OS-mod gains (`~24 KiB` in-process `/btw` prefix RSS and `100%` physical prefix page sharing via asymmetric WORM `PROT_READ|MAP_SHARED`) while producing the exact empirical multi-process RSS floor (`~3–6 MiB/proc`) that justifies Stage 2 (`raisin_slab_kernel.o` FFI) and Stage 3 (Zygote `raisin-pi`) on `../raisin`'s isolated `zenpi` branch without risking `raisin/main`.
- DECIDE tab_page_layered_profile_with_lazy_hibernation=true because `zenpi` workspaces mirror `zenterm`'s L1 Tab / L2 Page hierarchy, and resolving sparse `Global -> L1 Tab -> L2 Page` overlays with 3-state `PageResidency::{Active, BusyBackground, Hibernated}`, allowlisted key-only `env_refs`, and non-escalating `ApprovalMode` (preserved across SSH reconnects in `ZPO-006`) keeps 50+ cold pages under `<= 128 KiB` dirty RAM without ever losing live streaming turns, approvals, or pinned `/btw` questions.
- DECIDE non_shrinking_worm_slab_and_zero_tokio_btw=true because Carbon's forensic audit proved `flock(LOCK_SH)`+`close(fd)` releases locks immediately on macOS XNU (`SIGBUS` risk on `ftruncate`), `SYS_mseal` breaks `SYS_munmap` (`-EPERM`), and `zenpi` forbids `tokio`; enforcing the Strict Non-Shrinking WORM Inode Law (`0` `ftruncate` on live slabs, `0` `SYS_mseal` on dynamic VMAs, exact `32B` zero-padding LE `SpineEntryV1`, `Arc<MmapSegment>` remap) plus zero-Tokio `Condvar(16)` + `128 KiB`-stack `/btw` and `cfg(linux+x86_64)` FFI fallback guarantees cross-OS soundness and 100% `--all-features` green builds on macOS arm64 and Linux x86-64.
- DECIDE freeze_well_v1_rubric_and_dual_b3elean_cert=true because locking `verify/rubrics/v6_rubric.json` (`21` criteria, `17` hard vetoes, `scoring: "well-v1"`, `sha256: bac169ce01037d4ba83c5b1c995e3bb9aa62de59df421dc3605aed6e1795b452`) alongside `verify_lean.py self-check` + `verify_lean.py stack` on both repos and shared read-only Lean 4 `V20_22Contracts.lean` + `V24Arm64Contracts.lean` + `slab_abi_v1.tsv` prevents tautological proof theater and catches concentrated soundness regressions before merge.
- DECIDE promote_raisin_arm64_for_mikrotik_128mb_flash_and_apple_macho=true because MikroTik ARM64 routers carry only `128 MB` on-board flash where a `4.5 MB` Rust binary + rootfs/dirty RSS is prohibitive; promoting Raisin `#24` into Wave-24 (`arm` leaf + Rule-of-Two `codegen_common.rs`, `0` `x86 <-> arm` imports) delivers `<= 256 KiB` static ARMv8.0-A `raisin-pi` (`<= 512 KiB` RouterOS `FROM scratch` tar, `< 0.4%` of 128 MB flash) AND native Apple Silicon `Mach-O` `raisin_slab_kernel_arm64.o` FFI for `zenpi#ZPM-012`, honestly closing `12/13` Raisin open issues.
- DECIDE harbor_storage_off_for_v61_deepseek_bugfix_wave=true because `v6.1` (`ZPM-013`, `ZPP-018`, `ZPM-014`) is a tightly scoped in-repo production bug-fix wave addressing GitHub Issues `#21`–`#24`; under `b3ehive v3.5` Rule 0, explicitly setting `harbor_storage=off` keeps the repository free of stray Harbor directories while preserving strict DAG, empirical LOC budgets, and `b3elean` stack certification.
- DECIDE recoverable_malformed_tool_args_via_host_annotation=true because preserving `pub struct Completion` fields avoids churning 20+ struct literals across tests/adapters while a reserved host-owned `"malformed_tool_call"` annotation (provider-spoofing rejected, `ToolCallDone` suppressed, `ToolErrorCode::InvalidArguments` returned without dispatch) lets DeepSeek and other Chat models self-correct truncated JSON instead of hard-aborting multi-minute formal-math runs.
- DECIDE reasoning_cap_512k_with_64k_display_preview=true because raising `MAX_REASONING_BYTES` to `512 KiB` covers >128K reasoning tokens (2x DeepSeek's 65,536 `max_output_tokens`) while keeping `native_history.chat_reasoning` 100% verbatim and capping only the duplicated display-only `"reasoning"` annotation at `64 KiB` guarantees every persisted assistant record stays safely under `MAX_SESSION_RECORD_BYTES` (`1 MiB`) and O(1) incremental fold eliminates the O(N^2) serialization cliff under 80-way concurrency.
- DECIDE harbor_storage_local_for_v62_gpt_responses=true because operator policy for `v6.2` (`ZPM-015`, `ZPP-019`, `ZPM-016`) mandates full `b3ehive v3.5` raw-session + Harbor archival packaged locally inside `.harbor/zenpi_v62_gpt_responses` (gitignored via `/.harbor/` so zero Harbor artifacts are ever pushed to Git).
- DECIDE responses_function_tools_emit_strict_false=true because OpenAI Responses API defaults `tools[].strict` to `true` (unlike Chat Completions), causing GPT-6.2 constrained decoding to populate every mutually exclusive optional parameter of `edit_file` (`old`/`new` + `edits`) and deadlock 100% of edit turns; emitting `"strict": false` matches `pi-mono` and restores optional-parameter tool schemas across all builtins.
- DECIDE multihunk_edit_disk_budget_and_nonfatal_optional_autocompact=true because `edit_file`'s documented multi-hunk `edits: [{old, new}]` shape lacked a top-level `new` string and aborted governed headless turns on both GPT-6.2 and DeepSeek (`#26`), while optional `!required` early threshold auto-compaction aborted active reasoning turns when summary generation truncated even though the uncompacted context still fit; summing `edits[].new` bytes in `workspace_write_budget_bytes()` (with recoverable `InvalidArguments` for malformed built-in write args) and gracefully falling back to `unchanged` only for optional active-turn auto-compaction preserves 100% of disk governance and manual/required compaction fail-closed invariants.
- DECIDE model_window_default_and_ciphertext_free_token_estimation=true because `Agent::new()` defaulted to `128_000` max tokens (clamping `272K` GPT-6.2 and `200K`/`1M` models), `estimate_single_turn_bytes()` counted base64 `encrypted_content` and duplicate `TurnRole::Tool` `model_text`+audit metadata at `4.7x` real token usage (rejecting compaction at `26K` real tokens), and `MAX_RESPONSES_REASONING_ITEMS = 32` aborted deep `max`-effort GPT-6.2 turns (`#27`); tracking `context_budget_explicit`, excluding opaque ciphertext/local bookkeeping from byte estimates, and raising Responses reasoning bounds to `256` items / `768 KiB` with graceful omission of oversized fresh replay blobs preserves 100% of fail-closed replay validation and explicit-budget contracts.
- DECIDE classify_transient_responses_request_blocked_as_stream_transient=true because OpenAI Responses SSE intermittently emits `response.created` followed immediately by `response.failed` (`invalid_request_error: Request blocked.`) with zero visible deltas emitted (`10/39 = 25.6%` fatal aborts in `zenpi v6.4` vs `0` fatal aborts across `44` identical hits in Codex CLI, which retries `1/5..5/5` and recovers on retry 1); classifying verified transient SSE disconnect/edge-block/account-slot markers as `BackendError::StreamTransient` with a bounded `1_000ms` backoff floor recovers transparently while keeping permanent `invalid_request_error`/`invalid_prompt` and post-delta errors strictly fail-closed (`#28`).
- DECIDE treat_chat_finish_reason_repeat_as_truncated_length=true because Kimi Coding (`k3.2-flash`) emits `"finish_reason": "repeat"` when its repetition detector stops generation cleanly (`1/1,367` live tasks, `729.38s` in, `#30`); mapping `"repeat"` alongside `"length"` to `StopReason::Length` (`truncated = true`) preserves `"chat_finish_reason": "repeat"` in annotations, refuses any in-flight tool calls without executing them so the agent self-corrects on the next turn, avoids spurious `EmptyResponse` on reasoning-only turns, and preserves strict fail-closed rejection for `"content_filter"` and arbitrary unknown finish reasons.
