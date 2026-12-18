//! Deterministic fault-injection integration suite for `ZPO-002`:
//! - Silent drop detection, `1s -> 2s -> 4s -> 8s -> 15s -> 15s` backoff, jitter & manual Retry
//! - Non-blocking per-host isolation
//! - Mid-stream headless agent drop -> reconnect -> `resume(from_sequence)` with zero duplicate tool calls
//! - Fail-closed MITM key-swap / `@revoked` / unknown-key rejection on reconnect
//! - Simulated local `SIGKILL`/restart recovery from `SessionRecoverySnapshot` and `0600` `SceneCheckpoint`

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use tempfile::TempDir;
use zenpi::ssh::known_hosts::{record_tofu_entry, sha256_fingerprint};
use zenpi::ssh::reconnect::{
    FixedJitter, HostReconnectMachine, ReconnectAttemptOutcome, ReconnectCoordinator,
    ReconnectDialer, ReconnectPolicy, ReconnectState, ReconnectTarget, ZeroJitter,
};
use zenpi::ssh::recovery::{
    HeadlessResumeCommand, MAX_RING_TAIL_BYTES, RecoveryError, RecoveryExecutor, SceneRestorer,
    SeenSequenceTracker, WorkspaceRestore,
};
use zenpi::ssh::transport::PresentedHostKey;
use zenpi::synergy::bento::{
    Axis, BentoLayoutSpec, FreeformLayoutSpec, FreeformNode, PageViewMode, PresetKind,
};
use zenpi::synergy::durable::{
    OutputRing, PageCheckpoint, PaneCheckpoint, SceneCheckpoint, WorkspaceCheckpoint,
    load_checkpoint, save_checkpoint,
};
use zenpi::synergy::{ConnectionPhase, SYNERGY_SCHEMA_VERSION, SessionRecoverySnapshot};

fn sample_key(seed: u8) -> PresentedHostKey {
    PresentedHostKey {
        key_type: "ssh-ed25519".to_owned(),
        key_blob: vec![seed; 32],
    }
}

#[derive(Default)]
struct FakeDialer {
    keys: BTreeMap<String, Result<PresentedHostKey, String>>,
    dial_results: BTreeMap<String, Result<(), String>>,
    fetch_calls: BTreeMap<String, usize>,
    establish_calls: BTreeMap<String, usize>,
}

impl FakeDialer {
    fn set_host(&mut self, host_id: &str, key: PresentedHostKey, dial_ok: bool) {
        self.keys.insert(host_id.to_owned(), Ok(key));
        self.dial_results.insert(
            host_id.to_owned(),
            if dial_ok {
                Ok(())
            } else {
                Err("connection refused".to_owned())
            },
        );
    }

    fn fetch_count(&self, host_id: &str) -> usize {
        self.fetch_calls.get(host_id).copied().unwrap_or(0)
    }

    fn establish_count(&self, host_id: &str) -> usize {
        self.establish_calls.get(host_id).copied().unwrap_or(0)
    }
}

impl ReconnectDialer for FakeDialer {
    fn fetch_host_key(&mut self, host_id: &str) -> Result<PresentedHostKey, String> {
        *self.fetch_calls.entry(host_id.to_owned()).or_default() += 1;
        self.keys
            .get(host_id)
            .cloned()
            .unwrap_or_else(|| Err("no key configured".to_owned()))
    }

    fn establish(&mut self, host_id: &str) -> Result<(), String> {
        *self.establish_calls.entry(host_id.to_owned()).or_default() += 1;
        self.dial_results
            .get(host_id)
            .cloned()
            .unwrap_or_else(|| Err("no dial result configured".to_owned()))
    }
}

#[derive(Default)]
struct RecordingExecutor {
    workspace: Option<WorkspaceRestore>,
    reattached: Vec<(String, Vec<u8>)>,
    spawned: Vec<(String, String, Vec<u8>)>,
    resumes: Vec<(String, String)>,
}

