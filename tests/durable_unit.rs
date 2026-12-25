//! Durable session ring, checkpoint, and UDS tests relocated from `src/synergy/durable.rs` (ZPP-009).

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use std::fs::{self, OpenOptions};
use zenpi::synergy::bento::{BentoLayoutSpec, PresetKind};
use zenpi::synergy::durable::*;

fn sample_checkpoint() -> SceneCheckpoint {
    let mut cp = SceneCheckpoint::new(
        "ws-alpha",
        vec![WorkspaceCheckpoint {
            workspace_id: "ws-alpha".into(),
            active_page_id: "page-main".into(),
            pages: vec![PageCheckpoint {
                page_id: "page-main".into(),
                cwd: "/tmp/project".into(),
                layout: BentoLayoutSpec::preset_default(PresetKind::Goal),
                panes: vec![PaneCheckpoint {
                    pane_id: "pane-0".into(),
                    pty_id: "pty-abc".into(),
                    cwd: "/tmp/project".into(),
                    ring_seq: 42,
                }],
            }],
        }],
        1_700_000_000_000,
    );
    cp.headless_last_sequence.insert("agent-1".into(), 19);
    cp
}

#[test]
fn output_ring_enforces_fifo_cap_and_reports_truncation() {
    let mut ring = OutputRing::new(8);
    assert_eq!(ring.push(b"12345"), 5);
    assert_eq!(ring.snapshot().bytes, b"12345");
    assert_eq!(ring.push(b"67890"), 10);
    let snap = ring.snapshot();
    assert_eq!(snap.bytes, b"34567890");
    assert_eq!(snap.seq, 10);
    assert_eq!(snap.base_seq, 2);
    assert_eq!(snap.dropped_bytes, 2);
    assert!(snap.truncated);

    // Incremental catch-up inside window stays exact and non-truncated.
    let delta = ring.read_since(6);
    assert_eq!(delta.bytes, b"7890");
    assert!(!delta.truncated);

    // Cursor before base_seq reports truncation and replays retained tail.
    let stale = ring.read_since(0);
    assert_eq!(stale.bytes, b"34567890");
    assert!(stale.truncated);

    // Single push larger than ring retains only the final `capacity` bytes.
    assert_eq!(ring.push(b"ABCDEFGHIJKLM"), 23);
    let after_big = ring.snapshot();
    assert_eq!(after_big.bytes, b"FGHIJKLM");
    assert_eq!(after_big.base_seq, 15);
    assert_eq!(after_big.dropped_bytes, 2 + 8 + 5);
}

#[test]
fn output_ring_clamps_to_512_kib_max() {
    let ring = OutputRing::new(DEFAULT_RING_BYTES * 4);
    assert_eq!(ring.capacity(), DEFAULT_RING_BYTES);
}

#[test]
fn checkpoint_atomic_round_trip_and_tamper_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state").join("scene.json");
    let cp = sample_checkpoint();
    save_checkpoint(&path, &cp).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        let dir_mode = fs::symlink_metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    let loaded = load_checkpoint(&path).unwrap();
    assert_eq!(loaded, cp);

    // Tamper a single value inside the JSON payload -> checksum mismatch.
    let raw = fs::read_to_string(&path).unwrap();
    let tampered = raw.replace("/tmp/project", "/tmp/evil");
    assert_ne!(raw, tampered);
    fs::write(&path, tampered).unwrap();
    assert!(matches!(
        load_checkpoint(&path),
        Err(DurableError::ChecksumMismatch)
    ));

    // Unknown field -> rejected fail-closed.
    let injected = raw.replace("\"checkpoint\":{", "\"extra\":1,\"checkpoint\":{");
    fs::write(&path, injected).unwrap();
    assert!(matches!(load_checkpoint(&path), Err(DurableError::Json(_))));

    // Loose permissions -> rejected on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        save_checkpoint(&path, &cp).unwrap();
        let mut perms = fs::symlink_metadata(&path).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&path, perms).unwrap();
        assert!(matches!(
            load_checkpoint(&path),
            Err(DurableError::InsecurePermissions { .. })
        ));
    }

    // Oversize file -> rejected before full read.
    let big = dir.path().join("oversize.json");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&big).unwrap();
    file.set_len((MAX_CHECKPOINT_BYTES as u64) + 1).unwrap();
    drop(file);
    assert!(matches!(
        load_checkpoint(&big),
        Err(DurableError::CheckpointTooLarge { .. })
    ));

    // Symlink destination -> rejected on both load and save.
    #[cfg(unix)]
    {
        let link = dir.path().join("state").join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(matches!(
            load_checkpoint(&link),
            Err(DurableError::SymlinkRefused(_))
        ));
        assert!(matches!(
            save_checkpoint(&link, &cp),
            Err(DurableError::SymlinkRefused(_))
        ));
    }
}

