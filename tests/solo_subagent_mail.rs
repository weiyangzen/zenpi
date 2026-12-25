//! ZPP-012 integration tests:
//! - Live v2 1-to-many subagent pipe supervisor + 2 MiB/worker (8 MiB host) comm ring + OC-002
//! - Bridge v2 schema_version/digest framing + child-side stale digest rejection on Command::Approve
//! - Side-effect-split `session_mail_read` / `session_mail_send` with > 64 KiB MediaBlobStore BlobRef spill
//! - `edit_file` atomic multi-hunk edits + rollback + closest-line mismatch hint
//! - Host-routed `/agent` (`/subagents`), `/mail`, `/cost`, `/rewind` preserving `/agents` alias

mod support;

use std::{fs, path::Path, time::Duration};

use serde_json::{Value, json};
use support::scripted::{ScriptedBackend, call, text};
use tempfile::tempdir;
use zenpi::{
    approval::{ApprovalDecision, ApprovalMode, ApprovalPolicy, ApprovalRequest},
    core::{Agent, TurnInputRequest},
    dag::{
        ChildApprovalPolicy, DagStore, MAX_HOST_COMM_RING_BYTES, MAX_WORKER_COMM_RING_BYTES,
        SubagentShutdownGuard, approve_worker, build_worker_args_with_tools, cancel_worker,
        host_comm_ring_bytes, ingest_worker_frame_line, shutdown_all_workers,
        worker_comm_ring_bytes, worker_recent_frames, worker_snapshots,
    },
    headless::run_async_streams,
    protocol::{Command, PROTOCOL_VERSION, parse_line},
    session::SessionStore,
    slash::{
        AgentControlAction, ApproveDecision, MailControlAction, RewindControlAction, SessionAction,
        SlashCommand, agent_control, cost_control, mail_control, parse as parse_slash,
        resource_input_candidate, rewind_control,
    },
    synergy::{
        agent_graph::AgentStatus,
        bridge::{
            ApprovalReply, CancelRequest, SteerRequest, build_approval_jsonl, build_cancel_jsonl,
            build_resume_jsonl, build_steer_jsonl,
        },
    },
    tools::{
        BuiltinSelection, SideEffectPolicy, ToolCall, ToolContext, ToolRegistry, ToolResult,
        ToolSideEffect,
    },
};

#[test]
fn bridge_v2_frames_emit_schema_version_2_and_decode_approve_digest() {
    let resume = build_resume_jsonl(7, Some("r-1")).unwrap();
    let steer = build_steer_jsonl(&SteerRequest {
        agent_id: "w1".into(),
        text: "continue".into(),
        expected_turn_id: None,
        request_id: Some("s-1".into()),
    })
    .unwrap();
    let cancel = build_cancel_jsonl(&CancelRequest {
        agent_id: "w1".into(),
        target_id: "t-1".into(),
        request_id: Some("c-1".into()),
        reason: Some("stop".into()),
    })
    .unwrap();
    let approve = build_approval_jsonl(&ApprovalReply {
        request_id: "apr-42".into(),
        digest: "abcdef1234".into(),
        decision: ApprovalDecision::Allow,
        remember: true,
        note: Some("verified diff".into()),
    })
    .unwrap();

    for raw in [&resume, &steer, &cancel, &approve] {
        let v: Value = serde_json::from_str(raw.trim()).unwrap();
        assert_eq!(
            v["schema_version"].as_u64(),
            Some(u64::from(PROTOCOL_VERSION))
        );
    }

    let cmd = parse_line(approve.trim()).unwrap().into_command().unwrap();
    assert_eq!(
        cmd,
        Command::Approve {
            approval_id: "apr-42".into(),
            decision: ApprovalDecision::Allow,
            remember: true,
            digest: Some("abcdef1234".into()),
            message: Some("verified diff".into()),
        }
    );
}

