//! Offline deterministic GPT-5 / OpenAI Responses / Codex parity and OC-007/010/012 gate suite (`ZPP-013`).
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
    backend::{
        AttachmentKind, Backend, CompletionRequest, InputAttachment, MediaBlobStore,
        OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH, OpenAiCompatibleBackend, OpenAiWireApi,
        ProviderCapabilities, ProviderEvent, RequestAttachment, RequestControl, RequestPurpose,
        RequestScope, Usage, clamp_prompt_cache_key,
    },
    core::{Turn, TurnRole},
    providers::registry::{ModelRegistry, ReasoningLevel},
    system_prompt::discover_context_files_for_path,
    tools::{ToolDefinition, ToolSideEffect},
};

fn read_http_request(stream: &mut TcpStream) -> (String, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "client closed before sending headers");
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
    let is_chunked = headers.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let body_start = header_end + 4;
    let body_bytes = if is_chunked {
        loop {
            if buf[body_start..].windows(5).any(|w| w == b"0\r\n\r\n") {
                break;
            }
            let n = stream.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        decode_chunked(&buf[body_start..])
    } else {
        while buf.len() < body_start + content_len {
            let n = stream.read(&mut chunk).unwrap();
            assert!(n > 0, "client closed before finishing request body");
            buf.extend_from_slice(&chunk[..n]);
        }
        buf[body_start..body_start + content_len].to_vec()
    };
    let json = serde_json::from_slice(&body_bytes).expect("valid JSON request body");
    (headers, json)
}

fn decode_chunked(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = raw.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&raw[..pos]).unwrap().trim();
        let size = usize::from_str_radix(size_str.split(';').next().unwrap(), 16).unwrap();
        raw = &raw[pos + 2..];
        if size == 0 {
            break;
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size + 2..];
    }
    out
}

#[test]
fn registry_static_catalog_snapshots_pricing_and_effort_clamping() {
    let a = ModelRegistry::default_static();
    let b = ModelRegistry::default_static();
    assert!(std::ptr::eq(a, b));

    let openai_54 = a.resolve("openai", "gpt-5.4").unwrap();
    let codex_54 = a.resolve("openai-codex", "gpt-5.4").unwrap();
    assert_eq!(openai_54.context_window, 1_050_000);
    assert_eq!(openai_54.max_output_tokens, 128_000);
    assert_eq!(codex_54.context_window, 272_000);
    assert_eq!(codex_54.max_output_tokens, 128_000);

    for (provider, id) in [
        ("openai", "gpt-5-nano"),
        ("openai", "gpt-5.4-nano"),
        ("openai-codex", "gpt-5.3-codex-spark"),
        ("openai", "gpt-4.1-mini"),
        ("openai", "gpt-4.1-nano"),
        ("openai", "gpt-4o"),
        ("openai", "o3-mini"),
    ] {
        let m = a.resolve(provider, id).unwrap();
        assert_eq!(m.id, id);
        assert!(m.context_window >= 128_000, "{provider}/{id}");
        assert!(m.price.is_some(), "missing price for {provider}/{id}");
    }

    // Dated-snapshot alias inheritance keeps requested id while inheriting window, levels & price.
    let dated = a.resolve("openai", "gpt-5.4-2026-03-05").unwrap();
    assert_eq!(dated.id, "gpt-5.4-2026-03-05");
    assert_eq!(dated.context_window, 1_050_000);
    assert!(dated.reasoning_levels.contains(&ReasoningLevel::Xhigh));
    assert_eq!(dated.price, openai_54.price);

    // Arbitrary non-date suffix stays conservative.
    let unknown = a.resolve("openai", "gpt-5.4-future").unwrap();
    assert_eq!(unknown.context_window, 32_768);
    assert!(unknown.price.is_none());

    // Pricing estimation accounts for cached input tokens.
    let usage = Usage {
        input_tokens: 1_000_000,
        output_tokens: 1_000_000,
        total_tokens: 2_000_000,
        cache_read_tokens: 500_000,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
    };
    // 0.5M * $2.50 + 0.5M * $0.25 + 1.0M * $15.00 = $16.375 = 16_375_000 micro-USD.
    assert_eq!(openai_54.estimate_cost_micro_usd(&usage), Some(16_375_000));

    // Smooth cross-model effort clamping: minimal -> low on Codex, xhigh -> high on gpt-5/o3.
    let wire = ProviderCapabilities::for_wire_api(OpenAiWireApi::Responses);
    let codex_5 = a.resolve("openai-codex", "gpt-5-codex").unwrap();
    assert_eq!(
        codex_5.clamp_reasoning_effort(wire, Some("minimal")),
        Some("low")
    );
    let gpt5 = a.resolve("openai", "gpt-5").unwrap();
    assert_eq!(
        gpt5.clamp_reasoning_effort(wire, Some("xhigh")),
        Some("high")
    );
    let o3 = a.resolve("openai", "o3").unwrap();
    assert_eq!(o3.clamp_reasoning_effort(wire, Some("xhigh")), Some("high"));
}

