//! Offline deterministic regression suite for GitHub Issue #28 (v6.5 transient Responses SSE
//! `response.failed: invalid_request_error: Request blocked.` & gateway stream error retry
//! resilience while preserving strict fail-closed semantics on permanent errors and post-delta
//! stream failures).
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
    session::SessionStore,
    tools::{BuiltinSelection, SideEffectPolicy, ToolContext, ToolRegistry},
};

fn read_http_request(stream: &mut TcpStream) -> Value {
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
    let headers = String::from_utf8_lossy(&buf[..header_end]);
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
    serde_json::from_slice(&buf[body_start..body_start + content_len]).expect("valid JSON body")
}

fn write_sse(stream: &mut TcpStream, sse: &str) {
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        sse.len(),
        sse
    );
    stream.write_all(resp.as_bytes()).unwrap();
}

fn sse_request_blocked() -> String {
    format!(
        "data: {}\n\ndata: {}\n\n",
        json!({
            "type": "response.created",
            "response": {"id": "resp_blocked_1", "model": "gpt-6.2-astra", "status": "in_progress"}
        }),
        json!({
            "type": "response.failed",
            "response": {
                "id": "resp_blocked_1",
                "model": "gpt-6.2-astra",
                "status": "failed",
                "error": {
                    "code": "invalid_request_error",
                    "message": "Request blocked."
                }
            }
        })
    )
}

fn sse_completed_text(resp_id: &str, text: &str) -> String {
    format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({
            "type": "response.created",
            "response": {"id": resp_id, "model": "gpt-6.2-astra", "status": "in_progress"}
        }),
        json!({
            "type": "response.output_text.delta",
            "delta": text
        }),
        json!({
            "type": "response.completed",
            "response": {
                "id": resp_id,
                "model": "gpt-6.2-astra",
                "status": "completed",
                "usage": {"input_tokens": 1200, "output_tokens": 24, "total_tokens": 1224},
                "output": [{
                    "type": "message",
                    "id": "msg_ok",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": text}]
                }]
            }
        })
    )
}

#[test]
fn responses_request_blocked_after_response_created_retries_and_succeeds() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);

    let server = thread::spawn(move || {
        for expected in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut stream);
            attempts_srv.fetch_add(1, Ordering::SeqCst);
            if expected == 0 {
                write_sse(&mut stream, &sse_request_blocked());
            } else {
                write_sse(
                    &mut stream,
                    &sse_completed_text("resp_ok_2", "RECOVERED_OK"),
                );
            }
        }
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-6.2-astra",
        OpenAiWireApi::Responses,
    )
    .unwrap()
    .with_max_retries(3)
    .unwrap();

    let turns = [Turn::new("u1", TurnRole::User, "Prove the lemma.")];
    let req = CompletionRequest::new("t1", &turns, Some("gpt-6.2-astra"), &[]);
    let mut saw_retry_warning = false;
    let mut saw_failed = false;
    let completion = backend
        .complete_with_control(req, &|| false, &mut |event| {
            match event {
                ProviderEvent::Warning { message }
                    if message.contains("provider request retry 1/3") =>
                {
                    saw_retry_warning = true;
                }
                ProviderEvent::Failed { .. } => {
                    saw_failed = true;
                }
                _ => {}
            }
            Ok(())
        })
        .expect("transient Request blocked after response.created must retry and succeed");

    server.join().unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(saw_retry_warning, "expected retry warning event");
    assert!(
        !saw_failed,
        "deferred retryable Failed event must not surface when retry succeeds"
    );
    assert_eq!(completion.content, "RECOVERED_OK");
}

