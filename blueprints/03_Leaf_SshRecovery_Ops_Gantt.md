# 03_Leaf_SshRecovery_Ops — Read-Only Gantt Projection

> **READ-ONLY PROJECTION** generated from `blueprints/03_Leaf_SshRecovery_Ops_Blueprint.md` (`blueprint_id: zpo`, `sha256: 8e24091d5534bd71`).
> Do not edit manually or parse back as authority (b3ehive Law 1).

- Items: **5** | Accepted `[x]`: **5** | Submitted `[_]`: **0** | Open `[ ]`: **0** | Total Est LOC: **5,950**

| Layer | Mark | ID | Title | Est / Budget | Depends On | Oracle |
|:---:|:---:|:---:|---|:---:|---|---|
| `L2` | `[x]` | `ZPO-001` | Build Hardened SSH Transport, `known_hosts` TOFU/MITM Guard & SFTP (`src/ssh/{mod.rs,transport.rs,known_hosts.rs}`): parse `~/.ssh/config` (including `Include`, `Host` wildcards, `ProxyJump`, `User`, `Port`, `IdentityFile`); implement fail-closed `known_hosts` verification surfacing structured TOFU / MITM mismatch decisions through `src/synergy` (never `StrictHostKeyChecking=no`, never plaintext password persistence or logging); implement persistent SSH connection multiplexing/keepalive, interactive remote PTY channel adapter, and SFTP directory/file reader fulfilling `src/synergy::RemoteSessionPort` | `1,680 / loc<2600` | `[zpm#ZPM-001, zpp#ZPP-001, zpp#ZPP-004]` | `verify/gates/gate_zpo_ssh_transport.sh` |
| `L3` | `[x]` | `ZPO-002` | Build SSH Disconnect Auto-Reconnect & Deterministic Scene Recovery (`src/ssh/{reconnect.rs,recovery.rs}`, `tests/ssh_disconnect_recovery.rs`): detect silent network drops & half-open TCP sockets via bounded keepalive probes; execute non-blocking exponential backoff (`1s -> 2s -> 4s -> 8s -> 15s`, capped, jittered) + instant 1-key Retry / Cancel without freezing local panes or the TUI event loop; on reconnect (or local `zenpi` crash/restart), reattach remote durable PTY sessions (replaying bounded `512 KiB` ring tail) and resume remote headless `zenpi` JSONL streams from `last_sequence` while restoring L1/L2 workspaces, active CWD, and `BentoLayoutSpec` mode with zero duplicate tool calls; prove via automated fault-injection suite (`tests/ssh_disconnect_recovery.rs`: simulated link drop, mid-stream agent turn drop, MITM key swap rejection on reconnect, and SIGKILL local restart) | `1,320 / loc<2200` | `[ZPO-001, zpp#ZPP-004]` | `verify/gates/gate_zpo_recovery.sh` |
| `L3` | `[x]` | `ZPO-003` | Upgrade Remote Fleet & Folder Source (`src/ssh/fleet.rs`, `src/cluster.rs`, `src/folder_source.rs`): replace `src/folder_source.rs`'s (`238` LOC) one-shot `ssh ls` and `src/cluster.rs`'s (`1,028` LOC) brittle `kill -0` polling with `src/ssh` persistent sessions & recovery hooks; publish remote host connection status, RTT, reconnect attempts, and remote headless worker edges directly into `zpp#ZPP-002` `AgentGraphSnapshot` v1; add read-only `~/.ssh/config` + `zenterm`-compatible host profile discovery so remote projects open identically across `zenterm` and `zenpi` | `960 / loc<1800` | `[ZPO-002, zpp#ZPP-002]` | `verify/gates/gate_zpo_fleet.sh` |
| `L3` | `[x]` | `ZPO-004` | Retire LAN ARP/Cluster Bloat & Close P0 SSH Live Recovery Defects (`teardown`, `src/cluster.rs`, `src/net_probe.rs`, `src/folder_source.rs`, `src/ssh/`, `tests/ssh_disconnect_recovery.rs`): hard-delete `src/net_probe.rs` (`1,047` LOC), `src/cluster.rs` (`1,516` LOC), `tests/net_probe.rs`, and `tests/cluster.rs` so `src/ssh/fleet.rs` is the sole explicit remote fleet owner; fix `src/ssh/transport.rs` to drop non-existent `--from-sequence` CLI arg and send JSONL `{"type":"resume","from_sequence":N}` over the established headless stream plus unify `ProxyJump` host-key verification; fix `src/ssh/recovery.rs` `SeenSequenceTracker` to enforce strict contiguous advancement (`seq == last + 1` apply; `seq > last + 1` explicit gap recovery without skipping events or re-running tools); isolate per-host reconnect work in `src/ssh/reconnect.rs` so one stalled target never blocks other hosts; keep infrastructural host membership edges separate from visual agent DAG clusters in `src/ssh/fleet.rs` and route `src/folder_source.rs` cleanly through `src/ssh/transport.rs` | `940 / loc<1800` | `[zpm#ZPM-004, ZPO-003, zpp#ZPP-005, zpp#ZPP-007]` | `verify/gates/gate_zpo_v4_ssh_recovery.sh` |
| `L3` | `[x]` | `ZPO-005` | Slim `src/ssh/` Dead Wrappers & Relocate Inline Tests While Preserving 100% SSH Recovery & Interop (`teardown`): prune uncalled builders and duplicated helper wrappers across `src/ssh/{fleet,reconnect,transport,mod}.rs` (`7,440 -> <= 5,200` LOC, every file `<= 1,500` prod LOC) and relocate large inline test blocks to `tests/ssh_unit_relocated.rs`; preserve 100% of `known_hosts` TOFU/MITM verification (`ring::hmac`), `~/.ssh/config` + `ProxyJump`, `ReconnectPolicy`, `SceneRestorer`, `SeenSequenceTracker`, `RemoteFleet`, `tests/ssh_disconnect_recovery.rs`, and `tests/synergy_interop.rs` with zero sibling-leaf string tokens | `1,050 / loc<1800` | `[zpm#ZPM-009, zpp#ZPP-009, ZPO-004]` | `verify/gates/gate_zpo_v5_ssh_slim.sh` |

```mermaid
flowchart LR
    ZPO_001["ZPO-001 [x]"]
    ZPO_002["ZPO-002 [x]"]
    ZPO_003["ZPO-003 [x]"]
    ZPO_004["ZPO-004 [x]"]
    ZPO_005["ZPO-005 [x]"]
    ZPO_001 --> ZPO_002
    ZPO_002 --> ZPO_003
    ZPO_003 --> ZPO_004
    ZPO_004 --> ZPO_005
```