#[test]
fn headless_approve_enforces_optional_digest_without_claiming_on_mismatch() {
    let dir = tempdir().unwrap();
    let session_path = dir.path().join("approve-digest.jsonl");
    let backend = ScriptedBackend::new([
        call(
            "call-write-1",
            "write_file",
            json!({"path": "hello.txt", "content": "ok\n"}),
        ),
        text("wrote hello.txt"),
    ]);
    let mut agent = Agent::new(
        SessionStore::open(&session_path).unwrap(),
        Box::new(backend),
    );
    agent.set_tools(
        ToolRegistry::with_all_builtins().unwrap(),
        ToolContext::new(dir.path()).unwrap(),
        SideEffectPolicy::all_builtins(),
    );
    agent.set_approval_policy(ApprovalPolicy {
        mode: ApprovalMode::ReadOnly,
        ..ApprovalPolicy::default()
    });

    let (tx_in, rx_in) = std::sync::mpsc::channel::<String>();
    let (tx_out, rx_out) = std::sync::mpsc::channel::<String>();

    struct ChannelReader {
        rx: std::sync::mpsc::Receiver<String>,
        buf: Vec<u8>,
        pos: usize,
    }
    impl std::io::Read for ChannelReader {
        fn read(&mut self, dst: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.buf.len() {
                match self.rx.recv() {
                    Ok(line) => {
                        self.buf = line.into_bytes();
                        self.pos = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let n = dst.len().min(self.buf.len() - self.pos);
            dst[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    struct LineWriter {
        tx: std::sync::mpsc::Sender<String>,
        pending: Vec<u8>,
    }
    impl std::io::Write for LineWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.pending.extend_from_slice(buf);
            while let Some(pos) = self.pending.iter().position(|b| *b == b'\n') {
                let line = String::from_utf8_lossy(&self.pending[..=pos]).into_owned();
                let _ = self.tx.send(line);
                self.pending.drain(..=pos);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let handle = std::thread::spawn(move || {
        let reader = ChannelReader {
            rx: rx_in,
            buf: Vec::new(),
            pos: 0,
        };
        let mut writer = LineWriter {
            tx: tx_out,
            pending: Vec::new(),
        };
        run_async_streams(agent, reader, &mut writer).unwrap();
    });

    tx_in
        .send(
            "{\"schema_version\":2,\"type\":\"prompt\",\"id\":\"p1\",\"text\":\"write file\"}\n"
                .into(),
        )
        .unwrap();

    // Wait for approval_request event and compute real digest.
    let approval_req: ApprovalRequest = loop {
        let line = rx_out.recv_timeout(Duration::from_secs(5)).unwrap();
        let val: Value = serde_json::from_str(line.trim()).unwrap();
        if val["type"] == "event" && val["event"]["type"] == "approval_request" {
            break serde_json::from_value(val["event"]["approval"].clone()).unwrap();
        }
    };
    let good_digest = approval_req.digest().unwrap();

    // 1. Send WRONG digest: must reject with stale_approval_digest and NOT execute tool.
    let bad_frame = build_approval_jsonl(&ApprovalReply {
        request_id: approval_req.request_id.clone(),
        digest: "0000000000000000".into(),
        decision: ApprovalDecision::Allow,
        remember: false,
        note: Some("bad digest".into()),
    })
    .unwrap();
    tx_in.send(bad_frame).unwrap();

    let bad_resp: Value = loop {
        let line = rx_out.recv_timeout(Duration::from_secs(5)).unwrap();
        let val: Value = serde_json::from_str(line.trim()).unwrap();
        if val["type"] == "response"
            && matches!(val["command"].as_str(), Some("approve" | "approval"))
        {
            break val;
        }
    };
    assert_eq!(bad_resp["success"], Value::Bool(false));
    assert_eq!(
        bad_resp["code"],
        Value::String("stale_approval_digest".into())
    );
    assert!(!dir.path().join("hello.txt").exists());

    // 2. Send GOOD digest: must succeed and write file.
    let good_frame = build_approval_jsonl(&ApprovalReply {
        request_id: approval_req.request_id.clone(),
        digest: good_digest,
        decision: ApprovalDecision::Allow,
        remember: false,
        note: Some("approved!".into()),
    })
    .unwrap();
    // Use a distinct outer request id so idempotency cache does not replay the bad response.
    let mut good_val: Value = serde_json::from_str(good_frame.trim()).unwrap();
    good_val["id"] = Value::String("apr-good-2".into());
    tx_in
        .send(format!("{}\n", serde_json::to_string(&good_val).unwrap()))
        .unwrap();

    let mut prompt_done = false;
    while !prompt_done {
        let line = rx_out.recv_timeout(Duration::from_secs(5)).unwrap();
        let val: Value = serde_json::from_str(line.trim()).unwrap();
        if val["type"] == "response" && val["id"] == "p1" {
            assert_eq!(val["success"], Value::Bool(true));
            prompt_done = true;
        }
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "ok\n"
    );
    drop(tx_in);
    handle.join().unwrap();
}

#[cfg(unix)]
#[test]
fn subagent_live_v2_pipe_approval_comm_ring_oc002_and_shutdown_guard() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Verify OC-002 --tools allow-list propagation.
    let scoped = build_worker_args_with_tools(
        Path::new("/tmp/w.jsonl"),
        ChildApprovalPolicy::Inherit,
        Some(&["read_file".to_owned(), "edit_file".to_owned()]),
    );
    let scoped_strs: Vec<String> = scoped
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(!scoped_strs.contains(&"--auto".to_owned()));
    assert!(
        scoped_strs
            .windows(2)
            .any(|w| w == ["--tools", "read_file,edit_file"])
    );

    let none_args = build_worker_args_with_tools(
        Path::new("/tmp/w.jsonl"),
        ChildApprovalPolicy::Inherit,
        Some(&[]),
    );
    let none_strs: Vec<String> = none_args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(none_strs.windows(2).any(|w| w == ["--tools", "none"]));

    // 2. Spawn a live v2 stub worker via DagSpawnTool with default_dag_node("main")
    //    and exercise stdout teeing, approval_request parsing, approve_worker, cancel_worker,
    //    and RAII SubagentShutdownGuard cleanup.
    let _ = shutdown_all_workers(Duration::from_millis(50));
    let dir = tempdir().unwrap();
    let stub = dir.path().join("live_v2_worker.sh");
    let approval_fixture = ApprovalRequest {
        request_id: "apr-child-1".into(),
        turn_id: "turn-child-1".into(),
        call_id: "call-child-1".into(),
        tool: "write_file".into(),
        side_effect: ToolSideEffect::WorkspaceWrite,
        origin: zenpi::tools::ToolOrigin::AgentTool,
        policy_digest: None,
        lease_id: None,
        arguments: json!({"path": "out.txt", "content": "hi"}),
        preview: None,
    };
    let expected_digest = approval_fixture.digest().unwrap();
    let approval_event = json!({
        "schema_version": 2,
        "sequence": 3,
        "type": "event",
        "turn_id": "turn-child-1",
        "event": {
            "type": "approval_request",
            "approval": approval_fixture,
        }
    });
    let script = format!(
        r#"#!/bin/sh
IFS= read -r first_prompt
printf '%s\n' "$first_prompt"
printf '{{"schema_version":2,"sequence":1,"type":"event","turn_id":"turn-child-1","event":{{"type":"text_delta","delta":"working on task"}}}}\n'
printf '{{"schema_version":2,"sequence":2,"type":"event","turn_id":"turn-child-1","event":{{"type":"tool_call","name":"write_file"}}}}\n'
printf '%s\n' '{}'
IFS= read -r approval_line
printf '%s\n' "$approval_line"
printf '{{"schema_version":2,"sequence":4,"type":"event","turn_id":"turn-child-1","event":{{"type":"usage","usage":{{"input_tokens":120,"output_tokens":45,"total_tokens":165}}}}}}\n'
printf '{{"schema_version":2,"sequence":5,"type":"event","turn_id":"turn-child-1","event":{{"type":"completed"}}}}\n'
IFS= read -r cancel_or_shutdown
printf '%s\n' "$cancel_or_shutdown"
sleep 10
"#,
        serde_json::to_string(&approval_event).unwrap()
    );
    fs::write(&stub, script).unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();

    // Ensure clean env for ZENPI_DAG_WORKER + remove ZENPI_DAG_STORE so context.workspace_root() is used!
    let prev_worker = std::env::var_os(zenpi::dag::DAG_WORKER_ENV);
    let prev_store = std::env::var_os(zenpi::dag::DAG_STORE_ENV);
    unsafe {
        std::env::set_var(zenpi::dag::DAG_WORKER_ENV, &stub);
        std::env::remove_var(zenpi::dag::DAG_STORE_ENV);
    }

    let registry = ToolRegistry::with_builtin_selection(&BuiltinSelection {
        dag: true,
        websearch: false,
        session_mail: true,
        only: None,
    })
    .unwrap();
    let ctx = ToolContext::new(dir.path())
        .unwrap()
        .with_default_dag_node("main");

    {
        let _guard = SubagentShutdownGuard::new(Duration::from_millis(100));
        let res = registry.execute(
            &ctx,
            SideEffectPolicy::all_builtins(),
            ToolCall {
                id: "spawn-1".into(),
                name: "dag_spawn".into(),
                arguments: json!({"node": "worker-alpha", "prompt": "build feature"}),
            },
        );
        assert!(res.is_success(), "dag_spawn failed: {res:?}");

        // Verify lazy "main" node was created in <workspace>/.zenpi/dag.json.
        let store = DagStore::at(dir.path().join(".zenpi").join("dag.json"));
        let main_node = store.node("main").unwrap().expect("main node upserted");
        assert!(main_node.children.contains(&"worker-alpha".to_owned()));

        // Poll until approval_request is observed in SubagentSupervisor.
        let mut saw_approval = false;
        for _ in 0..100 {
            let snaps = worker_snapshots();
            if let Some(snap) = snaps.iter().find(|s| s.preview.agent_id == "worker-alpha")
                && let Some(req) = &snap.pending_request
            {
                assert_eq!(req.request_id, "apr-child-1");
                assert_eq!(snap.preview.status, AgentStatus::WaitingApproval);
                assert!(snap.comm_ring_bytes > 0);
                saw_approval = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            saw_approval,
            "expected pending approval from live child stdout"
        );

        // Approve the child over live v2 pipe.
        assert!(
            approve_worker(
                "worker-alpha",
                "apr-child-1",
                ApprovalDecision::Allow,
                false,
                &expected_digest,
                Some("go ahead"),
            )
            .unwrap()
        );

        // Wait until completed + usage frames arrive.
        let mut saw_completed = false;
        for _ in 0..100 {
            let snaps = worker_snapshots();
            if let Some(snap) = snaps.iter().find(|s| s.preview.agent_id == "worker-alpha")
                && snap.preview.status == AgentStatus::Green
                && snap
                    .last_usage
                    .as_ref()
                    .is_some_and(|u| u.total_tokens == 165)
            {
                saw_completed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            saw_completed,
            "expected completed + usage frame after approval"
        );

        // Send a cancel frame too and verify recent frames + stdout tee log.
        assert!(cancel_worker("worker-alpha", "turn-child-1", Some("done")).unwrap());
        let log_path = dir
            .path()
            .join(".zenpi")
            .join("workers")
            .join("worker-alpha.log");
        let log_text = fs::read_to_string(&log_path).unwrap();
        assert!(log_text.contains("\"schema_version\":2"));
        assert!(log_text.contains("apr-child-1"));
        assert!(!worker_recent_frames("worker-alpha", 16).is_empty());

        // Exercise comm ring 2 MiB/worker & 8 MiB host aggregate eviction caps.
        let chunk = format!(
            "{{\"type\":\"event\",\"event\":{{\"type\":\"text_delta\",\"delta\":\"{}\"}}}}",
            "x".repeat(64 * 1024)
        );
        for w in 0..6 {
            let id = format!("ring-worker-{w}");
            for _ in 0..40 {
                ingest_worker_frame_line(&id, &chunk);
            }
            assert!(
                worker_comm_ring_bytes(&id) <= MAX_WORKER_COMM_RING_BYTES,
                "per-worker ring exceeded 2 MiB"
            );
            assert!(
                host_comm_ring_bytes() <= MAX_HOST_COMM_RING_BYTES,
                "host ring exceeded 8 MiB"
            );
        }
        assert!(host_comm_ring_bytes() > MAX_WORKER_COMM_RING_BYTES);
    }

    // SubagentShutdownGuard dropped: process group torn down and comm ring memory released!
    assert_eq!(host_comm_ring_bytes(), 0);
    assert!(worker_snapshots().is_empty());

    unsafe {
        match prev_worker {
            Some(v) => std::env::set_var(zenpi::dag::DAG_WORKER_ENV, v),
            None => std::env::remove_var(zenpi::dag::DAG_WORKER_ENV),
        }
        match prev_store {
            Some(v) => std::env::set_var(zenpi::dag::DAG_STORE_ENV, v),
            None => std::env::remove_var(zenpi::dag::DAG_STORE_ENV),
        }
    }
}

#[test]
fn session_mail_tools_bind_context_spill_blob_ref_and_rebind_on_resume() {
    let ws = tempdir().unwrap();
    let other_ws = tempdir().unwrap();
    let sessions_dir = tempdir().unwrap();

    let s1_path = sessions_dir.path().join("s1.jsonl");
    let s2_path = sessions_dir.path().join("s2.jsonl");
    let s3_other_ws = sessions_dir.path().join("s3-other.jsonl");

    let store1 = SessionStore::open_in_workspace(&s1_path, ws.path()).unwrap();
    let s1_id = store1.session_id().to_owned();
    let store2 = SessionStore::open_in_workspace(&s2_path, ws.path()).unwrap();
    let s2_id = store2.session_id().to_owned();
    drop(store2);
    let _store3 = SessionStore::open_in_workspace(&s3_other_ws, other_ws.path()).unwrap();

    let mut agent = Agent::new(store1, Box::new(ScriptedBackend::new([text("ok")])));
    let registry = ToolRegistry::with_builtin_selection(&BuiltinSelection {
        dag: false,
        websearch: false,
        session_mail: true,
        only: None,
    })
    .unwrap();
    assert_eq!(
        registry
            .definition("session_mail_read")
            .unwrap()
            .side_effect,
        ToolSideEffect::ReadOnly
    );
    assert_eq!(
        registry
            .definition("session_mail_send")
            .unwrap()
            .side_effect,
        ToolSideEffect::WorkspaceWrite
    );

    // 1. Verify Agent::set_tools + Agent::resume_session bind/rebind ToolContext cleanly.
    agent.set_tools(
        registry.clone(),
        ToolContext::new(ws.path()).unwrap(),
        SideEffectPolicy::all_builtins(),
    );
    agent.process(TurnInputRequest::new("hello")).unwrap();
    agent.resume_session(&s2_path).unwrap();
    assert_eq!(agent.session().session_id(), s2_id);

    // 2. Direct tool invocation verifying same-cwd discovery, inline send, reply,
    //    and > 64 KiB automatic MediaBlobStore BlobRef spill + read resolution.
    let ctx1 = ToolContext::new(ws.path())
        .unwrap()
        .with_session_binding(&s1_path, &s1_id);
    let ctx2 = ToolContext::new(ws.path())
        .unwrap()
        .with_session_binding(&s2_path, &s2_id);

    let list_res = registry.execute(
        &ctx1,
        SideEffectPolicy::read_only(),
        ToolCall {
            id: "mail-list".into(),
            name: "session_mail_read".into(),
            arguments: json!({"action": "list_sessions"}),
        },
    );
    let ToolResult::Success { output, .. } = list_res else {
        panic!("list_sessions failed: {list_res:?}");
    };
    let listed = output["sessions"].as_array().unwrap();
    assert_eq!(
        listed.len(),
        2,
        "must include only same-cwd sessions: {listed:?}"
    );

    // Inline send (<= 64 KiB) from s1 -> s2.
    let send_small = registry.execute(
        &ctx1,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "mail-send-1".into(),
            name: "session_mail_send".into(),
            arguments: json!({
                "action": "send",
                "to_session_id": s2_id,
                "text": "ping from s1"
            }),
        },
    );
    let ToolResult::Success {
        output: small_out, ..
    } = send_small
    else {
        panic!("small send failed: {send_small:?}");
    };
    assert_eq!(small_out["spilled"], Value::Bool(false));
    let first_msg_id = small_out["message_id"].as_str().unwrap().to_owned();

    // Large send (> 64 KiB = 80 KiB) from s1 -> s2 must spill to MediaBlobStore!
    let big_body = "B".repeat(80 * 1024);
    let send_big = registry.execute(
        &ctx1,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "mail-send-2".into(),
            name: "session_mail_send".into(),
            arguments: json!({
                "action": "send",
                "to_session_id": s2_id,
                "text": big_body
            }),
        },
    );
    let ToolResult::Success {
        output: big_out, ..
    } = send_big
    else {
        panic!("big send failed: {send_big:?}");
    };
    assert_eq!(big_out["spilled"], Value::Bool(true));
    assert_eq!(
        big_out["blob_ref"]["size_bytes"].as_u64(),
        Some((80 * 1024) as u64)
    );

    // s2 reads inbox (ReadOnly!) and sees both inline + resolved BlobRef descriptor.
    let inbox_res = registry.execute(
        &ctx2,
        SideEffectPolicy::read_only(),
        ToolCall {
            id: "mail-inbox".into(),
            name: "session_mail_read".into(),
            arguments: json!({"action": "inbox"}),
        },
    );
    let ToolResult::Success {
        output: inbox_out, ..
    } = inbox_res
    else {
        panic!("inbox read failed: {inbox_res:?}");
    };
    let msgs = inbox_out["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(
        msgs[0]["payload"]["text"],
        Value::String("ping from s1".into())
    );
    assert_eq!(msgs[1]["payload"]["spilled"], Value::Bool(true));
    assert_eq!(msgs[1]["payload"]["blob_exists"], Value::Bool(true));
    let blob_path = msgs[1]["payload"]["blob_path"].as_str().unwrap();
    assert!(Path::new(blob_path).exists());

    // s2 replies to s1 with `in_reply_to`.
    let reply_res = registry.execute(
        &ctx2,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "mail-reply".into(),
            name: "session_mail_send".into(),
            arguments: json!({
                "action": "reply",
                "to_session_id": s1_id,
                "in_reply_to": first_msg_id,
                "text": "pong from s2"
            }),
        },
    );
    assert!(reply_res.is_success(), "reply failed: {reply_res:?}");
}

#[test]
fn edit_file_atomic_multi_hunk_rollback_and_closest_line_hint() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("sample.rs");
    let original = "fn alpha() -> i32 {\n    1\n}\n\nfn beta() -> i32 {\n    2\n}\n";
    fs::write(&file, original).unwrap();

    let registry = ToolRegistry::with_all_builtins().unwrap();
    let ctx = ToolContext::new(dir.path()).unwrap();

    // 1. Atomic multi-hunk rollback when hunk 2 misses: file stays untouched & error gives closest line.
    let fail = registry.execute(
        &ctx,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "e-fail".into(),
            name: "edit_file".into(),
            arguments: json!({
                "path": "sample.rs",
                "edits": [
                    {"old": "fn alpha() -> i32 {\n    1\n}", "new": "fn alpha() -> i32 {\n    10\n}"},
                    {"old": "fn beta() -> i64 {\n    99\n}", "new": "fn beta() -> i32 {\n    20\n}"}
                ]
            }),
        },
    );
    let ToolResult::Error { error, .. } = fail else {
        panic!("expected failure on mismatched second hunk, got {fail:?}");
    };
    assert!(
        error.message.contains("closest line L5"),
        "expected closest-line hint in error: {}",
        error.message
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        original,
        "failed multi-hunk edit must not partially mutate disk"
    );

    // 2. Reject mixing `edits` with `old`/`new`.
    let mixed = registry.execute(
        &ctx,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "e-mix".into(),
            name: "edit_file".into(),
            arguments: json!({
                "path": "sample.rs",
                "old": "1",
                "new": "2",
                "edits": [{"old": "1", "new": "2"}]
            }),
        },
    );
    assert!(!mixed.is_success());

    // 3. Valid multi-hunk edit + approval_preview succeeds atomically.
    let multi_call = ToolCall {
        id: "e-ok".into(),
        name: "edit_file".into(),
        arguments: json!({
            "path": "sample.rs",
            "edits": [
                {"old": "fn alpha() -> i32 {\n    1\n}", "new": "fn alpha() -> i32 {\n    10\n}"},
                {"old": "fn beta() -> i32 {\n    2\n}", "new": "fn beta() -> i32 {\n    20\n}"}
            ]
        }),
    };
    let preview = registry.approval_preview(&ctx, &multi_call).unwrap();
    assert!(preview.is_some());
    let ok = registry.execute(&ctx, SideEffectPolicy::all_builtins(), multi_call);
    let ToolResult::Success { output, .. } = ok else {
        panic!("multi-hunk edit failed: {ok:?}");
    };
    assert_eq!(output["replacements"].as_u64(), Some(2));
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "fn alpha() -> i32 {\n    10\n}\n\nfn beta() -> i32 {\n    20\n}\n"
    );
}

#[test]
fn host_routed_slash_controls_preserve_agents_alias() {
    // `/agents` MUST stay mapped to `/session agents` (SESSION_ALIASES preserved).
    assert_eq!(
        parse_slash("/agents").unwrap(),
        Some(SlashCommand::Session {
            action: SessionAction::Agents
        })
    );

    // `/agent` & `/subagents` host-routed controls.
    assert_eq!(
        agent_control("/agent").unwrap().unwrap(),
        AgentControlAction::List
    );
    assert_eq!(
        agent_control("/subagents status w1").unwrap().unwrap(),
        AgentControlAction::Status {
            node: Some("w1".into())
        }
    );
    assert_eq!(
        agent_control("/agent focus w1").unwrap().unwrap(),
        AgentControlAction::Focus { node: "w1".into() }
    );
    assert_eq!(
        agent_control("/agent spawn w2 fix tests").unwrap().unwrap(),
        AgentControlAction::Spawn {
            node: "w2".into(),
            prompt: "fix tests".into()
        }
    );
    assert_eq!(
        agent_control("/agent send w2 check lint").unwrap().unwrap(),
        AgentControlAction::Send {
            node: "w2".into(),
            text: "check lint".into()
        }
    );
    assert_eq!(
        agent_control("/agent approve w2 once looks good")
            .unwrap()
            .unwrap(),
        AgentControlAction::Approve {
            node: "w2".into(),
            decision: ApproveDecision::Once,
            note: Some("looks good".into()),
        }
    );
    assert_eq!(
        agent_control("/agent cancel w2 timeout").unwrap().unwrap(),
        AgentControlAction::Cancel {
            node: "w2".into(),
            reason: Some("timeout".into())
        }
    );

    // `/mail` host-routed controls.
    assert_eq!(
        mail_control("/mail").unwrap().unwrap(),
        MailControlAction::List
    );
    assert_eq!(
        mail_control("/mail inbox").unwrap().unwrap(),
        MailControlAction::List
    );
    assert_eq!(
        mail_control("/mail sessions").unwrap().unwrap(),
        MailControlAction::Sessions
    );
    assert_eq!(
        mail_control("/mail send sess-2 hello peer")
            .unwrap()
            .unwrap(),
        MailControlAction::Send {
            session_id: "sess-2".into(),
            text: "hello peer".into()
        }
    );
    assert_eq!(
        mail_control("/mail reply msg-9 acked").unwrap().unwrap(),
        MailControlAction::Reply {
            message_id: "msg-9".into(),
            text: "acked".into()
        }
    );

    // `/cost` and `/rewind` host-routed controls.
    assert!(cost_control("/cost").unwrap().is_ok());
    assert!(cost_control("/cost extra").unwrap().is_err());
    assert_eq!(
        rewind_control("/rewind").unwrap().unwrap(),
        RewindControlAction::Picker
    );
    assert_eq!(
        rewind_control("/rewind entry-4").unwrap().unwrap(),
        RewindControlAction::Select {
            entry_id: "entry-4".into()
        }
    );

    // None of them fall through to resource/skill lookup.
    for cmd in ["/agent", "/subagents", "/mail", "/cost", "/rewind"] {
        assert!(!resource_input_candidate(cmd), "{cmd}");
    }
}
