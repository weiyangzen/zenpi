//! Full-dimension usage telemetry, O(1) 8-category input breakdown, unified
//! reasoning start/done synthesis, and turn-loop Pi-v3 usage ledger tests (`ZPP-028`).

use serde_json::json;
use zenpi::backend::{
    Backend, BackendError, Completion, CompletionRequest, ProviderEvent, StopReason, Usage,
};
use zenpi::core::telemetry::{
    ContextTokenBreakdown, IncrementalBreakdownCache, StreamPhaseTracker, SynthesizedReasoning,
    count_line_diff, extract_command_program,
};
use zenpi::core::{Agent, AgentEvent, Turn, TurnInputRequest, TurnRole};
use zenpi::session::SessionStore;
use zenpi::tools::{SideEffectPolicy, ToolCall, ToolContext, ToolRegistry};
use zenpi::usage_ledger::{UsageLedger, UsageLedgerMode, aggregate_usage_dir};

struct MockReasoningBackend;

impl MockReasoningBackend {
    fn emit_and_build(
        &self,
        on_event: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
    ) -> Result<Completion, BackendError> {
        on_event(ProviderEvent::ReasoningDelta {
            delta: "Step 1: check files. ".into(),
        })?;
        on_event(ProviderEvent::ReasoningDelta {
            delta: "Step 2: answer.".into(),
        })?;
        on_event(ProviderEvent::TextDelta {
            delta: "Final answer.".into(),
        })?;
        let usage = Usage {
            input_tokens: 12_000,
            output_tokens: 600,
            total_tokens: 12_600,
            cache_read_tokens: 8_000,
            cache_write_tokens: 1_000,
            reasoning_tokens: 450,
        };
        on_event(ProviderEvent::Usage { usage })?;
        Ok(Completion {
            content: "Final answer.".into(),
            response_id: Some("resp-1".into()),
            model: Some("deepseek-v4.1-flash".into()),
            usage: Some(usage),
            tool_calls: Vec::new(),
            stop_reason: StopReason::Stop,
            refusal: None,
            annotations: vec![json!({
                "type": "reasoning",
                "text": "Step 1: check files. Step 2: answer.",
                "signature": "opaque-sig-deepseek"
            })],
        })
    }
}

impl Backend for MockReasoningBackend {
    fn name(&self) -> &'static str {
        "mock-deepseek"
    }

    fn model(&self) -> Option<&str> {
        Some("deepseek-v4.1-flash")
    }

    fn complete(&self, _request: CompletionRequest<'_>) -> Result<Completion, BackendError> {
        self.emit_and_build(&mut |_| Ok(()))
    }

    fn complete_with_request_control(
        &self,
        _request: CompletionRequest<'_>,
        _control: &mut zenpi::backend::RequestControl<'_>,
        on_event: &mut dyn FnMut(ProviderEvent) -> Result<(), BackendError>,
    ) -> Result<Completion, BackendError> {
        self.emit_and_build(on_event)
    }
}

