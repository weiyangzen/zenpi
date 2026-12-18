# 00_Zenpi_Master — Read-Only Gantt Projection

> **READ-ONLY PROJECTION** generated from `blueprints/00_Zenpi_Master_Blueprint.md` (`blueprint_id: zpm`, `sha256: 5f5814ef5e281723`).
> Do not edit manually or parse back as authority (b3ehive Law 1).

- Items: **3** | Accepted `[x]`: **3** | Submitted `[_]`: **0** | Open `[ ]`: **0** | Total Est LOC: **1,060**

| Layer | Mark | ID | Title | Est / Budget | Depends On | Oracle |
|:---:|:---:|:---:|---|:---:|---|---|
| `L0` | `[x]` | `ZPM-001` | Freeze `zenpi` v3 Synergy Canon & Unfreeze §7.1 Governance (`blueprints/ZENPI_V3_SYNERGY_SPEC.md`, `Docs/Zenpi_Execution_Blueprint_v2.md`): add a non-destructive v3 Synergy Addendum to `Docs/Zenpi_Execution_Blueprint_v2.md` unfreezing §7.1 (BentoBox, Multi-Project/Worktree Tabs, PTY Shell) while preserving every accepted `[x]` receipt intact; pin `../pi-mono` (`bbb61e34a`) reference SHA and `G-LOAD(2000)` RSS baseline (`5.8 MiB` p99); scaffold `verify/lib/env.sh` + `verify/gates/gate_zpm_canon.sh` running `validate_blueprint_stack.py stack --strict-budget` & `boundaries --strict-budget` | `260 / loc<600` | `—` | `verify/gates/gate_zpm_canon.sh` |
| `L4` | `[x]` | `ZPM-002` | Wire Synergy CLI/Runtime Entry Points & Bidirectional `zenterm` × `zenpi` Live Interop Gate (`src/main.rs`, `src/lib.rs`, `tests/synergy_interop.rs`): expose `zenpi layout export|import`, `zenpi dag snapshot [--json]`, and `zenpi ssh attach|recover` subcommands alongside `--mode headless`; verify round-trip golden compatibility for `BentoLayoutSpec` v1 (`Freeform` + 5 `Preset`s + `Dashboard`), `AgentGraphSnapshot` v1 (isolated Bento cards vs Sugiyama layered DAGs), and `HeadlessAgentBridge` v1 (`from_sequence` disconnect replay with zero duplicate tool invocations) against `../zenterm` schemas, plus `b3ehive` boundary check (`0` `src/tui <-> src/ssh` or `src/synergy -> leaf` references) | `560 / loc<1200` | `[ZPM-001, zpp#ZPP-001, zpp#ZPP-002, zpp#ZPP-003, zpp#ZPP-004, zpt#ZPT-004, zpo#ZPO-003]` | `verify/gates/gate_zpm_interop.sh` |
| `L4` | `[x]` | `ZPM-003` | Assemble & Verify `zenpi v0.2.0` Release Readiness (`Cargo.toml`, `README.md`): bump crate version to `0.2.0`, document Dual BentoBox (Freeform + Preset), TUI Craft Theme, Headless Agent Dashboard + Unicode DAG, Hardened SSH & Disconnect Recovery, and `zenterm` interoperability in `README.md`; pass full `G-RUST` (`cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`), `G-LOAD(2000)` non-regression (`p99 idle RSS <= 6.5 MiB`), `vendor/crossterm` patch preservation check, Ratatui visual goldens (`zpt#ZPT-004`), and SSH disconnect recovery soak (`zpo#ZPO-002`) | `240 / loc<800` | `[ZPM-002]` | `verify/gates/gate_zpm_release.sh` |

```mermaid
flowchart LR
    ZPM_001["ZPM-001 [x]"]
    ZPM_002["ZPM-002 [x]"]
    ZPM_003["ZPM-003 [x]"]
    ZPM_001 --> ZPM_002
    ZPM_002 --> ZPM_003
```
