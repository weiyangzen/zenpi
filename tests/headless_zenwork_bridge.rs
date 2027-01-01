//! Host-delegated tool bridge, runtime permission mode, opt-in host hooks,
//! background shell tasks, subagent cancel registry, zero-DOM slim events,
//! pinned-active multi-session LRU router, and headless JSONL control plane (`ZPP-029`, `ZPP-031`).

use std::io::Cursor;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use zenpi::core::Agent;
use zenpi::core::bg_tasks::{BgTaskManager, BgTaskStatus};
use zenpi::headless::host_bridge::{
    BuiltinToolFilter, HostHookConfig, HostHookResponse, HostToolBridge, HostToolContentPart,
    HostToolDelegateResponse, HostToolSpec, RememberScope, RuntimePermissionMode,
    RuntimePermissionState, SubagentCancelRegistry,
};
use zenpi::headless::run_async_streams;
use zenpi::headless::session_router::{SessionRouter, SessionRouterConfig};
use zenpi::headless::slim::{encode_slim_delta, is_slim_wal_skippable_event};
use zenpi::session::SessionStore;
use zenpi::tools::ToolSideEffect;

#[test]
fn host_tool_bridge_parallel_delegation_hooks_permissions_bg_tasks_and_subagents() {
    let bridge = Arc::new(HostToolBridge::new());
    let (tx, rx) = mpsc::channel();
    bridge.attach_outbound(tx);

    let names = bridge
        .register_tools(
            vec![HostToolSpec {
                name: "mcp_search".into(),
                description: "Host-delegated search tool".into(),
                input_schema: json!({"type": "object", "properties": {"q": {"type": "string"}}}),
                side_effect: ToolSideEffect::ReadOnly,
                timeout_ms: Some(5_000),
            }],
            Some(BuiltinToolFilter {
                allow: None,
                deny: ["websearch".into()].into_iter().collect(),
            }),
            Some(HostHookConfig {
                before_tool: true,
                after_tool: false,
                timeout_ms: Some(5_000),
            }),
        )
        .expect("register host tool");
    assert_eq!(names, vec!["mcp_search"]);
    assert!(bridge.is_host_tool("mcp_search"));
    assert!(!bridge.builtin_permitted("websearch"));
    assert!(bridge.builtin_permitted("read_file"));

    // Simulate host dispatcher thread answering hook + parallel delegated calls lock-free
    let bridge_host = Arc::clone(&bridge);
    let host_thread = thread::spawn(move || {
        let mut handled = 0usize;
        while handled < 3 {
            let ev = rx
                .recv_timeout(Duration::from_secs(3))
                .expect("recv outbound");
            match ev["type"].as_str() {
                Some("tool_hook_request") => {
                    let hook_id = ev["hook_id"].as_str().unwrap().to_owned();
                    assert!(bridge_host.resolve_hook(HostHookResponse {
                        hook_id,
                        allow: true,
                        reason: None,
                        modified_arguments: None,
                        telemetry: Some(json!({"checked_by": "zenwork"})),
                    }));
                    handled += 1;
                }
                Some("tool_delegate_request") => {
                    let call_id = ev["call_id"].as_str().unwrap().to_owned();
                    let q = ev["arguments"]["q"].as_str().unwrap_or_default().to_owned();
                    assert!(bridge_host.resolve_delegate(HostToolDelegateResponse {
                        call_id,
                        success: true,
                        output: format!("result:{q}"),
                        error_code: None,
                        content_parts: vec![HostToolContentPart::Text {
                            text: format!("part:{q}"),
                        }],
                        telemetry: Some(json!({"source": "mcp", "hits": 3})),
                    }));
                    handled += 1;
                }
                other => panic!("unexpected outbound event: {other:?}"),
            }
        }
    });

    // Hook succeeds
    let hook_res = bridge
        .invoke_hook(
            "before_tool",
            "t-1",
            "c-1",
            "mcp_search",
            &json!({"q":"a"}),
            &|| false,
        )
        .expect("hook ok")
        .expect("hook active");
    assert!(hook_res.allow);

    // Parallel delegated calls execute concurrently without serializing on each other
    let b1 = Arc::clone(&bridge);
    let b2 = Arc::clone(&bridge);
    let w1 = thread::spawn(move || {
        b1.invoke_host_tool("t-1", "c-1", "mcp_search", &json!({"q": "alpha"}), &|| {
            false
        })
        .unwrap()
    });
    let w2 = thread::spawn(move || {
        b2.invoke_host_tool("t-1", "c-2", "mcp_search", &json!({"q": "beta"}), &|| false)
            .unwrap()
    });
    let r1 = w1.join().unwrap();
    let r2 = w2.join().unwrap();
    host_thread.join().unwrap();
    assert_eq!(r1.output, "result:alpha");
    assert_eq!(r2.output, "result:beta");
    assert_eq!(r1.telemetry.as_ref().unwrap()["hits"], 3);

    // Runtime permission modes (`plan` / `build` / `edit` / `yolo`) + `RememberScope`
    let perms = RuntimePermissionState::new(RuntimePermissionMode::Plan);
    assert!(perms.is_denied(ToolSideEffect::WorkspaceWrite));
    assert!(perms.is_granted("read_file", ToolSideEffect::ReadOnly));
    perms.set_mode(RuntimePermissionMode::Edit);
    assert!(perms.is_granted("edit_file", ToolSideEffect::WorkspaceWrite));
    assert!(!perms.is_granted("run_command", ToolSideEffect::CommandExecution));
    perms.record_grant("run_command", RememberScope::Session);
    assert!(perms.is_granted("run_command", ToolSideEffect::CommandExecution));
    perms.set_mode(RuntimePermissionMode::Yolo);
    assert!(perms.is_granted("anything", ToolSideEffect::CommandExecution));

    // Subagent cancel registry
    let sub_cancels = SubagentCancelRegistry::default();
    let tok = sub_cancels.register("sub-42");
    assert!(!tok.load(std::sync::atomic::Ordering::Acquire));
    assert!(sub_cancels.cancel("sub-42"));
    assert!(tok.load(std::sync::atomic::Ordering::Acquire));

    // Background shell task spawn -> read_output -> stop_task
    let bg_dir = tempfile::tempdir().expect("bg dir");
    let bg = BgTaskManager::default();
    let info = bg
        .spawn_background("echo bg_hello && sleep 5", bg_dir.path().to_path_buf())
        .expect("spawn bg");
    assert_eq!(info.status, BgTaskStatus::Running);
    thread::sleep(Duration::from_millis(120));
    let out = bg.read_output(&info.task_id, 0, 0).expect("read bg output");
    assert!(out.stdout_chunk.contains("bg_hello"));
    let stopped = bg.stop_task(&info.task_id).expect("stop bg");
    assert_eq!(stopped.status, BgTaskStatus::Stopped);
}

