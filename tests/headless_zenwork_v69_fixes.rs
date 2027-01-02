//! End-to-end verification of Zenwork `#29` comment `8307962577` P0/P1 fixes (`ZPP-033`, `v6.9`):
//! - P0-1: Diskless cold-start `--mode headless` waiting for stdin `configure` (`provider_not_configured` before configure)
//! - P0-2: Dual flat & nested wire layouts (`set_permission_mode`, `tool_delegate_response`, `tool_hook_response`, `session_router`)
//! - P0-4: `hydrate_history` `compaction_summary` injected into real LLM request body
//! - P1-1: `session_router` `register` + `session_id` request routing
//! - P1-3: Non-destructive independent `fork` (`destination` / `new_session`) vs in-place `rewind`
//! - P1-4: `model_usage.telemetry.provider_id` & `reasoning_level` attribution + inline `base64` attachment wire
//! - P1-5: Host Tool Bridge instant `wake_host()` (< 500 ms loopback round-trip vs previous 1,006 ms stall)

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use zenpi::protocol::{Command as ProtoCmd, parse_line};

fn spawn_mock_chat_server(
    responses: Vec<String>,
) -> (String, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock server");
    let addr = listener.local_addr().expect("mock addr");
    let captured = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap_clone = Arc::clone(&captured);
    let handle = thread::spawn(move || {
        for sse_body in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut content_len: Option<usize> = None;
            let mut header_end: Option<usize> = None;
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let hdr = String::from_utf8_lossy(&raw[..pos]);
                    for line in hdr.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse::<usize>().ok();
                        }
                    }
                }
                if let Some(end) = header_end {
                    let body_len = raw.len().saturating_sub(end);
                    if content_len.is_none_or(|need| body_len >= need) {
                        break;
                    }
                }
            }
            if let Some(end) = header_end {
                let body = String::from_utf8_lossy(&raw[end..]).into_owned();
                cap_clone.lock().unwrap().push(body);
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse_body.len(),
                sse_body
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/v1"), captured, handle)
}

fn sse_text_reply(content: &str) -> String {
    let chunk1 = json!({
        "id": "chatcmpl-v69",
        "object": "chat.completion.chunk",
        "model": "deepseek-v4.1-flash",
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": content },
            "finish_reason": null
        }]
    });
    let chunk2 = json!({
        "id": "chatcmpl-v69",
        "object": "chat.completion.chunk",
        "model": "deepseek-v4.1-flash",
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 42,
            "completion_tokens": 8,
            "total_tokens": 50
        }
    });
    format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n")
}

fn sse_tool_call_reply(call_id: &str, name: &str, args_json: &str) -> String {
    let chunk1 = json!({
        "id": "chatcmpl-v69-tool",
        "object": "chat.completion.chunk",
        "model": "deepseek-v4.1-flash",
        "choices": [{
            "index": 0,
            "delta": {
                "role": "assistant",
                "tool_calls": [{
                    "index": 0,
                    "id": call_id,
                    "type": "function",
                    "function": { "name": name, "arguments": args_json }
                }]
            },
            "finish_reason": null
        }]
    });
    let chunk2 = json!({
        "id": "chatcmpl-v69-tool",
        "object": "chat.completion.chunk",
        "model": "deepseek-v4.1-flash",
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "tool_calls"
        }],
        "usage": {
            "prompt_tokens": 30,
            "completion_tokens": 12,
            "total_tokens": 42
        }
    });
    format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n")
}

fn read_until_response(reader: &mut BufReader<impl Read>, target_id: &str) -> (Vec<Value>, Value) {
    let mut events = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read stdout line");
        assert!(
            n > 0,
            "unexpected EOF waiting for response `{target_id}`; events={events:?}"
        );
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(trimmed).expect("valid JSONL frame");
        if val.get("type").and_then(Value::as_str) == Some("response")
            && val.get("id").and_then(Value::as_str) == Some(target_id)
        {
            return (events, val);
        }
        events.push(val);
    }
}