#[test]
fn agent_multi_turn_tool_loop_recovers_from_mid_session_request_blocked_and_concurrency_error() {
    let ws = tempdir().unwrap();
    let sample = ws.path().join("proof.lean");
    fs::write(&sample, "theorem foo : True := by\n  sorry\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);

    let server = thread::spawn(move || {
        // Call 1: return an edit_file tool call
        // Call 2: transient SSE Request blocked. (must retry)
        // Call 3: transient SSE Concurrency limit exceeded (must retry)
        // Call 4: final completion
        for step in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut stream);
            attempts_srv.fetch_add(1, Ordering::SeqCst);
            match step {
                0 => {
                    let fc_item = json!({
                        "type": "function_call",
                        "id": "fc_1",
                        "status": "completed",
                        "call_id": "call_edit_1",
                        "name": "edit_file",
                        "arguments": json!({
                            "path": "proof.lean",
                            "old": "  sorry",
                            "new": "  trivial"
                        }).to_string()
                    });
                    let tool_sse = format!(
                        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({
                            "type": "response.created",
                            "response": {"id": "resp_tool_1", "model": "gpt-6.2-astra", "status": "in_progress"}
                        }),
                        json!({
                            "type": "response.output_item.done",
                            "item": fc_item
                        }),
                        json!({
                            "type": "response.completed",
                            "response": {
                                "id": "resp_tool_1",
                                "model": "gpt-6.2-astra",
                                "status": "completed",
                                "usage": {"input_tokens": 900, "output_tokens": 40, "total_tokens": 940},
                                "output": [fc_item]
                            }
                        })
                    );
                    write_sse(&mut stream, &tool_sse);
                }
                1 => write_sse(&mut stream, &sse_request_blocked()),
                2 => {
                    let concur_sse = format!(
                        "data: {}\n\n",
                        json!({
                            "type": "error",
                            "error": {
                                "type": "api_error",
                                "message": "Concurrency limit exceeded while waiting for account slot"
                            }
                        })
                    );
                    write_sse(&mut stream, &concur_sse);
                }
                _ => write_sse(&mut stream, &sse_completed_text("resp_done_4", "PROVED_OK")),
            }
        }
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-6.2-astra",
        OpenAiWireApi::Responses,
    )
    .unwrap()
    .with_max_retries(5)
    .unwrap();
    let store = SessionStore::open(ws.path().join("session.jsonl")).unwrap();
    let tools = ToolRegistry::with_builtin_selection(&BuiltinSelection {
        only: Some(vec!["edit_file".into()]),
        ..Default::default()
    })
    .unwrap();
    let mut agent = Agent::new(store, Box::new(backend));
    agent.set_tools(
        tools,
        ToolContext::new(ws.path()).unwrap(),
        SideEffectPolicy::all_builtins(),
    );
    agent.set_approval_policy(ApprovalPolicy {
        mode: ApprovalMode::Never,
        ..ApprovalPolicy::default()
    });

    let outcome = agent
        .process_with_cancel_and_events(
            TurnInputRequest::new("Fix proof.lean"),
            || false,
            &mut |_| Ok(()),
        )
        .expect(
            "multi-turn agent loop must survive mid-session Request blocked + concurrency error",
        );

    server.join().unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 4);
    assert_eq!(outcome.assistant.unwrap().content, "PROVED_OK");
    assert_eq!(
        fs::read_to_string(&sample).unwrap(),
        "theorem foo : True := by\n  trivial\n"
    );
}

#[test]
fn permanent_invalid_request_and_invalid_prompt_never_retry() {
    for (code, msg) in [
        (
            "invalid_request_error",
            "Invalid schema for function 'edit_file'.",
        ),
        (
            "invalid_prompt",
            "Invalid prompt: your prompt was flagged as potentially violating our usage policy.",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);
        let code_owned = code.to_owned();
        let msg_owned = msg.to_owned();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut stream);
            attempts_srv.fetch_add(1, Ordering::SeqCst);
            let sse = format!(
                "data: {}\n\ndata: {}\n\n",
                json!({
                    "type": "response.created",
                    "response": {"id": "resp_perm", "model": "gpt-6.2-astra", "status": "in_progress"}
                }),
                json!({
                    "type": "response.failed",
                    "response": {
                        "id": "resp_perm",
                        "model": "gpt-6.2-astra",
                        "status": "failed",
                        "error": {"code": code_owned, "message": msg_owned}
                    }
                })
            );
            write_sse(&mut stream, &sse);
        });

        let backend = OpenAiCompatibleBackend::new_with_wire_api(
            format!("http://{addr}/v1"),
            Some("test-key".into()),
            "gpt-6.2-astra",
            OpenAiWireApi::Responses,
        )
        .unwrap()
        .with_max_retries(5)
        .unwrap();
        let turns = [Turn::new("u1", TurnRole::User, "hi")];
        let req = CompletionRequest::new("t1", &turns, Some("gpt-6.2-astra"), &[]);
        let err = backend
            .complete_with_control(req, &|| false, &mut |_| Ok(()))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "permanent error `{code}: {msg}` must NOT be retried"
        );
        assert!(
            matches!(err, BackendError::InvalidResponse(_)),
            "expected non-retryable InvalidResponse for `{code}`, got {err:?}"
        );
    }
}

#[test]
fn post_delta_request_blocked_fails_closed_without_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        attempts_srv.fetch_add(1, Ordering::SeqCst);
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\n",
            json!({
                "type": "response.created",
                "response": {"id": "resp_partial", "model": "gpt-6.2-astra", "status": "in_progress"}
            }),
            json!({
                "type": "response.output_text.delta",
                "delta": "partial visible output"
            }),
            json!({
                "type": "response.failed",
                "response": {
                    "id": "resp_partial",
                    "model": "gpt-6.2-astra",
                    "status": "failed",
                    "error": {"code": "invalid_request_error", "message": "Request blocked."}
                }
            })
        );
        write_sse(&mut stream, &sse);
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-6.2-astra",
        OpenAiWireApi::Responses,
    )
    .unwrap()
    .with_max_retries(5)
    .unwrap();
    let turns = [Turn::new("u1", TurnRole::User, "hi")];
    let req = CompletionRequest::new("t1", &turns, Some("gpt-6.2-astra"), &[]);
    let err = backend
        .complete_with_control(req, &|| false, &mut |_| Ok(()))
        .unwrap_err();
    server.join().unwrap();

    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "must NEVER retry after visible output delta was already emitted (OC-007)"
    );
    assert!(
        matches!(
            err,
            BackendError::StreamTransient {
                retry_after_ms: Some(1_000),
                ..
            }
        ),
        "expected StreamTransient with 1000ms retry floor, got {err:?}"
    );
}
