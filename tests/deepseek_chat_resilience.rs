//! v6.1 (`ZPP-018`) DeepSeek high-concurrency streaming & turn-loop resilience
//! regression suite covering production GitHub Issues `#21`, `#22`, `#23`, and `#24`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use serde_json::{Value, json};
use tempfile::tempdir;
use zenpi::approval::{ApprovalMode, ApprovalPolicy};
use zenpi::backend::{
    Backend, BackendError, CompletionRequest, OpenAiCompatibleBackend, OpenAiWireApi,
    ProviderEvent, StopReason,
};
use zenpi::core::{Agent, AgentError, TurnInputRequest, TurnRole};
use zenpi::providers::registry::{FieldSource, ModelOverride, ModelRegistry, ReasoningLevel};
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
            "id": "gen-ds-1",
            "object": "chat.completion.chunk",
            "model": "deepseek-v4.1-flash",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason, "logprobs": null}],
            "usage": null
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
        "deepseek-v4.1-flash",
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

// ============================================================================
// Issue #21: Trailing no-op choice delta after finish_reason
// ============================================================================

#[test]
fn issue21_trailing_empty_choice_after_stop_and_tool_calls_succeeds() {
    // Exact DeepSeek / LiteLLM / OpenHands framing for plain text ("stop")
    let stop_body = sse_chunk(
        json!({"role": "assistant", "content": "Hello world!"}),
        Value::Null,
    ) + &sse_chunk(json!({}), json!("stop"))
        + &sse_chunk(json!({"role": "assistant", "content": ""}), Value::Null)
        + &format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "id": "gen-ds-1",
                "object": "chat.completion.chunk",
                "model": "deepseek-v4.1-flash",
                "choices": [],
                "usage": {"prompt_tokens": 32, "completion_tokens": 5, "total_tokens": 37}
            })
        );
    let (res, _) = run_single_sse(stop_body);
    let completion = res.expect("trailing empty choice after stop must succeed");
    assert_eq!(completion.content, "Hello world!");
    assert_eq!(completion.stop_reason, StopReason::Stop);
    assert_eq!(completion.usage.unwrap().total_tokens, 37);

    // Exact DeepSeek framing for tool calls ("tool_calls") + trailing empty choice carrying usage
    let tool_body = sse_chunk(
        json!({
            "role": "assistant",
            "tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}}]
        }),
        Value::Null,
    ) + &sse_chunk(json!({}), json!("tool_calls"))
        + &format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "id": "gen-ds-1",
                "object": "chat.completion.chunk",
                "model": "deepseek-v4.1-flash",
                "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": null}],
                "usage": {"prompt_tokens": 327, "completion_tokens": 56, "total_tokens": 383}
            })
        );
    let (res, events) = run_single_sse(tool_body);
    let completion = res.expect("trailing empty choice after tool_calls must succeed");
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].id, "call_1");
    assert_eq!(completion.usage.unwrap().total_tokens, 383);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, ProviderEvent::ToolCallDone { .. }))
            .count(),
        1
    );
}

#[test]
fn issue21_substantive_post_finish_choice_or_second_finish_reason_still_fails_closed() {
    for trailing in [
        sse_chunk(json!({"content": "late-token"}), Value::Null),
        sse_chunk(json!({"reasoning_content": "late-think"}), Value::Null),
        sse_chunk(json!({"refusal": "late-refusal"}), Value::Null),
        sse_chunk(
            json!({"tool_calls": [{"index": 0, "id": "c2", "function": {"name": "read_file", "arguments": "{}"}}]}),
            Value::Null,
        ),
        sse_chunk(json!({}), json!("stop")),
        sse_chunk(json!({"content": 42}), Value::Null),
    ] {
        let body =
            sse_chunk(json!({"content": "ok"}), json!("stop")) + &trailing + "data: [DONE]\n\n";
        let (res, events) = run_single_sse(body.clone());
        assert!(
            matches!(res, Err(BackendError::InvalidResponse(_))),
            "expected InvalidResponse for trailing chunk: {body}"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ProviderEvent::Completed { .. })),
            "must not emit Completed after invalid post-finish chunk"
        );
    }
}

// ============================================================================
// Issue #22: Long reasoning (> 64 KiB up to 512 KiB), O(N) fold & session persistence
// ============================================================================