impl RecoveryExecutor for RecordingExecutor {
    fn restore_workspace(&mut self, workspace: &WorkspaceRestore) -> Result<(), String> {
        self.workspace = Some(workspace.clone());
        Ok(())
    }

    fn reattach_pty(&mut self, pty_id: &str, replay_tail: &[u8]) -> Result<(), String> {
        self.reattached
            .push((pty_id.to_owned(), replay_tail.to_vec()));
        Ok(())
    }

    fn spawn_pty(&mut self, pty_id: &str, cwd: &str, replay_tail: &[u8]) -> Result<(), String> {
        self.spawned
            .push((pty_id.to_owned(), cwd.to_owned(), replay_tail.to_vec()));
        Ok(())
    }

    fn send_headless_resume(&mut self, agent_id: &str, command_json: &str) -> Result<(), String> {
        self.resumes
            .push((agent_id.to_owned(), command_json.to_owned()));
        Ok(())
    }
}

fn pin_host(dir: &TempDir, hostname: &str, port: u16, key: &PresentedHostKey) -> PathBuf {
    let kh = dir.path().join("known_hosts");
    record_tofu_entry(&kh, hostname, port, &key.key_type, &key.key_blob).unwrap();
    kh
}

#[test]
fn silent_drop_exponential_backoff_sequence_jitter_cancel_and_manual_retry() {
    let mut jitter = ZeroJitter;
    let policy = ReconnectPolicy {
        server_alive_interval_ms: 10_000,
        server_alive_count_max: 3,
        ..ReconnectPolicy::default()
    };
    let mut machine = HostReconnectMachine::new("prod-a", policy.clone(), 0);
    machine.on_connected(0).unwrap();
    assert_eq!(machine.state(), &ReconnectState::Healthy);

    // First two missed probes stay Healthy; the third detects the silent drop.
    assert_eq!(
        machine.on_probe_failed(10_000, &mut jitter),
        &ReconnectState::Healthy
    );
    assert_eq!(
        machine.on_probe_failed(20_000, &mut jitter),
        &ReconnectState::Healthy
    );
    assert_eq!(
        machine.on_probe_failed(30_000, &mut jitter),
        &ReconnectState::BackingOff {
            attempt: 1,
            next_retry_ms: 31_000,
        }
    );

    // Exact capped backoff schedule: 1s, 2s, 4s, 8s, 15s, 15s.
    let expected_delays = [2_000_u64, 4_000, 8_000, 15_000, 15_000];
    let mut now = 31_000_u64;
    for (idx, delay) in expected_delays.iter().enumerate() {
        let attempt = (idx + 2) as u32;
        assert_eq!(machine.begin_attempt(now - 1), None);
        assert_eq!(machine.begin_attempt(now), Some(attempt - 1));
        assert_eq!(
            machine.on_attempt_failed(now, "network unreachable", &mut jitter),
            &ReconnectState::BackingOff {
                attempt,
                next_retry_ms: now + delay,
            }
        );
        now += delay;
    }

    // Manual 1-key Retry bypasses backoff window immediately.
    assert_eq!(machine.trigger_retry().unwrap(), 7);
    assert_eq!(
        machine.state(),
        &ReconnectState::Reconnecting { attempt: 7 }
    );
    assert_eq!(
        machine.connection_phase(),
        ConnectionPhase::Reconnecting {
            attempt: 7,
            next_retry_ms: 0,
        }
    );

    // Successful reconnect resets attempt counter & watchdog.
    machine.on_connected(now + 10).unwrap();
    assert_eq!(machine.state(), &ReconnectState::Healthy);
    assert_eq!(machine.attempt(), 0);
    assert_eq!(machine.watchdog().missed_probes(), 0);

    // Half-open TCP socket jump-ahead detection via poll_watchdog.
    machine.watchdog_mut().mark_probe_sent(100_000);
    assert_eq!(
        machine.poll_watchdog(130_000, &mut jitter),
        &ReconnectState::BackingOff {
            attempt: 1,
            next_retry_ms: 131_000,
        }
    );

    // Cancel stops auto-reconnect cleanly.
    assert_eq!(machine.cancel(), &ReconnectState::Cancelled);
    assert_eq!(machine.begin_attempt(999_999), None);
    assert_eq!(
        machine.schedule_next_retry(999_999, &mut jitter),
        &ReconnectState::Cancelled
    );

    // Deterministic jitter stays strictly bounded within [base - 20%, min(base + 20%, 15s)].
    let jittered = policy.with_jitter_bps(2_000);
    assert_eq!(
        jittered.compute_delay_ms(3, &mut FixedJitter(-10_000)),
        3_200
    );
    assert_eq!(
        jittered.compute_delay_ms(3, &mut FixedJitter(10_000)),
        4_800
    );
    assert_eq!(
        jittered.compute_delay_ms(6, &mut FixedJitter(10_000)),
        15_000
    );
}

