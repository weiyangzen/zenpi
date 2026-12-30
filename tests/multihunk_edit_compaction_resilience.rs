//! Regression tests for GitHub Issue #26:
//! 1. Multi-hunk `edit_file` (`edits: [{old, new}, ...]`) under active `BudgetLedger` governance
//!    accurately sums `edits[i].new` bytes and executes atomically without aborting with
//!    `AgentError::InvalidTurn("workspace write arguments are not an object")`.
//! 2. Multi-hunk `edit_file` exceeding `ResourceLimits.max_disk_bytes` is denied cleanly by
//!    `BudgetLedger` before touching disk.
//! 3. Malformed arguments to built-in `write_file`/`edit_file` return recoverable
//!    `ToolErrorCode::InvalidArguments` instead of aborting the session, allowing self-correction.
//! 4. Early threshold auto-compaction (`!required`) during an active turn gracefully retains the
//!    previous checkpoint and proceeds with `unchanged` if the provider returns a truncated/empty
//!    semantic summary, while manual `compact_context()` stays strictly fail-closed.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::tempdir;
use zenpi::{
    approval::{ApprovalMode, ApprovalPolicy},
    backend::{OpenAiCompatibleBackend, OpenAiWireApi},
    config::CompactionSettings,
    context::ContextBudget,
    core::{Agent, AgentError, Turn, TurnInputRequest, TurnRole},
    governance::{BudgetLedger, ResourceLimits},
    providers::registry::{ModelOverride, ModelRegistry},
    session::SessionStore,
    tools::{BuiltinSelection, SideEffectPolicy, ToolContext, ToolRegistry},
};

struct MockPeer {
    url: String,
    seen: Arc<Mutex<Vec<Value>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockPeer {
    fn new(expected: usize, handler: impl Fn(usize, &Value) -> Value + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let handle = thread::spawn(move || {
            for idx in 1..=expected {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_json(&mut stream);
                seen_clone.lock().unwrap().push(req.clone());
                let body = handler(idx, &req).to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });
        Self {
            url,
            seen,
            handle: Some(handle),
        }
    }
}

impl Drop for MockPeer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_http_json(stream: &mut TcpStream) -> Value {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut buf = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "unexpected EOF reading HTTP request");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let clen: usize = headers
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse().unwrap())
        })
        .unwrap();
    while buf.len() < header_end + clen {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&chunk[..n]);
    }
    serde_json::from_slice(&buf[header_end..header_end + clen]).unwrap()
}

fn governed_agent(workspace: &Path, journal: &Path, url: &str, limits: ResourceLimits) -> Agent {
    let override_: ModelOverride = serde_json::from_value(json!({
        "provider": "fixture",
        "id": "gpt-6.2-sol",
        "version": "test-v63",
        "context_window": 131_072,
        "max_output_tokens": 16_384,
        "text": true,
        "tools": true,
        "streaming": true,
        "reasoning_levels": ["low", "max"]
    }))
    .unwrap();
    let backend = OpenAiCompatibleBackend::from_values_with_wire_api(
        url.into(),
        None,
        "gpt-6.2-sol".into(),
        OpenAiWireApi::Responses,
    )
    .unwrap()
    .with_model_registry(
        "fixture".into(),
        ModelRegistry::with_overrides(&[override_]).unwrap(),
    )
    .unwrap();
    let session = SessionStore::open(journal).unwrap();
    let mut agent = Agent::new(session, Box::new(backend));
    agent.set_resource_limits(limits).unwrap();
    let tools = ToolRegistry::with_builtin_selection(&BuiltinSelection {
        only: Some(vec![
            "read_file".into(),
            "write_file".into(),
            "edit_file".into(),
        ]),
        ..Default::default()
    })
    .unwrap();
    agent.set_tools(
        tools,
        ToolContext::new(workspace).unwrap(),
        SideEffectPolicy::all_builtins(),
    );
    agent.set_approval_policy(ApprovalPolicy {
        mode: ApprovalMode::Never,
        ..ApprovalPolicy::default()
    });
    agent
}

