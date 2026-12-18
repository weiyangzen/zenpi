# 00_Zenpi_Master — Read-Only Gantt Projection

> **READ-ONLY PROJECTION** generated from `blueprints/00_Zenpi_Master_Blueprint.md` (`blueprint_id: zpm`, `sha256: e8aeba980cdd340c`).
> Do not edit manually or parse back as authority (b3ehive Law 1).

- Items: **6** | Accepted `[x]`: **3** | Submitted `[_]`: **0** | Open `[ ]`: **3** | Total Est LOC: **2,680**

| Layer | Mark | ID | Title | Est / Budget | Depends On | Oracle |
|:---:|:---:|:---:|---|:---:|---|---|
| `L0` | `[x]` | `ZPM-001` | Freeze `zenpi` v3 Synergy Canon & Unfreeze §7.1 Governance (`blueprints/ZENPI_V3_SYNERGY_SPEC.md`, `Docs/Zenpi_Execution_Blueprint_v2.md`): add a non-destructive v3 Synergy Addendum to `Docs/Zenpi_Execution_Blueprint_v2.md` unfreezing §7.1 (BentoBox, Multi-Project/Worktree Tabs, PTY Shell) while preserving every accepted `[x]` receipt intact; pin `../pi-mono` (`bbb61e34a`) reference SHA and `G-LOAD(2000)` RSS baseline (`5.8 MiB` p99); scaffold `verify/lib/env.sh` + `verify/gates/gate_zpm_canon.sh` running `validate_blueprint_stack.py stack --strict-budget` & `boundaries --strict-budget` | `260 / loc<600` | `—` | `verify/gates/gate_zpm_canon.sh` |
| `L0` | `[ ]` | `ZPM-004` | Freeze `zenpi` v4 Refactor & Business Occam's Razor Canon (`blueprints/ZENPI_V4_REFACTOR_SPEC.md`, `Docs/learn/herdr/HERDR_TUI_1TO1_LEARN.md`, `Docs/learn/herdr/source_manifest.tsv`): lock the 1:1 clean-room `herdr` learn canon (`fc0f99a5c54e40e60270c4f91c20ebaef03bb924`, 29 verified files), internal self-grill, and independent `gpt-6.3-astra` business Occam's Razor cut list (`11` hard-deleted modules, single layout engine, `src/tui.rs` monolith teardown, 100% default live `herdr x zenterm` TUI cutover, and P0 SSH/bridge/recovery defect closures); validate the extended 26-item stack with `verify/gates/gate_zpm_v4_canon.sh` | `620 / loc<1200` | `[ZPM-001]` | `verify/gates/gate_zpm_v4_canon.sh` |
| `L4` | `[x]` | `ZPM-002` | Wire Synergy CLI/Runtime Entry Points & Bidirectional `zenterm` × `zenpi` Live Interop Gate (`src/main.rs`, `src/lib.rs`, `tests/synergy_interop.rs`): expose `zenpi layout export|import`, `zenpi dag snapshot [--json]`, and `zenpi ssh attach|recover` subcommands alongside `--mode headless`; verify round-trip golden compatibility for `BentoLayoutSpec` v1 (`Freeform` + 5 `Preset`s + `Dashboard`), `AgentGraphSnapshot` v1 (isolated Bento cards vs Sugiyama layered DAGs), and `HeadlessAgentBridge` v1 (`from_sequence` disconnect replay with zero duplicate tool invocations) against `../zenterm` schemas, plus `b3ehive` boundary check (`0` `src/tui <-> src/ssh` or `src/synergy -> leaf` references) | `560 / loc<1200` | `[ZPM-001, zpp#ZPP-001, zpp#ZPP-002, zpp#ZPP-003, zpp#ZPP-004, zpt#ZPT-004, zpo#ZPO-003]` | `verify/gates/gate_zpm_interop.sh` |
| `L4` | `[x]` | `ZPM-003` | Assemble & Verify `zenpi v0.2.0` Release Readiness (`Cargo.toml`, `README.md`): bump crate version to `0.2.0`, document Dual BentoBox (Freeform + Preset), TUI Craft Theme, Headless Agent Dashboard + Unicode DAG, Hardened SSH & Disconnect Recovery, and `zenterm` interoperability in `README.md`; pass full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), `G-LOAD(2000)` non-regression (`p99 idle RSS <= 6.5 MiB`), `vendor/crossterm` patch preservation check, Ratatui visual goldens (`zpt#ZPT-004`), and SSH disconnect recovery soak (`zpo#ZPO-002`) | `240 / loc<800` | `[ZPM-002]` | `verify/gates/gate_zpm_release.sh` |
| `L4` | `[ ]` | `ZPM-005` | Wire v4 Live CLI Subcommands (`layout`/`dag`/`ssh`), Clean `src/lib.rs` Exports & Full `HeadlessAgentBridge` Interop Gate (`src/main.rs`, `src/lib.rs`, `tests/synergy_interop.rs`): remove deleted module exports from `src/lib.rs`; upgrade `zenpi ssh attach|recover`, `zenpi layout import`, and `zenpi dag snapshot` in `src/main.rs` to resolve real `~/.ssh/config` hosts and support live execution alongside `--dry-run` JSON plans; expand `tests/synergy_interop.rs` to verify `HeadlessAgentBridge` v1 lifecycle, `BentoLayoutSpec` v1 round-trip with live capability filtering, 2,000-agent registry slicing, and zero boundary violations | `680 / loc<1400` | `[ZPM-002, ZPM-004, zpp#ZPP-007, zpo#ZPO-004, zpt#ZPT-009]` | `verify/gates/gate_zpm_v4_interop.sh` |
| `L4` | `[ ]` | `ZPM-006` | Assemble & Verify `zenpi v0.3.0` Refactor Release, Real `G-LOAD(2000)` & Main Merge Gate (`Cargo.toml`, `README.md`): bump crate version to `0.3.0`; update `README.md` for the refactored default `herdr x zenterm` TUI, unified BentoBox, 2,000-agent Dashboard+DAG, hardened SSH recovery, and pruned surface; pass full `G-RUST` (default + `--all-features`), `tests/pi_kernel_parity.rs`, `tests/ssh_disconnect_recovery.rs`, `tests/synergy_interop.rs`, `tests/tui_synergy_golden.rs`, real `G-LOAD(2000)` (`idle rss_mib_p99 <= 6.5 MiB`), `vendor/crossterm` preservation, net LOC reduction verification (`src/` substantially below `169,233` baseline), and dual-repo `../zenterm/verify/gates/gate_synergy_blueprints.sh` | `320 / loc<1000` | `[ZPM-003, ZPM-005]` | `verify/gates/gate_zpm_v4_release.sh` |

```mermaid
flowchart LR
    ZPM_001["ZPM-001 [x]"]
    ZPM_002["ZPM-002 [x]"]
    ZPM_003["ZPM-003 [x]"]
    ZPM_004["ZPM-004 [ ]"]
    ZPM_005["ZPM-005 [ ]"]
    ZPM_006["ZPM-006 [ ]"]
    ZPM_001 --> ZPM_002
    ZPM_002 --> ZPM_003
    ZPM_001 --> ZPM_004
    ZPM_002 --> ZPM_005
    ZPM_004 --> ZPM_005
    ZPM_003 --> ZPM_006
    ZPM_005 --> ZPM_006
```
