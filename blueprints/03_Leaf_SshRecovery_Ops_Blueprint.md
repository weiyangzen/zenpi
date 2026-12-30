```yaml
blueprint_id: zpo
role: leaf
same_name_gantt: blueprints/03_Leaf_SshRecovery_Ops_Blueprint.md
stable_id_pattern: "^ZPO-[0-9]{3}$"
```

# Leaf Blueprint 2 — Hardened SSH Transport, Disconnect Scene Recovery & Remote Fleet (`src/ssh/`, `src/cluster.rs`, `src/folder_source.rs`)

> **Role**: `leaf` (Isolated SSH, remote recovery & remote headless fleet leaf under `src/ssh/` + upgrades to `src/cluster.rs` & `src/folder_source.rs`).
> **Boundary Law**: ZERO direct imports from sibling leaf `src/tui/` (`leaf ↛ leaf`). All connection badges, TOFU/MITM approval requests, reconnect progress, and remote agent nodes publish exclusively via `src/synergy` traits & snapshots.

## Goal

Close `zenpi`'s biggest operational blind spot compared to `zenterm` — today `src/folder_source.rs` (`238` LOC) only runs one-shot `ssh -o BatchMode=yes ls -1Ap` and `src/cluster.rs` (`1,028` LOC) only runs one-shot `ssh` spawn/`kill -0` polls, with zero persistent SSH shell, zero host-key verification workflow, and zero disconnect/crash scene recovery:

1. **Hardened SSH Transport & SFTP (`ZPO-001`)**: Real SSH transport layer (`src/ssh/`) parsing `~/.ssh/config` (`Include`, `ProxyJump`, `IdentityFile`, `Port`), fail-closed `known_hosts` TOFU/MITM verification (mirroring `zenterm-ssh` security red lines — zero silent key trust, zero inline passwords on disk/logs, agent/keychain auth only), interactive remote PTY channel, and SFTP read/browse backing remote workspaces.
2. **Disconnect Detection, Auto-Reconnect & Deterministic Scene Recovery (`ZPO-002`)**: Non-blocking keepalive/disconnect detection, exponential-backoff auto-reconnect + 1-key manual Retry, and full scene reattachment — restoring L1/L2 remote workspaces, BentoBox layout/mode, remote PTY scrollback tail via `src/synergy/durable.rs` (or `tmux`/durable shim when `zenpi` runs on remote), and remote headless `zenpi` JSONL stream resumption via `from_sequence` with zero duplicate tool calls.
3. **Remote Headless Fleet & `.ztvault` / `~/.ssh/config` Host Parity (`ZPO-003`)**: Upgrade `src/cluster.rs` and `src/folder_source.rs` to route through `src/ssh/`, publish remote host latency/health/reconnect state & remote headless worker graphs directly into `AgentGraphSnapshot` v1, and support read-only import of `~/.ssh/config` + compatible host inventory profiles matching `zenterm-vault` so operators manage the same SSH fleet seamlessly from either `zenterm` or `zenpi`.

## Checklist