#[test]
fn issue26_governed_multihunk_edit_file_succeeds_and_charges_exact_disk_bytes() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("proof.lean");
    std::fs::write(&target, "lemma a := by sorry\nlemma b := by sorry\n").unwrap();

    let hunk1_new = "lemma a := by exact rfl";
    let hunk2_new = "lemma b := by trivial";
    let expected_bytes = (hunk1_new.len() + hunk2_new.len()) as u64;

    let peer = MockPeer::new(2, move |turn, _req| {
        if turn == 1 {
            json!({
                "id": "resp_1",
                "model": "gpt-6.2-sol",
                "status": "completed",
                "output": [{
                    "type": "function_call",
                    "id": "fc_1",
                    "call_id": "call_multihunk_1",
                    "name": "edit_file",
                    "status": "completed",
                    "arguments": json!({
                        "path": "proof.lean",
                        "edits": [
                            {"old": "lemma a := by sorry", "new": hunk1_new},
                            {"old": "lemma b := by sorry", "new": hunk2_new}
                        ]
                    }).to_string()
                }],
                "usage": {"input_tokens": 120, "output_tokens": 40, "total_tokens": 160}
            })
        } else {
            json!({
                "id": "resp_2",
                "model": "gpt-6.2-sol",
                "status": "completed",
                "output": [{
                    "type": "message",
                    "id": "msg_2",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "MULTIHUNK_OK"}]
                }],
                "usage": {"input_tokens": 180, "output_tokens": 12, "total_tokens": 192}
            })
        }
    });

    let journal = dir.path().join("journal.jsonl");
    let limits = ResourceLimits {
        max_disk_bytes: expected_bytes + 8,
        ..ResourceLimits::default()
    };
    let mut agent = governed_agent(dir.path(), &journal, &peer.url, limits);
    let outcome = agent
        .process_with_cancel_and_events(
            TurnInputRequest::new("apply two hunks"),
            || false,
            &mut |_| Ok(()),
        )
        .unwrap();
    assert_eq!(outcome.assistant.unwrap().content, "MULTIHUNK_OK");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        format!("{hunk1_new}\n{hunk2_new}\n")
    );
    let ledger = BudgetLedger::restore(agent.session(), limits).unwrap();
    assert_eq!(ledger.usage().disk_bytes, expected_bytes);
}

#[test]
fn issue26_governed_multihunk_edit_file_enforces_disk_limit_before_write() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("proof.lean");
    let initial = "alpha\nbeta\n";
    std::fs::write(&target, initial).unwrap();

    let peer = MockPeer::new(1, |_turn, _req| {
        json!({
            "id": "resp_1",
            "model": "gpt-6.2-sol",
            "status": "completed",
            "output": [{
                "type": "function_call",
                "id": "fc_1",
                "call_id": "call_over_budget",
                "name": "edit_file",
                "status": "completed",
                "arguments": json!({
                    "path": "proof.lean",
                    "edits": [
                        {"old": "alpha", "new": "0123456789"},
                        {"old": "beta", "new": "abcdefghij"}
                    ]
                }).to_string()
            }],
            "usage": {"input_tokens": 100, "output_tokens": 30, "total_tokens": 130}
        })
    });

    let journal = dir.path().join("journal.jsonl");
    let limits = ResourceLimits {
        max_disk_bytes: 15, // 10 + 10 = 20 > 15
        ..ResourceLimits::default()
    };
    let mut agent = governed_agent(dir.path(), &journal, &peer.url, limits);
    let err = agent
        .process_with_cancel_and_events(
            TurnInputRequest::new("exceed disk budget"),
            || false,
            &mut |_| Ok(()),
        )
        .unwrap_err();
    assert!(
        matches!(err, AgentError::Governance(_)),
        "expected governance disk limit error, got: {err:?}"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), initial);
}

#[test]
fn issue26_malformed_builtin_edit_file_args_recover_without_aborting_session() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("proof.lean");
    std::fs::write(&target, "old_line\n").unwrap();

    let peer = MockPeer::new(3, |turn, req| {
        if turn == 1 {
            // Missing both `new` and `edits` on built-in `edit_file`
            json!({
                "id": "resp_1",
                "model": "gpt-6.2-sol",
                "status": "completed",
                "output": [{
                    "type": "function_call",
                    "id": "fc_1",
                    "call_id": "call_bad_args",
                    "name": "edit_file",
                    "status": "completed",
                    "arguments": json!({"path": "proof.lean"}).to_string()
                }],
                "usage": {"input_tokens": 100, "output_tokens": 20, "total_tokens": 120}
            })
        } else if turn == 2 {
            let req_str = req.to_string();
            assert!(
                req_str.contains("call_bad_args"),
                "expected tool error output for call_bad_args in turn 2 request"
            );
            json!({
                "id": "resp_2",
                "model": "gpt-6.2-sol",
                "status": "completed",
                "output": [{
                    "type": "function_call",
                    "id": "fc_2",
                    "call_id": "call_good_args",
                    "name": "edit_file",
                    "status": "completed",
                    "arguments": json!({
                        "path": "proof.lean",
                        "old": "old_line",
                        "new": "new_line"
                    }).to_string()
                }],
                "usage": {"input_tokens": 150, "output_tokens": 25, "total_tokens": 175}
            })
        } else {
            json!({
                "id": "resp_3",
                "model": "gpt-6.2-sol",
                "status": "completed",
                "output": [{
                    "type": "message",
                    "id": "msg_3",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "RECOVERED_OK"}]
                }],
                "usage": {"input_tokens": 200, "output_tokens": 10, "total_tokens": 210}
            })
        }
    });

    let journal = dir.path().join("journal.jsonl");
    let mut agent = governed_agent(dir.path(), &journal, &peer.url, ResourceLimits::default());
    let outcome = agent
        .process_with_cancel_and_events(
            TurnInputRequest::new("edit then recover"),
            || false,
            &mut |_| Ok(()),
        )
        .unwrap();
    assert_eq!(outcome.assistant.unwrap().content, "RECOVERED_OK");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new_line\n");
}