#[test]
fn disconnected_or_halted_host_never_blocks_healthy_host() {
    let dir = TempDir::new().unwrap();
    let key_a = sample_key(1);
    let key_b = sample_key(2);
    let kh = pin_host(&dir, "a.example", 22, &key_a);
    record_tofu_entry(&kh, "b.example", 22, &key_b.key_type, &key_b.key_blob).unwrap();

    let policy = ReconnectPolicy {
        max_attempts: Some(2),
        server_alive_interval_ms: 5_000,
        server_alive_count_max: 2,
        ..ReconnectPolicy::default()
    };
    let mut coord = ReconnectCoordinator::new();
    coord.register_host("host-a", policy.clone(), 0);
    coord.register_host("host-b", policy, 0);
    coord.host_mut("host-a").unwrap().on_connected(0).unwrap();
    coord.host_mut("host-b").unwrap().on_connected(0).unwrap();

    let mut jitter = ZeroJitter;
    let mut dialer = FakeDialer::default();
    dialer.set_host("host-a", key_a, false);
    dialer.set_host("host-b", key_b, true);

    let targets = vec![
        ReconnectTarget {
            host_id: "host-a".to_owned(),
            hostname: "a.example".to_owned(),
            port: 22,
            known_hosts_path: kh.clone(),
        },
        ReconnectTarget {
            host_id: "host-b".to_owned(),
            hostname: "b.example".to_owned(),
            port: 22,
            known_hosts_path: kh,
        },
    ];

    // Drop host-a silently while host-b responds to keepalives.
    coord
        .host_mut("host-a")
        .unwrap()
        .on_probe_failed(5_000, &mut jitter);
    coord.host_mut("host-b").unwrap().on_probe_ok(5_000);
    coord
        .host_mut("host-a")
        .unwrap()
        .on_probe_failed(10_000, &mut jitter);
    coord.host_mut("host-b").unwrap().on_probe_ok(10_000);

    // Stepping all targets retries host-a without touching or stalling host-b.
    let step1 = coord.step_all_due(&targets, 11_000, &mut jitter, &mut dialer);
    assert!(matches!(
        step1[0].1,
        ReconnectAttemptOutcome::RetryScheduled {
            attempt: 2,
            next_retry_ms: 13_000,
            ..
        }
    ));
    assert_eq!(step1[1].1, ReconnectAttemptOutcome::NotDue);
    assert_eq!(
        coord.host("host-b").unwrap().state(),
        &ReconnectState::Healthy
    );
    assert_eq!(dialer.fetch_count("host-b"), 0);

    // Exhausting max_attempts cancels host-a; host-b remains Healthy.
    let step2 = coord.step_all_due(&targets, 13_000, &mut jitter, &mut dialer);
    assert_eq!(step2[0].1, ReconnectAttemptOutcome::HaltedCancelled);
    assert_eq!(
        coord.host("host-a").unwrap().state(),
        &ReconnectState::Cancelled
    );
    assert_eq!(
        coord.host("host-b").unwrap().connection_phase(),
        ConnectionPhase::Connected
    );
    let summaries = coord.summaries();
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].phase, ConnectionPhase::Disconnected);
    assert_eq!(summaries[1].phase, ConnectionPhase::Connected);
}

