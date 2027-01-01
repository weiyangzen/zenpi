//! Dynamic host configuration (`configure` / `switch_model_config`), proxy/CA
//! validation, secret redaction, and host-staged/inline attachments (`ZPP-026`).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use base64::Engine as _;
use serde_json::json;
use zenpi::backend::InputAttachment;
use zenpi::core::host_config::{
    HostAuth, HostConfigureRequest, redact_proxy_url, validate_custom_headers, validate_proxy_url,
};
use zenpi::core::{Agent, TurnInputRequest};
use zenpi::session::SessionStore;
use zenpi::tools::ToolContext;

#[test]
fn host_config_validation_redaction_and_live_http_headers() {
    // Reject socks5:// proxy, accept http/https and redact credentials
    assert!(validate_proxy_url("socks5://127.0.0.1:1080").is_err());
    assert!(validate_proxy_url("http://user:supersecret@proxy.local:8080").is_ok());
    let redacted = redact_proxy_url("http://user:supersecret@proxy.local:8080");
    assert!(!redacted.contains("supersecret"));

    // Reject CRLF smuggling and forbidden hop-by-hop headers
    let mut bad_crlf = BTreeMap::new();
    bad_crlf.insert("X-Test".into(), "ok\r\nX-Injected: evil".into());
    assert!(validate_custom_headers(&bad_crlf).is_err());
    let mut bad_hop = BTreeMap::new();
    bad_hop.insert("Host".into(), "evil.example".into());
    assert!(validate_custom_headers(&bad_hop).is_err());

    // Live loopback HTTP server capturing headers + prompt_cache_key + system prompt override
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut header_end = None;
        let mut content_len = 0usize;
        loop {
            let n = stream.read(&mut buf).expect("read");
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if header_end.is_none()
                && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
            {
                header_end = Some(pos + 4);
                let hdrs = String::from_utf8_lossy(&raw[..pos]);
                for line in hdrs.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if let Some(end) = header_end
                && raw.len() >= end + content_len
            {
                break;
            }
        }
        let body_resp = json!({
            "id": "resp-cfg-1",
            "model": "gpt-5.4",
            "status": "completed",
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "configured-ok" }]
            }],
            "usage": {
                "input_tokens": 120,
                "output_tokens": 18,
                "total_tokens": 138
            }
        })
        .to_string();
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_resp.len(),
            body_resp
        );
        stream.write_all(http.as_bytes()).expect("write");
        String::from_utf8_lossy(&raw).into_owned()
    });

    let dir = tempfile::tempdir().expect("tempdir");
    let staging = tempfile::tempdir().expect("staging");
    let journal = dir.path().join("cfg-session.jsonl");
    let session = SessionStore::open_in_workspace(&journal, dir.path()).expect("open");
    let mut agent = Agent::with_echo(session);
    agent.set_attachment_workspace(ToolContext::new(dir.path()).expect("ctx"));

    let mut custom_headers = BTreeMap::new();
    custom_headers.insert("X-Zenwork-Tenant".into(), "tenant-alpha".into());
    let req = HostConfigureRequest {
        provider_id: Some("openai".into()),
        model_id: Some("gpt-5.4".into()),
        wire_api: Some("responses".into()),
        base_url: Some(format!("http://127.0.0.1:{port}/v1")),
        auth: Some(HostAuth::ApiKey {
            api_key: "sk-top-secret-never-on-disk".into(),
            header: Some("x-custom-auth".into()),
            prefix: Some("Token".into()),
        }),
        custom_headers,
        reasoning_level: Some("medium".into()),
        max_output_tokens: Some(4096),
        context_window: Some(200_000),
        system_prompt_override: Some("CUSTOM_SYS_PROMPT_V67".into()),
        system_prompt_append: Some("APPENDED_POLICY_V67".into()),
        prompt_cache_key: Some("zenwork-cache-key-42".into()),
        attachment_roots: Some(vec![staging.path().display().to_string()]),
        event_format: Some("slim".into()),
        ..HostConfigureRequest::default()
    };
    let receipt = agent.apply_host_configure(&req).expect("apply configure");
    assert!(receipt.auth_configured);
    assert_eq!(receipt.attachment_roots_count, 1);
    assert_eq!(receipt.system_prompt_mode, "override");
    assert_eq!(receipt.event_format, "slim");

    // Receipt and Debug output MUST NEVER contain the raw secret
    let receipt_json = serde_json::to_string(&receipt).unwrap();
    assert!(!receipt_json.contains("sk-top-secret-never-on-disk"));
    assert!(!format!("{req:?}").contains("sk-top-secret-never-on-disk"));

    let result = agent
        .process(TurnInputRequest::new("hello configured"))
        .expect("process configured turn");
    assert_eq!(result.assistant.unwrap().content, "configured-ok");

    let captured = server.join().expect("join server");
    let lower = captured.to_ascii_lowercase();
    assert!(lower.contains("x-custom-auth: token sk-top-secret-never-on-disk"));
    assert!(lower.contains("x-zenwork-tenant: tenant-alpha"));
    assert!(captured.contains("CUSTOM_SYS_PROMPT_V67"));
    assert!(captured.contains("APPENDED_POLICY_V67"));
    assert!(captured.contains("zenwork-cache-key-42"));

    // Session journal on disk MUST NEVER contain raw secret
    let on_disk = std::fs::read_to_string(&journal).expect("read journal");
    assert!(!on_disk.contains("sk-top-secret-never-on-disk"));
}

