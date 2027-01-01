//! Zenwork history hydration, WORM-safe fork/rewind, and explicit compaction
//! lifecycle event tests (`ZPP-027`).

use serde_json::json;
use zenpi::core::history_hydrate::{HydrateHistoryRequest, HydrateMessage, HydrateToolCall};
use zenpi::core::{Agent, AgentEvent};
use zenpi::session::SessionStore;

#[test]
fn hydrate_history_and_worm_safe_rewind_never_truncates_journal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let journal = dir.path().join("hydrate.jsonl");
    let session = SessionStore::open_in_workspace(&journal, dir.path()).expect("open");
    let mut agent = Agent::with_echo(session);

    let req = HydrateHistoryRequest {
        replace_existing: false,
        compaction_summary: Some("Earlier summary of architectural choices".into()),
        messages: vec![
            HydrateMessage {
                id: Some("u-1".into()),
                role: "user".into(),
                content: "Analyze build.rs".into(),
                created_at_ms: Some(1_798_761_601_000),
                reasoning: None,
                reasoning_signature: None,
                model: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
                tool_success: None,
                attachments: Vec::new(),
                metadata: None,
            },
            HydrateMessage {
                id: Some("a-1".into()),
                role: "assistant".into(),
                content: "Reading build.rs now.".into(),
                created_at_ms: Some(1_798_761_602_000),
                reasoning: Some("Need to inspect build script first".into()),
                reasoning_signature: Some("opaque-sig-v1".into()),
                model: Some("deepseek-v4.1-flash".into()),
                tool_calls: vec![HydrateToolCall {
                    call_id: "call-1".into(),
                    name: "read_file".into(),
                    arguments: json!({ "path": "build.rs" }),
                }],
                tool_call_id: None,
                tool_name: None,
                tool_success: None,
                attachments: Vec::new(),
                metadata: None,
            },
            HydrateMessage {
                id: Some("t-1".into()),
                role: "tool".into(),
                content: "fn main() {}".into(),
                created_at_ms: Some(1_798_761_603_000),
                reasoning: None,
                reasoning_signature: None,
                model: None,
                tool_calls: Vec::new(),
                tool_call_id: Some("call-1".into()),
                tool_name: Some("read_file".into()),
                tool_success: Some(true),
                attachments: Vec::new(),
                metadata: None,
            },
            HydrateMessage {
                id: Some("a-2".into()),
                role: "assistant".into(),
                content: "build.rs links optional native slab kernel.".into(),
                created_at_ms: Some(1_798_761_604_000),
                reasoning: None,
                reasoning_signature: None,
                model: Some("deepseek-v4.1-flash".into()),
                tool_calls: Vec::new(),
                tool_call_id: None,
                tool_name: None,
                tool_success: None,
                attachments: Vec::new(),
                metadata: None,
            },
        ],
    };

    let receipt = agent.hydrate_history(&req).expect("hydrate history");
    assert_eq!(receipt.imported_turns, 4);
    assert!(receipt.compaction_seeded);
    assert_eq!(receipt.last_turn_id.as_deref(), Some("a-2"));

    let size_before_rewind = std::fs::metadata(&journal).unwrap().len();
    let branch = agent.rewind_to_turn("a-1").expect("WORM rewind to a-1");
    assert!(branch.worm_preserved);
    assert_eq!(branch.target_turn_id, "a-1");
    assert_eq!(branch.visible_turns, 2);

    // WORM invariant: journal file MUST NEVER shrink (`0` `ftruncate`)!
    let size_after_rewind = std::fs::metadata(&journal).unwrap().len();
    assert!(
        size_after_rewind >= size_before_rewind,
        "WORM violation: journal shrank from {size_before_rewind} to {size_after_rewind}"
    );
}

#[test]
fn explicit_compact_with_instructions_emits_unified_lifecycle_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let journal = dir.path().join("compact.jsonl");
    let session = SessionStore::open_in_workspace(&journal, dir.path()).expect("open");
    let mut agent = Agent::with_echo(session);
    agent.take_events();

    let report = agent
        .compact_context_with_instructions(
            Some("Preserve all file paths and test commands"),
            || false,
        )
        .expect("explicit compact");
    assert!(!report.compacted); // empty session stays within budget
    let events = agent.take_events();
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::CompactionStarted { trigger, .. } if trigger == "explicit")
    ));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::CompactionCompleted { trigger, .. } if trigger == "explicit"
    )));
}
