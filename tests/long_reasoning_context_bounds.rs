//! Regression tests for GitHub Issue #27 (v6.4 — Adaptive 1M+ Context Windows,
//! Ciphertext-Free Token Estimation, and Long-Reasoning Bounds):
//! 1. Default `Agent::context_budget()` honors full `1_050_000` (1.05M) model windows
//!    (e.g. `gpt-6.2-astra`/`gpt-6.2-sol`) instead of clamping to 128K, while explicit
//!    `set_context_budget()` and unlisted models (`32_768 / 4_096`) keep exact semantics.
//! 2. Adaptive Scale-UP: when a provider succeeds with real `usage.input_tokens` above a
//!    smaller catalog/override window (e.g. 272K -> 310K observed), `Agent` automatically
//!    promotes `adaptive_context_window` to `1_050_000`, persists a durable
//!    `adaptive_context_window` event, restores it on reopen, and resets on `set_model()`.
//! 3. Adaptive Scale-DOWN: when a provider returns HTTP 400 `ContextOverflow` reporting a
//!    smaller upstream limit (`maximum context length is 272000 tokens`), `Agent` parses the
//!    exact ceiling, calibrates `context_budget()` down to `272_000`, records a durable
//!    `scale_down` event, forces compaction, and succeeds on retry.
//! 4. `parse_context_overflow_limit()` extracts exact token limits across OpenAI, Codex,
//!    Anthropic, Gemini, and comma-formatted phrasings while rejecting garbage/tiny values.
//! 5. `estimate_tokens()` excludes opaque base64 `encrypted_content` ciphertext, local audit
//!    metadata, and `TurnRole::Tool` `model_text` duplicates so a 26K-token GPT-6.2-Astra
//!    session never inflates to 122K+ phantom tokens.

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
    backend::{OpenAiCompatibleBackend, OpenAiWireApi},
    config::CompactionSettings,
    context::{
        ContextBudget, estimate_tokens, next_adaptive_window_tier, parse_context_overflow_limit,
    },
    core::{Agent, Turn, TurnInputRequest, TurnRole},
    providers::registry::{ModelOverride, ModelRegistry},
    session::SessionStore,
};

fn read_http_json(stream: &mut TcpStream) -> Value {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut buf = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0);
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

fn write_http(stream: &mut TcpStream, status: u16, body: &Value) {
    let text = body.to_string();
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        text.len(),
        text
    );
    stream.write_all(resp.as_bytes()).unwrap();
    stream.flush().unwrap();
}

fn make_agent(journal: &Path, url: &str, model: &str, window: Option<u64>) -> Agent {
    let reg = if let Some(w) = window {
        let ov: ModelOverride = serde_json::from_value(json!({
            "provider": "openai",
            "id": model,
            "version": "test-v64",
            "context_window": w,
            "max_output_tokens": 128_000,
            "text": true,
            "tools": true,
            "streaming": true,
            "reasoning_levels": ["low", "medium", "high", "xhigh", "max"]
        }))
        .unwrap();
        ModelRegistry::with_overrides(&[ov]).unwrap()
    } else {
        ModelRegistry::default()
    };
    let backend = OpenAiCompatibleBackend::from_values_with_wire_api(
        url.into(),
        None,
        model.into(),
        OpenAiWireApi::Responses,
    )
    .unwrap()
    .with_model_registry("openai".into(), reg)
    .unwrap();
    Agent::new(SessionStore::open(journal).unwrap(), Box::new(backend))
}

#[test]
fn issue27_default_context_budget_honors_1m_model_window_and_explicit_clamps() {
    let dir = tempdir().unwrap();
    let journal = dir.path().join("journal.jsonl");
    let mut agent = make_agent(&journal, "http://127.0.0.1:9/v1", "gpt-6.2-astra", None);

    // Built-in gpt-6.2-astra defaults natively to 1,050,000 (1.05M) without 128K clamp!
    let default_budget = agent.context_budget();
    assert_eq!(default_budget.max_tokens, 1_050_000);
    assert_eq!(default_budget.reserved_output_tokens, 8_192);

    // Explicit caller cap still clamps cleanly
    agent.set_context_budget(ContextBudget {
        max_tokens: 64_000,
        reserved_output_tokens: 4_000,
    });
    assert_eq!(
        agent.context_budget(),
        ContextBudget {
            max_tokens: 64_000,
            reserved_output_tokens: 4_000,
        }
    );

    // Unlisted model remains clamped to conservative UNKNOWN_CONTEXT_WINDOW / UNKNOWN_MAX_OUTPUT
    agent.set_model(Some("unlisted-model".into())).unwrap();
    assert_eq!(
        agent.context_budget(),
        ContextBudget {
            max_tokens: 32_768,
            reserved_output_tokens: 4_000,
        }
    );
}