#[test]
fn responses_stream_done_trailing_done_and_reasoning_deltas_on_nonstrict() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (_headers, body) = read_http_request(&mut stream);
        let sse = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_done_1\",\"model\":\"gpt-5.4\"}}\n\n",
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"thinking...\"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello gpt\"}\n\n",
            "data: {\"type\":\"response.done\",\"response\":{\"id\":\"resp_done_1\",\"model\":\"gpt-5.4\",\"status\":\"completed\",\"output\":[{\"type\":\"web_search_call\",\"id\":\"ws1\"},{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello gpt\"}]}],\"usage\":{\"input_tokens\":12,\"output_tokens\":4,\"total_tokens\":16,\"input_tokens_details\":{\"cached_tokens\":8},\"output_tokens_details\":{\"reasoning_tokens\":2}}}}\n\n",
            "data: [DONE]\n\n"
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse.len(),
            sse
        );
        stream.write_all(resp.as_bytes()).unwrap();
        body
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-5.4",
        OpenAiWireApi::Responses,
    )
    .unwrap();
    let turns = [Turn::new("u1", TurnRole::User, "hi")];
    let mut reasoning_seen = Vec::new();
    let completion = backend
        .complete_with_control(
            CompletionRequest::new("u1", &turns, None, &[]),
            &|| false,
            &mut |ev| {
                if let ProviderEvent::ReasoningDelta { delta } = ev {
                    reasoning_seen.push(delta);
                }
                Ok(())
            },
        )
        .unwrap();
    let _body = server.join().unwrap();
    assert_eq!(completion.content, "hello gpt");
    assert_eq!(reasoning_seen, vec!["thinking..."]);
    let usage = completion.usage.unwrap();
    assert_eq!(usage.cache_read_tokens, 8);
    assert_eq!(usage.reasoning_tokens, 2);
}