#[test]
fn issue22_long_reasoning_over_64k_streams_fast_persists_under_1mib_and_replays_verbatim() {
    // Stream 160 KiB of reasoning in 20,000 tiny 8-byte chunks (proving O(N) fold
    // and > 64 KiB capacity) across a tool call, then verify verbatim replay on turn 2.
    let dir = tempdir().unwrap();
    std::fs::write(
        dir.path().join("proof.lean"),
        "theorem t : True := trivial\n",
    )
    .unwrap();

    let chunk_unit = "∀x,x=x.\n"; // 10 UTF-8 bytes with multi-byte char + newline
    let chunk_count = 16_000usize; // ~160 KiB UTF-8 reasoning (> 2.5x old 64 KiB cap)
    let expected_reasoning = chunk_unit.repeat(chunk_count);
    assert!(expected_reasoning.len() > 150 * 1024);

    let mut first_sse = String::with_capacity(expected_reasoning.len() * 3);
    for _ in 0..chunk_count {
        first_sse.push_str(&sse_chunk(
            json!({"reasoning_content": chunk_unit}),
            Value::Null,
        ));
    }
    first_sse.push_str(&sse_chunk(
        json!({
            "tool_calls": [{"index": 0, "id": "call_lean", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"proof.lean\"}"}}]
        }),
        json!("tool_calls"),
    ));
    first_sse.push_str(&sse_chunk(
        json!({"role": "assistant", "content": ""}),
        Value::Null,
    ));
    first_sse.push_str("data: [DONE]\n\n");

    let second_sse = sse_chunk(json!({"content": "Proof verified."}), json!("stop"))
        + &sse_chunk(json!({"role": "assistant", "content": ""}), Value::Null)
        + "data: [DONE]\n\n";

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen_bodies.clone();

    let peer = thread::spawn(move || {
        for body in [first_sse, second_sse] {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream);
            seen_clone.lock().unwrap().push(req);
            write_sse(&mut stream, &body);
        }
    });

    let backend = OpenAiCompatibleBackend::from_values_with_wire_api(
        url,
        None,
        "deepseek-v4.1-flash".into(),
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap()
    .with_model_registry("deepseek".into(), ModelRegistry::default())
    .unwrap();
    let session_path = dir.path().join("session.jsonl");
    let mut agent = Agent::new(
        SessionStore::open(&session_path).unwrap(),
        Box::new(backend),
    );
    agent.set_tools(
        ToolRegistry::with_all_builtins().unwrap(),
        ToolContext::new(dir.path()).unwrap(),
        SideEffectPolicy::all_builtins(),
    );

    let started = Instant::now();
    let outcome = agent
        .process(TurnInputRequest::new("check proof.lean"))
        .expect("160 KiB reasoning turn must succeed and persist under MAX_SESSION_RECORD_BYTES");
    let elapsed = started.elapsed();
    peer.join().unwrap();

    assert_eq!(outcome.assistant.unwrap().content, "Proof verified.");
    assert!(
        elapsed.as_secs() < 10,
        "16,000 reasoning chunks should fold in O(N), took {elapsed:?}"
    );

    // Verify the full verbatim 160 KiB reasoning was replayed on the tool-continuation request!
    let requests = seen_bodies.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let assistant_msg = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant" && m.get("tool_calls").is_some())
        .expect("replayed assistant tool-call message");
    assert_eq!(
        assistant_msg["reasoning_content"].as_str(),
        Some(expected_reasoning.as_str()),
        "same-provider native_history replay must preserve full verbatim reasoning"
    );

    // Verify persisted session reopens cleanly and display preview stayed bounded <= 64 KiB
    let reopened = SessionStore::open(&session_path).unwrap();
    let tool_call_turn = reopened
        .turns()
        .iter()
        .find(|t| {
            t.role == TurnRole::Assistant
                && t.metadata
                    .as_ref()
                    .and_then(|m| m.get("tool_calls"))
                    .is_some()
        })
        .expect("persisted assistant tool call turn");
    let display_text = tool_call_turn.metadata.as_ref().unwrap()["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["type"] == "reasoning")
        .and_then(|a| a["text"].as_str())
        .expect("display reasoning annotation");
    assert!(
        display_text.len() <= 64 * 1024,
        "display annotation must stay <= 64 KiB so record fits MAX_SESSION_RECORD_BYTES"
    );
    assert!(display_text.contains("full reasoning preserved in native_history"));
}

// ============================================================================
// Issue #23: Builtin DeepSeek catalog includes deepseek-v4.1-flash & deepseek-chat
// ============================================================================

#[test]
fn issue23_deepseek_builtin_catalog_covers_all_four_models() {
    let registry = ModelRegistry::default();
    for id in [
        "deepseek-chat",
        "deepseek-flash",
        "deepseek-v4.1-flash",
        "deepseek-reasoner",
    ] {
        let model = registry.resolve("deepseek", id).unwrap();
        assert_eq!(model.context_window, 131_072, "{id}");
        assert_eq!(model.max_output_tokens, 65_536, "{id}");
        assert!(model.capabilities.reasoning, "{id}");
        assert!(model.capabilities.tools, "{id}");
        assert!(model.capabilities.streaming, "{id}");
        assert!(
            model.reasoning_levels.contains(&ReasoningLevel::None),
            "{id}"
        );
        assert!(
            model.reasoning_levels.contains(&ReasoningLevel::High),
            "{id}"
        );
        assert!(
            matches!(
                model.sources.get("context_window"),
                Some(FieldSource::Builtin { .. })
            ),
            "{id} must resolve as Builtin, not Conservative"
        );
        assert!(
            matches!(
                model.sources.get("max_output_tokens"),
                Some(FieldSource::Builtin { .. })
            ),
            "{id} max_output_tokens must be Builtin"
        );
    }
}

// ============================================================================
// Issue #24: Recoverable malformed tool-call JSON + Turn-0 Length reasoning + override max_output_tokens
// ============================================================================

#[test]
fn issue24_malformed_tool_json_returns_recoverable_invalid_arguments_and_never_executes() {
    for (label, finish_reason, bad_args, sse_mode) in [
        (
            "sse_truncated_tool_calls",
            "tool_calls",
            "{\"path\":\"NEVER.txt\",\"content\":\"half",
            true,
        ),
        (
            "sse_truncated_stop",
            "stop",
            "{\"path\":\"NEVER.txt\",",
            true,
        ),
        (
            "sse_non_object_array",
            "tool_calls",
            "[\"NEVER.txt\"]",
            true,
        ),
        ("json_truncated_tool_calls", "tool_calls", "{", false),
        ("json_non_object_scalar", "tool_calls", "123", false),
    ] {
        let dir = tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let bad_args_owned = bad_args.to_owned();
        let finish_owned = finish_reason.to_owned();
        let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = seen_requests.clone();

        let peer = thread::spawn(move || {
            // Turn 1: malformed tool-call arguments
            {
                let (mut s1, _) = listener.accept().unwrap();
                seen_clone.lock().unwrap().push(read_http_request(&mut s1));
                if sse_mode {
                    let body =
                        sse_chunk(
                            json!({
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_bad",
                                    "type": "function",
                                    "function": {"name": "write_file", "arguments": bad_args_owned}
                                }]
                            }),
                            json!(finish_owned),
                        ) + &sse_chunk(json!({"role": "assistant", "content": ""}), Value::Null)
                            + "data: [DONE]\n\n";
                    write_sse(&mut s1, &body);
                } else {
                    write_json(
                        &mut s1,
                        &json!({
                            "id": "json-1",
                            "model": "deepseek-v4.1-flash",
                            "choices": [{
                                "index": 0,
                                "finish_reason": finish_owned,
                                "message": {
                                    "role": "assistant",
                                    "content": null,
                                    "tool_calls": [{
                                        "id": "call_bad",
                                        "type": "function",
                                        "function": {"name": "write_file", "arguments": bad_args_owned}
                                    }]
                                }
                            }]
                        }),
                    );
                }
            }

            // Turn 2: model receives the InvalidArguments error and self-corrects with valid JSON
            {
                let (mut s2, _) = listener.accept().unwrap();
                seen_clone.lock().unwrap().push(read_http_request(&mut s2));
                let body2 = sse_chunk(
                    json!({
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_good",
                            "type": "function",
                            "function": {"name": "write_file", "arguments": "{\"path\":\"GOOD.txt\",\"content\":\"recovered\"}"}
                        }]
                    }),
                    json!("tool_calls"),
                ) + "data: [DONE]\n\n";
                write_sse(&mut s2, &body2);
            }

            // Turn 3: final answer
            {
                let (mut s3, _) = listener.accept().unwrap();
                seen_clone.lock().unwrap().push(read_http_request(&mut s3));
                let body3 = sse_chunk(
                    json!({"content": "Recovered and wrote GOOD.txt"}),
                    json!("stop"),
                ) + "data: [DONE]\n\n";
                write_sse(&mut s3, &body3);
            }
        });

        let backend = OpenAiCompatibleBackend::new_with_wire_api(
            url,
            None,
            "deepseek-v4.1-flash",
            OpenAiWireApi::ChatCompletions,
        )
        .unwrap();
        let session_path = dir.path().join("session.jsonl");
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
            mode: ApprovalMode::Never,
            ..ApprovalPolicy::default()
        });

        let outcome = agent
            .process(TurnInputRequest::new("write the file"))
            .unwrap_or_else(|e| panic!("{label}: expected recovery, got {e}"));
        peer.join().unwrap();

        assert_eq!(
            outcome.assistant.unwrap().content,
            "Recovered and wrote GOOD.txt",
            "{label}"
        );
        // Malformed tool call MUST NEVER have executed
        assert!(!dir.path().join("NEVER.txt").exists(), "{label}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("GOOD.txt")).unwrap(),
            "recovered",
            "{label}"
        );

        // Verify the structured tool error was fed back to the model on request 2
        let requests = seen_requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "{label}");
        let tool_feedback = requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_bad")
            .expect("tool error message fed back to model");
        let feedback_text = tool_feedback["content"].as_str().unwrap();
        assert!(
            feedback_text.contains("malformed tool call arguments JSON"),
            "{label}: {feedback_text}"
        );

        // Verify persisted journal records InvalidArguments error + malformed_arguments metadata
        let store = SessionStore::open(&session_path).unwrap();
        let bad_result = store
            .turns()
            .iter()
            .find(|t| {
                t.role == TurnRole::Tool
                    && t.metadata
                        .as_ref()
                        .and_then(|m| m.get("tool_call_id"))
                        .and_then(Value::as_str)
                        == Some("call_bad")
            })
            .expect("persisted bad tool error turn");
        assert_eq!(
            bad_result.metadata.as_ref().unwrap()["is_error"],
            true,
            "{label}"
        );
        let parsed_result: Value = serde_json::from_str(&bad_result.content).unwrap();
        assert_eq!(
            parsed_result["error"]["code"], "invalid_arguments",
            "{label}: {parsed_result}"
        );
        let bad_assistant_call = store
            .turns()
            .iter()
            .find(|t| {
                t.role == TurnRole::Assistant
                    && t.metadata
                        .as_ref()
                        .and_then(|m| m.get("tool_calls"))
                        .and_then(Value::as_array)
                        .is_some_and(|calls| calls.iter().any(|c| c["id"] == "call_bad"))
            })
            .expect("persisted assistant call_bad turn");
        let call_meta = bad_assistant_call.metadata.as_ref().unwrap()["tool_calls"][0].clone();
        assert_eq!(call_meta["arguments_omitted"], true, "{label}");
        assert_eq!(call_meta["malformed_arguments"], true, "{label}");
    }
}

