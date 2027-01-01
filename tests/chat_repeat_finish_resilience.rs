//! v6.6 (`ZPP-023`) Chat Completions `finish_reason="repeat"` resilience
//! regression suite covering production GitHub Issue `#30`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;

use serde_json::{Value, json};
use tempfile::tempdir;
use zenpi::approval::{ApprovalMode, ApprovalPolicy};
use zenpi::backend::{
    Backend, BackendError, CompletionRequest, OpenAiCompatibleBackend, OpenAiWireApi,
    ProviderEvent, StopReason,
};
use zenpi::core::{Agent, TurnInputRequest};
use zenpi::session::SessionStore;
use zenpi::tools::{SideEffectPolicy, ToolContext, ToolRegistry};

fn read_http_request(stream: &mut TcpStream) -> Value {
    let mut bytes = Vec::new();
    let mut buf = [0_u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "unexpected EOF while reading HTTP headers");
        bytes.extend_from_slice(&buf[..n]);
        if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&bytes[..header_end]);
    let content_length: usize = headers
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0);
    while bytes.len() < header_end + content_length {
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0, "unexpected EOF while reading HTTP body");
        bytes.extend_from_slice(&buf[..n]);
    }
    serde_json::from_slice(&bytes[header_end..header_end + content_length]).unwrap()
}

fn write_sse(stream: &mut TcpStream, body: &str) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn write_json(stream: &mut TcpStream, payload: &Value) {
    let body = payload.to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn sse_chunk(delta: Value, finish_reason: Value) -> String {
    format!(
        "data: {}\n\n",
        json!({
            "id": "chatcmpl-kimi-repeat-1",
            "object": "chat.completion.chunk",
            "model": "k3.2-flash",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason, "logprobs": null}],
            "usage": null
        })
    )
}

fn sse_usage_and_done(prompt: u64, completion: u64, reasoning: u64) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "id": "chatcmpl-kimi-repeat-1",
            "object": "chat.completion.chunk",
            "model": "k3.2-flash",
            "choices": [],
            "usage": {
                "prompt_tokens": prompt,
                "completion_tokens": completion,
                "total_tokens": prompt + completion,
                "completion_tokens_details": {"reasoning_tokens": reasoning}
            }
        })
    )
}

fn run_single_sse(
    body: String,
) -> (
    Result<zenpi::backend::Completion, BackendError>,
    Vec<ProviderEvent>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{}", listener.local_addr().unwrap()),
        None,
        "k3.2-flash",
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap();
    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        write_sse(&mut stream, &body);
    });
    let mut events = Vec::new();
    let result = backend.complete_with_control(
        CompletionRequest::new("t1", &[], None, &[]),
        &|| false,
        &mut |event| {
            events.push(event);
            Ok(())
        },
    );
    peer.join().unwrap();
    (result, events)
}

fn run_single_json(payload: Value) -> Result<zenpi::backend::Completion, BackendError> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{}", listener.local_addr().unwrap()),
        None,
        "k3.2-flash",
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap();
    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        write_json(&mut stream, &payload);
    });
    let mut events = Vec::new();
    let result = backend.complete_with_control(
        CompletionRequest::new("t1", &[], None, &[]),
        &|| false,
        &mut |event| {
            events.push(event);
            Ok(())
        },
    );
    peer.join().unwrap();
    result
}

#[test]
fn issue30_sse_repeat_finish_reason_maps_to_truncated_length_and_preserves_annotation() {
    let body = sse_chunk(
        json!({"role": "assistant", "content": "Partial proof step before repetition cut"}),
        Value::Null,
    ) + &sse_chunk(json!({}), json!("repeat"))
        + &sse_chunk(json!({"role": "assistant", "content": ""}), Value::Null)
        + &sse_usage_and_done(120, 48, 0);

    let (result, events) = run_single_sse(body);
    let completion = result.expect("finish_reason=repeat must succeed as truncated completion");
    assert_eq!(completion.stop_reason, StopReason::Length);
    assert_eq!(
        completion.content,
        "Partial proof step before repetition cut"
    );
    assert!(
        completion
            .annotations
            .iter()
            .any(|a| { a["type"] == "chat_finish_reason" && a["finish_reason"] == "repeat" }),
        "expected chat_finish_reason=repeat annotation, got {:?}",
        completion.annotations
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ProviderEvent::Completed { .. }))
    );
}

#[test]
fn issue30_agent_handles_reasoning_only_repeat_without_empty_response_error() {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        let body = sse_chunk(
            json!({"role": "assistant", "reasoning_content": "Trying lemma reduction..."}),
            Value::Null,
        ) + &sse_chunk(json!({}), json!("repeat"))
            + &sse_usage_and_done(256, 64, 64);
        write_sse(&mut stream, &body);
    });

    let session = SessionStore::open(dir.path().join("session.jsonl")).unwrap();
    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}"),
        None,
        "k3.2-flash",
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap();
    let mut agent = Agent::new(session, Box::new(backend));
    let outcome = agent
        .process(TurnInputRequest::new("Prove lemma"))
        .expect("reasoning-only finish_reason=repeat must not fail with EmptyResponse");
    let assistant = outcome.assistant.expect("assistant turn persisted");
    assert_eq!(assistant.content, "");
    assert_eq!(
        assistant.metadata.as_ref().unwrap()["stop_reason"],
        "length"
    );
    server.join().unwrap();
}