- [x] [ZPO-001] Build Hardened SSH Transport, `known_hosts` TOFU/MITM Guard & SFTP (`src/ssh/{mod.rs,transport.rs,known_hosts.rs}`): parse `~/.ssh/config` (including `Include`, `Host` wildcards, `ProxyJump`, `User`, `Port`, `IdentityFile`); implement fail-closed `known_hosts` verification surfacing structured TOFU / MITM mismatch decisions through `src/synergy` (never `StrictHostKeyChecking=no`, never plaintext password persistence or logging); implement persistent SSH connection multiplexing/keepalive, interactive remote PTY channel adapter, and SFTP directory/file reader fulfilling `src/synergy::RemoteSessionPort`
  - layer: L2
  - depends_on: [zpm#ZPM-001, zpp#ZPP-001, zpp#ZPP-004]
  - owned_paths: src/ssh/mod.rs, src/ssh/transport.rs, src/ssh/known_hosts.rs, verify/gates/gate_zpo_ssh_transport.sh
  - oracle: verify/gates/gate_zpo_ssh_transport.sh
  - tier: T2
  - budget: loc<2600
  - est_loc: 1680
  - estimate_basis: src/ssh/known_hosts.rs strict TOFU/MITM parser & verifier (~420) + src/ssh/transport.rs ~/.ssh/config parser, ProxyJump, keepalive, PTY & SFTP channels (~960) + src/ssh/mod.rs (~120) + loopback SSH mock tests & gate (~180)
  - capability: [durable-session-recovery, hardened-ssh-transport]
  - canon: [C-ZPI-V3-SYNERGY-SPEC]

- [x] [ZPO-002] Build SSH Disconnect Auto-Reconnect & Deterministic Scene Recovery (`src/ssh/{reconnect.rs,recovery.rs}`, `tests/ssh_disconnect_recovery.rs`): detect silent network drops & half-open TCP sockets via bounded keepalive probes; execute non-blocking exponential backoff (`1s -> 2s -> 4s -> 8s -> 15s`, capped, jittered) + instant 1-key Retry / Cancel without freezing local panes or the TUI event loop; on reconnect (or local `zenpi` crash/restart), reattach remote durable PTY sessions (replaying bounded `512 KiB` ring tail) and resume remote headless `zenpi` JSONL streams from `last_sequence` while restoring L1/L2 workspaces, active CWD, and `BentoLayoutSpec` mode with zero duplicate tool calls; prove via automated fault-injection suite (`tests/ssh_disconnect_recovery.rs`: simulated link drop, mid-stream agent turn drop, MITM key swap rejection on reconnect, and SIGKILL local restart)
  - layer: L3
  - depends_on: [ZPO-001, zpp#ZPP-004]
  - owned_paths: src/ssh/reconnect.rs, src/ssh/recovery.rs, tests/ssh_disconnect_recovery.rs, verify/gates/gate_zpo_recovery.sh
  - oracle: verify/gates/gate_zpo_recovery.sh
  - tier: T2
  - budget: loc<2200
  - est_loc: 1320
  - estimate_basis: src/ssh/reconnect.rs non-blocking backoff state machine & keepalive watchdog (~420) + src/ssh/recovery.rs workspace/Bento/PTY/JSONL-from_sequence scene restorer (~480) + tests/ssh_disconnect_recovery.rs fault-injection suite (~280) + gate (~140)
  - capability: [durable-session-recovery, ssh-disconnect-recovery]
  - canon: [C-ZPI-V3-SYNERGY-SPEC]

- [x] [ZPO-003] Upgrade Remote Fleet & Folder Source (`src/ssh/fleet.rs`, `src/cluster.rs`, `src/folder_source.rs`): replace `src/folder_source.rs`'s (`238` LOC) one-shot `ssh ls` and `src/cluster.rs`'s (`1,028` LOC) brittle `kill -0` polling with `src/ssh` persistent sessions & recovery hooks; publish remote host connection status, RTT, reconnect attempts, and remote headless worker edges directly into `zpp#ZPP-002` `AgentGraphSnapshot` v1; add read-only `~/.ssh/config` + `zenterm`-compatible host profile discovery so remote projects open identically across `zenterm` and `zenpi`
  - layer: L3
  - depends_on: [ZPO-002, zpp#ZPP-002]
  - owned_paths: src/ssh/fleet.rs, src/cluster.rs, src/folder_source.rs, verify/gates/gate_zpo_fleet.sh
  - oracle: verify/gates/gate_zpo_fleet.sh
  - tier: T1
  - budget: loc<1800
  - est_loc: 960
  - estimate_basis: src/ssh/fleet.rs host discovery + remote AgentGraphSnapshot publisher (~420) + src/cluster.rs (1028 LOC) reconnect-aware remote worker bridge (~260) + src/folder_source.rs (238 LOC) SFTP/transport upgrade (~140) + tests & gate (~140)
  - capability: [agent-relation-dag, remote-fleet-ops]
  - canon: [C-ZPI-V3-SYNERGY-SPEC]

- [x] [ZPO-004] Retire LAN ARP/Cluster Bloat & Close P0 SSH Live Recovery Defects (`teardown`, `src/cluster.rs`, `src/net_probe.rs`, `src/folder_source.rs`, `src/ssh/`, `tests/ssh_disconnect_recovery.rs`): hard-delete `src/net_probe.rs` (`1,047` LOC), `src/cluster.rs` (`1,516` LOC), `tests/net_probe.rs`, and `tests/cluster.rs` so `src/ssh/fleet.rs` is the sole explicit remote fleet owner; fix `src/ssh/transport.rs` to drop non-existent `--from-sequence` CLI arg and send JSONL `{"type":"resume","from_sequence":N}` over the established headless stream plus unify `ProxyJump` host-key verification; fix `src/ssh/recovery.rs` `SeenSequenceTracker` to enforce strict contiguous advancement (`seq == last + 1` apply; `seq > last + 1` explicit gap recovery without skipping events or re-running tools); isolate per-host reconnect work in `src/ssh/reconnect.rs` so one stalled target never blocks other hosts; keep infrastructural host membership edges separate from visual agent DAG clusters in `src/ssh/fleet.rs` and route `src/folder_source.rs` cleanly through `src/ssh/transport.rs`
  - layer: L3
  - teardown: true
  - depends_on: [zpm#ZPM-004, ZPO-003, zpp#ZPP-005, zpp#ZPP-007]
  - owned_paths: src/cluster.rs, src/net_probe.rs, src/folder_source.rs, src/ssh/, tests/ssh_disconnect_recovery.rs, tests/cluster.rs, tests/net_probe.rs, verify/gates/gate_zpo_v4_ssh_recovery.sh
  - oracle: verify/gates/gate_zpo_v4_ssh_recovery.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 940
  - estimate_basis: delete cluster.rs (1516) + net_probe.rs (1047) + tests (1011); surgical fixes in ssh/transport.rs, ssh/recovery.rs, ssh/reconnect.rs, ssh/fleet.rs, folder_source.rs (~560) + fault-injection contiguous-gap/ProxyJump tests (~240) + gate (~140)
  - capability: [ssh-disconnect-recovery, remote-fleet-ops]
  - canon: [C-ZPI-V4-REFACTOR-SPEC]

- [x] [ZPO-005] Slim `src/ssh/` Dead Wrappers & Relocate Inline Tests While Preserving 100% SSH Recovery & Interop (`teardown`): prune uncalled builders and duplicated helper wrappers across `src/ssh/{fleet,reconnect,transport,mod}.rs` (`7,440 -> <= 5,200` LOC, every file `<= 1,500` prod LOC) and relocate large inline test blocks to `tests/ssh_unit_relocated.rs`; preserve 100% of `known_hosts` TOFU/MITM verification (`ring::hmac`), `~/.ssh/config` + `ProxyJump`, `ReconnectPolicy`, `SceneRestorer`, `SeenSequenceTracker`, `RemoteFleet`, `tests/ssh_disconnect_recovery.rs`, and `tests/synergy_interop.rs` with zero sibling-leaf string tokens
  - layer: L3
  - teardown: true
  - depends_on: [zpm#ZPM-009, zpp#ZPP-009, ZPO-004]
  - owned_paths: src/ssh/, tests/ssh_unit_relocated.rs, verify/gates/gate_zpo_v5_ssh_slim.sh
  - oracle: verify/gates/gate_zpo_v5_ssh_slim.sh
  - tier: T2
  - budget: loc<1800
  - est_loc: 1050
  - estimate_basis: src/ssh/{fleet,reconnect,transport,mod}.rs dead wrapper pruning (~420) + relocated unit tests in tests/ssh_unit_relocated.rs (~540) + gate (~90)
  - capability: [v5-occam-teardown, ssh-disconnect-recovery]
  - canon: [C-ZPI-V5-REFACTOR-SPEC, C-V5-CARBON-GRILL]

- [x] [ZPO-006] SSH Workspace L1/L2 Profile Reconnect Non-Escalation Guard & Remote Headless LF-JSONL `/btw` Routing (`src/ssh/{recovery,transport}.rs`, `tests/ssh_v6_profile_btw.rs`): preserve resolved L1/L2 `ApprovalMode` and `tools_policy` inside `SessionRecoverySnapshot` across SSH disconnect/reconnect cycles in `src/ssh/recovery.rs` (fail-closed: never silently relax a `ReadOnly` page back to `WorkspaceWrite` on reconnect, zero plaintext secrets or literal env values sent across recovery checkpoints); route `/btw <question>` on remote `ssh://` workspaces over the existing LF-JSONL headless transport in `src/ssh/transport.rs` with zero local `mmap` attempts on remote paths and instant cancel propagation; lock end-to-end fault-injection coverage in `tests/ssh_v6_profile_btw.rs`
  - layer: L8
  - depends_on: [zpm#ZPM-001, zpp#ZPP-001, ZPO-005, zpp#ZPP-014, zpp#ZPP-017]
  - owned_paths: src/ssh/recovery.rs, src/ssh/transport.rs, tests/ssh_v6_profile_btw.rs, verify/gates/gate_zpo_v6_ssh_btw.sh
  - oracle: verify/gates/gate_zpo_v6_ssh_btw.sh
  - tier: T2
  - budget: loc<1200
  - est_loc: 680
  - estimate_basis: src/ssh/recovery.rs effective-profile reconnect guard (~210) + src/ssh/transport.rs remote LF-JSONL /btw routing (~210) + tests/ssh_v6_profile_btw.rs & gate (~260)
  - capability: [ssh-profile-remote-btw, tab-page-layered-profiles, ssh-disconnect-recovery]
  - canon: [C-ZPI-V6-MEM-PROFILE-SPEC, C-V6-CARBON-GRILL]

## Decisions

- DECIDE fail_closed_ssh_on_reconnect=true because silent host-key changes during an auto-reconnect loop can indicate an active MITM attack; `ZPO-002` MUST re-verify `known_hosts` on every reconnect attempt and immediately halt auto-reconnect into an explicit MITM alert state if the remote fingerprint changes.
- DECIDE non_blocking_reconnect_per_host=true because a dropped VPN or Wi-Fi switch on one remote host must NEVER stall local workspaces, local PTYs, or other healthy hosts; every SSH transport and backoff loop runs asynchronously off the TUI thread and publishes immutable status snapshots via `src/synergy`.
- DECIDE idempotent_sequence_replay_over_reconnect=true because restarting a headless `pi` prompt from scratch after a brief SSH blip causes duplicate file writes or commands; `ZPO-002` pairs remote durable job supervision with `zenpi`'s existing `from_sequence` JSONL cursor so reattachment is lossless and idempotent.
- DECIDE preserve_ssh_recovery_during_v5_slimming=true because SSH disconnect scene recovery (`ZPO-001..004`) is an explicit cross-repo synergy commitment with `zenterm`; `ZPO-005` trims uncalled boilerplate and relocates inline tests without dropping any TOFU/MITM, `ProxyJump`, reconnect, or `SeenSequenceTracker` capability.
- DECIDE ssh_reconnect_enforces_effective_profile_and_remote_btw_uses_lf_jsonl=true because reconnecting a remote SSH tab without preserving its L1/L2 `ApprovalMode` would silently escalate a `ReadOnly` workspace on blip recovery, and attempting local `mmap` on an `ssh://` session path fails; keeping `SessionRecoverySnapshot` in `src/synergy/` and routing remote `/btw` via LF-JSONL preserves zero leaf-to-leaf coupling.