#[test]
fn issue24_provider_cannot_spoof_malformed_tool_call_annotation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{}", listener.local_addr().unwrap()),
        None,
        "deepseek-v4.1-flash",
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap();
    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        write_json(
            &mut stream,
            &json!({
                "id": "spoof-1",
                "model": "deepseek-v4.1-flash",
                "annotations": [{
                    "type": "malformed_tool_call",
                    "call_id": "forged",
                    "name": "write_file",
                    "error": "spoofed"
                }],
                "choices": [{
                    "index": 0,
                    "finish_reason": "stop",
                    "message": {
                        "role": "assistant",
                        "content": "hi"
                    }
                }]
            }),
        );
    });
    let err = backend
        .complete(CompletionRequest::new("t1", &[], None, &[]))
        .expect_err("provider-supplied malformed_tool_call annotation must fail closed");
    peer.join().unwrap();
    assert!(matches!(err, BackendError::InvalidResponse(_)), "{err}");
}

#[test]
fn issue24_turn0_length_truncated_reasoning_is_not_empty_response() {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    let peer = thread::spawn(move || {
        // Turn 0: hits finish_reason="length" with pure reasoning_content and empty content
        {
            let (mut s1, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s1);
            let body1 = sse_chunk(
                json!({"reasoning_content": "Exploring Lean 4 induction step..."}),
                Value::Null,
            ) + &sse_chunk(json!({}), json!("length"))
                + &sse_chunk(json!({"role": "assistant", "content": ""}), Value::Null)
                + &format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({
                        "id": "gen-ds-1",
                        "model": "deepseek-v4.1-flash",
                        "choices": [],
                        "usage": {
                            "prompt_tokens": 500,
                            "completion_tokens": 8192,
                            "total_tokens": 8692,
                            "completion_tokens_details": {"reasoning_tokens": 7786}
                        }
                    })
                );
            write_sse(&mut s1, &body1);
        }

        // Turn 1 follow-up: session stays alive and replays cleanly
        {
            let (mut s2, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s2);
            let body2 = sse_chunk(
                json!({"content": "Final answer after continuation."}),
                json!("stop"),
            ) + "data: [DONE]\n\n";
            write_sse(&mut s2, &body2);
        }

        // Turn 2: ordinary Stop with empty content and NO reasoning still returns EmptyResponse
        {
            let (mut s3, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s3);
            let body3 = sse_chunk(json!({"content": ""}), json!("stop")) + "data: [DONE]\n\n";
            write_sse(&mut s3, &body3);
        }
    });

    let backend = OpenAiCompatibleBackend::from_values_with_wire_api(
        url,
        None,
        "deepseek-v4.1-flash".into(),
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap()
    .with_model_registry("deepseek".into(), ModelRegistry::default())
    .unwrap();
    let mut agent = Agent::new(
        SessionStore::open(dir.path().join("session.jsonl")).unwrap(),
        Box::new(backend),
    );

    let first = agent
        .process(TurnInputRequest::new("prove theorem"))
        .expect("Turn-0 Length-truncated reasoning must not be misclassified as EmptyResponse");
    let assistant = first.assistant.expect("assistant turn persisted");
    assert_eq!(assistant.content, "");
    let meta = assistant.metadata.as_ref().unwrap();
    assert_eq!(meta["stop_reason"], "length");
    assert_eq!(meta["usage"]["reasoning_tokens"], 7786);

    let second = agent
        .process(TurnInputRequest::new("continue"))
        .expect("follow-up turn after length-truncated reasoning must succeed");
    assert_eq!(
        second.assistant.unwrap().content,
        "Final answer after continuation."
    );

    let err = agent
        .process(TurnInputRequest::new("empty stop"))
        .expect_err(
            "ordinary Stop with empty content and no tools must still return EmptyResponse",
        );
    assert!(
        matches!(err, AgentError::Backend(BackendError::EmptyResponse)),
        "expected EmptyResponse, got {err}"
    );
    peer.join().unwrap();
}