#[test]
fn telemetry_8_category_breakdown_phase_tracker_and_tool_helpers() {
    let mut cache = IncrementalBreakdownCache::default();
    let instr =
        "Base system prompt.\n## Workspace Context\nAGENTS.md rules\n## Skill: rust\nUse cargo";
    let mut turns = vec![
        Turn::new("u-1", TurnRole::User, "Please edit main.rs"),
        Turn::new("a-1", TurnRole::Assistant, "Updating main.rs now."),
        Turn::new("t-1", TurnRole::Tool, "{\"ok\":true}"),
    ];
    turns[1].metadata = Some(json!({
        "annotations": [{ "type": "reasoning", "text": "Checking diff carefully" }]
    }));

    let b1 = cache.compute_cached(Some(instr), &[], &turns);
    assert!(b1.system_prompt > 0);
    assert!(b1.injected_context > 0);
    assert!(b1.skill_injection > 0);
    assert!(b1.user_message > 0);
    assert!(b1.tool_io > 0);
    assert!(b1.history_reasoning > 0);
    assert!(b1.history_reply > 0);
    assert_eq!(b1, ContextTokenBreakdown::compute(Some(instr), &[], &turns));

    // Incremental update matches full recomputation
    turns.push(Turn::new("u-2", TurnRole::User, "Follow-up question"));
    let b2 = cache.compute_cached(Some(instr), &[], &turns);
    assert_eq!(b2, ContextTokenBreakdown::compute(Some(instr), &[], &turns));

    // StreamPhaseTracker synthesizes ReasoningStart -> ReasoningDone cleanly
    let mut tracker = StreamPhaseTracker::new(1000);
    let e1 = tracker.observe(&ProviderEvent::ReasoningDelta { delta: "a".into() }, 1050);
    assert_eq!(e1, vec![SynthesizedReasoning::Start { block_index: 0 }]);
    let e2 = tracker.observe(&ProviderEvent::ReasoningDelta { delta: "b".into() }, 1080);
    assert!(e2.is_empty());
    let e3 = tracker.observe(&ProviderEvent::TextDelta { delta: "ok".into() }, 1120);
    assert_eq!(
        e3,
        vec![SynthesizedReasoning::Done {
            block_index: 0,
            text: "ab".into(),
        }]
    );
    let (metrics, trailing) = tracker.finish(1200);
    assert!(trailing.is_none());
    assert_eq!(metrics.ttft_ms, Some(50));
    assert_eq!(metrics.reasoning_blocks, 1);
    assert_eq!(metrics.reasoning_duration_ms, 70);
    assert_eq!(metrics.text_blocks, 1);
    assert_eq!(metrics.text_duration_ms, 80);

    // Line diff & command program helpers
    assert_eq!(count_line_diff("a\nb\nc\n", "a\nx\ny\nc\n"), (2, 1));
    assert_eq!(
        extract_command_program("RUST_LOG=info /usr/bin/cargo test --all"),
        Some("cargo".into())
    );
}

#[test]
fn turn_loop_emits_unified_reasoning_model_usage_and_records_pi_v3_ledger() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_root = dir.path().join("usage");
    let journal = dir.path().join("telemetry.jsonl");
    let session = SessionStore::open_in_workspace(&journal, dir.path()).expect("open");
    let mut agent = Agent::new(session, Box::new(MockReasoningBackend));
    agent.set_usage_ledger(UsageLedger::with_root(
        usage_root.clone(),
        UsageLedgerMode::PiV3,
    ));
    let tools = ToolRegistry::with_default_builtins().expect("builtins");
    agent
        .set_tools_with_resources(
            tools,
            ToolContext::new(dir.path()).expect("ctx"),
            SideEffectPolicy::all_builtins(),
        )
        .expect("set tools");
    agent.take_events();

    let result = agent
        .process(TurnInputRequest::new("Explain this workspace"))
        .expect("process turn");
    assert_eq!(result.assistant.unwrap().content, "Final answer.");

    let events = agent.take_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ReasoningStart { block_index: 0, .. }))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ReasoningDone { block_index: 0, text, .. }
            if text == "Step 1: check files. Step 2: answer."
    )));

    let model_usage = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ModelUsage { telemetry } => Some(telemetry),
            _ => None,
        })
        .expect("ModelUsage event emitted");
    assert_eq!(model_usage.provider_id, "mock-deepseek");
    assert_eq!(model_usage.model_id, "deepseek-v4.1-flash");
    assert_eq!(model_usage.finish_reason, "stop");
    assert!(model_usage.input_tokens_include_cache_read);
    assert!(model_usage.input_tokens_include_cache_write);
    assert!(model_usage.output_tokens_include_reasoning);
    let norm = model_usage.normalized_usage.expect("normalized usage");
    assert_eq!(norm.input_non_cached, 3_000);
    assert_eq!(norm.cache_read, 8_000);
    assert_eq!(norm.cache_write, 1_000);
    assert_eq!(norm.reasoning, 450);
    assert_eq!(norm.output_non_reasoning, 150);

    // Pi-v3 usage ledger automatically recorded the turn with conservation!
    let agg = aggregate_usage_dir(&usage_root, None, None).expect("aggregate usage");
    assert_eq!(agg.totals.turns, 1);
    assert_eq!(agg.totals.input_non_cached, 3_000);
    assert_eq!(agg.totals.cache_read, 8_000);
    assert_eq!(agg.totals.cache_write, 1_000);
    assert_eq!(agg.totals.output_non_reasoning, 150);
    assert_eq!(agg.totals.reasoning, 450);

    // Also verify ToolCall sanity import compiles
    let _tc = ToolCall {
        id: "c1".into(),
        name: "read_file".into(),
        arguments: json!({"path": "README.md"}),
    };
}