#[test]
fn responses_tool_result_input_image_spilled_blob_and_prompt_cache_key_clamp() {
    let tmp = tempdir().unwrap();
    let store = MediaBlobStore::new(tmp.path().join("blobs"));
    let img_bytes = b"\x89PNG\r\n\x1a\nFAKE_TOOL_SCREENSHOT_BYTES";
    let file_bytes = b"SPILLED_PDF_OR_TXT_CONTENT";
    // Store in default store as well? Wait: `backend.rs` reads `MediaBlobStore::default_store()`,
    // so put into default_store (which respects `ZENPI_HOME` or `~/.zenpi/blobs`, deduplicated & safe).
    let default_store = MediaBlobStore::default_store();
    let img_ref = default_store
        .put_bytes(img_bytes, Some("image/png"))
        .unwrap();
    let file_ref = default_store
        .put_bytes(file_bytes, Some("text/plain"))
        .unwrap();
    assert!(
        store
            .put_bytes(img_bytes, Some("image/png"))
            .unwrap()
            .sha256
            == img_ref.sha256
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (_headers, body) = read_http_request(&mut stream);
        let sse = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r_img\",\"model\":\"gpt-5.4\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"saw image\"}]}]}}\n\n";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse.len(),
            sse
        );
        stream.write_all(resp.as_bytes()).unwrap();
        body
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-5.4",
        OpenAiWireApi::Responses,
    )
    .unwrap();
    let mut assistant = Turn::new("a1", TurnRole::Assistant, "");
    assistant.metadata = Some(json!({
        "tool_calls": [{"id": "call_img_1", "name": "screenshot", "arguments": {}}]
    }));
    let mut tool = Turn::new("t1", TurnRole::Tool, "captured");
    tool.metadata = Some(json!({"tool_call_id": "call_img_1", "model_text": "captured"}));
    let turns = [Turn::new("u1", TurnRole::User, "inspect"), assistant, tool];
    let attachments = [
        RequestAttachment::spilled(
            "t1",
            InputAttachment {
                kind: AttachmentKind::Image,
                mime_type: "image/png".into(),
                path: Some("screen.png".into()),
                url: None,
                file_id: None,
            },
            Some("screen.png".into()),
            img_ref.sha256,
            img_ref.size_bytes,
        ),
        RequestAttachment::spilled(
            "u1",
            InputAttachment {
                kind: AttachmentKind::File,
                mime_type: "text/plain".into(),
                path: Some("note.txt".into()),
                url: None,
                file_id: None,
            },
            Some("note.txt".into()),
            file_ref.sha256,
            file_ref.size_bytes,
        ),
    ];
    let tools = [ToolDefinition {
        name: "screenshot".into(),
        description: "Capture UI".into(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "examples": [{}]
        }),
        side_effect: ToolSideEffect::ReadOnly,
    }];
    let binding = backend.request_binding(None).unwrap();
    let long_session = "s".repeat(120);
    assert_eq!(
        clamp_prompt_cache_key(&long_session).len(),
        OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH
    );
    let mut control = RequestControl {
        cancelled: &|| false,
        deadline: None,
        scope: RequestScope {
            owner_id: "owner".into(),
            session_id: long_session.clone(),
            operation_id: "op1".into(),
            purpose: RequestPurpose::Turn,
            route_digest: binding.route_digest,
            identity_scope: binding.identity_scope,
            policy_digest: None,
            lease_id: None,
        },
        before_send: &mut |_, _| Ok(()),
    };
    let req = CompletionRequest::new("op1", &turns, None, &tools).with_attachments(&attachments);
    let completion = backend
        .complete_with_request_control(req, &mut control, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(completion.content, "saw image");

    let sent = server.join().unwrap();
    assert_eq!(
        sent["prompt_cache_key"].as_str().unwrap().len(),
        OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH
    );
    // User file attachment streamed from SpilledBlob.
    let user_content = sent["input"][0]["content"].as_array().unwrap();
    assert_eq!(user_content[1]["type"], "input_file");
    assert!(
        user_content[1]["file_data"]
            .as_str()
            .unwrap()
            .starts_with("data:text/plain;base64,")
    );
    // Tool result carries multimodal input_image with detail="auto" streamed from SpilledBlob.
    let tool_output = sent["input"][2]["output"].as_array().unwrap();
    assert_eq!(
        tool_output[0],
        json!({"type":"input_text","text":"captured"})
    );
    assert_eq!(tool_output[1]["type"], "input_image");
    assert_eq!(tool_output[1]["detail"], "auto");
    assert!(
        tool_output[1]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    // Custom JSON Schema metadata lowered.
    assert!(sent["tools"][0]["parameters"].get("$schema").is_none());
    assert!(sent["tools"][0]["parameters"].get("examples").is_none());
}

#[test]
fn chatgpt_usage_limit_not_retried_and_zero_delta_stream_transient_retries() {
    // Part 1: ChatGPT usage_limit_reached must NOT retry even when max_retries=2.
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_server = Arc::clone(&hits);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        hits_server.fetch_add(1, Ordering::SeqCst);
        let _ = read_http_request(&mut stream);
        let body = json!({
            "error": {
                "type": "usage_limit_reached",
                "plan_type": "plus",
                "resets_in_seconds": 600,
                "message": "You have hit the Plus limit."
            }
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-5.4",
        OpenAiWireApi::Responses,
    )
    .unwrap()
    .with_max_retries(2)
    .unwrap();
    let turns = [Turn::new("u1", TurnRole::User, "go")];
    let err = backend
        .complete_with_control(
            CompletionRequest::new("u1", &turns, None, &[]),
            &|| false,
            &mut |_| Ok(()),
        )
        .unwrap_err();
    server.join().unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(!err.is_retryable());
    assert_eq!(err.code(), "provider_usage_limit");
    assert!(err.to_string().contains("plan=plus"), "{err}");
    assert!(err.to_string().contains("resets in 10m"), "{err}");

    // Part 2: Zero-delta in-stream overloaded_error retries cleanly (OC-007), and HTTP 529 retries too.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        for attempt in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut stream);
            let resp = match attempt {
                0 => {
                    let sse = concat!(
                        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r_try0\",\"model\":\"gpt-5.4\"}}\n\n",
                        "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"overloaded_error\",\"message\":\"busy\"}}}\n\n"
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse.len(),
                        sse
                    )
                }
                1 => {
                    let msg = "{\"error\":{\"message\":\"overloaded\"}}";
                    format!(
                        "HTTP/1.1 529 Overloaded\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        msg.len(),
                        msg
                    )
                }
                _ => {
                    let sse = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r_ok\",\"model\":\"gpt-5.4\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"recovered\"}]}]}}\n\n";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse.len(),
                        sse
                    )
                }
            };
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let backend = OpenAiCompatibleBackend::new_with_wire_api(
        format!("http://{addr}/v1"),
        Some("test-key".into()),
        "gpt-5.4",
        OpenAiWireApi::Responses,
    )
    .unwrap()
    .with_max_retries(2)
    .unwrap();
    let mut warnings = 0;
    let mut failed_events = 0;
    let completion = backend
        .complete_with_control(
            CompletionRequest::new("u2", &turns, None, &[]),
            &|| false,
            &mut |event| {
                match event {
                    ProviderEvent::Warning { .. } => warnings += 1,
                    ProviderEvent::Failed { .. } => failed_events += 1,
                    _ => {}
                }
                Ok(())
            },
        )
        .unwrap();
    server.join().unwrap();
    assert_eq!(completion.content, "recovered");
    assert_eq!(warnings, 2);
    assert_eq!(failed_events, 0);
}

#[test]
fn nested_monorepo_agents_md_walk_up_respects_workspace_boundary() {
    let dir = tempdir().unwrap();
    let outside = dir.path().join("outside");
    let repo = dir.path().join("repo");
    let sub = repo.join("packages/api/src");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&sub).unwrap();
    fs::write(outside.join("AGENTS.md"), "OUTSIDE_SECRET").unwrap();
    fs::write(repo.join("AGENTS.md"), "ROOT_RULES").unwrap();
    fs::write(repo.join("packages/api/AGENTS.md"), "API_RULES").unwrap();
    fs::write(sub.join("handler.rs"), "pub fn ok() {}").unwrap();

    let mut diags = Vec::new();
    let files = discover_context_files_for_path(None, &repo, &sub.join("handler.rs"), &mut diags);
    let contents: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
    assert_eq!(contents, vec!["ROOT_RULES", "API_RULES"]);

    // Escape attempt outside `cwd` must never load outside AGENTS.md.
    let mut escape_diags = Vec::new();
    let escaped =
        discover_context_files_for_path(None, &repo, &outside.join("file.rs"), &mut escape_diags);
    let escaped_contents: Vec<&str> = escaped.iter().map(|f| f.content.as_str()).collect();
    assert_eq!(escaped_contents, vec!["ROOT_RULES"]);
}
