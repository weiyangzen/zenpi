//! Full-dimension usage, streaming phase timing, 8-category input token
//! breakdown, and tool execution telemetry (`ZPP-028`, Issue `#29` P0-4).
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::{ProviderEvent, StopReason, Usage};
use crate::core::{Turn, TurnRole};
use crate::tools::ToolDefinition;
use crate::usage_ledger::{NormalizedUsage, normalize_usage};

/// 8-category estimated input token breakdown matching Issue `#29` P0-4.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextTokenBreakdown {
    pub system_prompt: u64,
    pub tool_definition: u64,
    pub user_message: u64,
    pub injected_context: u64,
    pub skill_injection: u64,
    pub tool_io: u64,
    pub history_reasoning: u64,
    pub history_reply: u64,
}

impl ContextTokenBreakdown {
    pub const fn estimated_total(self) -> u64 {
        self.system_prompt
            .saturating_add(self.tool_definition)
            .saturating_add(self.user_message)
            .saturating_add(self.injected_context)
            .saturating_add(self.skill_injection)
            .saturating_add(self.tool_io)
            .saturating_add(self.history_reasoning)
            .saturating_add(self.history_reply)
    }

    /// Estimate token count for a UTF-8 slice using the same `ceil(bytes / 4)`
    /// fast estimator used by `crate::context` (O(1) time, 0 allocs).
    #[inline]
    pub const fn estimate_str_tokens(text: &str) -> u64 {
        if text.is_empty() {
            0
        } else {
            let est = (text.len() as u64).div_ceil(4);
            if est == 0 { 1 } else { est }
        }
    }