#[test]
fn issue27_adaptive_window_scales_up_to_1m_persists_on_reopen_and_resets_on_model_switch() {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());

    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _req = read_http_json(&mut stream);
        // Provider confirms 310,000 real input tokens (> 272,000 local override)
        write_http(
            &mut stream,
            200,
            &json!({
                "id": "resp_scaleup",
                "model": "gpt-6.2-astra",
                "status": "completed",
                "output": [{
                    "type": "message",
                    "id": "msg_1",
                    "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "SCALED_UP_OK"}]
                }],
                "usage": {"input_tokens": 310_000, "output_tokens": 200, "total_tokens": 310_200}
            }),
        );
    });

    let journal = dir.path().join("journal.jsonl");
    let mut agent = make_agent(&journal, &url, "gpt-6.2-astra", Some(272_000));
    assert_eq!(agent.context_budget().max_tokens, 272_000);

    let outcome = agent
        .process_with_cancel_and_events(
            TurnInputRequest::new("large context turn"),
            || false,
            &mut |_| Ok(()),
        )
        .unwrap();
    handle.join().unwrap();
    assert_eq!(outcome.assistant.unwrap().content, "SCALED_UP_OK");

    // 310,000 + headroom (38,750) = 348,750 -> next tier 400,000 (and 450K promotes to 1,000,000+)
    assert!(
        agent.context_budget().max_tokens >= 400_000,
        "expected adaptive scale-up >= 400,000, got {}",
        agent.context_budget().max_tokens
    );
    let promoted = agent.context_budget().max_tokens;
    assert!(
        agent
            .session()
            .events()
            .iter()
            .any(|ev| ev["type"] == "adaptive_context_window" && ev["direction"] == "scale_up")
    );
    drop(agent);

    // Reopening restores the calibrated window for the same model
    let mut reopened = make_agent(&journal, &url, "gpt-6.2-astra", Some(272_000));
    assert_eq!(reopened.context_budget().max_tokens, promoted);

    // Switching models resets adaptive window so old calibration never bleeds across models
    reopened.set_model(Some("gpt-4o".into())).unwrap();
    assert_eq!(reopened.context_budget().max_tokens, 128_000);
}

