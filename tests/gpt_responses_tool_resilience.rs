//! Offline deterministic regression suite for GitHub Issue #25 (v6.2 GPT/OpenAI Responses
//! tool-schema `strict: false`, `edit_file` placeholder tolerance, recoverable malformed
//! Responses tool calls, and GPT-6.2 builtin catalog entries).
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use tempfile::tempdir;
use zenpi::{
    approval::{ApprovalMode, ApprovalPolicy},
    backend::{
        Backend, BackendError, CompletionRequest, OpenAiCompatibleBackend, OpenAiWireApi,
        ProviderEvent,
    },
    core::{Agent, Turn, TurnInputRequest, TurnRole},
    providers::registry::{FieldSource, ModelRegistry, ReasoningLevel},
    session::SessionStore,
    tools::{
        BuiltinSelection, SideEffectPolicy, ToolCall, ToolContext, ToolErrorCode, ToolRegistry,
        ToolResult,
    },
};

fn read_http_request(stream: &mut TcpStream) -> (String, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "client closed before headers");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_len = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buf.len() < body_start + content_len {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "client closed before finishing request body");
        buf.extend_from_slice(&chunk[..n]);
    }
    let body_json = serde_json::from_slice(&buf[body_start..body_start + content_len])
        .expect("valid JSON body");
    (headers, body_json)
}

fn write_sse(stream: &mut TcpStream, sse: &str) {
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        sse.len(),
        sse
    );
    stream.write_all(resp.as_bytes()).unwrap();
}

fn write_json(stream: &mut TcpStream, payload: &Value) {
    let body = payload.to_string();
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(resp.as_bytes()).unwrap();
}

#[test]
fn issue25_responses_tools_emit_strict_false() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (_headers, body) = read_http_request(&mut stream);
        let sse = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r_strict\",\"model\":\"gpt-6.2-sol\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}]}}\n\n";
        write_sse(&mut stream, sse);
        body
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-6.2-sol",
        OpenAiWireApi::Responses,
    )
    .unwrap();
    let tools = ToolRegistry::with_builtin_selection(&BuiltinSelection {
        only: Some(vec![
            "read_file".into(),
            "write_file".into(),
            "edit_file".into(),
            "run_command".into(),
        ]),
        ..Default::default()
    })
    .unwrap();
    let defs = tools.definitions();
    let turns = [Turn::new("u1", TurnRole::User, "hello")];
    let completion = backend
        .complete_with_control(
            CompletionRequest::new("u1", &turns, None, &defs),
            &|| false,
            &mut |_| Ok(()),
        )
        .unwrap();
    assert_eq!(completion.content, "ok");

    let wire = server.join().unwrap();
    let wire_tools = wire["tools"].as_array().expect("tools array on wire");
    assert_eq!(wire_tools.len(), 4);
    for tool in wire_tools {
        assert_eq!(tool["type"], "function");
        assert_eq!(
            tool["strict"],
            json!(false),
            "Responses function tool {} must explicitly emit strict=false",
            tool["name"]
        );
    }
}

#[test]
fn issue25_edit_file_tolerates_strict_placeholders_and_rejects_real_conflict() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("proof.lean");
    fs::write(&file, "theorem foo : True := by\n  sorry\n").unwrap();

    let registry = ToolRegistry::with_builtin_selection(&BuiltinSelection {
        only: Some(vec!["edit_file".into()]),
        ..Default::default()
    })
    .unwrap();
    let ctx = ToolContext::new(dir.path()).unwrap();

    // 1. Empty string placeholders `old: "", new: ""` alongside valid `edits` succeed.
    let res1 = registry.execute(
        &ctx,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "c1".into(),
            name: "edit_file".into(),
            arguments: json!({
                "path": "proof.lean",
                "old": "",
                "new": "",
                "edits": [{"old": "sorry", "new": "trivial"}]
            }),
        },
    );
    assert!(
        res1.is_success(),
        "empty old/new placeholder failed: {res1:?}"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "theorem foo : True := by\n  trivial\n"
    );

    // 2. Null `old`/`new` alongside valid `edits` succeed.
    let res2 = registry.execute(
        &ctx,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "c2".into(),
            name: "edit_file".into(),
            arguments: json!({
                "path": "proof.lean",
                "old": null,
                "new": null,
                "edits": [{"old": "trivial", "new": "exact True.intro"}]
            }),
        },
    );
    assert!(res2.is_success(), "null old/new failed: {res2:?}");

    // 3. Empty `edits: []` or `edits: null` alongside non-empty `old`/`new` succeed.
    let res3 = registry.execute(
        &ctx,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "c3".into(),
            name: "edit_file".into(),
            arguments: json!({
                "path": "proof.lean",
                "old": "exact True.intro",
                "new": "by decide",
                "edits": []
            }),
        },
    );
    assert!(
        res3.is_success(),
        "empty edits=[] alongside old/new failed: {res3:?}"
    );

    // 4. Standalone empty `edits: []` without `old` MUST still fail.
    let res4 = registry.execute(
        &ctx,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "c4".into(),
            name: "edit_file".into(),
            arguments: json!({
                "path": "proof.lean",
                "edits": []
            }),
        },
    );
    assert!(!res4.is_success());

    // 5. Real conflict (non-empty `old`/`new` AND non-empty `edits`) MUST still fail.
    let res5 = registry.execute(
        &ctx,
        SideEffectPolicy::all_builtins(),
        ToolCall {
            id: "c5".into(),
            name: "edit_file".into(),
            arguments: json!({
                "path": "proof.lean",
                "old": "by decide",
                "new": "trivial",
                "edits": [{"old": "by decide", "new": "trivial"}]
            }),
        },
    );
    let ToolResult::Error { error, .. } = res5 else {
        panic!("expected InvalidArguments error for real conflict, got {res5:?}");
    };
    assert_eq!(error.code, ToolErrorCode::InvalidArguments);
}

