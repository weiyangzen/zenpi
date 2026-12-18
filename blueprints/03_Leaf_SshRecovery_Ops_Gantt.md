# 03_Leaf_SshRecovery_Ops — Read-Only Gantt Projection

> **READ-ONLY PROJECTION** generated from `blueprints/03_Leaf_SshRecovery_Ops_Blueprint.md` (`blueprint_id: zpo`, `sha256: 32b7a6b01fa7c39b`).
> Do not edit manually or parse back as authority (b3ehive Law 1).

- Items: **3** | Accepted `[x]`: **3** | Submitted `[_]`: **0** | Open `[ ]`: **0** | Total Est LOC: **3,960**

| Layer | Mark | ID | Title | Est / Budget | Depends On | Oracle |
|:---:|:---:|:---:|---|:---:|---|---|
| `L2` | `[x]` | `ZPO-001` | Build Hardened SSH Transport, `known_hosts` TOFU/MITM Guard & SFTP (`src/ssh/{mod.rs,transport.rs,known_hosts.rs}`): parse `~/.ssh/config` (including `Include`, `Host` wildcards, `ProxyJump`, `User`, `Port`, `IdentityFile`); implement fail-closed `known_hosts` verification surfacing structured TOFU / MITM mismatch decisions through `src/synergy` (never `StrictHostKeyChecking=no`, never plaintext password persistence or logging); implement persistent SSH connection multiplexing/keepalive, interactive remote PTY channel adapter, and SFTP directory/file reader fulfilling `src/synergy::RemoteSessionPort` | `1,680 / loc<2600` | `[zpm#ZPM-001, zpp#ZPP-001, zpp#ZPP-004]` | `verify/gates/gate_zpo_ssh_transport.sh` |
| `L3` | `[x]` | `ZPO-002` | Build SSH Disconnect Auto-Reconnect & Deterministic Scene Recovery (`src/ssh/{reconnect.rs,recovery.rs}`, `tests/ssh_disconnect_recovery.rs`): detect silent network drops & half-open TCP sockets via bounded keepalive probes; execute non-blocking exponential backoff (`1s -> 2s -> 4s -> 8s -> 15s`, capped, jittered) + instant 1-key Retry / Cancel without freezing local panes or the TUI event loop; on reconnect (or local `zenpi` crash/restart), reattach remote durable PTY sessions (replaying bounded `512 KiB` ring tail) and resume remote headless `zenpi` JSONL streams from `last_sequence` while restoring L1/L2 workspaces, active CWD, and `BentoLayoutSpec` mode with zero duplicate tool calls; prove via automated fault-injection suite (`tests/ssh_disconnect_recovery.rs`: simulated link drop, mid-stream agent turn drop, MITM key swap rejection on reconnect, and SIGKILL local restart) | `1,320 / loc<2200` | `[ZPO-001, zpp#ZPP-004]` | `verify/gates/gate_zpo_recovery.sh` |
| `L3` | `[x]` | `ZPO-003` | Upgrade Remote Fleet & Folder Source (`src/ssh/fleet.rs`, `src/cluster.rs`, `src/folder_source.rs`): replace `src/folder_source.rs`'s (`238` LOC) one-shot `ssh ls` and `src/cluster.rs`'s (`1,028` LOC) brittle `kill -0` polling with `src/ssh` persistent sessions & recovery hooks; publish remote host connection status, RTT, reconnect attempts, and remote headless worker edges directly into `zpp#ZPP-002` `AgentGraphSnapshot` v1; add read-only `~/.ssh/config` + `zenterm`-compatible host profile discovery so remote projects open identically across `zenterm` and `zenpi` | `960 / loc<1800` | `[ZPO-002, zpp#ZPP-002]` | `verify/gates/gate_zpo_fleet.sh` |

```mermaid
flowchart LR
    ZPO_001["ZPO-001 [x]"]
    ZPO_002["ZPO-002 [x]"]
    ZPO_003["ZPO-003 [x]"]
    ZPO_001 --> ZPO_002
    ZPO_002 --> ZPO_003
```