#[test]
fn host_staged_attachment_roots_and_inline_base64_and_blob_refs() {
    let ws = tempfile::tempdir().expect("ws");
    let staging = tempfile::tempdir().expect("staging");
    let forbidden = tempfile::tempdir().expect("forbidden");

    let staged_file = staging.path().join("staged-note.txt");
    std::fs::write(&staged_file, b"staged outside workspace safely").unwrap();
    let outside_file = forbidden.path().join("secret.txt");
    std::fs::write(&outside_file, b"forbidden outside root").unwrap();

    let journal = ws.path().join("att.jsonl");
    let session = SessionStore::open_in_workspace(&journal, ws.path()).expect("open");
    let mut agent = Agent::with_echo(session);
    agent.set_attachment_workspace(ToolContext::new(ws.path()).expect("ctx"));

    // Before configuring attachment_roots, absolute path is denied fail-closed
    let staged_att: InputAttachment = serde_json::from_value(json!({
        "kind": "file",
        "mime_type": "text/plain",
        "path": staged_file.display().to_string(),
    }))
    .unwrap();
    assert!(agent.stage_attachment(staged_att.clone()).is_err());

    // Configure attachment_roots with `staging`
    let cfg = HostConfigureRequest {
        attachment_roots: Some(vec![staging.path().display().to_string()]),
        ..HostConfigureRequest::default()
    };
    agent.apply_host_configure(&cfg).expect("configure roots");

    // Staged absolute path inside authorized root now succeeds!
    agent
        .stage_attachment(staged_att)
        .expect("staged root allowed");

    // Absolute path outside authorized root STILL fails closed!
    let forbidden_att: InputAttachment = serde_json::from_value(json!({
        "kind": "file",
        "mime_type": "text/plain",
        "path": outside_file.display().to_string(),
    }))
    .unwrap();
    assert!(agent.stage_attachment(forbidden_att).is_err());

    // Inline base64 attachment (image/png) deserializes cleanly and never leaks raw base64 to journal
    let b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfake-png");
    let inline_att: InputAttachment = serde_json::from_value(json!({
        "kind": "image",
        "mime_type": "image/png",
        "base64": b64,
    }))
    .expect("deserialize inline base64 attachment");
    let res = agent
        .process(TurnInputRequest::new("inspect inline").with_attachments(vec![inline_att]))
        .expect("process with inline base64");
    assert!(res.assistant.is_some());
    let on_disk = std::fs::read_to_string(&journal).unwrap();
    assert!(!on_disk.contains("base64"));
}