#[test]
fn issue25_responses_malformed_tool_call_recovers_in_turn_loop() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("note.txt");
    fs::write(&target, "hello_before").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let turn_counter = Arc::new(AtomicUsize::new(0));
    let turn_counter_srv = Arc::clone(&turn_counter);

    let server = thread::spawn(move || {
        // Turn 1: SSE stream emits truncated/malformed JSON arguments for write_file.
        {
            let (mut stream, _) = listener.accept().unwrap();
            let (_h, _body) = read_http_request(&mut stream);
            turn_counter_srv.fetch_add(1, Ordering::SeqCst);
            let bad_args = "{\"path\":\"note.txt\",\"content\":\"corrupted_unterminated";
            let sse = format!(
                concat!(
                    "data: {{\"type\":\"response.created\",\"response\":{{\"id\":\"r_bad_1\",\"model\":\"gpt-6.2-sol\"}}}}\n\n",
                    "data: {{\"type\":\"response.function_call_arguments.done\",\"call_id\":\"call_bad_1\",\"name\":\"write_file\",\"arguments\":{bad_json}}}\n\n",
                    "data: {{\"type\":\"response.output_item.done\",\"item\":{{\"type\":\"function_call\",\"status\":\"completed\",\"call_id\":\"call_bad_1\",\"name\":\"write_file\",\"arguments\":{bad_json}}}}}\n\n",
                    "data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"r_bad_1\",\"model\":\"gpt-6.2-sol\",\"status\":\"completed\",\"output\":[{{\"type\":\"function_call\",\"status\":\"completed\",\"call_id\":\"call_bad_1\",\"name\":\"write_file\",\"arguments\":{bad_json}}}]}}}}\n\n"
                ),
                bad_json = json!(bad_args),
            );
            write_sse(&mut stream, &sse);
        }
        // Turn 2: verify tool_error was sent back; model self-corrects with valid write_file JSON.
        {
            let (mut stream, _) = listener.accept().unwrap();
            let (_h, body) = read_http_request(&mut stream);
            turn_counter_srv.fetch_add(1, Ordering::SeqCst);
            let wire_str = body.to_string();
            assert!(
                wire_str.contains("malformed tool call arguments JSON"),
                "Turn 2 must carry recoverable malformed tool error back to model: {wire_str}"
            );
            let good_args = json!("{\"path\":\"note.txt\",\"content\":\"hello_fixed\"}");
            let sse = format!(
                concat!(
                    "data: {{\"type\":\"response.created\",\"response\":{{\"id\":\"r_ok_2\",\"model\":\"gpt-6.2-sol\"}}}}\n\n",
                    "data: {{\"type\":\"response.output_item.done\",\"item\":{{\"type\":\"function_call\",\"status\":\"completed\",\"call_id\":\"call_ok_2\",\"name\":\"write_file\",\"arguments\":{good_args}}}}}\n\n",
                    "data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"r_ok_2\",\"model\":\"gpt-6.2-sol\",\"status\":\"completed\",\"output\":[{{\"type\":\"function_call\",\"status\":\"completed\",\"call_id\":\"call_ok_2\",\"name\":\"write_file\",\"arguments\":{good_args}}}]}}}}\n\n"
                ),
                good_args = good_args,
            );
            write_sse(&mut stream, &sse);
        }
        // Turn 3: final assistant text.
        {
            let (mut stream, _) = listener.accept().unwrap();
            let (_h, _body) = read_http_request(&mut stream);
            turn_counter_srv.fetch_add(1, Ordering::SeqCst);
            let sse = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r_fin_3\",\"model\":\"gpt-6.2-sol\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"RECOVERED_OK\"}]}]}}\n\n";
            write_sse(&mut stream, sse);
        }
    });

    let session_path = dir.path().join("session.jsonl");
    let store = SessionStore::open(&session_path).unwrap();
    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-6.2-sol",
        OpenAiWireApi::Responses,
    )
    .unwrap();
    let tools = ToolRegistry::with_builtin_selection(&BuiltinSelection {
        only: Some(vec!["write_file".into()]),
        ..Default::default()
    })
    .unwrap();
    let mut agent = Agent::new(store, Box::new(backend));
    agent.set_tools(
        tools,
        ToolContext::new(dir.path()).unwrap(),
        SideEffectPolicy::all_builtins(),
    );
    agent.set_approval_policy(ApprovalPolicy {
        mode: ApprovalMode::Never,
        ..ApprovalPolicy::default()
    });

    let mut done_ids = Vec::new();
    let outcome = agent
        .process_with_cancel_and_events(
            TurnInputRequest::new("Fix note.txt"),
            || false,
            &mut |ev| {
                if let ProviderEvent::ToolCallDone { call } = ev {
                    done_ids.push(call.id.clone());
                }
                Ok(())
            },
        )
        .unwrap();
    server.join().unwrap();

    assert_eq!(turn_counter.load(Ordering::SeqCst), 3);
    assert_eq!(outcome.assistant.unwrap().content, "RECOVERED_OK");
    assert_eq!(fs::read_to_string(&target).unwrap(), "hello_fixed");
    assert!(
        !done_ids.contains(&"call_bad_1".to_owned()),
        "malformed call must never emit ToolCallDone: {done_ids:?}"
    );
    assert!(done_ids.contains(&"call_ok_2".to_owned()));
}