#[test]
fn issue30_agent_refuses_tool_calls_cut_by_repeat_and_recovers_on_next_turn() {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_srv = Arc::clone(&req_count);

    let server = thread::spawn(move || {
        // Turn 1: emits one malformed truncated call AND one syntactically complete call,
        // both cut off by finish_reason="repeat". Neither must be executed.
        let (mut s1, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut s1);
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        let body1 = sse_chunk(
            json!({
                "role": "assistant",
                "tool_calls": [
                    {
                        "index": 0,
                        "id": "call_cut_json",
                        "type": "function",
                        "function": {"name": "write_file", "arguments": "{\"path\":\"bad.txt\",\"content\":\"loop"}
                    },
                    {
                        "index": 1,
                        "id": "call_complete_under_repeat",
                        "type": "function",
                        "function": {"name": "write_file", "arguments": "{\"path\":\"must_not_run.txt\",\"content\":\"no\"}"}
                    }
                ]
            }),
            Value::Null,
        ) + &sse_chunk(json!({}), json!("repeat"))
            + &sse_usage_and_done(200, 90, 20);
        write_sse(&mut s1, &body1);

        // Turn 2: model sees refused tool error results and finishes cleanly.
        let (mut s2, _) = listener.accept().unwrap();
        let req2 = read_http_request(&mut s2);
        req_count_srv.fetch_add(1, Ordering::SeqCst);
        let msgs = req2["messages"].as_array().unwrap();
        assert!(
            msgs.iter().any(|m| m["role"] == "tool"),
            "second turn must include tool error feedback from repeat refusal"
        );
        let body2 = sse_chunk(
            json!({"role": "assistant", "content": "Recovered after repeat"}),
            Value::Null,
        ) + &sse_chunk(json!({}), json!("stop"))
            + &sse_usage_and_done(320, 12, 0);
        write_sse(&mut s2, &body2);
    });

    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let session = SessionStore::open(dir.path().join("session.jsonl")).unwrap();
    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}"),
        None,
        "k3.2-flash",
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap();
    let mut agent = Agent::new(session, Box::new(backend));
    agent.set_tools(
        ToolRegistry::with_all_builtins().unwrap(),
        ToolContext::new(&ws).unwrap(),
        SideEffectPolicy::all_builtins(),
    );
    agent.set_approval_policy(ApprovalPolicy {
        mode: ApprovalMode::Never,
        ..ApprovalPolicy::default()
    });

    let outcome = agent
        .process(TurnInputRequest::new("Write output"))
        .expect("agent must recover after repeat-truncated tool calls");
    assert_eq!(outcome.assistant.unwrap().content, "Recovered after repeat");
    assert_eq!(req_count.load(Ordering::SeqCst), 2);
    assert!(
        !ws.join("bad.txt").exists(),
        "truncated tool call under finish_reason=repeat must never execute"
    );
    assert!(
        !ws.join("must_not_run.txt").exists(),
        "any tool call emitted under finish_reason=repeat must be refused, not dispatched"
    );
    server.join().unwrap();
}

#[test]
fn issue30_non_streaming_json_repeat_maps_to_length_and_marks_truncated_tool_call() {
    let text_payload = json!({
        "id": "chatcmpl-kimi-json-1",
        "model": "k3.2-flash",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "JSON partial answer"},
            "finish_reason": "repeat"
        }],
        "usage": {"prompt_tokens": 50, "completion_tokens": 25, "total_tokens": 75}
    });
    let completion = run_single_json(text_payload)
        .expect("non-streaming Chat JSON finish_reason=repeat must succeed");
    assert_eq!(completion.stop_reason, StopReason::Length);
    assert_eq!(completion.content, "JSON partial answer");
    assert!(
        completion
            .annotations
            .iter()
            .any(|a| { a["type"] == "chat_finish_reason" && a["finish_reason"] == "repeat" })
    );

    let tool_payload = json!({
        "id": "chatcmpl-kimi-json-2",
        "model": "k3.2-flash",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_json_repeat",
                    "type": "function",
                    "function": {"name": "read_file", "arguments": "{\"path\":\"unterminated"}
                }]
            },
            "finish_reason": "repeat"
        }]
    });
    let tool_completion = run_single_json(tool_payload)
        .expect("truncated tool call under non-streaming finish_reason=repeat must be recoverable");
    assert_eq!(tool_completion.stop_reason, StopReason::Length);
    assert_eq!(tool_completion.tool_calls.len(), 1);
    assert_eq!(tool_completion.tool_calls[0].id, "call_json_repeat");
    assert_eq!(tool_completion.tool_calls[0].name, "read_file");
    assert_eq!(tool_completion.tool_calls[0].arguments, json!({}));
    assert!(
        tool_completion
            .annotations
            .iter()
            .any(|a| { a["type"] == "chat_finish_reason" && a["finish_reason"] == "repeat" })
    );
}

#[test]
fn issue30_content_filter_and_unknown_finish_reasons_remain_fail_closed() {
    for (reason, expected_substr) in [
        ("content_filter", "finish_reason=content_filter"),
        (
            "network_error",
            "unsupported Chat finish_reason network_error",
        ),
        (
            "unknown_reason",
            "unsupported Chat finish_reason unknown_reason",
        ),
    ] {
        let body = sse_chunk(json!({"role": "assistant", "content": "hi"}), Value::Null)
            + &sse_chunk(json!({}), json!(reason))
            + "data: [DONE]\n\n";
        let (res, _) = run_single_sse(body);
        let err = res.expect_err(&format!("SSE finish_reason={reason} must fail closed"));
        assert!(
            err.to_string().contains(expected_substr),
            "unexpected SSE error for {reason}: {err}"
        );

        let json_res = run_single_json(json!({
            "id": "chatcmpl-bad",
            "model": "k3.2-flash",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": reason
            }]
        }));
        assert!(
            json_res.is_err(),
            "non-streaming Chat JSON finish_reason={reason} must fail closed"
        );
    }
}