#[test]
fn recovery_snapshot_merge_keeps_monotonic_watermarks() {
    let mut cp = sample_checkpoint();
    let mut snap = cp.to_recovery_snapshot().unwrap();
    snap.headless_sequences.insert("agent-1".into(), 5);
    snap.headless_sequences.insert("agent-2".into(), 7);
    snap.updated_ms += 100;
    cp.apply_recovery_snapshot(&snap).unwrap();
    assert_eq!(cp.headless_last_sequence.get("agent-1"), Some(&19));
    assert_eq!(cp.headless_last_sequence.get("agent-2"), Some(&7));
}

#[test]
fn durable_cursor_domains_separate_pty_headless_and_strip_retired_goals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state").join("historical.json");

    // Build a historical checkpoint carrying all three cursor domains:
    // 1. PTY byte cursor (`pty-abc` at byte 42)
    // 2. Live headless agent cursor (`agent-1` at event seq 19)
    // 3. Historical retired `goal:<target>` watermark + `goal_daemons` entry
    let mut cp = sample_checkpoint();
    cp.headless_last_sequence
        .insert("goal:legacy-fix".into(), 5);
    cp.upsert_goal_daemon(GoalDaemonCheckpoint {
        target: "legacy-fix".into(),
        goal_id: "g-1".into(),
        session_path: "/tmp/legacy.jsonl".into(),
        status: "completed".into(),
        pid: None,
        pid_alive: false,
        attempts_used: 5,
        receipt_count: 2,
        latest_receipt_status: Some("green".into()),
        updated_at_ms: 1_700_000_000_001,
    });
    cp.upsert_goal_daemon(GoalDaemonCheckpoint {
        target: "daemon-only".into(),
        goal_id: "g-2".into(),
        session_path: "/tmp/daemon.jsonl".into(),
        status: "stopped".into(),
        pid: None,
        pid_alive: false,
        attempts_used: 3,
        receipt_count: 1,
        latest_receipt_status: None,
        updated_at_ms: 1_700_000_000_002,
    });

    // Historical checkpoint still saves, loads, and passes SHA-256 verification.
    save_checkpoint(&path, &cp).unwrap();
    let loaded = load_checkpoint(&path).unwrap();
    assert_eq!(loaded, cp);
    assert_eq!(loaded.goal_daemons.len(), 2);

    // Domain 1: PTY byte cursors remain cleanly typed as PtyByteCursor.
    let pty_cursors = loaded.pty_byte_cursors();
    assert_eq!(pty_cursors.get("pty-abc"), Some(&PtyByteCursor::new(42)));

    // Domain 2: live_headless_cursors() strictly excludes retired `goal:*` keys.
    let live = loaded.live_headless_cursors();
    assert_eq!(live.len(), 1);
    assert_eq!(live.get("agent-1"), Some(&HeadlessEventSeq::new(19)));
    assert!(!live.contains_key("goal:legacy-fix"));
    assert!(!live.contains_key("goal:daemon-only"));

    // Domain 3: retired_goal_cursors() retains read-only audit records.
    let retired = loaded.retired_goal_cursors();
    assert_eq!(
        retired,
        vec![
            RetiredGoalCursor {
                key: "goal:daemon-only".into(),
                target: "daemon-only".into(),
                attempts_used: 3,
            },
            RetiredGoalCursor {
                key: "goal:legacy-fix".into(),
                target: "legacy-fix".into(),
                attempts_used: 5,
            },
        ]
    );

    // Recovery snapshot NEVER emits a headless resume for retired `goal:*` keys.
    let rec = loaded.to_recovery_snapshot().unwrap();
    assert_eq!(rec.headless_sequences.len(), 1);
    assert_eq!(rec.headless_sequences.get("agent-1"), Some(&19));
    assert!(
        rec.headless_sequences
            .keys()
            .all(|k| !is_retired_goal_cursor_key(k))
    );

    // Recording a retired `goal:*` key into live headless cursors fails closed.
    let mut clean = loaded;
    assert!(matches!(
        clean.record_headless_seq("goal:nope", HeadlessEventSeq::new(1)),
        Err(DurableError::InvalidCheckpoint(_))
    ));
    clean
        .record_headless_seq("agent-1", HeadlessEventSeq::new(25))
        .unwrap();
    assert_eq!(
        clean.live_headless_cursors().get("agent-1"),
        Some(&HeadlessEventSeq::new(25))
    );

    // Explicit stripping drops legacy `goal:*` from headless_last_sequence
    // while keeping `goal_daemons` decode-compatible.
    assert_eq!(clean.strip_retired_goal_cursors(), 1);
    assert!(!clean.headless_last_sequence.contains_key("goal:legacy-fix"));
    assert_eq!(clean.goal_daemons.len(), 2);

    // Applying a snapshot that somehow carries a `goal:*` key skips it.
    let mut contaminated = rec;
    contaminated
        .headless_sequences
        .insert("goal:injected".into(), 99);
    clean.apply_recovery_snapshot(&contaminated).unwrap();
    assert!(!clean.headless_last_sequence.contains_key("goal:injected"));
}