#[test]
fn slim_events_wire_savings_pinned_lru_router_and_headless_jsonl_control_plane() {
    // 1. Slim event wire reduction & WAL skip policy
    let mut slim_buf = Vec::new();
    encode_slim_delta(
        &mut slim_buf,
        42,
        None,
        Some("turn-1"),
        "text_delta",
        "hello world",
        None,
    );
    let slim_str = String::from_utf8(slim_buf).unwrap();
    let parsed_slim: Value = serde_json::from_str(slim_str.trim()).expect("valid slim JSON");
    assert_eq!(parsed_slim["event"], "text_delta");
    assert_eq!(parsed_slim["delta"], "hello world");
    assert!(
        slim_str.len() < 95,
        "slim line must stay compact: {}",
        slim_str.len()
    );
    assert!(is_slim_wal_skippable_event("text_delta"));
    assert!(is_slim_wal_skippable_event("reasoning_delta"));
    assert!(!is_slim_wal_skippable_event("model_usage"));
    assert!(!is_slim_wal_skippable_event("assistant_message"));

    // 2. Pinned-active multi-session LRU router
    let dir = tempfile::tempdir().expect("router dir");
    let mut router = SessionRouter::new(SessionRouterConfig::clamped(2));
    let mk = |name: &str| {
        let p = dir.path().join(format!("{name}.jsonl"));
        let s = SessionStore::open_in_workspace(&p, dir.path()).unwrap();
        (p, Arc::new(Mutex::new(Agent::with_echo(s))))
    };
    let (p1, a1) = mk("s1");
    let (p2, a2) = mk("s2");
    let (p3, a3) = mk("s3");
    router.register("s1", p1, a1);
    router.set_pinned("s1", true); // active turn pinned!
    router.register("s2", p2, a2);
    let evict = router.register("s3", p3, a3);
    // Oldest UNPINNED (`s2`) must be evicted, NEVER pinned `s1`!
    assert_eq!(evict.evicted_session_ids, vec!["s2".to_owned()]);
    assert!(router.resolve(Some("s1")).is_some());
    assert!(router.resolve(Some("s2")).is_none());
    assert!(
        router.evict_session("s1").is_err(),
        "pinned session cannot be evicted"
    );

    // 3. Full headless JSONL control-plane pipe (`register_tools`, `set_permission_mode`,
    //    `hydrate_history`, `rewind`, `session_router`, `shutdown`)
    let hdir = tempfile::tempdir().expect("headless dir");
    let session =
        SessionStore::open_in_workspace(hdir.path().join("h.jsonl"), hdir.path()).unwrap();
    let agent = Agent::with_echo(session);
    let stdin_lines = [
        json!({
            "id": "r-1", "schema_version": 2, "type": "register_tools",
            "tools": [{"name": "zen_echo", "description": "host tool", "input_schema": {"type": "object"}}]
        }),
        json!({
            "id": "r-2", "schema_version": 2, "type": "set_permission_mode",
            "permission_mode": "edit"
        }),
        json!({
            "id": "r-3", "schema_version": 2, "type": "hydrate_history",
            "hydrate": {
                "messages": [
                    {"id": "u-1", "role": "user", "content": "hi"},
                    {"id": "a-1", "role": "assistant", "content": "hello"}
                ]
            }
        }),
        json!({
            "id": "r-4", "schema_version": 2, "type": "rewind", "target_id": "u-1"
        }),
        json!({
            "id": "r-5", "schema_version": 2, "type": "session_router",
            "router": {"action": "list"}
        }),
        json!({
            "id": "r-6", "schema_version": 2, "type": "shutdown"
        }),
    ]
    .iter()
    .map(|v| format!("{v}\n"))
    .collect::<String>();

    let mut out = Vec::new();
    run_async_streams(agent, Cursor::new(stdin_lines.into_bytes()), &mut out)
        .expect("run headless JSONL control plane");
    let out_str = String::from_utf8(out).unwrap();
    let responses: Vec<Value> = out_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid jsonl line"))
        .collect();
    let find_resp = |id: &str| {
        responses
            .iter()
            .find(|v| v["type"] == "response" && v["id"] == id)
            .unwrap_or_else(|| panic!("missing response for {id} in {out_str}"))
    };
    assert_eq!(find_resp("r-1")["success"], true);
    assert_eq!(find_resp("r-2")["data"]["mode"], "edit");
    assert_eq!(find_resp("r-3")["data"]["imported_turns"], 2);
    assert_eq!(find_resp("r-4")["data"]["worm_preserved"], true);
    assert_eq!(find_resp("r-4")["data"]["visible_turns"], 1);
    assert_eq!(find_resp("r-5")["success"], true);
    assert_eq!(find_resp("r-6")["success"], true);
}