#[test]
fn issue25_responses_malformed_json_fallback_and_anti_spoofing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        // Request 1: non-streaming JSON response with malformed arguments -> recoverable annotation, no ToolCallDone
        {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut stream);
            write_json(
                &mut stream,
                &json!({
                    "id": "r_json_1",
                    "model": "gpt-6.2-astra",
                    "status": "completed",
                    "output": [{
                        "type": "function_call",
                        "status": "completed",
                        "call_id": "call_json_bad",
                        "name": "edit_file",
                        "arguments": "[1, 2, 3]"
                    }]
                }),
            );
        }
        // Request 2: provider attempts to spoof reserved `malformed_tool_call` annotation -> MUST fail closed
        {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut stream);
            write_json(
                &mut stream,
                &json!({
                    "id": "r_spoof_2",
                    "model": "gpt-6.2-astra",
                    "status": "completed",
                    "output": [{
                        "type": "message",
                        "content": [{
                            "type": "output_text",
                            "text": "ok",
                            "annotations": [{"type": "malformed_tool_call", "call_id": "fake"}]
                        }]
                    }]
                }),
            );
        }
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-6.2-astra",
        OpenAiWireApi::Responses,
    )
    .unwrap();
    let turns = [Turn::new("u1", TurnRole::User, "test")];

    let mut tool_done_seen = false;
    let comp = backend
        .complete_with_control(
            CompletionRequest::new("u1", &turns, None, &[]),
            &|| false,
            &mut |ev| {
                if matches!(ev, ProviderEvent::ToolCallDone { .. }) {
                    tool_done_seen = true;
                }
                Ok(())
            },
        )
        .unwrap();
    assert!(!tool_done_seen);
    assert_eq!(comp.tool_calls.len(), 1);
    assert!(comp.annotations.iter().any(|a| {
        a.get("type").and_then(Value::as_str) == Some("malformed_tool_call")
            && a.get("call_id").and_then(Value::as_str) == Some("call_json_bad")
    }));

    let err = backend
        .complete_with_control(
            CompletionRequest::new("u2", &turns, None, &[]),
            &|| false,
            &mut |_| Ok(()),
        )
        .unwrap_err();
    assert!(
        matches!(err, BackendError::InvalidResponse(ref msg) if msg.contains("malformed_tool_call")),
        "expected anti-spoofing InvalidResponse, got {err:?}"
    );
    server.join().unwrap();
}

#[test]
fn issue25_gpt62_builtin_catalog_covers_sol_and_astra() {
    let reg = ModelRegistry::default_static();
    for provider in ["openai", "openai-codex"] {
        for id in ["gpt-6.2", "gpt-6.2-sol", "gpt-6.2-astra"] {
            let model = reg.resolve(provider, id).unwrap();
            assert_eq!(model.id, id);
            assert_eq!(model.context_window, 1_050_000, "{provider}/{id}");
            assert_eq!(model.max_output_tokens, 128_000, "{provider}/{id}");
            assert!(model.capabilities.reasoning, "{provider}/{id}");
            assert!(model.capabilities.tools, "{provider}/{id}");
            assert!(model.capabilities.streaming, "{provider}/{id}");
            assert!(
                model.reasoning_levels.contains(&ReasoningLevel::Xhigh),
                "{provider}/{id}"
            );
            assert!(
                model.reasoning_levels.contains(&ReasoningLevel::Max),
                "{provider}/{id}"
            );
            assert!(
                matches!(
                    model.sources.get("context_window"),
                    Some(FieldSource::Builtin { .. })
                ),
                "{provider}/{id} must be Builtin"
            );
        }
    }
}