#[test]
fn issue26_optional_early_autocompact_truncation_keeps_active_turn_alive_while_manual_stays_fail_closed()
 {
    let dir = tempdir().unwrap();
    let peer = MockPeer::new(3, |turn, req| {
        if req["metadata"]["purpose"] == "semantic_compaction" {
            // Simulate reasoning model burning summary budget -> empty truncated summary
            json!({
                "id": format!("sum_{turn}"),
                "model": "deepseek-v4.1-flash",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "reasoning_content": "thinking about history..."
                    },
                    "finish_reason": "length"
                }],
                "usage": {"prompt_tokens": 500, "completion_tokens": 400, "total_tokens": 900}
            })
        } else {
            json!({
                "id": format!("chat_{turn}"),
                "model": "deepseek-v4.1-flash",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "TURN_CONTINUED_OK"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 600, "completion_tokens": 16, "total_tokens": 616}
            })
        }
    });

    let override_: ModelOverride = serde_json::from_value(json!({
        "provider": "fixture",
        "id": "deepseek-v4.1-flash",
        "version": "test-v63",
        "context_window": 4000,
        "max_output_tokens": 1000,
        "text": true,
        "tools": true,
        "streaming": true,
        "reasoning_levels": ["low", "high"]
    }))
    .unwrap();
    let backend = OpenAiCompatibleBackend::from_values_with_wire_api(
        peer.url.clone(),
        None,
        "deepseek-v4.1-flash".into(),
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap()
    .with_model_registry(
        "fixture".into(),
        ModelRegistry::with_overrides(&[override_]).unwrap(),
    )
    .unwrap();
    let journal = dir.path().join("journal.jsonl");
    let session = SessionStore::open(&journal).unwrap();
    let mut agent = Agent::new(session, Box::new(backend));
    agent.set_context_budget(ContextBudget {
        max_tokens: 4000,
        reserved_output_tokens: 1000,
    });
    agent.set_compaction_settings(CompactionSettings {
        enabled: true,
        reserve_tokens: 1500,
        keep_recent_tokens: 400,
    });

    // Seed enough history that `used > window - reserve` (4000 - 1500 = 2500) via reported usage,
    // while `unchanged` actual estimate (~700 tokens) still easily fits in `4000 - 1000 = 3000` (`!required`).
    let mut prev: Option<String> = None;
    for i in 0..4 {
        let mut u = Turn::new(
            format!("u{i}"),
            TurnRole::User,
            format!("question {i}: {}", "x".repeat(200)),
        );
        u.parent_id = prev.clone();
        u.created_at_ms = i as u64 * 10;
        let uid = u.id.clone();
        agent.session_mut().append_turn(u).unwrap();

        let mut a = Turn::with_parent(
            format!("a{i}"),
            uid,
            TurnRole::Assistant,
            format!("answer {i}: {}", "y".repeat(200)),
        );
        a.created_at_ms = i as u64 * 10 + 5;
        if i == 3 {
            a.metadata = Some(json!({
                "usage": {"input_tokens": 2700, "output_tokens": 100, "total_tokens": 2800}
            }));
        }
        let aid = a.id.clone();
        agent.session_mut().append_turn(a).unwrap();
        prev = Some(aid);
    }

    // 1) Active turn: early threshold auto-compaction fails summary validation,
    //    must record `context_compaction_skipped` and still succeed!
    let outcome = agent
        .process_with_cancel_and_events(TurnInputRequest::new("keep going"), || false, &mut |_| {
            Ok(())
        })
        .unwrap();
    assert_eq!(outcome.assistant.unwrap().content, "TURN_CONTINUED_OK");
    let skipped = agent.session().events().iter().any(|ev| {
        ev["type"] == "context_compaction_skipped"
            && ev["trigger"] == "auto_threshold"
            && ev["previous_checkpoint_retained"] == true
    });
    assert!(
        skipped,
        "expected durable context_compaction_skipped event after optional auto-compaction summary failure"
    );

    // 2) Manual `/compact` (`compact_context()`): MUST remain strictly fail-closed on the same invalid summary!
    let tip = agent
        .session()
        .turns()
        .last()
        .map(|t| t.id.clone())
        .unwrap();
    let mut u_extra = Turn::with_parent("u_manual_trigger", tip, TurnRole::User, "trigger manual");
    u_extra.created_at_ms = 998;
    agent.session_mut().append_turn(u_extra).unwrap();
    let mut a_extra = Turn::with_parent(
        "a_manual_trigger",
        "u_manual_trigger",
        TurnRole::Assistant,
        "extra",
    );
    a_extra.created_at_ms = 999;
    a_extra.metadata = Some(json!({
        "usage": {"input_tokens": 2800, "output_tokens": 100, "total_tokens": 2900}
    }));
    agent.session_mut().append_turn(a_extra).unwrap();
    assert!(
        agent.compact_context().is_err(),
        "manual compact_context() must still fail closed on invalid summary"
    );
    assert_eq!(peer.seen.lock().unwrap().len(), 3);
}