#[test]
fn mid_stream_headless_drop_resumes_from_sequence_with_zero_duplicate_tool_calls() {
    let dir = TempDir::new().unwrap();
    let key = sample_key(7);
    let kh = pin_host(&dir, "worker.example", 22, &key);

    let mut coord = ReconnectCoordinator::new();
    coord.register_host("worker", ReconnectPolicy::default(), 0);
    coord.host_mut("worker").unwrap().on_connected(0).unwrap();

    let mut jitter = ZeroJitter;
    let mut dialer = FakeDialer::default();
    dialer.set_host("worker", key.clone(), true);

    // Client applied events 0, 1, 2 before SSH dropped mid-turn.
    let mut executed_tool_calls = Vec::new();
    let mut restorer = SceneRestorer::new();
    for seq in 0..=2_u64 {
        assert!(restorer.filter_replayed_event("agent-1", seq));
        executed_tool_calls.push(seq);
    }

    // Drop connection and reconnect cleanly with known_hosts re-verified.
    coord
        .host_mut("worker")
        .unwrap()
        .on_disconnect(1_000, "broken pipe");
    coord
        .host_mut("worker")
        .unwrap()
        .schedule_next_retry(1_000, &mut jitter);
    let target = ReconnectTarget {
        host_id: "worker".to_owned(),
        hostname: "worker.example".to_owned(),
        port: 22,
        known_hosts_path: kh,
    };
    let outcome = coord.step_host_reconnect(&target, 2_000, false, &mut jitter, &mut dialer);
    assert_eq!(
        outcome,
        ReconnectAttemptOutcome::Connected {
            attempt: 1,
            fingerprint_sha256: sha256_fingerprint(&key.key_blob),
        }
    );

    // Plan recovery from snapshot holding last_sequence = 2.
    let mut watermarks = BTreeMap::new();
    watermarks.insert("agent-1".to_owned(), 2);
    let snapshot = SessionRecoverySnapshot {
        schema_version: SYNERGY_SCHEMA_VERSION,
        workspace_id: "ws-ops".to_owned(),
        page_id: "pg-agent".to_owned(),
        host_id: Some("worker".to_owned()),
        cwd: "/srv/zenpi".to_owned(),
        layout: BentoLayoutSpec::preset_default(PresetKind::Goal),
        pty_ids: vec!["pty-main".to_owned()],
        headless_sequences: watermarks,
        scrollback_tail: BTreeMap::new(),
        updated_ms: 2_000,
    };
    let mut alive_ptys = BTreeSet::new();
    alive_ptys.insert("pty-main".to_owned());
    let plan = restorer.plan(&snapshot, &alive_ptys).unwrap();
    let mut exec = RecordingExecutor::default();
    let rec_outcome = restorer.execute(&plan, &mut exec);
    assert!(rec_outcome.is_clean());
    assert_eq!(rec_outcome.reattached_ptys, vec!["pty-main"]);
    assert!(rec_outcome.spawned_ptys.is_empty());

    // Exact wire command emitted: {"type":"resume","from_sequence":3}.
    assert_eq!(exec.resumes.len(), 1);
    assert_eq!(exec.resumes[0].0, "agent-1");
    assert_eq!(exec.resumes[0].1, r#"{"type":"resume","from_sequence":3}"#);
    let parsed: HeadlessResumeCommand = serde_json::from_str(&exec.resumes[0].1).unwrap();
    assert_eq!(parsed, HeadlessResumeCommand::new(3));

    // Overlapping/duplicate replay (1, 2, 3, 3, 4) -> ONLY 3 and 4 execute!
    for seq in [1_u64, 2, 3, 3, 4] {
        if restorer.filter_replayed_event("agent-1", seq) {
            executed_tool_calls.push(seq);
        }
    }
    assert_eq!(executed_tool_calls, vec![0, 1, 2, 3, 4]);

    // Fresh unseen stream starting at seq = 0 admits 0 once, rejects duplicate 0.
    let mut fresh = SeenSequenceTracker::new();
    assert_eq!(fresh.next_from_sequence("new-agent"), 0);
    assert!(fresh.accept_event("new-agent", 0));
    assert!(!fresh.accept_event("new-agent", 0));
    assert_eq!(fresh.next_from_sequence("new-agent"), 1);
}

#[test]
fn mitm_key_swap_and_revoked_and_unknown_keys_fail_closed_on_reconnect() {
    let dir = TempDir::new().unwrap();
    let good_key = sample_key(10);
    let evil_key = sample_key(99);
    let revoked_key = sample_key(55);
    let kh = pin_host(&dir, "bastion.example", 2222, &good_key);

    // Append a @revoked entry for rev.example.
    let mut content = fs::read_to_string(&kh).unwrap();
    content.push_str(&format!(
        "@revoked rev.example ssh-ed25519 {}\n",
        STANDARD.encode(&revoked_key.key_blob)
    ));
    fs::write(&kh, content).unwrap();

    let mut coord = ReconnectCoordinator::new();
    coord.register_host("bastion", ReconnectPolicy::default(), 0);
    coord.register_host("rev", ReconnectPolicy::default(), 0);
    coord.register_host("unknown", ReconnectPolicy::default(), 0);
    for id in ["bastion", "rev", "unknown"] {
        coord.host_mut(id).unwrap().on_connected(0).unwrap();
        coord.host_mut(id).unwrap().on_disconnect(100, "link lost");
        coord
            .host_mut(id)
            .unwrap()
            .schedule_next_retry(100, &mut ZeroJitter);
    }

    let mut jitter = ZeroJitter;
    let mut dialer = FakeDialer::default();
    dialer.set_host("bastion", evil_key, true);
    dialer.set_host("rev", revoked_key, true);
    dialer.set_host("unknown", sample_key(44), true);

    let bastion_target = ReconnectTarget {
        host_id: "bastion".to_owned(),
        hostname: "bastion.example".to_owned(),
        port: 2222,
        known_hosts_path: kh.clone(),
    };
    let rev_target = ReconnectTarget {
        host_id: "rev".to_owned(),
        hostname: "rev.example".to_owned(),
        port: 22,
        known_hosts_path: kh.clone(),
    };
    let unknown_target = ReconnectTarget {
        host_id: "unknown".to_owned(),
        hostname: "unknown.example".to_owned(),
        port: 22,
        known_hosts_path: kh,
    };

    // 1. Key swap -> immediate MitmAlert, establish() NEVER called.
    let res = coord.step_host_reconnect(&bastion_target, 1_100, false, &mut jitter, &mut dialer);
    assert!(matches!(
        res,
        ReconnectAttemptOutcome::HaltedMitm { challenge } if challenge.is_mismatch
    ));
    assert_eq!(dialer.fetch_count("bastion"), 1);
    assert_eq!(dialer.establish_count("bastion"), 0);
    assert!(coord.host("bastion").unwrap().state().is_halted_for_mitm());

    // Subsequent auto retry, manual retry, cancel, and on_connected all refuse.
    let res_auto =
        coord.step_host_reconnect(&bastion_target, 99_000, false, &mut jitter, &mut dialer);
    let res_manual =
        coord.step_host_reconnect(&bastion_target, 99_000, true, &mut jitter, &mut dialer);
    assert!(matches!(
        res_auto,
        ReconnectAttemptOutcome::HaltedMitm { .. }
    ));
    assert!(matches!(
        res_manual,
        ReconnectAttemptOutcome::HaltedMitm { .. }
    ));
    assert_eq!(dialer.fetch_count("bastion"), 1);
    assert_eq!(dialer.establish_count("bastion"), 0);
    assert!(coord.host_mut("bastion").unwrap().trigger_retry().is_err());
    assert!(
        coord
            .host_mut("bastion")
            .unwrap()
            .on_connected(100_000)
            .is_err()
    );
    assert!(
        coord
            .host_mut("bastion")
            .unwrap()
            .cancel()
            .is_halted_for_mitm()
    );

    // 2. @revoked key -> immediate MitmAlert, establish() NEVER called.
    let rev_res = coord.step_host_reconnect(&rev_target, 1_100, false, &mut jitter, &mut dialer);
    assert!(matches!(
        rev_res,
        ReconnectAttemptOutcome::HaltedMitm { challenge } if challenge.is_mismatch
    ));
    assert_eq!(dialer.establish_count("rev"), 0);

    // 3. Unknown key -> never auto-trust, establish() NEVER called.
    let unk_res =
        coord.step_host_reconnect(&unknown_target, 1_100, false, &mut jitter, &mut dialer);
    assert!(matches!(
        unk_res,
        ReconnectAttemptOutcome::HostKeyUnknown { challenge, .. } if !challenge.is_mismatch
    ));
    assert_eq!(dialer.establish_count("unknown"), 0);
}

#[test]
fn simulated_sigkill_restart_restores_checkpoint_workspace_bento_ring_tail_and_watermarks() {
    let dir = TempDir::new().unwrap();
    let cp_path = dir.path().join("durable").join("scene.json");

    // Pre-crash durable byte ring exceeding 512 KiB caps strictly at 512 KiB.
    let mut ring = OutputRing::default();
    let chunk = "中".repeat(200_000); // 600_000 bytes > 512 KiB
    ring.push(chunk.as_bytes());
    let ring_snap = ring.snapshot();
    assert_eq!(ring_snap.bytes.len(), MAX_RING_TAIL_BYTES);
    assert!(ring_snap.truncated);

    // Direct truncation of >512 KiB UTF-8 string inside SceneRestorer aligns to UTF-8 boundary.
    let oversized_tail = format!("prefix-{chunk}");

    let freeform_spec = FreeformLayoutSpec {
        root: Some(FreeformNode::Split {
            id: 1,
            axis: Axis::Horizontal,
            ratio: 0.5,
            first: Box::new(FreeformNode::Leaf {
                slot_id: "pane-0".to_owned(),
            }),
            second: Box::new(FreeformNode::Leaf {
                slot_id: "pane-1".to_owned(),
            }),
        }),
        magnified: None,
    };
    let mut cp = SceneCheckpoint::new(
        "ws-prod",
        vec![WorkspaceCheckpoint {
            workspace_id: "ws-prod".to_owned(),
            active_page_id: "pg-freeform".to_owned(),
            pages: vec![PageCheckpoint {
                page_id: "pg-freeform".to_owned(),
                cwd: "/srv/app".to_owned(),
                layout: BentoLayoutSpec::freeform_default(freeform_spec.clone()),
                panes: vec![
                    PaneCheckpoint {
                        pane_id: "pane-0".to_owned(),
                        pty_id: "pty-alive".to_owned(),
                        cwd: "/srv/app".to_owned(),
                        ring_seq: ring.seq(),
                    },
                    PaneCheckpoint {
                        pane_id: "pane-1".to_owned(),
                        pty_id: "pty-dead".to_owned(),
                        cwd: "/srv/app".to_owned(),
                        ring_seq: 12,
                    },
                ],
            }],
        }],
        1_700_000_000_500,
    );
    cp.headless_last_sequence.insert("worker-a".to_owned(), 41);
    cp.headless_last_sequence.insert("worker-b".to_owned(), 9);
    save_checkpoint(&cp_path, &cp).unwrap();

    // Simulated SIGKILL: drop all in-memory state, reload solely from 0600 checkpoint.
    drop(cp);
    let loaded = load_checkpoint(&cp_path).unwrap();

    let mut tails = BTreeMap::new();
    tails.insert("pty-alive".to_owned(), oversized_tail);
    tails.insert("pty-dead".to_owned(), "last-output-before-exit".to_owned());

    let mut alive_ptys = BTreeSet::new();
    alive_ptys.insert("pty-alive".to_owned());

    let mut restorer = SceneRestorer::new();
    let plan = restorer
        .plan_from_checkpoint(&loaded, Some("prod-host".to_owned()), &tails, &alive_ptys)
        .unwrap();
    let mut exec = RecordingExecutor::default();
    let outcome = restorer.execute(&plan, &mut exec);
    assert!(outcome.is_clean());

    // Workspace identity, CWD, and Bento mode preserved cleanly.
    let ws = exec.workspace.unwrap();
    assert_eq!(ws.workspace_id, "ws-prod");
    assert_eq!(ws.page_id, "pg-freeform");
    assert_eq!(ws.host_id.as_deref(), Some("prod-host"));
    assert_eq!(ws.cwd, "/srv/app");
    assert_eq!(ws.mode, PageViewMode::Freeform);
    assert_eq!(ws.layout.freeform, Some(freeform_spec));

    // Alive durable PTY reattached with no duplicate shell; dead PTY respawned cleanly.
    assert_eq!(outcome.reattached_ptys, vec!["pty-alive"]);
    assert_eq!(outcome.spawned_ptys, vec!["pty-dead"]);
    assert_eq!(outcome.truncated_tails, vec!["pty-alive"]);
    let reattached_tail = &exec.reattached[0].1;
    assert_eq!(reattached_tail.len(), 524_286);
    assert!(reattached_tail.len() <= MAX_RING_TAIL_BYTES);
    assert!(std::str::from_utf8(reattached_tail).is_ok());
    assert_eq!(exec.spawned[0].0, "pty-dead");
    assert_eq!(exec.spawned[0].1, "/srv/app");
    assert_eq!(exec.spawned[0].2, b"last-output-before-exit");

    // Headless agent cursors emitted strictly at last_sequence + 1.
    assert_eq!(
        outcome.resumed_agents,
        vec![("worker-a".to_owned(), 42), ("worker-b".to_owned(), 10)]
    );
    assert_eq!(exec.resumes[0].1, r#"{"type":"resume","from_sequence":42}"#);
    assert_eq!(exec.resumes[1].1, r#"{"type":"resume","from_sequence":10}"#);
    assert!(!restorer.filter_replayed_event("worker-a", 41));
    assert!(restorer.filter_replayed_event("worker-a", 42));

    // Reject corrupt / wrong-version snapshots and invalid BentoLayoutSpec fail-closed.
    let mut bad_version = loaded.to_recovery_snapshot().unwrap();
    bad_version.schema_version = 999;
    assert!(matches!(
        restorer.plan(&bad_version, &alive_ptys),
        Err(RecoveryError::InvalidLayout(_))
    ));

    let mut bad_layout = loaded.to_recovery_snapshot().unwrap();
    bad_layout.layout.schema_version = 77;
    assert!(matches!(
        restorer.plan(&bad_layout, &alive_ptys),
        Err(RecoveryError::InvalidLayout(_))
    ));

    let mut bad_cwd = loaded.to_recovery_snapshot().unwrap();
    bad_cwd.cwd = "/srv/bad\0cwd".to_owned();
    assert!(matches!(
        restorer.plan(&bad_cwd, &alive_ptys),
        Err(RecoveryError::InvalidCwd(_))
    ));

    let mut dup_pty = loaded.to_recovery_snapshot().unwrap();
    dup_pty.pty_ids = vec!["pty-x".to_owned(), "pty-x".to_owned()];
    assert!(matches!(
        restorer.plan(&dup_pty, &alive_ptys),
        Err(RecoveryError::InvalidSnapshot(_))
    ));

    let mut overflow_seq = loaded.to_recovery_snapshot().unwrap();
    overflow_seq
        .headless_sequences
        .insert("worker-max".to_owned(), u64::MAX);
    assert!(matches!(
        restorer.plan(&overflow_seq, &alive_ptys),
        Err(RecoveryError::InvalidSnapshot(_))
    ));

    // Also verify Dashboard mode round-trips cleanly.
    let mut dash = loaded.to_recovery_snapshot().unwrap();
    dash.layout = BentoLayoutSpec::dashboard_default();
    let dash_plan = restorer.plan(&dash, &alive_ptys).unwrap();
    assert_eq!(dash_plan.workspace.mode, PageViewMode::Dashboard);
}