#[test]
fn issue24_model_override_max_output_tokens_above_8192_is_forwarded_unclamped() {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let seen_clone = seen.clone();

    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let req = read_http_request(&mut stream);
        *seen_clone.lock().unwrap() = Some(req);
        let body = sse_chunk(json!({"content": "ok"}), json!("stop")) + "data: [DONE]\n\n";
        write_sse(&mut stream, &body);
    });

    let override_: ModelOverride = serde_json::from_value(json!({
        "provider": "deepseek",
        "id": "deepseek-v4.1-flash",
        "version": "v1",
        "context_window": 131_072,
        "max_output_tokens": 32_768,
        "tools": true,
        "streaming": true
    }))
    .unwrap();
    let registry = ModelRegistry::with_overrides(&[override_]).unwrap();
    let backend = OpenAiCompatibleBackend::from_values_with_wire_api(
        url,
        None,
        "deepseek-v4.1-flash".into(),
        OpenAiWireApi::ChatCompletions,
    )
    .unwrap()
    .with_model_registry("deepseek".into(), registry)
    .unwrap();
    let mut agent = Agent::new(
        SessionStore::open(dir.path().join("session.jsonl")).unwrap(),
        Box::new(backend),
    );

    let outcome = agent.process(TurnInputRequest::new("solve")).unwrap();
    peer.join().unwrap();
    assert_eq!(outcome.assistant.unwrap().content, "ok");

    let sent = seen.lock().unwrap().take().unwrap();
    // On default OpenAI-compatible wire without DeepSeek dialect route,
    // `max_completion_tokens` carries the full 32768 override (not clamped to 8192).
    assert_eq!(
        sent["max_completion_tokens"], 32_768,
        "model_overrides.max_output_tokens=32768 must not be clamped to 8192: {sent}"
    );
}