#[test]
fn protocol_dual_flat_and_nested_wire_formats() {
    // 1. set_permission_mode accepts BOTH flat `"mode"` and `"permission_mode"`
    let flat_perm =
        parse_line(r#"{"id":"pm1","schema_version":2,"type":"set_permission_mode","mode":"plan"}"#)
            .expect("flat set_permission_mode")
            .into_command()
            .expect("into_command");
    assert_eq!(
        flat_perm,
        ProtoCmd::HostControl {
            kind: "set_permission_mode".into(),
            payload: json!({ "mode": "plan" }),
        }
    );
    let nested_perm = parse_line(
        r#"{"id":"pm2","schema_version":2,"type":"set_permission_mode","permission_mode":"yolo"}"#,
    )
    .expect("nested set_permission_mode")
    .into_command()
    .expect("into_command");
    assert_eq!(
        nested_perm,
        ProtoCmd::HostControl {
            kind: "set_permission_mode".into(),
            payload: json!({ "mode": "yolo" }),
        }
    );

    // prompt still strictly rejects invalid TurnMode `"plan"`
    assert!(
        parse_line(r#"{"id":"p1","schema_version":2,"type":"prompt","text":"hi","mode":"plan"}"#)
            .is_err()
    );

    // 2. tool_delegate_response accepts flat top-level fields
    let flat_del = parse_line(
        r#"{"id":"d1","schema_version":2,"type":"tool_delegate_response","call_id":"c1","success":true,"output":"ok"}"#,
    )
    .expect("flat tool_delegate_response")
    .into_command()
    .expect("into_command");
    match flat_del {
        ProtoCmd::HostControl { kind, payload } => {
            assert_eq!(kind, "tool_delegate_response");
            assert_eq!(payload["call_id"], "c1");
            assert_eq!(payload["success"], true);
            assert_eq!(payload["output"], "ok");
        }
        other => panic!("unexpected command: {other:?}"),
    }

    // 3. tool_hook_response accepts flat top-level fields
    let flat_hook = parse_line(
        r#"{"id":"h1","schema_version":2,"type":"tool_hook_response","hook_id":"hook-1","allow":true,"reason":"ok"}"#,
    )
    .expect("flat tool_hook_response")
    .into_command()
    .expect("into_command");
    match flat_hook {
        ProtoCmd::HostControl { kind, payload } => {
            assert_eq!(kind, "tool_hook_response");
            assert_eq!(payload["hook_id"], "hook-1");
            assert_eq!(payload["allow"], true);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    // 4. session_router accepts flat top-level fields
    let flat_router = parse_line(
        r#"{"id":"r1","schema_version":2,"type":"session_router","action":"register","session_id":"s2","session_path":"/tmp/s2.jsonl"}"#,
    )
    .expect("flat session_router")
    .into_command()
    .expect("into_command");
    match flat_router {
        ProtoCmd::HostControl { kind, payload } => {
            assert_eq!(kind, "session_router");
            assert_eq!(payload["action"], "register");
            assert_eq!(payload["session_id"], "s2");
            assert_eq!(payload["session_path"], "/tmp/s2.jsonl");
        }
        other => panic!("unexpected command: {other:?}"),
    }

    // 5. Inline base64 attachment deserializes cleanly
    let b64_prompt = parse_line(
        r#"{"id":"att1","schema_version":2,"type":"prompt","text":"look","attachments":[{"kind":"image","mime_type":"image/png","base64":"iVBORw0KGgo="}]}"#,
    )
    .expect("inline base64 attachment")
    .into_command()
    .expect("into_command");
    match b64_prompt {
        ProtoCmd::Prompt { attachments, .. } => {
            assert_eq!(attachments.len(), 1);
            assert!(
                attachments[0]
                    .url
                    .as_deref()
                    .unwrap_or_default()
                    .starts_with("data:image/png;base64,")
            );
        }
        other => panic!("unexpected command: {other:?}"),
    }
}

#[test]
fn diskless_coldstart_configure_compaction_bridge_latency_router_and_fork() {
    let tmp = TempDir::new().expect("temp dir");
    let empty_home = tmp.path().join("empty_home");
    std::fs::create_dir_all(&empty_home).expect("mkdir empty_home");
    let session_path = tmp.path().join("main_session.jsonl");
    let sibling_path = tmp.path().join("sibling_session.jsonl");
    let fork_path = tmp.path().join("forked_session.jsonl");

    // 4 mock LLM responses:
    // 1) After configure + hydrate(compaction_summary) -> text reply
    // 2) Host tool call request -> triggers before_tool + tool_delegate + after_tool
    // 3) Final text reply after host tool result
    // 4) Prompt routed to sibling session `s2`
    let (base_url, captured_bodies, server_handle) = spawn_mock_chat_server(vec![
        sse_text_reply("hydrated-ok"),
        sse_tool_call_reply("call-host-1", "zenwork_echo", r#"{"msg":"ping"}"#),
        sse_text_reply("delegated-done"),
        sse_text_reply("sibling-ok"),
    ]);

    let bin = env!("CARGO_BIN_EXE_zenpi");
    let mut child = Command::new(bin)
        .args([
            "--mode",
            "headless",
            "--session",
            session_path.to_str().unwrap(),
            "--no-usage-ledger",
        ])
        .current_dir(tmp.path())
        .env_clear()
        .env("HOME", &empty_home)
        .env("USERPROFILE", &empty_home)
        .env("ZENPI_HOME", empty_home.join(".zenpi"))
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn diskless headless zenpi");

    let mut stdin = child.stdin.take().expect("stdin");
    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));

    let send = |stdin: &mut std::process::ChildStdin, v: Value| {
        let line = serde_json::to_string(&v).unwrap();
        writeln!(stdin, "{line}").expect("write stdin");
        stdin.flush().expect("flush stdin");
    };

    // P0-1: prompt BEFORE configure fails cleanly with `provider_not_configured` (process stays alive!)
    send(
        &mut stdin,
        json!({ "id": "p-before", "schema_version": 2, "type": "prompt", "text": "hello before configure" }),
    );
    let (_, pre_resp) = read_until_response(&mut reader, "p-before");
    assert_eq!(
        pre_resp["success"], false,
        "expected error before configure: {pre_resp}"
    );
    assert_eq!(
        pre_resp["code"], "provider_not_configured",
        "expected provider_not_configured: {pre_resp}"
    );

    // P0-1 & P1-4: configure with provider_id="deepseek", reasoning_level="high"
    send(
        &mut stdin,
        json!({
            "id": "cfg-1",
            "schema_version": 2,
            "type": "configure",
            "config": {
                "provider_id": "deepseek",
                "model_id": "deepseek-v4.1-flash",
                "wire_api": "chat_completions",
                "base_url": base_url,
                "auth": { "type": "api_key", "api_key": "sk-test-secret-v69" },
                "reasoning_level": "high"
            }
        }),
    );
    let (_, cfg_resp) = read_until_response(&mut reader, "cfg-1");
    assert_eq!(cfg_resp["success"], true, "configure failed: {cfg_resp}");
    assert_eq!(cfg_resp["data"]["provider_id"], "deepseek");
    assert_eq!(cfg_resp["data"]["reasoning_level"], "high");

    // P0-2: flat set_permission_mode works
    send(
        &mut stdin,
        json!({ "id": "pm-1", "schema_version": 2, "type": "set_permission_mode", "mode": "yolo" }),
    );
    let (_, pm_resp) = read_until_response(&mut reader, "pm-1");
    assert_eq!(
        pm_resp["success"], true,
        "flat set_permission_mode failed: {pm_resp}"
    );
    assert_eq!(pm_resp["data"]["mode"], "yolo");

    // P0-4: hydrate_history with compaction_summary enters actual LLM request body
    send(
        &mut stdin,
        json!({
            "id": "hyd-1",
            "schema_version": 2,
            "type": "hydrate_history",
            "hydrate": {
                "replace_existing": true,
                "compaction_summary": "COMPACT_MARK_V69_DECISION",
                "messages": [
                    { "id": "u1", "role": "user", "content": "first hydrated question" },
                    { "id": "a1", "role": "assistant", "content": "first hydrated answer" },
                    { "id": "u2", "role": "user", "content": "second hydrated question" }
                ]
            }
        }),
    );
    let (_, hyd_resp) = read_until_response(&mut reader, "hyd-1");
    assert_eq!(hyd_resp["success"], true, "hydrate failed: {hyd_resp}");
    assert_eq!(hyd_resp["data"]["compaction_seeded"], true);

    // Send prompt #1 and verify COMPACT_MARK + model_usage attribution (provider_id + reasoning_level)
    send(
        &mut stdin,
        json!({ "id": "p-1", "schema_version": 2, "type": "prompt", "text": "confirm summary" }),
    );
    let (events_1, p1_resp) = read_until_response(&mut reader, "p-1");
    assert_eq!(p1_resp["success"], true, "p-1 failed: {p1_resp}");
    let model_usage_ev = events_1
        .iter()
        .find(|e| {
            e.get("event")
                .and_then(|v| v.get("type"))
                .and_then(Value::as_str)
                == Some("model_usage")
        })
        .expect("model_usage event emitted");
    assert_eq!(
        model_usage_ev["event"]["telemetry"]["provider_id"], "deepseek",
        "model_usage provider_id mismatch: {model_usage_ev}"
    );
    assert_eq!(
        model_usage_ev["event"]["telemetry"]["reasoning_level"], "high",
        "model_usage reasoning_level mismatch: {model_usage_ev}"
    );

    // P1-5 & P0-2: Register host tool + hooks, run delegated tool with FLAT replies, measure < 500 ms
    send(
        &mut stdin,
        json!({
            "id": "reg-1",
            "schema_version": 2,
            "type": "register_tools",
            "tools": [{
                "name": "zenwork_echo",
                "description": "Echo via Zenwork host",
                "input_schema": { "type": "object", "properties": { "msg": { "type": "string" } } },
                "side_effect": "read_only"
            }],
            "hooks": { "before_tool": true, "after_tool": true }
        }),
    );
    let (_, reg_resp) = read_until_response(&mut reader, "reg-1");
    assert_eq!(
        reg_resp["success"], true,
        "register_tools failed: {reg_resp}"
    );

    let bridge_start = Instant::now();
    send(
        &mut stdin,
        json!({ "id": "p-tool", "schema_version": 2, "type": "prompt", "text": "call zenwork_echo" }),
    );
    let mut line = String::new();
    let mut saw_before = false;
    let mut saw_delegate = false;
    let mut saw_after = false;
    let tool_resp = loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .expect("read line during bridge");
        assert!(n > 0, "unexpected EOF during host tool bridge");
        let val: Value = serde_json::from_str(line.trim()).expect("valid JSONL");
        if val.get("type").and_then(Value::as_str) == Some("response")
            && val.get("id").and_then(Value::as_str) == Some("p-tool")
        {
            break val;
        }
        let ev_type = val
            .get("event")
            .and_then(|e| e.get("type"))
            .and_then(Value::as_str);
        match ev_type {
            Some("tool_hook_request") => {
                let hook_id = val["event"]["hook_id"].as_str().unwrap().to_owned();
                let phase = val["event"]["phase"].as_str().unwrap();
                if phase == "before_tool" {
                    saw_before = true;
                } else if phase == "after_tool" {
                    saw_after = true;
                }
                // Reply with FLAT wire format (P0-2)
                send(
                    &mut stdin,
                    json!({
                        "id": format!("hr-{hook_id}"),
                        "schema_version": 2,
                        "type": "tool_hook_response",
                        "hook_id": hook_id,
                        "allow": true
                    }),
                );
            }
            Some("tool_delegate_request") => {
                saw_delegate = true;
                let call_id = val["event"]["call_id"].as_str().unwrap().to_owned();
                // Reply with FLAT wire format (P0-2)
                send(
                    &mut stdin,
                    json!({
                        "id": "dr-1",
                        "schema_version": 2,
                        "type": "tool_delegate_response",
                        "call_id": call_id,
                        "success": true,
                        "output": "pong-from-host"
                    }),
                );
            }
            _ => {}
        }
    };
    let bridge_elapsed = bridge_start.elapsed();
    assert_eq!(tool_resp["success"], true, "p-tool failed: {tool_resp}");
    assert!(
        saw_before && saw_delegate && saw_after,
        "missing hook/delegate events"
    );
    assert!(
        bridge_elapsed < Duration::from_millis(500),
        "host tool bridge round-trip took {:?} (expected < 500ms, no 1s stall)",
        bridge_elapsed
    );

    // P1-1: session_router flat `register` + `session_id` routing
    send(
        &mut stdin,
        json!({
            "id": "sr-reg",
            "schema_version": 2,
            "type": "session_router",
            "action": "register",
            "session_id": "s2",
            "session_path": sibling_path.to_str().unwrap()
        }),
    );
    let (_, sr_resp) = read_until_response(&mut reader, "sr-reg");
    assert_eq!(
        sr_resp["success"], true,
        "session_router register failed: {sr_resp}"
    );
    assert_eq!(sr_resp["data"]["session_id"], "s2");

    send(
        &mut stdin,
        json!({
            "id": "p-s2",
            "schema_version": 2,
            "type": "prompt",
            "session_id": "s2",
            "text": "hello sibling session"
        }),
    );
    let (_, ps2_resp) = read_until_response(&mut reader, "p-s2");
    assert_eq!(
        ps2_resp["success"], true,
        "routed s2 prompt failed: {ps2_resp}"
    );
    let sibling_disk = std::fs::read_to_string(&sibling_path).expect("read sibling journal");
    assert!(
        sibling_disk.contains("hello sibling session"),
        "routed prompt did not land in sibling journal"
    );

    // P1-3: non-destructive independent `fork` keeps original session untouched
    send(
        &mut stdin,
        json!({
            "id": "fk-1",
            "schema_version": 2,
            "type": "fork",
            "target_id": "u1",
            "destination": fork_path.to_str().unwrap()
        }),
    );
    let (_, fk_resp) = read_until_response(&mut reader, "fk-1");
    assert_eq!(
        fk_resp["success"], true,
        "independent fork failed: {fk_resp}"
    );
    assert_eq!(fk_resp["data"]["forked_independent"], true);
    assert_eq!(fk_resp["data"]["visible_turns"], 1);
    assert!(fork_path.is_file(), "forked session file must exist");

    // Clean shutdown
    send(
        &mut stdin,
        json!({ "id": "sd-1", "schema_version": 2, "type": "shutdown" }),
    );
    let (_, sd_resp) = read_until_response(&mut reader, "sd-1");
    assert_eq!(sd_resp["success"], true);
    drop(stdin);
    let status = child.wait().expect("wait child");
    assert!(status.success(), "headless exit status: {status}");
    server_handle.join().expect("mock server thread");

    // Verify P0-4: first LLM request body actually contained COMPACT_MARK_V69_DECISION
    let bodies = captured_bodies.lock().unwrap();
    assert!(!bodies.is_empty(), "expected at least 1 captured LLM body");
    assert!(
        bodies[0].contains("COMPACT_MARK_V69_DECISION"),
        "hydrated compaction_summary missing from outgoing LLM request body: {}",
        bodies[0]
    );
}