#[cfg(unix)]
#[test]
fn uds_server_enforces_0700_0600_and_supports_attach_write_resize_checkpoint_detach() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct RecordedCalls {
        writes: Vec<(String, Vec<u8>)>,
        resizes: Vec<(String, u16, u16)>,
    }

    struct RecordingControl(Arc<Mutex<RecordedCalls>>);

    impl DurablePaneControl for RecordingControl {
        fn write_pane(&mut self, pane_id: &str, bytes: &[u8]) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .writes
                .push((pane_id.to_owned(), bytes.to_vec()));
            Ok(())
        }
        fn resize_pane(&mut self, pane_id: &str, rows: u16, cols: u16) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .resizes
                .push((pane_id.to_owned(), rows, cols));
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let sock_dir = dir.path().join("run");
    let sock_path = sock_dir.join("durable.sock");
    let cp_path = dir.path().join("state").join("scene.json");

    let mut reg = DurableRegistry::new();
    reg.register_pane("pane-0", "pty-abc", "/tmp/project", 24, 80);
    reg.push_output("pane-0", b"hello durable");
    reg.set_checkpoint_store(cp_path.clone(), sample_checkpoint());
    let reg = Arc::new(Mutex::new(reg));

    let server = DurableUdsServer::bind(&sock_path, Arc::clone(&reg)).unwrap();
    assert_eq!(
        fs::symlink_metadata(&sock_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(&sock_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let recorded = Arc::new(Mutex::new(RecordedCalls::default()));
    let handle = server.spawn(Box::new(RecordingControl(Arc::clone(&recorded))));

    let listed = DurableUdsClient::send_request(&sock_path, &DurableRequest::List).unwrap();
    match listed {
        DurableResponse::PaneList { panes } => {
            assert_eq!(panes.len(), 1);
            assert_eq!(panes[0].seq, 13);
        }
        other => panic!("unexpected list response: {other:?}"),
    }

    let attached = DurableUdsClient::send_request(
        &sock_path,
        &DurableRequest::Attach {
            pane_id: "pane-0".into(),
            since_seq: None,
        },
    )
    .unwrap();
    let client_id = match attached {
        DurableResponse::Attached {
            client_id,
            seq,
            data_b64,
            ..
        } => {
            assert_eq!(seq, 13);
            assert_eq!(BASE64_STANDARD.decode(data_b64).unwrap(), b"hello durable");
            client_id
        }
        other => panic!("unexpected attach response: {other:?}"),
    };

    let written = DurableUdsClient::send_request(
        &sock_path,
        &DurableRequest::Write {
            pane_id: "pane-0".into(),
            data_b64: BASE64_STANDARD.encode(b"ls\r"),
        },
    )
    .unwrap();
    assert!(matches!(
        written,
        DurableResponse::Ok {
            written: Some(3),
            ..
        }
    ));

    let resized = DurableUdsClient::send_request(
        &sock_path,
        &DurableRequest::Resize {
            pane_id: "pane-0".into(),
            rows: 40,
            cols: 120,
        },
    )
    .unwrap();
    assert!(matches!(resized, DurableResponse::Ok { .. }));

    let saved = DurableUdsClient::send_request(&sock_path, &DurableRequest::Checkpoint).unwrap();
    assert!(matches!(saved, DurableResponse::CheckpointSaved { .. }));
    let reloaded = load_checkpoint(&cp_path).unwrap();
    assert_eq!(reloaded.workspaces[0].pages[0].panes[0].ring_seq, 13);

    let detached = DurableUdsClient::send_request(
        &sock_path,
        &DurableRequest::Detach {
            pane_id: "pane-0".into(),
            client_id,
        },
    )
    .unwrap();
    assert!(matches!(detached, DurableResponse::Ok { .. }));

    handle.shutdown();
    assert!(!sock_path.exists());
    {
        let calls = recorded.lock().unwrap();
        assert_eq!(calls.writes, vec![("pane-0".to_owned(), b"ls\r".to_vec())]);
        assert_eq!(calls.resizes, vec![("pane-0".to_owned(), 40, 120)]);
    }

    // Loose parent dir perms must be refused fail-closed.
    let loose_dir = dir.path().join("loose");
    fs::create_dir(&loose_dir).unwrap();
    let mut perms = fs::symlink_metadata(&loose_dir).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&loose_dir, perms).unwrap();
    let result = DurableUdsServer::bind(&loose_dir.join("s.sock"), Arc::clone(&reg));
    assert!(matches!(
        result,
        Err(DurableError::InsecurePermissions { .. })
    ));

    let cp_result = save_checkpoint(&loose_dir.join("cp.json"), &sample_checkpoint());
    assert!(matches!(
        cp_result,
        Err(DurableError::InsecurePermissions { .. })
    ));
}