    /// Compute the 8-category breakdown for a prepared request.
    /// Splits `instructions` into base system prompt, injected project/AGENTS
    /// context, and active skill blocks; splits `turns` into user messages,
    /// tool I/O, historical reasoning annotations, and historical replies.
    pub fn compute(instructions: Option<&str>, tools: &[ToolDefinition], turns: &[Turn]) -> Self {
        let mut out = Self::default();

        if let Some(instr) = instructions {
            let mut system_bytes = 0usize;
            let mut injected_bytes = 0usize;
            let mut skill_bytes = 0usize;
            let mut section = 0u8; // 0 = system, 1 = injected, 2 = skill
            for line in instr.split_inclusive('\n') {
                let lower = line.to_ascii_lowercase();
                if lower.contains("<skill")
                    || lower.contains("available skills")
                    || lower.starts_with("## skill")
                {
                    section = 2;
                } else if lower.contains("agents.md")
                    || lower.contains("system.md")
                    || lower.contains("<project_context")
                    || lower.contains("## project instructions")
                    || lower.contains("## workspace context")
                {
                    section = 1;
                }
                match section {
                    1 => injected_bytes += line.len(),
                    2 => skill_bytes += line.len(),
                    _ => system_bytes += line.len(),
                }
            }
            out.system_prompt = (system_bytes as u64).div_ceil(4);
            out.injected_context = (injected_bytes as u64).div_ceil(4);
            out.skill_injection = (skill_bytes as u64).div_ceil(4);
        }

        let mut tool_def_bytes = 0usize;
        for def in tools {
            tool_def_bytes += def.name.len() + def.description.len() + 32;
            if let Ok(schema_bytes) = serde_json::to_vec(&def.input_schema) {
                tool_def_bytes += schema_bytes.len();
            }
        }
        out.tool_definition = (tool_def_bytes as u64).div_ceil(4);

        for turn in turns {
            match turn.role {
                TurnRole::System => {
                    out.injected_context = out
                        .injected_context
                        .saturating_add(Self::estimate_str_tokens(&turn.content));
                }
                TurnRole::User => {
                    out.user_message = out
                        .user_message
                        .saturating_add(Self::estimate_str_tokens(&turn.content));
                }
                TurnRole::Tool => {
                    out.tool_io = out
                        .tool_io
                        .saturating_add(Self::estimate_str_tokens(&turn.content));
                }
                TurnRole::Assistant => {
                    out.history_reply = out
                        .history_reply
                        .saturating_add(Self::estimate_str_tokens(&turn.content));
                    if let Some(meta) = &turn.metadata {
                        if let Some(anns) = meta.get("annotations").and_then(Value::as_array) {
                            for ann in anns {
                                if ann.get("type").and_then(Value::as_str) == Some("reasoning")
                                    && let Some(text) = ann.get("text").and_then(Value::as_str)
                                {
                                    out.history_reasoning = out
                                        .history_reasoning
                                        .saturating_add(Self::estimate_str_tokens(text));
                                }
                            }
                        }
                        if let Some(calls) = meta.get("tool_calls").and_then(Value::as_array) {
                            for call in calls {
                                if let Ok(bytes) = serde_json::to_vec(call) {
                                    out.tool_io = out
                                        .tool_io
                                        .saturating_add((bytes.len() as u64).div_ceil(4));
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

/// Incremental `O(1)` turn-prefix breakdown cache avoiding full history rescans
/// across long multi-turn sessions.
#[derive(Debug, Clone, Default)]
pub struct IncrementalBreakdownCache {
    cached_turn_count: usize,
    cached_turn_totals: ContextTokenBreakdown,
}

impl IncrementalBreakdownCache {
    pub fn compute_cached(
        &mut self,
        instructions: Option<&str>,
        tools: &[ToolDefinition],
        turns: &[Turn],
    ) -> ContextTokenBreakdown {
        if turns.len() < self.cached_turn_count {
            self.cached_turn_count = 0;
            self.cached_turn_totals = ContextTokenBreakdown::default();
        }
        let delta_turns = &turns[self.cached_turn_count..];
        let delta = ContextTokenBreakdown::compute(None, &[], delta_turns);
        self.cached_turn_totals.user_message = self
            .cached_turn_totals
            .user_message
            .saturating_add(delta.user_message);
        self.cached_turn_totals.injected_context = self
            .cached_turn_totals
            .injected_context
            .saturating_add(delta.injected_context);
        self.cached_turn_totals.tool_io = self
            .cached_turn_totals
            .tool_io
            .saturating_add(delta.tool_io);
        self.cached_turn_totals.history_reasoning = self
            .cached_turn_totals
            .history_reasoning
            .saturating_add(delta.history_reasoning);
        self.cached_turn_totals.history_reply = self
            .cached_turn_totals
            .history_reply
            .saturating_add(delta.history_reply);
        self.cached_turn_count = turns.len();

        let header = ContextTokenBreakdown::compute(instructions, tools, &[]);
        ContextTokenBreakdown {
            system_prompt: header.system_prompt,
            tool_definition: header.tool_definition,
            skill_injection: header.skill_injection,
            user_message: self.cached_turn_totals.user_message,
            injected_context: header
                .injected_context
                .saturating_add(self.cached_turn_totals.injected_context),
            tool_io: self.cached_turn_totals.tool_io,
            history_reasoning: self.cached_turn_totals.history_reasoning,
            history_reply: self.cached_turn_totals.history_reply,
        }
    }
}

/// Streaming phase timing & block counters captured during one provider request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamingPhaseMetrics {
    pub started_ms: u64,
    pub first_token_ms: Option<u64>,
    pub completed_ms: u64,
    pub ttft_ms: Option<u64>,
    pub total_duration_ms: u64,
    pub reasoning_duration_ms: u64,
    pub reasoning_blocks: u32,
    pub text_duration_ms: u64,
    pub text_blocks: u32,
    pub tool_input_duration_ms: u64,
    pub tool_input_blocks: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePhase {
    None,
    Reasoning,
    Text,
    ToolInput,
}

/// Live streaming state machine tracking phase transitions, block counts, and
/// unified reasoning start/done synthesis without modifying `ProviderEvent`s.
#[derive(Debug, Clone)]
pub struct StreamPhaseTracker {
    started_ms: u64,
    first_token_ms: Option<u64>,
    active_phase: ActivePhase,
    phase_started_ms: u64,
    reasoning_duration_ms: u64,
    reasoning_blocks: u32,
    text_duration_ms: u64,
    text_blocks: u32,
    tool_input_duration_ms: u64,
    tool_input_blocks: u32,
    reasoning_buffer: String,
    reasoning_active: bool,
}

/// Synthesized unified reasoning boundary event (P1-8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SynthesizedReasoning {
    Start { block_index: u32 },
    Done { block_index: u32, text: String },
}

impl StreamPhaseTracker {
    pub fn new(started_ms: u64) -> Self {
        Self {
            started_ms,
            first_token_ms: None,
            active_phase: ActivePhase::None,
            phase_started_ms: started_ms,
            reasoning_duration_ms: 0,
            reasoning_blocks: 0,
            text_duration_ms: 0,
            text_blocks: 0,
            tool_input_duration_ms: 0,
            tool_input_blocks: 0,
            reasoning_buffer: String::new(),
            reasoning_active: false,
        }
    }

    fn close_active_phase(&mut self, now_ms: u64) -> Option<SynthesizedReasoning> {
        let elapsed = now_ms.saturating_sub(self.phase_started_ms);
        let mut emitted = None;
        match self.active_phase {
            ActivePhase::Reasoning => {
                self.reasoning_duration_ms = self.reasoning_duration_ms.saturating_add(elapsed);
                if self.reasoning_active {
                    self.reasoning_active = false;
                    let text = std::mem::take(&mut self.reasoning_buffer);
                    emitted = Some(SynthesizedReasoning::Done {
                        block_index: self.reasoning_blocks.saturating_sub(1),
                        text,
                    });
                }
            }
            ActivePhase::Text => {
                self.text_duration_ms = self.text_duration_ms.saturating_add(elapsed);
            }
            ActivePhase::ToolInput => {
                self.tool_input_duration_ms = self.tool_input_duration_ms.saturating_add(elapsed);
            }
            ActivePhase::None => {}
        }
        self.active_phase = ActivePhase::None;
        emitted
    }

    /// Observe a `ProviderEvent` and return up to 2 synthesized reasoning
    /// boundary events (`Done` from previous block and/or `Start` for a new one).
    pub fn observe(&mut self, event: &ProviderEvent, now_ms: u64) -> Vec<SynthesizedReasoning> {
        let mut out = Vec::new();
        match event {
            ProviderEvent::ReasoningDelta { delta } => {
                if self.first_token_ms.is_none() {
                    self.first_token_ms = Some(now_ms);
                }
                if self.active_phase != ActivePhase::Reasoning {
                    if let Some(done) = self.close_active_phase(now_ms) {
                        out.push(done);
                    }
                    self.active_phase = ActivePhase::Reasoning;
                    self.phase_started_ms = now_ms;
                    let block_index = self.reasoning_blocks;
                    self.reasoning_blocks = self.reasoning_blocks.saturating_add(1);
                    self.reasoning_active = true;
                    out.push(SynthesizedReasoning::Start { block_index });
                }
                self.reasoning_buffer.push_str(delta);
            }
            ProviderEvent::TextDelta { .. } => {
                if self.first_token_ms.is_none() {
                    self.first_token_ms = Some(now_ms);
                }
                if self.active_phase != ActivePhase::Text {
                    if let Some(done) = self.close_active_phase(now_ms) {
                        out.push(done);
                    }
                    self.active_phase = ActivePhase::Text;
                    self.phase_started_ms = now_ms;
                    self.text_blocks = self.text_blocks.saturating_add(1);
                }
            }
            ProviderEvent::ToolCallDelta { .. } => {
                if self.first_token_ms.is_none() {
                    self.first_token_ms = Some(now_ms);
                }
                if self.active_phase != ActivePhase::ToolInput {
                    if let Some(done) = self.close_active_phase(now_ms) {
                        out.push(done);
                    }
                    self.active_phase = ActivePhase::ToolInput;
                    self.phase_started_ms = now_ms;
                    self.tool_input_blocks = self.tool_input_blocks.saturating_add(1);
                }
            }
            ProviderEvent::TextDone { .. }
            | ProviderEvent::ToolCallDone { .. }
            | ProviderEvent::Completed { .. }
            | ProviderEvent::Refusal { .. }
            | ProviderEvent::Failed { .. } => {
                if let Some(done) = self.close_active_phase(now_ms) {
                    out.push(done);
                }
            }
            _ => {}
        }
        out
    }

    /// Finalize stream timing and flush any still-open reasoning block.
    pub fn finish(
        mut self,
        completed_ms: u64,
    ) -> (StreamingPhaseMetrics, Option<SynthesizedReasoning>) {
        let trailing = self.close_active_phase(completed_ms);
        let ttft_ms = self
            .first_token_ms
            .map(|first| first.saturating_sub(self.started_ms));
        let metrics = StreamingPhaseMetrics {
            started_ms: self.started_ms,
            first_token_ms: self.first_token_ms,
            completed_ms,
            ttft_ms,
            total_duration_ms: completed_ms.saturating_sub(self.started_ms),
            reasoning_duration_ms: self.reasoning_duration_ms,
            reasoning_blocks: self.reasoning_blocks,
            text_duration_ms: self.text_duration_ms,
            text_blocks: self.text_blocks,
            tool_input_duration_ms: self.tool_input_duration_ms,
            tool_input_blocks: self.tool_input_blocks,
        };
        (metrics, trailing)
    }
}

/// Complete per-request model usage & telemetry event (`model_usage`, Issue `#29` P0-4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRequestTelemetry {
    pub turn_id: String,
    pub provider_id: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_level: Option<String>,
    pub query_source: String,
    pub attempt_index: u32,
    pub retry_count: u32,
    pub finish_reason: String,
    pub context_exceeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    pub retryable: bool,
    pub input_tokens_include_cache_read: bool,
    pub input_tokens_include_cache_write: bool,
    pub output_tokens_include_reasoning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_usage: Option<NormalizedUsage>,
    pub timing: StreamingPhaseMetrics,
    pub input_breakdown: ContextTokenBreakdown,
}

impl ModelRequestTelemetry {
    #[allow(clippy::too_many_arguments)]
    pub fn for_success(
        turn_id: impl Into<String>,
        provider_id: impl Into<String>,
        model_id: impl Into<String>,
        reasoning_level: Option<String>,
        query_source: impl Into<String>,
        attempt_index: u32,
        retry_count: u32,
        stop_reason: StopReason,
        usage: Option<Usage>,
        timing: StreamingPhaseMetrics,
        input_breakdown: ContextTokenBreakdown,
    ) -> Self {
        let finish_reason = match stop_reason {
            StopReason::Stop => "stop",
            StopReason::Length => "length",
            StopReason::ToolUse => "tool_use",
            StopReason::Refusal => "refusal",
        }
        .to_owned();
        Self {
            turn_id: turn_id.into(),
            provider_id: provider_id.into(),
            model_id: model_id.into(),
            reasoning_level,
            query_source: query_source.into(),
            attempt_index,
            retry_count,
            finish_reason,
            context_exceeded: false,
            error_code: None,
            retryable: false,
            input_tokens_include_cache_read: true,
            input_tokens_include_cache_write: true,
            output_tokens_include_reasoning: true,
            normalized_usage: usage.and_then(normalize_usage),
            usage,
            timing,
            input_breakdown,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn for_error(
        turn_id: impl Into<String>,
        provider_id: impl Into<String>,
        model_id: impl Into<String>,
        reasoning_level: Option<String>,
        query_source: impl Into<String>,
        attempt_index: u32,
        retry_count: u32,
        context_exceeded: bool,
        error_code: impl Into<String>,
        retryable: bool,
        timing: StreamingPhaseMetrics,
        input_breakdown: ContextTokenBreakdown,
    ) -> Self {
        Self {
            turn_id: turn_id.into(),
            provider_id: provider_id.into(),
            model_id: model_id.into(),
            reasoning_level,
            query_source: query_source.into(),
            attempt_index,
            retry_count,
            finish_reason: if context_exceeded {
                "context_exceeded".into()
            } else {
                "error".into()
            },
            context_exceeded,
            error_code: Some(error_code.into()),
            retryable,
            input_tokens_include_cache_read: true,
            input_tokens_include_cache_write: true,
            output_tokens_include_reasoning: true,
            usage: None,
            normalized_usage: None,
            timing,
            input_breakdown,
        }
    }
}

/// Complete per-tool-call telemetry (`tool_usage`, Issue `#29` P0-4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionTelemetry {
    pub turn_id: String,
    pub call_id: String,
    pub tool: String,
    pub side_effect: String,
    pub approval_status: String,
    pub duration_ms: u64,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub output_bytes: u64,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_program: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_metadata: Option<Value>,
}

/// Count added and deleted lines between two text snapshots (used for edit/write diff telemetry).
pub fn count_line_diff(before: &str, after: &str) -> (u64, u64) {
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let deletions = old_lines.len().saturating_sub(prefix + suffix) as u64;
    let additions = new_lines.len().saturating_sub(prefix + suffix) as u64;
    (additions, deletions)
}

/// Extract the leading executable token of a shell command (skipping leading `VAR=val` env assigns).
pub fn extract_command_program(command: &str) -> Option<String> {
    for tok in command.split_whitespace() {
        let cleaned = tok.trim_matches(|c| matches!(c, '"' | '\'' | '(' | ')'));
        if cleaned.is_empty() {
            continue;
        }
        if cleaned.contains('=') && !cleaned.starts_with('-') && !cleaned.starts_with('/') {
            continue;
        }
        let base = cleaned
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(cleaned)
            .to_owned();
        if !base.is_empty() {
            return Some(base);
        }
    }
    None
}