#[test]
fn issue27_adaptive_window_scales_down_on_context_overflow_and_retries_after_compaction() {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_srv = Arc::clone(&seen);

    let handle = thread::spawn(move || {
        // Call 1: upstream returns HTTP 400 ContextOverflow reporting exact 272000 limit
        {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_json(&mut stream);
            seen_srv.lock().unwrap().push(req);
            write_http(
                &mut stream,
                400,
                &json!({
                    "error": {
                        "message": "This model's maximum context length is 272000 tokens. However, your messages resulted in 290000 tokens.",
                        "type": "invalid_request_error",
                        "code": "context_length_exceeded"
                    }
                }),
            );
        }
        // Call 2: forced semantic compaction summary request
        {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_json(&mut stream);
            seen_srv.lock().unwrap().push(req);
            write_http(
                &mut stream,
                200,
                &json!({
                    "id": "resp_sum",
                    "model": "gpt-6.2-astra",
                    "status": "completed",
                    "output": [{
                        "type": "message",
                        "id": "msg_sum",
                        "role": "assistant",
                        "status": "completed",
                        "content": [{"type": "output_text", "text": "## Goal\nCompacted summary under 272k ceiling."}]
                    }],
                    "usage": {"input_tokens": 500, "output_tokens": 40, "total_tokens": 540}
                }),
            );
        }
        // Call 3: retried turn succeeds cleanly!
        {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_json(&mut stream);
            seen_srv.lock().unwrap().push(req);
            write_http(
                &mut stream,
                200,
                &json!({
                    "id": "resp_retry_ok",
                    "model": "gpt-6.2-astra",
                    "status": "completed",
                    "output": [{
                        "type": "message",
                        "id": "msg_ok",
                        "role": "assistant",
                        "status": "completed",
                        "content": [{"type": "output_text", "text": "ADAPTIVE_OVERFLOW_OK"}]
                    }],
                    "usage": {"input_tokens": 800, "output_tokens": 16, "total_tokens": 816}
                }),
            );
        }
    });

    let journal = dir.path().join("journal.jsonl");
    let mut agent = make_agent(&journal, &url, "gpt-6.2-astra", None);
    assert_eq!(agent.context_budget().max_tokens, 1_050_000);
    // Keep a small tail so forced compaction has a valid cut point over our seeded history
    agent.set_compaction_settings(CompactionSettings {
        enabled: true,
        reserve_tokens: 16_384,
        keep_recent_tokens: 200,
    });
    let mut prev: Option<String> = None;
    for i in 0..6 {
        let mut u = Turn::new(
            format!("u{i}"),
            TurnRole::User,
            format!("step {i}: {}", "x".repeat(400)),
        );
        u.parent_id = prev.clone();
        u.created_at_ms = i as u64 * 10;
        let uid = u.id.clone();
        agent.session_mut().append_turn(u).unwrap();
        let mut a = Turn::with_parent(
            format!("a{i}"),
            uid,
            TurnRole::Assistant,
            format!("reply {i}: {}", "y".repeat(400)),
        );
        a.created_at_ms = i as u64 * 10 + 5;
        let aid = a.id.clone();
        agent.session_mut().append_turn(a).unwrap();
        prev = Some(aid);
    }

    let outcome = agent
        .process_with_cancel_and_events(
            TurnInputRequest::new("trigger overflow calibration"),
            || false,
            &mut |_| Ok(()),
        )
        .unwrap();
    handle.join().unwrap();
    assert_eq!(outcome.assistant.unwrap().content, "ADAPTIVE_OVERFLOW_OK");
    assert_eq!(
        agent.context_budget().max_tokens,
        272_000,
        "agent must calibrate effective window down to exact parsed 272,000 upstream ceiling"
    );
    assert!(agent.session().events().iter().any(|ev| {
        ev["type"] == "adaptive_context_window"
            && ev["direction"] == "scale_down"
            && ev["new_window"] == 272_000
    }));
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn issue27_parse_context_overflow_limit_and_tiers_cover_all_providers() {
    assert_eq!(
        parse_context_overflow_limit("This model's maximum context length is 272000 tokens."),
        Some(272_000)
    );
    assert_eq!(
        parse_context_overflow_limit("Your input exceeds the context window of 1,050,000 tokens"),
        Some(1_050_000)
    );
    assert_eq!(
        parse_context_overflow_limit("prompt is too long: 215000 tokens > 200000 maximum"),
        Some(200_000)
    );
    assert_eq!(
        parse_context_overflow_limit(
            "Input exceeds the maximum number of tokens allowed (1048576)."
        ),
        Some(1_048_576)
    );
    assert_eq!(parse_context_overflow_limit("random error 503"), None);
    assert_eq!(next_adaptive_window_tier(310_000), 400_000);
    assert_eq!(next_adaptive_window_tier(450_000), 1_000_000);
    assert_eq!(next_adaptive_window_tier(1_020_000), 1_050_000);
    assert_eq!(next_adaptive_window_tier(1_200_000), 2_097_152);
}

#[test]
fn issue27_token_estimator_ignores_encrypted_content_ciphertext_and_tool_duplicates() {
    let huge_ciphertext = "A".repeat(48_000);
    let mut turns = Vec::new();
    for i in 0..25 {
        let mut asst = Turn::new(format!("a_{i}"), TurnRole::Assistant, "short step");
        asst.metadata = Some(json!({
            "usage": {"input_tokens": 25000, "output_tokens": 400, "total_tokens": 25400},
            "annotations": [
                {"type": "reasoning", "text": "R".repeat(8_000)},
                {
                    "type": "native_history",
                    "wire": "responses",
                    "provider": "openai",
                    "model": "gpt-6.2-astra",
                    "identity_scope": "anon",
                    "reasoning_items": [
                        {"type": "reasoning", "id": format!("rs_{i}"), "encrypted_content": huge_ciphertext}
                    ],
                    "signature": "0".repeat(64)
                }
            ]
        }));
        turns.push(asst);

        let mut tool = Turn::new(
            format!("t_{i}"),
            TurnRole::Tool,
            json!({"ok": true, "output": "X".repeat(2000)}).to_string(),
        );
        tool.metadata = Some(json!({
            "model_text": "X".repeat(400),
            "tool_call_id": format!("c_{i}"),
            "tool_name": "run_command",
            "execution": {"policy_digest": "Z".repeat(4000)},
            "output_capture": {"bytes": 400, "extra": "W".repeat(4000)}
        }));
        turns.push(tool);
    }

    let est = estimate_tokens(&turns);
    assert!(
        est.input_tokens < 10_000,
        "encrypted_content & audit metadata must not inflate token estimate: got {}",
        est.input_tokens
    );
}
